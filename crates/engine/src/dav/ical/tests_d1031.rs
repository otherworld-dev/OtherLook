//! Tests for d1031: "this and following" splits, RANGE=THISANDFUTURE overrides, RDATE-only
//! series ("Custom dates") and reminders at a set time / by e-mail.

use super::lines::tests::logical_lines;
use super::tz::set_test_local_zone;
use super::*;
use crate::dav_model::{EditScope, Reminder, Repeat, RepeatFreq};

const NC: &str = include_str!("../../../tests/fixtures/dav/nextcloud-weekly.ics");
const TB: &str = include_str!("../../../tests/fixtures/dav/thunderbird-event.ics");
const OUTLOOK: &str = include_str!("../../../tests/fixtures/dav/outlook-invite.ics");

fn ts(s: &str) -> i64 {
    chrono::DateTime::parse_from_rfc3339(s).unwrap().timestamp()
}

fn london() {
    set_test_local_zone(Some(chrono_tz::Europe::London));
}

fn starts(occ: &[Occurrence]) -> Vec<i64> {
    occ.iter().map(|o| o.start).collect()
}

/// The event lines starting with `prefix` (VTIMEZONEs left out).
fn lines_of(text: &str, prefix: &str) -> Vec<String> {
    let mut in_tz = false;
    let mut out = Vec::new();
    for l in logical_lines(text, &[]) {
        if l == "BEGIN:VTIMEZONE" {
            in_tz = true;
        } else if l == "END:VTIMEZONE" {
            in_tz = false;
        } else if !in_tz && l.starts_with(prefix) {
            out.push(l);
        }
    }
    out
}

fn parts(s: Split) -> (String, String, String) {
    match s {
        Split::Parts { old, new, new_uid } => (old, new, new_uid),
        Split::Whole(_) => panic!("expected two series"),
    }
}

#[test]
fn dav_ical_split_this_and_following() {
    london();
    // 8 October, 09:00 BST: the second occurrence. Later ones: 15th deleted, 22nd moved.
    let rid = ts("2026-10-08T08:00:00Z");
    let mut e = parse_event(NC, Some(rid)).unwrap();
    e.title = "Stand-up v2".into();
    e.start += 3600;
    e.end += 3600;
    let (old, new, uid) = parts(split_series(NC, &e, &[]).unwrap());

    // The original ends before the occurrence and keeps nothing after it.
    assert_eq!(lines_of(&old, "RRULE"), vec!["RRULE:FREQ=WEEKLY;UNTIL=20261008T075959Z;BYDAY=TH"]);
    assert!(lines_of(&old, "EXDATE").is_empty() && lines_of(&old, "RECURRENCE-ID").is_empty(), "{old}");
    assert_eq!(lines_of(&old, "SUMMARY"), vec!["SUMMARY:Weekly stand-up", "SUMMARY:Stand-up tomorrow"]);
    assert_eq!(lines_of(&old, "SEQUENCE"), vec!["SEQUENCE:3"]);
    let o = expand(&old, ts("2026-09-01T00:00:00Z"), ts("2027-01-01T00:00:00Z")).unwrap();
    assert_eq!(starts(&o), vec![ts("2026-10-01T08:00:00Z")]);

    // The new series: a new UID on the master and the moved override, the change applied.
    assert_ne!(uid, "3f0a1b2c-weekly-standup");
    assert_eq!(lines_of(&new, "UID"), vec![format!("UID:{uid}"), format!("UID:{uid}")]);
    assert_eq!(lines_of(&new, "DTSTART;TZID=Europe/London:2026")[0], "DTSTART;TZID=Europe/London:20261008T100000");
    assert_eq!(lines_of(&new, "RRULE"), vec!["RRULE:FREQ=WEEKLY;BYDAY=TH"]);
    assert_eq!(lines_of(&new, "EXDATE"), vec!["EXDATE;TZID=Europe/London:20261015T100000"]);
    assert_eq!(lines_of(&new, "RECURRENCE-ID"), vec!["RECURRENCE-ID;TZID=Europe/London:20261022T100000"]);
    assert_eq!(lines_of(&new, "SEQUENCE"), vec!["SEQUENCE:0", "SEQUENCE:3"]);
    assert_eq!(lines_of(&new, "BEGIN:VALARM").len(), 2, "alarms come along");
    assert_eq!(lines_of(&new, "X-NC-GROUP-ID"), vec!["X-NC-GROUP-ID:abc"]);
    assert_eq!(logical_lines(&new, &[]).iter().filter(|l| *l == "BEGIN:VTIMEZONE").count(), 1);
    let n = expand(&new, ts("2026-09-01T00:00:00Z"), ts("2026-11-06T00:00:00Z")).unwrap();
    assert_eq!(
        starts(&n),
        vec![ts("2026-10-08T09:00:00Z"), ts("2026-10-22T09:00:00Z"), ts("2026-10-29T10:00:00Z"), ts("2026-11-05T10:00:00Z")]
    );
    assert_eq!(n[0].title, "Stand-up v2");
    assert_eq!(n[1].title, "Weekly stand-up (moved)", "a changed occurrence keeps its change");
    assert_eq!(n[2].title, "Stand-up v2");
    let first = parse_event(&new, None).unwrap();
    assert_eq!(first.uid, uid);
    assert_eq!(first.reminders, vec![15]);
}

/// A new repeat that leaves out a changed occurrence (the 22nd, moved, is a Thursday) is
/// refused rather than dropping the change, unless the caller says to go on; a change
/// that keeps every changed occurrence needs no asking.
#[test]
fn dav_ical_split_refuses_to_drop_changed_occurrences() {
    london();
    let wednesdays = |e: &mut crate::dav_model::Event| {
        let mut r = parse_event(NC, None).unwrap().repeat.expect("weekly");
        r.by_day = vec!["WE".into()];
        e.repeat = Some(r);
    };
    // From the second occurrence on.
    let rid = ts("2026-10-08T08:00:00Z");
    let mut e = parse_event(NC, Some(rid)).unwrap();
    wednesdays(&mut e);
    match split_series(NC, &e, &[]) {
        Err(crate::Error::Invalid(m)) => assert_eq!(m, CHANGED_OCCURRENCES_LOST),
        other => panic!("expected a refusal, got {other:?}"),
    }
    let (_, new, _) = parts(split_series_dropping(NC, &e, &[], true).unwrap());
    assert!(lines_of(&new, "RECURRENCE-ID").is_empty(), "dropped when asked: {new}");
    assert_eq!(lines_of(&new, "RRULE"), vec!["RRULE:FREQ=WEEKLY;BYDAY=WE"]);

    // From the first occurrence it's the whole series: the same question.
    let first = parse_event(NC, None).unwrap().start;
    let mut e = parse_event(NC, Some(first)).unwrap();
    wednesdays(&mut e);
    assert!(matches!(split_series(NC, &e, &[]), Err(crate::Error::Invalid(m)) if m == CHANGED_OCCURRENCES_LOST));
    let Split::Whole(text) = split_series_dropping(NC, &e, &[], true).unwrap() else { panic!("whole") };
    assert!(lines_of(&text, "RECURRENCE-ID").is_empty(), "{text}");

    // A title change keeps the moved occurrence: no question.
    let mut e = parse_event(NC, Some(rid)).unwrap();
    e.title = "Stand-up v2".into();
    let (_, new, _) = parts(split_series(NC, &e, &[]).unwrap());
    assert_eq!(lines_of(&new, "RECURRENCE-ID"), vec!["RECURRENCE-ID;TZID=Europe/London:20261022T090000"]);
}

#[test]
fn dav_ical_split_counts_and_first_occurrence() {
    let ics = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:c\r\nDTSTAMP:20261101T000000Z\r\nDTSTART:20261102T100000Z\r\nDTEND:20261102T110000Z\r\nRRULE:FREQ=DAILY;COUNT=5\r\nSUMMARY:Daily\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
    let mut e = parse_event(ics, Some(ts("2026-11-04T10:00:00Z"))).unwrap();
    e.location = "Hall".into();
    let (old, new, _) = parts(split_series(ics, &e, &[]).unwrap());
    assert_eq!(lines_of(&old, "RRULE"), vec!["RRULE:FREQ=DAILY;COUNT=2"]);
    assert_eq!(lines_of(&new, "RRULE"), vec!["RRULE:FREQ=DAILY;COUNT=3"]);
    let all = |t: &str| starts(&expand(t, 0, ts("2030-01-01T00:00:00Z")).unwrap());
    assert_eq!(all(&old), vec![ts("2026-11-02T10:00:00Z"), ts("2026-11-03T10:00:00Z")]);
    assert_eq!(all(&new), vec![ts("2026-11-04T10:00:00Z"), ts("2026-11-05T10:00:00Z"), ts("2026-11-06T10:00:00Z")]);
    assert_eq!(lines_of(&new, "LOCATION"), vec!["LOCATION:Hall"]);
    // From the first occurrence it's the whole series, same UID.
    let mut e = parse_event(ics, Some(ts("2026-11-02T10:00:00Z"))).unwrap();
    e.title = "Renamed".into();
    let Split::Whole(text) = split_series(ics, &e, &[]).unwrap() else { panic!("whole") };
    assert_eq!(lines_of(&text, "UID"), vec!["UID:c"]);
    assert_eq!(lines_of(&text, "RRULE"), vec!["RRULE:FREQ=DAILY;COUNT=5"]);
    assert_eq!(lines_of(&text, "SUMMARY"), vec!["SUMMARY:Renamed"]);
    // Meetings with other people aren't split.
    let occ = expand(OUTLOOK, 0, i64::MAX / 4).unwrap();
    if let Some(o) = occ.iter().find(|o| o.recurrence_id.is_some()) {
        let e = parse_event(OUTLOOK, o.recurrence_id).unwrap();
        assert!(split_series(OUTLOOK, &e, &[]).is_err());
    }
    let e = parse_event(ics, None).unwrap();
    assert!(split_series(ics, &e, &[]).is_err(), "needs an occurrence");
}

const DATES: &str = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:r\r\nDTSTAMP:20261101T000000Z\r\nDTSTART:20261102T100000Z\r\nDTEND:20261102T104500Z\r\nRDATE:20261105T150000Z,20261110T100000Z\r\nRDATE:20261120T100000Z\r\nEXDATE:20261105T150000Z\r\nSUMMARY:Clinic\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";

#[test]
fn dav_ical_split_and_end_custom_dates() {
    let rid = ts("2026-11-10T10:00:00Z");
    let mut e = parse_event(DATES, Some(rid)).unwrap();
    e.title = "Clinic (new room)".into();
    let (old, new, _) = parts(split_series(DATES, &e, &[]).unwrap());
    assert_eq!(lines_of(&old, "RDATE"), vec!["RDATE:20261105T150000Z"]);
    assert_eq!(lines_of(&old, "EXDATE"), vec!["EXDATE:20261105T150000Z"]);
    assert_eq!(lines_of(&new, "RDATE"), vec!["RDATE:20261120T100000Z"]);
    assert!(lines_of(&new, "RRULE").is_empty() && lines_of(&new, "EXDATE").is_empty());
    let all = |t: &str| starts(&expand(t, 0, ts("2030-01-01T00:00:00Z")).unwrap());
    assert_eq!(all(&old), vec![ts("2026-11-02T10:00:00Z")]);
    assert_eq!(all(&new), vec![rid, ts("2026-11-20T10:00:00Z")]);

    // Deleting this and following: the series ends before it.
    let cut = end_series_before(NC, ts("2026-10-22T08:00:00Z"), &[]).unwrap().unwrap();
    assert_eq!(lines_of(&cut, "RRULE"), vec!["RRULE:FREQ=WEEKLY;UNTIL=20261022T075959Z;BYDAY=TH"]);
    assert!(lines_of(&cut, "RECURRENCE-ID").is_empty());
    assert_eq!(lines_of(&cut, "EXDATE").len(), 1);
    let o = expand(&cut, 0, ts("2030-01-01T00:00:00Z")).unwrap();
    assert_eq!(starts(&o), vec![ts("2026-10-01T08:00:00Z"), ts("2026-10-08T08:00:00Z")]);
    assert_eq!(end_series_before(NC, ts("2026-10-01T08:00:00Z"), &[]).unwrap(), None);
    // All-day series end the day before.
    let ad = "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:a\r\nDTSTART;VALUE=DATE:20261102\r\nRRULE:FREQ=DAILY\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
    let cut = end_series_before(ad, ts("2026-11-05T00:00:00Z"), &[]).unwrap().unwrap();
    assert_eq!(lines_of(&cut, "RRULE"), vec!["RRULE:FREQ=DAILY;UNTIL=20261104"]);
}

#[test]
fn dav_ical_custom_dates_are_read_only_and_kept() {
    let e = parse_event(DATES, None).unwrap();
    let rep = e.repeat.clone().expect("custom dates");
    assert_eq!(rep.custom_dates, vec![ts("2026-11-02T10:00:00Z"), ts("2026-11-10T10:00:00Z"), ts("2026-11-20T10:00:00Z")]);
    assert_eq!(rep.raw_rule, None);
    // Other fields change; the dates stay exactly as stored, even sent back changed.
    let mut e2 = e.clone();
    e2.title = "Clinic B".into();
    e2.repeat.as_mut().unwrap().custom_dates = vec![1];
    let out = apply_event(Some(DATES), &e2, EditScope::Series).unwrap();
    assert_eq!(lines_of(&out, "RDATE"), lines_of(DATES, "RDATE"));
    assert_eq!(lines_of(&out, "EXDATE"), lines_of(DATES, "EXDATE"));
    assert_eq!(lines_of(&out, "SUMMARY"), vec!["SUMMARY:Clinic B"]);
    // Moving the series moves its dates with it.
    let mut e3 = e.clone();
    e3.start += 3600;
    e3.end += 3600;
    let out = apply_event(Some(DATES), &e3, EditScope::Series).unwrap();
    assert_eq!(lines_of(&out, "RDATE"), vec!["RDATE:20261105T160000Z,20261110T110000Z", "RDATE:20261120T110000Z"]);
    // A rule replaces the dates; no repeat removes them.
    let mut e4 = e.clone();
    e4.repeat = Some(Repeat { freq: RepeatFreq::Weekly, interval: 1, by_day: vec!["MO".into()], until: None, count: Some(3), raw_rule: None, custom_dates: vec![] });
    let out = apply_event(Some(DATES), &e4, EditScope::Series).unwrap();
    assert!(lines_of(&out, "RDATE").is_empty());
    assert_eq!(lines_of(&out, "RRULE"), vec!["RRULE:FREQ=WEEKLY;COUNT=3;BYDAY=MO"]);
    let mut e5 = e.clone();
    e5.repeat = None;
    let out = apply_event(Some(DATES), &e5, EditScope::Series).unwrap();
    assert!(lines_of(&out, "RDATE").is_empty() && lines_of(&out, "EXDATE").is_empty());
    // An occurrence of it is edited as usual.
    let mut o = parse_event(DATES, Some(ts("2026-11-10T10:00:00Z"))).unwrap();
    assert!(o.repeat.is_none());
    o.location = "Annex".into();
    let out = apply_event(Some(DATES), &o, EditScope::ThisOccurrence).unwrap();
    assert_eq!(lines_of(&out, "RECURRENCE-ID"), vec!["RECURRENCE-ID:20261110T100000Z"]);
    assert_eq!(lines_of(&out, "RDATE"), lines_of(DATES, "RDATE"));
}

const RANGE: &str = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:d\r\nDTSTAMP:20261101T000000Z\r\nDTSTART:20261101T090000Z\r\nDTEND:20261101T100000Z\r\nRRULE:FREQ=DAILY;COUNT=10\r\nSUMMARY:Daily\r\nEND:VEVENT\r\nBEGIN:VEVENT\r\nUID:d\r\nDTSTAMP:20261101T000000Z\r\nRECURRENCE-ID;RANGE=THISANDFUTURE:20261104T090000Z\r\nDTSTART:20261104T110000Z\r\nDTEND:20261104T113000Z\r\nSUMMARY:Later\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";

#[test]
fn dav_ical_this_and_future_overrides_carry_on() {
    let occ = expand(RANGE, ts("2026-11-01T00:00:00Z"), ts("2026-11-08T00:00:00Z")).unwrap();
    let h = |d: u32, hh: u32| ts(&format!("2026-11-{d:02}T{hh:02}:00:00Z"));
    assert_eq!(starts(&occ), vec![h(1, 9), h(2, 9), h(3, 9), h(4, 11), h(5, 11), h(6, 11), h(7, 11)]);
    assert!(occ[..3].iter().all(|o| o.title == "Daily" && o.end - o.start == 3600));
    assert!(occ[3..].iter().all(|o| o.title == "Later" && o.end - o.start == 1800));
    assert_eq!(occ[5].recurrence_id, Some(h(6, 9)), "still known by its original start");
    // A window that only the moved times fall in.
    let late = expand(RANGE, h(10, 10), h(10, 12)).unwrap();
    assert_eq!(starts(&late), vec![h(10, 11)]);
    // Opening one of them shows the range's changes.
    let o = parse_event(RANGE, Some(h(6, 9))).unwrap();
    assert_eq!((o.title.as_str(), o.start, o.end), ("Later", h(6, 11), h(6, 11) + 1800));
    // Changing just that one starts from the range's copy.
    let mut o2 = o.clone();
    o2.location = "Hall".into();
    let out = apply_event(Some(RANGE), &o2, EditScope::ThisOccurrence).unwrap();
    let occ = expand(&out, h(6, 0), h(7, 0)).unwrap();
    assert_eq!(occ.len(), 1);
    assert_eq!((occ[0].title.as_str(), occ[0].location.as_str(), occ[0].start), ("Later", "Hall", h(6, 11)));
    assert_eq!(lines_of(&out, "RECURRENCE-ID"), vec!["RECURRENCE-ID;RANGE=THISANDFUTURE:20261104T090000Z", "RECURRENCE-ID:20261106T090000Z"]);
    // A cancelled range cancels everything after it.
    let cancelled = RANGE.replace("SUMMARY:Later\r\n", "SUMMARY:Later\r\nSTATUS:CANCELLED\r\n");
    let occ = expand(&cancelled, ts("2026-11-01T00:00:00Z"), ts("2026-12-01T00:00:00Z")).unwrap();
    assert_eq!(starts(&occ), vec![h(1, 9), h(2, 9), h(3, 9)]);
}

#[test]
fn dav_ical_email_and_set_time_reminders() {
    london();
    let e = parse_event(NC, None).unwrap();
    let email = Reminder { kind: "email".into(), minutes_before: Some(1440), at: None };
    assert_eq!(e.extra_reminders, Some(vec![email.clone()]));
    let t = parse_event(TB, None).unwrap();
    let at = Reminder { kind: "display".into(), minutes_before: None, at: Some(ts("2026-10-07T18:00:00Z")) };
    assert_eq!(t.extra_reminders, Some(vec![at.clone()]));
    // Unchanged (or not sent at all), nothing moves.
    assert_eq!(apply_event(Some(NC), &e, EditScope::Series).unwrap(), NC.replace('\n', "\r\n").replace("\r\r\n", "\r\n"));
    let mut none = e.clone();
    none.extra_reminders = None;
    none.reminders = vec![];
    let out = apply_event(Some(NC), &none, EditScope::Series).unwrap();
    assert!(out.contains("ACTION:EMAIL\r\n") && !out.contains("-PT15M"));
    // A reminder at a set time is added; the e-mail one kept.
    let mut add = e.clone();
    let when = Reminder { kind: "display".into(), minutes_before: None, at: Some(ts("2026-09-30T17:00:00Z")) };
    add.extra_reminders = Some(vec![email.clone(), when.clone()]);
    let out = apply_event(Some(NC), &add, EditScope::Series).unwrap();
    assert_eq!(lines_of(&out, "TRIGGER;VALUE=DATE-TIME"), vec!["TRIGGER;VALUE=DATE-TIME:20260930T170000Z"]);
    assert!(out.contains("ACTION:EMAIL\r\n"));
    assert_eq!(parse_event(&out, None).unwrap().extra_reminders, Some(vec![email.clone(), when.clone()]));
    // The e-mail one can be removed, never added.
    let mut drop = e.clone();
    drop.extra_reminders = Some(vec![]);
    let out = apply_event(Some(NC), &drop, EditScope::Series).unwrap();
    assert!(!out.contains("ACTION:EMAIL") && out.contains("-PT15M"));
    let mut bad = parse_event(&out, None).unwrap();
    bad.extra_reminders = Some(vec![email]);
    assert!(apply_event(Some(&out), &bad, EditScope::Series).is_err());
    // New events take set-time reminders too.
    let mut fresh = e.clone();
    fresh.id = None;
    fresh.uid = String::new();
    fresh.repeat = None;
    fresh.extra_reminders = Some(vec![when]);
    let out = apply_event(None, &fresh, EditScope::Series).unwrap();
    assert_eq!(lines_of(&out, "TRIGGER"), vec!["TRIGGER:-PT15M", "TRIGGER;VALUE=DATE-TIME:20260930T170000Z"]);
}
