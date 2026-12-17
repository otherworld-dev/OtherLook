//! VTODO reading and lossless editing. Completing a recurring task moves it to its next
//! occurrence and leaves it open, as Nextcloud Tasks and Tasks.org do.

use chrono::{Datelike, NaiveDateTime, NaiveTime};

use super::common::*;
use super::event::{comp, comp_mut, find_components, replace_or_insert, system_kind, wall};
use super::lines::{self, escape, split_unescaped, unescape, Component, Node, Prop};
use super::tz::{self, dt_prop, naive_utc, read_dt, read_dt_list, Dt, Kind, Tzs, Zone};
use crate::dav::recur::{Rule, RuleIter};
use crate::dav_model::Task;
use crate::{Error, Result};

fn read_task(c: &Component, tzs: &Tzs) -> Task {
    let start_dt = c.prop("DTSTART").and_then(read_dt);
    let due_dt = c.prop("DUE").and_then(read_dt);
    let start = start_dt.as_ref().map(|d| tzs.to_utc(d));
    let due = match (&due_dt, start, c.value("DURATION").and_then(parse_duration)) {
        (Some(d), _, _) => Some(tzs.to_utc(d)),
        (None, Some(s), Some(len)) => Some(s + len),
        _ => None,
    };
    let status = c.value("STATUS").map(|s| s.trim().to_ascii_uppercase()).unwrap_or_default();
    let completed_at = c.prop("COMPLETED").and_then(read_dt).map(|d| tzs.to_utc(&d));
    let mut tags: Vec<String> = Vec::new();
    for p in c.all("CATEGORIES") {
        for part in split_unescaped(p.value(), ',') {
            let t = unescape(part).trim().to_string();
            if !t.is_empty() && !tags.contains(&t) {
                tags.push(t);
            }
        }
    }
    let parent_uid = c
        .all("RELATED-TO")
        .find(|p| p.param("RELTYPE").map(|r| r.eq_ignore_ascii_case("PARENT")).unwrap_or(true))
        .map(|p| unescape(p.value()).trim().to_string())
        .filter(|s| !s.is_empty());
    Task {
        id: None,
        collection_id: 0,
        uid: c.text("UID").unwrap_or_default().trim().to_string(),
        title: c.text("SUMMARY").unwrap_or_default(),
        description: c.text("DESCRIPTION").unwrap_or_default(),
        start,
        due,
        all_day: due_dt.as_ref().or(start_dt.as_ref()).map(|d| d.is_date()).unwrap_or(false),
        completed: status == "COMPLETED" || completed_at.is_some(),
        completed_at,
        priority: c.value("PRIORITY").and_then(|p| p.trim().parse::<u32>().ok()).map(|p| p.min(9) as u8).unwrap_or(0),
        percent: c.value("PERCENT-COMPLETE").and_then(|p| p.trim().parse::<u32>().ok()).map(|p| p.min(100) as u8).unwrap_or(0),
        parent_uid,
        tags,
        linked_message_id: c.text("X-OTHERLOOK-MESSAGE-ID").map(|s| s.trim().to_string()).filter(|s| !s.is_empty()),
        is_recurring: c.prop("RRULE").is_some(),
    }
}

pub fn parse_task(raw: &str) -> Result<Task> {
    let root = lines::parse(raw)?;
    let cal = calendar(&root);
    let (ti, _) = find_components(cal, "VTODO").ok_or_else(|| Error::Invalid("no task in the calendar data".into()))?;
    let tzcal = tz_only(cal);
    let tzs = Tzs::new(Some(&tzcal));
    Ok(read_task(comp(cal, ti), &tzs))
}

/// Write DTSTART or DUE: dates for all-day tasks, otherwise in the zone the value already
/// had (or the system zone for a new value).
fn write_time(c: &mut Component, name: &str, ts: Option<i64>, all_day: bool, tzs: &Tzs, zones: &mut Vec<(String, i32)>) {
    let Some(ts) = ts else {
        c.remove_all(name);
        if name == "DTSTART" {
            c.remove_all("DURATION");
        }
        return;
    };
    let old = c.prop(name).and_then(read_dt);
    let (kind, zone) = if all_day {
        (Kind::Date, Zone::Utc)
    } else {
        match old {
            Some(d) if !d.is_date() => {
                let z = tzs.zone_of(&d);
                (d.kind, z)
            }
            _ => system_kind(),
        }
    };
    if let Kind::Zoned(tzid) = &kind {
        zones.push((tzid.clone(), naive_utc(ts).year()));
    }
    let p = dt_prop(name, wall(ts, &kind, &zone), &kind, c.prop(name));
    replace_or_insert(c, name, p);
    if name == "DUE" {
        c.remove_all("DURATION");
    }
}

/// Move a recurring task to its next occurrence. Returns false when the rule has ended
/// (or can't be read), in which case the task is simply completed.
fn advance(c: &mut Component, tzs: &Tzs) -> bool {
    let Some(rule_text) = c.value("RRULE").map(str::to_string) else { return false };
    let Ok(mut rule) = Rule::parse(&rule_text) else { return false };
    let anchor_name = if c.prop("DTSTART").is_some() { "DTSTART" } else { "DUE" };
    let Some(anchor) = c.prop(anchor_name).and_then(read_dt) else { return false };
    let zone = tzs.zone_of(&anchor);
    let to_utc = |w: NaiveDateTime| zone.to_utc(w);
    let exdates: Vec<i64> = c.all("EXDATE").flat_map(read_dt_list).map(|d| if d.is_date() { Zone::Utc.to_utc(d.naive) } else { tzs.to_utc(&d) }).collect();
    let inst = |w: NaiveDateTime| if anchor.is_date() { Zone::Utc.to_utc(w) } else { zone.to_utc(w) };
    // Occurrences counted from the current anchor: the first is the anchor itself.
    let mut skipped = 0u32;
    let mut next = None;
    for w in RuleIter::new(&rule, anchor.naive, &to_utc).skip(1).take(10_000) {
        skipped += 1;
        if !exdates.contains(&inst(w)) {
            next = Some(w);
            break;
        }
    }
    let Some(next) = next else { return false };
    let delta = next - anchor.naive;
    for name in ["DTSTART", "DUE"] {
        let Some(old) = c.prop(name).cloned() else { continue };
        let Some(d) = read_dt(&old) else { continue };
        let moved = Dt { naive: d.naive + delta, kind: d.kind.clone() };
        let moved = if moved.is_date() { Dt { naive: moved.naive.date().and_time(NaiveTime::MIN), ..moved } } else { moved };
        replace_or_insert(c, name, dt_prop(name, moved.naive, &moved.kind, Some(&old)));
    }
    // COUNT counts from the anchor, which has moved on.
    if let Some(n) = rule.count {
        rule.count = Some(n.saturating_sub(skipped).max(1));
        if let Some(p) = c.prop_mut("RRULE") {
            p.set_value(&rule.to_ical());
        }
    }
    true
}

fn edit_task(c: &mut Component, old: &Task, t: &Task, tzs: &Tzs, zones: &mut Vec<(String, i32)>) -> bool {
    let before = c.serialize();
    set_text(c, "SUMMARY", &old.title, &t.title);
    set_text(c, "DESCRIPTION", &old.description, &t.description);
    if old.start != t.start || (old.all_day != t.all_day && t.start.is_some()) {
        write_time(c, "DTSTART", t.start, t.all_day, tzs, zones);
    }
    if old.due != t.due || (old.all_day != t.all_day && t.due.is_some()) {
        write_time(c, "DUE", t.due, t.all_day, tzs, zones);
    }
    if old.priority != t.priority {
        if t.priority == 0 {
            c.remove_all("PRIORITY");
        } else {
            c.set("PRIORITY", &t.priority.min(9).to_string());
        }
    }
    if old.parent_uid != t.parent_uid {
        c.nodes.retain(|n| !matches!(n, Node::Prop(p) if p.is("RELATED-TO") && p.param("RELTYPE").map(|r| r.eq_ignore_ascii_case("PARENT")).unwrap_or(true)));
        if let Some(uid) = t.parent_uid.as_deref().map(str::trim).filter(|u| !u.is_empty()) {
            c.insert_prop(Prop::new("RELATED-TO", &escape(uid)));
        }
    }
    let tags: Vec<String> = t.tags.iter().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
    if old.tags != tags {
        c.remove_all("CATEGORIES");
        if !tags.is_empty() {
            c.insert_prop(Prop::new("CATEGORIES", &tags.iter().map(|s| escape(s)).collect::<Vec<_>>().join(",")));
        }
    }
    if old.linked_message_id != t.linked_message_id {
        match t.linked_message_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(id) => c.set("X-OTHERLOOK-MESSAGE-ID", &escape(id)),
            None => {
                c.remove_all("X-OTHERLOOK-MESSAGE-ID");
            }
        }
    }
    if t.completed && !old.completed {
        if c.prop("RRULE").is_some() && advance(c, tzs) {
            c.set("STATUS", "NEEDS-ACTION");
            c.remove_all("COMPLETED");
            c.remove_all("PERCENT-COMPLETE");
        } else {
            c.set("STATUS", "COMPLETED");
            c.set("COMPLETED", &tz::utc_stamp(t.completed_at.unwrap_or_else(|| chrono::Utc::now().timestamp())));
            c.set("PERCENT-COMPLETE", "100");
        }
    } else if !t.completed && old.completed {
        c.set("STATUS", "NEEDS-ACTION");
        c.remove_all("COMPLETED");
        if t.percent > 0 && t.percent < 100 {
            c.set("PERCENT-COMPLETE", &t.percent.to_string());
        } else {
            c.remove_all("PERCENT-COMPLETE");
        }
    } else {
        if t.completed && old.completed_at != t.completed_at {
            if let Some(at) = t.completed_at {
                c.set("COMPLETED", &tz::utc_stamp(at));
            }
        }
        if old.percent != t.percent {
            if t.percent == 0 {
                c.remove_all("PERCENT-COMPLETE");
            } else {
                c.set("PERCENT-COMPLETE", &t.percent.min(100).to_string());
            }
        }
    }
    c.serialize() != before
}

pub fn apply_task(raw: Option<&str>, t: &Task) -> Result<String> {
    let mut root = match raw {
        Some(r) => lines::parse(r)?,
        None => {
            let mut root = Component::new("");
            let mut cal = new_calendar();
            let mut todo = Component::new("VTODO");
            let uid = if t.uid.trim().is_empty() { uuid::Uuid::new_v4().to_string() } else { t.uid.trim().to_string() };
            let now = tz::now_stamp();
            todo.insert_prop(Prop::new("UID", &escape(&uid)));
            todo.insert_prop(Prop::new("DTSTAMP", &now));
            todo.insert_prop(Prop::new("CREATED", &now));
            todo.insert_prop(Prop::new("LAST-MODIFIED", &now));
            todo.insert_prop(Prop::new("STATUS", "NEEDS-ACTION"));
            cal.push_comp(todo);
            root.push_comp(cal);
            root
        }
    };
    let is_new = raw.is_none();
    let cal = calendar_mut(&mut root);
    let (ti, _) = find_components(cal, "VTODO").ok_or_else(|| Error::Invalid("no task in the calendar data".into()))?;
    let tzcal = tz_only(cal);
    let tzs = Tzs::new(Some(&tzcal));
    let mut old = read_task(comp(cal, ti), &tzs);
    if is_new {
        // Nothing to compare against: every field counts as changed.
        old.title = String::new();
        old.description = String::new();
    }
    let mut zones = Vec::new();
    let c = comp_mut(cal, ti);
    let changed = edit_task(c, &old, t, &tzs, &mut zones);
    if changed && !is_new {
        let owner = owns_sequence(c, None, &[]);
        bump(c, owner);
    }
    for (tzid, year) in zones {
        tz::ensure_vtimezone(cal, &tzid, year);
    }
    Ok(root.serialize())
}
