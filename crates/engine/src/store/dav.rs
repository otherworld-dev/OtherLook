//! Store tables for Nextcloud: DAV accounts, collections, objects (contacts, events, tasks)
//! with their listing columns, materialised event occurrences, contact search and emails.
//!
//! Objects keep their raw vCard / iCalendar text; the listing columns, `contacts_fts`,
//! `contact_emails` and `event_instances` are derived from it by [`Store::index_object`]
//! whenever the raw text changes, inside the same transaction.
//!
//! Local edits set `dirty` ('new', 'modified', 'deleted'), bump `local_rev` and set
//! `dirty_at` (not pushed before then). The DAV sync task pushes them and clears `dirty` only
//! if `local_rev` hasn't moved meanwhile. A pull never overwrites a dirty object.

use std::collections::{BTreeMap, HashMap};

use rusqlite::{params, OptionalExtension, Row};

use super::{now, Store};
use crate::dav::client::{norm_href, object_name};
use crate::dav::discovery::{Homes, RemoteCollection};
use crate::dav::ops::{alarm_triggers, has_recurrence, ical_uid, Trigger};
use crate::dav::ical;
use crate::dav::vcard;
use crate::dav_model::*;
use crate::model::Address;
use crate::{Error, Result};

pub(crate) const DAY: i64 = 86_400;
pub(crate) const YEAR: i64 = 365 * DAY;
/// Non-recurring events are materialised whatever their date, within these bounds
/// (1900..2200).
const FAR_PAST: i64 = -2_208_988_800;
const FAR_FUTURE: i64 = 7_258_118_400;
/// Seconds a local edit waits before it's pushed, so a burst of edits goes up once.
pub(crate) const PUSH_DELAY: i64 = 2;
/// The setting with the user's other addresses (comma-separated), counted as "me" with the
/// mail accounts' own when finding the user among a meeting's attendees.
pub const ALIASES_SETTING: &str = "identity.aliases";
/// Settings key prefix of one mail account's own aliases, `identity.accountAliases.<account
/// id>` (comma-separated): other addresses that account sends as. They count as "me" like
/// [`ALIASES_SETTING`], and a meeting organised as one goes out from that account.
pub const ACCOUNT_ALIASES_PREFIX: &str = "identity.accountAliases.";

/// The addresses in an alias setting, lower-cased, without `mailto:`.
fn alias_list(value: &str) -> Vec<String> {
    value
        .split([',', ';', '\n'])
        .map(|a| {
            let a = a.trim().to_lowercase();
            a.strip_prefix("mailto:").unwrap_or(&a).trim().to_string()
        })
        .filter(|a| a.contains('@'))
        .collect()
}
/// Successive collection listings a collection must be missing from before it's removed.
pub(crate) const COLLECTION_GONE_AFTER: i64 = 2;
/// Longest look-back (an occurrence's length) a range query uses; longer occurrences are
/// found by a query of their own.
const MAX_LOOKBACK: i64 = 366 * DAY;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ObjKind {
    Contact,
    Event,
    Task,
    /// Something else in a calendar (VJOURNAL, or an object we couldn't read): kept so it
    /// isn't fetched again on every sync, never shown.
    Other,
}

impl ObjKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ObjKind::Contact => "contact",
            ObjKind::Event => "event",
            ObjKind::Task => "task",
            ObjKind::Other => "other",
        }
    }
    fn parse(s: &str) -> ObjKind {
        match s {
            "contact" => ObjKind::Contact,
            "event" => ObjKind::Event,
            "task" => ObjKind::Task,
            _ => ObjKind::Other,
        }
    }
    /// What a raw object in a collection of this kind is.
    pub fn detect(collection: CollectionKind, raw: &str) -> ObjKind {
        match collection {
            CollectionKind::AddressBook => ObjKind::Contact,
            CollectionKind::Calendar => {
                let upper = raw.to_ascii_uppercase();
                if upper.contains("BEGIN:VEVENT") {
                    ObjKind::Event
                } else if upper.contains("BEGIN:VTODO") {
                    ObjKind::Task
                } else {
                    ObjKind::Other
                }
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Dirty {
    None,
    New,
    Modified,
    Deleted,
}

impl Dirty {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Dirty::None => "none",
            Dirty::New => "new",
            Dirty::Modified => "modified",
            Dirty::Deleted => "deleted",
        }
    }
    fn parse(s: &str) -> Dirty {
        match s {
            "new" => Dirty::New,
            "modified" => Dirty::Modified,
            "deleted" => Dirty::Deleted,
            _ => Dirty::None,
        }
    }
}

/// One stored vCard / iCalendar object.
#[derive(Debug, Clone)]
pub(crate) struct DavObject {
    pub id: i64,
    pub collection_id: i64,
    pub href: String,
    pub etag: Option<String>,
    pub uid: String,
    pub kind: ObjKind,
    pub raw: String,
    pub dirty: Dirty,
    pub local_rev: i64,
    pub push_attempts: i64,
    pub title: String,
    /// Push with `Schedule-Reply: F`: the server mustn't send scheduling messages for this
    /// change (an invitation OtherLook answered by mail itself, or any change to a meeting
    /// with other people).
    pub no_schedule: bool,
    /// [`content_hash`] of the server text the local change is based on.
    pub base_hash: Option<String>,
    /// A copy made by moving: the original row, whose DELETE waits for this one's PUT.
    pub moved_from: Option<i64>,
    /// What the original's `dirty` was before the move, to put it back if the move fails.
    pub moved_from_dirty: Option<Dirty>,
}

const OBJECT_COLS: &str = "id, collection_id, href, etag, uid, kind, raw, dirty, local_rev, push_attempts, title,
    no_schedule, base_hash, moved_from, moved_from_dirty";

/// A stable hash of an object's text (line endings ignored): FNV-1a, 64 bits, as hex.
pub(crate) fn content_hash(raw: &str) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in raw.as_bytes() {
        if b == b'\r' {
            continue;
        }
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{h:016x}")
}

fn object_from_row(r: &Row) -> rusqlite::Result<DavObject> {
    Ok(DavObject {
        id: r.get(0)?,
        collection_id: r.get(1)?,
        href: r.get(2)?,
        etag: r.get(3)?,
        uid: r.get(4)?,
        kind: ObjKind::parse(&r.get::<_, String>(5)?),
        raw: r.get(6)?,
        dirty: Dirty::parse(&r.get::<_, String>(7)?),
        local_rev: r.get(8)?,
        push_attempts: r.get(9)?,
        title: r.get(10)?,
        no_schedule: r.get(11)?,
        base_hash: r.get(12)?,
        moved_from: r.get(13)?,
        moved_from_dirty: r.get::<_, Option<String>>(14)?.as_deref().map(Dirty::parse),
    })
}

/// A collection with what sync needs.
#[derive(Debug, Clone)]
pub(crate) struct CollectionRow {
    pub id: i64,
    pub dav_account_id: i64,
    pub kind: CollectionKind,
    pub href: String,
    pub name: String,
    pub read_only: bool,
    pub supports_events: bool,
    pub supports_tasks: bool,
    pub ctag: Option<String>,
    pub sync_token: Option<String>,
}

const COLLECTION_ROW_COLS: &str =
    "id, dav_account_id, kind, href, name, read_only, supports_events, supports_tasks, ctag, sync_token";

fn collection_row_from(r: &Row) -> rusqlite::Result<CollectionRow> {
    Ok(CollectionRow {
        id: r.get(0)?,
        dav_account_id: r.get(1)?,
        kind: kind_from_str(&r.get::<_, String>(2)?),
        href: r.get(3)?,
        name: r.get(4)?,
        read_only: r.get(5)?,
        supports_events: r.get(6)?,
        supports_tasks: r.get(7)?,
        ctag: r.get(8)?,
        sync_token: r.get(9)?,
    })
}

fn kind_to_str(k: CollectionKind) -> &'static str {
    match k {
        CollectionKind::AddressBook => "addressBook",
        CollectionKind::Calendar => "calendar",
    }
}

fn kind_from_str(s: &str) -> CollectionKind {
    if s == "addressBook" {
        CollectionKind::AddressBook
    } else {
        CollectionKind::Calendar
    }
}

pub(crate) fn status_to_str(s: AttendeeStatus) -> &'static str {
    match s {
        AttendeeStatus::NeedsAction => "needsAction",
        AttendeeStatus::Accepted => "accepted",
        AttendeeStatus::Declined => "declined",
        AttendeeStatus::Tentative => "tentative",
        AttendeeStatus::Delegated => "delegated",
    }
}

fn status_from_str(s: &str) -> Option<AttendeeStatus> {
    Some(match s {
        "needsAction" => AttendeeStatus::NeedsAction,
        "accepted" => AttendeeStatus::Accepted,
        "declined" => AttendeeStatus::Declined,
        "tentative" => AttendeeStatus::Tentative,
        "delegated" => AttendeeStatus::Delegated,
        _ => return None,
    })
}

/// What indexing needs besides the object: the user's own addresses (for "my status" on
/// meetings) and the materialised window.
#[derive(Debug, Clone)]
pub(crate) struct IndexCtx {
    pub my_emails: Vec<String>,
    pub window: (i64, i64),
}

/// The listing columns of one object.
#[derive(Debug, Default)]
struct Listing {
    uid: String,
    title: String,
    sort_key: String,
    email: Option<String>,
    organization: Option<String>,
    job_title: Option<String>,
    phone: Option<String>,
    groups: Vec<String>,
    has_photo: bool,
    start: Option<i64>,
    end: Option<i64>,
    all_day: bool,
    is_recurring: bool,
    alarms: Vec<Trigger>,
    due: Option<i64>,
    completed: bool,
    priority: u8,
    parent_uid: Option<String>,
    search_text: String,
    /// Contacts: every address with the contact's name.
    emails: Vec<String>,
}

fn non_empty(s: &str) -> Option<String> {
    let t = s.trim();
    (!t.is_empty()).then(|| t.to_string())
}

/// Parses an object for its listing columns. An object that doesn't parse (or crashes the
/// parser) is kept as `Other`, so it isn't shown or fetched again, and logged.
fn listing(kind: ObjKind, raw: &str) -> (ObjKind, Listing) {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| listing_of(kind, raw))) {
        Ok(l) => l,
        Err(_) => {
            log::error!("dav: the parser crashed on a {}; keeping it unread", kind.as_str());
            (ObjKind::Other, Listing { uid: ical_uid(raw).unwrap_or_default(), ..Default::default() })
        }
    }
}

/// Occurrences of an event, or none (logged) if they can't be worked out.
fn expand_safely(id: i64, raw: &str, from: i64, to: i64) -> Vec<ical::Occurrence> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| ical::expand(raw, from, to))) {
        Ok(Ok(o)) => o,
        Ok(Err(e)) => {
            log::warn!("dav: can't expand event {id}: {e}");
            Vec::new()
        }
        Err(_) => {
            log::error!("dav: expanding event {id} crashed");
            Vec::new()
        }
    }
}

fn listing_of(kind: ObjKind, raw: &str) -> (ObjKind, Listing) {
    match kind {
        ObjKind::Contact => match vcard::parse(raw) {
            Ok(c) => {
                let emails: Vec<String> = c
                    .emails
                    .iter()
                    .map(|e| e.value.trim().to_lowercase())
                    .filter(|e| !e.is_empty())
                    .collect();
                let l = Listing {
                    uid: c.uid.clone(),
                    title: c.display_name.clone(),
                    sort_key: vcard::sort_key(&c),
                    email: c.emails.first().and_then(|e| non_empty(&e.value)),
                    organization: non_empty(&c.organization),
                    job_title: non_empty(&c.title),
                    phone: c.phones.first().and_then(|p| non_empty(&p.value)),
                    groups: c.groups.clone(),
                    has_photo: c.photo.as_deref().is_some_and(|p| !p.is_empty()),
                    search_text: vcard::search_text(&c),
                    emails,
                    ..Default::default()
                };
                (ObjKind::Contact, l)
            }
            Err(e) => {
                log::warn!("dav: can't read a contact: {e}");
                (ObjKind::Other, Listing { uid: ical_uid(raw).unwrap_or_default(), ..Default::default() })
            }
        },
        ObjKind::Event => match ical::parse_event(raw, None) {
            Ok(ev) => {
                let l = Listing {
                    uid: ev.uid.clone(),
                    sort_key: ev.title.to_lowercase(),
                    title: ev.title.clone(),
                    start: Some(ev.start),
                    end: Some(ev.end),
                    all_day: ev.all_day,
                    is_recurring: has_recurrence(raw),
                    alarms: alarm_triggers(raw, "VEVENT"),
                    search_text: format!("{} {} {}", ev.title, ev.location, ev.description).to_lowercase(),
                    ..Default::default()
                };
                (ObjKind::Event, l)
            }
            Err(e) => {
                log::warn!("dav: can't read an event: {e}");
                (ObjKind::Other, Listing { uid: ical_uid(raw).unwrap_or_default(), ..Default::default() })
            }
        },
        ObjKind::Task => match ical::parse_task(raw) {
            Ok(t) => {
                let l = Listing {
                    uid: t.uid.clone(),
                    sort_key: t.title.to_lowercase(),
                    title: t.title.clone(),
                    start: t.start,
                    due: t.due,
                    all_day: t.all_day,
                    completed: t.completed,
                    priority: t.priority,
                    parent_uid: t.parent_uid.clone(),
                    is_recurring: t.is_recurring,
                    alarms: alarm_triggers(raw, "VTODO"),
                    search_text: format!("{} {} {}", t.title, t.description, t.tags.join(" ")).to_lowercase(),
                    ..Default::default()
                };
                (ObjKind::Task, l)
            }
            Err(e) => {
                log::warn!("dav: can't read a task: {e}");
                (ObjKind::Other, Listing { uid: ical_uid(raw).unwrap_or_default(), ..Default::default() })
            }
        },
        ObjKind::Other => (ObjKind::Other, Listing { uid: ical_uid(raw).unwrap_or_default(), ..Default::default() }),
    }
}

/// An FTS5 query matching every word as a prefix: `"ann"* "smi"*`.
fn fts_query(search: &str) -> Option<String> {
    let words: Vec<String> = search
        .split(|c: char| !c.is_alphanumeric() && c != '@' && c != '.' && c != '-' && c != '_' && c != '+')
        .flat_map(|w| w.split(['.', '@', '-', '_', '+']))
        .filter(|w| !w.is_empty())
        .map(|w| format!("\"{}\"*", w.replace('"', "")))
        .collect();
    (!words.is_empty()).then(|| words.join(" "))
}

const SUMMARY_COLS: &str =
    "o.id, o.collection_id, o.title, o.email, o.organization, o.sort_key, o.has_photo, o.job_title, o.phone, o.groups_json";

fn summary_from_row(r: &Row) -> rusqlite::Result<ContactSummary> {
    Ok(ContactSummary {
        id: r.get(0)?,
        collection_id: r.get(1)?,
        display_name: r.get(2)?,
        email: r.get(3)?,
        organization: r.get(4)?,
        sort_key: r.get(5)?,
        has_photo: r.get(6)?,
        title: r.get(7)?,
        phone: r.get(8)?,
        groups: serde_json::from_str(&r.get::<_, String>(9)?).unwrap_or_default(),
    })
}

const DAV_ACCOUNT_COLS: &str = "id, name, server_url, username, accept_invalid_certs, carddav_home, caldav_home";

fn dav_account_from_row(r: &Row) -> rusqlite::Result<DavAccount> {
    Ok(DavAccount {
        id: r.get(0)?,
        name: r.get(1)?,
        server_url: r.get(2)?,
        username: r.get(3)?,
        accept_invalid_certs: r.get(4)?,
        carddav_home: r.get(5)?,
        caldav_home: r.get(6)?,
    })
}

const COLLECTION_COLS: &str = "c.id, c.dav_account_id, c.kind, c.url, c.name, c.color, c.read_only,
    c.supports_events, c.supports_tasks, c.visible,
    (SELECT COUNT(*) FROM dav_objects o WHERE o.collection_id = c.id AND o.dirty <> 'deleted'
        AND (o.kind IN ('contact', 'event') OR (o.kind = 'task' AND o.completed = 0))),
    c.tasks_visible";

fn collection_from_row(r: &Row) -> rusqlite::Result<Collection> {
    Ok(Collection {
        id: r.get(0)?,
        dav_account_id: r.get(1)?,
        kind: kind_from_str(&r.get::<_, String>(2)?),
        url: r.get(3)?,
        name: r.get(4)?,
        color: r.get(5)?,
        read_only: r.get(6)?,
        supports_events: r.get(7)?,
        supports_tasks: r.get(8)?,
        visible: r.get(9)?,
        count: r.get(10)?,
        tasks_visible: r.get(11)?,
    })
}

impl Store {
    /// Lets local edits emit `DavEvent`s on this channel (the engine does this).
    pub(crate) fn set_dav_events(&mut self, tx: tokio::sync::broadcast::Sender<DavEvent>) {
        self.dav_events = Some(tx);
    }

    /// Emits a DAV event if this store has a channel (it doesn't in the MCP server).
    pub(crate) fn emit_dav(&self, ev: DavEvent) {
        if let Some(tx) = &self.dav_events {
            let _ = tx.send(ev);
        }
    }

    // ------------------------------------------------------------ accounts

    pub(crate) fn insert_dav_account(&self, input: &DavAccountInput, homes: &Homes) -> Result<DavAccount> {
        let id = self.transaction(|s| {
            let sort_order: i64 = s.conn.query_row(
                "SELECT COALESCE(MAX(sort_order) + 1, 0) FROM dav_accounts",
                [],
                |r| r.get(0),
            )?;
            s.conn.execute(
                "INSERT INTO dav_accounts (name, server_url, username, accept_invalid_certs,
                    carddav_home, caldav_home, principal, sort_order)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    input.name.trim(),
                    input.server_url.trim(),
                    input.username.trim(),
                    input.accept_invalid_certs,
                    homes.carddav_home,
                    homes.caldav_home,
                    homes.principal,
                    sort_order
                ],
            )?;
            Ok(s.conn.last_insert_rowid())
        })?;
        self.settings_changed();
        self.get_dav_account(id)
    }

    pub fn list_dav_accounts(&self) -> Result<Vec<DavAccount>> {
        let mut stmt =
            self.conn.prepare(&format!("SELECT {DAV_ACCOUNT_COLS} FROM dav_accounts ORDER BY sort_order, id"))?;
        let rows = stmt.query_map([], dav_account_from_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn get_dav_account(&self, id: i64) -> Result<DavAccount> {
        self.conn
            .query_row(&format!("SELECT {DAV_ACCOUNT_COLS} FROM dav_accounts WHERE id = ?1"), [id], dav_account_from_row)
            .optional()?
            .ok_or_else(|| Error::NotFound(format!("dav account {id}")))
    }

    /// Deletes the account with its collections, contacts, events and tasks.
    pub fn delete_dav_account(&self, id: i64) -> Result<()> {
        let n = self.conn.execute("DELETE FROM dav_accounts WHERE id = ?1", [id])?;
        if n == 0 {
            return Err(Error::NotFound(format!("dav account {id}")));
        }
        self.settings_changed();
        Ok(())
    }

    pub(crate) fn dav_homes(&self, id: i64) -> Result<Homes> {
        self.conn
            .query_row(
                "SELECT COALESCE(principal, ''), carddav_home, caldav_home FROM dav_accounts WHERE id = ?1",
                [id],
                |r| Ok(Homes { principal: r.get(0)?, carddav_home: r.get(1)?, caldav_home: r.get(2)? }),
            )
            .optional()?
            .ok_or_else(|| Error::NotFound(format!("dav account {id}")))
    }

    pub(crate) fn set_dav_homes(&self, id: i64, homes: &Homes) -> Result<()> {
        self.conn.execute(
            "UPDATE dav_accounts SET principal = ?2, carddav_home = ?3, caldav_home = ?4 WHERE id = ?1",
            params![id, homes.principal, homes.carddav_home, homes.caldav_home],
        )?;
        Ok(())
    }

    // --------------------------------------------------------- collections

    /// Brings the account's collections in line with the server's list: adds new ones
    /// (visible), updates names, colours and access, and removes the ones the server no longer
    /// has, with their contents. `remote` must be a complete, successful listing.
    /// `origin` is "https://host[:port]", for the full URL. Returns whether anything changed.
    ///
    /// Removing is careful, as it deletes local data: a collection goes only once it's been
    /// missing from [`COLLECTION_GONE_AFTER`] listings in a row, never while it holds
    /// unpushed changes, and never when the listing has no collections of its kind at all.
    pub(crate) fn apply_collection_list(
        &self,
        account_id: i64,
        origin: &str,
        remote: &[RemoteCollection],
    ) -> Result<bool> {
        self.transaction(|s| {
            let mut changed = false;
            let existing: HashMap<String, StoredCollection> = {
                let mut stmt = s.conn.prepare(
                    "SELECT href, id, name, color, read_only, supports_events, supports_tasks
                     FROM collections WHERE dav_account_id = ?1",
                )?;
                let rows = stmt.query_map([account_id], |r| {
                    Ok((r.get::<_, String>(0)?, (r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?)))
                })?;
                rows.collect::<rusqlite::Result<_>>()?
            };
            for c in remote {
                match existing.get(&c.href) {
                    Some((id, name, color, ro, ev, tk)) => {
                        if *name != c.name
                            || *color != c.color
                            || *ro != c.read_only
                            || *ev != c.supports_events
                            || *tk != c.supports_tasks
                        {
                            s.conn.execute(
                                "UPDATE collections SET name = ?2, color = ?3, read_only = ?4,
                                    supports_events = ?5, supports_tasks = ?6 WHERE id = ?1",
                                params![id, c.name, c.color, c.read_only, c.supports_events, c.supports_tasks],
                            )?;
                            changed = true;
                        }
                    }
                    None => {
                        s.conn.execute(
                            "INSERT INTO collections (dav_account_id, kind, href, url, name, color, read_only,
                                supports_events, supports_tasks)
                             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                            params![
                                account_id,
                                kind_to_str(c.kind),
                                c.href,
                                format!("{origin}{}", c.href),
                                c.name,
                                c.color,
                                c.read_only,
                                c.supports_events,
                                c.supports_tasks
                            ],
                        )?;
                        changed = true;
                    }
                }
            }
            for (href, (id, ..)) in &existing {
                if remote.iter().any(|c| &c.href == href) {
                    s.conn.execute("UPDATE collections SET missing_count = 0 WHERE id = ?1 AND missing_count <> 0", [id])?;
                    continue;
                }
                // A listing with none of this kind at all is more likely a server hiccup than
                // every address book (or calendar) deleted: keep them.
                let kind: String = s.conn.query_row("SELECT kind FROM collections WHERE id = ?1", [id], |r| r.get(0))?;
                if !remote.iter().any(|c| kind_to_str(c.kind) == kind) {
                    log::warn!("dav: the server listed no collections of this kind; keeping {href}");
                    continue;
                }
                let dirty: bool = s.conn.query_row(
                    "SELECT EXISTS (SELECT 1 FROM dav_objects WHERE collection_id = ?1 AND dirty <> 'none')",
                    [id],
                    |r| r.get(0),
                )?;
                if dirty {
                    log::warn!("dav: collection {href} is missing from the server's list but has unsaved changes; keeping it");
                    continue;
                }
                let missing: i64 = s.conn.query_row(
                    "UPDATE collections SET missing_count = missing_count + 1 WHERE id = ?1 RETURNING missing_count",
                    [id],
                    |r| r.get(0),
                )?;
                if missing >= COLLECTION_GONE_AFTER {
                    log::info!("dav: collection {href} is gone from the server; removing it");
                    s.conn.execute("DELETE FROM collections WHERE id = ?1", [id])?;
                    changed = true;
                } else {
                    log::info!("dav: collection {href} is missing from the server's list; removing it if it stays missing");
                }
            }
            Ok(changed)
        })
    }

    /// Address books and calendars of one DAV account (or all), address books first.
    pub fn list_collections(&self, dav_account_id: Option<i64>) -> Result<Vec<Collection>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {COLLECTION_COLS} FROM collections c JOIN dav_accounts a ON a.id = c.dav_account_id
             WHERE ?1 IS NULL OR c.dav_account_id = ?1
             ORDER BY a.sort_order, a.id, c.kind, lower(c.name), c.id"
        ))?;
        let rows = stmt.query_map([dav_account_id], collection_from_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn get_collection(&self, id: i64) -> Result<Collection> {
        self.conn
            .query_row(&format!("SELECT {COLLECTION_COLS} FROM collections c WHERE c.id = ?1"), [id], collection_from_row)
            .optional()?
            .ok_or_else(|| Error::NotFound(format!("collection {id}")))
    }

    pub fn set_collection_visible(&self, id: i64, visible: bool) -> Result<()> {
        let n = self.conn.execute("UPDATE collections SET visible = ?2 WHERE id = ?1", params![id, visible])?;
        if n == 0 {
            return Err(Error::NotFound(format!("collection {id}")));
        }
        self.settings_changed();
        Ok(())
    }

    /// Ticks or unticks a task list in the To-Do List (apart from the calendar list).
    pub fn set_collection_tasks_visible(&self, id: i64, visible: bool) -> Result<()> {
        let n = self.conn.execute("UPDATE collections SET tasks_visible = ?2 WHERE id = ?1", params![id, visible])?;
        if n == 0 {
            return Err(Error::NotFound(format!("collection {id}")));
        }
        Ok(())
    }

    pub(crate) fn collection_row(&self, id: i64) -> Result<CollectionRow> {
        self.conn
            .query_row(
                &format!("SELECT {COLLECTION_ROW_COLS} FROM collections WHERE id = ?1"),
                [id],
                collection_row_from,
            )
            .optional()?
            .ok_or_else(|| Error::NotFound(format!("collection {id}")))
    }

    pub(crate) fn account_collection_rows(&self, account_id: i64) -> Result<Vec<CollectionRow>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {COLLECTION_ROW_COLS} FROM collections WHERE dav_account_id = ?1 ORDER BY kind, id"
        ))?;
        let rows = stmt.query_map([account_id], collection_row_from)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Records how far a collection is synced.
    pub(crate) fn set_collection_sync(&self, id: i64, ctag: Option<&str>, token: Option<&str>) -> Result<()> {
        self.conn.execute(
            "UPDATE collections SET ctag = ?2, sync_token = ?3, last_sync = ?4 WHERE id = ?1",
            params![id, ctag, token, now()],
        )?;
        Ok(())
    }

    // ------------------------------------------------------------- objects

    pub(crate) fn get_object(&self, id: i64) -> Result<DavObject> {
        self.conn
            .query_row(&format!("SELECT {OBJECT_COLS} FROM dav_objects WHERE id = ?1"), [id], object_from_row)
            .optional()?
            .ok_or_else(|| Error::NotFound(format!("item {id}")))
    }

    /// An object that hasn't been deleted locally, of the given kind.
    pub(crate) fn live_object(&self, id: i64, kind: ObjKind) -> Result<DavObject> {
        let o = self.get_object(id)?;
        if o.dirty == Dirty::Deleted || o.kind != kind {
            return Err(Error::NotFound(format!("{} {id}", kind.as_str())));
        }
        Ok(o)
    }

    pub(crate) fn object_by_href(&self, collection_id: i64, href: &str) -> Result<Option<DavObject>> {
        Ok(self
            .conn
            .query_row(
                &format!("SELECT {OBJECT_COLS} FROM dav_objects WHERE collection_id = ?1 AND href = ?2"),
                params![collection_id, href],
                object_from_row,
            )
            .optional()?)
    }

    /// href → (etag, dirty) of every object in a collection.
    pub(crate) fn object_etags(&self, collection_id: i64) -> Result<HashMap<String, (Option<String>, Dirty)>> {
        let mut stmt = self.conn.prepare("SELECT href, etag, dirty FROM dav_objects WHERE collection_id = ?1")?;
        let rows = stmt.query_map([collection_id], |r| {
            Ok((r.get::<_, String>(0)?, (r.get(1)?, Dirty::parse(&r.get::<_, String>(2)?))))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// What indexing needs: the user's addresses and the current window (made if missing).
    pub(crate) fn index_ctx(&self) -> Result<IndexCtx> {
        let window = match (self.dav_state("window_from")?, self.dav_state("window_to")?) {
            (Some(f), Some(t)) => (f, t),
            _ => {
                let n = now();
                let w = (round_down(n - YEAR), round_up(n + 2 * YEAR));
                self.set_dav_state("window_from", w.0)?;
                self.set_dav_state("window_to", w.1)?;
                w
            }
        };
        Ok(IndexCtx { my_emails: self.my_emails()?, window })
    }

    /// The addresses of the mail accounts, lower-cased.
    pub fn my_emails(&self) -> Result<Vec<String>> {
        let mut stmt = self.conn.prepare("SELECT DISTINCT lower(trim(email)) FROM accounts WHERE email <> ''")?;
        let rows = stmt.query_map([], |r| r.get(0))?;
        let mut out: Vec<String> = rows.collect::<rusqlite::Result<_>>()?;
        let mut settings: Vec<String> = self.get_setting(ALIASES_SETTING)?.into_iter().collect();
        let mut stmt = self.conn.prepare("SELECT value FROM settings WHERE key LIKE ?1 ORDER BY key")?;
        let rows = stmt.query_map([format!("{ACCOUNT_ALIASES_PREFIX}%")], |r| r.get::<_, String>(0))?;
        settings.extend(rows.collect::<rusqlite::Result<Vec<_>>>()?);
        for value in settings {
            for a in alias_list(&value) {
                if !out.contains(&a) {
                    out.push(a);
                }
            }
        }
        Ok(out)
    }

    /// One mail account's own aliases ([`ACCOUNT_ALIASES_PREFIX`]), lower-cased.
    pub fn account_aliases(&self, account_id: i64) -> Result<Vec<String>> {
        Ok(self.get_setting(&format!("{ACCOUNT_ALIASES_PREFIX}{account_id}"))?.map(|v| alias_list(&v)).unwrap_or_default())
    }

    /// Records the user's answer to the invitation in an email.
    pub(crate) fn set_invitation_answer(&self, message_id: i64, status: AttendeeStatus) -> Result<()> {
        self.conn.execute(
            "INSERT INTO invitation_answers (message_id, status, answered_at) VALUES (?1, ?2, ?3)
             ON CONFLICT (message_id) DO UPDATE SET status = excluded.status, answered_at = excluded.answered_at",
            params![message_id, status_to_str(status), now()],
        )?;
        Ok(())
    }

    /// The user's last answer to the invitation in an email, if they've answered it here.
    pub(crate) fn invitation_answer(&self, message_id: i64) -> Result<Option<AttendeeStatus>> {
        let s: Option<String> = self
            .conn
            .query_row("SELECT status FROM invitation_answers WHERE message_id = ?1", [message_id], |r| r.get(0))
            .optional()?;
        Ok(s.as_deref().and_then(status_from_str))
    }

    /// (id, raw) of open, live tasks whose text mentions `needle` (to find a task linked to
    /// an email by Message-ID; the caller checks the property).
    pub(crate) fn open_tasks_mentioning(&self, needle: &str) -> Result<Vec<(i64, String)>> {
        let like = format!("%{}%", needle.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_"));
        let mut stmt = self.conn.prepare(
            "SELECT id, raw FROM dav_objects
             WHERE kind = 'task' AND completed = 0 AND dirty <> 'deleted' AND raw LIKE ?1 ESCAPE '\\'
             ORDER BY id",
        )?;
        let rows = stmt.query_map([like], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    fn dav_state(&self, key: &str) -> Result<Option<i64>> {
        Ok(self.conn.query_row("SELECT value FROM dav_state WHERE key = ?1", [key], |r| r.get(0)).optional()?)
    }

    fn set_dav_state(&self, key: &str, value: i64) -> Result<()> {
        self.conn.execute(
            "INSERT INTO dav_state (key, value) VALUES (?1, ?2)
             ON CONFLICT (key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    /// Stores an object as the server has it. An object with unpushed local changes is left
    /// alone (returns false), as is one whose ETag and text haven't changed.
    pub(crate) fn store_server_object(
        &self,
        coll: &CollectionRow,
        href: &str,
        etag: Option<&str>,
        raw: &str,
        ctx: &IndexCtx,
    ) -> Result<bool> {
        self.transaction(|s| {
            let kind = ObjKind::detect(coll.kind, raw);
            match s.object_by_href(coll.id, href)? {
                Some(o) if o.dirty != Dirty::None => Ok(false),
                Some(o) if o.etag.as_deref() == etag && etag.is_some() && o.raw == raw => Ok(false),
                Some(o) => {
                    s.conn.execute(
                        "UPDATE dav_objects SET etag = ?2, raw = ?3, kind = ?4, push_attempts = 0, base_hash = ?5
                         WHERE id = ?1",
                        params![o.id, etag, raw, kind.as_str(), content_hash(raw)],
                    )?;
                    s.index_object(o.id, coll.id, kind, raw, ctx)?;
                    Ok(true)
                }
                None => {
                    s.conn.execute(
                        "INSERT INTO dav_objects (collection_id, href, etag, kind, raw, base_hash)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                        params![coll.id, href, etag, kind.as_str(), raw, content_hash(raw)],
                    )?;
                    let id = s.conn.last_insert_rowid();
                    s.index_object(id, coll.id, kind, raw, ctx)?;
                    Ok(true)
                }
            }
        })
    }

    /// Replaces an object with the server's copy, dropping any local change (412, refused).
    pub(crate) fn replace_with_server(&self, id: i64, etag: Option<&str>, raw: &str) -> Result<()> {
        self.transaction(|s| {
            let ctx = &s.index_ctx()?;
            let o = s.get_object(id)?;
            let coll = s.collection_row(o.collection_id)?;
            let kind = ObjKind::detect(coll.kind, raw);
            s.conn.execute(
                "UPDATE dav_objects SET etag = ?2, raw = ?3, kind = ?4, dirty = 'none', dirty_at = NULL,
                    push_attempts = 0, local_rev = local_rev + 1, no_schedule = 0, base_hash = ?5,
                    moved_from = NULL, moved_from_dirty = NULL WHERE id = ?1",
                params![id, etag, raw, kind.as_str(), content_hash(raw)],
            )?;
            s.index_object(id, coll.id, kind, raw, ctx)
        })
    }

    /// Removes an object the server no longer has, unless it has local changes. Returns
    /// whether it was removed.
    pub(crate) fn remove_server_object(&self, collection_id: i64, href: &str) -> Result<bool> {
        Ok(self.conn.execute(
            "DELETE FROM dav_objects WHERE collection_id = ?1 AND href = ?2 AND dirty = 'none'",
            params![collection_id, href],
        )? > 0)
    }

    pub(crate) fn delete_object_row(&self, id: i64) -> Result<()> {
        self.conn.execute("DELETE FROM dav_objects WHERE id = ?1", [id])?;
        Ok(())
    }

    /// Adds a locally made object (dirty 'new') named after its UID in the collection.
    pub(crate) fn insert_local_object(
        &self,
        coll: &CollectionRow,
        uid: &str,
        kind: ObjKind,
        raw: &str,
        ctx: &IndexCtx,
    ) -> Result<i64> {
        self.transaction(|s| {
            let ext = if kind == ObjKind::Contact { "vcf" } else { "ics" };
            let mut href = norm_href(&format!("{}{}", coll.href, object_name(uid, ext)));
            if s.object_by_href(coll.id, &href)?.is_some() {
                href = norm_href(&format!("{}{}", coll.href, object_name("", ext)));
            }
            s.conn.execute(
                "INSERT INTO dav_objects (collection_id, href, kind, raw, dirty, local_rev, dirty_at)
                 VALUES (?1, ?2, ?3, ?4, 'new', 1, ?5)",
                params![coll.id, href, kind.as_str(), raw, now() + PUSH_DELAY],
            )?;
            let id = s.conn.last_insert_rowid();
            s.index_object(id, coll.id, kind, raw, ctx)?;
            Ok(id)
        })
    }

    /// Records a local edit of an object's text.
    pub(crate) fn update_local_object(&self, id: i64, raw: &str, ctx: &IndexCtx) -> Result<()> {
        self.transaction(|s| {
            let o = s.get_object(id)?;
            if o.dirty == Dirty::Deleted {
                return Err(Error::NotFound(format!("item {id}")));
            }
            s.conn.execute(
                "UPDATE dav_objects SET raw = ?2,
                    dirty = CASE dirty WHEN 'new' THEN 'new' ELSE 'modified' END,
                    local_rev = local_rev + 1, dirty_at = ?3, push_attempts = 0
                 WHERE id = ?1",
                params![id, raw, now() + PUSH_DELAY],
            )?;
            s.index_object(id, o.collection_id, o.kind, raw, ctx)
        })
    }

    /// Records a local delete: the object is hidden and queued for DELETE. One never pushed
    /// is queued too (its PUT may be on the way): with no ETag the sync task asks the server
    /// first and simply drops it if the server doesn't have it. Deleting the copy a move made
    /// before it reached the server lets the original's DELETE go ahead.
    pub(crate) fn delete_local_object(&self, id: i64) -> Result<()> {
        self.transaction(|s| {
            let o = s.get_object(id)?;
            match o.dirty {
                Dirty::Deleted => Err(Error::NotFound(format!("item {id}"))),
                Dirty::New => {
                    // Whatever reaches the server is this text: the base to delete it over.
                    s.conn.execute(
                        "UPDATE dav_objects SET dirty = 'deleted', local_rev = local_rev + 1,
                            dirty_at = ?2, push_attempts = 0, base_hash = ?3,
                            moved_from = NULL, moved_from_dirty = NULL WHERE id = ?1",
                        params![id, now() + PUSH_DELAY, content_hash(&o.raw)],
                    )?;
                    s.unindex_object(id)
                }
                _ => {
                    s.conn.execute(
                        "UPDATE dav_objects SET dirty = 'deleted', local_rev = local_rev + 1,
                            dirty_at = ?2, push_attempts = 0 WHERE id = ?1",
                        params![id, now() + PUSH_DELAY],
                    )?;
                    s.unindex_object(id)
                }
            }
        })
    }

    /// Links the copy a move made (`new_id`, dirty 'new') to the original it replaces, now
    /// marked deleted: the original's DELETE waits for the copy's PUT, and `restore_moved`
    /// puts it back as `was` if the server refuses the copy.
    pub(crate) fn link_move(&self, new_id: i64, old_id: i64, was: Dirty) -> Result<()> {
        self.conn.execute(
            "UPDATE dav_objects SET moved_from = ?2, moved_from_dirty = ?3 WHERE id = ?1",
            params![new_id, old_id, was.as_str()],
        )?;
        Ok(())
    }

    /// Undoes the delete of a moved object's original (its copy was refused): shown again,
    /// with the change it had pending before the move, if any. Returns its collection, or
    /// None if it's gone.
    pub(crate) fn restore_moved(&self, old_id: i64, was: Dirty) -> Result<Option<i64>> {
        self.transaction(|s| {
            let Some(o) = s
                .conn
                .query_row(&format!("SELECT {OBJECT_COLS} FROM dav_objects WHERE id = ?1"), [old_id], object_from_row)
                .optional()?
            else {
                return Ok(None);
            };
            if o.dirty != Dirty::Deleted {
                return Ok(Some(o.collection_id));
            }
            let was = if was == Dirty::Deleted { Dirty::Modified } else { was };
            s.conn.execute(
                "UPDATE dav_objects SET dirty = ?2, local_rev = local_rev + 1, push_attempts = 0,
                    dirty_at = CASE WHEN ?2 = 'none' THEN NULL ELSE ?3 END,
                    no_schedule = CASE WHEN ?2 = 'none' THEN 0 ELSE no_schedule END
                 WHERE id = ?1",
                params![old_id, was.as_str(), now() + PUSH_DELAY],
            )?;
            s.index_object(old_id, o.collection_id, o.kind, &o.raw, &s.index_ctx()?)?;
            Ok(Some(o.collection_id))
        })
    }

    /// Dirty objects of an account due for pushing at `at`. With `all`, also those still in
    /// their short after-edit delay (a full sync pushes everything except objects waiting to
    /// retry after a server error).
    pub(crate) fn due_pushes(&self, account_id: i64, at: i64, all: bool) -> Result<Vec<DavObject>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {OBJECT_COLS} FROM dav_objects
             WHERE dirty <> 'none' AND (dirty_at <= ?2 OR (?3 AND push_attempts = 0))
               AND collection_id IN (SELECT id FROM collections WHERE dav_account_id = ?1)
               AND {NOT_WAITING_FOR_MOVE}
             ORDER BY id"
        ))?;
        let rows = stmt.query_map(params![account_id, at, all], object_from_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// When the account's next dirty object is due.
    pub(crate) fn next_push_at(&self, account_id: i64) -> Result<Option<i64>> {
        Ok(self.conn.query_row(
            &format!(
                "SELECT MIN(dirty_at) FROM dav_objects
                 WHERE dirty <> 'none' AND collection_id IN (SELECT id FROM collections WHERE dav_account_id = ?1)
                   AND {NOT_WAITING_FOR_MOVE}"
            ),
            [account_id],
            |r| r.get(0),
        )?)
    }

    /// After a successful PUT of revision `rev` (`server_text` being what the server now
    /// has): records the new ETag and clears `dirty` unless the object was edited again
    /// meanwhile (a 'new' one then becomes 'modified'). Returns true if it's clean now.
    pub(crate) fn mark_pushed(&self, id: i64, rev: i64, etag: Option<&str>, server_text: &str) -> Result<bool> {
        self.conn.execute(
            "UPDATE dav_objects SET etag = ?3, push_attempts = 0, base_hash = ?4,
                dirty = CASE WHEN local_rev = ?2 THEN 'none' WHEN dirty = 'new' THEN 'modified' ELSE dirty END,
                dirty_at = CASE WHEN local_rev = ?2 THEN NULL ELSE dirty_at END,
                no_schedule = CASE WHEN local_rev = ?2 THEN 0 ELSE no_schedule END,
                moved_from = NULL, moved_from_dirty = NULL
             WHERE id = ?1",
            params![id, rev, etag, content_hash(server_text)],
        )?;
        Ok(self.get_object(id).map(|o| o.dirty == Dirty::None).unwrap_or(true))
    }

    /// Marks a dirty object's pending change as one the server mustn't send scheduling
    /// messages for (pushed with `Schedule-Reply: F`). Stays set until the change is pushed.
    pub(crate) fn set_no_schedule(&self, id: i64) -> Result<()> {
        self.conn.execute("UPDATE dav_objects SET no_schedule = 1 WHERE id = ?1 AND dirty <> 'none'", [id])?;
        Ok(())
    }

    /// The live event with this UID (iCalendar UID, case-sensitive), if any: the one in a
    /// writable calendar first.
    pub(crate) fn event_id_by_uid(&self, uid: &str) -> Result<Option<i64>> {
        Ok(self
            .conn
            .query_row(
                "SELECT o.id FROM dav_objects o JOIN collections c ON c.id = o.collection_id
                 WHERE o.uid = ?1 AND o.kind = 'event' AND o.dirty <> 'deleted'
                 ORDER BY c.read_only, o.id LIMIT 1",
                [uid],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// A push that failed for a reason worth retrying: try again at `retry_at`.
    pub(crate) fn push_failed(&self, id: i64, retry_at: i64) -> Result<()> {
        self.conn.execute(
            "UPDATE dav_objects SET push_attempts = push_attempts + 1, dirty_at = ?2 WHERE id = ?1",
            params![id, retry_at],
        )?;
        Ok(())
    }

    // ------------------------------------------------------------ indexing

    /// Recomputes an object's listing columns, search text, emails and occurrences.
    pub(crate) fn index_object(&self, id: i64, collection_id: i64, kind: ObjKind, raw: &str, ctx: &IndexCtx) -> Result<()> {
        let (kind, l) = listing(kind, raw);
        let alarms = (!l.alarms.is_empty()).then(|| serde_json::to_string(&l.alarms)).transpose()?;
        self.conn.execute(
            "UPDATE dav_objects SET kind = ?2, uid = ?3, title = ?4, sort_key = ?5, email = ?6,
                organization = ?7, job_title = ?8, phone = ?9, groups_json = ?10, has_photo = ?11,
                start = ?12, end = ?13, all_day = ?14, is_recurring = ?15, alarms_json = ?16,
                due = ?17, completed = ?18, priority = ?19, parent_uid = ?20, search_text = ?21
             WHERE id = ?1",
            params![
                id,
                kind.as_str(),
                l.uid,
                l.title,
                l.sort_key,
                l.email,
                l.organization,
                l.job_title,
                l.phone,
                serde_json::to_string(&l.groups)?,
                l.has_photo,
                l.start,
                l.end,
                l.all_day,
                l.is_recurring,
                alarms,
                l.due,
                l.completed,
                l.priority,
                l.parent_uid,
                l.search_text,
            ],
        )?;
        self.unindex_object(id)?;
        match kind {
            ObjKind::Contact => {
                self.conn
                    .execute("INSERT INTO contacts_fts (rowid, text) VALUES (?1, ?2)", params![id, l.search_text])?;
                let mut stmt =
                    self.conn.prepare_cached("INSERT INTO contact_emails (object_id, email, name) VALUES (?1, ?2, ?3)")?;
                let mut seen = Vec::new();
                for e in &l.emails {
                    if !seen.contains(e) {
                        stmt.execute(params![id, e, l.title])?;
                        seen.push(e.clone());
                    }
                }
            }
            ObjKind::Event => self.materialise(id, collection_id, raw, l.is_recurring, ctx, ctx.window)?,
            _ => {}
        }
        Ok(())
    }

    /// Drops an object's derived rows (search, emails, occurrences).
    fn unindex_object(&self, id: i64) -> Result<()> {
        self.conn.execute("DELETE FROM contacts_fts WHERE rowid = ?1", [id])?;
        self.conn.execute("DELETE FROM contact_emails WHERE object_id = ?1", [id])?;
        // Losing the longest occurrence means the look-back may shrink: work it out again
        // when it's next needed.
        let longest: Option<i64> = self.conn.query_row(
            "SELECT MAX(end - start) FROM event_instances WHERE object_id = ?1",
            [id],
            |r| r.get(0),
        )?;
        if longest.is_some_and(|l| l > 0 && l >= self.dav_state("max_span").ok().flatten().unwrap_or(0)) {
            self.set_dav_state("max_span_stale", 1)?;
        }
        self.conn.execute("DELETE FROM event_instances WHERE object_id = ?1", [id])?;
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn lookback_for_tests(&self) -> i64 {
        self.lookback().unwrap()
    }

    /// The longest occurrence, for how far back a range query looks (at most
    /// [`MAX_LOOKBACK`]); recomputed after the longest one changed or went.
    fn lookback(&self) -> Result<i64> {
        let span = if self.dav_state("max_span_stale")?.unwrap_or(0) != 0 {
            let span: i64 =
                self.conn.query_row("SELECT COALESCE(MAX(end - start), 0) FROM event_instances", [], |r| r.get(0))?;
            self.transaction(|s| {
                s.set_dav_state("max_span", span)?;
                s.set_dav_state("max_span_stale", 0)
            })?;
            span
        } else {
            self.dav_state("max_span")?.unwrap_or(0)
        };
        Ok(span.clamp(0, MAX_LOOKBACK))
    }

    /// Inserts an event's occurrences: every one for a single event, those starting inside
    /// `range` for a recurring one.
    fn materialise(
        &self,
        id: i64,
        collection_id: i64,
        raw: &str,
        recurring: bool,
        ctx: &IndexCtx,
        range: (i64, i64),
    ) -> Result<()> {
        let (from, to) = if recurring { range } else { (FAR_PAST, FAR_FUTURE) };
        if from >= to {
            return Ok(());
        }
        let occurrences = expand_safely(id, raw, from, to);
        let mut stmt = self.conn.prepare_cached(
            "INSERT INTO event_instances (object_id, collection_id, start, end, recurrence_id, all_day,
                title, location, has_attendees, my_status, show_as)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        )?;
        let mut span = 0;
        for o in occurrences {
            if recurring && !(from..to).contains(&o.start) {
                continue;
            }
            span = span.max(o.end - o.start);
            stmt.execute(params![
                id,
                collection_id,
                o.start,
                o.end.max(o.start),
                o.recurrence_id,
                o.all_day,
                o.title,
                o.location,
                o.has_attendees,
                o.my_status_for(&ctx.my_emails).map(status_to_str),
                o.show_as,
            ])?;
        }
        if span > self.dav_state("max_span")?.unwrap_or(0) {
            self.set_dav_state("max_span", span)?;
        }
        Ok(())
    }

    /// Makes sure occurrences of recurring events are materialised for `lo .. hi`, growing
    /// the window (to whole 30-day steps) as needed.
    pub(crate) fn ensure_window(&self, lo: i64, hi: i64) -> Result<()> {
        // Most calls fall inside the window: check without taking the write lock.
        if let (Some(wf), Some(wt)) = (self.dav_state("window_from")?, self.dav_state("window_to")?) {
            if lo >= wf && hi <= wt {
                return Ok(());
            }
        }
        self.transaction(|s| {
            let ctx = s.index_ctx()?;
            let (wf, wt) = ctx.window;
            if lo >= wf && hi <= wt {
                return Ok(());
            }
            let (nf, nt) = (wf.min(round_down(lo)), wt.max(round_up(hi)));
            let mut stmt = s.conn.prepare(
                "SELECT id, collection_id, raw FROM dav_objects
                 WHERE kind = 'event' AND is_recurring = 1 AND dirty <> 'deleted'",
            )?;
            let rows: Vec<(i64, i64, String)> = stmt
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect::<rusqlite::Result<_>>()?;
            drop(stmt);
            for (id, coll, raw) in rows {
                if nf < wf {
                    s.materialise_more(id, coll, &raw, &ctx, (nf, wf))?;
                }
                if nt > wt {
                    s.materialise_more(id, coll, &raw, &ctx, (wt, nt))?;
                }
            }
            s.set_dav_state("window_from", nf)?;
            s.set_dav_state("window_to", nt)?;
            Ok(())
        })
    }

    /// Adds a recurring event's occurrences starting in `range` (outside the old window).
    fn materialise_more(&self, id: i64, coll: i64, raw: &str, ctx: &IndexCtx, range: (i64, i64)) -> Result<()> {
        // `materialise` would clear the object's rows first; this one only adds.
        let occurrences = expand_safely(id, raw, range.0, range.1);
        let mut stmt = self.conn.prepare_cached(
            "INSERT INTO event_instances (object_id, collection_id, start, end, recurrence_id, all_day,
                title, location, has_attendees, my_status, show_as)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        )?;
        for o in occurrences.into_iter().filter(|o| (range.0..range.1).contains(&o.start)) {
            stmt.execute(params![
                id,
                coll,
                o.start,
                o.end.max(o.start),
                o.recurrence_id,
                o.all_day,
                o.title,
                o.location,
                o.has_attendees,
                o.my_status_for(&ctx.my_emails).map(status_to_str),
                o.show_as,
            ])?;
        }
        Ok(())
    }

    // ------------------------------------------------------------- queries

    /// Contacts in one address book (or every visible one), optionally matching a search, by
    /// sort key.
    pub(crate) fn contact_summaries(&self, collection_id: Option<i64>, search: Option<&str>) -> Result<Vec<ContactSummary>> {
        let q = search.and_then(fts_query);
        let sql = format!(
            "SELECT {SUMMARY_COLS} FROM dav_objects o JOIN collections c ON c.id = o.collection_id
             WHERE o.kind = 'contact' AND o.dirty <> 'deleted'
               AND (CASE WHEN ?1 IS NULL THEN c.visible = 1 ELSE o.collection_id = ?1 END)
               {}
             ORDER BY o.sort_key, o.id",
            if q.is_some() { "AND o.id IN (SELECT rowid FROM contacts_fts WHERE contacts_fts MATCH ?2)" } else { "" }
        );
        let mut stmt = self.conn.prepare_cached(&sql)?;
        let rows = match &q {
            Some(q) => stmt.query_map(params![collection_id, q], summary_from_row)?.collect::<rusqlite::Result<Vec<_>>>(),
            None => stmt.query_map(params![collection_id], summary_from_row)?.collect(),
        };
        Ok(rows?)
    }

    /// Contacts with this email address (any address book).
    pub(crate) fn contacts_with_email(&self, email: &str) -> Result<Vec<ContactSummary>> {
        let mut stmt = self.conn.prepare_cached(&format!(
            "SELECT DISTINCT {SUMMARY_COLS} FROM contact_emails e
             JOIN dav_objects o ON o.id = e.object_id
             WHERE e.email = ?1 AND o.dirty <> 'deleted'
             ORDER BY o.sort_key, o.id"
        ))?;
        let rows = stmt.query_map([email.trim().to_lowercase()], summary_from_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Contact addresses whose email or name (any word of it) starts with `prefix`, from
    /// visible address books.
    pub(crate) fn contact_addresses_matching(&self, prefix: &str, limit: u32) -> Result<Vec<Address>> {
        let p = prefix.trim().to_lowercase();
        if p.is_empty() {
            return Ok(Vec::new());
        }
        let like = format!("{}%", p.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_"));
        let word = format!("% {like}");
        let mut stmt = self.conn.prepare_cached(
            "SELECT e.name, e.email FROM contact_emails e
             JOIN dav_objects o ON o.id = e.object_id
             JOIN collections c ON c.id = o.collection_id AND c.visible = 1
             WHERE o.dirty <> 'deleted'
               AND (e.email LIKE ?1 ESCAPE '\\' OR lower(e.name) LIKE ?1 ESCAPE '\\'
                    OR lower(e.name) LIKE ?2 ESCAPE '\\')
             GROUP BY e.email
             ORDER BY (e.email LIKE ?1 ESCAPE '\\') DESC, o.sort_key, e.email
             LIMIT ?3",
        )?;
        let rows = stmt.query_map(params![like, word, limit], |r| {
            let name: String = r.get(0)?;
            Ok(Address { name: non_empty(&name), email: r.get(1)? })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Every contact group (CATEGORIES) in visible address books, sorted case-insensitively.
    pub(crate) fn contact_group_names(&self) -> Result<Vec<String>> {
        let mut stmt = self.conn.prepare(
            "SELECT o.groups_json FROM dav_objects o JOIN collections c ON c.id = o.collection_id AND c.visible = 1
             WHERE o.kind = 'contact' AND o.dirty <> 'deleted' AND o.groups_json <> '[]'",
        )?;
        let mut groups: BTreeMap<String, String> = BTreeMap::new();
        for json in stmt.query_map([], |r| r.get::<_, String>(0))? {
            for g in serde_json::from_str::<Vec<String>>(&json?).unwrap_or_default() {
                let g = g.trim().to_string();
                if !g.is_empty() {
                    groups.entry(g.to_lowercase()).or_insert(g);
                }
            }
        }
        Ok(groups.into_values().collect())
    }

    /// Occurrences overlapping `from .. to` in visible calendars, by start. Grows the
    /// materialised window first if needed.
    pub(crate) fn event_occurrences(&self, from: i64, to: i64) -> Result<Vec<EventOccurrence>> {
        let max_span = self.lookback()?;
        self.ensure_window(from - max_span.max(31 * DAY), to)?;
        // Occurrences starting within the look-back, plus (from the partial index) the few
        // longer than MAX_LOOKBACK that started before it. The expression must match the
        // index's WHERE (31622400 = MAX_LOOKBACK) for SQLite to use it.
        let mut stmt = self.conn.prepare_cached(
            "SELECT i.object_id, i.collection_id, i.recurrence_id, i.title, i.location, i.start, i.end,
                    i.all_day, o.is_recurring, i.has_attendees, i.my_status, i.show_as, c.color
             FROM event_instances i
             JOIN collections c ON c.id = i.collection_id AND c.visible = 1
             JOIN dav_objects o ON o.id = i.object_id
             WHERE i.start < ?2 AND i.start >= ?1 - ?3
               AND (i.end > ?1 OR (i.end = i.start AND i.start >= ?1))
               AND o.dirty <> 'deleted'
             UNION ALL
             SELECT i.object_id, i.collection_id, i.recurrence_id, i.title, i.location, i.start, i.end,
                    i.all_day, o.is_recurring, i.has_attendees, i.my_status, i.show_as, c.color
             FROM event_instances i
             JOIN collections c ON c.id = i.collection_id AND c.visible = 1
             JOIN dav_objects o ON o.id = i.object_id
             WHERE i.end - i.start > 31622400 AND i.start < ?1 - ?3 AND i.end > ?1
               AND o.dirty <> 'deleted'
             ORDER BY 6, 1",
        )?;
        let rows = stmt.query_map(params![from, to, max_span], |r| {
            Ok(EventOccurrence {
                event_id: r.get(0)?,
                collection_id: r.get(1)?,
                recurrence_id: r.get(2)?,
                title: r.get(3)?,
                location: r.get(4)?,
                start: r.get(5)?,
                end: r.get(6)?,
                all_day: r.get(7)?,
                is_recurring: r.get(8)?,
                has_attendees: r.get(9)?,
                my_status: r.get::<_, Option<String>>(10)?.as_deref().and_then(status_from_str),
                show_as: r.get(11)?,
                color: r.get(12)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// (id, collection id, raw) of the tasks a query selects, in To-Do List order: open
    /// first, then by due date (none last), priority and title.
    pub(crate) fn task_rows(&self, q: &TaskQuery) -> Result<Vec<(i64, i64, String)>> {
        let search = q.search.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(|s| {
            format!("%{}%", s.to_lowercase().replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_"))
        });
        let mut stmt = self.conn.prepare_cached(
            "SELECT o.id, o.collection_id, o.raw FROM dav_objects o
             JOIN collections c ON c.id = o.collection_id
             WHERE o.kind = 'task' AND o.dirty <> 'deleted'
               AND (CASE WHEN ?1 IS NULL THEN c.tasks_visible = 1 ELSE o.collection_id = ?1 END)
               AND (?2 OR o.completed = 0)
               AND (?3 IS NULL OR (o.due IS NOT NULL AND o.due < ?3))
               AND (?4 IS NULL OR o.search_text LIKE ?4 ESCAPE '\\')
             ORDER BY o.completed, o.due IS NULL, o.due, o.priority = 0, o.priority, o.sort_key, o.id",
        )?;
        let rows = stmt.query_map(params![q.collection_id, q.include_completed, q.due_before, search], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Events (with occurrence start/end) and tasks that have reminders and fall near
    /// `from .. to`: (object id, kind, title, start, end, due, alarms json). Every
    /// collection counts: hiding a calendar from view doesn't silence its reminders.
    pub(crate) fn alarm_candidates(&self, from: i64, to: i64) -> Result<Vec<AlarmCandidate>> {
        // Repeating events' occurrences may not be materialised this far yet (or at all,
        // straight after a migration that drops them to be expanded again).
        self.ensure_window(from, to)?;
        let mut out = Vec::new();
        let mut stmt = self.conn.prepare_cached(
            "SELECT i.object_id, i.title, i.start, i.end, o.alarms_json FROM event_instances i
             JOIN dav_objects o ON o.id = i.object_id
             WHERE o.alarms_json IS NOT NULL AND o.dirty <> 'deleted' AND i.start >= ?1 AND i.start < ?2",
        )?;
        let rows = stmt.query_map(params![from, to], |r| {
            Ok(AlarmCandidate {
                id: r.get(0)?,
                is_task: false,
                title: r.get(1)?,
                start: r.get(2)?,
                end: r.get(3)?,
                alarms: r.get(4)?,
            })
        })?;
        for r in rows {
            out.push(r?);
        }
        let mut stmt = self.conn.prepare_cached(
            "SELECT o.id, o.title, o.start, o.due, o.alarms_json FROM dav_objects o
             WHERE o.kind = 'task' AND o.completed = 0 AND o.alarms_json IS NOT NULL AND o.dirty <> 'deleted'",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(AlarmCandidate {
                id: r.get(0)?,
                is_task: true,
                title: r.get(1)?,
                start: r.get(2)?,
                end: r.get(3)?,
                alarms: r.get(4)?,
            })
        })?;
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }
}

/// A dirty row isn't pushed while it's the original of a move whose copy isn't on the
/// server yet (the copy is still 'new').
const NOT_WAITING_FOR_MOVE: &str = "NOT EXISTS (SELECT 1 FROM dav_objects m
    WHERE m.moved_from = dav_objects.id AND m.dirty = 'new')";

/// (id, name, color, read_only, supports_events, supports_tasks) of a stored collection.
type StoredCollection = (i64, String, Option<String>, bool, bool, bool);

/// An event occurrence or task with reminders. For a task, `end` is its due time.
#[derive(Debug, Clone)]
pub(crate) struct AlarmCandidate {
    pub id: i64,
    pub is_task: bool,
    pub title: String,
    pub start: Option<i64>,
    pub end: Option<i64>,
    pub alarms: String,
}

fn round_down(t: i64) -> i64 {
    t.div_euclid(30 * DAY) * 30 * DAY
}

fn round_up(t: i64) -> i64 {
    -round_down(-t)
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOME: &str = "/remote.php/dav/addressbooks/users/u/";

    fn card(uid: &str, name: &str, email: &str) -> String {
        format!("BEGIN:VCARD\r\nVERSION:3.0\r\nUID:{uid}\r\nFN:{name}\r\nEMAIL:{email}\r\nCATEGORIES:Friends\r\nEND:VCARD\r\n")
    }

    /// A store with one DAV account and its "Contacts" address book.
    fn setup() -> (Store, CollectionRow, IndexCtx) {
        let s = Store::open_in_memory().unwrap();
        let input = DavAccountInput {
            name: "NC".into(),
            server_url: "https://nc.example".into(),
            username: "u".into(),
            accept_invalid_certs: false,
        };
        let homes = Homes { principal: "/p/".into(), carddav_home: Some(HOME.into()), caldav_home: None };
        let acct = s.insert_dav_account(&input, &homes).unwrap();
        let remote = RemoteCollection {
            href: format!("{HOME}contacts/"),
            kind: CollectionKind::AddressBook,
            name: "Contacts".into(),
            color: None,
            read_only: false,
            supports_events: false,
            supports_tasks: false,
            ctag: None,
            sync_token: None,
        };
        assert!(s.apply_collection_list(acct.id, "https://nc.example", &[remote]).unwrap());
        let coll = s.account_collection_rows(acct.id).unwrap().remove(0);
        let ctx = s.index_ctx().unwrap();
        (s, coll, ctx)
    }

    #[test]
    fn dav_store_push_state_follows_local_rev() {
        let (s, coll, ctx) = setup();
        let id = s.insert_local_object(&coll, "a", ObjKind::Contact, &card("a", "Ann", "ann@x.example.org"), &ctx).unwrap();
        let o = s.get_object(id).unwrap();
        assert_eq!((o.dirty, o.local_rev), (Dirty::New, 1));
        assert_eq!(o.href, format!("{HOME}contacts/a.vcf"));
        // Not due during the edit delay, unless a full sync asks for everything.
        assert!(s.due_pushes(coll.dav_account_id, now(), false).unwrap().is_empty());
        assert_eq!(s.due_pushes(coll.dav_account_id, now(), true).unwrap().len(), 1);

        // Edited while its PUT was on the way: stays dirty (as 'modified') with the new ETag.
        s.update_local_object(id, &card("a", "Ann B", "ann@x.example.org"), &ctx).unwrap();
        assert!(!s.mark_pushed(id, 1, Some("\"e1\""), "x").unwrap());
        let o = s.get_object(id).unwrap();
        assert_eq!((o.dirty, o.etag.as_deref()), (Dirty::Modified, Some("\"e1\"")));
        // The second push lands: clean.
        assert!(s.mark_pushed(id, o.local_rev, Some("\"e2\""), &o.raw).unwrap());
        assert_eq!(s.get_object(id).unwrap().dirty, Dirty::None);
        assert_eq!(s.next_push_at(coll.dav_account_id).unwrap(), None);

        // A pull doesn't overwrite a dirty object, nor remove it.
        s.update_local_object(id, &card("a", "Ann C", "ann@x.example.org"), &ctx).unwrap();
        assert!(!s.store_server_object(&coll, &o.href, Some("\"e3\""), &card("a", "Server", "ann@x.example.org"), &ctx).unwrap());
        assert!(!s.remove_server_object(coll.id, &o.href).unwrap());
        assert_eq!(s.get_object(id).unwrap().title, "Ann C");
        // A conflict brings the server's copy back, clean.
        s.replace_with_server(id, Some("\"e3\""), &card("a", "Server", "ann@x.example.org")).unwrap();
        let o = s.get_object(id).unwrap();
        assert_eq!((o.dirty, o.title.as_str()), (Dirty::None, "Server"));

        // Deleting a pushed object hides it and queues a DELETE; a never-pushed one just goes.
        s.delete_local_object(id).unwrap();
        assert_eq!(s.get_object(id).unwrap().dirty, Dirty::Deleted);
        assert!(s.contact_summaries(None, None).unwrap().is_empty());
        assert!(s.contacts_with_email("ann@x.example.org").unwrap().is_empty());
        assert!(s.delete_local_object(id).is_err());
        // A never-pushed one stays queued (its PUT may be on the way) with no ETag, over the
        // text that would have gone up.
        let new = s.insert_local_object(&coll, "b", ObjKind::Contact, &card("b", "Bo", "bo@x.example.org"), &ctx).unwrap();
        s.delete_local_object(new).unwrap();
        let o = s.get_object(new).unwrap();
        assert_eq!((o.dirty, o.etag.as_deref()), (Dirty::Deleted, None));
        assert_eq!(o.base_hash, Some(content_hash(&card("b", "Bo", "bo@x.example.org"))));
        assert!(s.contacts_with_email("bo@x.example.org").unwrap().is_empty());
    }

    #[test]
    fn dav_store_content_hash_ignores_line_endings() {
        let a = content_hash("BEGIN:VCARD\r\nFN:A\r\nEND:VCARD\r\n");
        assert_eq!(a, content_hash("BEGIN:VCARD\nFN:A\nEND:VCARD\n"));
        assert_ne!(a, content_hash("BEGIN:VCARD\nFN:B\nEND:VCARD\n"));
        assert_eq!(a.len(), 16);
        // Stable across builds: stored hashes must still match after an upgrade.
        assert_eq!(content_hash(""), "cbf29ce484222325");
    }

    #[test]
    fn dav_store_move_waits_for_the_copy_and_is_undone_if_refused() {
        let (s, coll, ctx) = setup();
        let href = format!("{HOME}contacts/m.vcf");
        s.store_server_object(&coll, &href, Some("\"1\""), &card("m", "Mo", "mo@x.example.org"), &ctx).unwrap();
        let old = s.object_by_href(coll.id, &href).unwrap().unwrap().id;
        // (A second address book of the same account.)
        let other = RemoteCollection {
            href: format!("{HOME}work/"),
            kind: CollectionKind::AddressBook,
            name: "Work".into(),
            color: None,
            read_only: false,
            supports_events: false,
            supports_tasks: false,
            ctag: None,
            sync_token: None,
        };
        let mine = RemoteCollection { href: coll.href.clone(), name: coll.name.clone(), ..other.clone() };
        s.apply_collection_list(coll.dav_account_id, "https://nc.example", &[mine, other]).unwrap();
        let work = s.account_collection_rows(coll.dav_account_id).unwrap().into_iter().find(|c| c.name == "Work").unwrap();
        let acct = coll.dav_account_id;

        let copy = s.insert_local_object(&work, "m", ObjKind::Contact, &card("m", "Mo", "mo@x.example.org"), &ctx).unwrap();
        s.delete_local_object(old).unwrap();
        s.link_move(copy, old, Dirty::None).unwrap();
        // Only the copy goes up; the original's DELETE waits.
        let due: Vec<i64> = s.due_pushes(acct, now(), true).unwrap().into_iter().map(|o| o.id).collect();
        assert_eq!(due, vec![copy]);

        // Refused: the original is back, clean and listed.
        s.delete_object_row(copy).unwrap();
        assert_eq!(s.restore_moved(old, Dirty::None).unwrap(), Some(coll.id));
        let o = s.get_object(old).unwrap();
        assert_eq!((o.dirty, o.etag.as_deref()), (Dirty::None, Some("\"1\"")));
        assert_eq!(s.contacts_with_email("mo@x.example.org").unwrap().len(), 1);
        assert!(s.due_pushes(acct, now(), true).unwrap().is_empty());

        // Accepted: once the copy is up, the original's DELETE is due.
        let copy = s.insert_local_object(&work, "m", ObjKind::Contact, &card("m", "Mo", "mo@x.example.org"), &ctx).unwrap();
        s.delete_local_object(old).unwrap();
        s.link_move(copy, old, Dirty::None).unwrap();
        s.mark_pushed(copy, 1, Some("\"w1\""), &card("m", "Mo", "mo@x.example.org")).unwrap();
        let due: Vec<i64> = s.due_pushes(acct, now(), true).unwrap().into_iter().map(|o| o.id).collect();
        assert_eq!(due, vec![old]);
    }

    #[test]
    fn dav_store_collections_go_only_when_surely_gone() {
        let (s, coll, ctx) = setup();
        let acct = coll.dav_account_id;
        let book = |slug: &str, name: &str| RemoteCollection {
            href: format!("{HOME}{slug}/"),
            kind: CollectionKind::AddressBook,
            name: name.into(),
            color: None,
            read_only: false,
            supports_events: false,
            supports_tasks: false,
            ctag: None,
            sync_token: None,
        };
        let both = [book("contacts", "Contacts"), book("other", "Other")];
        let only_other = [book("other", "Other")];
        s.store_server_object(&coll, &format!("{HOME}contacts/1.vcf"), Some("\"1\""), &card("1", "Ann", "ann@x.example.org"), &ctx).unwrap();
        let names = |s: &Store| s.list_collections(None).unwrap().into_iter().map(|c| c.name).collect::<Vec<_>>();
        // An empty listing (or none of the kind) removes nothing, however often.
        for _ in 0..3 {
            assert!(!s.apply_collection_list(acct, "https://nc.example", &[]).unwrap());
        }
        assert_eq!(names(&s), vec!["Contacts"]);
        assert!(s.apply_collection_list(acct, "https://nc.example", &both).unwrap());
        // Missing once: kept. Back again: the count starts over.
        assert!(!s.apply_collection_list(acct, "https://nc.example", &only_other).unwrap());
        assert!(!s.apply_collection_list(acct, "https://nc.example", &both).unwrap());
        assert!(!s.apply_collection_list(acct, "https://nc.example", &only_other).unwrap());
        assert_eq!(s.contacts_with_email("ann@x.example.org").unwrap().len(), 1);
        // With an unpushed change it's never removed.
        let id = s.object_by_href(coll.id, &format!("{HOME}contacts/1.vcf")).unwrap().unwrap().id;
        s.update_local_object(id, &card("1", "Ann B", "ann@x.example.org"), &ctx).unwrap();
        for _ in 0..3 {
            assert!(!s.apply_collection_list(acct, "https://nc.example", &only_other).unwrap());
        }
        assert_eq!(names(&s), vec!["Contacts", "Other"]);
        // Pushed, then missing again (the second listing in a row): gone, with its contents.
        s.mark_pushed(id, s.get_object(id).unwrap().local_rev, Some("\"2\""), "x").unwrap();
        assert!(s.apply_collection_list(acct, "https://nc.example", &only_other).unwrap());
        assert_eq!(names(&s), vec!["Other"]);
        assert!(s.contacts_with_email("ann@x.example.org").unwrap().is_empty());
    }

    #[test]
    fn dav_store_contact_queries() {
        let (s, coll, ctx) = setup();
        for (uid, name, email) in [("1", "Zoë Adams", "zoe@x.example.org"), ("2", "Bob Baker", "bob@work.example"), ("3", "Ann Chen", "ann@x.example.org")] {
            s.store_server_object(&coll, &format!("{HOME}contacts/{uid}.vcf"), Some("\"1\""), &card(uid, name, email), &ctx).unwrap();
        }
        // Same ETag and text: nothing to do.
        assert!(!s.store_server_object(&coll, &format!("{HOME}contacts/1.vcf"), Some("\"1\""), &card("1", "Zoë Adams", "zoe@x.example.org"), &ctx).unwrap());
        let all = s.contact_summaries(None, None).unwrap();
        assert_eq!(all.len(), 3);
        assert_eq!(all[0].groups, vec!["Friends".to_string()]);
        assert_eq!(s.contact_summaries(None, Some("zoe")).unwrap().len(), 1, "diacritics folded");
        assert_eq!(s.contact_summaries(None, Some("bak")).unwrap()[0].display_name, "Bob Baker");
        assert_eq!(s.contact_summaries(None, Some("work.example")).unwrap().len(), 1);
        assert_eq!(s.contacts_with_email(" ANN@x.example.org ").unwrap().len(), 1);
        let auto = s.contact_addresses_matching("b", 10).unwrap();
        assert_eq!(auto.len(), 1);
        assert_eq!(auto[0].name.as_deref(), Some("Bob Baker"));
        assert_eq!(s.contact_addresses_matching("che", 10).unwrap()[0].email, "ann@x.example.org", "any word of the name");
        assert_eq!(s.contact_addresses_matching("%", 10).unwrap().len(), 0, "LIKE wildcards are literal");
        assert_eq!(s.contact_group_names().unwrap(), vec!["Friends".to_string()]);
        assert_eq!(s.get_collection(coll.id).unwrap().count, 3);

        // Hidden address books drop out of "all", but can still be listed on their own.
        s.set_collection_visible(coll.id, false).unwrap();
        assert!(s.contact_summaries(None, None).unwrap().is_empty());
        assert_eq!(s.contact_summaries(Some(coll.id), None).unwrap().len(), 3);
        assert!(s.contact_addresses_matching("b", 10).unwrap().is_empty());

        // The server dropping the collection (missing from two listings) drops its contents.
        let other = RemoteCollection {
            href: format!("{HOME}other/"),
            kind: CollectionKind::AddressBook,
            name: "Other".into(),
            color: None,
            read_only: false,
            supports_events: false,
            supports_tasks: false,
            ctag: None,
            sync_token: None,
        };
        s.apply_collection_list(coll.dav_account_id, "https://nc.example", std::slice::from_ref(&other)).unwrap();
        assert!(s.apply_collection_list(coll.dav_account_id, "https://nc.example", &[other]).unwrap());
        assert!(s.contact_summaries(Some(coll.id), None).unwrap().is_empty());
        let n: i64 = s.conn.query_row("SELECT COUNT(*) FROM contacts_fts", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 0, "search rows go with the contacts");
    }

    #[test]
    fn dav_fts_query_words_as_prefixes() {
        assert_eq!(fts_query("Ann Smi").as_deref(), Some("\"Ann\"* \"Smi\"*"));
        assert_eq!(fts_query("ann@exa").as_deref(), Some("\"ann\"* \"exa\"*"));
        assert_eq!(fts_query("  \"  "), None);
    }

    #[test]
    fn dav_window_rounding() {
        assert_eq!(round_down(31 * DAY), 30 * DAY);
        assert_eq!(round_up(31 * DAY), 60 * DAY);
        assert_eq!(round_up(60 * DAY), 60 * DAY);
        assert_eq!(round_down(-1), -30 * DAY);
    }

    #[test]
    fn dav_kind_detection() {
        assert_eq!(ObjKind::detect(CollectionKind::AddressBook, "BEGIN:VCARD"), ObjKind::Contact);
        assert_eq!(ObjKind::detect(CollectionKind::Calendar, "BEGIN:VCALENDAR\nBEGIN:VTODO"), ObjKind::Task);
        assert_eq!(
            ObjKind::detect(CollectionKind::Calendar, "BEGIN:VCALENDAR\nBEGIN:VTIMEZONE\nBEGIN:VEVENT"),
            ObjKind::Event
        );
        assert_eq!(ObjKind::detect(CollectionKind::Calendar, "BEGIN:VJOURNAL"), ObjKind::Other);
    }
}
