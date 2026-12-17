//! The engine runtime: accounts, one sync task per account, sending, and events for the UI.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

use tokio::sync::{broadcast, mpsc};

use crate::dav::sync::{self as dav_sync, DavCommand, DavShared};
use crate::dav::meetings::{self, MeetingChange};
use crate::dav_model::{
    AttendeeStatus, DavAccount, DavAccountInput, DavEvent, EditScope, Event, LoginFlow, LoginFlowResult, MeetingNotify, MeetingSent,
};
use crate::imap::{self, NetError, ServerConfig};
use crate::model::*;
use crate::oauth::{self, Credential, OpenUrl};
#[cfg(not(target_os = "android"))]
use crate::import::thunderbird::{scan as tb, TbScan};
use crate::secrets::SecretStore;
use crate::settings_sync::api::SyncApi;
use crate::settings_sync::space::{SetupResult, SyncSpace};
use crate::settings_sync::run::{self as settings_run, RemoveScope, SyncReport};
use crate::store::settings_sync::{KIND_DAV, KIND_MAIL, SYNC_MAX_SEQ};
use crate::store::Store;
use crate::sync::{self, Command, Shared};
use crate::{folders, mime, outbox, smtp, snooze, Error, Result};

/// Settings key prefix (then the account id) of accounts that background checks leave out
/// because the server refused sign-in; see [`Engine::check_inboxes`].
pub const BACKGROUND_PAUSED_PREFIX: &str = "sync.backgroundPaused.";

/// Events kept for slow subscribers before they start missing some.
const EVENT_CAPACITY: usize = 1024;

/// An attachment of a partly downloaded message is wanted, but the server can't be reached.
pub const ATTACHMENT_OFFLINE: &str = "This attachment hasn't been downloaded yet and you're offline";
/// The rest of a partly downloaded message is wanted, but the server can't be reached.
pub const SOURCE_OFFLINE: &str = "This message hasn't been fully downloaded yet and you're offline";
/// A draft quotes pictures that sync left out of a partly downloaded message, and the rest
/// of it can't be fetched: building it now would lose them.
pub const PICTURES_OFFLINE: &str = "Pictures in this message haven't been downloaded yet; reconnect and try again";

/// A failed on-demand fetch as the engine's error: `offline` when the server can't be
/// reached, else what went wrong.
fn source_error(e: NetError, offline: &str) -> Error {
    match e {
        NetError::Offline(_) => Error::Imap(offline.to_string()),
        NetError::Store(e) => e,
        other => Error::Imap(other.message()),
    }
}

struct AccountTask {
    cmds: mpsc::UnboundedSender<Command>,
    handle: tokio::task::JoinHandle<()>,
}

struct DavTask {
    cmds: mpsc::UnboundedSender<DavCommand>,
    handle: tokio::task::JoinHandle<()>,
}

/// Owns the store, the account sync tasks and the event channel. Create it inside a tokio
/// runtime (Tauri's `async_runtime` is one) so [`Engine::start`] can spawn tasks.
pub struct Engine {
    shared: Shared,
    tasks: Arc<Mutex<HashMap<i64, AccountTask>>>,
    dav: DavShared,
    dav_tasks: Mutex<HashMap<i64, DavTask>>,
    started: std::sync::atomic::AtomicBool,
    /// The runtime current when the engine was created, if any.
    runtime: Option<tokio::runtime::Handle>,
    /// A runtime of our own, made only if `start` is called outside any runtime.
    own_runtime: Mutex<Option<tokio::runtime::Runtime>>,
    /// Snooze wake-ups and Send Later: their clock, their tasks, and a poke for the outbox.
    clock: outbox::Clock,
    scheduler: Mutex<Vec<tokio::task::JoinHandle<()>>>,
    outbox_poke: Arc<tokio::sync::Notify>,
    /// Poked when something settings sync carries changes here ([`Engine::settings_changes`]).
    settings_notify: Arc<tokio::sync::Notify>,
    /// Held for the whole of a settings-sync pass, so two never run at once.
    settings_pass: tokio::sync::Mutex<()>,
    /// Wrong Thunderbird primary password tries, so the window can't guess at speed.
    #[cfg(not(target_os = "android"))]
    tb_unlock: Arc<crate::import::thunderbird::UnlockThrottle>,
}

impl Engine {
    /// Opens (creating if needed) the database with this secret store, ignoring the
    /// database's keychain scope. For [`crate::MemorySecrets`] and other stores already
    /// private to one database; use [`Engine::new_scoped`] for the OS keychain. Nothing
    /// touches the network until [`Engine::start`].
    pub fn new(db_path: &Path, secrets: Arc<dyn SecretStore>) -> Result<Engine> {
        Self::new_scoped(db_path, |_| secrets)
    }

    /// Opens (creating if needed) the database, making its keychain scope on first open
    /// ([`Store::secrets_scope`]), then builds the secret store for that scope:
    /// `Engine::new_scoped(db, |scope| Arc::new(KeyringSecrets::new(scope)))`.
    pub fn new_scoped(
        db_path: &Path,
        secrets: impl FnOnce(String) -> Arc<dyn SecretStore>,
    ) -> Result<Engine> {
        let mut store = Store::open(db_path)?;
        let secrets = secrets(store.secrets_scope()?);
        let (events, _) = broadcast::channel(EVENT_CAPACITY);
        let (dav_events, _) = broadcast::channel(EVENT_CAPACITY);
        store.set_dav_events(dav_events.clone());
        let settings_notify = Arc::new(tokio::sync::Notify::new());
        store.set_settings_notify(settings_notify.clone());
        let store = Arc::new(Mutex::new(store));
        Ok(Engine {
            dav: DavShared { store: store.clone(), events: dav_events, secrets: secrets.clone() },
            dav_tasks: Mutex::new(HashMap::new()),
            shared: Shared {
                store,
                events,
                secrets,
                disabled_caps: Arc::new(Mutex::new(Vec::new())),
                idle_renew: Arc::new(Mutex::new(sync::IDLE_RENEW)),
                folder_lock: Arc::new(tokio::sync::Mutex::new(())),
                test_failures: Arc::new(Mutex::new(sync::TestFailures::default())),
                oauth: Arc::new(crate::oauth::OAuth::default()),
                meeting_lock: Arc::new(tokio::sync::Mutex::new(())),
            },
            tasks: Arc::new(Mutex::new(HashMap::new())),
            started: std::sync::atomic::AtomicBool::new(false),
            runtime: tokio::runtime::Handle::try_current().ok(),
            own_runtime: Mutex::new(None),
            clock: outbox::Clock::system(),
            scheduler: Mutex::new(Vec::new()),
            outbox_poke: Arc::new(tokio::sync::Notify::new()),
            settings_notify,
            settings_pass: tokio::sync::Mutex::new(()),
            #[cfg(not(target_os = "android"))]
            tb_unlock: Arc::new(crate::import::thunderbird::UnlockThrottle::new()),
        })
    }

    /// The local store. Lock it briefly; never hold the lock across an `.await`.
    pub fn store(&self) -> Arc<Mutex<Store>> {
        self.shared.store.clone()
    }

    /// Engine events (folders/messages changed, sync status, new mail, failed actions).
    /// A receiver that falls more than 1024 events behind gets `RecvError::Lagged`.
    pub fn subscribe(&self) -> broadcast::Receiver<EngineEvent> {
        self.shared.events.subscribe()
    }

    /// Checks that the IMAP and SMTP servers accept these settings and password.
    pub async fn test_account(&self, input: &AccountInput, password: &str) -> Result<()> {
        self.test_account_with(input, password, None).await
    }

    /// [`Engine::test_account`] for an account whose outgoing server may sign in apart from
    /// the incoming one: `smtp_password` is its password, for [`SmtpAuth::Separate`].
    pub async fn test_account_with(&self, input: &AccountInput, password: &str, smtp_password: Option<&str>) -> Result<()> {
        self.test_with(input, &Credential::Password(password.to_string()), smtp_password).await
    }

    async fn test_with(&self, input: &AccountInput, credential: &Credential, smtp_password: Option<&str>) -> Result<()> {
        validate(input)?;
        let smtp_credential = outgoing_credential(input.smtp_auth, credential, smtp_password)?;
        let (session, _) =
            imap::connect(&ServerConfig::imap_input(input), credential, &self.shared.disabled()).await?;
        imap::logout(session).await;
        smtp::test(&ServerConfig::smtp_input(input), &smtp_credential).await
    }

    /// Tests the settings, then saves the account and its password and starts syncing it.
    /// On failure nothing is saved and no password is left in the keychain.
    pub async fn add_account(&self, input: AccountInput, password: String) -> Result<Account> {
        self.add_account_with(input, password, None).await
    }

    /// [`Engine::add_account`] with the outgoing server's own password, for an account whose
    /// sending signs in apart from the incoming server ([`SmtpAuth::Separate`]); it's kept in
    /// the keychain next to the incoming one.
    pub async fn add_account_with(&self, input: AccountInput, password: String, smtp_password: Option<String>) -> Result<Account> {
        let smtp_password = smtp_password.filter(|_| input.smtp_auth == SmtpAuth::Separate);
        self.test_account_with(&input, &password, smtp_password.as_deref()).await?;
        let account = self.with_store(|s| s.insert_account(&input))?;
        let saved = self.shared.secrets.set(account.id, &password).and_then(|()| match &smtp_password {
            Some(p) => self.shared.secrets.set_smtp(account.id, p),
            None => Ok(()),
        });
        if let Err(e) = saved {
            let _ = self.shared.secrets.delete(account.id);
            let _ = self.shared.secrets.delete_smtp(account.id);
            let _ = self.with_store(|s| s.delete_account(account.id));
            return Err(e);
        }
        if self.started.load(std::sync::atomic::Ordering::SeqCst) {
            self.spawn_account(account.id)?;
        }
        Ok(account)
    }

    /// Stops the account's sync, deletes its password and removes it with all its local mail.
    /// With settings sync on, this is "remove from this computer only"
    /// ([`Engine::remove_account_synced`]).
    pub async fn remove_account(&self, id: i64) -> Result<()> {
        self.remove_account_synced(id, RemoveScope::ThisComputer).await
    }

    /// Removes the account here, nothing more: sync bookkeeping is the caller's.
    pub(crate) fn remove_account_here(&self, id: i64) -> Result<()> {
        if let Some(task) = self.lock_tasks().remove(&id) {
            task.handle.abort();
        }
        self.with_store(|s| s.get_account(id))?;
        self.shared.secrets.delete(id)?;
        self.shared.secrets.delete_smtp(id)?;
        self.shared.secrets.delete_oauth(id)?;
        if let Ok(rt) = self.runtime() {
            let oauth = self.shared.oauth.clone();
            rt.spawn(async move { oauth.forget(id).await });
        }
        self.with_store(|s| {
            s.delete_account(id)?;
            s.delete_sync_account(KIND_MAIL, id)
        })
    }

    /// Changes only the account's outgoing server: where it is and how it signs in. Tests
    /// the new settings first (with the incoming password for [`SmtpAuth::SameAsIncoming`],
    /// `smtp_password` or, if none is given, the one already saved for
    /// [`SmtpAuth::Separate`]); on failure nothing changes. The incoming server, its password
    /// and the mail are never touched. Not for OAuth2 accounts, which always send through
    /// their provider with their token.
    ///
    /// A saved password only goes, untyped, to a server it already goes to (see
    /// [`incoming_password_reusable`] and [`smtp_password_reusable`]). Anywhere else, or
    /// with encryption turned off, it has to be typed: the outgoing password as
    /// `smtp_password` for [`SmtpAuth::Separate`], or for [`SmtpAuth::SameAsIncoming`] the
    /// account's own password, which must sign in to the account's saved incoming server
    /// (sending uses the saved password from then on). Nothing connects to the new outgoing
    /// server until then.
    pub async fn update_outgoing(&self, account_id: i64, out: OutgoingInput, smtp_password: Option<String>) -> Result<Account> {
        let account = self.with_store(|s| s.get_account(account_id))?;
        if let AuthMethod::OAuth2 { provider, .. } = &account.auth {
            return Err(Error::Invalid(format!(
                "{} sends through {} with its sign-in, so its outgoing server is fixed.",
                account.email,
                oauth::provider_name(*provider)
            )));
        }
        validate_outgoing(&out)?;
        let given = smtp_password.filter(|p| !p.is_empty());
        let credential = match out.smtp_auth {
            SmtpAuth::SameAsIncoming => {
                let saved = self.shared.password(account_id).map_err(|e| Error::Secret(e.message()))?;
                if !incoming_password_reusable(&account, &out) {
                    let Some(typed) = &given else {
                        return Err(Error::Invalid(CONFIRM_INCOMING_PASSWORD.into()));
                    };
                    self.confirm_incoming_password(&account, typed).await?;
                }
                Credential::Password(saved)
            }
            SmtpAuth::Separate => match &given {
                Some(p) => Credential::Password(p.clone()),
                None => match self.shared.secrets.get_smtp(account_id) {
                    Ok(_) if !smtp_password_reusable(&account, &out) => {
                        return Err(Error::Invalid(SMTP_SERVER_CHANGED.into()))
                    }
                    Ok(p) => Credential::Password(p),
                    Err(Error::NotFound(_)) => return Err(Error::Invalid(NEED_SMTP_PASSWORD.into())),
                    Err(e) => return Err(e),
                },
            },
            SmtpAuth::None => Credential::Password(String::new()),
        };
        // Only a separate sign-in's typed password is saved; the incoming one is already.
        let typed = given.filter(|_| out.smtp_auth == SmtpAuth::Separate);
        smtp::test(&ServerConfig::smtp_outgoing(&account, &out), &credential).await?;
        let before = self.shared.secrets.get_smtp(account_id).ok();
        if let Some(p) = &typed {
            self.shared.secrets.set_smtp(account_id, p)?;
        }
        let saved = match self.with_store(|s| s.set_account_outgoing(account_id, &out)) {
            Ok(a) => a,
            Err(e) => {
                // Put the old outgoing password back: the old settings still use it.
                if typed.is_some() {
                    let _ = match &before {
                        Some(p) => self.shared.secrets.set_smtp(account_id, p),
                        None => self.shared.secrets.delete_smtp(account_id),
                    };
                }
                return Err(e);
            }
        };
        if out.smtp_auth != SmtpAuth::Separate {
            if let Err(e) = self.shared.secrets.delete_smtp(account_id) {
                log::warn!("account {account_id}: couldn't remove the old outgoing server password: {e}");
            }
        }
        log::info!("account {account_id}: outgoing server settings changed");
        Ok(saved)
    }

    /// Checks a password typed to confirm the account's own by signing in to its saved
    /// incoming server with it (never a server from the request), so guesses meet that
    /// server's limits instead of a fast local compare.
    async fn confirm_incoming_password(&self, account: &Account, typed: &str) -> Result<()> {
        let cfg = ServerConfig::imap(account);
        match imap::connect(&cfg, &Credential::Password(typed.to_string()), &self.shared.disabled()).await {
            Ok((session, _)) => {
                imap::logout(session).await;
                Ok(())
            }
            Err(NetError::Auth(_)) => Err(Error::Invalid(WRONG_INCOMING_PASSWORD.into())),
            Err(e) => Err(e.into()),
        }
    }

    // ------------------------------------------------------------------ OAuth2

    /// Signs in with `provider` in the browser (`open` shows the page), checks that the IMAP
    /// and SMTP servers take the access token, then saves the account (its refresh token in
    /// the keychain as `oauth:<scope>:<id>`) and starts syncing it. Uses the sign-in app from
    /// the settings ([`oauth::MICROSOFT_CLIENT_ID`] and friends); fails at once, saying where
    /// to set one up, if there is none. On failure nothing is saved.
    ///
    /// The account always uses the provider's own servers, ports and security with the
    /// certificate checked ([`oauth::MailServers`]), whatever `input` says about them, so
    /// its tokens only ever travel over verified TLS.
    pub async fn add_oauth_account(&self, input: AccountInput, provider: OAuthProvider, open: OpenUrl) -> Result<Account> {
        let mut input = input;
        self.shared.oauth.mail_servers(provider).apply(&mut input);
        input.smtp_auth = SmtpAuth::SameAsIncoming;
        input.smtp_username.clear();
        validate(&input)?;
        let app = self.with_store(|s| oauth::app_from_settings(s, provider))?;
        let scopes = oauth::preset(provider).scopes;
        let tokens = self.oauth_sign_in(&app, &scopes, &input.email, open).await?;
        let refresh_token = tokens.refresh_token.clone().unwrap_or_default();
        self.test_with(&input, &Credential::Bearer(tokens.access_token.clone()), None)
            .await
            .map_err(|e| signed_in_but(provider, e))?;
        let auth = AuthMethod::OAuth2 { provider, client_id: app.client_id.clone(), tenant: app.tenant.clone(), scopes };
        let account = self.with_store(|s| {
            s.transaction(|s| {
                let a = s.insert_account(&input)?;
                s.set_account_auth(a.id, &auth)?;
                s.get_account(a.id)
            })
        })?;
        if let Err(e) = self.shared.secrets.set_oauth(account.id, &refresh_token) {
            let _ = self.shared.secrets.delete_oauth(account.id);
            let _ = self.with_store(|s| s.delete_account(account.id));
            return Err(e);
        }
        self.shared.oauth.remember(account.id, &tokens).await;
        if self.started.load(std::sync::atomic::Ordering::SeqCst) {
            self.spawn_account(account.id)?;
        }
        Ok(account)
    }

    /// Signs an OAuth2 account in again (it stopped because its sign-in expired or was
    /// withdrawn, or the sign-in app changed), then lets it sync again. Uses the sign-in app
    /// in the settings now, which the account then keeps.
    pub async fn reauthorize_account(&self, account_id: i64, open: OpenUrl) -> Result<()> {
        let account = self.with_store(|s| s.get_account(account_id))?;
        let AuthMethod::OAuth2 { provider, scopes, .. } = account.auth.clone() else {
            return Err(Error::Invalid(format!("{} signs in with a password, not a sign-in app.", account.email)));
        };
        let app = self.with_store(|s| oauth::app_from_settings(s, provider))?;
        let tokens = self.oauth_sign_in(&app, &scopes, &account.email, open).await?;
        let mut input = input_of(&account);
        self.shared.oauth.mail_servers(provider).apply(&mut input);
        input.smtp_auth = SmtpAuth::SameAsIncoming;
        self.test_with(&input, &Credential::Bearer(tokens.access_token.clone()), None)
            .await
            .map_err(|e| signed_in_but(provider, e))?;
        let auth = AuthMethod::OAuth2 { provider, client_id: app.client_id.clone(), tenant: app.tenant.clone(), scopes };
        self.shared.secrets.set_oauth(account_id, tokens.refresh_token.as_deref().unwrap_or_default())?;
        self.with_store(|s| s.set_account_auth(account_id, &auth))?;
        self.shared.oauth.remember(account_id, &tokens).await;
        log::info!("account {account_id}: signed in again");
        self.request_sync(Some(account_id), true);
        Ok(())
    }

    /// Stops a sign-in waiting for the browser; it fails with "Sign-in cancelled."
    pub fn cancel_sign_in(&self) {
        if let Some(cancel) = self.shared.oauth.cancel.lock().unwrap_or_else(|e| e.into_inner()).take() {
            cancel.notify_one();
        }
    }

    /// Test hook: sign in against these endpoints instead of the provider's.
    #[doc(hidden)]
    pub fn set_oauth_endpoints(&self, provider: OAuthProvider, authorize: &str, token: &str) {
        let endpoints = oauth::Endpoints { authorize: authorize.to_string(), token: token.to_string() };
        self.shared.oauth.set_endpoints(provider, endpoints);
    }

    /// Test hook: OAuth2 accounts of `provider` use these mail servers instead of the
    /// provider's own (a test server, its self-signed certificate accepted).
    #[doc(hidden)]
    pub fn set_oauth_mail_servers(&self, provider: OAuthProvider, servers: oauth::MailServers) {
        self.shared.oauth.set_mail_servers(provider, servers);
    }

    /// Test hook: how long a sign-in waits for the browser (5 minutes otherwise).
    #[doc(hidden)]
    pub fn set_sign_in_timeout(&self, timeout: std::time::Duration) {
        *self.shared.oauth.sign_in_timeout.lock().unwrap_or_else(|e| e.into_inner()) = timeout;
    }

    async fn oauth_sign_in(
        &self,
        app: &oauth::App,
        scopes: &[String],
        login_hint: &str,
        open: OpenUrl,
    ) -> Result<oauth::Tokens> {
        let oauth = &self.shared.oauth;
        let cancel = Arc::new(tokio::sync::Notify::new());
        // A newer sign-in replaces (and cancels) one still waiting.
        if let Some(old) = oauth.cancel.lock().unwrap_or_else(|e| e.into_inner()).replace(cancel.clone()) {
            old.notify_one();
        }
        let timeout = *oauth.sign_in_timeout.lock().unwrap_or_else(|e| e.into_inner());
        let endpoints = oauth.endpoints(app.provider, app.tenant.as_deref());
        let result = oauth::flow::sign_in(&oauth.http, &endpoints, app, scopes, login_hint, &open, &cancel, timeout).await;
        let mut current = oauth.cancel.lock().unwrap_or_else(|e| e.into_inner());
        if current.as_ref().is_some_and(|c| Arc::ptr_eq(c, &cancel)) {
            *current = None;
        }
        result
    }

    // ------------------------------------------------- Nextcloud (CardDAV / CalDAV)

    /// Nextcloud events: collections and their contents changed, sync status, a local change
    /// the server refused, reminders. Local edits through [`crate::dav::ops`] on this
    /// engine's store emit `CollectionsChanged` here too.
    pub fn subscribe_dav(&self) -> broadcast::Receiver<DavEvent> {
        self.dav.events.subscribe()
    }

    /// Checks that the server is reachable, accepts the user name and app password, and has
    /// address books or calendars for the account (discovery runs in full).
    pub async fn test_dav_account(&self, input: &DavAccountInput, password: &str) -> Result<()> {
        validate_dav(input, password)?;
        dav_sync::probe(input, password).await.map_err(dav_error)?;
        Ok(())
    }

    /// Tests the settings and discovers the account's address books and calendars, then
    /// saves the account (its app password in the keychain as `dav:<scope>:<id>`) and starts
    /// syncing it. On failure nothing is saved.
    pub async fn add_dav_account(&self, input: DavAccountInput, password: String) -> Result<DavAccount> {
        validate_dav(&input, &password)?;
        let (base, homes, collections) = dav_sync::probe(&input, &password).await.map_err(dav_error)?;
        let mut input = input;
        input.server_url = base.as_str().trim_end_matches('/').to_string();
        input.username = input.username.trim().to_string();
        if input.name.trim().is_empty() {
            input.name = base.host_str().unwrap_or("Nextcloud").to_string();
        }
        let account = self.with_store(|s| s.insert_dav_account(&input, &homes))?;
        let origin = crate::dav::client::origin_of(&base);
        let saved = self
            .dav
            .secrets
            .set_dav(account.id, &password)
            .and_then(|_| self.with_store(|s| s.apply_collection_list(account.id, &origin, &collections)));
        if let Err(e) = saved {
            let _ = self.dav.secrets.delete_dav(account.id);
            let _ = self.with_store(|s| s.delete_dav_account(account.id));
            return Err(e);
        }
        self.dav.emit(DavEvent::CollectionListChanged { dav_account_id: account.id });
        if self.started.load(std::sync::atomic::Ordering::SeqCst) {
            self.spawn_dav_account(account.id)?;
        }
        Ok(account)
    }

    /// Stops the account's sync, deletes its app password and removes it with all its local
    /// contacts, events and tasks (unpushed edits included). With settings sync on, this is
    /// "remove from this computer only" ([`Engine::remove_dav_account_synced`]).
    pub async fn remove_dav_account(&self, id: i64) -> Result<()> {
        self.remove_dav_account_synced(id, RemoveScope::ThisComputer).await
    }

    /// Removes the Nextcloud account here, nothing more: sync bookkeeping is the caller's.
    pub(crate) fn remove_dav_account_here(&self, id: i64) -> Result<()> {
        if let Some(task) = self.lock_dav_tasks().remove(&id) {
            task.handle.abort();
        }
        self.with_store(|s| s.get_dav_account(id))?;
        self.dav.secrets.delete_dav(id)?;
        self.with_store(|s| {
            s.delete_dav_account(id)?;
            s.delete_sync_account(KIND_DAV, id)
        })?;
        self.dav.emit(DavEvent::CollectionListChanged { dav_account_id: id });
        Ok(())
    }

    /// Syncs one Nextcloud account (or all) now. An account stopped by a refused password or
    /// certificate tries once more: this is the user's "try again".
    pub fn sync_dav_now(&self, dav_account_id: Option<i64>) {
        self.request_dav_sync(dav_account_id, true);
    }

    /// Like [`Engine::sync_dav_now`] but never restarts an account stopped on a sign-in
    /// failure.
    pub fn nudge_dav_sync(&self, dav_account_id: Option<i64>) {
        self.request_dav_sync(dav_account_id, false);
    }

    /// Starts Nextcloud Login Flow v2: open `login_url` in the browser, then poll.
    pub async fn start_login_flow(&self, server_url: &str) -> Result<LoginFlow> {
        self.start_login_flow_with(server_url, false).await
    }

    /// [`Engine::start_login_flow`], accepting a self-signed (or otherwise invalid)
    /// certificate when asked: for the start and, through the returned flow, every poll.
    pub async fn start_login_flow_with(&self, server_url: &str, accept_invalid_certs: bool) -> Result<LoginFlow> {
        crate::dav::loginflow::start(server_url, accept_invalid_certs).await.map_err(dav_error)
    }

    /// Polls a login flow once: `None` until the user has signed in and granted access.
    pub async fn poll_login_flow(&self, flow: &LoginFlow) -> Result<Option<LoginFlowResult>> {
        crate::dav::loginflow::poll(flow).await.map_err(dav_error)
    }

    /// Starts a sync task for every account. Calling it again does nothing.
    pub fn start(&self) {
        if self.started.swap(true, std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        let accounts = match self.with_store(|s| s.list_accounts()) {
            Ok(a) => a,
            Err(e) => {
                log::error!("engine: can't list accounts: {e}");
                return;
            }
        };
        for a in accounts {
            if let Err(e) = self.spawn_account(a.id) {
                log::error!("engine: can't start sync for account {}: {e}", a.id);
            }
        }
        match self.with_store(|s| s.list_dav_accounts()) {
            Ok(accounts) => {
                for a in accounts {
                    if let Err(e) = self.spawn_dav_account(a.id) {
                        log::error!("engine: can't start sync for Nextcloud account {}: {e}", a.id);
                    }
                }
            }
            Err(e) => log::error!("engine: can't list Nextcloud accounts: {e}"),
        }
        if let Err(e) = self.spawn_scheduler() {
            log::error!("engine: can't start the snooze and Send Later scheduler: {e}");
        }
    }

    /// Asks one account (or all) to replay queued changes and sync now. An account that
    /// stopped because the server refused its password (or its certificate, or wants TLS
    /// first) tries to sign in again, once: this is the user's "try again". Nothing else
    /// makes it retry, so a wrong password can't get the address banned by fail2ban.
    pub fn sync_now(&self, account_id: Option<i64>) {
        self.request_sync(account_id, true);
    }

    /// Like `sync_now`, but for background follow-ups (e.g. after saving a draft): it never
    /// restarts an account stopped by a sign-in failure.
    pub fn nudge_sync(&self, account_id: Option<i64>) {
        self.request_sync(account_id, false);
    }

    /// For a periodic background check (Android) instead of [`Engine::start`]: each account
    /// in turn replays queued changes and syncs its INBOX on a connection of its own, then
    /// logs out. New mail raises [`EngineEvent::NewMail`] as usual. Each account gets at
    /// most `per_account`. One the server refused sign-in to is left out of later checks
    /// (a server may ban an address that keeps failing to sign in) until
    /// [`Engine::clear_background_pauses`], which the app calls when it starts and tries
    /// every account itself. Returns each account's outcome.
    pub async fn check_inboxes(&self, per_account: std::time::Duration) -> Vec<(i64, std::result::Result<(), String>)> {
        let accounts = match self.with_store(|s| s.list_accounts()) {
            Ok(a) => a,
            Err(e) => return vec![(0, Err(e.to_string()))],
        };
        let mut outcomes = Vec::new();
        for a in accounts {
            let key = format!("{BACKGROUND_PAUSED_PREFIX}{}", a.id);
            if self.with_store(|s| s.get_setting(&key)).ok().flatten().is_some() {
                outcomes.push((a.id, Err("left out: the server refused sign-in last time".to_string())));
                continue;
            }
            let outcome = match tokio::time::timeout(per_account, sync::check_inbox(&self.shared, a.id)).await {
                Ok(Ok(())) => Ok(()),
                Ok(Err(sync::CheckFailure::NeedsTheUser(why))) => {
                    if let Err(e) = self.with_store(|s| s.set_setting(&key, &why)) {
                        log::warn!("background check: couldn't note the sign-in failure of account {}: {e}", a.id);
                    }
                    Err(why)
                }
                Ok(Err(sync::CheckFailure::Other(why))) => Err(why),
                Err(_) => Err(format!("gave up after {}s", per_account.as_secs())),
            };
            outcomes.push((a.id, outcome));
        }
        outcomes
    }

    /// Lets background checks try every account again (see [`Engine::check_inboxes`]).
    pub fn clear_background_pauses(&self) -> Result<()> {
        self.with_store(|s| {
            for (key, _) in s.get_settings()? {
                if key.starts_with(BACKGROUND_PAUSED_PREFIX) {
                    s.delete_setting(&key)?;
                }
            }
            Ok(())
        })
    }

    /// Stops every sync task (best effort; connections are dropped).
    pub fn shutdown(&self) {
        for (_, task) in self.lock_tasks().drain() {
            task.handle.abort();
        }
        for (_, task) in self.lock_dav_tasks().drain() {
            task.handle.abort();
        }
        for handle in self.scheduler.lock().unwrap_or_else(|e| e.into_inner()).drain(..) {
            handle.abort();
        }
        self.started.store(false, std::sync::atomic::Ordering::SeqCst);
    }

    /// Sends a message: SMTP to every recipient (To, Cc, Bcc), then a copy into the Sent
    /// folder (created as "Sent" if the account has none). If the draft was opened from a
    /// saved draft, that draft is removed for good (not moved to Trash). A reply marks the
    /// message it answers (`in_reply_to`) as replied ([`crate::ops::mark_answered`]).
    ///
    /// Once SMTP has accepted the message this returns `Ok` even if saving the Sent copy
    /// fails; that is reported as an `ActionFailed` event instead, so the user doesn't send
    /// twice. If the whole message went over but the server's reply never came, it fails
    /// with "The server didn't confirm the message was sent. Check Sent Items before
    /// sending it again.": it may have gone, so no Sent copy is filed, and the draft stays.
    pub async fn send(&self, draft: Draft) -> Result<()> {
        let (account, from, extra, originals) = self.outgoing(&draft).await?;
        let originals: Vec<&[u8]> = originals.iter().map(Vec::as_slice).collect();
        let raw = mime::build_with_originals(&draft, &from, &extra, &originals, false)?;
        let recipients = mime::envelope_recipients(&draft);
        self.deliver(&account, &from.email, &recipients, &raw).await?;
        outbox::mark_replied(&self.shared, draft.in_reply_to.as_deref(), Some(self.clock.now()), &*self.nudger());

        if let Some(draft_id) = draft.draft_message_id {
            match self.with_store(|s| expunge_local(s, draft_id)) {
                Ok(Some(folder_id)) => {
                    self.shared.emit(EngineEvent::MessagesChanged { folder_ids: vec![folder_id] })
                }
                Ok(None) => {}
                Err(e) => log::warn!("send: couldn't remove draft {draft_id}: {e}"),
            }
        }
        self.request_sync(Some(account.id), false);
        Ok(())
    }

    /// Answers the meeting invitation in email `message_id`: records the answer in the
    /// calendar ([`crate::dav::ops::answer_invitation`]: the event stored with the user's
    /// PARTSTAT, or removed when declined or cancelled, pushed with `Schedule-Reply: F` so
    /// Nextcloud doesn't reply as well), then, with `send_reply`, emails the organiser an
    /// iTIP REPLY (METHOD:REPLY as `text/calendar; method=REPLY`, with a line of text) from
    /// the mail account the user was invited at. A cancellation is never replied to.
    ///
    /// `send_reply` is refused, before anything changes, for an invitation that isn't a
    /// meeting request with a real organiser (`Invitation::can_reply` false: a published
    /// event, or a no-reply organiser).
    ///
    /// The calendar change is local and made first; if the reply then can't be sent the
    /// error says the answer was saved but not sent.
    pub async fn respond_invitation(
        &self,
        message_id: i64,
        status: AttendeeStatus,
        collection_id: Option<i64>,
        send_reply: bool,
    ) -> Result<()> {
        if send_reply {
            // Only a meeting request with a real organiser is replied to: refused before
            // anything is changed.
            let inv = self.with_store(|s| crate::dav::ops::invitation_for_message(s, message_id))?;
            if let Some(inv) = inv.filter(|i| i.method != "CANCEL" && !i.can_reply) {
                return Err(Error::Invalid(if inv.method == "REQUEST" || inv.method == "ADD" {
                    "This invitation's organiser can't receive replies, so none can be sent. Save it without replying."
                } else {
                    "This is a published event, not a meeting request, so there's no one to reply to. Add it without replying."
                }
                .into()));
            }
        }
        let answer = self.with_store(|s| crate::dav::ops::answer_invitation(s, message_id, status, collection_id))?;
        if !send_reply || answer.method == "CANCEL" {
            return Ok(());
        }
        let Some(organizer) = answer.organizer.clone() else {
            log::info!("invitation {message_id} has no organiser; no reply sent");
            return Ok(());
        };
        let result = async {
            let account = self.with_store(|s| s.get_account(answer.account_id))?;
            let ics = crate::dav::ical::reply(&answer.ics, &answer.my_email, status)?;
            let name = Some(account.display_name.trim()).filter(|n| !n.is_empty()).unwrap_or(&answer.my_email);
            let (verb, prefix) = match status {
                AttendeeStatus::Accepted => ("accepted", "Accepted"),
                AttendeeStatus::Tentative => ("tentatively accepted", "Tentative"),
                AttendeeStatus::Declined => ("declined", "Declined"),
                _ => ("replied to", "Reply"),
            };
            let title = if answer.title.trim().is_empty() { "(no title)" } else { answer.title.trim() };
            let subject = format!("{prefix}: {title}");
            let text = format!("{name} has {verb}.\r\n");
            let from = Address {
                name: Some(account.display_name.trim().to_string()).filter(|n| !n.is_empty()),
                email: account.email.trim().to_string(),
            };
            let raw = mime::build_calendar_reply(
                &from,
                &organizer,
                &subject,
                &text,
                &ics,
                answer.message_id_header.as_deref(),
            )?;
            self.deliver(&account, &from.email, &[organizer.email.trim().to_string()], &raw).await?;
            self.request_sync(Some(account.id), false);
            Ok(())
        }
        .await;
        result.map_err(|e| match e {
            Error::Smtp(m) | Error::Secret(m) | Error::Invalid(m) => {
                Error::Smtp(format!("Your answer was saved in your calendar, but the reply couldn't be sent: {m}"))
            }
            other => other,
        })
    }

    /// Sends a meeting the user organises: saves it to the calendar with ORGANIZER and
    /// ATTENDEE lines (pushed with `Schedule-Reply: F`, so Nextcloud mails nobody), then
    /// mails the attendees from the organiser's account as `notify` says: a METHOD:REQUEST
    /// invitation or update and, for anyone taken off the list, a METHOD:CANCEL. See
    /// [`meetings::save_meeting`] for what's saved and refused. `account_id` is the From
    /// account for a new meeting (an existing one is sent from its organiser's account).
    ///
    /// The mail is worked out and kept before the event is written, in the same
    /// transaction, then sent message by message ([`crate::meeting_mail`]). Once the
    /// meeting is saved this returns `Ok` with its `event_id` even if some mail couldn't
    /// go: `error` then says so, and sending the meeting again with nothing else changed
    /// (or the next start) sends only what didn't go. A message the server took without
    /// confirming it is listed in `unconfirmed` and never sent again by itself.
    pub async fn send_meeting(&self, event: Event, account_id: i64, scope: EditScope, notify: MeetingNotify) -> Result<MeetingSent> {
        let new = event.id.is_none();
        // Sending it again with nothing changed while some of its mail is still to go is a
        // retry: only that mail goes.
        let retry = self.with_store(|s| meetings::pending_retry(s, &event, account_id, scope))?;
        let (event_id, uid) = match retry {
            Some(uid) => (event.id.unwrap_or_default(), uid),
            None => {
                let change = self.with_store(|s| meetings::save_meeting(s, &event, account_id, scope, notify))?;
                (change.event_id, change.uid)
            }
        };
        let out = crate::meeting_mail::send_pending(&self.shared, Some(&uid)).await;
        for a in &out.accounts {
            self.request_sync(Some(*a), false);
        }
        let mut problems: Vec<String> = Vec::new();
        if let Some(e) = &out.error {
            let m = e.to_string();
            let m = m.trim_end();
            let m = if m.ends_with(['.', '!', '?']) { m.to_string() } else { format!("{m}.") };
            problems.push(if new && out.invited.is_empty() {
                format!("The meeting was saved in your calendar, but the invitations couldn't be sent: {m} Choose Send to try again; only what didn't go will be sent.")
            } else {
                format!("Your changes were saved, but some of the mail about them couldn't be sent: {m} Choose Send Update to try again; only what didn't go will be sent.")
            });
        }
        if !out.unconfirmed.is_empty() {
            problems.push(crate::meeting_mail::unconfirmed_text(&out.unconfirmed));
        }
        Ok(MeetingSent {
            event_id,
            invited: out.invited,
            cancelled: out.cancelled,
            error: (!problems.is_empty()).then(|| problems.join(" ")),
            unconfirmed: out.unconfirmed,
        })
    }

    /// Test hook: sends the meeting mail still to go, as the engine does when it starts.
    #[doc(hidden)]
    pub async fn send_waiting_meeting_mail(&self) {
        crate::meeting_mail::run_at_start(self.shared.clone(), self.nudger()).await;
    }

    /// Test hook: SMTP sends to any of `fail` fail before anything goes, and sends to any
    /// of `unconfirmed` go but are reported as unconfirmed (the server's reply "never
    /// came"). Replaces any earlier call; empty slices clear it.
    #[doc(hidden)]
    pub fn set_smtp_test_failures(&self, fail: &[&str], unconfirmed: &[&str]) {
        let mut f = self.shared.test_failures.lock().unwrap_or_else(|e| e.into_inner());
        f.smtp_fail = fail.iter().map(|a| a.trim().to_lowercase()).collect();
        f.smtp_unconfirmed = unconfirmed.iter().map(|a| a.trim().to_lowercase()).collect();
    }

    /// Test hook: a calendar of OtherLook's own, on a Nextcloud account that's never
    /// synced (no password, nothing pushed), for meetings sent with a mail server alone.
    /// Returns the calendar's id.
    #[doc(hidden)]
    pub fn add_test_calendar(&self) -> Result<i64> {
        self.with_store(|s| {
            let input = DavAccountInput {
                name: "Test calendar".into(),
                server_url: "https://calendar.invalid".into(),
                username: "test".into(),
                accept_invalid_certs: false,
            };
            let home = "/remote.php/dav/calendars/test/";
            let homes = crate::dav::discovery::Homes { principal: "/p/".into(), carddav_home: None, caldav_home: Some(home.into()) };
            let account = s.insert_dav_account(&input, &homes)?;
            let cal = crate::dav::discovery::RemoteCollection {
                href: format!("{home}personal/"),
                kind: crate::dav_model::CollectionKind::Calendar,
                name: "personal".into(),
                color: None,
                read_only: false,
                supports_events: true,
                supports_tasks: true,
                ctag: None,
                sync_token: None,
            };
            s.apply_collection_list(account.id, "https://calendar.invalid", &[cal])?;
            s.list_collections(Some(account.id))?
                .first()
                .map(|c| c.id)
                .ok_or_else(|| Error::NotFound("the test calendar".into()))
        })
    }
    /// Cancels a meeting the user organises, or with `ThisOccurrence` the occurrence
    /// `recurrence_id`: with `notify`, mails everyone on it a METHOD:CANCEL first, then
    /// removes it from the calendar (or adds an EXDATE) quietly. If the cancellation can't
    /// be sent nothing changes, so it can be tried again. Without `notify` it's only
    /// removed (the attendees still think it's on).
    pub async fn cancel_meeting(&self, id: i64, recurrence_id: Option<i64>, scope: EditScope, notify: bool) -> Result<()> {
        if notify {
            let change = self.with_store(|s| meetings::prepare_cancel(s, id, recurrence_id, scope))?;
            self.send_meeting_mail(&change).await.map_err(|e| match e {
                Error::Smtp(m) if m == smtp::UNCONFIRMED => Error::Smtp(
                    "The server didn't confirm the cancellation was sent, so it may have gone. The meeting is still in your calendar; check Sent Items before cancelling it again.".into(),
                ),
                Error::Smtp(m) | Error::Secret(m) | Error::Invalid(m) => {
                    Error::Smtp(format!("The cancellation couldn't be sent, so the meeting is still in your calendar: {m}"))
                }
                other => other,
            })?;
            return self.with_store(|s| meetings::commit_cancel(s, id, recurrence_id, scope)).map_err(|e| {
                Error::Invalid(format!("The cancellation was sent, but the meeting couldn't be removed from your calendar: {e}"))
            });
        }
        self.with_store(|s| meetings::commit_cancel(s, id, recurrence_id, scope))
    }

    /// Mails a meeting change from its account. Returns who was invited and who was sent
    /// a cancellation.
    async fn send_meeting_mail(&self, change: &MeetingChange) -> Result<(Vec<String>, Vec<String>)> {
        let mut invited = Vec::new();
        let mut cancelled = Vec::new();
        if change.mails.is_empty() {
            return Ok((invited, cancelled));
        }
        let account = self.with_store(|s| s.get_account(change.account_id))?;
        for mail in &change.mails {
            let from = meetings::from_address(&account, &mail.organizer);
            let (text, html) = meetings::mail_body(mail);
            let raw = mime::build_meeting_mail(&from, &mail.to, &mail.cc, &mail.subject, &text, &html, &mail.method, &mail.ics)?;
            let recipients = mail.recipients();
            self.deliver(&account, account.email.trim(), &recipients, &raw).await?;
            if mail.method == "CANCEL" {
                cancelled.extend(recipients);
            } else {
                invited.extend(recipients);
            }
        }
        self.request_sync(Some(account.id), false);
        Ok((invited, cancelled))
    }

    /// Creates a folder on the server (CREATE + SUBSCRIBE), then locally, and returns it.
    /// `parent_folder_id` puts it below another folder of the same account; `None` makes it
    /// top-level (or under INBOX on servers that keep every folder there). The name is
    /// trimmed, must not be empty or contain the account's hierarchy delimiter, and is sent
    /// as modified UTF-7.
    ///
    /// Runs straight away on its own connection (not queued): fails with "You're offline;
    /// try again when connected" if the server can't be reached. Emits `FoldersChanged`.
    pub async fn create_folder(&self, account_id: i64, parent_folder_id: Option<i64>, name: &str) -> Result<Folder> {
        let folder = folders::create(&self.shared, account_id, parent_folder_id, name).await?;
        self.request_sync(Some(account_id), false);
        Ok(folder)
    }

    /// Renames a folder on the server (RENAME, which takes its subfolders along), then
    /// updates the local paths of the folder and its subfolders. Only the last part of the
    /// path changes; the folder stays where it is in the tree. Refuses INBOX and special
    /// folders (Sent, Drafts, Trash, Junk, Archive), and folders that queued changes still
    /// refer to. Same naming rules and offline behaviour as [`Engine::create_folder`].
    /// Emits `FoldersChanged`.
    pub async fn rename_folder(&self, folder_id: i64, new_name: &str) -> Result<()> {
        folders::rename(&self.shared, folder_id, new_name).await?;
        self.sync_after_folder_change(folder_id);
        Ok(())
    }

    /// Deletes a folder and every message in it, on the server and locally. This is
    /// permanent (nothing goes to Trash), so the UI should confirm first.
    ///
    /// Refuses (with `Error::Invalid`) INBOX, special folders (Sent, Drafts, Trash, Junk,
    /// Archive), a folder that has subfolders (on the server or locally: delete those
    /// first), and a folder that queued changes still refer to. Offline behaviour as for
    /// [`Engine::create_folder`]. Emits `FoldersChanged`.
    pub async fn delete_folder(&self, folder_id: i64) -> Result<()> {
        let account_id = self.with_store(|s| s.get_folder(folder_id))?.account_id;
        folders::delete(&self.shared, folder_id).await?;
        self.request_sync(Some(account_id), false);
        Ok(())
    }

    /// Turns downloading a folder's messages on or off ("Download this folder" on Gmail's
    /// All Mail, which isn't downloaded by default because it repeats every other folder).
    /// Turning it off forgets the local copies at once, unless queued changes still refer
    /// to the folder (then the next sync does). Emits `FoldersChanged`, and asks for a sync.
    pub fn set_folder_download(&self, folder_id: i64, download: bool) -> Result<()> {
        let (folder, dropped) = self.with_store(|s| {
            s.transaction(|s| {
                let before = s.get_folder(folder_id)?;
                // Back to the default when that's what was asked for, so a folder that
                // stops being an aggregate one later isn't left switched off.
                let default = !before.aggregate;
                s.set_folder_download(folder_id, if download == default { None } else { Some(download) })?;
                let folder = s.get_folder(folder_id)?;
                let dropped = sync::drop_undownloaded(s, folder.account_id, std::slice::from_ref(&folder))?;
                Ok((folder, dropped))
            })
        })?;
        self.shared.emit(EngineEvent::FoldersChanged { account_id: folder.account_id });
        if !dropped.is_empty() {
            self.shared.emit(EngineEvent::MessagesChanged { folder_ids: dropped });
        }
        self.request_sync(Some(folder.account_id), false);
        Ok(())
    }

    /// One attachment of a stored message: its metadata and decoded bytes. If sync only
    /// downloaded part of the message ([`crate::partial`]) and the attachment isn't in that
    /// part, the whole message is fetched from the server first (and kept); offline, that
    /// fails with "This attachment hasn't been downloaded yet and you're offline".
    pub async fn attachment(&self, message_id: i64, index: u32) -> Result<(AttachmentInfo, Vec<u8>)> {
        let (raw, state) = self.with_store(|s| s.raw_with_state(message_id))?;
        let raw = if state == crate::partial::COMPLETE {
            raw
        } else {
            let kept = tokio::task::spawn_blocking(move || mime::skeleton_attachment(&raw, index))
                .await
                .map_err(|e| Error::Invalid(format!("attachment decoding crashed: {e}")))?;
            if let Some(found) = kept {
                return Ok(found);
            }
            sync::fetch_source(&self.shared, message_id).await.map_err(|e| source_error(e, ATTACHMENT_OFFLINE))?
        };
        tokio::task::spawn_blocking(move || mime::attachment(&raw, index))
            .await
            .map_err(|e| Error::Invalid(format!("attachment decoding crashed: {e}")))?
    }

    /// The whole RFC 822 source of a stored message: the stored copy, or for a message sync
    /// only partly downloaded ([`crate::partial`]), fetched from the server now (and kept, so
    /// it's fetched once). Offline, that fails with a sentence saying so.
    pub async fn message_source(&self, message_id: i64) -> Result<Vec<u8>> {
        if let Some(raw) = self.with_store(|s| s.full_raw(message_id))? {
            return Ok(raw);
        }
        self.with_store(|s| s.raw_with_state(message_id))?;
        sync::fetch_source(&self.shared, message_id).await.map_err(|e| source_error(e, SOURCE_OFFLINE))
    }

    /// Fetches the rest of a partly downloaded message ([`Engine::message_source`]) and
    /// returns it as the reading pane shows it, text no longer cut short.
    pub async fn download_message(&self, message_id: i64) -> Result<MessageDetail> {
        self.message_source(message_id).await?;
        self.with_store(|s| s.get_message(message_id))
    }

    /// The raw messages a draft's HTML may have pictures from, for
    /// [`mime::build_with_originals`]: the message it answers (by In-Reply-To), the
    /// messages it forwards attachments of, and the draft it was opened from. Only looked up
    /// when the HTML still refers to a picture by `cid:`; each one's whole source is fetched
    /// if need be, falling back to what's stored (offline, say).
    ///
    /// Fails with [`PICTURES_OFFLINE`] when a picture the HTML refers to was left out of a
    /// stored copy whose rest couldn't be fetched (and no other original has it): the
    /// message would be built without it, so nothing should be built (or replaced) yet.
    pub async fn draft_originals(&self, draft: &Draft) -> Result<Vec<Vec<u8>>> {
        if !draft.body_html.to_ascii_lowercase().contains("cid:") {
            return Ok(Vec::new());
        }
        let mut ids: Vec<i64> = Vec::new();
        if let Some(irt) = draft.in_reply_to.as_deref() {
            if let Ok(Some(m)) = self.with_store(|s| s.message_by_message_id(irt)) {
                ids.push(m.id);
            }
        }
        ids.extend(draft.forwarded_attachments.iter().map(|(m, _)| *m));
        ids.extend(draft.draft_message_id);
        let mut seen = std::collections::HashSet::new();
        ids.retain(|id| seen.insert(*id));
        let mut out = Vec::new();
        let mut partial: Vec<Vec<u8>> = Vec::new();
        for id in ids {
            match self.message_source(id).await {
                Ok(raw) => out.push(raw),
                Err(e) => {
                    log::info!("send: pictures of message {id} from what's stored only: {e}");
                    if let Ok(raw) = self.with_store(|s| s.get_raw(id)) {
                        partial.push(raw.clone());
                        out.push(raw);
                    }
                }
            }
        }
        if !partial.is_empty() {
            let all: Vec<&[u8]> = out.iter().map(Vec::as_slice).collect();
            let some: Vec<&[u8]> = partial.iter().map(Vec::as_slice).collect();
            let missing = mime::missing_pictures(&draft.body_html, &all, &some);
            if !missing.is_empty() {
                log::info!("send: {} quoted picture(s) not downloaded yet; not building the message", missing.len());
                return Err(Error::Invalid(PICTURES_OFFLINE.into()));
            }
        }
        Ok(out)
    }

    /// Test hook: ignore these IMAP capabilities (e.g. "MOVE", "UIDPLUS", "IDLE") on new
    /// connections even when the server offers them, to exercise the fallbacks.
    #[doc(hidden)]
    pub fn set_disabled_capabilities(&self, caps: &[&str]) {
        *self.shared.disabled_caps.lock().unwrap_or_else(|e| e.into_inner()) =
            caps.iter().map(|c| c.to_string()).collect();
    }

    /// Test hook: re-issue IDLE this often instead of every 20 minutes. Applies to
    /// connections made after the call.
    #[doc(hidden)]
    pub fn set_idle_renew(&self, every: std::time::Duration) {
        *self.shared.idle_renew.lock().unwrap_or_else(|e| e.into_inner()) = every;
    }

    /// Test hook: make the fetch of these (folder path, uid) messages fail as if the
    /// connection broke, and the sync of these folders fail outright. Replaces any earlier
    /// call; empty slices clear it.
    #[doc(hidden)]
    pub fn set_test_failures(&self, fetch: &[(&str, u32)], folders: &[&str]) {
        let mut f = self.shared.test_failures.lock().unwrap_or_else(|e| e.into_inner());
        f.fetch = fetch.iter().map(|(p, u)| (p.to_string(), *u)).collect();
        f.folders = folders.iter().map(|p| p.to_string()).collect();
    }

    // ------------------------------------------------------- snooze and send later

    /// Snoozes messages until `wake_at` (Unix seconds, in the future): they move to their
    /// account's Snoozed folder and come back to the Inbox, unread, at that time (see
    /// [`crate::snooze`]). Returns the folders whose contents changed.
    pub fn snooze(&self, ids: &[i64], wake_at: i64) -> Result<Vec<i64>> {
        let now = self.clock.now();
        let folders = self.with_store(|s| snooze::snooze_messages(s, ids, wake_at, now))?;
        self.nudge_sync_of(&folders);
        Ok(folders)
    }

    /// Brings snoozed messages back to the Inbox now. Returns the folders whose contents
    /// changed.
    pub fn unsnooze(&self, ids: &[i64]) -> Result<Vec<i64>> {
        let folders = self.with_store(|s| snooze::unsnooze_messages(s, ids))?;
        self.nudge_sync_of(&folders);
        Ok(folders)
    }

    /// Snoozed messages and ones lately back from snooze (by local message id).
    pub fn snoozes(&self) -> Result<Vec<Snooze>> {
        let now = self.clock.now();
        self.with_store(|s| snooze::list_snoozes(s, now))
    }

    /// Send Later: builds the message as [`Engine::send`] would and puts it in the Outbox to
    /// go at `send_at` (Unix seconds; a time already past sends it at once). If the draft
    /// was opened from a saved draft, that draft is removed, as by Send. Emits
    /// `OutboxChanged`.
    pub async fn schedule_send(&self, draft: Draft, send_at: i64) -> Result<OutboxItem> {
        let (account, from, extra, originals) = self.outgoing(&draft).await?;
        let originals: Vec<&[u8]> = originals.iter().map(Vec::as_slice).collect();
        let now = self.clock.now();
        let id = self.with_store(|s| outbox::schedule(s, &draft, &from, &extra, &originals, send_at, now))?;
        if let Some(draft_id) = draft.draft_message_id {
            match self.with_store(|s| expunge_local(s, draft_id)) {
                Ok(Some(folder_id)) => self.shared.emit(EngineEvent::MessagesChanged { folder_ids: vec![folder_id] }),
                Ok(None) => {}
                Err(e) => log::warn!("send later: couldn't remove draft {draft_id}: {e}"),
            }
            self.request_sync(Some(account.id), false);
        }
        self.shared.emit(EngineEvent::OutboxChanged);
        self.outbox_poke.notify_one();
        self.with_store(|s| s.outbox_item(id))
    }

    /// Everything in the Outbox, soonest first.
    pub fn outbox(&self) -> Result<Vec<OutboxItem>> {
        self.with_store(|s| s.list_outbox())
    }

    /// Sends a scheduled message now (a failed or unconfirmed one too: the user's call).
    /// Refused while it's being sent.
    pub fn send_scheduled_now(&self, id: i64) -> Result<()> {
        let now = self.clock.now();
        self.with_store(|s| s.reschedule_outbox(id, now))?;
        self.shared.emit(EngineEvent::OutboxChanged);
        self.outbox_poke.notify_one();
        Ok(())
    }

    /// Takes a message out of the Outbox without sending it. Refused while it's being sent.
    pub fn cancel_scheduled(&self, id: i64) -> Result<()> {
        self.with_store(|s| s.take_outbox(id))?;
        self.shared.emit(EngineEvent::OutboxChanged);
        Ok(())
    }

    /// Takes a message out of the Outbox and makes it a draft again (Bcc and attachments
    /// kept), saved to the account's Drafts like any draft. Returns the draft's local id, for
    /// the composer (`ComposeContext::EditDraft`). Refused while it's being sent.
    pub fn edit_scheduled(&self, id: i64) -> Result<i64> {
        let now = self.clock.now();
        let (draft_id, drafts_id, account_id) = self.with_store(|s| {
            s.transaction(|s| {
                let row = s.take_outbox(id)?;
                let drafts = crate::ops::role_folder(s, row.account_id, FolderRole::Drafts, "Drafts")?;
                crate::ops::queue_draft(s, row.account_id, row.draft_raw.clone())?;
                let parsed = mime::parse(&row.draft_raw);
                let draft_id = s.upsert_message(&NewMessage {
                    account_id: row.account_id,
                    folder_id: drafts.id,
                    uid: None,
                    is_read: true,
                    is_flagged: false,
                    is_draft: true,
                    is_answered: false,
                    size: u32::try_from(row.draft_raw.len()).unwrap_or(u32::MAX),
                    internal_date: now,
                    parsed,
                    raw: row.draft_raw,
                })?;
                Ok((draft_id, drafts.id, row.account_id))
            })
        })?;
        self.shared.emit(EngineEvent::FoldersChanged { account_id });
        self.shared.emit(EngineEvent::MessagesChanged { folder_ids: vec![drafts_id] });
        self.shared.emit(EngineEvent::OutboxChanged);
        self.request_sync(Some(account_id), false);
        Ok(draft_id)
    }

    /// Test hook: the scheduler's clock (Unix seconds) for snooze wake-ups and Send Later,
    /// and settings sync's change times (these seconds times 1000).
    #[doc(hidden)]
    pub fn set_clock(&self, now: Arc<dyn Fn() -> i64 + Send + Sync>) {
        self.clock.set(now);
    }

    // ------------------------------------------------------------- settings sync

    /// Runs one settings-sync pass now (see [`crate::settings_sync::run`]) and emits its
    /// status as [`EngineEvent::SettingsSync`]. Network and server problems are in the
    /// report's status, never an error; an error means the local database or keychain failed.
    pub async fn sync_settings_now(&self, api: &dyn SyncApi) -> Result<SyncReport> {
        let report = settings_run::run_once(self, api).await?;
        self.shared.emit(EngineEvent::SettingsSync { status: report.status.clone() });
        Ok(report)
    }

    /// Makes a new sync space and signs this device in ([`SyncSpace::create`]), once any
    /// running pass has finished: a pass must never write its state over a new sign-in.
    pub async fn settings_sync_create(
        &self,
        api: &dyn SyncApi,
        email: &str,
        passphrase: &str,
        device_label: &str,
        licence_key: &str,
    ) -> Result<SetupResult> {
        let _pass = self.settings_pass.lock().await;
        SyncSpace::create(api, &self.store(), &self.secrets(), email, passphrase, device_label, licence_key).await
    }

    /// Signs this device in to the sync space for `email` ([`SyncSpace::sign_in`]), once any
    /// running pass has finished.
    pub async fn settings_sync_sign_in(&self, api: &dyn SyncApi, email: &str, passphrase: &str, device_label: &str) -> Result<()> {
        let _pass = self.settings_pass.lock().await;
        SyncSpace::sign_in(api, &self.store(), &self.secrets(), email, passphrase, device_label).await
    }

    /// Sets a new passphrase with the recovery key and signs this device in
    /// ([`SyncSpace::recover`]), once any running pass has finished.
    pub async fn settings_sync_recover(
        &self,
        api: &dyn SyncApi,
        email: &str,
        recovery_text: &str,
        new_passphrase: &str,
        device_label: &str,
    ) -> Result<()> {
        let _pass = self.settings_pass.lock().await;
        SyncSpace::recover(api, &self.store(), &self.secrets(), email, recovery_text, new_passphrase, device_label).await
    }

    /// Signs this device out of settings sync ([`SyncSpace::sign_out`]) once any running pass
    /// has finished, so none writes its state back afterwards.
    pub async fn settings_sync_sign_out(&self) -> Result<()> {
        let _pass = self.settings_pass.lock().await;
        SyncSpace::sign_out(&self.store(), &self.secrets())
    }

    /// Deletes the sync space and signs out ([`SyncSpace::delete_space`]), once any running
    /// pass has finished.
    pub async fn settings_sync_delete_space(&self, api: &dyn SyncApi) -> Result<()> {
        let _pass = self.settings_pass.lock().await;
        SyncSpace::delete_space(api, &self.store(), &self.secrets()).await
    }

    /// Says something settings sync carries has changed. The store already does this for
    /// its own writes; this is for changes it can't see.
    pub fn settings_changed(&self) {
        self.settings_notify.notify_one();
    }

    /// Notified (one stored permit, so none is missed) whenever something settings sync
    /// carries changes here: what a background sync loop waits on.
    pub fn settings_changes(&self) -> Arc<tokio::sync::Notify> {
        self.settings_notify.clone()
    }

    /// Ticks or unticks an account for settings sync. `kind` is
    /// [`crate::store::settings_sync::KIND_MAIL`] or `KIND_DAV`. Ticking one also lifts an
    /// exclusion on it and makes the next pass pull everything again, so changes made
    /// elsewhere while it was unticked arrive. Waits for a running pass to finish.
    pub async fn set_account_synced(&self, kind: &str, local_id: i64, synced: bool) -> Result<()> {
        if kind != KIND_MAIL && kind != KIND_DAV {
            return Err(Error::Invalid(format!("unknown account kind {kind}")));
        }
        let _pass = self.settings_pass.lock().await;
        self.with_store(|s| {
            if kind == KIND_MAIL {
                s.get_account(local_id)?;
            } else {
                s.get_dav_account(local_id)?;
            }
            s.set_sync_account(kind, local_id, synced)
        })?;
        if synced {
            settings_run::after_ticked(self, kind, local_id)?;
        }
        Ok(())
    }

    /// The items kept out of settings sync on this machine, as `(item id, label)`.
    pub fn exclusions(&self) -> Result<Vec<(String, String)>> {
        self.with_store(|s| s.sync_exclusions())
    }

    /// Lets an excluded item sync again. The next pass pulls everything again, so an account
    /// removed from this computer only comes back. Waits for a running pass to finish.
    pub async fn clear_exclusion(&self, item_id: &str) -> Result<()> {
        let _pass = self.settings_pass.lock().await;
        self.with_store(|s| {
            s.remove_sync_exclusion(item_id)?;
            s.delete_setting(SYNC_MAX_SEQ)
        })?;
        self.settings_changed();
        Ok(())
    }

    /// Removes a mail account here, and with settings sync on either keeps it off this
    /// computer only or removes it from every computer (pushed by the next pass, which waits
    /// while offline). With sync paused on this computer it is always this computer only; never
    /// signed in to sync, both are a plain removal. Waits for a running settings
    /// pass to finish, so the two never interleave. The removal is a heavy delete, so it runs
    /// with the runtime's other tasks moved off this thread ([`off_worker`]).
    pub async fn remove_account_synced(&self, id: i64, scope: RemoveScope) -> Result<()> {
        let _pass = self.settings_pass.lock().await;
        off_worker(|| {
            settings_run::before_removal(self, KIND_MAIL, id, scope)?;
            self.remove_account_here(id)
        })?;
        self.settings_changed();
        Ok(())
    }

    /// [`Engine::remove_account_synced`] for a Nextcloud account.
    pub async fn remove_dav_account_synced(&self, id: i64, scope: RemoveScope) -> Result<()> {
        let _pass = self.settings_pass.lock().await;
        off_worker(|| {
            settings_run::before_removal(self, KIND_DAV, id, scope)?;
            self.remove_dav_account_here(id)
        })?;
        self.settings_changed();
        Ok(())
    }

    /// Held for a whole settings-sync pass.
    pub(crate) fn settings_pass(&self) -> &tokio::sync::Mutex<()> {
        &self.settings_pass
    }

    /// The secret store (keychain or sealed file) this engine uses.
    pub fn secrets(&self) -> Arc<dyn SecretStore> {
        self.shared.secrets.clone()
    }

    /// Now in Unix milliseconds, from the engine's clock.
    pub(crate) fn now_ms(&self) -> i64 {
        self.clock.now_ms()
    }

    /// A mail account settings sync added: start syncing it and tell the UI.
    pub(crate) fn mail_account_added(&self, id: i64) {
        if self.started.load(std::sync::atomic::Ordering::SeqCst) {
            if let Err(e) = self.spawn_account(id) {
                log::error!("engine: can't start sync for account {id}: {e}");
            }
        }
        self.shared.emit(EngineEvent::FoldersChanged { account_id: id });
    }

    /// A mail account settings sync changed: restart its sync if how it connects changed.
    pub(crate) fn mail_account_changed(&self, id: i64, restart: bool) {
        if restart && self.lock_tasks().contains_key(&id) {
            if let Err(e) = self.spawn_account(id) {
                log::error!("engine: can't restart sync for account {id}: {e}");
            }
        }
        self.shared.emit(EngineEvent::FoldersChanged { account_id: id });
    }

    /// A Nextcloud account settings sync added: start syncing it and tell the UI.
    pub(crate) fn dav_account_added(&self, id: i64) {
        if self.started.load(std::sync::atomic::Ordering::SeqCst) {
            if let Err(e) = self.spawn_dav_account(id) {
                log::error!("engine: can't start sync for Nextcloud account {id}: {e}");
            }
        }
        self.dav.emit(DavEvent::CollectionListChanged { dav_account_id: id });
    }

    /// A Nextcloud account settings sync changed: restart its sync if its password or
    /// certificate choice changed.
    pub(crate) fn dav_account_changed(&self, id: i64, restart: bool) {
        if restart && self.lock_dav_tasks().contains_key(&id) {
            if let Err(e) = self.spawn_dav_account(id) {
                log::error!("engine: can't restart sync for Nextcloud account {id}: {e}");
            }
        }
        self.dav.emit(DavEvent::CollectionListChanged { dav_account_id: id });
    }

    // ------------------------------------------------------------- private

    /// The account a draft goes from, its From address, the attachments it carries over
    /// from stored messages (name, MIME type, bytes; fetched from the server if sync kept
    /// only a skeleton of the message), and the originals its quoted `cid:` pictures may
    /// come from ([`Engine::draft_originals`]), for [`mime::build_with_originals`].
    #[allow(clippy::type_complexity)]
    async fn outgoing(
        &self,
        draft: &Draft,
    ) -> Result<(Account, Address, Vec<(String, String, Vec<u8>)>, Vec<Vec<u8>>)> {
        let account = self.with_store(|s| s.get_account(draft.account_id))?;
        let mut extra: Vec<(String, String, Vec<u8>)> = Vec::new();
        for (message_id, index) in &draft.forwarded_attachments {
            let (info, data) = self.attachment(*message_id, *index).await?;
            extra.push((info.filename, info.mime_type, data));
        }
        let from = Address {
            name: Some(account.display_name.trim().to_string()).filter(|n| !n.is_empty()),
            email: account.email.trim().to_string(),
        };
        let originals = self.draft_originals(draft).await?;
        Ok((account, from, extra, originals))
    }

    /// Asks the accounts owning these folders to replay and sync (no restart after a
    /// sign-in failure).
    fn nudge_sync_of(&self, folder_ids: &[i64]) {
        let mut accounts: Vec<i64> = Vec::new();
        for id in folder_ids {
            if let Ok(f) = self.with_store(|s| s.get_folder(*id)) {
                if !accounts.contains(&f.account_id) {
                    accounts.push(f.account_id);
                }
            }
        }
        for a in accounts {
            self.request_sync(Some(a), false);
        }
    }

    /// Asks an account's task to replay and sync (no restart after a sign-in failure), for
    /// background tasks that only know the account's id.
    fn nudger(&self) -> Arc<dyn Fn(i64) + Send + Sync> {
        let tasks = self.tasks.clone();
        Arc::new(move |account_id| {
            if let Some(t) = tasks.lock().unwrap_or_else(|e| e.into_inner()).get(&account_id) {
                let _ = t.cmds.send(Command::Sync { explicit: false });
            }
        })
    }

    /// Starts the snooze and Send Later scheduler (see [`crate::outbox`]), and sends the
    /// meeting mail a previous run left unsent ([`crate::meeting_mail`]).
    fn spawn_scheduler(&self) -> Result<()> {
        let runtime = self.runtime()?;
        let nudge = self.nudger();
        let mut handles = self.scheduler.lock().unwrap_or_else(|e| e.into_inner());
        for h in handles.drain(..) {
            h.abort();
        }
        handles.push(runtime.spawn(outbox::run_snoozes(self.shared.clone(), self.clock.clone())));
        handles.push(runtime.spawn(outbox::run(self.shared.clone(), self.clock.clone(), self.outbox_poke.clone(), nudge.clone())));
        handles.push(runtime.spawn(crate::meeting_mail::run_at_start(self.shared.clone(), nudge)));
        let seen = crate::external::starting_version(&self.shared);
        handles.push(runtime.spawn(crate::external::run(self.shared.clone(), self.dav.clone(), seen)));
        Ok(())
    }

    /// SMTP to `recipients`, then a copy into the Sent folder (a failure there is reported
    /// as `ActionFailed`, not returned: the message has gone).
    async fn deliver(&self, account: &Account, from_email: &str, recipients: &[String], raw: &[u8]) -> Result<()> {
        self.shared.send_smtp(account, from_email, recipients, raw, &|| Ok(())).await?;

        if let Err(e) = sync::append_sent(&self.shared, account, raw).await {
            log::warn!("send: couldn't save the Sent copy: {e}");
            self.shared.emit(EngineEvent::ActionFailed {
                account_id: account.id,
                message: format!("Your message was sent, but a copy couldn't be saved to Sent: {e}"),
            });
        }
        Ok(())
    }

    pub(crate) fn with_store<T>(&self, f: impl FnOnce(&Store) -> Result<T>) -> Result<T> {
        self.shared.with_store(f)
    }

    /// Lets the account's sync task pick up a folder change (its folder list is stale).
    fn sync_after_folder_change(&self, folder_id: i64) {
        if let Ok(f) = self.with_store(|s| s.get_folder(folder_id)) {
            self.request_sync(Some(f.account_id), false);
        }
    }

    /// Sends a sync request to one account's task (or all). Only an `explicit` one restarts
    /// an account stopped by a sign-in failure; the engine's own follow-up syncs (after a
    /// send or a folder change) aren't.
    fn request_sync(&self, account_id: Option<i64>, explicit: bool) {
        for (id, task) in self.lock_tasks().iter() {
            if account_id.is_none_or(|a| a == *id) {
                let _ = task.cmds.send(Command::Sync { explicit });
            }
        }
    }

    fn lock_tasks(&self) -> std::sync::MutexGuard<'_, HashMap<i64, AccountTask>> {
        self.tasks.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn lock_dav_tasks(&self) -> std::sync::MutexGuard<'_, HashMap<i64, DavTask>> {
        self.dav_tasks.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn request_dav_sync(&self, dav_account_id: Option<i64>, explicit: bool) {
        for (id, task) in self.lock_dav_tasks().iter() {
            if dav_account_id.is_none_or(|a| a == *id) {
                let _ = task.cmds.send(DavCommand::Sync { explicit });
            }
        }
    }

    fn spawn_dav_account(&self, id: i64) -> Result<()> {
        let runtime = self.runtime()?;
        let (tx, rx) = mpsc::unbounded_channel();
        let handle = runtime.spawn(dav_sync::run_account(self.dav.clone(), id, rx));
        if let Some(old) = self.lock_dav_tasks().insert(id, DavTask { cmds: tx, handle }) {
            old.handle.abort();
        }
        Ok(())
    }

    /// The runtime to spawn sync tasks on: the caller's, else the one the engine was created
    /// in, else a small one of the engine's own.
    fn runtime(&self) -> Result<tokio::runtime::Handle> {
        if let Ok(h) = tokio::runtime::Handle::try_current() {
            return Ok(h);
        }
        if let Some(h) = &self.runtime {
            return Ok(h.clone());
        }
        let mut own = self.own_runtime.lock().unwrap_or_else(|e| e.into_inner());
        if own.is_none() {
            *own = Some(
                tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(2)
                    .thread_name("otherlook-sync")
                    .enable_all()
                    .build()?,
            );
        }
        Ok(own.as_ref().map(|r| r.handle().clone()).expect("runtime just created"))
    }

    fn spawn_account(&self, account_id: i64) -> Result<()> {
        let runtime = self.runtime()?;
        let (tx, rx) = mpsc::unbounded_channel();
        let handle = runtime.spawn(sync::run_account(self.shared.clone(), account_id, rx));
        if let Some(old) = self.lock_tasks().insert(account_id, AccountTask { cmds: tx, handle }) {
            old.handle.abort();
        }
        Ok(())
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.shutdown();
        if let Some(rt) = self.own_runtime.lock().unwrap_or_else(|e| e.into_inner()).take() {
            rt.shutdown_background();
        }
    }
}

/// Compile-time checks: the engine can live in Tauri state and its futures can run in
/// Tauri async commands.
#[allow(dead_code)]
fn _engine_is_send_and_sync(e: &Engine, d: Draft, i: AccountInput) {
    fn send_sync<T: Send + Sync>() {}
    fn send<T: Send>(_: &T) {}
    send_sync::<Engine>();
    send(&e.send(d));
    send(&e.add_account(i.clone(), String::new()));
    send(&e.test_account(&i, ""));
    send(&e.add_account_with(i.clone(), String::new(), None));
    send(&e.test_account_with(&i, "", None));
    let out = OutgoingInput {
        smtp_host: String::new(),
        smtp_port: 0,
        smtp_security: Security::Tls,
        smtp_auth: SmtpAuth::None,
        smtp_username: String::new(),
    };
    send(&e.update_outgoing(1, out, None));
    send(&e.attachment(1, 0));
    send(&e.message_source(1));
    send(&e.download_message(1));
    send(&e.create_folder(1, None, ""));
    send(&e.rename_folder(1, ""));
    send(&e.delete_folder(1));
    send(&e.respond_invitation(1, AttendeeStatus::Accepted, None, true));
    send(&e.cancel_meeting(1, None, EditScope::Series, true));
    let di = DavAccountInput {
        name: String::new(),
        server_url: String::new(),
        username: String::new(),
        accept_invalid_certs: false,
    };
    send(&e.test_dav_account(&di, ""));
    send(&e.add_dav_account(di, String::new()));
    send(&e.start_login_flow(""));
    send(&e.start_login_flow_with("", true));
    let open: OpenUrl = Arc::new(|_| Ok(()));
    send(&e.add_oauth_account(i.clone(), OAuthProvider::Microsoft, open.clone()));
    send(&e.reauthorize_account(1, open));
    let flow = LoginFlow { login_url: String::new(), poll_token: String::new(), poll_endpoint: String::new(), accept_invalid_certs: false };
    send(&e.poll_login_flow(&flow));
}

/// A DAV failure as the engine's error: `Error::Dav` with the plain-English message.
fn dav_error(e: NetError) -> Error {
    match e {
        NetError::Store(e) => e,
        other => Error::Dav(other.message()),
    }
}

fn validate_dav(input: &DavAccountInput, password: &str) -> Result<()> {
    if input.server_url.trim().is_empty() {
        return Err(Error::Invalid("Enter the Nextcloud server address".into()));
    }
    if input.username.trim().is_empty() {
        return Err(Error::Invalid("Enter the user name".into()));
    }
    if password.is_empty() {
        return Err(Error::Invalid("Enter the app password".into()));
    }
    Ok(())
}

/// Removes a message locally and queues it to be expunged on the server (no Trash).
/// Returns the folder it was in, or `None` if it no longer exists.
fn expunge_local(s: &Store, id: i64) -> Result<Option<i64>> {
    s.transaction(|s| {
        let folder_id = match s.get_message(id) {
            Ok(m) => m.summary.folder_id,
            Err(Error::NotFound(_)) => return Ok(None),
            Err(e) => return Err(e),
        };
        let targets = s.targets(&[id])?;
        s.delete_local(&[id])?;
        for (account_id, folder_path, target) in targets {
            s.enqueue(&Action::Expunge { account_id, folder_path, targets: vec![target] })?;
        }
        Ok(Some(folder_id))
    })
}

fn validate(input: &AccountInput) -> Result<()> {
    if input.email.trim().is_empty() || !input.email.contains('@') {
        return Err(Error::Invalid("Enter the account's email address".into()));
    }
    if input.imap_host.trim().is_empty() {
        return Err(Error::Invalid("Enter the incoming (IMAP) server".into()));
    }
    if input.smtp_host.trim().is_empty() {
        return Err(Error::Invalid("Enter the outgoing (SMTP) server".into()));
    }
    if input.imap_port == 0 || input.smtp_port == 0 {
        return Err(Error::Invalid("Enter the server port".into()));
    }
    if input.smtp_auth == SmtpAuth::Separate && input.smtp_username.trim().is_empty() {
        return Err(Error::Invalid(NEED_SMTP_USERNAME.into()));
    }
    Ok(())
}

/// Asked for when the outgoing server signs in on its own and no password is at hand.
const NEED_SMTP_PASSWORD: &str = "Enter the outgoing server password";
const NEED_SMTP_USERNAME: &str = "Enter the outgoing server user name";

/// Asked for when a saved password would go to a different outgoing server than before.
const SMTP_SERVER_CHANGED: &str = "The outgoing server changed, so enter its password again.";
const CONFIRM_INCOMING_PASSWORD: &str = "Enter this account's password to use it with the new outgoing server.";

/// The account's incoming server refused the password typed to confirm a new outgoing server.
const WRONG_INCOMING_PASSWORD: &str =
    "The incoming server didn't accept that password. Enter this account's password to use it with the new outgoing server.";

// A webview can ask for any outgoing server, so a saved password is only sent, untyped, to
// a server it already goes to. That is judged by where the credential is used now, not by
// the editable settings alone, so the settings can't be walked somewhere new one harmless
// step at a time (to "no sign-in" on another host, then back to the incoming login "on the
// same server"). Hosts compare trimmed and ignoring ASCII case; the port may change.
// Turning encryption off counts as a new server unless the matched one is already plain.

fn same_host(a: &str, b: &str) -> bool {
    a.trim().eq_ignore_ascii_case(b.trim())
}

/// `security` doesn't send in the clear what `now` encrypts.
fn not_downgraded(security: Security, now: Security) -> bool {
    security != Security::None || now == Security::None
}

/// The account's own password may go to `out` without being confirmed: its incoming server,
/// or the outgoing server it already sends through with the incoming login.
fn incoming_password_reusable(account: &Account, out: &OutgoingInput) -> bool {
    let incoming = same_host(&out.smtp_host, &account.imap_host) && not_downgraded(out.smtp_security, account.imap_security);
    let outgoing = account.smtp_auth == SmtpAuth::SameAsIncoming
        && same_host(&out.smtp_host, &account.smtp_host)
        && not_downgraded(out.smtp_security, account.smtp_security);
    incoming || outgoing
}

/// The saved outgoing password may go to `out` without being typed again: only the outgoing
/// server that signs in with it now.
fn smtp_password_reusable(account: &Account, out: &OutgoingInput) -> bool {
    account.smtp_auth == SmtpAuth::Separate
        && same_host(&out.smtp_host, &account.smtp_host)
        && not_downgraded(out.smtp_security, account.smtp_security)
}

fn validate_outgoing(out: &OutgoingInput) -> Result<()> {
    if out.smtp_host.trim().is_empty() {
        return Err(Error::Invalid("Enter the outgoing (SMTP) server".into()));
    }
    if out.smtp_port == 0 {
        return Err(Error::Invalid("Enter the server port".into()));
    }
    if out.smtp_auth == SmtpAuth::Separate && out.smtp_username.trim().is_empty() {
        return Err(Error::Invalid(NEED_SMTP_USERNAME.into()));
    }
    Ok(())
}

/// What a connection test signs in to the outgoing server with: the incoming credential,
/// the outgoing server's own password (which must be given), or nothing.
fn outgoing_credential(auth: SmtpAuth, incoming: &Credential, smtp_password: Option<&str>) -> Result<Credential> {
    match auth {
        SmtpAuth::SameAsIncoming => Ok(incoming.clone()),
        SmtpAuth::Separate => match smtp_password.filter(|p| !p.is_empty()) {
            Some(p) => Ok(Credential::Password(p.to_string())),
            None => Err(Error::Invalid(NEED_SMTP_PASSWORD.into())),
        },
        SmtpAuth::None => Ok(Credential::Password(String::new())),
    }
}

/// The settings of a saved account, as entered.
fn input_of(a: &Account) -> AccountInput {
    AccountInput {
        name: a.name.clone(),
        email: a.email.clone(),
        display_name: a.display_name.clone(),
        username: a.username.clone(),
        imap_host: a.imap_host.clone(),
        imap_port: a.imap_port,
        imap_security: a.imap_security,
        smtp_host: a.smtp_host.clone(),
        smtp_port: a.smtp_port,
        smtp_security: a.smtp_security,
        smtp_auth: a.smtp_auth,
        smtp_username: a.smtp_username.clone(),
        accept_invalid_certs: a.accept_invalid_certs,
        color: a.color.clone(),
    }
}

/// A mail server refusing a token the provider just issued: the sign-in worked, but the
/// mailbox (or the organisation) doesn't let mail apps in.
fn signed_in_but(provider: OAuthProvider, e: Error) -> Error {
    match e {
        Error::Imap(m) | Error::Smtp(m) if m.contains("authentication failed") => Error::Invalid(format!(
            "You signed in with {}, but the mail server didn't accept it ({m}). Your organisation may \
             not allow IMAP or SMTP for your mailbox, or may need to approve OtherLook first.",
            oauth::provider_name(provider)
        )),
        other => other,
    }
}

// ---- Thunderbird import

#[cfg(not(target_os = "android"))]
impl Engine {
    /// Lists what can be imported from a Thunderbird profile. Blocking (reads files and
    /// derives the primary password key), so call it from a blocking thread.
    /// After a wrong primary password, the next one (for any profile) isn't tried until a
    /// wait has passed (`wait_secs` on the scan says how long).
    pub fn scan_thunderbird(&self, profile: &Path, primary_password: Option<&str>) -> Result<TbScan> {
        let ctx = self.with_store(tb::Context::read)?;
        Ok(tb::scan_profile(&ctx, &self.tb_unlock, profile, primary_password)?.scan)
    }

    /// Sets the clock the primary password waits are timed by.
    #[cfg(test)]
    pub(crate) fn set_tb_unlock_clock(&mut self, now: crate::import::thunderbird::throttle::Now) {
        self.tb_unlock = Arc::new(crate::import::thunderbird::UnlockThrottle::with_clock(now));
    }

    /// Adds the Thunderbird account `key` as an OtherLook account, with its saved password
    /// (or `password`, if given) or by signing in, then brings its signature across. An
    /// outgoing server that signs in on its own keeps doing so, with Thunderbird's saved
    /// password for it (or `smtp_password`, if given). The account is only saved once its
    /// connection test passes; a signature that can't be saved doesn't fail the import.
    pub async fn import_thunderbird_account(
        &self,
        profile: &Path,
        primary_password: Option<&str>,
        key: &str,
        password: Option<String>,
        smtp_password: Option<String>,
        open: OpenUrl,
    ) -> Result<Account> {
        let scanned = self.read_thunderbird(profile, primary_password).await?;
        let picked = tb::pick_for_import(&scanned, key, password, smtp_password)?;
        let input = picked.account.input;
        let account = match (picked.account.oauth, picked.password) {
            (Some(provider), _) => self.add_oauth_account(input, provider, open).await?,
            (None, Some(password)) => self.add_account_with(input, password, picked.smtp_password).await?,
            (None, None) => return Err(Error::Invalid(format!("Enter the password for {}.", input.email))),
        };
        if let Err(e) = self.with_store(|s| tb::save_signature(s, &scanned.prefs, key, &account)) {
            log::warn!("Thunderbird import: couldn't bring the signature across for account {}: {e}", account.id);
        }
        Ok(account)
    }

    /// For a Thunderbird account already in OtherLook: changes that account's outgoing
    /// server settings (server, port, encryption and sign-in) to Thunderbird's, bringing the
    /// outgoing password across too (or `smtp_password`, if given). Nothing else about the
    /// account changes: not its incoming server, password or mail. Tested first; on failure
    /// nothing changes. See [`Engine::update_outgoing`].
    pub async fn repair_thunderbird_outgoing(
        &self,
        profile: &Path,
        primary_password: Option<&str>,
        key: &str,
        smtp_password: Option<String>,
    ) -> Result<Account> {
        let scanned = self.read_thunderbird(profile, primary_password).await?;
        let (account_id, out, smtp_password) = tb::pick_for_repair(&scanned, key, smtp_password)?;
        self.update_outgoing(account_id, out, smtp_password).await
    }

    /// Scans the profile off the async threads. Refused while a wrong primary password's
    /// wait runs, as the scan would be.
    async fn read_thunderbird(&self, profile: &Path, primary_password: Option<&str>) -> Result<tb::Scanned> {
        let ctx = self.with_store(tb::Context::read)?;
        let throttle = self.tb_unlock.clone();
        let (profile_buf, primary) = (profile.to_path_buf(), primary_password.map(str::to_string));
        let scanned = tokio::task::spawn_blocking(move || tb::scan_profile(&ctx, &throttle, &profile_buf, primary.as_deref()))
            .await
            .map_err(|e| Error::Invalid(format!("Reading the Thunderbird profile failed: {e}")))??;
        match scanned.scan.wait_secs {
            Some(secs) => Err(Error::Invalid(tb::wait_message(secs))),
            None => Ok(scanned),
        }
    }

    /// Saves the Thunderbird account `key`'s signature for OtherLook account `account_id`
    /// (default for new mail, and for replies if Thunderbird had it so). Nothing if it has none.
    pub fn import_thunderbird_signature(&self, profile: &Path, key: &str, account_id: i64) -> Result<()> {
        let (prefs, _) = crate::import::thunderbird::read_accounts(profile)?;
        self.with_store(|s| {
            let account = s.get_account(account_id)?;
            tb::save_signature(s, &prefs, key, &account)
        })
    }
}

/// Runs blocking work from async code without holding up the runtime's other tasks: on a
/// multi-threaded runtime they move to other workers first; on a current-thread one (tests)
/// or none, it just runs.
fn off_worker<T>(f: impl FnOnce() -> T) -> T {
    match tokio::runtime::Handle::try_current() {
        Ok(h) if h.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => tokio::task::block_in_place(f),
        _ => f(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::partial::{self, tests::{big_message, skeleton}};

    // ---- outgoing (SMTP) sign-in

    /// An engine with one password account (incoming password `incoming-pass`) whose
    /// outgoing server is `port` on this machine, signing in as `auth` says.
    fn outgoing_engine(port: u16, auth: SmtpAuth, smtp_username: &str) -> (Engine, Arc<crate::MemorySecrets>, Account, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let secrets = Arc::new(crate::MemorySecrets::new());
        let engine = Engine::new(&dir.path().join("t.db"), secrets.clone()).unwrap();
        let mut input = crate::store::tests::account_input("sam@example.org");
        input.smtp_host = "127.0.0.1".into();
        input.smtp_port = port;
        input.smtp_security = Security::None;
        input.smtp_auth = auth;
        input.smtp_username = smtp_username.into();
        let account = engine.with_store(|s| s.insert_account(&input)).unwrap();
        secrets.set(account.id, "incoming-pass").unwrap();
        (engine, secrets, account, dir)
    }

    async fn send_sample(engine: &Engine, account: &Account) -> Result<()> {
        let raw = b"From: sam@example.org\r\nTo: alex@example.com\r\nSubject: Sample\r\n\r\nSample text\r\n";
        let to = ["alex@example.com".to_string()];
        engine.shared.send_smtp(account, "sam@example.org", &to, raw, &|| Ok(())).await
    }

    fn login(user: &str, pass: &str, ok: bool) -> smtp::fake::Login {
        (user.to_string(), pass.to_string(), ok)
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn engine_outgoing_same_as_incoming_signs_in_with_the_incoming_login() {
        let server = smtp::fake::start(Some(("sam@example.org", "incoming-pass"))).await;
        let (engine, _secrets, account, _dir) = outgoing_engine(server.port, SmtpAuth::SameAsIncoming, "");
        send_sample(&engine, &account).await.unwrap();
        assert_eq!(server.logins(), [login("sam@example.org", "incoming-pass", true)]);
        assert_eq!(server.sent().len(), 1);
    }

    /// The reported failure: a relay that wants its own user name refuses the incoming one;
    /// with a separate outgoing sign-in, sending works.
    #[tokio::test(flavor = "multi_thread")]
    async fn engine_outgoing_separate_login_signs_in_as_its_own_user() {
        let server = smtp::fake::start(Some(("relay", "sample-api-key"))).await;
        let (engine, secrets, account, _dir) = outgoing_engine(server.port, SmtpAuth::SameAsIncoming, "");
        let err = send_sample(&engine, &account).await.unwrap_err().to_string();
        assert!(err.contains("authentication failed"), "{err}");

        let (engine, secrets2, account, _dir2) = outgoing_engine(server.port, SmtpAuth::Separate, "relay");
        drop(secrets);
        secrets2.set_smtp(account.id, "sample-api-key").unwrap();
        send_sample(&engine, &account).await.unwrap();
        assert_eq!(
            server.logins(),
            [login("sam@example.org", "incoming-pass", false), login("relay", "sample-api-key", true)]
        );
        assert_eq!(server.sent().len(), 1);
        assert_eq!(secrets2.get(account.id).unwrap(), "incoming-pass", "the incoming password is untouched");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn engine_outgoing_separate_without_a_saved_password_says_so() {
        let server = smtp::fake::start(Some(("relay", "sample-api-key"))).await;
        let (engine, _secrets, account, _dir) = outgoing_engine(server.port, SmtpAuth::Separate, "relay");
        let err = send_sample(&engine, &account).await.unwrap_err().to_string();
        assert!(err.contains("outgoing server"), "{err}");
        assert!(server.logins().is_empty(), "never signs in with the incoming password instead");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn engine_outgoing_no_sign_in_sends_without_auth() {
        let server = smtp::fake::start(None).await;
        let (engine, _secrets, account, _dir) = outgoing_engine(server.port, SmtpAuth::None, "");
        send_sample(&engine, &account).await.unwrap();
        assert!(server.logins().is_empty());
        assert_eq!(server.sent().len(), 1);
        assert!(!server.sent()[0].1, "sent without signing in");
    }

    fn relay_out(port: u16) -> OutgoingInput {
        OutgoingInput {
            smtp_host: "127.0.0.1".into(),
            smtp_port: port,
            smtp_security: Security::None,
            smtp_auth: SmtpAuth::Separate,
            smtp_username: "relay".into(),
        }
    }

    /// Changing the outgoing server touches nothing else: not the incoming server, its
    /// password, the folders or the mail. A refused test changes nothing at all.
    #[tokio::test(flavor = "multi_thread")]
    async fn engine_update_outgoing_changes_only_the_outgoing_server() {
        let server = smtp::fake::start(Some(("relay", "sample-api-key"))).await;
        let (engine, secrets, before, _dir) = outgoing_engine(1, SmtpAuth::SameAsIncoming, "");
        let message = engine
            .with_store(|s| {
                let inbox = s.upsert_folder(before.id, "INBOX", "Inbox", Some("/"), Some(FolderRole::Inbox))?;
                let m = crate::store::tests::msg(before.id, inbox, Some(1), "m1@example.org", ("Alex Example", "alex@example.com"), "Sample", "text", 10);
                s.upsert_message(&m)
            })
            .unwrap();

        let err = engine.update_outgoing(before.id, relay_out(server.port), Some("wrong".into())).await.unwrap_err();
        assert!(err.to_string().contains("authentication failed"), "{err}");
        let same = engine.with_store(|s| s.get_account(before.id)).unwrap();
        assert_eq!((same.smtp_port, same.smtp_auth), (1, SmtpAuth::SameAsIncoming));
        assert!(secrets.smtp_account_ids().is_empty(), "no password saved for a refused test");

        let err = engine.update_outgoing(before.id, relay_out(server.port), None).await.unwrap_err();
        assert!(err.to_string().contains(NEED_SMTP_PASSWORD), "{err}");

        let after = engine.update_outgoing(before.id, relay_out(server.port), Some("sample-api-key".into())).await.unwrap();
        assert_eq!((after.smtp_host.as_str(), after.smtp_port, after.smtp_security), ("127.0.0.1", server.port, Security::None));
        assert_eq!((after.smtp_auth, after.smtp_username.as_str()), (SmtpAuth::Separate, "relay"));
        assert_eq!(
            (&after.name, &after.email, &after.username, &after.imap_host, after.imap_port, after.imap_security, &after.auth),
            (&before.name, &before.email, &before.username, &before.imap_host, before.imap_port, before.imap_security, &before.auth)
        );
        assert_eq!(engine.with_store(|s| s.get_account(before.id)).unwrap().smtp_username, "relay", "saved");
        assert_eq!(secrets.get(before.id).unwrap(), "incoming-pass");
        assert_eq!(secrets.get_smtp(before.id).unwrap(), "sample-api-key");
        assert!(engine.with_store(|s| s.get_message(message)).is_ok(), "the mail is still there");

        // Changing the server again without retyping keeps the saved password.
        engine.update_outgoing(before.id, relay_out(server.port), None).await.unwrap();
        assert_eq!(server.logins().iter().filter(|l| l.2).count(), 2);

        // Back to the incoming sign-in: the incoming password never went to this server, so
        // that needs the account's password.
        let incoming = smtp::fake::start(Some(("sam@example.org", "incoming-pass"))).await;
        let out = OutgoingInput { smtp_port: incoming.port, smtp_auth: SmtpAuth::SameAsIncoming, ..relay_out(0) };
        let err = engine.update_outgoing(before.id, out, None).await.unwrap_err();
        assert_eq!(err.to_string(), CONFIRM_INCOMING_PASSWORD);
        assert!(incoming.logins().is_empty());
        // No sign-in: the outgoing password goes.
        let open = smtp::fake::start(None).await;
        let out = OutgoingInput { smtp_port: open.port, smtp_auth: SmtpAuth::None, ..relay_out(0) };
        let back = engine.update_outgoing(before.id, out, None).await.unwrap();
        assert_eq!((back.smtp_auth, back.smtp_username.as_str()), (SmtpAuth::None, ""));
        assert!(secrets.smtp_account_ids().is_empty());
    }

    /// Moves the account's outgoing server somewhere else in the store, without a test.
    fn move_outgoing(engine: &Engine, id: i64, host: &str, security: Security, auth: SmtpAuth, user: &str) -> Account {
        let out = OutgoingInput { smtp_host: host.into(), smtp_port: 587, smtp_security: security, smtp_auth: auth, smtp_username: user.into() };
        engine.with_store(|s| s.set_account_outgoing(id, &out)).unwrap()
    }

    fn outgoing_of(a: &Account) -> (String, u16, Security, SmtpAuth, String) {
        (a.smtp_host.clone(), a.smtp_port, a.smtp_security, a.smtp_auth, a.smtp_username.clone())
    }

    fn incoming_out(port: u16) -> OutgoingInput {
        OutgoingInput { smtp_port: port, smtp_auth: SmtpAuth::SameAsIncoming, smtp_username: String::new(), ..relay_out(0) }
    }

    /// A saved account with these servers (not tested).
    fn account_with(imap: (&str, Security), smtp: (&str, Security), auth: SmtpAuth) -> Account {
        let mut input = crate::store::tests::account_input("sam@example.org");
        (input.imap_host, input.imap_security) = (imap.0.into(), imap.1);
        (input.smtp_host, input.smtp_security, input.smtp_auth) = (smtp.0.into(), smtp.1, auth);
        Store::open_in_memory().unwrap().insert_account(&input).unwrap()
    }

    /// Which saved password may go where without being typed again: tied to the server it
    /// already goes to, so changing the settings one step at a time can't move it.
    #[test]
    fn engine_saved_passwords_only_reused_where_they_already_go() {
        let to = |host: &str, security| OutgoingInput {
            smtp_host: host.into(),
            smtp_port: 465,
            smtp_security: security,
            smtp_auth: SmtpAuth::SameAsIncoming,
            smtp_username: String::new(),
        };
        let (imap, smtp) = (("Mail.Example.org", Security::Tls), ("smtp.example.org", Security::StartTls));
        let elsewhere = ["relay.example.test", "smtp.example.org.example.test", "example.org", "smtp.example.or"];

        // Sending with the incoming login: its server (any case and spacing) and the incoming one.
        let same = account_with(imap, smtp, SmtpAuth::SameAsIncoming);
        for host in ["smtp.example.org", " SMTP.example.ORG ", "mail.example.org", "MAIL.EXAMPLE.ORG\t"] {
            assert!(incoming_password_reusable(&same, &to(host, Security::Tls)), "{host:?}");
            assert!(incoming_password_reusable(&same, &to(host, Security::StartTls)), "{host:?}");
            assert!(!incoming_password_reusable(&same, &to(host, Security::None)), "{host:?} unencrypted");
            assert!(!smtp_password_reusable(&same, &to(host, Security::Tls)), "{host:?}: no outgoing password there");
        }
        for host in elsewhere {
            assert!(!incoming_password_reusable(&same, &to(host, Security::Tls)), "{host:?}");
        }

        // Sending without signing in, or with its own login: the incoming password never went
        // to that server, so only the incoming server itself takes it.
        for auth in [SmtpAuth::None, SmtpAuth::Separate] {
            let a = account_with(imap, smtp, auth);
            assert!(!incoming_password_reusable(&a, &to("smtp.example.org", Security::Tls)), "{auth:?}");
            assert!(incoming_password_reusable(&a, &to("mail.example.org", Security::Tls)), "{auth:?}");
        }

        // The outgoing password only where it's used now, with its own login.
        let separate = account_with(imap, smtp, SmtpAuth::Separate);
        assert!(smtp_password_reusable(&separate, &to(" SMTP.example.org", Security::Tls)));
        assert!(!smtp_password_reusable(&separate, &to("smtp.example.org", Security::None)));
        assert!(!smtp_password_reusable(&separate, &to("mail.example.org", Security::Tls)));
        for host in elsewhere {
            assert!(!smtp_password_reusable(&separate, &to(host, Security::Tls)), "{host:?}");
        }
        assert!(!smtp_password_reusable(&account_with(imap, smtp, SmtpAuth::None), &to("smtp.example.org", Security::Tls)));

        // Encryption is judged against the server matched: already plain isn't a downgrade.
        let plain = account_with(("mail.example.org", Security::None), ("smtp.example.org", Security::None), SmtpAuth::Separate);
        assert!(incoming_password_reusable(&plain, &to("mail.example.org", Security::None)));
        assert!(!incoming_password_reusable(&plain, &to("smtp.example.org", Security::None)), "separate login there");
        assert!(smtp_password_reusable(&plain, &to("smtp.example.org", Security::None)));
        let plain_out = account_with(imap, ("smtp.example.org", Security::None), SmtpAuth::SameAsIncoming);
        assert!(incoming_password_reusable(&plain_out, &to("smtp.example.org", Security::None)));
        assert!(!incoming_password_reusable(&plain_out, &to("mail.example.org", Security::None)), "the incoming server is TLS");
    }

    /// The saved outgoing password goes with the same server (on a new port too), without
    /// being typed again.
    #[tokio::test(flavor = "multi_thread")]
    async fn engine_update_outgoing_same_server_reuses_the_saved_password() {
        let server = smtp::fake::start(Some(("relay", "sample-api-key"))).await;
        let (engine, secrets, account, _dir) = outgoing_engine(1, SmtpAuth::Separate, "relay");
        secrets.set_smtp(account.id, "sample-api-key").unwrap();
        let after = engine.update_outgoing(account.id, relay_out(server.port), None).await.unwrap();
        assert_eq!(after.smtp_port, server.port);
        assert_eq!(server.logins(), [login("relay", "sample-api-key", true)]);
        assert_eq!(secrets.get_smtp(account.id).unwrap(), "sample-api-key");
    }

    /// A webview asking to send the saved outgoing password to a new server is refused
    /// before anything connects anywhere, and nothing changes.
    #[tokio::test(flavor = "multi_thread")]
    async fn engine_update_outgoing_new_server_needs_the_password_typed() {
        let (engine, secrets, account, _dir) = outgoing_engine(1, SmtpAuth::Separate, "relay");
        let before = move_outgoing(&engine, account.id, "smtp.example.com", Security::StartTls, SmtpAuth::Separate, "relay");
        secrets.set_smtp(account.id, "sample-api-key").unwrap();
        // Nothing listens on 127.0.0.1:1, so a connection attempt would fail differently.
        let err = engine.update_outgoing(account.id, relay_out(1), None).await.unwrap_err();
        assert_eq!(err.to_string(), SMTP_SERVER_CHANGED);
        let same = engine.with_store(|s| s.get_account(account.id)).unwrap();
        assert_eq!(outgoing_of(&same), outgoing_of(&before));
        assert_eq!(secrets.get_smtp(account.id).unwrap(), "sample-api-key");
        assert_eq!(secrets.get(account.id).unwrap(), "incoming-pass");

        // Typed, it's tested on the new server and saved.
        let server = smtp::fake::start(Some(("relay", "new-api-key"))).await;
        let after = engine.update_outgoing(account.id, relay_out(server.port), Some("new-api-key".into())).await.unwrap();
        assert_eq!(after.smtp_host, "127.0.0.1");
        assert_eq!(server.logins(), [login("relay", "new-api-key", true)]);
        assert_eq!(secrets.get_smtp(account.id).unwrap(), "new-api-key");
    }

    /// An account whose incoming server is a fake one on `localhost` taking `incoming-pass`
    /// (a different host from the fake outgoing servers on 127.0.0.1), sending through
    /// smtp.example.com as `auth` says.
    async fn confirming_engine(auth: SmtpAuth) -> (Engine, Arc<crate::MemorySecrets>, Account, imap::fake::FakeImap, tempfile::TempDir) {
        let imap = imap::fake::start("sam@example.org", "incoming-pass").await;
        let dir = tempfile::tempdir().unwrap();
        let secrets = Arc::new(crate::MemorySecrets::new());
        let engine = Engine::new(&dir.path().join("t.db"), secrets.clone()).unwrap();
        let mut input = crate::store::tests::account_input("sam@example.org");
        (input.imap_host, input.imap_port, input.imap_security) = ("localhost".into(), imap.port, Security::None);
        (input.smtp_host, input.smtp_security, input.smtp_auth) = ("smtp.example.com".into(), Security::StartTls, auth);
        let account = engine.with_store(|s| s.insert_account(&input)).unwrap();
        secrets.set(account.id, "incoming-pass").unwrap();
        (engine, secrets, account, imap, dir)
    }

    /// Sending through a new server with the incoming sign-in means the incoming password
    /// goes there from then on, so the account's password has to be typed, and the
    /// account's own incoming server has to take it: no guessing against the saved one.
    #[tokio::test(flavor = "multi_thread")]
    async fn engine_update_outgoing_new_server_same_as_incoming_confirms_with_the_incoming_server() {
        let server = smtp::fake::start(Some(("sam@example.org", "incoming-pass"))).await;
        let (engine, secrets, account, imap, _dir) = confirming_engine(SmtpAuth::SameAsIncoming).await;

        for typed in [None, Some(String::new())] {
            let err = engine.update_outgoing(account.id, incoming_out(server.port), typed).await.unwrap_err();
            assert_eq!(err.to_string(), CONFIRM_INCOMING_PASSWORD);
        }
        assert!(imap.logins().is_empty(), "nothing to check");

        let err = engine.update_outgoing(account.id, incoming_out(server.port), Some("not-it".into())).await.unwrap_err();
        assert_eq!(err.to_string(), WRONG_INCOMING_PASSWORD);
        assert_eq!(imap.logins(), [("sam@example.org".to_string(), "not-it".to_string(), false)]);
        assert!(server.logins().is_empty(), "the outgoing server never heard from it");
        let same = engine.with_store(|s| s.get_account(account.id)).unwrap();
        assert_eq!(outgoing_of(&same), outgoing_of(&account));
        assert!(secrets.smtp_account_ids().is_empty());

        let after = engine.update_outgoing(account.id, incoming_out(server.port), Some("incoming-pass".into())).await.unwrap();
        assert_eq!((after.smtp_host.as_str(), after.smtp_port), ("127.0.0.1", server.port));
        assert!(imap.logins().last().unwrap().2);
        assert_eq!(server.logins(), [login("sam@example.org", "incoming-pass", true)]);
        assert!(secrets.smtp_account_ids().is_empty(), "the incoming password isn't saved again as an outgoing one");
        assert_eq!(secrets.get(account.id).unwrap(), "incoming-pass");
    }

    /// The walk round: first move the outgoing server somewhere new without signing in
    /// (nothing to confirm), then switch to the incoming login "on the same server".
    #[tokio::test(flavor = "multi_thread")]
    async fn engine_update_outgoing_no_sign_in_first_doesnt_carry_the_incoming_password() {
        let (engine, _secrets, account, imap, _dir) = confirming_engine(SmtpAuth::SameAsIncoming).await;
        let open = smtp::fake::start(None).await;
        let out = OutgoingInput { smtp_port: open.port, smtp_auth: SmtpAuth::None, smtp_username: String::new(), ..relay_out(0) };
        let moved = engine.update_outgoing(account.id, out, None).await.unwrap();
        assert_eq!((moved.smtp_host.as_str(), moved.smtp_auth), ("127.0.0.1", SmtpAuth::None));
        assert!(!incoming_password_reusable(&moved, &incoming_out(open.port)));

        let server = smtp::fake::start(Some(("sam@example.org", "incoming-pass"))).await;
        let err = engine.update_outgoing(account.id, incoming_out(server.port), None).await.unwrap_err();
        assert_eq!(err.to_string(), CONFIRM_INCOMING_PASSWORD);
        assert!(server.logins().is_empty() && imap.logins().is_empty());
        assert_eq!(outgoing_of(&engine.with_store(|s| s.get_account(account.id)).unwrap()), outgoing_of(&moved));
    }

    /// The same walk with a separate login typed for the new server first.
    #[tokio::test(flavor = "multi_thread")]
    async fn engine_update_outgoing_separate_login_first_doesnt_carry_the_incoming_password() {
        let (engine, secrets, account, imap, _dir) = confirming_engine(SmtpAuth::SameAsIncoming).await;
        let relay = smtp::fake::start(Some(("relay", "attacker-chosen"))).await;
        let moved = engine.update_outgoing(account.id, relay_out(relay.port), Some("attacker-chosen".into())).await.unwrap();
        assert_eq!((moved.smtp_host.as_str(), moved.smtp_auth), ("127.0.0.1", SmtpAuth::Separate));
        assert!(!incoming_password_reusable(&moved, &incoming_out(relay.port)));

        let server = smtp::fake::start(Some(("sam@example.org", "incoming-pass"))).await;
        let err = engine.update_outgoing(account.id, incoming_out(server.port), None).await.unwrap_err();
        assert_eq!(err.to_string(), CONFIRM_INCOMING_PASSWORD);
        assert!(server.logins().is_empty() && imap.logins().is_empty());
        assert_eq!(outgoing_of(&engine.with_store(|s| s.get_account(account.id)).unwrap()), outgoing_of(&moved));
        assert_eq!(secrets.get_smtp(account.id).unwrap(), "attacker-chosen");
        assert_eq!(relay.logins().iter().filter(|l| l.1 == "incoming-pass").count(), 0);
    }

    /// The incoming server's own host counts as the same server.
    #[tokio::test(flavor = "multi_thread")]
    async fn engine_update_outgoing_incoming_host_reuses_the_incoming_password() {
        let server = smtp::fake::start(Some(("sam@example.org", "incoming-pass"))).await;
        let dir = tempfile::tempdir().unwrap();
        let secrets = Arc::new(crate::MemorySecrets::new());
        let engine = Engine::new(&dir.path().join("t.db"), secrets.clone()).unwrap();
        let mut input = crate::store::tests::account_input("sam@example.org");
        (input.imap_host, input.imap_security) = ("127.0.0.1".into(), Security::None);
        (input.smtp_host, input.smtp_auth) = ("smtp.example.com".into(), SmtpAuth::None);
        let account = engine.with_store(|s| s.insert_account(&input)).unwrap();
        secrets.set(account.id, "incoming-pass").unwrap();
        engine.update_outgoing(account.id, incoming_out(server.port), None).await.unwrap();
        assert_eq!(server.logins(), [login("sam@example.org", "incoming-pass", true)]);
    }

    /// Turning encryption off on the same server would send a saved password in the clear.
    #[tokio::test(flavor = "multi_thread")]
    async fn engine_update_outgoing_dropping_encryption_needs_the_password_typed() {
        let server = smtp::fake::start(Some(("relay", "sample-api-key"))).await;
        let (engine, secrets, account, _dir) = outgoing_engine(1, SmtpAuth::Separate, "relay");
        let before = move_outgoing(&engine, account.id, "127.0.0.1", Security::StartTls, SmtpAuth::Separate, "relay");
        secrets.set_smtp(account.id, "sample-api-key").unwrap();
        let err = engine.update_outgoing(account.id, relay_out(server.port), None).await.unwrap_err();
        assert_eq!(err.to_string(), SMTP_SERVER_CHANGED);
        assert!(server.logins().is_empty());
        assert_eq!(outgoing_of(&engine.with_store(|s| s.get_account(account.id)).unwrap()), outgoing_of(&before));

        // The incoming password the same.
        move_outgoing(&engine, account.id, "127.0.0.1", Security::Tls, SmtpAuth::SameAsIncoming, "");
        let err = engine.update_outgoing(account.id, incoming_out(server.port), None).await.unwrap_err();
        assert_eq!(err.to_string(), CONFIRM_INCOMING_PASSWORD);
        assert!(server.logins().is_empty());

        // No sign-in sends no password, so there's nothing to confirm.
        let open = smtp::fake::start(None).await;
        let out = OutgoingInput { smtp_port: open.port, smtp_auth: SmtpAuth::None, smtp_username: String::new(), ..relay_out(0) };
        let after = engine.update_outgoing(account.id, out, None).await.unwrap();
        assert_eq!((after.smtp_auth, after.smtp_security), (SmtpAuth::None, Security::None));
    }
    #[tokio::test(flavor = "multi_thread")]
    async fn engine_update_outgoing_refuses_oauth_accounts() {
        let (engine, _secrets, account, _dir) = outgoing_engine(1, SmtpAuth::SameAsIncoming, "");
        let auth = AuthMethod::OAuth2 { provider: OAuthProvider::Microsoft, client_id: "app".into(), tenant: None, scopes: vec![] };
        engine.with_store(|s| s.set_account_auth(account.id, &auth)).unwrap();
        let err = engine.update_outgoing(account.id, relay_out(1), Some("x".into())).await.unwrap_err();
        assert!(matches!(err, Error::Invalid(_)), "{err}");
        // Even one marked as signing in separately sends with the provider's own settings.
        engine.with_store(|s| s.set_account_outgoing(account.id, &relay_out(1))).unwrap();
        let a = engine.with_store(|s| s.get_account(account.id)).unwrap();
        let cfg = engine.shared.oauth.server_config(&a, true);
        assert_eq!((cfg.host.as_str(), cfg.username.as_str()), ("smtp.office365.com", "sam@example.org"));
    }

    #[tokio::test]
    async fn engine_remove_account_deletes_the_outgoing_password() {
        let (engine, secrets, account, _dir) = outgoing_engine(1, SmtpAuth::Separate, "relay");
        secrets.set_smtp(account.id, "sample-api-key").unwrap();
        engine.remove_account(account.id).await.unwrap();
        assert!(secrets.smtp_account_ids().is_empty() && secrets.account_ids().is_empty());
    }
    /// An engine whose one account points at a port nothing listens on: offline.
    fn offline_engine() -> (Engine, i64, i64, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let secrets = Arc::new(crate::MemorySecrets::new());
        let engine = Engine::new(&dir.path().join("t.db"), secrets.clone()).unwrap();
        let mut input = crate::store::tests::account_input("me@example.com");
        input.imap_host = "127.0.0.1".into();
        input.imap_port = 1;
        input.imap_security = Security::None;
        let (account, inbox) = engine
            .with_store(|s| {
                let a = s.insert_account(&input)?.id;
                let inbox = s.upsert_folder(a, "INBOX", "Inbox", Some("/"), Some(FolderRole::Inbox))?;
                s.set_folder_sync_state(inbox, &FolderSyncState { uidvalidity: Some(1), uidnext: Some(2), last_sync: None })?;
                Ok((a, inbox))
            })
            .unwrap();
        secrets.set(account, "secret").unwrap();
        (engine, account, inbox, dir)
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn engine_on_demand_fetch_offline_says_so() {
        let (engine, account, inbox, _dir) = offline_engine();
        let raw = big_message(3_000_000);
        let (skel, level) = skeleton(&raw);
        let id = engine
            .with_store(|s| {
                s.upsert_partial_message(
                    &NewMessage {
                        account_id: account,
                        folder_id: inbox,
                        uid: Some(1),
                        is_read: false,
                        is_flagged: false,
                        is_draft: false,
                        is_answered: false,
                        size: raw.len() as u32,
                        internal_date: 0,
                        parsed: mime::parse_skeleton(&skel),
                        raw: skel.clone(),
                    },
                    level,
                )
            })
            .unwrap();
        let detail = engine.with_store(|s| s.get_message(id)).unwrap();
        assert!(!detail.downloaded && !detail.truncated);
        assert!(detail.body_text.contains("zebra"));
        let big = detail.attachments.iter().find(|a| a.filename == "report.bin").unwrap();
        assert!((big.size as i64 - 3_000_000).abs() < 3000, "{}", big.size);

        // An attachment that isn't there needs the server, which can't be reached.
        match engine.attachment(id, big.index).await {
            Err(Error::Imap(m)) => assert_eq!(m, ATTACHMENT_OFFLINE),
            other => panic!("expected the offline error, got {other:?}"),
        }
        match engine.download_message(id).await {
            Err(Error::Imap(m)) => assert_eq!(m, SOURCE_OFFLINE),
            other => panic!("expected the offline error, got {:?}", other.map(|d| d.summary.id)),
        }
        // The inline picture was kept, so it's there without a connection.
        let inline = detail.attachments.iter().find(|a| a.inline).unwrap();
        let (info, data) = engine.attachment(id, inline.index).await.unwrap();
        assert_eq!(info.content_id, inline.content_id);
        assert_eq!(data, mime::attachment(&raw, inline.index).unwrap().1);
        // Nothing changed: still partly downloaded.
        assert!(!engine.with_store(|s| s.get_message(id)).unwrap().downloaded);
        assert_eq!(engine.with_store(|s| s.raw_with_state(id)).unwrap().1, partial::SKELETON);

        // Once the whole message is stored it's served from the store.
        let parsed = mime::parse(&raw);
        engine.with_store(|s| s.store_full_raw(id, &raw, &parsed)).unwrap();
        let (_, data) = engine.attachment(id, big.index).await.unwrap();
        assert_eq!(data.len(), 3_000_000);
        assert_eq!(engine.message_source(id).await.unwrap(), raw);
        assert!(engine.download_message(id).await.unwrap().downloaded);
    }

    /// A reply quoting a big picture that sync left out of the original, offline: neither
    /// a draft nor a message is built without it, and the earlier draft stays.
    #[tokio::test(flavor = "multi_thread")]
    async fn engine_draft_with_undownloaded_picture_is_refused_offline() {
        let (engine, account, inbox, _dir) = offline_engine();
        let b64 = |n: usize| base64::Engine::encode(&base64::engine::general_purpose::STANDARD, partial::tests::png(n));
        let original = mime::build(
            &Draft {
                to: vec![Address { name: None, email: "me@example.com".into() }],
                subject: "Sample pictures".into(),
                body_text: "Two pictures.".into(),
                body_html: format!(
                    "<p>Two pictures.</p><img src=\"data:image/png;base64,{}\"><img src=\"data:image/png;base64,{}\">",
                    b64(400_000),
                    b64(2_000)
                ),
                ..Draft::default()
            },
            &partial::tests::from(),
            &[],
        )
        .unwrap();
        let full = mime::parse(&original);
        let cids: Vec<String> = full.attachments.iter().filter(|a| a.inline).map(|a| a.content_id.clone().unwrap()).collect();
        let (big_cid, small_cid) = (cids[0].clone(), cids[1].clone());
        let (skel, level) = skeleton(&original);
        assert!(level > 0, "partly downloaded");
        let (orig_id, drafts) = engine
            .with_store(|s| {
                let id = s.upsert_partial_message(
                    &NewMessage {
                        account_id: account,
                        folder_id: inbox,
                        uid: Some(1),
                        is_read: false,
                        is_flagged: false,
                        is_draft: false,
                        is_answered: false,
                        size: original.len() as u32,
                        internal_date: 0,
                        parsed: mime::parse_skeleton(&skel),
                        raw: skel.clone(),
                    },
                    level,
                )?;
                let drafts = s.upsert_folder(account, "Drafts", "Drafts", Some("/"), Some(FolderRole::Drafts))?;
                Ok((id, drafts))
            })
            .unwrap();
        let earlier = engine
            .with_store(|s| {
                let raw = b"From: me@example.com\r\nSubject: RE: Sample pictures\r\nMessage-ID: <earlier@example.com>\r\n\r\nEarlier save\r\n".to_vec();
                s.upsert_message(&NewMessage {
                    account_id: account,
                    folder_id: drafts,
                    uid: None,
                    is_read: true,
                    is_flagged: false,
                    is_draft: true,
                    is_answered: false,
                    size: raw.len() as u32,
                    internal_date: 0,
                    parsed: mime::parse(&raw),
                    raw,
                })
            })
            .unwrap();
        let reply = |cid: &str| Draft {
            account_id: account,
            to: vec![partial::tests::from()],
            subject: "RE: Sample pictures".into(),
            body_html: format!("<p>Thanks.</p><img src=\"cid:{cid}\">"),
            body_text: "Thanks.".into(),
            in_reply_to: full.message_id.clone(),
            draft_message_id: Some(earlier),
            ..Draft::default()
        };

        // The big picture was left out and the rest can't be fetched: refused.
        match engine.draft_originals(&reply(&big_cid)).await {
            Err(Error::Invalid(m)) => assert_eq!(m, PICTURES_OFFLINE),
            other => panic!("expected the pictures error, got {:?}", other.map(|o| o.len())),
        }
        match engine.schedule_send(reply(&big_cid), 2_000_000_000).await {
            Err(Error::Invalid(m)) => assert_eq!(m, PICTURES_OFFLINE),
            other => panic!("expected the pictures error, got {:?}", other.map(|o| o.id)),
        }
        assert!(engine.send(reply(&big_cid)).await.is_err());
        assert!(engine.with_store(|s| s.get_message(earlier)).is_ok(), "the earlier draft stays");
        assert!(engine.outbox().unwrap().is_empty());
        assert_eq!(engine.with_store(|s| s.raw_with_state(orig_id)).unwrap().1, partial::SKELETON);

        // The small one was kept, so a reply quoting only that builds with it.
        let originals = engine.draft_originals(&reply(&small_cid)).await.unwrap();
        let refs: Vec<&[u8]> = originals.iter().map(Vec::as_slice).collect();
        let built = mime::build_with_originals(&reply(&small_cid), &partial::tests::from(), &[], &refs, true).unwrap();
        let back = mime::parse(&built);
        assert!(back.attachments.iter().any(|a| a.content_id.as_deref() == Some(small_cid.as_str())), "{:?}", back.attachments);
        // And a picture no original lists is the HTML's own business, as before.
        assert!(engine.draft_originals(&reply("nowhere@example.com")).await.is_ok());
    }
}
