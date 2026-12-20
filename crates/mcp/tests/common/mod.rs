//! Test helpers: a seeded temporary OtherLook database and a client that drives the
//! compiled `otherlook-mcp` binary over pipes.

#![allow(dead_code)]

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

use otherlook_engine::*;
use serde_json::{json, Value};

pub const T0: i64 = 1_790_000_000; // 2026-09-21

pub fn addr(name: &str, email: &str) -> Address {
    Address { name: if name.is_empty() { None } else { Some(name.into()) }, email: email.into() }
}

pub fn account_input(email: &str, display: &str) -> AccountInput {
    AccountInput {
        name: email.into(),
        email: email.into(),
        display_name: display.into(),
        username: email.into(),
        imap_host: "imap.example.com".into(),
        imap_port: 993,
        imap_security: Security::Tls,
        smtp_host: "smtp.example.com".into(),
        smtp_port: 587,
        smtp_security: Security::StartTls,
        smtp_auth: SmtpAuth::SameAsIncoming,
        smtp_username: String::new(),
        accept_invalid_certs: false,
        color: None,
    }
}

pub struct Msg<'a> {
    pub uid: u32,
    pub message_id: &'a str,
    pub from: (&'a str, &'a str),
    pub to: Vec<Address>,
    pub subject: &'a str,
    pub body: &'a str,
    pub date: i64,
    pub read: bool,
    pub flagged: bool,
    pub thread: &'a str,
    pub in_reply_to: Option<&'a str>,
}

impl<'a> Msg<'a> {
    pub fn new(uid: u32, message_id: &'a str, from: (&'a str, &'a str), subject: &'a str, body: &'a str, date: i64) -> Msg<'a> {
        Msg {
            uid,
            message_id,
            from,
            to: vec![addr("Quinn Test", "quinn@owner.example")],
            subject,
            body,
            date,
            read: false,
            flagged: false,
            thread: message_id,
            in_reply_to: None,
        }
    }
}

pub fn insert(s: &Store, account_id: i64, folder_id: i64, m: Msg) -> i64 {
    let raw = format!(
        "Message-ID: <{}>\r\nFrom: {} <{}>\r\nSubject: {}\r\n\r\n{}\r\n",
        m.message_id, m.from.0, m.from.1, m.subject, m.body
    )
    .into_bytes();
    s.upsert_message(&NewMessage {
        account_id,
        folder_id,
        uid: Some(m.uid),
        is_read: m.read,
        is_flagged: m.flagged,
        is_draft: false,
        is_answered: false,
        size: raw.len() as u32,
        internal_date: m.date,
        parsed: ParsedMessage {
            subject: m.subject.into(),
            from: Some(addr(m.from.0, m.from.1)),
            to: m.to,
            cc: vec![],
            reply_to: vec![],
            date: m.date,
            message_id: Some(m.message_id.into()),
            in_reply_to: m.in_reply_to.map(String::from),
            references: m.in_reply_to.map(|r| vec![r.to_string()]).unwrap_or_default(),
            body_text: m.body.into(),
            body_html: Some(format!("<p>{}</p>", m.body.replace('\n', "<br>"))),
            has_remote_images: false,
            attachments: vec![],
            snippet: m.body.chars().take(200).collect(),
            thread_id: m.thread.into(),
        },
        raw,
    })
    .unwrap()
}

/// Ids of the seeded data.
pub struct Seed {
    pub dir: tempfile::TempDir,
    pub db: PathBuf,
    pub acc: i64,
    pub acc2: i64,
    pub inbox: i64,
    pub sent: i64,
    pub drafts: i64,
    pub trash: i64,
    pub receipts: i64,
    pub inbox2: i64,
    pub invoice: i64,
    pub reply: i64,
    pub news: Vec<i64>,
    pub carol: i64,
    pub other: i64,
}

/// Marks Plus as unlocked in `s`, as the app does after checking a key; the tools need it.
pub fn unlock_plus(s: &Store) {
    let state = otherlook_engine::plus::PlusState {
        status: otherlook_engine::plus::PlusStatus::Active,
        key_hint: Some("TEST".into()),
        valid_until: Some("2099-01-01T00:00:00Z".into()),
        checked_at: Some("2026-11-18T00:00:00Z".into()),
    };
    s.set_setting(otherlook_engine::plus::STATE_SETTING, &serde_json::to_string(&state).unwrap()).unwrap();
}

pub fn seed() -> Seed {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("otherlook.db");
    let s = Store::open(&db).unwrap();
    unlock_plus(&s);
    let acc = s.insert_account(&account_input("quinn@owner.example", "Quinn Test")).unwrap().id;
    let acc2 = s.insert_account(&account_input("quinn@example.org", "Quinn Other")).unwrap().id;
    let f = |a, p: &str, n: &str, r| s.upsert_folder(a, p, n, Some("/"), r).unwrap();
    let inbox = f(acc, "INBOX", "Inbox", Some(FolderRole::Inbox));
    let sent = f(acc, "Sent", "Sent", Some(FolderRole::Sent));
    let drafts = f(acc, "Drafts", "Drafts", Some(FolderRole::Drafts));
    let trash = f(acc, "Trash", "Trash", Some(FolderRole::Trash));
    let receipts = f(acc, "INBOX/Receipts", "Receipts", None);
    let inbox2 = f(acc2, "INBOX", "Inbox", Some(FolderRole::Inbox));

    let invoice = insert(
        &s,
        acc,
        inbox,
        Msg::new(1, "inv1@example.com", ("Bob Builder", "bob@example.com"), "Quarterly invoice", "Please find the invoice for Q3 below.\n\nKind regards,\nBob", T0),
    );
    let mut r = Msg::new(
        1,
        "re-inv1@owner.example",
        ("Quinn Test", "quinn@owner.example"),
        "RE: Quarterly invoice",
        "Thanks Bob, paid today.\n\nOn Mon, Bob Builder wrote:\n> Please find the invoice for Q3 below.",
        T0 + 3600,
    );
    r.to = vec![addr("Bob Builder", "bob@example.com")];
    r.thread = "inv1@example.com";
    r.in_reply_to = Some("inv1@example.com");
    r.read = true;
    let reply = insert(&s, acc, sent, r);
    let news = (0..3)
        .map(|i| {
            let mid = format!("news{i}@shop.example");
            let subj = format!("Weekly deals {i}");
            insert(&s, acc, inbox, Msg::new(10 + i, &mid, ("Shop News", "news@shop.example"), &subj, "Big savings this week", T0 - 86_400 * (i as i64 + 1)))
        })
        .collect();
    let mut c = Msg::new(20, "carol1@example.net", ("Carol", "carol@example.net"), "Re: Lunch on Friday?", "Friday works for me.", T0 - 7200);
    c.read = true;
    c.flagged = true;
    let carol = insert(&s, acc, inbox, c);
    let other = insert(&s, acc2, inbox2, Msg::new(1, "other1@example.org", ("Dave", "dave@example.org"), "Other account hello", "Hello from the second account", T0 + 60));
    drop(s);
    Seed { dir, db, acc, acc2, inbox, sent, drafts, trash, receipts, inbox2, invoice, reply, news, carol, other }
}

pub fn exe() -> &'static str {
    env!("CARGO_BIN_EXE_otherlook-mcp")
}

/// A running `otherlook-mcp` with line-based JSON-RPC helpers.
pub struct Client {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
    next_id: i64,
}

impl Client {
    pub fn spawn(db: &Path) -> Client {
        let mut child = Command::new(exe())
            .arg("--db")
            .arg(db)
            .env_remove("OTHERLOOK_DB")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn otherlook-mcp");
        let stdout = child.stdout.take().unwrap();
        let stdin = child.stdin.take();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        Client { child, stdin, lines: rx, next_id: 1 }
    }

    pub fn send_raw(&mut self, line: &str) {
        let stdin = self.stdin.as_mut().unwrap();
        stdin.write_all(line.as_bytes()).unwrap();
        stdin.write_all(b"\n").unwrap();
        stdin.flush().unwrap();
    }

    /// Next line from stdout, parsed. Panics if it is not JSON or nothing arrives in time.
    pub fn recv(&mut self) -> Value {
        let line = self.lines.recv_timeout(Duration::from_secs(30)).expect("no reply from otherlook-mcp");
        assert!(!line.contains('\r'), "reply has a stray CR: {line}");
        serde_json::from_str(&line).unwrap_or_else(|e| panic!("stdout line is not JSON ({e}): {line}"))
    }

    pub fn no_reply_within(&mut self, ms: u64) -> bool {
        self.lines.recv_timeout(Duration::from_millis(ms)).is_err()
    }

    pub fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        self.send_raw(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }).to_string());
        let reply = self.recv();
        assert_eq!(reply["jsonrpc"], "2.0");
        assert_eq!(reply["id"], id, "reply to the wrong request: {reply}");
        reply
    }

    pub fn notify(&mut self, method: &str) {
        self.send_raw(&json!({ "jsonrpc": "2.0", "method": method }).to_string());
    }

    pub fn initialize(&mut self) -> Value {
        let r = self.request(
            "initialize",
            json!({ "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "test", "version": "0" } }),
        );
        self.notify("notifications/initialized");
        r
    }

    /// Calls a tool; returns (text, is_error).
    pub fn call(&mut self, name: &str, args: Value) -> (String, bool) {
        let r = self.request("tools/call", json!({ "name": name, "arguments": args }));
        assert!(r.get("error").is_none(), "JSON-RPC error from {name}: {r}");
        let result = &r["result"];
        let content = result["content"].as_array().expect("content array");
        assert_eq!(content.len(), 1);
        assert_eq!(content[0]["type"], "text");
        (content[0]["text"].as_str().unwrap().to_string(), result["isError"].as_bool().unwrap_or(false))
    }

    /// Calls a tool that must succeed and return JSON.
    pub fn call_json(&mut self, name: &str, args: Value) -> Value {
        let (text, err) = self.call(name, args);
        assert!(!err, "{name} failed: {text}");
        serde_json::from_str(&text).unwrap_or_else(|e| panic!("{name} result is not JSON ({e}): {text}"))
    }

    /// Calls a tool that must succeed; returns its text.
    pub fn call_ok(&mut self, name: &str, args: Value) -> String {
        let (text, err) = self.call(name, args);
        assert!(!err, "{name} failed: {text}");
        text
    }

    pub fn call_err(&mut self, name: &str, args: Value) -> String {
        let (text, err) = self.call(name, args);
        assert!(err, "{name} should have failed but returned: {text}");
        text
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        drop(self.stdin.take());
        // Closing stdin ends the loop; don't leave a process behind if it doesn't.
        for _ in 0..50 {
            if let Ok(Some(_)) = self.child.try_wait() {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub fn ids_of(list: &Value) -> Vec<i64> {
    list["messages"].as_array().unwrap().iter().map(|m| m["id"].as_i64().unwrap()).collect()
}

// ------------------------------------------------------------------------------ Nextcloud

pub const STANDUP_ICS: &str = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//test//EN\r\nBEGIN:VEVENT\r\n\
UID:standup-1\r\nDTSTAMP:20261001T000000Z\r\nDTSTART;TZID=Europe/London:20261019T090000\r\n\
DTEND;TZID=Europe/London:20261019T093000\r\nRRULE:FREQ=DAILY;COUNT=14\r\nSUMMARY:Standup\r\n\
END:VEVENT\r\nEND:VCALENDAR\r\n";

pub const LUNCH_ICS: &str = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//test//EN\r\nBEGIN:VEVENT\r\n\
UID:lunch-1\r\nDTSTAMP:20261001T000000Z\r\nDTSTART:20261104T120000Z\r\nDTEND:20261104T130000Z\r\n\
SUMMARY:Lunch with Carol\r\nLOCATION:The Crown\r\nDESCRIPTION:Bring the plans\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";

pub const MEETING_ICS: &str = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//test//EN\r\nBEGIN:VEVENT\r\n\
UID:meeting-1\r\nDTSTAMP:20261001T000000Z\r\nDTSTART:20261105T140000Z\r\nDTEND:20261105T150000Z\r\n\
SUMMARY:Budget review\r\nORGANIZER;CN=Boss:mailto:boss@example.com\r\n\
ATTENDEE;CN=Quinn Test;PARTSTAT=ACCEPTED:mailto:quinn@owner.example\r\n\
ATTENDEE;CN=Carol;PARTSTAT=NEEDS-ACTION:mailto:carol@example.net\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";

pub const HOLIDAY_ICS: &str = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//test//EN\r\nBEGIN:VEVENT\r\n\
UID:xmas-2026\r\nDTSTAMP:20261001T000000Z\r\nDTSTART;VALUE=DATE:20261225\r\nDTEND;VALUE=DATE:20261226\r\n\
SUMMARY:Christmas Day\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";

/// Ids of the seeded Nextcloud data.
pub struct DavSeed {
    pub account: i64,
    pub book: i64,
    pub holidays: i64,
    pub personal: i64,
    pub tasks: i64,
    pub work: i64,
    pub standup: i64,
    pub lunch: i64,
    pub meeting: i64,
    pub holiday: i64,
    pub jane: i64,
    pub bob: i64,
    pub report: i64,
    pub outline: i64,
    pub invoice_task: i64,
    pub done_task: i64,
}

fn task(collection_id: i64, title: &str) -> otherlook_engine::dav_model::Task {
    otherlook_engine::dav_model::Task {
        id: None,
        collection_id,
        uid: String::new(),
        title: title.into(),
        description: String::new(),
        start: None,
        due: None,
        all_day: false,
        completed: false,
        completed_at: None,
        priority: 0,
        percent: 0,
        parent_uid: None,
        tags: vec![],
        linked_message_id: None,
        is_recurring: false,
    }
}

/// Adds a Nextcloud account to a seeded database: an address book, four calendars
/// (Holidays read-only, Personal and Work for events, Tasks for tasks) and some contacts,
/// events and tasks. The account and collections are inserted directly (adding them through
/// the engine needs a server); everything in them goes through `dav::ops`.
pub fn seed_dav(seed: &Seed) -> DavSeed {
    use otherlook_engine::dav::ops;
    use otherlook_engine::dav_model::{Contact, LabeledValue};
    use rusqlite::params;

    let conn = rusqlite::Connection::open(&seed.db).unwrap();
    conn.execute(
        "INSERT INTO dav_accounts (name, server_url, username) VALUES ('Nextcloud', 'https://cloud.example.com', 'quinn')",
        [],
    )
    .unwrap();
    let account = conn.last_insert_rowid();
    let coll = |kind: &str, slug: &str, name: &str, color: Option<&str>, events: bool, tasks: bool| -> i64 {
        let href = format!("/remote.php/dav/{slug}/");
        conn.execute(
            "INSERT INTO collections (dav_account_id, kind, href, url, name, color, read_only, supports_events, supports_tasks)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0, ?7, ?8)",
            params![account, kind, href, format!("https://cloud.example.com{href}"), name, color, events, tasks],
        )
        .unwrap();
        conn.last_insert_rowid()
    };
    let book = coll("addressBook", "addressbooks/users/alex/contacts", "Contacts", None, false, false);
    let holidays = coll("calendar", "calendars/alex/holidays", "Holidays", Some("#FF0000"), true, false);
    let personal = coll("calendar", "calendars/alex/personal", "Personal", Some("#0082C9"), true, false);
    let tasks = coll("calendar", "calendars/alex/tasks", "Tasks", Some("#00AA00"), false, true);
    let work = coll("calendar", "calendars/alex/work", "Work", None, true, false);

    let s = Store::open(&seed.db).unwrap();
    let standup = ops::put_event_raw(&s, work, None, STANDUP_ICS).unwrap();
    let lunch = ops::put_event_raw(&s, personal, None, LUNCH_ICS).unwrap();
    let meeting = ops::put_event_raw(&s, personal, None, MEETING_ICS).unwrap();
    let holiday = ops::put_event_raw(&s, holidays, None, HOLIDAY_ICS).unwrap();

    let lv = |label: &str, value: &str| LabeledValue { label: label.into(), value: value.into() };
    let jane = ops::save_contact(
        &s,
        &Contact {
            collection_id: book,
            display_name: "Jane Smith".into(),
            given_name: "Jane".into(),
            family_name: "Smith".into(),
            organization: "Acme".into(),
            title: "Director".into(),
            emails: vec![lv("work", "jane@acme.example"), lv("home", "jane@home.example")],
            phones: vec![lv("cell", "+44 7700 900123")],
            notes: "Met at the trade fair".into(),
            ..Contact::default()
        },
    )
    .unwrap();
    let bob = ops::save_contact(
        &s,
        &Contact {
            collection_id: book,
            display_name: "Bob Builder".into(),
            emails: vec![lv("work", "bob@example.com")],
            ..Contact::default()
        },
    )
    .unwrap();

    let mut t = task(tasks, "Write report");
    t.due = Some(1_794_070_800); // 2026-11-07T17:00:00Z
    t.priority = 5;
    let report = ops::save_task(&s, &t).unwrap();
    let report_uid = ops::get_task(&s, report).unwrap().uid;
    let mut t = task(tasks, "Draft outline");
    t.parent_uid = Some(report_uid);
    let outline = ops::save_task(&s, &t).unwrap();
    let mut t = task(tasks, "Pay invoice");
    t.due = Some(1_794_268_800); // 2026-11-10 (all day)
    t.all_day = true;
    t.priority = 1;
    t.linked_message_id = Some("inv1@example.com".into());
    t.description = "From Bob Builder <bob@example.com>".into();
    let invoice_task = ops::save_task(&s, &t).unwrap();
    let done_task = ops::save_task(&s, &task(tasks, "Old thing")).unwrap();
    ops::set_task_completed(&s, done_task, true).unwrap();
    drop(s);

    // Made read-only after its event went in, as if Nextcloud shared it read-only.
    conn.execute("UPDATE collections SET read_only = 1 WHERE id = ?1", [holidays]).unwrap();
    DavSeed {
        account,
        book,
        holidays,
        personal,
        tasks,
        work,
        standup,
        lunch,
        meeting,
        holiday,
        jane,
        bob,
        report,
        outline,
        invoice_task,
        done_task,
    }
}

/// Unix seconds of an RFC 3339 time from a tool result.
pub fn ts(v: &Value) -> i64 {
    let s = v.as_str().unwrap_or_else(|| panic!("not a time: {v}"));
    chrono::DateTime::parse_from_rfc3339(s).unwrap_or_else(|e| panic!("{s}: {e}")).timestamp()
}
