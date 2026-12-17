//! A meeting as its organiser keeps it (RFC 5546 iTIP): the attendee list in the stored
//! event, the METHOD:REQUEST and METHOD:CANCEL messages OtherLook mails from it, and an
//! attendee's METHOD:REPLY recorded in the tracking.
//!
//! The server never schedules anything for these: every write is pushed with
//! `Schedule-Reply: F` and the messages built here go out by mail (RFC 6047).

use std::collections::HashMap;

use super::common::*;
use super::event::{comp, comp_mut, find_components, is_occurrence, occurrence_copy, read_times, rid_of, Times};
use super::lines::{self, Component, Node, Param, Prop};
use super::tz::{self, Tzs};
use crate::dav_model::{Attendee, AttendeeStatus};
use crate::model::Address;
use crate::{Error, Result};

pub const REQ_PARTICIPANT: &str = "REQ-PARTICIPANT";
pub const OPT_PARTICIPANT: &str = "OPT-PARTICIPANT";

/// Why a reply isn't recorded: the meeting isn't one the user organises.
pub const REPLY_NOT_MINE: &str = "This is a response to a meeting you don't organise, so there's no tracking to update.";
/// Why a reply isn't recorded: the email didn't come from the attendee it answers for.
pub const REPLY_SPOOFED: &str =
    "This response wasn't sent from the address of the attendee it answers for, so the tracking wasn't updated.";

/// Why a reply isn't recorded: it answers an earlier version of the meeting (its SEQUENCE
/// is below the stored one), so it may be about a time or place that has since changed.
pub const REPLY_OUTDATED: &str =
    "This response is to an earlier version of the meeting, so the tracking wasn't changed.";

/// Why a reply isn't recorded: a later one from the same attendee is already recorded.
pub const REPLY_SUPERSEDED: &str =
    "A later response from this attendee has already been recorded, so this older one didn't change the tracking.";

/// On an ATTENDEE line of a meeting the user organises: the DTSTAMP of the reply last
/// recorded for that attendee, so an older reply arriving late doesn't undo a newer one.
/// Never goes out in a message.
pub const REPLY_STAMP_PARAM: &str = "X-OTHERLOOK-REPLY-STAMP";

/// RFC 6638 parameters a server adds to its own copy; they never go out in a message.
const SCHEDULE_PARAMS: [&str; 3] = ["SCHEDULE-STATUS", "SCHEDULE-AGENT", "SCHEDULE-FORCE-SEND"];

/// A DTSTAMP (UTC, `20261105T093000Z`) as a time to compare; None if it can't be read.
fn stamp_time(v: &str) -> Option<chrono::NaiveDateTime> {
    chrono::NaiveDateTime::parse_from_str(v.trim().trim_end_matches(['Z', 'z']), "%Y%m%dT%H%M%S").ok()
}

fn same(a: &str, b: &str) -> bool {
    a.trim().eq_ignore_ascii_case(b.trim())
}

fn mailto(email: &str) -> String {
    format!("mailto:{}", email.trim())
}

fn param(name: &str, value: &str) -> Param {
    Param { name: name.into(), values: vec![value.into()] }
}

/// A role as written: optional or required (anything else the organiser chose is required).
fn role_of(a: &Attendee) -> &'static str {
    if a.role.trim().eq_ignore_ascii_case(OPT_PARTICIPANT) {
        OPT_PARTICIPANT
    } else {
        REQ_PARTICIPANT
    }
}

/// A stored meeting, parsed.
struct Parsed {
    root: Component,
}

impl Parsed {
    fn new(raw: &str) -> Result<Parsed> {
        let root = lines::parse(raw)?;
        if find_components(calendar(&root), "VEVENT").is_none() {
            return Err(Error::Invalid("no event in the calendar data".into()));
        }
        Ok(Parsed { root })
    }

    fn cal(&self) -> &Component {
        calendar(&self.root)
    }

    /// (series index, override indices, series times).
    fn layout(&self) -> Result<(usize, Vec<usize>, Times)> {
        let cal = self.cal();
        let (mi, overrides) = find_components(cal, "VEVENT").expect("checked in new");
        let tzcal = tz_only(cal);
        let tzs = Tzs::new(Some(&tzcal));
        let mt = read_times(comp(cal, mi), &tzs).ok_or_else(|| Error::Invalid("event has no start time".into()))?;
        Ok((mi, overrides, mt))
    }

    /// Each VEVENT of the meeting with its occurrence (None for the series), series first.
    fn keyed(&self) -> Result<Vec<(usize, Option<i64>)>> {
        let cal = self.cal();
        let (mi, overrides, mt) = self.layout()?;
        let tzcal = tz_only(cal);
        let tzs = Tzs::new(Some(&tzcal));
        let mut out = vec![(mi, comp(cal, mi).prop("RECURRENCE-ID").and_then(|_| rid_of(comp(cal, mi), &mt, &tzs)))];
        for oi in overrides {
            out.push((oi, rid_of(comp(cal, oi), &mt, &tzs)));
        }
        Ok(out)
    }

    /// The VEVENT for occurrence `rid` (None: the series), if the text has one.
    fn index_of(&self, rid: Option<i64>) -> Result<Option<usize>> {
        let keyed = self.keyed()?;
        Ok(match rid {
            None => Some(keyed[0].0),
            Some(r) => keyed.iter().skip(1).find(|(_, k)| *k == Some(r)).map(|(i, _)| *i),
        })
    }

    fn is_recurring(&self) -> bool {
        let cal = self.cal();
        let (mi, _) = find_components(cal, "VEVENT").expect("checked in new");
        let m = comp(cal, mi);
        m.prop("RRULE").is_some() || m.prop("RDATE").is_some()
    }

    /// The VEVENT for `rid` (None: the series): its override, else the occurrence made from
    /// the series (not stored), else the series itself for a one-off event.
    fn component(&self, rid: Option<i64>) -> Result<Component> {
        let cal = self.cal();
        if let Some(i) = self.index_of(rid)? {
            return Ok(comp(cal, i).clone());
        }
        let (mi, _, mt) = self.layout()?;
        let master = comp(cal, mi);
        match rid {
            Some(r) if self.is_recurring() => Ok(occurrence_copy(master, &mt, r).0),
            _ => Ok(master.clone()),
        }
    }
}

/// The meeting's organiser address (from the series, or the first event), lower-cased.
pub fn organizer_email(raw: &str) -> Option<String> {
    let p = Parsed::new(raw).ok()?;
    let cal = p.cal();
    let (mi, _) = find_components(cal, "VEVENT")?;
    comp(cal, mi).prop("ORGANIZER").map(email_of).map(|e| e.to_ascii_lowercase()).filter(|e| !e.is_empty())
}

/// True when any VEVENT of the text has an ORGANIZER that isn't one of `me`: a meeting
/// someone else organises, which the organiser's operations here must leave alone.
pub fn organised_by_others(raw: &str, me: &[String]) -> bool {
    let Ok(root) = lines::parse(raw) else { return true };
    let others = calendar(&root).comps().filter(|c| c.is("VEVENT")).filter_map(|c| c.prop("ORGANIZER")).any(|p| {
        let e = email_of(p);
        e.is_empty() || !me.iter().any(|m| same(m, &e))
    });
    others
}

/// The attendees of the series (`rid` None) or of occurrence `rid` (its override, else as
/// the series has them), the organiser's own line included.
pub fn attendees_of(raw: &str, rid: Option<i64>) -> Result<Vec<Attendee>> {
    Ok(attendees(&Parsed::new(raw)?.component(rid)?))
}

/// The SEQUENCE of the series (`rid` None) or of occurrence `rid` (as [`attendees_of`]).
pub fn sequence_of(raw: &str, rid: Option<i64>) -> Result<i64> {
    Ok(seq(&Parsed::new(raw)?.component(rid)?))
}

/// True when the text has an override (a VEVENT of its own) for occurrence `rid`.
pub fn has_override(raw: &str, rid: i64) -> bool {
    Parsed::new(raw).and_then(|p| p.index_of(Some(rid))).is_ok_and(|i| i.is_some())
}

/// The text with an override (a VEVENT of its own) for occurrence `rid` of the recurring
/// series, copied from the series if there isn't one yet. Refused for a time that isn't
/// one of the series' occurrences.
pub fn ensure_override(raw: &str, rid: i64) -> Result<String> {
    let p = Parsed::new(raw)?;
    if !p.is_recurring() {
        return Err(Error::Invalid("not a recurring event".into()));
    }
    if p.index_of(Some(rid))?.is_some() {
        return Ok(raw.to_string());
    }
    let (mi, overrides, mt) = p.layout()?;
    let mut root = p.root;
    let cal = calendar_mut(&mut root);
    let tzcal = tz_only(cal);
    let tzs = Tzs::new(Some(&tzcal));
    if is_occurrence(comp(cal, mi), &tzs, rid) == Some(false) {
        return Err(Error::Invalid("That isn't one of the meeting's occurrences".into()));
    }
    let (o, _) = occurrence_copy(comp(cal, mi), &mt, rid);
    let after = overrides.iter().copied().max().unwrap_or(mi).max(mi);
    cal.nodes.insert(after + 1, Node::Comp(o));
    Ok(root.serialize())
}

/// One VEVENT's people made to match: `organizer` as ORGANIZER (a line already naming
/// them is kept as it is) and as an ATTENDEE (CHAIR, ACCEPTED: how Outlook writes the
/// organiser) if they aren't one; then with `exact`, exactly `wanted` besides them, else
/// `wanted` added and `gone` (emails) removed, leaving anyone else as they are. A kept
/// attendee keeps their line, and so their answer; only the role changes if it was changed.
fn edit_people(c: &mut Component, organizer: &Address, wanted: &[Attendee], gone: &[String], exact: bool) {
    let org = organizer.email.trim();
    let cn = organizer.name.as_deref().map(str::trim).filter(|n| !n.is_empty());
    if !c.prop("ORGANIZER").is_some_and(|p| same(&email_of(p), org)) {
        let params = cn.map(|n| vec![param("CN", n)]).unwrap_or_default();
        c.set_with_params("ORGANIZER", params, &mailto(org));
    }
    c.nodes.retain(|n| {
        let Node::Prop(p) = n else { return true };
        if !p.is("ATTENDEE") {
            return true;
        }
        let e = email_of(p);
        if same(&e, org) {
            return true;
        }
        if exact {
            wanted.iter().any(|w| same(&w.email, &e))
        } else {
            !gone.iter().any(|g| same(g, &e))
        }
    });
    if !c.all("ATTENDEE").any(|p| same(&email_of(p), org)) {
        let mut params = cn.map(|n| vec![param("CN", n)]).unwrap_or_default();
        params.extend([param("CUTYPE", "INDIVIDUAL"), param("ROLE", "CHAIR"), param("PARTSTAT", "ACCEPTED")]);
        c.insert_prop(Prop::new("ATTENDEE", &mailto(org)).with_params(params));
    }
    for w in wanted {
        let email = w.email.trim();
        if email.is_empty() || same(email, org) {
            continue;
        }
        let role = role_of(w);
        let name = w.name.as_deref().map(str::trim).filter(|n| !n.is_empty());
        let existing = c.props_mut().find(|p| p.is("ATTENDEE") && same(&email_of(p), email));
        match existing {
            Some(p) => {
                let had = p.param("ROLE").map(|r| r.trim().to_ascii_uppercase()).unwrap_or_else(|| REQ_PARTICIPANT.into());
                if (had == REQ_PARTICIPANT || had == OPT_PARTICIPANT) && had != role {
                    p.set_param("ROLE", &[role]);
                }
                if let (None, Some(n)) = (p.param("CN"), name) {
                    p.set_param("CN", &[n]);
                }
            }
            None => {
                let mut params = name.map(|n| vec![param("CN", n)]).unwrap_or_default();
                params.extend([
                    param("CUTYPE", "INDIVIDUAL"),
                    param("ROLE", role),
                    param("PARTSTAT", "NEEDS-ACTION"),
                    param("RSVP", "TRUE"),
                ]);
                c.insert_prop(Prop::new("ATTENDEE", &mailto(email)).with_params(params));
            }
        }
    }
}

fn seq(c: &Component) -> i64 {
    c.value("SEQUENCE").and_then(|s| s.trim().parse().ok()).unwrap_or(0)
}

/// Makes the stored meeting's organiser and attendees what the organiser chose: on the
/// series and every override for a change to the series (`rid` None), on occurrence `rid`'s
/// override alone otherwise (it must exist: see [`ensure_override`]).
///
/// The series (or that override) gets exactly `wanted` besides the organiser; for a change
/// to the series, overrides get the same additions and removals, keeping anyone invited to
/// just that occurrence. Attendees already invited keep their lines (and their answers); new
/// ones are REQ- or OPT-PARTICIPANT, NEEDS-ACTION with RSVP=TRUE. With no one left, the
/// series stops being a meeting: its ORGANIZER and ATTENDEEs go everywhere.
///
/// `before` is the stored text this save started from (None for a new meeting). A VEVENT
/// whose people changed gets a new SEQUENCE (and DTSTAMP) unless this save already gave it
/// one, so attendees' calendars take the update.
pub fn set_attendees(raw: &str, before: Option<&str>, rid: Option<i64>, organizer: &Address, wanted: &[Attendee]) -> Result<String> {
    let org = organizer.email.trim();
    if org.is_empty() || !org.contains('@') {
        return Err(Error::Invalid("The meeting needs an organiser with an email address".into()));
    }
    let p = Parsed::new(raw)?;
    let keyed = p.keyed()?;
    let series_before = attendees_of(before.unwrap_or(raw), None).unwrap_or_default();
    // Earlier SEQUENCEs, by occurrence (None: the series).
    let earlier: Option<HashMap<Option<i64>, i64>> = match before {
        Some(b) => {
            let bp = Parsed::new(b)?;
            let cal = bp.cal();
            Some(bp.keyed()?.into_iter().map(|(i, k)| (k, seq(comp(cal, i)))).collect())
        }
        None => None,
    };
    let targets: Vec<(usize, Option<i64>)> = match rid {
        None => keyed,
        Some(r) => {
            let i = p.index_of(Some(r))?.ok_or_else(|| Error::Invalid("That occurrence has no copy of its own to change".into()))?;
            vec![(i, Some(r))]
        }
    };
    let nobody = !wanted.iter().any(|a| !a.email.trim().is_empty() && !same(&a.email, org));
    let gone: Vec<String> = series_before
        .iter()
        .map(|a| a.email.clone())
        .filter(|e| !same(e, org) && !wanted.iter().any(|w| same(&w.email, e)))
        .collect();
    let mut root = p.root;
    let cal = calendar_mut(&mut root);
    for (i, key) in targets {
        let c = comp_mut(cal, i);
        let old = c.serialize();
        if rid.is_none() && nobody {
            c.remove_all("ATTENDEE");
            c.remove_all("ORGANIZER");
        } else {
            let exact = key.is_none() || rid.is_some();
            edit_people(c, organizer, wanted, &gone, exact);
        }
        if c.serialize() == old {
            continue;
        }
        if let Some(earlier) = &earlier {
            let was = earlier.get(&key).or_else(|| earlier.get(&None)).copied().unwrap_or(0);
            if seq(c) <= was {
                bump(c, true);
            } else {
                c.set("LAST-MODIFIED", &tz::now_stamp());
            }
        }
    }
    Ok(root.serialize())
}

/// A VEVENT as it goes out in a message: no reminders (they're the user's own), no client
/// state (X-MOZ-), no RFC 6638 parameters, and DTSTAMP the time the message is made.
fn outgoing(c: &Component) -> Component {
    let mut o = c.clone();
    o.nodes.retain(|n| match n {
        Node::Comp(sub) => !sub.is("VALARM"),
        Node::Prop(p) => !p.name.starts_with("X-MOZ-"),
    });
    for p in o.props_mut() {
        if p.is("ATTENDEE") || p.is("ORGANIZER") {
            for s in SCHEDULE_PARAMS {
                p.remove_param(s);
            }
            p.remove_param(REPLY_STAMP_PARAM);
        }
    }
    o.set("DTSTAMP", &tz::now_stamp());
    o
}

/// A VCALENDAR with `method`, the VTIMEZONEs of `zones` the events use, and the events.
fn message(method: &str, zones: &Component, events: Vec<Component>) -> String {
    let mut cal = new_calendar();
    cal.insert_prop(Prop::new("METHOD", method));
    let used: Vec<String> =
        events.iter().flat_map(|e| e.props().filter_map(|p| p.param("TZID").map(|t| t.trim().to_string())).collect::<Vec<_>>()).collect();
    for z in zones.comps().filter(|z| z.is("VTIMEZONE")) {
        if z.value("TZID").is_some_and(|t| used.iter().any(|u| u == t.trim())) {
            cal.push_comp(z.clone());
        }
    }
    for e in events {
        cal.push_comp(e);
    }
    let mut root = Component::new("");
    root.push_comp(cal);
    root.serialize()
}

/// METHOD:REQUEST for the meeting (`rid` None: the series with every override, as the
/// attendees' calendars need it) or for occurrence `rid` alone (its override, or the
/// occurrence as the series has it), with the time zones they use.
pub fn request(raw: &str, rid: Option<i64>) -> Result<String> {
    let p = Parsed::new(raw)?;
    let events = match rid {
        None => p.keyed()?.into_iter().map(|(i, _)| outgoing(comp(p.cal(), i))).collect(),
        Some(_) => vec![outgoing(&p.component(rid)?)],
    };
    Ok(message("REQUEST", &tz_only(p.cal()), events))
}

/// METHOD:CANCEL telling the attendees `to` (emails) that the meeting (`rid` None) or
/// occurrence `rid` is off for them: its identity, times and title, the organiser and
/// those attendees, STATUS:CANCELLED and SEQUENCE `sequence`.
pub fn cancel(raw: &str, rid: Option<i64>, to: &[String], sequence: i64) -> Result<String> {
    let p = Parsed::new(raw)?;
    let c = p.component(rid)?;
    let keep = ["UID", "RECURRENCE-ID", "DTSTART", "DTEND", "DURATION", "SUMMARY", "LOCATION", "ORGANIZER"];
    let keep_series = ["RRULE", "RDATE", "EXDATE"];
    let mut ev = Component::new("VEVENT");
    for prop in c.props() {
        let name = prop.name.as_str();
        let wanted = keep.contains(&name)
            || (rid.is_none() && keep_series.contains(&name))
            || (prop.is("ATTENDEE") && to.iter().any(|t| same(t, &email_of(prop))));
        if wanted {
            ev.insert_prop(prop.clone());
        }
    }
    for t in to {
        if !ev.all("ATTENDEE").any(|a| same(&email_of(a), t)) {
            ev.insert_prop(Prop::new("ATTENDEE", &mailto(t)));
        }
    }
    let mut ev = outgoing(&ev);
    ev.set("SEQUENCE", &sequence.max(0).to_string());
    ev.set("STATUS", "CANCELLED");
    Ok(message("CANCEL", &tz_only(p.cal()), vec![ev]))
}

/// An attendee's answer, from a METHOD:REPLY.
#[derive(Debug, Clone)]
pub struct ReplyAnswer {
    pub uid: String,
    /// The attendee as the reply names them, with their answer.
    pub attendee: Attendee,
    /// The occurrence answered (None: the series), read against the stored meeting when
    /// there is one.
    pub recurrence_id: Option<i64>,
    pub comment: Option<String>,
    /// The meeting's title as the reply gives it (often empty).
    pub title: String,
}

/// The calendar of a METHOD:REPLY and the UID it's about.
fn reply_parts(itip: &str) -> Result<(Component, String)> {
    let root = lines::parse(itip)?;
    let cal = calendar(&root);
    let method = cal.value("METHOD").map(|m| m.trim().to_ascii_uppercase()).unwrap_or_default();
    if method != "REPLY" {
        return Err(Error::Invalid("not a meeting response".into()));
    }
    let uid = cal
        .comps()
        .find(|c| c.is("VEVENT"))
        .and_then(|c| c.value("UID"))
        .map(|u| u.trim().to_string())
        .filter(|u| !u.is_empty())
        .ok_or_else(|| Error::Invalid("the response has no meeting UID".into()))?;
    Ok((cal.clone(), uid))
}

/// The reply's VEVENTs about `uid`, the series' first.
fn reply_events<'a>(cal: &'a Component, uid: &str) -> Vec<&'a Component> {
    let mut v: Vec<&Component> = cal.comps().filter(|c| c.is("VEVENT") && c.value("UID").is_some_and(|u| u.trim() == uid)).collect();
    v.sort_by_key(|c| c.prop("RECURRENCE-ID").is_some());
    v
}

fn answer_of(c: &Component, uid: &str, rid: Option<i64>) -> Option<ReplyAnswer> {
    let a = attendees(c).into_iter().next()?;
    Some(ReplyAnswer {
        uid: uid.to_string(),
        attendee: a,
        recurrence_id: rid,
        comment: c.text("COMMENT").filter(|t| !t.trim().is_empty()),
        title: c.text("SUMMARY").unwrap_or_default().trim().to_string(),
    })
}

/// A REPLY read on its own, for showing when there's no stored meeting to check it with.
pub fn parse_reply(itip: &str) -> Result<ReplyAnswer> {
    let (cal, uid) = reply_parts(itip)?;
    let tzs = Tzs::new(Some(&cal));
    let events = reply_events(&cal, &uid);
    let c = events.first().ok_or_else(|| Error::Invalid("the response has no event".into()))?;
    let rid = c.prop("RECURRENCE-ID").and_then(tz::read_dt).map(|d| tzs.to_utc(&d));
    answer_of(c, &uid, rid).ok_or_else(|| Error::Invalid("the response doesn't say who's answering".into()))
}

/// Records an attendee's METHOD:REPLY in the stored meeting the user organises: that
/// attendee's PARTSTAT on the series, or on the occurrence the reply is about (which gets a
/// copy of its own from the series if need be). Nothing else changes: not the SEQUENCE, not
/// anyone else's line.
///
/// Refused unless the stored meeting's organiser is one of `me` ([`REPLY_NOT_MINE`]), every
/// attendee the reply speaks for is the email's sender `from_email` and any ORGANIZER it
/// names is the stored one ([`REPLY_SPOOFED`]: an email can't answer for someone else), and
/// that attendee is on the stored meeting's list (no one invites themselves).
///
/// Out-of-order replies are ignored: one whose SEQUENCE is below the stored meeting's (or
/// occurrence's) answers an earlier version of it ([`REPLY_OUTDATED`]), and one whose
/// DTSTAMP is older than the last reply recorded for that attendee ([`REPLY_STAMP_PARAM`]
/// on their line) has been overtaken ([`REPLY_SUPERSEDED`]). Recording a reply stores its
/// DTSTAMP there.
///
/// Returns the new text (None when the tracking already shows this answer) and the answer.
pub fn apply_reply(stored: &str, itip: &str, from_email: &str, me: &[String]) -> Result<(Option<String>, ReplyAnswer)> {
    let (rcal, uid) = reply_parts(itip)?;
    let p = Parsed::new(stored)?;
    let org = organizer_email(stored).ok_or_else(|| Error::Invalid(REPLY_NOT_MINE.into()))?;
    if !me.iter().any(|m| same(m, &org)) {
        return Err(Error::Invalid(REPLY_NOT_MINE.into()));
    }
    let stored_uid = {
        let (mi, _, _) = p.layout()?;
        comp(p.cal(), mi).value("UID").map(|u| u.trim().to_string()).unwrap_or_default()
    };
    if stored_uid != uid {
        return Err(Error::Invalid("This response is about another meeting".into()));
    }
    let from = from_email.trim();
    let parts = reply_events(&rcal, &uid);
    if parts.is_empty() {
        return Err(Error::Invalid("the response has no event".into()));
    }
    // The From header is only a claim (it's easily forged), so this check is a filter, not
    // proof. What limits the damage of a forged reply: it must carry this meeting's UID,
    // which only its attendees were sent, and can only change the PARTSTAT of the attendee
    // it names, who must be the sender and already on the list.
    for c in &parts {
        let speaks_for: Vec<String> = c.all("ATTENDEE").map(email_of).collect();
        if from.is_empty() || speaks_for.is_empty() || !speaks_for.iter().all(|e| same(e, from)) {
            return Err(Error::Invalid(REPLY_SPOOFED.into()));
        }
        if c.prop("ORGANIZER").is_some_and(|o| !same(&email_of(o), &org)) {
            return Err(Error::Invalid(REPLY_SPOOFED.into()));
        }
    }
    // Occurrences are read against the stored series, with any zones the reply brings.
    let (_, _, mt) = p.layout()?;
    let mut zones = tz_only(p.cal());
    for z in rcal.comps().filter(|z| z.is("VTIMEZONE")) {
        if !zones.comps().any(|h| h.value("TZID").map(str::trim) == z.value("TZID").map(str::trim)) {
            zones.push_comp(z.clone());
        }
    }
    let tzs = Tzs::new(Some(&zones));
    let recurring = p.is_recurring();
    let mut text = stored.to_string();
    let mut changed = false;
    let mut first: Option<ReplyAnswer> = None;
    for c in parts {
        let rid = match c.prop("RECURRENCE-ID") {
            Some(_) => Some(rid_of(c, &mt, &tzs).ok_or_else(|| Error::Invalid("the response's occurrence can't be read".into()))?),
            None => None,
        };
        let answer = answer_of(c, &uid, rid).ok_or_else(|| Error::Invalid(REPLY_SPOOFED.into()))?;
        let status = answer.attendee.status;
        let current = attendees_of(&text, rid)?.into_iter().find(|a| same(&a.email, from));
        let Some(current) = current else {
            return Err(Error::Invalid(format!("{from} isn't on this meeting's attendee list, so the response wasn't recorded.")));
        };
        // An answer to an earlier version of the meeting (only checked when the reply says
        // which version it answers).
        if let Some(reply_seq) = c.value("SEQUENCE").and_then(|s| s.trim().parse::<i64>().ok()) {
            if reply_seq < sequence_of(&text, rid)? {
                return Err(Error::Invalid(REPLY_OUTDATED.into()));
            }
        }
        // The last reply recorded for them, on the line that would change.
        let stamp = c.value("DTSTAMP").map(str::trim).filter(|v| stamp_time(v).is_some()).map(str::to_string);
        let line_of = |t: &str| -> Result<Option<String>> {
            let tp = Parsed::new(t)?;
            let idx = match tp.index_of(rid)? {
                Some(i) => i,
                None => match tp.index_of(None)? {
                    Some(i) => i,
                    None => return Ok(None),
                },
            };
            let found = comp(tp.cal(), idx)
                .all("ATTENDEE")
                .find(|p| same(&email_of(p), from))
                .and_then(|p| p.param(REPLY_STAMP_PARAM).map(str::to_string));
            Ok(found)
        };
        let recorded = line_of(&text)?;
        let newer = match (stamp.as_deref().and_then(stamp_time), recorded.as_deref().and_then(stamp_time)) {
            (Some(new), Some(old)) if new < old => return Err(Error::Invalid(REPLY_SUPERSEDED.into())),
            (Some(new), Some(old)) => new > old,
            (Some(_), None) => true,
            (None, _) => false,
        };
        if current.status != status || newer {
            if let (Some(r), true, true) = (rid, recurring, current.status != status) {
                text = ensure_override(&text, r)?;
            }
            let tp = Parsed::new(&text)?;
            let idx = match tp.index_of(rid)? {
                Some(i) => i,
                None => tp.index_of(None)?.expect("the series"),
            };
            let mut root = tp.root;
            let target = comp_mut(calendar_mut(&mut root), idx);
            for line in target.props_mut().filter(|p| p.is("ATTENDEE") && same(&email_of(p), from)) {
                line.set_param("PARTSTAT", &[partstat_text(status)]);
                if let Some(stamp) = &stamp {
                    line.set_param(REPLY_STAMP_PARAM, &[stamp.as_str()]);
                }
            }
            text = root.serialize();
            changed = true;
        }
        first.get_or_insert(answer);
    }
    let answer = first.expect("at least one part");
    Ok((changed.then_some(text), answer))
}

/// The status an attendee has in the stored meeting for the series (`rid` None) or an
/// occurrence, if they're on it.
pub fn status_of(raw: &str, rid: Option<i64>, email: &str) -> Option<AttendeeStatus> {
    attendees_of(raw, rid).ok()?.into_iter().find(|a| same(&a.email, email)).map(|a| a.status)
}

#[cfg(test)]
mod tests {
    use super::super::lines::tests::logical_lines;
    use super::super::tz::set_test_local_zone;
    use super::super::{apply_event_for, delete_occurrence_for, parse_event};
    use super::*;
    use crate::dav_model::{EditScope, Event, Repeat, RepeatFreq};

    const ORG: &str = "organiser@otherlook.test";

    fn me() -> Vec<String> {
        vec![ORG.to_string()]
    }

    fn org() -> Address {
        Address { name: Some("Oli Example".into()), email: ORG.into() }
    }

    fn person(email: &str, role: &str) -> Attendee {
        Attendee { name: Some(email.split('@').next().unwrap().to_string()), email: email.into(), status: AttendeeStatus::NeedsAction, role: role.into() }
    }

    fn lines(text: &str) -> Vec<String> {
        logical_lines(text, &[])
    }

    fn has(text: &str, needle: &str) -> bool {
        lines(text).iter().any(|l| l == needle)
    }

    fn starting(text: &str, prefix: &str) -> Vec<String> {
        lines(text).into_iter().filter(|l| l.starts_with(prefix)).collect()
    }

    // 2026-11-10 10:00 London (GMT) = 10:00 UTC.
    const START: i64 = 1_794_304_800;

    fn event(repeat: bool) -> Event {
        Event {
            id: None,
            collection_id: 1,
            uid: "meet-1".into(),
            recurrence_id: None,
            title: "Sample meeting".into(),
            location: "Example Room".into(),
            description: "Sample notes.".into(),
            start: START,
            end: START + 3600,
            all_day: false,
            timezone: Some("Europe/London".into()),
            repeat: repeat.then(|| Repeat { freq: RepeatFreq::Weekly, interval: 1, by_day: vec!["TU".into()], until: None, count: Some(4), raw_rule: None, custom_dates: vec![] }),
            reminders: vec![15],
            extra_reminders: None,
            show_as: "busy".into(),
            attendees: Vec::new(),
            organizer: None,
        }
    }

    fn alex() -> Attendee {
        person("alex@otherlook.test", REQ_PARTICIPANT)
    }

    fn sam() -> Attendee {
        person("sam@otherlook.test", OPT_PARTICIPANT)
    }

    /// A new meeting as the organiser saves it.
    fn new_meeting(repeat: bool, people: &[Attendee]) -> String {
        set_test_local_zone(Some(chrono_tz::Europe::London));
        let raw = apply_event_for(None, &event(repeat), EditScope::Series, &me()).unwrap();
        set_attendees(&raw, None, None, &org(), people).unwrap()
    }

    fn sequence(text: &str) -> Vec<String> {
        starting(text, "SEQUENCE:")
    }

    #[test]
    fn dav_itip_new_meeting_has_its_people() {
        let raw = new_meeting(false, &[alex(), sam()]);
        assert!(has(&raw, "ORGANIZER;CN=Oli Example:mailto:organiser@otherlook.test"), "{raw}");
        assert!(has(&raw, "ATTENDEE;CN=Oli Example;CUTYPE=INDIVIDUAL;ROLE=CHAIR;PARTSTAT=ACCEPTED:mailto:organiser@otherlook.test"), "{raw}");
        assert!(has(&raw, "ATTENDEE;CN=alex;CUTYPE=INDIVIDUAL;ROLE=REQ-PARTICIPANT;PARTSTAT=NEEDS-ACTION;RSVP=TRUE:mailto:alex@otherlook.test"), "{raw}");
        assert!(has(&raw, "ATTENDEE;CN=sam;CUTYPE=INDIVIDUAL;ROLE=OPT-PARTICIPANT;PARTSTAT=NEEDS-ACTION;RSVP=TRUE:mailto:sam@otherlook.test"), "{raw}");
        assert_eq!(sequence(&raw), ["SEQUENCE:0"]);
        // The organiser listed among the attendees isn't added twice; blank emails are ignored.
        let again = set_attendees(&raw, None, None, &org(), &[alex(), person(ORG, REQ_PARTICIPANT), person(" ", REQ_PARTICIPANT)]).unwrap();
        assert_eq!(starting(&again, "ATTENDEE").len(), 2, "{again}");
        let e = parse_event(&raw, None).unwrap();
        assert_eq!(e.organizer.unwrap().email, ORG);
        assert_eq!(e.attendees.len(), 3);
        assert!(!organised_by_others(&raw, &me()));
        assert!(organised_by_others(&raw, &["someone@example.org".to_string()]));
        assert_eq!(organizer_email(&raw).as_deref(), Some(ORG));
    }

    #[test]
    fn dav_itip_request_leaves_personal_parts_out() {
        let raw = new_meeting(false, &[alex()]);
        let raw = raw.replace("ROLE=CHAIR;PARTSTAT=ACCEPTED", "ROLE=CHAIR;PARTSTAT=ACCEPTED;SCHEDULE-STATUS=1.1");
        let req = request(&raw, None).unwrap();
        assert!(has(&req, "METHOD:REQUEST"), "{req}");
        assert!(has(&req, "UID:meet-1"));
        assert!(has(&req, "SEQUENCE:0"));
        assert!(has(&req, "SUMMARY:Sample meeting"));
        assert!(has(&req, "DTSTART;TZID=Europe/London:20261110T100000"), "{req}");
        assert_eq!(starting(&req, "TZID:Europe/London").len(), 1, "the zone it uses goes with it");
        assert!(!req.contains("VALARM"), "reminders are the organiser's own: {req}");
        assert!(!req.contains("SCHEDULE-STATUS"), "{req}");
        assert_eq!(starting(&req, "ATTENDEE").len(), 2);
        // The stored copy still has its reminder.
        assert!(raw.contains("VALARM"));
    }

    #[test]
    fn dav_itip_time_change_bumps_sequence_once() {
        let raw = new_meeting(false, &[alex(), sam()]);
        let mut e = parse_event(&raw, None).unwrap();
        e.start += 3600;
        e.end += 3600;
        let moved = apply_event_for(Some(&raw), &e, EditScope::Series, &me()).unwrap();
        let after = set_attendees(&moved, Some(&raw), None, &org(), &[alex(), sam()]).unwrap();
        assert_eq!(sequence(&after), ["SEQUENCE:1"], "{after}");
        assert_eq!(after, moved, "the same people: nothing else changes");
        let req = request(&after, None).unwrap();
        assert!(has(&req, "SEQUENCE:1"));
        assert!(has(&req, "DTSTART;TZID=Europe/London:20261110T110000"), "{req}");
    }

    #[test]
    fn dav_itip_removed_attendee_gets_a_cancel() {
        let raw = new_meeting(false, &[alex(), sam()]);
        // Alex has answered: her line (and answer) stays when the list is saved again.
        let raw = super::super::set_my_status(&raw, "alex@otherlook.test", AttendeeStatus::Accepted).unwrap();
        let after = set_attendees(&raw, Some(&raw), None, &org(), &[alex()]).unwrap();
        assert!(!after.contains("sam@otherlook.test"), "{after}");
        assert!(has(&after, "ATTENDEE;CN=alex;CUTYPE=INDIVIDUAL;ROLE=REQ-PARTICIPANT;PARTSTAT=ACCEPTED;RSVP=TRUE:mailto:alex@otherlook.test"), "{after}");
        assert_eq!(sequence(&after), ["SEQUENCE:1"], "a changed list is an update");
        let seq = sequence_of(&after, None).unwrap();
        let c = cancel(&raw, None, &["sam@otherlook.test".to_string()], seq).unwrap();
        assert!(has(&c, "METHOD:CANCEL"), "{c}");
        assert!(has(&c, "STATUS:CANCELLED"));
        assert!(has(&c, "SEQUENCE:1"));
        assert!(has(&c, "UID:meet-1"));
        assert!(has(&c, "ORGANIZER;CN=Oli Example:mailto:organiser@otherlook.test"));
        assert_eq!(starting(&c, "ATTENDEE"), ["ATTENDEE;CN=sam;CUTYPE=INDIVIDUAL;ROLE=OPT-PARTICIPANT;PARTSTAT=NEEDS-ACTION;RSVP=TRUE:mailto:sam@otherlook.test"]);
        assert!(!c.contains("DESCRIPTION") && !c.contains("VALARM") && !c.contains("RECURRENCE-ID"));
        // A role change is kept on the same line.
        let mut opt = alex();
        opt.role = OPT_PARTICIPANT.into();
        let changed = set_attendees(&after, Some(&after), None, &org(), &[opt]).unwrap();
        assert!(has(&changed, "ATTENDEE;CN=alex;CUTYPE=INDIVIDUAL;ROLE=OPT-PARTICIPANT;PARTSTAT=ACCEPTED;RSVP=TRUE:mailto:alex@otherlook.test"), "{changed}");
        // Nobody left: an appointment again.
        let alone = set_attendees(&after, Some(&after), None, &org(), &[]).unwrap();
        assert!(!alone.contains("ATTENDEE") && !alone.contains("ORGANIZER"), "{alone}");
    }

    #[test]
    fn dav_itip_one_occurrence() {
        let raw = new_meeting(true, &[alex(), sam()]);
        let second = START + 7 * 86_400;
        assert!(!has_override(&raw, second));
        assert!(ensure_override(&raw, START + 3600).is_err(), "not an occurrence");
        // Moved: the occurrence gets its own copy with a higher SEQUENCE.
        let mut e = parse_event(&raw, Some(second)).unwrap();
        e.start += 1800;
        e.end += 1800;
        let moved = apply_event_for(Some(&raw), &e, EditScope::ThisOccurrence, &me()).unwrap();
        let moved = set_attendees(&moved, Some(&raw), Some(second), &org(), &[alex(), sam()]).unwrap();
        assert!(has_override(&moved, second));
        assert_eq!(sequence(&moved), ["SEQUENCE:0", "SEQUENCE:1"], "{moved}");
        let req = request(&moved, Some(second)).unwrap();
        assert_eq!(starting(&req, "BEGIN:VEVENT").len(), 1, "{req}");
        assert!(has(&req, "RECURRENCE-ID;TZID=Europe/London:20261117T100000"), "{req}");
        assert!(has(&req, "DTSTART;TZID=Europe/London:20261117T103000"), "{req}");
        assert!(starting(&req, "RRULE:FREQ=WEEKLY").is_empty());
        assert!(has(&req, "SEQUENCE:1"));
        // The whole series goes with its override.
        let all = request(&moved, None).unwrap();
        assert_eq!(starting(&all, "BEGIN:VEVENT").len(), 2);
        assert_eq!(starting(&all, "RRULE:FREQ=WEEKLY").len(), 1);

        // Casey, invited to the third occurrence only: an override of its own, bumped.
        let third = START + 14 * 86_400;
        let with = ensure_override(&moved, third).unwrap();
        let casey = person("casey@otherlook.test", REQ_PARTICIPANT);
        let with = set_attendees(&with, Some(&moved), Some(third), &org(), &[alex(), sam(), casey.clone()]).unwrap();
        assert_eq!(attendees_of(&with, Some(third)).unwrap().len(), 4);
        assert_eq!(attendees_of(&with, None).unwrap().len(), 3, "the series doesn't get her");
        assert_eq!(sequence_of(&with, Some(third)).unwrap(), 1);
        assert_eq!(sequence_of(&with, None).unwrap(), 0);

        // Drew, added to the series, goes on every copy; Casey stays on hers.
        let drew = person("drew@otherlook.test", REQ_PARTICIPANT);
        let series = set_attendees(&with, Some(&with), None, &org(), &[alex(), sam(), drew.clone()]).unwrap();
        for rid in [None, Some(second), Some(third)] {
            assert!(attendees_of(&series, rid).unwrap().iter().any(|a| a.email == drew.email), "{rid:?}");
        }
        assert!(attendees_of(&series, Some(third)).unwrap().iter().any(|a| a.email == casey.email));
        // Sam, removed from the series, leaves every copy.
        let series = set_attendees(&series, Some(&series), None, &org(), &[alex(), drew]).unwrap();
        for rid in [None, Some(second), Some(third)] {
            assert!(!attendees_of(&series, rid).unwrap().iter().any(|a| a.email == "sam@otherlook.test"), "{rid:?}");
        }

        // Cancelling one occurrence: RECURRENCE-ID, no rule, SEQUENCE past both copies.
        let cancelled = delete_occurrence_for(&raw, second, &me()).unwrap();
        let seq = (sequence_of(&raw, Some(second)).unwrap() + 1).max(sequence_of(&cancelled, None).unwrap());
        assert_eq!(seq, 1);
        let c = cancel(&raw, Some(second), &["alex@otherlook.test".into(), "sam@otherlook.test".into()], seq).unwrap();
        assert!(has(&c, "RECURRENCE-ID;TZID=Europe/London:20261117T100000"), "{c}");
        assert!(starting(&c, "RRULE:FREQ=WEEKLY").is_empty());
        assert!(has(&c, "STATUS:CANCELLED") && has(&c, "SEQUENCE:1"));
        assert_eq!(starting(&c, "ATTENDEE").len(), 2);
        // The series: no RECURRENCE-ID, the rule kept so calendars can show what's gone.
        let c = cancel(&raw, None, &["alex@otherlook.test".into()], 1).unwrap();
        assert!(!c.contains("RECURRENCE-ID") && c.contains("RRULE:FREQ=WEEKLY"), "{c}");
    }

    fn reply(from: &str, status: &str, extra: &str) -> String {
        let lines = [
            "BEGIN:VCALENDAR".to_string(),
            "VERSION:2.0".into(),
            "PRODID:-//Test//EN".into(),
            "METHOD:REPLY".into(),
            "BEGIN:VEVENT".into(),
            "UID:meet-1".into(),
            format!("{extra}DTSTAMP:20261105T000000Z"),
            "SEQUENCE:0".into(),
            format!("ORGANIZER:mailto:{ORG}"),
            format!("ATTENDEE;PARTSTAT={status};CN=Sample Sender:mailto:{from}"),
            "COMMENT:Sample comment".into(),
            "END:VEVENT".into(),
            "END:VCALENDAR".into(),
        ];
        lines.join("\r\n") + "\r\n"
    }

    #[test]
    fn dav_itip_reply_updates_tracking() {
        let raw = new_meeting(true, &[alex(), sam()]);
        let a = "alex@otherlook.test";
        let r = reply(a, "ACCEPTED", "");
        let shown = parse_reply(&r).unwrap();
        assert_eq!((shown.attendee.email.as_str(), shown.attendee.status), (a, AttendeeStatus::Accepted));
        assert_eq!(shown.comment.as_deref(), Some("Sample comment"));

        let (text, ans) = apply_reply(&raw, &r, "Alex@Otherlook.test", &me()).unwrap();
        let text = text.expect("changed");
        assert_eq!((ans.recurrence_id, ans.attendee.status), (None, AttendeeStatus::Accepted));
        assert_eq!(status_of(&text, None, a), Some(AttendeeStatus::Accepted));
        assert_eq!(status_of(&text, None, "sam@otherlook.test"), Some(AttendeeStatus::NeedsAction));
        assert_eq!(sequence(&text), sequence(&raw), "tracking isn't an update");
        let before = lines(&raw);
        let after = lines(&text);
        let added: Vec<&String> = after.iter().filter(|l| !before.contains(l)).collect();
        let removed: Vec<&String> = before.iter().filter(|l| !after.contains(l)).collect();
        assert_eq!((added.len(), removed.len()), (1, 1), "{added:?} {removed:?}");
        // Already tracked: nothing to do.
        let (again, _) = apply_reply(&text, &r, a, &me()).unwrap();
        assert!(again.is_none());

        // One occurrence declined: that occurrence gets its own copy; the series keeps Accepted.
        let second = START + 7 * 86_400;
        let one = reply(a, "DECLINED", "RECURRENCE-ID;TZID=Europe/London:20261117T100000\r\n");
        let (t2, ans) = apply_reply(&text, &one, a, &me()).unwrap();
        let t2 = t2.unwrap();
        assert_eq!(ans.recurrence_id, Some(second));
        assert_eq!(status_of(&t2, Some(second), a), Some(AttendeeStatus::Declined));
        assert_eq!(status_of(&t2, None, a), Some(AttendeeStatus::Accepted));
    }

    #[test]
    fn dav_itip_reply_refusals() {
        let raw = new_meeting(false, &[alex()]);
        let a = "alex@otherlook.test";
        // Sent by someone else, answering for Alex.
        let err = apply_reply(&raw, &reply(a, "DECLINED", ""), "spoofer@example.org", &me()).unwrap_err();
        assert!(err.to_string().contains(REPLY_SPOOFED), "{err}");
        // Answering for two people at once.
        let two = reply(a, "ACCEPTED", "").replace("COMMENT", "ATTENDEE;PARTSTAT=ACCEPTED:mailto:sam@otherlook.test\r\nCOMMENT");
        assert!(apply_reply(&raw, &two, a, &me()).unwrap_err().to_string().contains(REPLY_SPOOFED));
        // Naming another organiser.
        let other_org = reply(a, "ACCEPTED", "").replace(&format!("ORGANIZER:mailto:{ORG}"), "ORGANIZER:mailto:x@example.org");
        assert!(apply_reply(&raw, &other_org, a, &me()).unwrap_err().to_string().contains(REPLY_SPOOFED));
        // Not invited.
        let stranger = "stranger@otherlook.test";
        let err = apply_reply(&raw, &reply(stranger, "ACCEPTED", ""), stranger, &me()).unwrap_err();
        assert!(err.to_string().contains("isn't on this meeting's attendee list"), "{err}");
        // A meeting someone else organises.
        let err = apply_reply(&raw, &reply(a, "ACCEPTED", ""), a, &["someone@example.org".into()]).unwrap_err();
        assert!(err.to_string().contains(REPLY_NOT_MINE), "{err}");
        // Not a reply at all, or about another meeting.
        assert!(apply_reply(&raw, &reply(a, "ACCEPTED", "").replace("METHOD:REPLY", "METHOD:REQUEST"), a, &me()).is_err());
        assert!(apply_reply(&raw, &reply(a, "ACCEPTED", "").replace("UID:meet-1", "UID:other"), a, &me()).is_err());
    }
}
