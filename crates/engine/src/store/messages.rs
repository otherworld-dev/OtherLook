//! Message rows: storing synced mail, listing, reading, full-text search and the local
//! mutations used by `crate::ops`.

use std::collections::HashSet;

use base64::Engine as _;
use rusqlite::types::Value;
use rusqlite::{params, params_from_iter, OptionalExtension, Row, ToSql};

use super::{role_from_str, Store};
use crate::model::*;
use crate::{Error, Result};

const SUMMARY_COLS: &str = "m.id, m.account_id, m.folder_id, m.subject, m.from_name, m.from_email,
    m.to_display, m.date, m.snippet, m.is_read, m.is_flagged, m.is_draft, m.has_attachments,
    m.size, m.thread_id, m.is_answered";
/// How many columns [`SUMMARY_COLS`] has: a query's own columns come after them.
const SUMMARY_LEN: usize = 16;

fn summary_from_row(r: &Row) -> rusqlite::Result<MessageSummary> {
    Ok(MessageSummary {
        id: r.get(0)?,
        account_id: r.get(1)?,
        folder_id: r.get(2)?,
        subject: r.get(3)?,
        from_name: r.get(4)?,
        from_email: r.get(5)?,
        to_display: r.get(6)?,
        date: r.get(7)?,
        snippet: r.get(8)?,
        is_read: r.get(9)?,
        is_flagged: r.get(10)?,
        is_draft: r.get(11)?,
        has_attachments: r.get(12)?,
        size: r.get(13)?,
        thread_id: r.get(14)?,
        is_answered: r.get(15)?,
    })
}

/// Where a message lives, captured before a local change (used by ops).
#[derive(Debug, Clone)]
pub(crate) struct Location {
    pub id: i64,
    pub account_id: i64,
    pub folder_id: i64,
    pub folder_path: String,
    pub folder_role: Option<FolderRole>,
    pub target: ActionTarget,
}

/// "Alice, bob@x.example": names where known, else addresses.
fn display_list(addrs: &[Address]) -> String {
    addrs
        .iter()
        .map(|a| match a.name.as_deref().map(str::trim) {
            Some(n) if !n.is_empty() => n.to_string(),
            _ => a.email.clone(),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Builds an FTS5 MATCH expression: every whitespace-separated word quoted (so user input
/// can't inject FTS syntax), prefix-matched, and ANDed. `None` when there is nothing to match.
pub(crate) fn fts_query(text: &str) -> Option<String> {
    let terms: Vec<String> = text
        .split_whitespace()
        .filter(|t| t.chars().any(char::is_alphanumeric))
        .map(|t| format!("\"{}\"*", t.replace('"', "\"\"")))
        .collect();
    if terms.is_empty() {
        None
    } else {
        Some(terms.join(" AND "))
    }
}

/// Escapes `%`, `_` and `\` for a `LIKE ... ESCAPE '\'` pattern.
fn like_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if matches!(c, '%' | '_' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// SQLite `LIMIT` value: 0 means no limit.
fn sql_limit(limit: u32) -> i64 {
    if limit == 0 {
        -1
    } else {
        limit as i64
    }
}

/// Replaces `cid:` references to inline image parts with `data:` URIs.
fn inline_cid_images(html: &str, raw: &[u8]) -> String {
    use mail_parser::MimeHeaders;
    let Some(msg) = mail_parser::MessageParser::default().parse(raw) else {
        return html.to_string();
    };
    let mut out = html.to_string();
    for part in &msg.parts {
        let Some(cid) = part.content_id() else { continue };
        if part.contents().is_empty() {
            continue; // left out of a partly downloaded message
        }
        let cid = cid.trim().trim_start_matches('<').trim_end_matches('>');
        // This runs after sanitising, so only substitute values that can't break out of
        // an attribute: a conservative cid charset and a fixed list of image types.
        let cid_safe = cid
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._@$-+=%".contains(c));
        if cid.is_empty() || !cid_safe || !out.contains(&format!("cid:{cid}")) {
            continue;
        }
        let Some(ct) = part.content_type() else { continue };
        if !ct.ctype().eq_ignore_ascii_case("image") {
            continue;
        }
        let subtype = ct.subtype().unwrap_or("png").to_ascii_lowercase();
        let subtype = match subtype.as_str() {
            "png" | "jpeg" | "jpg" | "gif" | "webp" | "bmp" => subtype,
            _ => "png".to_string(),
        };
        let mime = format!("image/{subtype}");
        let data = format!(
            "data:{mime};base64,{}",
            base64::engine::general_purpose::STANDARD.encode(part.contents())
        );
        // A sanitiser may have parked it as a "remote" image; it isn't one.
        out = out.replace(
            &format!("data-remote-src=\"cid:{cid}\""),
            &format!("src=\"{data}\""),
        );
        out = out.replace(&format!("cid:{cid}"), &data);
    }
    out
}

fn opt_name(name: String) -> Option<String> {
    if name.trim().is_empty() {
        None
    } else {
        Some(name)
    }
}

impl Store {
    /// Stores a synced (or locally created) message and returns its id.
    ///
    /// Matches an existing row on `(folder_id, uid)`; failing that, a row in the same folder
    /// with no uid and the same Message-ID (a local move waiting for sync) is adopted and
    /// given the uid; otherwise a new row is inserted. The raw message is stored when given.
    pub fn upsert_message(&self, m: &NewMessage) -> Result<i64> {
        self.upsert_message_with(m, crate::partial::COMPLETE)
    }

    /// Like [`Store::upsert_message`] for a partly downloaded message: `m.raw` is a skeleton
    /// ([`crate::partial`]) and `partial` how complete it is. If the row it lands on already
    /// has the whole message (a local move being adopted), that is kept, and the message
    /// stored as parsed from it.
    pub fn upsert_partial_message(&self, m: &NewMessage, partial: u8) -> Result<i64> {
        self.upsert_message_with(m, partial)
    }

    fn upsert_message_with(&self, m: &NewMessage, partial: u8) -> Result<i64> {
        self.transaction(|s| {
            let mut existing: Option<i64> = None;
            let p = &m.parsed;
            if let Some(uid) = m.uid {
                existing = s
                    .conn
                    .query_row(
                        "SELECT id FROM messages WHERE folder_id = ?1 AND uid = ?2",
                        params![m.folder_id, uid],
                        |r| r.get(0),
                    )
                    .optional()?;
            }
            if existing.is_none() {
                if let Some(mid) = p.message_id.as_deref().filter(|x| !x.is_empty()) {
                    existing = s
                        .conn
                        .query_row(
                            "SELECT id FROM messages
                             WHERE folder_id = ?1 AND uid IS NULL AND message_id_header = ?2
                             ORDER BY id LIMIT 1",
                            params![m.folder_id, mid],
                            |r| r.get(0),
                        )
                        .optional()?;
                }
            }
            // A skeleton never replaces the whole message.
            let kept: Option<NewMessage> = match existing.filter(|_| partial != crate::partial::COMPLETE) {
                Some(id) => s.full_raw(id)?.map(|raw| NewMessage { parsed: crate::mime::parse(&raw), raw, ..m.clone() }),
                None => None,
            };
            let (m, partial) = match &kept {
                Some(k) => (k, crate::partial::COMPLETE),
                None => (m, partial),
            };
            let p = &m.parsed;

            let date = if p.date != 0 { p.date } else { m.internal_date };
            let (from_name, from_email) = match &p.from {
                Some(a) => (a.name.clone().unwrap_or_default(), a.email.clone()),
                None => (String::new(), String::new()),
            };
            let to_json = serde_json::to_string(&p.to)?;
            let cc_json = serde_json::to_string(&p.cc)?;
            let reply_to_json = serde_json::to_string(&p.reply_to)?;
            let attachments_json = serde_json::to_string(&p.attachments)?;
            let references_json = serde_json::to_string(&p.references)?;
            let to_display = display_list(&p.to);
            let has_attachments = p.attachments.iter().any(|a| !a.inline);

            let values: [&dyn ToSql; 26] = [
                &m.account_id,
                &m.folder_id,
                &m.uid,
                &p.message_id,
                &p.subject,
                &from_name,
                &from_email,
                &to_json,
                &cc_json,
                &reply_to_json,
                &to_display,
                &date,
                &p.snippet,
                &p.body_text,
                &p.body_html,
                &p.has_remote_images,
                &attachments_json,
                &has_attachments,
                &m.is_read,
                &m.is_flagged,
                &m.is_draft,
                &m.is_answered,
                &m.size,
                &p.thread_id,
                &p.in_reply_to,
                &references_json,
            ];

            let id = match existing {
                Some(id) => {
                    let mut args: Vec<&dyn ToSql> = values.to_vec();
                    args.push(&id);
                    s.conn.execute(
                        "UPDATE messages SET account_id = ?1, folder_id = ?2, uid = ?3,
                            message_id_header = ?4, subject = ?5, from_name = ?6, from_email = ?7,
                            to_json = ?8, cc_json = ?9, reply_to_json = ?10, to_display = ?11,
                            date = ?12, snippet = ?13, body_text = ?14, body_html = ?15,
                            has_remote_images = ?16, attachments_json = ?17, has_attachments = ?18,
                            is_read = ?19, is_flagged = ?20, is_draft = ?21, is_answered = ?22,
                            size = ?23, thread_id = ?24, in_reply_to = ?25, references_json = ?26
                         WHERE id = ?27",
                        args.as_slice(),
                    )?;
                    id
                }
                None => {
                    s.conn.execute(
                        "INSERT INTO messages (account_id, folder_id, uid, message_id_header,
                            subject, from_name, from_email, to_json, cc_json, reply_to_json,
                            to_display, date, snippet, body_text, body_html, has_remote_images,
                            attachments_json, has_attachments, is_read, is_flagged, is_draft,
                            is_answered, size, thread_id, in_reply_to, references_json)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14,
                            ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25, ?26)",
                        values.as_slice(),
                    )?;
                    let id = s.conn.last_insert_rowid();
                    s.record_addresses(p)?;
                    id
                }
            };
            if !m.raw.is_empty() {
                s.conn.execute(
                    "INSERT OR REPLACE INTO message_raw (message_id, raw, partial) VALUES (?1, ?2, ?3)",
                    params![id, m.raw, partial],
                )?;
            }
            Ok(id)
        })
    }

    /// The whole stored source of a message, or `None` if only part of it has been
    /// downloaded ([`crate::partial`]) or none is stored.
    pub fn full_raw(&self, id: i64) -> Result<Option<Vec<u8>>> {
        Ok(self
            .conn
            .query_row("SELECT raw FROM message_raw WHERE message_id = ?1 AND partial = 0", [id], |r| r.get(0))
            .optional()?)
    }

    /// The stored source and how complete it is ([`crate::partial::COMPLETE`], or a
    /// skeleton level). `NotFound` if none is stored.
    pub fn raw_with_state(&self, id: i64) -> Result<(Vec<u8>, u8)> {
        self.conn
            .query_row("SELECT raw, partial FROM message_raw WHERE message_id = ?1", [id], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .optional()?
            .ok_or_else(|| Error::NotFound(format!("raw source of message {id}")))
    }

    /// Stores the whole source of a message that was only partly downloaded, fetched on
    /// demand, and what it says: the full text, the attachments' real sizes. Headers, flags
    /// and where the message is stay as they are.
    pub fn store_full_raw(&self, id: i64, raw: &[u8], parsed: &ParsedMessage) -> Result<()> {
        self.transaction(|s| {
            let attachments_json = serde_json::to_string(&parsed.attachments)?;
            let has_attachments = parsed.attachments.iter().any(|a| !a.inline);
            let n = s.conn.execute(
                "UPDATE messages SET snippet = ?2, body_text = ?3, body_html = ?4, has_remote_images = ?5,
                    attachments_json = ?6, has_attachments = ?7
                 WHERE id = ?1",
                params![
                    id,
                    parsed.snippet,
                    parsed.body_text,
                    parsed.body_html,
                    parsed.has_remote_images,
                    attachments_json,
                    has_attachments
                ],
            )?;
            if n == 0 {
                return Err(Error::NotFound(format!("message {id}")));
            }
            s.conn.execute(
                "INSERT OR REPLACE INTO message_raw (message_id, raw, partial) VALUES (?1, ?2, 0)",
                params![id, raw],
            )?;
            Ok(())
        })
    }

    /// Counts the sender and recipients of a newly stored message for autocomplete.
    fn record_addresses(&self, p: &ParsedMessage) -> Result<()> {
        let mut seen = HashSet::new();
        let mut stmt = self.conn.prepare_cached(
            "INSERT INTO addresses (email, name, uses) VALUES (?1, ?2, 1)
             ON CONFLICT (email) DO UPDATE SET uses = uses + 1,
                name = CASE WHEN excluded.name <> '' THEN excluded.name ELSE addresses.name END",
        )?;
        for a in p.from.iter().chain(&p.to).chain(&p.cc) {
            let email = a.email.trim().to_lowercase();
            if email.is_empty() || !seen.insert(email.clone()) {
                continue;
            }
            let name = a.name.as_deref().map(str::trim).unwrap_or("");
            stmt.execute(params![email, name])?;
        }
        Ok(())
    }

    /// A page of messages from one folder, or from every Inbox when `unified_inbox` is set.
    pub fn list_messages(&self, q: &ListQuery) -> Result<Vec<MessageSummary>> {
        let mut sql = format!("SELECT {SUMMARY_COLS} FROM messages m WHERE ");
        let mut args: Vec<Value> = Vec::new();
        if q.unified_inbox {
            sql.push_str("m.folder_id IN (SELECT id FROM folders WHERE role = 'inbox')");
        } else if let Some(folder_id) = q.folder_id {
            sql.push_str("m.folder_id = ?");
            args.push(folder_id.into());
        } else {
            return Err(Error::Invalid("list_messages needs a folder_id or unified_inbox".into()));
        }
        if q.unread_only {
            sql.push_str(" AND m.is_read = 0");
        }
        if q.flagged_only {
            sql.push_str(" AND m.is_flagged = 1");
        }
        sql.push_str(match q.sort {
            SortOrder::DateDesc => " ORDER BY m.date DESC, m.id DESC",
            SortOrder::DateAsc => " ORDER BY m.date ASC, m.id ASC",
            SortOrder::Sender => {
                " ORDER BY lower(COALESCE(NULLIF(m.from_name, ''), m.from_email)), m.date DESC, m.id DESC"
            }
            SortOrder::SizeDesc => " ORDER BY m.size DESC, m.date DESC, m.id DESC",
        });
        sql.push_str(" LIMIT ? OFFSET ?");
        args.push(sql_limit(q.limit).into());
        args.push((q.offset as i64).into());
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(args), summary_from_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Full message for the reading pane. `cid:` images are inlined as `data:` URIs.
    pub fn get_message(&self, id: i64) -> Result<MessageDetail> {
        type Extra = (
            MessageSummary,
            String,
            String,
            String,
            Option<String>,
            Option<String>,
            String,
            String,
            Option<String>,
            bool,
            String,
            u8,
        );
        let row: Option<Extra> = self
            .conn
            .query_row(
                &format!(
                    "SELECT {SUMMARY_COLS}, m.to_json, m.cc_json, m.reply_to_json,
                        m.message_id_header, m.in_reply_to, m.references_json, m.body_text,
                        m.body_html, m.has_remote_images, m.attachments_json,
                        COALESCE((SELECT partial FROM message_raw WHERE message_id = m.id), 0)
                     FROM messages m WHERE m.id = ?1"
                ),
                [id],
                |r| {
                    Ok((
                        summary_from_row(r)?,
                        r.get(SUMMARY_LEN)?,
                        r.get(SUMMARY_LEN + 1)?,
                        r.get(SUMMARY_LEN + 2)?,
                        r.get(SUMMARY_LEN + 3)?,
                        r.get(SUMMARY_LEN + 4)?,
                        r.get(SUMMARY_LEN + 5)?,
                        r.get(SUMMARY_LEN + 6)?,
                        r.get(SUMMARY_LEN + 7)?,
                        r.get(SUMMARY_LEN + 8)?,
                        r.get(SUMMARY_LEN + 9)?,
                        r.get(SUMMARY_LEN + 10)?,
                    ))
                },
            )
            .optional()?;
        let Some((summary, to, cc, reply_to, message_id, in_reply_to, refs, body_text, html, remote, atts, partial)) =
            row
        else {
            return Err(Error::NotFound(format!("message {id}")));
        };
        let body_html = match html {
            Some(h) if h.contains("cid:") => {
                let raw: Option<Vec<u8>> = self
                    .conn
                    .query_row("SELECT raw FROM message_raw WHERE message_id = ?1", [id], |r| {
                        r.get(0)
                    })
                    .optional()?;
                Some(match raw {
                    Some(raw) => inline_cid_images(&h, &raw),
                    None => h,
                })
            }
            other => other,
        };
        let replied_at = if summary.is_answered { self.replied_at(id, message_id.as_deref())? } else { None };
        Ok(MessageDetail {
            from: Address {
                name: opt_name(summary.from_name.clone()),
                email: summary.from_email.clone(),
            },
            summary,
            to: serde_json::from_str(&to)?,
            cc: serde_json::from_str(&cc)?,
            reply_to: serde_json::from_str(&reply_to)?,
            message_id,
            in_reply_to,
            references: serde_json::from_str(&refs)?,
            body_text,
            body_html,
            has_remote_images: remote,
            attachments: serde_json::from_str(&atts)?,
            downloaded: partial == crate::partial::COMPLETE,
            truncated: partial == crate::partial::SKELETON_CUT,
            replied_at,
        })
    }

    /// When the user replied to a message marked answered: the time OtherLook sent the reply,
    /// or else the date of the latest reply to it in a Sent folder (one made in another mail
    /// app). None if neither is known.
    fn replied_at(&self, id: i64, message_id: Option<&str>) -> Result<Option<i64>> {
        let at: Option<i64> =
            self.conn.query_row("SELECT answered_at FROM messages WHERE id = ?1", [id], |r| r.get(0))?;
        if at.is_some() {
            return Ok(at);
        }
        let Some(mid) = message_id else { return Ok(None) };
        Ok(self.conn.query_row(
            "SELECT MAX(r.date) FROM messages r JOIN folders f ON f.id = r.folder_id
             WHERE r.in_reply_to = ?1 AND f.role = 'sent'",
            [mid],
            |r| r.get(0),
        )?)
    }

    /// The stored RFC 822 source. For a partly downloaded message that's its skeleton
    /// ([`crate::partial`]): headers, text and invitations are all there, but attachments
    /// may be empty. Use [`Store::full_raw`] (or `Engine::message_source`) for the whole.
    pub fn get_raw(&self, id: i64) -> Result<Vec<u8>> {
        self.conn
            .query_row("SELECT raw FROM message_raw WHERE message_id = ?1", [id], |r| r.get(0))
            .optional()?
            .ok_or_else(|| Error::NotFound(format!("raw source of message {id}")))
    }

    /// Every message of the same account sharing the thread id, oldest first.
    pub fn thread(&self, id: i64) -> Result<Vec<MessageSummary>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {SUMMARY_COLS} FROM messages m, messages t
             WHERE t.id = ?1 AND m.account_id = t.account_id
               AND (m.id = t.id OR (t.thread_id <> '' AND m.thread_id = t.thread_id))
             ORDER BY m.date ASC, m.id ASC"
        ))?;
        let rows: Vec<MessageSummary> =
            stmt.query_map([id], summary_from_row)?.collect::<rusqlite::Result<_>>()?;
        if rows.is_empty() {
            return Err(Error::NotFound(format!("message {id}")));
        }
        Ok(rows)
    }

    /// The stored message with this Message-ID header (with or without the angle brackets),
    /// or None. Where there are copies (Inbox and Sent, say), one outside Trash and Junk,
    /// newest first.
    pub fn message_by_message_id(&self, message_id: &str) -> Result<Option<MessageSummary>> {
        let id = message_id.trim().trim_start_matches('<').trim_end_matches('>').trim();
        if id.is_empty() {
            return Ok(None);
        }
        Ok(self
            .conn
            .query_row(
                &format!(
                    "SELECT {SUMMARY_COLS} FROM messages m JOIN folders f ON f.id = m.folder_id
                     WHERE m.message_id_header = ?1
                     ORDER BY COALESCE(f.role IN ('trash', 'junk'), 0), m.date DESC, m.id DESC LIMIT 1"
                ),
                [id],
                summary_from_row,
            )
            .optional()?)
    }

    /// The most recent mail from, to or copied to `email` (any case), newest first; drafts
    /// and Trash / Junk left out.
    pub fn recent_mail_with(&self, email: &str, limit: u32) -> Result<Vec<MessageSummary>> {
        let email = email.trim().to_lowercase();
        if email.is_empty() {
            return Ok(Vec::new());
        }
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {SUMMARY_COLS} FROM messages m JOIN folders f ON f.id = m.folder_id
             WHERE m.id IN (SELECT message_id FROM message_addresses WHERE email = ?1)
               AND m.is_draft = 0 AND COALESCE(f.role, '') NOT IN ('trash', 'junk', 'drafts')
             ORDER BY m.date DESC, m.id DESC LIMIT ?2"
        ))?;
        let rows = stmt.query_map(params![email, sql_limit(limit)], summary_from_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Full-text search with optional filters, newest first.
    pub fn search(&self, q: &SearchQuery) -> Result<Vec<MessageSummary>> {
        let mut sql = format!("SELECT {SUMMARY_COLS} FROM messages m WHERE 1 = 1");
        let mut args: Vec<Value> = Vec::new();
        if let Some(fts) = fts_query(&q.text) {
            sql.push_str(" AND m.id IN (SELECT rowid FROM messages_fts WHERE messages_fts MATCH ?)");
            args.push(fts.into());
        }
        if let Some(account_id) = q.account_id {
            sql.push_str(" AND m.account_id = ?");
            args.push(account_id.into());
        }
        if let Some(folder_id) = q.folder_id {
            sql.push_str(" AND m.folder_id = ?");
            args.push(folder_id.into());
        }
        if let Some(from) = q.from.as_deref().map(str::trim).filter(|f| !f.is_empty()) {
            let pattern = format!("%{}%", like_escape(from));
            sql.push_str(
                " AND (m.from_email LIKE ? ESCAPE '\\' OR m.from_name LIKE ? ESCAPE '\\')",
            );
            args.push(pattern.clone().into());
            args.push(pattern.into());
        }
        if let Some(since) = q.since {
            sql.push_str(" AND m.date >= ?");
            args.push(since.into());
        }
        if let Some(until) = q.until {
            sql.push_str(" AND m.date <= ?");
            args.push(until.into());
        }
        sql.push_str(" ORDER BY m.date DESC, m.id DESC LIMIT ?");
        args.push(sql_limit(q.limit).into());
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(args), summary_from_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// UIDs known locally for a folder, ascending.
    pub fn folder_uids(&self, folder_id: i64) -> Result<Vec<u32>> {
        let mut stmt = self.conn.prepare(
            "SELECT uid FROM messages WHERE folder_id = ?1 AND uid IS NOT NULL ORDER BY uid",
        )?;
        let rows = stmt.query_map([folder_id], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Drops messages that no longer exist on the server. Returns how many went.
    pub fn remove_uids(&self, folder_id: i64, uids: &[u32]) -> Result<usize> {
        self.transaction(|s| {
            let mut stmt =
                s.conn.prepare_cached("DELETE FROM messages WHERE folder_id = ?1 AND uid = ?2")?;
            let mut n = 0;
            for uid in uids {
                n += stmt.execute(params![folder_id, uid])?;
            }
            Ok(n)
        })
    }

    /// Deletes every local message of a folder, its skipped uids and its HIGHESTMODSEQ
    /// (UIDVALIDITY changed). Returns how many messages went.
    pub fn clear_folder(&self, folder_id: i64) -> Result<usize> {
        self.transaction(|s| {
            s.conn.execute("DELETE FROM skipped_uids WHERE folder_id = ?1", [folder_id])?;
            s.conn.execute("UPDATE folders SET highestmodseq = NULL WHERE id = ?1", [folder_id])?;
            Ok(s.conn.execute("DELETE FROM messages WHERE folder_id = ?1", [folder_id])?)
        })
    }

    /// Records that sync couldn't fetch (or parse) a message, so later passes leave it alone
    /// for a while instead of failing on it again.
    pub fn skip_uid(&self, folder_id: i64, uid: u32, reason: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO skipped_uids (folder_id, uid, reason, at) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (folder_id, uid) DO UPDATE SET reason = excluded.reason, at = excluded.at",
            params![folder_id, uid, reason, super::now()],
        )?;
        Ok(())
    }

    /// Skipped messages of a folder: (uid, reason, Unix seconds of the last attempt), by uid.
    pub fn skipped_uids(&self, folder_id: i64) -> Result<Vec<(u32, String, i64)>> {
        let mut stmt = self
            .conn
            .prepare("SELECT uid, reason, at FROM skipped_uids WHERE folder_id = ?1 ORDER BY uid")?;
        let rows = stmt.query_map([folder_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Forgets skipped uids (fetched after all, or gone from the server).
    pub fn unskip_uids(&self, folder_id: i64, uids: &[u32]) -> Result<()> {
        self.transaction(|s| {
            let mut stmt =
                s.conn.prepare_cached("DELETE FROM skipped_uids WHERE folder_id = ?1 AND uid = ?2")?;
            for uid in uids {
                stmt.execute(params![folder_id, uid])?;
            }
            Ok(())
        })
    }

    /// Applies server flags to a synced message. Returns true if anything changed.
    pub fn set_flags_by_uid(&self, folder_id: i64, uid: u32, flags: ServerFlags) -> Result<bool> {
        let n = self.conn.execute(
            "UPDATE messages SET is_read = ?3, is_flagged = ?4, is_answered = ?5,
                answered_at = CASE WHEN ?5 THEN answered_at END
             WHERE folder_id = ?1 AND uid = ?2 AND (is_read <> ?3 OR is_flagged <> ?4 OR is_answered <> ?5)",
            params![folder_id, uid, flags.read, flags.flagged, flags.answered],
        )?;
        Ok(n > 0)
    }

    /// Ids of every copy, in any account, of the message with this Message-ID (no angle
    /// brackets) not yet marked answered.
    pub fn unanswered_ids_by_message_id(&self, message_id: &str) -> Result<Vec<i64>> {
        let mut stmt = self.conn.prepare(
            "SELECT id FROM messages WHERE message_id_header = ?1 AND is_answered = 0 AND is_draft = 0 ORDER BY id",
        )?;
        let rows = stmt.query_map([message_id], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Ids of messages in a folder from a sender (email compared case-insensitively).
    pub fn message_ids_from_sender(&self, folder_id: i64, email: &str) -> Result<Vec<i64>> {
        let mut stmt = self.conn.prepare(
            "SELECT id FROM messages WHERE folder_id = ?1 AND from_email = ?2 COLLATE NOCASE
             ORDER BY date DESC, id DESC",
        )?;
        let rows = stmt.query_map(params![folder_id, email.trim()], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Ids of the unread messages in a folder.
    pub fn unread_ids(&self, folder_id: i64) -> Result<Vec<i64>> {
        let mut stmt =
            self.conn.prepare("SELECT id FROM messages WHERE folder_id = ?1 AND is_read = 0")?;
        let rows = stmt.query_map([folder_id], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Addresses seen in mail whose email, name, or a word of the name starts with `prefix`,
    /// most used first.
    pub fn suggest_addresses(&self, prefix: &str, limit: u32) -> Result<Vec<Address>> {
        let p = like_escape(prefix.trim());
        let mut stmt = self.conn.prepare(
            "SELECT email, name FROM addresses
             WHERE email LIKE ?1 ESCAPE '\\' OR name LIKE ?1 ESCAPE '\\' OR name LIKE ?2 ESCAPE '\\'
             ORDER BY uses DESC, email LIMIT ?3",
        )?;
        let rows = stmt.query_map(
            params![format!("{p}%"), format!("% {p}%"), sql_limit(limit)],
            |r| {
                Ok(Address {
                    email: r.get(0)?,
                    name: opt_name(r.get(1)?),
                })
            },
        )?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    // ------------------------------------------------------- local mutations

    pub fn set_read(&self, ids: &[i64], read: bool) -> Result<()> {
        self.update_each(ids, "UPDATE messages SET is_read = ?2 WHERE id = ?1", read)
    }

    pub fn set_flagged(&self, ids: &[i64], flagged: bool) -> Result<()> {
        self.update_each(ids, "UPDATE messages SET is_flagged = ?2 WHERE id = ?1", flagged)
    }

    pub fn set_answered(&self, ids: &[i64], answered: bool) -> Result<()> {
        self.update_each(
            ids,
            "UPDATE messages SET is_answered = ?2, answered_at = CASE WHEN ?2 THEN answered_at END WHERE id = ?1",
            answered,
        )
    }

    /// Records when OtherLook sent a reply to these messages (Unix seconds).
    pub fn set_answered_at(&self, ids: &[i64], at: i64) -> Result<()> {
        self.transaction(|s| {
            let mut stmt = s.conn.prepare_cached("UPDATE messages SET answered_at = ?2 WHERE id = ?1")?;
            for id in ids {
                stmt.execute(params![id, at])?;
            }
            Ok(())
        })
    }

    fn update_each(&self, ids: &[i64], sql: &str, value: bool) -> Result<()> {
        self.transaction(|s| {
            let mut stmt = s.conn.prepare_cached(sql)?;
            for id in ids {
                stmt.execute(params![id, value])?;
            }
            Ok(())
        })
    }

    /// Moves messages to another folder locally, and to its account if that's another. Their
    /// uid is cleared (the server assigns a new one); sync re-adopts them by Message-ID.
    /// Messages already there are left alone.
    pub fn move_local(&self, ids: &[i64], to_folder_id: i64) -> Result<()> {
        self.transaction(|s| {
            let dest = s.get_folder(to_folder_id)?;
            let mut stmt = s.conn.prepare_cached(
                "UPDATE messages SET folder_id = ?2, account_id = ?3, uid = NULL WHERE id = ?1 AND folder_id <> ?2",
            )?;
            for id in ids {
                stmt.execute(params![id, to_folder_id, dest.account_id])?;
            }
            Ok(())
        })
    }

    pub fn delete_local(&self, ids: &[i64]) -> Result<()> {
        self.transaction(|s| {
            let mut stmt = s.conn.prepare_cached("DELETE FROM messages WHERE id = ?1")?;
            for id in ids {
                stmt.execute([id])?;
            }
            Ok(())
        })
    }

    /// Server-side location of each message: (account id, folder path, target).
    pub fn targets(&self, ids: &[i64]) -> Result<Vec<(i64, String, ActionTarget)>> {
        Ok(self
            .locations(ids)?
            .into_iter()
            .map(|l| (l.account_id, l.folder_path, l.target))
            .collect())
    }

    /// Location of each message (duplicates dropped, input order kept). `NotFound` if any
    /// id is missing.
    pub(crate) fn locations(&self, ids: &[i64]) -> Result<Vec<Location>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT m.id, m.account_id, m.folder_id, f.path, f.role, m.uid, m.message_id_header,
                f.uidvalidity, m.size
             FROM messages m JOIN folders f ON f.id = m.folder_id WHERE m.id = ?1",
        )?;
        let mut seen = HashSet::new();
        let mut out = Vec::with_capacity(ids.len());
        for &id in ids {
            if !seen.insert(id) {
                continue;
            }
            let loc = stmt
                .query_row([id], |r| {
                    Ok(Location {
                        id: r.get(0)?,
                        account_id: r.get(1)?,
                        folder_id: r.get(2)?,
                        folder_path: r.get(3)?,
                        folder_role: r.get::<_, Option<String>>(4)?.as_deref().and_then(role_from_str),
                        target: ActionTarget {
                            uid: r.get(5)?,
                            message_id: r.get(6)?,
                            uidvalidity: r.get(7)?,
                            size: r.get::<_, Option<u32>>(8)?.filter(|s| *s > 0),
                        },
                    })
                })
                .optional()?
                .ok_or_else(|| Error::NotFound(format!("message {id}")))?;
            out.push(loc);
        }
        Ok(out)
    }
}
