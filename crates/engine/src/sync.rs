//! Per-account sync: folder list, action replay, message sync, IDLE.
//!
//! One task per account owns one IMAP connection. It never holds the store lock across an
//! `.await`: it talks to the server, then locks the store briefly to write what it learned.
//!
//! Order inside a full sync: LIST (upsert folders) → replay queued actions → sync folders
//! (INBOX first) → drop local folders the server no longer has. Replay comes before folder
//! removal so a folder created locally by an operation (e.g. "Archive") is created on the
//! server instead of being deleted.
//!
//! Messages that queued actions still refer to are left alone by message sync (not refetched
//! into their old folder, flags not overwritten), so a local change is never undone by a sync
//! that runs before its replay.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_imap::extensions::idle::IdleResponse;
use base64::Engine as _;
use futures::{FutureExt, TryStreamExt};
use rusqlite::params;
use tokio::sync::{broadcast, mpsc, Notify};
use tokio::time::Instant;

use crate::imap::{
    self, timed, Caps, NetError, NetResult, Session, COMMAND_TIMEOUT, FETCH_TIMEOUT,
};
use crate::model::*;
use crate::oauth::Credential;
use crate::partial::{self, DownloadMode};
use crate::secrets::SecretStore;
use crate::store::{now, Store};
use crate::{mime, ops};

/// Messages fetched per batch.
const BATCH: usize = 50;
/// Bytes fetched per batch (roughly).
const BATCH_BYTES: u64 = 16 * 1024 * 1024;
/// Replay attempts before an action is given up.
const MAX_ATTEMPTS: u32 = 5;
const FULL_SYNC_EVERY: Duration = Duration::from_secs(300);
/// INBOX poll interval when the server has no IDLE.
const POLL_EVERY: Duration = Duration::from_secs(60);
/// How often the queue is checked for actions (the MCP server writes them from another process).
const ACTION_CHECK_EVERY: Duration = Duration::from_secs(3);
const BACKOFF_MIN: Duration = Duration::from_secs(5);
const BACKOFF_MAX: Duration = Duration::from_secs(300);
/// IDLE is re-issued this often (RFC 2177 asks for less than 29 minutes).
pub(crate) const IDLE_RENEW: Duration = Duration::from_secs(20 * 60);
/// Ranges per UID set in one command.
const MAX_RANGES: usize = 200;
/// Flag updates written per store transaction.
const FLAG_CHUNK: usize = 1000;
/// A message that couldn't be fetched or read is tried again after this long.
const SKIP_RETRY: Duration = Duration::from_secs(24 * 60 * 60);

/// Time allowed to fetch a batch of whole messages: a minute, plus a second per 100 KB.
fn fetch_timeout(bytes: u64) -> Duration {
    Duration::from_secs(60 + bytes / (100 * 1024))
}

/// The message of a caught panic.
fn panic_text(panic: &Box<dyn std::any::Any + Send>) -> String {
    panic
        .downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| panic.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "parser crashed".to_string())
}

/// What every account task shares with the engine.
#[derive(Clone)]
pub(crate) struct Shared {
    pub store: Arc<Mutex<Store>>,
    pub events: broadcast::Sender<EngineEvent>,
    pub secrets: Arc<dyn SecretStore>,
    /// Capabilities to ignore even when the server offers them (tests exercise fallbacks).
    pub disabled_caps: Arc<Mutex<Vec<String>>>,
    /// How often IDLE is re-issued ([`IDLE_RENEW`]; tests shorten it).
    pub idle_renew: Arc<Mutex<Duration>>,
    /// Held by a folder create/rename/delete from its server command until the local folder
    /// list matches, and by sync from its last LIST until absent folders are removed. Without
    /// it a sync that listed the server in between deletes the folder just made or renamed.
    pub folder_lock: Arc<tokio::sync::Mutex<()>>,
    /// Test hook: fetches and folders made to fail (`Engine::set_test_failures`).
    pub test_failures: Arc<Mutex<TestFailures>>,
    /// OAuth2 access tokens and sign-ins.
    pub oauth: Arc<crate::oauth::OAuth>,
    /// Held while meeting mail is sent ([`crate::meeting_mail`]), so a retry and the
    /// start-up round never send the same message at once.
    pub meeting_lock: Arc<tokio::sync::Mutex<()>>,
}

/// Failures injected by tests, to exercise what sync does when the server or parser chokes.
#[derive(Debug, Default)]
pub(crate) struct TestFailures {
    /// (folder path, uid): any batch fetch containing one fails as if the connection broke.
    pub fetch: HashSet<(String, u32)>,
    /// Folder paths whose sync fails outright after SELECT.
    pub folders: HashSet<String>,
    /// Recipients (lower case): a send to any of them fails before anything goes.
    pub smtp_fail: HashSet<String>,
    /// Recipients (lower case): a send to any of them goes, then reports
    /// [`crate::smtp::UNCONFIRMED`] as if the server's reply never came.
    pub smtp_unconfirmed: HashSet<String>,
}

impl Shared {
    /// Runs `f` with the store locked. Never call this across an `.await`.
    pub fn with_store<T>(&self, f: impl FnOnce(&Store) -> crate::Result<T>) -> crate::Result<T> {
        let guard = self.store.lock().unwrap_or_else(|e| e.into_inner());
        f(&guard)
    }

    pub fn emit(&self, ev: EngineEvent) {
        let _ = self.events.send(ev);
    }

    pub fn disabled(&self) -> Vec<String> {
        self.disabled_caps.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn idle_renew(&self) -> Duration {
        *self.idle_renew.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn test_failures(&self) -> std::sync::MutexGuard<'_, TestFailures> {
        self.test_failures.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn password(&self, account_id: i64) -> NetResult<String> {
        match self.secrets.get(account_id) {
            Ok(p) => Ok(p),
            Err(crate::Error::NotFound(_)) => {
                Err(NetError::Auth("No password is saved for this account".into()))
            }
            Err(e) => Err(NetError::Auth(e.to_string())),
        }
    }

    /// What signs the account in: its password, or an OAuth2 access token (refreshed when
    /// it's near expiry; `refused` is one a server just turned down, never reused).
    pub async fn credential(&self, account: &Account, refused: Option<&Credential>) -> NetResult<Credential> {
        match &account.auth {
            AuthMethod::Password => Ok(Credential::Password(self.password(account.id)?)),
            AuthMethod::OAuth2 { .. } => {
                let refused = match refused {
                    Some(Credential::Bearer(t)) => Some(t.as_str()),
                    _ => None,
                };
                let token = self.oauth.access_token(&self.store, &self.secrets, account, refused).await?;
                Ok(Credential::Bearer(token))
            }
        }
    }

    /// The outgoing server's own password, for an account whose sending signs in apart from
    /// the incoming server ([`SmtpAuth::Separate`]).
    pub fn smtp_password(&self, account_id: i64) -> NetResult<String> {
        match self.secrets.get_smtp(account_id) {
            Ok(p) => Ok(p),
            Err(crate::Error::NotFound(_)) => {
                Err(NetError::Auth("No password is saved for this account's outgoing server".into()))
            }
            Err(e) => Err(NetError::Auth(e.to_string())),
        }
    }

    /// What signs the account in to its outgoing server: what it uses for the incoming one
    /// (always, for OAuth2), the outgoing server's own password, or nothing (no sign-in:
    /// [`crate::imap::ServerConfig::smtp`] gives it no user name, so it isn't used).
    pub async fn smtp_credential(&self, account: &Account, refused: Option<&Credential>) -> NetResult<Credential> {
        match (&account.auth, account.smtp_auth) {
            (AuthMethod::OAuth2 { .. }, _) | (_, SmtpAuth::SameAsIncoming) => self.credential(account, refused).await,
            (_, SmtpAuth::Separate) => Ok(Credential::Password(self.smtp_password(account.id)?)),
            (_, SmtpAuth::None) => Ok(Credential::Password(String::new())),
        }
    }

    /// Opens an IMAP connection for the account and signs in. If the server refuses an
    /// access token, a new one is fetched and tried once; refused again, the account needs
    /// signing in ([`NetError::SignIn`]).
    pub async fn connect_imap(&self, account: &Account) -> NetResult<(imap::Session, imap::Caps)> {
        let cfg = self.oauth.server_config(account, false);
        let credential = self.credential(account, None).await?;
        match imap::connect(&cfg, &credential, &self.disabled()).await {
            Err(NetError::Auth(m)) if credential.is_bearer() => {
                log::info!("account {}: {m}; getting a new access token", account.id);
                let fresh = self.credential(account, Some(&credential)).await?;
                imap::connect(&cfg, &fresh, &self.disabled()).await.map_err(|e| match e {
                    NetError::Auth(_) => NetError::SignIn(crate::oauth::token_refused(account, &cfg.host)),
                    other => other,
                })
            }
            other => other,
        }
    }

    /// Sends through the account's SMTP server, signing in as its [`SmtpAuth`] says: with
    /// the incoming password or an access token (a refused token is replaced once, as for
    /// IMAP), the outgoing server's own login, or not at all. Every send goes through here:
    /// sending now, the Outbox and send later, and meeting mail.
    pub async fn send_smtp(
        &self,
        account: &Account,
        from: &str,
        recipients: &[String],
        raw: &[u8],
        before_data: &(dyn Fn() -> crate::Result<()> + Sync),
    ) -> crate::Result<()> {
        let credential = self.smtp_credential(account, None).await.map_err(send_error)?;
        let refresh = |refused: Credential| -> futures::future::BoxFuture<'_, crate::Result<Credential>> {
            Box::pin(async move { self.smtp_credential(account, Some(&refused)).await.map_err(send_error) })
        };
        let cfg = self.oauth.server_config(account, true);
        let (fail, unconfirm) = {
            let f = self.test_failures();
            let hit = |set: &HashSet<String>| recipients.iter().any(|r| set.contains(&r.trim().to_lowercase()));
            (hit(&f.smtp_fail), hit(&f.smtp_unconfirmed))
        };
        if fail {
            return Err(crate::Error::Smtp(format!("Couldn't reach {}:{} (test failure)", cfg.host, cfg.port)));
        }
        crate::smtp::send_marked(&cfg, &credential, Some(&refresh), from, recipients, raw, before_data).await?;
        if unconfirm {
            return Err(crate::Error::Smtp(crate::smtp::UNCONFIRMED.into()));
        }
        Ok(())
    }
}

/// A failure to get the credential for sending, as a sending error.
fn send_error(e: NetError) -> crate::Error {
    match e {
        NetError::Store(e) => e,
        other => crate::Error::Secret(other.message()),
    }
}

/// Requests from the engine to an account task.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Command {
    /// Replay and run a full sync now. `explicit` when the user asked (`Engine::sync_now`):
    /// only that retries an account stopped by a sign-in failure (see [`run_account`]).
    Sync { explicit: bool },
}

/// True for a failure that retrying can't fix until the settings or password change (a
/// refused password, an untrusted certificate, a server that wants TLS first). Retrying
/// those anyway every few minutes only gets the address banned by fail2ban.
fn needs_the_user(e: &NetError) -> bool {
    matches!(e, NetError::Auth(_) | NetError::SignIn(_) | NetError::Security(_))
}

/// What the account shows when it has stopped for a failure [`needs_the_user`].
fn stopped_message(e: &NetError) -> String {
    match e {
        NetError::Auth(m) => format!(
            "{}. Check the password in Account Settings, then choose Update Account to try again.",
            m.trim_end_matches('.')
        ),
        other => other.message(),
    }
}

pub(crate) fn action_account(a: &Action) -> i64 {
    match a {
        Action::SetFlags { account_id, .. }
        | Action::Move { account_id, .. }
        | Action::Expunge { account_id, .. }
        | Action::AppendDraft { account_id, .. }
        | Action::AppendCopy { account_id, .. }
        | Action::SetKeyword { account_id, .. }
        | Action::CreateFolder { account_id, .. } => *account_id,
    }
}

/// Every folder path an action touches in its own account (source first). An AppendCopy's
/// original, in another account, is [`copy_source_of`].
pub(crate) fn action_paths(a: &Action) -> Vec<String> {
    match a {
        Action::SetFlags { folder_path, .. }
        | Action::Expunge { folder_path, .. }
        | Action::AppendDraft { folder_path, .. }
        | Action::AppendCopy { folder_path, .. }
        | Action::SetKeyword { folder_path, .. }
        | Action::CreateFolder { folder_path, .. } => vec![folder_path.clone()],
        Action::Move { folder_path, to_path, .. } => vec![folder_path.clone(), to_path.clone()],
    }
}

/// What queued actions still need from one folder.
#[derive(Debug, Default)]
struct Exclusions {
    /// Server UIDs in this folder that actions still refer to: don't refetch, don't touch flags.
    uids: HashSet<u32>,
    /// Message-IDs of messages queued to leave this folder before their uid was known.
    mids: HashSet<String>,
    /// Any pending action refers to this folder at all.
    referenced: bool,
}

/// The original of a message an AppendCopy is uploading, if it is in `account_id`'s
/// `path`: it stays there, untouched by sync, until the copy has landed.
fn copy_source_of<'a>(a: &'a Action, account_id: i64, path: &str) -> Option<&'a ActionTarget> {
    match a {
        Action::AppendCopy { source, .. } if source.account_id == account_id && source.folder_path == path => {
            Some(&source.target)
        }
        _ => None,
    }
}

fn exclusions(pending: &[(i64, Action, u32)], account_id: i64, path: &str) -> Exclusions {
    let mut ex = Exclusions::default();
    for (_, a, _) in pending {
        if let Some(t) = copy_source_of(a, account_id, path) {
            ex.referenced = true;
            match (t.uid, &t.message_id) {
                (Some(uid), _) => {
                    ex.uids.insert(uid);
                }
                (None, Some(mid)) => {
                    ex.mids.insert(mid.clone());
                }
                _ => {}
            }
        }
        if action_account(a) != account_id {
            continue;
        }
        match a {
            Action::SetFlags { folder_path, targets, .. }
            | Action::Move { folder_path, targets, .. }
            | Action::Expunge { folder_path, targets, .. }
            | Action::SetKeyword { folder_path, targets, .. }
                if folder_path == path =>
            {
                ex.referenced = true;
                for t in targets {
                    match (t.uid, &t.message_id) {
                        (Some(uid), _) => {
                            ex.uids.insert(uid);
                        }
                        (None, Some(mid)) => {
                            ex.mids.insert(mid.clone());
                        }
                        _ => {}
                    }
                }
            }
            Action::Move { to_path, .. } if to_path == path => ex.referenced = true,
            Action::AppendDraft { folder_path, .. }
            | Action::AppendCopy { folder_path, .. }
            | Action::CreateFolder { folder_path, .. }
                if folder_path == path =>
            {
                ex.referenced = true
            }
            _ => {}
        }
    }
    ex
}

fn referenced(pending: &[(i64, Action, u32)], account_id: i64, path: &str) -> bool {
    pending.iter().any(|(_, a, _)| {
        (action_account(a) == account_id && action_paths(a).iter().any(|p| p == path))
            || copy_source_of(a, account_id, path).is_some()
    })
}

/// Normalises a Message-ID for comparison (no angle brackets or whitespace).
fn norm_mid(s: &str) -> &str {
    s.trim().trim_start_matches('<').trim_end_matches('>').trim()
}

/// The Message-ID from a block of header lines.
pub(crate) fn header_message_id(header: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(header);
    let mut value: Option<String> = None;
    for line in text.split('\n') {
        let line = line.trim_end_matches('\r');
        match &mut value {
            Some(v) if line.starts_with(' ') || line.starts_with('\t') => v.push_str(line.trim()),
            Some(_) => break,
            // A header starts at the margin: an indented line continues the one before (as in
            // a DKIM-Signature's folded "h=" list, which can have a line "  message-id:to:...").
            None if line.starts_with(' ') || line.starts_with('\t') => {}
            None => {
                if let Some((name, rest)) = line.split_once(':') {
                    if name.trim_end().eq_ignore_ascii_case("message-id") {
                        value = Some(rest.trim().to_string());
                    }
                }
            }
        }
    }
    value.map(|v| norm_mid(&v).to_string()).filter(|v| !v.is_empty())
}

/// A folder as the server lists it.
#[derive(Debug, Clone)]
struct RemoteFolder {
    path: String,
    name: String,
    delimiter: Option<String>,
    noselect: bool,
    role: Option<FolderRole>,
    /// Holds copies of the other folders' mail ([`imap::aggregate_kind`]).
    aggregate: Option<&'static str>,
}

/// Assigns roles, at most one folder per role: SPECIAL-USE attributes first, then names for
/// roles still unclaimed. When several folders claim one role with SPECIAL-USE (a server set
/// up with both English and localised special folders), the one with a known name for the
/// role wins, then the one with the most messages (`totals`, by path, from the local
/// store), then the first listed; the others get no role.
fn assign_roles(list: Vec<(String, Option<String>, Vec<String>)>, totals: &HashMap<String, u32>) -> Vec<RemoteFolder> {
    let mut out: Vec<RemoteFolder> = list
        .iter()
        .map(|(path, delim, attrs)| RemoteFolder {
            path: path.clone(),
            name: imap::display_name(path, delim.as_deref()),
            delimiter: delim.clone(),
            noselect: imap::is_noselect(attrs),
            role: imap::special_use_role(path, attrs),
            aggregate: imap::aggregate_kind(path, attrs),
        })
        .collect();
    for role in [
        FolderRole::Inbox,
        FolderRole::Sent,
        FolderRole::Drafts,
        FolderRole::Trash,
        FolderRole::Junk,
        FolderRole::Archive,
        FolderRole::Snoozed,
    ] {
        let claimants: Vec<usize> = (0..out.len()).filter(|&i| out[i].role == Some(role)).collect();
        if claimants.len() < 2 {
            continue;
        }
        let rank = |i: usize| {
            let f = &out[i];
            let known = imap::known_role_name(role, &f.path, f.delimiter.as_deref());
            let total = totals.get(&f.path).copied().unwrap_or(0);
            // Higher is better; earlier in the list wins a tie.
            (known, total, std::cmp::Reverse(i))
        };
        let keep = claimants.iter().copied().max_by_key(|&i| rank(i)).expect("two or more");
        log::info!(
            "sync: {} folders claim {role:?}; using {}",
            claimants.len(),
            out[keep].path
        );
        for i in claimants.into_iter().filter(|&i| i != keep) {
            out[i].role = None;
        }
    }
    let mut claimed: HashSet<FolderRole> = out.iter().filter_map(|f| f.role).collect();
    for f in out.iter_mut().filter(|f| f.role.is_none() && !f.noselect && f.aggregate.is_none()) {
        if let Some(role) = imap::name_role(&f.path, f.delimiter.as_deref()) {
            if claimed.insert(role) {
                f.role = Some(role);
            }
        }
    }
    out
}

/// A fetched message, copied out of the IMAP response.
struct Fetched {
    uid: u32,
    seen: bool,
    flagged: bool,
    draft: bool,
    answered: bool,
    internal_date: i64,
    size: u32,
    body: Vec<u8>,
    /// How much of the message `body` is ([`partial::COMPLETE`], or a skeleton level).
    partial: u8,
}

impl Fetched {
    /// UID, flags, INTERNALDATE and RFC822.SIZE from a FETCH response (`body` empty).
    fn meta(f: &async_imap::types::Fetch, uid: u32) -> Fetched {
        let mut item = Fetched {
            uid,
            seen: false,
            flagged: false,
            draft: false,
            answered: false,
            internal_date: f.internal_date().map(|d| d.timestamp()).unwrap_or(0),
            size: f.size.unwrap_or(0),
            body: Vec::new(),
            partial: partial::COMPLETE,
        };
        for flag in f.flags() {
            match flag {
                async_imap::types::Flag::Seen => item.seen = true,
                async_imap::types::Flag::Flagged => item.flagged = true,
                async_imap::types::Flag::Draft => item.draft = true,
                async_imap::types::Flag::Answered => item.answered = true,
                _ => {}
            }
        }
        item
    }
}

/// The IMAP section path for a [`partial::Section`].
fn section_path(s: &partial::Section) -> async_imap::imap_proto::SectionPath {
    use async_imap::imap_proto::{MessageSection, SectionPath};
    if s.0.is_empty() {
        SectionPath::Full(MessageSection::Text)
    } else {
        SectionPath::Part(s.0.clone(), None)
    }
}

/// The bytes a message is expected to cost to fetch, for batching: all of it if it's
/// fetched whole, else about what a partial download takes.
fn fetch_cost(mode: DownloadMode, size: Option<u64>) -> u64 {
    let size = size.unwrap_or(0);
    if mode.wants_full(u32::try_from(size).ok()) {
        size
    } else {
        size.min(partial::TEXT_CAP as u64 * 2)
    }
}

/// Newly arrived INBOX mail, for rules and the NewMail event.
struct Arrival {
    id: i64,
    uid: u32,
    from_email: String,
    from_display: String,
    subject: String,
    date: i64,
    is_read: bool,
    adopted: bool,
}

#[derive(Default)]
struct Replayed {
    /// Folders to sync next (destinations, and folders of actions that gave up).
    touched: Vec<String>,
}

/// Per-account state that survives reconnects.
#[derive(Default)]
pub(crate) struct TaskState {
    /// Actions that failed recently are not retried before this time.
    retry_after: HashMap<i64, Instant>,
}

struct Syncer<'a> {
    sh: &'a Shared,
    account_id: i64,
    caps: Caps,
    session: Session,
    /// Folders on the server, by path (from the last LIST, plus any created since).
    server: HashMap<String, RemoteFolder>,
    state: &'a mut TaskState,
    /// Poked by the IDLE connection when INBOX changes.
    wake: Arc<Notify>,
    /// Sync requests from the engine; also read between the batches of a long folder sync.
    cmds: &'a mut mpsc::UnboundedReceiver<Command>,
    /// A sync request was taken in the middle of a pass: run a full sync once it ends.
    full_requested: bool,
    /// PERMANENTFLAGS of the folder `locate` last selected.
    permanent_flags: Vec<async_imap::types::Flag<'static>>,
}

impl<'a> Syncer<'a> {
    // ------------------------------------------------------------- folders

    async fn list_remote(&mut self, pattern: &str) -> NetResult<Vec<(String, Option<String>, Vec<String>)>> {
        let session = &mut self.session;
        let names = timed(COMMAND_TIMEOUT, async move {
            let stream = session.list(Some(""), Some(pattern)).await?;
            stream.try_collect::<Vec<_>>().await
        })
        .await?;
        Ok(names
            .iter()
            .map(|n| {
                (n.name().to_string(), n.delimiter().map(str::to_string), imap::attribute_names(n.attributes()))
            })
            .collect())
    }

    /// LIST, then upserts every folder and settles roles. Emits FoldersChanged if anything
    /// changed. Holds `Shared::folder_lock` throughout: a folder renamed or deleted between
    /// the LIST and the upserts would otherwise come back locally under its old path.
    async fn refresh_folders(&mut self) -> NetResult<()> {
        let folder_lock = self.sh.folder_lock.clone();
        let _guard = folder_lock.lock().await;
        self.refresh_folders_locked().await
    }

    /// [`Self::refresh_folders`] for a caller already holding `Shared::folder_lock`.
    async fn refresh_folders_locked(&mut self) -> NetResult<()> {
        let listed = self.list_remote("\"*\"").await?;
        let account_id = self.account_id;
        let totals: HashMap<String, u32> = self
            .sh
            .with_store(|s| s.list_folders(Some(account_id)))?
            .into_iter()
            .map(|f| (f.path, f.total))
            .collect();
        let remote = assign_roles(listed, &totals);
        let changed = self.sh.with_store(|s| {
            s.transaction(|s| {
                let before = folder_snapshot(s, account_id)?;
                for f in &remote {
                    let id = s.upsert_folder(account_id, &f.path, &f.name, f.delimiter.as_deref(), f.role)?;
                    s.set_folder_aggregate(id, f.aggregate)?;
                }
                settle_roles(s, account_id, &remote)?;
                Ok(before != folder_snapshot(s, account_id)?)
            })
        })?;
        self.server = remote.into_iter().map(|f| (f.path.clone(), f)).collect();
        if changed {
            self.sh.emit(EngineEvent::FoldersChanged { account_id });
        }
        Ok(())
    }

    /// Deletes local folders the server no longer has, unless queued actions refer to them.
    fn remove_absent_folders(&mut self) -> NetResult<()> {
        if self.server.is_empty() {
            return Ok(()); // an empty LIST is more likely a server hiccup than an empty account
        }
        let account_id = self.account_id;
        let server = &self.server;
        let removed = self.sh.with_store(|s| {
            s.transaction(|s| {
                let pending = s.pending_actions()?;
                let mut removed = false;
                for f in s.list_folders(Some(account_id))? {
                    if !server.contains_key(&f.path) && !referenced(&pending, account_id, &f.path) {
                        s.delete_folder(f.id)?;
                        removed = true;
                    }
                }
                Ok(removed)
            })
        })?;
        if removed {
            self.sh.emit(EngineEvent::FoldersChanged { account_id });
        }
        Ok(())
    }

    fn delimiter(&self) -> Option<String> {
        self.server
            .values()
            .find(|f| f.path.eq_ignore_ascii_case("INBOX"))
            .or_else(|| self.server.values().find(|f| f.delimiter.is_some()))
            .and_then(|f| f.delimiter.clone())
    }

    /// Creates `path` on the server (and subscribes to it) if it isn't there. A path with
    /// non-ASCII characters is created under its modified UTF-7 name, which is returned
    /// (the path to use on the server from here on).
    async fn ensure_folder(&mut self, path: &str) -> NetResult<String> {
        let wire = imap::wire_path(path);
        if self.server.contains_key(path) || self.server.contains_key(&wire) {
            return Ok(wire);
        }
        match timed(COMMAND_TIMEOUT, self.session.create(&wire)).await {
            Ok(()) => {}
            Err(NetError::Refused(m)) => {
                // Perhaps it exists already and our list is stale.
                let listed = self.list_remote(&imap::quote(&wire)).await?;
                if wire.is_empty() || !listed.iter().any(|(p, _, _)| *p == wire) {
                    return Err(NetError::Refused(format!(
                        "couldn't create folder \"{}\": {m}",
                        imap::decode_utf7(&wire)
                    )));
                }
            }
            Err(e) => return Err(e),
        }
        match timed(COMMAND_TIMEOUT, self.session.subscribe(&wire)).await {
            Ok(()) | Err(NetError::Refused(_)) => {}
            Err(e) => return Err(e),
        }
        let delimiter = self.delimiter();
        let name = imap::display_name(&wire, delimiter.as_deref());
        let account_id = self.account_id;
        // A role guessed from the name, unless another folder has it already.
        let role = self.sh.with_store(|s| {
            let role = match imap::name_role(&wire, delimiter.as_deref()) {
                Some(r) => match s.folder_by_role(account_id, r)? {
                    Some(holder) if holder.path != wire => None,
                    _ => Some(r),
                },
                None => None,
            };
            s.upsert_folder(account_id, &wire, &name, delimiter.as_deref(), role)?;
            Ok(role)
        })?;
        let remote = RemoteFolder { path: wire.clone(), name, delimiter, noselect: false, role, aggregate: None };
        if wire != path {
            // Remember the local spelling too, so later actions don't CREATE it again.
            self.server.insert(path.to_string(), remote.clone());
        }
        self.server.insert(wire.clone(), remote);
        self.sh.emit(EngineEvent::FoldersChanged { account_id });
        Ok(wire)
    }

    // -------------------------------------------------------------- replay

    fn has_due_actions(&self) -> NetResult<bool> {
        let pending = self.sh.with_store(|s| s.pending_actions())?;
        let now = Instant::now();
        Ok(pending.iter().any(|(id, a, _)| {
            action_account(a) == self.account_id
                && self.state.retry_after.get(id).is_none_or(|t| *t <= now)
        }))
    }

    /// Replays this account's queued actions in order.
    async fn replay(&mut self) -> NetResult<Replayed> {
        let pending = self.sh.with_store(|s| s.pending_actions())?;
        let mut out = Replayed::default();
        let mut blocked: HashSet<String> = HashSet::new();
        for (id, action, attempts) in pending {
            if action_account(&action) != self.account_id {
                continue;
            }
            let paths = action_paths(&action);
            let cooling = self.state.retry_after.get(&id).is_some_and(|t| *t > Instant::now());
            if cooling || paths.iter().any(|p| blocked.contains(p)) {
                // Keep later actions on the same folders in order behind it.
                blocked.extend(paths);
                continue;
            }
            match self.apply(id, &action).await {
                Ok(dests) => {
                    self.sh.with_store(|s| s.transaction(|s| complete_and_hand_on(s, id, &action)))?;
                    self.state.retry_after.remove(&id);
                    out.touched.extend(dests);
                }
                Err(NetError::Refused(msg)) => {
                    let n = attempts + 1;
                    log::warn!("action {id} refused (attempt {n}): {msg}");
                    if n >= MAX_ATTEMPTS {
                        let account_id = self.account_id;
                        self.sh.with_store(|s| {
                            s.transaction(|s| {
                                s.fail_action(id, &msg)?;
                                // All its folders' flags are fetched again, so the server's
                                // win even where they haven't changed there.
                                for p in &paths {
                                    if let Some(f) = s.folder_by_path(account_id, p)? {
                                        s.set_folder_modseq(f.id, None)?;
                                    }
                                }
                                // A copy that never landed: its original, still on the other
                                // server, comes back where it was at that account's next sync.
                                if let Action::AppendCopy { source, .. } = &action {
                                    if let Some(f) = s.folder_by_path(source.account_id, &source.folder_path)? {
                                        s.set_folder_modseq(f.id, None)?;
                                    }
                                }
                                Ok(())
                            })
                        })?;
                        self.state.retry_after.remove(&id);
                        self.sh.emit(EngineEvent::ActionFailed {
                            account_id: self.account_id,
                            message: describe_failure(&action, &msg),
                        });
                        // Server state wins: resync what the action touched.
                        out.touched.extend(paths.iter().cloned());
                    } else {
                        self.sh.with_store(|s| s.retry_action(id, &msg))?;
                        self.state
                            .retry_after
                            .insert(id, Instant::now() + Duration::from_secs(10 * n as u64));
                    }
                    blocked.extend(paths);
                }
                Err(e) => return Err(e),
            }
        }
        Ok(out)
    }

    /// Applies one action. Returns folders whose contents changed on the server and should be
    /// synced (so moved messages get their new uids).
    async fn apply(&mut self, id: i64, action: &Action) -> NetResult<Vec<String>> {
        match action {
            Action::SetFlags { folder_path, targets, read, flagged, answered, .. } => {
                let Some(uids) = self.locate(folder_path, targets).await? else { return Ok(vec![]) };
                for set in imap::uid_sets(&uids, MAX_RANGES) {
                    if let Some(r) = read {
                        self.store_flag(&set, *r, "\\Seen").await?;
                    }
                    if let Some(f) = flagged {
                        self.store_flag(&set, *f, "\\Flagged").await?;
                    }
                    if let Some(a) = answered {
                        self.store_flag(&set, *a, "\\Answered").await?;
                    }
                }
                Ok(vec![])
            }
            Action::Move { folder_path, targets, to_path, .. } => {
                if folder_path == to_path {
                    return Ok(vec![]);
                }
                let to = self.ensure_folder(to_path).await?;
                let Some(uids) = self.locate(folder_path, targets).await? else {
                    return Ok(vec![to]);
                };
                for (set, chunk) in imap::uid_chunks(&uids, MAX_RANGES) {
                    log::debug!(
                        "replay: {} {set} {folder_path} -> {to_path}",
                        if self.caps.mv { "UID MOVE" } else if self.caps.uidplus { "UID COPY + UID EXPUNGE" } else { "UID COPY + EXPUNGE" }
                    );
                    if self.caps.mv {
                        timed(COMMAND_TIMEOUT, self.session.uid_mv(&set, &to)).await?;
                    } else {
                        timed(COMMAND_TIMEOUT, self.session.uid_copy(&set, &to)).await?;
                        self.store_flag(&set, true, "\\Deleted").await?;
                        self.expunge(&set, &chunk).await?;
                    }
                }
                Ok(vec![to])
            }
            Action::Expunge { folder_path, targets, .. } => {
                let Some(uids) = self.locate(folder_path, targets).await? else { return Ok(vec![]) };
                for (set, chunk) in imap::uid_chunks(&uids, MAX_RANGES) {
                    self.store_flag(&set, true, "\\Deleted").await?;
                    self.expunge(&set, &chunk).await?;
                }
                Ok(vec![])
            }
            Action::AppendDraft { folder_path, raw_base64, .. } => {
                let raw = base64::engine::general_purpose::STANDARD
                    .decode(raw_base64.trim())
                    .map_err(|_| NetError::Refused("the saved draft is damaged".into()))?;
                let to = self.ensure_folder(folder_path).await?;
                timed(COMMAND_TIMEOUT, self.session.append(&to, Some("(\\Draft \\Seen)"), None, &raw)).await?;
                Ok(vec![to])
            }
            Action::AppendCopy { folder_path, read, flagged, answered, .. } => {
                let raw = self
                    .sh
                    .with_store(|s| s.action_blob(id))?
                    .ok_or_else(|| NetError::Refused("the copy to upload is missing".into()))?;
                let to = self.ensure_folder(folder_path).await?;
                let flags: Vec<&str> = [(*read, "\\Seen"), (*flagged, "\\Flagged"), (*answered, "\\Answered")]
                    .into_iter()
                    .filter_map(|(on, f)| on.then_some(f))
                    .collect();
                let flags = format!("({})", flags.join(" "));
                log::debug!("replay: APPEND {} bytes to {folder_path} (move from another account)", raw.len());
                timed(fetch_timeout(raw.len() as u64), self.session.append(&to, Some(&flags), None, &raw)).await?;
                Ok(vec![to])
            }
            Action::CreateFolder { folder_path, .. } => {
                log::debug!("replay: CREATE {folder_path}");
                Ok(vec![self.ensure_folder(folder_path).await?])
            }
            Action::SetKeyword { folder_path, targets, keyword, on, .. } => {
                if !imap::is_keyword(keyword) {
                    log::warn!("replay: \"{keyword}\" isn't an IMAP keyword; skipping");
                    return Ok(vec![]);
                }
                let Some(uids) = self.locate(folder_path, targets).await? else { return Ok(vec![]) };
                if !self.keywords_ok(keyword) {
                    log::info!("replay: {folder_path} doesn't keep keywords; {keyword} not changed");
                    return Ok(vec![]);
                }
                for set in imap::uid_sets(&uids, MAX_RANGES) {
                    match self.store_flag(&set, *on, keyword).await {
                        Ok(()) => {}
                        // A nicety, never worth an error: some servers refuse keywords.
                        Err(NetError::Refused(m)) => {
                            log::info!("replay: {keyword} refused in {folder_path} ({m})");
                            return Ok(vec![]);
                        }
                        Err(e) => return Err(e),
                    }
                }
                Ok(vec![])
            }
        }
    }

    /// True if the folder [`Syncer::locate`] last selected keeps `keyword` (its
    /// PERMANENTFLAGS lists it, or `\*` for "any new keyword").
    fn keywords_ok(&self, keyword: &str) -> bool {
        self.permanent_flags.iter().any(|f| match f {
            async_imap::types::Flag::MayCreate => true,
            async_imap::types::Flag::Custom(c) => c.eq_ignore_ascii_case(keyword),
            _ => false,
        })
    }

    async fn store_flag(&mut self, set: &str, on: bool, flag: &str) -> NetResult<()> {
        let query = format!("{}FLAGS.SILENT ({flag})", if on { "+" } else { "-" });
        let session = &mut self.session;
        timed(COMMAND_TIMEOUT, async move {
            let stream = session.uid_store(set, &query).await?;
            stream.try_collect::<Vec<_>>().await
        })
        .await?;
        Ok(())
    }

    /// Removes the messages of `set` (UIDs `ours`), already marked \Deleted.
    ///
    /// With UIDPLUS that's UID EXPUNGE of just `set`. Without it, EXPUNGE removes every
    /// \Deleted message in the folder, including ones another client marked and means to
    /// keep until it expunges (or undeletes) them itself; so those have the flag taken off
    /// first and put back afterwards, even if EXPUNGE fails. A small race remains: a message
    /// another client marks \Deleted between the SEARCH and the EXPUNGE is expunged with
    /// ours, and one it unmarks in that window gets the flag back. Without UIDPLUS there is
    /// no way to close it, and the window is three commands long.
    async fn expunge(&mut self, set: &str, ours: &[u32]) -> NetResult<()> {
        if self.caps.uidplus {
            let session = &mut self.session;
            timed(COMMAND_TIMEOUT, async move {
                let stream = session.uid_expunge(set).await?;
                stream.try_collect::<Vec<_>>().await
            })
            .await?;
            return Ok(());
        }
        let ours: HashSet<u32> = ours.iter().copied().collect();
        let others: Vec<u32> = timed(COMMAND_TIMEOUT, self.session.uid_search("DELETED"))
            .await?
            .into_iter()
            .filter(|u| !ours.contains(u))
            .collect();
        let others = imap::uid_sets(&others, MAX_RANGES);
        if !others.is_empty() {
            log::debug!("replay: keeping other \\Deleted messages ({}) out of EXPUNGE", others.join(","));
        }
        for s in &others {
            self.store_flag(s, false, "\\Deleted").await?;
        }
        let session = &mut self.session;
        let expunged = timed(COMMAND_TIMEOUT, async move {
            let stream = session.expunge().await?;
            stream.try_collect::<Vec<_>>().await
        })
        .await;
        let mut restored = Ok(());
        for s in &others {
            if let Err(e) = self.store_flag(s, true, "\\Deleted").await {
                log::warn!("replay: couldn't mark {s} \\Deleted again: {e}");
                restored = restored.and(Err(e));
            }
        }
        expunged?;
        restored
    }

    /// Selects `path` and finds the server UID of each of `targets`: at most one per target,
    /// and never the same one for two targets. A uid is trusted only under the UIDVALIDITY
    /// it was recorded with, and only if the message there still has the expected
    /// Message-ID (when there is one); otherwise the folder is searched by Message-ID and
    /// one of the exact matches picked ([`pick_one`]: copies of a message share it). A
    /// target with neither a trusted uid nor a Message-ID is skipped: nothing is done to a
    /// message that can't be verified. `None` if the folder doesn't exist on the server.
    async fn locate(&mut self, path: &str, targets: &[ActionTarget]) -> NetResult<Option<Vec<u32>>> {
        let mailbox = match timed(COMMAND_TIMEOUT, self.session.select(imap::wire_path(path))).await {
            Ok(m) => m,
            Err(NetError::Refused(m)) => {
                log::info!("replay: folder {path} not selectable ({m}); skipping");
                return Ok(None);
            }
            Err(e) => return Err(e),
        };
        self.permanent_flags = mailbox.permanent_flags.clone();
        if mailbox.exists == 0 {
            return Ok(Some(vec![]));
        }
        let trusted = |t: &ActionTarget| {
            t.uid.is_some() && t.uidvalidity.is_some() && t.uidvalidity == mailbox.uid_validity
        };

        // Verified uids first, so a Message-ID search below can't hand theirs to another target.
        let mut claimed: HashSet<u32> = HashSet::new();
        let mut by_mid: Vec<&ActionTarget> = Vec::new();
        let with_uid: Vec<&ActionTarget> = targets.iter().filter(|t| trusted(t)).collect();
        if !with_uid.is_empty() {
            let uids: Vec<u32> = with_uid.iter().filter_map(|t| t.uid).collect();
            let on_server = self.message_ids(&uids).await?;
            for t in with_uid {
                let Some(uid) = t.uid else { continue };
                let verified = match (on_server.get(&uid), t.message_id.as_deref()) {
                    (Some(_), None) => true,
                    (Some((Some(server_mid), _)), Some(mid)) => server_mid == norm_mid(mid),
                    (Some((None, _)), Some(_)) => true, // server copy has no Message-ID header
                    (None, _) => false,
                };
                if verified {
                    claimed.insert(uid);
                } else if t.message_id.is_some() {
                    by_mid.push(t);
                }
            }
        }
        for t in targets.iter().filter(|t| !trusted(t)) {
            match (t.message_id.as_deref(), t.uid) {
                (Some(_), _) => by_mid.push(t),
                (None, Some(uid)) => log::info!(
                    "replay: uid {uid} in {path} was recorded under UIDVALIDITY {:?}, now {:?}, \
                     and has no Message-ID to check; skipping it",
                    t.uidvalidity,
                    mailbox.uid_validity
                ),
                (None, None) => {}
            }
        }
        let mut hits_of: HashMap<String, Vec<(u32, Option<u32>)>> = HashMap::new();
        for t in by_mid {
            let mid = norm_mid(t.message_id.as_deref().unwrap_or_default()).to_string();
            if mid.is_empty() {
                continue;
            }
            if !hits_of.contains_key(&mid) {
                let hits = self.search_mid(&mid).await?;
                hits_of.insert(mid.clone(), hits);
            }
            let free: Vec<(u32, Option<u32>)> =
                hits_of[&mid].iter().filter(|(u, _)| !claimed.contains(u)).copied().collect();
            if free.len() > 1 {
                log::info!("replay: {} messages in {path} have Message-ID <{mid}>; acting on one", free.len());
            }
            if let Some(uid) = pick_one(&free, t.uid, t.size) {
                claimed.insert(uid);
            }
        }
        let mut found: Vec<u32> = claimed.into_iter().collect();
        found.sort_unstable();
        Ok(Some(found))
    }

    /// The Message-ID (normalised, `None` if it has none) and RFC822.SIZE of each of `uids`
    /// in the selected folder that still exists.
    async fn message_ids(&mut self, uids: &[u32]) -> NetResult<HashMap<u32, (Option<String>, Option<u32>)>> {
        let wanted: HashSet<u32> = uids.iter().copied().collect();
        let mut out = HashMap::new();
        for set in imap::uid_sets(uids, MAX_RANGES) {
            let session = &mut self.session;
            let fetches = timed(FETCH_TIMEOUT, async move {
                let stream =
                    session.uid_fetch(&set, "(UID RFC822.SIZE BODY.PEEK[HEADER.FIELDS (MESSAGE-ID)])").await?;
                stream.try_collect::<Vec<_>>().await
            })
            .await?;
            for f in fetches {
                if let Some(uid) = f.uid.filter(|u| wanted.contains(u)) {
                    out.insert(uid, (f.header().and_then(header_message_id), f.size));
                }
            }
        }
        Ok(out)
    }

    /// The messages in the selected folder whose Message-ID is exactly `mid` (normalised, no
    /// angle brackets), as (uid, RFC822.SIZE) by uid. SEARCH HEADER only finds substrings,
    /// and servers compare without case, so each hit's header is fetched and compared.
    async fn search_mid(&mut self, mid: &str) -> NetResult<Vec<(u32, Option<u32>)>> {
        let query = format!("HEADER Message-ID {}", imap::quote(&format!("<{mid}>")));
        let hits: Vec<u32> = match timed(COMMAND_TIMEOUT, self.session.uid_search(&query)).await {
            Ok(set) => set.into_iter().collect(),
            Err(NetError::Refused(m)) => {
                log::info!("replay: search refused ({m})");
                return Ok(vec![]);
            }
            Err(e) => return Err(e),
        };
        if hits.is_empty() {
            return Ok(vec![]);
        }
        let mut exact: Vec<(u32, Option<u32>)> = self
            .message_ids(&hits)
            .await?
            .into_iter()
            .filter(|(_, (m, _))| m.as_deref() == Some(mid))
            .map(|(u, (_, size))| (u, size))
            .collect();
        if exact.len() < hits.len() {
            log::info!("replay: {} of {} hits for <{mid}> have another Message-ID", hits.len() - exact.len(), hits.len());
        }
        exact.sort_unstable();
        Ok(exact)
    }

    // ------------------------------------------------------------ messages

    /// Fetches and parses one batch of messages: whole, or for a large one (as `mode` and
    /// its size in `sizes` say, unless it's in `whole_only`) a skeleton of its text
    /// ([`partial`]). The time allowed scales with the sizes. A message the parser chokes
    /// on comes back as `Err` with the reason; any other failure fails the batch.
    async fn fetch_batch(
        &mut self,
        path: &str,
        batch: &[u32],
        sizes: &HashMap<u32, u64>,
        mode: DownloadMode,
        whole_only: &HashSet<u32>,
    ) -> NetResult<Vec<(Fetched, Result<ParsedMessage, String>)>> {
        let (mut whole, parts): (Vec<u32>, Vec<u32>) = batch.iter().partition(|u| {
            whole_only.contains(u) || mode.wants_full(sizes.get(u).and_then(|s| u32::try_from(*s).ok()))
        });
        let mut items: Vec<Fetched> = Vec::with_capacity(batch.len());
        if !parts.is_empty() {
            let (skeletons, fallback) = self.fetch_skeletons(&parts).await?;
            items.extend(skeletons);
            whole.extend(fallback);
        }
        if !whole.is_empty() {
            let cost: u64 = whole.iter().map(|u| sizes.get(u).copied().unwrap_or(0)).sum();
            items.extend(self.fetch_whole(&whole, cost).await?);
        }
        let failing = {
            let hook = self.sh.test_failures();
            batch.iter().copied().find(|u| hook.fetch.contains(&(path.to_string(), *u)))
        };
        if let Some(uid) = failing {
            log::debug!("test hook: failing a fetch of uid {uid} in {path}");
            return Err(NetError::Offline(format!("test hook: fetch of uid {uid} failed")));
        }
        // Each message parsed on its own, so a parser panic costs only that message.
        tokio::task::spawn_blocking(move || {
            items
                .into_iter()
                .map(|f| {
                    let p = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        if f.partial == partial::COMPLETE {
                            mime::parse(&f.body)
                        } else {
                            mime::parse_skeleton(&f.body)
                        }
                    }))
                    .map_err(|panic| format!("the message couldn't be read ({})", panic_text(&panic)));
                    (f, p)
                })
                .collect()
        })
        .await
        .map_err(|e| NetError::Refused(format!("parser crashed: {e}")))
    }

    /// Fetches whole messages (`bytes`: their total size, which scales the time allowed).
    async fn fetch_whole(&mut self, uids: &[u32], bytes: u64) -> NetResult<Vec<Fetched>> {
        let set = imap::uid_set(uids);
        let session = &mut self.session;
        let fetches = timed(fetch_timeout(bytes), async move {
            let stream = session.uid_fetch(&set, "(UID FLAGS INTERNALDATE RFC822.SIZE BODY.PEEK[])").await?;
            stream.try_collect::<Vec<_>>().await
        })
        .await?;
        let wanted: HashSet<u32> = uids.iter().copied().collect();
        Ok(fetches
            .iter()
            .filter_map(|f| {
                let uid = f.uid.filter(|u| wanted.contains(u))?;
                let body = f.body()?.to_vec();
                let mut item = Fetched::meta(f, uid);
                if f.size.is_none() {
                    item.size = body.len() as u32;
                }
                item.body = body;
                Some(item)
            })
            .collect())
    }

    /// Fetches the skeletons of large messages ([`partial`]): their structure and header
    /// first, then the text (and small inline pictures), in one command for each group of
    /// messages shaped alike. Returns the skeletons, and the uids to fetch whole
    /// instead (no structure from the server, too many parts, a section missing).
    async fn fetch_skeletons(&mut self, uids: &[u32]) -> NetResult<(Vec<Fetched>, Vec<u32>)> {
        struct Plan {
            meta: Fetched,
            header: Vec<u8>,
            tree: partial::Part,
        }
        let wanted: HashSet<u32> = uids.iter().copied().collect();
        let mut plans: HashMap<u32, Plan> = HashMap::new();
        let mut fallback: Vec<u32> = Vec::new();
        for set in imap::uid_sets(uids, MAX_RANGES) {
            let session = &mut self.session;
            let fetches = timed(FETCH_TIMEOUT, async move {
                let stream = session
                    .uid_fetch(&set, "(UID FLAGS INTERNALDATE RFC822.SIZE BODYSTRUCTURE BODY.PEEK[HEADER])")
                    .await?;
                stream.try_collect::<Vec<_>>().await
            })
            .await?;
            for f in &fetches {
                let Some(uid) = f.uid.filter(|u| wanted.contains(u)) else { continue };
                match (f.header(), f.bodystructure()) {
                    (Some(header), Some(structure)) => {
                        let plan = Plan {
                            meta: Fetched::meta(f, uid),
                            header: header.to_vec(),
                            tree: partial::from_bodystructure(structure),
                        };
                        plans.insert(uid, plan);
                    }
                    _ => fallback.push(uid),
                }
            }
        }
        // Messages shaped alike share one FETCH for their parts.
        let mut groups: HashMap<String, Vec<u32>> = HashMap::new();
        for (uid, plan) in &plans {
            match partial::fetch_items(&plan.tree) {
                Some(items) => groups.entry(items).or_default().push(*uid),
                None => fallback.push(*uid),
            }
        }
        let mut got: HashMap<u32, HashMap<partial::Section, Vec<u8>>> = HashMap::new();
        for (items, group) in &groups {
            if items.is_empty() {
                continue;
            }
            let wanted_sections = partial::sections(&plans[&group[0]].tree);
            for set in imap::uid_sets(group, MAX_RANGES) {
                let query = format!("(UID {items})");
                let session = &mut self.session;
                let fetches = timed(FETCH_TIMEOUT, async move {
                    let stream = session.uid_fetch(&set, &query).await?;
                    stream.try_collect::<Vec<_>>().await
                })
                .await?;
                for f in &fetches {
                    let Some(uid) = f.uid.filter(|u| plans.contains_key(u)) else { continue };
                    let entry = got.entry(uid).or_default();
                    for s in &wanted_sections {
                        if let Some(data) = f.section(&section_path(s)) {
                            entry.insert(s.clone(), data.to_vec());
                        }
                    }
                }
            }
        }
        let mut out = Vec::with_capacity(plans.len());
        let empty = HashMap::new();
        for (uid, plan) in plans {
            if fallback.contains(&uid) {
                continue;
            }
            let sections = got.get(&uid).unwrap_or(&empty);
            match partial::assemble(&plan.header, &plan.tree, &|s| sections.get(s).cloned()) {
                Some((body, level)) => {
                    let mut item = plan.meta;
                    item.body = body;
                    item.partial = level;
                    out.push(item);
                }
                None => {
                    log::info!("sync: couldn't piece together uid {uid} from its parts; fetching it whole");
                    fallback.push(uid);
                }
            }
        }
        Ok((out, fallback))
    }

    /// Records a message that couldn't be fetched or read, so passes leave it alone for
    /// [`SKIP_RETRY`], and tells the user.
    fn skip(&self, folder: &Folder, uid: u32, why: &str) -> NetResult<()> {
        log::warn!("sync: skipping uid {uid} in {} for now: {why}", folder.path);
        self.sh.with_store(|s| s.skip_uid(folder.id, uid, why))?;
        self.sh.emit(EngineEvent::ActionFailed {
            account_id: self.account_id,
            message: format!(
                "Couldn't download a message in {} ({why}). It will be tried again tomorrow.",
                folder.name
            ),
        });
        Ok(())
    }

    /// After a failed command in `path`: reconnects if the connection may be unusable (a
    /// timeout or broken response can leave it mid-reply), then selects `path` again.
    /// `false` if the folder's UIDVALIDITY is no longer `uidvalidity`.
    async fn recover(&mut self, path: &str, uidvalidity: Option<u32>, e: &NetError) -> NetResult<bool> {
        if matches!(e, NetError::Offline(_)) {
            self.reconnect().await?;
        }
        let mailbox = timed(COMMAND_TIMEOUT, self.session.select(path)).await?;
        Ok(mailbox.uid_validity == uidvalidity)
    }

    /// Replaces the connection with a new one. Fails like a first connect would (offline,
    /// wrong password), which ends the session.
    async fn reconnect(&mut self) -> NetResult<()> {
        let account_id = self.account_id;
        let account = self.sh.with_store(|s| s.get_account(account_id))?;
        let (session, caps) = self.sh.connect_imap(&account).await?;
        // The old one may be half-way through a reply: drop it rather than wait on LOGOUT.
        drop(std::mem::replace(&mut self.session, session));
        self.caps = caps;
        log::info!("account {account_id}: reconnected");
        Ok(())
    }

    /// Syncs a folder, keeping its failure from stopping the rest of the pass: a refusal is
    /// logged, a broken connection is replaced. Only what would break every folder (can't
    /// reconnect, wrong password, local database error) is returned.
    async fn sync_guarded(&mut self, folder: &Folder) -> NetResult<()> {
        match self.sync_one(folder).await {
            Ok(()) => Ok(()),
            Err(NetError::Refused(m)) => {
                log::warn!("sync: {}: {m}", folder.path);
                Ok(())
            }
            Err(e @ NetError::Offline(_)) => {
                log::warn!("sync: {}: {e}; reconnecting for the other folders", folder.path);
                self.reconnect().await
            }
            Err(e) => Err(e),
        }
    }

    /// Brings one folder up to date. Returns the INBOX arrivals of this pass.
    async fn sync_folder(&mut self, folder: &Folder) -> NetResult<FolderPass> {
        let account_id = self.account_id;
        let condstore = self.caps.condstore;
        let session = &mut self.session;
        let select = async move {
            if condstore {
                session.select_condstore(&folder.path).await
            } else {
                session.select(&folder.path).await
            }
        };
        let mailbox = match timed(COMMAND_TIMEOUT, select).await {
            Ok(m) => m,
            Err(NetError::Refused(m)) => {
                log::info!("sync: can't select {} ({m}); skipping", folder.path);
                return Ok(FolderPass { arrivals: vec![], prev_uidnext: None });
            }
            Err(e) => return Err(e),
        };
        let uidvalidity = mailbox.uid_validity;
        // Every server sends UIDVALIDITY with SELECT (RFC 3501). async-imap returns what it
        // had read if the connection ends mid-reply, so a reply without it was cut short
        // (seen on Android when the app comes back from the background); syncing against
        // its empty mailbox would clear the local folder.
        if uidvalidity.is_none() {
            return Err(NetError::Offline(format!("the connection dropped while opening {}", folder.path)));
        }
        if self.sh.test_failures().folders.contains(&folder.path) {
            log::debug!("test hook: failing the sync of {}", folder.path);
            return Err(NetError::Offline(format!("test hook: sync of {} failed", folder.path)));
        }

        // Local state and what queued actions still need, read together.
        let (prev, local, ex, cleared) = self.sh.with_store(|s| {
            s.transaction(|s| {
                let mut st = s.folder_sync_state(folder.id)?;
                let mut cleared = false;
                if let (Some(old), Some(new)) = (st.uidvalidity, uidvalidity) {
                    if old != new {
                        log::info!("sync: UIDVALIDITY of {} changed; refetching", folder.path);
                        s.clear_folder(folder.id)?;
                        st = FolderSyncState { uidvalidity: None, uidnext: None, last_sync: st.last_sync };
                        // Record the new validity now so replay trusts uids from here on.
                        s.set_folder_sync_state(
                            folder.id,
                            &FolderSyncState { uidvalidity: Some(new), uidnext: None, last_sync: st.last_sync },
                        )?;
                        cleared = true;
                    }
                }
                let local: HashSet<u32> = s.folder_uids(folder.id)?.into_iter().collect();
                let pending = s.pending_actions()?;
                Ok((st, local, exclusions(&pending, account_id, &folder.path), cleared))
            })
        })?;
        if cleared {
            self.sh.emit(EngineEvent::MessagesChanged { folder_ids: vec![folder.id] });
        }
        // With CONDSTORE, flags already synced up to a HIGHESTMODSEQ needn't all be fetched again.
        let modseq_now = mailbox.highest_modseq.filter(|_| condstore);
        let modseq_before = match modseq_now {
            Some(_) => self.sh.with_store(|s| s.folder_modseq(folder.id))?,
            None => None,
        };

        let server: HashSet<u32> = if mailbox.exists == 0 {
            HashSet::new()
        } else {
            timed(COMMAND_TIMEOUT, self.session.uid_search("ALL")).await?
        };

        let mut changed = false;
        let gone: Vec<u32> = local.difference(&server).copied().collect();
        if !gone.is_empty() {
            self.sh.with_store(|s| s.remove_uids(folder.id, &gone))?;
            changed = true;
        }

        // Messages that failed before: forgotten once gone from the server, left alone until
        // a day has passed since the last attempt.
        let skipped = self.sh.with_store(|s| s.skipped_uids(folder.id))?;
        let vanished: Vec<u32> = skipped.iter().map(|(u, _, _)| *u).filter(|u| !server.contains(u)).collect();
        if !vanished.is_empty() {
            self.sh.with_store(|s| s.unskip_uids(folder.id, &vanished))?;
        }
        let retry_from = now() - SKIP_RETRY.as_secs() as i64;
        let resting: HashSet<u32> = skipped.iter().filter(|(_, _, at)| *at > retry_from).map(|(u, _, _)| *u).collect();
        let retrying: HashSet<u32> = skipped.iter().map(|(u, _, _)| *u).filter(|u| !resting.contains(u)).collect();

        let mut missing: Vec<u32> = server
            .iter()
            .filter(|u| !local.contains(u) && !ex.uids.contains(u) && !resting.contains(u))
            .copied()
            .collect();
        missing.sort_unstable_by(|a, b| b.cmp(a)); // newest first
        let total = missing.len() as u32;
        let mut done = 0u32;
        let mut arrivals: Vec<Arrival> = Vec::new();
        let is_inbox = folder.role == Some(FolderRole::Inbox);
        let mut ex = ex;
        let mode = DownloadMode::from_setting(self.sh.with_store(|s| s.get_setting(partial::DOWNLOAD_SETTING))?.as_deref());
        let (batches, sizes) = self.plan_batches(&missing, mode).await?;
        if total > 0 {
            self.sh.emit(EngineEvent::SyncStatus {
                account_id,
                status: SyncState::Syncing { folder: folder.name.clone(), done: 0, total },
            });
        }

        // A batch that fails is halved and tried again, down to single messages; a single
        // message that still fails is skipped (see `skip`), so one bad message can't block
        // the folder, or every later pass.
        let mut queue: VecDeque<Vec<u32>> = batches.into();
        // Messages whose partial download failed on their own: fetched whole instead, in
        // case the server mishandles part fetches, before they're given up on.
        let mut whole_only: HashSet<u32> = HashSet::new();
        while let Some(batch) = queue.pop_front() {
            let fetched = match self.fetch_batch(&folder.path, &batch, &sizes, mode, &whole_only).await {
                Ok(f) => f,
                Err(e @ NetError::Store(_)) => return Err(e),
                Err(e) => {
                    log::warn!("sync: fetching {} message(s) from {} failed: {e}", batch.len(), folder.path);
                    if !self.recover(&folder.path, uidvalidity, &e).await? {
                        // UIDVALIDITY changed under us; the next pass starts over.
                        return Ok(FolderPass { arrivals, prev_uidnext: prev.uidnext });
                    }
                    let uid = batch[0];
                    let partly = !mode.wants_full(sizes.get(&uid).and_then(|s| u32::try_from(*s).ok()));
                    if batch.len() > 1 {
                        let (first, second) = batch.split_at(batch.len() / 2);
                        queue.push_front(second.to_vec());
                        queue.push_front(first.to_vec());
                    } else if partly && whole_only.insert(uid) {
                        log::info!("sync: fetching uid {uid} in {} whole after its partial download failed", folder.path);
                        queue.push_front(batch);
                    } else {
                        self.skip(folder, batch[0], &e.message())?;
                        done += 1;
                    }
                    continue;
                }
            };
            let mut parsed: Vec<(Fetched, ParsedMessage)> = Vec::with_capacity(fetched.len());
            for (f, p) in fetched {
                match p {
                    Ok(p) => parsed.push((f, p)),
                    Err(why) => self.skip(folder, f.uid, &why)?,
                }
            }
            let fetched_again: Vec<u32> =
                parsed.iter().map(|(f, _)| f.uid).filter(|u| retrying.contains(u)).collect();

            let mids_excluded = &ex.mids;
            let stored = self.sh.with_store(|s| {
                s.transaction(|s| {
                    if !fetched_again.is_empty() {
                        s.unskip_uids(folder.id, &fetched_again)?;
                    }
                    let orphans = uid_null_ids(s, folder.id)?;
                    let mut out = Vec::new();
                    for (f, p) in parsed {
                        if p.message_id.as_deref().is_some_and(|m| mids_excluded.contains(m)) {
                            continue; // queued to leave this folder; replay will move it
                        }
                        let from_email = p.from.as_ref().map(|a| a.email.clone()).unwrap_or_default();
                        let from_display = p
                            .from
                            .as_ref()
                            .and_then(|a| a.name.clone())
                            .filter(|n| !n.trim().is_empty())
                            .unwrap_or_else(|| from_email.clone());
                        let subject = p.subject.clone();
                        let date = if p.date != 0 { p.date } else { f.internal_date };
                        let message = NewMessage {
                            account_id,
                            folder_id: folder.id,
                            uid: Some(f.uid),
                            is_read: f.seen,
                            is_flagged: f.flagged,
                            is_draft: f.draft,
                            is_answered: f.answered,
                            size: f.size,
                            internal_date: f.internal_date,
                            parsed: p,
                            raw: f.body,
                        };
                        let id = if f.partial == partial::COMPLETE {
                            s.upsert_message(&message)?
                        } else {
                            s.upsert_partial_message(&message, f.partial)?
                        };
                        out.push(Arrival {
                            id,
                            uid: f.uid,
                            from_email,
                            from_display,
                            subject,
                            date,
                            is_read: f.seen,
                            adopted: orphans.contains(&id),
                        });
                    }
                    Ok(out)
                })
            })?;
            done += batch.len() as u32;
            if !stored.is_empty() {
                changed = true;
                self.sh.emit(EngineEvent::MessagesChanged { folder_ids: vec![folder.id] });
            }
            if total > 0 {
                self.sh.emit(EngineEvent::SyncStatus {
                    account_id,
                    status: SyncState::Syncing { folder: folder.name.clone(), done, total },
                });
            }
            if is_inbox {
                arrivals.extend(stored);
            }

            // A long first sync shouldn't hold up new mail or the user's own changes: with
            // either waiting, INBOX (or replay) goes first, then this folder carries on.
            let inbox_wanted = !is_inbox && done < total && self.inbox_wanted();
            if inbox_wanted || (done < total && self.has_due_actions()?) {
                if inbox_wanted {
                    log::debug!("sync: INBOX first, then the rest of {}", folder.path);
                    self.inbox_between_batches().await?;
                } else {
                    // Destinations get synced later in this pass.
                    self.replay().await?;
                }
                let again = timed(COMMAND_TIMEOUT, self.session.select(&folder.path)).await?;
                if again.uid_validity != uidvalidity {
                    // Changed under us; the next pass starts over.
                    return Ok(FolderPass { arrivals, prev_uidnext: prev.uidnext });
                }
                let pending = self.sh.with_store(|s| s.pending_actions())?;
                ex = exclusions(&pending, account_id, &folder.path);
            }
        }

        // Flags of messages we already had: all of them, or with CONDSTORE only those changed
        // since the last pass (none at all if HIGHESTMODSEQ hasn't moved).
        let existing: Vec<u32> =
            local.intersection(&server).filter(|u| !ex.uids.contains(u)).copied().collect();
        // While a queued action holds back a message's flags, the folder keeps its old
        // HIGHESTMODSEQ, so the server's flags for it are looked at again afterwards.
        let mut held_back = local.intersection(&server).any(|u| ex.uids.contains(u));
        let since = modseq_before.filter(|_| modseq_now.is_some());
        if !existing.is_empty() && since.is_some() && since == modseq_now {
            log::debug!("sync: flags in {} unchanged since modseq {}", folder.path, since.unwrap_or(0));
        } else if !existing.is_empty() {
            let query = match since {
                Some(m) => format!("(UID FLAGS) (CHANGEDSINCE {m})"),
                None => "(UID FLAGS)".to_string(),
            };
            let session = &mut self.session;
            let fetches = timed(FETCH_TIMEOUT, async move {
                let stream = session.uid_fetch("1:*", &query).await?;
                stream.try_collect::<Vec<_>>().await
            })
            .await?;
            log::debug!(
                "sync: {} flag responses from {} ({})",
                fetches.len(),
                folder.path,
                since.map_or("all".to_string(), |m| format!("changed since {m}"))
            );
            let existing: HashSet<u32> = existing.into_iter().collect();
            let flags: Vec<(u32, ServerFlags)> = fetches
                .iter()
                .filter_map(|f| {
                    let uid = f.uid.filter(|u| existing.contains(u))?;
                    let mut flags = ServerFlags::default();
                    for flag in f.flags() {
                        match flag {
                            async_imap::types::Flag::Seen => flags.read = true,
                            async_imap::types::Flag::Flagged => flags.flagged = true,
                            async_imap::types::Flag::Answered => flags.answered = true,
                            _ => {}
                        }
                    }
                    Some((uid, flags))
                })
                .collect();
            drop(fetches);
            // In chunks, so the store isn't locked for the whole of a big folder at once.
            for chunk in flags.chunks(FLAG_CHUNK) {
                let (any, held) = self.sh.with_store(|s| {
                    s.transaction(|s| {
                        // Re-read: an action may have been queued while we were fetching.
                        let pending = s.pending_actions()?;
                        let ex = exclusions(&pending, account_id, &folder.path);
                        let mut any = false;
                        let mut held = false;
                        for &(uid, flags) in chunk {
                            if ex.uids.contains(&uid) {
                                held = true;
                            } else {
                                any |= s.set_flags_by_uid(folder.id, uid, flags)?;
                            }
                        }
                        Ok((any, held))
                    })
                })?;
                changed |= any;
                held_back |= held;
            }
        }

        // Server state wins for local copies that never got a uid and nothing still refers to.
        let swept = self.sh.with_store(|s| {
            s.transaction(|s| {
                let pending = s.pending_actions()?;
                if referenced(&pending, account_id, &folder.path) {
                    return Ok(0);
                }
                Ok(s.conn.execute(
                    "DELETE FROM messages WHERE folder_id = ?1 AND uid IS NULL",
                    params![folder.id],
                )?)
            })
        })?;
        changed |= swept > 0;

        let modseq = if held_back { modseq_before } else { modseq_now };
        let uidnext = seen_uidnext(mailbox.uid_next, &server);
        if uidnext != mailbox.uid_next && !server.is_empty() {
            log::debug!(
                "sync: {} has UIDNEXT {} but nothing listed from {} up; new mail starts there",
                folder.path,
                mailbox.uid_next.unwrap_or(0),
                uidnext.unwrap_or(0)
            );
        }
        self.sh.with_store(|s| {
            s.transaction(|s| {
                s.set_folder_sync_state(
                    folder.id,
                    &FolderSyncState { uidvalidity, uidnext, last_sync: Some(now()) },
                )?;
                s.set_folder_modseq(folder.id, modseq)
            })
        })?;
        if changed {
            self.sh.emit(EngineEvent::MessagesChanged { folder_ids: vec![folder.id] });
        }

        Ok(FolderPass { arrivals, prev_uidnext: prev.uidnext })
    }

    /// Syncs a folder; for INBOX also applies rules and announces new mail.
    async fn sync_one(&mut self, folder: &Folder) -> NetResult<()> {
        let pass = self.sync_folder(folder).await?;
        if folder.role == Some(FolderRole::Inbox) && !pass.arrivals.is_empty() {
            self.finish_inbox(folder, pass)?;
        }
        Ok(())
    }

    /// Rules, then NewMail for the unread ones, on INBOX mail that has just arrived (see
    /// [`just_arrived`]).
    fn finish_inbox(&mut self, folder: &Folder, pass: FolderPass) -> NetResult<()> {
        let account_id = self.account_id;
        let arrived = just_arrived(&pass.arrivals, pass.prev_uidnext);
        if arrived.is_empty() {
            return Ok(());
        }
        let rules = self.sh.with_store(|s| s.rules_for(account_id))?;
        let doomed: HashSet<String> = rules
            .iter()
            .filter(|r| matches!(r.action, RuleAction::Delete))
            .map(|r| r.from_email.trim().to_lowercase())
            .collect();
        let mut deleted: HashSet<i64> = HashSet::new();
        if !doomed.is_empty() {
            let ids: Vec<i64> = arrived
                .iter()
                .filter(|a| doomed.contains(&a.from_email.trim().to_lowercase()))
                .map(|a| a.id)
                .collect();
            if !ids.is_empty() {
                let trash = self.sh.with_store(|s| {
                    ops::delete_messages(s, &ids)?;
                    s.folder_by_role(account_id, FolderRole::Trash)
                })?;
                deleted.extend(ids);
                let mut folder_ids = vec![folder.id];
                folder_ids.extend(trash.map(|t| t.id));
                self.sh.emit(EngineEvent::MessagesChanged { folder_ids });
            }
        }
        // Meeting responses to the user's own meetings update their tracking (unless the
        // setting turns that off); see `dav::meetings::auto_track` for the checks.
        for a in arrived.iter().filter(|a| !deleted.contains(&a.id)) {
            match self.sh.with_store(|s| crate::dav::meetings::auto_track(s, a.id)) {
                Ok(true) => log::info!("sync: tracked a meeting response from {}", a.from_email),
                Ok(false) => {}
                Err(e) => log::warn!("sync: couldn't track the meeting response in message {}: {e}", a.id),
            }
        }
        let mut fresh: Vec<&Arrival> =
            arrived.into_iter().filter(|a| !a.is_read && !deleted.contains(&a.id)).collect();
        if fresh.is_empty() {
            return Ok(());
        }
        fresh.sort_by_key(|a| (a.date, a.uid));
        let latest = fresh[fresh.len() - 1];
        self.sh.emit(EngineEvent::NewMail {
            account_id,
            count: fresh.len() as u32,
            latest_subject: latest.subject.clone(),
            latest_from: latest.from_display.clone(),
            latest_id: latest.id,
        });
        Ok(())
    }

    /// Local folders that exist on the server, can be selected and are downloaded, INBOX
    /// first, then Sent, Drafts and the rest. Folders that aren't downloaded (Gmail's All
    /// Mail, unless the user asked for it) are skipped, and any local copy of their mail
    /// dropped ([`drop_undownloaded`]).
    fn syncable_folders(&self) -> NetResult<Vec<Folder>> {
        let account_id = self.account_id;
        let all = self.sh.with_store(|s| s.list_folders(Some(account_id)))?;
        let dropped = self.sh.with_store(|s| drop_undownloaded(s, account_id, &all))?;
        if !dropped.is_empty() {
            self.sh.emit(EngineEvent::MessagesChanged { folder_ids: dropped });
        }
        let mut folders: Vec<Folder> = all
            .into_iter()
            .filter(|f| !f.not_downloaded && self.server.get(&f.path).is_some_and(|r| !r.noselect))
            .collect();
        let rank = |f: &Folder| match f.role {
            Some(FolderRole::Inbox) => 0,
            Some(FolderRole::Sent) => 1,
            Some(FolderRole::Drafts) => 2,
            _ => 3,
        };
        folders.sort_by(|a, b| rank(a).cmp(&rank(b)).then_with(|| a.path.to_lowercase().cmp(&b.path.to_lowercase())));
        Ok(folders)
    }

    fn folder_by_path(&self, path: &str) -> NetResult<Option<Folder>> {
        let account_id = self.account_id;
        Ok(self.sh.with_store(|s| s.folder_by_path(account_id, path))?)
    }

    fn inbox(&self) -> NetResult<Option<Folder>> {
        let account_id = self.account_id;
        Ok(self.sh.with_store(|s| s.folder_by_role(account_id, FolderRole::Inbox))?)
    }

    // ---------------------------------------------------------------- passes

    /// LIST, replay, every folder, then drop folders the server no longer has.
    async fn full_sync(&mut self) -> NetResult<()> {
        log::debug!("sync: account {}: full pass starts", self.account_id);
        self.refresh_folders().await?;
        let replayed = self.replay().await?;
        if replayed.touched.iter().any(|p| !self.server.contains_key(p)) {
            self.refresh_folders().await?;
        }
        // INBOX first; one awkward folder doesn't stop the rest.
        for folder in self.syncable_folders()? {
            self.sync_guarded(&folder).await?;
        }
        // LIST again: replay may have created folders, and the list must be current
        // before anything is deleted. No folder operation may run in between (see
        // `Shared::folder_lock`).
        let folder_lock = self.sh.folder_lock.clone();
        let guard = folder_lock.lock().await;
        self.refresh_folders_locked().await?;
        self.remove_absent_folders()?;
        drop(guard);
        // Rules may have queued deletions.
        if self.has_due_actions()? {
            self.replay_and_sync().await?;
        }
        self.park().await?;
        log::debug!("sync: account {}: full pass done", self.account_id);
        self.idle_status();
        Ok(())
    }

    /// Leaves INBOX selected between passes: some servers drop a connection whose selected
    /// folder is deleted by another client.
    async fn park(&mut self) -> NetResult<()> {
        if let Some(inbox) = self.inbox()? {
            match timed(COMMAND_TIMEOUT, self.session.select(&inbox.path)).await {
                Ok(_) | Err(NetError::Refused(_)) => {}
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    /// Splits UIDs to fetch into batches of at most [`BATCH`] messages and about
    /// [`BATCH_BYTES`] of what fetching them costs under `mode` (one big message always gets
    /// a batch of its own). Also returns each message's RFC822.SIZE.
    async fn plan_batches(&mut self, uids: &[u32], mode: DownloadMode) -> NetResult<(Vec<Vec<u32>>, HashMap<u32, u64>)> {
        if uids.is_empty() {
            return Ok((vec![], HashMap::new()));
        }
        let mut sizes: HashMap<u32, u64> = HashMap::new();
        for set in imap::uid_sets(uids, MAX_RANGES) {
            let session = &mut self.session;
            let fetches = timed(FETCH_TIMEOUT, async move {
                let stream = session.uid_fetch(&set, "(UID RFC822.SIZE)").await?;
                stream.try_collect::<Vec<_>>().await
            })
            .await?;
            for f in fetches {
                if let (Some(uid), Some(size)) = (f.uid, f.size) {
                    sizes.insert(uid, size as u64);
                }
            }
        }
        let mut batches: Vec<Vec<u32>> = Vec::new();
        let mut current: Vec<u32> = Vec::new();
        let mut bytes = 0u64;
        for &uid in uids {
            let size = fetch_cost(mode, sizes.get(&uid).copied());
            if !current.is_empty() && (current.len() >= BATCH || bytes + size > BATCH_BYTES) {
                batches.push(std::mem::take(&mut current));
                bytes = 0;
            }
            current.push(uid);
            bytes += size;
        }
        if !current.is_empty() {
            batches.push(current);
        }
        Ok((batches, sizes))
    }

    /// True if new mail (an IDLE wake-up) or a sync request is waiting. Takes them: a
    /// request also asks for another full sync once this pass is done.
    fn inbox_wanted(&mut self) -> bool {
        let mut wanted = self.wake.notified().now_or_never().is_some();
        while let Ok(Command::Sync { .. }) = self.cmds.try_recv() {
            self.full_requested = true;
            wanted = true;
        }
        wanted
    }

    /// Replay and INBOX in the middle of another folder's sync. Boxed: it syncs a folder
    /// from within a folder sync.
    fn inbox_between_batches(&mut self) -> std::pin::Pin<Box<dyn std::future::Future<Output = NetResult<()>> + Send + '_>> {
        Box::pin(async move {
            if self.has_due_actions()? {
                // Destinations get synced later in this pass.
                self.replay().await?;
            }
            if let Some(inbox) = self.inbox()? {
                self.sync_guarded(&inbox).await?;
            }
            Ok(())
        })
    }

    /// Replay, then sync INBOX (IDLE wake-ups and polling).
    async fn quick_sync(&mut self) -> NetResult<()> {
        if self.has_due_actions()? {
            self.replay_and_sync().await?;
        }
        if let Some(inbox) = self.inbox()? {
            self.sync_one(&inbox).await?;
        }
        if self.has_due_actions()? {
            self.replay_and_sync().await?;
        }
        self.idle_status();
        Ok(())
    }

    /// Replays queued actions and syncs the folders they touched.
    async fn replay_and_sync(&mut self) -> NetResult<()> {
        let replayed = self.replay().await?;
        let mut seen = HashSet::new();
        for path in replayed.touched {
            if !seen.insert(path.clone()) {
                continue;
            }
            if let Some(folder) = self.folder_by_path(&path)? {
                if !folder.not_downloaded && self.server.get(&path).is_some_and(|r| !r.noselect) {
                    self.sync_guarded(&folder).await?;
                }
            }
        }
        self.park().await
    }

    fn idle_status(&self) {
        self.sh.emit(EngineEvent::SyncStatus {
            account_id: self.account_id,
            status: SyncState::Idle { last_sync: Some(now()) },
        });
    }
}

struct FolderPass {
    arrivals: Vec<Arrival>,
    prev_uidnext: Option<u32>,
}

/// Which of several server messages with a target's Message-ID (`candidates`: (uid,
/// RFC822.SIZE), by uid) to act on: the target's own uid if it's one of them, else the
/// first whose size matches the local copy, else the lowest uid. Never more than one.
fn pick_one(candidates: &[(u32, Option<u32>)], uid: Option<u32>, size: Option<u32>) -> Option<u32> {
    if let Some(u) = uid.filter(|u| candidates.iter().any(|(c, _)| c == u)) {
        return Some(u);
    }
    if let Some(s) = size {
        if let Some((u, _)) = candidates.iter().find(|(_, cs)| *cs == Some(s)) {
            return Some(*u);
        }
    }
    candidates.first().map(|(u, _)| *u)
}

/// The messages of a pass that are new mail, which rules and NewMail apply to. Not on the
/// first sync of a folder or after a UIDVALIDITY reset (no UIDNEXT from before: everything
/// looks new), not messages below the previous UIDNEXT (fetched again, say after a failure),
/// and not local copies being adopted (the user's own move, e.g. back out of Trash).
fn just_arrived(arrivals: &[Arrival], prev_uidnext: Option<u32>) -> Vec<&Arrival> {
    let Some(next) = prev_uidnext else { return vec![] };
    arrivals.iter().filter(|a| a.uid >= next && !a.adopted).collect()
}

/// Where the next pass's new mail starts ([`just_arrived`]): the server's UIDNEXT, but no
/// higher than one past the highest uid this pass actually saw (1 for a folder seen empty).
/// A server may count a message into UIDNEXT before it is listed: GreenMail does while an
/// APPEND is in progress, and a SELECT can say EXISTS 0 with UIDNEXT already past the new
/// message. Recording that UIDNEXT would make the message look old when the next pass
/// fetches it, so rules and NewMail would skip it. A uid below UIDNEXT that this pass didn't
/// see can only be such a message (uids only grow), so starting lower misses nothing.
fn seen_uidnext(uid_next: Option<u32>, server: &HashSet<u32>) -> Option<u32> {
    let seen = server.iter().max().map_or(1, |u| u.saturating_add(1));
    uid_next.map(|n| n.min(seen))
}

/// Ids of messages in a folder that have no uid yet (local moves waiting for sync).
fn uid_null_ids(s: &Store, folder_id: i64) -> crate::Result<HashSet<i64>> {
    let mut stmt = s.conn.prepare("SELECT id FROM messages WHERE folder_id = ?1 AND uid IS NULL")?;
    let rows = stmt.query_map([folder_id], |r| r.get(0))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Leaves each role with one local folder. A role the server gave a folder (`remote`, from
/// [`assign_roles`]) belongs to that folder alone: another that kept it from before (a
/// role only ever gets added by an upsert) loses it. A role no server folder has stays with
/// the oldest local folder holding it (one made locally, like a new Archive waiting for
/// replay to create it).
fn settle_roles(s: &Store, account_id: i64, remote: &[RemoteFolder]) -> crate::Result<()> {
    let owners: HashMap<FolderRole, &str> =
        remote.iter().filter_map(|f| f.role.map(|r| (r, f.path.as_str()))).collect();
    let mut kept: HashSet<FolderRole> = HashSet::new();
    let mut folders = s.list_folders(Some(account_id))?;
    folders.sort_by_key(|f| f.id);
    for f in folders {
        let Some(role) = f.role else { continue };
        let keep = match owners.get(&role) {
            Some(owner) => *owner == f.path,
            None => kept.insert(role),
        };
        if !keep {
            log::info!("sync: {} is no longer the {role:?} folder", f.path);
            s.set_folder_role(f.id, None)?;
        }
    }
    Ok(())
}

/// Forgets the local messages of the account's folders that aren't downloaded (`folders`:
/// the account's folders as listed), unless a queued action still refers to the folder.
/// Covers a folder downloaded before it was known to duplicate the others (a database from
/// before version 8). Returns the folders emptied.
pub(crate) fn drop_undownloaded(s: &Store, account_id: i64, folders: &[Folder]) -> crate::Result<Vec<i64>> {
    s.transaction(|s| {
        let pending = s.pending_actions()?;
        let mut dropped = Vec::new();
        for f in folders.iter().filter(|f| f.not_downloaded && f.total > 0) {
            if referenced(&pending, account_id, &f.path) {
                continue;
            }
            let n = s.forget_folder_messages(f.id)?;
            log::info!("sync: {} isn't downloaded; dropped its {n} local message(s)", f.path);
            dropped.push(f.id);
        }
        Ok(dropped)
    })
}

/// (path, name, delimiter, role, not downloaded) of every folder, for change detection.
type FolderRow = (String, String, Option<String>, Option<FolderRole>, bool);

fn folder_snapshot(s: &Store, account_id: i64) -> crate::Result<Vec<FolderRow>> {
    let mut v: Vec<_> = s
        .list_folders(Some(account_id))?
        .into_iter()
        .map(|f| (f.path, f.name, f.delimiter, f.role, f.not_downloaded))
        .collect();
    v.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(v)
}

/// Takes a replayed action off the queue. A finished AppendCopy hands on to the original's
/// account: the copy has landed, so the original is queued for deletion there (that
/// account's loop picks it up within [`ACTION_CHECK_EVERY`]). Not if that account is gone.
fn complete_and_hand_on(s: &Store, id: i64, action: &Action) -> crate::Result<()> {
    s.complete_action(id)?;
    if let Action::AppendCopy { source, .. } = action {
        if s.get_account(source.account_id).is_ok() {
            s.enqueue(&Action::Expunge {
                account_id: source.account_id,
                folder_path: source.folder_path.clone(),
                targets: vec![source.target.clone()],
            })?;
        }
    }
    Ok(())
}

fn describe_failure(action: &Action, msg: &str) -> String {
    match action {
        Action::SetFlags { targets, read, flagged, answered, .. } => {
            let n = targets.len();
            let what = match (read, flagged, answered) {
                (Some(true), _, _) => "mark as read",
                (Some(false), _, _) => "mark as unread",
                (None, Some(true), _) => "flag",
                (None, Some(false), _) => "unflag",
                (None, None, Some(true)) => "mark as replied",
                (None, None, Some(false)) => "mark as not replied",
                _ => "update",
            };
            format!("Couldn't {what} {} on the server: {msg}", plural(n))
        }
        Action::Move { targets, to_path, .. } => {
            format!("Couldn't move {} to {}: {msg}", plural(targets.len()), imap::decode_utf7(to_path))
        }
        Action::Expunge { targets, .. } => {
            format!("Couldn't delete {} on the server: {msg}", plural(targets.len()))
        }
        Action::AppendDraft { folder_path, .. } => {
            format!("Couldn't save the draft to {}: {msg}", imap::decode_utf7(folder_path))
        }
        Action::AppendCopy { folder_path, .. } => format!(
            "Couldn't move a message to {} in another account, so it was left where it was: {msg}",
            imap::decode_utf7(folder_path)
        ),
        Action::CreateFolder { folder_path, .. } => {
            format!("Couldn't create the folder {} on the server: {msg}", imap::decode_utf7(folder_path))
        }
        Action::SetKeyword { targets, keyword, .. } => {
            format!("Couldn't mark {} as {} on the server: {msg}", plural(targets.len()), keyword.trim_start_matches('$'))
        }
    }
}

fn plural(n: usize) -> String {
    if n == 1 {
        "1 message".to_string()
    } else {
        format!("{n} messages")
    }
}

// ------------------------------------------------------------------- tasks

/// Aborts a spawned task when dropped.
struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

fn status_for(e: &NetError) -> SyncState {
    match e {
        NetError::Offline(m) => SyncState::Offline { message: m.clone() },
        other => SyncState::Error { message: other.message() },
    }
}

/// One account's sync task: connects, syncs, then waits on IDLE / timers / commands.
/// Reconnects with backoff after errors, except a failure [`needs_the_user`]: then it
/// reports it and stops (IDLE connection included) until an explicit sync request, one
/// sign-in attempt per request. Returns when the engine drops the command channel or the
/// account is deleted.
pub(crate) async fn run_account(sh: Shared, account_id: i64, mut cmds: mpsc::UnboundedReceiver<Command>) {
    let mut state = TaskState::default();
    let mut backoff = BACKOFF_MIN;
    loop {
        match session_loop(&sh, account_id, &mut cmds, &mut state, &mut backoff).await {
            Ok(()) => return,
            Err(NetError::Store(crate::Error::NotFound(what))) if what.starts_with("account") => return,
            Err(e) if needs_the_user(&e) => {
                let message = stopped_message(&e);
                log::warn!("account {account_id}: {message} (not retrying until asked)");
                sh.emit(EngineEvent::SyncStatus { account_id, status: SyncState::Error { message } });
                loop {
                    match cmds.recv().await {
                        None => return,
                        Some(Command::Sync { explicit: true }) => break,
                        Some(Command::Sync { explicit: false }) => {}
                    }
                }
                backoff = BACKOFF_MIN;
            }
            Err(e) => {
                log::warn!("account {account_id}: {e}");
                sh.emit(EngineEvent::SyncStatus { account_id, status: status_for(&e) });
                tokio::select! {
                    _ = tokio::time::sleep(backoff) => {}
                    c = cmds.recv() => if c.is_none() { return },
                }
                backoff = (backoff * 2).min(BACKOFF_MAX);
            }
        }
    }
}

async fn session_loop(
    sh: &Shared,
    account_id: i64,
    cmds: &mut mpsc::UnboundedReceiver<Command>,
    state: &mut TaskState,
    backoff: &mut Duration,
) -> NetResult<()> {
    let account = sh.with_store(|s| s.get_account(account_id))?;
    let cfg = sh.oauth.server_config(&account, false);
    let (session, caps) = sh.connect_imap(&account).await?;
    *backoff = BACKOFF_MIN;
    log::info!("account {account_id}: connected to {} ({caps:?})", cfg.host);

    // IDLE from the start, so new mail is seen during a long first sync too.
    let wake = Arc::new(Notify::new());
    // The IDLE connection reports a failure that needs the user here, and stops.
    let (idle_fail_tx, mut idle_fail) = mpsc::unbounded_channel::<NetError>();
    let _idle = if caps.idle {
        let inbox = sh
            .with_store(|s| s.folder_by_role(account_id, FolderRole::Inbox))?
            .map(|f| f.path)
            .unwrap_or_else(|| "INBOX".to_string());
        let renew = sh.idle_renew();
        let watch = idle_watch(sh.clone(), account.clone(), inbox, renew, wake.clone(), idle_fail_tx);
        Some(AbortOnDrop(tokio::spawn(watch)))
    } else {
        None
    };

    let mut sy = Syncer {
        sh,
        account_id,
        caps,
        session,
        server: HashMap::new(),
        state,
        wake: wake.clone(),
        cmds,
        full_requested: false,
        permanent_flags: Vec::new(),
    };
    sy.full_sync().await?;

    let mut next_full = Instant::now() + FULL_SYNC_EVERY;
    let mut next_poll = Instant::now() + POLL_EVERY;
    let mut tick = tokio::time::interval(ACTION_CHECK_EVERY);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        if std::mem::take(&mut sy.full_requested) {
            next_full = Instant::now();
        }
        tokio::select! {
            c = sy.cmds.recv() => match c {
                None => {
                    imap::logout(sy.session).await;
                    return Ok(());
                }
                Some(Command::Sync { .. }) => {
                    while sy.cmds.try_recv().is_ok() {}
                    sy.full_sync().await?;
                    next_full = Instant::now() + FULL_SYNC_EVERY;
                }
            },
            _ = wake.notified() => {
                sy.quick_sync().await?;
                next_poll = Instant::now() + POLL_EVERY;
            }
            Some(e) = idle_fail.recv() => return Err(e),
            _ = tokio::time::sleep_until(next_full) => {
                sy.full_sync().await?;
                next_full = Instant::now() + FULL_SYNC_EVERY;
            }
            _ = tick.tick() => {
                if sy.has_due_actions()? {
                    sy.replay_and_sync().await?;
                    sy.idle_status();
                } else if !caps.idle && Instant::now() >= next_poll {
                    sy.quick_sync().await?;
                    next_poll = Instant::now() + POLL_EVERY;
                }
            }
        }
    }
}

/// Keeps a second connection in IDLE on INBOX and pokes `wake` when the server reports a
/// change. Reconnects by itself and runs until aborted, unless reconnecting fails in a way
/// that [`needs_the_user`]: that goes to `fail` and the watch ends.
async fn idle_watch(
    sh: Shared,
    account: Account,
    inbox: String,
    renew: Duration,
    wake: Arc<Notify>,
    fail: mpsc::UnboundedSender<NetError>,
) {
    let mut backoff = BACKOFF_MIN;
    loop {
        let started = Instant::now();
        if let Err(e) = idle_session(&sh, &account, &inbox, renew, &wake).await {
            if needs_the_user(&e) {
                log::warn!("IDLE on {}: {e}; stopping", account.imap_host);
                let _ = fail.send(e);
                return;
            }
            log::info!("IDLE on {}: {e}", account.imap_host);
        }
        if started.elapsed() > Duration::from_secs(60) {
            backoff = BACKOFF_MIN;
        }
        tokio::time::sleep(backoff).await;
        backoff = (backoff * 2).min(BACKOFF_MAX);
        // Something may have arrived while we were away.
        wake.notify_one();
    }
}

/// One IDLE connection, until it fails. Each connection gets a current access token, so a
/// server that drops the session when its token expires (Exchange Online does) just gets a
/// new one on the reconnect.
async fn idle_session(sh: &Shared, account: &Account, inbox: &str, renew: Duration, wake: &Notify) -> NetResult<()> {
    let cfg = sh.oauth.server_config(account, false);
    let (mut session, _) = sh.connect_imap(account).await?;
    timed(COMMAND_TIMEOUT, session.select(inbox)).await?;
    let mut listening = false;
    loop {
        let mut handle = session.idle();
        timed(COMMAND_TIMEOUT, handle.init()).await?;
        if !std::mem::replace(&mut listening, true) {
            // Mail that arrived after the last INBOX sync but before this IDLE began (the
            // account's first sync can finish before the IDLE connection is up) was never
            // reported: one more INBOX sync catches it.
            log::debug!("IDLE on {}:{}: listening", cfg.host, cfg.port);
            wake.notify_one();
        }
        // wait_with_timeout's clock restarts on every response it skips, keepalives included
        // (Dovecot sends "* OK Still here" every 2 minutes), so on its own it never runs out
        // and IDLE would never be re-issued. The outer timeout is the real deadline.
        let (wait, stop) = handle.wait_with_timeout(renew);
        let response = match tokio::time::timeout(renew, wait).await {
            Ok(r) => r,
            Err(_) => Ok(IdleResponse::Timeout),
        };
        drop(stop);
        let response = response?;
        session = timed(COMMAND_TIMEOUT, handle.done()).await?;
        match response {
            IdleResponse::NewData(_) => wake.notify_one(),
            IdleResponse::Timeout => {
                log::debug!("IDLE on {}:{}: re-issuing after {}s", cfg.host, cfg.port, renew.as_secs())
            }
            IdleResponse::ManualInterrupt => {}
        }
    }
}

// ------------------------------------------------------------ background checks

/// Why a background check of an account failed: the server refused sign-in (or wants
/// something else the user must sort out), or anything else (offline, a timeout...).
pub(crate) enum CheckFailure {
    NeedsTheUser(String),
    Other(String),
}

/// A background check (Android's periodic work, with no sync task running): connect,
/// replay what's queued, sync INBOX (new mail raises NewMail as usual) and log out. No
/// IDLE, and no other folders.
pub(crate) async fn check_inbox(sh: &Shared, account_id: i64) -> Result<(), CheckFailure> {
    let fail = |e: NetError| {
        if needs_the_user(&e) {
            CheckFailure::NeedsTheUser(stopped_message(&e))
        } else {
            CheckFailure::Other(e.to_string())
        }
    };
    let account = sh.with_store(|s| s.get_account(account_id)).map_err(|e| CheckFailure::Other(e.to_string()))?;
    let (session, caps) = sh.connect_imap(&account).await.map_err(fail)?;
    let (_requests, mut cmds) = mpsc::unbounded_channel();
    let mut state = TaskState::default();
    let mut sy = Syncer {
        sh,
        account_id,
        caps,
        session,
        server: HashMap::new(),
        state: &mut state,
        wake: Arc::new(Notify::new()),
        cmds: &mut cmds,
        full_requested: false,
        permanent_flags: Vec::new(),
    };
    let pass = async {
        sy.refresh_folders().await?;
        sy.quick_sync().await
    }
    .await;
    imap::logout(sy.session).await;
    pass.map_err(fail)
}

// ------------------------------------------------------------ one-off jobs

/// Why a message's whole source couldn't be fetched although the server answered.
const SOURCE_CHANGED: &str =
    "This message has changed on the server since it was downloaded. Choose Send/Receive, then try again.";

/// Fetches the whole source of a stored message (one sync only partly downloaded, see
/// [`partial`]) on a connection of its own, stores it and what it says (the full text, the
/// attachments' real sizes), and returns it. The server copy must still be the one stored:
/// same UIDVALIDITY, same Message-ID.
pub(crate) async fn fetch_source(sh: &Shared, message_id: i64) -> NetResult<Vec<u8>> {
    let (loc, account) = sh.with_store(|s| {
        let loc = s.locations(&[message_id])?.remove(0);
        let account = s.get_account(loc.account_id)?;
        Ok((loc, account))
    })?;
    let Some(uid) = loc.target.uid else {
        return Err(NetError::Refused(
            "This message is still being moved on the server. Try again in a moment.".into(),
        ));
    };
    let (mut session, _) = sh.connect_imap(&account).await?;
    let fetched = async {
        let mailbox = timed(COMMAND_TIMEOUT, session.examine(imap::wire_path(&loc.folder_path))).await?;
        if loc.target.uidvalidity.is_some() && mailbox.uid_validity != loc.target.uidvalidity {
            return Err(NetError::Refused(SOURCE_CHANGED.into()));
        }
        let set = uid.to_string();
        let size = loc.target.size.unwrap_or(0) as u64;
        let session = &mut session;
        let fetches = timed(fetch_timeout(size), async move {
            let stream = session.uid_fetch(&set, "(UID BODY.PEEK[])").await?;
            stream.try_collect::<Vec<_>>().await
        })
        .await?;
        fetches
            .iter()
            .find(|f| f.uid == Some(uid))
            .and_then(|f| f.body())
            .map(<[u8]>::to_vec)
            .ok_or_else(|| NetError::Refused("This message is no longer on the server.".into()))
    }
    .await;
    imap::logout(session).await;
    let raw = fetched?;
    let header_end = raw.windows(4).position(|w| w == b"\r\n\r\n").unwrap_or(raw.len());
    if let (Some(want), Some(got)) = (loc.target.message_id.as_deref(), header_message_id(&raw[..header_end])) {
        if norm_mid(want) != got {
            return Err(NetError::Refused(SOURCE_CHANGED.into()));
        }
    }
    let parsed = {
        let raw = raw.clone();
        tokio::task::spawn_blocking(move || mime::parse(&raw))
            .await
            .map_err(|e| NetError::Refused(format!("the message couldn't be read ({e})")))?
    };
    sh.with_store(|s| s.store_full_raw(message_id, &raw, &parsed))?;
    log::info!("fetched the rest of message {message_id} ({} bytes)", raw.len());
    sh.emit(EngineEvent::MessagesChanged { folder_ids: vec![loc.folder_id] });
    Ok(raw)
}

/// Appends a sent message to the account's Sent folder (creating "Sent", or "INBOX.Sent"
/// where every folder is under INBOX, if the account has none) on its own connection.
/// Returns the folder path used.
pub(crate) async fn append_sent(sh: &Shared, account: &Account, raw: &[u8]) -> NetResult<String> {
    let (mut session, _) = sh.connect_imap(account).await?;
    let existing = sh.with_store(|s| s.folder_by_role(account.id, FolderRole::Sent))?;
    let (path, delimiter) = match &existing {
        Some(f) => (f.path.clone(), f.delimiter.clone()),
        None => sh.with_store(|s| ops::default_folder_path(s, account.id, "Sent"))?,
    };
    let result = async {
        match timed(COMMAND_TIMEOUT, session.append(&path, Some("(\\Seen)"), None, raw)).await {
            Ok(()) => Ok(()),
            Err(NetError::Refused(_)) => {
                // Most likely the folder doesn't exist yet.
                match timed(COMMAND_TIMEOUT, session.create(&path)).await {
                    Ok(()) | Err(NetError::Refused(_)) => {}
                    Err(e) => return Err(e),
                }
                let _ = timed(COMMAND_TIMEOUT, session.subscribe(&path)).await;
                timed(COMMAND_TIMEOUT, session.append(&path, Some("(\\Seen)"), None, raw)).await
            }
            Err(e) => Err(e),
        }
    }
    .await;
    imap::logout(session).await;
    result?;
    if existing.is_none() {
        sh.with_store(|s| {
            s.upsert_folder(account.id, &path, "Sent", delimiter.as_deref(), Some(FolderRole::Sent))?;
            Ok(())
        })?;
        sh.emit(EngineEvent::FoldersChanged { account_id: account.id });
    }
    Ok(path)
}

/// True if the account's Sent folder on the server holds a message with Message-ID `mid`
/// (bare, compared exactly). False if the account has no Sent folder. Its own connection.
pub(crate) async fn in_sent(sh: &Shared, account: &Account, mid: &str) -> NetResult<bool> {
    let Some(sent) = sh.with_store(|s| s.folder_by_role(account.id, FolderRole::Sent))? else {
        return Ok(false);
    };
    let (mut session, _) = sh.connect_imap(account).await?;
    let result = async {
        match timed(COMMAND_TIMEOUT, session.select(imap::wire_path(&sent.path))).await {
            Ok(_) => {}
            Err(NetError::Refused(_)) => return Ok(false),
            Err(e) => return Err(e),
        }
        let query = format!("HEADER Message-ID {}", imap::quote(&format!("<{mid}>")));
        let hits: Vec<u32> = timed(COMMAND_TIMEOUT, session.uid_search(&query)).await?.into_iter().collect();
        for set in imap::uid_sets(&hits, MAX_RANGES) {
            let s = &mut session;
            let fetches = timed(FETCH_TIMEOUT, async move {
                let stream = s.uid_fetch(&set, "(UID BODY.PEEK[HEADER.FIELDS (MESSAGE-ID)])").await?;
                stream.try_collect::<Vec<_>>().await
            })
            .await?;
            if fetches.iter().any(|f| f.header().and_then(header_message_id).as_deref() == Some(norm_mid(mid))) {
                return Ok(true);
            }
        }
        Ok(false)
    }
    .await;
    imap::logout(session).await;
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(uid: Option<u32>, mid: Option<&str>) -> ActionTarget {
        ActionTarget { uid, message_id: mid.map(str::to_string), uidvalidity: None, size: None }
    }

    #[test]
    fn sync_idle_renewed_within_rfc_2177_limit() {
        // Servers may log a client off after 30 minutes of IDLE; RFC 2177 says re-issue
        // within 29. (tests/dovecot.rs checks the renewal itself with a shorter interval.)
        assert!(IDLE_RENEW < Duration::from_secs(29 * 60));
        assert_eq!(IDLE_RENEW, Duration::from_secs(20 * 60));
    }

    #[test]
    fn sync_sign_in_failures_stop_the_account() {
        assert!(needs_the_user(&NetError::Auth("x".into())));
        assert!(needs_the_user(&NetError::Security("x".into())));
        assert!(!needs_the_user(&NetError::Offline("x".into())));
        assert!(!needs_the_user(&NetError::Refused("x".into())));
        assert_eq!(
            stopped_message(&NetError::Auth("Couldn't sign in to h: authentication failed".into())),
            "Couldn't sign in to h: authentication failed. Check the password in Account Settings, \
             then choose Update Account to try again."
        );
        assert_eq!(stopped_message(&NetError::Security("Use TLS.".into())), "Use TLS.");
    }

    #[test]
    fn sync_pick_one_of_several_with_the_same_message_id() {
        let c = [(3, Some(500)), (5, Some(700)), (9, Some(700))];
        assert_eq!(pick_one(&c, Some(9), Some(500)), Some(9), "its own uid first");
        assert_eq!(pick_one(&c, Some(4), Some(700)), Some(5), "then the size");
        assert_eq!(pick_one(&c, None, Some(1)), Some(3), "else the lowest");
        assert_eq!(pick_one(&c, None, None), Some(3));
        assert_eq!(pick_one(&[], Some(3), Some(500)), None);
    }

    #[test]
    fn sync_only_just_arrived_mail_counts_as_new() {
        let a = |id: i64, uid: u32, adopted: bool| Arrival {
            id,
            uid,
            from_email: "x@y".into(),
            from_display: "x".into(),
            subject: String::new(),
            date: 0,
            is_read: false,
            adopted,
        };
        let arrivals = vec![a(1, 9, false), a(2, 10, false), a(3, 11, true), a(4, 12, false)];
        let ids = |v: Vec<&Arrival>| v.into_iter().map(|a| a.id).collect::<Vec<_>>();
        assert_eq!(ids(just_arrived(&arrivals, Some(10))), vec![2, 4]);
        // First sync, or the first after a UIDVALIDITY reset: nothing is new.
        assert!(just_arrived(&arrivals, None).is_empty());
    }

    #[test]
    fn sync_new_mail_mark_is_no_higher_than_what_was_seen() {
        let uids = |v: &[u32]| v.iter().copied().collect::<HashSet<u32>>();
        assert_eq!(seen_uidnext(Some(8), &uids(&[3, 5, 7])), Some(8));
        // UIDNEXT already past a message still being appended (listed next time).
        assert_eq!(seen_uidnext(Some(9), &uids(&[3, 5, 7])), Some(8));
        // EXISTS 0 with UIDNEXT 3: anything that turns up later is new.
        assert_eq!(seen_uidnext(Some(3), &uids(&[])), Some(1));
        // No UIDNEXT from the server: as before, nothing to compare with.
        assert_eq!(seen_uidnext(None, &uids(&[3])), None);
    }

    #[test]
    fn sync_fetch_timeout_scales_with_size() {
        assert_eq!(fetch_timeout(0), Duration::from_secs(60));
        assert_eq!(fetch_timeout(16 * 1024 * 1024), Duration::from_secs(60 + 163));
        // A 100 MB message on a slow line still gets over 17 minutes.
        assert!(fetch_timeout(100 * 1024 * 1024) > Duration::from_secs(1000));
        assert_eq!(panic_text(&(Box::new("boom") as Box<dyn std::any::Any + Send>)), "boom");
    }

    #[test]
    fn sync_header_message_id() {
        assert_eq!(header_message_id(b"Message-ID: <a@b.c>\r\n\r\n").as_deref(), Some("a@b.c"));
        assert_eq!(header_message_id(b"message-id:\r\n <folded@x>\r\n\r\n").as_deref(), Some("folded@x"));
        assert_eq!(header_message_id(b"Subject: x\r\n\r\n"), None);
        // A DKIM-Signature folds its signed-header list; a line of it may begin "message-id:".
        let dkim = b"DKIM-Signature: v=1; a=rsa-sha256; d=example.com; s=s1;\r\n\th=from:subject:date:\r\n message-id:to:cc:mime-version:content-type;\r\n\tbh=abc=; b=def=\r\nMessage-ID: <real@example.com>\r\nSubject: x\r\n\r\n";
        assert_eq!(header_message_id(dkim).as_deref(), Some("real@example.com"));
        let dkim_only = b"DKIM-Signature: v=1;\r\n message-id:to:cc;\r\nSubject: x\r\n\r\n";
        assert_eq!(header_message_id(dkim_only), None);
    }

    #[test]
    fn sync_roles_prefer_special_use() {
        let l = |p: &str, a: &[&str]| {
            (p.to_string(), Some(".".to_string()), a.iter().map(|s| s.to_string()).collect::<Vec<_>>())
        };
        let folders = assign_roles(
            vec![
                l("INBOX", &[]),
                l("Sent", &[]),
                l("Gesendet", &["\\sent"]),
                l("Trash", &[]),
                l("Deleted Items", &[]),
                l("Box", &["\\noselect"]),
            ],
            &HashMap::new(),
        );
        let role = |p: &str| folders.iter().find(|f| f.path == p).unwrap().role;
        assert_eq!(role("INBOX"), Some(FolderRole::Inbox));
        assert_eq!(role("Gesendet"), Some(FolderRole::Sent));
        assert_eq!(role("Sent"), None);
        assert_eq!(role("Trash"), Some(FolderRole::Trash));
        assert_eq!(role("Deleted Items"), None);
        assert!(folders.iter().find(|f| f.path == "Box").unwrap().noselect);
    }

    #[test]
    fn sync_duplicate_special_use_keeps_one_folder_per_role() {
        // English and German special folders side by side, as Dovecot gives with
        // "@mailbox_defaults = english" plus localised folders of its own.
        let l = |p: &str, a: &[&str]| {
            (p.to_string(), Some(".".to_string()), a.iter().map(|s| s.to_string()).collect::<Vec<_>>())
        };
        let list = vec![
            l("INBOX", &[]),
            l("INBOX.Sent", &["\\sent"]),
            l("INBOX.Gesendet", &["\\sent"]),
            l("INBOX.Trash", &["\\trash"]),
            l("INBOX.Papierkorb", &["\\trash"]),
            l("INBOX.Stuff", &["\\junk"]),
            l("INBOX.Spam", &["\\junk"]),
            l("INBOX.Old", &["\\archive"]),
            l("INBOX.Older", &["\\archive"]),
            l("INBOX.Archiv", &[]),
        ];
        let totals: HashMap<String, u32> = [("INBOX.Gesendet", 5), ("INBOX.Sent", 2), ("INBOX.Stuff", 90), ("INBOX.Older", 3)]
            .into_iter()
            .map(|(p, n)| (p.to_string(), n))
            .collect();
        let folders = assign_roles(list.clone(), &totals);
        let holders = |role: FolderRole| -> Vec<&str> {
            folders.iter().filter(|f| f.role == Some(role)).map(|f| f.path.as_str()).collect()
        };
        assert_eq!(holders(FolderRole::Sent), ["INBOX.Gesendet"], "both known names: more messages");
        assert_eq!(holders(FolderRole::Trash), ["INBOX.Trash"], "both known, no counts: listed first");
        assert_eq!(holders(FolderRole::Junk), ["INBOX.Spam"], "a known name beats more messages");
        assert_eq!(holders(FolderRole::Archive), ["INBOX.Older"], "neither known: more messages");
        assert_eq!(holders(FolderRole::Inbox), ["INBOX"]);
        // The same list gives the same answer every time.
        let again = assign_roles(list, &totals);
        assert!(folders.iter().zip(&again).all(|(a, b)| a.role == b.role));
    }

    #[test]
    fn sync_aggregate_folders_are_not_downloaded_by_default() {
        let l = |p: &str, a: &[&str]| {
            (p.to_string(), Some("/".to_string()), a.iter().map(|s| s.to_string()).collect::<Vec<_>>())
        };
        // Gmail with SPECIAL-USE, and Google Mail (the German name) without it.
        let remote = assign_roles(
            vec![
                l("INBOX", &[]),
                l("[Gmail]", &["\\noselect"]),
                l("[Gmail]/All Mail", &["\\all"]),
                l("[Gmail]/Starred", &["\\flagged"]),
                l("[Gmail]/Sent Mail", &["\\sent"]),
                l("[Google Mail]/All Mail", &[]),
                l("Receipts", &[]),
            ],
            &HashMap::new(),
        );
        let get = |p: &str| remote.iter().find(|f| f.path == p).unwrap();
        assert_eq!(get("[Gmail]/All Mail").aggregate, Some("all"));
        assert_eq!(get("[Gmail]/Starred").aggregate, Some("flagged"));
        assert_eq!(get("[Google Mail]/All Mail").aggregate, Some("all"));
        assert_eq!(get("[Gmail]/All Mail").role, None, "All Mail is never the Archive");
        assert_eq!(get("[Gmail]/Sent Mail").role, Some(FolderRole::Sent));
        assert_eq!(get("Receipts").aggregate, None);

        let (s, a, inbox, _) = crate::store::tests::setup();
        let mut ids = HashMap::new();
        for f in &remote {
            let id = s.upsert_folder(a, &f.path, &f.name, f.delimiter.as_deref(), f.role).unwrap();
            s.set_folder_aggregate(id, f.aggregate).unwrap();
            ids.insert(f.path.clone(), id);
        }
        let all_mail = ids["[Gmail]/All Mail"];
        let folder = |id: i64| s.get_folder(id).unwrap();
        assert!(folder(all_mail).aggregate && folder(all_mail).not_downloaded);
        assert!(folder(ids["[Gmail]/Starred"]).not_downloaded);
        assert!(!folder(ids["Receipts"]).aggregate && !folder(ids["Receipts"]).not_downloaded);
        assert!(!folder(inbox).not_downloaded);

        // Mail an older version downloaded into All Mail goes, unless an action needs it.
        use crate::store::tests::msg;
        s.upsert_message(&msg(a, all_mail, Some(1), "dup@x", ("Sam Sample", "sam@example.com"), "s", "b", 1)).unwrap();
        s.upsert_message(&msg(a, inbox, Some(1), "dup@x", ("Sam Sample", "sam@example.com"), "s", "b", 1)).unwrap();
        s.set_folder_sync_state(all_mail, &FolderSyncState { uidvalidity: Some(7), uidnext: Some(2), last_sync: Some(1) })
            .unwrap();
        let listed = s.list_folders(Some(a)).unwrap();
        s.enqueue(&Action::SetFlags {
            account_id: a,
            folder_path: "[Gmail]/All Mail".into(),
            targets: vec![t(Some(1), Some("dup@x"))],
            read: Some(true),
            flagged: None,
            answered: None,
        })
        .unwrap();
        assert!(drop_undownloaded(&s, a, &listed).unwrap().is_empty(), "kept while an action refers to it");
        let (id, _, _) = s.pending_actions().unwrap().remove(0);
        s.complete_action(id).unwrap();
        assert_eq!(drop_undownloaded(&s, a, &listed).unwrap(), vec![all_mail]);
        assert_eq!(folder(all_mail).total, 0);
        assert_eq!(folder(inbox).total, 1);
        assert_eq!(s.folder_sync_state(all_mail).unwrap().uidvalidity, None, "starts over if downloaded again");

        // The user turns it on, and off again.
        s.set_folder_download(all_mail, Some(true)).unwrap();
        assert!(folder(all_mail).aggregate && !folder(all_mail).not_downloaded);
        s.set_folder_download(all_mail, None).unwrap();
        assert!(folder(all_mail).not_downloaded);
        // Or stops downloading an ordinary folder.
        s.set_folder_download(ids["Receipts"], Some(false)).unwrap();
        assert!(folder(ids["Receipts"]).not_downloaded && !folder(ids["Receipts"]).aggregate);
    }

    #[test]
    fn sync_settle_roles_leaves_one_folder_per_role() {
        let (s, a, inbox, trash) = crate::store::tests::setup();
        // A local Archive waiting to be created, a Trash the server no longer marks, and a
        // folder that picked up the Trash role before the server's own got it.
        let pending = s.upsert_folder(a, "Archive", "Archive", Some("/"), Some(FolderRole::Archive)).unwrap();
        let bin = s.upsert_folder(a, "Bin", "Bin", Some("/"), Some(FolderRole::Trash)).unwrap();
        let rf = |path: &str, role: Option<FolderRole>| RemoteFolder {
            path: path.into(),
            name: path.into(),
            delimiter: Some("/".into()),
            noselect: false,
            role,
            aggregate: None,
        };
        let remote = vec![rf("INBOX", Some(FolderRole::Inbox)), rf("Trash", None), rf("Bin", Some(FolderRole::Trash))];
        settle_roles(&s, a, &remote).unwrap();
        let role = |id: i64| s.get_folder(id).unwrap().role;
        assert_eq!(role(inbox), Some(FolderRole::Inbox));
        assert_eq!(role(bin), Some(FolderRole::Trash));
        assert_eq!(role(trash), None);
        assert_eq!(role(pending), Some(FolderRole::Archive), "kept: no server folder has the role");
        assert_eq!(s.folder_by_role(a, FolderRole::Trash).unwrap().unwrap().id, bin);
    }

    #[test]
    fn sync_exclusions_cover_pending_targets() {
        let pending = vec![
            (
                1,
                Action::SetFlags {
                    account_id: 1,
                    folder_path: "INBOX".into(),
                    targets: vec![t(Some(3), Some("a@x"))],
                    read: Some(true),
                    flagged: None,
                    answered: None,
                },
                0,
            ),
            (
                2,
                Action::Move {
                    account_id: 1,
                    folder_path: "INBOX".into(),
                    targets: vec![t(None, Some("b@x"))],
                    to_path: "Archive".into(),
                },
                0,
            ),
            (3, Action::Expunge { account_id: 2, folder_path: "INBOX".into(), targets: vec![t(Some(9), None)] }, 0),
        ];
        let ex = exclusions(&pending, 1, "INBOX");
        assert!(ex.referenced);
        assert_eq!(ex.uids, HashSet::from([3]));
        assert_eq!(ex.mids, HashSet::from(["b@x".to_string()]));
        assert!(exclusions(&pending, 1, "Archive").referenced);
        assert!(!exclusions(&pending, 1, "Sent").referenced);
        assert!(referenced(&pending, 1, "Archive"));
        assert!(!referenced(&pending, 2, "Archive"));
    }
}
