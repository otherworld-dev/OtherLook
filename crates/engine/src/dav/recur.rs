//! RRULE evaluation (RFC 5545 section 3.3.10) on wall-clock times.
//!
//! Everything here works on naive local times: the caller expands in the event's own
//! time zone and converts each occurrence to UTC afterwards, which is what keeps a weekly
//! 09:00 meeting at 09:00 across a DST change. As in sabre/vobject (Nextcloud) and
//! Google, DTSTART is always the first occurrence and counts towards COUNT.

use chrono::{Datelike, Duration, NaiveDate, NaiveDateTime, NaiveTime, Timelike, Weekday};
use std::collections::VecDeque;

use crate::{Error, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Freq {
    Secondly,
    Minutely,
    Hourly,
    Daily,
    Weekly,
    Monthly,
    Yearly,
}

impl Freq {
    fn name(self) -> &'static str {
        match self {
            Freq::Secondly => "SECONDLY",
            Freq::Minutely => "MINUTELY",
            Freq::Hourly => "HOURLY",
            Freq::Daily => "DAILY",
            Freq::Weekly => "WEEKLY",
            Freq::Monthly => "MONTHLY",
            Freq::Yearly => "YEARLY",
        }
    }
}

/// UNTIL as written: a date, a floating (local) time or a UTC time.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Until {
    Date(NaiveDate),
    Floating(NaiveDateTime),
    /// The UTC wall time (a `Z` value).
    Utc(NaiveDateTime),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Rule {
    pub freq: Freq,
    pub interval: u32,
    pub count: Option<u32>,
    pub until: Option<Until>,
    pub by_second: Vec<u32>,
    pub by_minute: Vec<u32>,
    pub by_hour: Vec<u32>,
    /// (ordinal, weekday); ordinal 0 = every such weekday.
    pub by_day: Vec<(i32, Weekday)>,
    pub by_month_day: Vec<i32>,
    pub by_year_day: Vec<i32>,
    pub by_week_no: Vec<i32>,
    pub by_month: Vec<u32>,
    pub by_set_pos: Vec<i32>,
    pub wkst: Weekday,
}

pub fn weekday_code(w: Weekday) -> &'static str {
    match w {
        Weekday::Mon => "MO",
        Weekday::Tue => "TU",
        Weekday::Wed => "WE",
        Weekday::Thu => "TH",
        Weekday::Fri => "FR",
        Weekday::Sat => "SA",
        Weekday::Sun => "SU",
    }
}

pub fn parse_weekday(s: &str) -> Option<Weekday> {
    Some(match s.to_ascii_uppercase().as_str() {
        "MO" => Weekday::Mon,
        "TU" => Weekday::Tue,
        "WE" => Weekday::Wed,
        "TH" => Weekday::Thu,
        "FR" => Weekday::Fri,
        "SA" => Weekday::Sat,
        "SU" => Weekday::Sun,
        _ => return None,
    })
}

/// Parse an iCalendar date or date-time value ("20261022", "20261022T090000",
/// "20261022T080000Z"). Returns the wall time, whether it was a date, and whether it was
/// UTC.
pub fn parse_ical_datetime(v: &str) -> Option<(NaiveDateTime, bool, bool)> {
    let v = v.trim();
    if !v.is_ascii() {
        return None;
    }
    let (body, utc) = match v.strip_suffix('Z').or_else(|| v.strip_suffix('z')) {
        Some(b) => (b, true),
        None => (v, false),
    };
    let num = |s: &str| -> Option<u32> {
        if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        s.parse().ok()
    };
    let date_part = body.get(..8)?;
    let y = num(date_part.get(..4)?)? as i32;
    let m = num(date_part.get(4..6)?)?;
    let d = num(date_part.get(6..8)?)?;
    let date = NaiveDate::from_ymd_opt(y, m, d)?;
    if body.len() == 8 {
        return Some((date.and_time(NaiveTime::MIN), true, false));
    }
    let t = body.get(8..)?;
    let t = t.strip_prefix('T').or_else(|| t.strip_prefix('t'))?;
    if t.len() < 4 {
        return None;
    }
    let h = num(t.get(..2)?)?;
    let mi = num(t.get(2..4)?)?;
    let s = if t.len() >= 6 { num(t.get(4..6)?)? } else { 0 };
    // Leap seconds (60) are clamped.
    let time = NaiveTime::from_hms_opt(h, mi, s.min(59))?;
    Some((date.and_time(time), false, utc))
}

fn parse_list<T: std::str::FromStr>(v: &str, ok: impl Fn(&T) -> bool) -> Result<Vec<T>> {
    let mut out = Vec::new();
    for part in v.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let n: T = part.parse().map_err(|_| Error::Invalid(format!("bad RRULE value {part:?}")))?;
        if !ok(&n) {
            return Err(Error::Invalid(format!("RRULE value out of range: {part}")));
        }
        out.push(n);
    }
    Ok(out)
}

impl Rule {
    pub fn parse(text: &str) -> Result<Rule> {
        let mut rule = Rule {
            freq: Freq::Daily,
            interval: 1,
            count: None,
            until: None,
            by_second: vec![],
            by_minute: vec![],
            by_hour: vec![],
            by_day: vec![],
            by_month_day: vec![],
            by_year_day: vec![],
            by_week_no: vec![],
            by_month: vec![],
            by_set_pos: vec![],
            wkst: Weekday::Mon,
        };
        let mut freq = None;
        let text = text.trim();
        let text = text.strip_prefix("RRULE:").unwrap_or(text);
        for part in text.split(';').map(str::trim).filter(|s| !s.is_empty()) {
            let (k, v) = part.split_once('=').ok_or_else(|| Error::Invalid(format!("bad RRULE part {part:?}")))?;
            let v = v.trim();
            match k.trim().to_ascii_uppercase().as_str() {
                "FREQ" => {
                    freq = Some(match v.to_ascii_uppercase().as_str() {
                        "SECONDLY" => Freq::Secondly,
                        "MINUTELY" => Freq::Minutely,
                        "HOURLY" => Freq::Hourly,
                        "DAILY" => Freq::Daily,
                        "WEEKLY" => Freq::Weekly,
                        "MONTHLY" => Freq::Monthly,
                        "YEARLY" => Freq::Yearly,
                        other => return Err(Error::Invalid(format!("unknown FREQ {other}"))),
                    })
                }
                "INTERVAL" => {
                    let n: u32 = v.parse().map_err(|_| Error::Invalid(format!("bad INTERVAL {v}")))?;
                    rule.interval = n.max(1);
                }
                "COUNT" => rule.count = Some(v.parse().map_err(|_| Error::Invalid(format!("bad COUNT {v}")))?),
                "UNTIL" => {
                    let (dt, is_date, utc) = parse_ical_datetime(v).ok_or_else(|| Error::Invalid(format!("bad UNTIL {v}")))?;
                    rule.until = Some(if is_date {
                        Until::Date(dt.date())
                    } else if utc {
                        Until::Utc(dt)
                    } else {
                        Until::Floating(dt)
                    });
                }
                "BYSECOND" => rule.by_second = parse_list(v, |n: &u32| *n <= 60)?,
                "BYMINUTE" => rule.by_minute = parse_list(v, |n: &u32| *n <= 59)?,
                "BYHOUR" => rule.by_hour = parse_list(v, |n: &u32| *n <= 23)?,
                "BYMONTHDAY" => rule.by_month_day = parse_list(v, |n: &i32| *n != 0 && n.abs() <= 31)?,
                "BYYEARDAY" => rule.by_year_day = parse_list(v, |n: &i32| *n != 0 && n.abs() <= 366)?,
                "BYWEEKNO" => rule.by_week_no = parse_list(v, |n: &i32| *n != 0 && n.abs() <= 53)?,
                "BYMONTH" => rule.by_month = parse_list(v, |n: &u32| (1..=12).contains(n))?,
                "BYSETPOS" => rule.by_set_pos = parse_list(v, |n: &i32| *n != 0 && n.abs() <= 366)?,
                "BYDAY" => {
                    for tok in v.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                        if !tok.is_ascii() || tok.len() < 2 {
                            return Err(Error::Invalid(format!("bad BYDAY {tok}")));
                        }
                        let (num, day) = tok.split_at(tok.len() - 2);
                        let wd = parse_weekday(day).ok_or_else(|| Error::Invalid(format!("bad BYDAY {tok}")))?;
                        let n: i32 = match num.trim() {
                            "" => 0,
                            s => s.trim_start_matches('+').parse().map_err(|_| Error::Invalid(format!("bad BYDAY {tok}")))?,
                        };
                        if n.abs() > 53 || (n == 0 && !num.trim().is_empty()) {
                            return Err(Error::Invalid(format!("bad BYDAY {tok}")));
                        }
                        rule.by_day.push((n, wd));
                    }
                }
                "WKST" => rule.wkst = parse_weekday(v).ok_or_else(|| Error::Invalid(format!("bad WKST {v}")))?,
                "RSCALE" if !v.eq_ignore_ascii_case("GREGORIAN") => {
                    return Err(Error::Invalid(format!("unsupported RSCALE {v}")));
                }
                _ => {} // SKIP and X- parts don't change the Gregorian expansion we do.
            }
        }
        rule.freq = freq.ok_or_else(|| Error::Invalid("RRULE without FREQ".into()))?;
        fn dedup<T: PartialEq>(v: &mut Vec<T>) {
            let mut out: Vec<T> = Vec::with_capacity(v.len());
            for x in v.drain(..) {
                if !out.contains(&x) {
                    out.push(x);
                }
            }
            *v = out;
        }
        dedup(&mut rule.by_second);
        dedup(&mut rule.by_minute);
        dedup(&mut rule.by_hour);
        dedup(&mut rule.by_day);
        dedup(&mut rule.by_month_day);
        dedup(&mut rule.by_year_day);
        dedup(&mut rule.by_week_no);
        dedup(&mut rule.by_month);
        dedup(&mut rule.by_set_pos);
        let worst = rule.worst_case_candidates();
        if worst > MAX_CANDIDATES {
            return Err(Error::Invalid(format!("RRULE could produce {worst} times per period; at most {MAX_CANDIDATES} are supported")));
        }
        Ok(rule)
    }

    /// The most date-times one period of this rule could produce (days in the period
    /// times the BYHOUR x BYMINUTE x BYSECOND combinations).
    fn worst_case_candidates(&self) -> u64 {
        let days: u64 = match self.freq {
            Freq::Yearly => 366,
            Freq::Monthly => 31,
            Freq::Weekly => 7,
            _ => 1,
        };
        let days = if self.by_year_day.is_empty() { days } else { days.min(self.by_year_day.len() as u64) };
        let n = |v: usize| (v as u64).max(1);
        let times = match self.freq {
            Freq::Secondly => 1,
            Freq::Minutely => n(self.by_second.len()),
            Freq::Hourly => n(self.by_minute.len()) * n(self.by_second.len()),
            _ => n(self.by_hour.len()) * n(self.by_minute.len()) * n(self.by_second.len()),
        };
        days * times
    }

    /// Canonical text (without the "RRULE:" prefix).
    pub fn to_ical(&self) -> String {
        let mut parts = vec![format!("FREQ={}", self.freq.name())];
        if self.interval > 1 {
            parts.push(format!("INTERVAL={}", self.interval));
        }
        if let Some(c) = self.count {
            parts.push(format!("COUNT={c}"));
        }
        match self.until {
            Some(Until::Date(d)) => parts.push(format!("UNTIL={}", d.format("%Y%m%d"))),
            Some(Until::Floating(t)) => parts.push(format!("UNTIL={}", t.format("%Y%m%dT%H%M%S"))),
            Some(Until::Utc(t)) => parts.push(format!("UNTIL={}", t.format("%Y%m%dT%H%M%SZ"))),
            None => {}
        }
        let join = |v: &[i32]| v.iter().map(|n| n.to_string()).collect::<Vec<_>>().join(",");
        let joinu = |v: &[u32]| v.iter().map(|n| n.to_string()).collect::<Vec<_>>().join(",");
        if !self.by_month.is_empty() {
            parts.push(format!("BYMONTH={}", joinu(&self.by_month)));
        }
        if !self.by_week_no.is_empty() {
            parts.push(format!("BYWEEKNO={}", join(&self.by_week_no)));
        }
        if !self.by_year_day.is_empty() {
            parts.push(format!("BYYEARDAY={}", join(&self.by_year_day)));
        }
        if !self.by_month_day.is_empty() {
            parts.push(format!("BYMONTHDAY={}", join(&self.by_month_day)));
        }
        if !self.by_day.is_empty() {
            let days: Vec<String> = self
                .by_day
                .iter()
                .map(|(n, w)| if *n == 0 { weekday_code(*w).to_string() } else { format!("{n}{}", weekday_code(*w)) })
                .collect();
            parts.push(format!("BYDAY={}", days.join(",")));
        }
        if !self.by_hour.is_empty() {
            parts.push(format!("BYHOUR={}", joinu(&self.by_hour)));
        }
        if !self.by_minute.is_empty() {
            parts.push(format!("BYMINUTE={}", joinu(&self.by_minute)));
        }
        if !self.by_second.is_empty() {
            parts.push(format!("BYSECOND={}", joinu(&self.by_second)));
        }
        if !self.by_set_pos.is_empty() {
            parts.push(format!("BYSETPOS={}", join(&self.by_set_pos)));
        }
        if self.wkst != Weekday::Mon {
            parts.push(format!("WKST={}", weekday_code(self.wkst)));
        }
        parts.join(";")
    }

    /// The rule with RFC 5545's implied parts filled in from DTSTART (a yearly rule with
    /// no BYxxx repeats on DTSTART's month and day, and so on), plus the month of a
    /// yearly BYMONTHDAY rule as Nextcloud reads it (see below).
    fn with_defaults(&self, dtstart: NaiveDateTime) -> Rule {
        let mut r = self.clone();
        if r.by_week_no.is_empty() && r.by_year_day.is_empty() && r.by_month_day.is_empty() && r.by_day.is_empty() {
            match r.freq {
                Freq::Yearly => {
                    if r.by_month.is_empty() {
                        r.by_month = vec![dtstart.month()];
                    }
                    r.by_month_day = vec![dtstart.day() as i32];
                }
                Freq::Monthly => r.by_month_day = vec![dtstart.day() as i32],
                Freq::Weekly => r.by_day = vec![(0, dtstart.weekday())],
                _ => {}
            }
        }
        // YEARLY with BYMONTHDAY alone is strictly that day of every month, but Samsung
        // Calendar writes its yearly events that way and means once a year. sabre/vobject
        // (Nextcloud) and the phone repeat them yearly in DTSTART's month, so we do too.
        // With BYDAY the rule is a search of the whole year (Friday the 13ths), so it's
        // left alone.
        if r.freq == Freq::Yearly
            && !r.by_month_day.is_empty()
            && r.by_month.is_empty()
            && r.by_week_no.is_empty()
            && r.by_year_day.is_empty()
            && r.by_day.is_empty()
        {
            r.by_month = vec![dtstart.month()];
        }
        if r.freq > Freq::Hourly && r.by_hour.is_empty() {
            r.by_hour = vec![dtstart.hour()];
        }
        if r.freq > Freq::Minutely && r.by_minute.is_empty() {
            r.by_minute = vec![dtstart.minute()];
        }
        if r.freq > Freq::Secondly && r.by_second.is_empty() {
            r.by_second = vec![dtstart.second()];
        }
        r.by_hour.sort_unstable();
        r.by_hour.dedup();
        r.by_minute.sort_unstable();
        r.by_minute.dedup();
        r.by_second.sort_unstable();
        r.by_second.dedup();
        r
    }
}

fn days_in_month(y: i32, m: u32) -> u32 {
    let (ny, nm) = if m == 12 { (y + 1, 1) } else { (y, m + 1) };
    match (NaiveDate::from_ymd_opt(ny, nm, 1), NaiveDate::from_ymd_opt(y, m, 1)) {
        (Some(a), Some(b)) => (a - b).num_days() as u32,
        _ => 30,
    }
}

fn days_in_year(y: i32) -> u32 {
    if NaiveDate::from_ymd_opt(y, 2, 29).is_some() {
        366
    } else {
        365
    }
}

fn week_start(d: NaiveDate, wkst: Weekday) -> NaiveDate {
    let back = (d.weekday().num_days_from_monday() + 7 - wkst.num_days_from_monday()) % 7;
    d - Duration::days(back as i64)
}

/// Start of week 1 of `y`: the first week (starting on `wkst`) with at least four days
/// in the year.
fn week_one(y: i32, wkst: Weekday) -> Option<NaiveDate> {
    let jan1 = NaiveDate::from_ymd_opt(y, 1, 1)?;
    let ws = week_start(jan1, wkst);
    let days_in_y = 7 - (jan1 - ws).num_days();
    Some(if days_in_y >= 4 { ws } else { ws + Duration::days(7) })
}

/// (week number, number of weeks in that week-numbering year).
fn week_number(d: NaiveDate, wkst: Weekday) -> Option<(i32, i32)> {
    let y = d.year();
    let mut wy = y;
    let w1 = week_one(y, wkst)?;
    if d < w1 {
        wy = y - 1;
    } else if d >= week_one(y + 1, wkst)? {
        wy = y + 1;
    }
    let start = week_one(wy, wkst)?;
    let next = week_one(wy + 1, wkst)?;
    let n = (d - start).num_days() / 7 + 1;
    let total = (next - start).num_days() / 7;
    Some((n as i32, total as i32))
}

/// Ascending occurrences of a rule from DTSTART (always included first).
pub struct RuleIter<'a> {
    rule: Rule,
    dtstart: NaiveDateTime,
    to_utc: &'a dyn Fn(NaiveDateTime) -> i64,
    period: i64,
    buf: VecDeque<NaiveDateTime>,
    emitted: u32,
    started: bool,
    done: bool,
    empty_days: i64,
}

/// Give up on a rule that matches nothing after this many days of periods (covers the
/// 28-year cycles of rules like "Friday 29 February").
const MAX_EMPTY_DAYS: i64 = 366 * 400;

/// The most date-times one period may produce; rules that could produce more are
/// refused by `Rule::parse` (a hostile invitation could otherwise allocate millions).
pub const MAX_CANDIDATES: u64 = 10_000;

/// No rule is followed further than this many years past DTSTART.
const MAX_YEARS: i32 = 1000;

impl<'a> RuleIter<'a> {
    /// `to_utc` converts a wall time to Unix seconds; it is used only for a UTC UNTIL.
    pub fn new(rule: &Rule, dtstart: NaiveDateTime, to_utc: &'a dyn Fn(NaiveDateTime) -> i64) -> RuleIter<'a> {
        RuleIter {
            rule: rule.with_defaults(dtstart),
            dtstart,
            to_utc,
            period: 0,
            buf: VecDeque::new(),
            emitted: 0,
            started: false,
            done: false,
            empty_days: 0,
        }
    }

    /// Jump close to `t` without generating the occurrences before it. Only possible
    /// without COUNT (which needs every earlier occurrence counted); otherwise a no-op.
    /// Occurrences slightly before `t` may still be returned.
    pub fn skip_to(&mut self, t: NaiveDateTime) {
        if self.rule.count.is_some() || t <= self.dtstart || self.period != 0 {
            return;
        }
        let s = self.dtstart;
        let units: i64 = match self.rule.freq {
            Freq::Yearly => (t.year() - s.year()) as i64,
            Freq::Monthly => (t.year() as i64 * 12 + t.month0() as i64) - (s.year() as i64 * 12 + s.month0() as i64),
            Freq::Weekly => (week_start(t.date(), self.rule.wkst) - week_start(s.date(), self.rule.wkst)).num_days() / 7,
            Freq::Daily => (t.date() - s.date()).num_days(),
            Freq::Hourly => (t - s).num_hours(),
            Freq::Minutely => (t - s).num_minutes(),
            Freq::Secondly => (t - s).num_seconds(),
        };
        let k = units / self.rule.interval as i64 - 1;
        if k > 0 {
            self.period = k;
            self.started = true;
        }
    }

    fn past_until(&self, t: NaiveDateTime) -> bool {
        match self.rule.until {
            None => false,
            Some(Until::Date(d)) => t.date() > d,
            Some(Until::Floating(u)) => t > u,
            Some(Until::Utc(u)) => (self.to_utc)(t) > u.and_utc().timestamp(),
        }
    }

    fn day_matches(&self, d: NaiveDate) -> bool {
        let r = &self.rule;
        if !r.by_month.is_empty() && !r.by_month.contains(&d.month()) {
            return false;
        }
        if !r.by_week_no.is_empty() {
            let Some((n, total)) = week_number(d, r.wkst) else { return false };
            if !r.by_week_no.iter().any(|&w| w == n || (w < 0 && total + w + 1 == n)) {
                return false;
            }
        }
        if !r.by_year_day.is_empty() {
            let diy = days_in_year(d.year()) as i32;
            let o = d.ordinal() as i32;
            if !r.by_year_day.iter().any(|&n| n == o || (n < 0 && diy + n + 1 == o)) {
                return false;
            }
        }
        if !r.by_month_day.is_empty() {
            let dim = days_in_month(d.year(), d.month()) as i32;
            let day = d.day() as i32;
            if !r.by_month_day.iter().any(|&n| n == day || (n < 0 && dim + n + 1 == day)) {
                return false;
            }
        }
        if !r.by_day.is_empty() {
            let wd = d.weekday();
            let by_month_scope = r.freq == Freq::Monthly || (r.freq == Freq::Yearly && !r.by_month.is_empty());
            let by_year_scope = r.freq == Freq::Yearly && r.by_month.is_empty();
            let ok = r.by_day.iter().any(|&(n, w)| {
                if w != wd {
                    return false;
                }
                if n == 0 || !(by_month_scope || by_year_scope) {
                    return true;
                }
                let (pos, len) = if by_month_scope {
                    (d.day() as i32, days_in_month(d.year(), d.month()) as i32)
                } else {
                    (d.ordinal() as i32, days_in_year(d.year()) as i32)
                };
                let first = (pos - 1) / 7 + 1;
                let last = (len - pos) / 7 + 1;
                n == first || n == -last
            });
            if !ok {
                return false;
            }
        }
        true
    }

    /// Fill the buffer from the next period. Returns false when iteration must stop.
    fn fill(&mut self) -> bool {
        let r = &self.rule;
        let step = self.period.saturating_mul(r.interval as i64);
        self.period += 1;
        let s = self.dtstart;
        // The days of this period and, for sub-daily rules, the single time slot.
        let (days, slot): (Vec<NaiveDate>, Option<NaiveDateTime>) = match r.freq {
            Freq::Yearly => {
                let y = s.year() as i64 + step;
                if !(1..=9999).contains(&y) {
                    return false;
                }
                let y = y as i32;
                let Some(first) = NaiveDate::from_ymd_opt(y, 1, 1) else { return false };
                (first.iter_days().take(days_in_year(y) as usize).collect(), None)
            }
            Freq::Monthly => {
                let idx = s.year() as i64 * 12 + s.month0() as i64 + step;
                let y = idx.div_euclid(12);
                if !(1..=9999).contains(&y) {
                    return false;
                }
                let (y, m) = (y as i32, idx.rem_euclid(12) as u32 + 1);
                let Some(first) = NaiveDate::from_ymd_opt(y, m, 1) else { return false };
                (first.iter_days().take(days_in_month(y, m) as usize).collect(), None)
            }
            Freq::Weekly => {
                let Some(off) = step.checked_mul(7).and_then(Duration::try_days) else { return false };
                let Some(ws) = week_start(s.date(), r.wkst).checked_add_signed(off) else { return false };
                if ws.year() > 9999 {
                    return false;
                }
                (ws.iter_days().take(7).collect(), None)
            }
            Freq::Daily => {
                let Some(d) = Duration::try_days(step).and_then(|o| s.date().checked_add_signed(o)) else { return false };
                if d.year() > 9999 {
                    return false;
                }
                (vec![d], None)
            }
            Freq::Hourly | Freq::Minutely | Freq::Secondly => {
                let base = match r.freq {
                    Freq::Hourly => s.with_minute(0).and_then(|t| t.with_second(0)),
                    Freq::Minutely => s.with_second(0),
                    _ => Some(s),
                };
                let unit = match r.freq {
                    Freq::Hourly => Duration::try_hours(step),
                    Freq::Minutely => Duration::try_minutes(step),
                    _ => Duration::try_seconds(step),
                };
                let Some(t) = base.zip(unit).and_then(|(b, u)| b.checked_add_signed(u)) else { return false };
                if t.year() > 9999 {
                    return false;
                }
                (vec![t.date()], Some(t))
            }
        };

        if days.first().map(|d| d.year() > s.year().saturating_add(MAX_YEARS)).unwrap_or(true) {
            return false;
        }
        let matching: Vec<NaiveDate> = days.iter().copied().filter(|d| self.day_matches(*d)).collect();
        let r = &self.rule;
        if (matching.len() as u64) * (r.by_hour.len().max(1) * r.by_minute.len().max(1) * r.by_second.len().max(1)) as u64 > MAX_CANDIDATES {
            return false;
        }
        let mut cands: Vec<NaiveDateTime> = Vec::new();
        match slot {
            None => {
                for d in &matching {
                    for &h in &r.by_hour {
                        for &mi in &r.by_minute {
                            for &sec in &r.by_second {
                                if let Some(t) = NaiveTime::from_hms_opt(h, mi, sec.min(59)) {
                                    cands.push(d.and_time(t));
                                }
                            }
                        }
                    }
                }
            }
            Some(t) if !matching.is_empty() => {
                let hour_ok = r.by_hour.is_empty() || r.by_hour.contains(&t.hour());
                let min_ok = r.freq > Freq::Minutely || r.by_minute.is_empty() || r.by_minute.contains(&t.minute());
                let sec_ok = r.freq > Freq::Secondly || r.by_second.is_empty() || r.by_second.contains(&t.second());
                if hour_ok && min_ok && sec_ok {
                    let minutes: Vec<u32> = if r.freq == Freq::Hourly { r.by_minute.clone() } else { vec![t.minute()] };
                    let seconds: Vec<u32> = if r.freq > Freq::Secondly { r.by_second.clone() } else { vec![t.second()] };
                    for &mi in &minutes {
                        for &sec in &seconds {
                            if let Some(tt) = NaiveTime::from_hms_opt(t.hour(), mi, sec.min(59)) {
                                cands.push(t.date().and_time(tt));
                            }
                        }
                    }
                }
            }
            Some(_) => {
                // The whole day is excluded: jump to the first slot of the next day.
                let t = slot.expect("matched Some");
                let next_day = t.date().succ_opt().map(|d| d.and_time(NaiveTime::MIN));
                if let Some(nd) = next_day {
                    let unit_secs: i64 = match r.freq {
                        Freq::Hourly => 3600,
                        Freq::Minutely => 60,
                        _ => 1,
                    } * r.interval as i64;
                    let gap = (nd - t).num_seconds();
                    let skip = (gap + unit_secs - 1) / unit_secs - 1;
                    if skip > 0 {
                        self.period += skip;
                    }
                }
            }
        }
        cands.sort_unstable();
        cands.dedup();
        if !r.by_set_pos.is_empty() && !cands.is_empty() {
            let len = cands.len() as i32;
            let mut picked: Vec<NaiveDateTime> = r
                .by_set_pos
                .iter()
                .filter_map(|&p| {
                    let i = if p > 0 { p - 1 } else { len + p };
                    (0..len).contains(&i).then(|| cands[i as usize])
                })
                .collect();
            picked.sort_unstable();
            picked.dedup();
            cands = picked;
        }
        let span_days = match self.rule.freq {
            Freq::Yearly => 365,
            Freq::Monthly => 30,
            Freq::Weekly => 7,
            _ => 1,
        } * self.rule.interval as i64;
        let dtstart = self.dtstart;
        let before = self.buf.len();
        self.buf.extend(cands.into_iter().filter(|c| *c > dtstart));
        if self.buf.len() == before {
            self.empty_days += span_days.max(1);
            if self.empty_days > MAX_EMPTY_DAYS {
                return false;
            }
        } else {
            self.empty_days = 0;
        }
        true
    }
}

impl Iterator for RuleIter<'_> {
    type Item = NaiveDateTime;

    fn next(&mut self) -> Option<NaiveDateTime> {
        if self.done {
            return None;
        }
        if !self.started {
            self.started = true;
            self.emitted = 1;
            return Some(self.dtstart);
        }
        loop {
            if let Some(n) = self.rule.count {
                if self.emitted >= n {
                    self.done = true;
                    return None;
                }
            }
            if let Some(c) = self.buf.pop_front() {
                if self.past_until(c) {
                    self.done = true;
                    return None;
                }
                self.emitted += 1;
                return Some(c);
            }
            if !self.fill() {
                self.done = true;
                return None;
            }
        }
    }
}

/// The first occurrence strictly after `after`, or None when the rule has ended.
pub fn next_after(rule: &Rule, dtstart: NaiveDateTime, after: NaiveDateTime, to_utc: &dyn Fn(NaiveDateTime) -> i64) -> Option<NaiveDateTime> {
    let mut it = RuleIter::new(rule, dtstart, to_utc);
    it.skip_to(after);
    it.find(|t| *t > after)
}

#[cfg(test)]
pub(crate) fn tests_rng(seed: u64) -> impl FnMut() -> u64 {
    let mut s = seed.max(1);
    move || {
        s ^= s << 13;
        s ^= s >> 7;
        s ^= s << 17;
        s
    }
}

#[cfg(test)]
mod tests;
