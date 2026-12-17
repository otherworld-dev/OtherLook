//! Key derivation and encryption for settings sync. Pure functions, no I/O.
//!
//! The passphrase (or recovery key) never leaves the device. From it we derive an auth key,
//! which the server sees, and a wrap key, which it never does. The wrap key protects the
//! random space key, and per-app keys derived from the space key encrypt the items.

use argon2::{Algorithm, Argon2, Params, Version};
use base64::Engine as _;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use hkdf::Hkdf;
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fmt;

use crate::{Error, Result};

const NONCE_LEN: usize = 24;

/// Trimmed, lower-cased email: the identity the salt and server id are built from.
pub fn email_norm(email: &str) -> String {
    email.trim().to_lowercase()
}

fn hex(bytes: &[u8]) -> String {
    use fmt::Write;
    bytes.iter().fold(String::with_capacity(bytes.len() * 2), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

/// Lowercase hex SHA-256 of the normalised email, the server's name for this account.
pub fn email_hash(email: &str) -> String {
    let mut h = Sha256::new();
    h.update(b"otherworld-sync-id:");
    h.update(email_norm(email).as_bytes());
    hex(&h.finalize())
}

/// Argon2 parameters, stored with the space so they can be raised later.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Kdf {
    pub alg: String,
    pub m: u32,
    pub t: u32,
    pub p: u32,
}

impl Default for Kdf {
    fn default() -> Self {
        Kdf { alg: "argon2id".into(), m: 65536, t: 3, p: 1 }
    }
}

impl Kdf {
    /// Refuse parameters a server could use to weaken the passphrase or exhaust memory.
    pub fn validate(&self) -> Result<()> {
        let d = Kdf::default();
        if self.alg != d.alg {
            return Err(Error::Invalid(format!("unsupported key derivation {}", self.alg)));
        }
        if self.m < d.m || self.t < d.t || self.p < d.p {
            return Err(Error::Invalid("key derivation parameters are weaker than allowed".into()));
        }
        if self.m > 1_048_576 || self.t > 10 || self.p > 4 {
            return Err(Error::Invalid("key derivation parameters are larger than allowed".into()));
        }
        Ok(())
    }
}

/// Keys derived from the email and passphrase.
pub struct PassKeys {
    pub auth_key: [u8; 32],
    pub(crate) wrap_key: [u8; 32],
}

/// Keys derived from the recovery key.
pub struct RecoveryKeys {
    pub auth_key: [u8; 32],
    pub(crate) wrap_key: [u8; 32],
}

/// Keys for one app's items: one encrypts, one names them, one fingerprints them locally.
pub struct AppKeys {
    enc: [u8; 32],
    ids: [u8; 32],
    digest: [u8; 32],
}

macro_rules! redacted_debug {
    ($($t:ty),*) => {$(
        impl fmt::Debug for $t {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(concat!(stringify!($t), "(..)"))
            }
        }
    )*};
}
redacted_debug!(PassKeys, RecoveryKeys, AppKeys);

fn hkdf32(ikm: &[u8], info: &str) -> [u8; 32] {
    let mut out = [0u8; 32];
    Hkdf::<Sha256>::new(None, ikm)
        .expand(info.as_bytes(), &mut out)
        .expect("32 bytes is a valid HKDF output length");
    out
}

/// Derive the auth and wrap keys from the account email and passphrase.
pub fn derive_pass_keys(email: &str, passphrase: &str, kdf: &Kdf) -> Result<PassKeys> {
    kdf.validate()?;
    let params = Params::new(kdf.m, kdf.t, kdf.p, Some(32))
        .map_err(|e| Error::Invalid(format!("bad key derivation parameters: {e}")))?;
    let salt = Sha256::digest(format!("otherworld-sync:{}", email_norm(email)).as_bytes());
    let mut master = [0u8; 32];
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_into(passphrase.as_bytes(), &salt, &mut master)
        .map_err(|e| Error::Invalid(format!("key derivation failed: {e}")))?;
    Ok(PassKeys {
        auth_key: hkdf32(&master, "otherworld-sync auth"),
        wrap_key: hkdf32(&master, "otherworld-sync wrap"),
    })
}

/// Derive the auth and wrap keys from the recovery key.
pub fn derive_recovery_keys(recovery: &[u8; 32]) -> RecoveryKeys {
    RecoveryKeys {
        auth_key: hkdf32(recovery, "otherworld-sync recovery auth"),
        wrap_key: hkdf32(recovery, "otherworld-sync recovery wrap"),
    }
}

/// 32 fresh random bytes, for a space key or a recovery key.
pub fn new_key() -> [u8; 32] {
    let mut k = [0u8; 32];
    getrandom::fill(&mut k).expect("the OS random source is available");
    k
}

/// The recovery key as the user sees it: base32, upper case, groups of four.
pub fn recovery_to_text(k: &[u8; 32]) -> String {
    let b32 = data_encoding::BASE32_NOPAD.encode(k);
    b32.as_bytes()
        .chunks(4)
        .map(|c| std::str::from_utf8(c).expect("base32 is ASCII"))
        .collect::<Vec<_>>()
        .join("-")
}

/// Parse a typed recovery key, ignoring case, spaces and dashes.
pub fn recovery_from_text(s: &str) -> Result<[u8; 32]> {
    let clean: String = s
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '-')
        .map(|c| c.to_ascii_uppercase())
        .collect();
    let bytes = data_encoding::BASE32_NOPAD
        .decode(clean.as_bytes())
        .map_err(|_| Error::Invalid("that is not a valid recovery key".into()))?;
    bytes
        .try_into()
        .map_err(|_| Error::Invalid("that is not a valid recovery key".into()))
}

/// Which key is wrapping the space key; part of the AAD so one cannot stand in for the other.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WrapPurpose {
    Pass,
    Recovery,
}

impl WrapPurpose {
    fn aad(self) -> &'static str {
        match self {
            WrapPurpose::Pass => "otherworld-sync wrap/v1|pass",
            WrapPurpose::Recovery => "otherworld-sync wrap/v1|recovery",
        }
    }
}

fn undecryptable() -> Error {
    Error::Secret("sync data could not be decrypted".into())
}

/// Encrypt with a fresh random nonce, which is prepended to the ciphertext.
fn aead_seal(key: &[u8; 32], aad: &[u8], plaintext: &[u8]) -> Vec<u8> {
    let mut nonce = [0u8; NONCE_LEN];
    getrandom::fill(&mut nonce).expect("the OS random source is available");
    let ct = XChaCha20Poly1305::new(key.into())
        .encrypt(XNonce::from_slice(&nonce), Payload { msg: plaintext, aad })
        .expect("encrypting in memory cannot fail");
    let mut out = nonce.to_vec();
    out.extend_from_slice(&ct);
    out
}

fn aead_open(key: &[u8; 32], aad: &[u8], sealed: &[u8]) -> Result<Vec<u8>> {
    if sealed.len() < NONCE_LEN {
        return Err(undecryptable());
    }
    let (nonce, ct) = sealed.split_at(NONCE_LEN);
    XChaCha20Poly1305::new(key.into())
        .decrypt(XNonce::from_slice(nonce), Payload { msg: ct, aad })
        .map_err(|_| undecryptable())
}

/// Protect the space key under a wrap key.
pub fn wrap(wrap_key: &[u8; 32], purpose: WrapPurpose, space_key: &[u8; 32]) -> Vec<u8> {
    aead_seal(wrap_key, purpose.aad().as_bytes(), space_key)
}

/// Recover the space key; fails on the wrong key, the wrong purpose or tampering.
pub fn unwrap(wrap_key: &[u8; 32], purpose: WrapPurpose, wrapped: &[u8]) -> Result<[u8; 32]> {
    aead_open(wrap_key, purpose.aad().as_bytes(), wrapped)?
        .try_into()
        .map_err(|_| undecryptable())
}

/// Derive one app's item keys from the space key.
pub fn app_keys(space_key: &[u8; 32], app: &str) -> AppKeys {
    AppKeys {
        enc: hkdf32(space_key, &format!("otherworld-sync app:{app}")),
        ids: hkdf32(space_key, &format!("otherworld-sync ids:{app}")),
        digest: hkdf32(space_key, &format!("otherworld-sync digest:{app}")),
    }
}

fn item_aad(space_id: &str, app: &str, item_id: &str) -> Vec<u8> {
    format!("otherlook-sync-item/v1|{space_id}|{app}|{item_id}").into_bytes()
}

impl AppKeys {
    /// The server-side name of an item: opaque, but stable for one natural key.
    pub fn item_id(&self, natural_key: &str) -> String {
        let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(&self.ids)
            .expect("HMAC accepts any key length");
        mac.update(natural_key.as_bytes());
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes())
    }

    /// A local fingerprint of an item's plaintext (lowercase hex HMAC-SHA256 under a key from
    /// the space key), to notice changes. Keyed, so a copy of the database can't be used to
    /// test guesses at a synced password.
    pub fn digest(&self, plaintext: &[u8]) -> String {
        let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(&self.digest).expect("HMAC accepts any key length");
        mac.update(plaintext);
        hex(&mac.finalize().into_bytes())
    }

    /// Encrypt an item, bound to its space, app and id.
    pub fn seal(&self, space_id: &str, app: &str, item_id: &str, plaintext: &[u8]) -> Vec<u8> {
        aead_seal(&self.enc, &item_aad(space_id, app, item_id), plaintext)
    }

    /// Decrypt an item; fails if any of the bound context differs or the data was altered.
    pub fn open(&self, space_id: &str, app: &str, item_id: &str, sealed: &[u8]) -> Result<Vec<u8>> {
        aead_open(&self.enc, &item_aad(space_id, app, item_id), sealed)
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn email_is_normalised() {
        assert_eq!(email_hash(" Alex@Example.COM "), email_hash("alex@example.com"));
        assert_eq!(email_norm(" Alex@Example.COM "), "alex@example.com");
    }

    #[test]
    fn pass_keys_are_deterministic_and_distinct() {
        let kdf = Kdf::default();
        let a = derive_pass_keys("alex@example.com", "correct horse", &kdf).unwrap();
        let b = derive_pass_keys("alex@example.com", "correct horse", &kdf).unwrap();
        let c = derive_pass_keys("alex@example.com", "battery staple", &kdf).unwrap();
        assert_eq!(a.auth_key, b.auth_key);
        assert_ne!(a.auth_key, c.auth_key);
        assert_ne!(a.auth_key, a.wrap_key);
    }

    #[test]
    fn kdf_params_are_bounded() {
        let d = Kdf::default();
        let ok = |k: Kdf| derive_pass_keys("a@example.com", "x", &k).is_ok();
        assert!(!ok(Kdf { alg: "argon2i".into(), ..d.clone() }));
        assert!(!ok(Kdf { m: 8, t: 1, p: 1, ..d.clone() }));
        assert!(!ok(Kdf { m: d.m - 1, ..d.clone() }));
        assert!(!ok(Kdf { t: d.t - 1, ..d.clone() }));
        assert!(!ok(Kdf { p: 0, ..d.clone() }));
        assert!(!ok(Kdf { m: 1_048_577, ..d.clone() }));
        assert!(!ok(Kdf { t: 11, ..d.clone() }));
        assert!(!ok(Kdf { p: 5, ..d.clone() }));
        assert!(matches!(
            derive_pass_keys("a@example.com", "x", &Kdf { m: u32::MAX, ..d }),
            Err(Error::Invalid(_))
        ));
    }

    #[test]
    fn pass_key_known_answer() {
        // Generated by this implementation; it must never change, or every existing space
        // becomes unreadable.
        let k = derive_pass_keys("alex@example.com", "correct horse", &Kdf::default()).unwrap();
        assert_eq!(hex(&k.auth_key), "9422169115f5803aea7addf173005c0ce8e75f70ddc5e820824170c16410cd1c");
    }

    #[test]
    fn wrap_round_trips_and_binds_purpose() {
        let pk = derive_recovery_keys(&new_key());
        let space = new_key();
        let w = wrap(&pk.wrap_key, WrapPurpose::Pass, &space);
        assert_eq!(unwrap(&pk.wrap_key, WrapPurpose::Pass, &w).unwrap(), space);
        assert!(unwrap(&pk.wrap_key, WrapPurpose::Recovery, &w).is_err());
        assert!(unwrap(&new_key(), WrapPurpose::Pass, &w).is_err());
    }

    #[test]
    fn recovery_keys_differ_and_text_round_trips() {
        let r = new_key();
        let rk = derive_recovery_keys(&r);
        assert_ne!(rk.auth_key, rk.wrap_key);
        let t = recovery_to_text(&r);
        assert_eq!(t.split('-').count(), 13);
        assert!(t.split('-').take(12).all(|g| g.len() == 4));
        assert_eq!(recovery_from_text(&t).unwrap(), r);
        assert_eq!(recovery_from_text(&t.to_lowercase().replace('-', " ")).unwrap(), r);
        assert!(recovery_from_text("not a key").is_err());
    }

    #[test]
    fn seal_open_round_trips_and_binds_context() {
        let ak = app_keys(&new_key(), "otherlook");
        let s = ak.seal("space1", "otherlook", "item1", b"hello");
        assert_eq!(ak.open("space1", "otherlook", "item1", &s).unwrap(), b"hello");
        assert!(ak.open("space2", "otherlook", "item1", &s).is_err());
        assert!(ak.open("space1", "budget", "item1", &s).is_err());
        assert!(ak.open("space1", "otherlook", "item2", &s).is_err());
        let mut t = s.clone();
        let last = t.len() - 1;
        t[last] ^= 1;
        assert!(ak.open("space1", "otherlook", "item1", &t).is_err());
        let mut t = s.clone();
        t[30] ^= 1;
        assert!(ak.open("space1", "otherlook", "item1", &t).is_err());
        assert!(ak.open("space1", "otherlook", "item1", &s[..10]).is_err());
    }

    #[test]
    fn item_ids_are_stable_url_safe_and_per_app() {
        let k = [7u8; 32];
        let id = app_keys(&k, "otherlook").item_id("setting:theme");
        assert_eq!(id, app_keys(&k, "otherlook").item_id("setting:theme"));
        assert!(id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'));
        assert_ne!(id, app_keys(&k, "budget").item_id("setting:theme"));
    }
}
