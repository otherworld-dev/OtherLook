//! Helpers shared by the integration suites (greenmail.rs, dovecot.rs): an engine fixture on a
//! temporary database, event and condition waits, and a "raw" IMAP client that plays another
//! mail client (or the server side) without going through the engine.

#![allow(dead_code)] // each suite uses a different subset

use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures::TryStreamExt;
use otherlook_engine::*;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;

/// Where the test servers are: `OTHERLOOK_TEST_HOST`, default `localhost` (from inside a
/// container, `host.docker.internal` reaches servers published on the host).
pub fn test_host() -> String {
    std::env::var("OTHERLOOK_TEST_HOST").ok().filter(|h| !h.is_empty()).unwrap_or_else(|| "localhost".into())
}

pub struct Fixture {
    pub engine: Engine,
    pub secrets: Arc<MemorySecrets>,
    pub db: std::path::PathBuf,
    pub _dir: tempfile::TempDir,
}

// ------------------------------------------------------------------ logging

/// Engine log lines, kept so tests can look for them ([`log_mark`], [`log_since`]).
static LOG_LINES: Mutex<Vec<String>> = Mutex::new(Vec::new());

struct TestLog {
    print: bool,
}

impl log::Log for TestLog {
    fn enabled(&self, _: &log::Metadata) -> bool {
        true
    }
    fn log(&self, record: &log::Record) {
        if record.target().starts_with("otherlook") {
            let line = format!("[{}] {}", record.level(), record.args());
            if self.print {
                eprintln!("{line}");
            }
            LOG_LINES.lock().unwrap_or_else(|e| e.into_inner()).push(line);
        }
    }
    fn flush(&self) {}
}

/// Records the engine's log lines; `OTHERLOOK_TEST_LOG=1` also prints them (with --nocapture).
pub fn init_log() {
    static PRINTING: TestLog = TestLog { print: true };
    static QUIET: TestLog = TestLog { print: false };
    let print = std::env::var("OTHERLOOK_TEST_LOG").as_deref() == Ok("1");
    if log::set_logger(if print { &PRINTING } else { &QUIET }).is_ok() {
        log::set_max_level(log::LevelFilter::Debug);
    }
}

/// Position in the recorded log, for [`log_since`].
pub fn log_mark() -> usize {
    LOG_LINES.lock().unwrap_or_else(|e| e.into_inner()).len()
}

/// True if lines containing each of `needles` were logged since `mark`, in that order.
/// (Account ids start at 1 in every fixture's database: tests that look for one this way run
/// one at a time, as the suites are run with --test-threads=1.)
pub fn log_in_order(mark: usize, needles: &[&str]) -> bool {
    let lines = LOG_LINES.lock().unwrap_or_else(|e| e.into_inner());
    let mut next = needles.iter().peekable();
    for line in lines.iter().skip(mark) {
        if next.peek().is_some_and(|n| line.contains(*n)) {
            next.next();
        }
    }
    next.peek().is_none()
}

/// Log lines recorded since `mark` that contain `needle`.
pub fn log_since(mark: usize, needle: &str) -> Vec<String> {
    let lines = LOG_LINES.lock().unwrap_or_else(|e| e.into_inner());
    lines.iter().skip(mark).filter(|l| l.contains(needle)).cloned().collect()
}

// ------------------------------------------------------------------ fixture

pub fn fixture() -> Fixture {
    init_log();
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("otherlook.db");
    let secrets = Arc::new(MemorySecrets::new());
    let engine = Engine::new(&db, secrets.clone()).unwrap();
    Fixture { engine, secrets, db, _dir: dir }
}

impl Fixture {
    pub fn store(&self) -> Arc<Mutex<Store>> {
        self.engine.store()
    }

    pub fn with<T>(&self, f: impl FnOnce(&Store) -> T) -> T {
        let store = self.store();
        let guard = store.lock().unwrap();
        f(&guard)
    }

    pub fn folder(&self, account_id: i64, path: &str) -> Option<Folder> {
        self.with(|s| s.folder_by_path(account_id, path).unwrap())
    }

    pub fn role(&self, account_id: i64, role: FolderRole) -> Option<Folder> {
        self.with(|s| s.folder_by_role(account_id, role).unwrap())
    }

    /// The message of a folder with this subject (the newest, if several).
    pub fn find_subject(&self, folder_id: i64, subject: &str) -> MessageSummary {
        self.messages(folder_id)
            .into_iter()
            .find(|m| m.subject == subject)
            .unwrap_or_else(|| panic!("no {subject:?} in folder {folder_id}"))
    }

    /// Up to 500 messages of a folder, newest first.
    pub fn messages(&self, folder_id: i64) -> Vec<MessageSummary> {
        self.messages_limit(folder_id, 500)
    }

    pub fn messages_limit(&self, folder_id: i64, limit: u32) -> Vec<MessageSummary> {
        self.with(|s| {
            s.list_messages(&ListQuery {
                folder_id: Some(folder_id),
                unified_inbox: false,
                sort: SortOrder::DateDesc,
                unread_only: false,
                flagged_only: false,
                offset: 0,
                limit,
            })
            .unwrap()
        })
    }

    /// Adds the account with these settings, starts the engine and waits (up to `secs`) for
    /// the first sync to finish. Returns the account and whether NewMail was announced.
    pub async fn account_within(&self, input: AccountInput, secs: u64) -> (Account, bool) {
        let mut events = self.engine.subscribe();
        let account = self.engine.add_account(input, "secret".into()).await.unwrap();
        self.engine.start();
        let mut new_mail = false;
        wait_event(&mut events, secs, |e| {
            new_mail |= matches!(e, EngineEvent::NewMail { .. });
            matches!(e, EngineEvent::SyncStatus { account_id, status: SyncState::Idle { .. } } if *account_id == account.id)
        })
        .await;
        (account, new_mail)
    }

    /// Like [`Fixture::account_within`] with 20 seconds, ignoring NewMail.
    pub async fn account_with(&self, input: AccountInput) -> Account {
        self.account_within(input, 20).await.0
    }

    /// Asks for a full sync and waits until one that started after this call has finished.
    /// Going by the engine's log, not by Idle events: an IDLE wake-up's INBOX pass, or a full
    /// pass already under way, ends with Idle too, possibly before the asked-for one has run.
    pub async fn sync(&self, account_id: i64) {
        let mark = log_mark();
        self.engine.sync_now(Some(account_id));
        let starts = format!("sync: account {account_id}: full pass starts");
        let done = format!("sync: account {account_id}: full pass done");
        wait_until(60, "a full sync", || log_in_order(mark, &[&starts, &done])).await;
    }
}

// -------------------------------------------------------------------- waits

pub async fn wait_event(
    rx: &mut tokio::sync::broadcast::Receiver<EngineEvent>,
    secs: u64,
    mut pred: impl FnMut(&EngineEvent) -> bool,
) -> EngineEvent {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(secs);
    loop {
        match tokio::time::timeout_at(deadline, rx.recv()).await {
            Ok(Ok(e)) => {
                if let EngineEvent::SyncStatus { status: SyncState::Error { message } | SyncState::Offline { message }, .. } = &e {
                    eprintln!("sync problem: {message}");
                }
                if pred(&e) {
                    return e;
                }
            }
            Ok(Err(tokio::sync::broadcast::error::RecvError::Lagged(_))) => {}
            Ok(Err(e)) => panic!("event channel: {e}"),
            Err(_) => panic!("timed out waiting for an engine event"),
        }
    }
}

pub async fn wait_until(secs: u64, what: &str, mut f: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < deadline {
        if f() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    panic!("timed out waiting for: {what}");
}

/// Server-side check, async version of `wait_until`.
pub async fn wait_server<F, Fut>(secs: u64, what: &str, mut f: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let deadline = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < deadline {
        if f().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    panic!("timed out waiting for: {what}");
}

// ------------------------------------------------------------ raw IMAP side

pub trait RawIo: AsyncRead + AsyncWrite + Unpin + Send + std::fmt::Debug {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send + std::fmt::Debug> RawIo for T {}

pub type Raw = async_imap::Session<Box<dyn RawIo>>;

/// An IMAP server as another client sees it: plain text or implicit TLS (any certificate).
#[derive(Debug, Clone, Copy)]
pub struct ImapServer {
    pub port: u16,
    pub tls: bool,
    pub password: &'static str,
}

impl ImapServer {
    pub async fn login(&self, email: &str) -> Raw {
        let host = test_host();
        let tcp = TcpStream::connect((host.as_str(), self.port)).await.unwrap();
        let stream: Box<dyn RawIo> = if self.tls {
            let tls = async_native_tls::TlsConnector::new()
                .danger_accept_invalid_certs(true)
                .danger_accept_invalid_hostnames(true)
                .connect(host.as_str(), tcp)
                .await
                .unwrap();
            Box::new(tls)
        } else {
            Box::new(tcp)
        };
        let mut client = async_imap::Client::new(stream);
        client.read_response().await.unwrap().unwrap();
        client.login(email, self.password).await.map_err(|(e, _)| e).unwrap()
    }

    pub async fn folders(&self, email: &str) -> HashSet<String> {
        let mut s = self.login(email).await;
        let names: Vec<_> = s.list(Some(""), Some("*")).await.unwrap().try_collect().await.unwrap();
        let out = names.iter().map(|n| n.name().to_string()).collect();
        let _ = s.logout().await;
        out
    }

    /// Every folder with its LIST attributes, as text ("\\Sent", "\\HasNoChildren", ...).
    pub async fn folder_attributes(&self, email: &str) -> Vec<(String, Vec<String>)> {
        let mut s = self.login(email).await;
        let names: Vec<_> = s.list(Some(""), Some("*")).await.unwrap().try_collect().await.unwrap();
        let out = names
            .iter()
            .map(|n| (n.name().to_string(), n.attributes().iter().map(|a| format!("{a:?}")).collect()))
            .collect();
        let _ = s.logout().await;
        out
    }

    pub async fn create(&self, email: &str, path: &str) {
        let mut s = self.login(email).await;
        s.create(path).await.unwrap();
        let _ = s.logout().await;
    }

    pub async fn delete(&self, email: &str, path: &str) {
        let mut s = self.login(email).await;
        s.delete(path).await.unwrap();
        let _ = s.logout().await;
    }

    /// Puts a message straight into a folder on the server. Returns its Message-ID.
    pub async fn append(&self, email: &str, path: &str, subject: &str, body: &str) -> String {
        let (mid, bytes) = mail("alice@example.com", email, subject, body);
        let mut s = self.login(email).await;
        s.append(path, None, None, &bytes).await.unwrap();
        let _ = s.logout().await;
        mid
    }

    /// Subjects in a server folder, with their \Seen flag.
    pub async fn subjects(&self, email: &str, path: &str) -> Vec<(String, bool)> {
        let mut s = self.login(email).await;
        let Ok(mb) = s.select(path).await else {
            let _ = s.logout().await;
            return vec![];
        };
        if mb.exists == 0 {
            let _ = s.logout().await;
            return vec![];
        }
        let fetches: Vec<_> = s
            .uid_fetch("1:*", "(UID FLAGS BODY.PEEK[HEADER.FIELDS (SUBJECT)])")
            .await
            .unwrap()
            .try_collect()
            .await
            .unwrap();
        let out = fetches
            .iter()
            .filter(|f| f.uid.is_some())
            .map(|f| {
                let h = String::from_utf8_lossy(f.header().unwrap_or_default()).to_string();
                let subject = h
                    .lines()
                    .find_map(|l| l.strip_prefix("Subject:").map(|v| v.trim().to_string()))
                    .unwrap_or_default();
                let seen = f.flags().any(|fl| fl == async_imap::types::Flag::Seen);
                (subject, seen)
            })
            .collect();
        let _ = s.logout().await;
        out
    }
}

/// A small text message. Returns its Message-ID (without brackets) and the raw bytes.
pub fn mail(from: &str, to: &str, subject: &str, body: &str) -> (String, Vec<u8>) {
    let mid = format!("{}@test.otherlook", uuid::Uuid::new_v4().simple());
    let raw = format!(
        "From: Alice Example <{from}>\r\nTo: <{to}>\r\nSubject: {subject}\r\nMessage-ID: <{mid}>\r\n\
         Date: Mon, 02 Nov 2026 10:00:00 +0000\r\nMIME-Version: 1.0\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n{body}\r\n"
    );
    (mid, raw.into_bytes())
}
