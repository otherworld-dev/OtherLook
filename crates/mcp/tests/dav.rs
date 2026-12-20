//! The Nextcloud tools (contacts, calendar, tasks), driven over stdio against a seeded
//! temporary database.

mod common;

use chrono::{Local, TimeZone, Utc};
use common::*;
use serde_json::{json, Value};

const NO_NEXTCLOUD: &str =
    "No Nextcloud account is set up in OtherLook yet. Add one under File → Add Account → Nextcloud.";
const MEETING_REFUSAL: &str =
    "This is a meeting with other people; change it in OtherLook so attendees are handled properly.";
const SYNC_LINE: &str = "Saved in OtherLook now; OtherLook syncs it to Nextcloud within a few seconds while it's running, or when it next starts.";

fn setup() -> (Seed, DavSeed, Client) {
    let s = seed();
    let d = seed_dav(&s);
    let mut c = Client::spawn(&s.db);
    c.initialize();
    (s, d, c)
}

fn utc(y: i32, mo: u32, d: u32, h: u32, mi: u32) -> i64 {
    Utc.with_ymd_and_hms(y, mo, d, h, mi, 0).unwrap().timestamp()
}

fn local(y: i32, mo: u32, d: u32, h: u32, mi: u32) -> i64 {
    Local.with_ymd_and_hms(y, mo, d, h, mi, 0).single().unwrap().timestamp()
}

/// A write result: its last line is the sync note.
fn assert_saved(text: &str) {
    assert_eq!(text.lines().last(), Some(SYNC_LINE), "{text}");
}

fn dirty(s: &Seed, id: i64) -> String {
    let conn = rusqlite::Connection::open(&s.db).unwrap();
    conn.query_row("SELECT dirty FROM dav_objects WHERE id = ?1", [id], |r| r.get(0)).unwrap()
}

fn events(r: &Value) -> &Vec<Value> {
    r["events"].as_array().unwrap()
}

fn titles(r: &Value, key: &str) -> Vec<String> {
    r[key].as_array().unwrap().iter().map(|e| e["title"].as_str().unwrap().to_string()).collect()
}

fn slots(r: &Value) -> Vec<(i64, i64)> {
    r["slots"].as_array().unwrap().iter().map(|x| (ts(&x["start"]), ts(&x["end"]))).collect()
}

/// `block` minus `busy`, the slow obvious way, for checking find_free_time.
fn expected_free(block: (i64, i64), busy: &[(i64, i64)], min_secs: i64) -> Vec<(i64, i64)> {
    let mut free = vec![block];
    for &(bs, be) in busy {
        free = free
            .into_iter()
            .flat_map(|(s, e)| {
                if be <= s || bs >= e {
                    vec![(s, e)]
                } else {
                    let mut v = Vec::new();
                    if bs > s {
                        v.push((s, bs));
                    }
                    if be < e {
                        v.push((be, e));
                    }
                    v
                }
            })
            .collect();
    }
    free.into_iter().filter(|(s, e)| e - s >= min_secs).collect()
}

// ------------------------------------------------------------------------------ setup

#[test]
fn every_nextcloud_tool_says_when_there_is_no_account() {
    let s = seed();
    let mut c = Client::spawn(&s.db);
    c.initialize();
    let calls = [
        ("list_calendars", json!({})),
        ("list_events", json!({})),
        ("get_event", json!({ "event_id": 1 })),
        ("find_free_time", json!({ "from": "2026-11-02", "to": "2026-11-03", "duration_minutes": 30 })),
        ("add_event", json!({ "title": "x", "start": "2026-11-02T10:00" })),
        ("update_event", json!({ "event_id": 1, "scope": "series", "title": "x" })),
        ("delete_event", json!({ "event_id": 1, "scope": "series" })),
        ("search_contacts", json!({ "query": "jane" })),
        ("get_contact", json!({ "id": 1 })),
        ("add_contact", json!({ "display_name": "Jane" })),
        ("update_contact", json!({ "id": 1, "title": "x" })),
        ("list_tasks", json!({})),
        ("add_task", json!({ "title": "x" })),
        ("complete_task", json!({ "id": 1 })),
        ("update_task", json!({ "id": 1, "title": "x" })),
    ];
    for (tool, args) in calls {
        assert_eq!(c.call_err(tool, args), NO_NEXTCLOUD, "{tool}");
    }
    // Mail still works.
    c.call_json("list_accounts", json!({}));
}

#[test]
fn list_calendars_shows_calendars_lists_and_defaults() {
    let (_s, d, mut c) = setup();
    let r = c.call_json("list_calendars", json!({}));
    let cals = r["calendars"].as_array().unwrap();
    let names: Vec<&str> = cals.iter().map(|c| c["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["Holidays", "Personal", "Tasks", "Work"]);
    let holidays = &cals[0];
    assert_eq!(holidays["id"], d.holidays);
    assert_eq!(holidays["read_only"], true);
    assert_eq!(holidays["colour"], "#FF0000");
    assert_eq!(holidays["account"], "Nextcloud");
    assert_eq!((holidays["events"].as_bool(), holidays["tasks"].as_bool()), (Some(true), Some(false)));
    assert_eq!((cals[2]["events"].as_bool(), cals[2]["tasks"].as_bool()), (Some(false), Some(true)));
    let books = r["address_books"].as_array().unwrap();
    assert_eq!(books.len(), 1);
    assert_eq!(books[0]["id"], d.book);
    assert_eq!(books[0]["contacts"], 2);
    // Defaults skip the read-only calendar.
    assert_eq!(r["default_calendar_id"], d.personal);
    assert_eq!(r["default_task_list_id"], d.tasks);
    assert_eq!(r["default_address_book_id"], d.book);
    assert!(c.call_err("list_calendars", json!({ "x": 1 })).contains("takes no arguments"));
}

// ------------------------------------------------------------------------------ calendar

#[test]
fn list_events_in_a_window() {
    let (_s, d, mut c) = setup();
    let r = c.call_json("list_events", json!({ "from": "2026-11-02", "to": "2026-11-08" }));
    assert_eq!(titles(&r, "events"), ["Lunch with Carol", "Budget review"]);
    let lunch = &events(&r)[0];
    assert_eq!(lunch["event_id"], d.lunch);
    assert_eq!(ts(&lunch["start"]), utc(2026, 11, 4, 12, 0));
    assert_eq!(ts(&lunch["end"]), utc(2026, 11, 4, 13, 0));
    assert_eq!(lunch["location"], "The Crown");
    assert_eq!(lunch["calendar"], "Personal");
    assert_eq!(lunch["calendar_id"], d.personal);
    assert_eq!(lunch["recurring"], false);
    assert_eq!(lunch["recurrence_id"], Value::Null);
    assert_eq!(lunch["attendees"], 0);
    assert_eq!(lunch["all_day"], false);
    let meeting = &events(&r)[1];
    assert_eq!(meeting["attendees"], 2);
    assert_eq!(meeting["my_status"], "accepted");

    // One calendar only; all-day events give dates.
    let r = c.call_json("list_events", json!({ "from": "2026-11-02", "to": "2026-11-08", "calendar_id": d.work }));
    assert!(events(&r).is_empty());
    let r = c.call_json("list_events", json!({ "from": "2026-12-25", "to": "2026-12-25" }));
    let xmas = &events(&r)[0];
    assert_eq!((xmas["start"].as_str(), xmas["end"].as_str(), xmas["all_day"].as_bool()), (Some("2026-12-25"), Some("2026-12-25"), Some(true)));

    // The default window works; bad windows are refused.
    c.call_json("list_events", json!({}));
    assert!(c.call_err("list_events", json!({ "from": "2026-11-08", "to": "2026-11-02" })).contains("'to' must be after 'from'"));
    assert!(c.call_err("list_events", json!({ "from": "2026-01-01", "to": "2027-06-01" })).contains("more than 366 days"));
    assert!(c.call_err("list_events", json!({ "from": "next tuesday" })).contains("ISO date"));
    assert!(c.call_err("list_events", json!({ "calendar_id": d.tasks })).contains("can't hold events"));
}

#[test]
fn recurring_event_keeps_local_time_across_the_dst_change() {
    let (_s, d, mut c) = setup();
    // 09:00 Europe/London daily: 08:00Z in BST, 09:00Z after the clocks go back on 25 October.
    let r = c.call_json(
        "list_events",
        json!({ "from": "2026-10-24T00:00:00Z", "to": "2026-10-27T00:00:00Z", "calendar_id": d.work }),
    );
    let starts: Vec<i64> = events(&r).iter().map(|e| ts(&e["start"])).collect();
    assert_eq!(starts, [utc(2026, 10, 24, 8, 0), utc(2026, 10, 25, 9, 0), utc(2026, 10, 26, 9, 0)]);
    for e in events(&r) {
        assert_eq!(e["recurring"], true);
        assert_eq!(ts(&e["recurrence_id"]), ts(&e["start"]));
        assert_eq!(e["event_id"], d.standup);
    }

    // find_free_time sees the same: busy 08:00-08:30Z, then 09:00-09:30Z.
    let r = c.call_json(
        "find_free_time",
        json!({
            "from": "2026-10-24T00:00:00Z",
            "to": "2026-10-27T00:00:00Z",
            "duration_minutes": 30,
            "working_hours_only": false,
            "calendar_ids": [d.work],
        }),
    );
    assert_eq!(r["busy_events"], 3);
    assert_eq!(r["working_hours"], Value::Null);
    assert_eq!(
        slots(&r),
        [
            (utc(2026, 10, 24, 0, 0), utc(2026, 10, 24, 8, 0)),
            (utc(2026, 10, 24, 8, 30), utc(2026, 10, 25, 9, 0)),
            (utc(2026, 10, 25, 9, 30), utc(2026, 10, 26, 9, 0)),
            (utc(2026, 10, 26, 9, 30), utc(2026, 10, 27, 0, 0)),
        ]
    );
    assert_eq!(r["slots"][0]["minutes"], 480);

    // Working hours (local) on the Monday after the change, around the 09:00Z standup.
    let r = c.call_json(
        "find_free_time",
        json!({ "from": "2026-10-26", "to": "2026-10-26", "duration_minutes": 15, "calendar_ids": [d.work] }),
    );
    let block = (local(2026, 10, 26, 9, 0), local(2026, 10, 26, 17, 30));
    let standup = (utc(2026, 10, 26, 9, 0), utc(2026, 10, 26, 9, 30));
    assert_eq!(slots(&r), expected_free(block, &[standup], 15 * 60));
    // The weekend has no working hours.
    let r = c.call_json("find_free_time", json!({ "from": "2026-10-24", "to": "2026-10-25", "duration_minutes": 15 }));
    assert!(slots(&r).is_empty());
}

#[test]
fn find_free_time_in_working_hours() {
    let (_s, d, mut c) = setup();
    // Wednesday 4 November: lunch 12:00-13:00Z in Personal.
    let r = c.call_json("find_free_time", json!({ "from": "2026-11-04", "to": "2026-11-04", "duration_minutes": 30 }));
    let block = (local(2026, 11, 4, 9, 0), local(2026, 11, 4, 17, 30));
    let lunch = (utc(2026, 11, 4, 12, 0), utc(2026, 11, 4, 13, 0));
    assert_eq!(slots(&r), expected_free(block, &[lunch], 30 * 60));
    assert_eq!(r["working_hours"], "09:00-17:30 Monday to Friday, local time");

    // Only Work counts: the whole day is free.
    let r = c.call_json(
        "find_free_time",
        json!({ "from": "2026-11-04", "to": "2026-11-04", "duration_minutes": 30, "calendar_ids": [d.work] }),
    );
    assert_eq!(slots(&r), [block]);

    // A free event doesn't block; a busy all-day one blocks the whole day.
    c.call_ok("add_event", json!({ "title": "Out", "start": "2026-11-04", "all_day": true, "show_as": "free" }));
    let r = c.call_json("find_free_time", json!({ "from": "2026-11-04", "to": "2026-11-04", "duration_minutes": 30 }));
    assert_eq!(slots(&r), expected_free(block, &[lunch], 30 * 60));
    c.call_ok("add_event", json!({ "title": "Away", "start": "2026-11-04", "show_as": "oof" }));
    let r = c.call_json("find_free_time", json!({ "from": "2026-11-04", "to": "2026-11-04", "duration_minutes": 30 }));
    assert!(slots(&r).is_empty(), "{r}");

    // Longer than any gap: nothing.
    let r = c.call_json(
        "find_free_time",
        json!({ "from": "2026-11-05", "to": "2026-11-05", "duration_minutes": 600, "calendar_ids": [d.work] }),
    );
    assert!(slots(&r).is_empty());
    assert!(c.call_err("find_free_time", json!({ "from": "2026-11-05", "to": "2026-11-06" })).contains("duration_minutes"));
    assert!(c.call_err("find_free_time", json!({ "from": "2026-11-05", "to": "2026-11-06", "duration_minutes": 2 })).contains("between 5"));
    assert!(c
        .call_err("find_free_time", json!({ "from": "2026-11-05", "to": "2026-11-06", "duration_minutes": 30, "calendar_ids": [999] }))
        .contains("No calendar with id 999"));
}

#[test]
fn get_event_in_full() {
    let (_s, d, mut c) = setup();
    let e = c.call_json("get_event", json!({ "event_id": d.meeting }));
    assert_eq!(e["title"], "Budget review");
    assert_eq!(e["organizer"]["email"], "boss@example.com");
    let atts = e["attendees"].as_array().unwrap();
    assert_eq!(atts.len(), 2);
    assert_eq!(atts[0]["email"], "quinn@owner.example");
    assert_eq!(atts[0]["status"], "accepted");
    assert_eq!(atts[1]["status"], "needs_action");
    assert_eq!(e["my_status"], "accepted");
    assert!(e["note"].as_str().unwrap().contains("only be changed or deleted in OtherLook"));

    let e = c.call_json("get_event", json!({ "event_id": d.lunch }));
    assert_eq!(e["description"], "Bring the plans");
    assert_eq!(e["recurring"], false);
    assert_eq!(e["repeat"], Value::Null);
    assert_eq!(e["read_only"], false);
    assert!(e["attendees"].as_array().unwrap().is_empty());

    // One occurrence of a repeating event, by the recurrence_id list_events gives.
    let r = c.call_json("list_events", json!({ "from": "2026-10-26", "to": "2026-10-26", "calendar_id": d.work }));
    let rid = events(&r)[0]["recurrence_id"].clone();
    let e = c.call_json("get_event", json!({ "event_id": d.standup, "recurrence_id": rid }));
    assert_eq!(ts(&e["start"]), utc(2026, 10, 26, 9, 0));
    assert_eq!(e["timezone"], "Europe/London");
    assert_eq!(e["repeat"]["freq"], "daily");
    assert_eq!(e["repeat"]["count"], 14);
    assert!(c
        .call_err("get_event", json!({ "event_id": d.standup, "recurrence_id": "2026-10-26T10:17:00Z" }))
        .contains("has no occurrence"));

    let e = c.call_json("get_event", json!({ "event_id": d.holiday }));
    assert_eq!((e["start"].as_str(), e["end"].as_str()), (Some("2026-12-25"), Some("2026-12-25")));
    assert_eq!(e["read_only"], true);
    assert_eq!(c.call_err("get_event", json!({ "event_id": 9999 })), "No event with id 9999");
}

#[test]
fn add_event_saves_locally_for_sync() {
    let (s, d, mut c) = setup();
    let text = c.call_ok(
        "add_event",
        json!({
            "title": "Dentist",
            "start": "2026-11-09T10:00",
            "duration_minutes": 45,
            "location": "High St",
            "description": "Check-up",
            "reminder_minutes": 30,
        }),
    );
    assert_saved(&text);
    assert!(text.contains("to \"Personal\""), "{text}");
    let id: i64 = text.split("event_id ").nth(1).unwrap().split('.').next().unwrap().parse().unwrap();
    assert_eq!(dirty(&s, id), "new");
    let e = c.call_json("get_event", json!({ "event_id": id }));
    assert_eq!(e["title"], "Dentist");
    assert_eq!(ts(&e["start"]), local(2026, 11, 9, 10, 0));
    assert_eq!(ts(&e["end"]), local(2026, 11, 9, 10, 45));
    assert_eq!(e["location"], "High St");
    assert_eq!(e["description"], "Check-up");
    assert_eq!(e["reminders_minutes_before"], json!([30]));
    assert_eq!(e["show_as"], "busy");
    assert_eq!(e["calendar_id"], d.personal);
    assert!(e["attendees"].as_array().unwrap().is_empty());
    assert_eq!(e["organizer"], Value::Null);

    // Repeating weekly on Mondays and Wednesdays, four times, in another calendar.
    let text = c.call_ok(
        "add_event",
        json!({
            "calendar_id": d.work,
            "title": "Gym",
            "start": "2026-11-09T07:00",
            "end": "2026-11-09T08:00",
            "repeat": { "freq": "weekly", "by_day": ["MO", "WE"], "count": 4 },
        }),
    );
    assert!(text.contains("repeats weekly on MO, WE, 4 times"), "{text}");
    let r = c.call_json("list_events", json!({ "from": "2026-11-09", "to": "2026-11-30", "calendar_id": d.work }));
    let starts: Vec<i64> = events(&r).iter().map(|e| ts(&e["start"])).collect();
    assert_eq!(starts, [local(2026, 11, 9, 7, 0), local(2026, 11, 11, 7, 0), local(2026, 11, 16, 7, 0), local(2026, 11, 18, 7, 0)]);

    // All-day from a date: one day, shown as free.
    let text = c.call_ok("add_event", json!({ "title": "Conference", "start": "2026-11-12", "end": "2026-11-13" }));
    assert!(text.contains("all day Thu 12 Nov 2026 to Fri 13 Nov 2026"), "{text}");
    let r = c.call_json("list_events", json!({ "from": "2026-11-12", "to": "2026-11-13" }));
    let conf = events(&r).iter().find(|e| e["title"] == "Conference").unwrap();
    assert_eq!((conf["start"].as_str(), conf["end"].as_str()), (Some("2026-11-12"), Some("2026-11-13")));
    assert_eq!(conf["show_as"], "free");

    // Refusals.
    let err = c.call_err("add_event", json!({ "title": "x", "start": "2026-11-09T10:00", "attendees": ["carol@example.net"] }));
    assert!(err.contains("draft an invitation email instead"), "{err}");
    let err = c.call_err("add_event", json!({ "calendar_id": d.holidays, "title": "x", "start": "2026-11-09T10:00" }));
    assert!(err.contains("\"Holidays\" is read-only"), "{err}");
    let err = c.call_err("add_event", json!({ "calendar_id": d.tasks, "title": "x", "start": "2026-11-09T10:00" }));
    assert!(err.contains("can't hold events"), "{err}");
    assert!(c.call_err("add_event", json!({ "title": "x", "start": "2026-11-09T10:00", "end": "2026-11-09T09:00" })).contains("end before it starts"));
    assert!(c.call_err("add_event", json!({ "title": "x", "start": "2026-11-09T10:00", "end": "2026-11-09T11:00", "duration_minutes": 5 })).contains("not both"));
    assert!(c.call_err("add_event", json!({ "title": "x", "start": "2026-11-09", "all_day": false })).contains("needs a time"));
    assert!(c.call_err("add_event", json!({ "title": "x", "start": "2026-11-09T10:00", "repeat": { "freq": "daily", "by_day": ["MO"] } })).contains("only works with freq"));
    assert!(c.call_err("add_event", json!({ "title": "x", "start": "2026-11-09T10:00", "repeat": { "freq": "hourly" } })).contains("daily, weekly"));
}

#[test]
fn update_event_one_off_occurrence_and_series() {
    let (s, d, mut c) = setup();
    // A one-off: a new start keeps the length.
    let text = c.call_ok("update_event", json!({ "event_id": d.lunch, "scope": "series", "start": "2026-11-04T13:00:00Z", "title": "Late lunch" }));
    assert_saved(&text);
    let e = c.call_json("get_event", json!({ "event_id": d.lunch }));
    assert_eq!(e["title"], "Late lunch");
    assert_eq!((ts(&e["start"]), ts(&e["end"])), (utc(2026, 11, 4, 13, 0), utc(2026, 11, 4, 14, 0)));
    assert_eq!(e["location"], "The Crown");
    assert_eq!(dirty(&s, d.lunch), "new");
    c.call_ok("update_event", json!({ "event_id": d.lunch, "scope": "occurrence", "location": "" }));
    assert_eq!(c.call_json("get_event", json!({ "event_id": d.lunch }))["location"], "");

    // One occurrence of the standup moves; the others stay.
    let r = c.call_json("list_events", json!({ "from": "2026-10-27", "to": "2026-10-28", "calendar_id": d.work }));
    let rids: Vec<Value> = events(&r).iter().map(|e| e["recurrence_id"].clone()).collect();
    let text = c.call_ok(
        "update_event",
        json!({ "event_id": d.standup, "recurrence_id": rids[0], "scope": "occurrence", "start": "2026-10-27T11:00:00Z", "title": "Late standup" }),
    );
    assert!(text.contains("the rest of the series is unchanged"), "{text}");
    let r = c.call_json("list_events", json!({ "from": "2026-10-27", "to": "2026-10-28", "calendar_id": d.work }));
    let got: Vec<(String, i64)> = events(&r).iter().map(|e| (e["title"].as_str().unwrap().to_string(), ts(&e["start"]))).collect();
    assert_eq!(got, [("Late standup".to_string(), utc(2026, 10, 27, 11, 0)), ("Standup".to_string(), utc(2026, 10, 28, 9, 0))]);
    assert_eq!(ts(&events(&r)[0]["end"]), utc(2026, 10, 27, 11, 30));

    // The series: renamed everywhere but the changed occurrence; moved half an hour later
    // when measured from one occurrence.
    c.call_ok("update_event", json!({ "event_id": d.standup, "scope": "series", "title": "Daily standup" }));
    let r = c.call_json("list_events", json!({ "from": "2026-10-28", "to": "2026-10-29", "calendar_id": d.work }));
    assert_eq!(titles(&r, "events"), ["Daily standup", "Daily standup"]);
    let rid = events(&r)[0]["recurrence_id"].clone();
    c.call_ok("update_event", json!({ "event_id": d.standup, "recurrence_id": rid, "scope": "series", "start": "2026-10-28T09:30:00Z" }));
    let r = c.call_json("list_events", json!({ "from": "2026-10-20T00:00:00Z", "to": "2026-10-21T00:00:00Z", "calendar_id": d.work }));
    // 09:30 London in BST is 08:30Z.
    assert_eq!(ts(&events(&r)[0]["start"]), utc(2026, 10, 20, 8, 30));

    // Refusals.
    let err = c.call_err("update_event", json!({ "event_id": d.standup, "scope": "occurrence", "title": "x" }));
    assert!(err.contains("Give recurrence_id"), "{err}");
    assert!(c.call_err("update_event", json!({ "event_id": d.lunch, "scope": "series" })).contains("Nothing to change"));
    assert!(c.call_err("update_event", json!({ "event_id": d.lunch, "scope": "everything", "title": "x" })).contains("Unknown scope"));
    assert!(c.call_err("update_event", json!({ "event_id": d.lunch, "scope": "series", "end": "2026-11-04T12:00:00Z" })).contains("end before it starts"));
    let err = c.call_err("update_event", json!({ "event_id": d.lunch, "scope": "series", "invitees": ["x@example.com"] }));
    assert!(err.contains("draft an invitation email instead"), "{err}");
}

#[test]
fn meetings_with_attendees_are_refused() {
    let (s, d, mut c) = setup();
    let before = c.call_json("get_event", json!({ "event_id": d.meeting }));
    for (tool, args) in [
        ("update_event", json!({ "event_id": d.meeting, "scope": "series", "title": "Renamed" })),
        ("update_event", json!({ "event_id": d.meeting, "scope": "occurrence", "location": "Room 2" })),
        ("delete_event", json!({ "event_id": d.meeting, "scope": "series" })),
        ("delete_event", json!({ "event_id": d.meeting, "scope": "occurrence" })),
    ] {
        assert_eq!(c.call_err(tool, args), MEETING_REFUSAL, "{tool}");
    }
    assert_eq!(c.call_json("get_event", json!({ "event_id": d.meeting })), before);
    // Untouched: still as it came from the server.
    assert_eq!(dirty(&s, d.meeting), "new");
    let r = c.call_json("list_events", json!({ "from": "2026-11-05", "to": "2026-11-05" }));
    assert_eq!(titles(&r, "events"), ["Budget review"]);
}

#[test]
fn series_with_one_meeting_occurrence_is_refused() {
    // The series itself is private, but one occurrence was turned into a meeting.
    const ICS: &str = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//test//EN\r\n\
BEGIN:VEVENT\r\nUID:mixed-1@test\r\nDTSTAMP:20261101T000000Z\r\nDTSTART:20261102T100000Z\r\n\
DTEND:20261102T103000Z\r\nRRULE:FREQ=DAILY;COUNT=5\r\nSUMMARY:Focus time\r\nEND:VEVENT\r\n\
BEGIN:VEVENT\r\nUID:mixed-1@test\r\nDTSTAMP:20261101T000000Z\r\nRECURRENCE-ID:20261104T100000Z\r\n\
DTSTART:20261104T100000Z\r\nDTEND:20261104T103000Z\r\nSUMMARY:Focus time with Jane\r\n\
item1.attendee;PARTSTAT=ACCEPTED:mailto:jane@example.com\r\n\
END:VEVENT\r\nEND:VCALENDAR\r\n";
    let (s, d, mut c) = setup();
    let id = {
        let store = otherlook_engine::Store::open(&s.db).unwrap();
        otherlook_engine::dav::ops::put_event_raw(&store, d.work, None, ICS).unwrap()
    };
    for (tool, args) in [
        ("update_event", json!({ "event_id": id, "scope": "series", "title": "Renamed" })),
        ("delete_event", json!({ "event_id": id, "scope": "series" })),
    ] {
        assert_eq!(c.call_err(tool, args), MEETING_REFUSAL, "{tool}");
    }
}

#[test]
fn read_only_calendar_is_refused() {
    let (_s, d, mut c) = setup();
    let msg = "\"Holidays\" is read-only in Nextcloud, so this event can't be changed or deleted.";
    assert_eq!(c.call_err("update_event", json!({ "event_id": d.holiday, "scope": "series", "title": "x" })), msg);
    assert_eq!(c.call_err("delete_event", json!({ "event_id": d.holiday, "scope": "series" })), msg);
    let err = c.call_err("add_event", json!({ "calendar_id": d.holidays, "title": "x", "start": "2026-12-26" }));
    assert!(err.starts_with("\"Holidays\" is read-only, so events can't be added to it."), "{err}");
    let r = c.call_json("list_events", json!({ "from": "2026-12-25", "to": "2026-12-26" }));
    assert_eq!(titles(&r, "events"), ["Christmas Day"]);
}

#[test]
fn delete_event_occurrence_and_whole() {
    let (_s, d, mut c) = setup();
    let window = json!({ "from": "2026-10-19", "to": "2026-11-08", "calendar_id": d.work });
    let r = c.call_json("list_events", window.clone());
    assert_eq!(events(&r).len(), 14);
    let rid = events(&r)[3]["recurrence_id"].clone();
    let text = c.call_ok("delete_event", json!({ "event_id": d.standup, "recurrence_id": rid, "scope": "occurrence" }));
    assert_saved(&text);
    assert!(text.contains("the rest of the series is unchanged"), "{text}");
    let r = c.call_json("list_events", window.clone());
    assert_eq!(events(&r).len(), 13);
    assert!(events(&r).iter().all(|e| e["recurrence_id"] != rid));
    assert!(c.call_err("delete_event", json!({ "event_id": d.standup, "scope": "occurrence" })).contains("Give recurrence_id"));

    let text = c.call_ok("delete_event", json!({ "event_id": d.standup, "scope": "series" }));
    assert!(text.contains("and all its occurrences"), "{text}");
    assert!(events(&c.call_json("list_events", window)).is_empty());

    let text = c.call_ok("delete_event", json!({ "event_id": d.lunch, "scope": "series" }));
    assert!(text.starts_with("Deleted \"Lunch with Carol\" (Wed 4 Nov 2026"), "{text}");
    assert_eq!(c.call_err("get_event", json!({ "event_id": d.lunch })), format!("No event with id {}", d.lunch));
}

// ------------------------------------------------------------------------------ contacts

#[test]
fn search_and_read_contacts() {
    let (_s, d, mut c) = setup();
    let r = c.call_json("search_contacts", json!({ "query": "jane" }));
    assert_eq!(r["count"], 1);
    let jane = &r["contacts"][0];
    assert_eq!(jane["id"], d.jane);
    assert_eq!(jane["name"], "Jane Smith");
    assert_eq!(jane["emails"], json!(["jane@acme.example", "jane@home.example"]));
    assert_eq!(jane["phones"], json!(["+44 7700 900123"]));
    assert_eq!(jane["organisation"], "Acme");
    assert_eq!(jane["title"], "Director");
    assert_eq!(jane["address_book"], "Contacts");

    let r = c.call_json("search_contacts", json!({ "query": "bob@example.com" }));
    assert_eq!(r["contacts"][0]["id"], d.bob);
    assert_eq!(r["contacts"][0]["organisation"], Value::Null);
    let r = c.call_json("search_contacts", json!({ "query": "acme" }));
    assert_eq!(r["contacts"][0]["id"], d.jane);
    let r = c.call_json("search_contacts", json!({ "query": "zzz" }));
    assert_eq!(r["count"], 0);
    let r = c.call_json("search_contacts", json!({ "query": "example", "limit": 1 }));
    assert_eq!((r["count"].as_i64(), r["has_more"].as_bool()), (Some(1), Some(true)));
    assert!(c.call_err("search_contacts", json!({ "query": "  " })).contains("Give some words"));

    let full = c.call_json("get_contact", json!({ "id": d.jane }));
    assert_eq!(full["given_name"], "Jane");
    assert_eq!(full["family_name"], "Smith");
    assert_eq!(full["emails"][0], json!({ "label": "work", "value": "jane@acme.example" }));
    assert_eq!(full["phones"][0]["label"], "cell");
    assert_eq!(full["notes"], "Met at the trade fair");
    assert_eq!(full["has_photo"], false);
    assert_eq!(full["address_book_id"], d.book);
    assert!(full.get("photo").is_none());
    assert_eq!(c.call_err("get_contact", json!({ "id": 9999 })), "No contact with id 9999");
}

#[test]
fn add_and_update_contacts() {
    let (s, d, mut c) = setup();
    let text = c.call_ok(
        "add_contact",
        json!({
            "display_name": "Dave Jones",
            "emails": ["work: dave@example.org", "Dave <dave@home.example>"],
            "phones": ["mobile: 07700 900456"],
            "organisation": "Jones & Co",
            "title": "Owner",
            "notes": "Plumber",
        }),
    );
    assert_saved(&text);
    assert!(text.contains("to \"Contacts\""), "{text}");
    let id: i64 = text.split(", id ").nth(1).unwrap().split('.').next().unwrap().parse().unwrap();
    assert_eq!(dirty(&s, id), "new");
    let full = c.call_json("get_contact", json!({ "id": id }));
    assert_eq!(full["name"], "Dave Jones");
    assert_eq!((full["given_name"].as_str(), full["family_name"].as_str()), (Some("Dave"), Some("Jones")));
    // No label is written as none, which reads back as "other".
    assert_eq!(full["emails"], json!([{ "label": "work", "value": "dave@example.org" }, { "label": "other", "value": "dave@home.example" }]));
    assert_eq!(full["phones"], json!([{ "label": "cell", "value": "07700 900456" }]));
    assert_eq!((full["organisation"].as_str(), full["title"].as_str(), full["notes"].as_str()), (Some("Jones & Co"), Some("Owner"), Some("Plumber")));
    assert_eq!(c.call_json("search_contacts", json!({ "query": "plumber" }))["contacts"][0]["id"], id);

    // Only the given fields change; a new list keeps the labels of values that stay.
    let text = c.call_ok("update_contact", json!({ "id": d.jane, "title": "CEO" }));
    assert_saved(&text);
    let full = c.call_json("get_contact", json!({ "id": d.jane }));
    assert_eq!(full["title"], "CEO");
    assert_eq!(full["emails"].as_array().unwrap().len(), 2);
    assert_eq!(full["notes"], "Met at the trade fair");
    assert_eq!(dirty(&s, d.jane), "new");
    let text = c.call_ok("update_contact", json!({ "id": d.jane, "emails": ["jane@home.example", "bob@example.com"] }));
    assert!(text.contains("bob@example.com is also on contact"), "{text}");
    let full = c.call_json("get_contact", json!({ "id": d.jane }));
    assert_eq!(full["emails"], json!([{ "label": "home", "value": "jane@home.example" }, { "label": "other", "value": "bob@example.com" }]));
    assert_eq!(full["phones"][0]["value"], "+44 7700 900123");

    assert!(c.call_err("update_contact", json!({ "id": d.jane })).contains("Nothing to change"));
    assert!(c.call_err("add_contact", json!({ "display_name": "X", "emails": ["not an email"] })).contains("not a valid email"));
    assert!(c.call_err("add_contact", json!({ "display_name": "X", "phones": ["call me"] })).contains("phone number"));
    assert!(c.call_err("add_contact", json!({ "display_name": "X", "address_book_id": d.personal })).contains("can't hold contacts"));
    assert_eq!(c.call_err("update_contact", json!({ "id": 9999, "title": "x" })), "No contact with id 9999");
}

// ------------------------------------------------------------------------------ tasks

#[test]
fn list_tasks_with_parents_and_linked_email() {
    let (s, d, mut c) = setup();
    let r = c.call_json("list_tasks", json!({}));
    assert_eq!(titles(&r, "tasks"), ["Write report", "Pay invoice", "Draft outline"]);
    let tasks = r["tasks"].as_array().unwrap();
    let report = &tasks[0];
    assert_eq!(report["id"], d.report);
    assert_eq!(ts(&report["due"]), utc(2026, 11, 7, 17, 0));
    assert_eq!(report["priority"], "medium");
    assert_eq!(report["list"], "Tasks");
    assert_eq!(report["list_id"], d.tasks);
    assert_eq!(report["completed"], false);
    let invoice = &tasks[1];
    assert_eq!(invoice["id"], d.invoice_task);
    assert_eq!(invoice["due"], "2026-11-10");
    assert_eq!(invoice["priority"], "high");
    assert_eq!(invoice["linked_email"], json!({ "message_id": "inv1@example.com", "id": s.invoice }));
    assert_eq!(invoice["notes"], "From Bob Builder <bob@example.com>");
    let outline = &tasks[2];
    assert_eq!(outline["parent"], json!({ "id": d.report, "title": "Write report" }));
    assert_eq!(outline["due"], Value::Null);
    assert_eq!(outline["priority"], Value::Null);

    // The email it links to can be read.
    let m = c.call_json("get_message", json!({ "id": invoice["linked_email"]["id"] }));
    assert_eq!(m["subject"], "Quarterly invoice");

    let r = c.call_json("list_tasks", json!({ "include_completed": true }));
    let done = r["tasks"].as_array().unwrap().iter().find(|t| t["id"] == d.done_task).unwrap();
    assert_eq!(done["completed"], true);
    assert!(done["completed_at"].is_string());
    let r = c.call_json("list_tasks", json!({ "due_before": "2026-11-08" }));
    assert_eq!(titles(&r, "tasks"), ["Write report"]);
    let r = c.call_json("list_tasks", json!({ "due_before": "2026-11-10" }));
    assert_eq!(titles(&r, "tasks"), ["Write report", "Pay invoice"]);
    let r = c.call_json("list_tasks", json!({ "list_id": d.tasks }));
    assert_eq!(r["count"], 3);
    assert!(c.call_err("list_tasks", json!({ "list_id": d.personal })).contains("can't hold tasks"));
}

#[test]
fn add_tasks_from_scratch_from_an_email_and_as_subtasks() {
    let (s, d, mut c) = setup();
    let text = c.call_ok("add_task", json!({ "title": "Book MOT", "due": "2026-11-20", "priority": "low", "notes": "Garage on Mill Rd" }));
    assert_saved(&text);
    assert!(text.contains("to \"Tasks\", due Fri 20 Nov 2026"), "{text}");
    let id: i64 = text.split("task id ").nth(1).unwrap().split('.').next().unwrap().parse().unwrap();
    assert_eq!(dirty(&s, id), "new");
    let r = c.call_json("list_tasks", json!({}));
    let t = r["tasks"].as_array().unwrap().iter().find(|t| t["id"] == id).unwrap();
    assert_eq!((t["due"].as_str(), t["priority"].as_str(), t["notes"].as_str()), (Some("2026-11-20"), Some("low"), Some("Garage on Mill Rd")));

    // From an email: linked by Message-ID, notes default to the sender.
    let text = c.call_ok("add_task", json!({ "title": "Reply to Carol", "from_message_id": s.carol, "due": "2026-11-03T17:00" }));
    assert!(text.contains("linked to message"), "{text}");
    let r = c.call_json("list_tasks", json!({}));
    let t = r["tasks"].as_array().unwrap().iter().find(|t| t["title"] == "Reply to Carol").unwrap();
    assert_eq!(t["linked_email"], json!({ "message_id": "carol1@example.net", "id": s.carol }));
    assert_eq!(t["notes"], "From Carol <carol@example.net>");
    assert_eq!(ts(&t["due"]), local(2026, 11, 3, 17, 0));
    // Again: the open task is reused.
    let text = c.call_ok("add_task", json!({ "title": "Again", "from_message_id": s.carol }));
    assert!(text.contains("already has an open task"), "{text}");
    assert!(!titles(&c.call_json("list_tasks", json!({})), "tasks").contains(&"Again".to_string()));
    assert_eq!(c.call_err("add_task", json!({ "title": "x", "from_message_id": 9999 })), "No message with id 9999");

    // A subtask goes in its parent's list.
    let text = c.call_ok("add_task", json!({ "title": "Find sources", "parent_id": d.report }));
    assert!(text.contains("as a subtask of \"Write report\""), "{text}");
    let r = c.call_json("list_tasks", json!({}));
    let t = r["tasks"].as_array().unwrap().iter().find(|t| t["title"] == "Find sources").unwrap();
    assert_eq!(t["parent"]["id"], d.report);

    assert!(c.call_err("add_task", json!({ "title": "x", "list_id": d.personal })).contains("can't hold tasks"));
    assert!(c.call_err("add_task", json!({ "title": "x", "priority": "urgent!" })).contains("Unknown priority"));
    assert!(c.call_err("add_task", json!({ "title": " " })).contains("'title' can't be empty"));
}

#[test]
fn complete_and_update_tasks() {
    let (s, d, mut c) = setup();
    let text = c.call_ok("complete_task", json!({ "id": d.report }));
    assert_saved(&text);
    assert_eq!(dirty(&s, d.report), "new");
    assert!(!titles(&c.call_json("list_tasks", json!({})), "tasks").contains(&"Write report".to_string()));
    let text = c.call_ok("complete_task", json!({ "id": d.report }));
    assert!(text.contains("already complete; nothing changed"), "{text}");
    c.call_ok("complete_task", json!({ "id": d.report, "completed": false }));
    assert!(titles(&c.call_json("list_tasks", json!({})), "tasks").contains(&"Write report".to_string()));

    let text = c.call_ok("update_task", json!({ "id": d.invoice_task, "title": "Pay Bob", "priority": "none", "due": "none" }));
    assert_saved(&text);
    let r = c.call_json("list_tasks", json!({}));
    let t = r["tasks"].as_array().unwrap().iter().find(|t| t["id"] == d.invoice_task).unwrap();
    assert_eq!((t["title"].as_str(), t["priority"].as_str(), t["due"].as_str()), (Some("Pay Bob"), None, None));
    // The link to the email survives the edit.
    assert_eq!(t["linked_email"]["id"], s.invoice);
    c.call_ok("update_task", json!({ "id": d.invoice_task, "due": "2026-11-12T09:00:00Z", "notes": "" }));
    let r = c.call_json("list_tasks", json!({}));
    let t = r["tasks"].as_array().unwrap().iter().find(|t| t["id"] == d.invoice_task).unwrap();
    assert_eq!(ts(&t["due"]), utc(2026, 11, 12, 9, 0));
    assert!(t.get("notes").is_none());

    assert!(c.call_err("update_task", json!({ "id": d.report })).contains("Nothing to change"));
    assert_eq!(c.call_err("complete_task", json!({ "id": 9999 })), "No task with id 9999");
    // An event id isn't a task.
    assert_eq!(c.call_err("complete_task", json!({ "id": d.lunch })), format!("No task with id {}", d.lunch));
}
