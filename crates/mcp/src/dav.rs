//! Nextcloud tools: contacts, calendar and tasks, through `otherlook_engine::dav::ops`.
//!
//! Reads come from OtherLook's local copy. Writes are saved locally and marked for the
//! OtherLook app to push to Nextcloud (within a few seconds while it's running, otherwise
//! when it next starts).
//!
//! Attendees are never written. New events can't have any, and an event that already has
//! attendees or an organizer can't be changed or deleted from here: Nextcloud emails them
//! whenever such an event changes, so those edits belong in the app.

use std::collections::HashMap;

use chrono::{DateTime, Datelike, Days, Local, NaiveDate, NaiveTime, TimeZone};
use otherlook_engine::dav::ops;
use otherlook_engine::dav_model::{
    AttendeeStatus, Collection, CollectionKind, Contact, EditScope, Event, LabeledValue, Repeat, RepeatFreq, Task,
    TaskQuery,
};
use otherlook_engine::Store;
use serde_json::{json, Map, Value};

use crate::text;
use crate::tools::{as_int, plural, Args, Tool, ToolError, R};

pub const NO_NEXTCLOUD: &str =
    "No Nextcloud account is set up in OtherLook yet. Add one under File → Add Account → Nextcloud.";

pub const DAV_SYNC_NOTE: &str = "Saved in OtherLook now; OtherLook syncs it to Nextcloud within a few seconds while it's running, or when it next starts.";

pub const MEETING_REFUSAL: &str =
    "This is a meeting with other people; change it in OtherLook so attendees are handled properly.";

pub const ATTENDEES_REFUSED: &str = "Events can't have attendees here: OtherLook never invites anyone on Claude's behalf. For a meeting with other people, draft an invitation email instead (save_draft) for the user to review, and add the event without attendees if they want it in their calendar.";

const DAY: i64 = 86_400;
const MAX_WINDOW_DAYS: i64 = 366;
const EVENT_LIMIT: usize = 500;
const SLOT_LIMIT: usize = 100;
const TASK_LIMIT: usize = 200;
const DESCRIPTION_LIMIT: usize = 20_000;
const NOTES_EXCERPT: usize = 300;
const WORK_START: (u32, u32) = (9, 0);
const WORK_END: (u32, u32) = (17, 30);

// ------------------------------------------------------------------------------ definitions

fn date_prop(what: &str) -> Value {
    json!({ "type": "string", "description": what })
}

fn rid_prop() -> Value {
    json!({
        "type": "string",
        "description": "Which occurrence of a repeating event: the recurrence_id list_events gives for it.",
    })
}

fn scope_prop() -> Value {
    json!({
        "type": "string",
        "enum": ["occurrence", "series"],
        "description": "For a repeating event: \"occurrence\" (just the one at recurrence_id) or \"series\" (every occurrence). Either is fine for a one-off event.",
    })
}

fn labeled_prop(what: &str, example: &str) -> Value {
    json!({
        "type": "array",
        "items": { "type": "string" },
        "description": format!("{what}, each optionally with a label first: \"{example}\". Labels: home, work, cell (phones), other, or your own."),
    })
}

fn contact_props(with_id: bool) -> Value {
    let mut p = json!({
        "address_book_id": { "type": "integer", "description": if with_id { "Move the contact to this address book (from list_calendars)." } else { "Address book (from list_calendars). Default: the first writable one." } },
        "display_name": { "type": "string", "description": "Full name as shown, e.g. \"Jane Smith\"." },
        "emails": labeled_prop("Email addresses", "work: jane@example.com"),
        "phones": labeled_prop("Phone numbers", "cell: +44 7700 900123"),
        "organisation": { "type": "string", "description": "Company or organisation." },
        "title": { "type": "string", "description": "Job title." },
        "notes": { "type": "string", "description": "Notes (plain text)." },
    });
    if with_id {
        p["id"] = json!({ "type": "integer", "description": "Contact id (from search_contacts)." });
    }
    p
}

pub(crate) const TOOLS: &[Tool] = &[
    Tool {
        name: "list_calendars",
        title: "List calendars and task lists",
        description: "Lists the Nextcloud calendars and task lists (id, name, account, colour, read_only, whether each holds events and/or tasks) and the address books, with the ids used by default for new events, tasks and contacts.",
        read_only: true,
        destructive: false,
        idempotent: true,
        schema: || json!({ "type": "object", "properties": {}, "additionalProperties": false }),
    },
    Tool {
        name: "list_events",
        title: "List calendar events",
        description: "Lists calendar events from from to to (default: today and the next 7 days; at most 366 days), one entry per occurrence of a repeating event, by start. Returns event_id, recurrence_id, title, start, end, all_day, location, calendar, recurring, attendees (a count) and my_status. Times are local with an offset; all-day events give dates, end being the last day.",
        read_only: true,
        destructive: false,
        idempotent: true,
        schema: || {
            json!({
                "type": "object",
                "properties": {
                    "from": date_prop("Start: ISO date (2026-11-02, from the start of that day) or datetime (2026-11-02T14:00, local time unless an offset is given). Default: today."),
                    "to": date_prop("End: ISO date (up to the end of that day) or datetime. Default: 7 days after from."),
                    "calendar_id": { "type": "integer", "description": "Only this calendar (from list_calendars). Default: every visible calendar." }
                },
                "additionalProperties": false,
            })
        },
    },
    Tool {
        name: "get_event",
        title: "Read an event",
        description: "Reads one event in full: times, timezone, location, description, repeat rule, reminders, show-as, organizer and attendees (read-only). Give recurrence_id (from list_events) for one occurrence of a repeating event.",
        read_only: true,
        destructive: false,
        idempotent: true,
        schema: || {
            json!({
                "type": "object",
                "properties": {
                    "event_id": { "type": "integer", "description": "Event id (from list_events)." },
                    "recurrence_id": rid_prop()
                },
                "required": ["event_id"],
                "additionalProperties": false,
            })
        },
    },
    Tool {
        name: "find_free_time",
        title: "Find free time",
        description: "Finds free slots of at least duration_minutes between from and to. Events shown as busy, tentative or out of office count as busy; free ones and meetings the user declined don't. By default only working hours are searched (09:00-17:30 Monday to Friday, local time). Looks at every visible calendar, or just calendar_ids.",
        read_only: true,
        destructive: false,
        idempotent: true,
        schema: || {
            json!({
                "type": "object",
                "properties": {
                    "from": date_prop("Start: ISO date (from the start of that day) or datetime (local time unless an offset is given)."),
                    "to": date_prop("End: ISO date (up to the end of that day) or datetime. At most 366 days after from."),
                    "duration_minutes": { "type": "integer", "minimum": 5, "maximum": 10080, "description": "Shortest useful slot, in minutes." },
                    "working_hours_only": { "type": "boolean", "description": "Only 09:00-17:30 Monday to Friday, local time (default true)." },
                    "calendar_ids": { "type": "array", "items": { "type": "integer" }, "description": "Only these calendars count (from list_calendars). Default: every visible calendar." }
                },
                "required": ["from", "to", "duration_minutes"],
                "additionalProperties": false,
            })
        },
    },
    Tool {
        name: "add_event",
        title: "Add an event",
        description: "Adds an event to a calendar (default: the first writable one) and returns its event_id. Give end or duration_minutes (default 60 minutes; an all-day event defaults to one day). Attendees can never be added: for meetings with other people, draft an invitation email instead.",
        read_only: false,
        destructive: false,
        idempotent: false,
        schema: || {
            json!({
                "type": "object",
                "properties": {
                    "calendar_id": { "type": "integer", "description": "Calendar (from list_calendars). Default: the first writable calendar for events." },
                    "title": { "type": "string", "description": "Title." },
                    "start": date_prop("Start: datetime like 2026-11-05T14:30 (local time unless an offset is given), or a date like 2026-11-05 for an all-day event."),
                    "end": date_prop("End: datetime, or for an all-day event the last day (inclusive)."),
                    "duration_minutes": { "type": "integer", "minimum": 1, "description": "Length instead of end." },
                    "all_day": { "type": "boolean", "description": "All-day event (default: true when start is a date)." },
                    "location": { "type": "string", "description": "Location." },
                    "description": { "type": "string", "description": "Notes (plain text)." },
                    "reminder_minutes": { "type": "integer", "minimum": 0, "maximum": 40320, "description": "Reminder this many minutes before the start. Default: none." },
                    "show_as": { "type": "string", "enum": ["busy", "free", "tentative", "oof"], "description": "Show as (default busy; free for all-day events)." },
                    "repeat": {
                        "type": "object",
                        "description": "Make it repeat.",
                        "properties": {
                            "freq": { "type": "string", "enum": ["daily", "weekly", "monthly", "yearly"] },
                            "interval": { "type": "integer", "minimum": 1, "description": "Every N days/weeks/... (default 1)." },
                            "by_day": { "type": "array", "items": { "type": "string", "enum": ["MO", "TU", "WE", "TH", "FR", "SA", "SU"] }, "description": "Weekly only: the days (default: the start's day)." },
                            "until": date_prop("Last date it can happen (inclusive)."),
                            "count": { "type": "integer", "minimum": 1, "description": "Number of occurrences, instead of until." }
                        },
                        "required": ["freq"],
                        "additionalProperties": false
                    }
                },
                "required": ["title", "start"],
                "additionalProperties": false,
            })
        },
    },
    Tool {
        name: "update_event",
        title: "Change an event",
        description: "Changes an event's title, times, location or description; only the fields given change. A repeating event needs scope: \"occurrence\" with recurrence_id (just that one) or \"series\" (all; with a recurrence_id, a new start/end moves every occurrence by the same amount). Events with attendees can't be changed here.",
        read_only: false,
        destructive: false,
        idempotent: true,
        schema: || {
            json!({
                "type": "object",
                "properties": {
                    "event_id": { "type": "integer", "description": "Event id (from list_events)." },
                    "recurrence_id": rid_prop(),
                    "scope": scope_prop(),
                    "title": { "type": "string", "description": "New title." },
                    "start": date_prop("New start: datetime (or a date for an all-day event). Without end, the length stays the same."),
                    "end": date_prop("New end: datetime (or the last day for an all-day event)."),
                    "location": { "type": "string", "description": "New location (empty clears it)." },
                    "description": { "type": "string", "description": "New notes (empty clears them)." }
                },
                "required": ["event_id", "scope"],
                "additionalProperties": false,
            })
        },
    },
    Tool {
        name: "delete_event",
        title: "Delete an event",
        description: "Deletes an event. For a repeating event, scope \"occurrence\" with recurrence_id removes just that one and \"series\" removes them all. Events with attendees can't be deleted here.",
        read_only: false,
        destructive: true,
        idempotent: false,
        schema: || {
            json!({
                "type": "object",
                "properties": {
                    "event_id": { "type": "integer", "description": "Event id (from list_events)." },
                    "recurrence_id": rid_prop(),
                    "scope": scope_prop()
                },
                "required": ["event_id", "scope"],
                "additionalProperties": false,
            })
        },
    },
    Tool {
        name: "search_contacts",
        title: "Search contacts",
        description: "Searches the Nextcloud contacts (visible address books) by name, email, phone, organisation and so on; every word must match, as a prefix. Returns id, name, emails, phones, organisation and title.",
        read_only: true,
        destructive: false,
        idempotent: true,
        schema: || {
            json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Words to find, e.g. \"jane smith\" or \"example.com\"." },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 100, "description": "Max contacts (default 20, max 100)." }
                },
                "required": ["query"],
                "additionalProperties": false,
            })
        },
    },
    Tool {
        name: "get_contact",
        title: "Read a contact",
        description: "Reads one contact in full (names, organisation, title, emails, phones, addresses, websites, birthday, notes, groups), without the photo.",
        read_only: true,
        destructive: false,
        idempotent: true,
        schema: || {
            json!({
                "type": "object",
                "properties": { "id": { "type": "integer", "description": "Contact id (from search_contacts)." } },
                "required": ["id"],
                "additionalProperties": false,
            })
        },
    },
    Tool {
        name: "add_contact",
        title: "Add a contact",
        description: "Adds a contact to an address book (default: the first writable one) and returns its id.",
        read_only: false,
        destructive: false,
        idempotent: false,
        schema: || {
            json!({
                "type": "object",
                "properties": contact_props(false),
                "required": ["display_name"],
                "additionalProperties": false,
            })
        },
    },
    Tool {
        name: "update_contact",
        title: "Change a contact",
        description: "Changes a contact. Only the fields given change; emails or phones given replace that whole list (keeping the labels of values that stay). address_book_id moves it to another address book.",
        read_only: false,
        destructive: false,
        idempotent: true,
        schema: || {
            json!({
                "type": "object",
                "properties": contact_props(true),
                "required": ["id"],
                "additionalProperties": false,
            })
        },
    },
    Tool {
        name: "list_tasks",
        title: "List tasks",
        description: "Lists tasks (open ones unless include_completed), by due date. Returns id, title, due, priority, completed, list, parent (for subtasks) and linked_email: the Message-ID of the email a task was made from, with its local message id for get_message when that email is in OtherLook.",
        read_only: true,
        destructive: false,
        idempotent: true,
        schema: || {
            json!({
                "type": "object",
                "properties": {
                    "list_id": { "type": "integer", "description": "Only this task list (from list_calendars). Default: every visible list." },
                    "include_completed": { "type": "boolean", "description": "Include completed tasks (default false)." },
                    "due_before": date_prop("Only tasks due before this datetime, or on or before this date.")
                },
                "additionalProperties": false,
            })
        },
    },
    Tool {
        name: "add_task",
        title: "Add a task",
        description: "Adds a task to a task list (default: the first writable one) and returns its id. due is a date (2026-11-05) or a datetime. parent_id makes it a subtask. from_message_id (from list_messages / search_mail) links the task to that email, like Flag → Add as task in OtherLook.",
        read_only: false,
        destructive: false,
        idempotent: false,
        schema: || {
            json!({
                "type": "object",
                "properties": {
                    "list_id": { "type": "integer", "description": "Task list (from list_calendars). Default: the first writable one, or the parent's list." },
                    "title": { "type": "string", "description": "What needs doing." },
                    "due": date_prop("Due date (2026-11-05) or datetime (2026-11-05T17:00, local time unless an offset is given)."),
                    "notes": { "type": "string", "description": "Notes (plain text). With from_message_id, defaults to who the email is from." },
                    "priority": { "type": "string", "enum": ["high", "medium", "low"], "description": "Priority (default none)." },
                    "parent_id": { "type": "integer", "description": "Make it a subtask of this task (id from list_tasks)." },
                    "from_message_id": { "type": "integer", "description": "Link the task to this email (message id from list_messages / search_mail)." }
                },
                "required": ["title"],
                "additionalProperties": false,
            })
        },
    },
    Tool {
        name: "complete_task",
        title: "Complete a task",
        description: "Marks a task complete (default) or not complete. Completing a repeating task moves it on to its next occurrence.",
        read_only: false,
        destructive: false,
        idempotent: true,
        schema: || {
            json!({
                "type": "object",
                "properties": {
                    "id": { "type": "integer", "description": "Task id (from list_tasks)." },
                    "completed": { "type": "boolean", "description": "true = complete (default), false = not complete." }
                },
                "required": ["id"],
                "additionalProperties": false,
            })
        },
    },
    Tool {
        name: "update_task",
        title: "Change a task",
        description: "Changes a task's title, due date, notes or priority. Only the fields given change; due or priority \"none\" clears it.",
        read_only: false,
        destructive: false,
        idempotent: true,
        schema: || {
            json!({
                "type": "object",
                "properties": {
                    "id": { "type": "integer", "description": "Task id (from list_tasks)." },
                    "title": { "type": "string", "description": "New title." },
                    "due": date_prop("New due date or datetime, or \"none\"."),
                    "notes": { "type": "string", "description": "New notes (replaces them; empty clears them)." },
                    "priority": { "type": "string", "enum": ["high", "medium", "low", "none"], "description": "New priority." }
                },
                "required": ["id"],
                "additionalProperties": false,
            })
        },
    },
];

/// Refuses attendee-like arguments to the event tools with an explanation, rather than the
/// generic "unknown argument" error.
pub(crate) fn refuse_attendee_args(name: &str, args: &Map<String, Value>) -> R<()> {
    if !matches!(name, "add_event" | "update_event") {
        return Ok(());
    }
    const PEOPLE: &[&str] = &[
        "attendee",
        "attendees",
        "invitee",
        "invitees",
        "participants",
        "guests",
        "organizer",
        "organiser",
        "required_attendees",
        "optional_attendees",
    ];
    if args.keys().any(|k| PEOPLE.contains(&k.to_ascii_lowercase().as_str())) {
        return Err(ToolError::new(ATTENDEES_REFUSED));
    }
    Ok(())
}

/// Runs a Nextcloud tool; `None` if `name` isn't one.
pub(crate) fn call(s: &Store, name: &str, a: &Args) -> Option<R<String>> {
    if !TOOLS.iter().any(|t| t.name == name) {
        return None;
    }
    Some(run(s, name, a))
}

fn run(s: &Store, name: &str, a: &Args) -> R<String> {
    let ctx = Ctx::load(s)?;
    match name {
        "list_calendars" => list_calendars(&ctx),
        "list_events" => list_events(s, &ctx, a),
        "get_event" => get_event(s, &ctx, a),
        "find_free_time" => find_free_time(s, &ctx, a),
        "add_event" => add_event(s, &ctx, a),
        "update_event" => update_event(s, &ctx, a),
        "delete_event" => delete_event(s, &ctx, a),
        "search_contacts" => search_contacts(s, &ctx, a),
        "get_contact" => get_contact(s, &ctx, a),
        "add_contact" => add_contact(s, &ctx, a),
        "update_contact" => update_contact(s, &ctx, a),
        "list_tasks" => list_tasks(s, &ctx, a),
        "add_task" => add_task(s, &ctx, a),
        "complete_task" => complete_task(s, &ctx, a),
        "update_task" => update_task(s, &ctx, a),
        _ => Err(ToolError(format!("Unknown tool: {name}"))),
    }
}

// ------------------------------------------------------------------------------ collections

/// What a collection is wanted for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Holds {
    Events,
    Tasks,
    Contacts,
}

impl Holds {
    fn fits(self, c: &Collection) -> bool {
        match self {
            Holds::Events => c.kind == CollectionKind::Calendar && c.supports_events,
            Holds::Tasks => c.kind == CollectionKind::Calendar && c.supports_tasks,
            Holds::Contacts => c.kind == CollectionKind::AddressBook,
        }
    }

    fn what(self) -> &'static str {
        match self {
            Holds::Events => "calendar",
            Holds::Tasks => "task list",
            Holds::Contacts => "address book",
        }
    }

    fn items(self) -> &'static str {
        match self {
            Holds::Events => "events",
            Holds::Tasks => "tasks",
            Holds::Contacts => "contacts",
        }
    }
}

/// The setting naming the task list "Add as task" uses in the app (a collection id).
const DEFAULT_TASK_LIST_SETTING: &str = "tasks.defaultList";

/// The DAV accounts' collections, loaded once per call.
struct Ctx {
    colls: Vec<Collection>,
    accounts: HashMap<i64, String>,
    /// The app's chosen default task list, if set.
    task_list_setting: Option<i64>,
}

impl Ctx {
    fn load(s: &Store) -> R<Ctx> {
        let accounts = ops::list_dav_accounts(s)?;
        if accounts.is_empty() {
            return Err(ToolError::new(NO_NEXTCLOUD));
        }
        Ok(Ctx {
            colls: ops::list_collections(s)?,
            accounts: accounts.into_iter().map(|a| (a.id, a.name)).collect(),
            task_list_setting: s.get_setting(DEFAULT_TASK_LIST_SETTING)?.and_then(|v| v.trim().parse().ok()),
        })
    }

    fn get(&self, id: i64) -> Option<&Collection> {
        self.colls.iter().find(|c| c.id == id)
    }

    fn name(&self, id: i64) -> String {
        self.get(id).map(|c| c.name.clone()).unwrap_or_else(|| format!("collection {id}"))
    }

    fn account(&self, c: &Collection) -> String {
        self.accounts.get(&c.dav_account_id).cloned().unwrap_or_default()
    }

    /// The first writable collection for `h`, preferring ones shown in OtherLook (and for
    /// tasks the app's default list, as Add as task uses).
    fn default_of(&self, h: Holds) -> Option<&Collection> {
        let ok = |c: &&Collection| h.fits(c) && !c.read_only;
        let chosen = match (h, self.task_list_setting) {
            (Holds::Tasks, Some(id)) => self.colls.iter().filter(ok).find(|c| c.id == id),
            _ => None,
        };
        chosen
            .or_else(|| self.colls.iter().filter(ok).find(|c| c.visible))
            .or_else(|| self.colls.iter().find(ok))
    }

    /// The collection to put a new item in: the one asked for (checked) or the default.
    fn writable(&self, id: Option<i64>, h: Holds) -> R<&Collection> {
        let Some(id) = id else {
            return self.default_of(h).ok_or_else(|| {
                ToolError(format!(
                    "There's no writable {} in Nextcloud to put {} in (they're all read-only).",
                    h.what(),
                    h.items()
                ))
            });
        };
        let c = self.of_kind(id, h)?;
        if c.read_only {
            return Err(ToolError(format!(
                "\"{}\" is read-only, so {} can't be added to it. Pick one with read_only: false from list_calendars.",
                c.name,
                h.items()
            )));
        }
        Ok(c)
    }

    /// A collection that can hold `h` (read-only or not).
    fn of_kind(&self, id: i64, h: Holds) -> R<&Collection> {
        let c = self
            .get(id)
            .ok_or_else(|| ToolError(format!("No {} with id {id}. list_calendars shows them.", h.what())))?;
        if !h.fits(c) {
            return Err(ToolError(format!(
                "\"{}\" (id {id}) can't hold {}. Pick a {} from list_calendars.",
                c.name,
                h.items(),
                h.what()
            )));
        }
        Ok(c)
    }

    /// Refuses changes to an item in a read-only collection.
    fn check_changeable(&self, collection_id: i64, thing: &str) -> R<()> {
        match self.get(collection_id) {
            Some(c) if c.read_only => Err(ToolError(format!(
                "\"{}\" is read-only in Nextcloud, so this {thing} can't be changed or deleted.",
                c.name
            ))),
            _ => Ok(()),
        }
    }
}

fn list_calendars(ctx: &Ctx) -> R<String> {
    let calendars: Vec<Value> = ctx
        .colls
        .iter()
        .filter(|c| c.kind == CollectionKind::Calendar)
        .map(|c| {
            json!({
                "id": c.id,
                "name": c.name,
                "account": ctx.account(c),
                "colour": c.color,
                "read_only": c.read_only,
                "events": c.supports_events,
                "tasks": c.supports_tasks,
                "visible": c.visible,
            })
        })
        .collect();
    let books: Vec<Value> = ctx
        .colls
        .iter()
        .filter(|c| c.kind == CollectionKind::AddressBook)
        .map(|c| {
            json!({
                "id": c.id,
                "name": c.name,
                "account": ctx.account(c),
                "read_only": c.read_only,
                "contacts": c.count,
                "visible": c.visible,
            })
        })
        .collect();
    let mut out = json!({
        "calendars": calendars,
        "address_books": books,
        "default_calendar_id": ctx.default_of(Holds::Events).map(|c| c.id),
        "default_task_list_id": ctx.default_of(Holds::Tasks).map(|c| c.id),
        "default_address_book_id": ctx.default_of(Holds::Contacts).map(|c| c.id),
    });
    if ctx.colls.iter().any(|c| !c.visible) {
        out["note"] = json!("Collections with visible: false are hidden in OtherLook: their events are left out of list_events and find_free_time, and their contacts and tasks out of searches and lists unless asked for by id.");
    }
    Ok(out.to_string())
}

// ------------------------------------------------------------------------------ dates

/// A date or an instant, as given.
#[derive(Clone, Copy, Debug)]
enum When {
    Day(NaiveDate),
    At(i64),
}

fn parse_when(s: &str) -> Option<When> {
    let s = s.trim();
    if let Ok(d) = NaiveDate::parse_from_str(s, "%Y-%m-%d") {
        return Some(When::Day(d));
    }
    text::parse_when(s, false).map(When::At)
}

fn when_arg(a: &Args, k: &str) -> R<Option<When>> {
    match a.text(k)? {
        None => Ok(None),
        Some(v) => parse_when(&v).map(Some).ok_or_else(|| {
            ToolError(format!(
                "'{k}' must be an ISO date like 2026-11-05 or a datetime like 2026-11-05T14:30 (local time unless an offset is given); got '{v}'"
            ))
        }),
    }
}

fn add_days(d: NaiveDate, n: u64) -> NaiveDate {
    d.checked_add_days(Days::new(n)).unwrap_or(d)
}

fn utc_midnight(d: NaiveDate) -> i64 {
    d.and_time(NaiveTime::MIN).and_utc().timestamp()
}

/// Local midnight at the start of `d`.
fn day_start(d: NaiveDate) -> i64 {
    text::local_to_ts(d.and_time(NaiveTime::MIN)).unwrap_or_else(|| utc_midnight(d))
}

fn utc_date(ts: i64) -> NaiveDate {
    DateTime::from_timestamp(ts, 0).map(|d| d.date_naive()).unwrap_or_default()
}

fn local(ts: i64) -> Option<DateTime<Local>> {
    Local.timestamp_opt(ts, 0).single()
}

fn local_date(ts: i64) -> NaiveDate {
    local(ts).map(|d| d.date_naive()).unwrap_or_else(|| utc_date(ts))
}

fn today() -> NaiveDate {
    Local::now().date_naive()
}

/// A start or an occurrence id: a date for all-day items (their times are midnight UTC),
/// else local time with an offset.
fn time_out(ts: i64, all_day: bool) -> Value {
    if all_day {
        json!(utc_date(ts).to_string())
    } else {
        json!(text::iso(ts))
    }
}

/// An end: for all-day items the last day (inclusive).
fn end_out(start: i64, end: i64, all_day: bool) -> Value {
    if all_day {
        json!(utc_date((end - DAY).max(start)).to_string())
    } else {
        json!(text::iso(end))
    }
}

/// "Thu 5 Nov 2026 14:00–15:00", "all day Thu 5 Nov 2026".
fn when_text(start: i64, end: i64, all_day: bool) -> String {
    let day = |d: NaiveDate| d.format("%a %-d %b %Y").to_string();
    if all_day {
        let (first, last) = (utc_date(start), utc_date((end - DAY).max(start)));
        return if first == last {
            format!("all day {}", day(first))
        } else {
            format!("all day {} to {}", day(first), day(last))
        };
    }
    match (local(start), local(end)) {
        (Some(s), Some(e)) if s.date_naive() == e.date_naive() => {
            format!("{} {}–{}", day(s.date_naive()), s.format("%H:%M"), e.format("%H:%M"))
        }
        (Some(s), Some(e)) => format!("{} {} to {} {}", day(s.date_naive()), s.format("%H:%M"), day(e.date_naive()), e.format("%H:%M")),
        _ => String::new(),
    }
}

/// `from`/`to` arguments as a window. Bare dates cover whole local days. Defaults: today,
/// and 7 days after `from`.
fn window(a: &Args) -> R<(i64, i64)> {
    let from_w = when_arg(a, "from")?;
    let to_w = when_arg(a, "to")?;
    let from = match from_w {
        Some(When::Day(d)) => day_start(d),
        Some(When::At(t)) => t,
        None => day_start(today()),
    };
    let to = match (to_w, from_w) {
        (Some(When::Day(d)), _) => day_start(add_days(d, 1)),
        (Some(When::At(t)), _) => t,
        (None, Some(When::At(t))) => t + 7 * DAY,
        (None, Some(When::Day(d))) => day_start(add_days(d, 7)),
        (None, None) => day_start(add_days(today(), 7)),
    };
    if to <= from {
        return Err(ToolError::new("'to' must be after 'from'"));
    }
    if to - from > MAX_WINDOW_DAYS * DAY + 2 * 3600 {
        return Err(ToolError(format!("That's more than {MAX_WINDOW_DAYS} days; ask for a shorter range.")));
    }
    Ok((from, to))
}

// ------------------------------------------------------------------------------ events

fn status_name(s: AttendeeStatus) -> &'static str {
    match s {
        AttendeeStatus::NeedsAction => "needs_action",
        AttendeeStatus::Accepted => "accepted",
        AttendeeStatus::Declined => "declined",
        AttendeeStatus::Tentative => "tentative",
        AttendeeStatus::Delegated => "delegated",
    }
}

fn freq_name(f: RepeatFreq) -> &'static str {
    match f {
        RepeatFreq::Daily => "daily",
        RepeatFreq::Weekly => "weekly",
        RepeatFreq::Monthly => "monthly",
        RepeatFreq::Yearly => "yearly",
    }
}

fn is_meeting(e: &Event) -> bool {
    !e.attendees.is_empty() || e.organizer.is_some()
}

fn refuse_meeting(e: &Event) -> R<()> {
    if is_meeting(e) {
        return Err(ToolError::new(MEETING_REFUSAL));
    }
    Ok(())
}

/// The engine reports a missing object as "item N"; say what kind it is.
fn named(e: otherlook_engine::Error, kind: &str, id: i64) -> ToolError {
    match e {
        otherlook_engine::Error::NotFound(_) => ToolError(format!("No {kind} with id {id}")),
        other => other.into(),
    }
}

fn load_event(s: &Store, id: i64, rid: Option<i64>) -> R<Event> {
    ops::get_event(s, id, rid).map_err(|e| named(e, "event", id))
}

fn load_contact(s: &Store, id: i64) -> R<Contact> {
    ops::get_contact(s, id).map_err(|e| named(e, "contact", id))
}

fn load_task(s: &Store, id: i64) -> R<Task> {
    ops::get_task(s, id).map_err(|e| named(e, "task", id))
}

/// The recurrence_id argument as Unix seconds. A bare date is midnight UTC for an all-day
/// event (how they're stored) and local midnight otherwise.
fn rid_arg(a: &Args, series: &Event) -> R<Option<i64>> {
    let Some(v) = a.get("recurrence_id") else { return Ok(None) };
    let bad = || {
        ToolError(format!(
            "'recurrence_id' must be the recurrence_id list_events gives for the occurrence (got {v})"
        ))
    };
    if let Value::Number(_) = v {
        return as_int(v).map(Some).ok_or_else(bad);
    }
    match v.as_str().and_then(parse_when) {
        Some(When::Day(d)) => Ok(Some(if series.all_day { utc_midnight(d) } else { day_start(d) })),
        Some(When::At(t)) => Ok(Some(t)),
        None => Err(bad()),
    }
}

/// Checks a recurring event has an occurrence at `rid` (when its calendar is visible, so
/// its occurrences are materialised).
fn check_occurrence(s: &Store, ctx: &Ctx, series: &Event, id: i64, rid: i64) -> R<()> {
    if !ctx.get(series.collection_id).is_some_and(|c| c.visible) {
        return Ok(());
    }
    let found = ops::list_events(s, rid - 31 * DAY, rid + 31 * DAY)?
        .iter()
        .any(|o| o.event_id == id && o.recurrence_id == Some(rid));
    if found {
        return Ok(());
    }
    let at = time_out(rid, series.all_day);
    Err(ToolError(format!(
        "Event {id} (\"{}\") has no occurrence at {}. Use the recurrence_id list_events gives for the occurrence.",
        series.title,
        at.as_str().unwrap_or_default()
    )))
}

fn parse_scope(a: &Args) -> R<EditScope> {
    match a.text("scope")?.map(|s| s.to_ascii_lowercase()).as_deref() {
        Some("occurrence") | Some("this") | Some("this_occurrence") | Some("one") => Ok(EditScope::ThisOccurrence),
        Some("series") | Some("all") | Some("whole_series") => Ok(EditScope::Series),
        Some(other) => Err(ToolError(format!("Unknown scope '{other}'. Use \"occurrence\" or \"series\""))),
        None => Err(ToolError::new("Missing required argument 'scope' (\"occurrence\" or \"series\")")),
    }
}

fn list_events(s: &Store, ctx: &Ctx, a: &Args) -> R<String> {
    let (from, to) = window(a)?;
    let only = a.int("calendar_id")?;
    let mut notes: Vec<String> = Vec::new();
    if let Some(id) = only {
        let c = ctx.of_kind(id, Holds::Events)?;
        if !c.visible {
            notes.push(format!(
                "\"{}\" is hidden in OtherLook, so its events aren't listed; tick it in OtherLook's calendar list to include it.",
                c.name
            ));
        }
    }
    let occurrences: Vec<_> = ops::list_events(s, from, to)?
        .into_iter()
        .filter(|o| only.is_none_or(|c| o.collection_id == c))
        .collect();
    let mut attendee_counts: HashMap<i64, usize> = HashMap::new();
    let mut events = Vec::with_capacity(occurrences.len().min(EVENT_LIMIT));
    for o in occurrences.iter().take(EVENT_LIMIT) {
        let attendees = if o.has_attendees {
            *attendee_counts
                .entry(o.event_id)
                .or_insert_with(|| load_event(s, o.event_id, None).map(|e| e.attendees.len()).unwrap_or(0))
        } else {
            0
        };
        let mut v = json!({
            "event_id": o.event_id,
            "recurrence_id": o.recurrence_id.map(|r| time_out(r, o.all_day)),
            "title": o.title,
            "start": time_out(o.start, o.all_day),
            "end": end_out(o.start, o.end, o.all_day),
            "all_day": o.all_day,
            "location": o.location,
            "calendar": ctx.name(o.collection_id),
            "calendar_id": o.collection_id,
            "recurring": o.is_recurring,
            "attendees": attendees,
            "my_status": o.my_status.map(status_name),
        });
        if o.show_as != "busy" {
            v["show_as"] = json!(o.show_as);
        }
        events.push(v);
    }
    if occurrences.len() > EVENT_LIMIT {
        notes.push(format!(
            "Showing the first {EVENT_LIMIT} of {} events; ask for a shorter range to see the rest.",
            occurrences.len()
        ));
    }
    let mut out = json!({
        "from": text::iso(from),
        "to": text::iso(to),
        "count": events.len(),
        "events": events,
    });
    if !notes.is_empty() {
        out["note"] = json!(notes.join(" "));
    }
    Ok(out.to_string())
}

fn repeat_json(r: &Repeat, all_day: bool) -> Value {
    let mut v = json!({ "freq": freq_name(r.freq), "interval": r.interval });
    if !r.by_day.is_empty() {
        v["by_day"] = json!(r.by_day);
    }
    if let Some(u) = r.until {
        v["until"] = time_out(u, all_day);
    }
    if let Some(c) = r.count {
        v["count"] = json!(c);
    }
    if let Some(raw) = &r.raw_rule {
        v["rule"] = json!(raw);
    }
    v
}

fn get_event(s: &Store, ctx: &Ctx, a: &Args) -> R<String> {
    let id = a.req_int("event_id")?;
    let series = load_event(s, id, None)?;
    let rid = if series.repeat.is_some() { rid_arg(a, &series)? } else { None };
    if let Some(r) = rid {
        check_occurrence(s, ctx, &series, id, r)?;
    }
    let e = match rid {
        Some(r) => load_event(s, id, Some(r))?,
        None => series.clone(),
    };
    let me = ops::my_emails(s)?;
    let my_status = e
        .attendees
        .iter()
        .find(|at| me.iter().any(|m| m.eq_ignore_ascii_case(at.email.trim())))
        .map(|at| status_name(at.status));
    let (description, cut) = text::truncate_chars(&e.description, DESCRIPTION_LIMIT);
    let person = |name: &Option<String>, email: &str| json!({ "name": name, "email": email });
    let attendees: Vec<Value> = e
        .attendees
        .iter()
        .map(|at| {
            let mut v = person(&at.name, &at.email);
            v["status"] = json!(status_name(at.status));
            v["role"] = json!(at.role);
            v
        })
        .collect();
    let mut out = json!({
        "event_id": id,
        "recurrence_id": e.recurrence_id.map(|r| time_out(r, e.all_day)),
        "title": e.title,
        "start": time_out(e.start, e.all_day),
        "end": end_out(e.start, e.end, e.all_day),
        "all_day": e.all_day,
        "timezone": e.timezone,
        "location": e.location,
        "description": description,
        "calendar": ctx.name(e.collection_id),
        "calendar_id": e.collection_id,
        "read_only": ctx.get(e.collection_id).is_some_and(|c| c.read_only),
        "recurring": series.repeat.is_some(),
        "repeat": series.repeat.as_ref().map(|r| repeat_json(r, series.all_day)),
        "reminders_minutes_before": e.reminders,
        "show_as": e.show_as,
        "organizer": e.organizer.as_ref().map(|o| person(&o.name, &o.email)),
        "attendees": attendees,
        "my_status": my_status,
    });
    let mut notes = Vec::new();
    if cut {
        notes.push(format!("Description cut at {DESCRIPTION_LIMIT} characters."));
    }
    if is_meeting(&e) || is_meeting(&series) {
        notes.push("This is a meeting with other people: attendees are shown for information only, and it can only be changed or deleted in OtherLook.".to_string());
    }
    if !notes.is_empty() {
        out["note"] = json!(notes.join(" "));
    }
    Ok(out.to_string())
}

/// Merges overlapping intervals (sorted by start).
fn merge(mut v: Vec<(i64, i64)>) -> Vec<(i64, i64)> {
    v.sort_unstable();
    let mut out: Vec<(i64, i64)> = Vec::with_capacity(v.len());
    for (s, e) in v {
        match out.last_mut() {
            Some(last) if s <= last.1 => last.1 = last.1.max(e),
            _ => out.push((s, e)),
        }
    }
    out
}

/// `candidates` minus `busy` (merged, sorted).
fn subtract(candidates: &[(i64, i64)], busy: &[(i64, i64)]) -> Vec<(i64, i64)> {
    let mut out = Vec::new();
    for &(cs, ce) in candidates {
        let mut cur = cs;
        for &(bs, be) in busy {
            if be <= cur {
                continue;
            }
            if bs >= ce {
                break;
            }
            if bs > cur {
                out.push((cur, bs));
            }
            cur = cur.max(be);
            if cur >= ce {
                break;
            }
        }
        if cur < ce {
            out.push((cur, ce));
        }
    }
    out
}

/// 09:00-17:30 local on weekdays, clipped to `from .. to`. Built per local date, so it
/// follows DST changes.
fn working_blocks(from: i64, to: i64) -> Vec<(i64, i64)> {
    let mut out = Vec::new();
    let mut d = local_date(from);
    let last = local_date(to);
    while d <= last {
        if d.weekday().num_days_from_monday() < 5 {
            let at = |(h, m): (u32, u32)| d.and_hms_opt(h, m, 0).and_then(text::local_to_ts);
            if let (Some(s), Some(e)) = (at(WORK_START), at(WORK_END)) {
                let (s, e) = (s.max(from), e.min(to));
                if e > s {
                    out.push((s, e));
                }
            }
        }
        match d.succ_opt() {
            Some(n) => d = n,
            None => break,
        }
    }
    out
}

fn find_free_time(s: &Store, ctx: &Ctx, a: &Args) -> R<String> {
    let (from, to) = window(a)?;
    let minutes = a.req_int("duration_minutes")?;
    if !(5..=7 * 24 * 60).contains(&minutes) {
        return Err(ToolError::new("'duration_minutes' must be between 5 and 10080 (a week)"));
    }
    let working = a.boolean("working_hours_only")?.unwrap_or(true);
    let mut notes: Vec<String> = Vec::new();
    let only: Option<Vec<i64>> = match a.get("calendar_ids") {
        None => None,
        Some(v) => {
            let items: Vec<&Value> = match v {
                Value::Array(xs) => xs.iter().collect(),
                other => vec![other],
            };
            let ids = items
                .into_iter()
                .map(as_int)
                .collect::<Option<Vec<i64>>>()
                .ok_or_else(|| ToolError::new("'calendar_ids' must be a list of calendar ids (integers)"))?;
            for &id in &ids {
                let c = ctx.of_kind(id, Holds::Events)?;
                if !c.visible {
                    notes.push(format!("\"{}\" is hidden in OtherLook, so its events weren't counted.", c.name));
                }
            }
            Some(ids)
        }
    };
    let busy_events: Vec<_> = ops::list_events(s, from, to)?
        .into_iter()
        .filter(|o| only.as_ref().is_none_or(|ids| ids.contains(&o.collection_id)))
        .filter(|o| o.show_as != "free" && o.my_status != Some(AttendeeStatus::Declined))
        .collect();
    let busy = merge(
        busy_events
            .iter()
            .map(|o| {
                if o.all_day {
                    // An all-day event takes the whole local day(s).
                    (day_start(utc_date(o.start)), day_start(utc_date(o.end.max(o.start + DAY))))
                } else {
                    (o.start, o.end)
                }
            })
            .filter(|(s, e)| e > s)
            .collect(),
    );
    let candidates = if working { working_blocks(from, to) } else { vec![(from, to)] };
    let free: Vec<(i64, i64)> =
        subtract(&candidates, &busy).into_iter().filter(|(s, e)| e - s >= minutes * 60).collect();
    let slots: Vec<Value> = free
        .iter()
        .take(SLOT_LIMIT)
        .map(|&(s, e)| json!({ "start": text::iso(s), "end": text::iso(e), "minutes": (e - s) / 60 }))
        .collect();
    if free.len() > SLOT_LIMIT {
        notes.push(format!("Showing the first {SLOT_LIMIT} of {} free slots.", free.len()));
    }
    let mut out = json!({
        "from": text::iso(from),
        "to": text::iso(to),
        "duration_minutes": minutes,
        "working_hours": if working { json!("09:00-17:30 Monday to Friday, local time") } else { Value::Null },
        "busy_events": busy_events.len(),
        "count": slots.len(),
        "slots": slots,
    });
    if !notes.is_empty() {
        out["note"] = json!(notes.join(" "));
    }
    Ok(out.to_string())
}

/// Start and end of an event from the arguments. All-day events are stored as midnight UTC
/// of the first day to midnight UTC after the last.
fn event_times(start: When, end: Option<When>, minutes: Option<i64>, all_day: bool) -> R<(i64, i64)> {
    if all_day {
        let first = match start {
            When::Day(d) => d,
            When::At(t) => local_date(t),
        };
        let last = match (end, minutes) {
            (Some(When::Day(d)), _) => d,
            (Some(When::At(t)), _) => local_date(t),
            (None, Some(m)) => add_days(first, (((m.max(1) + 1439) / 1440) - 1) as u64),
            (None, None) => first,
        };
        if last < first {
            return Err(ToolError::new("The event would end before it starts ('end' is before 'start')"));
        }
        return Ok((utc_midnight(first), utc_midnight(add_days(last, 1))));
    }
    let start = match start {
        When::At(t) => t,
        When::Day(_) => {
            return Err(ToolError::new(
                "'start' needs a time, like 2026-11-05T14:30, unless the event is all-day (all_day: true)",
            ))
        }
    };
    let end = match (end, minutes) {
        (Some(When::At(t)), _) => t,
        (Some(When::Day(_)), _) => return Err(ToolError::new("'end' needs a time too, like 2026-11-05T15:30")),
        (None, Some(m)) if m < 1 => return Err(ToolError::new("'duration_minutes' must be at least 1")),
        (None, Some(m)) => start + m * 60,
        (None, None) => start + 3600,
    };
    if end <= start {
        return Err(ToolError::new("The event would end before it starts ('end' must be after 'start')"));
    }
    Ok((start, end))
}

fn weekday_code(s: &str) -> Option<&'static str> {
    let s = s.trim().to_ascii_lowercase();
    Some(match s.get(..2)? {
        "mo" => "MO",
        "tu" => "TU",
        "we" => "WE",
        "th" => "TH",
        "fr" => "FR",
        "sa" => "SA",
        "su" => "SU",
        _ => return None,
    })
}

fn parse_repeat(v: &Value, start: i64, all_day: bool) -> R<Repeat> {
    let Value::Object(m) = v else {
        return Err(ToolError::new("'repeat' must be an object like {\"freq\": \"weekly\", \"by_day\": [\"MO\", \"WE\"]}"));
    };
    for k in m.keys() {
        if !["freq", "interval", "by_day", "until", "count"].contains(&k.as_str()) {
            return Err(ToolError(format!(
                "Unknown repeat setting '{k}'. Valid ones: freq, interval, by_day, until, count"
            )));
        }
    }
    let freq = match m.get("freq").and_then(Value::as_str).map(|f| f.trim().to_ascii_lowercase()).as_deref() {
        Some("daily") => RepeatFreq::Daily,
        Some("weekly") => RepeatFreq::Weekly,
        Some("monthly") => RepeatFreq::Monthly,
        Some("yearly") | Some("annually") => RepeatFreq::Yearly,
        _ => return Err(ToolError::new("repeat 'freq' must be daily, weekly, monthly or yearly")),
    };
    let interval = match m.get("interval").filter(|v| !v.is_null()) {
        None => 1,
        Some(v) => match as_int(v) {
            Some(n) if (1..=999).contains(&n) => n as u32,
            _ => return Err(ToolError::new("repeat 'interval' must be a whole number from 1 to 999")),
        },
    };
    let by_day: Vec<String> = match m.get("by_day").filter(|v| !v.is_null()) {
        None => Vec::new(),
        Some(v) => {
            let items: Vec<&Value> = match v {
                Value::Array(xs) => xs.iter().collect(),
                other => vec![other],
            };
            let mut days = Vec::new();
            for it in items {
                let code = it.as_str().and_then(weekday_code).ok_or_else(|| {
                    ToolError::new("repeat 'by_day' must be days like [\"MO\", \"WE\", \"FR\"]")
                })?;
                if !days.iter().any(|d| d == code) {
                    days.push(code.to_string());
                }
            }
            days
        }
    };
    if !by_day.is_empty() && freq != RepeatFreq::Weekly {
        return Err(ToolError::new("repeat 'by_day' only works with freq \"weekly\""));
    }
    let count = match m.get("count").filter(|v| !v.is_null()) {
        None => None,
        Some(v) => match as_int(v) {
            Some(n) if (1..=1000).contains(&n) => Some(n as u32),
            _ => return Err(ToolError::new("repeat 'count' must be a whole number from 1 to 1000")),
        },
    };
    let until = match m.get("until").filter(|v| !v.is_null()) {
        None => None,
        Some(v) => {
            let w = v.as_str().and_then(parse_when).ok_or_else(|| {
                ToolError::new("repeat 'until' must be an ISO date like 2026-12-31 (or a datetime)")
            })?;
            Some(match (w, all_day) {
                (When::Day(d), true) => utc_midnight(d),
                (When::At(t), true) => utc_midnight(local_date(t)),
                (When::Day(d), false) => day_start(add_days(d, 1)) - 1,
                (When::At(t), false) => t,
            })
        }
    };
    if until.is_some() && count.is_some() {
        return Err(ToolError::new("Give repeat 'until' or 'count', not both"));
    }
    if until.is_some_and(|u| u < start) {
        return Err(ToolError::new("repeat 'until' is before the event starts"));
    }
    Ok(Repeat { freq, interval, by_day, until, count, raw_rule: None, custom_dates: Vec::new() })
}

fn repeat_text(r: &Repeat) -> String {
    let unit = match r.freq {
        RepeatFreq::Daily => "day",
        RepeatFreq::Weekly => "week",
        RepeatFreq::Monthly => "month",
        RepeatFreq::Yearly => "year",
    };
    let mut t = if r.interval > 1 { format!("every {} {unit}s", r.interval) } else { freq_name(r.freq).to_string() };
    if !r.by_day.is_empty() {
        t.push_str(&format!(" on {}", r.by_day.join(", ")));
    }
    if let Some(c) = r.count {
        t.push_str(&format!(", {}", plural(c as usize, "time", "times")));
    }
    t
}

fn add_event(s: &Store, ctx: &Ctx, a: &Args) -> R<String> {
    let cal = ctx.writable(a.int("calendar_id")?, Holds::Events)?;
    let title = a.text("title")?.ok_or_else(|| ToolError::new("'title' can't be empty"))?;
    let start_w = when_arg(a, "start")?.ok_or_else(|| ToolError::new("Missing required argument 'start'"))?;
    let end_w = when_arg(a, "end")?;
    let minutes = a.int("duration_minutes")?;
    if end_w.is_some() && minutes.is_some() {
        return Err(ToolError::new("Give 'end' or 'duration_minutes', not both"));
    }
    let all_day = a.boolean("all_day")?.unwrap_or(matches!(start_w, When::Day(_)));
    let (start, end) = event_times(start_w, end_w, minutes, all_day)?;
    let reminders = match a.int("reminder_minutes")? {
        None => Vec::new(),
        Some(m) if (0..=40_320).contains(&m) => vec![m as i32],
        Some(_) => return Err(ToolError::new("'reminder_minutes' must be between 0 and 40320 (4 weeks)")),
    };
    let show_as = match a.text("show_as")?.map(|v| v.to_ascii_lowercase()).as_deref() {
        None => if all_day { "free" } else { "busy" }.to_string(),
        Some(v @ ("busy" | "free" | "tentative" | "oof")) => v.to_string(),
        Some("out of office") | Some("away") => "oof".to_string(),
        Some(other) => return Err(ToolError(format!("Unknown show_as '{other}'. Use busy, free, tentative or oof"))),
    };
    let repeat = a.get("repeat").map(|v| parse_repeat(v, start, all_day)).transpose()?;
    let e = Event {
        id: None,
        collection_id: cal.id,
        uid: String::new(),
        recurrence_id: None,
        title: title.clone(),
        location: a.text("location")?.unwrap_or_default(),
        description: a.string("description")?.map(|d| d.trim_end().to_string()).unwrap_or_default(),
        start,
        end,
        all_day,
        // The engine writes new timed events in the system's zone (with a VTIMEZONE).
        timezone: None,
        repeat: repeat.clone(),
        reminders,
        extra_reminders: None,
        show_as,
        attendees: Vec::new(),
        organizer: None,
    };
    let id = ops::save_event(s, &e, EditScope::Series)?;
    let mut msg = format!("Added \"{title}\" to \"{}\" ({}), event_id {id}.", cal.name, when_text(start, end, all_day));
    if let Some(r) = &repeat {
        msg.push_str(&format!(" It repeats {}.", repeat_text(r)));
    }
    Ok(format!("{msg}\n{DAV_SYNC_NOTE}"))
}

fn update_event(s: &Store, ctx: &Ctx, a: &Args) -> R<String> {
    let id = a.req_int("event_id")?;
    let scope = parse_scope(a)?;
    let series = load_event(s, id, None)?;
    refuse_meeting(&series)?;
    // The series may look private while one occurrence is a meeting; check the whole object.
    if ops::event_involves_others(s, id).map_err(|e| named(e, "event", id))? {
        return Err(ToolError::new(MEETING_REFUSAL));
    }
    ctx.check_changeable(series.collection_id, "event")?;
    let recurring = series.repeat.is_some();
    let rid = if recurring { rid_arg(a, &series)? } else { None };

    let title = a.text("title")?;
    let location = a.string("location")?;
    let description = a.string("description")?;
    let start_w = when_arg(a, "start")?;
    let end_w = when_arg(a, "end")?;
    if title.is_none() && location.is_none() && description.is_none() && start_w.is_none() && end_w.is_none() {
        return Err(ToolError::new("Nothing to change: give title, start, end, location or description."));
    }

    // The event as edited, the engine scope, and the occurrence a series move is measured on.
    let (mut e, engine_scope, anchor) = if recurring && scope == EditScope::ThisOccurrence {
        let rid = rid.ok_or_else(|| {
            ToolError::new("Give recurrence_id (from list_events) to change one occurrence, or scope \"series\" to change them all.")
        })?;
        check_occurrence(s, ctx, &series, id, rid)?;
        let o = load_event(s, id, Some(rid))?;
        refuse_meeting(&o)?;
        (o, EditScope::ThisOccurrence, None)
    } else {
        let anchor = match rid {
            Some(r) => {
                check_occurrence(s, ctx, &series, id, r)?;
                Some(load_event(s, id, Some(r))?)
            }
            None => None,
        };
        (series.clone(), EditScope::Series, anchor)
    };

    if let Some(t) = title {
        e.title = t;
    }
    if let Some(l) = location {
        e.location = l.trim().to_string();
    }
    if let Some(d) = description {
        e.description = d.trim_end().to_string();
    }
    if start_w.is_some() || end_w.is_some() {
        let all_day = e.all_day;
        let at = |w: When, is_end: bool| -> R<i64> {
            match (w, all_day) {
                (When::Day(d), true) => Ok(utc_midnight(if is_end { add_days(d, 1) } else { d })),
                (When::At(t), true) => {
                    let d = local_date(t);
                    Ok(utc_midnight(if is_end { add_days(d, 1) } else { d }))
                }
                (When::At(t), false) => Ok(t),
                (When::Day(_), false) => {
                    Err(ToolError::new("This event has set times, so give a datetime like 2026-11-05T14:30"))
                }
            }
        };
        let (ref_start, ref_end) = match &anchor {
            Some(o) => (o.start, o.end),
            None => (e.start, e.end),
        };
        let new_start = start_w.map(|w| at(w, false)).transpose()?.unwrap_or(ref_start);
        let new_end = match end_w {
            Some(w) => at(w, true)?,
            None => new_start + (ref_end - ref_start),
        };
        if new_end < new_start || (!all_day && new_end == new_start && end_w.is_some()) {
            return Err(ToolError::new("The event would end before it starts ('end' must be after 'start')"));
        }
        e.start += new_start - ref_start;
        e.end += new_end - ref_end;
    }
    ops::save_event(s, &e, engine_scope)?;
    let what = match (engine_scope, recurring) {
        (EditScope::ThisOccurrence, _) => format!(
            "Changed the occurrence of \"{}\" (now {}); the rest of the series is unchanged.",
            e.title,
            when_text(e.start, e.end, e.all_day)
        ),
        (EditScope::Series, true) => format!("Changed every occurrence of \"{}\".", e.title),
        (EditScope::Series, false) => format!("Changed \"{}\" ({}).", e.title, when_text(e.start, e.end, e.all_day)),
        (EditScope::ThisAndFollowing, _) => format!("Changed \"{}\" from this occurrence on.", e.title),
    };
    Ok(format!("{what}\n{DAV_SYNC_NOTE}"))
}

fn delete_event(s: &Store, ctx: &Ctx, a: &Args) -> R<String> {
    let id = a.req_int("event_id")?;
    let scope = parse_scope(a)?;
    let series = load_event(s, id, None)?;
    refuse_meeting(&series)?;
    // The series may look private while one occurrence is a meeting; check the whole object.
    if ops::event_involves_others(s, id).map_err(|e| named(e, "event", id))? {
        return Err(ToolError::new(MEETING_REFUSAL));
    }
    ctx.check_changeable(series.collection_id, "event")?;
    let recurring = series.repeat.is_some();
    if recurring && scope == EditScope::ThisOccurrence {
        let rid = rid_arg(a, &series)?.ok_or_else(|| {
            ToolError::new("Give recurrence_id (from list_events) to delete one occurrence, or scope \"series\" to delete them all.")
        })?;
        check_occurrence(s, ctx, &series, id, rid)?;
        let o = load_event(s, id, Some(rid))?;
        refuse_meeting(&o)?;
        ops::delete_event(s, id, Some(rid), EditScope::ThisOccurrence)?;
        return Ok(format!(
            "Deleted the occurrence of \"{}\" on {}; the rest of the series is unchanged.\n{DAV_SYNC_NOTE}",
            series.title,
            when_text(o.start, o.end, o.all_day)
        ));
    }
    ops::delete_event(s, id, None, EditScope::Series)?;
    let msg = if recurring {
        format!("Deleted \"{}\" and all its occurrences.", series.title)
    } else {
        format!("Deleted \"{}\" ({}).", series.title, when_text(series.start, series.end, series.all_day))
    };
    Ok(format!("{msg}\n{DAV_SYNC_NOTE}"))
}

// ------------------------------------------------------------------------------ contacts

fn non_empty(s: &str) -> Option<&str> {
    let t = s.trim();
    (!t.is_empty()).then_some(t)
}

fn contact_brief(c: &Contact, ctx: &Ctx) -> Value {
    json!({
        "id": c.id,
        "name": c.display_name,
        "emails": c.emails.iter().map(|e| e.value.clone()).collect::<Vec<_>>(),
        "phones": c.phones.iter().map(|p| p.value.clone()).collect::<Vec<_>>(),
        "organisation": non_empty(&c.organization),
        "title": non_empty(&c.title),
        "address_book": ctx.name(c.collection_id),
    })
}

fn search_contacts(s: &Store, ctx: &Ctx, a: &Args) -> R<String> {
    let query = a.text("query")?.ok_or_else(|| {
        ToolError::new("Give some words in 'query': a name, email address, phone number or organisation.")
    })?;
    let limit = a.limit(20, 100)? as usize;
    let rows = ops::list_contacts(s, None, Some(&query))?;
    let contacts: Vec<Value> = rows
        .iter()
        .take(limit)
        .map(|r| match ops::get_contact(s, r.id) {
            Ok(c) => contact_brief(&c, ctx),
            Err(_) => json!({
                "id": r.id,
                "name": r.display_name,
                "emails": r.email.iter().collect::<Vec<_>>(),
                "phones": r.phone.iter().collect::<Vec<_>>(),
                "organisation": r.organization,
                "title": r.title,
                "address_book": ctx.name(r.collection_id),
            }),
        })
        .collect();
    Ok(json!({
        "query": query,
        "count": contacts.len(),
        "has_more": rows.len() > limit,
        "contacts": contacts,
    })
    .to_string())
}

fn get_contact(s: &Store, ctx: &Ctx, a: &Args) -> R<String> {
    let id = a.req_int("id")?;
    let c = load_contact(s, id)?;
    let mut o = Map::new();
    o.insert("id".into(), json!(id));
    o.insert("name".into(), json!(c.display_name));
    let fields = [
        ("prefix", &c.prefix),
        ("given_name", &c.given_name),
        ("middle_name", &c.middle_name),
        ("family_name", &c.family_name),
        ("suffix", &c.suffix),
        ("nickname", &c.nickname),
        ("organisation", &c.organization),
        ("title", &c.title),
    ];
    for (k, v) in fields {
        if let Some(v) = non_empty(v) {
            o.insert(k.into(), json!(v));
        }
    }
    let labeled = |l: &[LabeledValue]| -> Vec<Value> {
        l.iter().map(|x| json!({ "label": x.label, "value": x.value })).collect()
    };
    for (k, l) in [("emails", &c.emails), ("phones", &c.phones), ("websites", &c.urls)] {
        if !l.is_empty() {
            o.insert(k.into(), json!(labeled(l)));
        }
    }
    if !c.addresses.is_empty() {
        let addrs: Vec<Value> = c
            .addresses
            .iter()
            .map(|p| {
                json!({
                    "label": p.label,
                    "street": p.street,
                    "locality": p.locality,
                    "region": p.region,
                    "postcode": p.postcode,
                    "country": p.country,
                })
            })
            .collect();
        o.insert("addresses".into(), json!(addrs));
    }
    if let Some(b) = c.birthday.as_deref().and_then(non_empty) {
        o.insert("birthday".into(), json!(b));
    }
    if let Some(n) = non_empty(&c.notes) {
        o.insert("notes".into(), json!(text::truncate_chars(n, DESCRIPTION_LIMIT).0));
    }
    if !c.groups.is_empty() {
        o.insert("groups".into(), json!(c.groups));
    }
    o.insert("has_photo".into(), json!(c.photo.as_deref().is_some_and(|p| !p.is_empty())));
    o.insert("address_book".into(), json!(ctx.name(c.collection_id)));
    o.insert("address_book_id".into(), json!(c.collection_id));
    o.insert("read_only".into(), json!(ctx.get(c.collection_id).is_some_and(|b| b.read_only)));
    Ok(Value::Object(o).to_string())
}

/// "work: jane@example.com" → (Some("work"), "jane@example.com").
fn split_label(s: &str) -> (Option<String>, String) {
    if let Some((l, v)) = s.split_once(':') {
        let l = l.trim();
        let known_scheme = ["mailto", "tel", "sip", "http", "https"].iter().any(|x| l.eq_ignore_ascii_case(x));
        if !l.is_empty()
            && l.chars().count() <= 24
            && l.chars().all(|c| c.is_alphabetic() || c == ' ' || c == '-')
            && !known_scheme
        {
            let lower = l.to_ascii_lowercase();
            let label = match lower.as_str() {
                "mobile" => "cell".to_string(),
                "home" | "work" | "cell" | "fax" | "other" => lower,
                _ => l.to_string(),
            };
            return (Some(label), v.trim().to_string());
        }
        if known_scheme {
            return (None, v.trim().to_string());
        }
    }
    (None, s.trim().to_string())
}

/// An emails / phones argument as a list, or None when not given. Values already on the
/// contact keep their label unless a new one is given.
fn labeled_list(a: &Args, k: &str, existing: &[LabeledValue], emails: bool) -> R<Option<Vec<LabeledValue>>> {
    let Some(v) = a.get(k) else { return Ok(None) };
    let items: Vec<&Value> = match v {
        Value::Array(xs) => xs.iter().collect(),
        other => vec![other],
    };
    let mut out: Vec<LabeledValue> = Vec::new();
    for it in items {
        let (label, value) = match it {
            Value::String(s) => split_label(s),
            Value::Object(m) => (
                m.get("label").and_then(Value::as_str).and_then(non_empty).map(String::from),
                m.get("value").and_then(Value::as_str).unwrap_or_default().trim().to_string(),
            ),
            _ => {
                return Err(ToolError(format!(
                    "'{k}' must be a list of strings, like [\"work: {}\"]",
                    if emails { "jane@example.com" } else { "+44 20 7946 0000" }
                )))
            }
        };
        if value.is_empty() {
            continue;
        }
        let value = if emails {
            text::parse_address(&value).map_err(ToolError)?.email
        } else {
            if !value.chars().any(|c| c.is_ascii_digit()) {
                return Err(ToolError(format!("'{value}' doesn't look like a phone number")));
            }
            value
        };
        let label = label
            .or_else(|| existing.iter().find(|x| x.value.trim().eq_ignore_ascii_case(&value)).map(|x| x.label.clone()))
            .unwrap_or_default();
        if !out.iter().any(|x| x.value.eq_ignore_ascii_case(&value)) {
            out.push(LabeledValue { label, value });
        }
    }
    Ok(Some(out))
}

/// "Jane Q Smith" → ("Jane Q", "Smith"), for the vCard N field; one word is a given name.
fn split_name(display: &str, organisation: &str) -> (String, String) {
    let words: Vec<&str> = display.split_whitespace().collect();
    let plain = words.iter().all(|w| w.chars().next().is_some_and(char::is_alphabetic) && !w.contains('@'));
    if !plain || words.len() > 4 || display.trim().eq_ignore_ascii_case(organisation.trim()) {
        return (String::new(), String::new());
    }
    match words.split_last() {
        Some((last, rest)) if !rest.is_empty() => (rest.join(" "), last.to_string()),
        Some((only, _)) => (only.to_string(), String::new()),
        None => (String::new(), String::new()),
    }
}

/// Other contacts that have any of these emails: " jane@x.example is also on contact 4 (Jane)."
fn duplicate_note(s: &Store, id: i64, emails: &[LabeledValue]) -> String {
    let mut out = String::new();
    for e in emails {
        for other in ops::contacts_for_email(s, &e.value).unwrap_or_default() {
            if other.id != id {
                out.push_str(&format!(" {} is also on contact {} ({}).", e.value, other.id, other.display_name));
            }
        }
    }
    out
}

fn add_contact(s: &Store, ctx: &Ctx, a: &Args) -> R<String> {
    let book = ctx.writable(a.int("address_book_id")?, Holds::Contacts)?;
    let name = a.text("display_name")?.ok_or_else(|| ToolError::new("'display_name' can't be empty"))?;
    let emails = labeled_list(a, "emails", &[], true)?.unwrap_or_default();
    let phones = labeled_list(a, "phones", &[], false)?.unwrap_or_default();
    let organization = a.text("organisation")?.unwrap_or_default();
    let (given_name, family_name) = split_name(&name, &organization);
    let c = Contact {
        collection_id: book.id,
        display_name: name.clone(),
        given_name,
        family_name,
        organization,
        title: a.text("title")?.unwrap_or_default(),
        notes: a.string("notes")?.map(|n| n.trim_end().to_string()).unwrap_or_default(),
        emails: emails.clone(),
        phones,
        ..Contact::default()
    };
    let id = ops::save_contact(s, &c)?;
    let dups = duplicate_note(s, id, &emails);
    Ok(format!("Added contact \"{name}\" to \"{}\", id {id}.{dups}\n{DAV_SYNC_NOTE}", book.name))
}

fn update_contact(s: &Store, ctx: &Ctx, a: &Args) -> R<String> {
    let id = a.req_int("id")?;
    let mut c = load_contact(s, id)?;
    ctx.check_changeable(c.collection_id, "contact")?;
    let mut changed: Vec<&str> = Vec::new();
    if let Some(n) = a.text("display_name")? {
        c.display_name = n;
        changed.push("name");
    }
    let mut new_emails: Vec<LabeledValue> = Vec::new();
    if let Some(list) = labeled_list(a, "emails", &c.emails, true)? {
        new_emails = list.iter().filter(|e| !c.emails.iter().any(|x| x.value.eq_ignore_ascii_case(&e.value))).cloned().collect();
        c.emails = list;
        changed.push("emails");
    }
    if let Some(list) = labeled_list(a, "phones", &c.phones, false)? {
        c.phones = list;
        changed.push("phones");
    }
    if let Some(v) = a.string("organisation")? {
        c.organization = v.trim().to_string();
        changed.push("organisation");
    }
    if let Some(v) = a.string("title")? {
        c.title = v.trim().to_string();
        changed.push("title");
    }
    if let Some(v) = a.string("notes")? {
        c.notes = v.trim_end().to_string();
        changed.push("notes");
    }
    let mut moved_to: Option<String> = None;
    if let Some(b) = a.int("address_book_id")? {
        if b != c.collection_id {
            let book = ctx.writable(Some(b), Holds::Contacts)?;
            c.collection_id = book.id;
            moved_to = Some(book.name.clone());
            changed.push("address book");
        }
    }
    if changed.is_empty() {
        return Err(ToolError::new(
            "Nothing to change: give display_name, emails, phones, organisation, title, notes or address_book_id.",
        ));
    }
    let new_id = ops::save_contact(s, &c)?;
    let mut msg = format!("Updated contact \"{}\" ({}).", c.display_name, changed.join(", "));
    if let Some(book) = moved_to {
        msg.push_str(&format!(" It's now in \"{book}\" with id {new_id}."));
    }
    msg.push_str(&duplicate_note(s, new_id, &new_emails));
    Ok(format!("{msg}\n{DAV_SYNC_NOTE}"))
}

// ------------------------------------------------------------------------------ tasks

fn priority_name(p: u8) -> Option<&'static str> {
    match p {
        0 => None,
        1..=4 => Some("high"),
        5 => Some("medium"),
        _ => Some("low"),
    }
}

fn parse_priority(v: &str, allow_none: bool) -> R<u8> {
    Ok(match v.trim().to_ascii_lowercase().as_str() {
        "high" | "urgent" => 1,
        "medium" | "normal" => 5,
        "low" => 9,
        "none" | "" if allow_none => 0,
        other => {
            return Err(ToolError(format!(
                "Unknown priority '{other}'. Use high, medium or low{}",
                if allow_none { " (or none)" } else { "" }
            )))
        }
    })
}

/// A due argument: a date makes an all-day due date (stored as midnight UTC).
fn due_of(w: When) -> (i64, bool) {
    match w {
        When::Day(d) => (utc_midnight(d), true),
        When::At(t) => (t, false),
    }
}

fn bare_message_id(m: &str) -> &str {
    m.trim().trim_start_matches('<').trim_end_matches('>').trim()
}

fn list_tasks(s: &Store, ctx: &Ctx, a: &Args) -> R<String> {
    let list = a.int("list_id")?;
    if let Some(id) = list {
        ctx.of_kind(id, Holds::Tasks)?;
    }
    let include_completed = a.boolean("include_completed")?.unwrap_or(false);
    let due_before = when_arg(a, "due_before")?.map(|w| match w {
        When::Day(d) => day_start(add_days(d, 1)),
        When::At(t) => t,
    });
    let tasks = ops::list_tasks(s, &TaskQuery { collection_id: list, include_completed, due_before, search: None })?;
    // Parents by UID, including completed ones and lists not asked for.
    let mut by_uid: HashMap<String, (i64, String)> = HashMap::new();
    let everything = ops::list_tasks(
        s,
        &TaskQuery { collection_id: None, include_completed: true, due_before: None, search: None },
    )?;
    for t in everything.iter().chain(tasks.iter()) {
        if let Some(id) = t.id {
            by_uid.entry(t.uid.clone()).or_insert((id, t.title.clone()));
        }
    }
    let mut out_tasks = Vec::with_capacity(tasks.len().min(TASK_LIMIT));
    for t in tasks.iter().take(TASK_LIMIT) {
        let mut v = json!({
            "id": t.id,
            "title": t.title,
            "due": t.due.map(|d| time_out(d, t.all_day)),
            "priority": priority_name(t.priority),
            "completed": t.completed,
            "list": ctx.name(t.collection_id),
            "list_id": t.collection_id,
        });
        if let Some(p) = t.parent_uid.as_deref() {
            v["parent"] = match by_uid.get(p) {
                Some((pid, title)) => json!({ "id": pid, "title": title }),
                None => json!({ "uid": p }),
            };
        }
        if let Some(m) = t.linked_message_id.as_deref() {
            // The local copy of the email, outside Trash and Junk if there's a choice.
            let local = s.message_by_message_id(m).ok().flatten().map(|msg| msg.id);
            v["linked_email"] = json!({ "message_id": m, "id": local });
        }
        if let Some(n) = non_empty(&t.description) {
            v["notes"] = json!(text::excerpt(n, NOTES_EXCERPT));
        }
        if t.completed {
            if let Some(at) = t.completed_at {
                v["completed_at"] = json!(text::iso(at));
            }
        }
        if t.is_recurring {
            v["recurring"] = json!(true);
        }
        out_tasks.push(v);
    }
    let mut out = json!({ "count": out_tasks.len(), "tasks": out_tasks });
    if tasks.len() > TASK_LIMIT {
        out["note"] = json!(format!("Showing the first {TASK_LIMIT} of {} tasks.", tasks.len()));
    }
    Ok(out.to_string())
}

fn add_task(s: &Store, ctx: &Ctx, a: &Args) -> R<String> {
    let title = a.text("title")?.ok_or_else(|| ToolError::new("'title' can't be empty"))?;
    let parent = a.int("parent_id")?.map(|p| load_task(s, p)).transpose()?;
    let list_id = match (a.int("list_id")?, &parent) {
        (Some(l), Some(p)) if l != p.collection_id => {
            return Err(ToolError(format!(
                "A subtask goes in its parent's list: task {} is in \"{}\".",
                p.id.unwrap_or_default(),
                ctx.name(p.collection_id)
            )))
        }
        (Some(l), _) => Some(l),
        (None, Some(p)) => Some(p.collection_id),
        (None, None) => None,
    };
    let list = ctx.writable(list_id, Holds::Tasks)?;
    let (due, all_day) = match when_arg(a, "due")? {
        Some(w) => {
            let (d, all) = due_of(w);
            (Some(d), all)
        }
        None => (None, false),
    };
    let priority = a.text("priority")?.map(|p| parse_priority(&p, false)).transpose()?.unwrap_or(0);
    let mut notes = a.string("notes")?.map(|n| n.trim_end().to_string());
    let mut linked: Option<String> = None;
    let mut linked_note = String::new();
    if let Some(mid) = a.int("from_message_id")? {
        let m = s.get_message(mid)?;
        let header = m.message_id.as_deref().map(bare_message_id).filter(|h| !h.is_empty()).ok_or_else(|| {
            ToolError(format!(
                "Message {mid} has no Message-ID header, so a task can't be linked to it. Add the task without from_message_id."
            ))
        })?;
        // Stored bare, as the app's Add as task does.
        let link = header.to_string();
        let open = ops::list_tasks(s, &TaskQuery { collection_id: None, include_completed: false, due_before: None, search: None })?;
        if let Some(t) = open.iter().find(|t| t.linked_message_id.as_deref().map(bare_message_id) == Some(header)) {
            return Ok(format!(
                "Message {mid} already has an open task: \"{}\" (task id {}). Nothing new was added; use update_task to change it.",
                t.title,
                t.id.unwrap_or_default()
            ));
        }
        if notes.is_none() {
            notes = Some(format!("From {}", text::addr_display(&m.from)));
        }
        linked = Some(link);
        linked_note = format!(", linked to message {mid} (\"{}\")", m.summary.subject);
    }
    let task = Task {
        id: None,
        collection_id: list.id,
        uid: String::new(),
        title: title.clone(),
        description: notes.unwrap_or_default(),
        start: None,
        due,
        all_day,
        completed: false,
        completed_at: None,
        priority,
        percent: 0,
        parent_uid: parent.as_ref().map(|p| p.uid.clone()).filter(|u| !u.is_empty()),
        tags: Vec::new(),
        linked_message_id: linked,
        is_recurring: false,
    };
    let id = ops::save_task(s, &task)?;
    let due_text = due.map(|d| format!(", due {}", due_text(d, all_day))).unwrap_or_default();
    let parent_text = parent.map(|p| format!(", as a subtask of \"{}\"", p.title)).unwrap_or_default();
    Ok(format!(
        "Added task \"{title}\" to \"{}\"{due_text}{parent_text}{linked_note}, task id {id}.\n{DAV_SYNC_NOTE}",
        list.name
    ))
}

fn due_text(due: i64, all_day: bool) -> String {
    if all_day {
        utc_date(due).format("%a %-d %b %Y").to_string()
    } else {
        local(due).map(|d| d.format("%a %-d %b %Y %H:%M").to_string()).unwrap_or_default()
    }
}

fn complete_task(s: &Store, ctx: &Ctx, a: &Args) -> R<String> {
    let id = a.req_int("id")?;
    let completed = a.boolean("completed")?.unwrap_or(true);
    let t = load_task(s, id)?;
    ctx.check_changeable(t.collection_id, "task")?;
    if t.completed == completed {
        return Ok(format!(
            "Task \"{}\" is already {}; nothing changed.",
            t.title,
            if completed { "complete" } else { "not complete" }
        ));
    }
    ops::set_task_completed(s, id, completed)?;
    let after = load_task(s, id)?;
    let msg = if completed && !after.completed {
        let next = after.due.map(|d| format!("; it's next due {}", due_text(d, after.all_day))).unwrap_or_default();
        format!("Completed this occurrence of the repeating task \"{}\"{next}.", after.title)
    } else if completed {
        format!("Marked task \"{}\" complete.", t.title)
    } else {
        format!("Marked task \"{}\" not complete.", t.title)
    };
    Ok(format!("{msg}\n{DAV_SYNC_NOTE}"))
}

fn update_task(s: &Store, ctx: &Ctx, a: &Args) -> R<String> {
    let id = a.req_int("id")?;
    let mut t = load_task(s, id)?;
    ctx.check_changeable(t.collection_id, "task")?;
    let mut changed: Vec<&str> = Vec::new();
    if let Some(title) = a.text("title")? {
        t.title = title;
        changed.push("title");
    }
    if let Some(due) = a.text("due")? {
        if due.eq_ignore_ascii_case("none") {
            t.due = None;
        } else {
            let w = parse_when(&due).ok_or_else(|| {
                ToolError(format!("'due' must be an ISO date like 2026-11-05, a datetime like 2026-11-05T17:00, or \"none\"; got '{due}'"))
            })?;
            let (d, all_day) = due_of(w);
            t.due = Some(d);
            t.all_day = all_day;
        }
        changed.push("due");
    }
    if let Some(n) = a.string("notes")? {
        t.description = n.trim_end().to_string();
        changed.push("notes");
    }
    if let Some(p) = a.text("priority")? {
        t.priority = parse_priority(&p, true)?;
        changed.push("priority");
    }
    if changed.is_empty() {
        return Err(ToolError::new("Nothing to change: give title, due, notes or priority."));
    }
    ops::save_task(s, &t)?;
    Ok(format!("Updated task \"{}\" ({}).\n{DAV_SYNC_NOTE}", t.title, changed.join(", ")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn free_time_interval_maths() {
        let busy = merge(vec![(30, 40), (10, 20), (15, 25), (60, 70)]);
        assert_eq!(busy, vec![(10, 25), (30, 40), (60, 70)]);
        assert_eq!(subtract(&[(0, 100)], &busy), vec![(0, 10), (25, 30), (40, 60), (70, 100)]);
        assert_eq!(subtract(&[(12, 22), (35, 65)], &busy), vec![(40, 60)]);
        assert_eq!(subtract(&[(0, 5)], &busy), vec![(0, 5)]);
    }

    #[test]
    fn labels_and_names() {
        assert_eq!(split_label("work: a@b.example"), (Some("work".into()), "a@b.example".into()));
        assert_eq!(split_label("Mobile: 07700 900123"), (Some("cell".into()), "07700 900123".into()));
        assert_eq!(split_label("mailto:a@b.example"), (None, "a@b.example".into()));
        assert_eq!(split_label("a@b.example"), (None, "a@b.example".into()));
        assert_eq!(split_label("Assistant: +44 1"), (Some("Assistant".into()), "+44 1".into()));
        assert_eq!(split_name("Jane Q Smith", ""), ("Jane Q".into(), "Smith".into()));
        assert_eq!(split_name("Jane", ""), ("Jane".into(), String::new()));
        assert_eq!(split_name("Acme Ltd", "Acme Ltd"), (String::new(), String::new()));
        assert_eq!(weekday_code("monday"), Some("MO"));
        assert_eq!(weekday_code("SU"), Some("SU"));
        assert_eq!(weekday_code("x"), None);
    }
}
