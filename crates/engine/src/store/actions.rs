//! Action queue, settings, signatures, templates and rules.

use std::collections::HashMap;

use rusqlite::{params, OptionalExtension, Row};

use super::{now, Store};
use crate::model::*;
use crate::{Error, Result};

/// Settings key holding the database's keychain scope. See [`Store::secrets_scope`].
pub const SECRETS_SCOPE_KEY: &str = "secrets.scope";

impl Store {
    // ------------------------------------------------------------- action queue

    /// Queues an action for replay to the server. Returns its id.
    pub fn enqueue(&self, action: &Action) -> Result<i64> {
        self.conn.execute(
            "INSERT INTO actions (payload, created_at) VALUES (?1, ?2)",
            params![serde_json::to_string(action)?, now()],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    /// Queues an action with a message source it needs at replay ([`Store::action_blob`]),
    /// stored beside it rather than in its JSON. Returns its id.
    pub fn enqueue_with_blob(&self, action: &Action, raw: &[u8]) -> Result<i64> {
        self.transaction(|s| {
            let id = s.enqueue(action)?;
            s.conn.execute("INSERT INTO action_blobs (action_id, raw) VALUES (?1, ?2)", params![id, raw])?;
            Ok(id)
        })
    }

    /// The message source queued with an action, if it has one.
    pub fn action_blob(&self, id: i64) -> Result<Option<Vec<u8>>> {
        Ok(self
            .conn
            .query_row("SELECT raw FROM action_blobs WHERE action_id = ?1", [id], |r| r.get(0))
            .optional()?)
    }

    /// Pending actions in the order they were queued: (id, action, attempts so far).
    pub fn pending_actions(&self) -> Result<Vec<(i64, Action, u32)>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, payload, attempts FROM actions WHERE status = 'pending' ORDER BY id",
        )?;
        let rows: Vec<(i64, String, u32)> = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<_>>()?;
        rows.into_iter()
            .map(|(id, payload, attempts)| Ok((id, serde_json::from_str(&payload)?, attempts)))
            .collect()
    }

    /// The action reached the server; removes it from the queue.
    pub fn complete_action(&self, id: i64) -> Result<()> {
        self.conn.execute("DELETE FROM actions WHERE id = ?1", [id])?;
        Ok(())
    }

    /// A replay attempt failed but will be retried: counts the attempt, keeps it pending.
    pub fn retry_action(&self, id: i64, error: &str) -> Result<()> {
        self.update_action(id, error, "pending")
    }

    /// The action has given up: counts the attempt and marks it failed (no longer pending).
    /// Its message source goes: failed actions are kept only as a record.
    pub fn fail_action(&self, id: i64, error: &str) -> Result<()> {
        self.transaction(|s| {
            s.update_action(id, error, "failed")?;
            s.conn.execute("DELETE FROM action_blobs WHERE action_id = ?1", [id])?;
            Ok(())
        })
    }

    fn update_action(&self, id: i64, error: &str, status: &str) -> Result<()> {
        let n = self.conn.execute(
            "UPDATE actions SET attempts = attempts + 1, last_error = ?2, status = ?3 WHERE id = ?1",
            params![id, error, status],
        )?;
        if n == 0 {
            return Err(Error::NotFound(format!("action {id}")));
        }
        Ok(())
    }

    // ----------------------------------------------------------------- settings

    pub fn get_settings(&self) -> Result<HashMap<String, String>> {
        let mut stmt = self.conn.prepare("SELECT key, value FROM settings")?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn get_setting(&self, key: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| r.get(0))
            .optional()?)
    }

    pub fn set_setting(&self, key: &str, value: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2)
             ON CONFLICT (key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        if !crate::settings_sync::items::is_machine_local(key) {
            self.settings_changed();
        }
        Ok(())
    }

    pub fn delete_setting(&self, key: &str) -> Result<()> {
        self.conn.execute("DELETE FROM settings WHERE key = ?1", [key])?;
        if !crate::settings_sync::items::is_machine_local(key) {
            self.settings_changed();
        }
        Ok(())
    }

    /// This database's keychain scope (settings key [`SECRETS_SCOPE_KEY`]), made the first
    /// time it's asked for. Keychain entries are named after it, so two databases on one
    /// machine (a test database next to the real one, say) never share passwords.
    pub fn secrets_scope(&self) -> Result<String> {
        // INSERT OR IGNORE, then read back: if another process got there first, use its id.
        self.conn.execute(
            "INSERT OR IGNORE INTO settings (key, value) VALUES (?1, ?2)",
            params![SECRETS_SCOPE_KEY, uuid::Uuid::new_v4().to_string()],
        )?;
        self.get_setting(SECRETS_SCOPE_KEY)?
            .filter(|v| !v.is_empty())
            .ok_or_else(|| Error::Secret(format!("setting {SECRETS_SCOPE_KEY} is empty")))
    }

    // --------------------------------------------------------------- signatures

    pub fn list_signatures(&self) -> Result<Vec<Signature>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, name, body_html, account_id, default_new, default_reply, sync_id, design_json
             FROM signatures ORDER BY lower(name), id",
        )?;
        let rows = stmt.query_map([], signature_from_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Inserts (id `None`) or updates a signature made on this device. Returns its id. One too
    /// big for settings sync to carry is refused.
    pub fn save_signature(&self, sig: &Signature) -> Result<i64> {
        let size = sig.name.len() + sig.body_html.len() + sig.design_json.as_ref().map_or(0, String::len);
        if size > super::MAX_SIGNATURE_BYTES {
            return Err(Error::Invalid("This signature is too big to sync. Use a smaller picture.".into()));
        }
        self.store_signature(sig)
    }

    /// Inserts or updates a signature without the size limit: for what settings sync pulled,
    /// which another device already got onto the server.
    pub fn store_signature(&self, sig: &Signature) -> Result<i64> {
        match sig.id {
            None => {
                self.conn.execute(
                    "INSERT INTO signatures (name, body_html, account_id, default_new, default_reply, sync_id, design_json)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                    params![
                        sig.name,
                        sig.body_html,
                        sig.account_id,
                        sig.default_new,
                        sig.default_reply,
                        sync_id_or_new(&sig.sync_id),
                        sig.design_json
                    ],
                )?;
                self.settings_changed();
                Ok(self.conn.last_insert_rowid())
            }
            Some(id) => {
                let n = self.conn.execute(
                    "UPDATE signatures SET name = ?2, body_html = ?3, account_id = ?4,
                        default_new = ?5, default_reply = ?6, design_json = ?7 WHERE id = ?1",
                    params![id, sig.name, sig.body_html, sig.account_id, sig.default_new, sig.default_reply, sig.design_json],
                )?;
                if n == 0 {
                    return Err(Error::NotFound(format!("signature {id}")));
                }
                self.settings_changed();
                Ok(id)
            }
        }
    }

    pub fn delete_signature(&self, id: i64) -> Result<()> {
        if self.conn.execute("DELETE FROM signatures WHERE id = ?1", [id])? == 0 {
            return Err(Error::NotFound(format!("signature {id}")));
        }
        self.settings_changed();
        Ok(())
    }

    // ---------------------------------------------------------------- templates

    pub fn list_templates(&self) -> Result<Vec<Template>> {
        let mut stmt = self
            .conn
            .prepare("SELECT id, name, subject, body_html, sync_id FROM templates ORDER BY lower(name), id")?;
        let rows = stmt.query_map([], |r| {
            Ok(Template {
                id: r.get(0)?,
                name: r.get(1)?,
                subject: r.get(2)?,
                body_html: r.get(3)?,
                sync_id: r.get(4)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Inserts (id `None`) or updates a template. Returns its id.
    /// Inserts (id `None`) or updates a template made on this device. Returns its id. One too
    /// big for settings sync to carry is refused.
    pub fn save_template(&self, t: &Template) -> Result<i64> {
        if t.name.len() + t.subject.len() + t.body_html.len() > super::MAX_SIGNATURE_BYTES {
            return Err(Error::Invalid("This template is too big to sync. Use a smaller picture.".into()));
        }
        self.store_template(t)
    }

    /// Inserts or updates a template without the size limit, for what settings sync pulled.
    pub fn store_template(&self, t: &Template) -> Result<i64> {
        match t.id {
            None => {
                self.conn.execute(
                    "INSERT INTO templates (name, subject, body_html, sync_id) VALUES (?1, ?2, ?3, ?4)",
                    params![t.name, t.subject, t.body_html, sync_id_or_new(&t.sync_id)],
                )?;
                self.settings_changed();
                Ok(self.conn.last_insert_rowid())
            }
            Some(id) => {
                let n = self.conn.execute(
                    "UPDATE templates SET name = ?2, subject = ?3, body_html = ?4 WHERE id = ?1",
                    params![id, t.name, t.subject, t.body_html],
                )?;
                if n == 0 {
                    return Err(Error::NotFound(format!("template {id}")));
                }
                self.settings_changed();
                Ok(id)
            }
        }
    }

    pub fn delete_template(&self, id: i64) -> Result<()> {
        if self.conn.execute("DELETE FROM templates WHERE id = ?1", [id])? == 0 {
            return Err(Error::NotFound(format!("template {id}")));
        }
        self.settings_changed();
        Ok(())
    }

    // -------------------------------------------------------------------- rules

    /// Adds a rule (sender email is lower-cased). Adding the same rule twice returns the
    /// existing rule's id. A `sync_id` on `rule` is kept (on an existing rule it replaces the
    /// stored one); without one a new rule gets a fresh id.
    pub fn add_rule(&self, rule: &Rule) -> Result<i64> {
        let email = rule.from_email.trim().to_lowercase();
        let action = rule_action_to_str(&rule.action);
        self.transaction(|s| {
            s.conn.execute(
                "INSERT OR IGNORE INTO rules (account_id, from_email, action, sync_id) VALUES (?1, ?2, ?3, ?4)",
                params![rule.account_id, email, action, sync_id_or_new(&rule.sync_id)],
            )?;
            let id: i64 = s.conn.query_row(
                "SELECT id FROM rules WHERE account_id = ?1 AND from_email = ?2 AND action = ?3",
                params![rule.account_id, email, action],
                |r| r.get(0),
            )?;
            // A rule that was already here takes the caller's id (a pulled rule's), so both
            // machines end up with one id for it.
            if let Some(sync_id) = rule.sync_id.as_deref().filter(|v| !v.is_empty()) {
                s.conn.execute("UPDATE rules SET sync_id = ?2 WHERE id = ?1", params![id, sync_id])?;
            }
            Ok(id)
        })
        .inspect(|_| self.settings_changed())
    }

    pub fn rules_for(&self, account_id: i64) -> Result<Vec<Rule>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, account_id, from_email, action, sync_id FROM rules WHERE account_id = ?1 ORDER BY id",
        )?;
        let rows = stmt.query_map([account_id], |r| {
            Ok(Rule {
                id: r.get(0)?,
                account_id: r.get(1)?,
                from_email: r.get(2)?,
                action: rule_action_from_str(&r.get::<_, String>(3)?),
                sync_id: r.get(4)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn delete_rule(&self, id: i64) -> Result<()> {
        if self.conn.execute("DELETE FROM rules WHERE id = ?1", [id])? == 0 {
            return Err(Error::NotFound(format!("rule {id}")));
        }
        self.settings_changed();
        Ok(())
    }
}

/// The id the caller brought (a pulled item's), or a fresh one.
fn sync_id_or_new(given: &Option<String>) -> String {
    given.as_deref().filter(|v| !v.is_empty()).map(str::to_string).unwrap_or_else(new_sync_id)
}

/// A fresh random id for a signature, template or rule (32 hex characters).
pub(crate) fn new_sync_id() -> String {
    let mut b = [0u8; 16];
    getrandom::fill(&mut b).expect("the OS random source is available");
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn signature_from_row(r: &Row) -> rusqlite::Result<Signature> {
    Ok(Signature {
        id: r.get(0)?,
        name: r.get(1)?,
        body_html: r.get(2)?,
        account_id: r.get(3)?,
        default_new: r.get(4)?,
        default_reply: r.get(5)?,
        sync_id: r.get(6)?,
        design_json: r.get(7)?,
    })
}

fn rule_action_to_str(a: &RuleAction) -> &'static str {
    match a {
        RuleAction::Delete => "delete",
    }
}

fn rule_action_from_str(_s: &str) -> RuleAction {
    RuleAction::Delete
}
