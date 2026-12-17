//! Meetings the user organises: sending them, changing them, cancelling them, and keeping
//! track of the answers. OtherLook does the scheduling itself, by email, as classic Outlook
//! does with a server that isn't Exchange: the calendar copy is written with ORGANIZER and
//! ATTENDEE lines and pushed with `Schedule-Reply: F` (so Nextcloud never mails anyone),
//! and the invitations, updates and cancellations go out from the organiser's mail account
//! as iMIP messages (RFC 6047), sent by [`crate::Engine`].
//!
//! Everything here works on the store only. Saving prepares the mail ([`MeetingChange`]);
//! the engine sends it. Every other path (`ops::save_event`, the MCP server) still refuses
//! to add or change attendees.

use super::ical::{self, itip};
use super::ops::{self, Attendees};
use crate::dav_model::*;
use crate::model::{Account, Address};
use crate::store::dav::ObjKind;
use crate::store::{NewMeetingMail, Store};
use crate::{Error, Result};

/// The setting that turns automatic tracking of meeting responses on or off ("false" turns
/// it off; on when unset).
pub const AUTO_TRACK_REPLIES_SETTING: &str = "calendar.autoTrackReplies";

/// One message to send about a meeting.
#[derive(Debug, Clone)]
pub struct MeetingMail {
    /// "REQUEST" or "CANCEL".
    pub method: String,
    /// Required attendees.
    pub to: Vec<Address>,
    /// Optional attendees.
    pub cc: Vec<Address>,
    pub subject: String,
    /// The iTIP object.
    pub ics: String,
    /// The meeting (or the occurrence) the message is about, for its text.
    pub event: Event,
    pub organizer: Address,
    /// An update to a meeting the attendees already had, not a first invitation.
    pub update: bool,
}

impl MeetingMail {
    /// Every recipient's address.
    pub fn recipients(&self) -> Vec<String> {
        self.to.iter().chain(&self.cc).map(|a| a.email.trim().to_string()).collect()
    }
}

/// What a save or cancellation came to: the event and the mail to send from `account_id`.
#[derive(Debug, Clone)]
pub struct MeetingChange {
    pub event_id: i64,
    pub account_id: i64,
    /// The meeting's UID, which its queued mail is filed under.
    pub uid: String,
    pub mails: Vec<MeetingMail>,
}

fn same(a: &str, b: &str) -> bool {
    a.trim().eq_ignore_ascii_case(b.trim())
}

/// An address an invitation can go to: something@domain, nothing that could break a header.
fn valid_email(e: &str) -> bool {
    let e = e.trim();
    let Some((local, domain)) = e.rsplit_once('@') else { return false };
    !local.is_empty()
        && !domain.is_empty()
        && !e.chars().any(|c| c.is_whitespace() || c.is_control() || matches!(c, '<' | '>' | ',' | ';' | '"' | '(' | ')'))
}

/// The attendees as chosen, tidied: trimmed, each address once, the organiser left out;
/// refused if an address isn't one.
fn clean_attendees(list: &[Attendee], organizer: Option<&str>) -> Result<Vec<Attendee>> {
    let mut out: Vec<Attendee> = Vec::new();
    for a in list {
        let email = a.email.trim();
        if email.is_empty() || organizer.is_some_and(|o| same(o, email)) {
            continue;
        }
        if !valid_email(email) {
            return Err(Error::Invalid(format!("\"{email}\" isn't an email address. Check the attendees.")));
        }
        if out.iter().any(|x| same(&x.email, email)) {
            continue;
        }
        let role = if a.role.trim().eq_ignore_ascii_case(itip::OPT_PARTICIPANT) { itip::OPT_PARTICIPANT } else { itip::REQ_PARTICIPANT };
        out.push(Attendee {
            name: a.name.as_deref().map(str::trim).filter(|n| !n.is_empty()).map(String::from),
            email: email.to_string(),
            status: AttendeeStatus::NeedsAction,
            role: role.into(),
        });
    }
    Ok(out)
}

fn address_of(a: &Attendee) -> Address {
    Address { name: a.name.clone().filter(|n| !n.trim().is_empty()), email: a.email.trim().to_string() }
}

/// Why a meeting's mail can't go: no mail account is its organiser.
pub fn not_organiser_account(organizer: &str) -> String {
    format!(
        "None of your mail accounts is this meeting's organiser ({}), so OtherLook can't send its invitations, updates or cancellations. \
         If that's another address of one of your accounts, add it to that account's aliases.",
        organizer.trim()
    )
}

/// The mail account a meeting's messages go from: the one whose address is the
/// organiser's, else the one with the organiser among its own aliases
/// ([`crate::store::dav::ACCOUNT_ALIASES_PREFIX`]). Never any other account: mail about a
/// meeting from someone who isn't its organiser would be wrong (and its replies would go
/// astray), so with no such account it's refused ([`not_organiser_account`]).
pub(crate) fn sending_account(store: &Store, organizer: &str) -> Result<Account> {
    let accounts = store.list_accounts()?;
    if let Some(a) = accounts.iter().find(|a| same(&a.email, organizer)) {
        return Ok(a.clone());
    }
    for a in accounts {
        if store.account_aliases(a.id)?.iter().any(|x| same(x, organizer)) {
            return Ok(a);
        }
    }
    Err(Error::Invalid(not_organiser_account(organizer)))
}

/// The From of a meeting message: the organiser's address (the account's own, or one of
/// its aliases), with the account's display name.
pub(crate) fn from_address(account: &Account, organizer: &Address) -> Address {
    Address { name: display(account).or_else(|| organizer.name.clone()), email: organizer.email.trim().to_string() }
}

fn display(a: &Account) -> Option<String> {
    Some(a.display_name.trim().to_string()).filter(|n| !n.is_empty())
}

/// The other people on the meeting (or occurrence `rid`): everyone but the organiser.
fn others(raw: &str, rid: Option<i64>, organizer: &str) -> Result<Vec<Attendee>> {
    Ok(itip::attendees_of(raw, rid)?.into_iter().filter(|a| !same(&a.email, organizer)).collect())
}

fn title_of(e: &Event) -> &str {
    let t = e.title.trim();
    if t.is_empty() {
        "(no title)"
    } else {
        t
    }
}

fn split_roles(people: &[Attendee]) -> (Vec<Address>, Vec<Address>) {
    let (opt, req): (Vec<&Attendee>, Vec<&Attendee>) = people.iter().partition(|a| a.role.eq_ignore_ascii_case(itip::OPT_PARTICIPANT));
    (req.into_iter().map(address_of).collect(), opt.into_iter().map(address_of).collect())
}

/// Why a meeting's change can't be for "this and all following": that splits the series
/// into two, and the new one would be a new meeting nobody was invited to.
const MEETING_NOT_SPLIT: &str =
    "This is a meeting with other people, so it can't be split into two series here; change this occurrence or the whole series instead";

/// A save of a meeting worked out before anything is written: who organises it, who's on
/// it, which occurrence it's about and the account its mail goes from.
struct Plan {
    id: Option<i64>,
    collection_id: i64,
    uid: String,
    /// The event's own fields, people left out (they're set by `itip::set_attendees`).
    plain: Event,
    organizer: Address,
    wanted: Vec<Attendee>,
    rid: Option<i64>,
    scope: EditScope,
    me: Vec<String>,
    account: Account,
}

impl Plan {
    /// The text the stored event (`raw`; None for a new one) becomes.
    fn text(&self, raw: Option<&str>) -> Result<String> {
        let text = ical::apply_event_for(raw, &self.plain, self.scope, &self.me)?;
        let text = match self.rid {
            Some(r) => itip::ensure_override(&text, r)?,
            None => text,
        };
        itip::set_attendees(&text, raw, self.rid, &self.organizer, &self.wanted)
    }
}

/// Checks a save of a meeting and works out what it means (see [`save_meeting`]).
fn plan(store: &Store, event: &Event, account_id: i64, scope: EditScope) -> Result<Plan> {
    let mut e = event.clone();
    if scope == EditScope::ThisAndFollowing {
        return Err(Error::Invalid(MEETING_NOT_SPLIT.into()));
    }
    if scope == EditScope::ThisOccurrence && e.recurrence_id.is_none() {
        return Err(Error::Invalid("Choose which occurrence to change".into()));
    }
    if e.end < e.start {
        return Err(Error::Invalid("The meeting ends before it starts".into()));
    }
    let me = store.my_emails()?;
    let chosen = store.get_account(account_id)?;
    let stored = match e.id {
        Some(id) => Some(store.live_object(id, ObjKind::Event)?),
        None => None,
    };
    let old_raw = stored.as_ref().map(|o| o.raw.clone());
    // The organiser: the stored one (who must be the user), else the From account.
    let organizer = match old_raw.as_deref() {
        Some(raw) if itip::organised_by_others(raw, &me) => return Err(Error::Invalid(ops::NOT_YOUR_MEETING.into())),
        Some(raw) => match itip::organizer_email(raw) {
            Some(org) => {
                let name = ical::parse_event(raw, None)?.organizer.and_then(|o| o.name).filter(|n| !n.trim().is_empty());
                let account = store.list_accounts()?.into_iter().find(|a| same(&a.email, &org));
                Address { name: account.as_ref().and_then(display).or(name), email: org }
            }
            None if ops::involves_others(raw) => {
                return Err(Error::Invalid("This event has attendees but no organiser, so OtherLook can't send it.".into()));
            }
            None => Address { name: display(&chosen), email: chosen.email.trim().to_string() },
        },
        None => Address { name: display(&chosen), email: chosen.email.trim().to_string() },
    };
    let wanted = clean_attendees(&e.attendees, Some(&organizer.email))?;
    let was_meeting = old_raw.as_deref().is_some_and(ops::involves_others);
    if wanted.is_empty() && !was_meeting {
        return Err(Error::Invalid("Add at least one attendee to send a meeting invitation.".into()));
    }
    if e.uid.trim().is_empty() {
        e.uid = ops::existing_uid(store, e.id)?.unwrap_or_else(ops::new_uid);
    }
    let recurring = old_raw.as_deref().is_some_and(ops::has_recurrence);
    let rid = match (scope, recurring) {
        (EditScope::ThisOccurrence, true) => e.recurrence_id,
        _ => None,
    };
    let scope = if rid.is_some() { EditScope::ThisOccurrence } else { EditScope::Series };
    let account = sending_account(store, &organizer.email)?;
    let mut plain = e.clone();
    plain.attendees.clear();
    plain.organizer = None;
    Ok(Plan { id: e.id, collection_id: e.collection_id, uid: e.uid, plain, organizer, wanted, rid, scope, me, account })
}

/// Saves a meeting the user organises and prepares the mail about it: a new one
/// (`event.id` None, or an appointment getting its first attendees) or a change to one, to
/// the series or, with `ThisOccurrence`, to occurrence `event.recurrence_id` alone.
///
/// The stored event gets ORGANIZER (the From account `account_id` for a new meeting) and
/// the attendees in `event.attendees` (role REQ- or OPT-PARTICIPANT; everyone new
/// NEEDS-ACTION with RSVP=TRUE, the organiser an ATTENDEE too, ACCEPTED), and is pushed
/// with `Schedule-Reply: F`. A change moves SEQUENCE on.
///
/// `notify` says who's mailed: with `All`, a METHOD:REQUEST to everyone invited (just the
/// occurrence for a `ThisOccurrence` change) and a METHOD:CANCEL to anyone taken off; with
/// `AddedOrRemoved`, only the newly invited and those taken off; with `None`, nobody.
///
/// The mail is worked out from the stored event and its new text before either is
/// written, then built and kept in the meeting mail table in the same transaction that
/// writes the event, so it goes exactly as worked out here however many tries that takes
/// (`crate::meeting_mail`).
///
/// Refused for a meeting someone else organises ([`ops::NOT_YOUR_MEETING`]), for a new
/// meeting with no attendees, and for an attendee address that isn't one.
pub fn save_meeting(store: &Store, event: &Event, account_id: i64, scope: EditScope, notify: MeetingNotify) -> Result<MeetingChange> {
    let p = plan(store, event, account_id, scope)?;
    store.transaction(|s| {
        let mut mails: Vec<MeetingMail> = Vec::new();
        let id = ops::save_object_with(s, p.collection_id, p.id, ObjKind::Event, &p.uid, Attendees::Organiser, |raw| {
            let text = p.text(raw)?;
            mails = mails_for_save(raw, &text, p.rid, &p.organizer, notify)?;
            Ok(text)
        })?;
        let change = MeetingChange { event_id: id, account_id: p.account.id, uid: p.uid.clone(), mails };
        queue_mails(s, &change)?;
        Ok(change)
    })
}

/// Whether saving `event` would change the stored meeting at all (its calendar, its
/// fields or its people). A new meeting always would.
pub fn meeting_would_change(store: &Store, event: &Event, account_id: i64, scope: EditScope) -> Result<bool> {
    let Some(id) = event.id else { return Ok(true) };
    let p = plan(store, event, account_id, scope)?;
    let o = store.live_object(id, ObjKind::Event)?;
    if o.collection_id != p.collection_id {
        return Ok(true);
    }
    let text = p.text(Some(&o.raw))?;
    let normal = |t: &str| ical::lines::parse(t).map(|c| c.serialize());
    Ok(normal(&text)? != normal(&o.raw)?)
}

/// The UID of meeting `event` when sending it again is only a retry: some of its mail
/// hasn't gone yet and nothing else has changed since. None otherwise.
pub fn pending_retry(store: &Store, event: &Event, account_id: i64, scope: EditScope) -> Result<Option<String>> {
    let Some(id) = event.id else { return Ok(None) };
    let uid = store.live_object(id, ObjKind::Event)?.uid;
    if !store.has_pending_meeting_mail(&uid)? || meeting_would_change(store, event, account_id, scope)? {
        return Ok(None);
    }
    Ok(Some(uid))
}

/// Builds each message of `change` from its account and keeps it in the meeting mail
/// table, to be sent (and marked as it goes) by `crate::meeting_mail`.
pub(crate) fn queue_mails(store: &Store, change: &MeetingChange) -> Result<()> {
    if change.mails.is_empty() {
        return Ok(());
    }
    let account = store.get_account(change.account_id)?;
    for mail in &change.mails {
        let from = from_address(&account, &mail.organizer);
        let (text, html) = mail_body(mail);
        let raw = crate::mime::build_meeting_mail(&from, &mail.to, &mail.cc, &mail.subject, &text, &html, &mail.method, &mail.ics)?;
        store.insert_meeting_mail(&NewMeetingMail {
            event_uid: change.uid.clone(),
            event_id: Some(change.event_id),
            account_id: account.id,
            method: mail.method.clone(),
            subject: mail.subject.clone(),
            envelope_from: account.email.trim().to_string(),
            recipients: mail.recipients(),
            raw,
        })?;
    }
    Ok(())
}
/// The REQUEST and CANCEL a save calls for (see [`save_meeting`]).
fn mails_for_save(old: Option<&str>, new: &str, rid: Option<i64>, organizer: &Address, notify: MeetingNotify) -> Result<Vec<MeetingMail>> {
    let org = organizer.email.as_str();
    let before = match old {
        Some(o) => others(o, rid, org)?,
        None => Vec::new(),
    };
    let after = others(new, rid, org)?;
    let had = |e: &str| before.iter().any(|b| same(&b.email, e));
    let added: Vec<Attendee> = after.iter().filter(|a| !had(&a.email)).cloned().collect();
    let removed: Vec<Attendee> = before.iter().filter(|b| !after.iter().any(|a| same(&a.email, &b.email))).cloned().collect();
    let invite: Vec<Attendee> = match notify {
        MeetingNotify::All => after.clone(),
        MeetingNotify::AddedOrRemoved => added,
        MeetingNotify::None => Vec::new(),
    };
    let uninvite: Vec<Attendee> = if notify == MeetingNotify::None { Vec::new() } else { removed };
    let mut mails = Vec::new();
    // A first invitation to everyone on a new meeting (or an appointment made one).
    let update = old.is_some_and(ops::involves_others);
    if !invite.is_empty() {
        let event = ical::parse_event(new, rid)?;
        let (to, cc) = split_roles(&invite);
        let subject = if update { format!("Updated invitation: {}", title_of(&event)) } else { format!("Invitation: {}", title_of(&event)) };
        mails.push(MeetingMail {
            method: "REQUEST".into(),
            to,
            cc,
            subject,
            ics: itip::request(new, rid)?,
            event,
            organizer: organizer.clone(),
            update,
        });
    }
    if let (Some(old), false) = (old, uninvite.is_empty()) {
        let event = ical::parse_event(old, rid)?;
        let emails: Vec<String> = uninvite.iter().map(|a| a.email.clone()).collect();
        let (to, cc) = split_roles(&uninvite);
        mails.push(MeetingMail {
            method: "CANCEL".into(),
            to,
            cc,
            subject: format!("Cancelled: {}", title_of(&event)),
            ics: itip::cancel(old, rid, &emails, itip::sequence_of(new, rid)?)?,
            event,
            organizer: organizer.clone(),
            update: true,
        });
    }
    Ok(mails)
}

/// The occurrence a cancellation or deletion is about: `recurrence_id` for `ThisOccurrence`
/// on a recurring event, else None (the whole meeting).
fn cancel_target(raw: &str, recurrence_id: Option<i64>, scope: EditScope) -> Result<Option<i64>> {
    match scope {
        EditScope::ThisAndFollowing => Err(Error::Invalid(
            "A meeting's later occurrences can't be cancelled on their own here; cancel this occurrence or the whole series instead".into(),
        )),
        EditScope::ThisOccurrence if ops::has_recurrence(raw) => {
            recurrence_id.map(Some).ok_or_else(|| Error::Invalid("Choose which occurrence to cancel".into()))
        }
        _ => Ok(None),
    }
}

/// Prepares the cancellation of a meeting the user organises, or of one occurrence of it:
/// a METHOD:CANCEL (STATUS:CANCELLED, SEQUENCE past the stored one) to everyone on it.
/// Nothing changes yet: send it, then [`commit_cancel`], so a cancellation that couldn't be
/// sent leaves the meeting as it was.
pub fn prepare_cancel(store: &Store, id: i64, recurrence_id: Option<i64>, scope: EditScope) -> Result<MeetingChange> {
    let o = store.live_object(id, ObjKind::Event)?;
    ops::writable(store, o.collection_id, ObjKind::Event)?;
    let me = store.my_emails()?;
    let org = match itip::organizer_email(&o.raw) {
        Some(org) if !itip::organised_by_others(&o.raw, &me) => org,
        _ => return Err(Error::Invalid(ops::NOT_YOUR_MEETING.into())),
    };
    let rid = cancel_target(&o.raw, recurrence_id, scope)?;
    let people = others(&o.raw, rid, &org)?;
    // Past the series' and the occurrence's own, as removing the occurrence moves the
    // series' on by one.
    let sequence = match rid {
        None => itip::sequence_of(&o.raw, None)? + 1,
        Some(r) => (itip::sequence_of(&o.raw, Some(r))? + 1).max(itip::sequence_of(&o.raw, None)? + 1),
    };
    let event = ical::parse_event(&o.raw, rid)?;
    let organizer = Address { name: event.organizer.as_ref().and_then(|a| a.name.clone()), email: org.clone() };
    let account = sending_account(store, &org)?;
    let mut mails = Vec::new();
    if !people.is_empty() {
        let emails: Vec<String> = people.iter().map(|a| a.email.clone()).collect();
        let (to, cc) = split_roles(&people);
        mails.push(MeetingMail {
            method: "CANCEL".into(),
            to,
            cc,
            subject: format!("Cancelled: {}", title_of(&event)),
            ics: itip::cancel(&o.raw, rid, &emails, sequence)?,
            event,
            organizer,
            update: true,
        });
    }
    Ok(MeetingChange { event_id: id, account_id: account.id, uid: o.uid.clone(), mails })
}

/// Removes a cancelled meeting from the calendar (or, for one occurrence, adds an EXDATE),
/// quietly: pushed with `Schedule-Reply: F`.
pub fn commit_cancel(store: &Store, id: i64, recurrence_id: Option<i64>, scope: EditScope) -> Result<()> {
    let o = store.live_object(id, ObjKind::Event)?;
    match cancel_target(&o.raw, recurrence_id, scope)? {
        Some(r) => ops::delete_event(store, id, Some(r), EditScope::ThisOccurrence),
        None => ops::delete_event(store, id, None, EditScope::Series),
    }
}

// ------------------------------------------------------------------- replies

/// Whether responses are tracked as they arrive (the setting [`AUTO_TRACK_REPLIES_SETTING`]).
pub fn auto_track_enabled(store: &Store) -> Result<bool> {
    let v = store.get_setting(AUTO_TRACK_REPLIES_SETTING)?.unwrap_or_default();
    Ok(!matches!(v.trim().to_ascii_lowercase().as_str(), "false" | "0" | "off" | "no"))
}

/// The response in email `message_id` and what it means for the tracking, plus the new
/// text when it would change it. None when the email has no METHOD:REPLY.
fn reply_in(store: &Store, message_id: i64) -> Result<Option<(MeetingReply, Option<String>)>> {
    let raw = store.get_raw(message_id)?;
    let Some(ics) = crate::mime::calendar_part(&raw) else { return Ok(None) };
    let Ok(shown) = itip::parse_reply(&ics) else { return Ok(None) };
    let from = store.get_message(message_id)?.summary.from_email;
    let me = store.my_emails()?;
    let mut reply = MeetingReply {
        event_id: None,
        recurrence_id: shown.recurrence_id,
        title: shown.title.clone(),
        attendee: shown.attendee.clone(),
        comment: shown.comment.clone(),
        tracked: false,
        problem: None,
    };
    let Some(id) = store.event_id_by_uid(&shown.uid)? else {
        reply.problem = Some("This meeting isn't in your calendar, so there's no tracking to update.".into());
        return Ok(Some((reply, None)));
    };
    let stored = store.live_object(id, ObjKind::Event)?;
    reply.event_id = Some(id);
    if let Ok(e) = ical::parse_event(&stored.raw, None) {
        if !e.title.trim().is_empty() {
            reply.title = e.title;
        }
    }
    match itip::apply_reply(&stored.raw, &ics, &from, &me) {
        Ok((text, answer)) => {
            reply.recurrence_id = answer.recurrence_id;
            reply.attendee = answer.attendee;
            reply.tracked = text.is_none();
            // The name the organiser invited them under, if the reply has none.
            if reply.attendee.name.is_none() {
                reply.attendee.name = itip::attendees_of(&stored.raw, None)
                    .ok()
                    .and_then(|l| l.into_iter().find(|a| same(&a.email, &reply.attendee.email)))
                    .and_then(|a| a.name);
            }
            Ok(Some((reply, text)))
        }
        Err(Error::Invalid(why)) => {
            reply.problem = Some(why);
            Ok(Some((reply, None)))
        }
        Err(e) => Err(e),
    }
}

/// An attendee's response in email `message_id`, for the organiser's bar: who answered
/// what, whether the meeting's tracking already shows it, and if it can't, why. None when
/// the email carries no METHOD:REPLY.
pub fn meeting_reply_for_message(store: &Store, message_id: i64) -> Result<Option<MeetingReply>> {
    Ok(reply_in(store, message_id)?.map(|(r, _)| r))
}

/// "Update tracking": records the response in email `message_id` in the meeting (that
/// attendee's PARTSTAT; see [`itip::apply_reply`] for the checks, the sender's address
/// above all), pushed with `Schedule-Reply: F`. Refused with the reason when it can't be.
pub fn track_meeting_reply(store: &Store, message_id: i64) -> Result<MeetingReply> {
    let (mut reply, text) =
        reply_in(store, message_id)?.ok_or_else(|| Error::Invalid("This message isn't a meeting response".into()))?;
    if let Some(why) = &reply.problem {
        return Err(Error::Invalid(why.clone()));
    }
    if let (Some(text), Some(id)) = (text, reply.event_id) {
        let o = store.live_object(id, ObjKind::Event)?;
        ops::save_object_with(store, o.collection_id, Some(id), ObjKind::Event, &o.uid, Attendees::Organiser, |_| Ok(text))?;
    }
    reply.tracked = true;
    Ok(reply)
}

/// Tracks the response in a newly arrived email when the setting allows (see
/// [`track_meeting_reply`]); true if the tracking changed. Emails that aren't responses,
/// or can't be tracked, are left alone.
pub fn auto_track(store: &Store, message_id: i64) -> Result<bool> {
    if !auto_track_enabled(store)? {
        return Ok(false);
    }
    match reply_in(store, message_id)? {
        Some((reply, Some(_))) if reply.problem.is_none() => {
            track_meeting_reply(store, message_id)?;
            Ok(true)
        }
        Some((reply, _)) => {
            if let Some(why) = reply.problem {
                log::info!("dav: meeting response in message {message_id} not tracked: {why}");
            }
            Ok(false)
        }
        None => Ok(false),
    }
}

// ---------------------------------------------------------------- mail text

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

fn person_text(a: &Address) -> String {
    match a.name.as_deref().map(str::trim).filter(|n| !n.is_empty()) {
        Some(n) => format!("{n} <{}>", a.email),
        None => a.email.clone(),
    }
}

fn person_name(a: &Address) -> String {
    a.name.as_deref().map(str::trim).filter(|n| !n.is_empty()).unwrap_or(&a.email).to_string()
}

/// When the meeting is, in its own time zone (the user's for a floating one), e.g.
/// "Tuesday 10 November 2026, 10:00 to 11:00 (GMT)".
pub fn when_text(e: &Event) -> String {
    use chrono::{TimeZone, Utc};
    let day = |t: chrono::DateTime<Utc>| t.format("%A %-d %B %Y").to_string();
    if e.all_day {
        let start = Utc.timestamp_opt(e.start, 0).single().unwrap_or_default();
        let last = Utc.timestamp_opt((e.end - 86_400).max(e.start), 0).single().unwrap_or_default();
        return if last.date_naive() == start.date_naive() {
            format!("{} (all day)", day(start))
        } else {
            format!("{} to {} (all day)", day(start), day(last))
        };
    }
    let zone: chrono_tz::Tz = e
        .timezone
        .as_deref()
        .or(super::ical::tz::local_zone_name().as_deref())
        .and_then(|z| z.parse().ok())
        .unwrap_or(chrono_tz::UTC);
    let (Some(s), Some(t)) = (zone.timestamp_opt(e.start, 0).single(), zone.timestamp_opt(e.end, 0).single()) else {
        return String::new();
    };
    let s_day = s.format("%A %-d %B %Y").to_string();
    let t_day = t.format("%A %-d %B %Y").to_string();
    if s_day == t_day {
        format!("{s_day}, {} to {} ({})", s.format("%H:%M"), t.format("%H:%M"), s.format("%Z"))
    } else {
        format!("{s_day} {} to {t_day} {} ({})", s.format("%H:%M"), t.format("%H:%M"), s.format("%Z"))
    }
}

fn repeat_text(r: &Repeat) -> String {
    if let Some(raw) = r.raw_rule.as_deref().filter(|s| !s.trim().is_empty()) {
        return format!("Repeats ({raw})");
    }
    let n = r.interval.max(1);
    let unit = match r.freq {
        RepeatFreq::Daily => ("day", "days"),
        RepeatFreq::Weekly => ("week", "weeks"),
        RepeatFreq::Monthly => ("month", "months"),
        RepeatFreq::Yearly => ("year", "years"),
    };
    let every = if n == 1 { format!("Every {}", unit.0) } else { format!("Every {n} {}", unit.1) };
    match r.count {
        Some(c) => format!("{every}, {c} times"),
        None => every,
    }
}

/// The plain-text and HTML parts of a meeting message: what's happened ("You're invited",
/// "This meeting has changed", "This meeting has been cancelled"), when and where, who
/// organises it and the meeting's notes.
pub fn mail_body(m: &MeetingMail) -> (String, String) {
    let e = &m.event;
    let org = person_name(&m.organizer);
    let one = e.recurrence_id.is_some();
    let (headline, lead) = match (m.method.as_str(), m.update) {
        ("CANCEL", _) if one => ("This occurrence has been cancelled".to_string(), format!("{org} has cancelled one occurrence of this meeting.")),
        ("CANCEL", _) => ("This meeting has been cancelled".to_string(), format!("{org} has cancelled this meeting.")),
        (_, true) if one => ("This occurrence has changed".to_string(), format!("{org} has changed one occurrence of this meeting.")),
        (_, true) => ("This meeting has changed".to_string(), format!("{org} has updated this meeting.")),
        _ => (format!("You're invited: {}", title_of(e)), format!("{org} has invited you to a meeting.")),
    };
    let mut rows: Vec<(&str, String)> = vec![("Title", title_of(e).to_string()), ("When", when_text(e))];
    if let Some(r) = e.repeat.as_ref().filter(|_| !one) {
        rows.push(("Repeats", repeat_text(r)));
    }
    if !e.location.trim().is_empty() {
        rows.push(("Where", e.location.trim().to_string()));
    }
    rows.push(("Organiser", person_text(&m.organizer)));
    let mut text = format!("{headline}\r\n\r\n{lead}\r\n\r\n");
    for (k, v) in &rows {
        text.push_str(&format!("{k}: {v}\r\n"));
    }
    let notes = e.description.trim();
    if !notes.is_empty() && m.method != "CANCEL" {
        text.push_str(&format!("\r\n{}\r\n", notes.replace("\r\n", "\n").replace('\n', "\r\n")));
    }
    let mut html = String::from("<!DOCTYPE html><html><body style=\"font-family:Segoe UI,Arial,sans-serif;font-size:14px;color:#242424\">");
    html.push_str(&format!("<h2 style=\"font-size:18px;font-weight:600;margin:0 0 8px\">{}</h2>", html_escape(&headline)));
    html.push_str(&format!("<p style=\"margin:0 0 12px\">{}</p><table style=\"border-collapse:collapse\">", html_escape(&lead)));
    for (k, v) in &rows {
        html.push_str(&format!(
            "<tr><td style=\"padding:2px 16px 2px 0;color:#616161;vertical-align:top\">{}</td><td style=\"padding:2px 0\">{}</td></tr>",
            html_escape(k),
            html_escape(v)
        ));
    }
    html.push_str("</table>");
    if !notes.is_empty() && m.method != "CANCEL" {
        html.push_str(&format!("<p style=\"margin:12px 0 0;white-space:pre-wrap\">{}</p>", html_escape(notes)));
    }
    html.push_str("</body></html>");
    (text, html)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dav::discovery::{Homes, RemoteCollection};
    use crate::model::{FolderRole, NewMessage};
    use crate::store::dav::Dirty;

    const CAL_HOME: &str = "/remote.php/dav/calendars/u/";
    const ORG: &str = "organiser@otherlook.test";
    const ALEX: &str = "alex@otherlook.test";
    const SAM: &str = "sam@otherlook.test";
    const CASEY: &str = "casey@otherlook.test";
    // 2026-11-10 10:00 UTC, a Tuesday.
    const START: i64 = 1_794_304_800;

    /// A store with the organiser's mail account (Inbox) and one writable calendar.
    /// Returns (store, account, inbox, calendar).
    fn setup() -> (Store, i64, i64, i64) {
        super::super::ical::tz::set_test_local_zone(Some(chrono_tz::Europe::London));
        let s = Store::open_in_memory().unwrap();
        let a = s.insert_account(&crate::store::tests::account_input(ORG)).unwrap().id;
        let inbox = s.upsert_folder(a, "INBOX", "Inbox", Some("/"), Some(FolderRole::Inbox)).unwrap();
        let input = DavAccountInput { name: "NC".into(), server_url: "https://nc.example".into(), username: "u".into(), accept_invalid_certs: false };
        let homes = Homes { principal: "/p/".into(), carddav_home: None, caldav_home: Some(CAL_HOME.into()) };
        let acct = s.insert_dav_account(&input, &homes).unwrap();
        let cal = RemoteCollection {
            href: format!("{CAL_HOME}personal/"),
            kind: CollectionKind::Calendar,
            name: "personal".into(),
            color: None,
            read_only: false,
            supports_events: true,
            supports_tasks: true,
            ctag: None,
            sync_token: None,
        };
        s.apply_collection_list(acct.id, "https://nc.example", &[cal]).unwrap();
        let personal = s.list_collections(None).unwrap()[0].id;
        (s, a, inbox, personal)
    }

    fn person(email: &str, optional: bool) -> Attendee {
        Attendee {
            name: Some(email.split('@').next().unwrap().to_string()),
            email: email.into(),
            status: AttendeeStatus::NeedsAction,
            role: if optional { itip::OPT_PARTICIPANT } else { itip::REQ_PARTICIPANT }.into(),
        }
    }

    fn meeting(cal: i64, people: Vec<Attendee>, weekly: bool) -> Event {
        Event {
            id: None,
            collection_id: cal,
            uid: String::new(),
            recurrence_id: None,
            title: "Sample meeting".into(),
            location: "Example Room".into(),
            description: "Sample notes.".into(),
            start: START,
            end: START + 3600,
            all_day: false,
            timezone: Some("Europe/London".into()),
            repeat: weekly.then(|| Repeat { freq: RepeatFreq::Weekly, interval: 1, by_day: vec!["TU".into()], until: None, count: Some(4), raw_rule: None, custom_dates: vec![] }),
            reminders: vec![15],
            extra_reminders: None,
            show_as: "busy".into(),
            attendees: people,
            organizer: None,
        }
    }

    fn emails(list: &[Address]) -> Vec<&str> {
        list.iter().map(|a| a.email.as_str()).collect()
    }

    fn seq_line(ics: &str) -> String {
        ops::unfold(ics).into_iter().find(|l| l.starts_with("SEQUENCE:")).unwrap()
    }

    #[test]
    fn dav_meeting_new_is_sent_to_everyone() {
        let (s, a, _, cal) = setup();
        // Refused: nobody invited, or an address that isn't one.
        let err = save_meeting(&s, &meeting(cal, vec![], false), a, EditScope::Series, MeetingNotify::All).unwrap_err();
        assert!(err.to_string().contains("at least one attendee"), "{err}");
        let err = save_meeting(&s, &meeting(cal, vec![person("not an address", false)], false), a, EditScope::Series, MeetingNotify::All).unwrap_err();
        assert!(err.to_string().contains("isn't an email address"), "{err}");
        // The old path still refuses attendees.
        assert!(ops::save_event(&s, &meeting(cal, vec![person(ALEX, false)], false), EditScope::Series).is_err());

        let people = vec![person(ALEX, false), person(SAM, true), person(ORG, false), person("ALEX@otherlook.test", false)];
        let ch = save_meeting(&s, &meeting(cal, people, false), a, EditScope::Series, MeetingNotify::All).unwrap();
        assert_eq!(ch.account_id, a);
        let o = s.get_object(ch.event_id).unwrap();
        assert_eq!((o.dirty, o.no_schedule), (Dirty::New, true), "pushed with Schedule-Reply: F");
        let e = ops::get_event(&s, ch.event_id, None).unwrap();
        assert_eq!(e.organizer.as_ref().unwrap().email, ORG);
        assert_eq!(e.attendees.len(), 3, "the organiser once, each attendee once: {:?}", e.attendees);
        let mine = e.attendees.iter().find(|x| x.email == ORG).unwrap();
        assert_eq!((mine.status, mine.role.as_str()), (AttendeeStatus::Accepted, "CHAIR"));
        assert_eq!(ch.mails.len(), 1);
        let m = &ch.mails[0];
        assert_eq!((m.method.as_str(), m.subject.as_str(), m.update), ("REQUEST", "Invitation: Sample meeting", false));
        assert_eq!((emails(&m.to), emails(&m.cc)), (vec![ALEX], vec![SAM]));
        assert!(m.ics.contains("METHOD:REQUEST") && m.ics.contains("SEQUENCE:0") && !m.ics.contains("VALARM"), "{}", m.ics);
        assert_eq!(m.organizer.email, ORG);
    }

    #[test]
    fn dav_meeting_updates_and_attendee_changes() {
        let (s, a, _, cal) = setup();
        let ch = save_meeting(&s, &meeting(cal, vec![person(ALEX, false), person(SAM, false)], false), a, EditScope::Series, MeetingNotify::All).unwrap();
        let id = ch.event_id;

        // Moved an hour: everyone gets the update, SEQUENCE 1.
        let mut e = ops::get_event(&s, id, None).unwrap();
        e.start += 3600;
        e.end += 3600;
        let ch = save_meeting(&s, &e, a, EditScope::Series, MeetingNotify::All).unwrap();
        assert_eq!(ch.mails.len(), 1);
        let m = &ch.mails[0];
        assert_eq!((m.method.as_str(), m.subject.as_str(), m.update), ("REQUEST", "Updated invitation: Sample meeting", true));
        assert_eq!(emails(&m.to), vec![ALEX, SAM]);
        assert_eq!(seq_line(&m.ics), "SEQUENCE:1");

        // Sam off, Casey on, and only they hear about it.
        let mut e = ops::get_event(&s, id, None).unwrap();
        e.attendees = vec![person(ALEX, false), person(CASEY, true)];
        let ch = save_meeting(&s, &e, a, EditScope::Series, MeetingNotify::AddedOrRemoved).unwrap();
        let req = ch.mails.iter().find(|m| m.method == "REQUEST").unwrap();
        let can = ch.mails.iter().find(|m| m.method == "CANCEL").unwrap();
        assert_eq!((emails(&req.to), emails(&req.cc)), (vec![], vec![CASEY]));
        assert_eq!(emails(&can.to), vec![SAM]);
        assert_eq!(seq_line(&req.ics), "SEQUENCE:2");
        assert_eq!(seq_line(&can.ics), "SEQUENCE:2");
        assert!(can.ics.contains("STATUS:CANCELLED") && can.ics.contains(SAM) && !can.ics.contains(ALEX), "{}", can.ics);

        // Saved without telling anyone: changed all the same, no mail.
        let mut e = ops::get_event(&s, id, None).unwrap();
        e.title = "Sample meeting (moved)".into();
        let ch = save_meeting(&s, &e, a, EditScope::Series, MeetingNotify::None).unwrap();
        assert!(ch.mails.is_empty());
        assert_eq!(ops::get_event(&s, id, None).unwrap().title, "Sample meeting (moved)");
        assert!(s.get_object(id).unwrap().no_schedule);
        // Ordinary saves still keep the attendees as they are.
        let mut e = ops::get_event(&s, id, None).unwrap();
        e.reminders = vec![30];
        e.attendees.clear();
        ops::save_event(&s, &e, EditScope::Series).unwrap();
        assert_eq!(ops::get_event(&s, id, None).unwrap().attendees.len(), 3);
    }

    #[test]
    fn dav_meeting_someone_elses_is_refused() {
        let (s, a, _, cal) = setup();
        let raw = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:theirs\r\nDTSTAMP:20261101T000000Z\r\n\
DTSTART:20261110T100000Z\r\nDTEND:20261110T110000Z\r\nSUMMARY:Theirs\r\nORGANIZER:mailto:boss@example.com\r\n\
ATTENDEE;PARTSTAT=ACCEPTED:mailto:organiser@otherlook.test\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        let id = ops::put_event_raw(&s, cal, None, raw).unwrap();
        let mut e = ops::get_event(&s, id, None).unwrap();
        e.attendees.push(person(CASEY, false));
        let err = save_meeting(&s, &e, a, EditScope::Series, MeetingNotify::All).unwrap_err();
        assert!(err.to_string().contains(ops::NOT_YOUR_MEETING), "{err}");
        assert!(prepare_cancel(&s, id, None, EditScope::Series).unwrap_err().to_string().contains(ops::NOT_YOUR_MEETING));
        assert_eq!(ops::get_event(&s, id, None).unwrap().attendees.len(), 1, "unchanged");
    }

    #[test]
    fn dav_meeting_one_occurrence_and_cancelling() {
        let (s, a, _, cal) = setup();
        let ch = save_meeting(&s, &meeting(cal, vec![person(ALEX, false), person(SAM, false)], true), a, EditScope::Series, MeetingNotify::All).unwrap();
        let id = ch.event_id;
        let second = START + 7 * 86_400;
        // Just the second occurrence, half an hour later: an update about it alone.
        let mut e = ops::get_event(&s, id, Some(second)).unwrap();
        e.start += 1800;
        e.end += 1800;
        let ch = save_meeting(&s, &e, a, EditScope::ThisOccurrence, MeetingNotify::All).unwrap();
        let m = &ch.mails[0];
        assert!(m.ics.contains("RECURRENCE-ID;TZID=Europe/London:20261117T100000"), "{}", m.ics);
        assert!(!m.ics.contains("RRULE:FREQ=WEEKLY"));
        assert_eq!(seq_line(&m.ics), "SEQUENCE:1");
        assert_eq!(m.event.start, second + 1800);

        // Cancel the third occurrence: a CANCEL for it, then an EXDATE.
        let third = START + 14 * 86_400;
        let ch = prepare_cancel(&s, id, Some(third), EditScope::ThisOccurrence).unwrap();
        assert_eq!(ch.mails.len(), 1);
        let c = &ch.mails[0];
        assert_eq!((c.method.as_str(), c.subject.as_str()), ("CANCEL", "Cancelled: Sample meeting"));
        assert_eq!(emails(&c.to), vec![ALEX, SAM]);
        assert!(c.ics.contains("RECURRENCE-ID;TZID=Europe/London:20261124T100000") && c.ics.contains("STATUS:CANCELLED"), "{}", c.ics);
        assert_eq!(seq_line(&c.ics), "SEQUENCE:1");
        assert!(!s.get_object(id).unwrap().raw.contains("EXDATE"), "nothing changes until it's sent");
        commit_cancel(&s, id, Some(third), EditScope::ThisOccurrence).unwrap();
        let o = s.get_object(id).unwrap();
        assert!(o.raw.contains("EXDATE") && o.no_schedule, "{}", o.raw);
        assert!(ops::list_events(&s, third - 3600, third + 7200).unwrap().is_empty());

        // The moved occurrence has SEQUENCE 1 of its own: cancelling it goes past that.
        let ch = prepare_cancel(&s, id, Some(second), EditScope::ThisOccurrence).unwrap();
        assert_eq!(seq_line(&ch.mails[0].ics), "SEQUENCE:2");

        // The series: a CANCEL without RECURRENCE-ID, then it's deleted quietly.
        let ch = prepare_cancel(&s, id, None, EditScope::Series).unwrap();
        let c = &ch.mails[0];
        assert!(!c.ics.contains("RECURRENCE-ID") && c.ics.contains("RRULE:FREQ=WEEKLY"), "{}", c.ics);
        commit_cancel(&s, id, None, EditScope::Series).unwrap();
        let o = s.get_object(id).unwrap();
        assert_eq!((o.dirty, o.no_schedule), (Dirty::Deleted, true));
    }

    /// "This and all following" splits a series into two; a meeting never is, whichever
    /// way it's asked for, and nothing changes.
    #[test]
    fn dav_meeting_is_never_split() {
        let (s, a, _, cal) = setup();
        let ch = save_meeting(&s, &meeting(cal, vec![person(ALEX, false)], true), a, EditScope::Series, MeetingNotify::All).unwrap();
        let id = ch.event_id;
        let before = s.get_object(id).unwrap().raw;
        let second = START + 7 * 86_400;
        let mut e = ops::get_event(&s, id, Some(second)).unwrap();
        e.title = "Changed".into();
        for err in [
            save_meeting(&s, &e, a, EditScope::ThisAndFollowing, MeetingNotify::All).unwrap_err(),
            ops::save_event(&s, &e, EditScope::ThisAndFollowing).unwrap_err(),
            prepare_cancel(&s, id, Some(second), EditScope::ThisAndFollowing).unwrap_err(),
            commit_cancel(&s, id, Some(second), EditScope::ThisAndFollowing).unwrap_err(),
            ops::delete_event(&s, id, Some(second), EditScope::ThisAndFollowing).unwrap_err(),
        ] {
            assert!(matches!(err, Error::Invalid(_)), "{err}");
        }
        assert_eq!(s.get_object(id).unwrap().raw, before, "unchanged");
    }

    fn store_mail(s: &Store, account: i64, inbox: i64, uid: u32, raw: Vec<u8>) -> i64 {
        s.upsert_message(&NewMessage {
            account_id: account,
            folder_id: inbox,
            uid: Some(uid),
            is_read: false,
            is_flagged: false,
            is_draft: false,
            is_answered: false,
            size: raw.len() as u32,
            internal_date: 0,
            parsed: crate::mime::parse(&raw),
            raw,
        })
        .unwrap()
    }

    /// A REPLY email from `from`, answering for `attendee`.
    #[allow(clippy::too_many_arguments)]
    fn deliver_reply(s: &Store, account: i64, inbox: i64, uid: u32, from: &str, attendee: &str, status: &str, meeting_uid: &str) -> i64 {
        deliver_reply_at(s, account, inbox, uid, from, attendee, status, meeting_uid, "20261105T000000Z", 0)
    }

    /// [`deliver_reply`] with its DTSTAMP and SEQUENCE.
    #[allow(clippy::too_many_arguments)]
    fn deliver_reply_at(
        s: &Store,
        account: i64,
        inbox: i64,
        uid: u32,
        from: &str,
        attendee: &str,
        status: &str,
        meeting_uid: &str,
        stamp: &str,
        sequence: i64,
    ) -> i64 {
        let ics = [
            "BEGIN:VCALENDAR".to_string(),
            "VERSION:2.0".into(),
            "PRODID:-//Test//EN".into(),
            "METHOD:REPLY".into(),
            "BEGIN:VEVENT".into(),
            format!("UID:{meeting_uid}"),
            format!("DTSTAMP:{stamp}"),
            format!("SEQUENCE:{sequence}"),
            format!("ORGANIZER:mailto:{ORG}"),
            format!("ATTENDEE;PARTSTAT={status}:mailto:{attendee}"),
            "END:VEVENT".into(),
            "END:VCALENDAR".into(),
        ]
        .join("\r\n");
        let head = [
            format!("From: Sample Sender <{from}>"),
            format!("To: {ORG}"),
            "Subject: Accepted: Sample meeting".into(),
            format!("Message-ID: <reply-{uid}@example.com>"),
            "MIME-Version: 1.0".into(),
            "Content-Type: multipart/alternative; boundary=bnd".into(),
        ]
        .join("\r\n");
        let body = ["--bnd", "Content-Type: text/plain", "", "Answered.", "--bnd", "Content-Type: text/calendar; method=REPLY; charset=utf-8", "", &ics, "--bnd--", ""].join("\r\n");
        store_mail(s, account, inbox, uid, format!("{head}\r\n\r\n{body}").into_bytes())
    }

    #[test]
    fn dav_meeting_replies_are_tracked() {
        let (s, a, inbox, cal) = setup();
        let ch = save_meeting(&s, &meeting(cal, vec![person(ALEX, false), person(SAM, false)], false), a, EditScope::Series, MeetingNotify::All).unwrap();
        let id = ch.event_id;
        let uid = s.get_object(id).unwrap().uid;
        let status = |who: &str| ops::get_event(&s, id, None).unwrap().attendees.into_iter().find(|x| x.email == who).unwrap().status;

        // Shown with "Update tracking", applied when asked.
        let m = deliver_reply(&s, a, inbox, 1, ALEX, ALEX, "ACCEPTED", &uid);
        let r = meeting_reply_for_message(&s, m).unwrap().expect("a response");
        assert_eq!((r.event_id, r.tracked, r.problem.as_deref()), (Some(id), false, None));
        assert_eq!((r.attendee.email.as_str(), r.attendee.status, r.title.as_str()), (ALEX, AttendeeStatus::Accepted, "Sample meeting"));
        assert_eq!(r.attendee.name.as_deref(), Some("alex"), "the name it was invited under");
        let before = s.get_object(id).unwrap().raw;
        let r = track_meeting_reply(&s, m).unwrap();
        assert!(r.tracked);
        assert_eq!(status(ALEX), AttendeeStatus::Accepted);
        assert_eq!(status(SAM), AttendeeStatus::NeedsAction);
        let o = s.get_object(id).unwrap();
        assert!(o.no_schedule, "pushed with Schedule-Reply: F");
        assert_eq!(seq_line(&o.raw), seq_line(&before), "tracking isn't an update");
        assert!(meeting_reply_for_message(&s, m).unwrap().unwrap().tracked);

        // Spoofed: from Spoofer, answering for Sam. Shown with the reason, never applied.
        let spoof = deliver_reply(&s, a, inbox, 2, "spoofer@example.org", SAM, "DECLINED", &uid);
        let r = meeting_reply_for_message(&s, spoof).unwrap().unwrap();
        assert_eq!(r.problem.as_deref(), Some(itip::REPLY_SPOOFED));
        assert!(track_meeting_reply(&s, spoof).is_err());
        assert!(!auto_track(&s, spoof).unwrap());
        assert_eq!(status(SAM), AttendeeStatus::NeedsAction);

        // Automatic tracking: on by default, off with the setting.
        s.set_setting(AUTO_TRACK_REPLIES_SETTING, "false").unwrap();
        let sam = deliver_reply(&s, a, inbox, 3, SAM, SAM, "TENTATIVE", &uid);
        assert!(!auto_track(&s, sam).unwrap());
        assert_eq!(status(SAM), AttendeeStatus::NeedsAction);
        s.set_setting(AUTO_TRACK_REPLIES_SETTING, "true").unwrap();
        assert!(auto_track(&s, sam).unwrap());
        assert_eq!(status(SAM), AttendeeStatus::Tentative);
        assert!(!auto_track(&s, sam).unwrap(), "already tracked");

        // A meeting that isn't in the calendar; an email that isn't a response.
        let lost = deliver_reply(&s, a, inbox, 4, ALEX, ALEX, "ACCEPTED", "no-such-meeting");
        let r = meeting_reply_for_message(&s, lost).unwrap().unwrap();
        assert!(r.event_id.is_none() && r.problem.is_some());
        let plain = deliver_reply(&s, a, inbox, 5, ALEX, ALEX, "ACCEPTED", &uid);
        let raw = String::from_utf8(s.get_raw(plain).unwrap()).unwrap().replace("REPLY", "PUBLISH");
        let published = store_mail(&s, a, inbox, 6, raw.into_bytes());
        assert!(meeting_reply_for_message(&s, published).unwrap().is_none());
    }

    /// Replies arrive out of order (a first sync, a slow server): an older one never
    /// undoes a newer one, and one to an earlier version of the meeting changes nothing.
    #[test]
    fn dav_meeting_old_replies_are_ignored() {
        let (s, a, inbox, cal) = setup();
        let ch = save_meeting(&s, &meeting(cal, vec![person(ALEX, false), person(SAM, false)], false), a, EditScope::Series, MeetingNotify::All).unwrap();
        let id = ch.event_id;
        let uid = s.get_object(id).unwrap().uid;
        let status = |who: &str| ops::get_event(&s, id, None).unwrap().attendees.into_iter().find(|x| x.email == who).unwrap().status;

        // Alex declines on the 6th, then her acceptance from the 5th turns up.
        let decline = deliver_reply_at(&s, a, inbox, 1, ALEX, ALEX, "DECLINED", &uid, "20261106T090000Z", 0);
        assert!(auto_track(&s, decline).unwrap());
        assert_eq!(status(ALEX), AttendeeStatus::Declined);
        assert!(s.get_object(id).unwrap().raw.contains("X-OTHERLOOK-REPLY-STAMP=20261106T090000Z"));
        let accept = deliver_reply_at(&s, a, inbox, 2, ALEX, ALEX, "ACCEPTED", &uid, "20261105T090000Z", 0);
        let r = meeting_reply_for_message(&s, accept).unwrap().unwrap();
        assert_eq!(r.problem.as_deref(), Some(itip::REPLY_SUPERSEDED));
        assert!(!auto_track(&s, accept).unwrap());
        assert!(track_meeting_reply(&s, accept).is_err());
        assert_eq!(status(ALEX), AttendeeStatus::Declined, "the newer answer stands");
        // A newer one still counts.
        let later = deliver_reply_at(&s, a, inbox, 3, ALEX, ALEX, "TENTATIVE", &uid, "20261107T090000Z", 0);
        assert!(auto_track(&s, later).unwrap());
        assert_eq!(status(ALEX), AttendeeStatus::Tentative);

        // The meeting moves (SEQUENCE 1): Sam's answer to the old time changes nothing.
        let mut e = ops::get_event(&s, id, None).unwrap();
        e.start += 3600;
        e.end += 3600;
        let update = save_meeting(&s, &e, a, EditScope::Series, MeetingNotify::All).unwrap();
        assert!(!update.mails[0].ics.contains("X-OTHERLOOK"), "the stamp never goes out: {}", update.mails[0].ics);
        let old = deliver_reply_at(&s, a, inbox, 4, SAM, SAM, "ACCEPTED", &uid, "20261108T090000Z", 0);
        let r = meeting_reply_for_message(&s, old).unwrap().unwrap();
        assert_eq!(r.problem.as_deref(), Some(itip::REPLY_OUTDATED));
        assert!(!auto_track(&s, old).unwrap());
        assert_eq!(status(SAM), AttendeeStatus::NeedsAction);
        let current = deliver_reply_at(&s, a, inbox, 5, SAM, SAM, "ACCEPTED", &uid, "20261108T100000Z", 1);
        assert!(auto_track(&s, current).unwrap());
        assert_eq!(status(SAM), AttendeeStatus::Accepted);
    }

    #[test]
    fn dav_meeting_own_invitation_has_nothing_to_answer() {
        let (s, a, inbox, cal) = setup();
        let ch = save_meeting(&s, &meeting(cal, vec![person(ALEX, false)], false), a, EditScope::Series, MeetingNotify::All).unwrap();
        let ics = &ch.mails[0].ics;
        let head = format!("From: {ORG}\r\nTo: {ALEX}\r\nSubject: Invitation\r\nMIME-Version: 1.0\r\nContent-Type: text/calendar; method=REQUEST; charset=utf-8");
        let sent = store_mail(&s, a, inbox, 9, format!("{head}\r\n\r\n{ics}").into_bytes());
        assert!(ops::invitation_for_message(&s, sent).unwrap().is_none(), "the organiser's own invitation");
        assert!(ops::answer_invitation(&s, sent, AttendeeStatus::Declined, None).is_err());
    }

    /// A meeting's mail goes from the account that organises it, under the organiser's
    /// address, or not at all: never from whichever account comes first.
    #[test]
    fn dav_meeting_mail_only_from_the_organisers_account() {
        let (s, a, _, cal) = setup();
        let second = s.insert_account(&crate::store::tests::account_input("second@otherlook.test")).unwrap().id;
        // Organised as an alias that's "me" but belongs to no account in particular.
        const ALIAS: &str = "team@otherlook.test";
        s.set_setting(crate::store::dav::ALIASES_SETTING, ALIAS).unwrap();
        let raw = format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:alias-1\r\nDTSTAMP:20261101T000000Z\r\n\
DTSTART:20261110T100000Z\r\nDTEND:20261110T110000Z\r\nSUMMARY:Sample meeting\r\nORGANIZER;CN=Team:mailto:{ALIAS}\r\n\
ATTENDEE;ROLE=CHAIR;PARTSTAT=ACCEPTED:mailto:{ALIAS}\r\nATTENDEE;PARTSTAT=NEEDS-ACTION:mailto:{ALEX}\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
        );
        let id = ops::put_event_raw(&s, cal, None, &raw).unwrap();
        let before = s.get_object(id).unwrap().raw;
        let mut e = ops::get_event(&s, id, None).unwrap();
        e.title = "Sample meeting (moved)".into();
        let err = save_meeting(&s, &e, a, EditScope::Series, MeetingNotify::All).unwrap_err().to_string();
        assert!(err.starts_with("None of your mail accounts is this meeting's organiser (team@otherlook.test)"), "{err}");
        let err = prepare_cancel(&s, id, None, EditScope::Series).unwrap_err().to_string();
        assert!(err.starts_with("None of your mail accounts is this meeting's organiser"), "{err}");
        assert_eq!(s.get_object(id).unwrap().raw, before, "nothing saved");
        assert!(s.pending_meeting_mail(None).unwrap().is_empty(), "nothing queued");

        // The alias belongs to the second account: its mail goes from there, From the alias.
        s.set_setting(&format!("{}{second}", crate::store::dav::ACCOUNT_ALIASES_PREFIX), &format!(" mailto:{} ", ALIAS.to_uppercase())).unwrap();
        assert!(s.my_emails().unwrap().contains(&ALIAS.to_string()));
        let ch = save_meeting(&s, &e, a, EditScope::Series, MeetingNotify::All).unwrap();
        assert_eq!(ch.account_id, second, "not the first account, nor the one chosen in the window");
        let q = s.pending_meeting_mail(Some("alias-1")).unwrap();
        assert_eq!((q.len(), q[0].account_id, q[0].envelope_from.as_str()), (1, second, "second@otherlook.test"));
        let sent = String::from_utf8_lossy(&q[0].raw).to_string();
        assert!(sent.lines().any(|l| l.starts_with("From:") && l.contains(ALIAS)), "{sent}");
        assert_eq!(prepare_cancel(&s, id, None, EditScope::Series).unwrap().account_id, second);
    }

    /// Saving a meeting keeps its mail, built, with the event: worked out once, from the
    /// stored copy as it was, never again from the updated one.
    #[test]
    fn dav_meeting_mail_is_queued_with_the_event() {
        use crate::store::MeetingMailStatus as St;
        let (s, a, _, cal) = setup();
        let ch = save_meeting(&s, &meeting(cal, vec![person(ALEX, false), person(SAM, true)], false), a, EditScope::Series, MeetingNotify::All).unwrap();
        let id = ch.event_id;
        let pending = s.pending_meeting_mail(Some(&ch.uid)).unwrap();
        assert_eq!(pending.len(), 1);
        let p = &pending[0];
        assert_eq!((p.method.as_str(), p.recipients.clone(), p.envelope_from.as_str()), ("REQUEST", vec![ALEX.to_string(), SAM.to_string()], ORG));
        let raw = String::from_utf8_lossy(&p.raw).to_string();
        assert!(raw.contains("method=REQUEST") && raw.contains("Subject: Invitation: Sample meeting"), "{raw}");

        // Sent as it is: nothing new to work out, so sending again is only a retry.
        let mut e = ops::get_event(&s, id, None).unwrap();
        assert!(!meeting_would_change(&s, &e, a, EditScope::Series).unwrap());
        assert_eq!(pending_retry(&s, &e, a, EditScope::Series).unwrap(), Some(ch.uid.clone()));
        // Once it has gone there's nothing to retry.
        s.set_meeting_mail_status(p.id, St::Sent, None).unwrap();
        assert_eq!(pending_retry(&s, &e, a, EditScope::Series).unwrap(), None);
        assert_eq!(s.count_meeting_mail(&ch.uid, St::Sent).unwrap(), 1);

        // Casey added: only she is invited, and that's kept too. A further change is a
        // change, not a retry, while Casey's invitation still waits.
        e.attendees.push(person(CASEY, false));
        assert!(meeting_would_change(&s, &e, a, EditScope::Series).unwrap());
        let ch2 = save_meeting(&s, &e, a, EditScope::Series, MeetingNotify::AddedOrRemoved).unwrap();
        let pending = s.pending_meeting_mail(Some(&ch.uid)).unwrap();
        assert_eq!(pending.iter().map(|p| p.recipients.clone()).collect::<Vec<_>>(), vec![vec![CASEY.to_string()]]);
        let e = ops::get_event(&s, ch2.event_id, None).unwrap();
        assert_eq!(pending_retry(&s, &e, a, EditScope::Series).unwrap(), Some(ch.uid.clone()));
        let mut moved = e.clone();
        moved.title = "Sample meeting (moved)".into();
        assert_eq!(pending_retry(&s, &moved, a, EditScope::Series).unwrap(), None);

        // A save that fails writes nothing and keeps no mail.
        let mut bad = e.clone();
        bad.attendees.push(person("not an address", false));
        assert!(save_meeting(&s, &bad, a, EditScope::Series, MeetingNotify::All).is_err());
        assert_eq!(s.pending_meeting_mail(Some(&ch.uid)).unwrap().len(), 1);

        // A send left mid-way when OtherLook stopped may have gone: never sent by itself.
        s.set_meeting_mail_status(pending[0].id, St::Transmitting, None).unwrap();
        let settled = s.settle_interrupted_meeting_mail().unwrap();
        assert_eq!(settled.len(), 1);
        assert!(s.pending_meeting_mail(None).unwrap().is_empty());
        assert_eq!(s.count_meeting_mail(&ch.uid, St::Unconfirmed).unwrap(), 1);
    }
}
