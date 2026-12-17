//! The periodic background mail check on Android (`MailCheckWorker.kt`, every 15 minutes,
//! the shortest period WorkManager allows, and only with a network).
//!
//! If the app is running in this process, its engine does the work: it's asked to sync and
//! the check waits (up to [`APP_WAIT`]) for every account to finish; the app's own event
//! handling posts any notifications. Otherwise the engine is opened headless, without
//! starting its sync tasks: each account replays queued changes and syncs INBOX on a
//! connection of its own, then logs out ([`Engine::check_inboxes`]); new mail and due
//! reminders become notifications, and the engine is closed again. If the app starts
//! meanwhile, it waits for [`CHECKING`] before starting its own sync, so the two never sync
//! an account at once.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use otherlook_engine::{Engine, EngineEvent, SyncState};
use tauri::Manager;

use super::{mail_note_id, notify, reminder_note_id, Note, MAIL_CHANNEL, REMINDER_CHANNEL};

/// Held while a headless check runs; the app's start waits for it before syncing.
pub static CHECKING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// How long the running app's sync may take before the check stops waiting.
const APP_WAIT: Duration = Duration::from_secs(60);
/// How long one account's headless check may take.
const PER_ACCOUNT: Duration = Duration::from_secs(60);

/// The settings key of "Check for new mail in the background" ("false" turns it off).
pub const SETTING: &str = "android.backgroundCheck";

/// Whether the background check is on: it is unless the user turned it off.
pub fn enabled(value: Option<&str>) -> bool {
    value != Some("false")
}

/// Runs one background check; returns a line for the log.
pub fn check(data_dir: &Path) -> String {
    if let Some(engine) = super::app().and_then(|app| app.try_state::<Arc<Engine>>().map(|e| e.inner().clone())) {
        return tauri::async_runtime::block_on(sync_running_app(engine));
    }
    let Ok(_checking) = CHECKING.try_lock() else {
        return "a check is already running".into();
    };
    let db = data_dir.join("otherlook.db");
    if !db.exists() {
        return "no mail database yet".into();
    }
    crate::logging::init(&data_dir.join("otherlook.log"));
    log::info!("background check starting; {}", super::tls_status());
    let outcome = tauri::async_runtime::block_on(headless(data_dir, &db));
    log::info!("background check: {outcome}");
    outcome
}

/// The app is running (perhaps frozen in the background until this job woke it): post
/// any reminders that came due, ask its engine to sync and wait for every account to finish.
async fn sync_running_app(engine: Arc<Engine>) -> String {
    let reminded = reminders(&engine);
    let accounts: Vec<i64> = {
        let store = engine.store();
        let s = store.lock().unwrap_or_else(|e| e.into_inner());
        s.list_accounts().map(|a| a.into_iter().map(|a| a.id).collect()).unwrap_or_default()
    };
    let mut events = engine.subscribe();
    engine.nudge_sync(None);
    let mut waiting: Vec<i64> = accounts;
    let finished = tokio::time::timeout(APP_WAIT, async {
        while !waiting.is_empty() {
            match events.recv().await {
                Ok(EngineEvent::SyncStatus { account_id, status: SyncState::Idle { .. } | SyncState::Error { .. } }) => {
                    waiting.retain(|a| *a != account_id)
                }
                Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
    })
    .await;
    match finished {
        Ok(()) => format!("synced by the running app; posted {reminded} reminder(s)"),
        Err(_) => format!("asked the running app to sync; it was still going; posted {reminded} reminder(s)"),
    }
}

/// No app running: open the engine without its sync tasks, check each account's INBOX,
/// notify, close.
async fn headless(data_dir: &Path, db: &Path) -> String {
    let dir = data_dir.to_path_buf();
    let engine = match Engine::new_scoped(db, |scope| crate::android_keystore::secrets(&dir, scope)) {
        Ok(e) => e,
        Err(e) => return format!("couldn't open the mail database: {e}"),
    };
    let setting = {
        let store = engine.store();
        let s = store.lock().unwrap_or_else(|e| e.into_inner());
        s.get_setting(SETTING).ok().flatten()
    };
    let mut posted = reminders(&engine);
    if !enabled(setting.as_deref()) {
        // Reminders still come; the periodic mail check stays off.
        super::set_background_check(false);
        return format!("mail check turned off in Options; posted {posted} reminder(s)");
    }
    let mut events = engine.subscribe();
    let outcomes = engine.check_inboxes(PER_ACCOUNT).await;
    while let Ok(event) = events.try_recv() {
        if let EngineEvent::NewMail { account_id, count, latest_subject, latest_from, latest_id } = event {
            let (title, body) = crate::new_mail_text(count, &latest_subject, &latest_from);
            let note = Note {
                id: mail_note_id(account_id),
                channel: MAIL_CHANNEL,
                title: &title,
                body: &body,
                open_kind: "message",
                open_id: latest_id,
            };
            posted += usize::from(notify(&note));
        }
    }
    let failed: Vec<String> =
        outcomes.iter().filter_map(|(id, r)| r.as_ref().err().map(|e| format!("account {id}: {e}"))).collect();
    let mut line = format!("checked {} account(s), posted {posted} notification(s)", outcomes.len());
    if !failed.is_empty() {
        line.push_str(&format!("; {}", failed.join("; ")));
    }
    line
}

/// Reminders that fell due since the last check (the app's own check while it runs, or
/// the last background one), then a wake-up booked for the next one.
fn reminders(engine: &Engine) -> usize {
    let (due, next) = {
        let store = engine.store();
        let s = store.lock().unwrap_or_else(|e| e.into_inner());
        let now = chrono::Utc::now().timestamp();
        (crate::dav_commands::due_reminders(&s), otherlook_engine::dav::ops::next_reminder(&s, now))
    };
    match next {
        Ok(next) => super::schedule_reminder_wakeup(next),
        Err(e) => log::warn!("background check: next reminder: {e}"),
    }
    let due = match due {
        Ok(d) => d,
        Err(e) => {
            log::warn!("background check: reminders: {e}");
            return 0;
        }
    };
    let mut posted = 0;
    for r in due {
        if let otherlook_engine::dav_model::DavEvent::Reminder { title, at, event_id, task_id } = r {
            let body = crate::dav_commands::reminder_text(&title, at);
            let (kind, id) = match (event_id, task_id) {
                (Some(id), _) => ("event", id),
                (None, Some(id)) => ("task", id),
                (None, None) => ("event", 0),
            };
            let note = Note {
                id: reminder_note_id(event_id, task_id),
                channel: REMINDER_CHANNEL,
                title: "OtherLook",
                body: &body,
                open_kind: kind,
                open_id: id,
            };
            posted += usize::from(notify(&note));
        }
    }
    posted
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn background_check_is_on_unless_turned_off() {
        assert!(enabled(None));
        assert!(enabled(Some("true")));
        assert!(enabled(Some("")));
        assert!(!enabled(Some("false")));
    }
}
