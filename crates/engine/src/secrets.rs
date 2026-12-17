//! Account passwords. They live only in the OS keychain, never in the database, settings or
//! logs. Each entry is service `OtherLook`, user `account:<scope>:<id>`, where the scope is a
//! random id made once per database ([`crate::Store::secrets_scope`]), so a second database
//! (a test one picked with `OTHERLOOK_DB`, say) can't read, overwrite or delete the real
//! one's passwords just because its account ids are the same. Nextcloud (DAV) accounts keep
//! their app passwords the same way under `dav:<scope>:<id>`, and accounts that sign in with
//! OAuth2 their refresh token under `oauth:<scope>:<id>` (never in the password's entry, so
//! a token can't be mistaken for a password and sent to a server as one). A mail account
//! whose outgoing server has its own sign-in ([`crate::SmtpAuth::Separate`]) keeps that
//! password under `smtp:<scope>:<id>`, next to the incoming one.
//!
//! Android has no keychain: there the app keeps them in a [`FileSecrets`] file in its private
//! storage, each one encrypted by a [`SealedBox`] whose key never leaves the Android Keystore.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use base64::Engine as _;

use crate::{Error, Result};

/// Where account passwords are kept.
pub trait SecretStore: Send + Sync {
    /// The account's password. `Error::NotFound` if none is stored.
    fn get(&self, account_id: i64) -> Result<String>;
    /// Stores (or replaces) the account's password.
    fn set(&self, account_id: i64, secret: &str) -> Result<()>;
    /// Removes the account's password. Removing one that isn't there is not an error.
    fn delete(&self, account_id: i64) -> Result<()>;

    /// The app password of a Nextcloud (DAV) account. `Error::NotFound` if none is stored.
    fn get_dav(&self, dav_account_id: i64) -> Result<String> {
        Err(Error::NotFound(format!("password for Nextcloud account {dav_account_id}")))
    }
    /// Stores (or replaces) a Nextcloud account's app password.
    fn set_dav(&self, _dav_account_id: i64, _secret: &str) -> Result<()> {
        Err(Error::Secret("this password store can't keep Nextcloud passwords".into()))
    }
    /// Removes a Nextcloud account's app password; one that isn't there is not an error.
    fn delete_dav(&self, _dav_account_id: i64) -> Result<()> {
        Ok(())
    }

    /// The OAuth2 refresh token of a mail account. `Error::NotFound` if none is stored.
    fn get_oauth(&self, account_id: i64) -> Result<String> {
        Err(Error::NotFound(format!("sign-in for account {account_id}")))
    }
    /// Stores (or replaces) a mail account's OAuth2 refresh token.
    fn set_oauth(&self, _account_id: i64, _token: &str) -> Result<()> {
        Err(Error::Secret("this password store can't keep sign-ins".into()))
    }
    /// Removes a mail account's refresh token; one that isn't there is not an error.
    fn delete_oauth(&self, _account_id: i64) -> Result<()> {
        Ok(())
    }

    /// The password of a mail account's outgoing server, when it signs in apart from the
    /// incoming one. `Error::NotFound` if none is stored.
    fn get_smtp(&self, account_id: i64) -> Result<String> {
        Err(Error::NotFound(format!("outgoing server password for account {account_id}")))
    }
    /// Stores (or replaces) the outgoing server's password.
    fn set_smtp(&self, _account_id: i64, _secret: &str) -> Result<()> {
        Err(Error::Secret("this password store can't keep outgoing server passwords".into()))
    }
    /// Removes the outgoing server's password; one that isn't there is not an error.
    fn delete_smtp(&self, _account_id: i64) -> Result<()> {
        Ok(())
    }

    /// A secret kept under a name rather than an account (the settings-sync session and
    /// space key). `Error::NotFound` if none is stored.
    fn get_named(&self, name: &str) -> Result<String> {
        Err(Error::NotFound(format!("secret {name}")))
    }
    /// Stores (or replaces) a named secret.
    fn set_named(&self, _name: &str, _secret: &str) -> Result<()> {
        Err(Error::Secret("this password store can't keep named secrets".into()))
    }
    /// Removes a named secret; one that isn't there is not an error.
    fn delete_named(&self, _name: &str) -> Result<()> {
        Ok(())
    }
}

#[cfg(not(target_os = "android"))]
const SERVICE: &str = "OtherLook";

/// The keychain user name for an account in a database with this scope.
fn user(scope: &str, account_id: i64) -> String {
    format!("account:{scope}:{account_id}")
}

/// The keychain user name for a Nextcloud (DAV) account.
fn dav_user(scope: &str, dav_account_id: i64) -> String {
    format!("dav:{scope}:{dav_account_id}")
}

/// The keychain user name for a mail account's OAuth2 refresh token.
fn oauth_user(scope: &str, account_id: i64) -> String {
    format!("oauth:{scope}:{account_id}")
}

/// The keychain user name for a mail account's outgoing server password.
fn smtp_user(scope: &str, account_id: i64) -> String {
    format!("smtp:{scope}:{account_id}")
}

/// The keychain user name for a named secret.
fn named_user(scope: &str, name: &str) -> String {
    format!("named:{scope}:{name}")
}

/// The OS keychain: Windows Credential Manager, the Secret Service on Linux, the macOS
/// keychain. Scoped to one database; see the module docs. Not on Android, which has no
/// keychain (the `keyring` crate would silently keep passwords in memory there).
#[cfg(not(target_os = "android"))]
#[derive(Debug, Clone)]
pub struct KeyringSecrets {
    scope: String,
}

#[cfg(not(target_os = "android"))]
impl KeyringSecrets {
    /// Passwords for the database whose scope this is ([`crate::Store::secrets_scope`]).
    pub fn new(scope: String) -> Self {
        KeyringSecrets { scope }
    }

    pub fn scope(&self) -> &str {
        &self.scope
    }

    fn entry(&self, account_id: i64) -> Result<keyring::Entry> {
        keyring::Entry::new(SERVICE, &user(&self.scope, account_id)).map_err(keychain_error)
    }

    fn dav_entry(&self, dav_account_id: i64) -> Result<keyring::Entry> {
        keyring::Entry::new(SERVICE, &dav_user(&self.scope, dav_account_id)).map_err(keychain_error)
    }

    fn oauth_entry(&self, account_id: i64) -> Result<keyring::Entry> {
        keyring::Entry::new(SERVICE, &oauth_user(&self.scope, account_id)).map_err(keychain_error)
    }

    fn smtp_entry(&self, account_id: i64) -> Result<keyring::Entry> {
        keyring::Entry::new(SERVICE, &smtp_user(&self.scope, account_id)).map_err(keychain_error)
    }

    fn named_entry(&self, name: &str) -> Result<keyring::Entry> {
        keyring::Entry::new(SERVICE, &named_user(&self.scope, name)).map_err(keychain_error)
    }
}

#[cfg(not(target_os = "android"))]
fn keychain_error(e: keyring::Error) -> Error {
    Error::Secret(format!("keychain: {e}"))
}

#[cfg(not(target_os = "android"))]
impl SecretStore for KeyringSecrets {
    fn get(&self, account_id: i64) -> Result<String> {
        match self.entry(account_id)?.get_password() {
            Ok(p) => Ok(p),
            Err(keyring::Error::NoEntry) => {
                Err(Error::NotFound(format!("password for account {account_id}")))
            }
            Err(e) => Err(keychain_error(e)),
        }
    }

    fn set(&self, account_id: i64, secret: &str) -> Result<()> {
        self.entry(account_id)?.set_password(secret).map_err(keychain_error)
    }

    fn delete(&self, account_id: i64) -> Result<()> {
        match self.entry(account_id)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(keychain_error(e)),
        }
    }

    fn get_dav(&self, dav_account_id: i64) -> Result<String> {
        match self.dav_entry(dav_account_id)?.get_password() {
            Ok(p) => Ok(p),
            Err(keyring::Error::NoEntry) => {
                Err(Error::NotFound(format!("password for Nextcloud account {dav_account_id}")))
            }
            Err(e) => Err(keychain_error(e)),
        }
    }

    fn set_dav(&self, dav_account_id: i64, secret: &str) -> Result<()> {
        self.dav_entry(dav_account_id)?.set_password(secret).map_err(keychain_error)
    }

    fn delete_dav(&self, dav_account_id: i64) -> Result<()> {
        match self.dav_entry(dav_account_id)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(keychain_error(e)),
        }
    }

    fn get_oauth(&self, account_id: i64) -> Result<String> {
        match self.oauth_entry(account_id)?.get_password() {
            Ok(p) => Ok(p),
            Err(keyring::Error::NoEntry) => Err(Error::NotFound(format!("sign-in for account {account_id}"))),
            Err(e) => Err(keychain_error(e)),
        }
    }

    fn set_oauth(&self, account_id: i64, token: &str) -> Result<()> {
        self.oauth_entry(account_id)?.set_password(token).map_err(keychain_error)
    }

    fn delete_oauth(&self, account_id: i64) -> Result<()> {
        match self.oauth_entry(account_id)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(keychain_error(e)),
        }
    }

    fn get_smtp(&self, account_id: i64) -> Result<String> {
        match self.smtp_entry(account_id)?.get_password() {
            Ok(p) => Ok(p),
            Err(keyring::Error::NoEntry) => {
                Err(Error::NotFound(format!("outgoing server password for account {account_id}")))
            }
            Err(e) => Err(keychain_error(e)),
        }
    }

    fn set_smtp(&self, account_id: i64, secret: &str) -> Result<()> {
        self.smtp_entry(account_id)?.set_password(secret).map_err(keychain_error)
    }

    fn delete_smtp(&self, account_id: i64) -> Result<()> {
        match self.smtp_entry(account_id)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(keychain_error(e)),
        }
    }

    fn get_named(&self, name: &str) -> Result<String> {
        match self.named_entry(name)?.get_password() {
            Ok(p) => Ok(p),
            Err(keyring::Error::NoEntry) => Err(Error::NotFound(format!("secret {name}"))),
            Err(e) => Err(keychain_error(e)),
        }
    }

    fn set_named(&self, name: &str, secret: &str) -> Result<()> {
        self.named_entry(name)?.set_password(secret).map_err(keychain_error)
    }

    fn delete_named(&self, name: &str) -> Result<()> {
        match self.named_entry(name)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(keychain_error(e)),
        }
    }
}

/// Encrypts and decrypts the secrets a [`FileSecrets`] keeps. `aad` is the entry's name, bound
/// in as associated data, so a sealed password only opens under the entry it was sealed for
/// (it can't be copied onto another account in the file). On Android this is AES-256-GCM with
/// a key held in the Android Keystore.
pub trait SealedBox: Send + Sync {
    fn seal(&self, aad: &[u8], plaintext: &[u8]) -> Result<Vec<u8>>;
    fn open(&self, aad: &[u8], sealed: &[u8]) -> Result<Vec<u8>>;
}

/// Passwords sealed by a [`SealedBox`] and kept in a JSON file (entry name -> base64 of the
/// sealed bytes). Never holds a plaintext password on disk. Entry names are the keychain user
/// names, so scopes work as they do in the keychain.
pub struct FileSecrets {
    path: PathBuf,
    scope: String,
    sealer: Arc<dyn SealedBox>,
    /// Serialises read-modify-write of the file.
    lock: Mutex<()>,
}

impl FileSecrets {
    /// Secrets of the database with this scope, kept in `path`.
    pub fn new(path: impl Into<PathBuf>, scope: String, sealer: Arc<dyn SealedBox>) -> Self {
        FileSecrets { path: path.into(), scope, sealer, lock: Mutex::new(()) }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn read(&self) -> Result<BTreeMap<String, String>> {
        match std::fs::read(&self.path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map_err(|e| Error::Secret(format!("the password file {} is damaged: {e}", self.path.display()))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
            Err(e) => Err(Error::Secret(format!("couldn't read the password file: {e}"))),
        }
    }

    /// Replaces the file in one step (write a temporary file, then rename over it).
    fn write(&self, map: &BTreeMap<String, String>) -> Result<()> {
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = self.path.with_extension("tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(map)?)
            .and_then(|_| std::fs::rename(&tmp, &self.path))
            .map_err(|e| Error::Secret(format!("couldn't save the password file: {e}")))
    }

    fn get_entry(&self, name: &str, what: impl FnOnce() -> String) -> Result<String> {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let sealed = self.read()?.remove(name).ok_or_else(|| Error::NotFound(what()))?;
        let sealed = base64::engine::general_purpose::STANDARD
            .decode(sealed)
            .map_err(|e| Error::Secret(format!("a saved password is damaged: {e}")))?;
        let plain = self.sealer.open(name.as_bytes(), &sealed)?;
        String::from_utf8(plain).map_err(|_| Error::Secret("a saved password is damaged".into()))
    }

    fn set_entry(&self, name: &str, secret: &str) -> Result<()> {
        let sealed = self.sealer.seal(name.as_bytes(), secret.as_bytes())?;
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut map = self.read()?;
        map.insert(name.to_string(), base64::engine::general_purpose::STANDARD.encode(sealed));
        self.write(&map)
    }

    fn delete_entry(&self, name: &str) -> Result<()> {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut map = self.read()?;
        if map.remove(name).is_some() {
            self.write(&map)?;
        }
        Ok(())
    }
}

impl SecretStore for FileSecrets {
    fn get(&self, account_id: i64) -> Result<String> {
        self.get_entry(&user(&self.scope, account_id), || format!("password for account {account_id}"))
    }

    fn set(&self, account_id: i64, secret: &str) -> Result<()> {
        self.set_entry(&user(&self.scope, account_id), secret)
    }

    fn delete(&self, account_id: i64) -> Result<()> {
        self.delete_entry(&user(&self.scope, account_id))
    }

    fn get_dav(&self, dav_account_id: i64) -> Result<String> {
        self.get_entry(&dav_user(&self.scope, dav_account_id), || {
            format!("password for Nextcloud account {dav_account_id}")
        })
    }

    fn set_dav(&self, dav_account_id: i64, secret: &str) -> Result<()> {
        self.set_entry(&dav_user(&self.scope, dav_account_id), secret)
    }

    fn delete_dav(&self, dav_account_id: i64) -> Result<()> {
        self.delete_entry(&dav_user(&self.scope, dav_account_id))
    }

    fn get_oauth(&self, account_id: i64) -> Result<String> {
        self.get_entry(&oauth_user(&self.scope, account_id), || format!("sign-in for account {account_id}"))
    }

    fn set_oauth(&self, account_id: i64, token: &str) -> Result<()> {
        self.set_entry(&oauth_user(&self.scope, account_id), token)
    }

    fn delete_oauth(&self, account_id: i64) -> Result<()> {
        self.delete_entry(&oauth_user(&self.scope, account_id))
    }

    fn get_smtp(&self, account_id: i64) -> Result<String> {
        self.get_entry(&smtp_user(&self.scope, account_id), || {
            format!("outgoing server password for account {account_id}")
        })
    }

    fn set_smtp(&self, account_id: i64, secret: &str) -> Result<()> {
        self.set_entry(&smtp_user(&self.scope, account_id), secret)
    }

    fn delete_smtp(&self, account_id: i64) -> Result<()> {
        self.delete_entry(&smtp_user(&self.scope, account_id))
    }

    fn get_named(&self, name: &str) -> Result<String> {
        self.get_entry(&named_user(&self.scope, name), || format!("secret {name}"))
    }

    fn set_named(&self, name: &str, secret: &str) -> Result<()> {
        self.set_entry(&named_user(&self.scope, name), secret)
    }

    fn delete_named(&self, name: &str) -> Result<()> {
        self.delete_entry(&named_user(&self.scope, name))
    }
}

/// Keeps passwords in memory. For tests and previews.
#[derive(Debug, Default)]
pub struct MemorySecrets {
    map: Mutex<HashMap<i64, String>>,
    dav: Mutex<HashMap<i64, String>>,
    oauth: Mutex<HashMap<i64, String>>,
    smtp: Mutex<HashMap<i64, String>>,
    named: Mutex<HashMap<String, String>>,
}

impl MemorySecrets {
    pub fn new() -> Self {
        Self::default()
    }

    /// Account ids that have a password stored.
    pub fn account_ids(&self) -> Vec<i64> {
        let mut ids: Vec<i64> = self.map.lock().unwrap_or_else(|e| e.into_inner()).keys().copied().collect();
        ids.sort_unstable();
        ids
    }

    /// Account ids that have an outgoing server password stored.
    pub fn smtp_account_ids(&self) -> Vec<i64> {
        let mut ids: Vec<i64> = self.smtp.lock().unwrap_or_else(|e| e.into_inner()).keys().copied().collect();
        ids.sort_unstable();
        ids
    }
}

impl SecretStore for MemorySecrets {
    fn get(&self, account_id: i64) -> Result<String> {
        self.map
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&account_id)
            .cloned()
            .ok_or_else(|| Error::NotFound(format!("password for account {account_id}")))
    }

    fn set(&self, account_id: i64, secret: &str) -> Result<()> {
        self.map.lock().unwrap_or_else(|e| e.into_inner()).insert(account_id, secret.to_string());
        Ok(())
    }

    fn delete(&self, account_id: i64) -> Result<()> {
        self.map.lock().unwrap_or_else(|e| e.into_inner()).remove(&account_id);
        Ok(())
    }

    fn get_dav(&self, dav_account_id: i64) -> Result<String> {
        self.dav
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&dav_account_id)
            .cloned()
            .ok_or_else(|| Error::NotFound(format!("password for Nextcloud account {dav_account_id}")))
    }

    fn set_dav(&self, dav_account_id: i64, secret: &str) -> Result<()> {
        self.dav.lock().unwrap_or_else(|e| e.into_inner()).insert(dav_account_id, secret.to_string());
        Ok(())
    }

    fn delete_dav(&self, dav_account_id: i64) -> Result<()> {
        self.dav.lock().unwrap_or_else(|e| e.into_inner()).remove(&dav_account_id);
        Ok(())
    }

    fn get_oauth(&self, account_id: i64) -> Result<String> {
        self.oauth
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&account_id)
            .cloned()
            .ok_or_else(|| Error::NotFound(format!("sign-in for account {account_id}")))
    }

    fn set_oauth(&self, account_id: i64, token: &str) -> Result<()> {
        self.oauth.lock().unwrap_or_else(|e| e.into_inner()).insert(account_id, token.to_string());
        Ok(())
    }

    fn delete_oauth(&self, account_id: i64) -> Result<()> {
        self.oauth.lock().unwrap_or_else(|e| e.into_inner()).remove(&account_id);
        Ok(())
    }

    fn get_smtp(&self, account_id: i64) -> Result<String> {
        self.smtp
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&account_id)
            .cloned()
            .ok_or_else(|| Error::NotFound(format!("outgoing server password for account {account_id}")))
    }

    fn set_smtp(&self, account_id: i64, secret: &str) -> Result<()> {
        self.smtp.lock().unwrap_or_else(|e| e.into_inner()).insert(account_id, secret.to_string());
        Ok(())
    }

    fn delete_smtp(&self, account_id: i64) -> Result<()> {
        self.smtp.lock().unwrap_or_else(|e| e.into_inner()).remove(&account_id);
        Ok(())
    }

    fn get_named(&self, name: &str) -> Result<String> {
        self.named
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(name)
            .cloned()
            .ok_or_else(|| Error::NotFound(format!("secret {name}")))
    }

    fn set_named(&self, name: &str, secret: &str) -> Result<()> {
        self.named.lock().unwrap_or_else(|e| e.into_inner()).insert(name.to_string(), secret.to_string());
        Ok(())
    }

    fn delete_named(&self, name: &str) -> Result<()> {
        self.named.lock().unwrap_or_else(|e| e.into_inner()).remove(name);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_memory_roundtrip() {
        let s = MemorySecrets::new();
        assert!(matches!(s.get(1), Err(Error::NotFound(_))));
        s.set(1, "pw").unwrap();
        s.set(2, "other").unwrap();
        assert_eq!(s.get(1).unwrap(), "pw");
        assert_eq!(s.account_ids(), vec![1, 2]);
        s.delete(1).unwrap();
        s.delete(1).unwrap();
        assert!(matches!(s.get(1), Err(Error::NotFound(_))));
        assert_eq!(s.account_ids(), vec![2]);
    }

    #[test]
    fn secrets_dav_passwords_kept_apart_from_mail() {
        let s = MemorySecrets::new();
        s.set(1, "mail").unwrap();
        s.set_dav(1, "app password").unwrap();
        assert_eq!(s.get(1).unwrap(), "mail");
        assert_eq!(s.get_dav(1).unwrap(), "app password");
        s.delete_dav(1).unwrap();
        assert!(matches!(s.get_dav(1), Err(Error::NotFound(_))));
        assert_eq!(s.get(1).unwrap(), "mail");
        assert_eq!(dav_user("abc", 7), "dav:abc:7");
    }

    /// The outgoing server's password is kept apart from the incoming one, in memory and
    /// in the sealed file.
    #[test]
    fn secrets_smtp_passwords_kept_apart_from_incoming() {
        let m = MemorySecrets::new();
        m.set(1, "incoming").unwrap();
        assert!(matches!(m.get_smtp(1), Err(Error::NotFound(_))));
        m.set_smtp(1, "outgoing").unwrap();
        assert_eq!(m.get(1).unwrap(), "incoming");
        assert_eq!(m.get_smtp(1).unwrap(), "outgoing");
        assert_eq!(m.smtp_account_ids(), vec![1]);
        m.delete_smtp(1).unwrap();
        m.delete_smtp(1).unwrap();
        assert!(matches!(m.get_smtp(1), Err(Error::NotFound(_))));
        assert_eq!(m.get(1).unwrap(), "incoming");

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("secrets.json");
        let f = file_secrets(&path, "abc");
        f.set(1, "incoming").unwrap();
        f.set_smtp(1, "sample-api-key").unwrap();
        assert_eq!(file_secrets(&path, "abc").get_smtp(1).unwrap(), "sample-api-key");
        assert!(matches!(file_secrets(&path, "def").get_smtp(1), Err(Error::NotFound(_))));
        let on_disk = std::fs::read_to_string(&path).unwrap();
        assert!(on_disk.contains("smtp:abc:1") && !on_disk.contains("sample-api-key"), "{on_disk}");
        f.delete_smtp(1).unwrap();
        assert!(matches!(f.get_smtp(1), Err(Error::NotFound(_))));
        assert_eq!(f.get(1).unwrap(), "incoming");
        assert_eq!(smtp_user("abc", 7), "smtp:abc:7");
    }

    #[test]
    fn secrets_keychain_user_names_carry_the_scope() {
        assert_eq!(user("abc", 1), "account:abc:1");
        assert_ne!(user("abc", 1), user("def", 1));
        assert_eq!(KeyringSecrets::new("abc".into()).scope(), "abc");
    }

    /// A stand-in for the Keystore cipher: XOR with a key, a marker and the entry name, so
    /// tests can see that nothing readable reaches the file and that names are checked.
    struct TestBox;

    impl SealedBox for TestBox {
        fn seal(&self, aad: &[u8], plaintext: &[u8]) -> Result<Vec<u8>> {
            let mut out = b"SEALED".to_vec();
            out.extend((aad.len() as u32).to_be_bytes());
            out.extend(aad);
            out.extend(plaintext.iter().map(|b| b ^ 0x5a));
            Ok(out)
        }

        fn open(&self, aad: &[u8], sealed: &[u8]) -> Result<Vec<u8>> {
            let rest = sealed.strip_prefix(b"SEALED").ok_or_else(|| Error::Secret("not sealed".into()))?;
            let len = u32::from_be_bytes(rest[..4].try_into().unwrap()) as usize;
            if &rest[4..4 + len] != aad {
                return Err(Error::Secret("sealed for another entry".into()));
            }
            Ok(rest[4 + len..].iter().map(|b| b ^ 0x5a).collect())
        }
    }

    fn file_secrets(path: &Path, scope: &str) -> FileSecrets {
        FileSecrets::new(path, scope.to_string(), Arc::new(TestBox))
    }

    #[test]
    fn secrets_file_roundtrip_keeps_no_plaintext() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub").join("secrets.json");
        let s = file_secrets(&path, "abc");
        assert!(matches!(s.get(1), Err(Error::NotFound(_))));
        s.set(1, "correct horse").unwrap();
        s.set_dav(1, "app password").unwrap();
        assert_eq!(s.get(1).unwrap(), "correct horse");
        assert_eq!(s.get_dav(1).unwrap(), "app password");

        let on_disk = std::fs::read_to_string(&path).unwrap();
        assert!(!on_disk.contains("correct horse") && !on_disk.contains("app password"), "{on_disk}");
        assert!(on_disk.contains("account:abc:1") && on_disk.contains("dav:abc:1"), "{on_disk}");

        // A second instance (the next app start) reads the same file.
        let again = file_secrets(&path, "abc");
        assert_eq!(again.get(1).unwrap(), "correct horse");
        s.set(1, "replaced").unwrap();
        assert_eq!(again.get(1).unwrap(), "replaced");

        again.delete(1).unwrap();
        again.delete(1).unwrap();
        assert!(matches!(s.get(1), Err(Error::NotFound(_))));
        assert_eq!(s.get_dav(1).unwrap(), "app password");
        s.delete_dav(1).unwrap();
        assert!(matches!(s.get_dav(1), Err(Error::NotFound(_))));
    }

    /// An OAuth2 refresh token is kept apart from the password, sealed like it.
    #[test]
    fn secrets_file_keeps_oauth_tokens_apart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("secrets.json");
        let s = file_secrets(&path, "abc");
        assert!(matches!(s.get_oauth(1), Err(Error::NotFound(_))));
        s.set_oauth(1, "sample-refresh-token").unwrap();
        assert!(matches!(s.get(1), Err(Error::NotFound(_))), "not a password");
        assert_eq!(file_secrets(&path, "abc").get_oauth(1).unwrap(), "sample-refresh-token");
        let on_disk = std::fs::read_to_string(&path).unwrap();
        assert!(on_disk.contains("oauth:abc:1") && !on_disk.contains("sample-refresh-token"), "{on_disk}");
        s.delete_oauth(1).unwrap();
        s.delete_oauth(1).unwrap();
        assert!(matches!(s.get_oauth(1), Err(Error::NotFound(_))));
    }

    #[test]
    fn secrets_file_scopes_dont_collide() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("secrets.json");
        let real = file_secrets(&path, "real");
        let test = file_secrets(&path, "test");
        real.set(1, "real password").unwrap();
        assert!(matches!(test.get(1), Err(Error::NotFound(_))));
        test.set(1, "test password").unwrap();
        test.delete(1).unwrap();
        assert_eq!(real.get(1).unwrap(), "real password");
    }

    /// A sealed password copied onto another entry in the file doesn't open there.
    #[test]
    fn secrets_file_entries_are_bound_to_their_name() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("secrets.json");
        let s = file_secrets(&path, "abc");
        s.set(1, "one").unwrap();
        let mut map: BTreeMap<String, String> = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        let sealed = map["account:abc:1"].clone();
        map.insert("account:abc:2".into(), sealed);
        std::fs::write(&path, serde_json::to_vec(&map).unwrap()).unwrap();
        assert!(matches!(s.get(2), Err(Error::Secret(_))));
        assert_eq!(s.get(1).unwrap(), "one");
    }

    #[test]
    fn secrets_file_damage_is_an_error_not_an_empty_store() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("secrets.json");
        std::fs::write(&path, b"not json").unwrap();
        let s = file_secrets(&path, "abc");
        assert!(matches!(s.get(1), Err(Error::Secret(_))));
        assert!(matches!(s.set(1, "pw"), Err(Error::Secret(_))));
        assert_eq!(std::fs::read(&path).unwrap(), b"not json");
    }

    /// Each database gets its own scope on first open and keeps it on every later open.
    #[test]
    fn secrets_scope_made_once_per_database() {
        let dir = tempfile::tempdir().unwrap();
        let open = |name: &str| {
            let mut seen = None;
            crate::Engine::new_scoped(&dir.path().join(name), |scope| {
                seen = Some(scope);
                std::sync::Arc::new(MemorySecrets::new())
            })
            .unwrap();
            seen.unwrap()
        };
        let a = open("a.db");
        let b = open("b.db");
        assert!(uuid::Uuid::parse_str(&a).is_ok(), "{a}");
        assert_ne!(a, b);
        assert_eq!(open("a.db"), a);
        let store = crate::Store::open(&dir.path().join("a.db")).unwrap();
        assert_eq!(store.get_setting(crate::store::SECRETS_SCOPE_KEY).unwrap(), Some(a));
    }

    /// The real keychain is always there on Windows. On Linux it needs a running Secret
    /// Service (gnome-keyring, KWallet), which build boxes and CI usually lack, so those tests
    /// only run with `OTHERLOOK_TEST_KEYRING=1` (scripts/linux/build.sh test sets one up).
    #[cfg(any(windows, target_os = "linux"))]
    fn keychain_available() -> bool {
        if cfg!(windows) || std::env::var("OTHERLOOK_TEST_KEYRING").as_deref() == Ok("1") {
            true
        } else {
            eprintln!("skipped: set OTHERLOOK_TEST_KEYRING=1 with a Secret Service running");
            false
        }
    }

    /// Held by each test that uses the real keychain. Windows' Credential Manager now and then
    /// loses a read straight after a write when two tests write at once (about one run in ten).
    #[cfg(any(windows, target_os = "linux"))]
    fn keychain_lock() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Removes test entries from the real keychain, even if the test fails.
    #[cfg(any(windows, target_os = "linux"))]
    struct Cleanup(Vec<KeyringSecrets>);

    #[cfg(any(windows, target_os = "linux"))]
    impl Drop for Cleanup {
        fn drop(&mut self) {
            for s in &self.0 {
                let _ = s.delete(1);
                let _ = s.delete_dav(1);
                let _ = s.delete_smtp(1);
            }
        }
    }

    /// A Nextcloud account 1 and a mail account 1 in the same database keep separate
    /// keychain entries.
    #[cfg(any(windows, target_os = "linux"))]
    #[test]
    fn secrets_keychain_dav_entries_are_separate() {
        if !keychain_available() {
            return;
        }
        let _serial = keychain_lock();
        let s = KeyringSecrets::new(format!("test-{}", uuid::Uuid::new_v4()));
        let _cleanup = Cleanup(vec![s.clone()]);
        s.set(1, "mail password").unwrap();
        assert!(matches!(s.get_dav(1), Err(Error::NotFound(_))));
        s.set_dav(1, "app password").unwrap();
        assert_eq!(s.get(1).unwrap(), "mail password");
        assert_eq!(s.get_dav(1).unwrap(), "app password");
        s.delete_dav(1).unwrap();
        s.delete_dav(1).unwrap();
        assert!(matches!(s.get_dav(1), Err(Error::NotFound(_))));
        assert_eq!(s.get(1).unwrap(), "mail password");

        // The outgoing server's own password is a third entry.
        assert!(matches!(s.get_smtp(1), Err(Error::NotFound(_))));
        s.set_smtp(1, "outgoing password").unwrap();
        assert_eq!(s.get_smtp(1).unwrap(), "outgoing password");
        assert_eq!(s.get(1).unwrap(), "mail password");
        s.delete_smtp(1).unwrap();
        s.delete_smtp(1).unwrap();
        assert!(matches!(s.get_smtp(1), Err(Error::NotFound(_))));
        assert_eq!(s.get(1).unwrap(), "mail password");
    }

    /// Two databases with an account 1 each: their passwords don't overwrite or delete each
    /// other. Uses the real keychain under throwaway scopes.
    #[cfg(any(windows, target_os = "linux"))]
    #[test]
    fn secrets_keychain_scopes_dont_collide() {
        if !keychain_available() {
            return;
        }
        let _serial = keychain_lock();
        let scope = || format!("test-{}", uuid::Uuid::new_v4());
        let real = KeyringSecrets::new(scope());
        let test = KeyringSecrets::new(scope());
        let _cleanup = Cleanup(vec![real.clone(), test.clone()]);

        real.set(1, "real password").unwrap();
        assert!(matches!(test.get(1), Err(Error::NotFound(_))));
        test.set(1, "test password").unwrap();
        assert_eq!(real.get(1).unwrap(), "real password");
        assert_eq!(test.get(1).unwrap(), "test password");

        test.delete(1).unwrap();
        assert!(matches!(test.get(1), Err(Error::NotFound(_))));
        assert_eq!(real.get(1).unwrap(), "real password");
        real.delete(1).unwrap();
        assert!(matches!(real.get(1), Err(Error::NotFound(_))));
    }
}
