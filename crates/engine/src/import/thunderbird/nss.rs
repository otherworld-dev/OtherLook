//! Thunderbird's saved passwords: NSS's key4.db (the master key, wrapped with the primary
//! password) and logins.json (each login encrypted with that key).
//!
//! Nothing decrypted here may reach a log, an error message or `Debug` output.

use std::path::Path;

use base64::Engine as _;
use cbc::cipher::{block_padding::Pkcs7, BlockDecryptMut, KeyIvInit};
use hmac::{Hmac, Mac};
use rusqlite::types::ValueRef;
use rusqlite::{Connection, OpenFlags};
use serde::Deserialize;
use sha1::{Digest, Sha1};
use sha2::Sha256;

use super::der::{self, Der};
use crate::{Error, Result};

const OID_PBES2: &str = "1.2.840.113549.1.5.13";
const OID_PBKDF2: &str = "1.2.840.113549.1.5.12";
const OID_HMAC_SHA1: &str = "1.2.840.113549.2.7";
const OID_HMAC_SHA256: &str = "1.2.840.113549.2.9";
const OID_AES256_CBC: &str = "2.16.840.1.101.3.4.1.42";
const OID_PBE_SHA1_3DES: &str = "1.2.840.113549.1.12.5.1.3";
const OID_DES_EDE3_CBC: &str = "1.2.840.113549.3.7";

/// More PBKDF2 rounds than this is not a real key store (NSS uses 10,000).
const MAX_ITERATIONS: u64 = 10_000_000;

/// A profile's unlocked password store. Holds the master key; prints nothing secret.
pub struct Logins {
    /// Master keys from key4.db, by their CKA_ID.
    keys: Vec<(Vec<u8>, Vec<u8>)>,
    entries: Vec<Entry>,
}

/// One logins.json entry, still encrypted.
struct Entry {
    origin: String,
    username: String,
    password: String,
}

impl std::fmt::Debug for Logins {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Logins")
            .field("logins", &self.entries.len())
            .field("keys", &self.keys.len())
            .finish()
    }
}

/// The result of opening a profile's password store.
#[derive(Debug)]
pub enum Unlock {
    Open(Logins),
    /// The store has a primary password and none was given.
    NeedsPrimaryPassword,
    /// The primary password given is not the right one.
    WrongPrimaryPassword,
    /// The profile has no key4.db or no logins.json.
    NoStore,
}

/// Open a profile's password store, reading a copy of key4.db so the profile is never touched.
/// With no primary password, tries the empty one Thunderbird uses when none is set.
pub fn unlock(profile: &Path, primary_password: Option<&str>) -> Result<Unlock> {
    let key4 = profile.join("key4.db");
    let logins_json = profile.join("logins.json");
    if !key4.is_file() || !logins_json.is_file() {
        return Ok(Unlock::NoStore);
    }
    let entries = read_logins(&logins_json)?;
    let store = read_key4(profile)?;
    let password = primary_password.unwrap_or("").as_bytes();

    let check = pbe_decrypt(&store.check, &store.global_salt, password)?;
    if check.as_deref() != Some(b"password-check".as_slice()) {
        return Ok(if primary_password.is_none() {
            Unlock::NeedsPrimaryPassword
        } else {
            Unlock::WrongPrimaryPassword
        });
    }

    // Rows that are not a key wrapped this way (or fail to unpad) are skipped.
    let keys = store
        .private_keys
        .into_iter()
        .filter_map(
            |(a11, a102)| match pbe_decrypt(&a11, &store.global_salt, password) {
                Ok(Some(key)) => Some((a102, key)),
                _ => None,
            },
        )
        .collect();
    Ok(Unlock::Open(Logins { keys, entries }))
}

impl Logins {
    /// The saved password for `origin` (e.g. `imap://imap.example.com`) and `username`. When no
    /// login has that username but the origin has exactly one with no username, that one.
    pub fn password_for(&self, origin: &str, username: &str) -> Option<String> {
        let origin = origin.trim();
        let mut no_username = Vec::new();
        for entry in self
            .entries
            .iter()
            .filter(|e| e.origin.trim().eq_ignore_ascii_case(origin))
        {
            let Some(user) = self.decrypt_field(&entry.username) else {
                continue;
            };
            if user == username {
                if let Some(password) = self.decrypt_field(&entry.password) {
                    return Some(password);
                }
            } else if user.is_empty() {
                no_username.push(entry);
            }
        }
        match no_username.as_slice() {
            [only] => self.decrypt_field(&only.password),
            _ => None,
        }
    }

    pub fn has_password_for(&self, origin: &str, username: &str) -> bool {
        self.password_for(origin, username).is_some()
    }

    /// Decrypt an `encryptedUsername` / `encryptedPassword` value: base64 of
    /// `SEQUENCE { OCTET key_id, SEQUENCE { OID cipher, OCTET iv }, OCTET ciphertext }`.
    fn decrypt_field(&self, b64: &str) -> Option<String> {
        let blob = base64::engine::general_purpose::STANDARD
            .decode(b64.trim())
            .ok()?;
        let top = der::parse(&blob).ok()?;
        let [key_id, alg, ct] = top.children().ok()?[..] else {
            return None;
        };
        let (key_id, ct) = (key_id.octets().ok()?, ct.octets().ok()?);
        let [cipher, iv] = alg.children().ok()?[..] else {
            return None;
        };
        let (cipher, iv) = (cipher.oid().ok()?, iv.octets().ok()?);

        // The key the login names first; then the others, in case the id does not match.
        let named = self.keys.iter().filter(|(id, _)| id.as_slice() == key_id);
        let others = self.keys.iter().filter(|(id, _)| id.as_slice() != key_id);
        named.chain(others).find_map(|(_, key)| {
            let plain = match cipher.as_str() {
                OID_DES_EDE3_CBC => des3_cbc(key.get(..24)?, iv, ct)?,
                OID_AES256_CBC => aes256_cbc(key.get(..32)?, iv, ct)?,
                _ => return None,
            };
            String::from_utf8(plain).ok()
        })
    }
}

#[derive(Deserialize)]
struct LoginsFile {
    #[serde(default)]
    logins: Vec<LoginJson>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LoginJson {
    #[serde(default)]
    hostname: Option<String>,
    #[serde(default)]
    encrypted_username: Option<String>,
    #[serde(default)]
    encrypted_password: Option<String>,
}

fn read_logins(path: &Path) -> Result<Vec<Entry>> {
    let bytes = std::fs::read(path)
        .map_err(|e| Error::Invalid(format!("Could not read logins.json in the profile: {e}")))?;
    let file: LoginsFile = serde_json::from_slice(&bytes)
        .map_err(|e| Error::Invalid(format!("Could not read logins.json in the profile: {e}")))?;
    Ok(file
        .logins
        .into_iter()
        .filter_map(|l| {
            Some(Entry {
                origin: l.hostname?,
                username: l.encrypted_username?,
                password: l.encrypted_password?,
            })
        })
        .collect())
}

/// What unlocking needs from key4.db.
struct Key4 {
    global_salt: Vec<u8>,
    /// The encrypted `password-check` value.
    check: Vec<u8>,
    /// (`a11` encrypted key, `a102` CKA_ID) for each `nssPrivate` row.
    private_keys: Vec<(Vec<u8>, Vec<u8>)>,
}

/// Copy key4.db (and its -wal / -shm) to a temporary folder and read it there.
fn read_key4(profile: &Path) -> Result<Key4> {
    let fail = |e: &dyn std::fmt::Display| {
        Error::Invalid(format!(
            "Could not read Thunderbird's key store (key4.db): {e}"
        ))
    };
    let dir = tempfile::Builder::new()
        .prefix("otherlook-tb-")
        .tempdir()
        .map_err(|e| fail(&e))?;
    for name in ["key4.db", "key4.db-wal", "key4.db-shm"] {
        let from = profile.join(name);
        if from.is_file() {
            std::fs::copy(&from, dir.path().join(name)).map_err(|e| fail(&e))?;
        }
    }
    let copy = dir.path().join("key4.db");
    let read = |flags: OpenFlags| -> rusqlite::Result<Key4> {
        let db = Connection::open_with_flags(&copy, flags)?;
        let (global_salt, check) = db.query_row(
            "SELECT item1, item2 FROM metaData WHERE id = 'password'",
            [],
            |r| Ok((blob(r.get_ref(0)?), blob(r.get_ref(1)?))),
        )?;
        let mut stmt = db.prepare("SELECT a11, a102 FROM nssPrivate")?;
        let private_keys = stmt
            .query_map([], |r| Ok((blob(r.get_ref(0)?), blob(r.get_ref(1)?))))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(Key4 {
            global_salt,
            check,
            private_keys,
        })
    };
    // Read-only first; a WAL-mode copy without its -shm may need write access, and it is ours.
    let ro = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let rw = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    read(ro).or_else(|_| read(rw)).map_err(|e| fail(&e))
}

fn blob(v: ValueRef<'_>) -> Vec<u8> {
    match v {
        ValueRef::Blob(b) | ValueRef::Text(b) => b.to_vec(),
        _ => Vec::new(),
    }
}

fn unsupported(what: &str) -> Error {
    Error::Invalid(format!(
        "Thunderbird's key store uses encryption OtherLook doesn't support ({what})."
    ))
}

/// Decrypt one of key4.db's password-protected values:
/// `SEQUENCE { SEQUENCE { OID scheme, params }, OCTET ciphertext }`.
/// `Ok(None)` when it does not decrypt cleanly (the wrong password); `Err` when the value is
/// not in a form OtherLook understands.
fn pbe_decrypt(blob: &[u8], global_salt: &[u8], password: &[u8]) -> Result<Option<Vec<u8>>> {
    let top = der::parse(blob)?;
    let [alg, ct] = top.children()?[..] else {
        return Err(unsupported("layout"));
    };
    let ct = ct.octets()?;
    let [scheme, params] = alg.children()?[..] else {
        return Err(unsupported("layout"));
    };
    match scheme.oid()?.as_str() {
        OID_PBES2 => pbes2(params, ct, global_salt, password),
        OID_PBE_SHA1_3DES => pbe_sha1_3des(params, ct, global_salt, password),
        other => Err(unsupported(other)),
    }
}

/// PBES2: PBKDF2 over SHA1(global salt + password), then AES-256-CBC.
fn pbes2(
    params: Der<'_>,
    ct: &[u8],
    global_salt: &[u8],
    password: &[u8],
) -> Result<Option<Vec<u8>>> {
    let [kdf, enc] = params.children()?[..] else {
        return Err(unsupported("PBES2 parameters"));
    };
    let [kdf_oid, kdf_params] = kdf.children()?[..] else {
        return Err(unsupported("PBES2 key derivation"));
    };
    if kdf_oid.oid()? != OID_PBKDF2 {
        return Err(unsupported(&kdf_oid.oid()?));
    }
    // PBKDF2-params: salt, iterationCount, keyLength OPTIONAL, prf DEFAULT hmacWithSHA1.
    let kdf_params = kdf_params.children()?;
    let (Some(salt), Some(iterations)) = (kdf_params.first(), kdf_params.get(1)) else {
        return Err(unsupported("PBKDF2 parameters"));
    };
    let (salt, iterations) = (salt.octets()?, iterations.integer()?);
    if iterations == 0 || iterations > MAX_ITERATIONS {
        return Err(unsupported("PBKDF2 iteration count"));
    }
    let mut prf = OID_HMAC_SHA1.to_string();
    for p in &kdf_params[2..] {
        if p.tag == der::INTEGER {
            if p.integer()? != 32 {
                return Err(unsupported("PBKDF2 key length"));
            }
        } else if let Some(oid) = p.children()?.first() {
            prf = oid.oid()?;
        }
    }

    let [enc_oid, iv] = enc.children()?[..] else {
        return Err(unsupported("PBES2 cipher"));
    };
    if enc_oid.oid()? != OID_AES256_CBC {
        return Err(unsupported(&enc_oid.oid()?));
    }
    // NSS stores 14 bytes; the IV is those after an OCTET STRING header (04 0e).
    let iv = iv.octets()?;
    let iv = if iv.len() == 14 {
        [&[0x04, 0x0e], iv].concat()
    } else {
        iv.to_vec()
    };

    let k = Sha1::new()
        .chain_update(global_salt)
        .chain_update(password)
        .finalize();
    let mut key = [0u8; 32];
    let rounds = u32::try_from(iterations).map_err(|_| unsupported("PBKDF2 iteration count"))?;
    match prf.as_str() {
        OID_HMAC_SHA256 => pbkdf2::pbkdf2_hmac::<Sha256>(&k, salt, rounds, &mut key),
        OID_HMAC_SHA1 => pbkdf2::pbkdf2_hmac::<Sha1>(&k, salt, rounds, &mut key),
        other => return Err(unsupported(other)),
    }
    Ok(aes256_cbc(&key, &iv, ct))
}

/// NSS's pbeWithSha1AndTripleDES-CBC, as used by older key stores.
fn pbe_sha1_3des(
    params: Der<'_>,
    ct: &[u8],
    global_salt: &[u8],
    password: &[u8],
) -> Result<Option<Vec<u8>>> {
    let Some(entry_salt) = params.children()?.first().copied() else {
        return Err(unsupported("3DES parameters"));
    };
    let entry_salt = entry_salt.octets()?;
    let hp = Sha1::new()
        .chain_update(global_salt)
        .chain_update(password)
        .finalize();
    let mut pes = entry_salt.to_vec();
    if pes.len() < 20 {
        pes.resize(20, 0);
    }
    let chp = Sha1::new()
        .chain_update(hp)
        .chain_update(entry_salt)
        .finalize();
    let k1 = hmac_sha1(&chp, &[&pes, entry_salt]);
    let tk = hmac_sha1(&chp, &[&pes]);
    let k2 = hmac_sha1(&chp, &[&tk, entry_salt]);
    let k = [k1, k2].concat();
    Ok(des3_cbc(&k[..24], &k[32..40], ct))
}

fn hmac_sha1(key: &[u8], parts: &[&[u8]]) -> Vec<u8> {
    let mut mac = Hmac::<Sha1>::new_from_slice(key).expect("HMAC takes a key of any length");
    for p in parts {
        mac.update(p);
    }
    mac.finalize().into_bytes().to_vec()
}

/// AES-256-CBC with PKCS#7 padding; `None` if the key, IV or padding is wrong.
fn aes256_cbc(key: &[u8], iv: &[u8], ct: &[u8]) -> Option<Vec<u8>> {
    cbc::Decryptor::<aes::Aes256>::new_from_slices(key, iv)
        .ok()?
        .decrypt_padded_vec_mut::<Pkcs7>(ct)
        .ok()
}

/// 3DES-CBC (EDE, 24-byte key) with PKCS#7 padding; `None` if anything is wrong.
fn des3_cbc(key: &[u8], iv: &[u8], ct: &[u8]) -> Option<Vec<u8>> {
    cbc::Decryptor::<des::TdesEde3>::new_from_slices(key, iv)
        .ok()?
        .decrypt_padded_vec_mut::<Pkcs7>(ct)
        .ok()
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::time::SystemTime;

    const FIXTURE_PASSWORDS: [&str; 5] = [
        "fixture-pass-1",
        "fixture-pass-2",
        "fixture-pass-3",
        "fixture-pass-4",
        "fixture-pass-5",
    ];

    fn fixture(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/thunderbird")
            .join(name)
    }

    fn open(profile: &Path, primary: Option<&str>) -> Logins {
        match unlock(profile, primary).unwrap() {
            Unlock::Open(logins) => logins,
            other => panic!("expected the store to open, got {other:?}"),
        }
    }

    #[test]
    fn decrypts_aes_without_primary_password() {
        let logins = open(&fixture("aes-nopw"), None);
        assert_eq!(
            logins
                .password_for("imap://imap.example.com", "alex@example.com")
                .as_deref(),
            Some("fixture-pass-1")
        );
        assert!(logins.has_password_for("imap://mail.example.org", "sam@example.org"));
    }

    #[test]
    fn decrypts_3des_profile() {
        let logins = open(&fixture("3des-nopw"), None);
        assert_eq!(
            logins
                .password_for("imap://imap.example.com", "alex@example.com")
                .as_deref(),
            Some("fixture-pass-1")
        );
        assert_eq!(
            logins
                .password_for("imap://mail.example.org", "sam@example.org")
                .as_deref(),
            Some("fixture-pass-2")
        );
    }

    #[test]
    fn needs_primary_password() {
        let profile = fixture("aes-pw");
        assert!(matches!(
            unlock(&profile, None).unwrap(),
            Unlock::NeedsPrimaryPassword
        ));
        let logins = open(&profile, Some("fixture-primary"));
        assert_eq!(
            logins
                .password_for("imap://imap.example.com", "alex@example.com")
                .as_deref(),
            Some("fixture-pass-1")
        );
    }

    #[test]
    fn wrong_primary_password_is_reported() {
        assert!(matches!(
            unlock(&fixture("aes-pw"), Some("nope")).unwrap(),
            Unlock::WrongPrimaryPassword
        ));
    }

    #[test]
    fn login_matched_by_host_and_username() {
        let logins = open(&fixture("aes-nopw"), None);
        assert_eq!(
            logins
                .password_for("imap://imap.example.com", "alex.other@example.com")
                .as_deref(),
            Some("fixture-pass-4")
        );
        assert_eq!(
            logins
                .password_for("IMAP://Imap.Example.com", "alex@example.com")
                .as_deref(),
            Some("fixture-pass-1")
        );
        assert_eq!(
            logins.password_for("imap://imap.example.com", "nobody@example.com"),
            None
        );
        assert!(!logins.has_password_for("imap://imap.example.com", "nobody@example.com"));
        assert_eq!(
            logins.password_for("imap://unknown.example.com", "alex@example.com"),
            None
        );
    }

    #[test]
    fn smtp_origin_lookup() {
        let logins = open(&fixture("aes-nopw"), None);
        assert_eq!(
            logins
                .password_for("smtp://mail.example.org", "sam.smtp@example.org")
                .as_deref(),
            Some("fixture-pass-3")
        );
        assert_eq!(
            logins
                .password_for("smtp://smtp.example.com", "alex@example.com")
                .as_deref(),
            Some("fixture-pass-1")
        );
    }

    #[test]
    fn single_login_without_username_is_used() {
        let logins = open(&fixture("aes-nopw"), None);
        assert_eq!(
            logins
                .password_for("smtp://relay.example.test", "alex@example.com")
                .as_deref(),
            Some("fixture-pass-5")
        );
    }

    #[test]
    fn reads_key4_copy_not_original() {
        let dir = tempfile::tempdir().unwrap();
        for f in ["key4.db", "logins.json", "prefs.js"] {
            std::fs::copy(fixture("aes-nopw").join(f), dir.path().join(f)).unwrap();
        }
        std::fs::write(dir.path().join("key4.db-wal"), b"").unwrap();
        let snapshot = |p: &Path| -> Vec<(String, Vec<u8>, SystemTime)> {
            let mut files: Vec<_> = std::fs::read_dir(p)
                .unwrap()
                .map(|e| e.unwrap().path())
                .map(|f| {
                    let name = f.file_name().unwrap().to_string_lossy().into_owned();
                    let bytes = std::fs::read(&f).unwrap();
                    let mtime = std::fs::metadata(&f).unwrap().modified().unwrap();
                    (name, bytes, mtime)
                })
                .collect();
            files.sort_by(|a, b| a.0.cmp(&b.0));
            files
        };
        let before = snapshot(dir.path());
        let logins = open(dir.path(), None);
        assert!(logins.has_password_for("imap://imap.example.com", "alex@example.com"));
        drop(logins);
        assert_eq!(snapshot(dir.path()), before);
    }

    #[test]
    fn no_store() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::copy(
            fixture("aes-nopw").join("logins.json"),
            dir.path().join("logins.json"),
        )
        .unwrap();
        assert!(matches!(unlock(dir.path(), None).unwrap(), Unlock::NoStore));

        let dir = tempfile::tempdir().unwrap();
        std::fs::copy(
            fixture("aes-nopw").join("key4.db"),
            dir.path().join("key4.db"),
        )
        .unwrap();
        assert!(matches!(unlock(dir.path(), None).unwrap(), Unlock::NoStore));
    }

    #[test]
    fn debug_hides_secrets() {
        let logins = open(&fixture("aes-nopw"), None);
        let shown = format!(
            "{logins:?} {:?}",
            Unlock::Open(open(&fixture("3des-nopw"), None))
        );
        for secret in FIXTURE_PASSWORDS {
            assert!(!shown.contains(secret), "{shown}");
        }
        assert!(!shown.contains("example"), "{shown}");
    }

    /// The fixture prefs.js files describe Alex and Sam, for the tests further on.
    #[test]
    fn fixture_prefs_read_as_accounts() {
        for name in ["aes-nopw", "aes-pw", "3des-nopw"] {
            let (accounts, notes) = super::super::read_accounts(&fixture(name)).unwrap();
            assert!(notes.is_empty(), "{notes:?}");
            assert_eq!(accounts.len(), 2);
            let (alex, sam) = (&accounts[0], &accounts[1]);
            assert_eq!(alex.key, "account1");
            assert_eq!(alex.input.email, "alex@example.com");
            assert_eq!(alex.input.display_name, "Alex Example");
            assert_eq!(alex.input.username, "alex@example.com");
            assert_eq!(alex.input.imap_host, "imap.example.com");
            assert_eq!(alex.input.smtp_host, "smtp.example.com");
            assert_eq!(alex.smtp_username, None);
            assert_eq!(alex.imap_origin, "imap://imap.example.com");
            assert_eq!(alex.smtp_origin.as_deref(), Some("smtp://smtp.example.com"));
            assert!(alex
                .signature
                .as_ref()
                .is_some_and(|s| s.body_html.contains("Alex Example")));
            assert_eq!(sam.key, "account2");
            assert_eq!(sam.input.email, "sam@example.org");
            assert_eq!(sam.input.display_name, "Sam Sample");
            assert_eq!(sam.input.username, "sam@example.org");
            assert_eq!(sam.input.imap_host, "mail.example.org");
            assert_eq!(sam.input.smtp_host, "mail.example.org");
            assert_eq!(sam.smtp_username.as_deref(), Some("sam.smtp@example.org"));
            assert_eq!(sam.imap_origin, "imap://mail.example.org");
            assert_eq!(sam.smtp_origin.as_deref(), Some("smtp://mail.example.org"));
            assert!(sam.signature.is_none());
        }
    }

    /// Run by hand against a real profile; prints counts only, never a name, host, login or
    /// password:
    /// `OTHERLOOK_TB_PROFILE="<profile dir>" cargo test -p otherlook-engine real_profile_smoke -- --ignored --nocapture`
    /// (with `OTHERLOOK_TB_PRIMARY` set too if the profile has a primary password).
    #[test]
    #[ignore]
    fn real_profile_smoke() {
        use std::collections::BTreeMap;

        let profile = std::env::var("OTHERLOOK_TB_PROFILE").expect("set OTHERLOOK_TB_PROFILE");
        let primary = std::env::var("OTHERLOOK_TB_PRIMARY").ok();
        let profile = Path::new(&profile);

        // The key store's scheme: the OID of the password-check value's wrapping.
        match read_key4(profile) {
            Ok(store) => {
                let scheme = der::parse(&store.check)
                    .ok()
                    .and_then(|t| t.children().ok()?.first().copied())
                    .and_then(|a| a.children().ok()?.first().copied())
                    .and_then(|o| o.oid().ok());
                let name = match scheme.as_deref() {
                    Some(OID_PBES2) => "PBES2 (AES)",
                    Some(OID_PBE_SHA1_3DES) => "3DES-PBE",
                    Some(_) => "other",
                    None => "unreadable",
                };
                println!("key store scheme: {name}; {} nssPrivate rows", store.private_keys.len());
            }
            Err(_) => println!("key4.db could not be read"),
        }

        match unlock(profile, primary.as_deref()) {
            Ok(Unlock::Open(logins)) => {
                let n = logins.entries.len();
                let m = logins
                    .entries
                    .iter()
                    .filter(|e| {
                        logins.decrypt_field(&e.username).is_some()
                            && logins.decrypt_field(&e.password).is_some()
                    })
                    .count();
                let mut ciphers: BTreeMap<&str, usize> = BTreeMap::new();
                for e in &logins.entries {
                    let oid = base64::engine::general_purpose::STANDARD
                        .decode(e.password.trim())
                        .ok()
                        .and_then(|b| {
                            let top = der::parse(&b).ok()?;
                            let alg = *top.children().ok()?.get(1)?;
                            alg.children().ok()?.first()?.oid().ok()
                        });
                    let label = match oid.as_deref() {
                        Some(OID_DES_EDE3_CBC) => "3DES",
                        Some(OID_AES256_CBC) => "AES-256",
                        Some(_) => "other",
                        None => "unreadable",
                    };
                    *ciphers.entry(label).or_default() += 1;
                }
                println!(
                    "unlocked; {} private keys decrypted; {n} logins, {m} decrypted; by cipher: {ciphers:?}",
                    logins.keys.len()
                );
            }
            Ok(Unlock::NeedsPrimaryPassword) => println!("needs the primary password"),
            Ok(Unlock::WrongPrimaryPassword) => println!("wrong primary password"),
            Ok(Unlock::NoStore) => println!("no key4.db or logins.json in that folder"),
            Err(_) => println!("the password store could not be unlocked"),
        }

        // What a scan makes of the profile, against a throwaway engine with no accounts.
        let dir = tempfile::tempdir().unwrap();
        let engine = crate::engine::Engine::new(
            &dir.path().join("smoke.db"),
            std::sync::Arc::new(crate::MemorySecrets::new()),
        )
        .unwrap();
        match engine.scan_thunderbird(profile, primary.as_deref()) {
            Ok(scan) => {
                let mut counts: BTreeMap<String, usize> = BTreeMap::new();
                for a in &scan.accounts {
                    *counts.entry(format!("{:?}", a.status)).or_default() += 1;
                }
                println!(
                    "scan: {} accounts {counts:?}; locked {}, wrong password {}, {} notes",
                    scan.accounts.len(),
                    scan.locked,
                    scan.wrong_password,
                    scan.notes.len()
                );
            }
            Err(_) => println!("the profile could not be scanned"),
        }
    }
}
