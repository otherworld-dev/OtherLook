//! Meeting mail waiting to go (see schema_9.sql and `crate::meeting_mail`): the rows.

use rusqlite::{params, OptionalExtension, Row};

use super::{now, Store};
use crate::{Error, Result};

/// Where a meeting message is on its way out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MeetingMailStatus {
    Pending,
    /// The message itself is going (or went) to the server.
    Transmitting,
    Sent,
    /// May have gone: never sent again by itself.
    Unconfirmed,
}

impl MeetingMailStatus {
    fn as_str(self) -> &'static str {
        match self {
            MeetingMailStatus::Pending => "pending",
            MeetingMailStatus::Transmitting => "transmitting",
            MeetingMailStatus::Sent => "sent",
            MeetingMailStatus::Unconfirmed => "unconfirmed",
        }
    }
}

/// A meeting message to keep until it has gone.
#[derive(Debug, Clone)]
pub(crate) struct NewMeetingMail {
    pub event_uid: String,
    pub event_id: Option<i64>,
    pub account_id: i64,
    pub method: String,
    pub subject: String,
    pub envelope_from: String,
    pub recipients: Vec<String>,
    pub raw: Vec<u8>,
}

/// A stored meeting message.
#[derive(Debug, Clone)]
pub(crate) struct MeetingMailRow {
    pub id: i64,
    pub event_uid: String,
    pub account_id: i64,
    pub method: String,
    pub subject: String,
    pub envelope_from: String,
    pub recipients: Vec<String>,
    pub raw: Vec<u8>,
}

const COLS: &str = "id, event_uid, account_id, method, subject, envelope_from, recipients, raw";

fn row_from(r: &Row) -> rusqlite::Result<(MeetingMailRow, String)> {
    Ok((
        MeetingMailRow {
            id: r.get(0)?,
            event_uid: r.get(1)?,
            account_id: r.get(2)?,
            method: r.get(3)?,
            subject: r.get(4)?,
            envelope_from: r.get(5)?,
            recipients: Vec::new(),
            raw: r.get(7)?,
        },
        r.get(6)?,
    ))
}

fn with_recipients((mut row, json): (MeetingMailRow, String)) -> Result<MeetingMailRow> {
    row.recipients = serde_json::from_str(&json)?;
    Ok(row)
}

impl Store {
    pub(crate) fn insert_meeting_mail(&self, m: &NewMeetingMail) -> Result<i64> {
        self.conn.execute(
            "INSERT INTO meeting_mail (event_uid, event_id, account_id, method, subject, envelope_from, recipients, raw,
                created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9)",
            params![
                m.event_uid,
                m.event_id,
                m.account_id,
                m.method,
                m.subject,
                m.envelope_from,
                serde_json::to_string(&m.recipients)?,
                m.raw,
                now()
            ],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    pub(crate) fn meeting_mail(&self, id: i64) -> Result<MeetingMailRow> {
        let row = self
            .conn
            .query_row(&format!("SELECT {COLS} FROM meeting_mail WHERE id = ?1"), [id], row_from)
            .optional()?
            .ok_or_else(|| Error::NotFound(format!("meeting message {id}")))?;
        with_recipients(row)
    }

    /// Meeting messages still to send, oldest first: for the meeting with this UID, or all.
    pub(crate) fn pending_meeting_mail(&self, event_uid: Option<&str>) -> Result<Vec<MeetingMailRow>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {COLS} FROM meeting_mail WHERE status = 'pending' AND (?1 IS NULL OR event_uid = ?1) ORDER BY id"
        ))?;
        let rows = stmt.query_map([event_uid], row_from)?;
        let rows: Vec<(MeetingMailRow, String)> = rows.collect::<rusqlite::Result<_>>()?;
        rows.into_iter().map(with_recipients).collect()
    }

    /// How many of the meeting's messages are at `status`.
    #[cfg(test)]
    pub(crate) fn count_meeting_mail(&self, event_uid: &str, status: MeetingMailStatus) -> Result<i64> {
        Ok(self.conn.query_row(
            "SELECT COUNT(*) FROM meeting_mail WHERE event_uid = ?1 AND status = ?2",
            params![event_uid, status.as_str()],
            |r| r.get(0),
        )?)
    }

    /// Whether the meeting with this UID has messages still to send.
    pub(crate) fn has_pending_meeting_mail(&self, event_uid: &str) -> Result<bool> {
        let n: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM meeting_mail WHERE status = 'pending' AND event_uid = ?1",
            [event_uid],
            |r| r.get(0),
        )?;
        Ok(n > 0)
    }

    pub(crate) fn set_meeting_mail_status(&self, id: i64, status: MeetingMailStatus, error: Option<&str>) -> Result<()> {
        self.conn.execute(
            "UPDATE meeting_mail SET status = ?2, last_error = ?3, updated_at = ?4 WHERE id = ?1",
            params![id, status.as_str(), error, now()],
        )?;
        Ok(())
    }

    /// On start: messages a previous run left mid-send may have gone, so they become
    /// unconfirmed and are never sent again by themselves. Returns them.
    pub(crate) fn settle_interrupted_meeting_mail(&self) -> Result<Vec<MeetingMailRow>> {
        self.transaction(|s| {
            let ids: Vec<i64> = {
                let mut stmt = s.conn.prepare("SELECT id FROM meeting_mail WHERE status = 'transmitting' ORDER BY id")?;
                let rows = stmt.query_map([], |r| r.get(0))?;
                rows.collect::<rusqlite::Result<_>>()?
            };
            for id in &ids {
                s.set_meeting_mail_status(*id, MeetingMailStatus::Unconfirmed, Some("OtherLook closed while sending it."))?;
            }
            ids.into_iter().map(|id| s.meeting_mail(id)).collect()
        })
    }

    /// Drops a message that mustn't go any more.
    pub(crate) fn delete_meeting_mail(&self, id: i64) -> Result<()> {
        self.conn.execute("DELETE FROM meeting_mail WHERE id = ?1", [id])?;
        Ok(())
    }

    /// Forgets meeting messages that were sent (or left unconfirmed) before `before`.
    pub(crate) fn prune_meeting_mail(&self, before: i64) -> Result<usize> {
        Ok(self.conn.execute(
            "DELETE FROM meeting_mail WHERE status IN ('sent', 'unconfirmed') AND updated_at < ?1",
            [before],
        )?)
    }
}
