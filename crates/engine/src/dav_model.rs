//! Shared types for Nextcloud contacts, calendars and tasks (CardDAV / CalDAV). Like
//! `model.rs`, this is a contract: `ui/src/lib/types-dav.ts` mirrors it. Don't rename fields.
//!
//! Times are Unix seconds (UTC). All-day items use midnight UTC of the date and set `all_day`.

use serde::{Deserialize, Serialize};

/// What the user enters to connect a Nextcloud (or any CardDAV/CalDAV) server. The app
/// password is passed separately and kept in the keychain as `dav:<scope>:<id>`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DavAccountInput {
    pub name: String,
    /// e.g. "https://cloud.example.com". Discovery finds the DAV endpoints.
    pub server_url: String,
    pub username: String,
    #[serde(default)]
    pub accept_invalid_certs: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DavAccount {
    pub id: i64,
    pub name: String,
    pub server_url: String,
    pub username: String,
    pub accept_invalid_certs: bool,
    /// Discovered address-book home set and calendar home set.
    pub carddav_home: Option<String>,
    pub caldav_home: Option<String>,
}

/// Nextcloud Login Flow v2: the user signs in in their browser and the app is handed an
/// app password. `login_url` is opened in the browser; poll with the token.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LoginFlow {
    pub login_url: String,
    pub poll_token: String,
    pub poll_endpoint: String,
    /// Polls (like the start) accept a self-signed or otherwise invalid certificate: the
    /// dialog's "Accept invalid certificates" tick box.
    #[serde(default)]
    pub accept_invalid_certs: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LoginFlowResult {
    pub server_url: String,
    pub username: String,
    pub app_password: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CollectionKind {
    AddressBook,
    Calendar,
}

/// An address book or a calendar (a calendar may hold events, tasks or both).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Collection {
    pub id: i64,
    pub dav_account_id: i64,
    pub kind: CollectionKind,
    pub url: String,
    pub name: String,
    /// "#RRGGBB".
    pub color: Option<String>,
    pub read_only: bool,
    pub supports_events: bool,
    pub supports_tasks: bool,
    /// Ticked in the calendar list / shown in People. Local setting.
    pub visible: bool,
    /// Number of contacts, events or open tasks.
    pub count: u32,
    /// Ticked in the To-Do List (tasks with no list chosen come from these). Local setting,
    /// apart from `visible`, which is the calendar list's.
    #[serde(default = "yes")]
    pub tasks_visible: bool,
}

fn yes() -> bool {
    true
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LabeledValue {
    /// "home", "work", "cell", "other", or a custom label.
    pub label: String,
    pub value: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PostalAddress {
    pub label: String,
    pub street: String,
    pub locality: String,
    pub region: String,
    pub postcode: String,
    pub country: String,
}

/// A row in the People list.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContactSummary {
    pub id: i64,
    pub collection_id: i64,
    pub display_name: String,
    pub email: Option<String>,
    pub organization: Option<String>,
    /// Lower-cased "family given" (or display name) for A–Z grouping.
    pub sort_key: String,
    pub has_photo: bool,
    /// Job title, first phone number and groups: the card and list views and the group
    /// filter use them without fetching every contact.
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub phone: Option<String>,
    #[serde(default)]
    pub groups: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Contact {
    /// None when creating.
    pub id: Option<i64>,
    pub collection_id: i64,
    /// vCard UID; empty when creating (the engine assigns one).
    #[serde(default)]
    pub uid: String,
    pub display_name: String,
    #[serde(default)]
    pub prefix: String,
    #[serde(default)]
    pub given_name: String,
    #[serde(default)]
    pub middle_name: String,
    #[serde(default)]
    pub family_name: String,
    #[serde(default)]
    pub suffix: String,
    #[serde(default)]
    pub nickname: String,
    #[serde(default)]
    pub organization: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub emails: Vec<LabeledValue>,
    #[serde(default)]
    pub phones: Vec<LabeledValue>,
    #[serde(default)]
    pub addresses: Vec<PostalAddress>,
    #[serde(default)]
    pub urls: Vec<LabeledValue>,
    /// "YYYY-MM-DD" or "--MM-DD" (no year).
    pub birthday: Option<String>,
    #[serde(default)]
    pub notes: String,
    /// Contact groups (vCard CATEGORIES), as Nextcloud shows them.
    #[serde(default)]
    pub groups: Vec<String>,
    /// "data:image/...;base64,..." for display; set to Some("") to remove the photo.
    pub photo: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AttendeeStatus {
    NeedsAction,
    Accepted,
    Declined,
    Tentative,
    Delegated,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Attendee {
    pub name: Option<String>,
    pub email: String,
    pub status: AttendeeStatus,
    /// REQ-PARTICIPANT / OPT-PARTICIPANT / CHAIR ...
    pub role: String,
}

/// One occurrence of an event in a time window (recurring events give one per occurrence).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EventOccurrence {
    /// Local id of the event object (shared by all occurrences of a series).
    pub event_id: i64,
    pub collection_id: i64,
    /// Start of this occurrence as originally scheduled (RECURRENCE-ID), for recurring events.
    pub recurrence_id: Option<i64>,
    pub title: String,
    pub location: String,
    pub start: i64,
    pub end: i64,
    pub all_day: bool,
    pub is_recurring: bool,
    pub has_attendees: bool,
    /// The account owner's own participation status, if they're an attendee.
    pub my_status: Option<AttendeeStatus>,
    /// "busy", "free", "tentative", "oof" (Outlook's show-as).
    pub show_as: String,
    pub color: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RepeatFreq {
    Daily,
    Weekly,
    Monthly,
    Yearly,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Repeat {
    pub freq: RepeatFreq,
    pub interval: u32,
    /// For weekly: "MO", "TU", ...
    #[serde(default)]
    pub by_day: Vec<String>,
    /// Unix seconds (inclusive) or a count; at most one.
    pub until: Option<i64>,
    pub count: Option<u32>,
    /// When the rule is something the editor can't represent (e.g. BYSETPOS); shown read-only,
    /// and kept as-is unless the user replaces it.
    pub raw_rule: Option<String>,
    /// A series made only of set dates (RDATE, no rule): every occurrence's start, the first
    /// one included. `freq` and the rest mean nothing then; shown read-only as "Custom dates"
    /// and kept as-is unless the user replaces the repeat (or removes it).
    #[serde(default)]
    pub custom_dates: Vec<i64>,
}

/// An event as edited in the event window. For a recurring event this is the series unless
/// `recurrence_id` is set, in which case it's that one occurrence.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Event {
    /// None when creating.
    pub id: Option<i64>,
    pub collection_id: i64,
    #[serde(default)]
    pub uid: String,
    pub recurrence_id: Option<i64>,
    pub title: String,
    #[serde(default)]
    pub location: String,
    /// Plain text.
    #[serde(default)]
    pub description: String,
    pub start: i64,
    pub end: i64,
    pub all_day: bool,
    /// IANA zone the times were entered in, e.g. "Europe/London". None = floating/UTC.
    pub timezone: Option<String>,
    pub repeat: Option<Repeat>,
    /// Minutes before start; empty = no reminder.
    #[serde(default)]
    pub reminders: Vec<i32>,
    /// The reminders `reminders` can't hold: ones at a set time, and e-mail reminders (sent
    /// by the server; OtherLook only shows and keeps them). None leaves the stored ones as
    /// they are, for callers that don't know this field.
    #[serde(default)]
    pub extra_reminders: Option<Vec<Reminder>>,
    #[serde(default = "default_show_as")]
    pub show_as: String,
    /// Who's invited. Written only for a meeting the user organises, through
    /// `send_meeting` (which mails them itself); every other save keeps them as they are.
    #[serde(default)]
    pub attendees: Vec<Attendee>,
    pub organizer: Option<Attendee>,
}

fn default_show_as() -> String {
    "busy".into()
}

/// A reminder other than "display, some minutes before the start" (see `Event::reminders`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Reminder {
    /// "display" (a notification) or "email" (sent by the server; can't be added here).
    pub kind: String,
    /// Minutes before the start (negative: after it). None when `at` is set.
    pub minutes_before: Option<i32>,
    /// At this time (Unix seconds), whatever the event's start.
    pub at: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum EditScope {
    /// Only this occurrence (needs `recurrence_id`).
    ThisOccurrence,
    /// The whole series.
    Series,
    /// This occurrence and every later one (needs `recurrence_id`): the series is split,
    /// as Outlook and Google do. The original ends before the occurrence; a new series (a
    /// new UID) starts there with the changes, taking the later changed and deleted
    /// occurrences with it.
    ThisAndFollowing,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Task {
    /// None when creating.
    pub id: Option<i64>,
    pub collection_id: i64,
    #[serde(default)]
    pub uid: String,
    pub title: String,
    #[serde(default)]
    pub description: String,
    pub start: Option<i64>,
    pub due: Option<i64>,
    /// `due` / `start` are dates, not times.
    #[serde(default)]
    pub all_day: bool,
    #[serde(default)]
    pub completed: bool,
    pub completed_at: Option<i64>,
    /// 0 = none, 1 = high ... 9 = low (iCalendar); 1-4 high, 5 medium, 6-9 low.
    #[serde(default)]
    pub priority: u8,
    #[serde(default)]
    pub percent: u8,
    /// UID of the parent task (RELATED-TO), for subtasks.
    pub parent_uid: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    /// Message-ID of the email this task was made from ("flag for follow up").
    pub linked_message_id: Option<String>,
    #[serde(default)]
    pub is_recurring: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskQuery {
    /// None = every task list ticked in the To-Do List (`Collection::tasks_visible`).
    pub collection_id: Option<i64>,
    #[serde(default)]
    pub include_completed: bool,
    /// Only tasks due before this (Unix seconds). Used by the To-Do Bar.
    pub due_before: Option<i64>,
    #[serde(default)]
    pub search: Option<String>,
}

/// An `.ics` invitation found in an email, for the reading pane's Accept / Tentative /
/// Decline bar.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Invitation {
    /// REQUEST, CANCEL, REPLY ...
    pub method: String,
    pub event: Event,
    /// Already in one of the user's calendars (by UID).
    pub existing_event_id: Option<i64>,
    pub my_status: Option<AttendeeStatus>,
    /// A meeting request the user can answer with a reply to the organiser: false for a
    /// published event (METHOD:PUBLISH or none), a cancellation, or one whose organiser
    /// isn't a person to write to (none, or a no-reply address).
    #[serde(default)]
    pub can_reply: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", rename_all_fields = "camelCase", tag = "type")]
pub enum DavEvent {
    /// Contacts, events or tasks in these collections changed (sync or local edit).
    CollectionsChanged { dav_account_id: i64, collection_ids: Vec<i64> },
    /// The list of collections itself changed (added/removed/renamed).
    CollectionListChanged { dav_account_id: i64 },
    SyncStatus { dav_account_id: i64, status: crate::model::SyncState },
    /// A local change couldn't be saved (e.g. it was changed on the server first).
    ChangeFailed { dav_account_id: i64, message: String },
    /// A task or event reminder is due.
    Reminder { title: String, at: i64, event_id: Option<i64>, task_id: Option<i64> },
}

// ---------------------------------------------------- meetings the user organises

/// Who hears about a change to a meeting the user organises: Outlook's "Send update to
/// attendees?". OtherLook mails them itself (iMIP); the server never does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MeetingNotify {
    /// Everyone invited gets the invitation or update (METHOD:REQUEST); anyone taken off
    /// the list gets a cancellation (METHOD:CANCEL).
    All,
    /// Only attendees added (a REQUEST) or taken off (a CANCEL) hear about it.
    AddedOrRemoved,
    /// Nobody is told; only the calendar changes.
    None,
}

/// What sending a meeting came to.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MeetingSent {
    pub event_id: i64,
    /// Addresses sent the invitation or update.
    pub invited: Vec<String>,
    /// Addresses sent a cancellation (taken off the list).
    pub cancelled: Vec<String>,
    /// The meeting was saved but some of its mail couldn't be sent (or may not have gone):
    /// what to tell the user. Sending the meeting again with nothing else changed sends
    /// only what didn't go.
    #[serde(default)]
    pub error: Option<String>,
    /// Addresses whose message may or may not have gone (the server never confirmed it).
    /// It's never sent again by itself.
    #[serde(default)]
    pub unconfirmed: Vec<String>,
}

/// An attendee's response (METHOD:REPLY) found in an email, for the organiser's
/// "Jane accepted" bar and its "Update tracking" button.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MeetingReply {
    /// The meeting in the calendar it answers (by UID), if there is one.
    pub event_id: Option<i64>,
    /// The occurrence answered; None for the whole meeting.
    pub recurrence_id: Option<i64>,
    pub title: String,
    /// Who answered, with their answer as `status`.
    pub attendee: Attendee,
    /// Their note, if they wrote one.
    pub comment: Option<String>,
    /// The meeting's tracking already shows this answer.
    pub tracked: bool,
    /// Why the tracking can't take it (not from that attendee's address, not on the list,
    /// not a meeting the user organises, not in the calendar). None when it can.
    pub problem: Option<String>,
}
