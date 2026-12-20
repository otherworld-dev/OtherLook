//! Local-first operations on Nextcloud contacts, events and tasks, and the queries behind
//! the People, Calendar and Tasks views. Everything takes `&Store`, so the app and the MCP
//! server share them.
//!
//! An edit is written to the store at once and the object marked dirty; the account's DAV
//! sync task pushes it about 2 seconds later (`If-None-Match: *` for new objects, `If-Match`
//! for changes and deletes). In the app process an edit also emits
//! `DavEvent::CollectionsChanged`.
//!
//! Nothing here ever adds or changes ATTENDEE or ORGANIZER (Nextcloud emails attendees when
//! a write touches them): every write is checked against the object's previous text, and the
//! only change allowed to those lines is the user's own PARTSTAT. The one exception is a
//! meeting the user organises, changed through [`super::meetings`] (its own guard, see
//! `Attendees::Organiser`); OtherLook mails its attendees itself.

use std::collections::{BTreeSet, HashSet};

use serde::{Deserialize, Serialize};

use super::ical;
use super::vcard;
use crate::dav_model::*;
use crate::model::Address;
use crate::store::dav::{CollectionRow, DavObject, ObjKind, DAY};
use crate::store::{now, Store};
use crate::{Error, Result};

// Additions kept in their own files (d1031 / d1032).
mod groups;
mod split;
pub use groups::{add_to_group, delete_contact_group, remove_from_group, rename_contact_group};
pub use split::save_this_and_following;

// --------------------------------------------------------------- accounts

pub fn list_dav_accounts(store: &Store) -> Result<Vec<DavAccount>> {
    store.list_dav_accounts()
}

/// Every address book and calendar of every DAV account.
pub fn list_collections(store: &Store) -> Result<Vec<Collection>> {
    store.list_collections(None)
}

/// Ticks or unticks a collection (shown in People / the calendar list). Local only.
pub fn set_collection_visible(store: &Store, id: i64, visible: bool) -> Result<()> {
    store.set_collection_visible(id, visible)?;
    let c = store.get_collection(id)?;
    store.emit_dav(DavEvent::CollectionsChanged { dav_account_id: c.dav_account_id, collection_ids: vec![id] });
    Ok(())
}

/// Ticks or unticks a task list in the To-Do List (and To-Do Bar). Local only, and apart
/// from the calendar list's `visible`.
pub fn set_collection_tasks_visible(store: &Store, id: i64, visible: bool) -> Result<()> {
    store.set_collection_tasks_visible(id, visible)?;
    let c = store.get_collection(id)?;
    store.emit_dav(DavEvent::CollectionsChanged { dav_account_id: c.dav_account_id, collection_ids: vec![id] });
    Ok(())
}

/// The setting with the user's other addresses, comma-separated (see [`my_emails`]).
pub use crate::store::dav::{ACCOUNT_ALIASES_PREFIX, ALIASES_SETTING};

/// The user's addresses, lower-cased (to find "me" among attendees): the mail accounts' own
/// and the aliases in the setting [`ALIASES_SETTING`].
pub fn my_emails(store: &Store) -> Result<Vec<String>> {
    store.my_emails()
}

// --------------------------------------------------------------- contacts

/// Contacts in one address book, or in every visible one, A to Z. `search` matches the
/// start of any word of the name, organisation, emails, phones and so on.
pub fn list_contacts(store: &Store, collection_id: Option<i64>, search: Option<&str>) -> Result<Vec<ContactSummary>> {
    store.contact_summaries(collection_id, search.map(str::trim).filter(|s| !s.is_empty()))
}

pub fn get_contact(store: &Store, id: i64) -> Result<Contact> {
    let o = store.live_object(id, ObjKind::Contact)?;
    let mut c = vcard::parse(&o.raw)?;
    c.id = Some(o.id);
    c.collection_id = o.collection_id;
    Ok(c)
}

/// Creates (`id` None) or updates a contact; returns its id. Moving it to another address
/// book (a different `collection_id`) makes a new object there and deletes the old one.
pub fn save_contact(store: &Store, contact: &Contact) -> Result<i64> {
    let mut c = contact.clone();
    if c.uid.trim().is_empty() {
        c.uid = existing_uid(store, c.id)?.unwrap_or_else(new_uid);
    }
    if c.display_name.trim().is_empty() {
        let name = [&c.given_name, &c.family_name].iter().map(|s| s.trim()).filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" ");
        c.display_name = if !name.is_empty() {
            name
        } else if !c.organization.trim().is_empty() {
            c.organization.trim().to_string()
        } else if let Some(e) = c.emails.first() {
            e.value.trim().to_string()
        } else {
            return Err(Error::Invalid("Enter a name for the contact".into()));
        };
    }
    let uid = c.uid.clone();
    save_object(store, c.collection_id, c.id, ObjKind::Contact, &uid, |raw| vcard::apply(raw, &c))
}

pub fn delete_contact(store: &Store, id: i64) -> Result<()> {
    delete_object(store, id, ObjKind::Contact)
}

/// Every contact group (vCard CATEGORIES) in visible address books.
pub fn contact_groups(store: &Store) -> Result<Vec<String>> {
    store.contact_group_names()
}

/// Contacts with this email address.
pub fn contacts_for_email(store: &Store, email: &str) -> Result<Vec<ContactSummary>> {
    store.contacts_with_email(email)
}

/// Contact addresses for composer autocomplete: the email, or any word of the name, starts
/// with `prefix`. Email matches first.
pub fn contact_emails_matching(store: &Store, prefix: &str, limit: u32) -> Result<Vec<Address>> {
    store.contact_addresses_matching(prefix, limit)
}

// ----------------------------------------------------------------- events

/// Occurrences overlapping `from .. to` (Unix seconds) in visible calendars, by start.
pub fn list_events(store: &Store, from: i64, to: i64) -> Result<Vec<EventOccurrence>> {
    if to <= from {
        return Ok(Vec::new());
    }
    store.event_occurrences(from, to)
}

/// The event (series), or one occurrence of it when `recurrence_id` is given.
pub fn get_event(store: &Store, id: i64, recurrence_id: Option<i64>) -> Result<Event> {
    let o = store.live_object(id, ObjKind::Event)?;
    let mut e = ical::parse_event(&o.raw, recurrence_id)?;
    e.id = Some(o.id);
    e.collection_id = o.collection_id;
    Ok(e)
}

/// Creates or updates an event; returns its id. For a recurring event `scope` says whether
/// the edit is to the series or to the occurrence `event.recurrence_id`. Attendees and the
/// organizer are never written: a new event with any is refused, and on an existing one
/// they're kept as they are.
pub fn save_event(store: &Store, event: &Event, scope: EditScope) -> Result<i64> {
    save_event_with(store, event, scope, false)
}

/// [`save_event`]; for "this and following", `drop_changed_occurrences` says the user
/// agreed to lose changed occurrences the change leaves out (refused otherwise, with
/// [`ical::CHANGED_OCCURRENCES_LOST`]).
pub fn save_event_with(store: &Store, event: &Event, scope: EditScope, drop_changed_occurrences: bool) -> Result<i64> {
    if scope == EditScope::ThisAndFollowing {
        return save_this_and_following(store, event, drop_changed_occurrences);
    }
    let mut e = event.clone();
    if scope == EditScope::ThisOccurrence && e.recurrence_id.is_none() {
        return Err(Error::Invalid("Choose which occurrence to change".into()));
    }
    if e.end < e.start {
        return Err(Error::Invalid("The event ends before it starts".into()));
    }
    if e.id.is_none() && (!e.attendees.is_empty() || e.organizer.is_some()) {
        return Err(Error::Invalid(
            "OtherLook can't send meeting invitations yet; save the event without attendees".into(),
        ));
    }
    if e.uid.trim().is_empty() {
        e.uid = existing_uid(store, e.id)?.unwrap_or_else(new_uid);
    }
    let uid = e.uid.clone();
    let me = store.my_emails()?;
    save_object(store, e.collection_id, e.id, ObjKind::Event, &uid, |raw| ical::apply_event_for(raw, &e, scope, &me))
}

/// Deletes an event, or with `ThisOccurrence` only the occurrence `recurrence_id` (an
/// EXDATE, dropping any change made to that occurrence).
pub fn delete_event(store: &Store, id: i64, recurrence_id: Option<i64>, scope: EditScope) -> Result<()> {
    if scope == EditScope::ThisAndFollowing {
        return split::delete_this_and_following(store, id, recurrence_id);
    }
    if scope == EditScope::ThisOccurrence {
        let rid = recurrence_id.ok_or_else(|| Error::Invalid("Choose which occurrence to delete".into()))?;
        let o = store.live_object(id, ObjKind::Event)?;
        if has_recurrence(&o.raw) {
            let coll = writable(store, o.collection_id, ObjKind::Event)?;
            let me = store.my_emails()?;
            let raw = ical::delete_occurrence_for(&o.raw, rid, &me)?;
            check_attendees(Some(&o.raw), &raw, &me, false)?;
            store.transaction(|s| {
                s.update_local_object(id, &raw, &s.index_ctx()?)?;
                if involves_others(&o.raw) || involves_others(&raw) {
                    s.set_no_schedule(id)?;
                }
                Ok(())
            })?;
            emit_changed(store, &coll, &[coll.id]);
            return Ok(());
        }
    }
    delete_object(store, id, ObjKind::Event)
}

/// Stores an iCalendar object exactly as given (e.g. a meeting invitation the user answered):
/// `id` None adds it to the calendar, else replaces that event. The only ATTENDEE /
/// ORGANIZER change allowed against the stored copy is the user's own PARTSTAT; a new object
/// may carry the invitation's attendees as they are. Returns the event id.
pub fn put_event_raw(store: &Store, collection_id: i64, id: Option<i64>, raw: &str) -> Result<i64> {
    let uid = ical_uid(raw).ok_or_else(|| Error::Invalid("The event has no UID".into()))?;
    let raw = raw.to_string();
    let collection_id = match id {
        Some(id) => store.live_object(id, ObjKind::Event)?.collection_id,
        None => collection_id,
    };
    save_object_with(store, collection_id, id, ObjKind::Event, &uid, Attendees::NewAsGiven, |_| Ok(raw.clone()))
}

// ------------------------------------------------------------ invitations

/// The live event with this iCalendar UID, one in a writable calendar if there's a choice.
pub fn event_id_for_uid(store: &Store, uid: &str) -> Result<Option<i64>> {
    store.event_id_by_uid(uid)
}

/// Where a new event goes when the user didn't choose: the first visible, writable calendar
/// that holds events, else any writable one.
pub fn default_event_calendar(store: &Store) -> Result<Option<i64>> {
    let all = store.list_collections(None)?;
    let ok = |c: &&Collection| c.kind == CollectionKind::Calendar && c.supports_events && !c.read_only;
    Ok(all.iter().filter(ok).find(|c| c.visible).or_else(|| all.iter().find(ok)).map(|c| c.id))
}

/// The setting naming the task list "Add as task" uses (a collection id).
pub const DEFAULT_TASK_LIST_SETTING: &str = "tasks.defaultList";

/// Where a new task goes when the user didn't choose: the list in the setting
/// `tasks.defaultList` if it's a writable task list, else the first visible, writable list
/// that holds tasks, else any writable one.
pub fn default_task_list(store: &Store) -> Result<Option<i64>> {
    let all = store.list_collections(None)?;
    let ok = |c: &&Collection| c.kind == CollectionKind::Calendar && c.supports_tasks && !c.read_only;
    let chosen = store.get_setting(DEFAULT_TASK_LIST_SETTING)?.and_then(|v| v.trim().parse::<i64>().ok());
    Ok(chosen
        .and_then(|id| all.iter().filter(ok).find(|c| c.id == id))
        .or_else(|| all.iter().filter(ok).find(|c| c.visible))
        .or_else(|| all.iter().find(ok))
        .map(|c| c.id))
}

/// "Flag for follow up": a task titled with the email's subject in `collection_id` (or the
/// default task list), linked to the email by its Message-ID, due `due` (a day when it's a
/// UTC midnight, as the Follow Up flags give). Returns its id.
pub fn task_from_message(store: &Store, message_id: i64, collection_id: Option<i64>, due: Option<i64>) -> Result<i64> {
    let m = store.get_message(message_id)?;
    // Flagged before and the task is still open: that one, not a second.
    if let Some(mid) = m.message_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        for (id, raw) in store.open_tasks_mentioning(mid)? {
            if ical::parse_task(&raw).is_ok_and(|t| t.linked_message_id.as_deref() == Some(mid)) {
                return Ok(id);
            }
        }
    }
    let collection_id = match collection_id {
        Some(c) => c,
        None => default_task_list(store)?.ok_or_else(|| {
            Error::Invalid("There's no task list to add the task to. Add a Nextcloud account first.".into())
        })?,
    };
    let subject = m.summary.subject.trim();
    let task = Task {
        id: None,
        collection_id,
        uid: String::new(),
        title: if subject.is_empty() { "(no subject)".into() } else { subject.to_string() },
        description: String::new(),
        start: None,
        due,
        all_day: due.is_some_and(|d| d.rem_euclid(DAY) == 0),
        completed: false,
        completed_at: None,
        priority: 0,
        percent: 0,
        parent_uid: None,
        tags: Vec::new(),
        linked_message_id: m.message_id.clone().filter(|s| !s.trim().is_empty()),
        is_recurring: false,
    };
    save_task(store, &task)
}

/// The meeting invitation in a stored email, for the reading pane, or None if it has none
/// (a REPLY or COUNTER from an attendee isn't one). `existing_event_id` is the event with
/// its UID already in a calendar, and `my_status` the user's answer as stored there (else
/// as the invitation has it).
pub fn invitation_for_message(store: &Store, message_id: i64) -> Result<Option<Invitation>> {
    let raw = store.get_raw(message_id)?;
    let Some(ics) = crate::mime::calendar_part(&raw) else { return Ok(None) };
    let me = store.my_emails()?;
    let mut inv = match ical::parse_invitation(&ics, &me) {
        Ok(i) => i,
        Err(e) => {
            log::info!("dav: message {message_id} has calendar data that isn't an invitation: {e}");
            return Ok(None);
        }
    };
    if !matches!(inv.method.as_str(), "REQUEST" | "CANCEL" | "PUBLISH" | "ADD") {
        return Ok(None);
    }
    // The user's own meeting (their sent invitation, say): nothing to answer.
    if is_my_meeting(&inv, &me) {
        return Ok(None);
    }
    inv.existing_event_id = match ical_uid(&ics) {
        Some(uid) => store.event_id_by_uid(&uid)?,
        None => None,
    };
    // An event with the same UID that this email can't speak for (not from its organiser,
    // or a private event) isn't this invitation's: answering adds it as an event of its own.
    let from = store.get_message(message_id)?.summary.from_email;
    if let Some(id) = inv.existing_event_id {
        if !ical::from_organiser(&ics, &store.live_object(id, ObjKind::Event)?.raw, &from) {
            inv.existing_event_id = None;
        }
    }
    match inv.existing_event_id {
        Some(id) => {
            let stored = store.live_object(id, ObjKind::Event)?;
            // An invitation to one occurrence: my answer there if I've given one (it has its
            // own copy), else the invitation's; never the series'.
            let rid = inv.event.recurrence_id.filter(|_| ical::is_single_occurrence(&ics));
            let answered = rid.is_none_or(|r| ical::override_ids(&stored.raw).contains(&r));
            if let Some(e) = ical::parse_event(&stored.raw, rid).ok().filter(|_| answered) {
                let mine = e.attendees.iter().find(|a| me.iter().any(|m| m.eq_ignore_ascii_case(a.email.trim())));
                if let Some(a) = mine {
                    inv.my_status = Some(a.status);
                }
            }
        }
        // Not in a calendar (declined, say): the answer given here, if any.
        None => {
            if let Some(answer) = store.invitation_answer(message_id)? {
                inv.my_status = Some(answer);
            }
        }
    }
    Ok(Some(inv))
}

/// Why an invitation can't change the event with its UID already in the calendar.
pub const NOT_FROM_ORGANISER: &str =
    "This invitation doesn't come from the meeting's organiser, so it can't change the existing event.";

/// What answering an invitation came to, for the reply by mail.
#[derive(Debug, Clone)]
pub struct InvitationAnswer {
    /// REQUEST, CANCEL, ...
    pub method: String,
    /// The invitation as received.
    pub ics: String,
    /// The user's address among the attendees (else the receiving account's).
    pub my_email: String,
    /// The mail account to reply from: the one with `my_email`, else the receiving one.
    pub account_id: i64,
    pub organizer: Option<Address>,
    pub title: String,
    /// The invitation email's Message-ID, to thread the reply under it.
    pub message_id_header: Option<String>,
    /// The event in the calendar now (None after a decline or cancellation).
    pub event_id: Option<i64>,
}

/// Records the user's answer to the invitation in email `message_id` in their calendar.
/// Accepted or tentative stores the event with their PARTSTAT: the copy already in a
/// calendar (by UID) is updated, unless the invitation is at least as new (SEQUENCE, then
/// DTSTAMP), which replaces it; else it's added to `collection_id` or the default calendar.
/// Declined removes it (or doesn't add it). A cancellation (METHOD:CANCEL) removes it
/// whatever the answer.
///
/// An invitation about single occurrences (every VEVENT has a RECURRENCE-ID) only ever
/// touches those occurrences of a stored series: accepting merges them in, declining or a
/// cancellation removes them (an EXDATE); the rest of the series stays as it is.
///
/// Only the meeting's organiser may change the stored copy ([`ical::from_organiser`]: the
/// stored event has an ORGANIZER, the invitation names the same one and the email is from
/// them or their SENT-BY delegate). Anyone else's invitation with that UID is added, if
/// accepted, as an event of its own under a new UID; their cancellation is refused
/// ([`NOT_FROM_ORGANISER`]). VEVENTs in the message about other events are ignored.
///
/// A meeting request the user could reply to (`Invitation::can_reply`) must list them
/// among its attendees under one of their addresses ([`my_emails`], aliases included);
/// otherwise it's refused, so no reply goes out from an address that wasn't invited.
///
/// Every change is pushed with `Schedule-Reply: F` (RFC 6638), so the server doesn't send
/// a reply of its own: the caller replies by mail. The answer is remembered for the email.
pub fn answer_invitation(
    store: &Store,
    message_id: i64,
    status: AttendeeStatus,
    collection_id: Option<i64>,
) -> Result<InvitationAnswer> {
    let msg = store.get_message(message_id)?;
    let raw = store.get_raw(message_id)?;
    let ics = crate::mime::calendar_part(&raw)
        .ok_or_else(|| Error::Invalid("This message doesn't have a meeting invitation".into()))?;
    let me = store.my_emails()?;
    let inv = ical::parse_invitation(&ics, &me)?;
    if is_my_meeting(&inv, &me) {
        return Err(Error::Invalid("You organise this meeting, so there's no invitation to answer.".into()));
    }
    let uid = ical_uid(&ics).ok_or_else(|| Error::Invalid("The invitation has no UID".into()))?;
    let receiving = store.get_account(msg.summary.account_id)?;
    let invited_as = ical::my_attendee_email(&ics, &me);
    if invited_as.is_none() && inv.can_reply {
        return Err(Error::Invalid(
            "You don't appear on this invitation's attendee list under any of your addresses, so it can't be \
             answered from here. If it was sent to another address of yours, add it as an alias in Settings."
                .into(),
        ));
    }
    let my_email = invited_as.unwrap_or_else(|| receiving.email.trim().to_string());
    let account_id = store
        .list_accounts()?
        .into_iter()
        .find(|a| a.email.trim().eq_ignore_ascii_case(&my_email))
        .map(|a| a.id)
        .unwrap_or(receiving.id);
    let organizer = inv.event.organizer.as_ref().map(|o| Address { name: o.name.clone(), email: o.email.clone() });
    let mut answer = InvitationAnswer {
        method: inv.method.clone(),
        ics: ics.clone(),
        my_email: my_email.clone(),
        account_id,
        organizer,
        title: inv.event.title.clone(),
        message_id_header: msg.message_id.clone(),
        event_id: None,
    };
    let mut existing = store.event_id_by_uid(&uid)?;
    // Only the meeting's organiser may change the stored event (anyone can email an .ics
    // with its UID). Another sender's invitation is kept as an event of its own, under a new
    // UID; their cancellation is refused.
    let mut own_uid = None;
    if let Some(id) = existing {
        if !ical::from_organiser(&ics, &store.live_object(id, ObjKind::Event)?.raw, &msg.summary.from_email) {
            if inv.method == "CANCEL" {
                return Err(Error::Invalid(NOT_FROM_ORGANISER.into()));
            }
            existing = None;
            own_uid = Some(new_uid());
        }
    }
    // Any VEVENTs about other events in the message are ignored.
    let ics = ical::only_uid(&ics, &uid)?;
    let single = ical::is_single_occurrence(&ics);
    store.transaction(|s| {
        if inv.method != "CANCEL" {
            s.set_invitation_answer(message_id, status)?;
        }
        if inv.method == "CANCEL" || status == AttendeeStatus::Declined {
            let Some(id) = existing else { return Ok(()) };
            if !single {
                return remove_event_quietly(s, id);
            }
            // One occurrence cancelled or declined: just that one goes.
            let stored = s.live_object(id, ObjKind::Event)?;
            return match ical::cancel_occurrences(&stored.raw, &ics, &me)? {
                Some(text) => {
                    save_object_with(s, stored.collection_id, Some(id), ObjKind::Event, &uid, Attendees::AsGiven, |_| Ok(text))?;
                    s.set_no_schedule(id)?;
                    answer.event_id = Some(id);
                    Ok(())
                }
                None => remove_event_quietly(s, id),
            };
        }
        let with_status = |text: &str| -> Result<String> {
            match ical::set_my_status(text, &my_email, status) {
                Ok(t) => Ok(t),
                // Invited under an address OtherLook doesn't know: keep the event as sent.
                Err(Error::Invalid(_)) => Ok(text.to_string()),
                Err(e) => Err(e),
            }
        };
        let id = match existing {
            Some(id) => {
                let stored = s.live_object(id, ObjKind::Event)?;
                let text = if single {
                    // Never the whole series from an invitation to one occurrence.
                    ical::merge_occurrences(&stored.raw, &ical::without_method(&ics)?, &my_email, status)?
                } else if ical::supersedes(&ics, &stored.raw) {
                    with_status(&ical::without_method(&ics)?)?
                } else {
                    with_status(&stored.raw)?
                };
                save_object_with(s, stored.collection_id, Some(id), ObjKind::Event, &uid, Attendees::AsGiven, |_| Ok(text))?
            }
            None => {
                let target = match collection_id {
                    Some(c) => c,
                    None => default_event_calendar(s)?.ok_or_else(|| {
                        Error::Invalid("There's no calendar to add the meeting to. Add a Nextcloud account first.".into())
                    })?,
                };
                let mut text = with_status(&ical::without_method(&ics)?)?;
                if let Some(u) = &own_uid {
                    text = ical::with_uid(&text, u)?;
                }
                let uid = own_uid.as_deref().unwrap_or(&uid);
                save_object_with(s, target, None, ObjKind::Event, uid, Attendees::AsGiven, |_| Ok(text))?
            }
        };
        s.set_no_schedule(id)?;
        answer.event_id = Some(id);
        Ok(())
    })?;
    Ok(answer)
}

/// True when the invitation's organiser is one of the user's addresses.
fn is_my_meeting(inv: &Invitation, me: &[String]) -> bool {
    inv.event.organizer.as_ref().is_some_and(|o| me.iter().any(|m| m.trim().eq_ignore_ascii_case(o.email.trim())))
}

/// Deletes an event without the server telling anyone (`Schedule-Reply: F`): a declined or
/// cancelled meeting, which OtherLook answers by mail itself if at all.
pub fn remove_event_quietly(store: &Store, id: i64) -> Result<()> {
    store.transaction(|s| {
        let o = s.live_object(id, ObjKind::Event)?;
        let coll = writable(s, o.collection_id, ObjKind::Event)?;
        s.delete_local_object(id)?;
        s.set_no_schedule(id)?;
        emit_changed(s, &coll, &[coll.id]);
        Ok(())
    })
}

// ------------------------------------------------------------------ tasks

/// Tasks for the To-Do List and To-Do Bar: open first, by due date, priority and title.
pub fn list_tasks(store: &Store, query: &TaskQuery) -> Result<Vec<Task>> {
    let mut out = Vec::new();
    for (id, collection_id, raw) in store.task_rows(query)? {
        match ical::parse_task(&raw) {
            Ok(mut t) => {
                t.id = Some(id);
                t.collection_id = collection_id;
                out.push(t);
            }
            Err(e) => log::warn!("dav: can't read task {id}: {e}"),
        }
    }
    Ok(out)
}

pub fn get_task(store: &Store, id: i64) -> Result<Task> {
    let o = store.live_object(id, ObjKind::Task)?;
    let mut t = ical::parse_task(&o.raw)?;
    t.id = Some(o.id);
    t.collection_id = o.collection_id;
    Ok(t)
}

/// Creates or updates a task; returns its id.
pub fn save_task(store: &Store, task: &Task) -> Result<i64> {
    let mut t = task.clone();
    if t.title.trim().is_empty() {
        return Err(Error::Invalid("Enter a subject for the task".into()));
    }
    if t.uid.trim().is_empty() {
        t.uid = existing_uid(store, t.id)?.unwrap_or_else(new_uid);
    }
    let uid = t.uid.clone();
    save_object(store, t.collection_id, t.id, ObjKind::Task, &uid, |raw| ical::apply_task(raw, &t))
}

/// Marks a task complete (a repeating one moves on to its next occurrence) or not.
pub fn set_task_completed(store: &Store, id: i64, completed: bool) -> Result<()> {
    let mut t = get_task(store, id)?;
    t.completed = completed;
    if completed {
        t.completed_at = Some(now());
        t.percent = 100;
    } else {
        t.completed_at = None;
        if t.percent == 100 {
            t.percent = 0;
        }
    }
    save_task(store, &t)?;
    Ok(())
}

pub fn delete_task(store: &Store, id: i64) -> Result<()> {
    delete_object(store, id, ObjKind::Task)
}

// -------------------------------------------------------------- reminders

/// Reminders (VALARMs) that came due after `last_checked` and up to `now`, as `Reminder`
/// events: `at` is the start of the event occurrence or the task's due time (or the alarm
/// time when the task has neither). Every calendar, hidden from view or not; open tasks
/// only. Looks back at most a day, so a long sleep doesn't bring a flood of stale ones.
pub fn due_reminders(store: &Store, now: i64, last_checked: i64) -> Result<Vec<DavEvent>> {
    let since = last_checked.max(now - DAY);
    if now <= since {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for c in store.alarm_candidates(since - DAY, now + 31 * DAY)? {
        let triggers: Vec<Trigger> = serde_json::from_str(&c.alarms).unwrap_or_default();
        for t in triggers {
            let Some(fire) = fire_time(&c, &t) else { continue };
            if fire <= since || fire > now {
                continue;
            }
            let at = if c.is_task { c.end.or(c.start).unwrap_or(fire) } else { c.start.unwrap_or(fire) };
            if !seen.insert((c.id, c.is_task, at)) {
                continue;
            }
            out.push(DavEvent::Reminder {
                title: c.title.clone(),
                at,
                event_id: (!c.is_task).then_some(c.id),
                task_id: c.is_task.then_some(c.id),
            });
        }
    }
    Ok(out)
}

/// When the next reminder after `after` comes due (Unix seconds), looking up to 31 days
/// ahead, so the app can be woken for it when it isn't running (Android).
pub fn next_reminder(store: &Store, after: i64) -> Result<Option<i64>> {
    let mut next: Option<i64> = None;
    for c in store.alarm_candidates(after - DAY, after + 31 * DAY)? {
        let triggers: Vec<Trigger> = serde_json::from_str(&c.alarms).unwrap_or_default();
        for t in triggers {
            if let Some(fire) = fire_time(&c, &t).filter(|f| *f > after) {
                next = Some(next.map_or(fire, |n| n.min(fire)));
            }
        }
    }
    Ok(next)
}

/// When a reminder fires: relative to the start (a task's due date if it has no start) or
/// end, or at a set time.
fn fire_time(c: &crate::store::dav::AlarmCandidate, t: &Trigger) -> Option<i64> {
    match *t {
        Trigger::Start { secs } => c.start.or(if c.is_task { c.end } else { None }).map(|s| s + secs),
        Trigger::End { secs } => c.end.map(|e| e + secs),
        Trigger::At { time } => Some(time),
    }
}

// ---------------------------------------------------------------- helpers

pub(super) fn new_uid() -> String {
    uuid::Uuid::new_v4().to_string()
}

/// The stored UID of an object being edited (callers may leave `uid` empty).
pub(super) fn existing_uid(store: &Store, id: Option<i64>) -> Result<Option<String>> {
    match id {
        Some(id) => Ok(Some(store.get_object(id)?.uid).filter(|u| !u.is_empty())),
        None => Ok(None),
    }
}

/// The collection, if it can take this kind of object and isn't read-only.
pub(super) fn writable(store: &Store, collection_id: i64, kind: ObjKind) -> Result<CollectionRow> {
    let coll = store.collection_row(collection_id)?;
    let fits = match kind {
        ObjKind::Contact => coll.kind == CollectionKind::AddressBook,
        ObjKind::Event => coll.kind == CollectionKind::Calendar && coll.supports_events,
        ObjKind::Task => coll.kind == CollectionKind::Calendar && coll.supports_tasks,
        ObjKind::Other => false,
    };
    if !fits {
        let what = match kind {
            ObjKind::Contact => "contacts",
            ObjKind::Event => "events",
            _ => "tasks",
        };
        return Err(Error::Invalid(format!("\"{}\" can't hold {what}", coll.name)));
    }
    if coll.read_only {
        return Err(Error::Invalid(format!("\"{}\" is read-only, so it can't be changed here", coll.name)));
    }
    Ok(coll)
}

fn emit_changed(store: &Store, coll: &CollectionRow, ids: &[i64]) {
    let mut ids = ids.to_vec();
    ids.dedup();
    store.emit_dav(DavEvent::CollectionsChanged { dav_account_id: coll.dav_account_id, collection_ids: ids });
}

fn save_object(
    store: &Store,
    collection_id: i64,
    id: Option<i64>,
    kind: ObjKind,
    uid: &str,
    make: impl FnOnce(Option<&str>) -> Result<String>,
) -> Result<i64> {
    save_object_with(store, collection_id, id, kind, uid, Attendees::Unchanged, make)
}

/// What a write may do to ATTENDEE / ORGANIZER lines.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Attendees {
    /// Only the user's own PARTSTAT may change; a new object may have none.
    Unchanged,
    /// As `Unchanged`, but a new object may carry them (an invitation stored as received).
    NewAsGiven,
    /// Whatever the text says: only for invitations pushed with `Schedule-Reply: F`, where
    /// the server sends nobody anything.
    AsGiven,
    /// A meeting the user organises (`super::meetings`): attendees may change, but only on
    /// an object no one else organises, before and after ([`check_organiser`]).
    Organiser,
}

/// Writes a new or changed object locally. `make` turns the stored text (None for a new
/// object) into the new text. A changed `collection_id` moves the object: a new one in the
/// target collection, the old one deleted.
pub(super) fn save_object_with(
    store: &Store,
    collection_id: i64,
    id: Option<i64>,
    kind: ObjKind,
    uid: &str,
    attendees: Attendees,
    make: impl FnOnce(Option<&str>) -> Result<String>,
) -> Result<i64> {
    let me = store.my_emails()?;
    let target = writable(store, collection_id, kind)?;
    let (new_id, touched) = store.transaction(|s| {
        let ctx = s.index_ctx()?;
        match id {
            None => {
                let raw = make(None)?;
                match attendees {
                    Attendees::Organiser => check_organiser(None, &raw, &me)?,
                    _ => check_attendees(None, &raw, &me, attendees != Attendees::Unchanged)?,
                }
                let new_id = s.insert_local_object(&target, uid, kind, &raw, &ctx)?;
                if kind != ObjKind::Contact && involves_others(&raw) {
                    s.set_no_schedule(new_id)?;
                }
                Ok((new_id, vec![target.id]))
            }
            Some(id) => {
                let o: DavObject = s.live_object(id, kind)?;
                let raw = make(Some(&o.raw))?;
                match attendees {
                    Attendees::AsGiven => {}
                    Attendees::Organiser => check_organiser(Some(&o.raw), &raw, &me)?,
                    _ => check_attendees(Some(&o.raw), &raw, &me, false)?,
                }
                // Any write to a meeting with other people would make the server email
                // them (RFC 6638 scheduling): push it with Schedule-Reply: F.
                let quiet = kind != ObjKind::Contact && (involves_others(&o.raw) || involves_others(&raw));
                if o.collection_id == target.id {
                    s.update_local_object(id, &raw, &ctx)?;
                    if quiet {
                        s.set_no_schedule(id)?;
                    }
                    Ok((id, vec![target.id]))
                } else {
                    // A move: a new object there, the original deleted here once the new one
                    // is on the server (put back if the server refuses it).
                    writable(s, o.collection_id, kind)?;
                    let new_id = s.insert_local_object(&target, uid, kind, &raw, &ctx)?;
                    s.delete_local_object(id)?;
                    s.link_move(new_id, id, o.dirty)?;
                    if quiet {
                        s.set_no_schedule(new_id)?;
                        s.set_no_schedule(id)?;
                    }
                    Ok((new_id, vec![o.collection_id, target.id]))
                }
            }
        }
    })?;
    emit_changed(store, &target, &touched);
    Ok(new_id)
}

fn delete_object(store: &Store, id: i64, kind: ObjKind) -> Result<()> {
    let o = store.live_object(id, kind)?;
    let coll = writable(store, o.collection_id, kind)?;
    store.transaction(|s| {
        s.delete_local_object(id)?;
        if kind != ObjKind::Contact && involves_others(&o.raw) {
            s.set_no_schedule(id)?;
        }
        Ok(())
    })?;
    emit_changed(store, &coll, &[coll.id]);
    Ok(())
}

// ------------------------------------------------------- iCalendar text

/// Content lines with folding undone.
pub(crate) fn unfold(raw: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in raw.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if let Some(rest) = line.strip_prefix([' ', '\t']) {
            if let Some(last) = out.last_mut() {
                last.push_str(rest);
                continue;
            }
        }
        if !line.is_empty() {
            out.push(line.to_string());
        }
    }
    out
}

/// A content line's name (upper-cased, without group), parameters and value.
fn split_line(line: &str) -> (String, &str, &str) {
    // The value starts at the first ':' outside a quoted parameter value.
    let mut quoted = false;
    let mut colon = line.len();
    for (i, ch) in line.char_indices() {
        match ch {
            '"' => quoted = !quoted,
            ':' if !quoted => {
                colon = i;
                break;
            }
            _ => {}
        }
    }
    let head = &line[..colon];
    let value = line.get(colon + 1..).unwrap_or("");
    let (name, params) = match head.find(';') {
        Some(i) => (&head[..i], &head[i + 1..]),
        None => (head, ""),
    };
    let name = name.rsplit('.').next().unwrap_or(name).to_ascii_uppercase();
    (name, params, value)
}

/// Parameters as (NAME, value) pairs, names upper-cased, quotes removed.
fn split_params(params: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut quoted = false;
    let mut start = 0;
    let mut parts = Vec::new();
    for (i, ch) in params.char_indices() {
        match ch {
            '"' => quoted = !quoted,
            ';' if !quoted => {
                parts.push(&params[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    parts.push(&params[start..]);
    for p in parts.into_iter().filter(|p| !p.is_empty()) {
        let (k, v) = p.split_once('=').unwrap_or((p, ""));
        out.push((k.trim().to_ascii_uppercase(), v.trim().trim_matches('"').to_string()));
    }
    out
}

/// The first UID in the text.
pub(crate) fn ical_uid(raw: &str) -> Option<String> {
    unfold(raw).iter().map(|l| split_line(l)).find(|(n, ..)| n == "UID").map(|(_, _, v)| v.trim().to_string())
}

/// True when an event has more than one occurrence: RRULE, RDATE or overrides.
pub(crate) fn has_recurrence(raw: &str) -> bool {
    // A VTIMEZONE's DAYLIGHT / STANDARD rules are RRULEs and RDATEs too, but not the event's.
    let mut in_tz = 0usize;
    unfold(raw).iter().any(|l| {
        let (name, _, value) = split_line(l);
        match name.as_str() {
            "BEGIN" if value.trim().eq_ignore_ascii_case("VTIMEZONE") => in_tz += 1,
            "END" if value.trim().eq_ignore_ascii_case("VTIMEZONE") => in_tz = in_tz.saturating_sub(1),
            "RRULE" | "RDATE" | "RECURRENCE-ID" => return in_tz == 0,
            _ => {}
        }
        false
    })
}

/// When a reminder goes off.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "camelCase")]
pub(crate) enum Trigger {
    /// Seconds after (negative: before) the start.
    Start { secs: i64 },
    /// Seconds after the end (an event's DTEND, a task's DUE).
    End { secs: i64 },
    /// At this time (UTC).
    At { time: i64 },
}

/// The display/audio alarms of the first `component` (VEVENT or VTODO) that isn't an
/// override. Email alarms are left to the server.
pub(crate) fn alarm_triggers(raw: &str, component: &str) -> Vec<Trigger> {
    let mut out = Vec::new();
    let mut stack: Vec<String> = Vec::new();
    let mut in_master = false;
    let mut seen_master = false;
    let mut is_override = false;
    let mut trigger: Option<Trigger> = None;
    let mut action = String::new();
    for line in unfold(raw) {
        let (name, params, value) = split_line(&line);
        match name.as_str() {
            "BEGIN" => {
                let comp = value.trim().to_ascii_uppercase();
                if comp == component && !seen_master && stack.last().is_some_and(|p| p == "VCALENDAR") {
                    in_master = true;
                    is_override = false;
                    out.clear();
                }
                if comp == "VALARM" {
                    trigger = None;
                    action.clear();
                }
                stack.push(comp);
            }
            "END" => {
                let comp = stack.pop().unwrap_or_default();
                if comp == "VALARM" && in_master {
                    if let Some(t) = trigger.take() {
                        if !matches!(action.as_str(), "EMAIL" | "PROCEDURE") {
                            out.push(t);
                        }
                    }
                } else if comp == component && in_master {
                    in_master = false;
                    if is_override {
                        out.clear();
                    } else {
                        seen_master = true;
                    }
                }
            }
            "RECURRENCE-ID" if in_master && stack.last().is_some_and(|c| c == component) => is_override = true,
            "ACTION" if stack.last().is_some_and(|c| c == "VALARM") => action = value.trim().to_ascii_uppercase(),
            "TRIGGER" if in_master && stack.last().is_some_and(|c| c == "VALARM") => {
                let params = split_params(params);
                let get = |k: &str| params.iter().find(|(n, _)| n == k).map(|(_, v)| v.to_ascii_uppercase());
                trigger = if get("VALUE").as_deref() == Some("DATE-TIME") {
                    parse_utc(value.trim()).map(|time| Trigger::At { time })
                } else {
                    parse_duration(value.trim()).map(|secs| {
                        if get("RELATED").as_deref() == Some("END") {
                            Trigger::End { secs }
                        } else {
                            Trigger::Start { secs }
                        }
                    })
                };
            }
            _ => {}
        }
    }
    if seen_master {
        out
    } else {
        Vec::new()
    }
}

/// RFC 5545 duration ("-PT15M", "P1D", "-P1W", "PT1H30M") in seconds.
pub(crate) fn parse_duration(s: &str) -> Option<i64> {
    let (sign, rest) = match s.as_bytes().first()? {
        b'-' => (-1, &s[1..]),
        b'+' => (1, &s[1..]),
        _ => (1, s),
    };
    let rest = rest.strip_prefix(['P', 'p'])?;
    let mut total = 0i64;
    let mut num = String::new();
    let mut in_time = false;
    let mut any = false;
    for ch in rest.chars() {
        match ch.to_ascii_uppercase() {
            'T' => in_time = true,
            c if c.is_ascii_digit() => num.push(c),
            unit => {
                let n: i64 = num.parse().ok()?;
                num.clear();
                any = true;
                total += n * match (unit, in_time) {
                    ('W', false) => 7 * DAY,
                    ('D', false) => DAY,
                    ('H', true) => 3600,
                    ('M', true) => 60,
                    ('S', true) => 1,
                    _ => return None,
                };
            }
        }
    }
    (any && num.is_empty()).then_some(sign * total)
}

/// "20261102T090000Z" (or without Z, read as UTC) in Unix seconds.
pub(crate) fn parse_utc(s: &str) -> Option<i64> {
    let s = s.trim_end_matches(['Z', 'z']);
    if s.len() != 15 || s.as_bytes()[8] != b'T' {
        return None;
    }
    let n = |r: std::ops::Range<usize>| s.get(r).and_then(|x| x.parse::<i64>().ok());
    let (y, mo, d, h, mi, se) = (n(0..4)?, n(4..6)?, n(6..8)?, n(9..11)?, n(11..13)?, n(13..15)?);
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || se > 60 {
        return None;
    }
    // Days from civil (Howard Hinnant).
    let y = if mo <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (mo + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * DAY + h * 3600 + mi * 60 + se)
}

/// ATTENDEE / ORGANIZER lines, normalised (parameter order, case, folding). For the user's
/// own attendee line PARTSTAT and RSVP are left out, as replying may change them.
fn attendee_set(raw: &str, me: &[String]) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for line in unfold(raw) {
        let (name, params, value) = split_line(&line);
        if name != "ATTENDEE" && name != "ORGANIZER" {
            continue;
        }
        let address = value.trim().to_lowercase();
        let email = address.strip_prefix("mailto:").unwrap_or(&address).to_string();
        let mine = name == "ATTENDEE" && me.contains(&email);
        let mut params: Vec<String> = split_params(params)
            .into_iter()
            .filter(|(k, _)| !(mine && (k == "PARTSTAT" || k == "RSVP")))
            .map(|(k, v)| format!("{k}={}", v.to_lowercase()))
            .collect();
        params.sort();
        out.insert(format!("{name};{}:{address}", params.join(";")));
    }
    out
}

/// Refuses a write that would add or change attendees or the organizer. `new_ok` lets a
/// new object carry them (an invitation stored as received).
pub(crate) fn check_attendees(old: Option<&str>, new: &str, me: &[String], new_ok: bool) -> Result<()> {
    let after = attendee_set(new, me);
    let allowed = match old {
        Some(old) => attendee_set(old, me),
        None if new_ok => return Ok(()),
        None => BTreeSet::new(),
    };
    if after.is_subset(&allowed) {
        Ok(())
    } else {
        Err(Error::Invalid(
            "OtherLook doesn't change meeting attendees or organizers; the change wasn't saved".into(),
        ))
    }
}

/// Why a meeting can't be changed as its organiser.
pub const NOT_YOUR_MEETING: &str =
    "Only a meeting's organiser can change who's invited or send updates, and this meeting is organised by someone else.";

/// Refuses an organiser's write (attendees and organiser may change) unless no VEVENT of
/// the stored text (`old`) or the new one is organised by anyone but the user (`me`).
pub(crate) fn check_organiser(old: Option<&str>, new: &str, me: &[String]) -> Result<()> {
    if old.is_some_and(|o| ical::itip::organised_by_others(o, me)) || ical::itip::organised_by_others(new, me) {
        return Err(Error::Invalid(NOT_YOUR_MEETING.into()));
    }
    // An attendee list needs an organiser to say who sent it.
    if involves_others(new) && ical::itip::organizer_email(new).is_none() {
        return Err(Error::Invalid("A meeting needs an organiser; the change wasn't saved".into()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dav_durations() {
        assert_eq!(parse_duration("-PT15M"), Some(-900));
        assert_eq!(parse_duration("PT0S"), Some(0));
        assert_eq!(parse_duration("-P1D"), Some(-DAY));
        assert_eq!(parse_duration("-P1W"), Some(-7 * DAY));
        assert_eq!(parse_duration("P1DT1H30M"), Some(DAY + 5400));
        assert_eq!(parse_duration("+PT1H"), Some(3600));
        assert_eq!(parse_duration("PT"), None);
        assert_eq!(parse_duration("15M"), None);
        assert_eq!(parse_duration("PT15"), None);
    }

    #[test]
    fn dav_utc_times() {
        assert_eq!(parse_utc("19700101T000000Z"), Some(0));
        assert_eq!(parse_utc("20261102T090000Z"), Some(1_793_610_000));
        assert_eq!(parse_utc("20240229T120000Z"), Some(1_709_208_000));
        assert_eq!(parse_utc("20261302T090000Z"), None);
        assert_eq!(parse_utc("20261102"), None);
    }

    const MEETING: &str = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:m1\r\n\
DTSTART:20261102T090000Z\r\nRRULE:FREQ=WEEKLY\r\n\
ORGANIZER;CN=Boss:mailto:boss@example.com\r\n\
ATTENDEE;CN=Me;PARTSTAT=NEEDS-ACTION;RSVP=TRUE:mailto:me@example.com\r\n\
ATTENDEE;PARTSTAT=ACCEPTED;CN=\"Other, Person\":mailto:other@exam\r\n ple.com\r\n\
BEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:-PT15M\r\nEND:VALARM\r\n\
BEGIN:VALARM\r\nACTION:EMAIL\r\nTRIGGER:-PT1H\r\nEND:VALARM\r\n\
END:VEVENT\r\n\
BEGIN:VEVENT\r\nUID:m1\r\nRECURRENCE-ID:20261109T090000Z\r\nDTSTART:20261109T100000Z\r\n\
BEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER;RELATED=END:PT0S\r\nEND:VALARM\r\nEND:VEVENT\r\n\
END:VCALENDAR\r\n";

    #[test]
    fn dav_alarm_triggers_from_the_master() {
        assert_eq!(alarm_triggers(MEETING, "VEVENT"), vec![Trigger::Start { secs: -900 }]);
        let task = "BEGIN:VCALENDAR\nBEGIN:VTODO\nUID:t\nDUE:20261102T170000Z\nBEGIN:VALARM\nACTION:DISPLAY\n\
TRIGGER;RELATED=END:-PT30M\nEND:VALARM\nBEGIN:VALARM\nACTION:DISPLAY\nTRIGGER;VALUE=DATE-TIME:20261102T080000Z\n\
END:VALARM\nEND:VTODO\nEND:VCALENDAR\n";
        assert_eq!(
            alarm_triggers(task, "VTODO"),
            vec![Trigger::End { secs: -1800 }, Trigger::At { time: 1_793_606_400 }]
        );
        assert!(alarm_triggers(task, "VEVENT").is_empty());
        assert!(has_recurrence(MEETING));
        assert!(!has_recurrence(task));
        let zoned = "BEGIN:VCALENDAR\r\nBEGIN:VTIMEZONE\r\nTZID:Europe/London\r\nBEGIN:DAYLIGHT\r\n\
DTSTART:19700329T010000\r\nRRULE:FREQ=YEARLY;BYMONTH=3;BYDAY=-1SU\r\nEND:DAYLIGHT\r\nEND:VTIMEZONE\r\n\
BEGIN:VEVENT\r\nUID:z\r\nDTSTART;TZID=Europe/London:20261105T100000\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        assert!(!has_recurrence(zoned), "the time zone's rules aren't the event's");
        assert!(has_recurrence(&zoned.replace("END:VEVENT", "RRULE:FREQ=DAILY\r\nEND:VEVENT")));
        assert_eq!(ical_uid(task).as_deref(), Some("t"));
    }

    #[test]
    fn dav_attendee_guard() {
        let me = vec!["me@example.com".to_string()];
        // Unchanged, or re-serialised with other parameter order / folding: fine.
        check_attendees(Some(MEETING), MEETING, &me, false).unwrap();
        let reordered = MEETING.replace(
            "ATTENDEE;PARTSTAT=ACCEPTED;CN=\"Other, Person\":mailto:other@exam\r\n ple.com",
            "ATTENDEE;CN=\"Other, Person\";PARTSTAT=ACCEPTED:mailto:other@example.com",
        );
        check_attendees(Some(MEETING), &reordered, &me, false).unwrap();
        // My own PARTSTAT may change.
        let replied = MEETING.replace("PARTSTAT=NEEDS-ACTION;RSVP=TRUE", "PARTSTAT=ACCEPTED");
        check_attendees(Some(MEETING), &replied, &me, false).unwrap();
        // Someone else's may not, nor may attendees be added or the organizer changed.
        let theirs = MEETING.replace("PARTSTAT=ACCEPTED;CN", "PARTSTAT=DECLINED;CN");
        assert!(check_attendees(Some(MEETING), &theirs, &me, false).is_err());
        let added = MEETING.replace("END:VEVENT", "ATTENDEE:mailto:new@example.com\r\nEND:VEVENT");
        assert!(check_attendees(Some(MEETING), &added, &me, false).is_err());
        let org = MEETING.replace("boss@example.com", "me@example.com");
        assert!(check_attendees(Some(MEETING), &org, &me, false).is_err());
        // Removing them all (e.g. deleting an occurrence) is fine.
        check_attendees(Some(MEETING), "BEGIN:VCALENDAR\nEND:VCALENDAR\n", &me, false).unwrap();
        // New objects: none allowed, unless stored as received.
        assert!(check_attendees(None, MEETING, &me, false).is_err());
        check_attendees(None, MEETING, &me, true).unwrap();
    }
}


/// True if any part of the stored event (the series or any single-occurrence change) has
/// attendees or an organizer: a meeting with other people, which only the app may change.
pub fn event_involves_others(store: &Store, id: i64) -> Result<bool> {
    Ok(involves_others(&store.get_object(id)?.raw))
}

/// True if the text has any ATTENDEE or ORGANIZER (in the series or any override). Writes
/// of such objects are pushed with `Schedule-Reply: F`, so the server emails nobody.
pub(crate) fn involves_others(raw: &str) -> bool {
    // Same name rules as the write guard (group stripped, case-insensitive), so the two
    // can't disagree about what counts as an attendee.
    unfold(raw).iter().any(|l| {
        let (name, _, _) = split_line(l);
        name == "ATTENDEE" || name == "ORGANIZER"
    })
}

#[cfg(test)]
mod mail_tests {
    use super::*;
    use crate::dav::discovery::{Homes, RemoteCollection};
    use crate::model::{FolderRole, NewMessage};
    use crate::store::dav::Dirty;

    const CAL_HOME: &str = "/remote.php/dav/calendars/u/";

    const INVITE: &str = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Test//EN\r\nMETHOD:REQUEST\r\n\
BEGIN:VEVENT\r\nUID:meet-1\r\nDTSTAMP:20261101T000000Z\r\nSEQUENCE:0\r\n\
DTSTART:20261110T100000Z\r\nDTEND:20261110T110000Z\r\nSUMMARY:Planning\r\n\
ORGANIZER;CN=Boss:mailto:boss@example.com\r\n\
ATTENDEE;CN=Quinn;PARTSTAT=NEEDS-ACTION;RSVP=TRUE:mailto:quinn@owner.example\r\n\
ATTENDEE;CN=Other;PARTSTAT=ACCEPTED:mailto:other@example.com\r\n\
X-KEEP:me\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";

    /// A store with a mail account (Inbox) and a Nextcloud account with one calendar that
    /// holds events and tasks. Returns (store, account, inbox, calendar).
    fn setup() -> (Store, i64, i64, i64) {
        let s = Store::open_in_memory().unwrap();
        let a = s.insert_account(&crate::store::tests::account_input("quinn@owner.example")).unwrap().id;
        let inbox = s.upsert_folder(a, "INBOX", "Inbox", Some("/"), Some(FolderRole::Inbox)).unwrap();
        let input = DavAccountInput {
            name: "NC".into(),
            server_url: "https://nc.example".into(),
            username: "u".into(),
            accept_invalid_certs: false,
        };
        let homes = Homes { principal: "/p/".into(), carddav_home: None, caldav_home: Some(CAL_HOME.into()) };
        let acct = s.insert_dav_account(&input, &homes).unwrap();
        let cal = |slug: &str, read_only: bool| RemoteCollection {
            href: format!("{CAL_HOME}{slug}/"),
            kind: CollectionKind::Calendar,
            name: slug.into(),
            color: None,
            read_only,
            supports_events: true,
            supports_tasks: true,
            ctag: None,
            sync_token: None,
        };
        s.apply_collection_list(acct.id, "https://nc.example", &[cal("personal", false), cal("shared", true)]).unwrap();
        let personal = s.list_collections(None).unwrap().into_iter().find(|c| c.name == "personal").unwrap().id;
        (s, a, inbox, personal)
    }

    /// The PARTSTAT on my ATTENDEE line.
    fn my_partstat(raw: &str) -> String {
        let line = unfold(raw).into_iter().find(|l| l.starts_with("ATTENDEE") && l.contains("quinn@owner.example")).unwrap();
        line.split(';').find_map(|p| p.strip_prefix("PARTSTAT=")).unwrap().split(':').next().unwrap().to_string()
    }

    fn deliver(s: &Store, account: i64, folder: i64, uid: u32, ics: &str) -> i64 {
        deliver_from(s, account, folder, uid, "boss@example.com", ics)
    }

    fn deliver_from(s: &Store, account: i64, folder: i64, uid: u32, from: &str, ics: &str) -> i64 {
        let raw = format!(
            "From: Someone <{from}>\r\nTo: quinn@owner.example\r\nSubject: Invitation: Planning\r\n\
Message-ID: <inv-{uid}@example.com>\r\nMIME-Version: 1.0\r\n\
Content-Type: multipart/alternative; boundary=\"b\"\r\n\r\n--b\r\nContent-Type: text/plain\r\n\r\n\
You're invited.\r\n--b\r\nContent-Type: text/calendar; method=REQUEST; charset=utf-8\r\n\r\n{ics}\r\n--b--\r\n"
        )
        .into_bytes();
        s.upsert_message(&NewMessage {
            account_id: account,
            folder_id: folder,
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

    #[test]
    fn dav_invitation_accept_update_decline_cancel() {
        let (s, a, inbox, cal) = setup();
        let m = deliver(&s, a, inbox, 1, INVITE);
        let inv = invitation_for_message(&s, m).unwrap().expect("an invitation");
        assert_eq!(inv.method, "REQUEST");
        assert_eq!(inv.existing_event_id, None);
        assert_eq!(inv.my_status, Some(AttendeeStatus::NeedsAction));

        // Accept: stored in the default (writable) calendar with my PARTSTAT, without METHOD,
        // everyone else untouched, and marked to be pushed with Schedule-Reply: F.
        let ans = answer_invitation(&s, m, AttendeeStatus::Accepted, None).unwrap();
        assert_eq!((ans.method.as_str(), ans.my_email.as_str(), ans.account_id), ("REQUEST", "quinn@owner.example", a));
        assert_eq!(ans.organizer.as_ref().map(|o| o.email.as_str()), Some("boss@example.com"));
        assert_eq!(ans.message_id_header.as_deref(), Some("inv-1@example.com"));
        let id = ans.event_id.unwrap();
        let o = s.get_object(id).unwrap();
        assert_eq!((o.collection_id, o.dirty, o.no_schedule), (cal, Dirty::New, true));
        assert!(!o.raw.contains("METHOD"), "{}", o.raw);
        assert_eq!(my_partstat(&o.raw), "ACCEPTED");
        assert!(o.raw.contains("ATTENDEE;CN=Other;PARTSTAT=ACCEPTED:mailto:other@example.com"));
        assert!(o.raw.contains("X-KEEP:me"));
        let inv = invitation_for_message(&s, m).unwrap().unwrap();
        assert_eq!((inv.existing_event_id, inv.my_status), (Some(id), Some(AttendeeStatus::Accepted)));

        // Pushed: the flag goes; a later answer sets it again on the same event.
        assert!(s.mark_pushed(id, o.local_rev, Some("\"e1\""), &o.raw).unwrap());
        assert!(!s.get_object(id).unwrap().no_schedule);
        let ans = answer_invitation(&s, m, AttendeeStatus::Tentative, None).unwrap();
        assert_eq!(ans.event_id, Some(id));
        let o = s.get_object(id).unwrap();
        assert_eq!((o.dirty, o.no_schedule), (Dirty::Modified, true));
        assert_eq!(my_partstat(&o.raw), "TENTATIVE");
        s.mark_pushed(id, o.local_rev, Some("\"e2\""), &o.raw).unwrap();

        // The organiser's update (higher SEQUENCE, another attendee, new time) replaces it.
        let update = INVITE
            .replace("SEQUENCE:0", "SEQUENCE:1")
            .replace("T100000Z", "T140000Z")
            .replace("T110000Z", "T150000Z")
            .replace("X-KEEP:me\r\n", "ATTENDEE:mailto:new@example.com\r\n");
        let m2 = deliver(&s, a, inbox, 2, &update);
        assert_eq!(invitation_for_message(&s, m2).unwrap().unwrap().existing_event_id, Some(id));
        answer_invitation(&s, m2, AttendeeStatus::Accepted, None).unwrap();
        let o = s.get_object(id).unwrap();
        assert!(o.raw.contains("DTSTART:20261110T140000Z") && o.raw.contains("new@example.com"), "{}", o.raw);
        assert_eq!(my_partstat(&o.raw), "ACCEPTED");
        // Answering the older invitation again keeps the newer details.
        answer_invitation(&s, m, AttendeeStatus::Accepted, None).unwrap();
        assert!(s.get_object(id).unwrap().raw.contains("DTSTART:20261110T140000Z"));
        s.mark_pushed(id, s.get_object(id).unwrap().local_rev, Some("\"e3\""), "x").unwrap();

        // Decline: removed quietly (a DELETE with Schedule-Reply: F).
        let ans = answer_invitation(&s, m, AttendeeStatus::Declined, None).unwrap();
        assert_eq!(ans.event_id, None);
        let o = s.get_object(id).unwrap();
        assert_eq!((o.dirty, o.no_schedule), (Dirty::Deleted, true));
        assert_eq!(invitation_for_message(&s, m).unwrap().unwrap().existing_event_id, None);
        // Declining what isn't in the calendar adds nothing.
        answer_invitation(&s, m, AttendeeStatus::Declined, None).unwrap();
        assert!(s.event_id_by_uid("meet-1").unwrap().is_none());

        // Accept into a chosen calendar, then a cancellation removes it whatever the answer.
        let id = answer_invitation(&s, m, AttendeeStatus::Accepted, Some(cal)).unwrap().event_id.unwrap();
        let cancel = INVITE.replace("METHOD:REQUEST", "METHOD:CANCEL").replace("SEQUENCE:0", "SEQUENCE:2");
        let m3 = deliver(&s, a, inbox, 3, &cancel);
        let inv = invitation_for_message(&s, m3).unwrap().unwrap();
        assert_eq!((inv.method.as_str(), inv.existing_event_id), ("CANCEL", Some(id)));
        answer_invitation(&s, m3, AttendeeStatus::Accepted, None).unwrap();
        let o = s.get_object(id).unwrap();
        assert_eq!((o.dirty, o.etag.as_deref(), o.no_schedule), (Dirty::Deleted, None, true), "never pushed: checked, then dropped");
        assert!(s.event_id_by_uid("meet-1").unwrap().is_none());
        // The decline earlier is remembered for that email; a cancellation isn't an answer.
        assert_eq!(invitation_for_message(&s, m).unwrap().unwrap().my_status, Some(AttendeeStatus::Accepted));
        assert_eq!(s.invitation_answer(m3).unwrap(), None);
    }

    fn event(collection_id: i64, start: i64) -> Event {
        Event {
            id: None,
            collection_id,
            uid: String::new(),
            recurrence_id: None,
            title: "Mine".into(),
            location: String::new(),
            description: String::new(),
            start,
            end: start + 3600,
            all_day: false,
            timezone: Some("UTC".into()),
            repeat: None,
            reminders: vec![],
            extra_reminders: None,
            show_as: "busy".into(),
            attendees: vec![],
            organizer: None,
        }
    }

    /// Stores `raw` as if pulled from the server (clean, with an ETag).
    fn pulled(s: &Store, cal: i64, name: &str, raw: &str) -> i64 {
        let coll = s.collection_row(cal).unwrap();
        let href = format!("{}{name}.ics", coll.href);
        s.store_server_object(&coll, &href, Some("\"1\""), raw, &s.index_ctx().unwrap()).unwrap();
        s.object_by_href(cal, &href).unwrap().unwrap().id
    }

    #[test]
    fn dav_meeting_writes_are_pushed_quietly() {
        let (s, _, _, cal) = setup();
        let meeting = without_method_for_tests(INVITE);
        // Edited (series), one occurrence deleted, deleted: all with Schedule-Reply: F.
        let id = pulled(&s, cal, "m", &meeting.replace("DTEND:20261110T110000Z", "DTEND:20261110T110000Z\r\nRRULE:FREQ=WEEKLY"));
        let mut e = get_event(&s, id, None).unwrap();
        e.title = "Planning (room 2)".into();
        save_event(&s, &e, EditScope::Series).unwrap();
        let o = s.get_object(id).unwrap();
        assert_eq!((o.dirty, o.no_schedule), (Dirty::Modified, true));
        assert!(o.raw.contains("SEQUENCE:0\r\n"), "someone else's meeting keeps its SEQUENCE: {}", o.raw);
        s.mark_pushed(id, o.local_rev, Some("\"2\""), &o.raw).unwrap();
        delete_event(&s, id, Some(1_794_909_600), EditScope::ThisOccurrence).unwrap();
        let o = s.get_object(id).unwrap();
        assert!(o.raw.contains("EXDATE") && o.no_schedule, "{}", o.raw);
        s.mark_pushed(id, o.local_rev, Some("\"3\""), &o.raw).unwrap();
        delete_event(&s, id, None, EditScope::Series).unwrap();
        let o = s.get_object(id).unwrap();
        assert_eq!((o.dirty, o.no_schedule), (Dirty::Deleted, true));
        // Stored as given (an invitation) too.
        let raw_id = put_event_raw(&s, cal, None, &meeting.replace("meet-1", "meet-2")).unwrap();
        assert!(s.get_object(raw_id).unwrap().no_schedule);

        // A plain event of mine isn't flagged.
        let mine = save_event(&s, &event(cal, 1_794_916_800), EditScope::Series).unwrap();
        assert!(!s.get_object(mine).unwrap().no_schedule);
    }

    fn without_method_for_tests(ics: &str) -> String {
        ical::without_method(ics).unwrap()
    }

    #[test]
    fn dav_invitation_to_one_occurrence_leaves_the_series() {
        let (s, a, inbox, cal) = setup();
        let series = without_method_for_tests(INVITE)
            .replace("DTEND:20261110T110000Z", "DTEND:20261110T110000Z\r\nRRULE:FREQ=WEEKLY")
            .replace("PARTSTAT=NEEDS-ACTION;RSVP=TRUE", "PARTSTAT=ACCEPTED");
        let id = pulled(&s, cal, "series", &series);
        let one = INVITE
            .replace("SEQUENCE:0", "RECURRENCE-ID:20261117T100000Z\r\nSEQUENCE:1")
            .replace("DTSTART:20261110T100000Z", "DTSTART:20261117T150000Z")
            .replace("DTEND:20261110T110000Z", "DTEND:20261117T160000Z");
        let m = deliver(&s, a, inbox, 1, &one);
        let inv = invitation_for_message(&s, m).unwrap().unwrap();
        assert_eq!(inv.existing_event_id, Some(id));
        assert_eq!(inv.my_status, Some(AttendeeStatus::NeedsAction), "the occurrence's answer, not the series'");

        // Tentative for that one: merged in; the series and my answer to it stay.
        assert_eq!(answer_invitation(&s, m, AttendeeStatus::Tentative, None).unwrap().event_id, Some(id));
        let o = s.get_object(id).unwrap();
        assert!(o.raw.starts_with(&series[..series.find("END:VEVENT").unwrap()]), "{}", o.raw);
        assert_eq!(o.raw.matches("BEGIN:VEVENT").count(), 2);
        assert!(o.raw.contains("PARTSTAT=ACCEPTED:mailto:quinn") && o.raw.contains("PARTSTAT=TENTATIVE;RSVP=TRUE:mailto:quinn"), "{}", o.raw);
        assert!(o.no_schedule);
        assert_eq!(invitation_for_message(&s, m).unwrap().unwrap().my_status, Some(AttendeeStatus::Tentative));
        // 10, 17 (moved to 15:00) and 24 November.
        let occ = list_events(&s, 1_794_182_400, 1_794_182_400 + 21 * DAY).unwrap();
        assert_eq!(occ.iter().map(|o| o.start).collect::<Vec<_>>(), vec![1_794_304_800, 1_794_927_600, 1_795_514_400]);

        // Declining it: that occurrence goes (an EXDATE); the series stays in the calendar.
        let ans = answer_invitation(&s, m, AttendeeStatus::Declined, None).unwrap();
        assert_eq!(ans.event_id, Some(id));
        let o = s.get_object(id).unwrap();
        assert!(o.raw.contains("EXDATE:20261117T100000Z") && o.raw.matches("BEGIN:VEVENT").count() == 1, "{}", o.raw);
        assert!(get_event(&s, id, None).is_ok());
        // A cancellation of one occurrence likewise.
        let cancel = one.replace("METHOD:REQUEST", "METHOD:CANCEL").replace("20261117T100000Z", "20261124T100000Z");
        let m2 = deliver(&s, a, inbox, 2, &cancel);
        answer_invitation(&s, m2, AttendeeStatus::Accepted, None).unwrap();
        assert!(s.get_object(id).unwrap().raw.contains("20261124T100000Z"));
        assert!(get_event(&s, id, None).is_ok(), "the series is still there");
    }

    #[test]
    fn dav_spoofed_invitations_cant_touch_the_stored_event() {
        let (s, a, inbox, cal) = setup();
        let meeting = without_method_for_tests(INVITE).replace("PARTSTAT=NEEDS-ACTION;RSVP=TRUE", "PARTSTAT=ACCEPTED");
        let id = pulled(&s, cal, "m", &meeting);
        let before = s.get_object(id).unwrap().raw;

        // A cancellation with the meeting's UID from someone else: refused, nothing changes.
        let cancel = INVITE.replace("METHOD:REQUEST", "METHOD:CANCEL").replace("SEQUENCE:0", "SEQUENCE:5");
        let m = deliver_from(&s, a, inbox, 1, "mallory@evil.example", &cancel);
        let err = answer_invitation(&s, m, AttendeeStatus::Accepted, None).unwrap_err();
        assert!(matches!(&err, Error::Invalid(t) if t == NOT_FROM_ORGANISER), "{err:?}");
        // Same, naming themselves organiser.
        let theirs = cancel.replace("mailto:boss@example.com", "mailto:mallory@evil.example");
        let m = deliver_from(&s, a, inbox, 2, "mallory@evil.example", &theirs);
        assert!(answer_invitation(&s, m, AttendeeStatus::Accepted, None).is_err());
        // Even From the organiser's address, an ORGANIZER that isn't the stored one can't.
        let m = deliver_from(&s, a, inbox, 3, "boss@example.com", &theirs);
        assert!(answer_invitation(&s, m, AttendeeStatus::Accepted, None).is_err());
        assert_eq!(s.get_object(id).unwrap().raw, before);

        // A newer "update" from someone else: shown as not yet in the calendar; accepting it
        // adds an event of its own (new UID) and leaves the stored one alone.
        let update = INVITE.replace("SEQUENCE:0", "SEQUENCE:3").replace("SUMMARY:Planning", "SUMMARY:Send gift cards");
        let m = deliver_from(&s, a, inbox, 4, "mallory@evil.example", &update);
        let inv = invitation_for_message(&s, m).unwrap().unwrap();
        assert_eq!(inv.existing_event_id, None);
        let ans = answer_invitation(&s, m, AttendeeStatus::Accepted, None).unwrap();
        let other = ans.event_id.unwrap();
        assert_ne!(other, id);
        assert_eq!(s.get_object(id).unwrap().raw, before);
        let o = s.get_object(other).unwrap();
        assert!(o.raw.contains("SUMMARY:Send gift cards") && !o.raw.contains("UID:meet-1"), "{}", o.raw);
        // Declining it changes nothing.
        let m = deliver_from(&s, a, inbox, 5, "mallory@evil.example", &update.replace("SEQUENCE:3", "SEQUENCE:4"));
        answer_invitation(&s, m, AttendeeStatus::Declined, None).unwrap();
        assert_eq!(s.get_object(id).unwrap().raw, before);

        // The organiser's delegate (SENT-BY on the organiser line) may update it, and a VEVENT
        // about another event in the same message is ignored.
        let delegated = update
            .replace("ORGANIZER;CN=Boss:", "ORGANIZER;CN=Boss;SENT-BY=\"mailto:pa@example.com\":")
            .replace("SUMMARY:Send gift cards", "SUMMARY:Planning (moved)")
            .replace(
                "END:VCALENDAR",
                "BEGIN:VEVENT\r\nUID:someone-elses\r\nDTSTAMP:20261101T000000Z\r\nDTSTART:20261111T100000Z\r\n\
SUMMARY:Stowaway\r\nEND:VEVENT\r\nEND:VCALENDAR",
            );
        // A delegate named only in the incoming message is not trusted: anyone could write
        // SENT-BY with their own address.
        let m = deliver_from(&s, a, inbox, 6, "PA@example.com", &delegated);
        assert_eq!(invitation_for_message(&s, m).unwrap().unwrap().existing_event_id, None);
        assert_eq!(s.get_object(id).unwrap().raw, before);
        // Once the stored copy names the delegate (as Exchange writes it), they may update it.
        let stored = before.replace("ORGANIZER;CN=Boss:", "ORGANIZER;CN=Boss;SENT-BY=\"mailto:pa@example.com\":");
        assert!(crate::dav::ical::from_organiser(&delegated, &stored, "PA@example.com"));
        assert!(!crate::dav::ical::from_organiser(&delegated, &before, "PA@example.com"));
        assert!(!crate::dav::ical::from_organiser(&delegated, &stored, "mallory@evil.example"));
    }

    #[test]
    fn dav_invitation_never_changes_a_private_event() {
        let (s, a, inbox, cal) = setup();
        // My own event (no organiser) that happens to share the UID.
        let private = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:meet-1\r\nDTSTAMP:20261101T000000Z\r\n\
DTSTART:20261110T100000Z\r\nDTEND:20261110T110000Z\r\nSUMMARY:Dentist\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        let id = pulled(&s, cal, "mine", private);
        let cancel = INVITE.replace("METHOD:REQUEST", "METHOD:CANCEL");
        let m = deliver(&s, a, inbox, 1, &cancel);
        assert!(answer_invitation(&s, m, AttendeeStatus::Accepted, None).is_err());
        let m = deliver(&s, a, inbox, 2, &INVITE.replace("SEQUENCE:0", "SEQUENCE:9"));
        assert_eq!(invitation_for_message(&s, m).unwrap().unwrap().existing_event_id, None);
        let ans = answer_invitation(&s, m, AttendeeStatus::Accepted, None).unwrap();
        assert_ne!(ans.event_id, Some(id));
        let m = deliver(&s, a, inbox, 3, &INVITE.replace("SEQUENCE:0", "SEQUENCE:10"));
        answer_invitation(&s, m, AttendeeStatus::Declined, None).unwrap();
        assert_eq!(s.get_object(id).unwrap().raw, private);
        assert_eq!(s.get_object(id).unwrap().dirty, Dirty::None);
    }

    #[test]
    fn dav_invitation_needs_me_on_the_list() {
        let (s, a, inbox, _) = setup();
        let to_alias = INVITE.replace("quinn@owner.example", "quinn.sample@example.org");
        let m = deliver(&s, a, inbox, 1, &to_alias);
        let err = answer_invitation(&s, m, AttendeeStatus::Accepted, None).unwrap_err();
        assert!(matches!(&err, Error::Invalid(t) if t.contains("attendee list")), "{err:?}");
        assert!(s.event_id_by_uid("meet-1").unwrap().is_none(), "nothing stored");
        // With the address as an alias, it's me.
        s.set_setting(ALIASES_SETTING, " Quinn.Sample@example.org , other@alias.example").unwrap();
        assert!(my_emails(&s).unwrap().contains(&"quinn.sample@example.org".to_string()));
        let ans = answer_invitation(&s, m, AttendeeStatus::Accepted, None).unwrap();
        assert_eq!(ans.my_email, "quinn.sample@example.org");
        // A published event (no reply expected) can be added without being on any list.
        let published = INVITE.replace("METHOD:REQUEST", "METHOD:PUBLISH").replace("meet-1", "pub-1").replace("quinn@owner.example", "x@y.example");
        let p = deliver(&s, a, inbox, 2, &published);
        assert!(!invitation_for_message(&s, p).unwrap().unwrap().can_reply);
        assert!(answer_invitation(&s, p, AttendeeStatus::Accepted, None).unwrap().event_id.is_some());
    }

    #[test]
    fn dav_task_lists_and_reminders_ignore_the_calendar_list() {
        let (s, a, inbox, cal) = setup();
        let msg = s.upsert_message(&crate::store::tests::msg(a, inbox, Some(1), "abc@x", ("B", "b@x"), "Report", "x", 1)).unwrap();
        let t = task_from_message(&s, msg, None, None).unwrap();
        // Flagging the same email again finds the open task.
        assert_eq!(task_from_message(&s, msg, None, None).unwrap(), t);
        let q = TaskQuery { collection_id: None, include_completed: false, due_before: None, search: None };
        // Hiding the calendar from the calendar list leaves its tasks in the To-Do List...
        set_collection_visible(&s, cal, false).unwrap();
        assert_eq!(list_tasks(&s, &q).unwrap().len(), 1);
        // ... which has its own tick.
        set_collection_tasks_visible(&s, cal, false).unwrap();
        assert!(!s.get_collection(cal).unwrap().tasks_visible);
        assert!(list_tasks(&s, &q).unwrap().is_empty());
        assert_eq!(list_tasks(&s, &TaskQuery { collection_id: Some(cal), ..q.clone() }).unwrap().len(), 1);
        // Completed, then flagged again: a new task.
        set_task_completed(&s, t, true).unwrap();
        assert_ne!(task_from_message(&s, msg, None, None).unwrap(), t);

        // A reminder in a hidden calendar still comes due.
        let start = now() + 600;
        let mut e = event(cal, start);
        e.reminders = vec![15];
        save_event(&s, &e, EditScope::Series).unwrap();
        let due = due_reminders(&s, now() + 1, now() - 600).unwrap();
        assert_eq!(due.len(), 1, "{due:?}");
        // That one is past; the next to come is 15 minutes before one in two hours.
        assert_eq!(next_reminder(&s, now() + 1).unwrap(), None);
        let later = now() + 7200;
        let mut e = event(cal, later);
        e.reminders = vec![15];
        save_event(&s, &e, EditScope::Series).unwrap();
        assert_eq!(next_reminder(&s, now() + 1).unwrap(), Some(later - 900));
    }

    #[test]
    fn dav_long_events_are_listed_without_a_long_look_back() {
        let (s, _, _, cal) = setup();
        let start = 1_794_787_200; // 2026-11-17
        let mut long = event(cal, start - 800 * DAY);
        long.end = start + 30 * DAY;
        long.title = "Sabbatical".into();
        save_event(&s, &long, EditScope::Series).unwrap();
        let short = save_event(&s, &event(cal, start + 3600), EditScope::Series).unwrap();
        let titles = |s: &Store| list_events(s, start, start + DAY).unwrap().into_iter().map(|o| o.title).collect::<Vec<_>>();
        assert_eq!(titles(&s), vec!["Sabbatical", "Mine"]);
        // The look-back is capped, and shrinks back when the long event goes.
        assert_eq!(s.lookback_for_tests(), 366 * DAY);
        let id = list_events(&s, start, start + DAY).unwrap()[0].event_id;
        delete_event(&s, id, None, EditScope::Series).unwrap();
        assert_eq!(titles(&s), vec!["Mine"]);
        assert_eq!(s.lookback_for_tests(), 3600);
        let _ = short;
    }

    /// Samsung Calendar's yearly all-day rule (BYMONTHDAY, no BYMONTH) is listed, and
    /// reminds, once a year, and the migration that comes with the fix expands repeating
    /// events again.
    #[test]
    fn dav_yearly_bymonthday_rule_is_listed_once_a_year() {
        let (s, _, _, cal) = setup();
        let ts = |y: i32, m: u32, d: u32| chrono::NaiveDate::from_ymd_opt(y, m, d).unwrap().and_time(chrono::NaiveTime::MIN).and_utc().timestamp();
        let ics = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Example//Sample//EN\r\nBEGIN:VEVENT\r\n\
UID:yearly-sample@example.com\r\nDTSTART;VALUE=DATE:20000306\r\nDTEND;VALUE=DATE:20000307\r\n\
SUMMARY:Sam Sample's birthday\r\nRRULE:FREQ=YEARLY;WKST=MO;INTERVAL=1;BYMONTHDAY=6\r\n\
BEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:-PT9H\r\nDESCRIPTION:Reminder\r\nEND:VALARM\r\n\
END:VEVENT\r\nEND:VCALENDAR\r\n";
        let id = pulled(&s, cal, "yearly", ics);
        let starts = |s: &Store| list_events(s, ts(2027, 1, 1), ts(2028, 1, 1)).unwrap().into_iter().map(|o| o.start).collect::<Vec<_>>();
        assert_eq!(starts(&s), vec![ts(2027, 3, 6)]);
        // No reminder for a 6 February; the next is the evening before 6 March.
        assert_eq!(next_reminder(&s, ts(2027, 1, 10)).unwrap(), None);
        assert_eq!(next_reminder(&s, ts(2027, 2, 10)).unwrap(), Some(ts(2027, 3, 6) - 9 * 3600));

        // A database expanded the old way (every month) is expanded again by the migration.
        s.conn
            .execute(
                "INSERT INTO event_instances (object_id, collection_id, start, end, all_day, title) VALUES (?1, ?2, ?3, ?4, 1, 'stale')",
                rusqlite::params![id, cal, ts(2027, 4, 6), ts(2027, 4, 7)],
            )
            .unwrap();
        assert_eq!(starts(&s), vec![ts(2027, 3, 6), ts(2027, 4, 6)]);
        s.conn.execute_batch(include_str!("../store/schema_14.sql")).unwrap();
        assert_eq!(next_reminder(&s, ts(2027, 3, 10)).unwrap(), None);
        assert_eq!(starts(&s), vec![ts(2027, 3, 6)]);
    }

    #[test]
    fn dav_invitation_read_only_calendar_and_replies_ignored() {
        let (s, a, inbox, _) = setup();
        let shared = s.list_collections(None).unwrap().into_iter().find(|c| c.name == "shared").unwrap().id;
        let m = deliver(&s, a, inbox, 1, INVITE);
        assert!(answer_invitation(&s, m, AttendeeStatus::Accepted, Some(shared)).is_err());
        // A REPLY from an attendee isn't an invitation to answer.
        let reply = INVITE.replace("METHOD:REQUEST", "METHOD:REPLY");
        let r = deliver(&s, a, inbox, 2, &reply);
        assert!(invitation_for_message(&s, r).unwrap().is_none());
        // Plain mail has none.
        let plain = s.upsert_message(&crate::store::tests::msg(a, inbox, Some(3), "p@x", ("B", "b@x"), "Hi", "x", 1)).unwrap();
        assert!(invitation_for_message(&s, plain).unwrap().is_none());
    }

    #[test]
    fn dav_task_from_message_uses_the_default_list() {
        let (s, a, inbox, cal) = setup();
        let m = s
            .upsert_message(&crate::store::tests::msg(a, inbox, Some(1), "abc@x", ("B", "b@x"), "  Quarterly report ", "x", 1))
            .unwrap();
        let due = 1_793_577_600; // 2026-11-02, a day
        let id = task_from_message(&s, m, None, Some(due)).unwrap();
        let t = get_task(&s, id).unwrap();
        assert_eq!(t.collection_id, cal);
        assert_eq!(t.title, "Quarterly report");
        assert_eq!(t.linked_message_id.as_deref(), Some("abc@x"));
        assert_eq!((t.due, t.all_day), (Some(due), true));
        assert_eq!(s.message_by_message_id("<abc@x>").unwrap().map(|m| m.id), Some(m));

        // A chosen list in the settings wins; a read-only one is skipped.
        let shared = s.list_collections(None).unwrap().into_iter().find(|c| c.name == "shared").unwrap().id;
        s.set_setting(DEFAULT_TASK_LIST_SETTING, &shared.to_string()).unwrap();
        assert_eq!(default_task_list(&s).unwrap(), Some(cal));
        assert_eq!(default_event_calendar(&s).unwrap(), Some(cal));
    }
}
