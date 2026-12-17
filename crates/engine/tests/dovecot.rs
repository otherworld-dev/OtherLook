//! Integration tests against a real Dovecot 2.4 server (the official `dovecot/dovecot` image).
//!
//! Three containers on one network, started from the repository root. The config files are in
//! `crates/engine/tests/dovecot/`; on Windows Git Bash prefix each `docker run` with
//! `MSYS_NO_PATHCONV=1` and use `$(pwd -W)` instead of `$PWD`.
//!
//! ```text
//! docker network create otherlook-test
//!
//! # "/" separator, Sent/Drafts/Trash/Junk/Archive with SPECIAL-USE, created on first login.
//! # IMAP 31143 (STARTTLS only: plain-text LOGIN is disabled), IMAPS 31993, submission 31587
//! # (STARTTLS) and 31465 (TLS), plain LMTP 31025. Self-signed certificate, any user name,
//! # password "secret".
//! docker run -d --name otherlook-dovecot --network otherlook-test \
//!   -p 31143:31143 -p 31993:31993 -p 31587:31587 -p 31465:31465 -p 31025:31025 \
//!   -e USER_PASSWORD=secret \
//!   -v "$PWD/crates/engine/tests/dovecot/otherlook.conf:/etc/dovecot/conf.d/otherlook.conf:ro" \
//!   dovecot/dovecot:latest
//!
//! # Submission relays here; this hands the mail back to Dovecot over LMTP (stdlib Python).
//! docker run -d --name otherlook-smtp --network otherlook-test \
//!   -v "$PWD/crates/engine/tests/dovecot/smtp-relay.py:/relay.py:ro" \
//!   python:3.13-slim-bookworm python -u /relay.py
//!
//! # "." separator with everything under "INBOX.", German special folder names.
//! # IMAP 32143 (STARTTLS), IMAPS 32993.
//! docker run -d --name otherlook-dovecot-dot --network otherlook-test \
//!   -p 32143:31143 -p 32993:31993 -e USER_PASSWORD=secret \
//!   -v "$PWD/crates/engine/tests/dovecot/otherlook-dot.conf:/etc/dovecot/conf.d/mail.conf:ro" \
//!   dovecot/dovecot:latest
//!
//! OTHERLOOK_TEST_DOVECOT=1 cargo test -p otherlook-engine --test dovecot -- --include-ignored --test-threads=1 --nocapture
//! ```
//!
//! Every test uses fresh user names, so the containers can stay up between runs. `--nocapture`
//! shows the timings the tests print (5,000-message sync, IDLE latency, 10 MB message).

mod common;

use std::collections::HashSet;
use std::time::{Duration, Instant};

use common::*;
use futures::TryStreamExt;
use otherlook_engine::*;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;

const IMAP_STARTTLS: u16 = 31143;
const IMAPS: u16 = 31993;
const SUBMISSION: u16 = 31587;
const SUBMISSIONS: u16 = 31465;
const LMTP: u16 = 31025;
const DOT_IMAP_STARTTLS: u16 = 32143;
const DOT_IMAPS: u16 = 32993;

/// The main server as another client sees it.
const DC: ImapServer = ImapServer { port: IMAPS, tls: true, password: "secret" };
/// The "INBOX." / "." server.
const DOT: ImapServer = ImapServer { port: DOT_IMAPS, tls: true, password: "secret" };

fn enabled() -> bool {
    if std::env::var("OTHERLOOK_TEST_DOVECOT").as_deref() == Ok("1") {
        true
    } else {
        eprintln!("skipped: set OTHERLOOK_TEST_DOVECOT=1 with the Dovecot containers running");
        false
    }
}

fn user(tag: &str) -> String {
    format!("{tag}-{}@localhost", uuid::Uuid::new_v4().simple())
}

/// IMAPS on 31993 and submission with STARTTLS on 31587, self-signed certificate accepted:
/// the settings the owner will use for his own server.
fn input(email: &str) -> AccountInput {
    AccountInput {
        name: "Dovecot".into(),
        email: email.into(),
        display_name: "Test User".into(),
        username: email.into(),
        imap_host: "localhost".into(),
        imap_port: IMAPS,
        imap_security: Security::Tls,
        smtp_host: "localhost".into(),
        smtp_port: SUBMISSION,
        smtp_security: Security::StartTls,
        smtp_auth: SmtpAuth::SameAsIncoming,
        smtp_username: String::new(),
        accept_invalid_certs: true,
        color: None,
    }
}

/// The "INBOX." server (sending still goes through the main server's submission).
fn dot_input(email: &str) -> AccountInput {
    AccountInput { imap_port: DOT_IMAPS, ..input(email) }
}

impl Fixture {
    /// Adds the account and waits for its first sync, which must not announce new mail.
    async fn account(&self, input: AccountInput) -> Account {
        let (account, new_mail) = self.account_within(input, 30).await;
        assert!(!new_mail, "the first sync of an account never announces new mail");
        account
    }

    fn subjects(&self, folder_id: i64) -> Vec<String> {
        let mut v: Vec<String> = self.messages(folder_id).into_iter().map(|m| m.subject).collect();
        v.sort();
        v
    }

    fn find(&self, folder_id: i64, subject: &str) -> MessageSummary {
        self.messages(folder_id)
            .into_iter()
            .find(|m| m.subject == subject)
            .unwrap_or_else(|| panic!("no {subject:?} in folder {folder_id}"))
    }

    fn local_paths(&self, account_id: i64) -> HashSet<String> {
        self.with(|s| s.list_folders(Some(account_id)).unwrap()).into_iter().map(|f| f.path).collect()
    }
}

/// The special folders the main server creates for every user.
const SPECIAL: [&str; 6] = ["INBOX", "Sent", "Drafts", "Trash", "Junk", "Archive"];

fn with_special(extra: &[&str]) -> HashSet<String> {
    SPECIAL.iter().chain(extra).map(|p| p.to_string()).collect()
}

// ------------------------------------------------------------ server side

/// Every message of a server folder: (uid, subject, flags as text).
async fn raw_flags(server: ImapServer, email: &str, path: &str) -> Vec<(u32, String, Vec<String>)> {
    let mut s = server.login(email).await;
    let mb = s.select(path).await.unwrap();
    let mut out = Vec::new();
    if mb.exists > 0 {
        let fetches: Vec<_> = s
            .uid_fetch("1:*", "(UID FLAGS BODY.PEEK[HEADER.FIELDS (SUBJECT)])")
            .await
            .unwrap()
            .try_collect()
            .await
            .unwrap();
        for f in fetches.iter().filter(|f| f.uid.is_some()) {
            let h = String::from_utf8_lossy(f.header().unwrap_or_default()).to_string();
            let subject = h.lines().find_map(|l| l.strip_prefix("Subject:")).unwrap_or("").trim().to_string();
            out.push((f.uid.unwrap(), subject, f.flags().map(|fl| format!("{fl:?}")).collect()));
        }
    }
    let _ = s.logout().await;
    out
}

/// Runs a STORE (and optionally EXPUNGE) as another client would.
async fn raw_store(server: ImapServer, email: &str, path: &str, set: &str, query: &str, expunge: bool) {
    let mut s = server.login(email).await;
    s.select(path).await.unwrap();
    let _: Vec<_> = s.uid_store(set, query).await.unwrap().try_collect().await.unwrap();
    if expunge {
        let _: Vec<_> = s.expunge().await.unwrap().try_collect().await.unwrap();
    }
    let _ = s.logout().await;
}

/// UIDs of the messages in a server folder whose subject is one of `subjects`.
async fn raw_uids(server: ImapServer, email: &str, path: &str, subjects: &[&str]) -> Vec<u32> {
    raw_flags(server, email, path)
        .await
        .into_iter()
        .filter(|(_, s, _)| subjects.contains(&s.as_str()))
        .map(|(u, _, _)| u)
        .collect()
}

/// Delivers a message over LMTP, as the MTA in front of Dovecot would.
async fn lmtp_deliver(to: &str, subject: &str, body: &str) {
    let (_, bytes) = mail("bob@example.com", to, subject, body);
    let tcp = TcpStream::connect(("localhost", LMTP)).await.unwrap();
    let (r, mut w) = tcp.into_split();
    let mut r = BufReader::new(r);
    async fn expect(r: &mut BufReader<tokio::net::tcp::OwnedReadHalf>, code: &str) {
        loop {
            let mut line = String::new();
            r.read_line(&mut line).await.unwrap();
            assert!(line.starts_with(code), "LMTP: expected {code}, got {line:?}");
            if line.as_bytes().get(3) != Some(&b'-') {
                return;
            }
        }
    }
    expect(&mut r, "220").await;
    for (cmd, code) in [
        ("LHLO otherlook-test\r\n".to_string(), "250"),
        ("MAIL FROM:<bob@example.com>\r\n".to_string(), "250"),
        (format!("RCPT TO:<{to}>\r\n"), "250"),
        ("DATA\r\n".to_string(), "354"),
    ] {
        w.write_all(cmd.as_bytes()).await.unwrap();
        expect(&mut r, code).await;
    }
    w.write_all(&bytes).await.unwrap();
    w.write_all(b".\r\n").await.unwrap();
    expect(&mut r, "250").await;
    w.write_all(b"QUIT\r\n").await.unwrap();
}

/// Appends `n` small messages ("Bulk 1" .. "Bulk n") with MULTIAPPEND (RFC 3502) and
/// LITERAL+, 500 per command: one APPEND at a time costs Dovecot about 50 ms each here.
async fn bulk_append(email: &str, path: &str, n: usize) {
    let tcp = TcpStream::connect(("localhost", IMAPS)).await.unwrap();
    tcp.set_nodelay(true).unwrap();
    let tls = async_native_tls::TlsConnector::new()
        .danger_accept_invalid_certs(true)
        .danger_accept_invalid_hostnames(true)
        .connect("localhost", tcp)
        .await
        .unwrap();
    let (r, mut w) = tokio::io::split(tls);
    let mut r = BufReader::new(r);
    async fn tagged<R: tokio::io::AsyncBufRead + Unpin>(r: &mut R, tag: &str) {
        loop {
            let mut line = String::new();
            assert!(r.read_line(&mut line).await.unwrap() > 0, "connection closed");
            if let Some(rest) = line.strip_prefix(&format!("{tag} ")) {
                assert!(rest.starts_with("OK"), "{tag}: {line}");
                return;
            }
        }
    }
    let mut greeting = String::new();
    r.read_line(&mut greeting).await.unwrap();
    w.write_all(format!("l LOGIN \"{email}\" \"{}\"
", DC.password).as_bytes()).await.unwrap();
    tagged(&mut r, "l").await;
    let mut i = 0;
    for batch in 0.. {
        if i >= n {
            break;
        }
        let mut cmd = format!("a{batch} APPEND \"{path}\"").into_bytes();
        for _ in 0..500.min(n - i) {
            i += 1;
            let (_, bytes) = mail("alice@example.com", email, &format!("Bulk {i}"), &format!("Message number {i}.
"));
            cmd.extend_from_slice(format!(" {{{}+}}
", bytes.len()).as_bytes());
            cmd.extend_from_slice(&bytes);
        }
        cmd.extend_from_slice(b"
");
        w.write_all(&cmd).await.unwrap();
        tagged(&mut r, &format!("a{batch}")).await;
    }
    w.write_all(b"z LOGOUT
").await.unwrap();
}

async fn uid_validity(server: ImapServer, email: &str, path: &str) -> Option<u32> {
    let mut s = server.login(email).await;
    let mb = s.select(path).await.unwrap();
    let _ = s.logout().await;
    mb.uid_validity
}

fn new_mail_subject(e: &EngineEvent) -> Option<&str> {
    match e {
        EngineEvent::NewMail { latest_subject, .. } => Some(latest_subject),
        _ => None,
    }
}

// --------------------------------------------------------------- accounts

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn account_over_tls_and_starttls() {
    if !enabled() {
        return;
    }
    let fx = fixture();

    // IMAPS 993-style, self-signed certificate accepted; submission with STARTTLS.
    let me = user("tls");
    DC.append(&me, "INBOX", "Waiting over TLS", "x").await;
    let a = fx.account(input(&me)).await;
    assert_eq!((a.imap_security, a.smtp_security), (Security::Tls, Security::StartTls));
    let inbox = fx.role(a.id, FolderRole::Inbox).unwrap();
    assert_eq!(fx.subjects(inbox.id), vec!["Waiting over TLS"]);

    // The same certificate without "accept invalid certificates" is refused, saving nothing.
    let accounts_before = fx.with(|s| s.list_accounts().unwrap()).len();
    let err = fx
        .engine
        .add_account(AccountInput { accept_invalid_certs: false, ..input(&user("tls")) }, "secret".into())
        .await
        .unwrap_err()
        .to_string();
    eprintln!("untrusted: {err}");
    assert!(err.contains("certificate isn't trusted"), "{err}");
    assert_eq!(fx.with(|s| s.list_accounts().unwrap()).len(), accounts_before);

    // A wrong password.
    let err = fx.engine.test_account(&input(&user("tls")), "wrong").await.unwrap_err().to_string();
    eprintln!("wrong password: {err}");
    assert!(err.contains("authentication failed"), "{err}");

    // STARTTLS on the plain IMAP port (143-style), and submission over implicit TLS (465-style).
    let st = user("starttls");
    DC.append(&st, "INBOX", "Waiting over STARTTLS", "x").await;
    let starttls = AccountInput {
        imap_port: IMAP_STARTTLS,
        imap_security: Security::StartTls,
        smtp_port: SUBMISSIONS,
        smtp_security: Security::Tls,
        ..input(&st)
    };
    let b = fx.account(starttls).await;
    let inbox_b = fx.role(b.id, FolderRole::Inbox).unwrap();
    assert_eq!(fx.subjects(inbox_b.id), vec!["Waiting over STARTTLS"]);
    // ... and a change replays over it.
    let id = fx.messages(inbox_b.id)[0].id;
    fx.with(|s| ops::mark_read(s, &[id], true).unwrap());
    fx.engine.sync_now(Some(b.id));
    wait_server(10, "\\Seen over STARTTLS", || async {
        DC.subjects(&st, "INBOX").await == vec![("Waiting over STARTTLS".to_string(), true)]
    })
    .await;

    // No encryption at all: Dovecot only takes passwords over TLS, which the error must say
    // rather than blame the password.
    let plain = AccountInput { imap_port: IMAP_STARTTLS, imap_security: Security::None, ..input(&user("plain")) };
    let err = fx.engine.test_account(&plain, "secret").await.unwrap_err().to_string();
    eprintln!("IMAP without TLS: {err}");
    assert!(!err.contains("authentication failed"), "{err}");
    assert!(err.contains("STARTTLS") && err.contains("SSL/TLS"), "{err}");
    let plain_smtp = AccountInput { smtp_security: Security::None, ..input(&user("plain")) };
    let err = fx.engine.test_account(&plain_smtp, "secret").await.unwrap_err().to_string();
    eprintln!("submission without TLS: {err}");
    assert!(!err.contains("authentication failed"), "{err}");
    assert!(err.contains("STARTTLS") && err.contains("SSL/TLS"), "{err}");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn wrong_password_stops_sync_until_asked_again() {
    if !enabled() {
        return;
    }
    // Retrying a refused password every few minutes, forever, gets the address banned by
    // fail2ban. One attempt, then nothing until the user asks.
    let fx = fixture();
    let me = user("wrongpw");
    let account = fx.with(|s| s.insert_account(&input(&me)).unwrap());
    fx.secrets.set(account.id, "not the password").unwrap();
    let attempts = |mark: usize| log_since(mark, "LOGIN refused by localhost").len();
    let refused = |e: &EngineEvent| {
        matches!(e, EngineEvent::SyncStatus { account_id, status: SyncState::Error { .. } } if *account_id == account.id)
    };
    let mark = log_mark();
    let mut events = fx.engine.subscribe();
    fx.engine.start();
    let ev = wait_event(&mut events, 15, refused).await;
    let EngineEvent::SyncStatus { status: SyncState::Error { message }, .. } = ev else { unreachable!() };
    eprintln!("stopped with: {message}");
    assert!(message.starts_with("Couldn't sign in to localhost"), "{message}");
    assert!(message.contains("Check the password in Account Settings"), "{message}");
    // Past the first two reconnect delays (5 s, then 10 s): still the one attempt.
    tokio::time::sleep(Duration::from_secs(16)).await;
    assert_eq!(attempts(mark), 1);

    // Each explicit sync_now is one more attempt, and only one.
    for n in 2..=3 {
        let mut events = fx.engine.subscribe();
        fx.engine.sync_now(Some(account.id));
        wait_event(&mut events, 15, refused).await;
        tokio::time::sleep(Duration::from_secs(6)).await;
        assert_eq!(attempts(mark), n);
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn send_through_submission_arrives_and_is_saved_to_sent() {
    if !enabled() {
        return;
    }
    let fx = fixture();
    let me = user("send");
    let a = fx.account(input(&me)).await;
    let sent = fx.role(a.id, FolderRole::Sent).expect("Sent from SPECIAL-USE");
    assert_eq!(sent.path, "Sent");
    fx.engine
        .send(Draft {
            account_id: a.id,
            to: vec![Address { name: Some("Me".into()), email: me.clone() }],
            subject: "Through submission".into(),
            body_html: "<p>The <b>body</b></p>".into(),
            body_text: "The body".into(),
            ..Default::default()
        })
        .await
        .unwrap();
    let inbox = fx.role(a.id, FolderRole::Inbox).unwrap();
    // Submission -> relay -> LMTP -> INBOX, then IDLE brings it down.
    wait_until(20, "sent mail in INBOX", || fx.subjects(inbox.id) == vec!["Through submission"]).await;
    assert_eq!(DC.subjects(&me, "Sent").await, vec![("Through submission".to_string(), true)]);
    wait_until(15, "Sent copy synced", || fx.messages(sent.id).len() == 1).await;
    assert!(fx.messages(sent.id)[0].is_read);
    // No second "Sent" was made.
    assert_eq!(DC.folders(&me).await, with_special(&[]));
}

/// An outgoing server with its own login: the account signs in to submission as another
/// user with that user's password, never the incoming one. Every user's password here is
/// "secret", so a wrong outgoing password failing proves it's the one used.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn separate_outgoing_login_is_used_for_sending() {
    if !enabled() {
        return;
    }
    let fx = fixture();
    let me = user("smtpsep");
    let relay = user("relay");
    let separate = AccountInput { smtp_auth: SmtpAuth::Separate, smtp_username: relay.clone(), ..input(&me) };

    let err = fx
        .engine
        .add_account_with(separate.clone(), "secret".into(), Some("wrong".into()))
        .await
        .unwrap_err()
        .to_string();
    eprintln!("wrong outgoing password: {err}");
    assert!(err.contains("authentication failed"), "{err}");
    assert!(fx.with(|s| s.list_accounts().unwrap()).is_empty());
    assert!(fx.secrets.smtp_account_ids().is_empty());
    let err = fx.engine.add_account_with(separate.clone(), "secret".into(), None).await.unwrap_err().to_string();
    assert!(err.contains("outgoing server password"), "{err}");

    let a = fx.engine.add_account_with(separate, "secret".into(), Some("secret".into())).await.unwrap();
    assert_eq!((a.smtp_auth, a.smtp_username.as_str()), (SmtpAuth::Separate, relay.as_str()));
    assert_eq!(fx.secrets.get_smtp(a.id).unwrap(), "secret");
    fx.engine.start();
    fx.engine
        .send(Draft {
            account_id: a.id,
            to: vec![Address { name: None, email: me.clone() }],
            subject: "Through a separate login".into(),
            body_text: "Sample text".into(),
            ..Default::default()
        })
        .await
        .unwrap();
    wait_server(20, "sent mail delivered", || async {
        DC.subjects(&me, "INBOX").await.iter().any(|(s, _)| s == "Through a separate login")
    })
    .await;

    // A wrong outgoing password is refused when changing it, and nothing changes.
    let out = OutgoingInput {
        smtp_host: "localhost".into(),
        smtp_port: SUBMISSION,
        smtp_security: Security::StartTls,
        smtp_auth: SmtpAuth::Separate,
        smtp_username: relay.clone(),
    };
    let err = fx.engine.update_outgoing(a.id, out.clone(), Some("wrong".into())).await.unwrap_err().to_string();
    assert!(err.contains("authentication failed"), "{err}");
    assert_eq!(fx.secrets.get_smtp(a.id).unwrap(), "secret");
    // No sign-in: Dovecot lets the connection test through, but takes no mail without one,
    // which shows nothing signed in.
    let none = OutgoingInput { smtp_auth: SmtpAuth::None, smtp_username: String::new(), ..out };
    let changed = fx.engine.update_outgoing(a.id, none, None).await.unwrap();
    assert_eq!((changed.smtp_auth, changed.smtp_username.as_str()), (SmtpAuth::None, ""));
    assert!(fx.secrets.smtp_account_ids().is_empty(), "the outgoing password went with the separate login");
    {
        let err = fx
            .engine
            .send(Draft {
                account_id: a.id,
                to: vec![Address { name: None, email: me.clone() }],
                subject: "Without signing in".into(),
                body_text: "Sample text".into(),
                ..Default::default()
            })
            .await
            .unwrap_err()
            .to_string();
        eprintln!("send without signing in: {err}");
        assert!(err.contains("Couldn't sign in to localhost"), "{err}");
    }
}
/// Sending through a new server with the incoming login: the account's password is
/// confirmed by signing in to its own incoming server (Dovecot here, which counts and can
/// throttle the attempts), never by comparing with the saved one. 127.0.0.1 is the same
/// submission service under a name the account hasn't used, so it counts as a new server.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn new_outgoing_server_is_confirmed_with_the_incoming_server() {
    if !enabled() {
        return;
    }
    let fx = fixture();
    let me = user("confirm");
    let a = fx.engine.add_account_with(input(&me), "secret".into(), None).await.unwrap();
    let out = OutgoingInput {
        smtp_host: "127.0.0.1".into(),
        smtp_port: SUBMISSION,
        smtp_security: Security::StartTls,
        smtp_auth: SmtpAuth::SameAsIncoming,
        smtp_username: String::new(),
    };
    let err = fx.engine.update_outgoing(a.id, out.clone(), None).await.unwrap_err().to_string();
    assert_eq!(err, "Enter this account's password to use it with the new outgoing server.");
    let err = fx.engine.update_outgoing(a.id, out.clone(), Some("wrong".into())).await.unwrap_err().to_string();
    eprintln!("wrong confirmation: {err}");
    assert!(err.starts_with("The incoming server didn't accept that password."), "{err}");
    let same = fx.with(|s| s.get_account(a.id).unwrap());
    assert_eq!((same.smtp_host.as_str(), same.smtp_port), ("localhost", SUBMISSION));
    assert_eq!(fx.secrets.get(a.id).unwrap(), "secret");

    let changed = fx.engine.update_outgoing(a.id, out, Some("secret".into())).await.unwrap();
    assert_eq!((changed.smtp_host.as_str(), changed.smtp_auth), ("127.0.0.1", SmtpAuth::SameAsIncoming));
    assert!(fx.secrets.smtp_account_ids().is_empty());
}
// ------------------------------------------------------------------ roles

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn roles_come_from_special_use() {
    if !enabled() {
        return;
    }
    // Main server: English names, "/" separator. A folder another client made called "Spam"
    // must not take the Junk role from the server's \Junk folder.
    let fx = fixture();
    let me = user("roles");
    DC.create(&me, "Spam").await;
    DC.create(&me, "Bin").await;
    let a = fx.account(input(&me)).await;
    for (role, path) in [
        (FolderRole::Inbox, "INBOX"),
        (FolderRole::Sent, "Sent"),
        (FolderRole::Drafts, "Drafts"),
        (FolderRole::Trash, "Trash"),
        (FolderRole::Junk, "Junk"),
        (FolderRole::Archive, "Archive"),
    ] {
        let f = fx.role(a.id, role).unwrap_or_else(|| panic!("no {role:?}"));
        assert_eq!(f.path, path);
        assert_eq!(f.delimiter.as_deref(), Some("/"));
    }
    assert_eq!(fx.folder(a.id, "Spam").unwrap().role, None);
    assert_eq!(fx.folder(a.id, "Bin").unwrap().role, None);

    // INBOX. server: German names, one of them non-ASCII. Names alone would find none of
    // these except "Spam".
    let me = user("rollen");
    let b = fx.account(dot_input(&me)).await;
    let attrs = DOT.folder_attributes(&me).await;
    eprintln!("LIST on the INBOX. server: {attrs:?}");
    for (role, path, name) in [
        (FolderRole::Inbox, "INBOX", "Inbox"),
        (FolderRole::Sent, "INBOX.Gesendet", "Gesendet"),
        (FolderRole::Drafts, "INBOX.Entw&APw-rfe", "Entwürfe"),
        (FolderRole::Trash, "INBOX.Papierkorb", "Papierkorb"),
        (FolderRole::Junk, "INBOX.Spam", "Spam"),
        (FolderRole::Archive, "INBOX.Archiv", "Archiv"),
    ] {
        let f = fx.role(b.id, role).unwrap_or_else(|| panic!("no {role:?}"));
        assert_eq!((f.path.as_str(), f.name.as_str()), (path, name));
        assert_eq!(f.delimiter.as_deref(), Some("."));
    }
}

// ---------------------------------------------------------------- folders

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn folders_with_slash_delimiter() {
    if !enabled() {
        return;
    }
    let fx = fixture();
    let me = user("slash");
    // Made by another client: a nested folder whose parent was never created on its own.
    DC.create(&me, "Other/Deep").await;
    DC.append(&me, "Other/Deep", "Deep down", "x").await;
    let a = fx.account(input(&me)).await;
    let inbox = fx.role(a.id, FolderRole::Inbox).unwrap();
    assert_eq!(inbox.delimiter.as_deref(), Some("/"));
    let attrs = DC.folder_attributes(&me).await;
    eprintln!("LIST: {attrs:?}");
    let deep = fx.folder(a.id, "Other/Deep").expect("nested folder listed");
    assert_eq!(deep.name, "Deep");
    assert_eq!(fx.subjects(deep.id), vec!["Deep down"]);
    assert!(fx.folder(a.id, "Other").is_some(), "its parent is listed too");

    // Create: top level, nested twice, non-ASCII at both levels, and a "." in a name (fine
    // with "/" as the delimiter).
    let projects = fx.engine.create_folder(a.id, None, "Projects").await.unwrap();
    let y2026 = fx.engine.create_folder(a.id, Some(projects.id), "2026").await.unwrap();
    let q1 = fx.engine.create_folder(a.id, Some(y2026.id), "Q1").await.unwrap();
    let cafe = fx.engine.create_folder(a.id, None, "Café").await.unwrap();
    let jp = fx.engine.create_folder(a.id, Some(projects.id), "日本語").await.unwrap();
    let dotted = fx.engine.create_folder(a.id, None, "Release v1.2").await.unwrap();
    for (f, path, name) in [
        (&projects, "Projects", "Projects"),
        (&y2026, "Projects/2026", "2026"),
        (&q1, "Projects/2026/Q1", "Q1"),
        (&cafe, "Caf&AOk-", "Café"),
        (&jp, "Projects/&ZeVnLIqe-", "日本語"),
        (&dotted, "Release v1.2", "Release v1.2"),
    ] {
        assert_eq!((f.path.as_str(), f.name.as_str()), (path, name));
    }
    let expected = with_special(&[
        "Other",
        "Other/Deep",
        "Projects",
        "Projects/2026",
        "Projects/2026/Q1",
        "Caf&AOk-",
        "Projects/&ZeVnLIqe-",
        "Release v1.2",
    ]);
    let mut on_server = DC.folders(&me).await;
    assert_eq!(on_server, expected);
    assert_eq!(fx.local_paths(a.id), expected);
    assert!(matches!(fx.engine.create_folder(a.id, None, "a/b").await, Err(Error::Invalid(_))));

    // Mail in the deepest one, so the rename carries something along.
    DC.append(&me, "Projects/2026/Q1", "Kick-off", "x").await;
    fx.sync(a.id).await;
    assert_eq!(fx.subjects(q1.id), vec!["Kick-off"]);

    // Rename the top: the whole subtree follows, local ids and messages stay.
    fx.engine.rename_folder(projects.id, "Clients").await.unwrap();
    fx.engine.rename_folder(cafe.id, "Crème brûlée").await.unwrap();
    let expected = with_special(&[
        "Other",
        "Other/Deep",
        "Clients",
        "Clients/2026",
        "Clients/2026/Q1",
        "Cr&AOg-me br&APs-l&AOk-e",
        "Clients/&ZeVnLIqe-",
        "Release v1.2",
    ]);
    assert_eq!(DC.folders(&me).await, expected);
    assert_eq!(fx.local_paths(a.id), expected);
    assert_eq!(fx.with(|s| s.get_folder(q1.id).unwrap()).path, "Clients/2026/Q1");
    fx.sync(a.id).await;
    assert_eq!(fx.local_paths(a.id), expected);
    assert_eq!(fx.subjects(q1.id), vec!["Kick-off"]);
    assert_eq!(fx.with(|s| s.get_folder(cafe.id).unwrap()).name, "Crème brûlée");

    // Delete: refused with subfolders, then bottom up.
    let err = fx.engine.delete_folder(projects.id).await.unwrap_err();
    assert!(matches!(&err, Error::Invalid(m) if m.contains("subfolders")), "{err}");
    for f in [&q1, &y2026, &jp, &projects, &cafe, &dotted] {
        fx.engine.delete_folder(f.id).await.unwrap();
    }
    on_server = DC.folders(&me).await;
    assert_eq!(on_server, with_special(&["Other", "Other/Deep"]));
    fx.sync(a.id).await;
    assert_eq!(fx.local_paths(a.id), with_special(&["Other", "Other/Deep"]));
    // Special folders stay put.
    let trash = fx.role(a.id, FolderRole::Trash).unwrap();
    assert!(matches!(fx.engine.delete_folder(trash.id).await, Err(Error::Invalid(_))));
    assert!(matches!(fx.engine.rename_folder(trash.id, "Rubbish").await, Err(Error::Invalid(_))));
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn folders_under_inbox_namespace_with_dot_delimiter() {
    if !enabled() {
        return;
    }
    let fx = fixture();
    let me = user("dot");
    let a = fx.account(dot_input(&me)).await;
    let projekte = fx.engine.create_folder(a.id, None, "Projekte").await.unwrap();
    assert_eq!(projekte.path, "INBOX.Projekte", "top-level folders go under INBOX.");
    let y2026 = fx.engine.create_folder(a.id, Some(projekte.id), "2026").await.unwrap();
    assert_eq!(y2026.path, "INBOX.Projekte.2026");
    let cafe = fx.engine.create_folder(a.id, None, "Café").await.unwrap();
    assert_eq!((cafe.path.as_str(), cafe.name.as_str()), ("INBOX.Caf&AOk-", "Café"));
    assert!(matches!(fx.engine.create_folder(a.id, None, "v1.2").await, Err(Error::Invalid(_))));
    DOT.append(&me, "INBOX.Projekte.2026", "Auftakt", "x").await;
    fx.sync(a.id).await;
    assert_eq!(fx.subjects(y2026.id), vec!["Auftakt"]);

    fx.engine.rename_folder(projekte.id, "Kunden").await.unwrap();
    let specials = ["INBOX", "INBOX.Gesendet", "INBOX.Entw&APw-rfe", "INBOX.Papierkorb", "INBOX.Spam", "INBOX.Archiv"];
    let expected: HashSet<String> =
        specials.iter().chain(&["INBOX.Kunden", "INBOX.Kunden.2026", "INBOX.Caf&AOk-"]).map(|s| s.to_string()).collect();
    assert_eq!(DOT.folders(&me).await, expected);
    assert_eq!(fx.local_paths(a.id), expected);
    fx.sync(a.id).await;
    assert_eq!(fx.subjects(y2026.id), vec!["Auftakt"]);

    for f in [&y2026, &projekte, &cafe] {
        fx.engine.delete_folder(f.id).await.unwrap();
    }
    let expected: HashSet<String> = specials.iter().map(|s| s.to_string()).collect();
    assert_eq!(DOT.folders(&me).await, expected);
    fx.sync(a.id).await;
    assert_eq!(fx.local_paths(a.id), expected);
}

// --------------------------------------------------------------- big sync

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn initial_sync_of_5000_messages() {
    if !enabled() {
        return;
    }
    const N: usize = 5000;
    let fx = fixture();
    let me = user("bulk");
    let started = Instant::now();
    bulk_append(&me, "INBOX", N).await;
    eprintln!("MULTIAPPEND of {N} messages: {:?}", started.elapsed());

    let mut events = fx.engine.subscribe();
    let a = fx.engine.add_account(input(&me), "secret".into()).await.unwrap();
    let started = Instant::now();
    fx.engine.start();
    let mut progress = 0;
    let mut new_mail = false;
    wait_event(&mut events, 600, |e| {
        new_mail |= matches!(e, EngineEvent::NewMail { .. });
        if let EngineEvent::SyncStatus { status: SyncState::Syncing { done, .. }, .. } = e {
            progress = progress.max(*done);
        }
        matches!(e, EngineEvent::SyncStatus { account_id, status: SyncState::Idle { .. } } if *account_id == a.id)
    })
    .await;
    let took = started.elapsed();
    eprintln!("initial sync of {N} messages: {took:?} ({:.0} messages/s)", N as f64 / took.as_secs_f64());
    assert!(!new_mail);
    assert_eq!(progress as usize, N, "progress reached the total");
    let inbox = fx.role(a.id, FolderRole::Inbox).unwrap();
    assert_eq!((inbox.total as usize, inbox.unread as usize), (N, N));
    let newest = fx.messages_limit(inbox.id, 1);
    assert!(newest[0].subject.starts_with("Bulk "));

    // Another client marks everything read and expunges 1,000. The engine's connections get
    // thousands of unsolicited FETCH and EXPUNGE responses (async-imap queues at most 100 and
    // drops the rest); they must not stall it. IDLE alone brings the change down.
    let started = Instant::now();
    raw_store(DC, &me, "INBOX", "1:*", "+FLAGS.SILENT (\\Seen)", false).await;
    raw_store(DC, &me, "INBOX", "1:1000", "+FLAGS.SILENT (\\Deleted)", true).await;
    wait_until(120, "flags and expunges synced via IDLE", || {
        let f = fx.role(a.id, FolderRole::Inbox).unwrap();
        f.total as usize == N - 1000 && f.unread == 0
    })
    .await;
    eprintln!("{N} flag changes + 1000 expunges by another client synced in {:?}", started.elapsed());

    // Still responsive afterwards: new mail is announced.
    let mut events = fx.engine.subscribe();
    DC.append(&me, "INBOX", "After the storm", "x").await;
    let ev = wait_event(&mut events, 20, |e| new_mail_subject(e).is_some()).await;
    assert_eq!(new_mail_subject(&ev), Some("After the storm"));
    let started = Instant::now();
    fx.sync(a.id).await;
    eprintln!("two full syncs of the {}-message INBOX with nothing to fetch: {:?}", N - 1000 + 1, started.elapsed());
    let f = fx.role(a.id, FolderRole::Inbox).unwrap();
    assert_eq!((f.total as usize, f.unread), (N - 1000 + 1, 1));

    // CONDSTORE: once synced, a pass asks only for flags changed since (and nothing at all
    // when nothing changed), not for all 4,000.
    let lines = |mark: usize| log_since(mark, "flag responses from INBOX (");
    let count = |line: &str| -> usize { line.split("sync: ").nth(1).unwrap().split(' ').next().unwrap().parse().unwrap() };
    let mark = log_mark();
    fx.sync(a.id).await;
    assert!(lines(mark).is_empty(), "nothing changed, nothing fetched: {:?}", lines(mark));
    assert!(!log_since(mark, "flags in INBOX unchanged since modseq").is_empty());

    let mark = log_mark();
    let one = raw_uids(DC, &me, "INBOX", &["Bulk 2500"]).await[0];
    raw_store(DC, &me, "INBOX", &one.to_string(), "+FLAGS.SILENT (\\Flagged)", false).await;
    wait_until(20, "the one flag synced", || {
        fx.messages_limit(inbox.id, 0).iter().any(|m| m.subject == "Bulk 2500" && m.is_flagged)
    })
    .await;
    fx.sync(a.id).await;
    let fetched = lines(mark);
    eprintln!("flag fetches after one change among {} messages: {fetched:?}", N - 1000 + 1);
    assert!(!fetched.is_empty());
    assert!(fetched.iter().all(|l| l.contains("changed since") && count(l) <= 5), "{fetched:?}");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn new_mail_arrives_during_a_long_first_sync() {
    if !enabled() {
        return;
    }
    // A big folder other than INBOX takes a while the first time. New mail mustn't wait
    // for it to finish.
    const N: usize = 3000;
    let fx = fixture();
    let me = user("longsync");
    DC.create(&me, "Big").await;
    bulk_append(&me, "Big", N).await;

    let mut events = fx.engine.subscribe();
    let a = fx.engine.add_account(input(&me), "secret".into()).await.unwrap();
    fx.engine.start();
    // Some way into "Big".
    wait_event(&mut events, 60, |e| {
        matches!(e, EngineEvent::SyncStatus { status: SyncState::Syncing { folder, done, .. }, .. }
            if folder == "Big" && *done >= 200)
    })
    .await;
    let started = Instant::now();
    DC.append(&me, "INBOX", "Urgent", "x").await;
    let mut big_done_at_new_mail = 0;
    let mut big_done = 0;
    let ev = wait_event(&mut events, 60, |e| {
        if let EngineEvent::SyncStatus { status: SyncState::Syncing { folder, done, .. }, .. } = e {
            if folder == "Big" {
                big_done = *done;
            }
        }
        if new_mail_subject(e).is_some() {
            big_done_at_new_mail = big_done;
        }
        new_mail_subject(e).is_some()
            || matches!(e, EngineEvent::SyncStatus { account_id, status: SyncState::Idle { .. } } if *account_id == a.id)
    })
    .await;
    assert_eq!(new_mail_subject(&ev), Some("Urgent"), "new mail waited for the whole first sync");
    eprintln!("new mail announced {:?} after delivery, {big_done_at_new_mail} of {N} into Big", started.elapsed());
    assert!((big_done_at_new_mail as usize) < N);

    // And the big folder still finishes.
    wait_event(&mut events, 300, |e| {
        matches!(e, EngineEvent::SyncStatus { account_id, status: SyncState::Idle { .. } } if *account_id == a.id)
    })
    .await;
    let big = fx.folder(a.id, "Big").unwrap();
    assert_eq!(big.total as usize, N);
    let inbox = fx.role(a.id, FolderRole::Inbox).unwrap();
    assert_eq!(fx.subjects(inbox.id), vec!["Urgent"]);
}

// ---------------------------------------------------------- local changes

async fn round_trip(disabled: &[&str]) {
    let fx = fixture();
    fx.engine.set_disabled_capabilities(disabled);
    let me = user("trip");
    for s in ["Read me", "Move me", "Bin me", "Archive me"] {
        DC.append(&me, "INBOX", s, "x").await;
    }
    DC.create(&me, "Receipts").await;
    let a = fx.account(input(&me)).await;
    let inbox = fx.role(a.id, FolderRole::Inbox).unwrap();
    let receipts = fx.folder(a.id, "Receipts").unwrap();
    let trash = fx.role(a.id, FolderRole::Trash).unwrap();
    let archive = fx.role(a.id, FolderRole::Archive).unwrap();
    assert_eq!((trash.path.as_str(), archive.path.as_str()), ("Trash", "Archive"));

    let read = fx.find(inbox.id, "Read me");
    let mv = fx.find(inbox.id, "Move me");
    let bin = fx.find(inbox.id, "Bin me");
    let arch = fx.find(inbox.id, "Archive me");
    fx.with(|s| {
        ops::mark_read(s, &[read.id], true).unwrap();
        ops::set_flagged(s, &[read.id], true).unwrap();
        ops::move_messages(s, &[mv.id], receipts.id).unwrap();
        ops::delete_messages(s, &[bin.id]).unwrap();
        ops::archive_messages(s, &[arch.id]).unwrap();
    });
    fx.engine.sync_now(Some(a.id));
    wait_until(30, "queue drained", || fx.with(|s| s.pending_actions().unwrap().is_empty())).await;
    let inbox_on_server = raw_flags(DC, &me, "INBOX").await;
    assert_eq!(inbox_on_server.len(), 1, "{inbox_on_server:?}");
    let (_, subject, flags) = &inbox_on_server[0];
    assert_eq!(subject, "Read me");
    assert!(flags.contains(&"Seen".to_string()) && flags.contains(&"Flagged".to_string()), "{flags:?}");
    assert_eq!(DC.subjects(&me, "Receipts").await, vec![("Move me".to_string(), false)]);
    assert_eq!(DC.subjects(&me, "Trash").await, vec![("Bin me".to_string(), false)]);
    assert_eq!(DC.subjects(&me, "Archive").await, vec![("Archive me".to_string(), false)]);

    // After a full sync the same local rows hold the server's uids; no duplicates.
    fx.sync(a.id).await;
    assert_eq!(fx.subjects(inbox.id), vec!["Read me"]);
    let m = fx.find(inbox.id, "Read me");
    assert!(m.is_read && m.is_flagged);
    for (folder, id) in [(&receipts, mv.id), (&trash, bin.id), (&archive, arch.id)] {
        let msgs = fx.messages(folder.id);
        assert_eq!(msgs.len(), 1, "{}: {msgs:?}", folder.path);
        assert_eq!(msgs[0].id, id, "{}", folder.path);
        assert_eq!(fx.with(|s| s.folder_uids(folder.id).unwrap()).len(), 1);
    }

    // Unflag and mark unread, then delete from Trash for good.
    fx.with(|s| {
        ops::mark_read(s, &[read.id], false).unwrap();
        ops::set_flagged(s, &[read.id], false).unwrap();
        ops::delete_messages(s, &[bin.id]).unwrap();
    });
    fx.engine.sync_now(Some(a.id));
    wait_server(30, "unflagged and Trash emptied", || async {
        DC.subjects(&me, "Trash").await.is_empty()
            && raw_flags(DC, &me, "INBOX").await.first().is_some_and(|(_, _, f)| f.is_empty())
    })
    .await;
    fx.sync(a.id).await;
    assert!(fx.messages(trash.id).is_empty());
    let m = fx.find(inbox.id, "Read me");
    assert!(!m.is_read && !m.is_flagged);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn mark_flag_move_delete_archive_round_trip() {
    if !enabled() {
        return;
    }
    round_trip(&[]).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn round_trip_without_move() {
    if !enabled() {
        return;
    }
    round_trip(&["MOVE"]).await; // UID COPY + UID EXPUNGE
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn expunge_without_uidplus_keeps_mail_another_client_marked_deleted() {
    if !enabled() {
        return;
    }
    // Without UIDPLUS a plain EXPUNGE removes every \Deleted message in the folder, including
    // one another client marked but hasn't expunged (Thunderbird's "just mark it" mode).
    let fx = fixture();
    fx.engine.set_disabled_capabilities(&["UIDPLUS", "MOVE"]);
    let me = user("nouidplus");
    for s in ["Bin me", "Marked elsewhere", "Gone for good"] {
        DC.append(&me, "INBOX", s, "x").await;
    }
    let a = fx.account(input(&me)).await;
    let marked = raw_uids(DC, &me, "INBOX", &["Marked elsewhere"]).await;
    raw_store(DC, &me, "INBOX", &marked[0].to_string(), "+FLAGS.SILENT (\\Deleted)", false).await;

    // A move (COPY + \Deleted + EXPUNGE) and a permanent delete (\Deleted + EXPUNGE).
    let inbox = fx.role(a.id, FolderRole::Inbox).unwrap();
    let bin = fx.find(inbox.id, "Bin me");
    let gone = fx.find(inbox.id, "Gone for good");
    fx.with(|s| {
        ops::delete_messages(s, &[bin.id]).unwrap();
        let (account_id, folder_path, target) = s.targets(&[gone.id]).unwrap().remove(0);
        s.enqueue(&Action::Expunge { account_id, folder_path, targets: vec![target] }).unwrap();
    });
    fx.engine.sync_now(Some(a.id));
    wait_until(15, "queue drained", || fx.with(|s| s.pending_actions().unwrap().is_empty())).await;
    assert_eq!(DC.subjects(&me, "Trash").await, vec![("Bin me".to_string(), false)]);
    let left = raw_flags(DC, &me, "INBOX").await;
    assert_eq!(left.len(), 1, "{left:?}");
    assert_eq!(left[0].1, "Marked elsewhere");
    assert!(left[0].2.contains(&"Deleted".to_string()), "still marked \\Deleted: {left:?}");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn round_trip_on_inbox_namespace_server() {
    if !enabled() {
        return;
    }
    let fx = fixture();
    let me = user("dottrip");
    for s in ["Archivieren", "Löschen"] {
        DOT.append(&me, "INBOX", s, "x").await;
    }
    // Over STARTTLS this time.
    let a = fx
        .account(AccountInput { imap_port: DOT_IMAP_STARTTLS, imap_security: Security::StartTls, ..dot_input(&me) })
        .await;
    let inbox = fx.role(a.id, FolderRole::Inbox).unwrap();
    let arch = fx.find(inbox.id, "Archivieren");
    let del = fx.messages(inbox.id).into_iter().find(|m| m.subject != "Archivieren").unwrap();
    fx.with(|s| {
        ops::archive_messages(s, &[arch.id]).unwrap();
        ops::delete_messages(s, &[del.id]).unwrap();
    });
    fx.engine.sync_now(Some(a.id));
    wait_server(15, "archived and trashed", || async {
        DOT.subjects(&me, "INBOX.Archiv").await.len() == 1 && DOT.subjects(&me, "INBOX.Papierkorb").await.len() == 1
    })
    .await;
    assert!(DOT.subjects(&me, "INBOX").await.is_empty());
    // A draft goes to INBOX.Entwürfe.
    let from = Address { name: None, email: me.clone() };
    let draft = Draft { account_id: a.id, subject: "Entwurf".into(), body_text: "x".into(), ..Default::default() };
    let raw = mime::build(&draft, &from, &[]).unwrap();
    fx.with(|s| ops::queue_draft(s, a.id, raw).unwrap());
    fx.engine.sync_now(Some(a.id));
    wait_server(15, "draft in INBOX.Entw&APw-rfe", || async {
        DOT.subjects(&me, "INBOX.Entw&APw-rfe").await == vec![("Entwurf".to_string(), true)]
    })
    .await;
    fx.sync(a.id).await;
    let drafts = fx.role(a.id, FolderRole::Drafts).unwrap();
    assert_eq!(fx.subjects(drafts.id), vec!["Entwurf"]);
    assert_eq!(DOT.folders(&me).await.len(), 6, "nothing created outside INBOX.");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn archive_without_an_archive_folder_creates_one_under_inbox() {
    if !enabled() {
        return;
    }
    let fx = fixture();
    let me = user("dotarch");
    DOT.append(&me, "INBOX", "Keep me", "x").await;
    let a = fx.account(dot_input(&me)).await;
    let inbox = fx.role(a.id, FolderRole::Inbox).unwrap();
    let m = fx.find(inbox.id, "Keep me");
    // This server auto-creates INBOX.Archiv and always lists it, so forget it locally to
    // stand in for an account without an archive folder.
    fx.with(|s| {
        let archiv = s.folder_by_role(a.id, FolderRole::Archive).unwrap().unwrap();
        assert_eq!(archiv.path, "INBOX.Archiv");
        s.delete_folder(archiv.id).unwrap();
        ops::archive_messages(s, &[m.id]).unwrap();
    });
    let archive = fx.folder(a.id, "INBOX.Archive").expect("made under INBOX., not at the top");
    fx.engine.sync_now(Some(a.id));
    wait_server(15, "INBOX.Archive on the server", || async {
        DOT.subjects(&me, "INBOX.Archive").await == vec![("Keep me".to_string(), false)]
    })
    .await;
    assert!(DOT.subjects(&me, "INBOX").await.is_empty());
    assert!(DOT.folders(&me).await.iter().all(|p| p.starts_with("INBOX")), "nothing created outside INBOX.");

    // The archive sticks: same local folder, the message in it with its new uid, still
    // there on the server after more syncs.
    fx.sync(a.id).await;
    fx.sync(a.id).await;
    assert_eq!(fx.folder(a.id, "INBOX.Archive").expect("kept").id, archive.id);
    let msgs = fx.messages(archive.id);
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0].id, m.id);
    assert_eq!(fx.with(|s| s.folder_uids(archive.id).unwrap()).len(), 1);
    assert_eq!(DOT.subjects(&me, "INBOX.Archive").await, vec![("Keep me".to_string(), false)]);
}

// --------------------------------------------------------------------- IDLE

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn idle_delivers_appended_and_lmtp_mail() {
    if !enabled() {
        return;
    }
    let fx = fixture();
    let me = user("idle");
    let a = fx.account(input(&me)).await;
    let inbox = fx.role(a.id, FolderRole::Inbox).unwrap();
    // Longer than imap_hibernate_timeout (5s): Dovecot has moved the IDLE connection to its
    // imap-hibernate process by now, and must wake it up for the new mail.
    tokio::time::sleep(Duration::from_secs(7)).await;

    let mut events = fx.engine.subscribe();
    let started = Instant::now();
    DC.append(&me, "INBOX", "Appended elsewhere", "x").await;
    let ev = wait_event(&mut events, 15, |e| new_mail_subject(e).is_some()).await;
    eprintln!("IDLE: APPEND by another client announced after {:?}", started.elapsed());
    assert_eq!(new_mail_subject(&ev), Some("Appended elsewhere"));

    tokio::time::sleep(Duration::from_secs(7)).await;
    let mut events = fx.engine.subscribe();
    let started = Instant::now();
    lmtp_deliver(&me, "Delivered over LMTP", "x").await;
    let ev = wait_event(&mut events, 15, |e| new_mail_subject(e).is_some()).await;
    eprintln!("IDLE: LMTP delivery announced after {:?}", started.elapsed());
    match ev {
        EngineEvent::NewMail { account_id, count, latest_subject, latest_from, .. } => {
            assert_eq!((account_id, count), (a.id, 1));
            assert_eq!(latest_subject, "Delivered over LMTP");
            assert_eq!(latest_from, "Alice Example");
        }
        _ => unreachable!(),
    }
    assert_eq!(fx.subjects(inbox.id), vec!["Appended elsewhere", "Delivered over LMTP"]);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn idle_is_reissued_on_schedule() {
    if !enabled() {
        return;
    }
    // The real interval is 20 minutes (sync::IDLE_RENEW, checked by a unit test to be under
    // RFC 2177's 29). Here it is 5 seconds, against a server sending "* OK Still here" every
    // 2 seconds (imap_idle_notify_interval in otherlook.conf): the keepalives must not push
    // the renewal back.
    let fx = fixture();
    fx.engine.set_idle_renew(Duration::from_secs(5));
    let me = user("renew");
    let a = fx.account(input(&me)).await;
    // Three renewals, each a whole interval after the last. Watched as they come rather than
    // counted after a fixed wait: on a busy machine they may be late, never early.
    let mark = log_mark();
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut at: Vec<Instant> = Vec::new();
    while at.len() < 3 {
        assert!(Instant::now() < deadline, "only {} IDLE renewals in 60 s", at.len());
        if log_since(mark, "IDLE on localhost:31993: re-issuing").len() > at.len() {
            at.push(Instant::now());
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let gaps: Vec<Duration> = at.windows(2).map(|w| w[1] - w[0]).collect();
    eprintln!("IDLE renewed every {gaps:?}");
    assert!(gaps.iter().all(|g| *g >= Duration::from_millis(4500)), "renewed too soon: {gaps:?}");

    // Still listening after the renewals.
    let mut events = fx.engine.subscribe();
    DC.append(&me, "INBOX", "After renewals", "x").await;
    let ev = wait_event(&mut events, 15, |e| new_mail_subject(e).is_some()).await;
    assert_eq!(new_mail_subject(&ev), Some("After renewals"));
    let inbox = fx.role(a.id, FolderRole::Inbox).unwrap();
    assert_eq!(fx.subjects(inbox.id), vec!["After renewals"]);
}

// ------------------------------------------------------- server-side changes

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn uidvalidity_change_clears_and_refetches() {
    if !enabled() {
        return;
    }
    let fx = fixture();
    let me = user("uidv");
    DC.create(&me, "Box").await;
    DC.append(&me, "Box", "First life A", "x").await;
    DC.append(&me, "Box", "First life B", "x").await;
    let a = fx.account(input(&me)).await;
    let boxf = fx.folder(a.id, "Box").unwrap();
    assert_eq!(fx.subjects(boxf.id), vec!["First life A", "First life B"]);
    let v1 = fx.with(|s| s.folder_sync_state(boxf.id).unwrap().uidvalidity);

    DC.delete(&me, "Box").await;
    DC.create(&me, "Box").await;
    DC.append(&me, "Box", "Second life", "y").await;
    let v2 = uid_validity(DC, &me, "Box").await;
    eprintln!("UIDVALIDITY {v1:?} -> {v2:?}");
    assert_ne!(v1, v2, "Dovecot gives a recreated folder a new UIDVALIDITY");
    // The new message has uid 1, like "First life A" had.
    assert_eq!(raw_flags(DC, &me, "Box").await[0].0, 1);

    fx.sync(a.id).await;
    let boxf = fx.folder(a.id, "Box").expect("still there");
    assert_eq!(fx.subjects(boxf.id), vec!["Second life"]);
    assert_eq!(fx.with(|s| s.folder_sync_state(boxf.id).unwrap().uidvalidity), v2);
    // And replay works against the new uids.
    let m = fx.find(boxf.id, "Second life");
    fx.with(|s| ops::mark_read(s, &[m.id], true).unwrap());
    fx.engine.sync_now(Some(a.id));
    wait_server(10, "\\Seen in the new Box", || async {
        DC.subjects(&me, "Box").await == vec![("Second life".to_string(), true)]
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn action_queued_before_uidvalidity_change_touches_nothing() {
    if !enabled() {
        return;
    }
    let fx = fixture();
    let me = user("stale");
    DC.create(&me, "Box").await;
    DC.append(&me, "Box", "Old", "x").await;
    let a = fx.account(input(&me)).await;
    let boxf = fx.folder(a.id, "Box").unwrap();
    let old = fx.find(boxf.id, "Old");
    let (_, path, target) = fx.with(|s| s.targets(&[old.id]).unwrap()).remove(0);
    assert_eq!(path, "Box");
    let v1 = target.uidvalidity;
    assert!(v1.is_some(), "targets record the folder's UIDVALIDITY");

    // Another client recreates the folder: a different message now has the old one's uid.
    DC.delete(&me, "Box").await;
    DC.create(&me, "Box").await;
    DC.append(&me, "Box", "Innocent", "x").await;
    DC.append(&me, "Box", "Control", "x").await;
    assert_eq!(raw_uids(DC, &me, "Box", &["Innocent"]).await, vec![target.uid.unwrap()]);
    fx.sync(a.id).await;
    let v2 = fx.with(|s| s.folder_sync_state(boxf.id).unwrap().uidvalidity);
    assert_ne!(v1, v2);

    // Actions recorded before the change replay only now (queued offline, say, or by the MCP
    // server from what it had read): with the old Message-ID, without one, and without a
    // UIDVALIDITY at all (queued by an older version). None may touch "Innocent".
    let stale = |message_id: Option<String>, uidvalidity: Option<u32>| ActionTarget {
        uid: target.uid,
        message_id,
        uidvalidity,
        size: None,
    };
    let control = fx.find(boxf.id, "Control");
    fx.with(|s| {
        let act = |targets: Vec<ActionTarget>| Action::Expunge { account_id: a.id, folder_path: "Box".into(), targets };
        s.enqueue(&act(vec![stale(target.message_id.clone(), v1)])).unwrap();
        s.enqueue(&Action::SetFlags {
            account_id: a.id,
            folder_path: "Box".into(),
            targets: vec![stale(None, v1)],
            read: Some(true),
            flagged: Some(true),
            answered: None,
        })
        .unwrap();
        s.enqueue(&act(vec![stale(None, None)])).unwrap();
        // A current action behind them, to know when they have all been replayed.
        ops::mark_read(s, &[control.id], true).unwrap();
    });
    fx.engine.sync_now(Some(a.id));
    wait_until(15, "queue drained", || fx.with(|s| s.pending_actions().unwrap().is_empty())).await;
    let on_server = raw_flags(DC, &me, "Box").await;
    let flags_of = |subject: &str| on_server.iter().find(|(_, s, _)| s == subject).map(|(_, _, f)| f.clone());
    assert_eq!(flags_of("Innocent"), Some(vec![]), "{on_server:?}");
    assert_eq!(flags_of("Control"), Some(vec!["Seen".to_string()]), "{on_server:?}");
}

/// Appends a message with this exact Message-ID header.
async fn append_with_mid(server: ImapServer, email: &str, path: &str, message_id: &str, subject: &str) {
    let raw = format!(
        "From: <alice@example.com>\r\nTo: <{email}>\r\nSubject: {subject}\r\nMessage-ID: {message_id}\r\n\
         Date: Mon, 02 Nov 2026 10:00:00 +0000\r\n\r\nx\r\n"
    );
    let mut s = server.login(email).await;
    s.append(path, None, None, raw.as_bytes()).await.unwrap();
    let _ = s.logout().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn message_id_fallback_matches_exactly() {
    if !enabled() {
        return;
    }
    // SEARCH HEADER is a substring match: "1@host" is in "<11@host>". Only the exact
    // Message-ID may be acted on.
    let fx = fixture();
    let me = user("mid");
    DC.create(&me, "Both").await;
    DC.create(&me, "Only11").await;
    append_with_mid(DC, &me, "Both", "<1@host>", "One").await;
    append_with_mid(DC, &me, "Both", "<11@host>", "Eleven").await;
    append_with_mid(DC, &me, "Only11", "<11@host>", "Eleven elsewhere").await;
    append_with_mid(DC, &me, "Only11", "<1@HOST>", "Other case").await;
    let a = fx.account(input(&me)).await;

    // Known only by Message-ID, as a message moved locally is until its new uid is synced.
    let target = ActionTarget { uid: None, message_id: Some("1@host".into()), uidvalidity: None, size: None };
    fx.with(|s| {
        for path in ["Both", "Only11"] {
            s.enqueue(&Action::SetFlags {
                account_id: a.id,
                folder_path: path.into(),
                targets: vec![target.clone()],
                read: Some(true),
                flagged: None,
                answered: None,
            })
            .unwrap();
        }
    });
    fx.engine.sync_now(Some(a.id));
    wait_until(15, "queue drained", || fx.with(|s| s.pending_actions().unwrap().is_empty())).await;
    let mut both = DC.subjects(&me, "Both").await;
    both.sort();
    assert_eq!(both, vec![("Eleven".to_string(), false), ("One".to_string(), true)]);
    let mut only11 = DC.subjects(&me, "Only11").await;
    only11.sort();
    assert_eq!(only11, vec![("Eleven elsewhere".to_string(), false), ("Other case".to_string(), false)]);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn copies_sharing_a_message_id_are_acted_on_one_at_a_time() {
    if !enabled() {
        return;
    }
    // Copies of one message (copied by another client, or a list's copy of a message also
    // sent directly) share a Message-ID. Deleting one copy must leave the others.
    let fx = fixture();
    let me = user("dups");
    for _ in 0..2 {
        append_with_mid(DC, &me, "INBOX", "<same@host>", "Twin").await;
    }
    DC.create(&me, "Dup").await;
    for _ in 0..3 {
        append_with_mid(DC, &me, "Dup", "<triple@host>", "Triplet").await;
    }
    let a = fx.account(input(&me)).await;
    let inbox = fx.role(a.id, FolderRole::Inbox).unwrap();
    let twins = fx.messages(inbox.id);
    assert_eq!(twins.len(), 2);
    let bin = twins[0].clone();

    // One copy deleted locally, and its queued move known only by Message-ID (as an action
    // queued by an older version is), so replay has to search.
    fx.with(|s| {
        let (account_id, folder_path, target) = s.targets(&[bin.id]).unwrap().remove(0);
        s.delete_local(&[bin.id]).unwrap();
        let target = ActionTarget { uid: None, uidvalidity: None, ..target };
        s.enqueue(&Action::Move { account_id, folder_path, targets: vec![target], to_path: "Trash".into() }).unwrap();
        // Two targets for the same Message-ID in one action: two different copies, not one.
        let triplet = ActionTarget { uid: None, message_id: Some("triple@host".into()), uidvalidity: None, size: None };
        s.enqueue(&Action::Expunge { account_id, folder_path: "Dup".into(), targets: vec![triplet.clone(), triplet] })
            .unwrap();
    });
    fx.engine.sync_now(Some(a.id));
    wait_until(15, "queue drained", || fx.with(|s| s.pending_actions().unwrap().is_empty())).await;
    assert_eq!(raw_uids(DC, &me, "INBOX", &["Twin"]).await.len(), 1, "one copy left in INBOX");
    assert_eq!(DC.subjects(&me, "Trash").await, vec![("Twin".to_string(), false)]);
    assert_eq!(DC.subjects(&me, "Dup").await.len(), 1, "one of three copies left");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn flag_changes_by_another_client_sync_down() {
    if !enabled() {
        return;
    }
    let fx = fixture();
    let me = user("flags");
    DC.append(&me, "INBOX", "A", "x").await;
    DC.append(&me, "INBOX", "B", "x").await;
    DC.create(&me, "Work").await;
    DC.append(&me, "Work", "W", "x").await;
    let a = fx.account(input(&me)).await;
    let inbox = fx.role(a.id, FolderRole::Inbox).unwrap();
    let work = fx.folder(a.id, "Work").unwrap();
    let state = |f: i64| -> Vec<(String, bool, bool)> {
        let mut v: Vec<_> = fx.messages(f).into_iter().map(|m| (m.subject, m.is_read, m.is_flagged)).collect();
        v.sort();
        v
    };

    // INBOX: IDLE reports the change, no sync_now needed.
    let started = Instant::now();
    raw_store(DC, &me, "INBOX", "1:*", "+FLAGS (\\Seen \\Flagged)", false).await;
    wait_until(15, "INBOX flags via IDLE", || {
        state(inbox.id) == vec![("A".into(), true, true), ("B".into(), true, true)]
    })
    .await;
    eprintln!("flag change in INBOX synced via IDLE after {:?}", started.elapsed());
    let b = raw_uids(DC, &me, "INBOX", &["B"]).await;
    raw_store(DC, &me, "INBOX", &b[0].to_string(), "-FLAGS (\\Seen)", false).await;
    wait_until(15, "unread via IDLE", || {
        state(inbox.id) == vec![("A".into(), true, true), ("B".into(), false, true)]
    })
    .await;

    // Another folder: picked up by the next sync.
    raw_store(DC, &me, "Work", "1:*", "+FLAGS (\\Seen)", false).await;
    fx.sync(a.id).await;
    assert_eq!(state(work.id), vec![("W".into(), true, false)]);
    assert_eq!(fx.with(|s| s.get_folder(work.id).unwrap()).unread, 0);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn expunge_by_another_client_syncs_down() {
    if !enabled() {
        return;
    }
    let fx = fixture();
    let me = user("expunge");
    for s in ["A", "B", "C"] {
        DC.append(&me, "INBOX", s, "x").await;
    }
    DC.create(&me, "Work").await;
    DC.append(&me, "Work", "W1", "x").await;
    DC.append(&me, "Work", "W2", "x").await;
    let a = fx.account(input(&me)).await;
    let inbox = fx.role(a.id, FolderRole::Inbox).unwrap();
    let work = fx.folder(a.id, "Work").unwrap();

    let b = raw_uids(DC, &me, "INBOX", &["B"]).await;
    let started = Instant::now();
    raw_store(DC, &me, "INBOX", &b[0].to_string(), "+FLAGS (\\Deleted)", true).await;
    wait_until(15, "INBOX expunge via IDLE", || fx.subjects(inbox.id) == vec!["A", "C"]).await;
    eprintln!("expunge in INBOX synced via IDLE after {:?}", started.elapsed());

    let w1 = raw_uids(DC, &me, "Work", &["W1"]).await;
    raw_store(DC, &me, "Work", &w1[0].to_string(), "+FLAGS (\\Deleted)", true).await;
    fx.sync(a.id).await;
    assert_eq!(fx.subjects(work.id), vec!["W2"]);
    assert_eq!(fx.with(|s| s.get_folder(work.id).unwrap()).total, 1);
}

// ---------------------------------------------------------------- failures

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn bad_message_is_skipped_and_other_folders_still_sync() {
    if !enabled() {
        return;
    }
    // A message whose fetch always fails (as a timeout on a huge message, or a response
    // imap-proto can't parse, would), in INBOX and in another folder, and a folder whose sync
    // fails outright. None of them may stop the rest of the account syncing.
    let fx = fixture();
    let me = user("skip");
    for s in ["A", "B", "C", "D"] {
        DC.append(&me, "INBOX", s, "x").await;
    }
    DC.create(&me, "Work").await;
    DC.append(&me, "Work", "W1", "x").await;
    DC.append(&me, "Work", "W2", "x").await;
    DC.create(&me, "Aaa").await; // synced before Work
    DC.append(&me, "Aaa", "Unreachable", "x").await;
    let b = raw_uids(DC, &me, "INBOX", &["B"]).await[0];
    let w2 = raw_uids(DC, &me, "Work", &["W2"]).await[0];
    fx.engine.set_test_failures(&[("INBOX", b), ("Work", w2)], &["Aaa"]);

    let mut events = fx.engine.subscribe();
    // Reaching Idle at all means the pass got past every failure.
    let a = fx.account(input(&me)).await;
    let inbox = fx.role(a.id, FolderRole::Inbox).unwrap();
    let work = fx.folder(a.id, "Work").unwrap();
    let aaa = fx.folder(a.id, "Aaa").unwrap();
    assert_eq!(fx.subjects(inbox.id), vec!["A", "C", "D"]);
    assert_eq!(fx.subjects(work.id), vec!["W1"]);
    assert!(fx.subjects(aaa.id).is_empty());
    let skipped = |f: i64| fx.with(|s| s.skipped_uids(f).unwrap()).into_iter().map(|(u, _, _)| u).collect::<Vec<_>>();
    assert_eq!(skipped(inbox.id), vec![b]);
    assert_eq!(skipped(work.id), vec![w2]);
    let mut warned = 0;
    while let Ok(e) = events.try_recv() {
        if let EngineEvent::ActionFailed { message, .. } = e {
            assert!(message.starts_with("Couldn't download a message in"), "{message}");
            warned += 1;
        }
    }
    assert_eq!(warned, 2, "one warning per skipped message");

    // Later passes leave the skipped messages alone instead of failing on them again.
    let mark = log_mark();
    fx.sync(a.id).await;
    assert!(log_since(mark, "test hook: failing a fetch").is_empty(), "skipped messages refetched");

    // New mail still comes in through IDLE while the broken folder keeps failing.
    let mut events = fx.engine.subscribe();
    DC.append(&me, "INBOX", "E", "x").await;
    let ev = wait_event(&mut events, 15, |e| new_mail_subject(e).is_some()).await;
    assert_eq!(new_mail_subject(&ev), Some("E"));

    // Once the folder works again it syncs; the skipped messages wait for their day to pass.
    fx.engine.set_test_failures(&[], &[]);
    fx.sync(a.id).await;
    assert_eq!(fx.subjects(aaa.id), vec!["Unreachable"]);
    assert_eq!(fx.subjects(inbox.id), vec!["A", "C", "D", "E"]);
    assert_eq!(skipped(inbox.id), vec![b]);
}

// ------------------------------------------------------------------ drafts

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn draft_lands_in_drafts_then_send_removes_it() {
    if !enabled() {
        return;
    }
    let fx = fixture();
    let me = user("draft");
    let a = fx.account(input(&me)).await;
    let drafts = fx.role(a.id, FolderRole::Drafts).unwrap();
    assert_eq!(drafts.path, "Drafts");

    let draft = Draft {
        account_id: a.id,
        to: vec![Address { name: None, email: me.clone() }],
        subject: "Half written".into(),
        body_html: "<p>draft</p>".into(),
        body_text: "draft".into(),
        ..Default::default()
    };
    let from = Address { name: Some("Test User".into()), email: me.clone() };
    fx.with(|s| ops::queue_draft(s, a.id, mime::build(&draft, &from, &[]).unwrap()).unwrap());
    fx.engine.sync_now(Some(a.id));
    wait_server(10, "draft on the server", || async { DC.subjects(&me, "Drafts").await.len() == 1 }).await;
    let on_server = raw_flags(DC, &me, "Drafts").await;
    let flags = &on_server[0].2;
    assert!(flags.contains(&"Draft".to_string()) && flags.contains(&"Seen".to_string()), "{flags:?}");
    wait_until(10, "draft synced", || fx.messages(drafts.id).len() == 1).await;
    let local = fx.messages(drafts.id)[0].clone();
    assert!(local.is_draft && local.is_read);
    assert_eq!(DC.folders(&me).await, with_special(&[]), "no second Drafts folder");

    // Sending it removes the draft (expunged, not trashed) and files a copy in Sent.
    fx.engine.send(Draft { subject: "Finished".into(), draft_message_id: Some(local.id), ..draft }).await.unwrap();
    wait_server(10, "draft expunged", || async { DC.subjects(&me, "Drafts").await.is_empty() }).await;
    assert!(DC.subjects(&me, "Trash").await.is_empty());
    assert_eq!(DC.subjects(&me, "Sent").await, vec![("Finished".to_string(), true)]);
    let inbox = fx.role(a.id, FolderRole::Inbox).unwrap();
    wait_until(20, "sent mail arrives", || fx.subjects(inbox.id) == vec!["Finished"]).await;
}

// ------------------------------------------------------------- big message

/// 7.5 MB of poorly compressible bytes: about 10.2 MB once base64-encoded in a message.
fn big_attachment() -> Vec<u8> {
    let mut x: u32 = 0x9e37_79b9;
    (0..7_500_000)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            x as u8
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn ten_megabyte_message_with_attachment() {
    if !enabled() {
        return;
    }
    let fx = fixture();
    let me = user("big");
    let data = big_attachment();
    let from = Address { name: Some("Alice Example".into()), email: "alice@example.com".into() };
    let draft = Draft {
        to: vec![Address { name: None, email: me.clone() }],
        subject: "Big one".into(),
        body_text: "See attached.".into(),
        body_html: "<p>See attached.</p>".into(),
        ..Default::default()
    };
    let raw = mime::build(&draft, &from, &[("big.bin".into(), "application/octet-stream".into(), data.clone())]).unwrap();
    assert!(raw.len() > 10_000_000, "{} bytes", raw.len());
    let started = Instant::now();
    let mut s = DC.login(&me).await;
    s.append("INBOX", None, None, &raw).await.unwrap();
    let _ = s.logout().await;
    eprintln!("APPEND of {} bytes: {:?}", raw.len(), started.elapsed());

    // Down: the first sync fetches only its text; the attachment comes when it's opened.
    let started = Instant::now();
    let a = fx.account(input(&me)).await;
    eprintln!("first sync with a {} byte message: {:?}", raw.len(), started.elapsed());
    let inbox = fx.role(a.id, FolderRole::Inbox).unwrap();
    let m = fx.find(inbox.id, "Big one");
    assert!(m.has_attachments);
    assert!(m.size as usize >= raw.len() - 64, "size {} vs {}", m.size, raw.len());
    let stored = fx.with(|s| s.get_raw(m.id).unwrap());
    assert!(stored.len() < 100_000, "stored {} bytes at sync", stored.len());
    let detail = fx.with(|s| s.get_message(m.id).unwrap());
    assert!(!detail.downloaded);
    assert!(detail.body_text.contains("See attached."), "{}", detail.body_text);
    assert!((detail.attachments[0].size as i64 - data.len() as i64).abs() < 10_000, "{:?}", detail.attachments);
    let hits = fx.with(|s| {
        s.search(&SearchQuery { text: "attached".into(), account_id: Some(a.id), folder_id: None, from: None, since: None, until: None, limit: 10 })
            .unwrap()
    });
    assert_eq!(hits.iter().map(|h| h.id).collect::<Vec<_>>(), [m.id], "its text is searchable");
    let started = Instant::now();
    let (info, bytes) = fx.engine.attachment(m.id, 0).await.unwrap();
    eprintln!("opening the attachment (fetching the whole message): {:?}", started.elapsed());
    assert_eq!(info.filename, "big.bin");
    assert!(bytes == data, "attachment differs ({} vs {} bytes)", bytes.len(), data.len());
    assert!(fx.with(|s| s.get_message(m.id).unwrap()).downloaded, "kept once fetched");

    // Up: as a draft (APPEND by the engine).
    let started = Instant::now();
    let draft_raw = mime::build(&Draft { subject: "Big draft".into(), ..draft.clone() }, &from, &[("big.bin".into(), "application/octet-stream".into(), data.clone())]).unwrap();
    fx.with(|s| ops::queue_draft(s, a.id, draft_raw.clone()).unwrap());
    fx.engine.sync_now(Some(a.id));
    wait_server(60, "big draft on the server", || async { DC.subjects(&me, "Drafts").await.len() == 1 }).await;
    eprintln!("engine APPEND of a {} byte draft: {:?}", draft_raw.len(), started.elapsed());
    let drafts = fx.role(a.id, FolderRole::Drafts).unwrap();
    wait_until(60, "big draft synced", || fx.messages(drafts.id).len() == 1).await;

    // Out: sent through submission with the file attached.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("big.bin");
    std::fs::write(&path, &data).unwrap();
    let started = Instant::now();
    fx.engine
        .send(Draft {
            account_id: a.id,
            subject: "Big sent".into(),
            attachments: vec![path.to_string_lossy().to_string()],
            ..draft
        })
        .await
        .unwrap();
    eprintln!("send of a 10 MB message through submission: {:?}", started.elapsed());
    wait_until(60, "big sent mail arrives", || fx.messages(inbox.id).iter().any(|m| m.subject == "Big sent")).await;
    let sent_copy = fx.find(inbox.id, "Big sent");
    let (_, bytes) = fx.engine.attachment(sent_copy.id, 0).await.unwrap();
    assert!(bytes == data, "sent attachment differs");
    assert_eq!(DC.subjects(&me, "Sent").await, vec![("Big sent".to_string(), true)]);
}

// ------------------------------------------- folders that repeat the others, long text

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn gmail_all_mail_is_not_downloaded_until_asked() {
    if !enabled() {
        return;
    }
    let fx = fixture();
    let me = user("allmail");
    // Gmail's folders, by name (Dovecot has no \All folder of its own here).
    DC.create(&me, "[Gmail]/All Mail").await;
    DC.create(&me, "[Gmail]/Receipts").await;
    let mid = DC.append(&me, "INBOX", "Sample in both", "in the Inbox").await;
    append_with_mid(DC, &me, "[Gmail]/All Mail", &mid, "Sample in both").await;
    DC.append(&me, "[Gmail]/All Mail", "Sample in All Mail only", "only in All Mail").await;
    DC.append(&me, "[Gmail]/Receipts", "Sample in a folder", "an ordinary folder").await;

    let a = fx.account(input(&me)).await;
    let all = fx.folder(a.id, "[Gmail]/All Mail").expect("listed");
    assert!(all.aggregate && all.not_downloaded, "{all:?}");
    assert_eq!(all.role, None);
    assert_eq!(fx.messages(all.id).len(), 0, "not downloaded");
    let receipts = fx.folder(a.id, "[Gmail]/Receipts").unwrap();
    assert!(!receipts.aggregate && !receipts.not_downloaded);
    assert_eq!(fx.subjects(receipts.id), ["Sample in a folder"]);
    let inbox = fx.role(a.id, FolderRole::Inbox).unwrap();
    assert_eq!(fx.subjects(inbox.id), ["Sample in both"]);
    // Search finds one copy, not two.
    let hits = fx.with(|s| {
        s.search(&SearchQuery { text: "both".into(), account_id: Some(a.id), folder_id: None, from: None, since: None, until: None, limit: 10 })
            .unwrap()
    });
    assert_eq!(hits.len(), 1);

    // Download this folder: the next sync fetches it.
    fx.engine.set_folder_download(all.id, true).unwrap();
    fx.sync(a.id).await;
    let all = fx.folder(a.id, "[Gmail]/All Mail").unwrap();
    assert!(all.aggregate && !all.not_downloaded);
    assert_eq!(fx.subjects(all.id), ["Sample in All Mail only", "Sample in both"]);

    // And off again: the local copies go at once and stay gone.
    fx.engine.set_folder_download(all.id, false).unwrap();
    assert_eq!(fx.messages(all.id).len(), 0);
    fx.sync(a.id).await;
    assert_eq!(fx.messages(all.id).len(), 0);
    assert!(fx.folder(a.id, "[Gmail]/All Mail").unwrap().not_downloaded);
    assert_eq!(fx.subjects(inbox.id), ["Sample in both"]);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn long_text_is_cut_at_sync_and_fetched_in_full_on_demand() {
    if !enabled() {
        return;
    }
    let fx = fixture();
    let me = user("longtext");
    let long: String = (0..40_000).map(|i| format!("Sample line {i} about a capybara.\r\n")).collect();
    let raw = format!(
        "From: Sam Sample <sam@example.com>\r\nTo: <{me}>\r\nSubject: Sample long text\r\nMessage-ID: <long-{}@example.com>\r\n\
         Date: Mon, 02 Nov 2026 10:00:00 +0000\r\nMIME-Version: 1.0\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n{long}",
        uuid::Uuid::new_v4().simple()
    );
    assert!(raw.len() > 1_000_000);
    let mut s = DC.login(&me).await;
    s.append("INBOX", None, None, raw.as_bytes()).await.unwrap();
    let _ = s.logout().await;

    let a = fx.account(input(&me)).await;
    let inbox = fx.role(a.id, FolderRole::Inbox).unwrap();
    let m = fx.find(inbox.id, "Sample long text");
    let detail = fx.with(|s| s.get_message(m.id).unwrap());
    assert!(detail.truncated && !detail.downloaded);
    assert!(detail.body_text.starts_with("Sample line 0 about a capybara"), "{}", &detail.body_text[..80]);
    assert!(detail.body_text.len() < 300_000, "{}", detail.body_text.len());
    assert!(detail.body_text.trim_end().ends_with("about a capybara."), "cut at a line break");

    // Download the rest: the whole text, kept.
    let full = fx.engine.download_message(m.id).await.unwrap();
    assert!(full.downloaded && !full.truncated);
    assert!(full.body_text.contains("Sample line 39999 about a capybara."));
    assert_eq!(fx.with(|s| s.full_raw(m.id).unwrap()).map(|r| r.len()), Some(raw.len()));
}