//! Meeting invitations: reading an .ics from an email, replying, and recording the
//! user's own answer. The only ATTENDEE change OtherLook ever makes is the user's own
//! PARTSTAT.

use super::common::*;
use super::event::{comp, comp_mut, delete_occurrence_for, find_components, parse_event, read_times, rid_of};
use super::lines::{self, Component, Node, Param, Prop};
use super::tz::{self, read_dt, Tzs, Zone};
use crate::dav_model::{AttendeeStatus, Invitation};
use crate::{Error, Result};

fn is_me(p: &Prop, email: &str) -> bool {
    email_of(p).eq_ignore_ascii_case(email.trim())
}

pub fn parse_invitation(raw: &str, my_emails: &[String]) -> Result<Invitation> {
    let root = lines::parse(raw)?;
    let cal = calendar(&root);
    let method = cal.value("METHOD").map(|m| m.trim().to_ascii_uppercase()).filter(|m| !m.is_empty()).unwrap_or_else(|| "PUBLISH".into());
    let (mi, _) = find_components(cal, "VEVENT").ok_or_else(|| Error::Invalid("no event in the invitation".into()))?;
    let m = comp(cal, mi);
    let mut event = parse_event(raw, None)?;
    if let Some(rdt) = m.prop("RECURRENCE-ID").and_then(read_dt) {
        // An invitation to one occurrence of a series.
        let tzcal = tz_only(cal);
        let tzs = Tzs::new(Some(&tzcal));
        event.recurrence_id = Some(match read_times(m, &tzs) {
            Some(_) => tzs.to_utc(&rdt),
            None => event.start,
        });
    }
    let my_status = m.all("ATTENDEE").find(|p| my_emails.iter().any(|e| is_me(p, e))).map(|p| partstat(p.param("PARTSTAT")));
    let can_reply = matches!(method.as_str(), "REQUEST" | "ADD") && event.organizer.as_ref().is_some_and(|o| is_person(&o.email));
    Ok(Invitation { method, event, existing_event_id: None, my_status, can_reply })
}

/// An address a reply can go to: a mailbox, not a no-reply one.
fn is_person(email: &str) -> bool {
    let e = email.trim().to_ascii_lowercase();
    let Some((local, domain)) = e.rsplit_once('@') else { return false };
    if local.is_empty() || !domain.contains('.') && domain != "localhost" {
        return false;
    }
    let squashed: String = local.chars().filter(|c| c.is_ascii_alphanumeric()).collect();
    !(squashed.contains("noreply") || squashed.contains("donotreply") || squashed == "nobody" || squashed == "mailerdaemon")
}

fn mailbox(v: &str) -> String {
    let v = v.trim();
    let v = if v.len() >= 7 && v.get(..7).is_some_and(|s| s.eq_ignore_ascii_case("mailto:")) { &v[7..] } else { v };
    v.trim().to_ascii_lowercase()
}

/// The stored event's UID and organiser address (lower-cased), from its series or first
/// component.
fn uid_and_organiser(cal: &Component) -> Option<(String, Option<String>)> {
    let (mi, _) = find_components(cal, "VEVENT")?;
    let m = comp(cal, mi);
    let uid = m.value("UID")?.trim().to_string();
    let org = m.prop("ORGANIZER").map(email_of).map(|e| e.to_ascii_lowercase()).filter(|e| !e.is_empty());
    Some((uid, org))
}

/// Whether an iTIP message may change the stored event with its UID. Anyone can email an
/// .ics that reuses a UID, so only the meeting's organiser may: the stored event has an
/// ORGANIZER (a private event never takes changes from an email), every VEVENT of the
/// message about it names that same organiser, and the email (`from_email`) came from them,
/// or from a delegate the *stored* event already names as SENT-BY (as Exchange writes it).
/// A SENT-BY in the incoming message is never trusted: the sender could name themselves.
pub fn from_organiser(itip: &str, stored: &str, from_email: &str) -> bool {
    let (Ok(a), Ok(b)) = (lines::parse(itip), lines::parse(stored)) else { return false };
    let Some((uid, Some(org))) = uid_and_organiser(calendar(&b)) else { return false };
    let delegate = stored_sent_by(calendar(&b));
    let from = mailbox(from_email);
    let sender_ok = from == org || (!from.is_empty() && delegate.as_deref() == Some(from.as_str()));
    let ours: Vec<&Component> =
        calendar(&a).comps().filter(|c| c.is("VEVENT") && c.value("UID").is_some_and(|u| u.trim() == uid)).collect();
    sender_ok && !ours.is_empty() && ours.iter().all(|c| c.prop("ORGANIZER").is_some_and(|p| mailbox(p.value()) == org))
}

/// The SENT-BY delegate on the stored event's ORGANIZER line, lower-cased.
fn stored_sent_by(cal: &Component) -> Option<String> {
    let (mi, _) = find_components(cal, "VEVENT")?;
    comp(cal, mi).prop("ORGANIZER")?.param("SENT-BY").map(mailbox).filter(|s| !s.is_empty())
}

/// The message with only the VEVENTs about `uid`: others it carries are dropped.
pub fn only_uid(itip: &str, uid: &str) -> Result<String> {
    let mut root = lines::parse(itip)?;
    let cal = calendar_mut(&mut root);
    cal.nodes.retain(|n| !matches!(n, Node::Comp(c) if c.is("VEVENT") && c.value("UID").map(str::trim) != Some(uid.trim())));
    Ok(root.serialize())
}

/// The text with every VEVENT's UID set to `uid`: an invitation kept as an event of its own.
pub fn with_uid(raw: &str, uid: &str) -> Result<String> {
    let mut root = lines::parse(raw)?;
    for n in calendar_mut(&mut root).nodes.iter_mut() {
        if let Node::Comp(c) = n {
            if c.is("VEVENT") {
                c.set("UID", &lines::escape(uid));
            }
        }
    }
    Ok(root.serialize())
}

/// True when the message is only about single occurrences: it has VEVENTs and every one has
/// a RECURRENCE-ID (an organiser inviting to, changing or cancelling one occurrence).
pub fn is_single_occurrence(itip: &str) -> bool {
    let Ok(root) = lines::parse(itip) else { return false };
    let cal = calendar(&root);
    let mut events = cal.comps().filter(|c| c.is("VEVENT")).peekable();
    events.peek().is_some() && events.all(|c| c.prop("RECURRENCE-ID").is_some())
}

/// SEQUENCE, then DTSTAMP (Unix seconds): the order of an organiser's revisions.
fn revision(c: &Component) -> (i64, Option<i64>) {
    let seq = c.value("SEQUENCE").and_then(|v| v.trim().parse().ok()).unwrap_or(0);
    let stamp = c.prop("DTSTAMP").and_then(read_dt).map(|d| Zone::Utc.to_utc(d.naive));
    (seq, stamp)
}

/// `incoming` is at least as new as `stored`: a higher SEQUENCE, or the same one with a
/// DTSTAMP no earlier (a missing DTSTAMP counts as earliest).
fn at_least_as_new(incoming: &Component, stored: &Component) -> bool {
    let ((si, di), (ss, ds)) = (revision(incoming), revision(stored));
    si > ss || (si == ss && di >= ds)
}

/// True when the invitation's event (its series, or its first component) is at least as
/// new as the stored copy's, so it may replace it: SEQUENCE, with DTSTAMP breaking ties.
pub fn supersedes(itip: &str, stored: &str) -> bool {
    let (Ok(a), Ok(b)) = (lines::parse(itip), lines::parse(stored)) else { return false };
    let (ca, cb) = (calendar(&a), calendar(&b));
    match (find_components(ca, "VEVENT"), find_components(cb, "VEVENT")) {
        (Some((ia, _)), Some((ib, _))) => at_least_as_new(comp(ca, ia), comp(cb, ib)),
        (Some(_), None) => true,
        _ => false,
    }
}

/// The VTIMEZONEs of `other` that `cal` lacks (by TZID).
fn missing_zones(cal: &Component, other: &Component) -> Vec<Component> {
    let have: Vec<String> =
        cal.comps().filter(|c| c.is("VTIMEZONE")).filter_map(|c| c.value("TZID")).map(|t| t.trim().to_string()).collect();
    other
        .comps()
        .filter(|c| c.is("VTIMEZONE") && c.value("TZID").is_some_and(|t| !have.iter().any(|h| h == t.trim())))
        .cloned()
        .collect()
}

/// An occurrence's RECURRENCE-ID as an instant: read against the series (`master`) the way
/// every other part of OtherLook reads them, or on its own when there's no series.
fn occurrence_key(c: &Component, master: Option<&super::event::Times>, tzs: &Tzs) -> Option<i64> {
    match master {
        Some(mt) => rid_of(c, mt, tzs),
        None => c.prop("RECURRENCE-ID").and_then(read_dt).map(|d| tzs.to_utc(&d)),
    }
}

/// The stored event's series (VEVENT without RECURRENCE-ID), if it has one.
fn series_of(cal: &Component) -> Option<&Component> {
    cal.comps().find(|c| c.is("VEVENT") && c.prop("RECURRENCE-ID").is_none())
}

/// Merges an iTIP message about single occurrences into the stored event: each of its
/// VEVENTs replaces the stored one with the same RECURRENCE-ID (unless that one is newer,
/// see [`supersedes`]) or is added after the others, then the user's PARTSTAT (as
/// `my_email`) is set on just those occurrences. Everything else, the series included,
/// stays byte for byte; time zones the message uses that the event lacks are added.
pub fn merge_occurrences(stored: &str, itip: &str, my_email: &str, status: AttendeeStatus) -> Result<String> {
    let iroot = lines::parse(itip)?;
    let icl = calendar(&iroot);
    let mut root = lines::parse(stored)?;
    let cal = calendar_mut(&mut root);
    // Only VEVENTs about this event: anything else in the message is ignored.
    let uid = uid_and_organiser(cal).map(|(u, _)| u);
    let first_comp = cal.nodes.iter().position(|n| matches!(n, Node::Comp(c) if !c.is("VTIMEZONE"))).unwrap_or(cal.nodes.len());
    for (k, z) in missing_zones(cal, icl).into_iter().enumerate() {
        cal.nodes.insert(first_comp + k, Node::Comp(z));
    }
    let tzcal = tz_only(cal);
    let tzs = Tzs::new(Some(&tzcal));
    let mt = series_of(cal).and_then(|m| read_times(m, &tzs));
    for inc in icl.comps().filter(|c| c.is("VEVENT") && c.value("UID").map(str::trim) == uid.as_deref()) {
        let rid = occurrence_key(inc, mt.as_ref(), &tzs)
            .ok_or_else(|| Error::Invalid("the invitation's occurrence can't be read".into()))?;
        let found = cal.nodes.iter().position(|n| {
            matches!(n, Node::Comp(c) if c.is("VEVENT") && c.prop("RECURRENCE-ID").is_some()
                && occurrence_key(c, mt.as_ref(), &tzs) == Some(rid))
        });
        let at = match found {
            Some(i) => {
                if at_least_as_new(inc, comp(cal, i)) {
                    cal.nodes[i] = Node::Comp(inc.clone());
                }
                i
            }
            None => {
                let i = cal.nodes.iter().rposition(|n| matches!(n, Node::Comp(c) if c.is("VEVENT"))).map_or(cal.nodes.len(), |i| i + 1);
                cal.nodes.insert(i, Node::Comp(inc.clone()));
                i
            }
        };
        set_status_in(comp_mut(cal, at), my_email, status);
    }
    Ok(root.serialize())
}

/// Removes the occurrences an iTIP message about single occurrences names (a cancellation,
/// or the user declining them) from the stored event: on a recurring series each becomes an
/// EXDATE ([`delete_occurrence_for`], which drops its override too); otherwise just its
/// override goes. None when no event would be left, so the whole object should go.
pub fn cancel_occurrences(stored: &str, itip: &str, my_emails: &[String]) -> Result<Option<String>> {
    let iroot = lines::parse(itip)?;
    let icl = calendar(&iroot);
    let mut root = lines::parse(stored)?;
    let cal = calendar_mut(&mut root);
    // Only VEVENTs about this event: anything else in the message is ignored.
    let uid = uid_and_organiser(cal).map(|(u, _)| u);
    let mut zones = tz_only(cal);
    for z in missing_zones(cal, icl) {
        zones.push_comp(z);
    }
    let tzs = Tzs::new(Some(&zones));
    let series = series_of(cal).cloned();
    let mt = series.as_ref().and_then(|m| read_times(m, &tzs));
    let mut rids = Vec::new();
    for inc in icl.comps().filter(|c| c.is("VEVENT") && c.value("UID").map(str::trim) == uid.as_deref()) {
        rids.push(
            occurrence_key(inc, mt.as_ref(), &tzs)
                .ok_or_else(|| Error::Invalid("the invitation's occurrence can't be read".into()))?,
        );
    }
    let recurring = series.as_ref().is_some_and(|m| m.prop("RRULE").is_some() || m.prop("RDATE").is_some());
    if recurring {
        let mut text = stored.to_string();
        for rid in rids {
            text = delete_occurrence_for(&text, rid, my_emails)?;
        }
        return Ok(Some(text));
    }
    cal.nodes.retain(|n| match n {
        Node::Comp(c) if c.is("VEVENT") && c.prop("RECURRENCE-ID").is_some() => {
            !occurrence_key(c, mt.as_ref(), &tzs).is_some_and(|k| rids.contains(&k))
        }
        _ => true,
    });
    if !cal.comps().any(|c| c.is("VEVENT")) {
        return Ok(None);
    }
    Ok(Some(root.serialize()))
}

/// Sets the user's PARTSTAT on one component, if they're among its attendees.
fn set_status_in(c: &mut Component, my_email: &str, status: AttendeeStatus) {
    for p in c.props_mut() {
        if p.is("ATTENDEE") && is_me(p, my_email) && p.param("PARTSTAT").map(|s| s.eq_ignore_ascii_case(partstat_text(status))) != Some(true) {
            p.set_param("PARTSTAT", &[partstat_text(status)]);
        }
    }
}

/// An iTIP REPLY (RFC 5546) carrying only the user's ATTENDEE with the new PARTSTAT.
pub fn reply(raw: &str, my_email: &str, status: AttendeeStatus) -> Result<String> {
    let root = lines::parse(raw)?;
    let cal = calendar(&root);
    let (mi, _) = find_components(cal, "VEVENT").ok_or_else(|| Error::Invalid("no event in the invitation".into()))?;
    let m = comp(cal, mi);
    let organizer = m.prop("ORGANIZER").ok_or_else(|| Error::Invalid("the invitation has no organiser to reply to".into()))?;
    let uid = m.prop("UID").ok_or_else(|| Error::Invalid("the invitation has no UID".into()))?;

    let mut out = Component::new("VCALENDAR");
    out.insert_prop(Prop::new("VERSION", "2.0"));
    out.insert_prop(Prop::new("PRODID", crate::dav::vcard::PRODID));
    out.insert_prop(Prop::new("METHOD", "REPLY"));
    let rid = m.prop("RECURRENCE-ID");
    if let Some(tzid) = rid.and_then(|r| r.param("TZID")) {
        if let Some(vtz) = cal.comps().find(|c| c.is("VTIMEZONE") && c.value("TZID").map(|v| v.trim() == tzid.trim()).unwrap_or(false)) {
            out.push_comp(vtz.clone());
        }
    }
    let mut ev = Component::new("VEVENT");
    ev.insert_prop(uid.clone());
    if let Some(r) = rid {
        ev.insert_prop(r.clone());
    }
    ev.insert_prop(Prop::new("DTSTAMP", &tz::now_stamp()));
    ev.insert_prop(Prop::new("SEQUENCE", m.value("SEQUENCE").map(str::trim).filter(|s| !s.is_empty()).unwrap_or("0")));
    ev.insert_prop(organizer.clone());
    let att = match m.all("ATTENDEE").find(|p| is_me(p, my_email)) {
        Some(p) => {
            let mut a = p.clone();
            let params: Vec<Param> = a.params().iter().filter(|x| x.name != "RSVP" && x.name != "PARTSTAT").cloned().collect();
            a.set_params(params);
            a.set_param("PARTSTAT", &[partstat_text(status)]);
            a
        }
        None => Prop::new("ATTENDEE", &format!("mailto:{}", my_email.trim())).with_params(vec![Param { name: "PARTSTAT".into(), values: vec![partstat_text(status).into()] }]),
    };
    ev.insert_prop(att);
    if let Some(s) = m.prop("SUMMARY") {
        ev.insert_prop(s.clone());
    }
    out.push_comp(ev);
    Ok(out.serialize())
}

/// Record the user's answer in the stored event: only their PARTSTAT changes, in the
/// series and every override they're listed in.
pub fn set_my_status(raw: &str, my_email: &str, status: AttendeeStatus) -> Result<String> {
    let mut root = lines::parse(raw)?;
    let cal = calendar_mut(&mut root);
    let mut found = false;
    for n in cal.nodes.iter_mut() {
        let Node::Comp(c) = n else { continue };
        if !c.is("VEVENT") {
            continue;
        }
        for p in c.props_mut() {
            if p.is("ATTENDEE") && is_me(p, my_email) {
                found = true;
                if p.param("PARTSTAT").map(|s| s.eq_ignore_ascii_case(partstat_text(status))) != Some(true) {
                    p.set_param("PARTSTAT", &[partstat_text(status)]);
                }
            }
        }
    }
    if !found {
        return Err(Error::Invalid(format!("{my_email} isn't an attendee of this event")));
    }
    Ok(root.serialize())
}


/// The invitation as a calendar object to store: the iTIP METHOD removed (RFC 4791 doesn't
/// allow it in a calendar resource), everything else exactly as received.
pub fn without_method(raw: &str) -> Result<String> {
    let mut root = lines::parse(raw)?;
    calendar_mut(&mut root).remove_all("METHOD");
    Ok(root.serialize())
}

/// The main event's SEQUENCE (0 when absent or unreadable): how many times the organiser
/// has changed the meeting.
pub fn sequence(raw: &str) -> i64 {
    let Ok(root) = lines::parse(raw) else { return 0 };
    let cal = calendar(&root);
    find_components(cal, "VEVENT")
        .and_then(|(mi, _)| comp(cal, mi).value("SEQUENCE").and_then(|v| v.trim().parse().ok()))
        .unwrap_or(0)
}

/// Which of `my_emails` is an attendee of the invitation (in the series or any override),
/// if any.
pub fn my_attendee_email(raw: &str, my_emails: &[String]) -> Option<String> {
    let root = lines::parse(raw).ok()?;
    let cal = calendar(&root);
    let found = cal
        .comps()
        .filter(|c| c.is("VEVENT"))
        .flat_map(|c| c.all("ATTENDEE"))
        .map(email_of)
        .find(|e| my_emails.iter().any(|m| m.trim().eq_ignore_ascii_case(e.trim())));
    found
}
