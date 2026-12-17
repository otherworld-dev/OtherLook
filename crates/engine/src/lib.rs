//! OtherLook engine: local mail store, MIME handling, IMAP sync and SMTP send.

mod engine;
mod external;
mod folders;
pub mod imap;
#[cfg(not(target_os = "android"))]
pub mod import;
pub mod dav;
mod meeting_mail;
pub mod dav_model;
pub mod mime;
pub mod model;
pub mod oauth;
pub mod ops;
mod outbox;
pub mod partial;
pub mod paths;
pub mod plus;
pub mod secrets;
pub mod settings_sync;
mod smtp;
pub mod snooze;
pub mod store;
mod sync;
#[cfg(target_os = "android")]
mod tls_android;
/// Android's TLS set-up, which the app completes through JNI at start.
#[cfg(target_os = "android")]
pub mod android_tls {
    pub use crate::tls_android::{set_trusted_roots, use_platform_verifier};
}

pub use engine::{Engine, ATTACHMENT_OFFLINE, BACKGROUND_PAUSED_PREFIX, PICTURES_OFFLINE, SOURCE_OFFLINE};
pub use model::*;
#[cfg(not(target_os = "android"))]
pub use secrets::KeyringSecrets;
pub use secrets::{FileSecrets, MemorySecrets, SealedBox, SecretStore};
pub use store::Store;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("database: {0}")]
    Db(#[from] rusqlite::Error),
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("json: {0}")]
    Json(#[from] serde_json::Error),
    #[error("not found: {0}")]
    NotFound(String),
    #[error("{0}")]
    Imap(String),
    #[error("{0}")]
    Smtp(String),
    #[error("{0}")]
    Secret(String),
    #[error("{0}")]
    Invalid(String),
    /// A Nextcloud (CardDAV / CalDAV) server problem: unreachable, refused the password, ...
    #[error("{0}")]
    Dav(String),
}

pub type Result<T> = std::result::Result<T, Error>;
