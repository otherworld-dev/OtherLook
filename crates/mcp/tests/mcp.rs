//! Drives the compiled otherlook-mcp binary over stdio against a seeded temporary database.

mod common;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::Engine as _;
use common::*;
use otherlook_engine::{mime, Action, NewMessage, Store};
use serde_json::{json, Value};

const EXPECTED_TOOLS: &[&str] = &[
    "list_accounts",
    "list_folders",
    "list_messages",
    "search_mail",
    "get_message",
    "get_thread",
    "top_senders",
    "mark_read",
    "flag",
    "move_messages",
    "create_folder",
    "archive",
    "delete",
    "snooze",
    "unsnooze",
    "save_draft",
    "list_calendars",
    "list_events",
    "get_event",
    "find_free_time",
    "add_event",
    "update_event",
    "delete_event",
    "search_contacts",
    "get_contact",
    "add_contact",
    "update_contact",
    "list_tasks",
    "add_task",
    "complete_task",
    "update_task",
];

fn pending(db: &std::path::Path) -> Vec<Action> {
    Store::open(db).unwrap().pending_actions().unwrap().into_iter().map(|(_, a, _)| a).collect()
}

fn drafts_raw(db: &std::path::Path) -> Vec<(i64, String, String)> {
    pending(db)
        .into_iter()
        .filter_map(|a| match a {
            Action::AppendDraft { account_id, folder_path, raw_base64 } => {
                let raw = base64::engine::general_purpose::STANDARD.decode(raw_base64).unwrap();
                Some((account_id, folder_path, String::from_utf8_lossy(&raw).into_owned()))
            }
            _ => None,
        })
        .collect()
}

// ------------------------------------------------------------------------------ protocol

#[test]
fn initialize_negotiates_protocol_version() {
    let s = seed();
    let mut c = Client::spawn(&s.db);
    for (asked, expect) in [("2025-03-26", "2025-03-26"), ("2024-11-05", "2024-11-05"), ("2025-06-18", "2025-06-18"), ("1999-01-01", "2025-06-18")] {
        let r = c.request("initialize", json!({ "protocolVersion": asked, "capabilities": {}, "clientInfo": { "name": "t", "version": "1" } }));
        let res = &r["result"];
        assert_eq!(res["protocolVersion"], expect, "asked {asked}");
        assert_eq!(res["serverInfo"]["name"], "otherlook");
        assert_eq!(res["serverInfo"]["version"], env!("CARGO_PKG_VERSION"));
        assert_eq!(res["capabilities"]["tools"]["listChanged"], false);
        let instructions = res["instructions"].as_str().unwrap();
        assert!(instructions.contains("cannot send"), "{instructions}");
        assert!(instructions.contains("Drafts"));
    }
    // A missing version also gets the latest.
    let r = c.request("initialize", json!({}));
    assert_eq!(r["result"]["protocolVersion"], "2025-06-18");

    // Notifications get no reply; the next line is the ping's answer.
    c.notify("notifications/initialized");
    c.notify("notifications/cancelled");
    let r = c.request("ping", json!({}));
    assert_eq!(r["result"], json!({}));
}

#[test]
fn protocol_errors_are_json_rpc_errors() {
    let s = seed();
    let mut c = Client::spawn(&s.db);
    c.initialize();

    c.send_raw("{not json");
    let r = c.recv();
    assert_eq!(r["error"]["code"], -32700);
    assert_eq!(r["id"], Value::Null);

    let r = c.request("resources/list", json!({}));
    assert_eq!(r["error"]["code"], -32601);

    let r = c.request("tools/call", json!({ "name": "no_such_tool", "arguments": {} }));
    assert_eq!(r["error"]["code"], -32602);

    c.send_raw(r#"{"jsonrpc":"2.0","id":5,"method":42}"#);
    assert_eq!(c.recv()["error"]["code"], -32600);

    // Blank lines are ignored; a batch gets an array back, without the notification.
    c.send_raw("");
    c.send_raw(r#"[{"jsonrpc":"2.0","id":"a","method":"ping"},{"jsonrpc":"2.0","method":"notifications/initialized"},{"jsonrpc":"2.0","id":"b","method":"tools/list"}]"#);
    let r = c.recv();
    let arr = r.as_array().expect("batch reply");
    assert_eq!(arr.len(), 2);
    assert_eq!(arr[0]["id"], "a");
    assert_eq!(arr[1]["id"], "b");
    assert!(arr[1]["result"]["tools"].is_array());

    // A response from the client is never answered.
    c.send_raw(r#"{"jsonrpc":"2.0","id":99,"result":{}}"#);
    assert!(c.no_reply_within(300));

    // Still alive.
    assert_eq!(c.request("ping", json!(null))["result"], json!({}));
}

#[test]
fn tools_list_has_expected_tools_and_nothing_that_sends() {
    let s = seed();
    let mut c = Client::spawn(&s.db);
    c.initialize();
    let r = c.request("tools/list", json!({}));
    let tools = r["result"]["tools"].as_array().unwrap();
    let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(names, EXPECTED_TOOLS);

    for t in tools {
        let name = t["name"].as_str().unwrap().to_lowercase();
        assert!(!name.starts_with("send"), "tool name {name} implies sending");
        for part in name.split('_') {
            let bad = ["send", "smtp", "submit", "deliver", "dispatch", "transmit", "outbox", "forward", "mail_out"];
            assert!(!bad.iter().any(|b| part.starts_with(b) && part != "senders"), "tool name {name} implies sending");
        }
        assert!(t["inputSchema"]["type"] == "object", "{name}");
        assert!(t["annotations"]["readOnlyHint"].is_boolean());

        // Any mention of sending in a description must be a denial of it.
        let desc = t["description"].as_str().unwrap().to_lowercase();
        assert!(!desc.contains("smtp"), "{name}");
        for sentence in desc.split(['.', ';', ':']) {
            let words: Vec<&str> = sentence.split(|c: char| !c.is_alphanumeric()).collect();
            if words.iter().any(|w| matches!(*w, "send" | "sends" | "sending" | "sent")) {
                let denies = words.iter().any(|w| matches!(*w, "never" | "not" | "cannot" | "himself"));
                // "sent" as a folder role name (inbox, sent, drafts...) is fine.
                let folder = sentence.contains("sent,") || sentence.contains("sent folder");
                assert!(denies || folder, "{name} description suggests sending: {sentence}");
            }
        }
    }
    assert!(!r.to_string().contains("\"send_"), "a send_ tool is listed");

    let read_only: Vec<&str> = tools.iter().filter(|t| t["annotations"]["readOnlyHint"] == true).map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(
        read_only,
        [
            "list_accounts",
            "list_folders",
            "list_messages",
            "search_mail",
            "get_message",
            "get_thread",
            "top_senders",
            "list_calendars",
            "list_events",
            "get_event",
            "find_free_time",
            "search_contacts",
            "get_contact",
            "list_tasks"
        ]
    );
    let destructive: Vec<&str> = tools.iter().filter(|t| t["annotations"]["destructiveHint"] == true).map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(destructive, ["delete", "delete_event"]);
}

#[test]
fn source_has_no_path_to_sending() {
    for (file, src) in [("main.rs", include_str!("../src/main.rs")), ("tools.rs", include_str!("../src/tools.rs")), ("protocol.rs", include_str!("../src/protocol.rs")), ("text.rs", include_str!("../src/text.rs")), ("dav.rs", include_str!("../src/dav.rs"))] {
        let lower = src.to_lowercase();
        assert!(!lower.contains("smtp"), "{file} mentions smtp");
        assert!(!lower.contains("engine::send") && !lower.contains("send_message") && !lower.contains("send_draft"), "{file} references a send function");
    }
}

#[test]
fn stdin_eof_exits_cleanly() {
    let s = seed();
    let mut child = std::process::Command::new(exe())
        .arg("--db")
        .arg(&s.db)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    drop(child.stdin.take());
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    assert!(out.stdout.is_empty(), "nothing but protocol on stdout");
}

// ------------------------------------------------------------------------------ setup

#[test]
fn missing_database_gives_a_helpful_error_and_creates_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("nested").join("otherlook.db");
    let mut c = Client::spawn(&db);
    c.initialize();
    // The handshake and listing work without a database.
    let r = c.request("tools/list", json!({}));
    assert_eq!(r["result"]["tools"].as_array().unwrap().len(), EXPECTED_TOOLS.len());
    for tool in ["list_accounts", "list_messages", "search_mail"] {
        let args = if tool == "search_mail" { json!({ "query": "x" }) } else { json!({}) };
        let text = c.call_err(tool, args);
        assert!(text.contains("OtherLook hasn't been set up yet on this machine"), "{text}");
        assert!(text.contains("add an account"), "{text}");
    }
    assert!(!db.exists(), "the database must not be created");
    assert!(!dir.path().join("nested").exists());
}

// ------------------------------------------------------------------------------ reading

#[test]
fn accounts_and_folders() {
    let s = seed();
    let mut c = Client::spawn(&s.db);
    c.initialize();
    let r = c.call_json("list_accounts", json!({}));
    let accounts = r["accounts"].as_array().unwrap();
    assert_eq!(accounts.len(), 2);
    assert_eq!(accounts[0], json!({ "id": s.acc, "name": "quinn@owner.example", "email": "quinn@owner.example" }));

    let r = c.call_json("list_folders", json!({ "account_id": s.acc }));
    let folders = r["folders"].as_array().unwrap();
    assert_eq!(folders.len(), 5);
    let inbox = folders.iter().find(|f| f["id"] == s.inbox).unwrap();
    assert_eq!(inbox["role"], "inbox");
    assert_eq!(inbox["path"], "INBOX");
    assert_eq!(inbox["unread"], 4);
    assert_eq!(inbox["total"], 5);
    let receipts = folders.iter().find(|f| f["id"] == s.receipts).unwrap();
    assert_eq!(receipts["role"], Value::Null);

    let all = c.call_json("list_folders", json!({}));
    assert_eq!(all["folders"].as_array().unwrap().len(), 6);
    assert!(c.call_err("list_folders", json!({ "account_id": 999 })).contains("No account with id 999"));
    assert!(c.call_err("list_folders", json!({ "acount_id": 1 })).contains("Unknown argument 'acount_id'"));
}

#[test]
fn list_messages_by_folder_role_and_unified() {
    let s = seed();
    let mut c = Client::spawn(&s.db);
    c.initialize();

    // Unified inbox: both accounts, newest first.
    let r = c.call_json("list_messages", json!({}));
    let ids = ids_of(&r);
    assert_eq!(ids[0], s.other);
    assert_eq!(ids[1], s.invoice);
    assert_eq!(ids.len(), 6);
    assert_eq!(r["has_more"], false);
    assert_eq!(r["messages"][0]["folder"], "INBOX");

    // account + role (default inbox)
    let r = c.call_json("list_messages", json!({ "account_id": s.acc }));
    assert_eq!(r["folder_id"], s.inbox);
    assert_eq!(ids_of(&r).len(), 5);
    let first = &r["messages"][0];
    assert_eq!(first["id"], s.invoice);
    assert_eq!(first["from"], "Bob Builder <bob@example.com>");
    assert_eq!(first["subject"], "Quarterly invoice");
    assert_eq!(first["unread"], true);
    assert_eq!(first["flagged"], false);
    assert_eq!(first["replied"], false);
    assert_eq!(first["has_attachments"], false);
    assert_eq!(first["folder_id"], s.inbox);
    let date = first["date"].as_str().unwrap();
    assert_eq!(chrono_ts(date), T0);

    // Sent shows recipients.
    let r = c.call_json("list_messages", json!({ "account_id": s.acc, "role": "sent" }));
    assert_eq!(ids_of(&r), [s.reply]);
    assert_eq!(r["messages"][0]["to"], "Bob Builder");

    // folder_id, filters, sorting and paging.
    let r = c.call_json("list_messages", json!({ "folder_id": s.inbox, "unread_only": true }));
    assert_eq!(ids_of(&r).len(), 4);
    let r = c.call_json("list_messages", json!({ "folder_id": s.inbox, "flagged_only": true }));
    assert_eq!(ids_of(&r), [s.carol]);
    let r = c.call_json("list_messages", json!({ "folder_id": s.inbox, "sort": "oldest", "limit": 2 }));
    assert_eq!(ids_of(&r), [s.news[2], s.news[1]]);
    assert_eq!(r["has_more"], true);
    let r = c.call_json("list_messages", json!({ "folder_id": s.inbox, "sort": "oldest", "limit": 2, "offset": 4 }));
    assert_eq!(ids_of(&r), [s.invoice]);
    assert_eq!(r["has_more"], false);
    let r = c.call_json("list_messages", json!({ "limit": 2, "offset": 1 }));
    assert_eq!(ids_of(&r), [s.invoice, s.carol]);
    assert_eq!(r["has_more"], true);
    let r = c.call_json("list_messages", json!({ "folder_id": s.inbox, "sort": "sender" }));
    assert_eq!(ids_of(&r)[0], s.invoice); // "Bob Builder" sorts before "Carol" and "Shop News"

    // Errors.
    assert!(c.call_err("list_messages", json!({ "folder_id": 4242 })).contains("No folder with id 4242"));
    assert!(c.call_err("list_messages", json!({ "account_id": s.acc, "role": "archive" })).contains("has no archive folder"));
    assert!(c.call_err("list_messages", json!({ "role": "nonsense" })).contains("Unknown role"));
    assert!(c.call_err("list_messages", json!({ "folder_id": "abc" })).contains("must be an integer"));
}

fn chrono_ts(iso: &str) -> i64 {
    // Minimal RFC 3339 check without pulling chrono into the tests: compare via the binary's
    // own search filter would be circular, so parse by hand.
    let (date, rest) = iso.split_once('T').unwrap();
    let mut d = date.split('-').map(|x| x.parse::<i64>().unwrap());
    let (y, m, day) = (d.next().unwrap(), d.next().unwrap(), d.next().unwrap());
    let (time, off) = rest.split_at(8);
    let mut t = time.split(':').map(|x| x.parse::<i64>().unwrap());
    let (hh, mm, ss) = (t.next().unwrap(), t.next().unwrap(), t.next().unwrap());
    let sign = if off.starts_with('-') { -1 } else { 1 };
    let mut o = off[1..].split(':').map(|x| x.parse::<i64>().unwrap());
    let offset = sign * (o.next().unwrap() * 3600 + o.next().unwrap() * 60);
    // Days from civil (Howard Hinnant).
    let y2 = if m <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    days * 86_400 + hh * 3600 + mm * 60 + ss - offset
}

#[test]
fn search_finds_seeded_messages() {
    let s = seed();
    let mut c = Client::spawn(&s.db);
    c.initialize();
    let r = c.call_json("search_mail", json!({ "query": "invo" }));
    let ids = ids_of(&r);
    assert!(ids.contains(&s.invoice), "{r}");
    assert!(ids.contains(&s.reply));
    let hit = r["messages"].as_array().unwrap().iter().find(|m| m["id"] == s.invoice).unwrap();
    assert_eq!(hit["folder"], "INBOX");

    let r = c.call_json("search_mail", json!({ "query": "invoice", "folder_id": s.inbox }));
    assert_eq!(ids_of(&r), [s.invoice]);
    let r = c.call_json("search_mail", json!({ "query": "", "from": "shop.example" }));
    assert_eq!(ids_of(&r).len(), 3);
    let r = c.call_json("search_mail", json!({ "query": "hello", "account_id": s.acc2 }));
    assert_eq!(ids_of(&r), [s.other]);
    let r = c.call_json("search_mail", json!({ "query": "savings", "limit": 2 }));
    assert_eq!(ids_of(&r).len(), 2);
    assert_eq!(r["has_more"], true);

    // Dates: the newsletters are 1-3 days before T0, so a window from T0 - 36h excludes most.
    let since = iso_utc(T0 - 36 * 3600);
    let r = c.call_json("search_mail", json!({ "query": "savings", "since": since }));
    assert_eq!(ids_of(&r), [s.news[0]]);
    let until = iso_utc(T0 - 36 * 3600);
    let r = c.call_json("search_mail", json!({ "query": "savings", "until": until }));
    assert_eq!(ids_of(&r), [s.news[1], s.news[2]]);
    // A bare date works too (whole local day).
    let r = c.call_json("search_mail", json!({ "query": "", "from": "shop", "since": "2000-01-01", "until": "2100-12-31" }));
    assert_eq!(ids_of(&r).len(), 3);

    assert!(c.call_err("search_mail", json!({ "query": "  " })).contains("Give some words"));
    assert!(c.call_err("search_mail", json!({ "query": "x", "since": "last tuesday" })).contains("ISO date"));
    assert!(c.call_err("search_mail", json!({})).contains("Missing required argument 'query'"));
    let r = c.call_json("search_mail", json!({ "query": "zzzznotthere" }));
    assert_eq!(r["count"], 0);
}

fn iso_utc(ts: i64) -> String {
    let days = ts.div_euclid(86_400);
    let secs = ts.rem_euclid(86_400);
    // Civil from days (Howard Hinnant).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", secs / 3600, secs % 3600 / 60, secs % 60)
}

#[test]
fn get_message_text_and_html() {
    let s = seed();
    let mut c = Client::spawn(&s.db);
    c.initialize();
    let m = c.call_json("get_message", json!({ "id": s.invoice }));
    assert_eq!(m["id"], s.invoice);
    assert_eq!(m["from"], "Bob Builder <bob@example.com>");
    assert_eq!(m["to"], json!(["Quinn Test <quinn@owner.example>"]));
    assert_eq!(m["subject"], "Quarterly invoice");
    assert_eq!(m["folder"], "INBOX");
    assert_eq!(m["account"], "quinn@owner.example");
    assert_eq!(m["unread"], true);
    assert_eq!(m["attachments"], json!([]));
    assert_eq!(m["thread_messages"], 2);
    assert_eq!(chrono_ts(m["date"].as_str().unwrap()), T0);
    assert!(m["body_text"].as_str().unwrap().contains("Please find the invoice for Q3 below."));
    assert!(m.get("body_html").is_none());

    let m = c.call_json("get_message", json!({ "id": s.invoice, "format": "html" }));
    assert!(m["body_html"].as_str().unwrap().contains("<p>Please find the invoice"));
    assert!(m.get("body_text").is_none());

    // Reading doesn't mark read.
    let m = c.call_json("get_message", json!({ "id": s.invoice }));
    assert_eq!(m["unread"], true);
}

#[test]
fn get_message_reads_a_partly_downloaded_message() {
    // A large message synced without its attachment (a skeleton, see engine partial.rs):
    // the body text is in the store, so get_message and search still work.
    let s = seed();
    let skeleton = "From: Sam Sample <sam@example.com>\r\nTo: quinn@owner.example\r\n\
        Subject: Sample photos\r\nMessage-ID: <photos@example.com>\r\nDate: Mon, 21 Sep 2026 10:00:00 +0000\r\n\
        MIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=\"b1\"\r\n\r\n\
        --b1\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nSample text about a quokka, with sample photos attached.\r\n\
        --b1\r\nContent-Type: application/zip; name=\"sample.zip\"\r\nContent-Disposition: attachment; filename=\"sample.zip\"\r\n\
        Content-Transfer-Encoding: base64\r\nX-OtherLook-Omitted: 9500000\r\n\r\n\r\n--b1--\r\n";
    let id = {
        let st = Store::open(&s.db).unwrap();
        let raw = skeleton.as_bytes().to_vec();
        let parsed = mime::parse_skeleton(&raw);
        let id = st
            .upsert_partial_message(
                &NewMessage {
                    account_id: s.acc,
                    folder_id: s.inbox,
                    uid: Some(77),
                    is_read: false,
                    is_flagged: false,
                    is_draft: false,
                    is_answered: false,
                    size: 9_600_000,
                    internal_date: T0,
                    parsed,
                    raw,
                },
                otherlook_engine::partial::SKELETON,
            )
            .unwrap();
        assert!(!st.get_message(id).unwrap().downloaded);
        id
    };
    let mut c = Client::spawn(&s.db);
    c.initialize();
    let m = c.call_json("get_message", json!({ "id": id }));
    assert!(m["body_text"].as_str().unwrap().contains("Sample text about a quokka"), "{m}");
    assert_eq!(m["attachments"], json!([{ "name": "sample.zip", "type": "application/zip", "size": 9_500_000 }]));
    let found = c.call_json("search_mail", json!({ "query": "quokka" }));
    assert_eq!(ids_of(&found), [id]);

    // Moving it to another account needs the whole message, which this server can't fetch.
    let err = c.call_err("move_messages", json!({ "ids": [s.invoice, id], "folder_id": s.inbox2 }));
    assert!(err.contains(&format!("Message {id} is only partly downloaded")) && err.contains("Nothing was changed"), "{err}");
    assert_eq!(c.call_json("get_message", json!({ "id": s.invoice }))["folder"], "INBOX");
    assert!(pending(&s.db).is_empty());
}

#[test]
fn get_message_truncates_long_bodies() {
    let s = seed();
    let body = "word ".repeat(12_000); // 60,000 chars
    let id = {
        let st = Store::open(&s.db).unwrap();
        insert(&st, s.acc, s.inbox, Msg::new(99, "long@x.example", ("Long", "long@x.example"), "Long one", &body, T0))
    };
    let mut c = Client::spawn(&s.db);
    c.initialize();
    let m = c.call_json("get_message", json!({ "id": id }));
    assert_eq!(m["body_text"].as_str().unwrap().chars().count(), 50_000);
    assert!(m["note"].as_str().unwrap().contains("truncated at 50000 of 60000"), "{}", m["note"]);
}

#[test]
fn get_thread_oldest_first_with_excerpts() {
    let s = seed();
    let mut c = Client::spawn(&s.db);
    c.initialize();
    let t = c.call_json("get_thread", json!({ "id": s.reply }));
    assert_eq!(t["count"], 2);
    assert_eq!(ids_of(&t), [s.invoice, s.reply]);
    let msgs = t["messages"].as_array().unwrap();
    assert_eq!(msgs[0]["folder"], "INBOX");
    assert_eq!(msgs[1]["folder"], "Sent");
    assert_eq!(msgs[1]["to"], "Bob Builder");
    assert_eq!(msgs[1]["excerpt"], "Thanks Bob, paid today.");
    assert!(msgs[0]["excerpt"].as_str().unwrap().starts_with("Please find the invoice"));
    assert!(c.call_err("get_thread", json!({ "id": 31337 })).contains("No message with id 31337"));
}

#[test]
fn top_senders_counts() {
    let s = seed();
    let mut c = Client::spawn(&s.db);
    c.initialize();
    let r = c.call_json("top_senders", json!({ "folder_id": s.inbox }));
    let senders = r["senders"].as_array().unwrap();
    assert_eq!(r["messages_scanned"], 5);
    assert_eq!(senders[0]["email"], "news@shop.example");
    assert_eq!(senders[0]["name"], "Shop News");
    assert_eq!(senders[0]["count"], 3);
    assert_eq!(senders[0]["unread"], 3);
    assert_eq!(chrono_ts(senders[0]["newest"].as_str().unwrap()), T0 - 86_400);
    assert_eq!(senders.len(), 3);
    let carol = senders.iter().find(|x| x["email"] == "carol@example.net").unwrap();
    assert_eq!((carol["count"].as_i64(), carol["unread"].as_i64()), (Some(1), Some(0)));

    let r = c.call_json("top_senders", json!({ "limit": 1 }));
    assert_eq!(r["messages_scanned"], 6); // unified inbox
    assert_eq!(r["distinct_senders"], 4);
    assert_eq!(r["senders"].as_array().unwrap().len(), 1);
    let r = c.call_json("top_senders", json!({ "account_id": s.acc, "role": "sent" }));
    assert_eq!(r["senders"][0]["email"], "quinn@owner.example");
}

// ------------------------------------------------------------------------------ changes

#[test]
fn mark_flag_move_archive_apply_locally_and_queue() {
    let s = seed();
    let mut c = Client::spawn(&s.db);
    c.initialize();

    let text = c.call_ok("mark_read", json!({ "ids": [s.invoice, s.news[0]] }));
    assert!(text.contains("Marked 2 messages as read") && text.contains("syncs"), "{text}");
    assert_eq!(c.call_json("get_message", json!({ "id": s.invoice }))["unread"], false);
    c.call_ok("mark_read", json!({ "ids": [s.invoice], "read": false }));
    assert_eq!(c.call_json("get_message", json!({ "id": s.invoice }))["unread"], true);

    let text = c.call_ok("flag", json!({ "ids": [s.invoice] }));
    assert!(text.starts_with("Flagged 1 message."), "{text}");
    assert_eq!(c.call_json("get_message", json!({ "id": s.invoice }))["flagged"], true);
    c.call_ok("flag", json!({ "ids": [s.invoice], "flagged": false }));
    assert_eq!(c.call_json("get_message", json!({ "id": s.invoice }))["flagged"], false);

    let text = c.call_ok("move_messages", json!({ "ids": [s.news[1]], "folder_id": s.receipts }));
    assert!(text.contains("Moved 1 message to INBOX/Receipts"), "{text}");
    assert_eq!(c.call_json("get_message", json!({ "id": s.news[1] }))["folder"], "INBOX/Receipts");
    let text = c.call_ok("move_messages", json!({ "ids": [s.other], "folder_id": s.receipts }));
    assert!(text.contains("Moved 1 message to INBOX/Receipts") && text.contains("from another account"), "{text}");
    assert_eq!(c.call_json("get_message", json!({ "id": s.other }))["folder"], "INBOX/Receipts");
    assert!(pending(&s.db).iter().any(|a| matches!(a, Action::AppendCopy { account_id, .. } if *account_id == s.acc)));

    let text = c.call_ok("archive", json!({ "ids": [s.news[2]] }));
    assert!(text.contains("Archived 1 message to Archive"), "{text}");
    assert_eq!(c.call_json("get_message", json!({ "id": s.news[2] }))["folder"], "Archive");

    let acts = pending(&s.db);
    assert_eq!(acts.iter().filter(|a| matches!(a, Action::SetFlags { .. })).count(), 4);
    assert!(acts.iter().any(|a| matches!(a, Action::Move { to_path, .. } if to_path == "INBOX/Receipts")));
    assert!(acts.iter().any(|a| matches!(a, Action::Move { to_path, .. } if to_path == "Archive")));
}

#[test]
fn create_folder_then_move_into_it() {
    let s = seed();
    let mut c = Client::spawn(&s.db);
    c.initialize();

    let made = c.call_json("create_folder", json!({ "account_id": s.acc2, "name": "  Sample Folder " }));
    assert_eq!(made["path"], "Sample Folder", "{made}");
    assert_eq!(made["account_id"], s.acc2);
    assert!(made["note"].as_str().unwrap().contains("next sync"), "{made}");
    let id = made["id"].as_i64().unwrap();
    let listed = c.call_json("list_folders", json!({ "account_id": s.acc2 }));
    assert!(listed["folders"].as_array().unwrap().iter().any(|f| f["id"] == id), "{listed}");

    let sub = c.call_json("create_folder", json!({ "account_id": s.acc2, "name": "Below", "parent_folder_id": s.inbox2 }));
    assert_eq!(sub["path"], "INBOX/Below", "{sub}");

    let acts = pending(&s.db);
    let created: Vec<&str> = acts
        .iter()
        .filter_map(|a| match a {
            Action::CreateFolder { account_id, folder_path } if *account_id == s.acc2 => Some(folder_path.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(created, ["Sample Folder", "INBOX/Below"]);

    let err = c.call_err("create_folder", json!({ "account_id": s.acc2, "name": "Sample Folder" }));
    assert!(err.contains("already exists"), "{err}");
    let err = c.call_err("create_folder", json!({ "account_id": s.acc2, "name": "a/b" }));
    assert!(err.contains("can't contain"), "{err}");
    let err = c.call_err("create_folder", json!({ "account_id": s.acc2, "name": "   " }));
    assert!(err.contains("Enter a name"), "{err}");
    let err = c.call_err("create_folder", json!({ "account_id": s.acc2, "name": "X", "parent_folder_id": s.inbox }));
    assert!(err.contains("another account"), "{err}");
    let err = c.call_err("create_folder", json!({ "account_id": 777, "name": "X" }));
    assert!(err.contains("777"), "{err}");
    assert_eq!(pending(&s.db).len(), acts.len(), "a refused create queues nothing");

    // The new folder takes a move straight away, from its own account or another.
    let text = c.call_ok("move_messages", json!({ "ids": [s.invoice], "folder_id": id }));
    assert!(text.contains("Moved 1 message to Sample Folder") && text.contains("from another account"), "{text}");
    assert_eq!(c.call_json("get_message", json!({ "id": s.invoice }))["folder"], "Sample Folder");
}

#[test]
fn snooze_and_unsnooze() {
    let s = seed();
    let mut c = Client::spawn(&s.db);
    c.initialize();
    let err = c.call_err("snooze", json!({ "ids": [s.news[0]], "until": "tomorrow" }));
    assert!(err.contains("'until' must be a datetime"), "{err}");
    let err = c.call_err("snooze", json!({ "ids": [s.news[0]], "until": "2020-01-01T08:00" }));
    assert!(err.contains("in the future"), "{err}");

    let text = c.call_ok("snooze", json!({ "ids": [s.news[0]], "until": "2099-01-05T08:00" }));
    assert!(text.starts_with("Snoozed 1 message until 2099-01-05T08:00:00"), "{text}");
    assert!(text.contains("in Snoozed ("), "{text}");
    assert_eq!(c.call_json("get_message", json!({ "id": s.news[0] }))["folder"], "Snoozed");
    let folders = c.call_json("list_folders", json!({}));
    assert!(folders.to_string().contains("\"role\":\"snoozed\""), "{folders}");
    let listed = c.call_json("list_messages", json!({ "account_id": s.acc, "role": "snoozed" }));
    assert_eq!(listed["messages"].as_array().unwrap().len(), 1, "{listed}");
    let acts = pending(&s.db);
    assert!(acts.iter().any(|a| matches!(a, Action::SetKeyword { keyword, on: true, .. } if keyword == "$Snoozed")));
    assert!(acts.iter().any(|a| matches!(a, Action::Move { to_path, .. } if to_path == "Snoozed")));
    let wake: i64 = Store::open(&s.db).unwrap().next_snooze_wake().unwrap().unwrap();
    assert!(wake > 4_000_000_000);

    let text = c.call_ok("unsnooze", json!({ "ids": [s.news[0]] }));
    assert!(text.starts_with("Brought 1 message back to the Inbox."), "{text}");
    assert_eq!(c.call_json("get_message", json!({ "id": s.news[0] }))["folder"], "INBOX");
    assert_eq!(Store::open(&s.db).unwrap().next_snooze_wake().unwrap(), None);
    let text = c.call_ok("unsnooze", json!({ "ids": [s.news[0]] }));
    assert_eq!(text, "That message isn't snoozed; nothing was moved.");
}

#[test]
fn delete_moves_to_trash_then_removes_for_good() {
    let s = seed();
    let mut c = Client::spawn(&s.db);
    c.initialize();
    let text = c.call_ok("delete", json!({ "ids": [s.carol] }));
    assert!(text.contains("Moved 1 message to Deleted Items / Trash"), "{text}");
    let m = c.call_json("get_message", json!({ "id": s.carol }));
    assert_eq!(m["folder"], "Trash");
    assert_eq!(m["folder_id"], s.trash);
    let acts = pending(&s.db);
    assert!(
        acts.iter().any(|a| matches!(a, Action::Move { folder_path, to_path, .. } if folder_path == "INBOX" && to_path == "Trash")),
        "{acts:?}"
    );
    // Also visible to another reader of the database (as the app would see it).
    let st = Store::open(&s.db).unwrap();
    assert_eq!(st.get_message(s.carol).unwrap().summary.folder_id, s.trash);
    drop(st);

    let text = c.call_ok("delete", json!({ "ids": [s.carol] }));
    assert!(text.contains("Permanently deleted 1 message"), "{text}");
    assert!(c.call_err("get_message", json!({ "id": s.carol })).contains(&format!("No message with id {}", s.carol)));
    assert!(pending(&s.db).iter().any(|a| matches!(a, Action::Expunge { folder_path, .. } if folder_path == "Trash")));
}

#[test]
fn unknown_ids_are_tool_errors_and_change_nothing() {
    let s = seed();
    let mut c = Client::spawn(&s.db);
    c.initialize();
    assert_eq!(c.call_err("get_message", json!({ "id": 99999 })), "No message with id 99999");
    let err = c.call_err("delete", json!({ "ids": [s.invoice, 99999, 88888] }));
    assert!(err.contains("No messages with ids 99999, 88888"), "{err}");
    assert!(c.call_err("mark_read", json!({ "ids": [99999] })).contains("No message with id 99999"));
    assert!(c.call_err("archive", json!({ "ids": [] })).contains("at least one"));
    assert!(c.call_err("move_messages", json!({ "ids": [s.invoice], "folder_id": 777 })).contains("No folder with id 777"));
    assert!(c.call_err("save_draft", json!({ "account_id": 55, "to": ["a@b.example"], "subject": "x", "body": "y" })).contains("No account with id 55"));
    assert!(pending(&s.db).is_empty(), "nothing queued");
    assert_eq!(c.call_json("get_message", json!({ "id": s.invoice }))["folder"], "INBOX");
    // The server is still running.
    assert_eq!(c.request("ping", json!({}))["result"], json!({}));
}

#[test]
fn save_draft_reply_sets_threading_subject_and_quote() {
    let s = seed();
    let mut c = Client::spawn(&s.db);
    c.initialize();
    let text = c.call_ok(
        "save_draft",
        json!({ "reply_to_id": s.invoice, "body": "Hi Bob,\n\nThanks, I'll pay it this week.\n\nAdam" }),
    );
    assert!(text.starts_with("Draft saved to Drafts for quinn@owner.example; it appears once OtherLook syncs. It has not been sent: Quinn Test must review and send it from OtherLook."), "{text}");

    let drafts = drafts_raw(&s.db);
    assert_eq!(drafts.len(), 1);
    let (account, folder, raw) = &drafts[0];
    assert_eq!((*account, folder.as_str()), (s.acc, "Drafts"));
    assert!(raw.contains("Subject: RE: Quarterly invoice\r\n"), "{raw}");
    assert!(raw.contains("In-Reply-To: <inv1@example.com>"), "{raw}");
    assert!(raw.contains("References: <inv1@example.com>"), "{raw}");
    assert!(raw.contains("From: \"Quinn Test\" <quinn@owner.example>") || raw.contains("From: Quinn Test <quinn@owner.example>"), "{raw}");
    assert!(raw.contains("To: \"Bob Builder\" <bob@example.com>") || raw.contains("To: Bob Builder <bob@example.com>"), "{raw}");
    assert!(!raw.to_lowercase().contains("bcc:"));

    let parsed = otherlook_engine::mime::parse(raw.as_bytes());
    assert_eq!(parsed.subject, "RE: Quarterly invoice");
    assert!(parsed.in_reply_to.as_deref().unwrap_or("").contains("inv1@example.com"));
    let text_body = parsed.body_text;
    assert!(text_body.contains("Thanks, I'll pay it this week."), "{text_body}");
    assert!(text_body.contains("________________________________"), "{text_body}");
    assert!(text_body.contains("From: Bob Builder <bob@example.com>"), "{text_body}");
    assert!(text_body.contains("Subject: Quarterly invoice"), "{text_body}");
    assert!(text_body.contains("Please find the invoice for Q3 below."), "{text_body}");
    let html = parsed.body_html.unwrap_or_default();
    assert!(html.contains("<p>Hi Bob,</p>"), "{html}");
    assert!(html.contains("<b>Sent:</b>"), "{html}");
    let new_pos = html.find("pay it this week").unwrap();
    let quote_pos = html.find("Please find the invoice").unwrap();
    assert!(new_pos < quote_pos, "new text goes above the quote");

    // "Re:" isn't doubled, and replying to our own sent mail goes to its recipients.
    c.call_ok("save_draft", json!({ "reply_to_id": s.carol, "body": "See you there." }));
    c.call_ok("save_draft", json!({ "reply_to_id": s.reply, "body": "Following up." }));
    let drafts = drafts_raw(&s.db);
    assert!(drafts[1].2.contains("Subject: RE: Lunch on Friday?\r\n"), "{}", drafts[1].2);
    assert!(drafts[1].2.contains("carol@example.net"));
    assert!(drafts[2].2.contains("Subject: RE: Quarterly invoice\r\n"), "{}", drafts[2].2);
    let to_line = drafts[2].2.lines().find(|l| l.starts_with("To:")).unwrap().to_string();
    assert!(to_line.contains("bob@example.com"), "{to_line}");

    // Nothing was delivered anywhere: the only queued actions are draft appends.
    assert!(pending(&s.db).iter().all(|a| matches!(a, Action::AppendDraft { .. })));
}

#[test]
fn save_draft_new_message_plain_and_html() {
    let s = seed();
    let mut c = Client::spawn(&s.db);
    c.initialize();
    let text = c.call_ok(
        "save_draft",
        json!({
            "account_id": s.acc,
            "to": ["Eve Example <eve@example.com>, frank@example.com"],
            "cc": ["grace@example.com"],
            "bcc": ["hidden@example.com"],
            "subject": "Plans & ideas",
            "body": "Hello <team>,\n\nA & B.\nSecond line."
        }),
    );
    assert!(text.contains("To: Eve Example <eve@example.com>, frank@example.com; Cc: grace@example.com"), "{text}");
    c.call_ok("save_draft", json!({ "account_id": s.acc2, "to": "x@example.com", "subject": "Hi", "body": "<p>Already <b>HTML</b></p>" }));

    let drafts = drafts_raw(&s.db);
    assert_eq!(drafts.len(), 2);
    let p = otherlook_engine::mime::parse(drafts[0].2.as_bytes());
    assert_eq!(p.subject, "Plans & ideas");
    assert_eq!(p.to.iter().map(|a| a.email.as_str()).collect::<Vec<_>>(), ["eve@example.com", "frank@example.com"]);
    assert_eq!(p.cc.len(), 1);
    // Drafts keep Bcc (as Outlook does) so it survives reopening; only sent mail drops it.
    assert_eq!(otherlook_engine::mime::bcc_of(drafts[0].2.as_bytes())[0].email, "hidden@example.com");
    let html = p.body_html.unwrap();
    assert!(html.contains("<p>Hello &lt;team&gt;,</p>"), "{html}");
    assert!(html.contains("A &amp; B.<br>"), "{html}");
    assert!(p.in_reply_to.is_none());

    assert_eq!(drafts[1].0, s.acc2);
    let p = otherlook_engine::mime::parse(drafts[1].2.as_bytes());
    assert!(p.body_html.unwrap().contains("Already <b>HTML</b>"));
    assert!(p.body_text.contains("Already HTML"), "{}", p.body_text);

    // Validation.
    assert!(c.call_err("save_draft", json!({ "account_id": s.acc, "subject": "x", "body": "y" })).contains("'to' is required"));
    assert!(c.call_err("save_draft", json!({ "account_id": s.acc, "to": ["a@b.example"], "body": "y" })).contains("'subject' is required"));
    assert!(c.call_err("save_draft", json!({ "to": ["a@b.example"], "subject": "x", "body": "y" })).contains("account_id"));
    assert!(c.call_err("save_draft", json!({ "account_id": s.acc, "to": ["not-an-address"], "subject": "x", "body": "y" })).contains("not a valid email"));
    assert!(c.call_err("save_draft", json!({ "reply_to_id": 4040, "body": "y" })).contains("No message with id 4040"));
    assert_eq!(drafts_raw(&s.db).len(), 2);
}

// ------------------------------------------------------------------------------ concurrency

#[test]
fn concurrent_writer_does_not_lock_out_mcp_calls() {
    let s = seed();
    let mut c = Client::spawn(&s.db);
    c.initialize();
    c.call_json("list_accounts", json!({})); // open the database

    let stop = Arc::new(AtomicBool::new(false));
    let writer = {
        let (db, stop, acc, inbox) = (s.db.clone(), stop.clone(), s.acc, s.inbox);
        std::thread::spawn(move || {
            let st = Store::open(&db).unwrap();
            let mut n = 0u32;
            while !stop.load(Ordering::Relaxed) {
                let mid = format!("load{n}@example.com");
                st.transaction(|tx| {
                    insert(tx, acc, inbox, Msg::new(1000 + n, &mid, ("Load", "load@example.com"), "Load test", "Concurrent writer body text", T0 - 999_999));
                    tx.set_read(&[1], n.is_multiple_of(2))?;
                    Ok(())
                })
                .unwrap();
                n += 1;
            }
            n
        })
    };

    let started = Instant::now();
    let mut calls = 0;
    while started.elapsed() < Duration::from_secs(3) || calls < 40 {
        let (text, err) = c.call("list_messages", json!({ "folder_id": s.inbox, "limit": 5 }));
        assert!(!err, "list_messages failed under load: {text}");
        let (text, err) = c.call("mark_read", json!({ "ids": [s.invoice], "read": calls % 2 == 0 }));
        assert!(!err, "mark_read failed under load: {text}");
        let (text, err) = c.call("search_mail", json!({ "query": "concurrent" }));
        assert!(!err, "search_mail failed under load: {text}");
        assert!(!text.contains("locked"), "{text}");
        calls += 1;
    }
    stop.store(true, Ordering::Relaxed);
    let written = writer.join().unwrap();
    assert!(written > 10, "the writer barely ran ({written} writes)");
    let total = c.call_json("list_messages", json!({ "folder_id": s.inbox, "limit": 1 }));
    assert_eq!(total["has_more"], true);
}

// ------------------------------------------------------------------------------ OtherLook Plus

#[test]
fn tools_need_plus() {
    let s = seed();
    // Lapsed: the app cached a refusal.
    Store::open(&s.db).unwrap().set_setting(otherlook_engine::plus::STATE_SETTING, r#"{"status":"ended","keyHint":"TEST"}"#).unwrap();
    let mut c = Client::spawn(&s.db);
    c.initialize();
    let err = c.call_err("list_accounts", json!({}));
    assert!(err.contains("needs OtherLook Plus"), "{err}");
    let err = c.call_err("list_events", json!({}));
    assert!(err.contains("needs OtherLook Plus"), "{err}");
    let err = c.call_err("create_folder", json!({ "account_id": s.acc, "name": "Sample Folder" }));
    assert!(err.contains("needs OtherLook Plus"), "{err}");
    assert!(pending(&s.db).is_empty());

    // Unlocked again: works without restarting the server.
    common::unlock_plus(&Store::open(&s.db).unwrap());
    let ok = c.call_ok("list_accounts", json!({}));
    assert!(ok.contains("\"accounts\""), "{ok}");
}
