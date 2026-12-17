//! Local state for settings sync: which accounts are synced, what was last pushed or applied
//! for each item, and the items the user keeps out of sync. The sync itself is in
//! [`crate::settings_sync`]; nothing here is a secret.

use std::sync::Arc;

use rusqlite::{params, OptionalExtension};

use super::Store;
use crate::model::{AccountInput, AuthMethod, Rule, Signature, Template};
use crate::{Error, Result};

/// Machine-local settings key: sync is on ("1") or off ("0").
pub const SYNC_ENABLED: &str = "sync.enabled";
/// The normalised email the space belongs to.
pub const SYNC_EMAIL: &str = "sync.email";
pub const SYNC_SPACE_ID: &str = "sync.spaceId";
pub const SYNC_DEVICE_LABEL: &str = "sync.deviceLabel";
/// The highest server seq this device has pulled.
pub const SYNC_MAX_SEQ: &str = "sync.maxSeq";
/// Random, made once; it survives signing out.
pub const SYNC_MACHINE_ID: &str = "sync.machineId";

/// Machine-local settings key prefix (then an item id): when a local change to that item was
/// first seen, and its digest then, as `"<unix ms> <digest>"`. Kept until the change is
/// pushed or loses to a pulled one, so an edit made offline keeps its time.
pub const SYNC_PENDING_PREFIX: &str = "sync.pending.";
/// Machine-local: pulled favourites waiting for their folders here.
pub const SYNC_FAVOURITES_PENDING: &str = "sync.favouritesPending";
/// Machine-local prefix (then a Nextcloud account's item id): pulled hidden collections
/// waiting to be discovered here.
pub const SYNC_DAV_HIDDEN_PREFIX: &str = "sync.davHidden.";

/// The kinds of account that can be synced: mail accounts and Nextcloud (DAV) accounts.
pub const KIND_MAIL: &str = "mail";
pub const KIND_DAV: &str = "dav";

/// What was last pushed or applied for one item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncStateRow {
    pub item_id: String,
    pub seq: i64,
    pub modified: i64,
    /// Keyed digest (kind prefix, then HMAC-SHA256 under a key from the space key) of the last
    /// plaintext pushed or applied; see `settings_sync::items::digest`. Free text otherwise: a
    /// marker such as `pending-delete` can stand in for it.
    pub digest: String,
}

impl Store {
    /// Lets changes to synced things poke `notify` (the engine does this).
    pub(crate) fn set_settings_notify(&mut self, notify: Arc<tokio::sync::Notify>) {
        self.settings_notify = Some(notify);
    }

    /// Says that something settings sync carries has changed here (an account, a signature,
    /// a template, a rule, a setting that isn't machine-local, a calendar's visibility), so
    /// the engine's sync loop can run a pass soon. Does nothing in other processes.
    pub(crate) fn settings_changed(&self) {
        if self.settings_quiet.get() {
            return;
        }
        if let Some(n) = &self.settings_notify {
            n.notify_one();
        }
    }

    /// Runs `f` without poking the sync loop: for the writes a sync pass makes itself.
    pub(crate) fn quietly<T>(&self, f: impl FnOnce(&Store) -> Result<T>) -> Result<T> {
        struct Restore<'a>(&'a std::cell::Cell<bool>, bool);
        impl Drop for Restore<'_> {
            fn drop(&mut self) {
                self.0.set(self.1);
            }
        }
        let _restore = Restore(&self.settings_quiet, self.settings_quiet.replace(true));
        f(self)
    }

    /// This machine's sync id, made the first time it is asked for. It is not cleared when
    /// signing out, so a device keeps its identity.
    pub fn sync_machine_id(&self) -> Result<String> {
        if let Some(id) = self.get_setting(SYNC_MACHINE_ID)?.filter(|v| !v.is_empty()) {
            return Ok(id);
        }
        let id = super::actions::new_sync_id();
        // INSERT OR IGNORE, then read back: if another process got there first, use its id.
        self.conn.execute(
            "INSERT OR IGNORE INTO settings (key, value) VALUES (?1, ?2)",
            params![SYNC_MACHINE_ID, id],
        )?;
        self.get_setting(SYNC_MACHINE_ID)?
            .filter(|v| !v.is_empty())
            .ok_or_else(|| Error::Invalid("couldn't make a machine id".into()))
    }

    /// Removes settings sync's own settings: on/off, the space, the device label, the max seq
    /// and what was waiting to be pushed or applied. Never the machine id, nor other `sync.*`
    /// settings that aren't settings sync's (`sync.downloadFull`, `sync.backgroundPaused.*`).
    pub fn clear_sync_settings(&self) -> Result<()> {
        self.transaction(|s| {
            for key in [SYNC_ENABLED, SYNC_EMAIL, SYNC_SPACE_ID, SYNC_DEVICE_LABEL, SYNC_MAX_SEQ, SYNC_FAVOURITES_PENDING] {
                s.conn.execute("DELETE FROM settings WHERE key = ?1", [key])?;
            }
            for prefix in [SYNC_PENDING_PREFIX, SYNC_DAV_HIDDEN_PREFIX] {
                s.conn.execute(
                    "DELETE FROM settings WHERE substr(key, 1, ?1) = ?2",
                    params![prefix.len() as i64, prefix],
                )?;
            }
            Ok(())
        })
    }

    // ----------------------------------------------------------------- accounts

    /// Chooses whether an account is synced. `kind` is [`KIND_MAIL`] or [`KIND_DAV`].
    pub fn set_sync_account(&self, kind: &str, local_id: i64, synced: bool) -> Result<()> {
        self.conn.execute(
            "INSERT INTO sync_accounts (kind, local_id, synced) VALUES (?1, ?2, ?3)
             ON CONFLICT (kind, local_id) DO UPDATE SET synced = excluded.synced",
            params![kind, local_id, synced],
        )?;
        self.settings_changed();
        Ok(())
    }

    /// The accounts of this kind with a choice recorded, as `(local id, synced)`.
    pub fn sync_accounts(&self, kind: &str) -> Result<Vec<(i64, bool)>> {
        let mut stmt =
            self.conn.prepare("SELECT local_id, synced FROM sync_accounts WHERE kind = ?1 ORDER BY local_id")?;
        let rows = stmt.query_map([kind], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn delete_sync_account(&self, kind: &str, local_id: i64) -> Result<()> {
        self.conn.execute("DELETE FROM sync_accounts WHERE kind = ?1 AND local_id = ?2", params![kind, local_id])?;
        Ok(())
    }

    // -------------------------------------------------------------------- state

    pub fn sync_state(&self, item_id: &str) -> Result<Option<SyncStateRow>> {
        Ok(self
            .conn
            .query_row(
                "SELECT item_id, seq, modified, digest FROM sync_state WHERE item_id = ?1",
                [item_id],
                state_from_row,
            )
            .optional()?)
    }

    pub fn all_sync_state(&self) -> Result<Vec<SyncStateRow>> {
        let mut stmt = self.conn.prepare("SELECT item_id, seq, modified, digest FROM sync_state ORDER BY item_id")?;
        let rows = stmt.query_map([], state_from_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn set_sync_state(&self, row: &SyncStateRow) -> Result<()> {
        self.conn.execute(
            "INSERT INTO sync_state (item_id, seq, modified, digest) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (item_id) DO UPDATE SET
                seq = excluded.seq, modified = excluded.modified, digest = excluded.digest",
            params![row.item_id, row.seq, row.modified, row.digest],
        )?;
        Ok(())
    }

    pub fn delete_sync_state(&self, item_id: &str) -> Result<()> {
        self.conn.execute("DELETE FROM sync_state WHERE item_id = ?1", [item_id])?;
        Ok(())
    }

    pub fn clear_sync_state(&self) -> Result<()> {
        self.conn.execute("DELETE FROM sync_state", [])?;
        Ok(())
    }

    // --------------------------------------------------------------- exclusions

    /// Keeps an item out of sync. `label` is what the user sees in the list of exclusions.
    pub fn add_sync_exclusion(&self, item_id: &str, label: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO sync_exclusions (item_id, label) VALUES (?1, ?2)
             ON CONFLICT (item_id) DO UPDATE SET label = excluded.label",
            params![item_id, label],
        )?;
        Ok(())
    }

    pub fn remove_sync_exclusion(&self, item_id: &str) -> Result<()> {
        self.conn.execute("DELETE FROM sync_exclusions WHERE item_id = ?1", [item_id])?;
        Ok(())
    }

    /// `(item id, label)` for every excluded item.
    pub fn sync_exclusions(&self) -> Result<Vec<(String, String)>> {
        let mut stmt = self.conn.prepare("SELECT item_id, label FROM sync_exclusions ORDER BY label, item_id")?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}

/// What settings sync needs to read and write that the rest of the app doesn't.
impl Store {
    /// When a local change to `item_id` was first seen and its digest then.
    pub fn sync_pending(&self, item_id: &str) -> Result<Option<(i64, String)>> {
        Ok(self.get_setting(&format!("{SYNC_PENDING_PREFIX}{item_id}"))?.and_then(|v| parse_pending(&v)))
    }

    pub fn set_sync_pending(&self, item_id: &str, modified: i64, digest: &str) -> Result<()> {
        self.set_setting(&format!("{SYNC_PENDING_PREFIX}{item_id}"), &format!("{modified} {digest}"))
    }

    pub fn clear_sync_pending(&self, item_id: &str) -> Result<()> {
        self.delete_setting(&format!("{SYNC_PENDING_PREFIX}{item_id}"))
    }

    /// Item ids with a pending local change recorded.
    pub fn sync_pending_ids(&self) -> Result<Vec<String>> {
        let mut stmt = self.conn.prepare("SELECT substr(key, ?1) FROM settings WHERE substr(key, 1, ?2) = ?3")?;
        let rows = stmt.query_map(
            params![SYNC_PENDING_PREFIX.len() as i64 + 1, SYNC_PENDING_PREFIX.len() as i64, SYNC_PENDING_PREFIX],
            |r| r.get(0),
        )?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Overwrites an account's settings with a synced copy: everything in `input`, its place
    /// in the list and how it signs in. Passwords are the caller's, for the keychain.
    pub fn update_account_from_sync(&self, id: i64, input: &AccountInput, sort_order: i64, auth: &AuthMethod) -> Result<()> {
        self.transaction(|s| {
            let n = s.conn.execute(
                "UPDATE accounts SET name = ?2, email = ?3, display_name = ?4, username = ?5, imap_host = ?6,
                    imap_port = ?7, imap_security = ?8, smtp_host = ?9, smtp_port = ?10, smtp_security = ?11,
                    accept_invalid_certs = ?12, color = ?13, sort_order = ?14, smtp_auth = ?15, smtp_username = ?16
                 WHERE id = ?1",
                params![
                    id,
                    input.name,
                    input.email,
                    input.display_name,
                    input.username,
                    input.imap_host,
                    input.imap_port,
                    super::security_to_str(input.imap_security),
                    input.smtp_host,
                    input.smtp_port,
                    super::security_to_str(input.smtp_security),
                    input.accept_invalid_certs,
                    input.color,
                    sort_order,
                    super::smtp_auth_to_str(input.smtp_auth),
                    super::smtp_username_for(input.smtp_auth, &input.smtp_username),
                ],
            )?;
            if n == 0 {
                return Err(Error::NotFound(format!("account {id}")));
            }
            s.set_account_auth(id, auth)
        })
    }

    /// A Nextcloud account's name and certificate choice, from a synced copy.
    pub fn update_dav_account_from_sync(&self, id: i64, name: &str, accept_invalid_certs: bool) -> Result<()> {
        let n = self.conn.execute(
            "UPDATE dav_accounts SET name = ?2, accept_invalid_certs = ?3 WHERE id = ?1",
            params![id, name.trim(), accept_invalid_certs],
        )?;
        if n == 0 {
            return Err(Error::NotFound(format!("dav account {id}")));
        }
        self.settings_changed();
        Ok(())
    }

    /// `(id, href, visible)` of each of a Nextcloud account's collections. The href is the
    /// same on every machine, unlike the id.
    pub fn collection_visibility(&self, dav_account_id: i64) -> Result<Vec<(i64, String, bool)>> {
        let mut stmt =
            self.conn.prepare("SELECT id, href, visible FROM collections WHERE dav_account_id = ?1 ORDER BY href")?;
        let rows = stmt.query_map([dav_account_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Whether a Nextcloud account has local edits not yet on its server.
    pub fn dav_has_unpushed(&self, dav_account_id: i64) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM dav_objects o JOIN collections c ON c.id = o.collection_id
                WHERE c.dav_account_id = ?1 AND o.dirty <> 'none')",
            [dav_account_id],
            |r| r.get(0),
        )?)
    }

    pub fn signature_by_sync_id(&self, sync_id: &str) -> Result<Option<Signature>> {
        Ok(self.list_signatures()?.into_iter().find(|s| s.sync_id.as_deref() == Some(sync_id)))
    }

    pub fn template_by_sync_id(&self, sync_id: &str) -> Result<Option<Template>> {
        Ok(self.list_templates()?.into_iter().find(|t| t.sync_id.as_deref() == Some(sync_id)))
    }

    /// Every rule of every account.
    pub fn all_rules(&self) -> Result<Vec<Rule>> {
        let mut rules = Vec::new();
        for a in self.list_accounts()? {
            rules.extend(self.rules_for(a.id)?);
        }
        Ok(rules)
    }

    pub fn rule_by_sync_id(&self, sync_id: &str) -> Result<Option<Rule>> {
        Ok(self.all_rules()?.into_iter().find(|r| r.sync_id.as_deref() == Some(sync_id)))
    }
}

fn parse_pending(v: &str) -> Option<(i64, String)> {
    let (at, digest) = v.split_once(' ')?;
    Some((at.parse().ok()?, digest.to_string()))
}

fn state_from_row(r: &rusqlite::Row) -> rusqlite::Result<SyncStateRow> {
    Ok(SyncStateRow { item_id: r.get(0)?, seq: r.get(1)?, modified: r.get(2)?, digest: r.get(3)? })
}
