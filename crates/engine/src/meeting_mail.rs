//! Sending the mail about meetings the user organises. Saving a meeting
//! ([`crate::dav::meetings::save_meeting`]) works out every message it calls for, builds
//! them and keeps them in the `meeting_mail` table in the same transaction that writes the
//! event. They go from here, oldest first, each marked as it goes, so:
//!
//! - a send that fails part-way is finished by trying again ("Send Update" with nothing else
//!   changed, or the next start), which sends only what hasn't gone, exactly as it was
//!   worked out: nothing is worked out again from the event, which by then has the change;
//! - a message the server took without confirming it (`smtp::UNCONFIRMED`), or one that was
//!   going when OtherLook stopped, may have gone: it's marked unconfirmed and never sent
//!   again by itself.

use std::sync::Arc;

use crate::model::EngineEvent;
use crate::store::{MeetingMailRow, MeetingMailStatus};
use crate::sync::{self, Shared};
use crate::{smtp, Error};

/// Sent and unconfirmed messages are kept this long (for the log), then forgotten.
const KEEP_FOR: i64 = 30 * 86_400;

/// What a round of sending came to.
#[derive(Debug, Default)]
pub(crate) struct Outcome {
    /// Addresses sent an invitation or update.
    pub invited: Vec<String>,
    /// Addresses sent a cancellation.
    pub cancelled: Vec<String>,
    /// Addresses whose message may or may not have gone (never sent again by itself).
    pub unconfirmed: Vec<String>,
    /// Why a message couldn't be sent; it and the later ones for that meeting wait.
    pub error: Option<Error>,
    /// Accounts something went from (their Sent folders changed).
    pub accounts: Vec<i64>,
}

/// Sends the meeting mail still to go: for the meeting with this UID, or every meeting's.
/// A meeting whose message fails keeps it and its later ones for the next try; the other
/// meetings' mail still goes.
pub(crate) async fn send_pending(sh: &Shared, event_uid: Option<&str>) -> Outcome {
    let _one_at_a_time = sh.meeting_lock.lock().await;
    let mut out = Outcome::default();
    let rows = match sh.with_store(|s| s.pending_meeting_mail(event_uid)) {
        Ok(r) => r,
        Err(e) => {
            out.error = Some(e);
            return out;
        }
    };
    let mut stuck: Vec<String> = Vec::new();
    for row in rows {
        if stuck.contains(&row.event_uid) {
            continue;
        }
        // An invitation or update to a meeting that has since been deleted or cancelled
        // mustn't go. (A cancellation still does: it's true, and the person it's for may
        // still think they're invited.)
        if row.method != "CANCEL" {
            match sh.with_store(|s| s.event_id_by_uid(&row.event_uid)) {
                Ok(None) => {
                    log::info!("meeting mail {}: the meeting is gone; not sending its {}", row.id, row.method);
                    if let Err(e) = sh.with_store(|s| s.delete_meeting_mail(row.id)) {
                        log::warn!("meeting mail {}: {e}", row.id);
                    }
                    continue;
                }
                Ok(Some(_)) => {}
                Err(e) => {
                    stuck.push(row.event_uid.clone());
                    out.error.get_or_insert(e);
                    continue;
                }
            }
        }
        if let Err(e) = send_one(sh, &row, &mut out).await {
            log::info!("meeting mail {} ({}): {e}", row.id, row.method);
            stuck.push(row.event_uid.clone());
            out.error.get_or_insert(e);
        }
    }
    out
}

/// Sends one queued message and marks how it went. An error means it's still to go.
async fn send_one(sh: &Shared, row: &MeetingMailRow, out: &mut Outcome) -> crate::Result<()> {
    let account = sh.with_store(|s| s.get_account(row.account_id))?;
    let id = row.id;
    let store = sh.store.clone();
    let mark = move || {
        let s = store.lock().unwrap_or_else(|e| e.into_inner());
        s.set_meeting_mail_status(id, MeetingMailStatus::Transmitting, None)
    };
    match sh.send_smtp(&account, &row.envelope_from, &row.recipients, &row.raw, &mark).await {
        Ok(()) => {
            sh.with_store(|s| s.set_meeting_mail_status(id, MeetingMailStatus::Sent, None))?;
            log::info!("meeting mail {id}: {} sent to {} recipient(s)", row.method, row.recipients.len());
            if row.method == "CANCEL" {
                out.cancelled.extend(row.recipients.iter().cloned());
            } else {
                out.invited.extend(row.recipients.iter().cloned());
            }
            if !out.accounts.contains(&account.id) {
                out.accounts.push(account.id);
            }
            if let Err(e) = sync::append_sent(sh, &account, &row.raw).await {
                log::warn!("meeting mail {id}: couldn't save the Sent copy: {e}");
                sh.emit(EngineEvent::ActionFailed {
                    account_id: account.id,
                    message: format!("\u{201c}{}\u{201d} was sent, but a copy couldn't be saved to Sent: {e}", row.subject),
                });
            }
            Ok(())
        }
        Err(Error::Smtp(m)) if m == smtp::UNCONFIRMED => {
            sh.with_store(|s| s.set_meeting_mail_status(id, MeetingMailStatus::Unconfirmed, Some(&m)))?;
            log::warn!("meeting mail {id}: the server didn't confirm it; it won't be sent again by itself");
            out.unconfirmed.extend(row.recipients.iter().cloned());
            Ok(())
        }
        Err(e) => {
            // Refused before or at the message itself: it didn't go.
            sh.with_store(|s| s.set_meeting_mail_status(id, MeetingMailStatus::Pending, Some(&e.to_string())))?;
            Err(e)
        }
    }
}

/// On start: messages a previous run left mid-send become unconfirmed (and are reported),
/// old records are forgotten, then whatever is still to go is sent.
pub(crate) async fn run_at_start(sh: Shared, nudge: Arc<dyn Fn(i64) + Send + Sync>) {
    match sh.with_store(|s| {
        s.prune_meeting_mail(crate::store::now() - KEEP_FOR)?;
        s.settle_interrupted_meeting_mail()
    }) {
        Ok(rows) => {
            for row in rows {
                sh.emit(EngineEvent::ActionFailed {
                    account_id: row.account_id,
                    message: format!(
                        "\u{201c}{}\u{201d} may or may not have been sent to {}: OtherLook closed while sending it. It won't be sent again by itself; check Sent Items before choosing Send Update.",
                        row.subject,
                        row.recipients.join(", ")
                    ),
                });
            }
        }
        Err(e) => log::warn!("meeting mail: {e}"),
    }
    let waiting = match sh.with_store(|s| s.pending_meeting_mail(None)) {
        Ok(rows) => rows,
        Err(e) => {
            log::warn!("meeting mail: {e}");
            return;
        }
    };
    if waiting.is_empty() {
        return;
    }
    log::info!("meeting mail: {} message(s) still to send from the last run", waiting.len());
    let out = send_pending(&sh, None).await;
    for a in &out.accounts {
        nudge(*a);
    }
    if let Some(e) = &out.error {
        let account_id = waiting[0].account_id;
        sh.emit(EngineEvent::ActionFailed {
            account_id,
            message: format!("Some meeting invitations or updates still couldn't be sent: {e} Open the meeting and choose Send Update to try again."),
        });
    } else if !out.invited.is_empty() || !out.cancelled.is_empty() {
        sh.emit(EngineEvent::Notice {
            account_id: waiting[0].account_id,
            message: "Meeting invitations and updates that couldn't be sent earlier have now gone.".into(),
        });
    }
    if !out.unconfirmed.is_empty() {
        sh.emit(EngineEvent::ActionFailed {
            account_id: waiting[0].account_id,
            message: unconfirmed_text(&out.unconfirmed),
        });
    }
}

/// What the user is told about messages that may or may not have gone.
pub(crate) fn unconfirmed_text(to: &[String]) -> String {
    format!(
        "The server didn't confirm the meeting message to {} was sent, so it may have gone. OtherLook won't send it again by itself; check Sent Items or ask them before sending another update.",
        to.join(", ")
    )
}