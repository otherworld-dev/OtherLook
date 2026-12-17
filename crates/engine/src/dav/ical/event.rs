//! VEVENT reading, lossless editing and expansion.

use chrono::{Datelike, Duration, NaiveDateTime, NaiveTime, Weekday};

use super::common::*;
use super::lines::{self, escape, Component, Node, Param, Prop};
use super::tz::{self, dt_prop, format_dt, naive_utc, read_dt, read_dt_list, Dt, Kind, Tzs, Zone};
use super::Occurrence;
use crate::dav::recur::{parse_weekday, weekday_code, Freq, Rule, RuleIter, Until};
use crate::dav_model::{EditScope, Event, Repeat, RepeatFreq};
use crate::{Error, Result};

/// Most occurrences `expand` returns.
pub const MAX_OCCURRENCES: usize = 10_000;

// ---------------------------------------------------------------------------------------
// Reading

/// Start, end and zone of a VEVENT/VTODO.
pub(crate) struct Times {
    pub start: Dt,
    pub start_ts: i64,
    pub end_ts: i64,
    pub zone: Zone,
    /// The DTEND line was a date-time in a different zone from DTSTART.
    pub end_dt: Option<Dt>,
}

pub(crate) fn read_times(c: &Component, tzs: &Tzs) -> Option<Times> {
    let start = c.prop("DTSTART").and_then(read_dt)?;
    let zone = tzs.zone_of(&start);
    let start_ts = zone.to_utc(start.naive);
    let end_dt = c.prop("DTEND").and_then(read_dt);
    let end_ts = match (&end_dt, c.value("DURATION").and_then(parse_duration)) {
        (Some(e), _) => {
            if start.is_date() && !e.is_date() {
                Zone::Utc.to_utc(e.naive.date().and_time(NaiveTime::MIN))
            } else {
                tzs.to_utc(e)
            }
        }
        (None, Some(d)) => start_ts + d,
        (None, None) if start.is_date() => start_ts + 86_400,
        (None, None) => start_ts,
    };
    let end_ts = end_ts.max(start_ts);
    Some(Times { start, start_ts, end_ts, zone, end_dt })
}

/// The IANA name (or, failing that, the TZID as written) for a DTSTART.
fn timezone_name(start: &Dt, tzs: &Tzs) -> Option<String> {
    match &start.kind {
        Kind::Zoned(tzid) => tzs.zone(tzid).iana_name().or_else(|| Some(tzid.clone())),
        _ => None,
    }
}

fn freq_of(f: Freq) -> Option<RepeatFreq> {
    Some(match f {
        Freq::Daily => RepeatFreq::Daily,
        Freq::Weekly => RepeatFreq::Weekly,
        Freq::Monthly => RepeatFreq::Monthly,
        Freq::Yearly => RepeatFreq::Yearly,
        _ => return None,
    })
}

/// Read UNTIL as Unix seconds. A date UNTIL on a timed event means the end of that day
/// in the event's zone (what the recurrence dialog writes for "End by").
fn until_ts(u: &Until, all_day: bool, zone: &Zone) -> i64 {
    match u {
        Until::Utc(t) => t.and_utc().timestamp(),
        Until::Floating(t) => zone.to_utc(*t),
        Until::Date(d) if all_day => d.and_time(NaiveTime::MIN).and_utc().timestamp(),
        Until::Date(d) => zone.to_utc(d.and_hms_opt(23, 59, 59).unwrap_or_default()),
    }
}

/// Is this rule one the event window's repeat editor can show (and so edit)?
fn is_simple(r: &Rule, start: NaiveDateTime) -> bool {
    let plain_days = r.by_day.iter().all(|(n, _)| *n == 0);
    let common = r.by_second.is_empty() && r.by_minute.is_empty() && r.by_hour.is_empty() && r.by_year_day.is_empty() && r.by_week_no.is_empty() && r.by_set_pos.is_empty();
    if !common {
        return false;
    }
    let day_default = r.by_month_day.is_empty() || r.by_month_day == [start.day() as i32];
    let month_default = r.by_month.is_empty() || r.by_month == [start.month()];
    match r.freq {
        Freq::Daily => r.by_day.is_empty() && r.by_month.is_empty() && r.by_month_day.is_empty(),
        Freq::Weekly => plain_days && r.by_month.is_empty() && r.by_month_day.is_empty() && (r.wkst == Weekday::Mon || r.interval == 1 || r.by_day.len() < 2),
        Freq::Monthly => r.by_day.is_empty() && r.by_month.is_empty() && day_default,
        Freq::Yearly => r.by_day.is_empty() && month_default && day_default,
        _ => false,
    }
}

pub(crate) fn read_repeat(c: &Component, t: &Times) -> Option<Repeat> {
    let text = c.value("RRULE")?.trim().to_string();
    let all_day = t.start.is_date();
    match Rule::parse(&text) {
        Ok(r) => {
            let until = r.until.as_ref().map(|u| until_ts(u, all_day, &t.zone));
            let simple = is_simple(&r, t.start.naive) && c.all("RRULE").count() == 1 && c.prop("EXRULE").is_none();
            Some(Repeat {
                freq: freq_of(r.freq).unwrap_or(RepeatFreq::Daily),
                interval: r.interval,
                by_day: if simple && r.freq == Freq::Weekly { r.by_day.iter().map(|(_, w)| weekday_code(*w).to_string()).collect() } else { Vec::new() },
                until,
                count: r.count,
                raw_rule: if simple { None } else { Some(text) },
                custom_dates: Vec::new(),
            })
        }
        Err(_) => Some(Repeat { freq: RepeatFreq::Daily, interval: 1, by_day: Vec::new(), until: None, count: None, raw_rule: Some(text), custom_dates: Vec::new() }),
    }
}

/// A series of set dates (RDATE without an RRULE) as a read-only "Custom dates" repeat:
/// every occurrence's start, the first included, deleted ones (EXDATE) left out.
fn custom_dates_repeat(c: &Component, t: &Times, tzs: &Tzs) -> Option<Repeat> {
    if c.prop("RRULE").is_some() || c.prop("RDATE").is_none() {
        return None;
    }
    let exdates: Vec<i64> = c.all("EXDATE").flat_map(read_dt_list).map(|d| instant(&d, t, tzs)).collect();
    let mut dates: Vec<i64> = std::iter::once(t.start_ts).chain(c.all("RDATE").flat_map(read_dt_list).map(|d| instant(&d, t, tzs))).filter(|ts| !exdates.contains(ts)).collect();
    dates.sort_unstable();
    dates.dedup();
    Some(Repeat { freq: RepeatFreq::Daily, interval: 1, by_day: Vec::new(), until: None, count: None, raw_rule: None, custom_dates: dates })
}

/// Is this repeat the read-only "Custom dates" one?
pub(crate) fn is_custom(r: &Option<Repeat>) -> bool {
    r.as_ref().is_some_and(|r| !r.custom_dates.is_empty())
}

/// Does `new` change the repeat? Custom dates are read-only, so sending them back (even
/// differently) changes nothing.
pub(crate) fn repeat_edited(old: &Option<Repeat>, new: &Option<Repeat>) -> bool {
    old != new && !is_custom(new)
}

pub(crate) fn read_event(c: &Component, fallback: Option<&Component>, tzs: &Tzs) -> Result<Event> {
    let t = read_times(c, tzs).ok_or_else(|| Error::Invalid("event has no start time".into()))?;
    let text = |name: &str| c.text(name).or_else(|| fallback.and_then(|f| f.text(name))).unwrap_or_default();
    Ok(Event {
        id: None,
        collection_id: 0,
        uid: c.text("UID").unwrap_or_default().trim().to_string(),
        recurrence_id: None,
        title: text("SUMMARY"),
        location: text("LOCATION"),
        description: text("DESCRIPTION"),
        start: t.start_ts,
        end: t.end_ts,
        all_day: t.start.is_date(),
        timezone: timezone_name(&t.start, tzs),
        repeat: read_repeat(c, &t).or_else(|| custom_dates_repeat(c, &t, tzs)),
        reminders: read_reminders(c).into_iter().map(|(_, m)| m).collect(),
        extra_reminders: Some(read_extra_reminders(c, tzs).into_iter().map(|(_, r)| r).collect()),
        show_as: show_as(c),
        attendees: attendees(c),
        organizer: organizer(c),
    })
}

/// Node indices (in the calendar) of the VEVENTs: the master (no RECURRENCE-ID; else the
/// first one) and the overrides sharing its UID.
pub(crate) fn find_components(cal: &Component, kind: &str) -> Option<(usize, Vec<usize>)> {
    let comps: Vec<(usize, &Component)> = cal
        .nodes
        .iter()
        .enumerate()
        .filter_map(|(i, n)| match n {
            Node::Comp(c) if c.is(kind) => Some((i, c)),
            _ => None,
        })
        .collect();
    let (mi, m) = comps.iter().find(|(_, c)| c.prop("RECURRENCE-ID").is_none()).or_else(|| comps.first()).copied()?;
    let uid = m.value("UID").map(|u| u.trim().to_string());
    let overrides = comps
        .iter()
        .filter(|(i, c)| *i != mi && c.prop("RECURRENCE-ID").is_some() && c.value("UID").map(|u| u.trim().to_string()) == uid)
        .map(|(i, _)| *i)
        .collect();
    Some((mi, overrides))
}

pub(crate) fn comp(cal: &Component, i: usize) -> &Component {
    match &cal.nodes[i] {
        Node::Comp(c) => c,
        Node::Prop(_) => unreachable!("index of a component"),
    }
}

pub(crate) fn comp_mut(cal: &mut Component, i: usize) -> &mut Component {
    match &mut cal.nodes[i] {
        Node::Comp(c) => c,
        Node::Prop(_) => unreachable!("index of a component"),
    }
}

/// A value's instant, reading floating and UTC values against the master's zone the way
/// clients that write EXDATE/RECURRENCE-ID without a TZID intend.
pub(crate) fn instant(dt: &Dt, master: &Times, tzs: &Tzs) -> i64 {
    match (&dt.kind, &master.start.kind) {
        (Kind::Date, _) => Zone::Utc.to_utc(dt.naive),
        (Kind::Floating, Kind::Zoned(_)) => master.zone.to_utc(dt.naive),
        (_, Kind::Date) => Zone::Utc.to_utc(dt.naive.date().and_time(NaiveTime::MIN)),
        _ => tzs.to_utc(dt),
    }
}

pub(crate) fn rid_of(c: &Component, master: &Times, tzs: &Tzs) -> Option<i64> {
    c.prop("RECURRENCE-ID").and_then(read_dt).map(|d| instant(&d, master, tzs))
}

/// The RANGE=THISANDFUTURE override (RFC 5545 3.8.4.4) that governs occurrence `rid`: the
/// latest one before it, whose changes apply to every later occurrence too. (node index,
/// how far it moved its own occurrence in wall time, its length in seconds).
pub(crate) fn governing_range(cal: &Component, overrides: &[usize], mt: &Times, tzs: &Tzs, rid: i64) -> Option<(usize, Duration, i64)> {
    overrides
        .iter()
        .filter_map(|&oi| {
            let o = comp(cal, oi);
            let rp = o.prop("RECURRENCE-ID")?;
            if !rp.param("RANGE").is_some_and(|r| r.trim().eq_ignore_ascii_case("THISANDFUTURE")) {
                return None;
            }
            let r = rid_of(o, mt, tzs)?;
            if r >= rid {
                return None;
            }
            let ot = read_times(o, tzs)?;
            let delta = wall(ot.start_ts, &mt.start.kind, &mt.zone) - wall(r, &mt.start.kind, &mt.zone);
            Some((r, oi, delta, ot.end_ts - ot.start_ts))
        })
        .max_by_key(|x| x.0)
        .map(|(_, oi, delta, len)| (oi, delta, len))
}

/// An occurrence's start moved by `delta` of wall time in the master's zone.
pub(crate) fn shifted(ts: i64, delta: Duration, mt: &Times) -> i64 {
    if delta.is_zero() {
        return ts;
    }
    let w = wall(ts, &mt.start.kind, &mt.zone) + delta;
    if mt.start.is_date() {
        Zone::Utc.to_utc(w)
    } else {
        mt.zone.to_utc(w)
    }
}

/// The instant's wall time written the way the master's DTSTART is.
pub(crate) fn as_master_value(ts: i64, master: &Times) -> NaiveDateTime {
    match master.start.kind {
        Kind::Date => naive_utc(ts).date().and_time(NaiveTime::MIN),
        Kind::Utc => naive_utc(ts),
        _ => master.zone.wall_at(ts),
    }
}

pub fn parse_event(raw: &str, recurrence_id: Option<i64>) -> Result<Event> {
    let root = lines::parse(raw)?;
    let cal = calendar(&root);
    let (mi, overrides) = find_components(cal, "VEVENT").ok_or_else(|| Error::Invalid("no event in the calendar data".into()))?;
    let tzcal = tz_only(cal);
    let tzs = Tzs::new(Some(&tzcal));
    let master = comp(cal, mi);
    let mut ev = read_event(master, None, &tzs)?;
    let Some(rid) = recurrence_id else { return Ok(ev) };
    let mt = read_times(master, &tzs).ok_or_else(|| Error::Invalid("event has no start time".into()))?;
    for &oi in &overrides {
        let o = comp(cal, oi);
        if rid_of(o, &mt, &tzs) == Some(rid) {
            let mut oe = read_event(o, Some(master), &tzs)?;
            oe.recurrence_id = Some(rid);
            oe.repeat = None;
            return Ok(oe);
        }
    }
    if let Some((gi, delta, len)) = governing_range(cal, &overrides, &mt, &tzs, rid) {
        let mut oe = read_event(comp(cal, gi), Some(master), &tzs)?;
        oe.recurrence_id = Some(rid);
        oe.start = shifted(rid, delta, &mt);
        oe.end = oe.start + len;
        oe.repeat = None;
        return Ok(oe);
    }
    let len = ev.end - ev.start;
    ev.recurrence_id = Some(rid);
    ev.start = rid;
    ev.end = rid + len;
    ev.repeat = None;
    Ok(ev)
}

/// The RECURRENCE-IDs (as instants) of the occurrences the stored event has its own copy of.
pub fn override_ids(raw: &str) -> Vec<i64> {
    let Ok(root) = lines::parse(raw) else { return Vec::new() };
    let cal = calendar(&root);
    let Some((mi, overrides)) = find_components(cal, "VEVENT") else { return Vec::new() };
    let tzcal = tz_only(cal);
    let tzs = Tzs::new(Some(&tzcal));
    let Some(mt) = read_times(comp(cal, mi), &tzs) else { return Vec::new() };
    overrides.iter().filter_map(|&oi| rid_of(comp(cal, oi), &mt, &tzs)).collect()
}

// ---------------------------------------------------------------------------------------
// Writing

/// How the event's start should be written, given what it was.
fn choose_kind(e: &Event, old: Option<(&Times, &Event)>, tzs: &Tzs) -> (Kind, Zone) {
    if e.all_day {
        return (Kind::Date, Zone::Utc);
    }
    if let Some((ot, oe)) = old {
        if !oe.all_day && oe.timezone == e.timezone {
            return (ot.start.kind.clone(), ot.zone.clone());
        }
    }
    match e.timezone.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(name) => match tz::named_zone(name) {
            Some(Zone::Utc) => (Kind::Utc, Zone::Utc),
            Some(z @ Zone::Iana(_)) => (Kind::Zoned(z.iana_name().unwrap_or_else(|| name.to_string())), z),
            Some(z) => (Kind::Zoned(name.to_string()), z),
            None => (Kind::Zoned(name.to_string()), tzs.zone(name)),
        },
        None => system_kind(),
    }
}

pub(crate) fn system_kind() -> (Kind, Zone) {
    match tz::local_zone_name() {
        Some(n) => {
            let z = tz::named_zone(&n).unwrap_or(Zone::Utc);
            (Kind::Zoned(n), z)
        }
        None => (Kind::Utc, Zone::Utc),
    }
}

pub(crate) fn wall(ts: i64, kind: &Kind, zone: &Zone) -> NaiveDateTime {
    match kind {
        Kind::Date => naive_utc(ts).date().and_time(NaiveTime::MIN),
        Kind::Utc => naive_utc(ts),
        _ => zone.wall_at(ts),
    }
}

/// Write DTSTART and DTEND (or keep DURATION when the length is unchanged).
fn write_times(c: &mut Component, e: &Event, kind: &Kind, zone: &Zone, end_kind: Option<(&Kind, &Zone)>) -> NaiveDateTime {
    let start = wall(e.start, kind, zone);
    let mut end_ts = e.end.max(e.start);
    if *kind == Kind::Date {
        let s = naive_utc(e.start).date();
        if naive_utc(end_ts).date() <= s {
            end_ts = e.start + 86_400;
        }
    }
    let new_start = dt_prop("DTSTART", start, kind, c.prop("DTSTART"));
    replace_or_insert(c, "DTSTART", new_start);
    let old_dur = c.value("DURATION").and_then(parse_duration);
    if c.prop("DTEND").is_none() && old_dur == Some(end_ts - e.start) {
        return start;
    }
    c.remove_all("DURATION");
    let (ek, ez) = end_kind.unwrap_or((kind, zone));
    let end = wall(end_ts, ek, ez);
    let new_end = dt_prop("DTEND", end, ek, c.prop("DTEND"));
    replace_or_insert(c, "DTEND", new_end);
    start
}

pub(crate) fn replace_or_insert(c: &mut Component, name: &str, p: Prop) {
    match c.nodes.iter().position(|n| matches!(n, Node::Prop(q) if q.is(name))) {
        Some(i) => c.nodes[i] = Node::Prop(p),
        None => {
            // Keep DTEND next to DTSTART.
            let after = if name == "DTEND" { c.nodes.iter().position(|n| matches!(n, Node::Prop(q) if q.is("DTSTART"))) } else { None };
            match after {
                Some(i) => c.nodes.insert(i + 1, Node::Prop(p)),
                None => c.insert_prop(p),
            }
        }
    }
}

pub(crate) fn repeat_rule(rep: &Repeat, kind: &Kind, zone: &Zone, old: Option<&Rule>) -> String {
    if let Some(raw) = rep.raw_rule.as_deref().map(str::trim).filter(|r| !r.is_empty()) {
        return raw.strip_prefix("RRULE:").unwrap_or(raw).to_string();
    }
    let mut r = Rule::parse("FREQ=DAILY").expect("valid");
    r.freq = match rep.freq {
        RepeatFreq::Daily => Freq::Daily,
        RepeatFreq::Weekly => Freq::Weekly,
        RepeatFreq::Monthly => Freq::Monthly,
        RepeatFreq::Yearly => Freq::Yearly,
    };
    r.interval = rep.interval.max(1);
    if let Some(o) = old {
        r.wkst = o.wkst;
    }
    if r.freq == Freq::Weekly {
        r.by_day = rep.by_day.iter().filter_map(|d| parse_weekday(d.trim())).map(|w| (0, w)).collect();
    }
    if let Some(n) = rep.count {
        r.count = Some(n.max(1));
    } else if let Some(u) = rep.until {
        r.until = Some(match kind {
            Kind::Date => Until::Date(naive_utc(u).date()),
            Kind::Floating => Until::Floating(zone.wall_at(u)),
            _ => Until::Utc(naive_utc(u)),
        });
    }
    r.to_ical()
}

/// Shift every value of a date list property (EXDATE/RDATE) by `delta` of wall time,
/// rewriting it in the master's new form.
pub(crate) fn shift_list(p: &Prop, delta: Duration, old: &Times, new_kind: &Kind, new_zone: &Zone, tzs: &Tzs) -> Prop {
    let vals: Vec<String> = read_dt_list(p)
        .iter()
        .map(|d| {
            let ts = instant(d, old, tzs);
            let w = wall(ts, &old.start.kind, &old.zone) + delta;
            let ts2 = match new_kind {
                Kind::Date => Zone::Utc.to_utc(w.date().and_time(NaiveTime::MIN)),
                _ => new_zone.to_utc(w),
            };
            format_dt(wall(ts2, new_kind, new_zone), new_kind)
        })
        .collect();
    let mut params: Vec<Param> = p.params().iter().filter(|x| x.name != "TZID" && x.name != "VALUE").cloned().collect();
    match new_kind {
        Kind::Date => params.insert(0, Param { name: "VALUE".into(), values: vec!["DATE".into()] }),
        Kind::Zoned(tz) => params.insert(0, Param { name: "TZID".into(), values: vec![tz.clone()] }),
        _ => {}
    }
    let mut q = p.clone();
    q.set_params(params);
    q.set_value(&vals.join(","));
    q
}

/// Is `ts` one of the master's occurrences (DTSTART, RRULE or RDATE)? None when that can't
/// be told: no readable start, a rule we can't evaluate exactly (unparseable, RFC 7529
/// RSCALE / SKIP, more than one RRULE), or one too costly to follow that far. Callers keep
/// what they can't rule out.
pub(crate) fn is_occurrence(master: &Component, tzs: &Tzs, ts: i64) -> Option<bool> {
    let t = read_times(master, tzs)?;
    if t.start_ts == ts {
        return Some(true);
    }
    if master.all("RDATE").flat_map(read_dt_list).any(|d| instant(&d, &t, tzs) == ts) {
        return Some(true);
    }
    let Some(text) = master.value("RRULE") else { return Some(false) };
    let upper = text.to_ascii_uppercase();
    if upper.contains("RSCALE") || upper.contains("SKIP") || master.all("RRULE").count() > 1 {
        return None;
    }
    let rule = Rule::parse(text).ok()?;
    let zone = t.zone.clone();
    let conv = |w: NaiveDateTime| zone.to_utc(w);
    let target = wall(ts, &t.start.kind, &t.zone);
    let mut it = RuleIter::new(&rule, t.start.naive, &conv);
    it.skip_to(target - Duration::days(2));
    // Bounded: a sub-daily rule can have a great many instances in this three-day window,
    // and this runs once per override.
    let mut seen = 0;
    for w in it.take(MAX_OCCURRENCES) {
        seen += 1;
        if w > target + Duration::days(1) {
            return Some(false);
        }
        let wts = if t.start.is_date() { Zone::Utc.to_utc(w) } else { t.zone.to_utc(w) };
        if wts == ts {
            return Some(true);
        }
    }
    // Stopped short of the target: the rule ended (COUNT / UNTIL), or we gave up following
    // it (the bound above, or the iterator's own limits on rules that rarely match).
    let ended = rule.count.is_some() || rule.until.is_some();
    (ended && seen < MAX_OCCURRENCES).then_some(false)
}

/// [`apply_event_for`] knowing none of the user's addresses: a meeting with an organiser
/// keeps its SEQUENCE.
pub fn apply_event(raw: Option<&str>, e: &Event, scope: EditScope) -> Result<String> {
    apply_event_for(raw, e, scope, &[])
}

/// Applies `e` to the stored text (or makes a new event). A changed component gets a new
/// LAST-MODIFIED; its SEQUENCE and DTSTAMP move on only when the user organises it (an
/// ORGANIZER among `my_emails`) or nobody does.
pub fn apply_event_for(raw: Option<&str>, e: &Event, scope: EditScope, my_emails: &[String]) -> Result<String> {
    let Some(raw) = raw else { return new_event(e) };
    let me = my_emails;
    let mut root = lines::parse(raw)?;
    let cal = calendar_mut(&mut root);
    let (mi, overrides) = find_components(cal, "VEVENT").ok_or_else(|| Error::Invalid("no event in the calendar data".into()))?;
    let tzcal = tz_only(cal);
    let tzs = Tzs::new(Some(&tzcal));
    let master = comp(cal, mi).clone();
    let mt = read_times(&master, &tzs).ok_or_else(|| Error::Invalid("event has no start time".into()))?;
    let mut zones_needed: Vec<(String, i32)> = Vec::new();
    match (scope, e.recurrence_id) {
        (EditScope::ThisAndFollowing, _) => {
            return Err(Error::Invalid("a change to this and the following occurrences splits the series (split_series)".into()))
        }
        (EditScope::ThisOccurrence, Some(rid)) if master.prop("RRULE").is_some() || master.prop("RDATE").is_some() => {
            let existing = overrides.iter().copied().find(|&oi| rid_of(comp(cal, oi), &mt, &tzs) == Some(rid));
            match existing {
                Some(oi) => {
                    let o = comp(cal, oi).clone();
                    let ot = read_times(&o, &tzs).ok_or_else(|| Error::Invalid("occurrence has no start time".into()))?;
                    let old = read_event(&o, Some(&master), &tzs)?;
                    let oc = comp_mut(cal, oi);
                    let changed = edit_fields(oc, &old, e, Some((&ot, &old)), &tzs, &mut zones_needed)?;
                    if changed {
                        let owner = owns_sequence(oc, Some(&master), me);
                        bump(oc, owner);
                    }
                }
                None => {
                    // An occurrence a RANGE=THISANDFUTURE override governs starts from that.
                    let gov = governing_range(cal, &overrides, &mt, &tzs, rid);
                    let base = match gov {
                        Some((gi, ..)) => comp(cal, gi).clone(),
                        None => master.clone(),
                    };
                    let mut old = read_event(&base, gov.map(|_| &master), &tzs)?;
                    let (ostart, len) = match gov {
                        Some((_, delta, len)) => (shifted(rid, delta, &mt), len),
                        None => (rid, old.end - old.start),
                    };
                    old.start = ostart;
                    old.end = ostart + len;
                    old.repeat = None;
                    let (mut o, ot) = occurrence_from(&base, &master, &mt, rid, ostart, len);
                    let changed = edit_fields(&mut o, &old, e, Some((&ot, &old)), &tzs, &mut zones_needed)?;
                    if !changed {
                        return Ok(root.serialize());
                    }
                    let owner = owns_sequence(&o, Some(&master), me);
                    bump(&mut o, owner);
                    let after = overrides.iter().copied().max().unwrap_or(mi).max(mi);
                    calendar_mut(&mut root).nodes.insert(after + 1, Node::Comp(o));
                }
            }
        }
        _ => {
            let old = read_event(&master, None, &tzs)?;
            let mut m = master.clone();
            let changed_fields = edit_fields(&mut m, &old, e, Some((&mt, &old)), &tzs, &mut zones_needed)?;
            let times_changed = old.start != e.start || old.end != e.end || old.all_day != e.all_day || old.timezone != e.timezone;
            let repeat_changed = repeat_edited(&old.repeat, &e.repeat);
            let mut drop: Vec<usize> = Vec::new();
            let mut edited_overrides: Vec<(usize, Component)> = Vec::new();
            let mut unrepeated = false;
            if e.repeat.is_none() && old.repeat.is_some() {
                for name in ["RRULE", "RDATE", "EXDATE", "EXRULE"] {
                    unrepeated |= m.remove_all(name) > 0;
                }
                drop.extend(overrides.iter().copied());
            } else if (times_changed || repeat_changed) && (m.prop("RRULE").is_some() || m.prop("RDATE").is_some()) {
                let nt = read_times(&m, &tzs).ok_or_else(|| Error::Invalid("event has no start time".into()))?;
                let delta = nt.start.naive - mt.start.naive;
                if delta != Duration::zero() || nt.start.kind != mt.start.kind {
                    shift_series(&mut m, &mt, &nt, delta, repeat_changed, &tzs);
                    for &oi in &overrides {
                        let mut o = comp(cal, oi).clone();
                        if shift_override(&mut o, &mt, &nt, delta, &tzs) {
                            edited_overrides.push((oi, o));
                        }
                    }
                }
                // Drop overrides that are no longer occurrences of the edited series. Only a
                // definite "no" drops one: an override we can't check is kept.
                for &oi in &overrides {
                    let o = edited_overrides.iter().find(|(i, _)| *i == oi).map(|(_, c)| c).unwrap_or_else(|| comp(cal, oi));
                    if let Some(r) = rid_of(o, &nt, &tzs) {
                        if is_occurrence(&m, &tzs, r) == Some(false) {
                            drop.push(oi);
                        }
                    }
                }
            }
            if !changed_fields && !unrepeated && drop.is_empty() && edited_overrides.is_empty() {
                return Ok(root.serialize());
            }
            let owner = owns_sequence(&m, None, me);
            bump(&mut m, owner);
            let cal = calendar_mut(&mut root);
            for (oi, mut o) in edited_overrides {
                let owner = owns_sequence(&o, Some(&m), me);
                bump(&mut o, owner);
                *comp_mut(cal, oi) = o;
            }
            *comp_mut(cal, mi) = m;
            drop.sort_unstable();
            for oi in drop.into_iter().rev() {
                cal.nodes.remove(oi);
            }
        }
    }
    let cal = calendar_mut(&mut root);
    for (tzid, year) in zones_needed {
        tz::ensure_vtimezone(cal, &tzid, year);
    }
    Ok(root.serialize())
}

/// A new override for occurrence `rid` of the series `master` (whose times are `mt`): a
/// copy of the series without its recurrence, at that occurrence's time, with its times.
/// DTSTAMP stays: an invited meeting keeps the organiser's (see `bump`).
pub(crate) fn occurrence_copy(master: &Component, mt: &Times, rid: i64) -> (Component, Times) {
    occurrence_from(master, master, mt, rid, rid, mt.end_ts - mt.start_ts)
}

/// [`occurrence_copy`] made from `base`, the series or a RANGE=THISANDFUTURE override
/// governing occurrence `rid`, which then starts at `start` and lasts `len` seconds.
pub(crate) fn occurrence_from(base: &Component, master: &Component, mt: &Times, rid: i64, start: i64, len: i64) -> (Component, Times) {
    let mut o = base.clone();
    // DTSTAMP stays: an invited meeting keeps the organiser's (see `bump`).
    for name in ["RRULE", "RDATE", "EXDATE", "EXRULE", "LAST-MODIFIED", "CREATED", "RECURRENCE-ID", "DTSTART", "DTEND", "DURATION"] {
        o.remove_all(name);
    }
    let rid_value = as_master_value(rid, mt);
    let rid_prop = dt_prop("RECURRENCE-ID", rid_value, &mt.start.kind, None);
    let start_value = as_master_value(start, mt);
    let ot = Times { start: Dt { naive: start_value, kind: mt.start.kind.clone() }, start_ts: start, end_ts: start + len, zone: mt.zone.clone(), end_dt: None };
    let dtstart = dt_prop("DTSTART", start_value, &mt.start.kind, master.prop("DTSTART"));
    let dtend = dt_prop("DTEND", wall(start + len, &mt.start.kind, &mt.zone), &mt.start.kind, master.prop("DTEND"));
    // UID first, then the occurrence's identity and times.
    let at = o.nodes.iter().position(|n| matches!(n, Node::Prop(p) if p.is("UID"))).map(|i| i + 1).unwrap_or(0);
    o.nodes.insert(at, Node::Prop(rid_prop));
    o.nodes.insert(at + 1, Node::Prop(dtstart));
    o.nodes.insert(at + 2, Node::Prop(dtend));
    (o, ot)
}

/// After the master's start moved by `delta` (wall time): move EXDATEs and RDATEs with it,
/// and a date-time UNTIL so the last occurrence isn't lost.
fn shift_series(m: &mut Component, old: &Times, new: &Times, delta: Duration, repeat_changed: bool, tzs: &Tzs) {
    for i in 0..m.nodes.len() {
        if let Node::Prop(p) = &m.nodes[i] {
            if p.is("EXDATE") || p.is("RDATE") {
                let q = shift_list(p, delta, old, &new.start.kind, &new.zone, tzs);
                m.nodes[i] = Node::Prop(q);
            }
        }
    }
    if repeat_changed {
        return;
    }
    if let Some(p) = m.prop_mut("RRULE") {
        if let Ok(mut r) = Rule::parse(p.value()) {
            let shifted = match r.until {
                Some(Until::Utc(t)) => Some(Until::Utc(t + delta)),
                Some(Until::Floating(t)) => Some(Until::Floating(t + delta)),
                _ => None,
            };
            if shifted.is_some() {
                r.until = shifted;
                p.set_value(&r.to_ical());
            }
        }
    }
}

/// Move an override's RECURRENCE-ID with the series; an override that wasn't itself moved
/// moves with it too. Returns whether anything changed.
pub(crate) fn shift_override(o: &mut Component, old: &Times, new: &Times, delta: Duration, tzs: &Tzs) -> bool {
    let Some(rp) = o.prop("RECURRENCE-ID").cloned() else { return false };
    let Some(rdt) = read_dt(&rp) else { return false };
    let rid = instant(&rdt, old, tzs);
    let neww = wall(rid, &old.start.kind, &old.zone) + delta;
    let new_rid = match new.start.kind {
        Kind::Date => Zone::Utc.to_utc(neww.date().and_time(NaiveTime::MIN)),
        _ => new.zone.to_utc(neww),
    };
    let new_rid_prop = dt_prop("RECURRENCE-ID", wall(new_rid, &new.start.kind, &new.zone), &new.start.kind, Some(&rp));
    replace_or_insert(o, "RECURRENCE-ID", new_rid_prop);
    if let Some(ot) = read_times(o, tzs) {
        if ot.start_ts == rid {
            let len = ot.end_ts - ot.start_ts;
            let len = if new.start.is_date() != old.start.is_date() { new.end_ts - new.start_ts } else { len };
            let start = dt_prop("DTSTART", wall(new_rid, &new.start.kind, &new.zone), &new.start.kind, o.prop("DTSTART"));
            replace_or_insert(o, "DTSTART", start);
            if o.prop("DTEND").is_some() || o.prop("DURATION").is_none() {
                o.remove_all("DURATION");
                let end = dt_prop("DTEND", wall(new_rid + len, &new.start.kind, &new.zone), &new.start.kind, o.prop("DTEND"));
                replace_or_insert(o, "DTEND", end);
            }
        }
    }
    true
}

/// Apply the modelled fields of `e` to a VEVENT whose current values are `old`. Never
/// touches ATTENDEE or ORGANIZER. Returns whether anything changed.
pub(crate) fn edit_fields(c: &mut Component, old: &Event, e: &Event, times: Option<(&Times, &Event)>, tzs: &Tzs, zones: &mut Vec<(String, i32)>) -> Result<bool> {
    let before = c.serialize();
    set_text(c, "SUMMARY", &old.title, &e.title);
    set_text(c, "LOCATION", &old.location, &e.location);
    if old.description.trim_end() != e.description.trim_end() {
        c.remove_all("X-ALT-DESC");
        if let Some(p) = c.prop_mut("DESCRIPTION") {
            p.remove_param("ALTREP");
        }
        set_text(c, "DESCRIPTION", &old.description, &e.description);
    }
    let times_changed = old.start != e.start || old.end != e.end || old.all_day != e.all_day || old.timezone != e.timezone;
    if times_changed {
        let (kind, zone) = choose_kind(e, times, tzs);
        // A DTEND in its own zone keeps it while the zone is unchanged.
        let end_kind = times.and_then(|(t, oe)| {
            t.end_dt.as_ref().filter(|d| d.kind != t.start.kind && matches!(d.kind, Kind::Zoned(_)) && oe.timezone == e.timezone && !e.all_day).map(|d| (d.kind.clone(), tzs.zone_of(d)))
        });
        write_times(c, e, &kind, &zone, end_kind.as_ref().map(|(k, z)| (k, z)));
        if let Kind::Zoned(tzid) = &kind {
            zones.push((tzid.clone(), naive_utc(e.start).year()));
        }
    }
    if repeat_edited(&old.repeat, &e.repeat) {
        match &e.repeat {
            None => {
                c.remove_all("RRULE");
            }
            Some(rep) => {
                // A rule replacing custom dates replaces them.
                if is_custom(&old.repeat) {
                    c.remove_all("RDATE");
                }
                let t = read_times(c, tzs);
                let (kind, zone) = t.as_ref().map(|t| (t.start.kind.clone(), t.zone.clone())).unwrap_or((Kind::Utc, Zone::Utc));
                let old_rule = c.value("RRULE").and_then(|r| Rule::parse(r).ok());
                let text = repeat_rule(rep, &kind, &zone, old_rule.as_ref());
                c.remove_all("RRULE");
                let at = c.nodes.iter().position(|n| matches!(n, Node::Prop(p) if p.is("DTEND") || p.is("DURATION"))).or_else(|| c.nodes.iter().position(|n| matches!(n, Node::Prop(p) if p.is("DTSTART"))));
                let p = Prop::new("RRULE", &text);
                match at {
                    Some(i) => c.nodes.insert(i + 1, Node::Prop(p)),
                    None => c.insert_prop(p),
                }
            }
        }
    }
    write_reminders(c, &old.reminders, &e.reminders);
    if let Some(extra) = &e.extra_reminders {
        write_extra_reminders(c, tzs, extra)?;
    }
    if old.show_as != e.show_as {
        write_show_as(c, &e.show_as);
    }
    Ok(c.serialize() != before)
}

fn new_event(e: &Event) -> Result<String> {
    let mut root = Component::new("");
    let mut cal = new_calendar();
    let mut ev = Component::new("VEVENT");
    let uid = if e.uid.trim().is_empty() { uuid::Uuid::new_v4().to_string() } else { e.uid.trim().to_string() };
    let now = tz::now_stamp();
    ev.insert_prop(Prop::new("UID", &escape(&uid)));
    ev.insert_prop(Prop::new("DTSTAMP", &now));
    ev.insert_prop(Prop::new("CREATED", &now));
    ev.insert_prop(Prop::new("LAST-MODIFIED", &now));
    ev.insert_prop(Prop::new("SEQUENCE", "0"));
    if !e.title.trim().is_empty() {
        ev.insert_prop(Prop::new("SUMMARY", &escape(e.title.trim())));
    }
    let tzs = Tzs::new(None);
    let (kind, zone) = choose_kind(e, None, &tzs);
    write_times(&mut ev, e, &kind, &zone, None);
    if let Some(rep) = e.repeat.as_ref().filter(|r| r.custom_dates.is_empty()) {
        ev.insert_prop(Prop::new("RRULE", &repeat_rule(rep, &kind, &zone, None)));
    }
    if !e.location.trim().is_empty() {
        ev.insert_prop(Prop::new("LOCATION", &escape(e.location.trim())));
    }
    if !e.description.trim().is_empty() {
        ev.insert_prop(Prop::new("DESCRIPTION", &escape(e.description.trim_end())));
    }
    write_show_as(&mut ev, &e.show_as);
    write_reminders(&mut ev, &[], &e.reminders);
    if let Some(extra) = &e.extra_reminders {
        write_extra_reminders(&mut ev, &tzs, extra)?;
    }
    if let Kind::Zoned(tzid) = &kind {
        tz::ensure_vtimezone(&mut cal, tzid, naive_utc(e.start).year());
    }
    cal.push_comp(ev);
    root.push_comp(cal);
    Ok(root.serialize())
}

/// [`delete_occurrence_for`] knowing none of the user's addresses.
pub fn delete_occurrence(raw: &str, recurrence_id: i64) -> Result<String> {
    delete_occurrence_for(raw, recurrence_id, &[])
}

/// Removes one occurrence of a recurring event: an EXDATE on the series, and any override
/// for it dropped. The series' SEQUENCE moves on only if the user organises it or nobody
/// does (see [`apply_event_for`]).
pub fn delete_occurrence_for(raw: &str, recurrence_id: i64, my_emails: &[String]) -> Result<String> {
    let mut root = lines::parse(raw)?;
    let cal = calendar_mut(&mut root);
    let (mi, overrides) = find_components(cal, "VEVENT").ok_or_else(|| Error::Invalid("no event in the calendar data".into()))?;
    let tzcal = tz_only(cal);
    let tzs = Tzs::new(Some(&tzcal));
    let master = comp(cal, mi);
    if master.prop("RRULE").is_none() && master.prop("RDATE").is_none() {
        return Err(Error::Invalid("not a recurring event".into()));
    }
    let mt = read_times(master, &tzs).ok_or_else(|| Error::Invalid("event has no start time".into()))?;
    let doomed: Vec<usize> = overrides.iter().copied().filter(|&oi| rid_of(comp(cal, oi), &mt, &tzs) == Some(recurrence_id)).collect();
    let already = master.all("EXDATE").flat_map(read_dt_list).any(|d| instant(&d, &mt, &tzs) == recurrence_id);
    let m = comp_mut(cal, mi);
    if !already {
        let ex = dt_prop("EXDATE", as_master_value(recurrence_id, &mt), &mt.start.kind, None);
        let at = m
            .nodes
            .iter()
            .rposition(|n| matches!(n, Node::Prop(p) if p.is("EXDATE")))
            .or_else(|| m.nodes.iter().rposition(|n| matches!(n, Node::Prop(p) if p.is("RRULE") || p.is("RDATE"))));
        match at {
            Some(i) => m.nodes.insert(i + 1, Node::Prop(ex)),
            None => m.insert_prop(ex),
        }
    }
    if !already || !doomed.is_empty() {
        let owner = owns_sequence(m, None, my_emails);
        bump(m, owner);
    }
    for oi in doomed.into_iter().rev() {
        cal.nodes.remove(oi);
    }
    Ok(root.serialize())
}

// ---------------------------------------------------------------------------------------
// Expansion

fn occurrence(c: &Component, fallback: Option<&Component>, start: i64, end: i64, rid: Option<i64>, all_day: bool) -> Occurrence {
    let text = |name: &str| c.text(name).or_else(|| fallback.and_then(|f| f.text(name))).unwrap_or_default();
    let atts = attendees(c);
    Occurrence {
        start,
        end,
        recurrence_id: rid,
        all_day,
        title: text("SUMMARY"),
        location: text("LOCATION"),
        has_attendees: !atts.is_empty(),
        show_as: show_as(c),
        attendee_statuses: atts.into_iter().map(|a| (a.email.to_lowercase(), a.status)).collect(),
    }
}

fn overlaps(start: i64, end: i64, from: i64, to: i64) -> bool {
    start < to && (end > from || (start == end && start >= from))
}

pub fn expand(raw: &str, from: i64, to: i64) -> Result<Vec<Occurrence>> {
    let root = lines::parse(raw)?;
    let cal = calendar(&root);
    let Some((mi, overrides)) = find_components(cal, "VEVENT") else { return Ok(Vec::new()) };
    let tzcal = tz_only(cal);
    let tzs = Tzs::new(Some(&tzcal));
    let master = comp(cal, mi);
    let mut out = Vec::new();
    let Some(mt) = read_times(master, &tzs) else { return Ok(out) };
    let all_day = mt.start.is_date();
    let len = mt.end_ts - mt.start_ts;
    let recurring = master.prop("RRULE").is_some() || master.prop("RDATE").is_some();
    let cancelled = |c: &Component| c.value("STATUS").map(|s| s.trim().eq_ignore_ascii_case("CANCELLED")).unwrap_or(false);

    if !recurring || master.prop("RECURRENCE-ID").is_some() {
        if !cancelled(master) && overlaps(mt.start_ts, mt.end_ts, from, to) {
            let rid = master.prop("RECURRENCE-ID").map(|_| mt.start_ts).and_then(|_| rid_of(master, &mt, &tzs));
            out.push(occurrence(master, None, mt.start_ts, mt.end_ts, rid, all_day));
        }
        if master.prop("RECURRENCE-ID").is_none() {
            return Ok(out);
        }
    }

    let exdates: Vec<i64> = master.all("EXDATE").flat_map(read_dt_list).map(|d| instant(&d, &mt, &tzs)).collect();
    let override_rids: Vec<(usize, Option<i64>)> = overrides.iter().map(|&oi| (oi, rid_of(comp(cal, oi), &mt, &tzs))).collect();
    let is_overridden = |ts: i64| override_rids.iter().any(|(_, r)| *r == Some(ts));
    // RANGE=THISANDFUTURE overrides: (their RECURRENCE-ID, node, wall-time move, length),
    // in order. Each one's changes (a cancellation too) carry on to every later occurrence.
    let mut ranges: Vec<(i64, usize, Duration, i64)> = Vec::new();
    for &(oi, rid) in &override_rids {
        let Some(rid) = rid else { continue };
        if let Some((gi, delta, len)) = governing_range(cal, &[oi], &mt, &tzs, rid + 1) {
            ranges.push((rid, gi, delta, len));
        }
    }
    ranges.sort_by_key(|r| r.0);
    // How far the ranges move occurrences, to widen the window the rule is followed over.
    let max_len = ranges.iter().map(|r| r.3).chain([len]).max().unwrap_or(len).max(0);
    let span = |d: Duration| d.num_seconds() + 2 * 86_400;
    let back = ranges.iter().map(|r| span(r.2)).max().unwrap_or(0).max(0);
    let ahead = ranges.iter().map(|r| span(-r.2)).max().unwrap_or(0).max(0);

    if recurring && master.prop("RECURRENCE-ID").is_none() {
        let mut starts: Vec<i64> = Vec::new();
        let to_inst = |w: NaiveDateTime| if all_day { Zone::Utc.to_utc(w) } else { mt.zone.to_utc(w) };
        // A rule we refuse (unsupported or too costly) shows just the first occurrence.
        match master.value("RRULE").map(Rule::parse) {
            Some(Ok(rule)) => {
                let conv = |w: NaiveDateTime| mt.zone.to_utc(w);
                let mut it = RuleIter::new(&rule, mt.start.naive, &conv);
                let lead = wall(from - max_len - back - 2 * 86_400, &mt.start.kind, &mt.zone);
                it.skip_to(lead);
                for w in it {
                    let ts = to_inst(w);
                    if ts >= to + ahead {
                        break;
                    }
                    starts.push(ts);
                    if starts.len() > 4 * MAX_OCCURRENCES {
                        break;
                    }
                }
            }
            _ => starts.push(mt.start_ts),
        }
        if starts.first() != Some(&mt.start_ts) && mt.start_ts < to && !starts.contains(&mt.start_ts) {
            starts.push(mt.start_ts);
        }
        starts.extend(master.all("RDATE").flat_map(read_dt_list).map(|d| instant(&d, &mt, &tzs)));
        starts.sort_unstable();
        starts.dedup();
        for ts in starts {
            if exdates.contains(&ts) || is_overridden(ts) {
                continue;
            }
            match ranges.iter().rev().find(|r| r.0 < ts) {
                Some(&(_, gi, delta, rlen)) => {
                    let o = comp(cal, gi);
                    if cancelled(o) {
                        continue;
                    }
                    let start = shifted(ts, delta, &mt);
                    let o_all_day = read_times(o, &tzs).map(|t| t.start.is_date()).unwrap_or(all_day);
                    if overlaps(start, start + rlen, from, to) {
                        out.push(occurrence(o, Some(master), start, start + rlen, Some(ts), o_all_day));
                    }
                }
                None => {
                    if overlaps(ts, ts + len, from, to) {
                        out.push(occurrence(master, None, ts, ts + len, Some(ts), all_day));
                    }
                }
            }
        }
    }

    // Overrides are shown at their own (possibly moved) times; an EXDATE for the same
    // occurrence wins, as does STATUS:CANCELLED.
    for (oi, rid) in override_rids {
        let o = comp(cal, oi);
        let Some(rid) = rid else { continue };
        if exdates.contains(&rid) || cancelled(o) {
            continue;
        }
        let Some(ot) = read_times(o, &tzs) else { continue };
        if overlaps(ot.start_ts, ot.end_ts, from, to) {
            out.push(occurrence(o, Some(master), ot.start_ts, ot.end_ts, Some(rid), ot.start.is_date()));
        }
    }
    out.sort_by_key(|o| (o.start, o.end));
    out.truncate(MAX_OCCURRENCES);
    Ok(out)
}
