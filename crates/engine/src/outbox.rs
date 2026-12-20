//! Send Later: messages built when they're scheduled, kept in the `outbox` table, and sent
//! by the engine's scheduler when their time comes, the way Send sends (SMTP, then a copy
//! in Sent).
//!
//! Nothing is ever sent twice. A message is claimed (`sending`) in the same transaction
//! that counts the attempt, marked `transmitting` just before the message itself goes to
//! the server, `sent` once the server took it, then removed after its Sent copy. A message
//! a previous run left mid-way is looked for in Sent before anything else: found, it went;
//! not found and only `sending`, it never reached the server and goes now; not found but
//! `transmitting`, nobody can say, so it waits in the Outbox marked "may have been sent" for
//! the user to decide.
//!
//! Two copies of OtherLook on one database (the single-instance guard failing, a second
//! profile) mustn't send the same message either. Each scheduler has a random token of its
//! own, recorded when it claims a message, with a heartbeat refreshed while it sends; a
//! message mid-send is only taken as abandoned when it isn't this scheduler's and its
//! heartbeat is more than [`STALE_AFTER`] old.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::Notify;

use crate::model::*;
use crate::store::{NewOutbox, OutboxRow, OutboxStage, Store};
use crate::sync::{self, Shared};
use crate::{mime, ops, smtp, snooze, Error, Result};

/// How often the scheduler looks for snoozes to wake and messages to send.
pub(crate) const TICK: Duration = Duration::from_secs(1);
/// Tries before a message that keeps failing is left in the Outbox as failed.
pub(crate) const MAX_ATTEMPTS: u32 = 5;
/// A message due more than this long before the scheduler started was due while OtherLook
/// was closed: it's "sent late".
const LATE_AFTER: i64 = 5;
/// Wait before looking in Sent again when the server couldn't be reached.
const CHECK_RETRY: i64 = 60;
/// A message found more than this long past its time (OtherLook was closed, or the
/// computer asleep) isn't sent then: it's held for the user ([`OutboxStage::HeldOverdue`]).
pub(crate) const HOLD_AFTER: i64 = 6 * 3600;
/// How often a scheduler sending a message says it still is.
const HEARTBEAT: Duration = Duration::from_secs(30);
/// A message mid-send whose sender hasn't said so for this long (seconds) was abandoned.
pub(crate) const STALE_AFTER: i64 = 120;

type NowFn = Arc<dyn Fn() -> i64 + Send + Sync>;

/// The scheduler's idea of now (Unix seconds). Tests replace it.
#[derive(Clone)]
pub(crate) struct Clock(Arc<Mutex<Option<NowFn>>>);

impl Clock {
    pub fn system() -> Clock {
        Clock(Arc::new(Mutex::new(None)))
    }

    pub fn now(&self) -> i64 {
        match self.test_fn() {
            Some(f) => f(),
            None => crate::store::now(),
        }
    }

    /// Unix milliseconds: the system clock's, or a test clock's seconds times 1000.
    pub fn now_ms(&self) -> i64 {
        match self.test_fn() {
            Some(f) => f().saturating_mul(1000),
            None => chrono::Utc::now().timestamp_millis(),
        }
    }

    pub fn set(&self, f: NowFn) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = Some(f);
    }

    fn test_fn(&self) -> Option<NowFn> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

/// "Name <email>" list of the To and Cc recipients, names where known.
fn to_display(draft: &Draft) -> String {
    draft
        .to
        .iter()
        .chain(&draft.cc)
        .map(|a| match a.name.as_deref().map(str::trim) {
            Some(n) if !n.is_empty() => n.to_string(),
            _ => a.email.trim().to_string(),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Builds the message as Send would (`raw`, without Bcc) and as a draft (`draft_raw`, for
/// Edit) and puts it in the Outbox for `send_at`. Returns its id.
pub(crate) fn schedule(
    s: &Store,
    draft: &Draft,
    from: &Address,
    extra: &[(String, String, Vec<u8>)],
    originals: &[&[u8]],
    send_at: i64,
    now: i64,
) -> Result<i64> {
    let recipients = mime::envelope_recipients(draft);
    if recipients.is_empty() {
        return Err(Error::Invalid("Add at least one recipient".into()));
    }
    let raw = mime::build_with_originals(draft, from, extra, originals, false)?;
    let draft_raw = mime::build_with_originals(draft, from, extra, originals, true)?;
    let message_id = mime::parse(&raw).message_id;
    s.insert_outbox(
        &NewOutbox {
            account_id: draft.account_id,
            raw,
            draft_raw,
            envelope_from: from.email.clone(),
            recipients,
            message_id,
            subject: draft.subject.trim().to_string(),
            to_display: to_display(draft),
            send_at,
        },
        now,
    )
}

/// What to do with a message after a send attempt.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum AfterSend {
    /// It went: file the Sent copy and remove it.
    Sent,
    /// Try again at this time.
    Retry(i64),
    /// Leave it in the Outbox as failed.
    GiveUp,
    /// It may have gone: leave it as unconfirmed, never retried by itself.
    Unconfirmed,
}

/// Wait before the next try after `attempts` failed ones: 1, 2, 4, 8 minutes...
pub(crate) fn backoff(attempts: u32) -> i64 {
    60 * (1i64 << attempts.saturating_sub(1).min(5))
}

pub(crate) fn after_send(result: &Result<()>, attempts: u32, now: i64) -> AfterSend {
    match result {
        Ok(()) => AfterSend::Sent,
        Err(Error::Smtp(m)) if m == smtp::UNCONFIRMED => AfterSend::Unconfirmed,
        // A bad address or no recipients won't get better by waiting.
        Err(Error::Invalid(_)) => AfterSend::GiveUp,
        Err(_) if attempts >= MAX_ATTEMPTS => AfterSend::GiveUp,
        Err(_) => AfterSend::Retry(now + backoff(attempts)),
    }
}

/// What to do with a message a previous run left mid-send, once Sent has been searched.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AfterCheck {
    /// It's in Sent: it went. Remove it.
    WasSent,
    /// The server took it but the Sent copy may be missing: file it, then remove it.
    FileSentCopy,
    /// It never reached the server: send it.
    Send,
    /// It may have gone: leave it for the user.
    Unconfirmed,
}

pub(crate) fn after_check(stage: OutboxStage, in_sent: bool) -> AfterCheck {
    match (in_sent, stage) {
        (true, _) => AfterCheck::WasSent,
        (false, OutboxStage::Sent) => AfterCheck::FileSentCopy,
        (false, OutboxStage::Transmitting) => AfterCheck::Unconfirmed,
        (false, _) => AfterCheck::Send,
    }
}

fn subject_of(row: &OutboxRow) -> String {
    let s = row.subject.trim();
    format!("\u{201c}{}\u{201d}", if s.is_empty() { "(no subject)" } else { s })
}

/// "08:00" today, "Tue 08:00" otherwise, in the machine's zone.
fn clock_time(unix: i64, now: i64) -> String {
    use chrono::{Local, TimeZone};
    let (Some(t), Some(n)) = (Local.timestamp_opt(unix, 0).single(), Local.timestamp_opt(now, 0).single()) else {
        return String::new();
    };
    if t.date_naive() == n.date_naive() {
        t.format("%H:%M").to_string()
    } else {
        t.format("%a %-d %b %H:%M").to_string()
    }
}

/// The scheduler's outbox side. Runs until aborted.
pub(crate) async fn run(sh: Shared, clock: Clock, poke: Arc<Notify>, nudge: Arc<dyn Fn(i64) + Send + Sync>) {
    let started = clock.now();
    // This scheduler's token: what it claims is its own, never taken for abandoned by it.
    let owner = uuid::Uuid::new_v4().simple().to_string();
    match sh.with_store(|s| s.mark_outbox_for_check(&owner, started - STALE_AFTER, true)) {
        Ok(0) => {}
        Ok(n) => {
            log::info!("outbox: {n} message(s) were mid-send when OtherLook stopped; checking Sent");
            sh.emit(EngineEvent::OutboxChanged);
        }
        Err(e) => log::error!("outbox: {e}"),
    }
    let mut tick = tokio::time::interval(TICK);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = tick.tick() => {}
            _ = poke.notified() => {}
        }
        if let Err(e) = pass(&sh, &clock, started, &owner, &nudge).await {
            log::warn!("outbox: {e}");
        }
    }
}

/// "Fri 08:00" within the last week, "Fri 30 Oct 08:00" before that, in the machine's zone.
fn due_time(unix: i64, now: i64) -> String {
    use chrono::{Local, TimeZone};
    let Some(t) = Local.timestamp_opt(unix, 0).single() else { return String::new() };
    if now - unix < 6 * 86_400 {
        t.format("%a %H:%M").to_string()
    } else {
        t.format("%a %-d %b %H:%M").to_string()
    }
}

/// Holds the messages that are long overdue (see [`HOLD_AFTER`]) and says so.
fn hold_overdue(sh: &Shared, now: i64) -> Result<()> {
    let held = sh.with_store(|s| s.hold_overdue_outbox(now, now - HOLD_AFTER))?;
    for row in &held {
        log::info!("outbox: {} was due at {} and is long overdue; held for the user", row.id, row.send_at);
        sh.emit(EngineEvent::Notice {
            account_id: row.account_id,
            message: format!(
                "A scheduled message ({}) was due on {} and hasn't been sent. Send it now or edit it.",
                subject_of(row),
                due_time(row.send_at, now)
            ),
        });
    }
    if !held.is_empty() {
        sh.emit(EngineEvent::OutboxChanged);
    }
    Ok(())
}

/// One look at the Outbox: checks first, then every message that's due (holding the ones
/// that are long overdue instead).
async fn pass(sh: &Shared, clock: &Clock, started: i64, owner: &str, nudge: &Arc<dyn Fn(i64) + Send + Sync>) -> Result<()> {
    let now = clock.now();
    // Another scheduler on this database that stopped mid-send.
    if sh.with_store(|s| s.mark_outbox_for_check(owner, now - STALE_AFTER, false))? > 0 {
        log::info!("outbox: a message was left mid-send by another OtherLook that has stopped; checking Sent");
        sh.emit(EngineEvent::OutboxChanged);
    }
    for row in sh.with_store(|s| s.outbox_to_check(now))? {
        check_one(sh, clock, row, nudge).await?;
    }
    hold_overdue(sh, now)?;
    while let Some(row) = sh.with_store(|s| s.claim_due_outbox(now, owner))? {
        sh.emit(EngineEvent::OutboxChanged);
        let _alive = Heartbeat::start(sh, clock, row.id, owner);
        send_one(sh, clock, row, started, nudge).await?;
        sh.emit(EngineEvent::OutboxChanged);
    }
    Ok(())
}

/// Refreshes a claimed message's `claimed_at` every [`HEARTBEAT`] until dropped (the send
/// finished, or the scheduler was stopped).
struct Heartbeat(tokio::task::JoinHandle<()>);

impl Heartbeat {
    fn start(sh: &Shared, clock: &Clock, id: i64, owner: &str) -> Heartbeat {
        let (store, clock, owner) = (sh.store.clone(), clock.clone(), owner.to_string());
        Heartbeat(tokio::spawn(async move {
            let mut every = tokio::time::interval(HEARTBEAT);
            every.tick().await;
            loop {
                every.tick().await;
                let s = store.lock().unwrap_or_else(|e| e.into_inner());
                if let Err(e) = s.touch_outbox(id, &owner, clock.now()) {
                    log::warn!("outbox: {e}");
                }
            }
        }))
    }
}

impl Drop for Heartbeat {
    fn drop(&mut self) {
        self.0.abort();
    }
}

async fn send_one(
    sh: &Shared,
    clock: &Clock,
    row: OutboxRow,
    started: i64,
    nudge: &Arc<dyn Fn(i64) + Send + Sync>,
) -> Result<()> {
    let id = row.id;
    let account = sh.with_store(|s| s.get_account(row.account_id))?;
    let now = clock.now();
    let raw = mime::redate(&row.raw, now);
    let store = sh.store.clone();
    let mark = move || {
        let s = store.lock().unwrap_or_else(|e| e.into_inner());
        s.set_outbox_transmitting(id, now)
    };
    let result = sh.send_smtp(&account, &row.envelope_from, &row.recipients, &raw, &mark).await;
    let subject = subject_of(&row);
    match after_send(&result, row.attempts, clock.now()) {
        AfterSend::Sent => {
            sh.with_store(|s| s.set_outbox_stage(id, OutboxStage::Sent))?;
            log::info!("outbox: sent {id}");
            if let Err(e) = sync::append_sent(sh, &account, &raw).await {
                log::warn!("outbox: couldn't save the Sent copy of {id}: {e}");
                sh.emit(EngineEvent::ActionFailed {
                    account_id: account.id,
                    message: format!("{subject} was sent, but a copy couldn't be saved to Sent: {e}"),
                });
            }
            sh.with_store(|s| s.delete_outbox(id))?;
            mark_replied(sh, mime::parse_skeleton(&row.raw).in_reply_to.as_deref(), Some(now), &**nudge);
            if row.send_at + LATE_AFTER < started {
                sh.emit(EngineEvent::Notice {
                    account_id: account.id,
                    message: format!(
                        "Sent late: {subject} was due at {} while OtherLook was closed.",
                        clock_time(row.send_at, now)
                    ),
                });
            }
            nudge(account.id);
        }
        AfterSend::Unconfirmed => {
            let e = result.err().map(|e| e.to_string()).unwrap_or_default();
            sh.with_store(|s| s.update_outbox(id, OutboxStage::Unconfirmed, Some(&e), None, false))?;
            sh.emit(EngineEvent::ActionFailed {
                account_id: account.id,
                message: format!(
                    "{subject} may or may not have been sent: {e} It's still in the Outbox; check with the recipients before choosing Send Now."
                ),
            });
        }
        AfterSend::GiveUp => {
            let e = result.err().map(|e| e.to_string()).unwrap_or_default();
            sh.with_store(|s| s.update_outbox(id, OutboxStage::Failed, Some(&e), None, false))?;
            sh.emit(EngineEvent::ActionFailed {
                account_id: account.id,
                message: format!("Couldn't send {subject}: {e} It's in the Outbox; choose Send Now to try again."),
            });
        }
        AfterSend::Retry(at) => {
            let e = result.err().map(|e| e.to_string()).unwrap_or_default();
            sh.with_store(|s| s.update_outbox(id, OutboxStage::Scheduled, Some(&e), Some(at), false))?;
            sh.emit(EngineEvent::ActionFailed {
                account_id: account.id,
                message: format!(
                    "Couldn't send {subject} yet: {e} It's in the Outbox, and OtherLook will try again at {}.",
                    clock_time(at, now)
                ),
            });
        }
    }
    Ok(())
}

/// After a reply has gone: marks the message it answered (Message-ID `in_reply_to`) as
/// replied, here and on the server, sent at `at` if that's known. A failure is only logged:
/// the reply itself went.
pub(crate) fn mark_replied(sh: &Shared, in_reply_to: Option<&str>, at: Option<i64>, nudge: &dyn Fn(i64)) {
    let Some(mid) = in_reply_to else { return };
    match sh.with_store(|s| ops::mark_answered(s, mid, at)) {
        Ok(changed) if !changed.is_empty() => {
            let mut accounts: Vec<i64> = changed.iter().map(|(a, _)| *a).collect();
            accounts.sort_unstable();
            accounts.dedup();
            sh.emit(EngineEvent::MessagesChanged { folder_ids: changed.into_iter().map(|(_, f)| f).collect() });
            for a in accounts {
                nudge(a);
            }
        }
        Ok(_) => {}
        Err(e) => log::warn!("couldn't mark the message replied to as answered: {e}"),
    }
}

/// A message a previous run left mid-send: is it in Sent?
async fn check_one(sh: &Shared, clock: &Clock, row: OutboxRow, nudge: &Arc<dyn Fn(i64) + Send + Sync>) -> Result<()> {
    let id = row.id;
    let account = sh.with_store(|s| s.get_account(row.account_id))?;
    let found = match row.message_id.as_deref() {
        Some(mid) => sync::in_sent(sh, &account, mid).await,
        None => Ok(false),
    };
    let found = match found {
        Ok(f) => f,
        Err(e) => {
            log::info!("outbox: can't look in Sent for {id} yet: {e}");
            let at = clock.now() + CHECK_RETRY;
            sh.with_store(|s| s.update_outbox(id, row.stage, Some(&e.message()), Some(at), true))?;
            return Ok(());
        }
    };
    let subject = subject_of(&row);
    let decision = after_check(row.stage, found);
    log::info!("outbox: {id} left {:?} by the last run; {decision:?}", row.stage);
    match decision {
        AfterCheck::WasSent | AfterCheck::FileSentCopy => {
            // As it went: dated when it was transmitted (older rows don't know; as stored).
            let sent = row.transmitted_at.map_or_else(|| row.raw.clone(), |t| mime::redate(&row.raw, t));
            if decision == AfterCheck::FileSentCopy {
                if let Err(e) = sync::append_sent(sh, &account, &sent).await {
                    sh.emit(EngineEvent::ActionFailed {
                        account_id: account.id,
                        message: format!("{subject} was sent, but a copy couldn't be saved to Sent: {e}"),
                    });
                }
            }
            sh.with_store(|s| s.delete_outbox(id))?;
            // Without a transmit time (a row from an older version) the reading pane dates the
            // reply by its Sent copy.
            mark_replied(sh, mime::parse_skeleton(&row.raw).in_reply_to.as_deref(), row.transmitted_at, &**nudge);
            sh.emit(EngineEvent::Notice {
                account_id: account.id,
                message: format!("{subject} was sent before OtherLook closed."),
            });
            nudge(account.id);
        }
        AfterCheck::Send => {
            sh.with_store(|s| s.update_outbox(id, OutboxStage::Scheduled, None, None, false))?;
        }
        AfterCheck::Unconfirmed => {
            let why = "OtherLook closed while sending it, and it isn't in Sent Items.";
            sh.with_store(|s| s.update_outbox(id, OutboxStage::Unconfirmed, Some(why), None, false))?;
            sh.emit(EngineEvent::ActionFailed {
                account_id: account.id,
                message: format!(
                    "{subject} may or may not have been sent: {why} It's still in the Outbox; check with the recipients before choosing Send Now."
                ),
            });
        }
    }
    sh.emit(EngineEvent::OutboxChanged);
    Ok(())
}

/// The scheduler's snooze side: wakes due snoozes every [`TICK`]. Runs until aborted.
pub(crate) async fn run_snoozes(sh: Shared, clock: Clock) {
    let mut tick = tokio::time::interval(TICK);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        let now = clock.now();
        match sh.with_store(|s| snooze::wake_due(s, now)) {
            Ok(woken) => announce(&sh, &woken),
            Err(e) => log::warn!("snooze: {e}"),
        }
    }
}

/// MessagesChanged for the folders, then NewMail per account, as for mail that arrives.
fn announce(sh: &Shared, woken: &[snooze::Woken]) {
    if woken.is_empty() {
        return;
    }
    let mut folder_ids: Vec<i64> = Vec::new();
    for w in woken {
        for f in &w.folder_ids {
            if !folder_ids.contains(f) {
                folder_ids.push(*f);
            }
        }
    }
    sh.emit(EngineEvent::MessagesChanged { folder_ids });
    let mut accounts: Vec<i64> = Vec::new();
    for w in woken {
        if !accounts.contains(&w.account_id) {
            accounts.push(w.account_id);
        }
    }
    for account_id in accounts {
        let mine: Vec<&snooze::Woken> = woken.iter().filter(|w| w.account_id == account_id).collect();
        let latest = mine[mine.len() - 1];
        log::info!("snooze: {} message(s) back in the Inbox of account {account_id}", mine.len());
        sh.emit(EngineEvent::NewMail {
            account_id,
            count: mine.len() as u32,
            latest_subject: latest.subject.clone(),
            latest_from: latest.from.clone(),
            latest_id: latest.id,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::tests::setup;

    const NOW: i64 = 1_800_000_000;
    const OWNER: &str = "this-scheduler";

    fn draft(account_id: i64) -> Draft {
        Draft {
            account_id,
            to: vec![Address { name: Some("Bob".into()), email: "bob@x.example".into() }],
            cc: vec![Address { name: None, email: "carol@x.example".into() }],
            bcc: vec![Address { name: None, email: "dave@x.example".into() }],
            subject: " Later ".into(),
            body_html: "<p>Hi</p>".into(),
            body_text: "Hi".into(),
            ..Draft::default()
        }
    }

    fn me() -> Address {
        Address { name: Some("Quinn".into()), email: "quinn@owner.example".into() }
    }

    #[test]
    fn outbox_schedule_builds_like_send_and_keeps_bcc_for_edit() {
        let (s, a, _, _) = setup();
        let id = schedule(&s, &draft(a), &me(), &[], &[], NOW + 3600, NOW).unwrap();
        let row = s.outbox_row(id).unwrap();
        assert_eq!(row.recipients, vec!["bob@x.example", "carol@x.example", "dave@x.example"]);
        assert_eq!(row.envelope_from, "quinn@owner.example");
        let raw = String::from_utf8_lossy(&row.raw).to_lowercase();
        assert!(!raw.contains("bcc:"), "the copy that's sent has no Bcc");
        assert!(String::from_utf8_lossy(&row.draft_raw).to_lowercase().contains("bcc:"));
        assert_eq!(row.message_id, mime::parse(&row.raw).message_id);
        assert!(row.message_id.is_some());
        let item = s.outbox_item(id).unwrap();
        assert_eq!((item.subject.as_str(), item.to_display.as_str()), ("Later", "Bob, carol@x.example"));
        assert_eq!((item.send_at, item.created_at, item.status), (NOW + 3600, NOW, OutboxStatus::Scheduled));

        let mut nobody = draft(a);
        nobody.to.clear();
        nobody.cc.clear();
        nobody.bcc.clear();
        assert!(matches!(schedule(&s, &nobody, &me(), &[], &[], NOW, NOW), Err(Error::Invalid(_))));
    }

    #[test]
    fn outbox_claims_only_due_messages_once() {
        let (s, a, _, _) = setup();
        let soon = schedule(&s, &draft(a), &me(), &[], &[], NOW + 10, NOW).unwrap();
        let later = schedule(&s, &draft(a), &me(), &[], &[], NOW + 100, NOW).unwrap();
        assert!(s.claim_due_outbox(NOW + 9, OWNER).unwrap().is_none());
        let row = s.claim_due_outbox(NOW + 10, OWNER).unwrap().unwrap();
        assert_eq!((row.id, row.stage, row.attempts), (soon, OutboxStage::Sending, 1));
        // Claimed: not handed out again, and not changeable while it's going.
        assert!(s.claim_due_outbox(NOW + 50, OWNER).unwrap().is_none());
        assert!(matches!(s.take_outbox(soon), Err(Error::Invalid(_))));
        assert!(matches!(s.reschedule_outbox(soon, NOW), Err(Error::Invalid(_))));
        assert_eq!(s.outbox_item(soon).unwrap().status, OutboxStatus::Sending);
        // A retry waits for its time.
        s.update_outbox(soon, OutboxStage::Scheduled, Some("offline"), Some(NOW + 70), false).unwrap();
        assert!(s.claim_due_outbox(NOW + 69, OWNER).unwrap().is_none());
        assert_eq!(s.claim_due_outbox(NOW + 70, OWNER).unwrap().unwrap().attempts, 2);
        assert_eq!(s.claim_due_outbox(NOW + 100, OWNER).unwrap().unwrap().id, later);
    }

    #[test]
    fn outbox_send_now_edit_and_cancel() {
        let (s, a, _, _) = setup();
        let id = schedule(&s, &draft(a), &me(), &[], &[], NOW + 3600, NOW).unwrap();
        s.update_outbox(id, OutboxStage::Failed, Some("nope"), None, false).unwrap();
        assert_eq!(s.outbox_item(id).unwrap().status, OutboxStatus::Failed);
        s.reschedule_outbox(id, NOW + 5).unwrap();
        let item = s.outbox_item(id).unwrap();
        assert_eq!((item.status, item.send_at, item.last_error.as_deref(), item.attempts), (OutboxStatus::Scheduled, NOW + 5, None, 0));
        let row = s.take_outbox(id).unwrap();
        assert_eq!(row.id, id);
        assert!(matches!(s.outbox_item(id), Err(Error::NotFound(_))));
        assert!(s.list_outbox().unwrap().is_empty());
    }

    #[test]
    fn outbox_restart_checks_whatever_was_mid_send() {
        let (s, a, _, _) = setup();
        let waiting = schedule(&s, &draft(a), &me(), &[], &[], NOW, NOW).unwrap();
        let claimed = schedule(&s, &draft(a), &me(), &[], &[], NOW, NOW).unwrap();
        let going = schedule(&s, &draft(a), &me(), &[], &[], NOW, NOW).unwrap();
        let gone = schedule(&s, &draft(a), &me(), &[], &[], NOW, NOW).unwrap();
        s.set_outbox_stage(claimed, OutboxStage::Sending).unwrap();
        s.set_outbox_transmitting(going, NOW - 5).unwrap();
        s.set_outbox_transmitting(gone, NOW - 9).unwrap();
        s.set_outbox_stage(gone, OutboxStage::Sent).unwrap();
        assert_eq!(s.mark_outbox_for_check(OWNER, NOW, true).unwrap(), 3);
        let rows = s.outbox_to_check(NOW).unwrap();
        let ids: Vec<i64> = rows.iter().map(|r| r.id).collect();
        assert_eq!(ids, vec![claimed, going, gone]);
        // When each began transmitting, if it got that far.
        let at: Vec<Option<i64>> = rows.iter().map(|r| r.transmitted_at).collect();
        assert_eq!(at, vec![None, Some(NOW - 5), Some(NOW - 9)]);
        assert_eq!(s.outbox_row(going).unwrap().stage, OutboxStage::Transmitting);
        // Nothing waiting for a check is claimed, or changeable.
        assert_eq!(s.claim_due_outbox(NOW, OWNER).unwrap().unwrap().id, waiting);
        assert!(s.claim_due_outbox(NOW, OWNER).unwrap().is_none());
        s.update_outbox(going, OutboxStage::Transmitting, Some("offline"), Some(NOW + 60), true).unwrap();
        assert!(matches!(s.take_outbox(going), Err(Error::Invalid(_))));
        assert_eq!(s.outbox_to_check(NOW + 59).unwrap().len(), 2);
        assert_eq!(s.outbox_to_check(NOW + 60).unwrap().len(), 3);
    }

    #[test]
    fn outbox_decisions() {
        let unconfirmed: Result<()> = Err(Error::Smtp(smtp::UNCONFIRMED.into()));
        let offline: Result<()> = Err(Error::Smtp("Couldn't reach smtp.x:465 (timed out)".into()));
        let bad: Result<()> = Err(Error::Invalid("\"x\" isn't a valid email address".into()));
        assert_eq!(after_send(&Ok(()), 1, NOW), AfterSend::Sent);
        assert_eq!(after_send(&unconfirmed, 1, NOW), AfterSend::Unconfirmed);
        assert_eq!(after_send(&bad, 1, NOW), AfterSend::GiveUp);
        assert_eq!(after_send(&offline, 1, NOW), AfterSend::Retry(NOW + 60));
        assert_eq!(after_send(&offline, 3, NOW), AfterSend::Retry(NOW + 240));
        assert_eq!(after_send(&offline, MAX_ATTEMPTS, NOW), AfterSend::GiveUp);
        assert_eq!(backoff(40), 60 * 32);

        assert_eq!(after_check(OutboxStage::Sending, true), AfterCheck::WasSent);
        assert_eq!(after_check(OutboxStage::Transmitting, true), AfterCheck::WasSent);
        assert_eq!(after_check(OutboxStage::Sent, false), AfterCheck::FileSentCopy);
        assert_eq!(after_check(OutboxStage::Sending, false), AfterCheck::Send);
        assert_eq!(after_check(OutboxStage::Transmitting, false), AfterCheck::Unconfirmed);
    }

    /// The engine's scheduler, driven by a fake clock, with no server at all: snoozes wake
    /// when the clock says so, and a send that's due is tried (and, with no password saved,
    /// put back for a retry and reported).
    #[tokio::test(flavor = "multi_thread")]
    async fn outbox_scheduler_follows_the_injected_clock() {
        use std::sync::atomic::{AtomicI64, Ordering};
        let dir = tempfile::tempdir().unwrap();
        let engine = crate::Engine::new(&dir.path().join("o.db"), Arc::new(crate::MemorySecrets::new())).unwrap();
        let t = Arc::new(AtomicI64::new(NOW));
        let tc = t.clone();
        engine.set_clock(Arc::new(move || tc.load(Ordering::SeqCst)));
        let (a, inbox, id) = {
            let store = engine.store();
            let s = store.lock().unwrap();
            let a = s.insert_account(&crate::store::tests::account_input("a@x.example")).unwrap().id;
            let inbox = s.upsert_folder(a, "INBOX", "Inbox", Some("/"), Some(FolderRole::Inbox)).unwrap();
            let m = crate::store::tests::msg(a, inbox, Some(1), "z@x", ("Zoe", "z@x.example"), "Wake me", "x", 1);
            let id = s.upsert_message(&m).unwrap();
            s.set_read(&[id], true).unwrap();
            (a, inbox, id)
        };
        let folder_of = |id: i64| engine.store().lock().unwrap().get_message(id).unwrap().summary;
        engine.snooze(&[id], NOW + 100).unwrap();
        let item = engine.schedule_send(draft(a), NOW + 200).await.unwrap();
        let mut events = engine.subscribe();
        engine.start();

        tokio::time::sleep(TICK * 2).await;
        assert_ne!(folder_of(id).folder_id, inbox, "not yet");
        assert_eq!(engine.outbox().unwrap()[0].status, OutboxStatus::Scheduled);

        t.store(NOW + 100, Ordering::SeqCst);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            match tokio::time::timeout_at(deadline, events.recv()).await.expect("NewMail for the woken message") {
                Ok(EngineEvent::NewMail { account_id, count, latest_subject, .. }) => {
                    assert_eq!((account_id, count, latest_subject.as_str()), (a, 1, "Wake me"));
                    break;
                }
                _ => continue,
            }
        }
        let m = folder_of(id);
        assert_eq!(m.folder_id, inbox);
        assert!(!m.is_read);
        assert_eq!(engine.snoozes().unwrap()[0].woken_at, Some(NOW + 100));
        assert_eq!(engine.outbox().unwrap()[0].attempts, 0, "the send isn't due yet");

        t.store(NOW + 200, Ordering::SeqCst);
        loop {
            match tokio::time::timeout_at(deadline, events.recv()).await.expect("the failed send reported") {
                Ok(EngineEvent::ActionFailed { message, .. }) => {
                    assert!(message.starts_with("Couldn't send \u{201c}Later\u{201d} yet: No password"), "{message}");
                    break;
                }
                _ => continue,
            }
        }
        let after = engine.outbox().unwrap();
        assert_eq!(after.len(), 1, "kept in the Outbox");
        assert_eq!((after[0].id, after[0].status, after[0].attempts), (item.id, OutboxStatus::Scheduled, 1));
        assert_eq!(after[0].next_attempt, Some(NOW + 200 + 60));
        engine.shutdown();
    }

    #[test]
    fn outbox_long_overdue_is_held_not_sent() {
        let (s, a, _, _) = setup();
        let old = schedule(&s, &draft(a), &me(), &[], &[], NOW - HOLD_AFTER - 60, NOW - 86_400).unwrap();
        let late = schedule(&s, &draft(a), &me(), &[], &[], NOW - HOLD_AFTER + 60, NOW - 86_400).unwrap();
        let future = schedule(&s, &draft(a), &me(), &[], &[], NOW + 60, NOW).unwrap();
        let checking = schedule(&s, &draft(a), &me(), &[], &[], NOW - 2 * HOLD_AFTER, NOW - 86_400).unwrap();
        s.update_outbox(checking, OutboxStage::Scheduled, None, None, true).unwrap();
        let held = s.hold_overdue_outbox(NOW, NOW - HOLD_AFTER).unwrap();
        assert_eq!(held.iter().map(|r| r.id).collect::<Vec<_>>(), vec![old], "only the one over six hours late");
        let item = s.outbox_item(old).unwrap();
        assert_eq!((item.status, item.attempts), (OutboxStatus::HeldOverdue, 0));
        // Held: never claimed; the one less late still goes (late); the future one waits.
        assert_eq!(s.claim_due_outbox(NOW, OWNER).unwrap().unwrap().id, late);
        assert!(s.claim_due_outbox(NOW, OWNER).unwrap().is_none());
        assert!(s.hold_overdue_outbox(NOW, NOW - HOLD_AFTER).unwrap().is_empty(), "held once");
        assert_eq!(s.outbox_item(future).unwrap().status, OutboxStatus::Scheduled);
        // Send Now: scheduled for now, and claimed.
        s.reschedule_outbox(old, NOW).unwrap();
        assert_eq!(s.claim_due_outbox(NOW, OWNER).unwrap().unwrap().id, old);
        // Edit and Don't Send can take a held one.
        let again = schedule(&s, &draft(a), &me(), &[], &[], NOW - HOLD_AFTER - 1, NOW - 86_400).unwrap();
        s.hold_overdue_outbox(NOW, NOW - HOLD_AFTER).unwrap();
        assert_eq!(s.take_outbox(again).unwrap().id, again);
    }

    /// The scheduler finds a message long overdue when it starts: held and announced, not
    /// sent, until Send Now.
    #[tokio::test(flavor = "multi_thread")]
    async fn outbox_scheduler_holds_long_overdue_until_send_now() {
        use std::sync::atomic::{AtomicI64, Ordering};
        let dir = tempfile::tempdir().unwrap();
        let engine = crate::Engine::new(&dir.path().join("o.db"), Arc::new(crate::MemorySecrets::new())).unwrap();
        let t = Arc::new(AtomicI64::new(NOW));
        let tc = t.clone();
        engine.set_clock(Arc::new(move || tc.load(Ordering::SeqCst)));
        let a = engine.store().lock().unwrap().insert_account(&crate::store::tests::account_input("a@x.example")).unwrap().id;
        let item = engine.schedule_send(draft(a), NOW + 60).await.unwrap();
        // OtherLook was closed overnight.
        t.store(NOW + 60 + HOLD_AFTER + 1, Ordering::SeqCst);
        let mut events = engine.subscribe();
        engine.start();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            match tokio::time::timeout_at(deadline, events.recv()).await.expect("the hold announced") {
                Ok(EngineEvent::Notice { account_id, message }) => {
                    assert_eq!(account_id, a);
                    assert!(message.starts_with("A scheduled message (\u{201c}Later\u{201d}) was due on "), "{message}");
                    assert!(message.ends_with(" and hasn't been sent. Send it now or edit it."), "{message}");
                    break;
                }
                Ok(EngineEvent::ActionFailed { message, .. }) => panic!("tried to send it: {message}"),
                _ => continue,
            }
        }
        tokio::time::sleep(TICK * 2).await;
        let held = engine.outbox().unwrap();
        assert_eq!((held[0].id, held[0].status, held[0].attempts), (item.id, OutboxStatus::HeldOverdue, 0));

        // Send Now: it's tried (and with no password saved, put back for a retry).
        engine.send_scheduled_now(item.id).unwrap();
        loop {
            match tokio::time::timeout_at(deadline, events.recv()).await.expect("the send tried") {
                Ok(EngineEvent::ActionFailed { message, .. }) => {
                    assert!(message.starts_with("Couldn't send \u{201c}Later\u{201d} yet"), "{message}");
                    break;
                }
                _ => continue,
            }
        }
        assert_eq!(engine.outbox().unwrap()[0].attempts, 1);
        engine.shutdown();
    }

    /// Only a message whose sender has stopped is taken as abandoned: not this scheduler's
    /// own, not one another scheduler is still sending (its heartbeat is fresh).
    #[test]
    fn outbox_mid_send_is_only_reclaimed_from_a_stopped_sender() {
        let (s, a, _, _) = setup();
        let mine = schedule(&s, &draft(a), &me(), &[], &[], NOW - 40, NOW - 100).unwrap();
        let theirs = schedule(&s, &draft(a), &me(), &[], &[], NOW - 30, NOW - 100).unwrap();
        let gone = schedule(&s, &draft(a), &me(), &[], &[], NOW - 20, NOW - 100).unwrap();
        let older = schedule(&s, &draft(a), &me(), &[], &[], NOW - 10, NOW - 100).unwrap();
        assert_eq!(s.claim_due_outbox(NOW, OWNER).unwrap().unwrap().id, mine);
        assert_eq!(s.claim_due_outbox(NOW, "another").unwrap().unwrap().id, theirs);
        assert_eq!(s.claim_due_outbox(NOW, "stopped").unwrap().unwrap().id, gone);
        s.touch_outbox(gone, "stopped", NOW - STALE_AFTER - 60).unwrap();
        // Claimed by a version without owners.
        s.set_outbox_stage(older, OutboxStage::Transmitting).unwrap();
        assert_eq!(s.mark_outbox_for_check(OWNER, NOW - STALE_AFTER, false).unwrap(), 2);
        let ids: Vec<i64> = s.outbox_to_check(NOW).unwrap().iter().map(|r| r.id).collect();
        assert_eq!(ids, vec![gone, older]);
        // The other scheduler keeps sending: its heartbeat keeps it.
        s.touch_outbox(theirs, "another", NOW + 100).unwrap();
        s.touch_outbox(theirs, "someone else", NOW + 1000).unwrap();
        // (At NOW + 100 + STALE_AFTER - 1: the heartbeat is just under two minutes old.)
        assert_eq!(s.mark_outbox_for_check(OWNER, NOW + 100 - 1, false).unwrap(), 0);
        // Then it stops: taken once its heartbeat is two minutes old. Never this one's own.
        assert_eq!(s.mark_outbox_for_check(OWNER, NOW + 100 + 1, false).unwrap(), 1);
        assert_eq!(s.mark_outbox_for_check(OWNER, NOW + 10_000, true).unwrap(), 3, "a restart looks again at all but its own");
        assert!(!s.outbox_to_check(NOW + 10_000).unwrap().iter().any(|r| r.id == mine));
    }

    /// Two engines on one database: while one is sending a message (its SMTP server is
    /// slow to answer), the other starting up leaves it alone; once the first has stopped
    /// and its heartbeat is old, the other takes it over and looks for it in Sent.
    #[tokio::test(flavor = "multi_thread")]
    async fn outbox_two_engines_never_take_each_others_sends() {
        use crate::SecretStore;
        use std::sync::atomic::{AtomicI64, Ordering};
        // An SMTP server that takes the connection and never says hello.
        let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = silent.local_addr().unwrap().port();
        let held = Arc::new(Mutex::new(Vec::new()));
        let keep = held.clone();
        tokio::spawn(async move {
            while let Ok((c, _)) = silent.accept().await {
                keep.lock().unwrap().push(c);
            }
        });
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("two.db");
        let secrets = Arc::new(crate::MemorySecrets::new());
        let t = Arc::new(AtomicI64::new(NOW));
        let clock = {
            let t = t.clone();
            move || -> Arc<dyn Fn() -> i64 + Send + Sync> {
                let t = t.clone();
                Arc::new(move || t.load(Ordering::SeqCst))
            }
        };
        let first = crate::Engine::new(&db, secrets.clone()).unwrap();
        first.set_clock(clock());
        let mut input = crate::store::tests::account_input("a@x.example");
        (input.smtp_host, input.smtp_port, input.smtp_security) = ("127.0.0.1".into(), port, Security::None);
        (input.imap_host, input.imap_port, input.imap_security) = ("127.0.0.1".into(), 1, Security::None);
        let a = first.store().lock().unwrap().insert_account(&input).unwrap().id;
        secrets.set(a, "secret").unwrap();
        let item = first.schedule_send(draft(a), NOW).await.unwrap();
        first.start();
        let needs_check = |e: &crate::Engine| -> bool {
            e.store().lock().unwrap().conn.query_row("SELECT needs_check FROM outbox WHERE id = ?1", [item.id], |r| r.get(0)).unwrap()
        };
        let stage = |e: &crate::Engine| -> String {
            e.store().lock().unwrap().conn.query_row("SELECT status FROM outbox WHERE id = ?1", [item.id], |r| r.get(0)).unwrap()
        };
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        let owner = |e: &crate::Engine| -> Option<String> {
            e.store().lock().unwrap().conn.query_row("SELECT owner FROM outbox WHERE id = ?1", [item.id], |r| r.get(0)).unwrap()
        };
        while stage(&first) != "sending" {
            assert!(tokio::time::Instant::now() < deadline, "the first engine claims it");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let owner_a = owner(&first);
        assert!(owner_a.is_some());

        // The second starts while the first is still sending: it leaves the message alone.
        let second = crate::Engine::new(&db, secrets.clone()).unwrap();
        second.set_clock(clock());
        second.start();
        tokio::time::sleep(TICK * 3).await;
        assert_eq!((stage(&second), needs_check(&second)), ("sending".to_string(), false), "not taken from a live sender");
        assert_eq!(owner(&second), owner_a);

        // The first stops mid-send; two minutes on, the second takes it over: it looks in
        // Sent (there's none, and the first never got past the server's greeting), then
        // sends it under its own token.
        first.shutdown();
        drop(first);
        t.store(NOW + STALE_AFTER + 5, Ordering::SeqCst);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while owner(&second) == owner_a {
            assert!(tokio::time::Instant::now() < deadline, "the second engine takes it over");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(stage(&second), "sending");
        assert_eq!(second.outbox().unwrap()[0].attempts, 2, "one try each");
        second.shutdown();
    }

    #[tokio::test]
    async fn outbox_clock_can_be_replaced() {
        let clock = Clock::system();
        assert!((clock.now() - crate::store::now()).abs() <= 1);
        clock.set(Arc::new(|| NOW));
        assert_eq!(clock.now(), NOW);
    }
}
