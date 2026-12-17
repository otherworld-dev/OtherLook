//! Snoozed messages and the Send Later outbox. The logic lives in `crate::snooze` and
//! `crate::outbox`; these are the rows.

use rusqlite::{params, OptionalExtension, Row};

use super::Store;
use crate::model::*;
use crate::{Error, Result};

/// A snooze whose time has come: (account, Message-ID).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DueSnooze {
    pub account_id: i64,
    pub message_id: String,
}

/// Where a scheduled message is on its way out. See schema_7_snooze.sql.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OutboxStage {
    Scheduled,
    /// Claimed for sending; SMTP hasn't been given the message yet.
    Sending,
    /// The message itself is going (or went) to the server.
    Transmitting,
    /// The server took it; only the Sent copy is left to do.
    Sent,
    Unconfirmed,
    Failed,
    /// Long overdue when found: waits for the user (see schema_10.sql).
    HeldOverdue,
}

impl OutboxStage {
    fn as_str(self) -> &'static str {
        match self {
            OutboxStage::Scheduled => "scheduled",
            OutboxStage::Sending => "sending",
            OutboxStage::Transmitting => "transmitting",
            OutboxStage::Sent => "sent",
            OutboxStage::Unconfirmed => "unconfirmed",
            OutboxStage::Failed => "failed",
            OutboxStage::HeldOverdue => "held_overdue",
        }
    }

    fn parse(s: &str) -> OutboxStage {
        match s {
            "sending" => OutboxStage::Sending,
            "transmitting" => OutboxStage::Transmitting,
            "sent" => OutboxStage::Sent,
            "unconfirmed" => OutboxStage::Unconfirmed,
            "failed" => OutboxStage::Failed,
            "held_overdue" => OutboxStage::HeldOverdue,
            _ => OutboxStage::Scheduled,
        }
    }

    /// True while a send of it may be under way (or was, when OtherLook stopped).
    pub fn in_flight(self) -> bool {
        matches!(self, OutboxStage::Sending | OutboxStage::Transmitting | OutboxStage::Sent)
    }
}

/// A message to schedule.
#[derive(Debug, Clone)]
pub(crate) struct NewOutbox {
    pub account_id: i64,
    pub raw: Vec<u8>,
    pub draft_raw: Vec<u8>,
    pub envelope_from: String,
    pub recipients: Vec<String>,
    pub message_id: Option<String>,
    pub subject: String,
    pub to_display: String,
    pub send_at: i64,
}

/// A whole outbox row.
#[derive(Debug, Clone)]
pub(crate) struct OutboxRow {
    pub id: i64,
    pub account_id: i64,
    pub raw: Vec<u8>,
    pub draft_raw: Vec<u8>,
    pub envelope_from: String,
    pub recipients: Vec<String>,
    pub message_id: Option<String>,
    pub subject: String,
    pub send_at: i64,
    pub stage: OutboxStage,
    pub attempts: u32,
    /// When the last send began transmitting it: the Date it went with.
    pub transmitted_at: Option<i64>,
}

const ROW_COLS: &str = "id, account_id, raw, draft_raw, envelope_from, recipients, message_id, subject,
    send_at, status, attempts, transmitted_at";

fn row_from(r: &Row) -> rusqlite::Result<(OutboxRow, String)> {
    Ok((
        OutboxRow {
            id: r.get(0)?,
            account_id: r.get(1)?,
            raw: r.get(2)?,
            draft_raw: r.get(3)?,
            envelope_from: r.get(4)?,
            recipients: Vec::new(),
            message_id: r.get(6)?,
            subject: r.get(7)?,
            send_at: r.get(8)?,
            stage: OutboxStage::parse(&r.get::<_, String>(9)?),
            attempts: r.get(10)?,
            transmitted_at: r.get(11)?,
        },
        r.get(5)?,
    ))
}

fn with_recipients((mut row, json): (OutboxRow, String)) -> Result<OutboxRow> {
    row.recipients = serde_json::from_str(&json)?;
    Ok(row)
}

const ITEM_COLS: &str =
    "id, account_id, subject, to_display, send_at, created_at, status, attempts, last_error, next_attempt, needs_check";

fn item_from(r: &Row) -> rusqlite::Result<OutboxItem> {
    let stage = OutboxStage::parse(&r.get::<_, String>(6)?);
    let needs_check: bool = r.get(10)?;
    Ok(OutboxItem {
        id: r.get(0)?,
        account_id: r.get(1)?,
        subject: r.get(2)?,
        to_display: r.get(3)?,
        send_at: r.get(4)?,
        created_at: r.get(5)?,
        status: match stage {
            _ if needs_check => OutboxStatus::Sending,
            OutboxStage::Scheduled => OutboxStatus::Scheduled,
            OutboxStage::Sending | OutboxStage::Transmitting | OutboxStage::Sent => OutboxStatus::Sending,
            OutboxStage::Failed => OutboxStatus::Failed,
            OutboxStage::Unconfirmed => OutboxStatus::Unconfirmed,
            OutboxStage::HeldOverdue => OutboxStatus::HeldOverdue,
        },
        attempts: r.get(7)?,
        last_error: r.get(8)?,
        next_attempt: r.get(9)?,
    })
}

impl Store {
    // ------------------------------------------------------------------ snoozes

    /// Snoozes (or re-snoozes) a message until `wake_at`.
    pub(crate) fn upsert_snooze(&self, account_id: i64, message_id: &str, wake_at: i64, now: i64) -> Result<()> {
        self.conn.execute(
            "INSERT INTO snoozes (account_id, message_id, wake_at, created_at) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (account_id, message_id) DO UPDATE SET
                wake_at = excluded.wake_at, created_at = excluded.created_at, woken_at = NULL",
            params![account_id, message_id, wake_at, now],
        )?;
        Ok(())
    }

    pub(crate) fn delete_snooze(&self, account_id: i64, message_id: &str) -> Result<()> {
        self.conn
            .execute("DELETE FROM snoozes WHERE account_id = ?1 AND message_id = ?2", params![account_id, message_id])?;
        Ok(())
    }

    /// Snoozes due by `now` that haven't woken yet, earliest first.
    pub(crate) fn due_snoozes(&self, now: i64) -> Result<Vec<DueSnooze>> {
        let mut stmt = self.conn.prepare(
            "SELECT account_id, message_id FROM snoozes
             WHERE woken_at IS NULL AND wake_at <= ?1 ORDER BY wake_at, account_id, message_id",
        )?;
        let rows = stmt.query_map([now], |r| Ok(DueSnooze { account_id: r.get(0)?, message_id: r.get(1)? }))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub(crate) fn mark_snooze_woken(&self, account_id: i64, message_id: &str, now: i64) -> Result<()> {
        self.conn.execute(
            "UPDATE snoozes SET woken_at = ?3 WHERE account_id = ?1 AND message_id = ?2",
            params![account_id, message_id, now],
        )?;
        Ok(())
    }

    /// Forgets snoozes that woke before `before`. Returns how many went.
    pub(crate) fn prune_woken_snoozes(&self, before: i64) -> Result<usize> {
        Ok(self.conn.execute("DELETE FROM snoozes WHERE woken_at IS NOT NULL AND woken_at < ?1", [before])?)
    }

    /// When the next snooze wakes (Unix seconds), if one is waiting.
    pub fn next_snooze_wake(&self) -> Result<Option<i64>> {
        Ok(self.conn.query_row("SELECT MIN(wake_at) FROM snoozes WHERE woken_at IS NULL", [], |r| r.get(0))?)
    }

    /// A message in `folder_id` with this Message-ID (bare), if there is one.
    pub(crate) fn message_in_folder_by_mid(&self, folder_id: i64, message_id: &str) -> Result<Option<i64>> {
        Ok(self
            .conn
            .query_row(
                "SELECT id FROM messages WHERE folder_id = ?1 AND message_id_header = ?2 ORDER BY id LIMIT 1",
                params![folder_id, message_id],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// Snoozed messages (in their account's Snoozed folder), and ones that came back to the
    /// Inbox at `since` or later, by local message id.
    pub fn list_snoozes(&self, since: i64) -> Result<Vec<Snooze>> {
        let mut stmt = self.conn.prepare(
            "SELECT m.id, s.account_id, s.wake_at, s.woken_at
             FROM snoozes s
             JOIN messages m ON m.account_id = s.account_id AND m.message_id_header = s.message_id
             JOIN folders f ON f.id = m.folder_id
             WHERE (s.woken_at IS NULL AND f.role = 'snoozed')
                OR (s.woken_at IS NOT NULL AND s.woken_at >= ?1 AND f.role = 'inbox')
             ORDER BY m.id",
        )?;
        let rows = stmt.query_map([since], |r| {
            Ok(Snooze { message_id: r.get(0)?, account_id: r.get(1)?, wake_at: r.get(2)?, woken_at: r.get(3)? })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    // ------------------------------------------------------------------- outbox

    pub(crate) fn insert_outbox(&self, o: &NewOutbox, now: i64) -> Result<i64> {
        self.conn.execute(
            "INSERT INTO outbox (account_id, raw, draft_raw, envelope_from, recipients, message_id, subject,
                to_display, send_at, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                o.account_id,
                o.raw,
                o.draft_raw,
                o.envelope_from,
                serde_json::to_string(&o.recipients)?,
                o.message_id,
                o.subject,
                o.to_display,
                o.send_at,
                now
            ],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    /// Everything in the Outbox, soonest first.
    pub fn list_outbox(&self) -> Result<Vec<OutboxItem>> {
        let mut stmt = self.conn.prepare(&format!("SELECT {ITEM_COLS} FROM outbox ORDER BY send_at, id"))?;
        let rows = stmt.query_map([], item_from)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn outbox_item(&self, id: i64) -> Result<OutboxItem> {
        self.conn
            .query_row(&format!("SELECT {ITEM_COLS} FROM outbox WHERE id = ?1"), [id], item_from)
            .optional()?
            .ok_or_else(|| Error::NotFound(format!("scheduled message {id}")))
    }

    pub(crate) fn outbox_row(&self, id: i64) -> Result<OutboxRow> {
        let row = self
            .conn
            .query_row(&format!("SELECT {ROW_COLS} FROM outbox WHERE id = ?1"), [id], row_from)
            .optional()?
            .ok_or_else(|| Error::NotFound(format!("scheduled message {id}")))?;
        with_recipients(row)
    }

    /// Takes the next message due by `now` for sending: marks it `sending`, owned by
    /// `owner` (the scheduler's token) since `now`, and counts the attempt in the same
    /// transaction, so it can't be claimed twice.
    pub(crate) fn claim_due_outbox(&self, now: i64, owner: &str) -> Result<Option<OutboxRow>> {
        self.transaction(|s| {
            let id: Option<i64> = s
                .conn
                .query_row(
                    "SELECT id FROM outbox
                     WHERE status = 'scheduled' AND needs_check = 0 AND send_at <= ?1
                       AND (next_attempt IS NULL OR next_attempt <= ?1)
                     ORDER BY send_at, id LIMIT 1",
                    [now],
                    |r| r.get(0),
                )
                .optional()?;
            let Some(id) = id else { return Ok(None) };
            s.conn.execute(
                "UPDATE outbox SET status = 'sending', attempts = attempts + 1, next_attempt = NULL, owner = ?2,
                    claimed_at = ?3
                 WHERE id = ?1 AND status = 'scheduled'",
                params![id, owner, now],
            )?;
            s.outbox_row(id).map(Some)
        })
    }

    /// Holds every message that could be claimed by `now` but was due before `cutoff`:
    /// it's long overdue, so it waits for the user instead of going now. Returns them.
    pub(crate) fn hold_overdue_outbox(&self, now: i64, cutoff: i64) -> Result<Vec<OutboxRow>> {
        self.transaction(|s| {
            let ids: Vec<i64> = {
                let mut stmt = s.conn.prepare(
                    "SELECT id FROM outbox
                     WHERE status = 'scheduled' AND needs_check = 0 AND send_at <= ?1 AND send_at < ?2
                       AND (next_attempt IS NULL OR next_attempt <= ?1)
                     ORDER BY send_at, id",
                )?;
                let rows = stmt.query_map([now, cutoff], |r| r.get(0))?;
                rows.collect::<rusqlite::Result<_>>()?
            };
            for id in &ids {
                s.conn.execute("UPDATE outbox SET status = 'held_overdue', next_attempt = NULL WHERE id = ?1", [id])?;
            }
            ids.into_iter().map(|id| s.outbox_row(id)).collect()
        })
    }

    /// Moves a message on to `stage`. `NotFound` if it has gone.
    pub(crate) fn set_outbox_stage(&self, id: i64, stage: OutboxStage) -> Result<()> {
        let n = self.conn.execute("UPDATE outbox SET status = ?2 WHERE id = ?1", params![id, stage.as_str()])?;
        if n == 0 {
            return Err(Error::NotFound(format!("scheduled message {id}")));
        }
        Ok(())
    }

    /// Marks a message as being transmitted, its Date header set to `at` (Unix seconds).
    pub(crate) fn set_outbox_transmitting(&self, id: i64, at: i64) -> Result<()> {
        let n = self.conn.execute(
            "UPDATE outbox SET status = ?2, transmitted_at = ?3 WHERE id = ?1",
            params![id, OutboxStage::Transmitting.as_str(), at],
        )?;
        if n == 0 {
            return Err(Error::NotFound(format!("scheduled message {id}")));
        }
        Ok(())
    }

    /// Records how a send or a check ended: the new stage, the error (if any), when to try
    /// again (`next_attempt`), and whether it still needs a look in Sent.
    pub(crate) fn update_outbox(
        &self,
        id: i64,
        stage: OutboxStage,
        error: Option<&str>,
        next_attempt: Option<i64>,
        needs_check: bool,
    ) -> Result<()> {
        self.conn.execute(
            "UPDATE outbox SET status = ?2, last_error = ?3, next_attempt = ?4, needs_check = ?5 WHERE id = ?1",
            params![id, stage.as_str(), error, next_attempt, needs_check],
        )?;
        Ok(())
    }

    pub(crate) fn delete_outbox(&self, id: i64) -> Result<()> {
        self.conn.execute("DELETE FROM outbox WHERE id = ?1", [id])?;
        Ok(())
    }

    /// The sender's heartbeat: `owner` is still sending message `id` at `now`.
    pub(crate) fn touch_outbox(&self, id: i64, owner: &str, now: i64) -> Result<()> {
        self.conn.execute("UPDATE outbox SET claimed_at = ?3 WHERE id = ?1 AND owner = ?2", params![id, owner, now])?;
        Ok(())
    }

    /// Messages left mid-send by a scheduler that has stopped need a look in Sent before
    /// anything else happens to them. One is only taken as abandoned when it isn't `owner`'s
    /// (this scheduler's own are in hand) and its sender's heartbeat is older than
    /// `stale_before`: another OtherLook on the same database may be sending it right now.
    /// `restart` (a scheduler starting) also looks at once at those already waiting for a
    /// look. Returns how many were marked.
    pub(crate) fn mark_outbox_for_check(&self, owner: &str, stale_before: i64, restart: bool) -> Result<usize> {
        Ok(self.conn.execute(
            "UPDATE outbox SET needs_check = 1, next_attempt = CASE WHEN ?3 OR needs_check = 0 THEN NULL ELSE next_attempt END
             WHERE status IN ('sending', 'transmitting', 'sent')
               AND (?3 OR needs_check = 0)
               AND (owner IS NULL OR owner <> ?1)
               AND (claimed_at IS NULL OR claimed_at < ?2)",
            params![owner, stale_before, restart],
        )?)
    }

    /// Messages waiting for a look in Sent whose time for it has come.
    pub(crate) fn outbox_to_check(&self, now: i64) -> Result<Vec<OutboxRow>> {
        let ids: Vec<i64> = {
            let mut stmt = self.conn.prepare(
                "SELECT id FROM outbox WHERE needs_check = 1 AND (next_attempt IS NULL OR next_attempt <= ?1)
                 ORDER BY id",
            )?;
            let rows = stmt.query_map([now], |r| r.get(0))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        ids.into_iter().map(|id| self.outbox_row(id)).collect()
    }

    /// Removes a message from the Outbox (Cancel, Edit) and returns it. Refused while it is
    /// being sent.
    pub(crate) fn take_outbox(&self, id: i64) -> Result<OutboxRow> {
        self.transaction(|s| {
            let row = s.outbox_row(id)?;
            s.check_not_sending(id, &row)?;
            s.delete_outbox(id)?;
            Ok(row)
        })
    }

    /// Schedules a message again for `send_at` (Send Now), clearing failures. Refused while
    /// it is being sent.
    pub(crate) fn reschedule_outbox(&self, id: i64, send_at: i64) -> Result<()> {
        self.transaction(|s| {
            let row = s.outbox_row(id)?;
            s.check_not_sending(id, &row)?;
            s.conn.execute(
                "UPDATE outbox SET status = 'scheduled', send_at = ?2, next_attempt = NULL, last_error = NULL,
                    attempts = 0, needs_check = 0
                 WHERE id = ?1",
                params![id, send_at],
            )?;
            Ok(())
        })
    }

    fn check_not_sending(&self, id: i64, row: &OutboxRow) -> Result<()> {
        let checking: bool =
            self.conn.query_row("SELECT needs_check FROM outbox WHERE id = ?1", [id], |r| r.get(0))?;
        if row.stage.in_flight() || checking {
            let subject = row.subject.trim();
            return Err(Error::Invalid(format!(
                "\"{}\" is being sent right now, so it can't be changed.",
                if subject.is_empty() { "(no subject)" } else { subject }
            )));
        }
        Ok(())
    }
}
