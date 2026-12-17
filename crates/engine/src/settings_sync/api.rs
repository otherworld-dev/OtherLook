//! The settings-sync wire types and the `SyncApi` trait.
//!
//! Field names and codes follow the API contract in the settings-sync design doc. Binary values
//! (keys, wrapped keys, blobs) travel as standard base64 with padding.

use serde::{Deserialize, Serialize};

use super::crypto::Kdf;

/// Serde helper: `Vec<u8>` as a standard base64 string.
pub mod b64 {
    use base64::{engine::general_purpose::STANDARD, Engine};
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(bytes: &[u8], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&STANDARD.encode(bytes))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        let text = String::deserialize(d)?;
        STANDARD.decode(text.as_bytes()).map_err(serde::de::Error::custom)
    }
}

/// `applied` goes over the wire as `[{id, seq}]` but is handled as `(id, seq)` pairs.
mod applied {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    #[derive(Serialize, Deserialize)]
    struct Entry {
        id: String,
        seq: i64,
    }

    pub fn serialize<S: Serializer>(v: &[(String, i64)], s: S) -> Result<S::Ok, S::Error> {
        let entries: Vec<Entry> = v.iter().map(|(id, seq)| Entry { id: id.clone(), seq: *seq }).collect();
        entries.serialize(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<(String, i64)>, D::Error> {
        let entries = Vec::<Entry>::deserialize(d)?;
        Ok(entries.into_iter().map(|e| (e.id, e.seq)).collect())
    }
}

/// An app name: `^[a-z][a-z0-9-]{1,31}$`.
pub fn valid_app(app: &str) -> bool {
    let b = app.as_bytes();
    (2..=32).contains(&b.len())
        && b[0].is_ascii_lowercase()
        && b[1..].iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
}

/// An item or session id: `^[A-Za-z0-9_-]{1,128}$`.
pub fn valid_item_id(id: &str) -> bool {
    (1..=128).contains(&id.len()) && id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
}
/// Why a sync call failed. Codes are the contract's `error` strings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyncError {
    /// 401 `bad_credentials` (wrong passphrase or recovery key, or unknown email).
    BadCredentials,
    /// 401 `session_invalid`: the token was revoked or never existed.
    SessionInvalid,
    /// 409 `exists`: a space already exists for this email.
    Exists,
    /// 402 with its code: `licence_inactive`, `licence_not_entitled` or `licence_seats_full`.
    Licence(String),
    /// 403 `read_only`: the space is paused or lapsed.
    ReadOnly,
    /// 413 with its code: `blob_too_large`, `space_full` or `too_many_items`.
    TooLarge(String),
    /// 429 `rate_limited`.
    RateLimited,
    /// The server could not be reached (connection error or timeout).
    Offline(String),
    /// Any other status, with the server's message.
    Server(u16, String),
}

impl std::fmt::Display for SyncError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SyncError::BadCredentials => write!(f, "Wrong email or passphrase"),
            SyncError::SessionInvalid => write!(f, "This device has been signed out of sync"),
            SyncError::Exists => write!(f, "A sync space already exists for this email"),
            SyncError::Licence(code) => write!(f, "{}", licence_message(code)),
            SyncError::ReadOnly => write!(f, "Sync is read-only until the licence is renewed"),
            SyncError::TooLarge(code) => write!(f, "{}", too_large_message(code)),
            SyncError::RateLimited => write!(f, "Too many attempts, try again in a few minutes"),
            SyncError::Offline(why) => write!(f, "Can't reach Otherworld Web Services: {why}"),
            SyncError::Server(status, msg) => write!(f, "Otherworld Web Services error {status}: {msg}"),
        }
    }
}

impl std::error::Error for SyncError {}

fn licence_message(code: &str) -> String {
    match code {
        "licence_inactive" => "That licence key isn't active".into(),
        "licence_not_entitled" => "That licence doesn't include settings sync".into(),
        "licence_seats_full" => "All the seats on that licence are in use".into(),
        other => format!("Licence problem: {other}"),
    }
}

fn too_large_message(code: &str) -> String {
    match code {
        "blob_too_large" => "A setting is too large to sync".into(),
        "space_full" => "Your sync space is full".into(),
        "too_many_items" => "Too many items to sync for this app".into(),
        other => format!("Too much data to sync: {other}"),
    }
}

impl From<SyncError> for crate::Error {
    fn from(e: SyncError) -> Self {
        crate::Error::Invalid(e.to_string())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SpaceState {
    Active,
    Paused,
    Lapsed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Limits {
    pub max_bytes: u64,
    pub max_blob_bytes: u64,
    pub max_items_per_app: u64,
    pub max_sessions: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LicenceInfo {
    pub linked: bool,
    /// The last 4 characters of the linked key.
    pub key_hint: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    pub state: SpaceState,
    pub delete_at: Option<String>,
    pub bytes_used: u64,
    pub item_count: u64,
    pub limits: Limits,
    pub licence: LicenceInfo,
}

/// One stored item. Conflicts carry no timestamp on the wire, so `updated_at` may be empty.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteItem {
    pub id: String,
    pub seq: i64,
    #[serde(with = "b64")]
    pub blob: Vec<u8>,
    #[serde(default)]
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Change {
    pub id: String,
    /// 0 means the client believes the item is new.
    pub base_seq: i64,
    #[serde(with = "b64")]
    pub blob: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PushResult {
    /// `(id, new seq)` for every change that applied.
    #[serde(with = "applied")]
    pub applied: Vec<(String, i64)>,
    /// The current server version of every item whose change was stale.
    pub conflicts: Vec<RemoteItem>,
    pub max_seq: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Page {
    pub items: Vec<RemoteItem>,
    pub max_seq: i64,
    pub more: bool,
}

/// Everything needed to create a space (`POST /v1/sync/spaces`).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateSpace {
    pub email_hash: String,
    #[serde(with = "b64")]
    pub auth_key: Vec<u8>,
    #[serde(with = "b64")]
    pub recovery_auth_key: Vec<u8>,
    #[serde(with = "b64")]
    pub wrapped_key_pass: Vec<u8>,
    #[serde(with = "b64")]
    pub wrapped_key_recovery: Vec<u8>,
    pub kdf: Kdf,
    pub device_label: String,
    pub licence_key: String,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Session {
    pub space_id: String,
    pub session_id: String,
    pub session_token: String,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SignIn {
    #[serde(flatten)]
    pub session: Session,
    #[serde(with = "b64")]
    pub wrapped_key_pass: Vec<u8>,
    pub kdf: Kdf,
    pub status: Status,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceInfo {
    pub id: String,
    pub device_label: String,
    pub created_at: String,
    pub last_seen_at: String,
    pub current: bool,
}

/// The reply to `recover/start`: the recovery-wrapped key and the KDF it was made with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecoverStart {
    #[serde(with = "b64")]
    pub wrapped_key_recovery: Vec<u8>,
    pub kdf: Kdf,
}

/// `POST /v1/sync/recover`: set a new passphrase using the recovery key.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Recover {
    pub email_hash: String,
    #[serde(with = "b64")]
    pub recovery_auth_key: Vec<u8>,
    #[serde(with = "b64")]
    pub new_auth_key: Vec<u8>,
    #[serde(with = "b64")]
    pub new_wrapped_key_pass: Vec<u8>,
    pub kdf: Kdf,
    pub device_label: String,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Recovered {
    #[serde(flatten)]
    pub session: Session,
    pub status: Status,
}

/// `PUT /v1/sync/passphrase`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangePassphrase {
    #[serde(with = "b64")]
    pub auth_key: Vec<u8>,
    #[serde(with = "b64")]
    pub new_auth_key: Vec<u8>,
    #[serde(with = "b64")]
    pub new_wrapped_key_pass: Vec<u8>,
    pub kdf: Kdf,
}

/// `PUT /v1/sync/recovery`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangeRecovery {
    #[serde(with = "b64")]
    pub auth_key: Vec<u8>,
    #[serde(with = "b64")]
    pub new_recovery_auth_key: Vec<u8>,
    #[serde(with = "b64")]
    pub new_wrapped_key_recovery: Vec<u8>,
}

/// What a secret field prints as in `Debug` output.
const REDACTED: &str = "<redacted>";

impl std::fmt::Debug for CreateSpace {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CreateSpace")
            .field("email_hash", &self.email_hash)
            .field("auth_key", &REDACTED)
            .field("recovery_auth_key", &REDACTED)
            .field("wrapped_key_pass", &REDACTED)
            .field("wrapped_key_recovery", &REDACTED)
            .field("kdf", &self.kdf)
            .field("device_label", &self.device_label)
            .field("licence_key", &REDACTED)
            .finish()
    }
}

impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Session")
            .field("space_id", &self.space_id)
            .field("session_id", &self.session_id)
            .field("session_token", &REDACTED)
            .finish()
    }
}

impl std::fmt::Debug for SignIn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SignIn")
            .field("session", &self.session)
            .field("wrapped_key_pass", &REDACTED)
            .field("kdf", &self.kdf)
            .field("status", &self.status)
            .finish()
    }
}

impl std::fmt::Debug for Recover {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Recover")
            .field("email_hash", &self.email_hash)
            .field("recovery_auth_key", &REDACTED)
            .field("new_auth_key", &REDACTED)
            .field("new_wrapped_key_pass", &REDACTED)
            .field("kdf", &self.kdf)
            .field("device_label", &self.device_label)
            .finish()
    }
}

impl std::fmt::Debug for Recovered {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Recovered")
            .field("session", &self.session)
            .field("status", &self.status)
            .finish()
    }
}

impl std::fmt::Debug for ChangePassphrase {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChangePassphrase")
            .field("auth_key", &REDACTED)
            .field("new_auth_key", &REDACTED)
            .field("new_wrapped_key_pass", &REDACTED)
            .field("kdf", &self.kdf)
            .finish()
    }
}

impl std::fmt::Debug for ChangeRecovery {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChangeRecovery")
            .field("auth_key", &REDACTED)
            .field("new_recovery_auth_key", &REDACTED)
            .field("new_wrapped_key_recovery", &REDACTED)
            .finish()
    }
}

/// One method per endpoint. Session-authenticated methods take the session token.
#[async_trait::async_trait]
pub trait SyncApi: Send + Sync {
    async fn prelogin(&self, email_hash: &str) -> Result<Kdf, SyncError>;
    async fn create_space(&self, req: &CreateSpace) -> Result<Session, SyncError>;
    async fn sign_in(&self, email_hash: &str, auth_key: &[u8], device_label: &str) -> Result<SignIn, SyncError>;
    async fn devices(&self, token: &str) -> Result<Vec<DeviceInfo>, SyncError>;
    async fn revoke_device(&self, token: &str, session_id: &str) -> Result<(), SyncError>;
    async fn recover_start(&self, email_hash: &str, recovery_auth_key: &[u8]) -> Result<RecoverStart, SyncError>;
    async fn recover(&self, req: &Recover) -> Result<Recovered, SyncError>;
    async fn change_passphrase(&self, token: &str, req: &ChangePassphrase) -> Result<(), SyncError>;
    async fn change_recovery(&self, token: &str, req: &ChangeRecovery) -> Result<(), SyncError>;
    async fn link_licence(&self, token: &str, licence_key: &str) -> Result<Status, SyncError>;
    async fn unlink_licence(&self, token: &str) -> Result<(), SyncError>;
    async fn status(&self, token: &str) -> Result<Status, SyncError>;
    /// Items with a seq above `since`, oldest first, at most `limit` (the server caps it at 500).
    async fn pull(&self, token: &str, app: &str, since: i64, limit: u32) -> Result<Page, SyncError>;
    async fn push(&self, token: &str, app: &str, changes: Vec<Change>) -> Result<PushResult, SyncError>;
    async fn delete_space(&self, token: &str) -> Result<(), SyncError>;
}