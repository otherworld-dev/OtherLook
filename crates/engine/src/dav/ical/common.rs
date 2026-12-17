//! Helpers shared by events, tasks and invitations.

use super::lines::{escape, Component, Node, Prop};
use super::tz;
use crate::dav::vcard::PRODID;
use crate::dav_model::{Attendee, AttendeeStatus, Reminder};

/// The VCALENDAR (or the root, for bare components).
pub(crate) fn calendar(root: &Component) -> &Component {
    root.comp("VCALENDAR").unwrap_or(root)
}

pub(crate) fn calendar_mut(root: &mut Component) -> &mut Component {
    match root.nodes.iter().position(|n| matches!(n, Node::Comp(c) if c.is("VCALENDAR"))) {
        Some(i) => match &mut root.nodes[i] {
            Node::Comp(c) => c,
            Node::Prop(_) => unreachable!(),
        },
        None => root,
    }
}

/// A copy of just the calendar's VTIMEZONEs, for resolving TZIDs while editing.
pub(crate) fn tz_only(cal: &Component) -> Component {
    let mut c = Component::new("VCALENDAR");
    for vtz in cal.comps().filter(|c| c.is("VTIMEZONE")) {
        c.push_comp(vtz.clone());
    }
    c
}

pub(crate) fn new_calendar() -> Component {
    let mut cal = Component::new("VCALENDAR");
    cal.insert_prop(Prop::new("VERSION", "2.0"));
    cal.insert_prop(Prop::new("PRODID", PRODID));
    cal.insert_prop(Prop::new("CALSCALE", "GREGORIAN"));
    cal
}

/// Set a text property when its (unescaped) value changed; an empty value removes it.
pub(crate) fn set_text(c: &mut Component, name: &str, old: &str, new: &str) {
    if old.trim_end() == new.trim_end() {
        return;
    }
    let v = new.trim_end();
    if v.trim().is_empty() {
        c.remove_all(name);
    } else {
        c.set(name, &escape(v));
    }
}

/// Marks a component changed: LAST-MODIFIED to now and, when the user owns the revision
/// (`owner`, see [`owns_sequence`]), DTSTAMP to now and SEQUENCE up by one. A meeting
/// someone else organises keeps their DTSTAMP and SEQUENCE: those say which of the
/// organiser's updates this is, and a local change mustn't make a later update look old.
pub(crate) fn bump(c: &mut Component, owner: bool) {
    let now = tz::now_stamp();
    c.set("LAST-MODIFIED", &now);
    if !owner && c.prop("DTSTAMP").is_none() {
        // Required in a VEVENT / VTODO.
        c.set("DTSTAMP", &now);
    }
    if owner {
        let seq = c.value("SEQUENCE").and_then(|s| s.trim().parse::<i64>().ok()).unwrap_or(0);
        c.set("DTSTAMP", &now);
        c.set("SEQUENCE", &(seq.max(0) + 1).to_string());
    }
}

/// True when the user may revise a component's SEQUENCE: it has no ORGANIZER (nor has
/// `master`, for an override that doesn't repeat it), or the organiser is one of `me`.
pub(crate) fn owns_sequence(c: &Component, master: Option<&Component>, me: &[String]) -> bool {
    match c.prop("ORGANIZER").or_else(|| master.and_then(|m| m.prop("ORGANIZER"))) {
        None => true,
        Some(p) => {
            let email = email_of(p);
            !email.is_empty() && me.iter().any(|m| m.trim().eq_ignore_ascii_case(&email))
        }
    }
}

/// RFC 5545 DURATION in seconds ("-PT15M", "P1D", "P1W", "PT1H30M").
pub(crate) fn parse_duration(s: &str) -> Option<i64> {
    let s = s.trim();
    let (neg, s) = match s.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, s.strip_prefix('+').unwrap_or(s)),
    };
    let s = s.strip_prefix('P').or_else(|| s.strip_prefix('p'))?;
    let mut total: i64 = 0;
    let mut num = String::new();
    let mut in_time = false;
    let mut any = false;
    for ch in s.chars() {
        match ch.to_ascii_uppercase() {
            'T' => in_time = true,
            '0'..='9' => num.push(ch),
            u @ ('W' | 'D' | 'H' | 'M' | 'S') => {
                let n: i64 = num.parse().ok()?;
                num.clear();
                let mult = match (u, in_time) {
                    ('W', _) => 7 * 86_400,
                    ('D', _) => 86_400,
                    ('H', true) => 3600,
                    ('M', true) => 60,
                    ('S', true) => 1,
                    _ => return None,
                };
                total = total.checked_add(n.checked_mul(mult)?)?;
                any = true;
            }
            _ => return None,
        }
    }
    if !num.is_empty() || !any {
        return None;
    }
    Some(if neg { -total } else { total })
}

fn format_trigger(minutes: i32) -> String {
    let sign = if minutes > 0 { "-" } else { "" };
    let m = minutes.unsigned_abs();
    if m == 0 {
        "PT0S".into()
    } else if m.is_multiple_of(1440) {
        format!("{sign}P{}D", m / 1440)
    } else if m.is_multiple_of(60) {
        format!("{sign}PT{}H", m / 60)
    } else {
        format!("{sign}PT{m}M")
    }
}

/// VALARMs OtherLook can show as "minutes before start": display or sound alarms with a
/// trigger relative to the start. (node index, minutes before).
pub(crate) fn read_reminders(c: &Component) -> Vec<(usize, i32)> {
    c.nodes
        .iter()
        .enumerate()
        .filter_map(|(i, n)| {
            let Node::Comp(a) = n else { return None };
            if !a.is("VALARM") {
                return None;
            }
            let action = a.value("ACTION").map(|s| s.trim().to_ascii_uppercase()).unwrap_or_else(|| "DISPLAY".into());
            if action != "DISPLAY" && action != "AUDIO" {
                return None;
            }
            let trig = a.prop("TRIGGER")?;
            if trig.param("VALUE").map(|v| v.eq_ignore_ascii_case("DATE-TIME")).unwrap_or(false) || trig.param("RELATED").map(|v| v.eq_ignore_ascii_case("END")).unwrap_or(false) {
                return None;
            }
            let secs = parse_duration(trig.value())?;
            let minutes = i32::try_from(-secs / 60).ok()?;
            Some((i, minutes))
        })
        .collect()
}

/// Make the mappable VALARMs match `new` (minutes before start): alarms whose minutes
/// are still wanted stay as they are, others go, new ones are added. Alarms OtherLook
/// can't show (e-mail, absolute, relative to the end) are never touched.
pub(crate) fn write_reminders(c: &mut Component, old: &[i32], new: &[i32]) {
    let mut a: Vec<i32> = old.to_vec();
    let mut b: Vec<i32> = new.to_vec();
    a.sort_unstable();
    b.sort_unstable();
    if a == b {
        return;
    }
    let mut wanted: Vec<i32> = new.to_vec();
    let mut doomed: Vec<usize> = Vec::new();
    for (i, m) in read_reminders(c) {
        match wanted.iter().position(|w| *w == m) {
            Some(k) => {
                wanted.remove(k);
            }
            None => doomed.push(i),
        }
    }
    for i in doomed.into_iter().rev() {
        c.nodes.remove(i);
    }
    for m in wanted {
        let mut alarm = Component::new("VALARM");
        alarm.insert_prop(Prop::new("ACTION", "DISPLAY"));
        alarm.insert_prop(Prop::new("DESCRIPTION", "Reminder"));
        alarm.insert_prop(Prop::new("TRIGGER", &format_trigger(m)));
        c.push_comp(alarm);
    }
}

/// The VALARMs `read_reminders` leaves out that OtherLook can still show: display or sound
/// alarms at a set time (TRIGGER;VALUE=DATE-TIME), and e-mail alarms relative to the start
/// or at a set time. (node index, reminder). Alarms relative to the end, PROCEDURE ones and
/// anything unreadable aren't mapped, so they're never touched.
pub(crate) fn read_extra_reminders(c: &Component, tzs: &tz::Tzs) -> Vec<(usize, Reminder)> {
    c.nodes
        .iter()
        .enumerate()
        .filter_map(|(i, n)| {
            let Node::Comp(a) = n else { return None };
            if !a.is("VALARM") {
                return None;
            }
            let action = a.value("ACTION").map(|s| s.trim().to_ascii_uppercase()).unwrap_or_else(|| "DISPLAY".into());
            let kind = match action.as_str() {
                "DISPLAY" | "AUDIO" => "display",
                "EMAIL" => "email",
                _ => return None,
            };
            let trig = a.prop("TRIGGER")?;
            if trig.param("VALUE").map(|v| v.eq_ignore_ascii_case("DATE-TIME")).unwrap_or(false) {
                let at = tz::read_dt(trig).filter(|d| !d.is_date()).map(|d| match d.kind {
                    // Required to be UTC; a floating one is read as UTC too.
                    tz::Kind::Zoned(_) => tzs.to_utc(&d),
                    _ => d.naive.and_utc().timestamp(),
                })?;
                return Some((i, Reminder { kind: kind.into(), minutes_before: None, at: Some(at) }));
            }
            if kind != "email" || trig.param("RELATED").map(|v| v.eq_ignore_ascii_case("END")).unwrap_or(false) {
                return None;
            }
            let secs = parse_duration(trig.value())?;
            let minutes = i32::try_from(-secs / 60).ok()?;
            Some((i, Reminder { kind: kind.into(), minutes_before: Some(minutes), at: None }))
        })
        .collect()
}

fn reminder_key(r: &Reminder) -> (String, Option<i32>, Option<i64>) {
    (r.kind.trim().to_ascii_lowercase(), if r.at.is_some() { None } else { r.minutes_before }, r.at)
}

/// Make the alarms `read_extra_reminders` maps match `new`, as `write_reminders` does for
/// the minutes-before ones: kept alarms stay as they are, others go, new ones are added. A
/// new e-mail reminder is refused (it would need an ATTENDEE, which OtherLook never
/// writes); "display" ones without a time belong in `Event::reminders` and are ignored.
pub(crate) fn write_extra_reminders(c: &mut Component, tzs: &tz::Tzs, new: &[Reminder]) -> crate::Result<()> {
    let existing = read_extra_reminders(c, tzs);
    let mut a: Vec<_> = existing.iter().map(|(_, r)| reminder_key(r)).collect();
    let mut b: Vec<_> = new.iter().map(reminder_key).collect();
    a.sort();
    b.sort();
    if a == b {
        return Ok(());
    }
    let mut wanted: Vec<&Reminder> = new.iter().collect();
    let mut doomed: Vec<usize> = Vec::new();
    for (i, r) in &existing {
        match wanted.iter().position(|w| reminder_key(w) == reminder_key(r)) {
            Some(k) => {
                wanted.remove(k);
            }
            None => doomed.push(*i),
        }
    }
    let mut add: Vec<Component> = Vec::new();
    for r in wanted {
        match (r.kind.trim().to_ascii_lowercase().as_str(), r.at) {
            ("email", _) => {
                return Err(crate::Error::Invalid(
                    "OtherLook can't add e-mail reminders; choose a notification instead".into(),
                ))
            }
            ("display", Some(at)) => {
                let mut alarm = Component::new("VALARM");
                alarm.insert_prop(Prop::new("ACTION", "DISPLAY"));
                alarm.insert_prop(Prop::new("DESCRIPTION", "Reminder"));
                alarm.insert_prop(Prop::new("TRIGGER", &tz::utc_stamp(at)).with_params(vec![super::lines::Param {
                    name: "VALUE".into(),
                    values: vec!["DATE-TIME".into()],
                }]));
                add.push(alarm);
            }
            ("display", None) => {}
            (other, _) => return Err(crate::Error::Invalid(format!("unknown kind of reminder \"{other}\""))),
        }
    }
    for i in doomed.into_iter().rev() {
        c.nodes.remove(i);
    }
    for alarm in add {
        c.push_comp(alarm);
    }
    Ok(())
}

/// "busy", "free", "tentative" or "oof".
pub(crate) fn show_as(c: &Component) -> String {
    if let Some(v) = c.value("X-MICROSOFT-CDO-BUSYSTATUS") {
        return match v.trim().to_ascii_uppercase().as_str() {
            "FREE" => "free",
            "TENTATIVE" => "tentative",
            "OOF" => "oof",
            _ => "busy",
        }
        .into();
    }
    if c.value("TRANSP").map(|t| t.trim().eq_ignore_ascii_case("TRANSPARENT")).unwrap_or(false) {
        return "free".into();
    }
    "busy".into()
}

pub(crate) fn write_show_as(c: &mut Component, show: &str) {
    let show = show.trim().to_ascii_lowercase();
    let transp = if show == "free" { "TRANSPARENT" } else { "OPAQUE" };
    if c.prop("TRANSP").is_some() || show == "free" {
        c.set("TRANSP", transp);
    }
    let cdo = match show.as_str() {
        "free" => "FREE",
        "tentative" => "TENTATIVE",
        "oof" => "OOF",
        _ => "BUSY",
    };
    if c.prop("X-MICROSOFT-CDO-BUSYSTATUS").is_some() || show == "tentative" || show == "oof" {
        c.set("X-MICROSOFT-CDO-BUSYSTATUS", cdo);
    }
}

pub(crate) fn email_of(p: &Prop) -> String {
    let v = p.value().trim();
    let v = if v.len() >= 7 && v.get(..7).map(|s| s.eq_ignore_ascii_case("mailto:")).unwrap_or(false) { v.get(7..).unwrap_or("") } else { v };
    v.trim().to_string()
}

pub(crate) fn partstat(s: Option<&str>) -> AttendeeStatus {
    match s.map(|s| s.trim().to_ascii_uppercase()).as_deref() {
        Some("ACCEPTED") => AttendeeStatus::Accepted,
        Some("DECLINED") => AttendeeStatus::Declined,
        Some("TENTATIVE") => AttendeeStatus::Tentative,
        Some("DELEGATED") => AttendeeStatus::Delegated,
        _ => AttendeeStatus::NeedsAction,
    }
}

pub(crate) fn partstat_text(s: AttendeeStatus) -> &'static str {
    match s {
        AttendeeStatus::NeedsAction => "NEEDS-ACTION",
        AttendeeStatus::Accepted => "ACCEPTED",
        AttendeeStatus::Declined => "DECLINED",
        AttendeeStatus::Tentative => "TENTATIVE",
        AttendeeStatus::Delegated => "DELEGATED",
    }
}

fn person(p: &Prop, status: AttendeeStatus) -> Attendee {
    Attendee {
        name: p.param("CN").map(|s| s.trim().to_string()).filter(|s| !s.is_empty()),
        email: email_of(p),
        status,
        role: p.param("ROLE").map(|r| r.trim().to_ascii_uppercase()).unwrap_or_else(|| "REQ-PARTICIPANT".into()),
    }
}

pub(crate) fn attendees(c: &Component) -> Vec<Attendee> {
    c.all("ATTENDEE").map(|p| person(p, partstat(p.param("PARTSTAT")))).filter(|a| !a.email.is_empty()).collect()
}

pub(crate) fn organizer(c: &Component) -> Option<Attendee> {
    c.prop("ORGANIZER").map(|p| {
        let mut a = person(p, AttendeeStatus::Accepted);
        a.role = "CHAIR".into();
        a
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dav_ical_durations() {
        assert_eq!(parse_duration("-PT15M"), Some(-900));
        assert_eq!(parse_duration("P1D"), Some(86_400));
        assert_eq!(parse_duration("P1W"), Some(604_800));
        assert_eq!(parse_duration("PT1H30M"), Some(5400));
        assert_eq!(parse_duration("P1DT2H"), Some(93_600));
        assert_eq!(parse_duration("PT0S"), Some(0));
        for bad in ["", "P", "15M", "PT", "P1H", "PTé", "P99999999999999999999D"] {
            assert_eq!(parse_duration(bad), None, "{bad}");
        }
        assert_eq!(format_trigger(15), "-PT15M");
        assert_eq!(format_trigger(60), "-PT1H");
        assert_eq!(format_trigger(1440), "-P1D");
        assert_eq!(format_trigger(0), "PT0S");
        assert_eq!(format_trigger(-5), "PT5M");
    }
}
