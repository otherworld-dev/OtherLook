use super::*;

/// What a database from before version 13 lacks, for the tests that fake an old one
/// (versions 16 and 17 included, as every such test rolls back past them too).
macro_rules! undo_13 {
    () => {
        "ALTER TABLE outbox DROP COLUMN transmitted_at; DROP INDEX messages_in_reply_to; ALTER TABLE messages DROP COLUMN answered_at; ALTER TABLE signatures DROP COLUMN design_json; DROP INDEX signatures_sync_id; DROP INDEX templates_sync_id; DROP INDEX rules_sync_id; ALTER TABLE signatures DROP COLUMN sync_id; ALTER TABLE templates DROP COLUMN sync_id; ALTER TABLE rules DROP COLUMN sync_id; DROP TABLE sync_accounts; DROP TABLE sync_state; DROP TABLE sync_exclusions;"
    };
}

pub(crate) fn account_input(email: &str) -> AccountInput {
    AccountInput {
        name: email.to_string(),
        email: email.to_string(),
        display_name: "Test User".into(),
        username: email.to_string(),
        imap_host: "imap.example.com".into(),
        imap_port: 993,
        imap_security: Security::Tls,
        smtp_host: "smtp.example.com".into(),
        smtp_port: 587,
        smtp_security: Security::StartTls,
        smtp_auth: SmtpAuth::SameAsIncoming,
        smtp_username: String::new(),
        accept_invalid_certs: false,
        color: Some("#0078d4".into()),
    }
}

pub(crate) fn addr(name: &str, email: &str) -> Address {
    Address {
        name: if name.is_empty() { None } else { Some(name.into()) },
        email: email.into(),
    }
}

/// A synced message with sensible defaults.
#[allow(clippy::too_many_arguments)]
pub(crate) fn msg(
    account_id: i64,
    folder_id: i64,
    uid: Option<u32>,
    message_id: &str,
    from: (&str, &str),
    subject: &str,
    body: &str,
    date: i64,
) -> NewMessage {
    NewMessage {
        account_id,
        folder_id,
        uid,
        is_read: false,
        is_flagged: false,
        is_draft: false,
        is_answered: false,
        size: body.len() as u32 + 100,
        internal_date: date + 5,
        parsed: ParsedMessage {
            subject: subject.into(),
            from: Some(addr(from.0, from.1)),
            to: vec![addr("Quinn", "quinn@owner.example")],
            cc: vec![],
            reply_to: vec![],
            date,
            message_id: Some(message_id.into()),
            in_reply_to: None,
            references: vec![],
            body_text: body.into(),
            body_html: Some(format!("<p>{body}</p>")),
            has_remote_images: false,
            attachments: vec![],
            snippet: body.chars().take(200).collect(),
            thread_id: message_id.into(),
        },
        raw: format!("Message-ID: <{message_id}>\r\nSubject: {subject}\r\n\r\n{body}\r\n").into_bytes(),
    }
}

/// Store with one account, Inbox (id `inbox`) and Trash; returns (store, account, inbox, trash).
pub(crate) fn setup() -> (Store, i64, i64, i64) {
    let s = Store::open_in_memory().unwrap();
    let a = s.insert_account(&account_input("quinn@owner.example")).unwrap();
    let inbox = s.upsert_folder(a.id, "INBOX", "Inbox", Some("/"), Some(FolderRole::Inbox)).unwrap();
    let trash = s.upsert_folder(a.id, "Trash", "Trash", Some("/"), Some(FolderRole::Trash)).unwrap();
    (s, a.id, inbox, trash)
}

pub(crate) fn fts_ok(s: &Store) {
    s.conn
        .execute("INSERT INTO messages_fts(messages_fts) VALUES ('integrity-check')", [])
        .expect("fts index matches messages table");
}

fn list(s: &Store, folder: i64, sort: SortOrder) -> Vec<MessageSummary> {
    s.list_messages(&ListQuery {
        folder_id: Some(folder),
        unified_inbox: false,
        sort,
        unread_only: false,
        flagged_only: false,
        offset: 0,
        limit: 100,
    })
    .unwrap()
}

fn search(s: &Store, text: &str) -> Vec<MessageSummary> {
    s.search(&SearchQuery {
        text: text.into(),
        account_id: None,
        folder_id: None,
        from: None,
        since: None,
        until: None,
        limit: 50,
    })
    .unwrap()
}

#[test]
fn store_migrates_and_reopens() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("nested").join("otherlook.db");
    {
        let s = Store::open(&path).unwrap();
        s.insert_account(&account_input("a@x.example")).unwrap();
        let mode: String = s.conn.query_row("PRAGMA journal_mode", [], |r| r.get(0)).unwrap();
        assert_eq!(mode, "wal");
        let fk: i64 = s.conn.query_row("PRAGMA foreign_keys", [], |r| r.get(0)).unwrap();
        assert_eq!(fk, 1);
    }
    let s = Store::open(&path).unwrap();
    let v: i64 = s.conn.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
    assert_eq!(v, MIGRATIONS.len() as i64);
    assert_eq!(s.list_accounts().unwrap().len(), 1);
}

/// Accounts from before version 12 keep sending as they did: with the incoming login.
#[test]
fn store_version_11_accounts_send_with_the_incoming_login() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v11.db");
    let id = {
        let s = Store::open(&path).unwrap();
        let id = s.insert_account(&account_input("sam@example.org")).unwrap().id;
        s.conn
            .execute_batch(
                concat!("ALTER TABLE accounts DROP COLUMN smtp_auth; ALTER TABLE accounts DROP COLUMN smtp_username;
                 ", undo_13!(), " PRAGMA user_version = 11;"),
            )
            .unwrap();
        id
    };
    let s = Store::open(&path).unwrap();
    let v: i64 = s.conn.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
    assert_eq!(v, MIGRATIONS.len() as i64);
    let a = s.get_account(id).unwrap();
    assert_eq!((a.smtp_auth, a.smtp_username.as_str()), (SmtpAuth::SameAsIncoming, ""));
    assert_eq!((a.username.as_str(), a.smtp_host.as_str()), ("sam@example.org", "smtp.example.com"));
    let cfg = crate::imap::ServerConfig::smtp(&a);
    assert_eq!(cfg.username, "sam@example.org", "signs in to SMTP as to IMAP");
}

/// Each outgoing sign-in mode round-trips, and only a separate one keeps a user name.
#[test]
fn store_outgoing_sign_in_modes() {
    let s = Store::open_in_memory().unwrap();
    let mut input = account_input("sam@example.org");
    input.smtp_auth = SmtpAuth::Separate;
    input.smtp_username = " relay ".into();
    let a = s.insert_account(&input).unwrap();
    assert_eq!((a.smtp_auth, a.smtp_username.as_str()), (SmtpAuth::Separate, "relay"));
    assert_eq!(crate::imap::ServerConfig::smtp(&a).username, "relay");
    assert_eq!(crate::imap::ServerConfig::imap(&a).username, "sam@example.org", "incoming untouched");

    let out = |auth| OutgoingInput {
        smtp_host: " smtp.example.net ".into(),
        smtp_port: 2525,
        smtp_security: Security::None,
        smtp_auth: auth,
        smtp_username: "relay".into(),
    };
    let none = s.set_account_outgoing(a.id, &out(SmtpAuth::None)).unwrap();
    assert_eq!((none.smtp_auth, none.smtp_username.as_str()), (SmtpAuth::None, ""));
    assert_eq!((none.smtp_host.as_str(), none.smtp_port, none.smtp_security), ("smtp.example.net", 2525, Security::None));
    assert_eq!(crate::imap::ServerConfig::smtp(&none).username, "", "no user name: no sign-in");
    let same = s.set_account_outgoing(a.id, &out(SmtpAuth::SameAsIncoming)).unwrap();
    assert_eq!((same.smtp_auth, same.smtp_username.as_str()), (SmtpAuth::SameAsIncoming, ""));
    assert_eq!(crate::imap::ServerConfig::smtp(&same).username, "sam@example.org");
    // Nothing else changed.
    assert_eq!(
        (&same.name, &same.email, &same.username, &same.imap_host, same.imap_port, same.imap_security, same.sort_order),
        (&a.name, &a.email, &a.username, &a.imap_host, a.imap_port, a.imap_security, a.sort_order)
    );
    assert!(matches!(s.set_account_outgoing(999, &out(SmtpAuth::None)), Err(Error::NotFound(_))));
}
#[test]
fn store_accounts_insert_list_get() {
    let s = Store::open_in_memory().unwrap();
    let a = s.insert_account(&account_input("a@x.example")).unwrap();
    let b = s.insert_account(&account_input("b@x.example")).unwrap();
    assert_eq!(a.sort_order, 0);
    assert_eq!(b.sort_order, 1);
    assert_eq!(a.imap_security, Security::Tls);
    assert_eq!(a.smtp_security, Security::StartTls);
    assert_eq!(a.color.as_deref(), Some("#0078d4"));
    let all = s.list_accounts().unwrap();
    assert_eq!(all.iter().map(|x| x.email.as_str()).collect::<Vec<_>>(), ["a@x.example", "b@x.example"]);
    assert_eq!(s.get_account(b.id).unwrap().email, "b@x.example");
    assert!(matches!(s.get_account(999), Err(Error::NotFound(_))));
}

#[test]
fn store_delete_account_cascades() {
    let (s, a, inbox, _) = setup();
    let id = s.upsert_message(&msg(a, inbox, Some(1), "m1@x", ("Bob", "bob@x.example"), "Hello", "body words", 100)).unwrap();
    s.add_rule(&Rule { id: None, account_id: a, from_email: "spam@x.example".into(), action: RuleAction::Delete, sync_id: None }).unwrap();
    s.save_signature(&Signature {
        id: None,
        name: "Work".into(),
        body_html: "<p>Quinn</p>".into(),
        account_id: Some(a),
        default_new: true,
        default_reply: false,
        sync_id: None,
        design_json: None,
    })
    .unwrap();
    s.enqueue(&Action::Expunge { account_id: a, folder_path: "INBOX".into(), targets: vec![] }).unwrap();

    s.delete_account(a).unwrap();
    assert!(s.list_folders(None).unwrap().is_empty());
    assert!(matches!(s.get_message(id), Err(Error::NotFound(_))));
    assert!(matches!(s.get_raw(id), Err(Error::NotFound(_))));
    assert!(s.rules_for(a).unwrap().is_empty());
    assert!(s.list_signatures().unwrap().is_empty());
    assert!(s.pending_actions().unwrap().is_empty());
    assert!(search(&s, "words").is_empty());
    fts_ok(&s);
    assert!(matches!(s.delete_account(a), Err(Error::NotFound(_))));
}

#[test]
fn store_folders_upsert_roles_and_sync_state() {
    let (s, a, inbox, trash) = setup();
    // Upsert by path returns the same id and keeps the role when none given.
    let again = s.upsert_folder(a, "INBOX", "Inbox", Some("/"), None).unwrap();
    assert_eq!(again, inbox);
    assert_eq!(s.get_folder(inbox).unwrap().role, Some(FolderRole::Inbox));
    let sub = s.upsert_folder(a, "INBOX/Receipts", "Receipts", Some("/"), None).unwrap();

    assert_eq!(s.folder_by_role(a, FolderRole::Trash).unwrap().unwrap().id, trash);
    assert!(s.folder_by_role(a, FolderRole::Archive).unwrap().is_none());
    assert_eq!(s.folder_by_path(a, "INBOX/Receipts").unwrap().unwrap().id, sub);
    assert!(s.folder_by_path(a, "Nope").unwrap().is_none());

    let folders = s.list_folders(Some(a)).unwrap();
    assert_eq!(folders.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(), ["INBOX", "Trash", "INBOX/Receipts"]);

    assert_eq!(s.folder_sync_state(inbox).unwrap().uidvalidity, None);
    s.set_folder_sync_state(inbox, &FolderSyncState { uidvalidity: Some(7), uidnext: Some(42), last_sync: Some(1000) }).unwrap();
    let st = s.folder_sync_state(inbox).unwrap();
    assert_eq!((st.uidvalidity, st.uidnext, st.last_sync), (Some(7), Some(42), Some(1000)));

    s.upsert_message(&msg(a, sub, Some(1), "r@x", ("Shop", "shop@x.example"), "Receipt", "thanks", 1)).unwrap();
    s.delete_folder(sub).unwrap();
    assert!(matches!(s.get_folder(sub), Err(Error::NotFound(_))));
    assert!(matches!(s.delete_folder(sub), Err(Error::NotFound(_))));
    fts_ok(&s);
}

#[test]
fn store_upsert_same_uid_keeps_one_row() {
    let (s, a, inbox, _) = setup();
    let id1 = s.upsert_message(&msg(a, inbox, Some(5), "m@x", ("Bob", "bob@x.example"), "First", "one", 100)).unwrap();
    let mut m = msg(a, inbox, Some(5), "m@x", ("Bob", "bob@x.example"), "Second", "two", 100);
    m.is_read = true;
    let id2 = s.upsert_message(&m).unwrap();
    assert_eq!(id1, id2);
    let rows = list(&s, inbox, SortOrder::DateDesc);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].subject, "Second");
    assert!(rows[0].is_read);
    assert_eq!(s.folder_uids(inbox).unwrap(), vec![5]);
    // FTS follows the update.
    assert!(search(&s, "First").is_empty());
    assert_eq!(search(&s, "Second").len(), 1);
    fts_ok(&s);
}

#[test]
fn store_pending_row_adopted_by_message_id() {
    let (s, a, inbox, trash) = setup();
    let id = s.upsert_message(&msg(a, inbox, Some(9), "keep@x", ("Bob", "bob@x.example"), "Hi", "body", 100)).unwrap();
    s.move_local(&[id], trash).unwrap();
    assert_eq!(s.folder_uids(trash).unwrap(), Vec::<u32>::new());
    // Sync later sees the message in Trash with a new uid: the local row takes it.
    let id2 = s.upsert_message(&msg(a, trash, Some(77), "keep@x", ("Bob", "bob@x.example"), "Hi", "body", 100)).unwrap();
    assert_eq!(id, id2);
    assert_eq!(s.folder_uids(trash).unwrap(), vec![77]);
    assert_eq!(list(&s, trash, SortOrder::DateDesc).len(), 1);
}

#[test]
fn store_date_falls_back_to_internal_date() {
    let (s, a, inbox, _) = setup();
    let mut m = msg(a, inbox, Some(1), "d@x", ("Bob", "bob@x.example"), "No date", "x", 0);
    m.internal_date = 12345;
    let id = s.upsert_message(&m).unwrap();
    assert_eq!(s.get_message(id).unwrap().summary.date, 12345);
}

#[test]
fn store_list_messages_sort_filter_page() {
    let (s, a, inbox, _) = setup();
    s.upsert_message(&msg(a, inbox, Some(1), "1@x", ("zed", "zed@x.example"), "A", "a", 300)).unwrap();
    s.upsert_message(&msg(a, inbox, Some(2), "2@x", ("Alice", "alice@x.example"), "B", "b", 100)).unwrap();
    s.upsert_message(&msg(a, inbox, Some(3), "3@x", ("", "bob@x.example"), "C", "c", 200)).unwrap();
    let id4 = s.upsert_message(&msg(a, inbox, Some(4), "4@x", ("alice", "alice@x.example"), "D", "d", 400)).unwrap();

    let by_date: Vec<_> = list(&s, inbox, SortOrder::DateDesc).into_iter().map(|m| m.subject).collect();
    assert_eq!(by_date, ["D", "A", "C", "B"]);
    let asc: Vec<_> = list(&s, inbox, SortOrder::DateAsc).into_iter().map(|m| m.subject).collect();
    assert_eq!(asc, ["B", "C", "A", "D"]);
    // Sender: lower(name or email), then date desc.
    let by_sender: Vec<_> = list(&s, inbox, SortOrder::Sender).into_iter().map(|m| m.subject).collect();
    assert_eq!(by_sender, ["D", "B", "C", "A"]);

    s.set_read(&[id4], true).unwrap();
    s.set_flagged(&[id4], true).unwrap();
    let mut q = ListQuery {
        folder_id: Some(inbox),
        unified_inbox: false,
        sort: SortOrder::DateDesc,
        unread_only: true,
        flagged_only: false,
        offset: 0,
        limit: 100,
    };
    assert_eq!(s.list_messages(&q).unwrap().len(), 3);
    q.unread_only = false;
    q.flagged_only = true;
    assert_eq!(s.list_messages(&q).unwrap().len(), 1);
    q.flagged_only = false;
    q.offset = 1;
    q.limit = 2;
    let page: Vec<_> = s.list_messages(&q).unwrap().into_iter().map(|m| m.subject).collect();
    assert_eq!(page, ["A", "C"]);
    q.folder_id = None;
    assert!(matches!(s.list_messages(&q), Err(Error::Invalid(_))));
}

#[test]
fn store_unified_inbox_lists_all_inboxes() {
    let (s, a, inbox, trash) = setup();
    let b = s.insert_account(&account_input("b@x.example")).unwrap().id;
    let inbox_b = s.upsert_folder(b, "INBOX", "Inbox", None, Some(FolderRole::Inbox)).unwrap();
    s.upsert_message(&msg(a, inbox, Some(1), "1@x", ("A", "a@x.example"), "in A", "x", 100)).unwrap();
    s.upsert_message(&msg(b, inbox_b, Some(1), "2@x", ("B", "b@x.example"), "in B", "x", 200)).unwrap();
    s.upsert_message(&msg(a, trash, Some(1), "3@x", ("C", "c@x.example"), "trash", "x", 300)).unwrap();
    let rows = s
        .list_messages(&ListQuery {
            folder_id: None,
            unified_inbox: true,
            sort: SortOrder::DateDesc,
            unread_only: false,
            flagged_only: false,
            offset: 0,
            limit: 0,
        })
        .unwrap();
    let subjects: Vec<_> = rows.iter().map(|m| m.subject.as_str()).collect();
    assert_eq!(subjects, ["in B", "in A"]);
}

#[test]
fn store_get_message_detail_and_raw() {
    let (s, a, inbox, _) = setup();
    let mut m = msg(a, inbox, Some(1), "d@x", ("Bob", "bob@x.example"), "Detail", "body text", 100);
    m.parsed.cc = vec![addr("", "carol@x.example")];
    m.parsed.references = vec!["a@x".into(), "b@x".into()];
    m.parsed.in_reply_to = Some("b@x".into());
    m.parsed.attachments = vec![AttachmentInfo {
        index: 0,
        filename: "report.pdf".into(),
        mime_type: "application/pdf".into(),
        size: 1234,
        content_id: None,
        inline: false,
    }];
    let id = s.upsert_message(&m).unwrap();
    let d = s.get_message(id).unwrap();
    assert_eq!(d.summary.subject, "Detail");
    assert!(d.summary.has_attachments);
    assert_eq!(d.from.name.as_deref(), Some("Bob"));
    assert_eq!(d.to[0].email, "quinn@owner.example");
    assert_eq!(d.summary.to_display, "Quinn");
    assert_eq!(d.cc[0].email, "carol@x.example");
    assert_eq!(d.message_id.as_deref(), Some("d@x"));
    assert_eq!(d.in_reply_to.as_deref(), Some("b@x"));
    assert_eq!(d.references, vec!["a@x".to_string(), "b@x".to_string()]);
    assert_eq!(d.attachments[0].filename, "report.pdf");
    assert_eq!(d.body_html.as_deref(), Some("<p>body text</p>"));
    assert_eq!(s.get_raw(id).unwrap(), m.raw);
    assert!(matches!(s.get_message(999), Err(Error::NotFound(_))));
}

#[test]
fn store_get_message_inlines_cid_images() {
    let (s, a, inbox, _) = setup();
    let raw = b"Message-ID: <cid@x>\r\nSubject: Logo\r\nMIME-Version: 1.0\r\n\
Content-Type: multipart/related; boundary=\"b\"\r\n\r\n\
--b\r\nContent-Type: text/html\r\n\r\n<img src=\"cid:logo@x\">\r\n\
--b\r\nContent-Type: image/png\r\nContent-ID: <logo@x>\r\nContent-Transfer-Encoding: base64\r\n\r\naGVsbG8=\r\n\
--b--\r\n";
    let mut m = msg(a, inbox, Some(1), "cid@x", ("Bob", "bob@x.example"), "Logo", "", 100);
    m.parsed.body_html = Some("<img src=\"cid:logo@x\"><img data-remote-src=\"cid:logo@x\">".into());
    m.raw = raw.to_vec();
    let id = s.upsert_message(&m).unwrap();
    let html = s.get_message(id).unwrap().body_html.unwrap();
    assert_eq!(
        html,
        "<img src=\"data:image/png;base64,aGVsbG8=\"><img src=\"data:image/png;base64,aGVsbG8=\">"
    );
}

#[test]
fn store_thread_spans_folders_oldest_first() {
    let (s, a, inbox, trash) = setup();
    let mut m1 = msg(a, inbox, Some(1), "t1@x", ("Bob", "bob@x.example"), "Plan", "x", 100);
    m1.parsed.thread_id = "t1@x".into();
    let mut m2 = msg(a, trash, Some(1), "t2@x", ("Quinn", "quinn@owner.example"), "Re: Plan", "x", 200);
    m2.parsed.thread_id = "t1@x".into();
    let mut m3 = msg(a, inbox, Some(2), "t3@x", ("Bob", "bob@x.example"), "Re: Plan", "x", 300);
    m3.parsed.thread_id = "t1@x".into();
    let other = msg(a, inbox, Some(3), "o@x", ("Bob", "bob@x.example"), "Other", "x", 150);
    let id1 = s.upsert_message(&m1).unwrap();
    let id2 = s.upsert_message(&m2).unwrap();
    let id3 = s.upsert_message(&m3).unwrap();
    s.upsert_message(&other).unwrap();
    let t: Vec<_> = s.thread(id3).unwrap().into_iter().map(|m| m.id).collect();
    assert_eq!(t, [id1, id2, id3]);
    assert!(matches!(s.thread(999), Err(Error::NotFound(_))));
}

#[test]
fn store_search_body_sender_prefix_and_filters() {
    let (s, a, inbox, trash) = setup();
    s.upsert_message(&msg(a, inbox, Some(1), "1@x", ("Acme Billing", "billing@acme.example"), "Your invoice", "Amount due £40 for October", 100)).unwrap();
    s.upsert_message(&msg(a, inbox, Some(2), "2@x", ("Bob", "bob@x.example"), "Lunch", "Pizza on Friday?", 200)).unwrap();
    s.upsert_message(&msg(a, trash, Some(1), "3@x", ("Bob", "bob@x.example"), "Old", "Friday again", 50)).unwrap();

    // Body word.
    assert_eq!(search(&s, "pizza").len(), 1);
    // Sender name and email.
    assert_eq!(search(&s, "acme")[0].subject, "Your invoice");
    assert_eq!(search(&s, "billing@acme.example")[0].subject, "Your invoice");
    // Prefix match.
    assert_eq!(search(&s, "invo")[0].subject, "Your invoice");
    // Words are ANDed; newest first.
    assert_eq!(search(&s, "friday bob").iter().map(|m| m.subject.as_str()).collect::<Vec<_>>(), ["Lunch", "Old"]);
    assert!(search(&s, "pizza acme").is_empty());
    // FTS syntax in user input is harmless.
    assert!(search(&s, "\"unbalanced OR NEAR( * -x").is_empty());
    assert_eq!(search(&s, "  ").len(), 3);
    // Filters.
    let q = |text: &str, folder: Option<i64>, from: Option<&str>, since: Option<i64>, until: Option<i64>| {
        s.search(&SearchQuery {
            text: text.into(),
            account_id: Some(a),
            folder_id: folder,
            from: from.map(Into::into),
            since,
            until,
            limit: 0,
        })
        .unwrap()
        .len()
    };
    assert_eq!(q("friday", Some(inbox), None, None, None), 1);
    assert_eq!(q("friday", None, None, Some(100), None), 1);
    assert_eq!(q("friday", None, None, None, Some(100)), 1);
    // Only a `from` filter, no text.
    assert_eq!(q("", None, Some("BOB@"), None, None), 2);
    assert_eq!(q("", None, Some("Acme Bill"), None, None), 1);
    assert_eq!(q("", None, Some("100%"), None, None), 0);
}

#[test]
fn store_fts_follows_move_and_delete() {
    let (s, a, inbox, trash) = setup();
    let id = s.upsert_message(&msg(a, inbox, Some(1), "1@x", ("Bob", "bob@x.example"), "Quarterly", "numbers", 100)).unwrap();
    s.move_local(&[id], trash).unwrap();
    let hits = search(&s, "quarterly");
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].folder_id, trash);
    fts_ok(&s);
    s.delete_local(&[id]).unwrap();
    assert!(search(&s, "quarterly").is_empty());
    fts_ok(&s);
    // A new message never inherits the deleted one's index entries.
    s.upsert_message(&msg(a, inbox, Some(2), "2@x", ("Eve", "eve@x.example"), "Other", "text", 100)).unwrap();
    assert!(search(&s, "quarterly").is_empty());
    fts_ok(&s);
}

#[test]
fn store_unread_counts_follow_set_read() {
    let (s, a, inbox, _) = setup();
    let id1 = s.upsert_message(&msg(a, inbox, Some(1), "1@x", ("B", "b@x.example"), "1", "x", 1)).unwrap();
    let id2 = s.upsert_message(&msg(a, inbox, Some(2), "2@x", ("B", "b@x.example"), "2", "x", 2)).unwrap();
    let f = s.get_folder(inbox).unwrap();
    assert_eq!((f.unread, f.total), (2, 2));
    s.set_read(&[id1, id2], true).unwrap();
    let f = s.get_folder(inbox).unwrap();
    assert_eq!((f.unread, f.total), (0, 2));
    s.set_read(&[id2], false).unwrap();
    let listed = s.list_folders(Some(a)).unwrap();
    let f = listed.iter().find(|f| f.id == inbox).unwrap();
    assert_eq!((f.unread, f.total), (1, 2));
}

#[test]
fn store_sync_helpers() {
    let (s, a, inbox, _) = setup();
    for uid in [3u32, 1, 2] {
        s.upsert_message(&msg(a, inbox, Some(uid), &format!("{uid}@x"), ("B", "b@x.example"), "s", "x", uid as i64)).unwrap();
    }
    assert_eq!(s.folder_uids(inbox).unwrap(), vec![1, 2, 3]);
    assert!(s.set_flags_by_uid(inbox, 2, ServerFlags { read: true, flagged: true, answered: false }).unwrap());
    assert!(!s.set_flags_by_uid(inbox, 2, ServerFlags { read: true, flagged: true, answered: false }).unwrap());
    let flagged: Vec<_> = list(&s, inbox, SortOrder::DateDesc).into_iter().filter(|m| m.is_flagged && m.is_read).collect();
    assert_eq!(flagged.len(), 1);
    // A reply made in another client comes down as \Answered.
    assert!(s.set_flags_by_uid(inbox, 2, ServerFlags { read: true, flagged: true, answered: true }).unwrap());
    let answered: Vec<_> = list(&s, inbox, SortOrder::DateDesc).into_iter().filter(|m| m.is_answered).collect();
    assert_eq!(answered.len(), 1);
    assert_eq!(s.remove_uids(inbox, &[1, 3, 99]).unwrap(), 2);
    assert_eq!(s.folder_uids(inbox).unwrap(), vec![2]);
    assert_eq!(s.clear_folder(inbox).unwrap(), 1);
    assert!(s.folder_uids(inbox).unwrap().is_empty());
    fts_ok(&s);
}

#[test]
fn store_folder_modseq() {
    let (s, _, inbox, _) = setup();
    assert_eq!(s.folder_modseq(inbox).unwrap(), None);
    s.set_folder_modseq(inbox, Some(1_234_567_890_123)).unwrap();
    assert_eq!(s.folder_modseq(inbox).unwrap(), Some(1_234_567_890_123));
    // A UIDVALIDITY reset forgets it with the messages.
    s.clear_folder(inbox).unwrap();
    assert_eq!(s.folder_modseq(inbox).unwrap(), None);
    assert!(matches!(s.folder_modseq(999), Err(Error::NotFound(_))));
    assert!(matches!(s.set_folder_modseq(999, None), Err(Error::NotFound(_))));
}

#[test]
fn store_skipped_uids() {
    let (s, _, inbox, trash) = setup();
    s.skip_uid(inbox, 7, "timed out").unwrap();
    s.skip_uid(inbox, 3, "parser crashed").unwrap();
    s.skip_uid(trash, 7, "x").unwrap();
    s.skip_uid(inbox, 7, "timed out again").unwrap();
    let rows = s.skipped_uids(inbox).unwrap();
    assert_eq!(rows.iter().map(|(u, r, _)| (*u, r.as_str())).collect::<Vec<_>>(), [(3, "parser crashed"), (7, "timed out again")]);
    assert!(rows.iter().all(|(_, _, at)| (now() - at).abs() < 60));
    s.unskip_uids(inbox, &[3, 99]).unwrap();
    assert_eq!(s.skipped_uids(inbox).unwrap().len(), 1);
    // A UIDVALIDITY reset forgets them; deleting the folder too.
    s.clear_folder(inbox).unwrap();
    assert!(s.skipped_uids(inbox).unwrap().is_empty());
    s.delete_folder(trash).unwrap();
    let left: i64 = s.conn.query_row("SELECT COUNT(*) FROM skipped_uids", [], |r| r.get(0)).unwrap();
    assert_eq!(left, 0);
}

#[test]
fn store_message_ids_from_sender_case_insensitive() {
    let (s, a, inbox, trash) = setup();
    let id1 = s.upsert_message(&msg(a, inbox, Some(1), "1@x", ("N", "News@Shop.example"), "1", "x", 1)).unwrap();
    let id2 = s.upsert_message(&msg(a, inbox, Some(2), "2@x", ("N", "news@shop.example"), "2", "x", 2)).unwrap();
    s.upsert_message(&msg(a, inbox, Some(3), "3@x", ("B", "bob@x.example"), "3", "x", 3)).unwrap();
    s.upsert_message(&msg(a, trash, Some(1), "4@x", ("N", "news@shop.example"), "4", "x", 4)).unwrap();
    assert_eq!(s.message_ids_from_sender(inbox, "NEWS@shop.example").unwrap(), vec![id2, id1]);
}

#[test]
fn store_suggest_addresses() {
    let (s, a, inbox, _) = setup();
    let mut m = msg(a, inbox, Some(1), "1@x", ("Bob Smith", "bob@x.example"), "1", "x", 1);
    m.parsed.cc = vec![addr("Carol Jones", "Carol@Y.example")];
    s.upsert_message(&m).unwrap();
    s.upsert_message(&msg(a, inbox, Some(2), "2@x", ("Bob Smith", "bob@x.example"), "2", "x", 2)).unwrap();
    s.upsert_message(&msg(a, inbox, Some(3), "3@x", ("Bobby", "bobby@z.example"), "3", "x", 3)).unwrap();
    // Re-syncing an existing message does not inflate counts.
    s.upsert_message(&msg(a, inbox, Some(3), "3@x", ("Bobby", "bobby@z.example"), "3", "x", 3)).unwrap();
    s.upsert_message(&msg(a, inbox, Some(3), "3@x", ("Bobby", "bobby@z.example"), "3", "x", 3)).unwrap();

    let bob = s.suggest_addresses("bob", 10).unwrap();
    assert_eq!(bob.iter().map(|x| x.email.as_str()).collect::<Vec<_>>(), ["bob@x.example", "bobby@z.example"]);
    assert_eq!(bob[0].name.as_deref(), Some("Bob Smith"));
    // Word in the name, case-insensitive; emails lower-cased.
    let jones = s.suggest_addresses("JON", 10).unwrap();
    assert_eq!(jones.len(), 1);
    assert_eq!(jones[0].email, "carol@y.example");
    // Recipients count too; limit applies.
    assert_eq!(s.suggest_addresses("quinn", 10).unwrap()[0].email, "quinn@owner.example");
    assert_eq!(s.suggest_addresses("", 2).unwrap().len(), 2);
    assert!(s.suggest_addresses("%", 10).unwrap().is_empty());
}

#[test]
fn store_targets_capture_location() {
    let (s, a, inbox, trash) = setup();
    let id1 = s.upsert_message(&msg(a, inbox, Some(4), "1@x", ("B", "b@x.example"), "1", "x", 1)).unwrap();
    let id2 = s.upsert_message(&msg(a, inbox, Some(5), "2@x", ("B", "b@x.example"), "2", "x", 2)).unwrap();
    s.move_local(&[id2], trash).unwrap();
    let t = s.targets(&[id1, id2]).unwrap();
    assert_eq!(t[0], (a, "INBOX".to_string(), ActionTarget { uid: Some(4), message_id: Some("1@x".into()), uidvalidity: None, size: Some(101) }));
    assert_eq!(t[1], (a, "Trash".to_string(), ActionTarget { uid: None, message_id: Some("2@x".into()), uidvalidity: None, size: Some(101) }));
    assert!(matches!(s.targets(&[id1, 999]), Err(Error::NotFound(_))));
    assert!(matches!(s.move_local(&[id1], 999), Err(Error::NotFound(_))));

    // Once the folder has been synced, targets carry its UIDVALIDITY.
    s.set_folder_sync_state(inbox, &FolderSyncState { uidvalidity: Some(77), uidnext: Some(6), last_sync: None }).unwrap();
    assert_eq!(s.targets(&[id1]).unwrap()[0].2.uidvalidity, Some(77));
    // Actions queued before uidvalidity was recorded still load, with none.
    let old: Action = serde_json::from_str(
        r#"{"type":"expunge","accountId":1,"folderPath":"INBOX","targets":[{"uid":4,"messageId":null}]}"#,
    )
    .unwrap();
    assert!(matches!(&old, Action::Expunge { targets, .. } if targets[0].uidvalidity.is_none() && targets[0].uid == Some(4)));
}

#[test]
fn store_action_queue() {
    let (s, a, _, _) = setup();
    let act = Action::SetFlags {
        account_id: a,
        folder_path: "INBOX".into(),
        targets: vec![ActionTarget { uid: Some(1), message_id: None, uidvalidity: None, size: None }],
        read: Some(true),
        flagged: None,
        answered: None,
    };
    let id1 = s.enqueue(&act).unwrap();
    let id2 = s.enqueue(&Action::AppendDraft { account_id: a, folder_path: "Drafts".into(), raw_base64: "eA==".into() }).unwrap();
    let pending = s.pending_actions().unwrap();
    assert_eq!(pending.len(), 2);
    assert_eq!(pending[0], (id1, act, 0));
    s.retry_action(id1, "timeout").unwrap();
    assert_eq!(s.pending_actions().unwrap()[0].2, 1);
    s.fail_action(id1, "refused").unwrap();
    s.complete_action(id2).unwrap();
    assert!(s.pending_actions().unwrap().is_empty());
    let (attempts, err, status): (u32, String, String) = s
        .conn
        .query_row("SELECT attempts, last_error, status FROM actions WHERE id = ?1", [id1], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .unwrap();
    assert_eq!((attempts, err.as_str(), status.as_str()), (2, "refused", "failed"));
    assert!(matches!(s.fail_action(999, "x"), Err(Error::NotFound(_))));
}

fn sig_with(body_html: String, design_json: Option<String>) -> Signature {
    Signature { id: None, name: "Work".into(), body_html, account_id: None, default_new: false, default_reply: false, sync_id: None, design_json }
}

#[test]
fn signature_design_round_trips() {
    let (s, _, _, _) = setup();
    let design = Some("{\"v\":1,\"layout\":\"accentBar\"}".to_string());
    let id = s.save_signature(&sig_with("<p>Alex Example</p>".into(), design.clone())).unwrap();
    let got = s.list_signatures().unwrap();
    assert_eq!(got[0].design_json, design);
    let mut custom = got[0].clone();
    custom.design_json = None;
    s.save_signature(&custom).unwrap();
    assert_eq!(s.list_signatures().unwrap()[0].design_json, None);
    assert_eq!(s.list_signatures().unwrap()[0].id, Some(id));
}

/// Settings sync refuses an item over 64 KiB and that stops the whole push, so a
/// signature too big to sync is never saved.
#[test]
fn signature_over_size_limit_is_refused() {
    let (s, _, _, _) = setup();
    let err = s.save_signature(&sig_with("x".repeat(57 * 1024), None)).unwrap_err();
    assert!(err.to_string().contains("This signature is too big to sync. Use a smaller picture."), "{err}");
    assert!(s.list_signatures().unwrap().is_empty());
    // The design counts too.
    let half = "x".repeat(29 * 1024);
    assert!(s.save_signature(&sig_with(half.clone(), Some(half))).is_err());
}

fn big_template(len: usize) -> Template {
    Template { id: None, name: "Thanks".into(), subject: "Re".into(), body_html: "x".repeat(len), sync_id: None }
}

/// Templates are synced items with the same 64 KiB cap, and can now hold pictures.
#[test]
fn template_over_size_limit_is_refused() {
    let (s, _, _, _) = setup();
    let err = s.save_template(&big_template(57 * 1024)).unwrap_err();
    assert!(err.to_string().contains("This template is too big to sync. Use a smaller picture."), "{err}");
    assert!(s.list_templates().unwrap().is_empty());
    s.save_template(&big_template(crate::store::MAX_SIGNATURE_BYTES - "Thanks".len() - "Re".len())).unwrap();
}

/// What another device already synced is kept, whatever its size: refusing it on pull would
/// fail every sync pass on this device for good.
#[test]
fn synced_items_over_the_limit_are_still_stored() {
    let (s, _, _, _) = setup();
    s.store_signature(&sig_with("x".repeat(60 * 1024), None)).unwrap();
    s.store_template(&big_template(60 * 1024)).unwrap();
    assert_eq!(s.list_signatures().unwrap().len(), 1);
    assert_eq!(s.list_templates().unwrap().len(), 1);
}

#[test]
fn signature_at_limit_is_saved() {
    let (s, _, _, _) = setup();
    let body = "x".repeat(crate::store::MAX_SIGNATURE_BYTES - "Work".len());
    s.save_signature(&sig_with(body, None)).unwrap();
}

#[test]
fn store_settings_signatures_templates_rules() {
    let (s, a, _, _) = setup();
    s.set_setting("theme", "dark").unwrap();
    s.set_setting("theme", "light").unwrap();
    s.set_setting("ribbon.mode", "slim").unwrap();
    let set = s.get_settings().unwrap();
    assert_eq!(set.len(), 2);
    assert_eq!(set["theme"], "light");
    assert_eq!(s.get_setting("ribbon.mode").unwrap().as_deref(), Some("slim"));
    assert_eq!(s.get_setting("missing").unwrap(), None);

    let mut sig = Signature { id: None, name: "Work".into(), body_html: "<p>A</p>".into(), account_id: Some(a), default_new: true, default_reply: false, sync_id: None, design_json: None };
    let sid = s.save_signature(&sig).unwrap();
    sig.id = Some(sid);
    sig.body_html = "<p>B</p>".into();
    assert_eq!(s.save_signature(&sig).unwrap(), sid);
    let sigs = s.list_signatures().unwrap();
    assert_eq!(sigs.len(), 1);
    assert_eq!(sigs[0].body_html, "<p>B</p>");
    assert!(sigs[0].default_new);
    sig.id = Some(999);
    assert!(matches!(s.save_signature(&sig), Err(Error::NotFound(_))));
    s.delete_signature(sid).unwrap();
    assert!(s.list_signatures().unwrap().is_empty());

    let mut t = Template { id: None, name: "Thanks".into(), subject: "Re".into(), body_html: "Thanks!".into(), sync_id: None };
    let tid = s.save_template(&t).unwrap();
    t.id = Some(tid);
    t.name = "Thank you".into();
    s.save_template(&t).unwrap();
    assert_eq!(s.list_templates().unwrap()[0].name, "Thank you");
    s.delete_template(tid).unwrap();
    assert!(matches!(s.delete_template(tid), Err(Error::NotFound(_))));

    let r = Rule { id: None, account_id: a, from_email: " Spam@X.example ".into(), action: RuleAction::Delete, sync_id: None };
    let rid = s.add_rule(&r).unwrap();
    assert_eq!(s.add_rule(&r).unwrap(), rid);
    let rules = s.rules_for(a).unwrap();
    assert_eq!(rules.len(), 1);
    assert_eq!(rules[0].from_email, "spam@x.example");
    s.delete_rule(rid).unwrap();
    assert!(s.rules_for(a).unwrap().is_empty());
}

#[test]
fn store_transaction_rolls_back_on_error() {
    let (s, a, inbox, _) = setup();
    let r: Result<()> = s.transaction(|s| {
        s.upsert_message(&msg(a, inbox, Some(1), "1@x", ("B", "b@x.example"), "1", "x", 1))?;
        s.transaction(|s| {
            s.set_setting("k", "v")?;
            Err(Error::Invalid("boom".into()))
        })
    });
    assert!(r.is_err());
    assert!(s.folder_uids(inbox).unwrap().is_empty());
    assert_eq!(s.get_setting("k").unwrap(), None);
    assert!(s.conn.is_autocommit());
}

#[test]
fn store_file_backed_shared_by_two_connections() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("otherlook.db");
    let app = Store::open(&path).unwrap();
    let mcp = Store::open(&path).unwrap();
    let a = app.insert_account(&account_input("a@x.example")).unwrap().id;
    let inbox = app.upsert_folder(a, "INBOX", "Inbox", None, Some(FolderRole::Inbox)).unwrap();
    let id = app.upsert_message(&msg(a, inbox, Some(1), "1@x", ("B", "b@x.example"), "Shared", "hello", 1)).unwrap();

    // The second connection sees the first one's writes and can write back.
    assert_eq!(mcp.search(&SearchQuery { text: "shared".into(), account_id: None, folder_id: None, from: None, since: None, until: None, limit: 10 }).unwrap().len(), 1);
    mcp.transaction(|s| {
        s.set_read(&[id], true)?;
        s.enqueue(&Action::SetFlags { account_id: a, folder_path: "INBOX".into(), targets: vec![], read: Some(true), flagged: None, answered: None })
    })
    .unwrap();
    assert!(app.get_message(id).unwrap().summary.is_read);
    assert_eq!(app.pending_actions().unwrap().len(), 1);

    // Both writing at once from separate threads: no "database is locked".
    let p1 = path.clone();
    let p2 = path.clone();
    let writer = move |p: std::path::PathBuf, base: u32| {
        move || {
            let s = Store::open(&p).unwrap();
            for i in 0..100u32 {
                s.transaction(|s| {
                    s.upsert_message(&msg(a, inbox, Some(base + i), &format!("{base}-{i}@x"), ("W", "w@x.example"), "w", "concurrent", 1))?;
                    s.enqueue(&Action::Expunge { account_id: a, folder_path: "INBOX".into(), targets: vec![] })
                })
                .unwrap();
                // Interleave reads.
                s.list_folders(None).unwrap();
            }
        }
    };
    let t1 = std::thread::spawn(writer(p1, 1000));
    let t2 = std::thread::spawn(writer(p2, 2000));
    t1.join().unwrap();
    t2.join().unwrap();
    assert_eq!(app.get_folder(inbox).unwrap().total, 201);
    assert_eq!(mcp.pending_actions().unwrap().len(), 201);
    fts_ok(&app);
}

#[test]
fn store_rename_folder_tree_moves_children_and_keeps_messages() {
    let (s, a, _, _) = setup();
    let work = s.upsert_folder(a, "Work", "Work", Some("/"), None).unwrap();
    let y2024 = s.upsert_folder(a, "Work/2024", "2024", Some("/"), None).unwrap();
    let deep = s.upsert_folder(a, "Work/2024/Q1", "Q1", Some("/"), None).unwrap();
    let lookalike = s.upsert_folder(a, "Workshop", "Workshop", Some("/"), None).unwrap();
    // A stale row where a child will land is dropped rather than blocking the rename.
    s.upsert_folder(a, "Caf&AOk-/2024", "2024", Some("/"), None).unwrap();
    let id = s.upsert_message(&msg(a, y2024, Some(1), "w@x", ("B", "b@x.example"), "Plan", "x", 1)).unwrap();

    let moved = s.rename_folder_tree(a, "Work", "Caf&AOk-", Some("/"), "Café").unwrap();
    assert_eq!(moved.len(), 3);
    let f = |id| s.get_folder(id).unwrap();
    assert_eq!((f(work).path, f(work).name), ("Caf&AOk-".to_string(), "Café".to_string()));
    assert_eq!((f(y2024).path, f(y2024).name), ("Caf&AOk-/2024".to_string(), "2024".to_string()));
    assert_eq!(f(deep).path, "Caf&AOk-/2024/Q1");
    assert_eq!(f(lookalike).path, "Workshop");
    assert_eq!(s.get_message(id).unwrap().summary.folder_id, y2024);
    assert_eq!(s.list_folders(Some(a)).unwrap().iter().filter(|f| f.path == "Caf&AOk-/2024").count(), 1);
    assert!(matches!(s.rename_folder_tree(a, "Nope", "X", Some("/"), "X"), Err(Error::NotFound(_))));
    fts_ok(&s);
}

#[test]
fn store_recent_mail_with_and_message_by_id() {
    let (s, a, inbox, trash) = setup();
    let sent = s.upsert_folder(a, "Sent", "Sent", Some("/"), Some(FolderRole::Sent)).unwrap();
    let from_ann = s.upsert_message(&msg(a, inbox, Some(1), "1@x", ("Ann", "Ann@X.example.org"), "From Ann", "x", 10)).unwrap();
    let mut to_ann = msg(a, sent, Some(1), "2@x", ("Quinn", "quinn@owner.example"), "To Ann", "x", 20);
    to_ann.parsed.to = vec![addr("Ann", "ann@x.example.org")];
    let to_ann = s.upsert_message(&to_ann).unwrap();
    let mut cc_ann = msg(a, inbox, Some(2), "3@x", ("Bob", "bob@x.example.org"), "Cc Ann", "x", 30);
    cc_ann.parsed.cc = vec![addr("", "ANN@x.example.org")];
    let cc_ann = s.upsert_message(&cc_ann).unwrap();
    s.upsert_message(&msg(a, trash, Some(1), "4@x", ("Ann", "ann@x.example.org"), "Binned", "x", 40)).unwrap();
    s.upsert_message(&msg(a, inbox, Some(3), "5@x", ("Bob", "bob@x.example.org"), "Not Ann", "x", 50)).unwrap();

    let ids = |v: Vec<MessageSummary>| v.into_iter().map(|m| m.id).collect::<Vec<_>>();
    assert_eq!(ids(s.recent_mail_with(" ann@X.EXAMPLE.ORG ", 10).unwrap()), vec![cc_ann, to_ann, from_ann]);
    assert_eq!(ids(s.recent_mail_with("ann@x.example.org", 2).unwrap()), vec![cc_ann, to_ann]);
    assert!(s.recent_mail_with("", 5).unwrap().is_empty());
    // Re-synced with other recipients: the index follows.
    let mut moved = msg(a, inbox, Some(2), "3@x", ("Bob", "bob@x.example.org"), "Cc Ann", "x", 30);
    moved.parsed.cc = vec![];
    s.upsert_message(&moved).unwrap();
    assert_eq!(ids(s.recent_mail_with("ann@x.example.org", 10).unwrap()), vec![to_ann, from_ann]);
    // Deleted messages go from it.
    s.delete_local(&[to_ann]).unwrap();
    assert_eq!(ids(s.recent_mail_with("ann@x.example.org", 10).unwrap()), vec![from_ann]);

    assert_eq!(s.message_by_message_id("<1@x>").unwrap().map(|m| m.id), Some(from_ann));
    assert_eq!(s.message_by_message_id("1@x").unwrap().map(|m| m.id), Some(from_ann));
    assert!(s.message_by_message_id("nope@x").unwrap().is_none());
    assert!(s.message_by_message_id(" <> ").unwrap().is_none());
}

#[test]
fn store_version_8_keeps_existing_mail_whole_without_refetching() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v6.db");
    let (id, inbox, raw) = {
        let s = Store::open(&path).unwrap();
        let a = s.insert_account(&account_input("quinn@owner.example")).unwrap().id;
        let inbox = s.upsert_folder(a, "INBOX", "Inbox", Some("/"), Some(FolderRole::Inbox)).unwrap();
        let m = msg(a, inbox, Some(1), "old@x", ("Pat Placeholder", "pat@example.org"), "Sample", "sample text", 10);
        let id = s.upsert_message(&m).unwrap();
        // As a version-6 database has it.
        s.conn
            .execute_batch(
                concat!(undo_13!(), " ALTER TABLE message_raw DROP COLUMN partial; ALTER TABLE folders DROP COLUMN aggregate;
                 ALTER TABLE folders DROP COLUMN download; DROP TABLE snoozes; DROP TABLE outbox; ALTER TABLE accounts DROP COLUMN smtp_auth; ALTER TABLE accounts DROP COLUMN smtp_username;
                 PRAGMA user_version = 6;"),
            )
            .unwrap();
        (id, inbox, m.raw)
    };
    let s = Store::open(&path).unwrap();
    let v: i64 = s.conn.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
    assert_eq!(v, MIGRATIONS.len() as i64);
    let d = s.get_message(id).unwrap();
    assert!(d.downloaded && !d.truncated, "mail stored before is whole");
    assert_eq!(s.full_raw(id).unwrap(), Some(raw.clone()));
    assert_eq!(s.raw_with_state(id).unwrap(), (raw, crate::partial::COMPLETE));
    let f = s.get_folder(inbox).unwrap();
    assert!(!f.aggregate && !f.not_downloaded);
    assert_eq!(f.total, 1);
}

/// Both snooze and on-demand bodies were written as version 7 on their own branches. A
/// database from either branch alone ends up at the last version with both.
#[test]
fn store_version_7_from_either_branch_migrates_to_both() {
    let schema_ok = |s: &Store| {
        let v: i64 = s.conn.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
        assert_eq!(v, MIGRATIONS.len() as i64);
        assert!(s.has_table("snoozes").unwrap() && s.has_table("outbox").unwrap());
        assert!(s.has_column("message_raw", "partial").unwrap());
        assert!(s.has_column("folders", "aggregate").unwrap() && s.has_column("folders", "download").unwrap());
        assert!(s.has_column("accounts", "auth").unwrap());
        assert!(s.list_snoozes(0).unwrap().is_empty());
        assert!(s.list_outbox().unwrap().is_empty());
    };
    // Snooze's version 7: no on-demand columns yet (nor the OAuth2 one).
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("snooze7.db");
    let id = {
        let s = Store::open(&path).unwrap();
        let a = s.insert_account(&account_input("quinn@owner.example")).unwrap().id;
        let inbox = s.upsert_folder(a, "INBOX", "Inbox", Some("/"), Some(FolderRole::Inbox)).unwrap();
        let id = s.upsert_message(&msg(a, inbox, Some(1), "a@x", ("Alex Example", "alex@example.com"), "s", "b", 10)).unwrap();
        s.conn
            .execute_batch(
                concat!("ALTER TABLE message_raw DROP COLUMN partial; ALTER TABLE folders DROP COLUMN aggregate;
                 ALTER TABLE folders DROP COLUMN download; ALTER TABLE accounts DROP COLUMN auth; ALTER TABLE accounts DROP COLUMN smtp_auth; ALTER TABLE accounts DROP COLUMN smtp_username;
                 ", undo_13!(), " PRAGMA user_version = 7;"),
            )
            .unwrap();
        id
    };
    let s = Store::open(&path).unwrap();
    schema_ok(&s);
    assert!(s.get_message(id).unwrap().downloaded);

    // On-demand bodies' version 7: no snooze tables, but a partly downloaded message.
    let path = dir.path().join("mail7.db");
    let id = {
        let s = Store::open(&path).unwrap();
        let a = s.insert_account(&account_input("quinn@owner.example")).unwrap().id;
        let inbox = s.upsert_folder(a, "INBOX", "Inbox", Some("/"), Some(FolderRole::Inbox)).unwrap();
        let mut m = msg(a, inbox, Some(1), "b@x", ("Sam Sample", "sam@example.com"), "s", "b", 10);
        m.raw = b"Subject: s\r\n\r\nsample\r\n".to_vec();
        let id = s.upsert_partial_message(&m, crate::partial::SKELETON).unwrap();
        s.conn.execute_batch(concat!(undo_13!(), " DROP TABLE snoozes; DROP TABLE outbox; ALTER TABLE accounts DROP COLUMN smtp_auth; ALTER TABLE accounts DROP COLUMN smtp_username; PRAGMA user_version = 7;")).unwrap();
        id
    };
    let s = Store::open(&path).unwrap();
    schema_ok(&s);
    assert!(!s.get_message(id).unwrap().downloaded, "kept as a skeleton");
}

#[test]
fn store_partly_downloaded_messages() {
    let (s, a, inbox, trash) = setup();
    let raw = crate::partial::tests::big_message(1_000_000);
    let (skel, level) = crate::partial::tests::skeleton(&raw);
    let mut m = msg(a, inbox, Some(5), "x", ("Alex Example", "alex@example.com"), "s", "b", 100);
    m.parsed = crate::mime::parse_skeleton(&skel);
    m.raw = skel.clone();
    let id = s.upsert_partial_message(&m, level).unwrap();
    let d = s.get_message(id).unwrap();
    assert!(!d.downloaded && !d.truncated);
    assert!(d.summary.has_attachments);
    assert_eq!(s.full_raw(id).unwrap(), None);
    assert_eq!(s.get_raw(id).unwrap(), skel, "the skeleton is what's stored");
    // Its text is searchable.
    assert_eq!(search(&s, "zebra").iter().map(|m| m.id).collect::<Vec<_>>(), [id]);
    fts_ok(&s);

    // Fetched whole on demand: stored, with the real sizes.
    let full = crate::mime::parse(&raw);
    s.store_full_raw(id, &raw, &full).unwrap();
    let d = s.get_message(id).unwrap();
    assert!(d.downloaded);
    assert_eq!(s.full_raw(id).unwrap(), Some(raw.clone()));
    assert!(d.attachments.iter().any(|x| x.filename == "report.bin" && x.size == 1_000_000));
    assert_eq!(search(&s, "zebra").len(), 1);
    fts_ok(&s);

    // A later sync bringing a skeleton again never replaces the whole message.
    s.upsert_partial_message(&m, level).unwrap();
    assert_eq!(s.full_raw(id).unwrap(), Some(raw.clone()));
    assert!(s.get_message(id).unwrap().attachments.iter().any(|x| x.size == 1_000_000));

    // Nor does adopting a local move: the whole copy moved with it.
    s.move_local(&[id], trash).unwrap();
    let mut synced = m.clone();
    synced.folder_id = trash;
    synced.uid = Some(9);
    synced.parsed.message_id = full.message_id.clone();
    assert_eq!(s.upsert_partial_message(&synced, level).unwrap(), id);
    assert_eq!(s.full_raw(id).unwrap(), Some(raw));

    // A text part cut short shows as truncated.
    let mut cut = msg(a, inbox, Some(6), "cut@x", ("Sam Sample", "sam@example.com"), "s", "b", 100);
    cut.raw = b"Subject: s\r\nX-OtherLook-Truncated: 1\r\n\r\npart of it\r\n".to_vec();
    let cut_id = s.upsert_partial_message(&cut, crate::partial::SKELETON_CUT).unwrap();
    assert!(s.get_message(cut_id).unwrap().truncated);
    assert!(matches!(s.raw_with_state(9999), Err(Error::NotFound(_))));
}

#[test]
fn store_message_addresses_backfilled_by_the_migration() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("m.db");
    {
        let s = Store::open(&path).unwrap();
        let a = s.insert_account(&account_input("quinn@owner.example")).unwrap().id;
        let inbox = s.upsert_folder(a, "INBOX", "Inbox", Some("/"), Some(FolderRole::Inbox)).unwrap();
        s.upsert_message(&msg(a, inbox, Some(1), "1@x", ("Ann", "ann@x.example.org"), "Hi", "x", 10)).unwrap();
        // As a version-4 database would have it: no index rows yet.
        s.conn.execute_batch(concat!("DELETE FROM message_addresses; ", undo_13!(), " PRAGMA user_version = 4;")).unwrap();
        s.conn.execute_batch("DROP TRIGGER message_addresses_ai; DROP TRIGGER message_addresses_au; DROP TABLE message_addresses;").unwrap();
        s.conn.execute_batch("ALTER TABLE dav_objects DROP COLUMN no_schedule;").unwrap();
        // ... and before version 6.
        s.conn
            .execute_batch(
                "DROP TABLE invitation_answers; DROP INDEX event_instances_long; DROP INDEX dav_objects_moved;
                 ALTER TABLE collections DROP COLUMN tasks_visible; ALTER TABLE collections DROP COLUMN missing_count;
                 ALTER TABLE dav_objects DROP COLUMN moved_from_dirty; ALTER TABLE dav_objects DROP COLUMN moved_from;
                 ALTER TABLE dav_objects DROP COLUMN base_hash;",
            )
            .unwrap();
        // ... and before version 7 (snooze and send later).
        s.conn.execute_batch("DROP TABLE snoozes; DROP TABLE outbox; ALTER TABLE accounts DROP COLUMN smtp_auth; ALTER TABLE accounts DROP COLUMN smtp_username;").unwrap();
        // ... and before version 8 (bodies fetched on demand).
        s.conn
            .execute_batch(
                "ALTER TABLE message_raw DROP COLUMN partial; ALTER TABLE folders DROP COLUMN aggregate;
                 ALTER TABLE folders DROP COLUMN download;",
            )
            .unwrap();
    }
    let s = Store::open(&path).unwrap();
    assert_eq!(s.recent_mail_with("ann@x.example.org", 5).unwrap().len(), 1);
    assert_eq!(s.recent_mail_with("quinn@owner.example", 5).unwrap().len(), 1, "recipients too");
}

#[test]
fn store_reorder_accounts() {
    let s = Store::open_in_memory().unwrap();
    let a = s.insert_account(&account_input("a@x.example")).unwrap();
    let b = s.insert_account(&account_input("b@x.example")).unwrap();
    let c = s.insert_account(&account_input("c@x.example")).unwrap();
    let d = s.insert_account(&account_input("d@x.example")).unwrap();
    let order = |s: &Store| s.list_accounts().unwrap().iter().map(|x| x.id).collect::<Vec<_>>();
    assert_eq!(order(&s), [a.id, b.id, c.id, d.id]);

    s.reorder_accounts(&[c.id, a.id, d.id, b.id]).unwrap();
    assert_eq!(order(&s), [c.id, a.id, d.id, b.id]);
    // Positions are stored densely.
    let sorts: Vec<i64> = s.list_accounts().unwrap().iter().map(|x| x.sort_order).collect();
    assert_eq!(sorts, [0, 1, 2, 3]);

    // Accounts left out keep their relative order after the given ones; unknown ids and repeats are ignored.
    s.reorder_accounts(&[b.id, 999, b.id, d.id]).unwrap();
    assert_eq!(order(&s), [b.id, d.id, c.id, a.id]);

    // An empty list changes nothing.
    s.reorder_accounts(&[]).unwrap();
    assert_eq!(order(&s), [b.id, d.id, c.id, a.id]);
}
