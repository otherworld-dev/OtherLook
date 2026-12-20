use super::lines::tests::logical_lines;
use super::tz::set_test_local_zone;
use super::*;
use crate::dav_model::{Attendee, EditScope, Event, Repeat, RepeatFreq, Task};

const NC: &str = include_str!("../../../tests/fixtures/dav/nextcloud-weekly.ics");
const OUTLOOK: &str = include_str!("../../../tests/fixtures/dav/outlook-invite.ics");
const GOOGLE: &str = include_str!("../../../tests/fixtures/dav/google-allday.ics");
const TB: &str = include_str!("../../../tests/fixtures/dav/thunderbird-event.ics");
const NC_TASK: &str = include_str!("../../../tests/fixtures/dav/nextcloud-task.ics");
const TASKSORG: &str = include_str!("../../../tests/fixtures/dav/tasksorg-task.ics");

const BUMPED: &[&str] = &["DTSTAMP", "LAST-MODIFIED", "SEQUENCE"];

fn ts(s: &str) -> i64 {
    chrono::DateTime::parse_from_rfc3339(s).unwrap().timestamp()
}

fn crlf(s: &str) -> String {
    s.replace("\r\n", "\n").replace('\n', "\r\n")
}

fn london() {
    set_test_local_zone(Some(chrono_tz::Europe::London));
}

/// Logical lines added and removed between two texts (ignoring the stamps we bump).
fn diff(before: &str, after: &str) -> (Vec<String>, Vec<String>) {
    let mut a = logical_lines(before, BUMPED);
    let mut b = logical_lines(after, BUMPED);
    let mut added = Vec::new();
    for l in b.drain(..) {
        match a.iter().position(|x| *x == l) {
            Some(i) => {
                a.remove(i);
            }
            None => added.push(l),
        }
    }
    (added, a)
}

fn count(text: &str, needle: &str) -> usize {
    logical_lines(text, &[]).iter().filter(|l| l.starts_with(needle)).count()
}

fn starts(occ: &[Occurrence]) -> Vec<i64> {
    occ.iter().map(|o| o.start).collect()
}

// ---------------------------------------------------------------------------------------
// Reading

#[test]
fn dav_ical_parse_nextcloud_series() {
    let e = parse_event(NC, None).unwrap();
    assert_eq!(e.uid, "3f0a1b2c-weekly-standup");
    assert_eq!(e.title, "Weekly stand-up");
    assert_eq!(e.location, "Room 4");
    assert_eq!(e.description, "Bring blockers, not status.\nKeep it short.");
    assert_eq!(e.start, ts("2026-10-01T08:00:00Z"));
    assert_eq!(e.end, ts("2026-10-01T08:30:00Z"));
    assert!(!e.all_day);
    assert_eq!(e.timezone.as_deref(), Some("Europe/London"));
    assert_eq!(e.repeat, Some(Repeat { freq: RepeatFreq::Weekly, interval: 1, by_day: vec!["TH".into()], until: None, count: None, raw_rule: None, custom_dates: vec![] }));
    assert_eq!(e.reminders, vec![15]);
    assert_eq!(e.show_as, "busy");
    assert!(e.attendees.is_empty() && e.organizer.is_none());
    assert_eq!(e.recurrence_id, None);
}

#[test]
fn dav_ical_parse_occurrences() {
    // The override.
    let o = parse_event(NC, Some(ts("2026-10-22T08:00:00Z"))).unwrap();
    assert_eq!(o.title, "Weekly stand-up (moved)");
    assert_eq!(o.start, ts("2026-10-22T09:00:00Z"));
    assert_eq!(o.recurrence_id, Some(ts("2026-10-22T08:00:00Z")));
    assert_eq!(o.repeat, None);
    // A plain occurrence: the master with that occurrence's times.
    let p = parse_event(NC, Some(ts("2026-10-08T08:00:00Z"))).unwrap();
    assert_eq!(p.title, "Weekly stand-up");
    assert_eq!((p.start, p.end), (ts("2026-10-08T08:00:00Z"), ts("2026-10-08T08:30:00Z")));
    assert_eq!(p.recurrence_id, Some(ts("2026-10-08T08:00:00Z")));
}

#[test]
fn dav_ical_expand_override_and_exdate() {
    let occ = expand(NC, ts("2026-10-01T00:00:00Z"), ts("2026-11-06T00:00:00Z")).unwrap();
    assert_eq!(
        starts(&occ),
        vec![ts("2026-10-01T08:00:00Z"), ts("2026-10-08T08:00:00Z"), ts("2026-10-22T09:00:00Z"), ts("2026-10-29T09:00:00Z"), ts("2026-11-05T09:00:00Z")]
    );
    // 15 October is excluded; 22 October is the moved override.
    assert_eq!(occ[2].title, "Weekly stand-up (moved)");
    assert_eq!(occ[2].recurrence_id, Some(ts("2026-10-22T08:00:00Z")));
    assert_eq!(occ[0].recurrence_id, Some(ts("2026-10-01T08:00:00Z")));
    assert!(occ.iter().all(|o| !o.all_day && o.location == "Room 4"));
    // An override moved into the window from outside it still shows.
    let occ = expand(NC, ts("2026-10-22T08:30:00Z"), ts("2026-10-22T09:30:00Z")).unwrap();
    assert_eq!(occ.len(), 1);
    assert_eq!(occ[0].title, "Weekly stand-up (moved)");
}

#[test]
fn dav_ical_weekly_0900_london_across_dst() {
    let ics = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:dst\r\nDTSTART;TZID=Europe/London:20261015T090000\r\nDTEND;TZID=Europe/London:20261015T100000\r\nRRULE:FREQ=WEEKLY\r\nSUMMARY:Standup\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
    let occ = expand(ics, ts("2026-10-20T00:00:00Z"), ts("2026-11-01T00:00:00Z")).unwrap();
    // 22 October 09:00 BST is 08:00Z; 29 October 09:00 GMT is 09:00Z.
    assert_eq!(starts(&occ), vec![ts("2026-10-22T08:00:00Z"), ts("2026-10-29T09:00:00Z")]);
    assert_eq!(occ[1].end - occ[1].start, 3600);
    // And back in March.
    let occ = expand(ics, ts("2027-03-24T00:00:00Z"), ts("2027-04-02T00:00:00Z")).unwrap();
    assert_eq!(starts(&occ), vec![ts("2027-03-25T09:00:00Z"), ts("2027-04-01T08:00:00Z")]);
    // An all-day event across the change stays on its dates.
    let ics = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:ad\r\nDTSTART;VALUE=DATE:20261024\r\nDTEND;VALUE=DATE:20261027\r\nSUMMARY:Half term\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
    let occ = expand(ics, ts("2026-10-01T00:00:00Z"), ts("2026-11-01T00:00:00Z")).unwrap();
    assert_eq!((occ[0].start, occ[0].end, occ[0].all_day), (ts("2026-10-24T00:00:00Z"), ts("2026-10-27T00:00:00Z"), true));
}

#[test]
fn dav_ical_outlook_windows_zone_and_raw_rule() {
    let e = parse_event(OUTLOOK, None).unwrap();
    assert_eq!(e.timezone.as_deref(), Some("Europe/London"));
    assert_eq!(e.start, ts("2026-10-30T10:00:00Z"));
    let r = e.repeat.clone().unwrap();
    assert_eq!(r.raw_rule.as_deref(), Some("FREQ=MONTHLY;UNTIL=20270326T100000Z;INTERVAL=1;BYDAY=FR;BYSETPOS=-1"));
    assert_eq!(r.until, Some(ts("2027-03-26T10:00:00Z")));
    assert_eq!(e.show_as, "tentative");
    assert_eq!(e.title, "Finance review");
    assert_eq!(e.attendees.len(), 2);
    assert_eq!(e.attendees[0].status, AttendeeStatus::NeedsAction);
    assert_eq!(e.attendees[1].role, "OPT-PARTICIPANT");
    assert_eq!(e.organizer.as_ref().unwrap().email, "raj.patel@contoso.example");
    assert_eq!(e.organizer.as_ref().unwrap().name.as_deref(), Some("Raj Patel"));
    let occ = expand(OUTLOOK, ts("2026-10-01T00:00:00Z"), ts("2027-06-01T00:00:00Z")).unwrap();
    assert_eq!(
        starts(&occ),
        ["2026-10-30", "2026-11-27", "2026-12-25", "2027-01-29", "2027-02-26", "2027-03-26"].iter().map(|d| ts(&format!("{d}T10:00:00Z"))).collect::<Vec<_>>()
    );
    let o = &occ[0];
    assert!(o.has_attendees);
    assert_eq!(o.show_as, "tentative");
    assert_eq!(o.attendee_statuses[1], ("sam@example.org".to_string(), AttendeeStatus::Accepted));
    assert_eq!(o.my_status_for(&["QUINN@owner.example".into()]), Some(AttendeeStatus::NeedsAction));
    assert_eq!(o.my_status_for(&["nobody@example.com".into()]), None);
}

#[test]
fn dav_ical_outlook_display_name_zone_uses_its_vtimezone() {
    // Outlook quotes the TZID parameter, which holds a colon.
    let name = "(UTC+00:00) Dublin, Edinburgh, Lisbon, London";
    let ics = OUTLOOK.replace("TZID=GMT Standard Time", &format!("TZID=\"{name}\"")).replace("TZID:GMT Standard Time", &format!("TZID:{name}"));
    let occ = expand(&ics, ts("2027-03-01T00:00:00Z"), ts("2027-03-31T00:00:00Z")).unwrap();
    // 26 March 2027 is before the clocks change (28 March): 10:00 GMT.
    assert_eq!(starts(&occ), vec![ts("2027-03-26T10:00:00Z")]);
    let ics = ics.replace("20261030T", "20260731T").replace("UNTIL=20270326T100000Z", "COUNT=2");
    let occ = expand(&ics, ts("2026-07-01T00:00:00Z"), ts("2026-09-01T00:00:00Z")).unwrap();
    // Summer: 10:00 BST is 09:00Z.
    assert_eq!(starts(&occ), vec![ts("2026-07-31T09:00:00Z"), ts("2026-08-28T09:00:00Z")]);
}

#[test]
fn dav_ical_google_all_day_and_cancelled_override() {
    let e = parse_event(GOOGLE, None).unwrap();
    assert!(e.all_day);
    assert_eq!((e.start, e.end), (ts("2026-12-24T00:00:00Z"), ts("2026-12-27T00:00:00Z")));
    assert_eq!(e.show_as, "free");
    assert_eq!(e.timezone, None);
    assert_eq!(e.repeat.as_ref().map(|r| (r.freq, r.raw_rule.clone())), Some((RepeatFreq::Yearly, None)));
    let occ = expand(GOOGLE, ts("2026-01-01T00:00:00Z"), ts("2030-01-01T00:00:00Z")).unwrap();
    assert_eq!(starts(&occ), vec![ts("2026-12-24T00:00:00Z"), ts("2028-12-24T00:00:00Z"), ts("2029-12-24T00:00:00Z")]);
    assert!(occ.iter().all(|o| o.all_day && o.end - o.start == 3 * 86_400 && o.show_as == "free"));
}

#[test]
fn dav_ical_thunderbird_count_and_alarms() {
    let e = parse_event(TB, None).unwrap();
    assert_eq!(e.reminders, vec![60], "the absolute alarm isn't shown as a reminder");
    assert_eq!(e.repeat.as_ref().unwrap().count, Some(10));
    let occ = expand(TB, 0, ts("2030-01-01T00:00:00Z")).unwrap();
    assert_eq!(occ.len(), 10);
    assert_eq!(occ[0].start, ts("2026-10-08T08:00:00Z"));
    assert_eq!(occ[3].start, ts("2026-10-29T09:00:00Z"));
}

#[test]
fn dav_ical_floating_times_are_local() {
    let ics = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:f\r\nDTSTART:20261110T090000\r\nDURATION:PT1H30M\r\nSUMMARY:Floating\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
    set_test_local_zone(Some(chrono_tz::America::New_York));
    let occ = expand(ics, 0, i64::MAX / 2).unwrap();
    assert_eq!((occ[0].start, occ[0].end), (ts("2026-11-10T14:00:00Z"), ts("2026-11-10T15:30:00Z")));
    london();
    let occ = expand(ics, 0, i64::MAX / 2).unwrap();
    assert_eq!(occ[0].start, ts("2026-11-10T09:00:00Z"));
    assert_eq!(parse_event(ics, None).unwrap().timezone, None);
}

#[test]
fn dav_ical_rdate_and_duration() {
    let ics = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:r\r\nDTSTART:20261102T100000Z\r\nDURATION:PT45M\r\nRDATE:20261105T150000Z,20261110T100000Z\r\nRDATE;VALUE=PERIOD:20261120T100000Z/PT1H\r\nSUMMARY:Clinic\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
    let occ = expand(ics, ts("2026-11-01T00:00:00Z"), ts("2026-12-01T00:00:00Z")).unwrap();
    assert_eq!(starts(&occ), vec![ts("2026-11-02T10:00:00Z"), ts("2026-11-05T15:00:00Z"), ts("2026-11-10T10:00:00Z"), ts("2026-11-20T10:00:00Z")]);
    assert!(occ.iter().all(|o| o.end - o.start == 45 * 60 && o.recurrence_id == Some(o.start)));
    // A plain event has no recurrence id.
    let one = "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:o\r\nDTSTART:20261102T100000Z\r\nDTEND:20261102T110000Z\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
    assert_eq!(expand(one, 0, i64::MAX / 2).unwrap()[0].recurrence_id, None);
    assert!(expand(one, ts("2026-11-02T11:00:00Z"), ts("2026-11-03T00:00:00Z")).unwrap().is_empty());
}

#[test]
fn dav_ical_hostile_or_unsupported_rule_shows_first_occurrence() {
    let hours = (0..24).map(|h| h.to_string()).collect::<Vec<_>>().join(",");
    let minutes = (0..60).map(|h| h.to_string()).collect::<Vec<_>>().join(",");
    for rule in [format!("FREQ=YEARLY;BYHOUR={hours};BYMINUTE={minutes};BYSECOND={minutes}"), "FREQ=FORTNIGHTLY".to_string(), "FREQ=DAILY;RSCALE=HEBREW".to_string()] {
        let ics = format!("BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:h\r\nDTSTART:20261102T100000Z\r\nRRULE:{rule}\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n");
        let started = std::time::Instant::now();
        let occ = expand(&ics, 0, ts("2100-01-01T00:00:00Z")).unwrap();
        assert_eq!(starts(&occ), vec![ts("2026-11-02T10:00:00Z")], "{rule}");
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
        let e = parse_event(&ics, None).unwrap();
        assert_eq!(e.repeat.unwrap().raw_rule.as_deref(), Some(rule.as_str()));
    }
}

#[test]
fn dav_ical_expand_caps_and_scales() {
    let daily = "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:d\r\nDTSTART:19900101T090000Z\r\nDTEND:19900101T091500Z\r\nRRULE:FREQ=DAILY\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
    let occ = expand(daily, 0, ts("2100-01-01T00:00:00Z")).unwrap();
    assert_eq!(occ.len(), MAX_OCCURRENCES);
    assert!(occ.windows(2).all(|w| w[0].start < w[1].start));
    // A window far from DTSTART doesn't walk the whole series.
    let started = std::time::Instant::now();
    let occ = expand(daily, ts("2090-01-01T00:00:00Z"), ts("2090-01-08T00:00:00Z")).unwrap();
    assert_eq!(occ.len(), 7);
    let weekly = NC.replace("RRULE:FREQ=WEEKLY;BYDAY=TH", "RRULE:FREQ=WEEKLY;BYDAY=TH;UNTIL=20361231T000000Z");
    let occ = expand(&weekly, 0, ts("2040-01-01T00:00:00Z")).unwrap();
    assert_eq!(occ.len(), 534);
    assert!(started.elapsed() < std::time::Duration::from_secs(3), "{:?}", started.elapsed());
}

// ---------------------------------------------------------------------------------------
// Lossless editing

#[test]
fn dav_ical_round_trip_is_byte_exact() {
    london();
    for raw in [NC, OUTLOOK, GOOGLE, TB] {
        let e = parse_event(raw, None).unwrap();
        assert_eq!(apply_event(Some(raw), &e, EditScope::Series).unwrap(), crlf(raw));
        // An occurrence saved unchanged doesn't create an override.
        let occ = expand(raw, 0, ts("2030-01-01T00:00:00Z")).unwrap();
        for o in occ.iter().take(4) {
            let oe = parse_event(raw, o.recurrence_id).unwrap();
            assert_eq!(apply_event(Some(raw), &oe, EditScope::ThisOccurrence).unwrap(), crlf(raw));
        }
    }
    for raw in [NC_TASK, TASKSORG] {
        let t = parse_task(raw).unwrap();
        assert_eq!(apply_task(Some(raw), &t).unwrap(), crlf(raw));
    }
}

#[test]
fn dav_ical_series_edit_shifts_overrides_and_exdates() {
    london();
    let mut e = parse_event(NC, None).unwrap();
    e.start += 1800;
    e.end += 1800;
    let out = apply_event(Some(NC), &e, EditScope::Series).unwrap();
    let (added, removed) = diff(NC, &out);
    let mut added_s = added.clone();
    added_s.sort();
    assert_eq!(
        added_s,
        vec![
            "DTEND;TZID=Europe/London:20261001T100000".to_string(),
            "DTSTART;TZID=Europe/London:20261001T093000".to_string(),
            "EXDATE;TZID=Europe/London:20261015T093000".to_string(),
            "RECURRENCE-ID;TZID=Europe/London:20261022T093000".to_string(),
        ],
        "removed {removed:?}"
    );
    assert_eq!(removed.len(), 4);
    // The moved override keeps its own time; stamps are bumped.
    assert!(out.contains("DTSTART;TZID=Europe/London:20261022T100000\r\n"));
    assert!(out.contains("SEQUENCE:3\r\n") && out.contains("SEQUENCE:4\r\n"));
    let occ = expand(&out, ts("2026-10-01T00:00:00Z"), ts("2026-11-01T00:00:00Z")).unwrap();
    assert_eq!(starts(&occ), vec![ts("2026-10-01T08:30:00Z"), ts("2026-10-08T08:30:00Z"), ts("2026-10-22T09:00:00Z"), ts("2026-10-29T09:30:00Z")]);
    assert_eq!(occ[2].recurrence_id, Some(ts("2026-10-22T08:30:00Z")));
    assert_eq!(occ[2].title, "Weekly stand-up (moved)");
}

#[test]
fn dav_ical_series_edit_to_another_day_keeps_overrides_valid() {
    london();
    let mut e = parse_event(NC, None).unwrap();
    e.start += 86_400;
    e.end += 86_400;
    e.repeat.as_mut().unwrap().by_day = vec!["FR".into()];
    let out = apply_event(Some(NC), &e, EditScope::Series).unwrap();
    assert!(out.contains("RRULE:FREQ=WEEKLY;BYDAY=FR\r\n"), "{out}");
    assert!(out.contains("EXDATE;TZID=Europe/London:20261016T090000\r\n"));
    assert!(out.contains("RECURRENCE-ID;TZID=Europe/London:20261023T090000\r\n"));
    let occ = expand(&out, ts("2026-10-01T00:00:00Z"), ts("2026-11-01T00:00:00Z")).unwrap();
    assert_eq!(occ.len(), 4);
    assert_eq!(occ.iter().filter(|o| o.title.ends_with("(moved)")).count(), 1);
}

#[test]
fn dav_ical_series_edit_drops_overrides_that_no_longer_fit() {
    london();
    let mut e = parse_event(NC, None).unwrap();
    e.repeat.as_mut().unwrap().interval = 2;
    let out = apply_event(Some(NC), &e, EditScope::Series).unwrap();
    assert_eq!(count(&out, "BEGIN:VEVENT"), 1, "{out}");
    assert!(out.contains("RRULE:FREQ=WEEKLY;INTERVAL=2;BYDAY=TH\r\n"));
    let occ = expand(&out, ts("2026-10-01T00:00:00Z"), ts("2026-11-01T00:00:00Z")).unwrap();
    assert_eq!(starts(&occ), vec![ts("2026-10-01T08:00:00Z"), ts("2026-10-29T09:00:00Z")]);
    // A title-only series edit keeps the override exactly.
    let mut e = parse_event(NC, None).unwrap();
    e.title = "Daily stand-up".into();
    let out = apply_event(Some(NC), &e, EditScope::Series).unwrap();
    let (added, removed) = diff(NC, &out);
    assert_eq!(added, vec!["SUMMARY:Daily stand-up".to_string()]);
    assert_eq!(removed, vec!["SUMMARY:Weekly stand-up".to_string()]);
}

#[test]
fn dav_ical_series_edit_moves_a_date_time_until() {
    london();
    let mut e = parse_event(OUTLOOK, None).unwrap();
    e.start += 3600;
    e.end += 3600;
    let out = apply_event(Some(OUTLOOK), &e, EditScope::Series).unwrap();
    let occ = expand(&out, ts("2026-10-01T00:00:00Z"), ts("2027-06-01T00:00:00Z")).unwrap();
    assert_eq!(occ.len(), 6, "the last occurrence survives the move");
    assert_eq!(occ[5].start, ts("2027-03-26T11:00:00Z"));
}

#[test]
fn dav_ical_this_occurrence_creates_override() {
    london();
    let rid = ts("2026-10-08T08:00:00Z");
    let mut e = parse_event(NC, Some(rid)).unwrap();
    e.title = "Stand-up (demo day)".into();
    e.start += 3600;
    e.end += 3600;
    let out = apply_event(Some(NC), &e, EditScope::ThisOccurrence).unwrap();
    assert_eq!(count(&out, "BEGIN:VEVENT"), 3);
    let (added, removed) = diff(NC, &out);
    assert!(removed.is_empty(), "nothing in the series changes: {removed:?}");
    for want in [
        "RECURRENCE-ID;TZID=Europe/London:20261008T090000",
        "DTSTART;TZID=Europe/London:20261008T100000",
        "DTEND;TZID=Europe/London:20261008T103000",
        "SUMMARY:Stand-up (demo day)",
        "X-NC-GROUP-ID:abc",
        "TRIGGER;RELATED=START:-PT15M",
    ] {
        assert!(added.iter().any(|l| l == want), "{want} missing from {added:#?}");
    }
    assert!(!added.iter().any(|l| l.starts_with("RRULE") || l.starts_with("EXDATE")));
    let occ = expand(&out, ts("2026-10-08T00:00:00Z"), ts("2026-10-09T00:00:00Z")).unwrap();
    assert_eq!(occ.len(), 1);
    assert_eq!((occ[0].start, occ[0].recurrence_id, occ[0].title.as_str()), (ts("2026-10-08T09:00:00Z"), Some(rid), "Stand-up (demo day)"));
    // Editing it again updates the same override.
    let mut e2 = parse_event(&out, Some(rid)).unwrap();
    assert_eq!(e2.title, "Stand-up (demo day)");
    e2.location = "Hall".into();
    let out2 = apply_event(Some(&out), &e2, EditScope::ThisOccurrence).unwrap();
    assert_eq!(count(&out2, "BEGIN:VEVENT"), 3);
    let (added, removed) = diff(&out, &out2);
    assert_eq!((added, removed), (vec!["LOCATION:Hall".to_string()], vec!["LOCATION:Room 4".to_string()]));
}

#[test]
fn dav_ical_this_occurrence_of_all_day_series() {
    let rid = ts("2028-12-24T00:00:00Z");
    let mut e = parse_event(GOOGLE, Some(rid)).unwrap();
    e.title = "Christmas at ours".into();
    let out = apply_event(Some(GOOGLE), &e, EditScope::ThisOccurrence).unwrap();
    assert!(out.contains("RECURRENCE-ID;VALUE=DATE:20281224\r\n"), "{out}");
    let occ = expand(&out, ts("2028-01-01T00:00:00Z"), ts("2029-01-01T00:00:00Z")).unwrap();
    assert_eq!(occ[0].title, "Christmas at ours");
    assert!(occ[0].all_day);
}

#[test]
fn dav_ical_delete_occurrence() {
    london();
    let out = delete_occurrence(NC, ts("2026-10-22T08:00:00Z")).unwrap();
    assert_eq!(count(&out, "BEGIN:VEVENT"), 1, "the override goes too");
    assert!(out.contains("EXDATE;TZID=Europe/London:20261022T090000\r\n"));
    assert!(out.contains("SEQUENCE:3\r\n"));
    let occ = expand(&out, ts("2026-10-01T00:00:00Z"), ts("2026-11-01T00:00:00Z")).unwrap();
    assert_eq!(starts(&occ), vec![ts("2026-10-01T08:00:00Z"), ts("2026-10-08T08:00:00Z"), ts("2026-10-29T09:00:00Z")]);
    let out = delete_occurrence(GOOGLE, ts("2028-12-24T00:00:00Z")).unwrap();
    assert!(out.contains("EXDATE;VALUE=DATE:20281224\r\n"), "{out}");
    let utc = "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:u\r\nDTSTART:20261102T100000Z\r\nRRULE:FREQ=DAILY\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
    assert!(delete_occurrence(utc, ts("2026-11-03T10:00:00Z")).unwrap().contains("EXDATE:20261103T100000Z\r\n"));
    let single = "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:s\r\nDTSTART:20261102T100000Z\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
    assert!(delete_occurrence(single, ts("2026-11-02T10:00:00Z")).is_err());
}

#[test]
fn dav_ical_override_with_exdate_for_same_occurrence_is_hidden() {
    let ics = NC.replace("EXDATE;TZID=Europe/London:20261015T090000", "EXDATE;TZID=Europe/London:20261015T090000,20261022T090000");
    let occ = expand(&ics, ts("2026-10-01T00:00:00Z"), ts("2026-11-01T00:00:00Z")).unwrap();
    assert_eq!(starts(&occ), vec![ts("2026-10-01T08:00:00Z"), ts("2026-10-08T08:00:00Z"), ts("2026-10-29T09:00:00Z")]);
}

#[test]
fn dav_ical_new_events() {
    london();
    let base = Event {
        id: None,
        collection_id: 1,
        uid: String::new(),
        recurrence_id: None,
        title: "Dentist".into(),
        location: "High St".into(),
        description: "Bring card; arrive early".into(),
        start: ts("2026-11-10T10:00:00Z"),
        end: ts("2026-11-10T11:00:00Z"),
        all_day: false,
        timezone: None,
        repeat: Some(Repeat { freq: RepeatFreq::Weekly, interval: 1, by_day: vec!["TU".into()], until: Some(ts("2026-12-31T23:59:59Z")), count: None, raw_rule: None, custom_dates: vec![] }),
        reminders: vec![10],
        extra_reminders: None,
        show_as: "busy".into(),
        attendees: vec![Attendee { name: None, email: "x@example.com".into(), status: AttendeeStatus::Accepted, role: "REQ-PARTICIPANT".into() }],
        organizer: Some(Attendee { name: None, email: "me@example.com".into(), status: AttendeeStatus::Accepted, role: "CHAIR".into() }),
    };
    let out = apply_event(None, &base, EditScope::Series).unwrap();
    assert!(out.starts_with("BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Otherworld Dev//OtherLook//EN\r\n"), "{out}");
    for want in [
        "DTSTART;TZID=Europe/London:20261110T100000\r\n",
        "DTEND;TZID=Europe/London:20261110T110000\r\n",
        "RRULE:FREQ=WEEKLY;UNTIL=20261231T235959Z;BYDAY=TU\r\n",
        "TZID:Europe/London\r\n",
        "TRIGGER:-PT10M\r\n",
        "DESCRIPTION:Bring card\\; arrive early\r\n",
        "SEQUENCE:0\r\n",
    ] {
        assert!(out.contains(want), "{want} missing:\n{out}");
    }
    assert!(!out.contains("ATTENDEE") && !out.contains("ORGANIZER"));
    let back = parse_event(&out, None).unwrap();
    assert_eq!((back.start, back.end, back.timezone.as_deref()), (base.start, base.end, Some("Europe/London")));
    assert_eq!(back.repeat, base.repeat);
    assert_eq!(back.uid.len(), 36);
    assert_eq!(expand(&out, 0, ts("2027-01-01T00:00:00Z")).unwrap().len(), 8);

    let mut ny = base.clone();
    ny.timezone = Some("America/New_York".into());
    ny.repeat = None;
    let out = apply_event(None, &ny, EditScope::Series).unwrap();
    assert!(out.contains("DTSTART;TZID=America/New_York:20261110T050000\r\n"), "{out}");
    assert!(out.contains("TZID:America/New_York\r\n"));

    let mut utc = ny.clone();
    utc.timezone = Some("UTC".into());
    let out = apply_event(None, &utc, EditScope::Series).unwrap();
    assert!(out.contains("DTSTART:20261110T100000Z\r\n") && !out.contains("VTIMEZONE"));

    let mut allday = ny.clone();
    allday.all_day = true;
    allday.start = ts("2026-12-25T00:00:00Z");
    allday.end = ts("2026-12-25T00:00:00Z");
    allday.show_as = "free".into();
    let out = apply_event(None, &allday, EditScope::Series).unwrap();
    assert!(out.contains("DTSTART;VALUE=DATE:20261225\r\nDTEND;VALUE=DATE:20261226\r\n"), "{out}");
    assert!(out.contains("TRANSP:TRANSPARENT\r\n") && !out.contains("VTIMEZONE"));
    let back = parse_event(&out, None).unwrap();
    assert!(back.all_day && back.end - back.start == 86_400 && back.show_as == "free");
}

#[test]
fn dav_ical_apply_never_adds_or_changes_attendees() {
    london();
    let before: Vec<String> = logical_lines(OUTLOOK, &[]).into_iter().filter(|l| l.starts_with("ATTENDEE") || l.starts_with("ORGANIZER")).collect();
    let mut e = parse_event(OUTLOOK, None).unwrap();
    e.title = "Finance review (moved)".into();
    e.attendees.clear();
    e.organizer = None;
    e.start += 3600;
    e.end += 3600;
    let mut e2 = e.clone();
    e2.attendees.push(Attendee { name: Some("Eve".into()), email: "eve@example.com".into(), status: AttendeeStatus::Accepted, role: "CHAIR".into() });
    for ev in [e, e2] {
        let out = apply_event(Some(OUTLOOK), &ev, EditScope::Series).unwrap();
        let after: Vec<String> = logical_lines(&out, &[]).into_iter().filter(|l| l.starts_with("ATTENDEE") || l.starts_with("ORGANIZER")).collect();
        assert_eq!(after, before);
    }
    // An occurrence override carries the invitation's attendees unchanged.
    let rid = ts("2026-11-27T10:00:00Z");
    let mut o = parse_event(OUTLOOK, Some(rid)).unwrap();
    o.location = "Room 2".into();
    o.attendees.clear();
    let out = apply_event(Some(OUTLOOK), &o, EditScope::ThisOccurrence).unwrap();
    let after: Vec<String> = logical_lines(&out, &[]).into_iter().filter(|l| l.starts_with("ATTENDEE") || l.starts_with("ORGANIZER")).collect();
    assert_eq!(after, [before.clone(), before].concat());
    assert!(out.contains("RECURRENCE-ID;TZID=GMT Standard Time:20261127T100000\r\n"), "{out}");
}

#[test]
fn dav_ical_reminders_keep_unmapped_alarms() {
    london();
    let mut e = parse_event(NC, None).unwrap();
    e.reminders = vec![15, 60];
    let out = apply_event(Some(NC), &e, EditScope::Series).unwrap();
    let (added, removed) = diff(NC, &out);
    assert!(removed.is_empty(), "{removed:?}");
    assert_eq!(added, vec!["BEGIN:VALARM", "ACTION:DISPLAY", "DESCRIPTION:Reminder", "TRIGGER:-PT1H", "END:VALARM"]);
    e.reminders = vec![];
    let out = apply_event(Some(NC), &e, EditScope::Series).unwrap();
    assert!(!out.contains("-PT15M") && out.contains("ACTION:EMAIL\r\n"), "{out}");
    let mut t = parse_event(TB, None).unwrap();
    t.reminders = vec![];
    let out = apply_event(Some(TB), &t, EditScope::Series).unwrap();
    assert!(!out.contains("-PT1H") && out.contains("TRIGGER;VALUE=DATE-TIME:20261007T180000Z"));
}

#[test]
fn dav_ical_show_as_and_description() {
    london();
    let mut e = parse_event(NC, None).unwrap();
    e.show_as = "free".into();
    let out = apply_event(Some(NC), &e, EditScope::Series).unwrap();
    assert_eq!(diff(NC, &out).0, vec!["TRANSP:TRANSPARENT".to_string()]);
    let mut o = parse_event(OUTLOOK, None).unwrap();
    o.show_as = "busy".into();
    o.description = "New agenda".into();
    let out = apply_event(Some(OUTLOOK), &o, EditScope::Series).unwrap();
    assert!(out.contains("X-MICROSOFT-CDO-BUSYSTATUS:BUSY\r\n") && out.contains("TRANSP:OPAQUE\r\n"));
    assert!(out.contains("DESCRIPTION;LANGUAGE=en-GB:New agenda\r\n"), "{out}");
    assert!(!out.contains("X-ALT-DESC"), "the stale HTML description goes");
}

#[test]
fn dav_ical_time_zone_change_and_all_day_switch() {
    london();
    let mut e = parse_event(TB, None).unwrap();
    e.timezone = Some("Europe/Paris".into());
    let out = apply_event(Some(TB), &e, EditScope::Series).unwrap();
    assert!(out.contains("DTSTART;TZID=Europe/Paris:20261008T100000\r\n"), "{out}");
    assert!(out.contains("TZID:Europe/Paris\r\n"));
    assert_eq!(parse_event(&out, None).unwrap().start, e.start);
    let mut a = parse_event(TB, None).unwrap();
    a.all_day = true;
    a.start = ts("2026-10-08T00:00:00Z");
    a.end = ts("2026-10-09T00:00:00Z");
    let out = apply_event(Some(TB), &a, EditScope::Series).unwrap();
    assert!(out.contains("DTSTART;VALUE=DATE:20261008\r\nDTEND;VALUE=DATE:20261009\r\n"), "{out}");
    let occ = expand(&out, 0, ts("2030-01-01T00:00:00Z")).unwrap();
    assert_eq!(occ.len(), 10);
    assert!(occ.iter().all(|o| o.all_day));
}

// ---------------------------------------------------------------------------------------
// Tasks

#[test]
fn dav_ical_parse_tasks() {
    let t = parse_task(NC_TASK).unwrap();
    assert_eq!(t.title, "Send weekly report");
    assert_eq!(t.description, "Numbers from the dashboard; include churn.");
    assert_eq!((t.start, t.due), (Some(ts("2026-10-30T09:00:00Z")), Some(ts("2026-10-30T17:00:00Z"))));
    assert!(!t.all_day && !t.completed && t.is_recurring);
    assert_eq!((t.priority, t.percent), (1, 40));
    assert_eq!(t.tags, vec!["Work".to_string(), "Reports".to_string()]);
    assert_eq!(t.parent_uid.as_deref(), Some("2b7e0a9c-parent-project"));
    assert_eq!(t.linked_message_id.as_deref(), Some("<CAF0-1234@mail.example.com>"));
    let t = parse_task(TASKSORG).unwrap();
    assert!(t.all_day);
    assert_eq!(t.due, Some(ts("2026-11-02T00:00:00Z")));
    assert_eq!(t.priority, 9);
}

#[test]
fn dav_ical_completing_a_recurring_task_advances_it() {
    london();
    let mut t = parse_task(NC_TASK).unwrap();
    t.completed = true;
    t.percent = 100;
    let out = apply_task(Some(NC_TASK), &t).unwrap();
    let (mut added, mut removed) = diff(NC_TASK, &out);
    added.sort();
    removed.sort();
    assert_eq!(added, vec!["DTSTART;TZID=Europe/London:20261106T090000", "DUE;TZID=Europe/London:20261106T170000", "STATUS:NEEDS-ACTION"]);
    assert_eq!(removed, vec!["DTSTART;TZID=Europe/London:20261030T090000", "DUE;TZID=Europe/London:20261030T170000", "PERCENT-COMPLETE:40", "STATUS:IN-PROCESS"]);
    let back = parse_task(&out).unwrap();
    assert!(!back.completed && back.completed_at.is_none());
    assert_eq!(back.due, Some(ts("2026-11-06T17:00:00Z")));

    // Tasks.org: every third day, three times in all.
    let mut raw = TASKSORG.to_string();
    let mut dues = Vec::new();
    for _ in 0..3 {
        let mut t = parse_task(&raw).unwrap();
        t.completed = true;
        raw = apply_task(Some(&raw), &t).unwrap();
        let b = parse_task(&raw).unwrap();
        dues.push((b.due, b.completed));
    }
    assert_eq!(dues, vec![(Some(ts("2026-11-05T00:00:00Z")), false), (Some(ts("2026-11-08T00:00:00Z")), false), (Some(ts("2026-11-08T00:00:00Z")), true)]);
    assert!(raw.contains("STATUS:COMPLETED\r\n") && raw.contains("PERCENT-COMPLETE:100\r\n") && raw.contains("\r\nCOMPLETED:"));
}

#[test]
fn dav_ical_task_edits_and_new_tasks() {
    london();
    let t = Task {
        id: None,
        collection_id: 1,
        uid: String::new(),
        title: "Reply to Raj".into(),
        description: String::new(),
        start: None,
        due: Some(ts("2026-11-04T00:00:00Z")),
        all_day: true,
        completed: false,
        completed_at: None,
        priority: 5,
        percent: 0,
        parent_uid: Some("parent-1".into()),
        tags: vec!["Follow up".into()],
        linked_message_id: Some("<abc@contoso.example>".into()),
        is_recurring: false,
    };
    let out = apply_task(None, &t).unwrap();
    for want in ["BEGIN:VTODO\r\n", "SUMMARY:Reply to Raj\r\n", "DUE;VALUE=DATE:20261104\r\n", "PRIORITY:5\r\n", "RELATED-TO:parent-1\r\n", "CATEGORIES:Follow up\r\n", "X-OTHERLOOK-MESSAGE-ID:<abc@contoso.example>\r\n", "STATUS:NEEDS-ACTION\r\n"] {
        assert!(out.contains(want), "{want} missing:\n{out}");
    }
    let mut back = parse_task(&out).unwrap();
    assert_eq!((back.due, back.all_day, back.tags.clone(), back.priority), (t.due, true, t.tags.clone(), 5));
    // Complete, then reopen.
    back.completed = true;
    back.completed_at = Some(ts("2026-11-03T12:00:00Z"));
    let done = apply_task(Some(&out), &back).unwrap();
    assert!(done.contains("STATUS:COMPLETED\r\n") && done.contains("COMPLETED:20261103T120000Z\r\n"));
    let mut d = parse_task(&done).unwrap();
    assert!(d.completed && d.completed_at == back.completed_at);
    d.completed = false;
    d.percent = 0;
    let open = apply_task(Some(&done), &d).unwrap();
    assert!(!open.contains("\r\nCOMPLETED:") && open.contains("STATUS:NEEDS-ACTION\r\n"));
    // A timed due date goes in the system zone.
    let mut timed = parse_task(&open).unwrap();
    timed.all_day = false;
    timed.due = Some(ts("2026-11-04T15:00:00Z"));
    timed.tags.clear();
    timed.parent_uid = None;
    let out = apply_task(Some(&open), &timed).unwrap();
    assert!(out.contains("DUE;TZID=Europe/London:20261104T150000\r\n") && out.contains("TZID:Europe/London\r\n"), "{out}");
    assert!(!out.contains("CATEGORIES") && !out.contains("RELATED-TO"));
}

// ---------------------------------------------------------------------------------------
// Invitations

#[test]
fn dav_ical_invitation_and_reply() {
    let inv = parse_invitation(OUTLOOK, &["someone@else.example".into(), "Quinn@Owner.example".into()]).unwrap();
    assert_eq!(inv.method, "REQUEST");
    assert_eq!(inv.event.title, "Finance review");
    assert_eq!(inv.my_status, Some(AttendeeStatus::NeedsAction));
    assert_eq!(inv.existing_event_id, None);

    let r = reply(OUTLOOK, "quinn@owner.example", AttendeeStatus::Accepted).unwrap();
    let ls = logical_lines(&r, &["DTSTAMP"]);
    assert_eq!(
        ls,
        vec![
            "BEGIN:VCALENDAR",
            "VERSION:2.0",
            "PRODID:-//Otherworld Dev//OtherLook//EN",
            "METHOD:REPLY",
            "BEGIN:VEVENT",
            "UID:040000008200E00074C5B7101A82E00800000000A0B1C2D3E4F5A6B7C8D9E0F1A2B3C4D5",
            "SEQUENCE:0",
            "ORGANIZER;CN=Raj Patel:mailto:raj.patel@contoso.example",
            "ATTENDEE;ROLE=REQ-PARTICIPANT;CN=Quinn Sample;PARTSTAT=ACCEPTED:mailto:quinn@owner.example",
            "SUMMARY;LANGUAGE=en-GB:Finance review",
            "END:VEVENT",
            "END:VCALENDAR",
        ]
    );
    assert!(r.contains("\r\nDTSTAMP:"));
    // Someone not on the list (a forwarded invitation) still gets a valid reply.
    let r = reply(OUTLOOK, "guest@example.com", AttendeeStatus::Tentative).unwrap();
    assert!(r.contains("ATTENDEE;PARTSTAT=TENTATIVE:mailto:guest@example.com\r\n"));
    // An occurrence invitation keeps its RECURRENCE-ID and time zone.
    let one = OUTLOOK.replace("RRULE:FREQ=MONTHLY;UNTIL=20270326T100000Z;INTERVAL=1;BYDAY=FR;BYSETPOS=-1\n", "RECURRENCE-ID;TZID=GMT Standard Time:20261127T100000\n");
    let inv = parse_invitation(&one, &["quinn@owner.example".into()]).unwrap();
    assert_eq!(inv.event.recurrence_id, Some(ts("2026-11-27T10:00:00Z")));
    let r = reply(&one, "quinn@owner.example", AttendeeStatus::Declined).unwrap();
    assert!(r.contains("RECURRENCE-ID;TZID=GMT Standard Time:20261127T100000\r\n") && r.contains("TZID:GMT Standard Time\r\n"));
    let no_org = OUTLOOK.replace("ORGANIZER;CN=Raj Patel:mailto:raj.patel@contoso.example\n", "");
    assert!(reply(&no_org, "quinn@owner.example", AttendeeStatus::Accepted).is_err());
}

#[test]
fn dav_ical_set_my_status_changes_only_my_partstat() {
    let out = set_my_status(OUTLOOK, "Quinn@Owner.example", AttendeeStatus::Declined).unwrap();
    let (added, removed) = diff(OUTLOOK, &out);
    assert_eq!(added, vec!["ATTENDEE;ROLE=REQ-PARTICIPANT;PARTSTAT=DECLINED;RSVP=TRUE;CN=Quinn Sample:mailto:quinn@owner.example".to_string()]);
    assert_eq!(removed.len(), 1);
    assert!(out.contains("SEQUENCE:0\r\nLOCATION"), "SEQUENCE isn't bumped by an attendee");
    assert!(set_my_status(OUTLOOK, "nobody@example.com", AttendeeStatus::Accepted).is_err());
}

// ---------------------------------------------------------------------------------------
// Meetings: SEQUENCE, invitations to one occurrence

/// The value of the first `name` line of the component starting at `from` (a line in it).
fn prop_after(text: &str, from: &str, name: &str) -> Option<String> {
    let at = text.find(from)?;
    let rest = &text[at..];
    let end = rest.find("END:VEVENT").unwrap_or(rest.len());
    rest[..end].split("\r\n").find_map(|l| l.strip_prefix(&format!("{name}:")).map(str::to_string))
}

#[test]
fn dav_ical_sequence_only_moves_for_my_own_meetings() {
    london();
    // No organiser: a plain event of mine. SEQUENCE and DTSTAMP move on.
    let mut e = parse_event(NC, None).unwrap();
    e.title = "Renamed".into();
    let out = apply_event_for(Some(NC), &e, EditScope::Series, &[]).unwrap();
    assert_eq!(prop_after(&out, "SEQUENCE:", "SEQUENCE").as_deref(), Some("3"));
    assert_ne!(prop_after(&out, "BEGIN:VEVENT", "DTSTAMP").as_deref(), Some("20261001T100500Z"));

    // Someone else's meeting: only LAST-MODIFIED; their SEQUENCE and DTSTAMP stay.
    let mut e = parse_event(OUTLOOK, None).unwrap();
    e.reminders = vec![30];
    for out in [
        apply_event(Some(OUTLOOK), &e, EditScope::Series).unwrap(),
        apply_event_for(Some(OUTLOOK), &e, EditScope::Series, &["quinn@owner.example".into()]).unwrap(),
    ] {
        assert!(out.contains("SEQUENCE:0\r\n") && out.contains("DTSTAMP:20261020T081500Z\r\n"), "{out}");
        assert_ne!(out, crlf(OUTLOOK));
    }
    let rid = ts("2026-11-27T10:00:00Z");
    let mut o = parse_event(OUTLOOK, Some(rid)).unwrap();
    o.location = "Room 2".into();
    let out = apply_event_for(Some(OUTLOOK), &o, EditScope::ThisOccurrence, &["quinn@owner.example".into()]).unwrap();
    assert_eq!(out.matches("\r\nSEQUENCE:0\r\n").count(), 2, "{out}");
    assert_eq!(out.matches("\r\nDTSTAMP:20261020T081500Z\r\n").count(), 2, "the organiser's, on the new override too: {out}");
    let out = delete_occurrence_for(OUTLOOK, rid, &["quinn@owner.example".into()]).unwrap();
    assert!(out.contains("SEQUENCE:0\r\n") && out.contains("EXDATE"), "{out}");

    // My own meeting (I'm the organiser): it does.
    let me = vec!["raj.patel@contoso.example".to_string()];
    let out = apply_event_for(Some(OUTLOOK), &e, EditScope::Series, &me).unwrap();
    assert!(out.contains("SEQUENCE:1\r\n"), "{out}");
    assert!(delete_occurrence_for(OUTLOOK, rid, &me).unwrap().contains("SEQUENCE:1\r\n"));
}

#[test]
fn dav_ical_series_edit_keeps_overrides_it_cannot_check() {
    london();
    // A rule we evaluate: the override that no longer fits goes.
    let mut e = parse_event(NC, None).unwrap();
    e.repeat.as_mut().unwrap().raw_rule = Some("FREQ=WEEKLY;INTERVAL=2;BYDAY=TH".into());
    let out = apply_event(Some(NC), &e, EditScope::Series).unwrap();
    assert_eq!(count(&out, "BEGIN:VEVENT"), 1, "{out}");
    // RFC 7529 RSCALE (or SKIP): not something we can rule on, so the override stays.
    for rule in ["FREQ=WEEKLY;INTERVAL=2;BYDAY=TH;RSCALE=GREGORIAN", "RSCALE=GREGORIAN;FREQ=WEEKLY;INTERVAL=2;BYDAY=TH;SKIP=FORWARD"] {
        let mut e = parse_event(NC, None).unwrap();
        e.repeat.as_mut().unwrap().raw_rule = Some(rule.into());
        let out = apply_event(Some(NC), &e, EditScope::Series).unwrap();
        assert_eq!(count(&out, "BEGIN:VEVENT"), 2, "{rule}: {out}");
        assert!(out.contains("RECURRENCE-ID;TZID=Europe/London:20261022T090000\r\n"));
    }
    // An existing RSCALE series moved an hour: its override moves with it, and stays.
    let rscale = NC.replace("RRULE:FREQ=WEEKLY;BYDAY=TH", "RRULE:FREQ=WEEKLY;BYDAY=TH;RSCALE=GREGORIAN");
    let mut e = parse_event(&rscale, None).unwrap();
    e.start += 3600;
    e.end += 3600;
    let out = apply_event(Some(&rscale), &e, EditScope::Series).unwrap();
    assert_eq!(count(&out, "BEGIN:VEVENT"), 2, "{out}");
    // Unparseable: likewise.
    let bad = NC.replace("RRULE:FREQ=WEEKLY;BYDAY=TH", "RRULE:FREQ=WEEKLY;BYDAY=TH;RSCALE=HEBREW");
    let mut e = parse_event(&bad, None).unwrap();
    e.title = "x".into();
    e.start += 3600;
    e.end += 3600;
    let out = apply_event(Some(&bad), &e, EditScope::Series).unwrap();
    assert_eq!(count(&out, "BEGIN:VEVENT"), 2, "{out}");
}

const SERIES: &str = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Org//EN\r\nBEGIN:VEVENT\r\nUID:m1\r\n\
DTSTAMP:20261101T000000Z\r\nSEQUENCE:0\r\nDTSTART:20261102T090000Z\r\nDTEND:20261102T093000Z\r\nRRULE:FREQ=WEEKLY\r\n\
SUMMARY:Weekly\r\nORGANIZER;CN=Boss:mailto:boss@example.com\r\n\
ATTENDEE;PARTSTAT=ACCEPTED:mailto:me@example.com\r\nATTENDEE;PARTSTAT=ACCEPTED:mailto:other@example.com\r\n\
X-KEEP:series\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";

/// An iTIP message about the 9 November occurrence only, moved to `start` (hour).
fn one_occurrence(method: &str, seq: u32, stamp: &str, hour: &str) -> String {
    format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Org//EN\r\nMETHOD:{method}\r\nBEGIN:VEVENT\r\nUID:m1\r\n\
RECURRENCE-ID:20261109T090000Z\r\nDTSTAMP:{stamp}\r\nSEQUENCE:{seq}\r\nDTSTART:20261109T{hour}0000Z\r\n\
DTEND:20261109T{hour}3000Z\r\nSUMMARY:Weekly (moved)\r\nORGANIZER;CN=Boss:mailto:boss@example.com\r\n\
ATTENDEE;PARTSTAT=NEEDS-ACTION;RSVP=TRUE:mailto:me@example.com\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
    )
}

#[test]
fn dav_ical_invitation_to_one_occurrence_touches_only_it() {
    let req = without_method(&one_occurrence("REQUEST", 1, "20261103T000000Z", "10")).unwrap();
    assert!(is_single_occurrence(&req));
    assert!(!is_single_occurrence(SERIES));
    let inv = parse_invitation(&one_occurrence("REQUEST", 1, "20261103T000000Z", "10"), &["me@example.com".into()]).unwrap();
    assert_eq!(inv.event.recurrence_id, Some(ts("2026-11-09T09:00:00Z")));

    // Accepted: the override is added after the series, which stays byte for byte, and
    // only the override gets my answer.
    let out = merge_occurrences(SERIES, &req, "me@example.com", AttendeeStatus::Accepted).unwrap();
    let series_part = &SERIES[..SERIES.find("END:VEVENT\r\n").unwrap() + 12];
    assert!(out.starts_with(series_part), "{out}");
    assert_eq!(count(&out, "BEGIN:VEVENT"), 2);
    assert!(out.contains("RECURRENCE-ID:20261109T090000Z\r\n"));
    assert!(out.contains("ATTENDEE;PARTSTAT=ACCEPTED;RSVP=TRUE:mailto:me@example.com\r\n"), "{out}");
    let occ = expand(&out, ts("2026-11-01T00:00:00Z"), ts("2026-11-24T00:00:00Z")).unwrap();
    assert_eq!(starts(&occ), vec![ts("2026-11-02T09:00:00Z"), ts("2026-11-09T10:00:00Z"), ts("2026-11-16T09:00:00Z"), ts("2026-11-23T09:00:00Z")]);

    // A newer update to it replaces just that override; an older one doesn't, though my
    // answer still lands on it.
    let newer = without_method(&one_occurrence("REQUEST", 2, "20261104T000000Z", "11")).unwrap();
    let out2 = merge_occurrences(&out, &newer, "me@example.com", AttendeeStatus::Tentative).unwrap();
    assert!(out2.starts_with(series_part));
    assert_eq!(count(&out2, "BEGIN:VEVENT"), 2);
    assert!(out2.contains("DTSTART:20261109T110000Z\r\n") && out2.contains("PARTSTAT=TENTATIVE"), "{out2}");
    let out3 = merge_occurrences(&out2, &req, "me@example.com", AttendeeStatus::Accepted).unwrap();
    assert!(out3.contains("DTSTART:20261109T110000Z\r\n") && out3.contains("SEQUENCE:2\r\n"), "{out3}");
    assert!(out3.contains("PARTSTAT=ACCEPTED;RSVP=TRUE:mailto:me@example.com"));

    // Cancelled (or declined): that occurrence becomes an EXDATE and its override goes; the
    // organiser's SEQUENCE is left alone.
    let cancel = one_occurrence("CANCEL", 3, "20261105T000000Z", "11");
    let out4 = cancel_occurrences(&out3, &cancel, &["me@example.com".into()]).unwrap().unwrap();
    assert_eq!(count(&out4, "BEGIN:VEVENT"), 1, "{out4}");
    assert!(out4.contains("EXDATE:20261109T090000Z\r\n") && out4.contains("SEQUENCE:0\r\n") && out4.contains("X-KEEP:series"));
    let occ = expand(&out4, ts("2026-11-01T00:00:00Z"), ts("2026-11-17T00:00:00Z")).unwrap();
    assert_eq!(starts(&occ), vec![ts("2026-11-02T09:00:00Z"), ts("2026-11-16T09:00:00Z")]);
    // Without a series, cancelling the only occurrence leaves nothing.
    assert_eq!(cancel_occurrences(&req, &cancel, &[]).unwrap(), None);
}

#[test]
fn dav_ical_newer_invitation_by_sequence_then_dtstamp() {
    let at = |seq: u32, stamp: &str| SERIES.replace("SEQUENCE:0", &format!("SEQUENCE:{seq}")).replace("DTSTAMP:20261101T000000Z", &format!("DTSTAMP:{stamp}"));
    assert!(supersedes(&at(1, "20261101T000000Z"), SERIES));
    assert!(supersedes(&at(0, "20261102T000000Z"), SERIES), "same SEQUENCE, later DTSTAMP");
    assert!(supersedes(SERIES, SERIES), "the same one again");
    assert!(!supersedes(&at(0, "20261031T000000Z"), SERIES));
    assert!(!supersedes(SERIES, &at(1, "20261031T000000Z")), "an older SEQUENCE never wins");
}

#[test]
fn dav_ical_who_can_be_replied_to() {
    let me = ["me@example.com".to_string()];
    let req = SERIES.replace("VERSION:2.0\r\n", "VERSION:2.0\r\nMETHOD:REQUEST\r\n");
    assert!(parse_invitation(&req, &me).unwrap().can_reply);
    assert!(!parse_invitation(&req.replace("METHOD:REQUEST", "METHOD:PUBLISH"), &me).unwrap().can_reply);
    assert!(!parse_invitation(SERIES, &me).unwrap().can_reply, "no METHOD is a publish");
    assert!(!parse_invitation(&req.replace("METHOD:REQUEST", "METHOD:CANCEL"), &me).unwrap().can_reply);
    for org in ["noreply@example.com", "no-reply@example.com", "do_not_reply@example.com", "calendar-noreply@example.com", "boss"] {
        let r = req.replace("mailto:boss@example.com", &format!("mailto:{org}"));
        assert!(!parse_invitation(&r, &me).unwrap().can_reply, "{org}");
    }
    let r = req.replace("ORGANIZER;CN=Boss:mailto:boss@example.com\r\n", "");
    assert!(!parse_invitation(&r, &me).unwrap().can_reply, "no organiser");
}

// ---------------------------------------------------------------------------------------
// Robustness

#[test]
fn dav_ical_no_panics_on_random_input() {
    london();
    let mut rng = crate::dav::recur::tests_rng(0x1CA1_5EED);
    const SYNTAX: &[&str] = &[
        "BEGIN:VCALENDAR", "END:VCALENDAR", "BEGIN:VEVENT", "END:VEVENT", "BEGIN:VTODO", "END:VTODO", "BEGIN:VALARM", "END:VALARM", "BEGIN:VTIMEZONE",
        "END:VTIMEZONE", "BEGIN:STANDARD", "END:STANDARD", "\r\n", "\r\n ", "DTSTART", "DTEND", "DUE", "DURATION:", "RRULE:", "EXDATE", "RDATE",
        "RECURRENCE-ID", ";TZID=", "Europe/London", "GMT Standard Time", ";VALUE=DATE", ":20261022T090000", ":20261022", "Z", "FREQ=WEEKLY", "FREQ=SECONDLY",
        ";BYDAY=-1FR", ";BYSETPOS=-1", ";COUNT=3", ";UNTIL=20270101", "TZOFFSETFROM:+0100", "TZOFFSETTO:-0130", "TRIGGER:-PT15M", "ATTENDEE;PARTSTAT=ACCEPTED:mailto:a@b",
        "ORGANIZER:mailto:o@b", "STATUS:CANCELLED", "METHOD:REQUEST", "SUMMARY:", "UID:x", ":", ";", ",", "=", "\\", "P1D", "PT", "-P", "é", "日本",
    ];
    let fixtures = [NC, OUTLOOK, GOOGLE, TB, NC_TASK, TASKSORG];
    for i in 0..1500 {
        let text = if i % 2 == 0 {
            crate::dav::vcard::tests::random_text(&mut rng, SYNTAX)
        } else {
            // Corrupt a real file in a few places.
            let mut s = fixtures[i % fixtures.len()].to_string();
            for _ in 0..(1 + rng() % 4) {
                let mut at = (rng() as usize) % s.len().max(1);
                while !s.is_char_boundary(at) {
                    at -= 1;
                }
                let end = (at + (rng() as usize) % 12).min(s.len());
                let mut end = end;
                while !s.is_char_boundary(end) {
                    end -= 1;
                }
                s.replace_range(at..end, SYNTAX[(rng() as usize) % SYNTAX.len()]);
            }
            s
        };
        if let Ok(e) = parse_event(&text, None) {
            let mut e2 = e.clone();
            e2.title.push('x');
            e2.start += 3600;
            e2.end += 7200;
            e2.reminders.push(5);
            let _ = apply_event(Some(&text), &e2, EditScope::Series);
            e2.recurrence_id = Some(e.start);
            let _ = apply_event(Some(&text), &e2, EditScope::ThisOccurrence);
            let _ = delete_occurrence(&text, e.start);
        }
        let _ = expand(&text, 0, ts("2030-01-01T00:00:00Z"));
        if let Ok(t) = parse_task(&text) {
            let mut t2 = t.clone();
            t2.completed = !t.completed;
            let _ = apply_task(Some(&text), &t2);
        }
        let _ = parse_invitation(&text, &["a@b".into()]);
        let _ = reply(&text, "a@b", AttendeeStatus::Accepted);
        let _ = set_my_status(&text, "a@b", AttendeeStatus::Declined);
    }
}
