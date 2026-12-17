//! Tauri commands for Nextcloud contacts, calendars and tasks (`ui/src/lib/api-dav.ts`),
//! their mail integrations, the `dav-event` forwarding and the reminder timer.
//!
//! Store work goes through `dav::ops` on the blocking pool; account and network work
//! through the engine.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use otherlook_engine::dav::ops;
use otherlook_engine::dav_model::*;
use otherlook_engine::settings_sync::RemoveScope;
use otherlook_engine::{Address, Engine, MessageSummary, Store};
use tauri::{AppHandle, Emitter, State};
#[cfg(not(target_os = "android"))]
use tauri_plugin_notification::NotificationExt;
use tauri_plugin_opener::OpenerExt;

use crate::commands::{friendly, lock, AppState, CmdResult};

/// The Tauri event every Nextcloud event is sent to the UI as.
pub const DAV_EVENT: &str = "dav-event";

/// How often due reminders are looked for.
const REMINDER_EVERY: Duration = Duration::from_secs(30);

/// Where the reminder timer remembers how far it got, so a restart doesn't repeat them.
const REMINDERS_CHECKED_KEY: &str = "reminders.lastChecked";

/// Largest picture the contact editor may read.
const MAX_PICKED_IMAGE: u64 = 5 * 1024 * 1024;

fn internal(e: impl std::fmt::Display) -> String {
    format!("Something went wrong inside OtherLook: {e}")
}

/// Runs `f` against the store on the blocking pool, holding the lock only for `f`.
async fn with_store<T, F>(engine: &Arc<Engine>, f: F) -> CmdResult<T>
where
    T: Send + 'static,
    F: FnOnce(&Store) -> otherlook_engine::Result<T> + Send + 'static,
{
    let store = engine.store();
    tauri::async_runtime::spawn_blocking(move || {
        let guard = lock(&store);
        f(&guard)
    })
    .await
    .map_err(internal)?
    .map_err(friendly)
}

fn emit(app: &AppHandle, event: &DavEvent) {
    if let Err(e) = app.emit(DAV_EVENT, event) {
        log::warn!("couldn't send {event:?} to the UI: {e}");
    }
}

/// Forwards every Nextcloud event to the UI (all windows). A lagging receiver skips ahead:
/// the UI reloads what it shows on the next event anyway.
pub fn forward_events(app: AppHandle, engine: &Engine) {
    let mut rx = engine.subscribe_dav();
    tauri::async_runtime::spawn(async move {
        use tokio::sync::broadcast::error::RecvError;
        loop {
            match rx.recv().await {
                Ok(event) => emit(&app, &event),
                Err(RecvError::Lagged(n)) => log::warn!("UI missed {n} Nextcloud events"),
                Err(RecvError::Closed) => break,
            }
        }
    });
}

// ------------------------------------------------------------------ reminders

/// Every 30 seconds, shows the reminders (VALARMs) that came due as desktop notifications
/// and `Reminder` events. How far it got is kept in the settings, so a restart neither
/// repeats them nor (within a day) misses them.
pub fn start_reminders(app: AppHandle, engine: Arc<Engine>) {
    tauri::async_runtime::spawn(async move {
        let mut tick = tokio::time::interval(REMINDER_EVERY);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            #[cfg(target_os = "android")]
            match with_store(&engine, |s| ops::next_reminder(s, chrono::Utc::now().timestamp())).await {
                Ok(next) => crate::android::schedule_reminder_wakeup(next),
                Err(e) => log::warn!("reminders: {e}"),
            }
            match with_store(&engine, due_reminders).await {
                Ok(due) => {
                    for r in due {
                        if let DavEvent::Reminder { title, at, event_id, task_id } = &r {
                            notify_reminder(&app, title, *at, *event_id, *task_id);
                        }
                        emit(&app, &r);
                    }
                }
                Err(e) => log::warn!("reminders: {e}"),
            }
        }
    });
}

/// Reminders due since the last check, recording this check first. Also used by the
/// Android background check when the app isn't running.
pub(crate) fn due_reminders(s: &Store) -> otherlook_engine::Result<Vec<DavEvent>> {
    let now = chrono::Utc::now().timestamp();
    let last = s.get_setting(REMINDERS_CHECKED_KEY)?.and_then(|v| v.trim().parse::<i64>().ok());
    s.set_setting(REMINDERS_CHECKED_KEY, &now.to_string())?;
    match last {
        Some(last) => ops::due_reminders(s, now, last),
        // First run: start from now rather than a day of old reminders.
        None => Ok(Vec::new()),
    }
}

/// "Reminder: Team sync at 14:00", for a notification.
pub(crate) fn reminder_text(title: &str, at: i64) -> String {
    let title = if title.trim().is_empty() { "(no title)" } else { title.trim() };
    format!("Reminder: {title} {}", reminder_when(at, chrono::Utc::now().timestamp(), &chrono::Local))
}

fn notify_reminder(app: &AppHandle, title: &str, at: i64, event_id: Option<i64>, task_id: Option<i64>) {
    let text = reminder_text(title, at);
    // Clicking (or tapping) the notification opens the event or task.
    let (kind, id) = match (event_id, task_id) {
        (Some(id), _) => ("event", id),
        (None, Some(id)) => ("task", id),
        (None, None) => ("event", 0),
    };
    #[cfg(target_os = "android")]
    {
        let _ = app;
        crate::android::notify(&crate::android::Note {
            id: crate::android::reminder_note_id(event_id, task_id),
            channel: crate::android::REMINDER_CHANNEL,
            title: "OtherLook",
            body: &text,
            open_kind: kind,
            open_id: id,
        });
    }
    #[cfg(not(target_os = "android"))]
    {
        let shown = app
            .notification()
            .builder()
            .title("OtherLook")
            .body(text)
            .extra(crate::OPEN_EXTRA, format!("{kind}:{id}"))
            .show();
        if let Err(e) = shown {
            log::debug!("notification failed: {e}");
        }
    }
}

/// "at 14:00", "tomorrow at 09:30", "on Wed 4 Nov at 10:00"; for an all-day item (midnight
/// UTC) "today" / "tomorrow" / "on Wed 4 Nov".
pub fn reminder_when<Tz: chrono::TimeZone>(at: i64, now: i64, tz: &Tz) -> String
where
    Tz::Offset: std::fmt::Display,
{
    use chrono::{DateTime, Utc};
    let all_day = at.rem_euclid(86_400) == 0;
    let at_dt = DateTime::<Utc>::from_timestamp(at, 0).unwrap_or_default();
    let now_dt = DateTime::<Utc>::from_timestamp(now, 0).unwrap_or_default();
    let today = now_dt.with_timezone(tz).date_naive();
    let (day, time) = if all_day {
        (at_dt.date_naive(), None)
    } else {
        let local = at_dt.with_timezone(tz);
        (local.date_naive(), Some(local.format("%H:%M").to_string()))
    };
    let diff = (day - today).num_days();
    let date = match diff {
        0 => None,
        1 => Some("tomorrow".to_string()),
        _ => Some(format!("on {}", day.format("%a %-d %b"))),
    };
    match (date, time) {
        (None, Some(t)) => format!("at {t}"),
        (Some(d), Some(t)) => format!("{d} at {t}"),
        (None, None) => "today".into(),
        (Some(d), None) => d,
    }
}

// ------------------------------------------------------------------- accounts

#[tauri::command]
pub async fn list_dav_accounts(engine: State<'_, Arc<Engine>>) -> CmdResult<Vec<DavAccount>> {
    with_store(&engine, ops::list_dav_accounts).await
}

/// Starts Nextcloud Login Flow v2 and opens the sign-in page in the system browser.
#[tauri::command]
pub async fn start_login_flow(
    app: AppHandle,
    engine: State<'_, Arc<Engine>>,
    server_url: String,
    accept_invalid_certs: Option<bool>,
) -> CmdResult<LoginFlow> {
    let flow = engine.start_login_flow_with(&server_url, accept_invalid_certs.unwrap_or(false)).await.map_err(friendly)?;
    let url = tauri::Url::parse(&flow.login_url).map_err(|_| "Nextcloud gave a sign-in address that isn't valid.".to_string())?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err("Nextcloud gave a sign-in address that isn't a web page.".into());
    }
    app.opener()
        .open_url(url.as_str(), None::<&str>)
        .map_err(|e| format!("Couldn't open the Nextcloud sign-in page: {e}"))?;
    Ok(flow)
}

#[tauri::command]
pub async fn poll_login_flow(engine: State<'_, Arc<Engine>>, flow: LoginFlow) -> CmdResult<Option<LoginFlowResult>> {
    engine.poll_login_flow(&flow).await.map_err(friendly)
}

#[tauri::command]
pub async fn test_dav_account(engine: State<'_, Arc<Engine>>, input: DavAccountInput, password: String) -> CmdResult<()> {
    engine.test_dav_account(&input, &password).await.map_err(friendly)
}

#[tauri::command]
pub async fn add_dav_account(
    engine: State<'_, Arc<Engine>>,
    input: DavAccountInput,
    password: String,
) -> CmdResult<DavAccount> {
    engine.add_dav_account(input, password).await.map_err(friendly)
}

#[tauri::command]
pub async fn remove_dav_account(
    engine: State<'_, Arc<Engine>>,
    id: i64,
    scope: Option<RemoveScope>,
) -> CmdResult<()> {
    engine.remove_dav_account_synced(id, crate::sync_commands::scope_or_default(scope)).await.map_err(friendly)
}

#[tauri::command]
pub async fn sync_dav_now(engine: State<'_, Arc<Engine>>, dav_account_id: Option<i64>) -> CmdResult<()> {
    engine.sync_dav_now(dav_account_id);
    Ok(())
}

// ---------------------------------------------------------------- collections

#[tauri::command]
pub async fn list_collections(engine: State<'_, Arc<Engine>>) -> CmdResult<Vec<Collection>> {
    with_store(&engine, ops::list_collections).await
}

#[tauri::command]
pub async fn set_collection_visible(engine: State<'_, Arc<Engine>>, id: i64, visible: bool) -> CmdResult<()> {
    with_store(&engine, move |s| ops::set_collection_visible(s, id, visible)).await
}

/// Ticks a task list in the To-Do List, apart from whether its events show in the Calendar.
#[tauri::command]
pub async fn set_collection_tasks_visible(engine: State<'_, Arc<Engine>>, id: i64, visible: bool) -> CmdResult<()> {
    with_store(&engine, move |s| ops::set_collection_tasks_visible(s, id, visible)).await
}

// ------------------------------------------------------------------- contacts

#[tauri::command]
pub async fn list_contacts(
    engine: State<'_, Arc<Engine>>,
    collection_id: Option<i64>,
    search: Option<String>,
) -> CmdResult<Vec<ContactSummary>> {
    with_store(&engine, move |s| ops::list_contacts(s, collection_id, search.as_deref())).await
}

#[tauri::command]
pub async fn get_contact(engine: State<'_, Arc<Engine>>, id: i64) -> CmdResult<Contact> {
    with_store(&engine, move |s| ops::get_contact(s, id)).await
}

#[tauri::command]
pub async fn save_contact(engine: State<'_, Arc<Engine>>, contact: Contact) -> CmdResult<i64> {
    with_store(&engine, move |s| ops::save_contact(s, &contact)).await
}

#[tauri::command]
pub async fn delete_contact(engine: State<'_, Arc<Engine>>, id: i64) -> CmdResult<()> {
    with_store(&engine, move |s| ops::delete_contact(s, id)).await
}

#[tauri::command]
pub async fn contact_groups(engine: State<'_, Arc<Engine>>) -> CmdResult<Vec<String>> {
    with_store(&engine, ops::contact_groups).await
}

// Contact groups (d1032): each changes only CATEGORIES, returns how many cards changed.

#[tauri::command]
pub async fn rename_contact_group(engine: State<'_, Arc<Engine>>, old_name: String, new_name: String) -> CmdResult<u32> {
    with_store(&engine, move |s| ops::rename_contact_group(s, &old_name, &new_name)).await
}

#[tauri::command]
pub async fn delete_contact_group(engine: State<'_, Arc<Engine>>, name: String) -> CmdResult<u32> {
    with_store(&engine, move |s| ops::delete_contact_group(s, &name)).await
}

#[tauri::command]
pub async fn add_to_group(engine: State<'_, Arc<Engine>>, ids: Vec<i64>, name: String) -> CmdResult<u32> {
    with_store(&engine, move |s| ops::add_to_group(s, &ids, &name)).await
}

#[tauri::command]
pub async fn remove_from_group(engine: State<'_, Arc<Engine>>, ids: Vec<i64>, name: String) -> CmdResult<u32> {
    with_store(&engine, move |s| ops::remove_from_group(s, &ids, &name)).await
}

/// The contact's photo as a data: URL, or None (a photo given as a web link isn't fetched).
#[tauri::command]
pub async fn contact_photo(engine: State<'_, Arc<Engine>>, id: i64) -> CmdResult<Option<String>> {
    with_store(&engine, move |s| Ok(ops::get_contact(s, id)?.photo.filter(|p| p.starts_with("data:image/"))))
        .await
}

#[tauri::command]
pub async fn contacts_for_email(engine: State<'_, Arc<Engine>>, email: String) -> CmdResult<Vec<ContactSummary>> {
    with_store(&engine, move |s| ops::contacts_for_email(s, &email)).await
}

/// The most recent mail from or to this address, newest first.
#[tauri::command]
pub async fn recent_mail_with(engine: State<'_, Arc<Engine>>, email: String, limit: u32) -> CmdResult<Vec<MessageSummary>> {
    with_store(&engine, move |s| s.recent_mail_with(&email, limit.clamp(1, 200))).await
}

// --------------------------------------------------------------------- events

#[tauri::command]
pub async fn list_events(engine: State<'_, Arc<Engine>>, from: i64, to: i64) -> CmdResult<Vec<EventOccurrence>> {
    with_store(&engine, move |s| ops::list_events(s, from, to)).await
}

#[tauri::command]
pub async fn get_event(engine: State<'_, Arc<Engine>>, id: i64, recurrence_id: Option<i64>) -> CmdResult<Event> {
    with_store(&engine, move |s| ops::get_event(s, id, recurrence_id)).await
}

#[tauri::command]
pub async fn save_event(
    engine: State<'_, Arc<Engine>>,
    event: Event,
    scope: EditScope,
    drop_changed_occurrences: Option<bool>,
) -> CmdResult<i64> {
    let drop = drop_changed_occurrences.unwrap_or(false);
    with_store(&engine, move |s| ops::save_event_with(s, &event, scope, drop)).await
}

#[tauri::command]
pub async fn delete_event(
    engine: State<'_, Arc<Engine>>,
    id: i64,
    recurrence_id: Option<i64>,
    scope: EditScope,
) -> CmdResult<()> {
    with_store(&engine, move |s| ops::delete_event(s, id, recurrence_id, scope)).await
}

// ---------------------------------------------------------------------- tasks

#[tauri::command]
pub async fn list_tasks(engine: State<'_, Arc<Engine>>, query: TaskQuery) -> CmdResult<Vec<Task>> {
    with_store(&engine, move |s| ops::list_tasks(s, &query)).await
}

#[tauri::command]
pub async fn save_task(engine: State<'_, Arc<Engine>>, task: Task) -> CmdResult<i64> {
    with_store(&engine, move |s| ops::save_task(s, &task)).await
}

#[tauri::command]
pub async fn set_task_completed(engine: State<'_, Arc<Engine>>, id: i64, completed: bool) -> CmdResult<()> {
    with_store(&engine, move |s| ops::set_task_completed(s, id, completed)).await
}

#[tauri::command]
pub async fn delete_task(engine: State<'_, Arc<Engine>>, id: i64) -> CmdResult<()> {
    with_store(&engine, move |s| ops::delete_task(s, id)).await
}

/// "Flag for follow up": a task linked to the email, in `collection_id` or the default
/// task list. Returns the task id.
#[tauri::command]
pub async fn task_from_message(
    engine: State<'_, Arc<Engine>>,
    message_id: i64,
    collection_id: Option<i64>,
    due: Option<i64>,
) -> CmdResult<i64> {
    with_store(&engine, move |s| ops::task_from_message(s, message_id, collection_id, due)).await
}

/// The stored message with this Message-ID header (a task's linked message), or None.
#[tauri::command]
pub async fn message_by_message_id(engine: State<'_, Arc<Engine>>, message_id: String) -> CmdResult<Option<MessageSummary>> {
    with_store(&engine, move |s| s.message_by_message_id(&message_id)).await
}

// ---------------------------------------------------------------- invitations

#[tauri::command]
pub async fn get_invitation(engine: State<'_, Arc<Engine>>, message_id: i64) -> CmdResult<Option<Invitation>> {
    with_store(&engine, move |s| ops::invitation_for_message(s, message_id)).await
}

pub fn parse_response(response: &str) -> CmdResult<AttendeeStatus> {
    match response {
        "accepted" => Ok(AttendeeStatus::Accepted),
        "tentative" => Ok(AttendeeStatus::Tentative),
        "declined" => Ok(AttendeeStatus::Declined),
        other => Err(format!("\"{other}\" isn't an answer to an invitation.")),
    }
}

/// Answers the invitation in an email: the calendar is updated (without Nextcloud replying
/// itself) and, with `send_reply`, a METHOD:REPLY goes to the organiser by mail.
#[tauri::command]
pub async fn respond_invitation(
    engine: State<'_, Arc<Engine>>,
    message_id: i64,
    response: String,
    collection_id: Option<i64>,
    send_reply: bool,
) -> CmdResult<()> {
    let status = parse_response(&response)?;
    engine.respond_invitation(message_id, status, collection_id, send_reply).await.map_err(friendly)
}

// ------------------------------------------------------- meetings you organise

/// Saves a meeting the user organises and mails its attendees (invitation, update or
/// cancellation for anyone taken off) as `notify` says. Nextcloud mails nobody.
#[tauri::command]
pub async fn send_meeting(
    engine: State<'_, Arc<Engine>>,
    event: Event,
    account_id: i64,
    scope: EditScope,
    notify: MeetingNotify,
) -> CmdResult<MeetingSent> {
    engine.send_meeting(event, account_id, scope, notify).await.map_err(friendly)
}

/// Cancels a meeting the user organises (or one occurrence): with `notify`, the attendees
/// are mailed a cancellation first, then it's removed from the calendar.
#[tauri::command]
pub async fn cancel_meeting(
    engine: State<'_, Arc<Engine>>,
    id: i64,
    recurrence_id: Option<i64>,
    scope: EditScope,
    notify: bool,
) -> CmdResult<()> {
    engine.cancel_meeting(id, recurrence_id, scope, notify).await.map_err(friendly)
}

/// An attendee's response in an email, for the organiser's tracking bar.
#[tauri::command]
pub async fn get_meeting_reply(engine: State<'_, Arc<Engine>>, message_id: i64) -> CmdResult<Option<MeetingReply>> {
    with_store(&engine, move |s| otherlook_engine::dav::meetings::meeting_reply_for_message(s, message_id)).await
}

/// "Update tracking": records the response in an email in the meeting.
#[tauri::command]
pub async fn track_meeting_reply(engine: State<'_, Arc<Engine>>, message_id: i64) -> CmdResult<MeetingReply> {
    with_store(&engine, move |s| otherlook_engine::dav::meetings::track_meeting_reply(s, message_id)).await
}

// --------------------------------------------------------------- contact photo

/// A picture the user chose with `pick_files`, as a data: URL for the contact editor. Only
/// picked paths, PNG / JPEG / GIF / WebP / BMP (by their bytes, not the name), up to 5 MB.
#[tauri::command]
pub async fn read_picked_image(app: AppHandle, state: State<'_, AppState>, path: String) -> CmdResult<String> {
    if !state.was_picked(&path) {
        return Err("That picture wasn't chosen through the file picker.".into());
    }
    // Android: a document, read through the content resolver into the cache first.
    #[cfg(target_os = "android")]
    if crate::commands::is_document(&path) {
        let dir = crate::commands::scratch_folder("picture");
        let _scratch = crate::commands::Scratch(vec![dir.clone()]);
        let copy = crate::android::copy_document(&app, &path, &dir, MAX_PICKED_IMAGE as i64 + 1)
            .await
            .map_err(|e| format!("Couldn't read the picture: {e}"))?;
        return tauri::async_runtime::spawn_blocking(move || read_image(&copy)).await.map_err(internal)?;
    }
    let _ = app;
    tauri::async_runtime::spawn_blocking(move || read_image(std::path::Path::new(&path)))
        .await
        .map_err(internal)?
}

pub fn read_image(path: &std::path::Path) -> CmdResult<String> {
    use std::io::Read;
    let file = std::fs::File::open(path).map_err(|e| format!("Couldn't read the picture: {e}"))?;
    let size = file.metadata().map_err(|e| format!("Couldn't read the picture: {e}"))?.len();
    if size > MAX_PICKED_IMAGE {
        return Err("That picture is too big. Choose one under 5 MB.".into());
    }
    let mut data = Vec::with_capacity(size as usize);
    file.take(MAX_PICKED_IMAGE + 1).read_to_end(&mut data).map_err(|e| format!("Couldn't read the picture: {e}"))?;
    if data.len() as u64 > MAX_PICKED_IMAGE {
        return Err("That picture is too big. Choose one under 5 MB.".into());
    }
    let mime = image_type(&data).ok_or_else(|| "Choose a picture: PNG, JPEG, GIF, WebP or BMP.".to_string())?;
    Ok(format!("data:{mime};base64,{}", base64::engine::general_purpose::STANDARD.encode(&data)))
}

/// The image type from the file's first bytes.
fn image_type(data: &[u8]) -> Option<&'static str> {
    if data.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if data.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("image/jpeg")
    } else if data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if data.len() >= 12 && &data[..4] == b"RIFF" && &data[8..12] == b"WEBP" {
        Some("image/webp")
    } else if data.starts_with(b"BM") && data.len() > 26 {
        Some("image/bmp")
    } else {
        None
    }
}

// ----------------------------------------------------------- composer suggestions

/// Contacts first (their emails or names start with the prefix), then addresses from mail
/// history, without repeating an address.
pub fn merge_suggestions(contacts: Vec<Address>, history: Vec<Address>, limit: usize) -> Vec<Address> {
    let mut seen = HashSet::new();
    contacts
        .into_iter()
        .chain(history)
        .filter(|a| !a.email.trim().is_empty() && seen.insert(a.email.trim().to_lowercase()))
        .take(limit)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reminder_wording() {
        let tz = chrono::FixedOffset::east_opt(0).unwrap();
        // Mon 2 Nov 2026, 10:00 UTC.
        let now = 1_793_613_600;
        assert_eq!(reminder_when(now + 4 * 3600, now, &tz), "at 14:00");
        assert_eq!(reminder_when(now + 23 * 3600 + 30 * 60, now, &tz), "tomorrow at 09:30");
        assert_eq!(reminder_when(now + 2 * 86_400, now, &tz), "on Wed 4 Nov at 10:00");
        // All day (midnight UTC): no time.
        assert_eq!(reminder_when(1_793_577_600, now, &tz), "today");
        assert_eq!(reminder_when(1_793_577_600 + 86_400, now, &tz), "tomorrow");
        // Local time zone applies to timed reminders.
        let plus1 = chrono::FixedOffset::east_opt(3600).unwrap();
        assert_eq!(reminder_when(now + 4 * 3600, now, &plus1), "at 15:00");
    }

    #[test]
    fn suggestions_put_contacts_first_without_repeats() {
        let a = |name: &str, email: &str| Address { name: Some(name.into()).filter(|n: &String| !n.is_empty()), email: email.into() };
        let merged = merge_suggestions(
            vec![a("Ann Contact", "ann@x.example.org"), a("Bob", "bob@x.example.org")],
            vec![a("ann", "ANN@x.example.org"), a("Carol", "carol@x.example.org"), a("", " ")],
            8,
        );
        let emails: Vec<_> = merged.iter().map(|m| m.email.as_str()).collect();
        assert_eq!(emails, ["ann@x.example.org", "bob@x.example.org", "carol@x.example.org"]);
        assert_eq!(merged[0].name.as_deref(), Some("Ann Contact"));
        assert_eq!(merge_suggestions(vec![a("A", "a@x")], vec![a("B", "b@x")], 1).len(), 1);
    }

    #[test]
    fn picked_images_are_checked_by_content_and_size() {
        let dir = tempfile::tempdir().unwrap();
        let png = dir.path().join("p.png");
        std::fs::write(&png, b"\x89PNG\r\n\x1a\nrest").unwrap();
        assert!(read_image(&png).unwrap().starts_with("data:image/png;base64,"));
        let fake = dir.path().join("fake.jpg");
        std::fs::write(&fake, b"<script>").unwrap();
        assert!(read_image(&fake).unwrap_err().contains("Choose a picture"));
        let big = dir.path().join("big.jpg");
        let mut data = vec![0xFF, 0xD8, 0xFF];
        data.resize(5 * 1024 * 1024 + 1, 0);
        std::fs::write(&big, data).unwrap();
        assert!(read_image(&big).unwrap_err().contains("too big"));
        assert_eq!(image_type(b"RIFF\0\0\0\0WEBPVP8 "), Some("image/webp"));
        assert_eq!(image_type(b"GIF89a"), Some("image/gif"));
    }

    #[test]
    fn invitation_answers() {
        assert_eq!(parse_response("accepted"), Ok(AttendeeStatus::Accepted));
        assert_eq!(parse_response("tentative"), Ok(AttendeeStatus::Tentative));
        assert_eq!(parse_response("declined"), Ok(AttendeeStatus::Declined));
        assert!(parse_response("maybe").is_err());
    }
}
