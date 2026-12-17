//! SQLite store: accounts, folders, messages (with an FTS5 index), the action queue and
//! user settings.
//!
//! One `Store` wraps one connection. The app and the MCP server each open their own `Store`
//! on the same file; WAL mode plus a 5 s busy timeout lets them read and write side by side.
//!
//! Transactions: [`Store::transaction`] runs a closure inside `BEGIN IMMEDIATE` and commits it,
//! or rolls back on error or panic. It nests: called while a transaction is already open it just
//! runs the closure inside the outer one. Store methods that write more than one row use it, so
//! the local-first operations in [`crate::ops`] can wrap several of them into one atomic unit
//! while still taking `&Store`.

mod actions;
mod bulk;
pub(crate) mod dav;
mod meeting_mail;
mod messages;
mod schedule;
pub mod settings_sync;
#[cfg(test)]
pub(crate) mod tests;

pub use actions::SECRETS_SCOPE_KEY;
pub use bulk::{BulkScope, SenderCount};
pub(crate) use meeting_mail::{MeetingMailRow, MeetingMailStatus, NewMeetingMail};
pub(crate) use messages::Location;
pub(crate) use schedule::{NewOutbox, OutboxRow, OutboxStage};

use std::path::Path;
use std::time::Duration;

use rusqlite::{params, Connection, OptionalExtension, Row};

use crate::model::*;
use crate::{Error, Result};

/// Schema migrations; `PRAGMA user_version` records how many have been applied.
///
/// Snooze and send later (`schema_7_snooze.sql`) and on-demand bodies (`schema_8.sql`) were
/// each written as version 7 on their own branches; see [`Store::migrate`] for a database
/// made by a build of the second branch alone.
const MIGRATIONS: &[&str] = &[
    include_str!("schema.sql"),
    include_str!("schema_2.sql"),
    include_str!("schema_3.sql"),
    include_str!("schema_4.sql"),
    include_str!("schema_5.sql"),
    include_str!("schema_6.sql"),
    include_str!("schema_7_snooze.sql"),
    include_str!("schema_8.sql"),
    include_str!("schema_9.sql"),
    include_str!("schema_10.sql"),
    include_str!("schema_11.sql"),
    include_str!("schema_12.sql"),
    include_str!("schema_13.sql"),
    include_str!("schema_14.sql"),
    include_str!("schema_15.sql"),
    include_str!("schema_16.sql"),
    include_str!("schema_17.sql"),
];

/// The most a signature or template may hold (its text, HTML and design, in bytes). Settings sync refuses an
/// item over 64 KiB once wrapped, and one refusal stops the whole push.
pub const MAX_SIGNATURE_BYTES: usize = 56 * 1024;

pub struct Store {
    pub(crate) conn: Connection,
    /// Where local Nextcloud edits announce themselves (`DavEvent::CollectionsChanged`);
    /// set by the engine, absent in other processes (the MCP server).
    pub(crate) dav_events: Option<tokio::sync::broadcast::Sender<crate::dav_model::DavEvent>>,
    /// Poked when something settings sync carries changes (see [`Store::settings_changed`]);
    /// set by the engine, absent in other processes (the MCP server).
    pub(crate) settings_notify: Option<std::sync::Arc<tokio::sync::Notify>>,
    /// Set while a sync pass writes what it pulled, so those writes don't poke the loop.
    pub(crate) settings_quiet: std::cell::Cell<bool>,
}

/// Rolls back an open transaction unless it was committed (covers `?` and panics).
struct TxGuard<'a> {
    conn: &'a Connection,
    done: bool,
}

impl Drop for TxGuard<'_> {
    fn drop(&mut self) {
        if !self.done {
            let _ = self.conn.execute_batch("ROLLBACK");
        }
    }
}

impl Store {
    /// Opens (creating if needed) the database file, its parent folder, and migrates it.
    pub fn open(path: &Path) -> Result<Store> {
        if let Some(dir) = path.parent() {
            if !dir.as_os_str().is_empty() {
                std::fs::create_dir_all(dir)?;
            }
        }
        let conn = Connection::open(path)?;
        conn.busy_timeout(Duration::from_millis(5000))?;
        let _mode: String = conn.query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0))?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        Self::init(conn)
    }

    /// A private in-memory database (tests, previews).
    pub fn open_in_memory() -> Result<Store> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(conn: Connection) -> Result<Store> {
        conn.pragma_update(None, "foreign_keys", "ON")?;
        let store = Store { conn, dav_events: None, settings_notify: None, settings_quiet: std::cell::Cell::new(false) };
        store.migrate()?;
        Ok(store)
    }

    fn migrate(&self) -> Result<()> {
        self.transaction(|s| {
            let mut version: i64 = s.conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
            if version == 7 && !s.has_table("snoozes")? && s.has_column("message_raw", "partial")? {
                // Version 7 here is on-demand bodies (now version 8) from a build without
                // snooze: add snooze's tables and carry on from version 8.
                s.conn.execute_batch(MIGRATIONS[6])?;
                s.conn.pragma_update(None, "user_version", 8)?;
                version = 8;
            }
            for (i, sql) in MIGRATIONS.iter().enumerate().skip(version.max(0) as usize) {
                s.conn.execute_batch(sql)?;
                s.conn.pragma_update(None, "user_version", (i + 1) as i64)?;
            }
            s.ensure_columns()
        })
    }

    fn has_table(&self, name: &str) -> Result<bool> {
        let n: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
            [name],
            |r| r.get(0),
        )?;
        Ok(n > 0)
    }

    fn has_column(&self, table: &str, column: &str) -> Result<bool> {
        let n: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM pragma_table_info(?1) WHERE name = ?2",
            [table, column],
            |r| r.get(0),
        )?;
        Ok(n > 0)
    }

    /// Columns added outside the numbered migrations, each only if it's missing, so they
    /// don't take a version number another branch may also want. `accounts.auth`: the
    /// account's [`AuthMethod`] as JSON, NULL for a password.
    fn ensure_columns(&self) -> Result<()> {
        if !self.has_column("accounts", "auth")? {
            self.conn.execute_batch("ALTER TABLE accounts ADD COLUMN auth TEXT")?;
        }
        Ok(())
    }

    /// Runs `f` atomically (`BEGIN IMMEDIATE` ... `COMMIT`). Nested calls join the outer
    /// transaction. Any error (or panic) rolls the whole outer transaction back.
    pub fn transaction<T>(&self, f: impl FnOnce(&Store) -> Result<T>) -> Result<T> {
        if !self.conn.is_autocommit() {
            return f(self);
        }
        self.conn.execute_batch("BEGIN IMMEDIATE")?;
        let mut guard = TxGuard { conn: &self.conn, done: false };
        let value = f(self)?;
        self.conn.execute_batch("COMMIT")?;
        guard.done = true;
        Ok(value)
    }

    /// SQLite's `data_version`: moves on when another connection (the MCP server) commits,
    /// never for this connection's own writes.
    pub fn data_version(&self) -> Result<i64> {
        Ok(self.conn.query_row("PRAGMA data_version", [], |r| r.get(0))?)
    }

    // ---------------------------------------------------------------- accounts

    pub fn insert_account(&self, input: &AccountInput) -> Result<Account> {
        let id = self.transaction(|s| {
            let sort_order: i64 = s.conn.query_row(
                "SELECT COALESCE(MAX(sort_order) + 1, 0) FROM accounts",
                [],
                |r| r.get(0),
            )?;
            s.conn.execute(
                "INSERT INTO accounts (name, email, display_name, username, imap_host, imap_port,
                    imap_security, smtp_host, smtp_port, smtp_security, accept_invalid_certs,
                    color, sort_order, smtp_auth, smtp_username)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
                params![
                    input.name,
                    input.email,
                    input.display_name,
                    input.username,
                    input.imap_host,
                    input.imap_port,
                    security_to_str(input.imap_security),
                    input.smtp_host,
                    input.smtp_port,
                    security_to_str(input.smtp_security),
                    input.accept_invalid_certs,
                    input.color,
                    sort_order,
                    smtp_auth_to_str(input.smtp_auth),
                    smtp_username_for(input.smtp_auth, &input.smtp_username),
                ],
            )?;
            Ok(s.conn.last_insert_rowid())
        })?;
        self.settings_changed();
        self.get_account(id)
    }

    pub fn list_accounts(&self) -> Result<Vec<Account>> {
        let mut stmt = self
            .conn
            .prepare(&format!("SELECT {ACCOUNT_COLS} FROM accounts ORDER BY sort_order, id"))?;
        let rows = stmt.query_map([], account_from_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Put accounts in the given order: each id's position becomes its `sort_order`. Accounts
    /// not listed keep their relative order after the listed ones; unknown ids and repeats are
    /// ignored.
    pub fn reorder_accounts(&self, ids: &[i64]) -> Result<()> {
        self.transaction(|s| {
            let mut order: Vec<i64> = Vec::new();
            let existing: Vec<i64> = s.list_accounts()?.into_iter().map(|a| a.id).collect();
            for id in ids {
                if existing.contains(id) && !order.contains(id) {
                    order.push(*id);
                }
            }
            let rest: Vec<i64> = existing.iter().copied().filter(|id| !order.contains(id)).collect();
            order.extend(rest);
            for (pos, id) in order.iter().enumerate() {
                s.conn.execute("UPDATE accounts SET sort_order = ?1 WHERE id = ?2", params![pos as i64, id])?;
            }
            Ok(())
        })?;
        self.settings_changed();
        Ok(())
    }

    pub fn get_account(&self, id: i64) -> Result<Account> {
        self.conn
            .query_row(
                &format!("SELECT {ACCOUNT_COLS} FROM accounts WHERE id = ?1"),
                [id],
                account_from_row,
            )
            .optional()?
            .ok_or_else(|| Error::NotFound(format!("account {id}")))
    }

    /// Sets how the account signs in (see [`AuthMethod`]). Only the method is stored here,
    /// never a password or token.
    pub fn set_account_auth(&self, id: i64, auth: &AuthMethod) -> Result<()> {
        let json = match auth {
            AuthMethod::Password => None,
            other => Some(serde_json::to_string(other)?),
        };
        let n = self.conn.execute("UPDATE accounts SET auth = ?2 WHERE id = ?1", params![id, json])?;
        if n == 0 {
            return Err(Error::NotFound(format!("account {id}")));
        }
        self.settings_changed();
        Ok(())
    }

    /// Replaces the account's outgoing server settings, and nothing else: the incoming
    /// server, the sign-in method and the mail stay as they are. The outgoing password (if
    /// any) is the caller's to keep in the keychain.
    pub fn set_account_outgoing(&self, id: i64, out: &OutgoingInput) -> Result<Account> {
        let n = self.conn.execute(
            "UPDATE accounts SET smtp_host = ?2, smtp_port = ?3, smtp_security = ?4, smtp_auth = ?5,
                smtp_username = ?6
             WHERE id = ?1",
            params![
                id,
                out.smtp_host.trim(),
                out.smtp_port,
                security_to_str(out.smtp_security),
                smtp_auth_to_str(out.smtp_auth),
                smtp_username_for(out.smtp_auth, &out.smtp_username),
            ],
        )?;
        if n == 0 {
            return Err(Error::NotFound(format!("account {id}")));
        }
        self.settings_changed();
        self.get_account(id)
    }

    /// Deletes the account with its folders, messages, rules, signatures and queued actions.
    pub fn delete_account(&self, id: i64) -> Result<()> {
        self.transaction(|s| {
            let n = s.conn.execute("DELETE FROM accounts WHERE id = ?1", [id])?;
            if n == 0 {
                return Err(Error::NotFound(format!("account {id}")));
            }
            s.conn.execute(
                "DELETE FROM actions WHERE json_extract(payload, '$.accountId') = ?1",
                [id],
            )?;
            Ok(())
        })?;
        self.settings_changed();
        Ok(())
    }

    // ----------------------------------------------------------------- folders

    /// Inserts or updates a folder by `(account_id, path)` and returns its id. A `None` role
    /// keeps whatever role the folder already has.
    pub fn upsert_folder(
        &self,
        account_id: i64,
        path: &str,
        name: &str,
        delimiter: Option<&str>,
        role: Option<FolderRole>,
    ) -> Result<i64> {
        Ok(self.conn.query_row(
            "INSERT INTO folders (account_id, path, name, delimiter, role)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT (account_id, path) DO UPDATE SET
                name = excluded.name,
                delimiter = excluded.delimiter,
                role = COALESCE(excluded.role, folders.role)
             RETURNING id",
            params![account_id, path, name, delimiter, role.map(role_to_str)],
            |r| r.get(0),
        )?)
    }

    /// Folders of one account (or all), with unread and total counts. Ordered by account,
    /// then well-known folders (Inbox, Drafts, Sent, Archive, Junk, Trash), then path.
    pub fn list_folders(&self, account_id: Option<i64>) -> Result<Vec<Folder>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {FOLDER_COLS} FROM folders f
             LEFT JOIN accounts a ON a.id = f.account_id
             WHERE ?1 IS NULL OR f.account_id = ?1
             ORDER BY a.sort_order, f.account_id,
                CASE f.role WHEN 'inbox' THEN 0 WHEN 'drafts' THEN 1 WHEN 'sent' THEN 2
                    WHEN 'archive' THEN 3 WHEN 'snoozed' THEN 4 WHEN 'junk' THEN 5 WHEN 'trash' THEN 6
                    ELSE 7 END,
                lower(f.path)"
        ))?;
        let rows = stmt.query_map([account_id], folder_from_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn get_folder(&self, id: i64) -> Result<Folder> {
        self.conn
            .query_row(
                &format!("SELECT {FOLDER_COLS} FROM folders f WHERE f.id = ?1"),
                [id],
                folder_from_row,
            )
            .optional()?
            .ok_or_else(|| Error::NotFound(format!("folder {id}")))
    }

    /// Marks a folder as holding copies of mail from the other folders (`Some("all")` for
    /// SPECIAL-USE `\All`, `Some("flagged")` for `\Flagged`), or as an ordinary one (`None`).
    /// An aggregate folder isn't downloaded unless the user asks ([`Store::set_folder_download`]).
    pub fn set_folder_aggregate(&self, id: i64, aggregate: Option<&str>) -> Result<()> {
        let n = self.conn.execute("UPDATE folders SET aggregate = ?2 WHERE id = ?1", params![id, aggregate])?;
        if n == 0 {
            return Err(Error::NotFound(format!("folder {id}")));
        }
        Ok(())
    }

    /// The user's choice to download a folder's messages (`Some(true)`), not to
    /// (`Some(false)`), or the default (`None`: every folder but an aggregate one).
    pub fn set_folder_download(&self, id: i64, download: Option<bool>) -> Result<()> {
        let n = self.conn.execute("UPDATE folders SET download = ?2 WHERE id = ?1", params![id, download])?;
        if n == 0 {
            return Err(Error::NotFound(format!("folder {id}")));
        }
        Ok(())
    }

    /// Forgets a folder's local messages and sync state, so it syncs from scratch if it's
    /// downloaded again (a folder the user stopped downloading). Returns how many went.
    pub fn forget_folder_messages(&self, id: i64) -> Result<usize> {
        self.transaction(|s| {
            let n = s.clear_folder(id)?;
            s.set_folder_sync_state(id, &FolderSyncState::default())?;
            Ok(n)
        })
    }

    /// Sets (or with `None` clears) a folder's role. [`Store::upsert_folder`] can't clear one.
    pub fn set_folder_role(&self, id: i64, role: Option<FolderRole>) -> Result<()> {
        let n = self.conn.execute("UPDATE folders SET role = ?2 WHERE id = ?1", params![id, role.map(role_to_str)])?;
        if n == 0 {
            return Err(Error::NotFound(format!("folder {id}")));
        }
        Ok(())
    }

    /// The account's folder with `role`. Sync keeps one folder per role; should two ever
    /// have it, the older one (lowest id) is returned, every time.
    pub fn folder_by_role(&self, account_id: i64, role: FolderRole) -> Result<Option<Folder>> {
        Ok(self
            .conn
            .query_row(
                &format!(
                    "SELECT {FOLDER_COLS} FROM folders f
                     WHERE f.account_id = ?1 AND f.role = ?2 ORDER BY f.id LIMIT 1"
                ),
                params![account_id, role_to_str(role)],
                folder_from_row,
            )
            .optional()?)
    }

    pub fn folder_by_path(&self, account_id: i64, path: &str) -> Result<Option<Folder>> {
        Ok(self
            .conn
            .query_row(
                &format!("SELECT {FOLDER_COLS} FROM folders f WHERE f.account_id = ?1 AND f.path = ?2"),
                params![account_id, path],
                folder_from_row,
            )
            .optional()?)
    }

    /// Deletes a folder and its local messages.
    pub fn delete_folder(&self, id: i64) -> Result<()> {
        let n = self.conn.execute("DELETE FROM folders WHERE id = ?1", [id])?;
        if n == 0 {
            return Err(Error::NotFound(format!("folder {id}")));
        }
        Ok(())
    }

    /// After a server RENAME: moves the folder at `old_path` and every folder below it to
    /// `new_path`, and gives the folder itself the display name `new_name` (subfolders keep
    /// theirs). Messages stay with their folders. Stale rows already at a target path are
    /// dropped first (the server had no folder there, or the rename would have failed).
    /// Returns the ids of the folders moved.
    pub fn rename_folder_tree(
        &self,
        account_id: i64,
        old_path: &str,
        new_path: &str,
        delimiter: Option<&str>,
        new_name: &str,
    ) -> Result<Vec<i64>> {
        self.transaction(|s| {
            let moves: Vec<(i64, String)> = s
                .list_folders(Some(account_id))?
                .into_iter()
                .filter(|f| crate::folders::in_tree(&f.path, old_path, delimiter))
                .map(|f| (f.id, format!("{new_path}{}", &f.path[old_path.len()..])))
                .collect();
            if moves.is_empty() {
                return Err(Error::NotFound(format!("folder {old_path}")));
            }
            for (_, to) in &moves {
                s.conn.execute(
                    "DELETE FROM folders WHERE account_id = ?1 AND path = ?2",
                    params![account_id, to],
                )?;
            }
            for (id, to) in &moves {
                s.conn.execute("UPDATE folders SET path = ?2 WHERE id = ?1", params![id, to])?;
            }
            s.conn.execute(
                "UPDATE folders SET name = ?3 WHERE account_id = ?1 AND path = ?2",
                params![account_id, new_path, new_name],
            )?;
            Ok(moves.into_iter().map(|(id, _)| id).collect())
        })
    }

    pub fn folder_sync_state(&self, id: i64) -> Result<FolderSyncState> {
        self.conn
            .query_row(
                "SELECT uidvalidity, uidnext, last_sync FROM folders WHERE id = ?1",
                [id],
                |r| {
                    Ok(FolderSyncState {
                        uidvalidity: r.get(0)?,
                        uidnext: r.get(1)?,
                        last_sync: r.get(2)?,
                    })
                },
            )
            .optional()?
            .ok_or_else(|| Error::NotFound(format!("folder {id}")))
    }

    /// The HIGHESTMODSEQ the folder's flags were last synced up to (CONDSTORE), if known.
    pub fn folder_modseq(&self, id: i64) -> Result<Option<u64>> {
        let v: Option<i64> = self
            .conn
            .query_row("SELECT highestmodseq FROM folders WHERE id = ?1", [id], |r| r.get(0))
            .optional()?
            .ok_or_else(|| Error::NotFound(format!("folder {id}")))?;
        Ok(v.and_then(|v| u64::try_from(v).ok()))
    }

    /// Records (or with `None` forgets) the HIGHESTMODSEQ the folder's flags are synced to.
    pub fn set_folder_modseq(&self, id: i64, modseq: Option<u64>) -> Result<()> {
        let v: Option<i64> = modseq.and_then(|m| i64::try_from(m).ok());
        let n = self.conn.execute("UPDATE folders SET highestmodseq = ?2 WHERE id = ?1", params![id, v])?;
        if n == 0 {
            return Err(Error::NotFound(format!("folder {id}")));
        }
        Ok(())
    }

    pub fn set_folder_sync_state(&self, id: i64, state: &FolderSyncState) -> Result<()> {
        let n = self.conn.execute(
            "UPDATE folders SET uidvalidity = ?2, uidnext = ?3, last_sync = ?4 WHERE id = ?1",
            params![id, state.uidvalidity, state.uidnext, state.last_sync],
        )?;
        if n == 0 {
            return Err(Error::NotFound(format!("folder {id}")));
        }
        Ok(())
    }
}

// --------------------------------------------------------------------- helpers

const ACCOUNT_COLS: &str = "id, name, email, display_name, username, imap_host, imap_port,
    imap_security, smtp_host, smtp_port, smtp_security, accept_invalid_certs, color, sort_order, auth,
    smtp_auth, smtp_username";

fn account_from_row(r: &Row) -> rusqlite::Result<Account> {
    Ok(Account {
        id: r.get(0)?,
        name: r.get(1)?,
        email: r.get(2)?,
        display_name: r.get(3)?,
        username: r.get(4)?,
        imap_host: r.get(5)?,
        imap_port: r.get(6)?,
        imap_security: security_from_str(&r.get::<_, String>(7)?),
        smtp_host: r.get(8)?,
        smtp_port: r.get(9)?,
        smtp_security: security_from_str(&r.get::<_, String>(10)?),
        accept_invalid_certs: r.get(11)?,
        color: r.get(12)?,
        sort_order: r.get(13)?,
        // Unreadable JSON (from a newer version, say) reads as a password. That fails to sign
        // in visibly (no password is saved for it) rather than hiding the account; the
        // refresh token is in a separate keychain entry, so it's never sent as a password.
        auth: r
            .get::<_, Option<String>>(14)?
            .and_then(|j| serde_json::from_str(&j).ok())
            .unwrap_or_default(),
        smtp_auth: smtp_auth_from_str(&r.get::<_, String>(15)?),
        smtp_username: r.get(16)?,
    })
}

const FOLDER_COLS: &str = "f.id, f.account_id, f.path, f.name, f.delimiter, f.role,
    (SELECT COUNT(*) FROM messages m WHERE m.folder_id = f.id AND m.is_read = 0),
    (SELECT COUNT(*) FROM messages m WHERE m.folder_id = f.id),
    f.aggregate IS NOT NULL, COALESCE(f.download, f.aggregate IS NULL) = 0";

fn folder_from_row(r: &Row) -> rusqlite::Result<Folder> {
    Ok(Folder {
        id: r.get(0)?,
        account_id: r.get(1)?,
        path: r.get(2)?,
        name: r.get(3)?,
        delimiter: r.get(4)?,
        role: r.get::<_, Option<String>>(5)?.as_deref().and_then(role_from_str),
        unread: r.get(6)?,
        total: r.get(7)?,
        aggregate: r.get(8)?,
        not_downloaded: r.get(9)?,
    })
}

pub(crate) fn role_to_str(role: FolderRole) -> &'static str {
    match role {
        FolderRole::Inbox => "inbox",
        FolderRole::Sent => "sent",
        FolderRole::Drafts => "drafts",
        FolderRole::Trash => "trash",
        FolderRole::Junk => "junk",
        FolderRole::Archive => "archive",
        FolderRole::Snoozed => "snoozed",
    }
}

pub(crate) fn role_from_str(s: &str) -> Option<FolderRole> {
    Some(match s {
        "inbox" => FolderRole::Inbox,
        "sent" => FolderRole::Sent,
        "drafts" => FolderRole::Drafts,
        "trash" => FolderRole::Trash,
        "junk" => FolderRole::Junk,
        "archive" => FolderRole::Archive,
        "snoozed" => FolderRole::Snoozed,
        _ => return None,
    })
}

fn security_to_str(s: Security) -> &'static str {
    match s {
        Security::Tls => "tls",
        Security::StartTls => "startTls",
        Security::None => "none",
    }
}

fn security_from_str(s: &str) -> Security {
    match s {
        "startTls" => Security::StartTls,
        "none" => Security::None,
        _ => Security::Tls,
    }
}

fn smtp_auth_to_str(a: SmtpAuth) -> &'static str {
    match a {
        SmtpAuth::SameAsIncoming => "same",
        SmtpAuth::Separate => "separate",
        SmtpAuth::None => "none",
    }
}

/// Anything unknown (from a newer version, say) reads as the incoming sign-in, as before.
fn smtp_auth_from_str(s: &str) -> SmtpAuth {
    match s {
        "separate" => SmtpAuth::Separate,
        "none" => SmtpAuth::None,
        _ => SmtpAuth::SameAsIncoming,
    }
}

/// The outgoing user name worth keeping: only a separate sign-in has one.
fn smtp_username_for(auth: SmtpAuth, username: &str) -> String {
    match auth {
        SmtpAuth::Separate => username.trim().to_string(),
        _ => String::new(),
    }
}

/// Current time in Unix seconds.
pub(crate) fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}
