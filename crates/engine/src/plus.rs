//! OtherLook Plus: the paid tier. A Plus licence key (sold through Otherworld Web Services) unlocks
//! settings sync, the Claude (MCP) server and more than [`FREE_MAIL_ACCOUNTS`] mail accounts.
//!
//! The key lives in the keychain as the named secret [`KEY_SECRET`]. What the server last said
//! about it is cached in the machine-local setting [`STATE_SETTING`] (never synced), so the app
//! and `otherlook-mcp` can both decide without a network call. The app asks the server
//! `GET /v1/otherlook/plus` at start and once a day:
//!
//! - 200 `{status:"active", tier, periodEnd}`: Plus, valid until `periodEnd` (the server keeps
//!   it in the future while the key is active; it is a "check again before" date, not the
//!   renewal date).
//! - 401 `{code:"invalid"}`: the key is missing or unknown.
//! - 403 `{code:"inactive", reason:"paused"|"revoked"}` or `{code:"not_entitled"}`.
//!
//! Anything else (5xx, timeouts, no network) is "no answer": the cached state stays as it was,
//! so a server problem never locks anyone out. A cached "active" holds for [`GRACE_DAYS`]
//! after its `validUntil`, which covers a long spell offline.

use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// Mail accounts anyone can have without Plus.
pub const FREE_MAIL_ACCOUNTS: usize = 3;

/// The keychain name of the Plus licence key.
pub const KEY_SECRET: &str = "plus.licenceKey";

/// Machine-local settings key holding the cached [`PlusState`] as JSON (`plus.` never syncs).
pub const STATE_SETTING: &str = "plus.state";

/// How long a cached "active" outlives its `validUntil` when the server can't be asked.
pub const GRACE_DAYS: i64 = 14;

/// Where to buy Plus.
pub const CHECKOUT_MONTHLY: &str = "https://api.otherworld.dev/billing/checkout?price=otherlook_plus_monthly";
pub const CHECKOUT_YEARLY: &str = "https://api.otherworld.dev/billing/checkout?price=otherlook_plus_yearly";

/// The marker at the start of an error that needs Plus, so the UI can offer to unlock it.
pub const NEEDS_PLUS: &str = "OtherLook Plus";

const TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum PlusStatus {
    /// No key entered.
    #[default]
    None,
    Active,
    /// Stripe is retrying a failed payment.
    Paused,
    /// The subscription ended or the key was revoked.
    Ended,
    /// A real key, but not one that includes OtherLook Plus.
    NotEntitled,
    /// The server doesn't know the key.
    Invalid,
}

/// What the app knows about Plus on this machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct PlusState {
    pub status: PlusStatus,
    /// The last 4 characters of the key.
    pub key_hint: Option<String>,
    /// RFC 3339: when "active" next needs confirming.
    pub valid_until: Option<String>,
    /// RFC 3339: when the server last gave a final answer.
    pub checked_at: Option<String>,
}

impl PlusState {
    /// Whether Plus features are unlocked at `now`.
    pub fn is_plus(&self, now: DateTime<Utc>) -> bool {
        if self.status != PlusStatus::Active {
            return false;
        }
        match self.valid_until.as_deref().and_then(|s| DateTime::parse_from_rfc3339(s).ok()) {
            Some(until) => now < until.with_timezone(&Utc) + chrono::Duration::days(GRACE_DAYS),
            None => false,
        }
    }
}

/// A final answer from the server about a key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Answer {
    Active { period_end: String },
    Paused,
    Ended,
    NotEntitled,
    Invalid,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ActiveBody {
    status: String,
    period_end: String,
}

#[derive(Deserialize)]
struct ErrorBody {
    #[serde(default)]
    code: String,
    #[serde(default)]
    reason: String,
}

/// Reads the server's reply. `None` means no final answer (keep what's cached).
pub fn parse_reply(status: u16, body: &[u8]) -> Option<Answer> {
    match status {
        200 => {
            let b: ActiveBody = serde_json::from_slice(body).ok()?;
            DateTime::parse_from_rfc3339(&b.period_end).ok()?;
            (b.status == "active").then_some(Answer::Active { period_end: b.period_end })
        }
        401 => Some(Answer::Invalid),
        403 => {
            let b: ErrorBody = serde_json::from_slice(body).unwrap_or(ErrorBody { code: String::new(), reason: String::new() });
            match (b.code.as_str(), b.reason.as_str()) {
                ("not_entitled", _) => Some(Answer::NotEntitled),
                ("inactive", "paused") => Some(Answer::Paused),
                ("inactive", _) => Some(Answer::Ended),
                _ => None,
            }
        }
        _ => None,
    }
}

/// The state after asking about `key` at `now`. With no answer, the cached state stays,
/// except that a different key than the cached one starts from nothing.
pub fn apply(prev: &PlusState, key: &str, answer: Option<Answer>, now: DateTime<Utc>) -> PlusState {
    let hint = key_hint(key);
    let Some(answer) = answer else {
        return if prev.key_hint.as_deref() == Some(hint.as_str()) {
            prev.clone()
        } else {
            PlusState { key_hint: Some(hint), ..PlusState::default() }
        };
    };
    let (status, valid_until) = match answer {
        Answer::Active { period_end } => (PlusStatus::Active, Some(period_end)),
        Answer::Paused => (PlusStatus::Paused, None),
        Answer::Ended => (PlusStatus::Ended, None),
        Answer::NotEntitled => (PlusStatus::NotEntitled, None),
        Answer::Invalid => (PlusStatus::Invalid, None),
    };
    PlusState { status, key_hint: Some(hint), valid_until, checked_at: Some(now.to_rfc3339()) }
}

/// The last 4 characters of a key.
pub fn key_hint(key: &str) -> String {
    let chars: Vec<char> = key.trim().chars().collect();
    chars[chars.len().saturating_sub(4)..].iter().collect()
}

/// Asks the server about `key`. `None` if there was no final answer.
pub async fn fetch(base_url: &str, key: &str) -> Option<Answer> {
    #[cfg(not(target_os = "android"))]
    let builder = reqwest::Client::builder().tls_backend_native();
    #[cfg(target_os = "android")]
    let builder = reqwest::Client::builder().tls_backend_preconfigured(crate::tls_android::client_config(false));
    let client = builder.timeout(TIMEOUT).build().ok()?;
    let url = format!("{}/v1/otherlook/plus", base_url.trim_end_matches('/'));
    let resp = client.get(url).bearer_auth(key.trim()).send().await.ok()?;
    let status = resp.status().as_u16();
    let body = resp.bytes().await.ok()?;
    parse_reply(status, &body)
}

/// The error for something that needs Plus.
pub fn needs_plus(what: &str) -> crate::Error {
    crate::Error::Invalid(format!("{NEEDS_PLUS} is needed {what}. Add your Plus key in File > OtherLook Plus."))
}

/// The cached state in `store` (nothing entered if there is none or it can't be read).
pub fn load(store: &crate::Store) -> PlusState {
    store
        .get_setting(STATE_SETTING)
        .ok()
        .flatten()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

/// Whether Plus is unlocked in `store` now. `otherlook-mcp` uses this too.
pub fn is_plus(store: &crate::Store) -> bool {
    load(store).is_plus(Utc::now())
}

fn save(store: &crate::Store, state: &PlusState) -> crate::Result<()> {
    store.set_setting(STATE_SETTING, &serde_json::to_string(state)?)
}

impl crate::Engine {
    /// What this machine knows about Plus.
    pub fn plus_state(&self) -> crate::Result<PlusState> {
        self.with_store(|s| Ok(load(s)))
    }

    /// Whether Plus is unlocked now.
    pub fn has_plus(&self) -> bool {
        self.plus_state().map(|p| p.is_plus(Utc::now())).unwrap_or(false)
    }

    /// The stored Plus key, if any (for linking it to settings sync).
    pub fn plus_key(&self) -> Option<String> {
        self.secrets().get_named(KEY_SECRET).ok().filter(|k| !k.trim().is_empty())
    }

    /// Checks `key` with the server at `base_url` and, if it unlocks Plus, keeps it. A key the
    /// server refuses is not kept; with no answer the error says to try again.
    pub async fn plus_unlock(&self, base_url: &str, key: &str) -> crate::Result<PlusState> {
        let key = key.trim();
        if key.is_empty() {
            return Err(crate::Error::Invalid("Paste your OtherLook Plus key first".into()));
        }
        let answer = fetch(base_url, key).await;
        let refused = |why: &str| Err(crate::Error::Invalid(why.into()));
        match answer {
            None => return refused("Can't reach Otherworld Web Services to check the key. Check your connection and try again."),
            Some(Answer::Invalid) => return refused("That key isn't recognised. Check it was pasted in full."),
            Some(Answer::NotEntitled) => return refused("That key doesn't include OtherLook Plus."),
            Some(Answer::Ended) => return refused("That key's subscription has ended."),
            Some(Answer::Paused) | Some(Answer::Active { .. }) => {}
        }
        let state = apply(&PlusState::default(), key, answer, Utc::now());
        self.secrets().set_named(KEY_SECRET, key)?;
        self.with_store(|s| save(s, &state))?;
        Ok(state)
    }

    /// Asks the server about the stored key again and caches the answer. With no key or no
    /// answer, the cached state is returned unchanged.
    pub async fn plus_refresh(&self, base_url: &str) -> crate::Result<PlusState> {
        let Some(key) = self.plus_key() else { return self.plus_state() };
        let answer = fetch(base_url, &key).await;
        let prev = self.plus_state()?;
        let state = apply(&prev, &key, answer, Utc::now());
        if state != prev {
            self.with_store(|s| save(s, &state))?;
        }
        Ok(state)
    }

    /// Forgets the key on this machine.
    pub fn plus_remove(&self) -> crate::Result<()> {
        self.secrets().delete_named(KEY_SECRET)?;
        self.with_store(|s| s.delete_setting(STATE_SETTING))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
    }

    #[test]
    fn reads_server_replies() {
        let ok = br#"{"status":"active","tier":"otherlook_plus","periodEnd":"2026-12-18T10:00:00.000Z"}"#;
        assert_eq!(parse_reply(200, ok), Some(Answer::Active { period_end: "2026-12-18T10:00:00.000Z".into() }));
        assert_eq!(parse_reply(401, br#"{"code":"invalid","reason":"unknown"}"#), Some(Answer::Invalid));
        assert_eq!(parse_reply(403, br#"{"code":"inactive","reason":"paused"}"#), Some(Answer::Paused));
        assert_eq!(parse_reply(403, br#"{"code":"inactive","reason":"revoked"}"#), Some(Answer::Ended));
        assert_eq!(parse_reply(403, br#"{"code":"not_entitled","reason":"not_entitled"}"#), Some(Answer::NotEntitled));
        assert_eq!(parse_reply(500, b"oops"), None);
        assert_eq!(parse_reply(502, b""), None);
        assert_eq!(parse_reply(403, b"<html>"), None);
        assert_eq!(parse_reply(200, b"not json"), None);
    }

    #[test]
    fn active_holds_through_grace_then_lapses() {
        let s = apply(&PlusState::default(), "TEST-KEY-ABCD", Some(Answer::Active { period_end: "2026-12-01T00:00:00Z".into() }), at("2026-11-18T00:00:00Z"));
        assert_eq!(s.key_hint.as_deref(), Some("ABCD"));
        assert!(s.is_plus(at("2026-11-30T00:00:00Z")));
        assert!(s.is_plus(at("2026-12-14T00:00:00Z")));
        assert!(!s.is_plus(at("2026-12-16T00:00:00Z")));
    }

    #[test]
    fn no_answer_keeps_cache_for_same_key_only() {
        let now = at("2026-11-18T00:00:00Z");
        let s = apply(&PlusState::default(), "TEST-KEY-ABCD", Some(Answer::Active { period_end: "2026-12-01T00:00:00Z".into() }), now);
        assert_eq!(apply(&s, "TEST-KEY-ABCD", None, now), s);
        let other = apply(&s, "TEST-KEY-WXYZ", None, now);
        assert_eq!(other.status, PlusStatus::None);
        assert!(!other.is_plus(now));
    }

    #[test]
    fn final_refusals_lock() {
        let now = at("2026-11-18T00:00:00Z");
        let s = apply(&PlusState::default(), "TEST-KEY-ABCD", Some(Answer::Active { period_end: "2026-12-01T00:00:00Z".into() }), now);
        for a in [Answer::Paused, Answer::Ended, Answer::NotEntitled, Answer::Invalid] {
            assert!(!apply(&s, "TEST-KEY-ABCD", Some(a), now).is_plus(now));
        }
    }

    #[test]
    fn plus_state_is_machine_local() {
        assert!(crate::settings_sync::items::is_machine_local(STATE_SETTING));
    }
}
