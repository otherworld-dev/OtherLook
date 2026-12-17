//! The life of a sync space on this device: create one, sign in to one, recover it with the
//! recovery key, change its passphrase or recovery key, sign out, delete it.
//!
//! Every function takes the API, the store and the secret store. The store is the engine's
//! `Arc<Mutex<Store>>`; it is locked only around the synchronous database work, never across
//! an `.await`. What is kept where:
//! - settings (`sync.*`, machine-local): enabled, email, space id, device label, max seq;
//! - secret store: the session token (`sync-session`) and the unwrapped space key as base64
//!   (`sync-space-key`), so a restart needs no passphrase;
//! - nowhere: the passphrase, the recovery key and the auth keys derived from them.

use std::fmt;
use std::sync::{Arc, Mutex};

use base64::{engine::general_purpose::STANDARD, Engine as _};

use super::api::{ChangePassphrase, ChangeRecovery, CreateSpace, Recover, Session, SyncApi};
use super::crypto::{
    derive_pass_keys, derive_recovery_keys, email_hash, email_norm, new_key, recovery_from_text, recovery_to_text,
    unwrap, wrap, Kdf, PassKeys, WrapPurpose,
};
use crate::secrets::SecretStore;
use crate::store::settings_sync::{SYNC_DEVICE_LABEL, SYNC_EMAIL, SYNC_ENABLED, SYNC_MAX_SEQ, SYNC_SPACE_ID};
use crate::{Error, Result, Store};

/// Secret store names.
pub(crate) const SESSION_SECRET: &str = "sync-session";
const SPACE_KEY_SECRET: &str = "sync-space-key";

type SharedStore = Arc<Mutex<Store>>;
type Secrets = Arc<dyn SecretStore>;

/// What setting up a new space hands back.
pub struct SetupResult {
    /// The recovery key, in the form the user writes down. Shown once; it is not kept.
    pub recovery_text: String,
    /// The space was made on the server but this device couldn't keep its sign-in (the
    /// keychain or the database failed): it is not signed in. The recovery key above is still
    /// the space's, so it must be shown; then the user signs in.
    pub not_saved: Option<Error>,
}

impl fmt::Debug for SetupResult {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SetupResult")
            .field("recovery_text", &"<redacted>")
            .field("not_saved", &self.not_saved)
            .finish()
    }
}

/// This device's saved sign-in to a space.
pub struct Loaded {
    pub space_id: String,
    pub token: String,
    pub space_key: [u8; 32],
}

impl fmt::Debug for Loaded {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Loaded")
            .field("space_id", &self.space_id)
            .field("token", &"<redacted>")
            .field("space_key", &"<redacted>")
            .finish()
    }
}

pub struct SyncSpace;

impl SyncSpace {
    /// Makes a new space for `email` under a licence and signs this device in to it. Once the
    /// server has made the space this never fails: if the sign-in can't be kept here, the
    /// result says so in `not_saved` and still carries the recovery key (the session is
    /// signed out of the server, best effort). Callers outside the engine use
    /// [`crate::Engine::settings_sync_create`], which waits for a running pass.
    pub async fn create(
        api: &dyn SyncApi,
        store: &SharedStore,
        secrets: &Secrets,
        email: &str,
        passphrase: &str,
        device_label: &str,
        licence_key: &str,
    ) -> Result<SetupResult> {
        check_credentials(email, passphrase)?;
        let kdf = Kdf::default();
        let keys = derive(email, passphrase, &kdf).await?;
        let space_key = new_key();
        let recovery = new_key();
        let recovery_keys = derive_recovery_keys(&recovery);
        let session = api
            .create_space(&CreateSpace {
                email_hash: email_hash(email),
                auth_key: keys.auth_key.to_vec(),
                recovery_auth_key: recovery_keys.auth_key.to_vec(),
                wrapped_key_pass: wrap(&keys.wrap_key, WrapPurpose::Pass, &space_key),
                wrapped_key_recovery: wrap(&recovery_keys.wrap_key, WrapPurpose::Recovery, &space_key),
                kdf,
                device_label: device_label.to_string(),
                licence_key: licence_key.trim().to_string(),
            })
            .await?;
        let not_saved = save_sign_in(store, secrets, email, device_label, &session, &space_key).err();
        if let Some(e) = &not_saved {
            log::warn!("settings sync: the new space was made but this computer couldn't keep its sign-in: {e}");
            let _ = api.revoke_device(&session.session_token, &session.session_id).await;
        }
        Ok(SetupResult { recovery_text: recovery_to_text(&recovery), not_saved })
    }

    /// Signs this device in to the existing space for `email`. Callers outside the engine use
    /// [`crate::Engine::settings_sync_sign_in`], which waits for a running pass.
    pub async fn sign_in(
        api: &dyn SyncApi,
        store: &SharedStore,
        secrets: &Secrets,
        email: &str,
        passphrase: &str,
        device_label: &str,
    ) -> Result<()> {
        check_credentials(email, passphrase)?;
        let kdf = api.prelogin(&email_hash(email)).await?;
        let keys = derive(email, passphrase, &kdf).await?;
        let signed = api.sign_in(&email_hash(email), &keys.auth_key, device_label).await?;
        let space_key = match unwrap(&keys.wrap_key, WrapPurpose::Pass, &signed.wrapped_key_pass) {
            Ok(k) => k,
            Err(e) => {
                // The server took the passphrase but its key will not open: leave no session.
                let _ = api.revoke_device(&signed.session.session_token, &signed.session.session_id).await;
                return Err(e);
            }
        };
        forget_previous_session(api, store, secrets).await;
        save_sign_in(store, secrets, email, device_label, &signed.session, &space_key)
    }

    /// Sets a new passphrase using the recovery key, and signs this device in. Every other
    /// device is signed out by the server. Callers outside the engine use
    /// [`crate::Engine::settings_sync_recover`], which waits for a running pass.
    pub async fn recover(
        api: &dyn SyncApi,
        store: &SharedStore,
        secrets: &Secrets,
        email: &str,
        recovery_text: &str,
        new_passphrase: &str,
        device_label: &str,
    ) -> Result<()> {
        check_credentials(email, new_passphrase)?;
        let recovery = recovery_from_text(recovery_text)?;
        let recovery_keys = derive_recovery_keys(&recovery);
        let hash = email_hash(email);
        let start = api.recover_start(&hash, &recovery_keys.auth_key).await?;
        let space_key = unwrap(&recovery_keys.wrap_key, WrapPurpose::Recovery, &start.wrapped_key_recovery)?;
        let kdf = Kdf::default();
        let keys = derive(email, new_passphrase, &kdf).await?;
        let recovered = api
            .recover(&Recover {
                email_hash: hash,
                recovery_auth_key: recovery_keys.auth_key.to_vec(),
                new_auth_key: keys.auth_key.to_vec(),
                new_wrapped_key_pass: wrap(&keys.wrap_key, WrapPurpose::Pass, &space_key),
                kdf,
                device_label: device_label.to_string(),
            })
            .await?;
        save_sign_in(store, secrets, email, device_label, &recovered.session, &space_key)
    }

    /// Changes the passphrase. The space key stays the same; the server signs every other
    /// device out.
    pub async fn change_passphrase(
        api: &dyn SyncApi,
        store: &SharedStore,
        secrets: &Secrets,
        current: &str,
        new: &str,
    ) -> Result<()> {
        if new.is_empty() {
            return Err(Error::Invalid("the new passphrase is empty".into()));
        }
        let (loaded, email) = signed_in(store, secrets)?;
        let current_keys = current_keys(api, &email, current).await?;
        let kdf = Kdf::default();
        let new_keys = derive(&email, new, &kdf).await?;
        api.change_passphrase(
            &loaded.token,
            &ChangePassphrase {
                auth_key: current_keys.auth_key.to_vec(),
                new_auth_key: new_keys.auth_key.to_vec(),
                new_wrapped_key_pass: wrap(&new_keys.wrap_key, WrapPurpose::Pass, &loaded.space_key),
                kdf,
            },
        )
        .await?;
        Ok(())
    }

    /// Makes a new recovery key, which replaces the old one. Returns it as text to show once.
    pub async fn new_recovery_key(
        api: &dyn SyncApi,
        store: &SharedStore,
        secrets: &Secrets,
        passphrase: &str,
    ) -> Result<String> {
        let (loaded, email) = signed_in(store, secrets)?;
        let keys = current_keys(api, &email, passphrase).await?;
        let recovery = new_key();
        let recovery_keys = derive_recovery_keys(&recovery);
        api.change_recovery(
            &loaded.token,
            &ChangeRecovery {
                auth_key: keys.auth_key.to_vec(),
                new_recovery_auth_key: recovery_keys.auth_key.to_vec(),
                new_wrapped_key_recovery: wrap(&recovery_keys.wrap_key, WrapPurpose::Recovery, &loaded.space_key),
            },
        )
        .await?;
        Ok(recovery_to_text(&recovery))
    }

    /// Signs this device out, locally only: forgets the session, the space key and the sync
    /// settings (not the machine id) and what was last synced. Accounts, and the choice of
    /// which are synced, are left alone.
    /// Callers outside the engine use [`crate::Engine::settings_sync_sign_out`], which waits
    /// for a running pass.
    pub(crate) fn sign_out(store: &SharedStore, secrets: &Secrets) -> Result<()> {
        secrets.delete_named(SESSION_SECRET)?;
        secrets.delete_named(SPACE_KEY_SECRET)?;
        lock(store).transaction(|s| {
            s.clear_sync_settings()?;
            s.clear_sync_state()
        })
    }

    /// Deletes the space on the server, then signs out.
    /// Callers outside the engine use [`crate::Engine::settings_sync_delete_space`].
    pub(crate) async fn delete_space(api: &dyn SyncApi, store: &SharedStore, secrets: &Secrets) -> Result<()> {
        let loaded = Self::loaded(store, secrets)?.ok_or_else(not_signed_in)?;
        api.delete_space(&loaded.token).await?;
        Self::sign_out(store, secrets)
    }

    /// This device's saved sign-in, or `None` if it is not signed in.
    pub fn loaded(store: &SharedStore, secrets: &Secrets) -> Result<Option<Loaded>> {
        let Some((space_id, space_key)) = Self::space_key(store, secrets)? else { return Ok(None) };
        let Some(token) = get_secret(secrets, SESSION_SECRET)? else { return Ok(None) };
        Ok(Some(Loaded { space_id, token, space_key }))
    }

    /// The space id and space key this device keeps, with or without a live session (a
    /// session the server ended still leaves the key, so local choices can still be keyed).
    pub fn space_key(store: &SharedStore, secrets: &Secrets) -> Result<Option<(String, [u8; 32])>> {
        let Some(space_id) = lock(store).get_setting(SYNC_SPACE_ID)?.filter(|v| !v.is_empty()) else {
            return Ok(None);
        };
        let Some(key) = get_secret(secrets, SPACE_KEY_SECRET)? else { return Ok(None) };
        let space_key: [u8; 32] = STANDARD
            .decode(key.as_bytes())
            .ok()
            .and_then(|b| b.try_into().ok())
            .ok_or_else(|| Error::Secret("the saved sync key is damaged".into()))?;
        Ok(Some((space_id, space_key)))
    }
}

/// Signing in again on a device that already had a session: sign that session out of the
/// server so it does not linger in the device list. Best effort; failures are ignored.
async fn forget_previous_session(api: &dyn SyncApi, store: &SharedStore, secrets: &Secrets) {
    let Ok(Some(old)) = SyncSpace::loaded(store, secrets) else { return };
    if let Ok(devices) = api.devices(&old.token).await {
        if let Some(me) = devices.iter().find(|d| d.current) {
            let _ = api.revoke_device(&old.token, &me.id).await;
        }
    }
}

fn lock(store: &SharedStore) -> std::sync::MutexGuard<'_, Store> {
    store.lock().unwrap_or_else(|e| e.into_inner())
}

fn not_signed_in() -> Error {
    Error::Invalid("this device is not signed in to sync".into())
}

fn get_secret(secrets: &Secrets, name: &str) -> Result<Option<String>> {
    match secrets.get_named(name) {
        Ok(v) => Ok(Some(v)),
        Err(Error::NotFound(_)) => Ok(None),
        Err(e) => Err(e),
    }
}

fn check_credentials(email: &str, passphrase: &str) -> Result<()> {
    if email_norm(email).is_empty() {
        return Err(Error::Invalid("enter the email for your sync space".into()));
    }
    if passphrase.is_empty() {
        return Err(Error::Invalid("enter a passphrase".into()));
    }
    Ok(())
}

/// Key derivation takes a second or so, so it runs off the async threads.
async fn derive(email: &str, passphrase: &str, kdf: &Kdf) -> Result<PassKeys> {
    let (email, passphrase, kdf) = (email.to_string(), passphrase.to_string(), kdf.clone());
    tokio::task::spawn_blocking(move || derive_pass_keys(&email, &passphrase, &kdf))
        .await
        .map_err(|e| Error::Invalid(format!("key derivation failed: {e}")))?
}

/// The keys for the passphrase as the space has it now (its current KDF parameters).
async fn current_keys(api: &dyn SyncApi, email: &str, passphrase: &str) -> Result<PassKeys> {
    let kdf = api.prelogin(&email_hash(email)).await?;
    derive(email, passphrase, &kdf).await
}

/// The saved sign-in and the space's email, or an error if this device is not signed in.
fn signed_in(store: &SharedStore, secrets: &Secrets) -> Result<(Loaded, String)> {
    let loaded = SyncSpace::loaded(store, secrets)?.ok_or_else(not_signed_in)?;
    let email = lock(store).get_setting(SYNC_EMAIL)?.filter(|v| !v.is_empty()).ok_or_else(not_signed_in)?;
    Ok((loaded, email))
}

/// Keeps a new sign-in: the secrets first, then the settings that say this device is in.
/// Signing in to a different space than before forgets what was synced with the old one.
fn save_sign_in(
    store: &SharedStore,
    secrets: &Secrets,
    email: &str,
    device_label: &str,
    session: &Session,
    space_key: &[u8; 32],
) -> Result<()> {
    secrets.set_named(SESSION_SECRET, &session.session_token)?;
    secrets.set_named(SPACE_KEY_SECRET, &STANDARD.encode(space_key))?;
    lock(store).transaction(|s| {
        if s.get_setting(SYNC_SPACE_ID)?.as_deref() != Some(session.space_id.as_str()) {
            s.clear_sync_state()?;
            s.set_setting(SYNC_MAX_SEQ, "0")?;
        }
        s.sync_machine_id()?;
        s.set_setting(SYNC_ENABLED, "1")?;
        s.set_setting(SYNC_EMAIL, &email_norm(email))?;
        s.set_setting(SYNC_SPACE_ID, &session.space_id)?;
        s.set_setting(SYNC_DEVICE_LABEL, device_label)
    })
}