//! Tool definitions and handlers. Reads go straight to the store; every change goes through
//! `otherlook_engine::ops`, which applies it locally and queues it for the app to replay to
//! the mail server. There is deliberately no tool that delivers mail anywhere: the only
//! outgoing path is `save_draft`, which queues an append to the Drafts folder. The
//! Nextcloud contacts, calendar and tasks tools live in `dav.rs`.

use std::cmp::Ordering;
use std::collections::HashMap;
use std::path::PathBuf;

use otherlook_engine::{
    mime, ops, Address, Draft, Folder, FolderRole, ListQuery, MessageSummary, SearchQuery,
    SortOrder, Store,
};
use serde_json::{json, Map, Value};

use crate::text;

pub const NOT_SET_UP: &str =
    "OtherLook hasn't been set up yet on this machine — open OtherLook and add an account first.";

pub const NEEDS_PLUS: &str = "The Claude integration needs OtherLook Plus. Open OtherLook, go to File > OtherLook Plus, and add your Plus key (or buy one there). Nothing was read or changed.";

const SYNC_NOTE: &str = "Applied in OtherLook now; the app syncs it to the mail server (queued until it next runs if it is closed).";

const BODY_LIMIT: usize = 50_000;
const EXCERPT_LIMIT: usize = 1_500;
const THREAD_LIMIT: usize = 50;
const MAX_IDS: usize = 1_000;

/// A tool failure, reported to the client as a result with `isError: true`.
#[derive(Debug)]
pub struct ToolError(pub String);

impl ToolError {
    pub(crate) fn new(s: impl Into<String>) -> ToolError {
        ToolError(s.into())
    }
}

impl From<otherlook_engine::Error> for ToolError {
    fn from(e: otherlook_engine::Error) -> ToolError {
        use otherlook_engine::Error as E;
        ToolError(match e {
            E::NotFound(what) => match what.split_once(' ') {
                Some((kind, id)) if id.parse::<i64>().is_ok() => format!("No {kind} with id {id}"),
                _ => format!("Not found: {what}"),
            },
            E::Db(err) => {
                let msg = err.to_string();
                if msg.contains("locked") || msg.contains("busy") {
                    "OtherLook's database is busy right now (the app is writing to it). Try again in a moment.".into()
                } else {
                    format!("Database error: {msg}")
                }
            }
            E::Invalid(msg) => capitalise(&msg),
            other => capitalise(&other.to_string()),
        })
    }
}

fn capitalise(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

pub(crate) type R<T> = Result<T, ToolError>;

// ------------------------------------------------------------------------------ definitions

pub(crate) struct Tool {
    pub(crate) name: &'static str,
    pub(crate) title: &'static str,
    pub(crate) description: &'static str,
    pub(crate) read_only: bool,
    pub(crate) destructive: bool,
    pub(crate) idempotent: bool,
    pub(crate) schema: fn() -> Value,
}

fn ids_prop(what: &str) -> Value {
    json!({
        "type": "array",
        "items": { "type": "integer" },
        "minItems": 1,
        "maxItems": MAX_IDS,
        "description": format!("Message ids (from list_messages / search_mail) to {what}."),
    })
}

fn role_prop() -> Value {
    json!({
        "type": "string",
        "enum": ["inbox", "sent", "drafts", "trash", "junk", "archive", "snoozed"],
        "description": "Special folder to use with account_id (default inbox). Without account_id, that folder across all accounts.",
    })
}

const TOOLS: &[Tool] = &[
    Tool {
        name: "list_accounts",
        title: "List mail accounts",
        description: "Lists the mail accounts set up in OtherLook. Returns id, name and email for each.",
        read_only: true,
        destructive: false,
        idempotent: true,
        schema: || json!({ "type": "object", "properties": {}, "additionalProperties": false }),
    },
    Tool {
        name: "list_folders",
        title: "List folders",
        description: "Lists mail folders with unread and total counts. Returns id, account_id, path, role (inbox, sent, drafts, trash, junk, archive, snoozed or null) for each.",
        read_only: true,
        destructive: false,
        idempotent: true,
        schema: || {
            json!({
                "type": "object",
                "properties": {
                    "account_id": { "type": "integer", "description": "Only this account's folders. Default: all accounts." }
                },
                "additionalProperties": false,
            })
        },
    },
    Tool {
        name: "list_messages",
        title: "List messages",
        description: "Lists messages in a folder, newest first by default. Pick the folder by folder_id, or account_id + role; with neither, lists the unified inbox of all accounts. Returns summaries (id, date, from, subject, snippet, unread, flagged, replied, has_attachments, folder_id) and has_more for paging.",
        read_only: true,
        destructive: false,
        idempotent: true,
        schema: || {
            json!({
                "type": "object",
                "properties": {
                    "folder_id": { "type": "integer", "description": "Folder to list (from list_folders)." },
                    "account_id": { "type": "integer", "description": "Account whose special folder (role) to list." },
                    "role": role_prop(),
                    "unread_only": { "type": "boolean", "description": "Only unread messages." },
                    "flagged_only": { "type": "boolean", "description": "Only flagged messages." },
                    "sort": { "type": "string", "enum": ["newest", "oldest", "sender", "largest"], "description": "Order (default newest). sender groups by sender name." },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 200, "description": "Max messages (default 50, max 200)." },
                    "offset": { "type": "integer", "minimum": 0, "description": "Skip this many (paging)." }
                },
                "additionalProperties": false,
            })
        },
    },
    Tool {
        name: "search_mail",
        title: "Search mail",
        description: "Full-text search over subject, sender, recipients and body (every word must match; words match as prefixes). Optional filters by account, folder, sender and date. Newest first. Returns message summaries including the folder path.",
        read_only: true,
        destructive: false,
        idempotent: true,
        schema: || {
            json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Words to find. May be empty if a filter (from, since, until) is given." },
                    "account_id": { "type": "integer", "description": "Only this account." },
                    "folder_id": { "type": "integer", "description": "Only this folder." },
                    "from": { "type": "string", "description": "Sender email or name contains this text." },
                    "since": { "type": "string", "description": "On or after this ISO date (2026-10-01) or datetime (2026-10-01T09:00, local time unless an offset is given)." },
                    "until": { "type": "string", "description": "On or before this ISO date (whole day included) or datetime." },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 200, "description": "Max results (default 25, max 200)." }
                },
                "required": ["query"],
                "additionalProperties": false,
            })
        },
    },
    Tool {
        name: "get_message",
        title: "Read a message",
        description: "Reads one message: from, to, cc, date, subject, folder, account, unread/flagged/replied (and when, if known), attachment list (name, type, size) and the body as plain text (default, cut at 50,000 characters) or sanitised HTML. Does not mark it read.",
        read_only: true,
        destructive: false,
        idempotent: true,
        schema: || {
            json!({
                "type": "object",
                "properties": {
                    "id": { "type": "integer", "description": "Message id." },
                    "format": { "type": "string", "enum": ["text", "html"], "description": "Body format (default text)." }
                },
                "required": ["id"],
                "additionalProperties": false,
            })
        },
    },
    Tool {
        name: "get_thread",
        title: "Read a conversation",
        description: "Reads the whole conversation a message belongs to, oldest first: each message's id, date, from, to, subject, flags and an excerpt of its new text (quoted history removed, up to about 1,500 characters). Use get_message for a full body.",
        read_only: true,
        destructive: false,
        idempotent: true,
        schema: || {
            json!({
                "type": "object",
                "properties": { "id": { "type": "integer", "description": "Id of any message in the conversation." } },
                "required": ["id"],
                "additionalProperties": false,
            })
        },
    },
    Tool {
        name: "top_senders",
        title: "Top senders",
        description: "Counts messages per sender in a folder (folder_id, or account_id + role; default the unified inbox), most first. Returns email, name, count, unread and newest date per sender. Good for clearing a backlog: then search_mail with from= to get ids to archive or delete.",
        read_only: true,
        destructive: false,
        idempotent: true,
        schema: || {
            json!({
                "type": "object",
                "properties": {
                    "folder_id": { "type": "integer", "description": "Folder to count (from list_folders)." },
                    "account_id": { "type": "integer", "description": "Account whose special folder (role) to count." },
                    "role": role_prop(),
                    "limit": { "type": "integer", "minimum": 1, "maximum": 100, "description": "Max senders (default 20, max 100)." }
                },
                "additionalProperties": false,
            })
        },
    },
    Tool {
        name: "mark_read",
        title: "Mark read or unread",
        description: "Marks messages read (default) or unread.",
        read_only: false,
        destructive: false,
        idempotent: true,
        schema: || {
            json!({
                "type": "object",
                "properties": {
                    "ids": ids_prop("mark"),
                    "read": { "type": "boolean", "description": "true = read (default), false = unread." }
                },
                "required": ["ids"],
                "additionalProperties": false,
            })
        },
    },
    Tool {
        name: "flag",
        title: "Flag or unflag",
        description: "Flags messages for follow-up (default) or clears the flag.",
        read_only: false,
        destructive: false,
        idempotent: true,
        schema: || {
            json!({
                "type": "object",
                "properties": {
                    "ids": ids_prop("flag"),
                    "flagged": { "type": "boolean", "description": "true = flag (default), false = clear the flag." }
                },
                "required": ["ids"],
                "additionalProperties": false,
            })
        },
    },
    Tool {
        name: "move_messages",
        title: "Move messages",
        description: "Moves messages to another folder, in the same account or another one (folder ids from list_folders). To another account OtherLook uploads each message there and deletes the original only once the upload has landed; a message sync only partly downloaded can't move to another account until it's downloaded in OtherLook.",
        read_only: false,
        destructive: false,
        idempotent: true,
        schema: || {
            json!({
                "type": "object",
                "properties": {
                    "ids": ids_prop("move"),
                    "folder_id": { "type": "integer", "description": "Destination folder id." }
                },
                "required": ["ids", "folder_id"],
                "additionalProperties": false,
            })
        },
    },
    Tool {
        name: "create_folder",
        title: "Create a folder",
        description: "Creates a mail folder in an account (account ids from list_accounts), at the top level or below parent_folder_id. Returns the new folder's id, ready for move_messages straight away; OtherLook creates it on the mail server at its next sync.",
        read_only: false,
        destructive: false,
        idempotent: false,
        schema: || {
            json!({
                "type": "object",
                "properties": {
                    "account_id": { "type": "integer", "description": "Account to create the folder in." },
                    "name": { "type": "string", "description": "Folder name, e.g. \"Receipts\". Not a path: use parent_folder_id for a subfolder." },
                    "parent_folder_id": { "type": "integer", "description": "Create it below this folder (same account). Default: top level." }
                },
                "required": ["account_id", "name"],
                "additionalProperties": false,
            })
        },
    },
    Tool {
        name: "archive",
        title: "Archive messages",
        description: "Moves messages to their account's Archive folder (created if the account has none).",
        read_only: false,
        destructive: false,
        idempotent: true,
        schema: || {
            json!({
                "type": "object",
                "properties": { "ids": ids_prop("archive") },
                "required": ["ids"],
                "additionalProperties": false,
            })
        },
    },
    Tool {
        name: "delete",
        title: "Delete messages",
        description: "Moves messages to the account's Deleted Items / Trash folder (created if the account has none). Messages already in Trash are permanently deleted and cannot be recovered.",
        read_only: false,
        destructive: true,
        idempotent: false,
        schema: || {
            json!({
                "type": "object",
                "properties": { "ids": ids_prop("delete") },
                "required": ["ids"],
                "additionalProperties": false,
            })
        },
    },
    Tool {
        name: "snooze",
        title: "Snooze messages",
        description: "Snoozes messages until a time: they move to their account's Snoozed folder (created if the account has none) and come back to the Inbox, unread, at that time. OtherLook brings them back while it's running, or as soon as it next starts. Snoozing a message that's already snoozed changes its time.",
        read_only: false,
        destructive: false,
        idempotent: true,
        schema: || {
            json!({
                "type": "object",
                "properties": {
                    "ids": ids_prop("snooze"),
                    "until": { "type": "string", "description": "When they come back: ISO 8601 datetime, local time unless an offset is given (e.g. 2026-11-05T08:00). Must be in the future." }
                },
                "required": ["ids", "until"],
                "additionalProperties": false,
            })
        },
    },
    Tool {
        name: "unsnooze",
        title: "Unsnooze messages",
        description: "Brings snoozed messages back to the Inbox now, as they are, and forgets their snooze time.",
        read_only: false,
        destructive: false,
        idempotent: true,
        schema: || {
            json!({
                "type": "object",
                "properties": { "ids": ids_prop("bring back from snooze") },
                "required": ["ids"],
                "additionalProperties": false,
            })
        },
    },
    Tool {
        name: "save_draft",
        title: "Save a draft",
        description: "Saves an email draft to the account's Drafts folder for the user to review. It is never sent from here, only by the user from OtherLook. For a reply give reply_to_id: threading headers are set, to defaults to the sender, subject to \"RE: ...\", and the original is quoted below in Outlook style.",
        read_only: false,
        destructive: false,
        idempotent: false,
        schema: || {
            let addrs = |what: &str| {
                json!({
                    "type": "array",
                    "items": { "type": "string" },
                    "description": format!("{what} recipients: \"name@example.com\" or \"Name <name@example.com>\"."),
                })
            };
            json!({
                "type": "object",
                "properties": {
                    "account_id": { "type": "integer", "description": "Account to write from (from list_accounts). Defaults to the account of reply_to_id." },
                    "to": addrs("To"),
                    "cc": addrs("Cc"),
                    "bcc": addrs("Bcc"),
                    "subject": { "type": "string", "description": "Subject. Defaults to \"RE: <original>\" for a reply." },
                    "body": { "type": "string", "description": "Message body: plain text (blank lines separate paragraphs) or HTML." },
                    "reply_to_id": { "type": "integer", "description": "Id of the message being replied to." },
                    "reply_all": { "type": "boolean", "description": "With reply_to_id and no cc: copy the original's other recipients." }
                },
                "required": ["body"],
                "additionalProperties": false,
            })
        },
    },
];

/// Every tool: mail first, then Nextcloud.
fn all_tools() -> impl Iterator<Item = &'static Tool> {
    TOOLS.iter().chain(crate::dav::TOOLS.iter())
}

fn find(name: &str) -> Option<&'static Tool> {
    all_tools().find(|t| t.name == name)
}

pub fn exists(name: &str) -> bool {
    find(name).is_some()
}

/// The `tools/list` entries.
pub fn definitions() -> Vec<Value> {
    all_tools()
        .map(|t| {
            json!({
                "name": t.name,
                "description": t.description,
                "inputSchema": (t.schema)(),
                "annotations": {
                    "title": t.title,
                    "readOnlyHint": t.read_only,
                    "destructiveHint": t.destructive,
                    "idempotentHint": t.idempotent,
                    "openWorldHint": false,
                },
            })
        })
        .collect()
}

// ------------------------------------------------------------------------------ arguments

pub(crate) struct Args<'a>(&'a Map<String, Value>);

impl<'a> Args<'a> {
    /// Checks names against the tool's schema: unknown names and missing required ones.
    fn checked(map: &'a Map<String, Value>, tool: &Tool) -> R<Args<'a>> {
        let schema = (tool.schema)();
        let props = schema["properties"].as_object().cloned().unwrap_or_default();
        for k in map.keys() {
            if !props.contains_key(k) {
                let valid: Vec<&str> = props.keys().map(String::as_str).collect();
                return Err(ToolError(if valid.is_empty() {
                    format!("{} takes no arguments (got '{k}')", tool.name)
                } else {
                    format!("Unknown argument '{k}' for {}. Valid arguments: {}", tool.name, valid.join(", "))
                }));
            }
        }
        if let Some(req) = schema["required"].as_array() {
            for k in req.iter().filter_map(Value::as_str) {
                if map.get(k).is_none_or(Value::is_null) {
                    return Err(ToolError(format!("Missing required argument '{k}' for {}", tool.name)));
                }
            }
        }
        Ok(Args(map))
    }

    pub(crate) fn get(&self, k: &str) -> Option<&Value> {
        self.0.get(k).filter(|v| !v.is_null())
    }

    pub(crate) fn int(&self, k: &str) -> R<Option<i64>> {
        match self.get(k) {
            None => Ok(None),
            Some(v) => as_int(v).map(Some).ok_or_else(|| ToolError(format!("'{k}' must be an integer"))),
        }
    }

    pub(crate) fn req_int(&self, k: &str) -> R<i64> {
        self.int(k)?.ok_or_else(|| ToolError(format!("Missing required argument '{k}'")))
    }

    pub(crate) fn boolean(&self, k: &str) -> R<Option<bool>> {
        match self.get(k) {
            None => Ok(None),
            Some(Value::Bool(b)) => Ok(Some(*b)),
            Some(Value::String(s)) if s.eq_ignore_ascii_case("true") => Ok(Some(true)),
            Some(Value::String(s)) if s.eq_ignore_ascii_case("false") => Ok(Some(false)),
            Some(_) => Err(ToolError(format!("'{k}' must be true or false"))),
        }
    }

    pub(crate) fn string(&self, k: &str) -> R<Option<String>> {
        match self.get(k) {
            None => Ok(None),
            Some(Value::String(s)) => Ok(Some(s.clone())),
            Some(_) => Err(ToolError(format!("'{k}' must be a string"))),
        }
    }

    /// Non-empty trimmed string, or None.
    pub(crate) fn text(&self, k: &str) -> R<Option<String>> {
        Ok(self.string(k)?.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()))
    }

    fn strings(&self, k: &str) -> R<Vec<String>> {
        match self.get(k) {
            None => Ok(Vec::new()),
            Some(Value::String(s)) => Ok(vec![s.clone()]),
            Some(Value::Array(items)) => items
                .iter()
                .map(|v| v.as_str().map(String::from))
                .collect::<Option<Vec<_>>>()
                .ok_or_else(|| ToolError(format!("'{k}' must be a list of strings"))),
            Some(_) => Err(ToolError(format!("'{k}' must be a list of strings"))),
        }
    }

    /// A non-empty list of message ids (a single id is accepted too), de-duplicated.
    fn ids(&self, k: &str) -> R<Vec<i64>> {
        let bad = || ToolError(format!("'{k}' must be a list of message ids (integers)"));
        let raw: Vec<i64> = match self.get(k) {
            None => return Err(ToolError(format!("Missing required argument '{k}'"))),
            Some(Value::Array(items)) => items.iter().map(as_int).collect::<Option<_>>().ok_or_else(bad)?,
            Some(v) => vec![as_int(v).ok_or_else(bad)?],
        };
        let mut ids = Vec::with_capacity(raw.len());
        for id in raw {
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
        if ids.is_empty() {
            return Err(ToolError(format!("'{k}' is empty: give at least one message id")));
        }
        if ids.len() > MAX_IDS {
            return Err(ToolError(format!("Too many ids ({}); at most {MAX_IDS} per call", ids.len())));
        }
        Ok(ids)
    }

    pub(crate) fn limit(&self, default: u32, max: u32) -> R<u32> {
        match self.int("limit")? {
            None => Ok(default),
            Some(n) if n < 1 => Err(ToolError::new("'limit' must be at least 1")),
            Some(n) => Ok(n.min(max as i64) as u32),
        }
    }
}

pub(crate) fn as_int(v: &Value) -> Option<i64> {
    match v {
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().filter(|f| f.fract() == 0.0 && f.abs() < 9e15).map(|f| f as i64)),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

fn parse_role(s: &str) -> R<FolderRole> {
    Ok(match s.trim().to_ascii_lowercase().as_str() {
        "inbox" => FolderRole::Inbox,
        "sent" | "sent items" => FolderRole::Sent,
        "drafts" | "draft" => FolderRole::Drafts,
        "trash" | "deleted" | "deleted items" | "bin" => FolderRole::Trash,
        "junk" | "spam" | "junk email" => FolderRole::Junk,
        "archive" | "archives" => FolderRole::Archive,
        "snoozed" => FolderRole::Snoozed,
        other => {
            return Err(ToolError(format!(
                "Unknown role '{other}'. Use one of: inbox, sent, drafts, trash, junk, archive, snoozed"
            )))
        }
    })
}

fn role_name(r: FolderRole) -> &'static str {
    match r {
        FolderRole::Inbox => "inbox",
        FolderRole::Sent => "sent",
        FolderRole::Drafts => "drafts",
        FolderRole::Trash => "trash",
        FolderRole::Junk => "junk",
        FolderRole::Archive => "archive",
        FolderRole::Snoozed => "snoozed",
    }
}

pub(crate) fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

// ------------------------------------------------------------------------------ server state

/// The database the tools work on. Opened on first use, so a missing database is reported
/// per call (and picked up as soon as OtherLook creates it) instead of being created empty.
pub struct Mail {
    db_path: PathBuf,
    store: Option<Store>,
}

impl Mail {
    pub fn new(db_path: PathBuf) -> Mail {
        Mail { db_path, store: None }
    }

    /// Forgets the open connection; the next call reopens it.
    pub fn reset(&mut self) {
        self.store = None;
    }

    fn store(&mut self) -> R<&Store> {
        if self.store.is_none() {
            if !self.db_path.is_file() {
                return Err(ToolError::new(NOT_SET_UP));
            }
            let store = Store::open(&self.db_path).map_err(|e| {
                eprintln!("otherlook-mcp: opening {}: {e}", self.db_path.display());
                ToolError::from(e)
            })?;
            self.store = Some(store);
        }
        Ok(self.store.as_ref().expect("just opened"))
    }

    /// Runs a tool. `Ok` is the result text; `Err` becomes an `isError` result.
    pub fn call(&mut self, name: &str, args: &Map<String, Value>) -> R<String> {
        let tool = find(name).ok_or_else(|| ToolError(format!("Unknown tool: {name}")))?;
        crate::dav::refuse_attendee_args(name, args)?;
        let a = Args::checked(args, tool)?;
        let s = self.store()?;
        if !otherlook_engine::plus::is_plus(s) {
            return Err(ToolError::new(NEEDS_PLUS));
        }
        if let Some(out) = crate::dav::call(s, name, &a) {
            return out;
        }
        let out = match name {
            "list_accounts" => list_accounts(s),
            "list_folders" => list_folders(s, &a),
            "list_messages" => list_messages(s, &a),
            "search_mail" => search_mail(s, &a),
            "get_message" => get_message(s, &a),
            "get_thread" => get_thread(s, &a),
            "top_senders" => top_senders(s, &a),
            "mark_read" => mark_read(s, &a),
            "flag" => flag(s, &a),
            "move_messages" => move_messages(s, &a),
            "create_folder" => create_folder(s, &a),
            "archive" => archive(s, &a),
            "delete" => delete(s, &a),
            "snooze" => snooze(s, &a),
            "unsnooze" => unsnooze(s, &a),
            "save_draft" => save_draft(s, &a),
            _ => Err(ToolError(format!("Unknown tool: {name}"))),
        }?;
        Ok(out)
    }
}

// ------------------------------------------------------------------------------ helpers

fn summary_json(m: &MessageSummary, folders: Option<&HashMap<i64, Folder>>, with_to: bool) -> Value {
    let mut o = json!({
        "id": m.id,
        "date": text::iso(m.date),
        "from": text::from_display(&m.from_name, &m.from_email),
        "subject": m.subject,
        "snippet": m.snippet,
        "unread": !m.is_read,
        "flagged": m.is_flagged,
        "replied": m.is_answered,
        "has_attachments": m.has_attachments,
        "folder_id": m.folder_id,
    });
    if with_to {
        o["to"] = json!(m.to_display);
    }
    if let Some(f) = folders.and_then(|map| map.get(&m.folder_id)) {
        o["folder"] = json!(f.path);
    }
    if m.is_draft {
        o["draft"] = json!(true);
    }
    o
}

fn folder_map(s: &Store) -> R<HashMap<i64, Folder>> {
    Ok(s.list_folders(None)?.into_iter().map(|f| (f.id, f)).collect())
}

fn account_email(s: &Store, account_id: i64) -> String {
    s.get_account(account_id).map(|a| a.email).unwrap_or_else(|_| format!("account {account_id}"))
}

/// Which folders a list/count works on.
struct Scope {
    folders: Vec<Folder>,
    label: String,
    role: Option<FolderRole>,
}

fn resolve_scope(s: &Store, a: &Args) -> R<Scope> {
    let folder_id = a.int("folder_id")?;
    let account_id = a.int("account_id")?;
    let role = a.text("role")?.map(|r| parse_role(&r)).transpose()?;
    if let Some(fid) = folder_id {
        if role.is_some() {
            return Err(ToolError::new("Give either folder_id or role, not both"));
        }
        let f = s.get_folder(fid)?;
        if account_id.is_some_and(|acc| acc != f.account_id) {
            return Err(ToolError(format!("Folder {fid} belongs to account {}, not account {}", f.account_id, account_id.unwrap_or_default())));
        }
        let label = format!("{} ({})", f.path, account_email(s, f.account_id));
        let role = f.role;
        return Ok(Scope { folders: vec![f], label, role });
    }
    let role = role.unwrap_or(FolderRole::Inbox);
    if let Some(acc) = account_id {
        let account = s.get_account(acc)?;
        let f = s.folder_by_role(acc, role)?.ok_or_else(|| {
            ToolError(format!(
                "Account {acc} ({}) has no {} folder. Use list_folders to pick a folder_id.",
                account.email,
                role_name(role)
            ))
        })?;
        let label = format!("{} ({})", f.path, account.email);
        return Ok(Scope { folders: vec![f], label, role: Some(role) });
    }
    let mut folders = Vec::new();
    for acc in s.list_accounts()? {
        if let Some(f) = s.folder_by_role(acc.id, role)? {
            folders.push(f);
        }
    }
    if folders.is_empty() {
        return Err(ToolError(if s.list_accounts()?.is_empty() {
            NOT_SET_UP.to_string()
        } else {
            format!("No {} folders found yet; OtherLook may still be syncing. Use list_folders to check.", role_name(role))
        }));
    }
    let label = if folders.len() == 1 {
        format!("{} ({})", folders[0].path, account_email(s, folders[0].account_id))
    } else {
        match role {
            FolderRole::Inbox => format!("Unified inbox ({} accounts)", folders.len()),
            r => format!("{} folders of {} accounts", role_name(r), folders.len()),
        }
    };
    Ok(Scope { folders, label, role: Some(role) })
}

fn sort_key_cmp(order: SortOrder) -> impl Fn(&MessageSummary, &MessageSummary) -> Ordering {
    move |x, y| {
        let by_date_desc = || y.date.cmp(&x.date).then(y.id.cmp(&x.id));
        match order {
            SortOrder::DateDesc => by_date_desc(),
            SortOrder::DateAsc => x.date.cmp(&y.date).then(x.id.cmp(&y.id)),
            SortOrder::Sender => {
                let key = |m: &MessageSummary| {
                    let n = m.from_name.trim();
                    if n.is_empty() { m.from_email.to_lowercase() } else { n.to_lowercase() }
                };
                key(x).cmp(&key(y)).then_with(by_date_desc)
            }
            SortOrder::SizeDesc => y.size.cmp(&x.size).then_with(by_date_desc),
        }
    }
}

// ------------------------------------------------------------------------------ read tools

fn list_accounts(s: &Store) -> R<String> {
    let accounts: Vec<Value> = s
        .list_accounts()?
        .into_iter()
        .map(|a| json!({ "id": a.id, "name": a.name, "email": a.email }))
        .collect();
    if accounts.is_empty() {
        return Ok(json!({ "accounts": [], "note": "No accounts are set up in OtherLook yet." }).to_string());
    }
    Ok(json!({ "accounts": accounts }).to_string())
}

fn list_folders(s: &Store, a: &Args) -> R<String> {
    let account_id = a.int("account_id")?;
    if let Some(acc) = account_id {
        s.get_account(acc)?;
    }
    let folders: Vec<Value> = s
        .list_folders(account_id)?
        .into_iter()
        .map(|f| {
            json!({
                "id": f.id,
                "account_id": f.account_id,
                "path": f.path,
                "role": f.role.map(role_name),
                "unread": f.unread,
                "total": f.total,
            })
        })
        .collect();
    Ok(json!({ "folders": folders }).to_string())
}

fn list_messages(s: &Store, a: &Args) -> R<String> {
    let scope = resolve_scope(s, a)?;
    let sort = match a.text("sort")?.as_deref().map(str::to_ascii_lowercase).as_deref() {
        None | Some("newest") => SortOrder::DateDesc,
        Some("oldest") => SortOrder::DateAsc,
        Some("sender") | Some("from") => SortOrder::Sender,
        Some("largest") | Some("size") => SortOrder::SizeDesc,
        Some(other) => return Err(ToolError(format!("Unknown sort '{other}'. Use newest, oldest, sender or largest"))),
    };
    let limit = a.limit(50, 200)?;
    let offset = match a.int("offset")? {
        None => 0,
        Some(n) if n < 0 => return Err(ToolError::new("'offset' must be 0 or more")),
        Some(n) => n.min(u32::MAX as i64 / 2) as u32,
    };
    let unread_only = a.boolean("unread_only")?.unwrap_or(false);
    let flagged_only = a.boolean("flagged_only")?.unwrap_or(false);

    let mut rows: Vec<MessageSummary> = Vec::new();
    let multi = scope.folders.len() > 1;
    for f in &scope.folders {
        // Across folders: take the first offset+limit+1 of each, merge, then page.
        let (off, lim) = if multi { (0, offset + limit + 1) } else { (offset, limit + 1) };
        rows.extend(s.list_messages(&ListQuery {
            folder_id: Some(f.id),
            unified_inbox: false,
            sort,
            unread_only,
            flagged_only,
            offset: off,
            limit: lim,
        })?);
    }
    if multi {
        rows.sort_by(sort_key_cmp(sort));
        rows = rows.into_iter().skip(offset as usize).collect();
    }
    let has_more = rows.len() > limit as usize;
    rows.truncate(limit as usize);

    let folders = if multi { Some(folder_map(s)?) } else { None };
    let with_to = matches!(scope.role, Some(FolderRole::Sent) | Some(FolderRole::Drafts));
    let messages: Vec<Value> = rows.iter().map(|m| summary_json(m, folders.as_ref(), with_to)).collect();
    let mut out = json!({
        "folder": scope.label,
        "offset": offset,
        "count": messages.len(),
        "has_more": has_more,
        "messages": messages,
    });
    if scope.folders.len() == 1 {
        out["folder_id"] = json!(scope.folders[0].id);
    }
    Ok(out.to_string())
}

fn search_mail(s: &Store, a: &Args) -> R<String> {
    let query = a.string("query")?.unwrap_or_default();
    let account_id = a.int("account_id")?;
    let folder_id = a.int("folder_id")?;
    if let Some(acc) = account_id {
        s.get_account(acc)?;
    }
    if let Some(fid) = folder_id {
        s.get_folder(fid)?;
    }
    let from = a.text("from")?;
    let when = |k: &str, end: bool| -> R<Option<i64>> {
        match a.text(k)? {
            None => Ok(None),
            Some(v) => text::parse_when(&v, end).map(Some).ok_or_else(|| {
                ToolError(format!("'{k}' must be an ISO date like 2026-10-01 or a datetime like 2026-10-01T09:00 (got '{v}')"))
            }),
        }
    };
    let since = when("since", false)?;
    let until = when("until", true)?;
    let has_words = query.split_whitespace().any(|w| w.chars().any(char::is_alphanumeric));
    if !has_words && from.is_none() && since.is_none() && until.is_none() {
        return Err(ToolError::new("Give some words in 'query', or a from/since/until filter"));
    }
    let limit = a.limit(25, 200)?;
    let mut rows = s.search(&SearchQuery {
        text: query.clone(),
        account_id,
        folder_id,
        from: from.clone(),
        since,
        until,
        limit: limit + 1,
    })?;
    let has_more = rows.len() > limit as usize;
    rows.truncate(limit as usize);
    let folders = folder_map(s)?;
    let messages: Vec<Value> = rows.iter().map(|m| summary_json(m, Some(&folders), false)).collect();
    Ok(json!({
        "query": query,
        "count": messages.len(),
        "has_more": has_more,
        "messages": messages,
    })
    .to_string())
}

fn get_message(s: &Store, a: &Args) -> R<String> {
    let id = a.req_int("id")?;
    let html = match a.text("format")?.as_deref().map(str::to_ascii_lowercase).as_deref() {
        None | Some("text") | Some("plain") => false,
        Some("html") => true,
        Some(other) => return Err(ToolError(format!("Unknown format '{other}'. Use text or html"))),
    };
    let d = s.get_message(id)?;
    let m = &d.summary;
    let folder = s.get_folder(m.folder_id)?;
    let mut o = json!({
        "id": m.id,
        "account": account_email(s, m.account_id),
        "folder": folder.path,
        "folder_id": m.folder_id,
        "date": text::iso(m.date),
        "from": text::addr_display(&d.from),
        "to": d.to.iter().map(text::addr_display).collect::<Vec<_>>(),
        "subject": m.subject,
        "unread": !m.is_read,
        "flagged": m.is_flagged,
        "replied": m.is_answered,
    });
    if let Some(at) = d.replied_at {
        o["replied_at"] = json!(text::iso(at));
    }
    if !d.cc.is_empty() {
        o["cc"] = json!(d.cc.iter().map(text::addr_display).collect::<Vec<_>>());
    }
    if !d.reply_to.is_empty() && !d.reply_to.iter().all(|r| r.email.eq_ignore_ascii_case(&d.from.email)) {
        o["reply_to"] = json!(d.reply_to.iter().map(text::addr_display).collect::<Vec<_>>());
    }
    if m.is_draft {
        o["draft"] = json!(true);
    }
    let attachments: Vec<Value> = d
        .attachments
        .iter()
        .filter(|at| !(at.inline && at.content_id.is_some()))
        .map(|at| json!({ "name": at.filename, "type": at.mime_type, "size": at.size }))
        .collect();
    o["attachments"] = json!(attachments);
    if let Ok(thread) = s.thread(id) {
        if thread.len() > 1 {
            o["thread_messages"] = json!(thread.len());
        }
    }
    let mut notes: Vec<String> = Vec::new();
    let body_text = || {
        if d.body_text.trim().is_empty() {
            d.body_html.as_deref().map(mime::html_to_text).unwrap_or_default()
        } else {
            d.body_text.clone()
        }
    };
    let (key, body) = match (&d.body_html, html) {
        (Some(h), true) => ("body_html", text::strip_data_uris(h)),
        (None, true) => {
            notes.push("This message has no HTML part; showing plain text.".into());
            ("body_text", body_text())
        }
        (_, false) => ("body_text", body_text()),
    };
    let total = body.chars().count();
    let (body, cut) = text::truncate_chars(&body, BODY_LIMIT);
    if cut {
        notes.push(format!("Body truncated at {BODY_LIMIT} of {total} characters."));
    }
    o[key] = json!(body);
    if !notes.is_empty() {
        o["note"] = json!(notes.join(" "));
    }
    Ok(o.to_string())
}

fn get_thread(s: &Store, a: &Args) -> R<String> {
    let id = a.req_int("id")?;
    let mut rows = s.thread(id)?;
    let total = rows.len();
    if rows.len() > THREAD_LIMIT {
        rows.drain(..rows.len() - THREAD_LIMIT);
    }
    let folders = folder_map(s)?;
    let mut messages = Vec::with_capacity(rows.len());
    for m in &rows {
        let mut o = summary_json(m, Some(&folders), true);
        if let Some(obj) = o.as_object_mut() {
            obj.remove("snippet");
        }
        let d = s.get_message(m.id)?;
        let body = if d.body_text.trim().is_empty() {
            d.body_html.as_deref().map(mime::html_to_text).unwrap_or_default()
        } else {
            d.body_text
        };
        o["excerpt"] = json!(text::excerpt(&body, EXCERPT_LIMIT));
        messages.push(o);
    }
    let mut out = json!({ "count": total, "messages": messages });
    if total > rows.len() {
        out["note"] = json!(format!("Showing the newest {} of {total} messages.", rows.len()));
    }
    Ok(out.to_string())
}

fn top_senders(s: &Store, a: &Args) -> R<String> {
    let scope = resolve_scope(s, a)?;
    let limit = a.limit(20, 100)? as usize;
    struct Sender {
        email: String,
        name: String,
        name_date: i64,
        count: u32,
        unread: u32,
        newest: i64,
    }
    let mut by: HashMap<String, Sender> = HashMap::new();
    let mut scanned = 0usize;
    for f in &scope.folders {
        let rows = s.list_messages(&ListQuery {
            folder_id: Some(f.id),
            unified_inbox: false,
            sort: SortOrder::DateDesc,
            unread_only: false,
            flagged_only: false,
            offset: 0,
            limit: 0,
        })?;
        scanned += rows.len();
        for m in rows {
            let email = m.from_email.trim().to_lowercase();
            let e = by.entry(email.clone()).or_insert_with(|| Sender {
                email: if email.is_empty() { "(no sender)".into() } else { m.from_email.trim().to_string() },
                name: String::new(),
                name_date: i64::MIN,
                count: 0,
                unread: 0,
                newest: i64::MIN,
            });
            e.count += 1;
            if !m.is_read {
                e.unread += 1;
            }
            e.newest = e.newest.max(m.date);
            if !m.from_name.trim().is_empty() && m.date > e.name_date {
                e.name = m.from_name.trim().to_string();
                e.name_date = m.date;
            }
        }
    }
    let mut senders: Vec<Sender> = by.into_values().collect();
    senders.sort_by(|x, y| y.count.cmp(&x.count).then(y.newest.cmp(&x.newest)).then(x.email.cmp(&y.email)));
    let distinct = senders.len();
    senders.truncate(limit);
    let list: Vec<Value> = senders
        .iter()
        .map(|x| {
            json!({
                "email": x.email,
                "name": x.name,
                "count": x.count,
                "unread": x.unread,
                "newest": text::iso(if x.newest == i64::MIN { 0 } else { x.newest }),
            })
        })
        .collect();
    Ok(json!({
        "folder": scope.label,
        "messages_scanned": scanned,
        "distinct_senders": distinct,
        "senders": list,
    })
    .to_string())
}

// ------------------------------------------------------------------------------ write tools

/// Checks every id exists; returns (id, account_id, folder path) in input order.
fn located(s: &Store, ids: &[i64]) -> R<Vec<(i64, i64, String)>> {
    let mut found = Vec::with_capacity(ids.len());
    let mut missing = Vec::new();
    for &id in ids {
        match s.targets(&[id]) {
            Ok(t) if !t.is_empty() => found.push((id, t[0].0, t[0].1.clone())),
            Ok(_) | Err(otherlook_engine::Error::NotFound(_)) => missing.push(id),
            Err(e) => return Err(e.into()),
        }
    }
    match missing.len() {
        0 => Ok(found),
        1 => Err(ToolError(format!("No message with id {}. Nothing was changed.", missing[0]))),
        _ => Err(ToolError(format!(
            "No messages with ids {}. Nothing was changed.",
            missing.iter().map(i64::to_string).collect::<Vec<_>>().join(", ")
        ))),
    }
}

fn mark_read(s: &Store, a: &Args) -> R<String> {
    let ids = a.ids("ids")?;
    let read = a.boolean("read")?.unwrap_or(true);
    located(s, &ids)?;
    ops::mark_read(s, &ids, read)?;
    Ok(format!(
        "Marked {} as {}. {SYNC_NOTE}",
        plural(ids.len(), "message", "messages"),
        if read { "read" } else { "unread" }
    ))
}

fn flag(s: &Store, a: &Args) -> R<String> {
    let ids = a.ids("ids")?;
    let flagged = a.boolean("flagged")?.unwrap_or(true);
    located(s, &ids)?;
    ops::set_flagged(s, &ids, flagged)?;
    Ok(format!(
        "{} {}. {SYNC_NOTE}",
        if flagged { "Flagged" } else { "Cleared the flag on" },
        plural(ids.len(), "message", "messages")
    ))
}

fn move_messages(s: &Store, a: &Args) -> R<String> {
    let ids = a.ids("ids")?;
    let folder_id = a.req_int("folder_id")?;
    let dest = s.get_folder(folder_id)?;
    let locs = located(s, &ids)?;
    // A move to another account uploads the whole message, and this server can't fetch
    // the rest of one sync only partly downloaded.
    let cross: Vec<i64> = locs.iter().filter(|(_, acc, _)| *acc != dest.account_id).map(|(id, _, _)| *id).collect();
    let mut partial = Vec::new();
    for &id in &cross {
        if s.full_raw(id)?.is_none() {
            partial.push(id.to_string());
        }
    }
    if !partial.is_empty() {
        return Err(ToolError(format!(
            "Message{} {} {} only partly downloaded, so {} can't move to another account from here. Open {} in OtherLook (or choose Download the full message) and try again. Nothing was changed.",
            if partial.len() == 1 { "" } else { "s" },
            partial.join(", "),
            if partial.len() == 1 { "is" } else { "are" },
            if partial.len() == 1 { "it" } else { "they" },
            if partial.len() == 1 { "it" } else { "them" },
        )));
    }
    let already = locs.iter().filter(|(_, acc, path)| *acc == dest.account_id && *path == dest.path).count();
    ops::move_messages(s, &ids, folder_id)?;
    let moved = ids.len() - already;
    let mut msg = format!("Moved {} to {} ({}).", plural(moved, "message", "messages"), dest.path, account_email(s, dest.account_id));
    if already > 0 {
        msg.push_str(&format!(" {} already there.", plural(already, "message was", "messages were")));
    }
    if !cross.is_empty() {
        msg.push_str(&format!(
            " {} came from another account: OtherLook uploads {} there, then deletes the original{} once the upload has landed.",
            plural(cross.len(), "message", "messages"),
            if cross.len() == 1 { "it" } else { "them" },
            if cross.len() == 1 { "" } else { "s" },
        ));
    }
    Ok(format!("{msg} {SYNC_NOTE}"))
}

fn create_folder(s: &Store, a: &Args) -> R<String> {
    let account_id = a.req_int("account_id")?;
    let name = a.string("name")?.unwrap_or_default();
    let parent = a.int("parent_folder_id")?;
    let f = ops::create_folder(s, account_id, parent, &name)?;
    Ok(json!({
        "id": f.id,
        "account_id": f.account_id,
        "path": f.path,
        "note": format!(
            "Created folder {} in {}. OtherLook creates it on the mail server at its next sync (queued until it next runs if it is closed).",
            f.path,
            account_email(s, account_id)
        ),
    })
    .to_string())
}

fn archive(s: &Store, a: &Args) -> R<String> {
    let ids = a.ids("ids")?;
    let locs = located(s, &ids)?;
    ops::archive_messages(s, &ids)?;
    let mut accounts: Vec<i64> = locs.iter().map(|l| l.1).collect();
    accounts.dedup();
    let mut dests: Vec<String> = Vec::new();
    for acc in accounts {
        if let Some(f) = s.folder_by_role(acc, FolderRole::Archive)? {
            let d = format!("{} ({})", f.path, account_email(s, acc));
            if !dests.contains(&d) {
                dests.push(d);
            }
        }
    }
    Ok(format!("Archived {} to {}. {SYNC_NOTE}", plural(ids.len(), "message", "messages"), dests.join(", ")))
}

fn snooze(s: &Store, a: &Args) -> R<String> {
    let ids = a.ids("ids")?;
    let raw = a.text("until")?.unwrap_or_default();
    let until = text::parse_when(&raw, false).ok_or_else(|| {
        ToolError(format!(
            "'until' must be a datetime like 2026-11-05T08:00 (local time unless an offset is given); got '{raw}'"
        ))
    })?;
    located(s, &ids)?;
    otherlook_engine::snooze::snooze_messages(s, &ids, until, chrono::Utc::now().timestamp())?;
    let mut dests: Vec<String> = Vec::new();
    for id in &ids {
        let m = s.get_message(*id)?.summary;
        let f = s.get_folder(m.folder_id)?;
        let d = format!("{} ({})", f.path, account_email(s, f.account_id));
        if !dests.contains(&d) {
            dests.push(d);
        }
    }
    Ok(format!(
        "Snoozed {} until {}: in {} until then, back in the Inbox unread at that time. {SYNC_NOTE}",
        plural(ids.len(), "message", "messages"),
        text::iso(until).unwrap_or_else(|| raw.clone()),
        dests.join(", ")
    ))
}

fn unsnooze(s: &Store, a: &Args) -> R<String> {
    let ids = a.ids("ids")?;
    let locs = located(s, &ids)?;
    let snoozed = locs
        .iter()
        .filter(|(_, acc, path)| {
            s.folder_by_path(*acc, path).ok().flatten().is_some_and(|f| f.role == Some(FolderRole::Snoozed))
        })
        .count();
    otherlook_engine::snooze::unsnooze_messages(s, &ids)?;
    if snoozed == 0 {
        return Ok(if ids.len() == 1 {
            "That message isn't snoozed; nothing was moved.".to_string()
        } else {
            "None of those messages are snoozed; nothing was moved.".to_string()
        });
    }
    Ok(format!("Brought {} back to the Inbox. {SYNC_NOTE}", plural(snoozed, "message", "messages")))
}

fn delete(s: &Store, a: &Args) -> R<String> {
    let ids = a.ids("ids")?;
    let locs = located(s, &ids)?;
    // Work out which go to Trash and which are removed for good, as ops will decide.
    let mut trash_of: HashMap<i64, Option<Folder>> = HashMap::new();
    let mut to_trash = 0usize;
    for (_, acc, path) in &locs {
        if !trash_of.contains_key(acc) {
            trash_of.insert(*acc, s.folder_by_role(*acc, FolderRole::Trash)?);
        }
        let in_trash = match &trash_of[acc] {
            None => true,
            Some(t) => {
                t.path == *path
                    || s.folder_by_path(*acc, path)?.is_some_and(|f| f.role == Some(FolderRole::Trash))
            }
        };
        if !in_trash {
            to_trash += 1;
        }
    }
    let n = ops::delete_messages(s, &ids)?;
    let permanent = n.saturating_sub(to_trash);
    let mut parts = Vec::new();
    if to_trash > 0 {
        parts.push(format!("Moved {} to Deleted Items / Trash.", plural(to_trash, "message", "messages")));
    }
    if permanent > 0 {
        parts.push(format!(
            "Permanently deleted {} that {} already in Trash.",
            plural(permanent, "message", "messages"),
            if permanent == 1 { "was" } else { "were" }
        ));
    }
    Ok(format!("{} {SYNC_NOTE}", parts.join(" ")))
}

fn save_draft(s: &Store, a: &Args) -> R<String> {
    let body = a.string("body")?.unwrap_or_default();
    let reply_to_id = a.int("reply_to_id")?;
    let reply_all = a.boolean("reply_all")?.unwrap_or(false);
    let original = reply_to_id.map(|id| s.get_message(id)).transpose()?;
    let account_id = match (a.int("account_id")?, &original) {
        (Some(acc), _) => acc,
        (None, Some(o)) => o.summary.account_id,
        (None, None) => {
            return Err(ToolError::new("Missing 'account_id' (from list_accounts); it is only optional with reply_to_id"))
        }
    };
    let account = s.get_account(account_id)?;
    let from = Address {
        name: Some(account.display_name.trim().to_string()).filter(|n| !n.is_empty()),
        email: account.email.clone(),
    };
    let mut to = text::parse_address_list(&a.strings("to")?).map_err(ToolError)?;
    let mut cc = text::parse_address_list(&a.strings("cc")?).map_err(ToolError)?;
    let bcc = text::parse_address_list(&a.strings("bcc")?).map_err(ToolError)?;
    let mut subject = a.text("subject")?.unwrap_or_default();

    let (mut body_html, mut body_text) = if text::looks_like_html(&body) {
        // Model-written HTML goes through the same sanitiser as incoming mail, so a
        // prompt-injected draft can't carry scripts or live remote URLs.
        let (clean, _) = mime::sanitise_html(&body);
        let text = mime::html_to_text(&clean);
        (clean, text)
    } else {
        (text::text_to_html(&body), body.replace("\r\n", "\n"))
    };

    let mut in_reply_to = None;
    let mut references = Vec::new();
    if let Some(o) = &original {
        let own = |e: &str| e.eq_ignore_ascii_case(&account.email);
        // Replying to our own sent mail goes back to its recipients.
        let reply_addrs: Vec<Address> = if own(&o.from.email) && !o.to.is_empty() {
            o.to.clone()
        } else if !o.reply_to.is_empty() {
            o.reply_to.clone()
        } else {
            vec![o.from.clone()]
        };
        if to.is_empty() {
            to = reply_addrs;
            if reply_all && cc.is_empty() {
                let taken = |e: &str, list: &[Address]| list.iter().any(|x| x.email.eq_ignore_ascii_case(e));
                for x in o.to.iter().chain(&o.cc) {
                    if !own(&x.email) && !taken(&x.email, &to) && !taken(&x.email, &cc) {
                        cc.push(x.clone());
                    }
                }
            }
        }
        if subject.is_empty() {
            subject = text::reply_subject(&o.summary.subject);
        }
        in_reply_to = o.message_id.clone();
        references = o.references.clone();

        // Outlook-style quote of the original below the new text.
        let names = |l: &[Address]| l.iter().map(text::addr_display).collect::<Vec<_>>().join("; ");
        let from_line = text::addr_display(&o.from);
        let sent_line = text::long_date(o.summary.date);
        let to_line = names(&o.to);
        let cc_line = names(&o.cc);
        let mut head_html = format!(
            "<b>From:</b> {}<br>\n<b>Sent:</b> {}<br>\n<b>To:</b> {}<br>\n",
            text::escape_html(&from_line),
            text::escape_html(&sent_line),
            text::escape_html(&to_line)
        );
        let mut head_text = format!("From: {from_line}\nSent: {sent_line}\nTo: {to_line}\n");
        if !cc_line.is_empty() {
            head_html.push_str(&format!("<b>Cc:</b> {}<br>\n", text::escape_html(&cc_line)));
            head_text.push_str(&format!("Cc: {cc_line}\n"));
        }
        head_html.push_str(&format!("<b>Subject:</b> {}", text::escape_html(&o.summary.subject)));
        head_text.push_str(&format!("Subject: {}\n", o.summary.subject));
        let original_text = if o.body_text.trim().is_empty() {
            o.body_html.as_deref().map(mime::html_to_text).unwrap_or_default()
        } else {
            o.body_text.clone()
        };
        let original_html = match &o.body_html {
            // Quoted as stored; building the message puts blocked remote images back.
            Some(h) => h.clone(),
            None => text::text_to_html(&original_text),
        };
        body_html = format!(
            "{body_html}\n<br>\n<hr style=\"display:inline-block;width:98%\" tabindex=\"-1\">\n<div id=\"divRplyFwdMsg\" dir=\"ltr\">{head_html}</div>\n<br>\n<div>{original_html}</div>"
        );
        body_text = format!(
            "{}\n\n________________________________\n{head_text}\n{}",
            body_text.trim_end(),
            original_text.replace("\r\n", "\n")
        );
    } else {
        if to.is_empty() {
            return Err(ToolError::new("'to' is required for a new message (it is optional only with reply_to_id)"));
        }
        if subject.is_empty() {
            return Err(ToolError::new("'subject' is required for a new message (it defaults only for a reply)"));
        }
    }

    let draft = Draft {
        account_id,
        to: to.clone(),
        cc: cc.clone(),
        bcc,
        subject: subject.clone(),
        body_html,
        body_text,
        in_reply_to,
        references,
        ..Draft::default()
    };
    // A draft keeps its Bcc (it is never sent from these bytes).
    let raw = mime::build_draft(&draft, &from, &[])?;
    ops::queue_draft(s, account_id, raw)?;
    let names = |l: &[Address]| l.iter().map(text::addr_display).collect::<Vec<_>>().join(", ");
    let mut details = format!("To: {}", names(&to));
    if !cc.is_empty() {
        details.push_str(&format!("; Cc: {}", names(&cc)));
    }
    details.push_str(&format!("; Subject: {subject}"));
    Ok(format!(
        "Draft saved to Drafts for {}; it appears once OtherLook syncs. It has not been sent: {} must review and send it from OtherLook. ({details})",
        account.email,
        reviewer(&account.display_name)
    ))
}

/// Who reviews a draft, for result texts: the account's display name when it has one.
fn reviewer(display_name: &str) -> String {
    match display_name.trim() {
        "" => "the user".to_string(),
        name => name.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drafts_are_left_for_the_account_holder_or_the_user() {
        assert_eq!(reviewer("  Sam Sample "), "Sam Sample");
        assert_eq!(reviewer(""), "the user");
        assert_eq!(reviewer("   "), "the user");
    }

    #[test]
    fn every_tool_has_a_valid_schema() {
        for t in all_tools() {
            let s = (t.schema)();
            assert_eq!(s["type"], "object", "{}", t.name);
            assert!(s["properties"].is_object(), "{}", t.name);
            for r in s["required"].as_array().into_iter().flatten() {
                assert!(s["properties"].get(r.as_str().unwrap()).is_some(), "{} requires unknown {r}", t.name);
            }
            assert!(t.description.len() < 450, "{} description too long", t.name);
        }
    }

    #[test]
    fn not_found_errors_read_well() {
        let e: ToolError = otherlook_engine::Error::NotFound("message 42".into()).into();
        assert_eq!(e.0, "No message with id 42");
        let e: ToolError = otherlook_engine::Error::NotFound("folder 7".into()).into();
        assert_eq!(e.0, "No folder with id 7");
    }
}
