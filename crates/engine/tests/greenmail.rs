//! Integration tests against a GreenMail server (IMAP localhost:3143, SMTP localhost:3025,
//! plain text; IMAPS localhost:3993, SMTPS localhost:3465 with a self-signed certificate;
//! auth disabled: any user/password logs in and gets a fresh mailbox).
//!
//! ```text
//! docker run -d --name otherlook-greenmail -p 3025:3025 -p 3143:3143 -p 3465:3465 -p 3993:3993 \
//!   -e GREENMAIL_OPTS="-Dgreenmail.setup.test.all -Dgreenmail.hostname=0.0.0.0 -Dgreenmail.auth.disabled" \
//!   greenmail/standalone:2.1.15
//! OTHERLOOK_TEST_IMAP=1 cargo test -p otherlook-engine --test greenmail -- --include-ignored --test-threads=1
//! ```
//!
//! `OTHERLOOK_TEST_HOST` points them at another host (default `localhost`), e.g.
//! `host.docker.internal` from inside the Linux build container.

mod common;

use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::*;
use futures::TryStreamExt;
use otherlook_engine::dav_model::{EditScope, MeetingNotify};
use otherlook_engine::*;

const IMAP_PORT: u16 = 3143;
const SMTP_PORT: u16 = 3025;
/// GreenMail's plain IMAP port, as another client sees it (auth disabled: any password).
const GM: ImapServer = ImapServer { port: IMAP_PORT, tls: false, password: "secret" };

fn enabled() -> bool {
    if std::env::var("OTHERLOOK_TEST_IMAP").as_deref() == Ok("1") {
        true
    } else {
        eprintln!("skipped: set OTHERLOOK_TEST_IMAP=1 with GreenMail running");
        false
    }
}

fn user(tag: &str) -> String {
    format!("{tag}-{}@localhost", uuid::Uuid::new_v4().simple())
}

fn input(email: &str) -> AccountInput {
    AccountInput {
        name: "Test".into(),
        email: email.into(),
        display_name: "Test User".into(),
        username: email.into(),
        imap_host: test_host(),
        imap_port: IMAP_PORT,
        imap_security: Security::None,
        smtp_host: test_host(),
        smtp_port: SMTP_PORT,
        smtp_security: Security::None,
        smtp_auth: SmtpAuth::SameAsIncoming,
        smtp_username: String::new(),
        accept_invalid_certs: false,
        color: None,
    }
}

impl Fixture {
    /// Adds the account and waits for its first sync to finish.
    async fn account(&self, email: &str) -> Account {
        let (account, new_mail) = self.account_within(input(email), 20).await;
        assert!(!new_mail, "the first sync of an account never announces new mail");
        account
    }
}

// ------------------------------------------------------------ raw IMAP side

async fn raw(email: &str) -> Raw {
    GM.login(email).await
}

async fn raw_folders(email: &str) -> HashSet<String> {
    GM.folders(email).await
}

async fn raw_create(email: &str, path: &str) {
    GM.create(email, path).await
}

async fn raw_delete(email: &str, path: &str) {
    GM.delete(email, path).await
}

/// Puts a message straight into a folder on the server.
async fn raw_append(email: &str, path: &str, subject: &str, body: &str) -> String {
    GM.append(email, path, subject, body).await
}

/// Subjects in a server folder, with their \Seen flag.
async fn raw_subjects(email: &str, path: &str) -> Vec<(String, bool)> {
    GM.subjects(email, path).await
}

/// Delivers a message over SMTP (as another sender would).
async fn smtp_deliver(to: &str, subject: &str, body: &str) {
    use lettre::AsyncTransport;
    let (_, bytes) = mail("bob@example.com", to, subject, body);
    let t = lettre::AsyncSmtpTransport::<lettre::Tokio1Executor>::builder_dangerous(test_host())
        .port(SMTP_PORT)
        .build();
    let env = lettre::address::Envelope::new(
        Some("bob@example.com".parse().unwrap()),
        vec![to.parse().unwrap()],
    )
    .unwrap();
    t.send_raw(&env, &bytes).await.unwrap();
}

// -------------------------------------------------------------------- tests

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn add_account_bad_host_saves_nothing() {
    if !enabled() {
        return;
    }
    let fx = fixture();
    let mut bad = input(&user("bad"));
    bad.imap_host = "no-such-host.invalid".into();
    let err = fx.engine.add_account(bad, "pw".into()).await.unwrap_err().to_string();
    assert!(err.starts_with("Couldn't reach no-such-host.invalid:3143"), "{err}");

    let mut closed = input(&user("bad"));
    closed.imap_port = 1;
    let err = fx.engine.add_account(closed, "pw".into()).await.unwrap_err().to_string();
    assert!(err.starts_with(&format!("Couldn't reach {}:1", test_host())), "{err}");

    let mut bad_smtp = input(&user("bad"));
    bad_smtp.smtp_port = 1;
    let err = fx.engine.add_account(bad_smtp, "pw".into()).await.unwrap_err().to_string();
    assert!(err.starts_with(&format!("Couldn't reach {}:1", test_host())), "{err}");

    assert!(fx.with(|s| s.list_accounts().unwrap()).is_empty());
    assert!(fx.secrets.account_ids().is_empty());

    // A good one works, and test_account on its own does too.
    let good = user("good");
    fx.engine.test_account(&input(&good), "pw").await.unwrap();
    let a = fx.engine.add_account(input(&good), "pw".into()).await.unwrap();
    assert_eq!(fx.secrets.account_ids(), vec![a.id]);
    fx.engine.remove_account(a.id).await.unwrap();
    assert!(fx.secrets.account_ids().is_empty());
    assert!(fx.with(|s| s.list_accounts().unwrap()).is_empty());
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn send_to_self_arrives_in_inbox_and_sent() {
    if !enabled() {
        return;
    }
    let fx = fixture();
    let me = user("send");
    let a = fx.account(&me).await;
    assert!(fx.role(a.id, FolderRole::Inbox).is_some());
    assert!(fx.role(a.id, FolderRole::Sent).is_none(), "GreenMail starts with INBOX only");

    fx.engine
        .send(Draft {
            account_id: a.id,
            to: vec![Address { name: Some("Me".into()), email: me.clone() }],
            subject: "Hello from OtherLook".into(),
            body_html: "<p>The <b>body</b> text</p>".into(),
            body_text: "The body text".into(),
            ..Default::default()
        })
        .await
        .unwrap();

    let inbox = fx.role(a.id, FolderRole::Inbox).unwrap();
    wait_until(15, "sent mail in INBOX", || !fx.messages(inbox.id).is_empty()).await;
    let msgs = fx.messages(inbox.id);
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0].subject, "Hello from OtherLook");
    assert_eq!(msgs[0].from_email, me);
    let detail = fx.with(|s| s.get_message(msgs[0].id).unwrap());
    assert!(detail.body_text.contains("The body text"), "{}", detail.body_text);
    assert!(detail.body_html.unwrap_or_default().contains("<b>body</b>"));

    // A Sent folder was created on the server and holds a read copy.
    let sent = fx.role(a.id, FolderRole::Sent).expect("Sent folder");
    assert_eq!(sent.path, "Sent");
    assert!(raw_folders(&me).await.contains("Sent"));
    assert_eq!(raw_subjects(&me, "Sent").await, vec![("Hello from OtherLook".to_string(), true)]);
    wait_until(15, "Sent copy synced", || fx.messages(sent.id).len() == 1).await;
    assert!(fx.messages(sent.id)[0].is_read);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn mark_read_and_flag_replay_to_server() {
    if !enabled() {
        return;
    }
    let fx = fixture();
    let me = user("read");
    raw_append(&me, "INBOX", "Unread one", "x").await;
    let a = fx.account(&me).await;
    let inbox = fx.role(a.id, FolderRole::Inbox).unwrap();
    let msgs = fx.messages(inbox.id);
    assert_eq!(msgs.len(), 1);
    assert!(!msgs[0].is_read);

    fx.with(|s| ops::mark_read(s, &[msgs[0].id], true).unwrap());
    fx.with(|s| ops::set_flagged(s, &[msgs[0].id], true).unwrap());
    fx.engine.sync_now(Some(a.id));
    wait_server(10, "\\Seen on the server", || async {
        raw_subjects(&me, "INBOX").await == vec![("Unread one".to_string(), true)]
    })
    .await;
    wait_until(10, "queue drained", || fx.with(|s| s.pending_actions().unwrap().is_empty())).await;
    let mut s = raw(&me).await;
    s.select("INBOX").await.unwrap();
    assert_eq!(s.uid_search("FLAGGED").await.unwrap().len(), 1);
    let _ = s.logout().await;

    // A full sync afterwards keeps the local state.
    fx.sync(a.id).await;
    let m = &fx.messages(inbox.id)[0];
    assert!(m.is_read && m.is_flagged);

    // Changes made on the server by another client come down.
    let mut s = raw(&me).await;
    s.select("INBOX").await.unwrap();
    let _: Vec<_> = s.uid_store("1:*", "-FLAGS (\\Seen \\Flagged)").await.unwrap().try_collect().await.unwrap();
    let _ = s.logout().await;
    fx.sync(a.id).await;
    let m = &fx.messages(inbox.id)[0];
    assert!(!m.is_read && !m.is_flagged);
}

async fn move_to_new_folder(disabled: &[&str]) {
    let fx = fixture();
    fx.engine.set_disabled_capabilities(disabled);
    let me = user("move");
    raw_append(&me, "INBOX", "Receipt 1", "paid").await;
    raw_append(&me, "INBOX", "Keep me", "stay").await;
    raw_create(&me, "Receipts").await;
    let a = fx.account(&me).await;
    let inbox = fx.role(a.id, FolderRole::Inbox).unwrap();
    let receipts = fx.folder(a.id, "Receipts").expect("Receipts listed");
    let receipt = fx.messages(inbox.id).into_iter().find(|m| m.subject == "Receipt 1").unwrap();

    fx.with(|s| ops::move_messages(s, &[receipt.id], receipts.id).unwrap());
    assert_eq!(fx.messages(receipts.id).len(), 1);
    fx.engine.sync_now(Some(a.id));
    wait_server(10, "moved on the server", || async {
        raw_subjects(&me, "Receipts").await.len() == 1 && raw_subjects(&me, "INBOX").await.len() == 1
    })
    .await;
    assert_eq!(raw_subjects(&me, "INBOX").await[0].0, "Keep me");
    // Adopted: the same local row now has the server uid; no duplicate anywhere.
    wait_until(10, "moved message adopted", || {
        fx.with(|s| s.folder_uids(receipts.id).unwrap().len() == 1)
    })
    .await;
    fx.sync(a.id).await;
    let in_receipts = fx.messages(receipts.id);
    assert_eq!(in_receipts.len(), 1);
    assert_eq!(in_receipts[0].id, receipt.id);
    let in_inbox = fx.messages(inbox.id);
    assert_eq!(in_inbox.len(), 1);
    assert_eq!(in_inbox[0].subject, "Keep me");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn move_to_another_account_uploads_then_deletes_the_original() {
    if !enabled() {
        return;
    }
    let fx = fixture();
    let me = user("xfrom");
    let other = user("xto");
    raw_append(&me, "INBOX", "Sample move", "sample body").await;
    raw_append(&me, "INBOX", "Keep me", "stay").await;
    raw_create(&other, "Projects").await;
    let a = fx.account(&me).await;
    let b = fx.account(&other).await;
    let inbox = fx.role(a.id, FolderRole::Inbox).unwrap();
    let projects = fx.folder(b.id, "Projects").expect("Projects listed");
    let m = fx.messages(inbox.id).into_iter().find(|m| m.subject == "Sample move").unwrap();
    fx.with(|s| ops::set_flagged(s, &[m.id], true).unwrap());

    fx.with(|s| ops::move_messages(s, &[m.id], projects.id).unwrap());
    let moved = fx.messages(projects.id);
    assert_eq!(moved.len(), 1);
    assert_eq!(moved[0].account_id, b.id);
    fx.engine.sync_now(None);
    wait_server(20, "copied to the other account, then gone from the first", || async {
        raw_count(&other, "Projects", "Sample move").await == 1 && raw_count(&me, "INBOX", "Sample move").await == 0
    })
    .await;
    assert_eq!(raw_subjects(&me, "INBOX").await, vec![("Keep me".to_string(), false)]);
    let flags = raw_flags(&other, "Projects").await;
    assert!(flags[0].1.iter().any(|f| f.contains("Flagged")), "flags kept: {flags:?}");
    wait_until(10, "queue drained", || fx.with(|s| s.pending_actions().unwrap().is_empty())).await;

    // Both accounts again: one copy, the same local row, adopted with its new uid.
    fx.sync(a.id).await;
    fx.sync(b.id).await;
    let in_projects = fx.messages(projects.id);
    assert_eq!(in_projects.len(), 1);
    assert_eq!(in_projects[0].id, m.id);
    assert!(in_projects[0].is_flagged);
    assert_eq!(fx.with(|s| s.folder_uids(projects.id).unwrap().len()), 1);
    let left: Vec<String> = fx.messages(inbox.id).into_iter().map(|m| m.subject).collect();
    assert_eq!(left, vec!["Keep me".to_string()]);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn move_replays_with_uid_move() {
    if !enabled() {
        return;
    }
    move_to_new_folder(&[]).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn move_replays_with_copy_and_expunge_fallback() {
    if !enabled() {
        return;
    }
    move_to_new_folder(&["MOVE"]).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn move_replays_without_move_or_uidplus() {
    if !enabled() {
        return;
    }
    move_to_new_folder(&["MOVE", "UIDPLUS"]).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn move_then_move_again_before_sync_targets_by_message_id() {
    if !enabled() {
        return;
    }
    let fx = fixture();
    let me = user("twice");
    raw_append(&me, "INBOX", "Wanderer", "x").await;
    raw_create(&me, "A").await;
    raw_create(&me, "B").await;
    let a = fx.account(&me).await;
    let inbox = fx.role(a.id, FolderRole::Inbox).unwrap();
    let fa = fx.folder(a.id, "A").unwrap();
    let fb = fx.folder(a.id, "B").unwrap();
    let m = fx.messages(inbox.id)[0].clone();
    // Two moves queued before the engine replays anything (second targets by Message-ID).
    fx.with(|s| {
        ops::move_messages(s, &[m.id], fa.id).unwrap();
        ops::move_messages(s, &[m.id], fb.id).unwrap();
    });
    fx.engine.sync_now(Some(a.id));
    wait_server(10, "message in B", || async { raw_subjects(&me, "B").await.len() == 1 }).await;
    assert!(raw_subjects(&me, "A").await.is_empty());
    assert!(raw_subjects(&me, "INBOX").await.is_empty());
    fx.sync(a.id).await;
    assert!(fx.messages(fa.id).is_empty());
    assert!(fx.messages(inbox.id).is_empty());
    let in_b = fx.messages(fb.id);
    assert_eq!(in_b.len(), 1);
    assert_eq!(in_b[0].id, m.id);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn delete_then_undo_restores_the_message() {
    if !enabled() {
        return;
    }
    // Undo in the app moves a deleted message back from Trash: same message, same folder.
    let fx = fixture();
    let me = user("undo");
    raw_append(&me, "INBOX", "Oops", "x").await;
    raw_create(&me, "Trash").await;
    let a = fx.account(&me).await;
    let inbox = fx.role(a.id, FolderRole::Inbox).unwrap();
    let m = fx.messages(inbox.id)[0].clone();
    fx.with(|s| ops::delete_messages(s, &[m.id]).unwrap());
    fx.engine.sync_now(Some(a.id));
    wait_server(10, "in server Trash", || async { raw_subjects(&me, "Trash").await.len() == 1 }).await;
    fx.sync(a.id).await;

    fx.with(|s| ops::move_messages(s, &[m.id], inbox.id).unwrap());
    fx.engine.sync_now(Some(a.id));
    wait_server(10, "back in server INBOX", || async {
        raw_subjects(&me, "INBOX").await.iter().any(|(subject, _)| subject == "Oops")
    })
    .await;
    assert!(raw_subjects(&me, "Trash").await.is_empty());
    fx.sync(a.id).await;
    let back = fx.messages(inbox.id);
    assert_eq!(back.len(), 1);
    assert_eq!(back[0].id, m.id);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn delete_moves_to_trash_or_expunges_without_one() {
    if !enabled() {
        return;
    }
    // With a Trash folder on the server.
    let fx = fixture();
    let me = user("trash");
    raw_append(&me, "INBOX", "Bin me", "x").await;
    raw_create(&me, "Trash").await;
    let a = fx.account(&me).await;
    let inbox = fx.role(a.id, FolderRole::Inbox).unwrap();
    let trash = fx.role(a.id, FolderRole::Trash).expect("Trash detected by name");
    let m = fx.messages(inbox.id)[0].clone();
    fx.with(|s| ops::delete_messages(s, &[m.id]).unwrap());
    fx.engine.sync_now(Some(a.id));
    wait_server(10, "in server Trash", || async { raw_subjects(&me, "Trash").await.len() == 1 }).await;
    assert!(raw_subjects(&me, "INBOX").await.is_empty());
    fx.sync(a.id).await;
    assert_eq!(fx.messages(trash.id).len(), 1);

    // Deleting from Trash removes it for good.
    let m = fx.messages(trash.id)[0].clone();
    fx.with(|s| ops::delete_messages(s, &[m.id]).unwrap());
    fx.engine.sync_now(Some(a.id));
    wait_server(10, "gone from Trash", || async { raw_subjects(&me, "Trash").await.is_empty() }).await;

    // Without a Trash folder: one is made, here and on the server, rather than the delete
    // being silently permanent.
    let fx = fixture();
    let me = user("notrash");
    raw_append(&me, "INBOX", "Binned", "x").await;
    raw_append(&me, "INBOX", "Stays", "x").await;
    let a = fx.account(&me).await;
    assert!(fx.role(a.id, FolderRole::Trash).is_none());
    let inbox = fx.role(a.id, FolderRole::Inbox).unwrap();
    let m = fx.messages(inbox.id).into_iter().find(|m| m.subject == "Binned").unwrap();
    fx.with(|s| ops::delete_messages(s, &[m.id]).unwrap());
    let trash = fx.role(a.id, FolderRole::Trash).expect("local Trash");
    assert_eq!(trash.path, "Trash");
    fx.engine.sync_now(Some(a.id));
    wait_server(10, "in the new server Trash", || async {
        raw_subjects(&me, "Trash").await == vec![("Binned".to_string(), false)]
    })
    .await;
    assert_eq!(raw_subjects(&me, "INBOX").await, vec![("Stays".to_string(), false)]);
    fx.sync(a.id).await;
    let after = fx.role(a.id, FolderRole::Trash).unwrap();
    assert_eq!(after.id, trash.id, "the local Trash survived the sync");
    assert_eq!(fx.messages(trash.id).len(), 1);
    assert_eq!(fx.messages(trash.id)[0].id, m.id);

    // And deleting from there is for good.
    fx.with(|s| ops::delete_messages(s, &[m.id]).unwrap());
    fx.engine.sync_now(Some(a.id));
    wait_server(10, "gone from the new Trash", || async { raw_subjects(&me, "Trash").await.is_empty() }).await;
    assert_eq!(raw_folders(&me).await, HashSet::from(["INBOX".to_string(), "Trash".to_string()]));
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn archive_creates_archive_folder_on_server() {
    if !enabled() {
        return;
    }
    let fx = fixture();
    let me = user("archive");
    raw_append(&me, "INBOX", "Old news", "x").await;
    let a = fx.account(&me).await;
    let inbox = fx.role(a.id, FolderRole::Inbox).unwrap();
    let m = fx.messages(inbox.id)[0].clone();
    fx.with(|s| ops::archive_messages(s, &[m.id]).unwrap());
    let archive = fx.role(a.id, FolderRole::Archive).expect("local Archive");
    assert_eq!(archive.path, "Archive");
    fx.engine.sync_now(Some(a.id));
    wait_server(10, "Archive on the server", || async {
        raw_subjects(&me, "Archive").await.len() == 1
    })
    .await;
    assert!(raw_subjects(&me, "INBOX").await.is_empty());
    fx.sync(a.id).await;
    // The local folder survived the sync (not deleted as "absent") and kept its message.
    let archive2 = fx.role(a.id, FolderRole::Archive).unwrap();
    assert_eq!(archive2.id, archive.id);
    let msgs = fx.messages(archive.id);
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0].id, m.id);
    assert!(fx.with(|s| s.folder_uids(archive.id).unwrap()).len() == 1);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn action_queued_by_another_process_is_replayed() {
    if !enabled() {
        return;
    }
    let fx = fixture();
    let me = user("mcp");
    raw_append(&me, "INBOX", "From Claude", "x").await;
    let a = fx.account(&me).await;
    let inbox = fx.role(a.id, FolderRole::Inbox).unwrap();
    let id = fx.messages(inbox.id)[0].id;

    // Like the MCP server: its own connection to the same file, no call into the engine.
    let other = Store::open(&fx.db).unwrap();
    ops::mark_read(&other, &[id], true).unwrap();
    drop(other);
    let started = Instant::now();
    wait_server(10, "\\Seen on the server", || async {
        raw_subjects(&me, "INBOX").await == vec![("From Claude".to_string(), true)]
    })
    .await;
    eprintln!("replayed after {:?}", started.elapsed());
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn folder_queued_by_another_process_is_created_on_the_server() {
    if !enabled() {
        return;
    }
    let fx = fixture();
    let me = user("mcpfolder");
    raw_append(&me, "INBOX", "Sample receipt", "x").await;
    let a = fx.account(&me).await;
    let inbox = fx.role(a.id, FolderRole::Inbox).unwrap();
    let id = fx.messages(inbox.id)[0].id;

    // Like the MCP server: no connection, so the folder is made locally and queued; a move
    // into it straight away is queued behind it.
    let other = Store::open(&fx.db).unwrap();
    let made = ops::create_folder(&other, a.id, None, "Reçus").unwrap();
    assert_eq!(made.path, "Re&AOc-us");
    assert_eq!(made.name, "Reçus");
    ops::move_messages(&other, &[id], made.id).unwrap();
    // And one left empty: only its own queued action creates it.
    let empty = ops::create_folder(&other, a.id, None, "Sample Folder").unwrap();
    drop(other);

    fx.engine.sync_now(Some(a.id));
    wait_server(10, "Re&AOc-us created with the message in it", || async {
        raw_subjects(&me, "Re&AOc-us").await.len() == 1
    })
    .await;
    wait_server(10, "Sample Folder created", || async { raw_folders(&me).await.contains("Sample Folder") }).await;
    assert_eq!(raw_folders(&me).await, set(&["INBOX", "Re&AOc-us", "Sample Folder"]));
    fx.sync(a.id).await;
    assert_eq!(fx.folder(a.id, "Sample Folder").map(|f| f.id), Some(empty.id));
    let after = fx.folder(a.id, "Re&AOc-us").expect("still listed locally");
    assert_eq!(after.id, made.id, "the same local folder, not a second one");
    assert_eq!(fx.messages(after.id).len(), 1);
    assert!(fx.with(|s| s.pending_actions().unwrap()).is_empty());
}

/// GreenMail's UIDVALIDITY is the folder's creation time in seconds, so a folder deleted
/// and made again within the same second keeps it (a quick client, as from a Linux
/// container, manages that). Waits long enough for the new one to get a new value.
async fn new_uidvalidity_second() {
    tokio::time::sleep(Duration::from_millis(1100)).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn uidvalidity_reset_clears_and_refetches() {
    if !enabled() {
        return;
    }
    let fx = fixture();
    let me = user("uidv");
    raw_create(&me, "Box").await;
    raw_append(&me, "Box", "First life", "x").await;
    let a = fx.account(&me).await;
    let boxf = fx.folder(a.id, "Box").unwrap();
    let before = fx.messages(boxf.id);
    assert_eq!(before.len(), 1);
    assert_eq!(before[0].subject, "First life");
    let v1 = fx.with(|s| s.folder_sync_state(boxf.id).unwrap().uidvalidity);

    new_uidvalidity_second().await;
    raw_delete(&me, "Box").await;
    raw_create(&me, "Box").await;
    raw_append(&me, "Box", "Second life", "y").await;
    let mut s = raw(&me).await;
    let mb = s.select("Box").await.unwrap();
    let _ = s.logout().await;
    assert_ne!(mb.uid_validity, v1, "GreenMail should give the new folder a new UIDVALIDITY");

    fx.sync(a.id).await;
    let boxf = fx.folder(a.id, "Box").expect("still there");
    let after = fx.messages(boxf.id);
    assert_eq!(after.len(), 1, "{after:?}");
    assert_eq!(after[0].subject, "Second life");
    assert_eq!(fx.with(|s| s.folder_sync_state(boxf.id).unwrap().uidvalidity), mb.uid_validity);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn uidvalidity_reset_with_same_folder_id() {
    if !enabled() {
        return;
    }
    // Same as above but the folder is recreated between two syncs while the local row stays,
    // and a message with the same uid but different content takes its place.
    let fx = fixture();
    let me = user("uidv2");
    raw_create(&me, "Box").await;
    raw_append(&me, "Box", "Old A", "x").await;
    raw_append(&me, "Box", "Old B", "x").await;
    let a = fx.account(&me).await;
    let boxf = fx.folder(a.id, "Box").unwrap();
    assert_eq!(fx.messages(boxf.id).len(), 2);
    new_uidvalidity_second().await;
    raw_delete(&me, "Box").await;
    raw_create(&me, "Box").await;
    raw_append(&me, "Box", "New A", "x").await;
    fx.sync(a.id).await;
    let boxf2 = fx.folder(a.id, "Box").unwrap();
    let subjects: Vec<String> = fx.messages(boxf2.id).into_iter().map(|m| m.subject).collect();
    assert_eq!(subjects, vec!["New A".to_string()]);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn draft_appends_then_send_expunges_it() {
    if !enabled() {
        return;
    }
    let fx = fixture();
    let me = user("draft");
    let a = fx.account(&me).await;

    let draft = Draft {
        account_id: a.id,
        to: vec![Address { name: None, email: me.clone() }],
        subject: "Half written".into(),
        body_html: "<p>draft</p>".into(),
        body_text: "draft".into(),
        ..Default::default()
    };
    let from = Address { name: Some("Test User".into()), email: me.clone() };
    let raw_draft = mime::build(&draft, &from, &[]).unwrap();
    fx.with(|s| ops::queue_draft(s, a.id, raw_draft).unwrap());
    fx.engine.sync_now(Some(a.id));
    wait_server(10, "draft on the server", || async { raw_subjects(&me, "Drafts").await.len() == 1 }).await;
    wait_until(10, "draft synced", || {
        fx.role(a.id, FolderRole::Drafts).is_some_and(|d| fx.messages(d.id).len() == 1)
    })
    .await;
    let drafts = fx.role(a.id, FolderRole::Drafts).unwrap();
    assert_eq!(drafts.path, "Drafts");
    let local_draft = fx.messages(drafts.id)[0].clone();
    assert!(local_draft.is_draft);
    assert!(local_draft.is_read);

    fx.engine
        .send(Draft { subject: "Finished".into(), draft_message_id: Some(local_draft.id), ..draft })
        .await
        .unwrap();
    assert!(fx.messages(drafts.id).is_empty(), "draft removed locally at once");
    wait_server(10, "draft expunged on the server", || async { raw_subjects(&me, "Drafts").await.is_empty() })
        .await;
    assert!(!raw_folders(&me).await.contains("Trash"), "drafts are expunged, not trashed");
    let inbox = fx.role(a.id, FolderRole::Inbox).unwrap();
    wait_until(15, "sent mail arrives", || fx.messages(inbox.id).iter().any(|m| m.subject == "Finished")).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn idle_delivers_new_mail_without_sync_now() {
    if !enabled() {
        return;
    }
    let fx = fixture();
    let me = user("idle");
    let mark = log_mark();
    let a = fx.account(&me).await;
    let inbox = fx.role(a.id, FolderRole::Inbox).unwrap();
    assert!(fx.messages(inbox.id).is_empty());
    // The IDLE connection is up (it can be slower than the first sync).
    wait_until(30, "IDLE listening", || !log_since(mark, ": listening").is_empty()).await;
    let mut events = fx.engine.subscribe();
    let started = Instant::now();
    smtp_deliver(&me, "Pushed to you", "via IDLE").await;
    let ev = wait_event(&mut events, 10, |e| matches!(e, EngineEvent::NewMail { .. })).await;
    eprintln!("IDLE delivery after {:?}", started.elapsed());
    match ev {
        EngineEvent::NewMail { account_id, count, latest_subject, latest_from, .. } => {
            assert_eq!(account_id, a.id);
            assert_eq!(count, 1);
            assert_eq!(latest_subject, "Pushed to you");
            assert_eq!(latest_from, "Alice Example");
        }
        _ => unreachable!(),
    }
    assert_eq!(fx.messages(inbox.id).len(), 1);
}

/// Android's background check: the engine isn't started; each check syncs INBOX on a
/// connection of its own and raises NewMail with the newest message's id.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn background_check_finds_new_mail_without_starting() {
    if !enabled() {
        return;
    }
    let fx = fixture();
    let me = user("background");
    raw_append(&me, "INBOX", "Already there", "x").await;
    let a = fx.engine.add_account(input(&me), "secret".into()).await.unwrap();
    let mut events = fx.engine.subscribe();
    let drain = |events: &mut tokio::sync::broadcast::Receiver<EngineEvent>| {
        let mut out = Vec::new();
        while let Ok(e) = events.try_recv() {
            out.push(e);
        }
        out
    };

    // The first check is the Inbox's first sync: nothing there counts as new.
    assert_eq!(fx.engine.check_inboxes(Duration::from_secs(20)).await, vec![(a.id, Ok(()))]);
    let inbox = fx.role(a.id, FolderRole::Inbox).unwrap();
    assert_eq!(fx.messages(inbox.id).len(), 1);
    assert!(!drain(&mut events).iter().any(|e| matches!(e, EngineEvent::NewMail { .. })));

    smtp_deliver(&me, "Sample background check", "Nothing important.").await;
    assert_eq!(fx.engine.check_inboxes(Duration::from_secs(20)).await, vec![(a.id, Ok(()))]);
    let arrived = fx.messages(inbox.id).into_iter().find(|m| m.subject == "Sample background check").expect("synced");
    let new_mail: Vec<EngineEvent> =
        drain(&mut events).into_iter().filter(|e| matches!(e, EngineEvent::NewMail { .. })).collect();
    match new_mail.as_slice() {
        [EngineEvent::NewMail { account_id, count, latest_subject, latest_id, .. }] => {
            assert_eq!(*account_id, a.id);
            assert_eq!(*count, 1);
            assert_eq!(latest_subject, "Sample background check");
            assert_eq!(*latest_id, arrived.id);
        }
        other => panic!("expected one NewMail, got {other:?}"),
    }

    // A server that refuses sign-in is left out until the app clears it.
    fx.with(|s| s.set_setting(&format!("{BACKGROUND_PAUSED_PREFIX}{}", a.id), "refused").unwrap());
    let outcomes = fx.engine.check_inboxes(Duration::from_secs(20)).await;
    assert!(outcomes[0].1.is_err(), "{outcomes:?}");
    fx.engine.clear_background_pauses().unwrap();
    assert_eq!(fx.engine.check_inboxes(Duration::from_secs(20)).await, vec![(a.id, Ok(()))]);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn delete_rule_applies_to_new_mail() {
    if !enabled() {
        return;
    }
    let fx = fixture();
    let me = user("rule");
    raw_append(&me, "INBOX", "Spammy 1", "x").await;
    raw_create(&me, "Trash").await;
    let a = fx.account(&me).await;
    let inbox = fx.role(a.id, FolderRole::Inbox).unwrap();
    fx.with(|s| ops::delete_from_sender(s, inbox.id, "alice@example.com", true).unwrap());
    fx.sync(a.id).await;
    wait_server(30, "first one trashed", || async { raw_subjects(&me, "Trash").await.len() == 1 }).await;

    raw_append(&me, "INBOX", "Spammy 2", "x").await;
    fx.sync(a.id).await;
    wait_server(30, "rule trashed the new one", || async {
        raw_subjects(&me, "Trash").await.len() == 2 && raw_subjects(&me, "INBOX").await.is_empty()
    })
    .await;
    fx.sync(a.id).await;
    assert!(fx.messages(inbox.id).is_empty());

    // Moving one back out of Trash is the user overruling the rule, not new mail: it stays.
    let trash = fx.role(a.id, FolderRole::Trash).unwrap();
    let back = fx.messages(trash.id).into_iter().find(|m| m.subject == "Spammy 2").unwrap();
    fx.with(|s| ops::move_messages(s, &[back.id], inbox.id).unwrap());
    fx.engine.sync_now(Some(a.id));
    wait_server(30, "back in INBOX", || async {
        raw_subjects(&me, "INBOX").await == vec![("Spammy 2".to_string(), false)]
    })
    .await;
    fx.sync(a.id).await;
    fx.sync(a.id).await;
    assert_eq!(raw_subjects(&me, "INBOX").await, vec![("Spammy 2".to_string(), false)]);
    assert_eq!(raw_subjects(&me, "Trash").await, vec![("Spammy 1".to_string(), false)]);
    let in_inbox = fx.messages(inbox.id);
    assert_eq!(in_inbox.len(), 1);
    assert_eq!(in_inbox[0].id, back.id);
    assert!(fx.with(|s| s.pending_actions().unwrap()).is_empty());
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn poll_fallback_without_idle_still_syncs_on_demand() {
    if !enabled() {
        return;
    }
    let fx = fixture();
    fx.engine.set_disabled_capabilities(&["IDLE", "MOVE", "UIDPLUS"]);
    let me = user("noidle");
    let a = fx.account(&me).await;
    raw_append(&me, "INBOX", "Polled", "x").await;
    fx.sync(a.id).await;
    let inbox = fx.role(a.id, FolderRole::Inbox).unwrap();
    assert_eq!(fx.messages(inbox.id).len(), 1);
    // An attachment request reads the stored raw message.
    let id = fx.messages(inbox.id)[0].id;
    assert!(fx.engine.attachment(id, 0).await.is_err());
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn refused_action_gives_up_after_five_attempts_and_server_wins() {
    if !enabled() {
        return;
    }
    let fx = fixture();
    let me = user("fail");
    raw_append(&me, "INBOX", "Stuck", "x").await;
    let a = fx.account(&me).await;
    let inbox = fx.role(a.id, FolderRole::Inbox).unwrap();
    let m = fx.messages(inbox.id)[0].clone();
    // A local folder the server refuses to create (GreenMail says NO to CREATE "").
    let broken = fx.with(|s| s.upsert_folder(a.id, "", "Broken", Some("."), None).unwrap());
    let mut events = fx.engine.subscribe();
    fx.with(|s| {
        ops::move_messages(s, &[m.id], broken).unwrap();
        // Four earlier attempts already failed.
        let (id, _, _) = s.pending_actions().unwrap()[0].clone();
        for _ in 0..4 {
            s.retry_action(id, "earlier failure").unwrap();
        }
    });
    assert!(fx.messages(inbox.id).is_empty());
    fx.engine.sync_now(Some(a.id));
    let ev = wait_event(&mut events, 15, |e| matches!(e, EngineEvent::ActionFailed { .. })).await;
    let EngineEvent::ActionFailed { account_id, message } = ev else { unreachable!() };
    assert_eq!(account_id, a.id);
    assert!(message.starts_with("Couldn't move 1 message to"), "{message}");
    assert!(fx.with(|s| s.pending_actions().unwrap()).is_empty());

    // Server state wins: the message is back in INBOX (once), the broken folder is gone.
    fx.sync(a.id).await;
    let back = fx.messages(inbox.id);
    assert_eq!(back.len(), 1, "{back:?}");
    assert_eq!(back[0].subject, "Stuck");
    assert!(fx.folder(a.id, "").is_none());
    assert_eq!(raw_subjects(&me, "INBOX").await, vec![("Stuck".to_string(), false)]);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn engine_started_outside_a_runtime_uses_its_own() {
    if !enabled() {
        return;
    }
    let me = user("rt");
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("otherlook.db");
    // Create and start the engine on a plain thread, as a GUI main thread would.
    let (engine, account_id) = std::thread::spawn({
        let me = me.clone();
        move || {
            let engine = Engine::new(&db, Arc::new(MemorySecrets::new())).unwrap();
            let rt = tokio::runtime::Runtime::new().unwrap();
            let account = rt.block_on(engine.add_account(input(&me), "pw".into())).unwrap();
            drop(rt);
            engine.start();
            (engine, account.id)
        }
    })
    .join()
    .unwrap();
    raw_append(&me, "INBOX", "Own runtime", "x").await;
    let store = engine.store();
    wait_until(15, "synced by the engine's own runtime", || {
        let s = store.lock().unwrap();
        s.folder_by_role(account_id, FolderRole::Inbox)
            .unwrap()
            .is_some_and(|f| f.total == 1)
    })
    .await;
    // Dropping it from inside an async context must not panic.
    drop(engine);
}

// --------------------------------------------------------------------- TLS

const IMAPS_PORT: u16 = 3993;
const SMTPS_PORT: u16 = 3465;

fn tls_input(email: &str, accept_invalid_certs: bool) -> AccountInput {
    AccountInput {
        imap_port: IMAPS_PORT,
        imap_security: Security::Tls,
        smtp_port: SMTPS_PORT,
        smtp_security: Security::Tls,
        accept_invalid_certs,
        ..input(email)
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn tls_with_self_signed_cert_accepted_syncs_and_sends() {
    if !enabled() {
        return;
    }
    let fx = fixture();
    let me = user("tls");
    raw_append(&me, "INBOX", "Waiting over TLS", "x").await;
    fx.engine.test_account(&tls_input(&me, true), "secret").await.unwrap();
    let a = fx.account_with(tls_input(&me, true)).await;
    assert_eq!(a.imap_security, Security::Tls);
    assert!(a.accept_invalid_certs);
    let inbox = fx.role(a.id, FolderRole::Inbox).unwrap();
    let msgs = fx.messages(inbox.id);
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0].subject, "Waiting over TLS");

    fx.engine
        .send(Draft {
            account_id: a.id,
            to: vec![Address { name: None, email: me.clone() }],
            subject: "Sent over SMTPS".into(),
            body_html: "<p>secure</p>".into(),
            body_text: "secure".into(),
            ..Default::default()
        })
        .await
        .unwrap();
    wait_until(15, "TLS-sent mail in INBOX", || {
        fx.messages(inbox.id).iter().any(|m| m.subject == "Sent over SMTPS")
    })
    .await;
    assert_eq!(raw_subjects(&me, "Sent").await, vec![("Sent over SMTPS".to_string(), true)]);
    // And a change made locally replays over the TLS connection.
    let id = fx.messages(inbox.id).into_iter().find(|m| m.subject == "Waiting over TLS").unwrap().id;
    fx.with(|s| ops::mark_read(s, &[id], true).unwrap());
    fx.engine.sync_now(Some(a.id));
    wait_server(10, "\\Seen over TLS", || async {
        raw_subjects(&me, "INBOX").await.iter().any(|(s, seen)| s == "Waiting over TLS" && *seen)
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn tls_with_untrusted_cert_is_refused_and_saves_nothing() {
    if !enabled() {
        return;
    }
    let fx = fixture();
    let me = user("tlsbad");
    let err = fx.engine.add_account(tls_input(&me, false), "pw".into()).await.unwrap_err().to_string();
    eprintln!("IMAP: {err}");
    assert!(err.contains("certificate isn't trusted"), "{err}");
    assert!(err.contains(&test_host()), "{err}");
    assert!(fx.with(|s| s.list_accounts().unwrap()).is_empty());
    assert!(fx.secrets.account_ids().is_empty());

    // SMTP alone (IMAP over trusted plain text, SMTP over untrusted TLS).
    let mut smtp_only = tls_input(&me, false);
    smtp_only.imap_port = IMAP_PORT;
    smtp_only.imap_security = Security::None;
    let err = fx.engine.add_account(smtp_only, "pw".into()).await.unwrap_err().to_string();
    eprintln!("SMTP: {err}");
    assert!(err.contains("certificate isn't trusted"), "{err}");
    assert!(fx.with(|s| s.list_accounts().unwrap()).is_empty());
    assert!(fx.secrets.account_ids().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn starttls_against_server_without_it_fails_cleanly() {
    if !enabled() {
        return;
    }
    // GreenMail 2.1.15 (the pinned image) doesn't advertise STARTTLS on its plain ports (IMAP CAPABILITY has no
    // STARTTLS, SMTP EHLO neither), so the best we can check is that asking for it gives a
    // clear error and saves nothing, rather than silently falling back to plain text.
    let fx = fixture();
    let me = user("starttls");
    let mut imap = input(&me);
    imap.imap_security = Security::StartTls;
    imap.accept_invalid_certs = true;
    let err = fx.engine.add_account(imap, "pw".into()).await.unwrap_err().to_string();
    eprintln!("IMAP: {err}");
    assert!(err.contains("doesn't support STARTTLS"), "{err}");

    let mut smtp = input(&me);
    smtp.smtp_security = Security::StartTls;
    smtp.accept_invalid_certs = true;
    let err = fx.engine.add_account(smtp, "pw".into()).await.unwrap_err().to_string();
    eprintln!("SMTP: {err}");
    assert!(err.contains("doesn't support STARTTLS"), "{err}");

    assert!(fx.with(|s| s.list_accounts().unwrap()).is_empty());
    assert!(fx.secrets.account_ids().is_empty());
}

// ------------------------------------------------------------ folder management

fn local_paths(fx: &Fixture, account_id: i64) -> HashSet<String> {
    fx.with(|s| s.list_folders(Some(account_id)).unwrap()).into_iter().map(|f| f.path).collect()
}

fn set(paths: &[&str]) -> HashSet<String> {
    paths.iter().map(|p| p.to_string()).collect()
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn folders_create_rename_delete() {
    if !enabled() {
        return;
    }
    let fx = fixture();
    let me = user("folders");
    let a = fx.account(&me).await;
    let inbox = fx.role(a.id, FolderRole::Inbox).unwrap();
    assert_eq!(inbox.delimiter.as_deref(), Some("."), "GreenMail uses '.'");

    // Create: top level, nested, and non-ASCII (sent as modified UTF-7).
    let mut events = fx.engine.subscribe();
    let projects = fx.engine.create_folder(a.id, None, "  Projects ").await.unwrap();
    wait_event(&mut events, 5, |e| matches!(e, EngineEvent::FoldersChanged { account_id } if *account_id == a.id)).await;
    assert_eq!((projects.path.as_str(), projects.name.as_str()), ("Projects", "Projects"));
    assert_eq!(projects.account_id, a.id);
    assert_eq!(projects.role, None);
    let y2026 = fx.engine.create_folder(a.id, Some(projects.id), "2026").await.unwrap();
    assert_eq!((y2026.path.as_str(), y2026.name.as_str()), ("Projects.2026", "2026"));
    let cafe = fx.engine.create_folder(a.id, None, "Café").await.unwrap();
    assert_eq!((cafe.path.as_str(), cafe.name.as_str()), ("Caf&AOk-", "Café"));
    let drafts_de = fx.engine.create_folder(a.id, Some(projects.id), "Entwürfe").await.unwrap();
    assert_eq!((drafts_de.path.as_str(), drafts_de.name.as_str()), ("Projects.Entw&APw-rfe", "Entwürfe"));
    let expected = set(&["INBOX", "Projects", "Projects.2026", "Caf&AOk-", "Projects.Entw&APw-rfe"]);
    assert_eq!(raw_folders(&me).await, expected);
    assert_eq!(local_paths(&fx, a.id), expected);

    // Bad names are refused before anything reaches the server.
    for bad in ["", "   ", "a.b", "Projects"] {
        let err = fx.engine.create_folder(a.id, None, bad).await.unwrap_err();
        assert!(matches!(err, Error::Invalid(_)), "{bad:?}: {err}");
    }
    let err = fx.engine.create_folder(a.id, Some(projects.id), "2026").await.unwrap_err();
    assert!(err.to_string().contains("already exists"), "{err}");
    assert_eq!(raw_folders(&me).await, expected);

    // A message in a subfolder, so the rename has something to carry along.
    raw_append(&me, "Projects.2026", "Kick-off", "x").await;
    fx.sync(a.id).await;
    assert_eq!(fx.messages(y2026.id).len(), 1);

    // Rename: the server renames the subtree; local folders keep their ids.
    let mut events = fx.engine.subscribe();
    fx.engine.rename_folder(projects.id, "Clients").await.unwrap();
    wait_event(&mut events, 5, |e| matches!(e, EngineEvent::FoldersChanged { account_id } if *account_id == a.id)).await;
    let expected = set(&["INBOX", "Clients", "Clients.2026", "Caf&AOk-", "Clients.Entw&APw-rfe"]);
    assert_eq!(raw_folders(&me).await, expected);
    assert_eq!(local_paths(&fx, a.id), expected);
    let clients = fx.with(|s| s.get_folder(projects.id).unwrap());
    assert_eq!((clients.path.as_str(), clients.name.as_str()), ("Clients", "Clients"));
    let child = fx.with(|s| s.get_folder(y2026.id).unwrap());
    assert_eq!((child.path.as_str(), child.name.as_str()), ("Clients.2026", "2026"));
    assert_eq!(fx.messages(y2026.id).len(), 1);
    // Renaming to a non-ASCII name, and renaming a subfolder.
    fx.engine.rename_folder(cafe.id, "Crème brûlée").await.unwrap();
    fx.engine.rename_folder(y2026.id, "Année 2026").await.unwrap();
    let expected =
        set(&["INBOX", "Clients", "Clients.Ann&AOk-e 2026", "Cr&AOg-me br&APs-l&AOk-e", "Clients.Entw&APw-rfe"]);
    assert_eq!(raw_folders(&me).await, expected);
    assert_eq!(local_paths(&fx, a.id), expected);
    assert_eq!(fx.with(|s| s.get_folder(cafe.id).unwrap()).name, "Crème brûlée");
    // A sync afterwards agrees with all that.
    fx.sync(a.id).await;
    assert_eq!(local_paths(&fx, a.id), expected);
    assert_eq!(fx.with(|s| s.get_folder(y2026.id).unwrap()).name, "Année 2026");
    assert_eq!(fx.messages(y2026.id).len(), 1);
    // Bad renames.
    assert!(matches!(fx.engine.rename_folder(cafe.id, "x.y").await, Err(Error::Invalid(_))));
    assert!(matches!(fx.engine.rename_folder(cafe.id, "Clients").await, Err(Error::Invalid(_))));
    assert!(matches!(fx.engine.rename_folder(inbox.id, "Post").await, Err(Error::Invalid(_))));
    // Same name: nothing to do.
    fx.engine.rename_folder(cafe.id, "Crème brûlée").await.unwrap();

    // Delete: refused for INBOX, special folders and folders with subfolders.
    let err = fx.engine.delete_folder(inbox.id).await.unwrap_err();
    assert!(matches!(&err, Error::Invalid(m) if m.contains("Inbox")), "{err}");
    raw_create(&me, "Trash").await;
    fx.sync(a.id).await;
    let trash = fx.role(a.id, FolderRole::Trash).expect("Trash detected");
    assert!(matches!(fx.engine.delete_folder(trash.id).await, Err(Error::Invalid(_))));
    let err = fx.engine.delete_folder(projects.id).await.unwrap_err();
    assert!(matches!(&err, Error::Invalid(m) if m.contains("subfolders")), "{err}");
    // A subfolder made on the server by another client also counts.
    raw_create(&me, "Cr&AOg-me br&APs-l&AOk-e.Hidden").await;
    let err = fx.engine.delete_folder(cafe.id).await.unwrap_err();
    assert!(matches!(&err, Error::Invalid(m) if m.contains("subfolders")), "{err}");
    raw_delete(&me, "Cr&AOg-me br&APs-l&AOk-e.Hidden").await;

    // Deleting a folder with mail in it removes the folder and its messages.
    let mut events = fx.engine.subscribe();
    fx.engine.delete_folder(y2026.id).await.unwrap();
    wait_event(&mut events, 5, |e| matches!(e, EngineEvent::FoldersChanged { account_id } if *account_id == a.id)).await;
    fx.engine.delete_folder(drafts_de.id).await.unwrap();
    fx.engine.delete_folder(cafe.id).await.unwrap();
    let expected = set(&["INBOX", "Clients", "Trash"]);
    assert_eq!(raw_folders(&me).await, expected);
    assert_eq!(local_paths(&fx, a.id), expected);
    assert!(matches!(fx.engine.delete_folder(y2026.id).await, Err(Error::NotFound(_))));
    // Now childless, the parent can go.
    fx.engine.delete_folder(projects.id).await.unwrap();
    fx.sync(a.id).await;
    let expected = set(&["INBOX", "Trash"]);
    assert_eq!(raw_folders(&me).await, expected);
    assert_eq!(local_paths(&fx, a.id), expected);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn folders_refused_while_changes_are_queued() {
    if !enabled() {
        return;
    }
    let fx = fixture();
    let me = user("fqueue");
    raw_append(&me, "INBOX", "Busy", "x").await;
    let a = fx.account(&me).await;
    let inbox = fx.role(a.id, FolderRole::Inbox).unwrap();
    let target = fx.engine.create_folder(a.id, None, "Target").await.unwrap();
    // Stop the sync task so the queued move stays queued.
    fx.engine.shutdown();
    let m = fx.messages(inbox.id)[0].clone();
    fx.with(|s| ops::move_messages(s, &[m.id], target.id).unwrap());
    let err = fx.engine.rename_folder(target.id, "Elsewhere").await.unwrap_err();
    assert!(matches!(&err, Error::Invalid(m) if m.contains("try again")), "{err}");
    let err = fx.engine.delete_folder(target.id).await.unwrap_err();
    assert!(matches!(&err, Error::Invalid(m) if m.contains("try again")), "{err}");
    assert!(raw_folders(&me).await.contains("Target"));
    // Once replayed, it works.
    fx.engine.start();
    wait_until(15, "queue drained", || fx.with(|s| s.pending_actions().unwrap().is_empty())).await;
    fx.engine.rename_folder(target.id, "Elsewhere").await.unwrap();
    assert_eq!(raw_subjects(&me, "Elsewhere").await.len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn folders_offline_gives_a_clear_error() {
    if !enabled() {
        return;
    }
    let fx = fixture();
    let me = user("foffline");
    let a = fx.account(&me).await;
    let inbox = fx.role(a.id, FolderRole::Inbox).unwrap();
    let keep = fx.engine.create_folder(a.id, None, "Keep").await.unwrap();
    fx.engine.shutdown();
    // Point the account at a port nobody listens on.
    let conn = rusqlite::Connection::open(&fx.db).unwrap();
    conn.execute("UPDATE accounts SET imap_port = 1 WHERE id = ?1", [a.id]).unwrap();
    drop(conn);
    let before = local_paths(&fx, a.id);

    for err in [
        fx.engine.create_folder(a.id, Some(inbox.id), "New").await.unwrap_err(),
        fx.engine.rename_folder(keep.id, "Renamed").await.unwrap_err(),
        fx.engine.delete_folder(keep.id).await.unwrap_err(),
    ] {
        assert_eq!(err.to_string(), "You're offline; try again when connected");
    }
    assert_eq!(local_paths(&fx, a.id), before);
    assert_eq!(raw_folders(&me).await, set(&["INBOX", "Keep"]));
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn move_to_local_non_ascii_folder_creates_it_as_utf7() {
    if !enabled() {
        return;
    }
    let fx = fixture();
    let me = user("utf7move");
    raw_append(&me, "INBOX", "Reçu 42", "x").await;
    let a = fx.account(&me).await;
    let inbox = fx.role(a.id, FolderRole::Inbox).unwrap();
    // A folder that exists only locally, spelled in plain Unicode (as an older client or
    // the MCP server might have made it).
    let local = fx.with(|s| s.upsert_folder(a.id, "Reçus", "Reçus", Some("."), None).unwrap());
    let m = fx.messages(inbox.id)[0].clone();
    fx.with(|s| ops::move_messages(s, &[m.id], local).unwrap());
    fx.engine.sync_now(Some(a.id));
    wait_server(10, "moved into Re&AOc-us", || async { raw_subjects(&me, "Re&AOc-us").await.len() == 1 }).await;
    assert_eq!(raw_folders(&me).await, set(&["INBOX", "Re&AOc-us"]));
    fx.sync(a.id).await;
    let encoded = fx.folder(a.id, "Re&AOc-us").expect("server spelling listed locally");
    assert_eq!(encoded.name, "Reçus");
    assert_eq!(fx.messages(encoded.id).len(), 1);
    assert!(fx.messages(inbox.id).is_empty());
    assert!(fx.folder(a.id, "Reçus").is_none(), "the local-only spelling is gone");
}

// ------------------------------------------------------------ snooze and send later

fn unix_now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64
}

/// Keywords and system flags of the messages in a server folder, by subject.
async fn raw_flags(email: &str, path: &str) -> Vec<(String, Vec<String>)> {
    let mut s = raw(email).await;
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
            let subject = h.lines().find_map(|l| l.strip_prefix("Subject:").map(|v| v.trim().to_string())).unwrap_or_default();
            (subject, f.flags().map(|fl| format!("{fl:?}")).collect())
        })
        .collect();
    let _ = s.logout().await;
    out
}

/// How many messages in a server folder have this subject.
async fn raw_count(email: &str, path: &str, subject: &str) -> usize {
    raw_subjects(email, path).await.iter().filter(|(s, _)| s == subject).count()
}

fn to_me(account_id: i64, me: &str, subject: &str) -> Draft {
    Draft {
        account_id,
        to: vec![Address { name: None, email: me.to_string() }],
        subject: subject.into(),
        body_html: "<p>Later</p>".into(),
        body_text: "Later".into(),
        ..Default::default()
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn snooze_moves_to_snoozed_and_comes_back_unread() {
    if !enabled() {
        return;
    }
    let fx = fixture();
    let me = user("snooze");
    raw_append(&me, "INBOX", "Snooze me", "x").await;
    let a = fx.account(&me).await;
    let inbox = fx.role(a.id, FolderRole::Inbox).unwrap();
    let id = fx.messages(inbox.id)[0].id;
    fx.with(|s| ops::mark_read(s, &[id], true).unwrap());
    fx.engine.sync_now(Some(a.id));
    wait_server(10, "read on the server", || async { raw_subjects(&me, "INBOX").await == vec![("Snooze me".to_string(), true)] }).await;

    // An hour first: it waits in Snoozed on the server, with $Snoozed, so other clients see it.
    fx.engine.snooze(&[id], unix_now() + 3600).unwrap();
    let snoozed = fx.role(a.id, FolderRole::Snoozed).expect("Snoozed folder made locally");
    assert_eq!(snoozed.path, "Snoozed");
    wait_server(15, "in Snoozed on the server", || async { raw_count(&me, "Snoozed", "Snooze me").await == 1 }).await;
    assert!(raw_subjects(&me, "INBOX").await.is_empty());
    let flags = raw_flags(&me, "Snoozed").await;
    assert!(flags[0].1.iter().any(|f| f.contains("$Snoozed")), "{flags:?}");
    fx.sync(a.id).await;
    let listed = fx.engine.snoozes().unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(fx.with(|s| s.get_message(listed[0].message_id).unwrap()).summary.folder_id, snoozed.id);

    // Then two seconds: back in the Inbox, unread, without the keyword, and announced.
    let mut events = fx.engine.subscribe();
    fx.engine.snooze(&[listed[0].message_id], unix_now() + 2).unwrap();
    wait_event(&mut events, 15, |e| matches!(e, EngineEvent::NewMail { latest_subject, .. } if latest_subject == "Snooze me")).await;
    wait_server(15, "back in INBOX, unread", || async { raw_subjects(&me, "INBOX").await == vec![("Snooze me".to_string(), false)] }).await;
    assert!(raw_subjects(&me, "Snoozed").await.is_empty());
    let flags = raw_flags(&me, "INBOX").await;
    assert!(!flags[0].1.iter().any(|f| f.contains("$Snoozed")), "{flags:?}");
    fx.sync(a.id).await;
    let back = fx.messages(inbox.id);
    assert_eq!(back.len(), 1);
    assert!(!back[0].is_read);
    assert!(fx.messages(snoozed.id).is_empty());
    let shown = fx.engine.snoozes().unwrap();
    assert_eq!(shown.len(), 1, "listed as back from snooze");
    assert_eq!(shown[0].message_id, back[0].id);
    assert!(shown[0].woken_at.is_some());
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn snooze_dropped_when_the_message_is_deleted_elsewhere_and_unsnooze() {
    if !enabled() {
        return;
    }
    let fx = fixture();
    let me = user("snoozegone");
    raw_append(&me, "INBOX", "Gone", "x").await;
    raw_append(&me, "INBOX", "Kept", "x").await;
    let a = fx.account(&me).await;
    let inbox = fx.role(a.id, FolderRole::Inbox).unwrap();
    let ids: Vec<i64> = fx.messages(inbox.id).iter().map(|m| m.id).collect();
    fx.engine.snooze(&ids, unix_now() + 3600).unwrap();
    wait_server(15, "both in Snoozed", || async { raw_subjects(&me, "Snoozed").await.len() == 2 }).await;
    fx.sync(a.id).await;

    // Another client deletes one from Snoozed.
    let mut s = raw(&me).await;
    s.select("Snoozed").await.unwrap();
    let hits: Vec<u32> = s.uid_search("SUBJECT Gone").await.unwrap().into_iter().collect();
    assert_eq!(hits.len(), 1);
    let _: Vec<_> = s.uid_store(hits[0].to_string(), "+FLAGS.SILENT (\\Deleted)").await.unwrap().try_collect().await.unwrap();
    let _: Vec<_> = s.expunge().await.unwrap().try_collect().await.unwrap();
    let _ = s.logout().await;
    fx.sync(a.id).await;
    let snoozed = fx.role(a.id, FolderRole::Snoozed).unwrap();
    assert_eq!(fx.messages(snoozed.id).len(), 1);

    // Unsnooze the other by hand: back at once, still read as it was (unread here).
    let kept = fx.messages(snoozed.id)[0].id;
    fx.engine.unsnooze(&[kept]).unwrap();
    wait_server(15, "Kept back in INBOX", || async { raw_count(&me, "INBOX", "Kept").await == 1 }).await;

    // The deleted one's snooze is dropped quietly when it comes due.
    let db = rusqlite::Connection::open(&fx.db).unwrap();
    db.execute("UPDATE snoozes SET wake_at = ?1", [unix_now() - 1]).unwrap();
    wait_until(10, "the snooze dropped", || {
        db.query_row("SELECT COUNT(*) FROM snoozes", [], |r| r.get::<_, i64>(0)).unwrap() == 0
    })
    .await;
    assert_eq!(raw_count(&me, "INBOX", "Gone").await, 0);
    assert!(fx.engine.snoozes().unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn send_later_arrives_once_at_its_time() {
    if !enabled() {
        return;
    }
    let fx = fixture();
    let me = user("later");
    let a = fx.account(&me).await;
    let item = fx.engine.schedule_send(to_me(a.id, &me, "Send me later"), unix_now() + 2).await.unwrap();
    assert_eq!(item.status, OutboxStatus::Scheduled);
    assert_eq!(fx.engine.outbox().unwrap().len(), 1);
    assert_eq!(raw_count(&me, "INBOX", "Send me later").await, 0, "not before its time");

    wait_server(20, "delivered", || async { raw_count(&me, "INBOX", "Send me later").await == 1 }).await;
    wait_until(10, "the Outbox empty", || fx.engine.outbox().unwrap().is_empty()).await;
    wait_server(10, "a Sent copy", || async { raw_count(&me, "Sent", "Send me later").await == 1 }).await;
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert_eq!(raw_count(&me, "INBOX", "Send me later").await, 1, "sent once");
    assert_eq!(raw_count(&me, "Sent", "Send me later").await, 1);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn reply_marks_the_original_answered_here_and_on_the_server() {
    if !enabled() {
        return;
    }
    let fx = fixture();
    let me = user("replied");
    raw_append(&me, "INBOX", "Sample question", "x").await;
    raw_append(&me, "INBOX", "Sample later question", "x").await;
    raw_append(&me, "INBOX", "Sample elsewhere", "x").await;
    let a = fx.account(&me).await;
    let inbox = fx.role(a.id, FolderRole::Inbox).unwrap();
    let answered_on_server = |subject: &'static str| {
        let me = me.clone();
        async move {
            raw_flags(&me, "INBOX").await.iter().any(|(s, f)| s == subject && f.iter().any(|x| x.contains("Answered")))
        }
    };

    // Send: marked at once, and on the server once replayed.
    let m = fx.find_subject(inbox.id, "Sample question");
    assert!(!m.is_answered);
    let mid = fx.with(|s| s.get_message(m.id).unwrap()).message_id;
    assert!(mid.is_some());
    fx.engine
        .send(Draft { in_reply_to: mid.clone(), references: mid.into_iter().collect(), ..to_me(a.id, &me, "RE: Sample question") })
        .await
        .unwrap();
    let replied_at = fx.with(|s| s.get_message(m.id).unwrap()).replied_at;
    assert!(replied_at.is_some_and(|t| (t - unix_now()).abs() < 60), "{replied_at:?}");
    fx.engine.sync_now(Some(a.id));
    wait_server(10, "\\Answered on the server", || answered_on_server("Sample question")).await;
    wait_until(10, "queue drained", || fx.with(|s| s.pending_actions().unwrap().is_empty())).await;
    // The reply itself isn't marked.
    wait_until(15, "the reply in INBOX", || fx.messages(inbox.id).iter().any(|x| x.subject == "RE: Sample question")).await;
    assert!(!fx.find_subject(inbox.id, "RE: Sample question").is_answered);
    // A full sync afterwards keeps it.
    fx.sync(a.id).await;
    assert!(fx.find_subject(inbox.id, "Sample question").is_answered);

    // Send Later: marked when it goes, not when it's scheduled.
    let later = fx.find_subject(inbox.id, "Sample later question");
    let mid = fx.with(|s| s.get_message(later.id).unwrap()).message_id;
    fx.engine
        .schedule_send(Draft { in_reply_to: mid, ..to_me(a.id, &me, "RE: Sample later question") }, unix_now() + 2)
        .await
        .unwrap();
    assert!(!fx.find_subject(inbox.id, "Sample later question").is_answered, "not before it's sent");
    wait_server(20, "the later reply delivered", || async { raw_count(&me, "INBOX", "RE: Sample later question").await == 1 })
        .await;
    wait_until(10, "marked after sending", || fx.find_subject(inbox.id, "Sample later question").is_answered).await;
    wait_server(15, "\\Answered on the server", || answered_on_server("Sample later question")).await;

    // A reply made in another client comes down, and so does clearing it.
    let mut s = raw(&me).await;
    s.select("INBOX").await.unwrap();
    let uids = s.uid_search("SUBJECT \"Sample elsewhere\"").await.unwrap();
    let set = uids.iter().map(|u| u.to_string()).collect::<Vec<_>>().join(",");
    let _: Vec<_> = s.uid_store(&set, "+FLAGS (\\Answered)").await.unwrap().try_collect().await.unwrap();
    let _ = s.logout().await;
    fx.sync(a.id).await;
    assert!(fx.find_subject(inbox.id, "Sample elsewhere").is_answered);
    let mut s = raw(&me).await;
    s.select("INBOX").await.unwrap();
    let _: Vec<_> = s.uid_store(&set, "-FLAGS (\\Answered)").await.unwrap().try_collect().await.unwrap();
    let _ = s.logout().await;
    fx.sync(a.id).await;
    assert!(!fx.find_subject(inbox.id, "Sample elsewhere").is_answered);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn send_later_due_while_closed_goes_on_the_next_start() {
    if !enabled() {
        return;
    }
    let fx = fixture();
    let me = user("latestart");
    let a = fx.account(&me).await;
    fx.engine.schedule_send(to_me(a.id, &me, "Due while closed"), unix_now() + 2).await.unwrap();
    // OtherLook closes before it's due...
    let Fixture { engine, secrets, db, _dir } = fx;
    drop(engine);
    tokio::time::sleep(Duration::from_secs(9)).await;
    assert_eq!(raw_count(&me, "INBOX", "Due while closed").await, 0);

    // ...and opens again after it was due: it goes, and says it went late.
    let engine = Engine::new(&db, secrets.clone()).unwrap();
    let mut events = engine.subscribe();
    engine.start();
    let e = wait_event(&mut events, 30, |e| matches!(e, EngineEvent::Notice { .. })).await;
    let EngineEvent::Notice { message, .. } = e else { unreachable!() };
    assert!(message.starts_with("Sent late: \u{201c}Due while closed\u{201d} was due at"), "{message}");
    wait_server(15, "delivered", || async { raw_count(&me, "INBOX", "Due while closed").await == 1 }).await;
    assert!(engine.outbox().unwrap().is_empty());
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(raw_count(&me, "INBOX", "Due while closed").await, 1, "sent once");
}

/// Opened again the next day: a message more than six hours overdue is held, not sent,
/// until Send Now, and then goes once.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn send_later_long_overdue_is_held_until_send_now() {
    if !enabled() {
        return;
    }
    let fx = fixture();
    let me = user("held");
    let a = fx.account(&me).await;
    fx.engine.schedule_send(to_me(a.id, &me, "Held overnight"), unix_now() + 3600).await.unwrap();
    let Fixture { engine, secrets, db, _dir } = fx;
    drop(engine);

    // The next start is a day later, by the scheduler's clock.
    let engine = Engine::new(&db, secrets.clone()).unwrap();
    engine.set_clock(Arc::new(|| unix_now() + 86_400));
    let mut events = engine.subscribe();
    engine.start();
    let e = wait_event(&mut events, 20, |e| matches!(e, EngineEvent::Notice { .. })).await;
    let EngineEvent::Notice { message, .. } = e else { unreachable!() };
    assert!(message.starts_with("A scheduled message (\u{201c}Held overnight\u{201d}) was due on"), "{message}");
    let held = engine.outbox().unwrap();
    assert_eq!(held[0].status, OutboxStatus::HeldOverdue);
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(raw_count(&me, "INBOX", "Held overnight").await, 0, "not sent by itself");

    engine.send_scheduled_now(held[0].id).unwrap();
    wait_server(20, "delivered", || async { raw_count(&me, "INBOX", "Held overnight").await == 1 }).await;
    wait_until(10, "the Outbox empty", || engine.outbox().unwrap().is_empty()).await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(raw_count(&me, "INBOX", "Held overnight").await, 1, "sent once");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn send_later_restarted_mid_schedule_still_sends() {
    if !enabled() {
        return;
    }
    let fx = fixture();
    let me = user("restart");
    let a = fx.account(&me).await;
    fx.engine.schedule_send(to_me(a.id, &me, "Across a restart"), unix_now() + 4).await.unwrap();
    let Fixture { engine, secrets, db, _dir } = fx;
    drop(engine);
    let engine = Engine::new(&db, secrets.clone()).unwrap();
    engine.start();
    assert_eq!(engine.outbox().unwrap().len(), 1);
    wait_server(20, "delivered", || async { raw_count(&me, "INBOX", "Across a restart").await == 1 }).await;
    wait_until(10, "the Outbox empty", || engine.outbox().unwrap().is_empty()).await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(raw_count(&me, "INBOX", "Across a restart").await, 1, "sent once");
}

/// OtherLook stopped part-way through four sends. On the next start each is looked for in
/// Sent first, and only the one that certainly never reached the server is sent.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn send_later_never_sends_twice_after_a_crash() {
    if !enabled() {
        return;
    }
    let fx = fixture();
    let me = user("crash");
    raw_create(&me, "Sent").await;
    let a = fx.account(&me).await;
    assert!(fx.role(a.id, FolderRole::Sent).is_some());
    let later = unix_now() + 3600;
    let claimed = fx.engine.schedule_send(to_me(a.id, &me, "Claimed"), later).await.unwrap().id;
    let went = fx.engine.schedule_send(to_me(a.id, &me, "Went"), later).await.unwrap().id;
    let unsure = fx.engine.schedule_send(to_me(a.id, &me, "Unsure"), later).await.unwrap().id;
    let no_copy = fx.engine.schedule_send(to_me(a.id, &me, "No copy"), later).await.unwrap().id;
    let Fixture { engine, secrets, db, _dir } = fx;
    drop(engine);

    // Where each one was when OtherLook stopped. "Went" reached the server and its Sent copy
    // was filed; "No copy" reached the server but its copy wasn't.
    let conn = rusqlite::Connection::open(&db).unwrap();
    let set = |id: i64, status: &str| {
        conn.execute("UPDATE outbox SET status = ?2, send_at = ?3 WHERE id = ?1", rusqlite::params![id, status, unix_now() - 30])
            .unwrap();
    };
    set(claimed, "sending");
    set(went, "transmitting");
    set(unsure, "transmitting");
    set(no_copy, "sent");
    let went_raw: Vec<u8> = conn.query_row("SELECT raw FROM outbox WHERE id = ?1", [went], |r| r.get(0)).unwrap();
    let mut s = raw(&me).await;
    s.append("Sent", Some("(\\Seen)"), None, &went_raw).await.unwrap();
    let _ = s.logout().await;

    let engine = Engine::new(&db, secrets.clone()).unwrap();
    let mut events = engine.subscribe();
    engine.start();
    let mut notices: Vec<String> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();
    wait_event(&mut events, 30, |e| {
        match e {
            EngineEvent::Notice { message, .. } => notices.push(message.clone()),
            EngineEvent::ActionFailed { message, .. } => warnings.push(message.clone()),
            _ => {}
        }
        notices.len() >= 2 && !warnings.is_empty()
    })
    .await;
    assert!(notices.iter().any(|n| n == "\u{201c}Went\u{201d} was sent before OtherLook closed."), "{notices:?}");
    assert!(notices.iter().any(|n| n == "\u{201c}No copy\u{201d} was sent before OtherLook closed."), "{notices:?}");
    assert!(warnings[0].starts_with("\u{201c}Unsure\u{201d} may or may not have been sent"), "{warnings:?}");

    wait_server(20, "the claimed one delivered", || async { raw_count(&me, "INBOX", "Claimed").await == 1 }).await;
    wait_until(10, "only the unsure one left", || engine.outbox().unwrap().len() == 1).await;
    let left = engine.outbox().unwrap();
    assert_eq!((left[0].id, left[0].status), (unsure, OutboxStatus::Unconfirmed));
    wait_server(10, "the missing Sent copy filed", || async { raw_count(&me, "Sent", "No copy").await == 1 }).await;
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert_eq!(raw_count(&me, "INBOX", "Claimed").await, 1, "sent once");
    for subject in ["Went", "Unsure", "No copy"] {
        assert_eq!(raw_count(&me, "INBOX", subject).await, 0, "{subject} not sent again");
    }
    assert_eq!(raw_count(&me, "Sent", "Went").await, 1, "no second Sent copy");
    assert_eq!(raw_count(&me, "Sent", "Claimed").await, 1);

    // Unconfirmed is never retried by itself; Cancel takes it out.
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(raw_count(&me, "INBOX", "Unsure").await, 0);
    engine.cancel_scheduled(unsure).unwrap();
    assert!(engine.outbox().unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn send_later_reply_found_sent_after_a_restart_is_dated_when_it_went() {
    if !enabled() {
        return;
    }
    let fx = fixture();
    let me = user("replylate");
    raw_create(&me, "Sent").await;
    raw_append(&me, "INBOX", "Sample ask", "x").await;
    let a = fx.account(&me).await;
    let inbox = fx.role(a.id, FolderRole::Inbox).unwrap();
    let m = fx.find_subject(inbox.id, "Sample ask");
    let mid = fx.with(|s| s.get_message(m.id).unwrap()).message_id;
    let reply = Draft { in_reply_to: mid, ..to_me(a.id, &me, "RE: Sample ask") };
    let id = fx.engine.schedule_send(reply, unix_now() + 3600).await.unwrap().id;
    let Fixture { engine, secrets, db, _dir } = fx;
    drop(engine);

    // It went two minutes before OtherLook stopped, but its Sent copy wasn't filed.
    let went = unix_now() - 120;
    let conn = rusqlite::Connection::open(&db).unwrap();
    conn.execute(
        "UPDATE outbox SET status = 'sent', send_at = ?2, transmitted_at = ?2 WHERE id = ?1",
        rusqlite::params![id, went],
    )
    .unwrap();
    drop(conn);

    let engine = Engine::new(&db, secrets.clone()).unwrap();
    engine.start();
    let fx = Fixture { engine, secrets, db, _dir };
    wait_server(20, "the Sent copy filed", || async { raw_count(&me, "Sent", "RE: Sample ask").await == 1 }).await;
    wait_until(10, "the original marked replied", || fx.find_subject(inbox.id, "Sample ask").is_answered).await;
    assert_eq!(fx.with(|s| s.get_message(m.id).unwrap()).replied_at, Some(went));
    // The Sent copy carries the Date it went with, not the one it was scheduled with.
    fx.sync(a.id).await;
    let sent = fx.role(a.id, FolderRole::Sent).unwrap();
    assert_eq!(fx.find_subject(sent.id, "RE: Sample ask").date, went);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn send_later_edit_makes_it_a_draft_again() {
    if !enabled() {
        return;
    }
    let fx = fixture();
    let me = user("edit");
    let a = fx.account(&me).await;
    let mut d = to_me(a.id, &me, "Edit me");
    d.bcc = vec![Address { name: None, email: "hidden@example.com".into() }];
    let item = fx.engine.schedule_send(d, unix_now() + 3600).await.unwrap();
    let draft_id = fx.engine.edit_scheduled(item.id).unwrap();
    assert!(fx.engine.outbox().unwrap().is_empty());
    let drafts = fx.role(a.id, FolderRole::Drafts).expect("Drafts folder");
    let m = fx.with(|s| s.get_message(draft_id).unwrap());
    assert_eq!((m.summary.folder_id, m.summary.subject.as_str()), (drafts.id, "Edit me"));
    let raw_bytes = fx.with(|s| s.get_raw(draft_id).unwrap());
    assert_eq!(mime::bcc_of(&raw_bytes)[0].email, "hidden@example.com");
    fx.engine.sync_now(Some(a.id));
    wait_server(15, "the draft on the server", || async { raw_count(&me, "Drafts", "Edit me").await == 1 }).await;
    assert_eq!(raw_count(&me, "INBOX", "Edit me").await, 0, "not sent");
}

// ------------------------------------------------- on-demand bodies, inline pictures

/// 7.5 MB of poorly compressible bytes: about 10 MB once base64-encoded in a message.
fn ten_megabytes() -> Vec<u8> {
    let mut x: u32 = 0x2545_f491;
    (0..7_500_000)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            x as u8
        })
        .collect()
}

fn picture() -> Vec<u8> {
    let mut v = b"\x89PNG\r\n\x1a\n".to_vec();
    v.extend((0..3000u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8));
    v
}

fn data_uri(bytes: &[u8]) -> String {
    use base64::Engine as _;
    format!("data:image/png;base64,{}", base64::engine::general_purpose::STANDARD.encode(bytes))
}

async fn append_raw(email: &str, path: &str, bytes: &[u8]) {
    let mut s = raw(email).await;
    s.append(path, None, None, bytes).await.unwrap();
    let _ = s.logout().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn large_attachment_is_fetched_when_opened_not_at_sync() {
    if !enabled() {
        return;
    }
    let fx = fixture();
    let me = user("ondemand");
    let data = ten_megabytes();
    let from = Address { name: Some("Alex Example".into()), email: "alex@example.com".into() };
    let draft = Draft {
        to: vec![Address { name: None, email: me.clone() }],
        subject: "Sample with a large attachment".into(),
        body_text: "Sample text about a wombat, with a large sample file attached.".into(),
        body_html: format!(
            "<p>Sample text about a <b>wombat</b>, with a large sample file attached.</p><img src=\"{}\">",
            data_uri(&picture())
        ),
        ..Default::default()
    };
    let raw = mime::build(&draft, &from, &[("sample.bin".into(), "application/octet-stream".into(), data.clone())]).unwrap();
    assert!(raw.len() > 10_000_000, "{} bytes", raw.len());
    append_raw(&me, "INBOX", &raw).await;
    raw_append(&me, "INBOX", "Small sample", "A short sample about a numbat.").await;

    let a = fx.account(&me).await;
    let inbox = fx.role(a.id, FolderRole::Inbox).unwrap();
    let big = fx.find_subject(inbox.id, "Sample with a large attachment");
    assert!(big.has_attachments);
    assert!(big.size as usize >= raw.len() - 64, "size {} vs {}", big.size, raw.len());

    // Sync kept only the text: the 10 MB attachment wasn't downloaded.
    let stored = fx.with(|s| s.get_raw(big.id).unwrap());
    assert!(stored.len() < 300_000, "stored {} bytes at sync", stored.len());
    let detail = fx.with(|s| s.get_message(big.id).unwrap());
    assert!(!detail.downloaded);
    assert!(detail.body_text.contains("about a wombat"), "{}", detail.body_text);
    let att = detail.attachments.iter().find(|x| x.filename == "sample.bin").expect("listed").clone();
    assert!((att.size as i64 - data.len() as i64).abs() < 10_000, "size {}", att.size);
    // The inline picture came with the text, so the reading pane shows it.
    assert!(detail.body_html.unwrap_or_default().contains("data:image/png;base64,"));
    // The body text is searchable.
    let found = fx.with(|s| {
        s.search(&SearchQuery { text: "wombat".into(), account_id: None, folder_id: None, from: None, since: None, until: None, limit: 10 })
            .unwrap()
    });
    assert_eq!(found.iter().map(|m| m.id).collect::<Vec<_>>(), [big.id]);
    // The small message was downloaded whole.
    let small = fx.find_subject(inbox.id, "Small sample");
    assert!(fx.with(|s| s.get_message(small.id).unwrap()).downloaded);

    // Opening the attachment fetches it, and the whole message is kept from then on.
    let started = Instant::now();
    let (info, bytes) = fx.engine.attachment(big.id, att.index).await.unwrap();
    eprintln!("on-demand fetch of a {} byte message: {:?}", raw.len(), started.elapsed());
    assert_eq!(info.filename, "sample.bin");
    assert!(bytes == data, "attachment differs ({} vs {} bytes)", bytes.len(), data.len());
    assert_eq!(fx.with(|s| s.full_raw(big.id).unwrap()).map(|r| r.len()), Some(raw.len()));
    let detail = fx.with(|s| s.get_message(big.id).unwrap());
    assert!(detail.downloaded);
    assert_eq!(detail.attachments.iter().find(|x| x.index == att.index).unwrap().size as usize, data.len());
    // Still searchable, and a later sync doesn't undo it.
    fx.sync(a.id).await;
    assert!(fx.with(|s| s.full_raw(big.id).unwrap()).is_some());
    let found = fx.with(|s| {
        s.search(&SearchQuery { text: "wombat".into(), account_id: None, folder_id: None, from: None, since: None, until: None, limit: 10 })
            .unwrap()
    });
    assert_eq!(found.len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn headers_only_mode_downloads_text_and_fetches_the_rest_on_demand() {
    if !enabled() {
        return;
    }
    let fx = fixture();
    fx.with(|s| s.set_setting(partial::DOWNLOAD_SETTING, "headersOnly").unwrap());
    let me = user("headers");
    let from = Address { name: Some("Sam Sample".into()), email: "sam@example.org".into() };
    let draft = Draft {
        to: vec![Address { name: None, email: me.clone() }],
        subject: "Sample with a text file".into(),
        body_text: "Sample text about a platypus, with a sample file attached.".into(),
        ..Default::default()
    };
    let doc = b"1. Sample line\n2. Another sample line\n".repeat(50);
    let raw = mime::build(&draft, &from, &[("sample.txt".into(), "text/plain".into(), doc.clone())]).unwrap();
    append_raw(&me, "INBOX", &raw).await;

    let a = fx.account(&me).await;
    let inbox = fx.role(a.id, FolderRole::Inbox).unwrap();
    let m = fx.find_subject(inbox.id, "Sample with a text file");
    let detail = fx.with(|s| s.get_message(m.id).unwrap());
    assert!(!detail.downloaded, "even a small message is fetched partly");
    assert!(detail.body_text.contains("about a platypus"), "{}", detail.body_text);
    let att = detail.attachments.iter().find(|x| x.filename == "sample.txt").unwrap().clone();
    let (_, bytes) = fx.engine.attachment(m.id, att.index).await.unwrap();
    assert_eq!(bytes, doc);
    assert!(fx.with(|s| s.get_message(m.id).unwrap()).downloaded);
    // download_message on a whole message just returns it.
    assert!(fx.engine.download_message(m.id).await.unwrap().downloaded);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn reply_with_quoted_inline_picture_goes_out_as_a_cid_part() {
    if !enabled() {
        return;
    }
    let fx = fixture();
    let me = user("inline");
    let pic = picture();
    // Someone sends a picture shown inline.
    let original = Draft {
        to: vec![Address { name: None, email: me.clone() }],
        subject: "Sample picture".into(),
        body_html: format!("<p>A sample picture:</p><img src=\"{}\" alt=\"sample\">", data_uri(&pic)),
        ..Default::default()
    };
    let sam = Address { name: Some("Sam Sample".into()), email: "sam@example.com".into() };
    let original_raw = mime::build(&original, &sam, &[]).unwrap();
    append_raw(&me, "INBOX", &original_raw).await;

    let a = fx.account(&me).await;
    let inbox = fx.role(a.id, FolderRole::Inbox).unwrap();
    let m = fx.find_subject(inbox.id, "Sample picture");
    let shown = fx.with(|s| s.get_message(m.id).unwrap());
    let quoted = shown.body_html.clone().unwrap();
    assert!(quoted.contains("data:image/png;base64,"), "the reading pane inlines it: {quoted}");

    // The reply quotes it as the composer does, and is sent to myself.
    fx.engine
        .send(Draft {
            account_id: a.id,
            to: vec![Address { name: None, email: me.clone() }],
            subject: "RE: Sample picture".into(),
            body_html: format!("<p>Sample reply.</p><div>{quoted}</div>"),
            in_reply_to: shown.message_id.clone(),
            references: shown.message_id.iter().cloned().collect(),
            ..Default::default()
        })
        .await
        .unwrap();
    wait_until(15, "reply in INBOX", || fx.messages(inbox.id).iter().any(|x| x.subject == "RE: Sample picture")).await;
    let reply = fx.find_subject(inbox.id, "RE: Sample picture");
    let raw = fx.engine.message_source(reply.id).await.unwrap();
    let text = String::from_utf8_lossy(&raw).to_string();
    let lower = text.to_ascii_lowercase();
    assert!(lower.contains("multipart/related"), "{text}");
    assert!(lower.contains("content-id: <"), "{text}");
    assert!(!lower.contains("src=\"data:"), "no data: pictures go out: {text}");

    // It parses back with the picture inline, referenced by cid:.
    let back = mime::parse(&raw);
    let inline: Vec<&AttachmentInfo> = back.attachments.iter().filter(|x| x.inline).collect();
    assert_eq!(inline.len(), 1, "{:?}", back.attachments);
    assert!(!back.attachments.iter().any(|x| !x.inline), "no stray attachments");
    let cid = inline[0].content_id.clone().unwrap();
    assert!(back.body_html.clone().unwrap().contains(&format!("cid:{cid}")));
    assert_eq!(mime::attachment(&raw, inline[0].index).unwrap().1, pic);
    // And the reading pane shows it.
    let detail = fx.with(|s| s.get_message(reply.id).unwrap());
    assert!(detail.body_html.unwrap().contains("data:image/png;base64,"));
}
// ------------------------------------------------------------- meeting mail retries

/// A one-hour meeting tomorrow in the test calendar, with these required attendees.
fn sample_meeting(calendar: i64, title: &str, people: &[&str]) -> dav_model::Event {
    let start = (unix_now() / 3600 + 24) * 3600;
    dav_model::Event {
        id: None,
        collection_id: calendar,
        uid: String::new(),
        recurrence_id: None,
        title: title.into(),
        location: "Example Room".into(),
        description: "Sample notes.".into(),
        start,
        end: start + 3600,
        all_day: false,
        timezone: Some("Europe/London".into()),
        repeat: None,
        reminders: vec![15],
        extra_reminders: None,
        show_as: "busy".into(),
        attendees: people
            .iter()
            .map(|e| dav_model::Attendee {
                name: None,
                email: e.to_string(),
                status: dav_model::AttendeeStatus::NeedsAction,
                role: "REQ-PARTICIPANT".into(),
            })
            .collect(),
        organizer: None,
    }
}

/// The meeting as stored, as the event window has it when it's sent again.
fn stored_meeting(fx: &Fixture, id: i64) -> dav_model::Event {
    fx.with(|s| dav::ops::get_event(s, id, None).unwrap())
}

/// Waits until each address has `n` messages with this subject, then a few seconds more,
/// and checks it still has exactly `n`.
async fn exactly_meeting_mail(counts: &[(&str, &str, usize)]) {
    for (who, subject, n) in counts {
        let (who, subject, n) = (who.to_string(), subject.to_string(), *n);
        wait_server(20, &format!("{n} \"{subject}\" for {who}"), || {
            let (who, subject) = (who.clone(), subject.clone());
            async move { raw_count(&who, "INBOX", &subject).await >= n }
        })
        .await;
    }
    tokio::time::sleep(Duration::from_secs(3)).await;
    for (who, subject, n) in counts {
        assert_eq!(raw_count(who, "INBOX", subject).await, *n, "{who}: {:?}", raw_subjects(who, "INBOX").await);
    }
}

/// The invitations to a new meeting can't be sent: the meeting is saved once, its id comes
/// back, and sending it again with nothing changed invites each attendee exactly once.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn meeting_send_fails_then_retry_invites_each_once() {
    if !enabled() {
        return;
    }
    let fx = fixture();
    let org = user("mtgorg");
    let a = fx.account(&org).await;
    let calendar = fx.engine.add_test_calendar().unwrap();
    let (alex, sam) = (user("alex"), user("sam"));
    let title = "Sample meeting one";
    fx.engine.set_smtp_test_failures(&[&alex], &[]);
    let sent = fx.engine.send_meeting(sample_meeting(calendar, title, &[&alex, &sam]), a.id, EditScope::Series, MeetingNotify::All).await.unwrap();
    let error = sent.error.clone().expect("the failure is reported");
    assert!(error.starts_with("The meeting was saved in your calendar, but the invitations couldn't be sent:"), "{error}");
    assert!(error.contains("only what didn't go will be sent"), "{error}");
    assert!(sent.invited.is_empty() && sent.unconfirmed.is_empty());
    let id = sent.event_id;
    assert_eq!(stored_meeting(&fx, id).title, title, "saved all the same");

    // Sent again from the event window, now on the saved meeting.
    fx.engine.set_smtp_test_failures(&[], &[]);
    let again = fx.engine.send_meeting(stored_meeting(&fx, id), a.id, EditScope::Series, MeetingNotify::All).await.unwrap();
    assert_eq!(again.error, None);
    assert_eq!((again.event_id, again.invited.clone()), (id, vec![alex.clone(), sam.clone()]));
    let subject = format!("Invitation: {title}");
    exactly_meeting_mail(&[(&alex, &subject, 1), (&sam, &subject, 1)]).await;
    let events = fx.with(|s| dav::ops::list_events(s, unix_now(), unix_now() + 3 * 86_400).unwrap());
    assert_eq!(events.iter().filter(|o| o.title == title).count(), 1, "one meeting: {events:?}");
    // Nothing is left to go, at the next start either.
    fx.engine.send_waiting_meeting_mail().await;
    exactly_meeting_mail(&[(&alex, &subject, 1), (&sam, &subject, 1)]).await;
    wait_server(10, "a Sent copy", || async { raw_count(&org, "Sent", &subject).await == 1 }).await;
}

/// An attendee added to a meeting, whose invitation can't be sent: sending again with
/// nothing else changed invites them (the stored meeting already lists them, so working it
/// out again would invite nobody), and nobody else hears twice.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn meeting_added_attendee_is_invited_on_retry() {
    if !enabled() {
        return;
    }
    let fx = fixture();
    let org = user("mtgorg");
    let a = fx.account(&org).await;
    let calendar = fx.engine.add_test_calendar().unwrap();
    let (alex, sam) = (user("alex"), user("sam"));
    let title = "Sample meeting two";
    let sent = fx.engine.send_meeting(sample_meeting(calendar, title, &[&alex]), a.id, EditScope::Series, MeetingNotify::All).await.unwrap();
    assert_eq!(sent.error, None);
    let id = sent.event_id;

    let mut e = stored_meeting(&fx, id);
    e.attendees.push(dav_model::Attendee { name: Some("Sam".into()), email: sam.clone(), status: dav_model::AttendeeStatus::NeedsAction, role: "REQ-PARTICIPANT".into() });
    fx.engine.set_smtp_test_failures(&[&sam], &[]);
    let failed = fx.engine.send_meeting(e, a.id, EditScope::Series, MeetingNotify::AddedOrRemoved).await.unwrap();
    assert_eq!(failed.event_id, id);
    assert!(failed.error.clone().unwrap().starts_with("Your changes were saved, but some of the mail about them couldn't be sent:"), "{failed:?}");

    fx.engine.set_smtp_test_failures(&[], &[]);
    let again = fx.engine.send_meeting(stored_meeting(&fx, id), a.id, EditScope::Series, MeetingNotify::AddedOrRemoved).await.unwrap();
    assert_eq!((again.error.clone(), again.invited.clone()), (None, vec![sam.clone()]));
    let first = format!("Invitation: {title}");
    let update = format!("Updated invitation: {title}");
    exactly_meeting_mail(&[(&alex, &first, 1), (&alex, &update, 0), (&sam, &update, 1)]).await;
}

/// An attendee taken off a meeting, whose cancellation can't be sent while the others'
/// update goes: sending again sends only the cancellation.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn meeting_removed_attendee_gets_the_cancel_on_retry_and_nobody_a_duplicate() {
    if !enabled() {
        return;
    }
    let fx = fixture();
    let org = user("mtgorg");
    let a = fx.account(&org).await;
    let calendar = fx.engine.add_test_calendar().unwrap();
    let (alex, sam) = (user("alex"), user("sam"));
    let title = "Sample meeting three";
    let sent = fx.engine.send_meeting(sample_meeting(calendar, title, &[&alex, &sam]), a.id, EditScope::Series, MeetingNotify::All).await.unwrap();
    assert_eq!(sent.error, None);
    let id = sent.event_id;

    let mut e = stored_meeting(&fx, id);
    e.attendees.retain(|p| p.email != sam);
    fx.engine.set_smtp_test_failures(&[&sam], &[]);
    let failed = fx.engine.send_meeting(e, a.id, EditScope::Series, MeetingNotify::All).await.unwrap();
    assert_eq!((failed.invited.clone(), failed.cancelled.clone()), (vec![alex.clone()], vec![]));
    assert!(failed.error.is_some());

    fx.engine.set_smtp_test_failures(&[], &[]);
    let again = fx.engine.send_meeting(stored_meeting(&fx, id), a.id, EditScope::Series, MeetingNotify::All).await.unwrap();
    assert_eq!((again.error.clone(), again.invited.clone(), again.cancelled.clone()), (None, vec![], vec![sam.clone()]));
    let first = format!("Invitation: {title}");
    let update = format!("Updated invitation: {title}");
    let cancel = format!("Cancelled: {title}");
    exactly_meeting_mail(&[(&alex, &first, 1), (&alex, &update, 1), (&alex, &cancel, 0), (&sam, &first, 1), (&sam, &update, 0), (&sam, &cancel, 1)])
        .await;
}

/// Invitations that couldn't be sent to a meeting the organiser then deletes never go
/// out later.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn meeting_deleted_before_its_retry_sends_no_invitation() {
    if !enabled() {
        return;
    }
    let fx = fixture();
    let org = user("mtgorg");
    let a = fx.account(&org).await;
    let calendar = fx.engine.add_test_calendar().unwrap();
    let alex = user("alex");
    let title = "Sample meeting five";
    fx.engine.set_smtp_test_failures(&[&alex], &[]);
    let sent = fx.engine.send_meeting(sample_meeting(calendar, title, &[&alex]), a.id, EditScope::Series, MeetingNotify::All).await.unwrap();
    assert!(sent.error.is_some());
    fx.engine.set_smtp_test_failures(&[], &[]);
    // Deleted without telling anyone (nobody was told about it).
    fx.engine.cancel_meeting(sent.event_id, None, EditScope::Series, false).await.unwrap();
    fx.engine.send_waiting_meeting_mail().await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(raw_count(&alex, "INBOX", &format!("Invitation: {title}")).await, 0);
}

/// The server takes the invitation but its reply never comes: it may have gone, so it's
/// reported as such and never sent again by itself, at the next start either.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn meeting_unconfirmed_send_is_never_retried_by_itself() {
    if !enabled() {
        return;
    }
    let fx = fixture();
    let org = user("mtgorg");
    let a = fx.account(&org).await;
    let calendar = fx.engine.add_test_calendar().unwrap();
    let (alex, sam) = (user("alex"), user("sam"));
    let title = "Sample meeting four";
    fx.engine.set_smtp_test_failures(&[], &[&alex]);
    let sent = fx.engine.send_meeting(sample_meeting(calendar, title, &[&alex, &sam]), a.id, EditScope::Series, MeetingNotify::All).await.unwrap();
    assert!(sent.invited.is_empty());
    assert_eq!(sent.unconfirmed, vec![alex.clone(), sam.clone()]);
    let error = sent.error.clone().unwrap();
    assert!(error.contains("may have gone") && error.contains("won't send it again by itself"), "{error}");
    assert!(!error.contains("try again"), "{error}");

    fx.engine.set_smtp_test_failures(&[], &[]);
    fx.engine.send_waiting_meeting_mail().await;
    let subject = format!("Invitation: {title}");
    exactly_meeting_mail(&[(&alex, &subject, 1), (&sam, &subject, 1)]).await;
    // A new engine on the same database (the next start) leaves it alone too.
    let Fixture { engine, secrets, db, _dir } = fx;
    drop(engine);
    let engine = Engine::new(&db, secrets.clone()).unwrap();
    engine.start();
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(raw_count(&alex, "INBOX", &subject).await, 1);
    assert_eq!(raw_count(&sam, "INBOX", &subject).await, 1);
}
/// Importing from a Thunderbird profile: the saved password is decrypted, reaches the keychain
/// and logs in; the signature comes across; the Inbox syncs.
#[tokio::test]
#[ignore = "needs GreenMail (OTHERLOOK_TEST_IMAP=1)"]
async fn thunderbird_import_adds_account_and_signature() {
    if !enabled() {
        return;
    }
    // The `greenmail` fixture profile names `localhost`, and its saved login is for that origin
    // (the hostname is plain text in logins.json); point both at the host under test.
    let profile = tempfile::tempdir().unwrap();
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/thunderbird/greenmail");
    std::fs::copy(src.join("key4.db"), profile.path().join("key4.db")).unwrap();
    for file in ["logins.json", "prefs.js"] {
        let text = std::fs::read_to_string(src.join(file)).unwrap();
        std::fs::write(profile.path().join(file), text.replace("localhost", &test_host())).unwrap();
    }

    let fx = fixture();
    let scan = fx.engine.scan_thunderbird(profile.path(), None).unwrap();
    let alex = scan.accounts.iter().find(|a| a.key == "account1").expect("Alex's account is listed");
    assert_eq!(alex.input.email, "alex@example.com");
    assert_eq!(alex.status, otherlook_engine::import::thunderbird::TbStatus::Ready, "{:?}", alex.note);

    let open: otherlook_engine::oauth::OpenUrl = Arc::new(|_| Ok(()));
    let a = fx
        .engine
        .import_thunderbird_account(profile.path(), None, "account1", None, None, open)
        .await
        .unwrap();
    assert_eq!(a.email, "alex@example.com");
    assert_eq!(fx.secrets.get(a.id).unwrap(), "fixture-pass-1");

    let sigs: Vec<_> = fx
        .with(|s| s.list_signatures().unwrap())
        .into_iter()
        .filter(|s| s.account_id == Some(a.id))
        .collect();
    assert_eq!(sigs.len(), 1, "{sigs:?}");
    assert!(sigs[0].body_html.contains("Alex Example"), "{}", sigs[0].body_html);

    let mut events = fx.engine.subscribe();
    fx.engine.start();
    wait_event(&mut events, 30, |e| {
        matches!(e, EngineEvent::SyncStatus { account_id, status: SyncState::Idle { .. } } if *account_id == a.id)
    })
    .await;
    assert!(fx.role(a.id, FolderRole::Inbox).is_some());
}
