//! Date-time values and time zones.
//!
//! A TZID is resolved in this order: an IANA name (chrono-tz), a Windows or other
//! well-known alias (calcard's table, e.g. "GMT Standard Time"), the calendar's own
//! VTIMEZONE (its X-LIC-LOCATION / X-MICROSOFT-CDO-TZID hints, else its STANDARD/DAYLIGHT
//! rules evaluated directly), a fixed-offset guess, and finally the system zone. Floating
//! times are read in the system zone.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::str::FromStr;

use chrono::{DateTime, Datelike, Duration, NaiveDate, NaiveDateTime, NaiveTime, Offset, TimeZone, Utc};
use chrono_tz::{OffsetComponents, OffsetName};

use super::lines::{Component, Param, Prop};
use crate::dav::recur::{parse_ical_datetime, weekday_code, Rule, RuleIter};

/// How a date-time value is written.
#[derive(Debug, Clone, PartialEq)]
pub enum Kind {
    Date,
    Floating,
    Utc,
    /// TZID as written.
    Zoned(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Dt {
    pub naive: NaiveDateTime,
    pub kind: Kind,
}

impl Dt {
    pub fn is_date(&self) -> bool {
        self.kind == Kind::Date
    }
}

fn one_value(p: &Prop, raw: &str) -> Option<Dt> {
    let raw = raw.split('/').next().unwrap_or(raw); // a PERIOD's start
    let (naive, is_date, utc) = parse_ical_datetime(raw)?;
    let value_date = p.param("VALUE").map(|v| v.eq_ignore_ascii_case("DATE")).unwrap_or(false);
    let kind = if is_date || value_date {
        Kind::Date
    } else if utc {
        Kind::Utc
    } else if let Some(tz) = p.param("TZID").map(str::trim).filter(|s| !s.is_empty()) {
        Kind::Zoned(tz.to_string())
    } else {
        Kind::Floating
    };
    let naive = if kind == Kind::Date { naive.date().and_time(NaiveTime::MIN) } else { naive };
    Some(Dt { naive, kind })
}

/// The first value of a DTSTART-like property.
pub fn read_dt(p: &Prop) -> Option<Dt> {
    one_value(p, p.value().split(',').next().unwrap_or(""))
}

/// Every value of an EXDATE/RDATE-like property.
pub fn read_dt_list(p: &Prop) -> Vec<Dt> {
    p.value().split(',').filter_map(|v| one_value(p, v.trim())).collect()
}

/// Parameters and value for writing `naive` as `kind`; other parameters of `old` (X-
/// ones, say) are kept.
pub fn dt_prop(name: &str, naive: NaiveDateTime, kind: &Kind, old: Option<&Prop>) -> Prop {
    let mut params: Vec<Param> = old
        .map(|p| p.params().iter().filter(|x| x.name != "TZID" && x.name != "VALUE").cloned().collect())
        .unwrap_or_default();
    let value = format_dt(naive, kind);
    match kind {
        Kind::Date => params.insert(0, Param { name: "VALUE".into(), values: vec!["DATE".into()] }),
        Kind::Zoned(tz) => params.insert(0, Param { name: "TZID".into(), values: vec![tz.clone()] }),
        _ => {}
    }
    let mut p = match old {
        Some(o) => {
            let mut p = o.clone();
            p.set_params(params);
            p.set_value(&value);
            p
        }
        None => Prop::new(name, &value).with_params(params),
    };
    if old.map(|o| o.is(name)) == Some(false) {
        p = Prop::new(name, &value).with_params(p.params().to_vec());
    }
    p
}

pub fn format_dt(naive: NaiveDateTime, kind: &Kind) -> String {
    match kind {
        Kind::Date => naive.format("%Y%m%d").to_string(),
        Kind::Utc => naive.format("%Y%m%dT%H%M%SZ").to_string(),
        _ => naive.format("%Y%m%dT%H%M%S").to_string(),
    }
}

pub fn utc_stamp(ts: i64) -> String {
    DateTime::from_timestamp(ts, 0).unwrap_or_default().format("%Y%m%dT%H%M%SZ").to_string()
}

pub fn now_stamp() -> String {
    Utc::now().format("%Y%m%dT%H%M%SZ").to_string()
}

pub fn naive_utc(ts: i64) -> NaiveDateTime {
    DateTime::from_timestamp(ts, 0).unwrap_or_default().naive_utc()
}

// ---------------------------------------------------------------------------------------

/// A zone defined only by a calendar's VTIMEZONE: its transitions, worked out once.
#[derive(Debug)]
pub struct CustomZone {
    /// (onset in Unix seconds, offset from then on), sorted.
    transitions: Vec<(i64, i32)>,
    /// Offset before the first transition.
    initial: i32,
}

/// Transitions are worked out between these years, and at most this many.
const CUSTOM_FIRST_YEAR: i32 = 1900;
const CUSTOM_LAST_YEAR: i32 = 2200;
const MAX_TRANSITIONS: usize = 4000;
/// Observance blocks read per VTIMEZONE, and rule steps across all of them.
const MAX_BLOCKS: usize = 64;
const MAX_WORK: usize = 4 * MAX_TRANSITIONS;

#[derive(Debug, Clone)]
pub enum Zone {
    Utc,
    Fixed(i32),
    Iana(chrono_tz::Tz),
    Custom(Rc<CustomZone>),
}

impl Zone {
    /// Seconds east of UTC at this instant.
    pub fn offset_at(&self, ts: i64) -> i32 {
        match self {
            Zone::Utc => 0,
            Zone::Fixed(o) => *o,
            Zone::Iana(tz) => {
                let utc = DateTime::from_timestamp(ts, 0).unwrap_or_default().naive_utc();
                tz.offset_from_utc_datetime(&utc).fix().local_minus_utc()
            }
            Zone::Custom(c) => c.offset_at(ts),
        }
    }

    pub fn wall_at(&self, ts: i64) -> NaiveDateTime {
        naive_utc(ts + self.offset_at(ts) as i64)
    }

    /// Unix seconds for a wall time. A time that occurs twice (the hour the clocks go
    /// back) is the first one; a time skipped by the clocks going forward is read with the
    /// offset from before the gap (RFC 5545 3.3.5).
    pub fn to_utc(&self, t: NaiveDateTime) -> i64 {
        let wall = t.and_utc().timestamp();
        match self {
            Zone::Utc => wall,
            Zone::Fixed(o) => wall - *o as i64,
            _ => {
                let mut offsets: Vec<i32> = vec![self.offset_at(wall - 86_400), self.offset_at(wall + 86_400), self.offset_at(wall)];
                offsets.sort_unstable();
                offsets.dedup();
                // Largest offset first gives the earliest instant.
                let valid = offsets.iter().rev().map(|o| wall - *o as i64).find(|ts| self.offset_at(*ts) as i64 == wall - ts);
                match valid {
                    Some(ts) => ts,
                    None => wall - self.offset_at(wall - 86_400 / 2) as i64,
                }
            }
        }
    }

    pub fn iana_name(&self) -> Option<String> {
        match self {
            Zone::Iana(tz) => Some(tz.name().to_string()),
            Zone::Utc => Some("UTC".into()),
            _ => None,
        }
    }
}

impl CustomZone {
    fn offset_at(&self, ts: i64) -> i32 {
        match self.transitions.partition_point(|(at, _)| *at <= ts) {
            0 => self.initial,
            i => self.transitions[i - 1].1,
        }
    }
}

fn parse_offset(s: &str) -> Option<i32> {
    let s = s.trim();
    if !s.is_ascii() || s.len() < 5 {
        return None;
    }
    let sign = match s.as_bytes()[0] {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    let h: i32 = s.get(1..3)?.parse().ok()?;
    let m: i32 = s.get(3..5)?.parse().ok()?;
    let sec: i32 = if s.len() >= 7 { s.get(5..7)?.parse().ok()? } else { 0 };
    Some(sign * (h * 3600 + m * 60 + sec))
}

fn custom_zone(vtz: &Component) -> Option<CustomZone> {
    use crate::dav::recur::Freq;
    let lo = NaiveDate::from_ymd_opt(CUSTOM_FIRST_YEAR, 1, 1)?.and_time(NaiveTime::MIN);
    let hi = NaiveDate::from_ymd_opt(CUSTOM_LAST_YEAR, 1, 1)?.and_time(NaiveTime::MIN);
    let mut transitions: Vec<(i64, i32)> = Vec::new();
    let mut earliest: Option<(NaiveDateTime, i32)> = None;
    // One work budget shared by every observance block, so a VTIMEZONE with many blocks
    // can't multiply the per-block cap.
    let mut work = 0usize;
    for c in vtz.comps().filter(|c| c.is("STANDARD") || c.is("DAYLIGHT")).take(MAX_BLOCKS) {
        if transitions.len() >= MAX_TRANSITIONS || work >= MAX_WORK {
            break;
        }
        let Some(start) = c.prop("DTSTART").and_then(read_dt).map(|d| d.naive) else { continue };
        let (Some(from), Some(to)) = (c.value("TZOFFSETFROM").and_then(parse_offset), c.value("TZOFFSETTO").and_then(parse_offset)) else { continue };
        if earliest.map(|(e, _)| start < e).unwrap_or(true) {
            earliest = Some((start, from));
        }
        let onset = |t: NaiveDateTime| t.and_utc().timestamp() - from as i64;
        let mut push = |t: NaiveDateTime| {
            if transitions.len() < MAX_TRANSITIONS && t < hi {
                transitions.push((onset(t), to));
            }
        };
        push(start);
        for r in c.all("RDATE").flat_map(read_dt_list) {
            push(r.naive);
        }
        // Only yearly or monthly rules repeat; anything finer is read as a single change
        // to TZOFFSETTO (no real zone changes offset more than twice a year).
        let rule = c.value("RRULE").and_then(|r| Rule::parse(r).ok()).filter(|r| r.freq >= Freq::Monthly);
        if let Some(rule) = rule {
            let conv = |t: NaiveDateTime| onset(t);
            let mut it = RuleIter::new(&rule, start, &conv);
            it.skip_to(lo);
            for t in it {
                work += 1;
                if t >= hi || work >= MAX_WORK {
                    break;
                }
                if t >= lo {
                    push(t);
                }
            }
        }
    }
    let (_, initial) = earliest?;
    transitions.sort_unstable();
    transitions.dedup();
    Some(CustomZone { transitions, initial })
}

fn calcard_zone(name: &str) -> Option<Zone> {
    match calcard::common::timezone::Tz::from_str(name).ok()? {
        calcard::common::timezone::Tz::Tz(tz) => Some(Zone::Iana(tz)),
        calcard::common::timezone::Tz::Fixed(f) => Some(Zone::Fixed(f.local_minus_utc())),
        calcard::common::timezone::Tz::Floating => None,
    }
}

/// An IANA zone for this name, directly or through a well-known alias, but not a guess
/// that loses DST (calcard maps Outlook's "(UTC+00:00) Dublin, Edinburgh, Lisbon, London"
/// to a fixed offset).
pub fn named_zone(name: &str) -> Option<Zone> {
    let name = name.trim().trim_matches('"');
    if name.eq_ignore_ascii_case("UTC") || name.eq_ignore_ascii_case("GMT") || name.eq_ignore_ascii_case("Z") || name == "Etc/UTC" {
        return Some(Zone::Utc);
    }
    if let Ok(tz) = chrono_tz::Tz::from_str(name) {
        return Some(Zone::Iana(tz));
    }
    match calcard_zone(name) {
        Some(Zone::Iana(tz)) if !tz.name().starts_with("Etc/") => Some(Zone::Iana(tz)),
        _ => None,
    }
}

/// Resolves TZIDs against a calendar's VTIMEZONEs, caching the results.
pub struct Tzs<'a> {
    cal: Option<&'a Component>,
    cache: RefCell<HashMap<String, Zone>>,
}

impl<'a> Tzs<'a> {
    pub fn new(cal: Option<&'a Component>) -> Tzs<'a> {
        Tzs { cal, cache: RefCell::new(HashMap::new()) }
    }

    pub fn zone(&self, tzid: &str) -> Zone {
        if let Some(z) = self.cache.borrow().get(tzid) {
            return z.clone();
        }
        let z = self.resolve(tzid);
        self.cache.borrow_mut().insert(tzid.to_string(), z.clone());
        z
    }

    fn resolve(&self, tzid: &str) -> Zone {
        if let Some(z) = named_zone(tzid) {
            return z;
        }
        let vtz = self.cal.and_then(|cal| {
            cal.comps().find(|c| c.is("VTIMEZONE") && c.value("TZID").map(|v| v.trim() == tzid.trim()).unwrap_or(false))
        });
        if let Some(vtz) = vtz {
            if let Some(z) = vtz.value("X-LIC-LOCATION").and_then(named_zone) {
                return z;
            }
            if let Some(calcard::common::timezone::Tz::Tz(tz)) = vtz.value("X-MICROSOFT-CDO-TZID").and_then(|id| calcard::common::timezone::Tz::from_ms_cdo_zone_id(id.trim())) {
                return Zone::Iana(tz);
            }
            if let Some(c) = custom_zone(vtz) {
                return Zone::Custom(Rc::new(c));
            }
        }
        calcard_zone(tzid).unwrap_or_else(local_zone)
    }

    /// The zone a value is in (UTC for dates, which the model keeps at midnight UTC).
    pub fn zone_of(&self, dt: &Dt) -> Zone {
        match &dt.kind {
            Kind::Date | Kind::Utc => Zone::Utc,
            Kind::Floating => local_zone(),
            Kind::Zoned(tz) => self.zone(tz),
        }
    }

    pub fn to_utc(&self, dt: &Dt) -> i64 {
        self.zone_of(dt).to_utc(dt.naive)
    }
}

// ---------------------------------------------------------------------------------------
// The system zone

#[cfg(test)]
thread_local! {
    static TEST_LOCAL: RefCell<Option<chrono_tz::Tz>> = const { RefCell::new(None) };
}

/// Tests run as if the machine were in this zone.
#[cfg(test)]
pub fn set_test_local_zone(tz: Option<chrono_tz::Tz>) {
    TEST_LOCAL.with(|t| *t.borrow_mut() = tz);
}

/// The system's IANA zone name ("Europe/London"), if it can be read.
pub fn local_zone_name() -> Option<String> {
    #[cfg(test)]
    {
        if let Some(tz) = TEST_LOCAL.with(|t| *t.borrow()) {
            return Some(tz.name().to_string());
        }
    }
    let name = iana_time_zone::get_timezone().ok()?;
    chrono_tz::Tz::from_str(&name).ok().map(|tz| tz.name().to_string())
}

pub fn local_zone() -> Zone {
    match local_zone_name().and_then(|n| chrono_tz::Tz::from_str(&n).ok()) {
        Some(tz) => Zone::Iana(tz),
        None => Zone::Fixed(chrono::Local::now().offset().local_minus_utc()),
    }
}

// ---------------------------------------------------------------------------------------
// Writing a VTIMEZONE

struct Transition {
    at: i64,
    from: i32,
    to: i32,
    dst: bool,
    name: String,
}

fn transitions(tz: chrono_tz::Tz, year: i32) -> Vec<Transition> {
    let Some(start) = NaiveDate::from_ymd_opt(year, 1, 1) else { return Vec::new() };
    let Some(end) = NaiveDate::from_ymd_opt(year + 1, 1, 1) else { return Vec::new() };
    let off = |ts: i64| {
        let utc = naive_utc(ts);
        tz.offset_from_utc_datetime(&utc)
    };
    let mut out = Vec::new();
    let mut t = start.and_time(NaiveTime::MIN).and_utc().timestamp();
    let stop = end.and_time(NaiveTime::MIN).and_utc().timestamp();
    let step = 6 * 3600;
    while t < stop {
        let a = off(t);
        let b = off(t + step);
        if a.fix() != b.fix() || a.abbreviation() != b.abbreviation() {
            // Binary search for the first second with the new offset.
            let (mut lo, mut hi) = (t, t + step);
            while hi - lo > 1 {
                let mid = (lo + hi) / 2;
                if off(mid).fix() == a.fix() && off(mid).abbreviation() == a.abbreviation() {
                    lo = mid;
                } else {
                    hi = mid;
                }
            }
            let n = off(hi);
            out.push(Transition {
                at: hi,
                from: a.fix().local_minus_utc(),
                to: n.fix().local_minus_utc(),
                dst: !n.dst_offset().is_zero(),
                name: n.abbreviation().unwrap_or("").to_string(),
            });
        }
        t += step;
    }
    out
}

fn fmt_offset(o: i32) -> String {
    let sign = if o < 0 { '-' } else { '+' };
    let a = o.abs();
    if a % 60 != 0 {
        format!("{sign}{:02}{:02}{:02}", a / 3600, (a % 3600) / 60, a % 60)
    } else {
        format!("{sign}{:02}{:02}", a / 3600, (a % 3600) / 60)
    }
}

/// "the nth (or last) weekday of the month" for a date, as a yearly RRULE.
fn yearly_rule_for(d: NaiveDate) -> String {
    let dim = {
        let (ny, nm) = if d.month() == 12 { (d.year() + 1, 1) } else { (d.year(), d.month() + 1) };
        NaiveDate::from_ymd_opt(ny, nm, 1).map(|n| (n - Duration::days(1)).day()).unwrap_or(28)
    };
    let n: i32 = if d.day() + 7 > dim { -1 } else { ((d.day() - 1) / 7 + 1) as i32 };
    format!("FREQ=YEARLY;BYMONTH={};BYDAY={}{}", d.month(), n, weekday_code(d.weekday()))
}

/// A VTIMEZONE for an IANA zone, with yearly rules derived from the transitions around
/// `year` (as Nextcloud's own calendar app writes them).
pub fn vtimezone(tz: chrono_tz::Tz, year: i32) -> Component {
    let mut vtz = Component::new("VTIMEZONE");
    vtz.insert_prop(Prop::new("TZID", tz.name()));
    let this = transitions(tz, year);
    let next = transitions(tz, year + 1);
    if this.is_empty() {
        let jan = NaiveDate::from_ymd_opt(year, 1, 1).unwrap_or_default().and_time(NaiveTime::MIN);
        let o = tz.offset_from_utc_datetime(&jan);
        let off = o.fix().local_minus_utc();
        let mut c = Component::new("STANDARD");
        c.insert_prop(Prop::new("TZOFFSETFROM", &fmt_offset(off)));
        c.insert_prop(Prop::new("TZOFFSETTO", &fmt_offset(off)));
        if let Some(name) = o.abbreviation() {
            c.insert_prop(Prop::new("TZNAME", name));
        }
        c.insert_prop(Prop::new("DTSTART", "19700101T000000"));
        vtz.push_comp(c);
        return vtz;
    }
    for t in &this {
        let local = naive_utc(t.at + t.from as i64);
        let rule = yearly_rule_for(local.date());
        // Keep the rule only if it predicts next year's matching transition.
        let predicted = Rule::parse(&rule).ok().and_then(|r| {
            let to_utc = |x: NaiveDateTime| x.and_utc().timestamp() - t.from as i64;
            RuleIter::new(&r, local, &to_utc).nth(1).map(to_utc)
        });
        let holds = next.iter().any(|n| n.dst == t.dst && n.to == t.to && Some(n.at) == predicted);
        let mut c = Component::new(if t.dst { "DAYLIGHT" } else { "STANDARD" });
        c.insert_prop(Prop::new("TZOFFSETFROM", &fmt_offset(t.from)));
        c.insert_prop(Prop::new("TZOFFSETTO", &fmt_offset(t.to)));
        if !t.name.is_empty() && !t.name.starts_with(['+', '-']) {
            c.insert_prop(Prop::new("TZNAME", &t.name));
        }
        c.insert_prop(Prop::new("DTSTART", &local.format("%Y%m%dT%H%M%S").to_string()));
        if holds {
            c.insert_prop(Prop::new("RRULE", &rule));
        } else {
            for n in next.iter().filter(|n| n.dst == t.dst) {
                let l = naive_utc(n.at + n.from as i64);
                c.insert_prop(Prop::new("RDATE", &l.format("%Y%m%dT%H%M%S").to_string()));
            }
        }
        vtz.push_comp(c);
    }
    vtz
}

/// Make sure `cal` carries a VTIMEZONE for `tzid` (an IANA name). Existing ones are left
/// alone.
pub fn ensure_vtimezone(cal: &mut Component, tzid: &str, year: i32) {
    if cal.comps().any(|c| c.is("VTIMEZONE") && c.value("TZID").map(|v| v.trim() == tzid).unwrap_or(false)) {
        return;
    }
    let Ok(tz) = chrono_tz::Tz::from_str(tzid) else { return };
    let vtz = vtimezone(tz, year);
    let at = cal
        .nodes
        .iter()
        .position(|n| matches!(n, super::lines::Node::Comp(c) if !c.is("VTIMEZONE")))
        .unwrap_or(cal.nodes.len());
    cal.nodes.insert(at, super::lines::Node::Comp(vtz));
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Timelike;

    fn ts(s: &str) -> i64 {
        DateTime::parse_from_rfc3339(s).unwrap().timestamp()
    }

    #[test]
    fn dav_tz_london_dst() {
        let z = named_zone("Europe/London").unwrap();
        let t = parse_ical_datetime("20261022T090000").unwrap().0;
        assert_eq!(z.to_utc(t), ts("2026-10-22T08:00:00Z"));
        let t = parse_ical_datetime("20261029T090000").unwrap().0;
        assert_eq!(z.to_utc(t), ts("2026-10-29T09:00:00Z"));
        // 01:30 on 25 October 2026 happens twice: the first (BST) one is used.
        let t = parse_ical_datetime("20261025T013000").unwrap().0;
        assert_eq!(z.to_utc(t), ts("2026-10-25T00:30:00Z"));
        // 01:30 on 29 March 2026 doesn't exist: read with the offset before the gap.
        let t = parse_ical_datetime("20260329T013000").unwrap().0;
        assert_eq!(z.to_utc(t), ts("2026-03-29T01:30:00Z"));
        assert_eq!(z.wall_at(ts("2026-07-01T12:00:00Z")).hour(), 13);
    }

    #[test]
    fn dav_tz_windows_and_outlook_names() {
        for n in ["GMT Standard Time", "Europe/London", "/mozilla.org/20050126_1/Europe/London"] {
            assert_eq!(named_zone(n).and_then(|z| z.iana_name()).as_deref(), Some("Europe/London"), "{n}");
        }
        assert_eq!(named_zone("W. Europe Standard Time").and_then(|z| z.iana_name()).as_deref(), Some("Europe/Berlin"));
        // A display name calcard maps to a fixed offset is not accepted as a zone...
        assert!(named_zone("(UTC+00:00) Dublin, Edinburgh, Lisbon, London").is_none());
        assert!(named_zone("Nonsense/Zone").is_none());
    }

    #[test]
    fn dav_tz_custom_vtimezone_rules() {
        // Outlook's own VTIMEZONE for a display-name TZID.
        let text = "BEGIN:VCALENDAR\r\nBEGIN:VTIMEZONE\r\nTZID:(UTC+00:00) Dublin, Edinburgh, Lisbon, London\r\nBEGIN:STANDARD\r\nDTSTART:16010101T020000\r\nTZOFFSETFROM:+0100\r\nTZOFFSETTO:+0000\r\nRRULE:FREQ=YEARLY;INTERVAL=1;BYDAY=-1SU;BYMONTH=10\r\nEND:STANDARD\r\nBEGIN:DAYLIGHT\r\nDTSTART:16010101T010000\r\nTZOFFSETFROM:+0000\r\nTZOFFSETTO:+0100\r\nRRULE:FREQ=YEARLY;INTERVAL=1;BYDAY=-1SU;BYMONTH=3\r\nEND:DAYLIGHT\r\nEND:VTIMEZONE\r\nEND:VCALENDAR\r\n";
        let root = super::super::lines::parse(text).unwrap();
        let cal = root.comp("VCALENDAR").unwrap();
        let tzs = Tzs::new(Some(cal));
        let z = tzs.zone("(UTC+00:00) Dublin, Edinburgh, Lisbon, London");
        assert!(matches!(z, Zone::Custom(_)));
        let london = named_zone("Europe/London").unwrap();
        for day in 0..(366 * 3) {
            let t = ts("2026-01-01T00:00:00Z") + day * 86_400 + 9 * 3600;
            assert_eq!(z.offset_at(t), london.offset_at(t), "day {day}");
            let wall = london.wall_at(t);
            assert_eq!(z.to_utc(wall), t);
        }
    }

    #[test]
    fn dav_tz_hostile_vtimezone_is_cheap() {
        let text = "BEGIN:VCALENDAR\r\nBEGIN:VTIMEZONE\r\nTZID:Evil\r\nBEGIN:STANDARD\r\nDTSTART:16010101T000000\r\nTZOFFSETFROM:+0100\r\nTZOFFSETTO:+0000\r\nRRULE:FREQ=SECONDLY;COUNT=100000000\r\nEND:STANDARD\r\nBEGIN:DAYLIGHT\r\nDTSTART:16010101T000001\r\nTZOFFSETFROM:+0000\r\nTZOFFSETTO:+0100\r\nRRULE:FREQ=MONTHLY;BYDAY=MO,TU,WE,TH,FR,SA,SU;BYSETPOS=1,2,3,4,5,6,7,8,9,10\r\nEND:DAYLIGHT\r\nEND:VTIMEZONE\r\nEND:VCALENDAR\r\n";
        let started = std::time::Instant::now();
        let root = super::super::lines::parse(text).unwrap();
        let tzs = Tzs::new(root.comp("VCALENDAR"));
        let z = tzs.zone("Evil");
        let Zone::Custom(c) = &z else { panic!("expected a custom zone") };
        assert!(c.transitions.len() <= MAX_TRANSITIONS);
        for i in 0..100_000 {
            let _ = z.to_utc(naive_utc(1_700_000_000 + i * 3600));
        }
        assert!(started.elapsed() < std::time::Duration::from_secs(10), "took {:?}", started.elapsed());
    }

    #[test]
    fn dav_tz_generated_vtimezone_matches_chrono_tz() {
        for name in ["Europe/London", "America/New_York", "Australia/Sydney", "Australia/Lord_Howe", "Asia/Kolkata", "Europe/Berlin", "America/Sao_Paulo", "Pacific/Chatham"] {
            let tz = chrono_tz::Tz::from_str(name).unwrap();
            let mut cal = Component::new("VCALENDAR");
            ensure_vtimezone(&mut cal, name, 2026);
            let text = cal.serialize();
            let root = super::super::lines::parse(&text).unwrap();
            let vtz = root.comp("VCALENDAR").unwrap().comp("VTIMEZONE").unwrap();
            let custom = Zone::Custom(Rc::new(custom_zone(vtz).unwrap()));
            let real = Zone::Iana(tz);
            for hour in (0..(24 * 366 * 2)).step_by(5) {
                let t = ts("2026-01-01T00:00:00Z") + hour * 3600;
                assert_eq!(custom.offset_at(t), real.offset_at(t), "{name} at {}\n{text}", naive_utc(t));
            }
        }
    }

    #[test]
    fn dav_tz_vtimezone_text() {
        let mut cal = Component::new("VCALENDAR");
        ensure_vtimezone(&mut cal, "Europe/London", 2026);
        ensure_vtimezone(&mut cal, "Europe/London", 2026);
        let text = cal.serialize();
        assert_eq!(text.matches("BEGIN:VTIMEZONE").count(), 1);
        assert!(text.contains("BEGIN:DAYLIGHT\r\nTZOFFSETFROM:+0000\r\nTZOFFSETTO:+0100\r\nTZNAME:BST\r\nDTSTART:20260329T010000\r\nRRULE:FREQ=YEARLY;BYMONTH=3;BYDAY=-1SU\r\nEND:DAYLIGHT"), "{text}");
        assert!(text.contains("BEGIN:STANDARD\r\nTZOFFSETFROM:+0100\r\nTZOFFSETTO:+0000\r\nTZNAME:GMT\r\nDTSTART:20261025T020000\r\nRRULE:FREQ=YEARLY;BYMONTH=10;BYDAY=-1SU\r\nEND:STANDARD"), "{text}");
    }

    #[test]
    fn dav_tz_read_values() {
        let root = super::super::lines::parse("DTSTART;TZID=Europe/London:20261022T090000\r\nDTEND;VALUE=DATE:20261023\r\nEXDATE:20261022T080000Z,20261029T080000Z\r\nRDATE;VALUE=PERIOD:20261101T090000Z/PT1H\r\n").unwrap();
        let d = read_dt(root.prop("DTSTART").unwrap()).unwrap();
        assert_eq!(d.kind, Kind::Zoned("Europe/London".into()));
        assert!(read_dt(root.prop("DTEND").unwrap()).unwrap().is_date());
        assert_eq!(read_dt_list(root.prop("EXDATE").unwrap()).len(), 2);
        assert_eq!(read_dt_list(root.prop("RDATE").unwrap())[0].kind, Kind::Utc);
        let tzs = Tzs::new(None);
        assert_eq!(tzs.to_utc(&d), ts("2026-10-22T08:00:00Z"));
    }
}
