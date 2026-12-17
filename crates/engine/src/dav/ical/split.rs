//! "This and following": splitting a recurring event at an occurrence, as Outlook and
//! Google do. The original series ends just before the occurrence (UNTIL, or a smaller
//! COUNT); a new series with a new UID starts there with the changes, and takes the later
//! deleted occurrences (EXDATE), extra dates (RDATE) and changed occurrences (overrides)
//! with it. Meetings with other people aren't split: the new series would be a new meeting
//! the server sends invitations for.

use chrono::{Duration, NaiveDateTime};

use super::common::*;
use super::event::*;
use super::lines::{self, escape, Component, Node, Prop};
use super::tz::{self, dt_prop, naive_utc, read_dt, Dt, Kind, Tzs, Zone};
use crate::dav::recur::{Rule, RuleIter, Until};
use crate::dav_model::{EditScope, Event};
use crate::{Error, Result};

/// What saving "this and following" comes to.
#[derive(Debug, Clone, PartialEq)]
pub enum Split {
    /// The occurrence is the series' first: the whole series changes (the stored text).
    Whole(String),
    /// The original, ended before the occurrence, and the new series from it on.
    Parts { old: String, new: String, new_uid: String },
}

pub const MEETING_NOT_SPLIT: &str =
    "This is a meeting with other people, so it can't be split into two series here; change this occurrence or the whole series instead";

/// Why "this and following" was refused: with its new times or repeat, some changed
/// occurrences (overrides) after the split would no longer be occurrences, so they'd be
/// dropped. The caller asks Outlook's question and, if the user goes on, splits again with
/// `drop_changed_occurrences`.
pub const CHANGED_OCCURRENCES_LOST: &str = "Changes to some occurrences will be lost.";

fn changes_lost() -> Error {
    Error::Invalid(CHANGED_OCCURRENCES_LOST.into())
}

fn cant_split() -> Error {
    Error::Invalid("This series repeats in a way OtherLook can't split; change this occurrence or the whole series instead".into())
}

fn is_meeting(cal: &Component) -> bool {
    cal.comps().filter(|c| c.is("VEVENT")).any(|c| c.prop("ATTENDEE").is_some() || c.prop("ORGANIZER").is_some())
}

/// The rule's occurrences before `rid`, DTSTART counted (it always is, RFC 5545 3.8.5.3).
fn instances_before(rule: &Rule, mt: &Times, rid: i64) -> u32 {
    let zone = mt.zone.clone();
    let conv = |w: NaiveDateTime| zone.to_utc(w);
    let it = RuleIter::new(rule, mt.start.naive, &conv);
    let mut n = 0u32;
    let mut start_seen = false;
    for w in it.take(4 * MAX_OCCURRENCES) {
        let ts = if mt.start.is_date() { Zone::Utc.to_utc(w) } else { mt.zone.to_utc(w) };
        if ts >= rid {
            break;
        }
        start_seen |= ts == mt.start_ts;
        n += 1;
    }
    if !start_seen && mt.start_ts < rid {
        n += 1;
    }
    n
}

/// The last moment before `rid` as an UNTIL in the form the master's DTSTART needs.
fn until_before(rid: i64, mt: &Times) -> Until {
    match mt.start.kind {
        Kind::Date => Until::Date(naive_utc(rid).date() - Duration::days(1)),
        Kind::Floating => Until::Floating(mt.zone.wall_at(rid - 1)),
        _ => Until::Utc(naive_utc(rid - 1)),
    }
}

/// Ends the master's RRULE before `rid`. Returns the rule the rest of the series follows
/// (a COUNT reduced by the occurrences left behind), or None when there's no RRULE.
fn truncate_rule(m: &mut Component, rid: i64, mt: &Times) -> Result<Option<Rule>> {
    let Some(text) = m.value("RRULE").map(str::to_string) else { return Ok(None) };
    let upper = text.to_ascii_uppercase();
    if upper.contains("RSCALE") || upper.contains("SKIP") || m.all("RRULE").count() > 1 || m.prop("EXRULE").is_some() {
        return Err(cant_split());
    }
    let rule = Rule::parse(&text).map_err(|_| cant_split())?;
    let mut old = rule.clone();
    let mut rest = rule.clone();
    match rule.count {
        Some(count) => {
            let before = instances_before(&rule, mt, rid);
            old.count = Some(before.max(1));
            rest.count = Some(count.saturating_sub(before).max(1));
        }
        None => old.until = Some(until_before(rid, mt)),
    }
    if let Some(p) = m.prop_mut("RRULE") {
        p.set_value(&old.to_ical());
    }
    Ok(Some(rest))
}

/// A date list (EXDATE / RDATE) split at `rid`: (before, after), None when empty. A value
/// at `rid` itself goes in neither: it is the new series' start.
fn split_list(p: &Prop, rid: i64, mt: &Times, tzs: &Tzs) -> (Option<Prop>, Option<Prop>) {
    let mut before: Vec<&str> = Vec::new();
    let mut after: Vec<&str> = Vec::new();
    for v in p.value().split(',').map(str::trim).filter(|v| !v.is_empty()) {
        let mut q = p.clone();
        q.set_value(v);
        match read_dt(&q).map(|d| instant(&d, mt, tzs)) {
            Some(ts) if ts > rid => after.push(v),
            Some(ts) if ts == rid => {}
            _ => before.push(v),
        }
    }
    let make = |vals: Vec<&str>| {
        (!vals.is_empty()).then(|| {
            let mut q = p.clone();
            q.set_value(&vals.join(","));
            q
        })
    };
    (make(before), make(after))
}

/// Keeps the master's EXDATE / RDATE values before `rid`; returns the later ones.
fn keep_lists_before(m: &mut Component, rid: i64, mt: &Times, tzs: &Tzs) -> Vec<Prop> {
    let mut after = Vec::new();
    let mut i = 0;
    while i < m.nodes.len() {
        let split = match &m.nodes[i] {
            Node::Prop(p) if p.is("EXDATE") || p.is("RDATE") => Some(split_list(p, rid, mt, tzs)),
            _ => None,
        };
        match split {
            Some((b, a)) => {
                after.extend(a);
                match b {
                    Some(b) => {
                        m.nodes[i] = Node::Prop(b);
                        i += 1;
                    }
                    None => {
                        m.nodes.remove(i);
                    }
                }
            }
            None => i += 1,
        }
    }
    after
}

fn insert_after(c: &mut Component, names: &[&str], p: Prop) {
    match c.nodes.iter().rposition(|n| matches!(n, Node::Prop(q) if names.iter().any(|x| q.is(x)))) {
        Some(i) => c.nodes.insert(i + 1, Node::Prop(p)),
        None => c.insert_prop(p),
    }
}

/// Saves `e`, one occurrence of a recurring event (`recurrence_id` set), as a change to it
/// and every later occurrence. `e.repeat` None keeps the series rule; a different repeat
/// becomes the new series rule.
///
/// Refused with [`CHANGED_OCCURRENCES_LOST`] when that would drop changed occurrences
/// (ones the new times or repeat no longer include); see [`split_series_dropping`].
pub fn split_series(raw: &str, e: &Event, my_emails: &[String]) -> Result<Split> {
    split_series_dropping(raw, e, my_emails, false)
}

/// [`split_series`], dropping the changed occurrences the change leaves out when
/// `drop_changed_occurrences` (the user said to go on), else refusing.
pub fn split_series_dropping(raw: &str, e: &Event, my_emails: &[String], drop_changed_occurrences: bool) -> Result<Split> {
    let rid = e.recurrence_id.ok_or_else(|| Error::Invalid("Choose the occurrence the change starts from".into()))?;
    let mut root = lines::parse(raw)?;
    let cal = calendar_mut(&mut root);
    let (mi, overrides) = find_components(cal, "VEVENT").ok_or_else(|| Error::Invalid("no event in the calendar data".into()))?;
    let tzcal = tz_only(cal);
    let tzs = Tzs::new(Some(&tzcal));
    let master = comp(cal, mi).clone();
    if master.prop("RRULE").is_none() && master.prop("RDATE").is_none() {
        return Err(Error::Invalid("not a recurring event".into()));
    }
    if is_meeting(cal) {
        return Err(Error::Invalid(MEETING_NOT_SPLIT.into()));
    }
    let mt = read_times(&master, &tzs).ok_or_else(|| Error::Invalid("event has no start time".into()))?;
    let series = read_event(&master, None, &tzs)?;

    if rid <= mt.start_ts {
        // From the first occurrence on is the whole series; the change that occurrence had
        // of its own, if any, is folded in.
        let mut whole = e.clone();
        whole.recurrence_id = None;
        if whole.repeat.is_none() {
            whole.repeat = series.repeat.clone();
        }
        let doomed: Vec<usize> = overrides.iter().copied().filter(|&oi| rid_of(comp(cal, oi), &mt, &tzs) == Some(rid)).collect();
        for oi in doomed.into_iter().rev() {
            cal.nodes.remove(oi);
        }
        let text = root.serialize();
        let whole = apply_event_for(Some(&text), &whole, EditScope::Series, my_emails)?;
        // The whole series changing can leave changed occurrences out too.
        if !drop_changed_occurrences && override_count(&whole)? < override_count(&text)? {
            return Err(changes_lost());
        }
        return Ok(Split::Whole(whole));
    }

    // The new series master: the series as it is at the occurrence, then the changes.
    let new_uid = uuid::Uuid::new_v4().to_string();
    let len = mt.end_ts - mt.start_ts;
    let rid_value = as_master_value(rid, &mt);
    let mut n = master.clone();
    for name in ["RRULE", "RDATE", "EXDATE", "EXRULE", "RECURRENCE-ID", "DTSTART", "DTEND", "DURATION", "CREATED", "LAST-MODIFIED", "DTSTAMP", "SEQUENCE"] {
        n.remove_all(name);
    }
    n.set("UID", &escape(&new_uid));
    let at = n.nodes.iter().position(|x| matches!(x, Node::Prop(p) if p.is("UID"))).map(|i| i + 1).unwrap_or(0);
    n.nodes.insert(at, Node::Prop(dt_prop("DTSTART", rid_value, &mt.start.kind, master.prop("DTSTART"))));
    n.nodes.insert(at + 1, Node::Prop(dt_prop("DTEND", wall(rid + len, &mt.start.kind, &mt.zone), &mt.start.kind, master.prop("DTEND"))));
    let now = tz::now_stamp();
    for (name, value) in [("DTSTAMP", now.as_str()), ("CREATED", now.as_str()), ("LAST-MODIFIED", now.as_str()), ("SEQUENCE", "0")] {
        insert_after(&mut n, &["UID", "DTSTAMP", "CREATED", "LAST-MODIFIED"], Prop::new(name, value));
    }
    let mut base = series.clone();
    base.start = rid;
    base.end = rid + len;
    base.repeat = None;
    let bt = Times { start: Dt { naive: rid_value, kind: mt.start.kind.clone() }, start_ts: rid, end_ts: rid + len, zone: mt.zone.clone(), end_dt: None };
    let mut ne = e.clone();
    ne.recurrence_id = None;
    let user_repeat = ne.repeat.take();
    let mut zones: Vec<(String, i32)> = Vec::new();
    edit_fields(&mut n, &base, &ne, Some((&bt, &base)), &tzs, &mut zones)?;
    let nt = read_times(&n, &tzs).ok_or_else(|| Error::Invalid("event has no start time".into()))?;
    let delta = nt.start.naive - rid_value;

    // The original ends before the occurrence.
    let mut m = master.clone();
    let rest_rule = truncate_rule(&mut m, rid, &mt)?;
    let later_lists = keep_lists_before(&mut m, rid, &mt, &tzs);
    let rule_text = match (&user_repeat, &rest_rule) {
        (Some(rep), _) if repeat_edited(&series.repeat, &user_repeat) => Some(repeat_rule(rep, &nt.start.kind, &nt.zone, rest_rule.as_ref())),
        (_, Some(r)) => {
            let mut r = r.clone();
            // A date-time UNTIL moves with the start, so the last occurrence is kept.
            r.until = match r.until {
                Some(Until::Utc(t)) => Some(Until::Utc(t + delta)),
                Some(Until::Floating(t)) => Some(Until::Floating(t + delta)),
                u => u,
            };
            Some(r.to_ical())
        }
        (_, None) => None,
    };
    if let Some(text) = rule_text {
        insert_after(&mut n, &["DTEND", "DURATION", "DTSTART"], Prop::new("RRULE", &text));
    }
    for p in later_lists {
        let q = shift_list(&p, delta, &mt, &nt.start.kind, &nt.zone, &tzs);
        insert_after(&mut n, &["RRULE", "RDATE", "EXDATE", "DTEND", "DURATION", "DTSTART"], q);
    }

    // Changed occurrences from the occurrence on go with the new series (the one at the
    // occurrence itself is what `e` was made from, so it is folded in).
    let mut moved: Vec<Component> = Vec::new();
    let mut doomed: Vec<usize> = Vec::new();
    for &oi in &overrides {
        let o = comp(cal, oi);
        let Some(r) = rid_of(o, &mt, &tzs) else { continue };
        if r < rid {
            continue;
        }
        doomed.push(oi);
        if r == rid {
            continue;
        }
        let mut c = o.clone();
        c.set("UID", &escape(&new_uid));
        if delta != Duration::zero() || nt.start.kind != mt.start.kind {
            shift_override(&mut c, &mt, &nt, delta, &tzs);
        }
        if let Some(nr) = rid_of(&c, &nt, &tzs) {
            if is_occurrence(&n, &tzs, nr) == Some(false) {
                // No longer one of the new series' occurrences: its changes go.
                if !drop_changed_occurrences {
                    return Err(changes_lost());
                }
                continue;
            }
        }
        moved.push(c);
    }

    let owner = owns_sequence(&m, None, my_emails);
    bump(&mut m, owner);
    *comp_mut(cal, mi) = m;
    doomed.sort_unstable();
    for oi in doomed.into_iter().rev() {
        cal.nodes.remove(oi);
    }
    let mut ncal = new_calendar();
    for vtz in cal.comps().filter(|c| c.is("VTIMEZONE")) {
        ncal.push_comp(vtz.clone());
    }
    ncal.push_comp(n);
    for c in moved {
        ncal.push_comp(c);
    }
    for (tzid, year) in zones {
        tz::ensure_vtimezone(&mut ncal, &tzid, year);
    }
    let mut nroot = Component::new("");
    nroot.push_comp(ncal);
    Ok(Split::Parts { old: root.serialize(), new: nroot.serialize(), new_uid })
}

/// How many changed occurrences (overrides of the series) an event's text has.
fn override_count(raw: &str) -> Result<usize> {
    let mut root = lines::parse(raw)?;
    let cal = calendar_mut(&mut root);
    Ok(find_components(cal, "VEVENT").map(|(_, o)| o.len()).unwrap_or(0))
}

/// Deletes occurrence `rid` and every later one: the series ends before it. None when that
/// leaves nothing (`rid` is the first occurrence): delete the whole event.
pub fn end_series_before(raw: &str, rid: i64, my_emails: &[String]) -> Result<Option<String>> {
    let mut root = lines::parse(raw)?;
    let cal = calendar_mut(&mut root);
    let (mi, overrides) = find_components(cal, "VEVENT").ok_or_else(|| Error::Invalid("no event in the calendar data".into()))?;
    let tzcal = tz_only(cal);
    let tzs = Tzs::new(Some(&tzcal));
    let master = comp(cal, mi).clone();
    if master.prop("RRULE").is_none() && master.prop("RDATE").is_none() {
        return Err(Error::Invalid("not a recurring event".into()));
    }
    if is_meeting(cal) {
        return Err(Error::Invalid("This is a meeting with other people; remove this occurrence or the whole series instead".into()));
    }
    let mt = read_times(&master, &tzs).ok_or_else(|| Error::Invalid("event has no start time".into()))?;
    if rid <= mt.start_ts {
        return Ok(None);
    }
    let mut m = master;
    truncate_rule(&mut m, rid, &mt)?;
    keep_lists_before(&mut m, rid, &mt, &tzs);
    let doomed: Vec<usize> = overrides.iter().copied().filter(|&oi| rid_of(comp(cal, oi), &mt, &tzs).is_some_and(|r| r >= rid)).collect();
    let owner = owns_sequence(&m, None, my_emails);
    bump(&mut m, owner);
    *comp_mut(cal, mi) = m;
    for oi in doomed.into_iter().rev() {
        cal.nodes.remove(oi);
    }
    Ok(Some(root.serialize()))
}
