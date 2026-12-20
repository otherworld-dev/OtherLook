//! Every Tauri command the UI calls (`ui/src/lib/api.ts`). Commands are async so none of
//! them runs on the main thread; store work runs on the blocking pool.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::AtomicU32;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use otherlook_engine::settings_sync::RemoveScope;
use otherlook_engine::{
    mime, ops, Account, AccountInput, Action, Address, AttachmentInfo, ComposeContext, ComposeInit, Draft, Engine,
    EngineEvent, Error, Folder, FolderRole, ListQuery, MessageDetail, MessageSummary, NewMessage, OutgoingInput, Rule, SearchQuery,
    store, Signature, Store, Template,
};
use tauri::{AppHandle, Emitter, Manager, State, WebviewWindow};
#[cfg(not(target_os = "android"))]
use tauri_plugin_dialog::DialogExt;
use tauri_plugin_opener::OpenerExt;

use crate::{compose, files, links};

pub type CmdResult<T> = Result<T, String>;

/// The Tauri event every engine event (and every local change) is sent to the UI as.
pub const ENGINE_EVENT: &str = "engine-event";

/// How long attachments of a replaced draft are kept for the next save or send.
const DRAFT_ATTACHMENT_TTL: Duration = Duration::from_secs(24 * 60 * 60);

/// App-side state besides the engine: composer contexts and the attachments of drafts
/// that a later save replaced.
#[derive(Default)]
pub struct AppState {
    /// Composer key (from the window URL) -> what it was opened for. Kept until the window
    /// closes so a reload still works.
    compose: Mutex<HashMap<String, ComposeContext>>,
    composer_seq: AtomicU32,
    /// (draft message id, attachment index) -> the attachment. Saving a draft replaces the
    /// stored draft, but the composer still refers to the old draft's attachments; they are
    /// served from here.
    replaced: Mutex<HashMap<(i64, u32), CachedAttachment>>,
    /// Paths the user chose with Attach File, exactly as returned to the UI. Drafts may only
    /// attach these, so a compromised webview can't send arbitrary local files anywhere.
    picked: Mutex<HashSet<String>>,
    /// Thunderbird profile folders OtherLook found or the user chose, exactly as returned to
    /// the UI. The import commands only read these.
    #[cfg(not(target_os = "android"))]
    pub(crate) tb_profiles: Mutex<HashSet<String>>,
    /// What the last clicked desktop notification asked to open, until the UI takes it.
    #[cfg(not(target_os = "android"))]
    pub tapped: Mutex<Option<LaunchTarget>>,
}

impl AppState {
    /// Whether the user chose this exact path with the file picker.
    pub fn was_picked(&self, path: &str) -> bool {
        lock(&self.picked).contains(path)
    }
}

struct CachedAttachment {
    filename: String,
    mime_type: String,
    data: Vec<u8>,
    at: Instant,
}

/// Refuses any attachment path the user didn't choose through Attach File. Matching is on the
/// exact string, before any filesystem access, so an unpicked UNC path is never touched.
pub fn check_attachments(picked: &HashSet<String>, paths: &[String]) -> CmdResult<()> {
    if paths.iter().all(|p| picked.contains(p)) {
        Ok(())
    } else {
        Err("An attachment wasn't chosen through Attach File.".into())
    }
}

/// True for an Android document the user picked (a content URI) rather than a file path.
pub fn is_document(path: &str) -> bool {
    path.starts_with("content://")
}

/// Folders of copies made to build one message, removed once it's built (when dropped).
#[derive(Default)]
pub(crate) struct Scratch(pub(crate) Vec<PathBuf>);

impl Drop for Scratch {
    fn drop(&mut self) {
        for dir in &self.0 {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

/// A new, unique folder under the scratch folder ([`files::scratch_dir`]).
pub(crate) fn scratch_folder(kind: &str) -> PathBuf {
    files::scratch_dir().join("OtherLook").join(kind).join(uuid::Uuid::new_v4().simple().to_string())
}

/// Android: attachments the user picked are documents (content URIs). Copies each into the
/// app's cache through the content resolver, under its own name, and attaches the copy.
/// Does nothing elsewhere. Run [`check_attachments`] first.
pub(crate) async fn fetch_documents(app: &AppHandle, draft: &mut Draft, scratch: &mut Scratch) -> CmdResult<()> {
    if !draft.attachments.iter().any(|p| is_document(p)) {
        return Ok(());
    }
    #[cfg(target_os = "android")]
    {
        let dir = scratch_folder("outgoing");
        scratch.0.push(dir.clone());
        for (n, path) in draft.attachments.iter_mut().enumerate() {
            if is_document(path) {
                let copy = crate::android::copy_document(app, path, &dir.join(n.to_string()), -1)
                    .await
                    .map_err(|e| format!("Couldn't read an attachment: {e}"))?;
                *path = copy.to_string_lossy().into_owned();
            }
        }
        Ok(())
    }
    #[cfg(not(target_os = "android"))]
    {
        let _ = (app, scratch);
        Err("That attachment can only be read on Android.".into())
    }
}

/// What a tapped notification asked to open: a message, event or task by local id.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct LaunchTarget {
    pub kind: String,
    pub id: i64,
}

/// The event the main window hears when a notification is clicked while the app is open.
pub const LAUNCH_TARGET_EVENT: &str = "launch-target";

/// Reads "message:12" (as `Notifier.kt` keeps a tapped notification's target, and desktop
/// notifications carry theirs).
pub fn parse_launch_target(text: &str) -> Option<LaunchTarget> {
    let (kind, id) = text.split_once(':')?;
    if !matches!(kind, "message" | "event" | "task") {
        return None;
    }
    Some(LaunchTarget { kind: kind.to_string(), id: id.trim().parse().ok()? })
}

pub(crate) fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Engine errors as sentences a user can act on.
pub fn friendly(e: Error) -> String {
    match e {
        Error::NotFound(what) => format!("Couldn't find {what}. It may have been moved or deleted."),
        Error::Db(e) => format!("The local mail store had a problem: {e}"),
        Error::Io(e) => format!("Couldn't read or write a file: {e}"),
        Error::Json(e) => format!("Some stored data couldn't be read: {e}"),
        other => other.to_string(),
    }
}

pub(crate) fn internal(e: impl std::fmt::Display) -> String {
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

pub fn emit(app: &AppHandle, event: EngineEvent) {
    if let Err(e) = app.emit(ENGINE_EVENT, &event) {
        log::warn!("couldn't send {event:?} to the UI: {e}");
    }
}

fn messages_changed(app: &AppHandle, mut folder_ids: Vec<i64>) {
    let mut seen = HashSet::new();
    folder_ids.retain(|id| seen.insert(*id));
    if !folder_ids.is_empty() {
        emit(app, EngineEvent::MessagesChanged { folder_ids });
    }
}

/// Folders and accounts the given messages are in now (missing messages are skipped).
fn whereabouts(s: &Store, ids: &[i64]) -> (Vec<i64>, Vec<i64>) {
    let mut folders: Vec<i64> = Vec::new();
    let mut accounts: Vec<i64> = Vec::new();
    let mut paths: HashMap<(i64, String), Option<i64>> = HashMap::new();
    for id in ids {
        let Ok(targets) = s.targets(&[*id]) else { continue };
        for (account_id, path, _) in targets {
            let folder = paths
                .entry((account_id, path.clone()))
                .or_insert_with(|| s.folder_by_path(account_id, &path).ok().flatten().map(|f| f.id));
            if let Some(f) = folder {
                if !folders.contains(f) {
                    folders.push(*f);
                }
            }
            if !accounts.contains(&account_id) {
                accounts.push(account_id);
            }
        }
    }
    (folders, accounts)
}

fn role_folders(s: &Store, accounts: &[i64], role: FolderRole) -> Vec<i64> {
    accounts.iter().filter_map(|a| s.folder_by_role(*a, role).ok().flatten().map(|f| f.id)).collect()
}

// ------------------------------------------------------------------- accounts

#[tauri::command]
pub async fn list_accounts(engine: State<'_, Arc<Engine>>) -> CmdResult<Vec<Account>> {
    with_store(&engine, |s| s.list_accounts()).await
}

/// `smtp_password`: the outgoing server's own password, when it signs in separately.
#[tauri::command]
pub async fn test_account(
    engine: State<'_, Arc<Engine>>,
    input: AccountInput,
    password: String,
    smtp_password: Option<String>,
) -> CmdResult<()> {
    engine.test_account_with(&input, &password, smtp_password.as_deref()).await.map_err(friendly)
}

#[tauri::command]
pub async fn add_account(
    app: AppHandle,
    engine: State<'_, Arc<Engine>>,
    input: AccountInput,
    password: String,
    smtp_password: Option<String>,
) -> CmdResult<Account> {
    crate::plus_commands::check_can_add_mail_account(&engine)?;
    let account = engine.add_account_with(input, password, smtp_password).await.map_err(friendly)?;
    emit(&app, EngineEvent::FoldersChanged { account_id: account.id });
    Ok(account)
}

/// Changes only the account's outgoing server and how it signs in, once a test of the new
/// settings passes. `smtp_password` empty or missing keeps the saved outgoing password, but only
/// on the same server: see [`Engine::update_outgoing`] for when it must be typed (and for the
/// incoming sign-in, when it is the account's own password to confirm).
#[tauri::command]
pub async fn update_outgoing(
    engine: State<'_, Arc<Engine>>,
    id: i64,
    outgoing: OutgoingInput,
    smtp_password: Option<String>,
) -> CmdResult<Account> {
    engine.update_outgoing(id, outgoing, smtp_password).await.map_err(friendly)
}

/// Save the order accounts are shown in (the folder pane, pickers).
#[tauri::command]
pub async fn reorder_accounts(engine: State<'_, Arc<Engine>>, ids: Vec<i64>) -> CmdResult<()> {
    with_store(&engine, move |s| s.reorder_accounts(&ids)).await
}

#[tauri::command]
pub async fn remove_account(
    app: AppHandle,
    engine: State<'_, Arc<Engine>>,
    id: i64,
    scope: Option<RemoveScope>,
) -> CmdResult<()> {
    engine.remove_account_synced(id, crate::sync_commands::scope_or_default(scope)).await.map_err(friendly)?;
    emit(&app, EngineEvent::FoldersChanged { account_id: id });
    Ok(())
}

// ------------------------------------------------------------ folders, messages

#[tauri::command]
pub async fn list_folders(engine: State<'_, Arc<Engine>>) -> CmdResult<Vec<Folder>> {
    with_store(&engine, |s| s.list_folders(None)).await
}

#[tauri::command]
pub async fn list_messages(engine: State<'_, Arc<Engine>>, query: ListQuery) -> CmdResult<Vec<MessageSummary>> {
    with_store(&engine, move |s| s.list_messages(&query)).await
}

#[tauri::command]
pub async fn get_message(engine: State<'_, Arc<Engine>>, id: i64) -> CmdResult<MessageDetail> {
    with_store(&engine, move |s| s.get_message(id)).await
}

#[tauri::command]
pub async fn get_thread(engine: State<'_, Arc<Engine>>, id: i64) -> CmdResult<Vec<MessageSummary>> {
    with_store(&engine, move |s| s.thread(id)).await
}

#[tauri::command]
pub async fn search(engine: State<'_, Arc<Engine>>, query: SearchQuery) -> CmdResult<Vec<MessageSummary>> {
    with_store(&engine, move |s| s.search(&query)).await
}

/// One sender's messages in a folder, for Arrange by From's group headers.
#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SenderCount {
    /// Lower case.
    pub email: String,
    pub name: String,
    pub count: u32,
    pub unread: u32,
}

/// The list a bulk query covers: a folder, or every Inbox with `unified_inbox`, narrowed to
/// the unread or flagged messages as the list is. The flags are optional so older callers
/// (a folder id alone) keep working.
fn bulk_scope(
    folder_id: Option<i64>,
    unified_inbox: Option<bool>,
    unread_only: Option<bool>,
    flagged_only: Option<bool>,
) -> store::BulkScope {
    store::BulkScope {
        folder_id,
        unified_inbox: unified_inbox.unwrap_or(false),
        unread_only: unread_only.unwrap_or(false),
        flagged_only: flagged_only.unwrap_or(false),
    }
}

/// Every sender in a folder (or in All Inboxes, or only among unread or flagged messages)
/// with their message and unread counts: the whole list, not just what has loaded.
#[tauri::command]
pub async fn sender_counts(
    engine: State<'_, Arc<Engine>>,
    folder_id: Option<i64>,
    unified_inbox: Option<bool>,
    unread_only: Option<bool>,
    flagged_only: Option<bool>,
) -> CmdResult<Vec<SenderCount>> {
    let scope = bulk_scope(folder_id, unified_inbox, unread_only, flagged_only);
    let rows = with_store(&engine, move |s| s.sender_counts_in(&scope)).await?;
    Ok(rows.into_iter().map(|(email, name, count, unread)| SenderCount { email, name, count, unread }).collect())
}

/// Ids of every message in a folder (newest first), or only those from one sender: what a
/// bulk action on a whole folder or sender group works on. The same optional scope as
/// [`sender_counts`] covers All Inboxes and the Unread view.
#[tauri::command]
pub async fn folder_message_ids(
    engine: State<'_, Arc<Engine>>,
    folder_id: Option<i64>,
    from_email: Option<String>,
    unified_inbox: Option<bool>,
    unread_only: Option<bool>,
    flagged_only: Option<bool>,
) -> CmdResult<Vec<i64>> {
    let scope = bulk_scope(folder_id, unified_inbox, unread_only, flagged_only);
    with_store(&engine, move |s| s.message_ids_in(&scope, from_email.as_deref())).await
}

/// "Download this folder" (true) or stop downloading it (false): Gmail's All Mail and other
/// folders that repeat the rest aren't downloaded unless the user asks.
#[tauri::command]
pub async fn set_folder_download(engine: State<'_, Arc<Engine>>, folder_id: i64, download: bool) -> CmdResult<()> {
    let engine = engine.inner().clone();
    tauri::async_runtime::spawn_blocking(move || engine.set_folder_download(folder_id, download))
        .await
        .map_err(internal)?
        .map_err(friendly)
}

/// Fetches the rest of a message sync only partly downloaded (its attachments, or text cut
/// short) and returns it complete. Needs a connection; offline it says so.
#[tauri::command]
pub async fn download_message(engine: State<'_, Arc<Engine>>, id: i64) -> CmdResult<MessageDetail> {
    engine.download_message(id).await.map_err(friendly)
}

/// Creates a folder on the server and locally (needs a connection).
#[tauri::command]
pub async fn create_folder(
    engine: State<'_, Arc<Engine>>,
    account_id: i64,
    parent_folder_id: Option<i64>,
    name: String,
) -> CmdResult<Folder> {
    engine.create_folder(account_id, parent_folder_id, &name).await.map_err(friendly)
}

#[tauri::command]
pub async fn rename_folder(engine: State<'_, Arc<Engine>>, folder_id: i64, name: String) -> CmdResult<()> {
    engine.rename_folder(folder_id, &name).await.map_err(friendly)
}

/// Deletes a folder and everything in it for good (the UI confirms first).
#[tauri::command]
pub async fn delete_folder(engine: State<'_, Arc<Engine>>, folder_id: i64) -> CmdResult<()> {
    engine.delete_folder(folder_id).await.map_err(friendly)
}

// ------------------------------------------------------------ local-first ops

#[tauri::command]
pub async fn mark_read(app: AppHandle, engine: State<'_, Arc<Engine>>, ids: Vec<i64>, read: bool) -> CmdResult<()> {
    let folders = with_store(&engine, move |s| {
        let (folders, _) = whereabouts(s, &ids);
        ops::mark_read(s, &ids, read)?;
        Ok(folders)
    })
    .await?;
    messages_changed(&app, folders);
    Ok(())
}

#[tauri::command]
pub async fn set_flagged(app: AppHandle, engine: State<'_, Arc<Engine>>, ids: Vec<i64>, flagged: bool) -> CmdResult<()> {
    let folders = with_store(&engine, move |s| {
        let (folders, _) = whereabouts(s, &ids);
        ops::set_flagged(s, &ids, flagged)?;
        Ok(folders)
    })
    .await?;
    messages_changed(&app, folders);
    Ok(())
}

#[tauri::command]
pub async fn move_messages(
    app: AppHandle,
    engine: State<'_, Arc<Engine>>,
    ids: Vec<i64>,
    folder_id: i64,
) -> CmdResult<()> {
    // A move to another account uploads the whole message: fetch the rest of any only
    // partly downloaded first (offline, that fails with a sentence saying so).
    let cross = {
        let ids = ids.clone();
        with_store(&engine, move |s| ops::cross_account_ids(s, &ids, folder_id)).await?
    };
    for id in cross {
        engine.message_source(id).await.map_err(friendly)?;
    }
    let folders = with_store(&engine, move |s| {
        let (mut folders, _) = whereabouts(s, &ids);
        ops::move_messages(s, &ids, folder_id)?;
        folders.push(folder_id);
        Ok(folders)
    })
    .await?;
    messages_changed(&app, folders);
    Ok(())
}

#[tauri::command]
pub async fn delete_messages(app: AppHandle, engine: State<'_, Arc<Engine>>, ids: Vec<i64>) -> CmdResult<()> {
    let folders = with_store(&engine, move |s| {
        let (mut folders, accounts) = whereabouts(s, &ids);
        ops::delete_messages(s, &ids)?;
        folders.extend(role_folders(s, &accounts, FolderRole::Trash));
        Ok(folders)
    })
    .await?;
    messages_changed(&app, folders);
    Ok(())
}

#[tauri::command]
pub async fn archive_messages(app: AppHandle, engine: State<'_, Arc<Engine>>, ids: Vec<i64>) -> CmdResult<()> {
    let (folders, created) = with_store(&engine, move |s| {
        let (mut folders, accounts) = whereabouts(s, &ids);
        let had: Vec<bool> =
            accounts.iter().map(|a| s.folder_by_role(*a, FolderRole::Archive).ok().flatten().is_some()).collect();
        ops::archive_messages(s, &ids)?;
        folders.extend(role_folders(s, &accounts, FolderRole::Archive));
        let created: Vec<i64> = accounts.iter().zip(had).filter(|(_, had)| !had).map(|(a, _)| *a).collect();
        Ok((folders, created))
    })
    .await?;
    for account_id in created {
        emit(&app, EngineEvent::FoldersChanged { account_id });
    }
    messages_changed(&app, folders);
    Ok(())
}

#[tauri::command]
pub async fn delete_from_sender(
    app: AppHandle,
    engine: State<'_, Arc<Engine>>,
    folder_id: i64,
    email: String,
    also_future: bool,
) -> CmdResult<usize> {
    let (n, folders) = with_store(&engine, move |s| {
        let folder = s.get_folder(folder_id)?;
        let n = ops::delete_from_sender(s, folder_id, &email, also_future)?;
        let mut folders = vec![folder_id];
        folders.extend(role_folders(s, &[folder.account_id], FolderRole::Trash));
        Ok((n, folders))
    })
    .await?;
    messages_changed(&app, folders);
    Ok(n)
}

#[tauri::command]
pub async fn mark_folder_read(app: AppHandle, engine: State<'_, Arc<Engine>>, folder_id: i64) -> CmdResult<()> {
    with_store(&engine, move |s| ops::mark_folder_read(s, folder_id)).await?;
    messages_changed(&app, vec![folder_id]);
    Ok(())
}

#[tauri::command]
pub async fn sync_now(engine: State<'_, Arc<Engine>>, account_id: Option<i64>) -> CmdResult<()> {
    engine.sync_now(account_id);
    Ok(())
}

// --------------------------------------------------------------------- compose

#[tauri::command]
pub async fn open_composer(
    app: AppHandle,
    engine: State<'_, Arc<Engine>>,
    state: State<'_, AppState>,
    context: ComposeContext,
) -> CmdResult<()> {
    if with_store(&engine, |s| s.list_accounts()).await?.is_empty() {
        return Err("Add an email account before writing a message.".into());
    }
    open_composer_window(&app, &state, context).map_err(internal)
}

/// Tells the main window to show the composer for a key full screen (Android, which has
/// only the one window).
#[cfg(mobile)]
pub const COMPOSE_EVENT: &str = "compose-open";

/// Opens a composer window for `context`. Must not be called from the main thread while it
/// is blocked (sync commands); async commands and spawned tasks are fine. On Android the
/// composer opens full screen in the main window instead.
pub fn open_composer_window(app: &AppHandle, state: &AppState, context: ComposeContext) -> tauri::Result<()> {
    let key = uuid::Uuid::new_v4().simple().to_string();
    lock(&state.compose).insert(key.clone(), context);
    #[cfg(mobile)]
    {
        let _ = &state.composer_seq;
        app.emit_to("main", COMPOSE_EVENT, &key)
    }
    #[cfg(desktop)]
    open_desktop_composer(app, state, key)
}

#[cfg(desktop)]
fn open_desktop_composer(app: &AppHandle, state: &AppState, key: String) -> tauri::Result<()> {
    use std::sync::atomic::Ordering;
    use tauri::{WebviewUrl, WebviewWindowBuilder};
    let n = state.composer_seq.fetch_add(1, Ordering::SeqCst) + 1;
    let label = format!("compose-{n}");
    let builder = WebviewWindowBuilder::new(app, &label, WebviewUrl::App(format!("index.html#compose={key}").into()))
        .title("Untitled - Message (HTML)")
        .inner_size(980.0, 760.0)
        .min_inner_size(640.0, 480.0)
        .center();
    let window = match crate::guard_links(app, builder).build() {
        Ok(w) => w,
        Err(e) => {
            lock(&state.compose).remove(&key);
            return Err(e);
        }
    };
    crate::disable_browser_keys(&window);
    let app = app.clone();
    window.on_window_event(move |event| {
        if let tauri::WindowEvent::Destroyed = event {
            if let Some(state) = app.try_state::<AppState>() {
                lock(&state.compose).remove(&key);
            }
        }
    });
    Ok(())
}

/// Opens a message in a window of its own (`message-<id>`), as Outlook does on a
/// double-click; one already open for it is brought to the front instead. Desktop only: on
/// Android the UI shows the message in the main window.
#[tauri::command]
pub async fn open_message_window(app: AppHandle, engine: State<'_, Arc<Engine>>, id: i64) -> CmdResult<()> {
    #[cfg(desktop)]
    {
        use tauri::{WebviewUrl, WebviewWindowBuilder};
        let label = format!("message-{id}");
        if let Some(w) = app.get_webview_window(&label) {
            let _ = w.unminimize();
            let _ = w.show();
            let _ = w.set_focus();
            return Ok(());
        }
        let subject = with_store(&engine, move |s| s.get_message(id)).await?.summary.subject;
        let subject = subject.trim();
        let title = format!("{} - Message (HTML)", if subject.is_empty() { "(no subject)" } else { subject });
        let builder = WebviewWindowBuilder::new(&app, &label, WebviewUrl::App(format!("index.html#message={id}").into()))
            .title(title)
            .inner_size(980.0, 760.0)
            .min_inner_size(480.0, 360.0)
            .center();
        let window = crate::guard_links(&app, builder).build().map_err(internal)?;
        crate::disable_browser_keys(&window);
        Ok(())
    }
    #[cfg(mobile)]
    {
        let _ = (app, engine, id);
        Err("Messages open in the main window here.".into())
    }
}

/// Brings the main window to the front (creating it if it was closed), for a message window
/// that hands it something to show: a contact card, a task, the calendar.
#[tauri::command]
pub async fn show_main_window(app: AppHandle) -> CmdResult<()> {
    crate::show_main(&app).map_err(internal)
}

#[tauri::command]
pub async fn compose_init(
    engine: State<'_, Arc<Engine>>,
    state: State<'_, AppState>,
    key: String,
) -> CmdResult<ComposeInit> {
    let context = lock(&state.compose)
        .get(&key)
        .cloned()
        .ok_or_else(|| {
            if cfg!(mobile) {
                "This message has expired. Close it and start the message again.".to_string()
            } else {
                "This message window has expired. Close it and start the message again.".to_string()
            }
        })?;
    // A reply or forward quotes the original whole, with its pictures: if sync cut its text
    // short, or left a big picture out (it's still a cid: reference), fetch the rest of the
    // message first. Offline, the quote has what's there: cut text ends with a line saying
    // so (compose::NOT_ALL_DOWNLOADED), and a missing picture stops the draft being saved
    // or sent until it can be fetched.
    if let ComposeContext::Reply { message_id, .. } | ComposeContext::Forward { message_id } = context {
        let missing = with_store(&engine, move |s| {
            let m = s.get_message(message_id)?;
            Ok(m.truncated || (!m.downloaded && m.body_html.is_some_and(|h| h.contains("cid:"))))
        })
        .await
        .unwrap_or(false);
        if missing {
            if let Err(e) = engine.message_source(message_id).await {
                log::info!("compose: quoting message {message_id} as far as it was downloaded: {e}");
            }
        }
    }
    with_store(&engine, move |s| compose::resolve(s, &context, &chrono::Local)).await
}

/// Forwarded attachments of a draft that a save has since replaced: written to a temp folder
/// and attached as files, so `Engine::send` (which reads forwarded attachments from the
/// store) doesn't trip over the missing message. Returns the folder to clean up.
pub(crate) fn materialise_replaced(state: &AppState, s: &Store, draft: &mut Draft) -> CmdResult<Option<PathBuf>> {
    let missing: Vec<(i64, u32)> =
        draft.forwarded_attachments.iter().copied().filter(|(m, _)| s.get_raw(*m).is_err()).collect();
    if missing.is_empty() {
        return Ok(None);
    }
    let dir = scratch_folder("outgoing");
    let cache = lock(&state.replaced);
    for key in &missing {
        let cached = cache.get(key).ok_or_else(missing_attachment)?;
        let path = files::write_new(&dir.join(files::sanitise_filename(&cached.filename)), &cached.data)
            .map_err(|e| format!("Couldn't prepare an attachment: {e}"))?;
        draft.attachments.push(path.to_string_lossy().into_owned());
    }
    draft.forwarded_attachments.retain(|k| !missing.contains(k));
    Ok(Some(dir))
}

fn missing_attachment() -> String {
    "An attachment from the original message is no longer available. Remove it and attach the file again.".into()
}

#[tauri::command]
pub async fn send_message(
    app: AppHandle,
    engine: State<'_, Arc<Engine>>,
    state: State<'_, AppState>,
    draft: Draft,
) -> CmdResult<()> {
    check_attachments(&lock(&state.picked), &draft.attachments)?;
    let mut draft = draft;
    let mut scratch = Scratch::default();
    fetch_documents(&app, &mut draft, &mut scratch).await?;
    let store = engine.store();
    {
        let s = lock(&store);
        scratch.0.extend(materialise_replaced(&state, &s, &mut draft)?);
    }
    engine.send(draft).await.map_err(friendly)
}

async fn has_drafts_folder(engine: &Arc<Engine>, account_id: i64) -> CmdResult<bool> {
    with_store(engine, move |s| Ok(s.folder_by_role(account_id, FolderRole::Drafts)?.is_some())).await
}

/// Makes sure the account has a Drafts-role folder, creating "Drafts" on the server if it
/// has none. Without one a saved draft would only be queued, never shown, and every later
/// save would queue another copy (the composer has no local id to replace).
async fn ensure_drafts_folder(engine: &Arc<Engine>, account_id: i64) -> CmdResult<()> {
    if has_drafts_folder(engine, account_id).await? {
        return Ok(());
    }
    let created = engine.create_folder(account_id, None, "Drafts").await;
    // A sync running alongside may have found or made it in the meantime.
    if has_drafts_folder(engine, account_id).await? {
        return Ok(());
    }
    Err(match created {
        Err(e) => format!("This account has no Drafts folder and OtherLook couldn't create one. {}", friendly(e)),
        Ok(_) => "This account has no Drafts folder yet. Try again once Send/Receive has finished.".into(),
    })
}

/// Saves the draft: queued for the server's Drafts folder and shown there at once. If it
/// replaces an earlier save (`draft_message_id`), that one is removed for good. Creates the
/// account's Drafts folder first if it has none. Returns the new local draft id, which the
/// composer passes as `draft_message_id` next time.
#[tauri::command]
pub async fn save_draft(
    app: AppHandle,
    engine: State<'_, Arc<Engine>>,
    state: State<'_, AppState>,
    draft: Draft,
) -> CmdResult<Option<i64>> {
    check_attachments(&lock(&state.picked), &draft.attachments)?;
    let mut draft = draft;
    // Kept until the draft is built.
    let mut scratch = Scratch::default();
    fetch_documents(&app, &mut draft, &mut scratch).await?;
    let account = with_store(&engine, {
        let id = draft.account_id;
        move |s| s.get_account(id)
    })
    .await?;
    ensure_drafts_folder(&engine, account.id).await?;

    // Attachments carried over from other messages (forward) or from the draft itself.
    let mut extra: Vec<(String, String, Vec<u8>)> = Vec::new();
    for &(message_id, index) in &draft.forwarded_attachments {
        let cached = lock(&state.replaced)
            .get(&(message_id, index))
            .map(|c| (c.filename.clone(), c.mime_type.clone(), c.data.clone()));
        let (name, mime_type, data) = match engine.attachment(message_id, index).await {
            Ok((info, data)) => (info.filename, info.mime_type, data),
            Err(Error::NotFound(_)) => cached.ok_or_else(missing_attachment)?,
            Err(e) => return Err(friendly(e)),
        };
        if Some(message_id) == draft.draft_message_id {
            let mut cache = lock(&state.replaced);
            cache.retain(|_, c| c.at.elapsed() < DRAFT_ATTACHMENT_TTL);
            cache.insert(
                (message_id, index),
                CachedAttachment {
                    filename: name.clone(),
                    mime_type: mime_type.clone(),
                    data: data.clone(),
                    at: Instant::now(),
                },
            );
        }
        extra.push((name, mime_type, data));
    }

    let from = Address {
        name: Some(account.display_name.trim().to_string()).filter(|n| !n.is_empty()),
        email: account.email.trim().to_string(),
    };
    // Pictures quoted from the original go into the draft as inline parts. If one was left
    // out of a partly downloaded original that can't be fetched now, nothing is saved (and
    // the earlier save stays): saving now would drop the picture for good.
    let originals = engine.draft_originals(&draft).await.map_err(friendly)?;
    let (new_id, folders) = with_store(&engine, move |s| {
        // The Drafts copy keeps Bcc; send_message builds without it.
        let originals: Vec<&[u8]> = originals.iter().map(Vec::as_slice).collect();
        let raw = mime::build_with_originals(&draft, &from, &extra, &originals, true)?;
        s.transaction(|s| {
            ops::queue_draft(s, draft.account_id, raw.clone())?;
            let mut folders = Vec::new();
            let mut new_id = None;
            if let Some(drafts) = s.folder_by_role(draft.account_id, FolderRole::Drafts)? {
                // Shown at once; sync adopts it by Message-ID once the server has it.
                let parsed = mime::parse(&raw);
                let id = s.upsert_message(&NewMessage {
                    account_id: draft.account_id,
                    folder_id: drafts.id,
                    uid: None,
                    is_read: true,
                    is_flagged: false,
                    is_draft: true,
                    is_answered: false,
                    size: u32::try_from(raw.len()).unwrap_or(u32::MAX),
                    internal_date: chrono::Utc::now().timestamp(),
                    parsed,
                    raw,
                })?;
                new_id = Some(id);
                folders.push(drafts.id);
            }
            if let Some(old) = draft.draft_message_id.filter(|old| Some(*old) != new_id) {
                if let Some(folder) = expunge_local(s, old)? {
                    folders.push(folder);
                }
            }
            Ok((new_id, folders))
        })
    })
    .await?;
    messages_changed(&app, folders);
    engine.nudge_sync(Some(account.id));
    Ok(new_id)
}

/// Removes a message locally and queues it to be expunged on the server (not moved to
/// Trash): a replaced draft. Mirrors what `Engine::send` does with the draft it sends.
/// Returns the folder it was in, or `None` if it no longer exists.
fn expunge_local(s: &Store, id: i64) -> otherlook_engine::Result<Option<i64>> {
    let folder_id = match s.get_message(id) {
        Ok(m) => m.summary.folder_id,
        Err(Error::NotFound(_)) => return Ok(None),
        Err(e) => return Err(e),
    };
    let targets = s.targets(&[id])?;
    s.delete_local(&[id])?;
    for (account_id, folder_path, target) in targets {
        s.enqueue(&Action::Expunge { account_id, folder_path, targets: vec![target] })?;
    }
    Ok(Some(folder_id))
}

/// Composer autocomplete: contacts first, then addresses from mail history, no repeats.
#[tauri::command]
pub async fn suggest_addresses(engine: State<'_, Arc<Engine>>, prefix: String) -> CmdResult<Vec<Address>> {
    with_store(&engine, move |s| {
        let contacts = otherlook_engine::dav::ops::contact_emails_matching(s, &prefix, 8)?;
        let history = s.suggest_addresses(&prefix, 8)?;
        Ok(crate::dav_commands::merge_suggestions(contacts, history, 8))
    })
    .await
}

// ----------------------------------------------------------------- attachments

async fn fetch_attachment(engine: &Arc<Engine>, message_id: i64, index: u32) -> CmdResult<(AttachmentInfo, Vec<u8>)> {
    engine.attachment(message_id, index).await.map_err(|e| match e {
        Error::NotFound(_) => "That attachment isn't available. The message may have been moved or deleted.".into(),
        e => friendly(e),
    })
}

#[tauri::command]
pub async fn open_attachment(
    app: AppHandle,
    engine: State<'_, Arc<Engine>>,
    message_id: i64,
    index: u32,
) -> CmdResult<()> {
    let (info, data) = fetch_attachment(&engine, message_id, index).await?;
    let name = files::sanitise_filename(&info.filename);
    if files::is_dangerous(&name) {
        return Err(format!(
            "\"{name}\" could run a program, so OtherLook won't open it directly. Use Save As, then open it only if you trust the sender."
        ));
    }
    // On Android under the cache's "open" folder, the one the FileProvider shares.
    let base = if cfg!(target_os = "android") { files::scratch_dir().join("open") } else { files::scratch_dir() };
    let path = files::temp_path(&base, message_id, &name);
    let written = tauri::async_runtime::spawn_blocking(move || files::write_new(&path, &data))
        .await
        .map_err(internal)?
        .map_err(|e| format!("Couldn't save the attachment to open it: {e}"))?;
    files::mark_from_internet(&written);
    #[cfg(target_os = "android")]
    {
        crate::android::open_file(&app, &written, &info.mime_type).await.map_err(|e| format!("Couldn't open \"{name}\": {e}"))
    }
    #[cfg(not(target_os = "android"))]
    app.opener()
        .open_path(written.to_string_lossy(), None::<&str>)
        .map_err(|e| format!("Couldn't open \"{name}\": {e}"))
}

/// Save As. Returns where it went (a path; on Android the saved document's name), or `None`
/// if the user cancelled.
#[tauri::command]
pub async fn save_attachment(
    app: AppHandle,
    window: WebviewWindow,
    engine: State<'_, Arc<Engine>>,
    message_id: i64,
    index: u32,
) -> CmdResult<Option<String>> {
    let (info, data) = fetch_attachment(&engine, message_id, index).await?;
    let name = files::sanitise_filename(&info.filename);
    // Android: the system "create document" picker, then written through the content
    // resolver from a copy in the app's cache.
    #[cfg(target_os = "android")]
    {
        let _ = window;
        let dir = scratch_folder("save");
        let scratch = Scratch(vec![dir.clone()]);
        let file = dir.join(&name);
        let written = tauri::async_runtime::spawn_blocking(move || files::write_new(&file, &data))
            .await
            .map_err(internal)?
            .map_err(|e| format!("Couldn't prepare the attachment: {e}"))?;
        let saved = crate::android::save_document(&app, &written, &name, &info.mime_type).await;
        drop(scratch);
        saved.map_err(|e| format!("Couldn't save the attachment: {e}"))
    }
    #[cfg(not(target_os = "android"))]
    {
    let _ = app;
    let dialog = window.dialog().file().set_title("Save Attachment").set_file_name(&name);
    #[cfg(desktop)]
    let dialog = dialog.set_parent(&window);
    tauri::async_runtime::spawn_blocking(move || {
        let open = crate::updates::NativeDialog::open();
        let Some(chosen) = dialog.blocking_save_file() else { return Ok(None) };
        drop(open);
        let path = chosen.into_path().map_err(|e| format!("That location can't be used: {e}"))?;
        std::fs::write(&path, &data).map_err(|e| format!("Couldn't save the attachment: {e}"))?;
        files::mark_from_internet(&path);
        Ok(Some(path.to_string_lossy().into_owned()))
    })
    .await
    .map_err(internal)?
    }
}

/// A file chosen with Attach File: what to attach (`path`: a file path, or on Android the
/// document's content URI) and the name to show.
#[derive(Debug, Clone, serde::Serialize)]
pub struct PickedFile {
    pub path: String,
    pub name: String,
}

/// Attach File (also the contact editor's picture). What's chosen is remembered: drafts
/// may only attach these ([`check_attachments`]).
#[tauri::command]
pub async fn pick_files(app: AppHandle, window: WebviewWindow, state: State<'_, AppState>) -> CmdResult<Vec<PickedFile>> {
    // Android: the system "open document" picker; the documents are read through the
    // content resolver when the message is built.
    #[cfg(target_os = "android")]
    {
        let _ = window;
        let docs = crate::android::pick_documents(&app).await?;
        let mut picked = lock(&state.picked);
        Ok(docs
            .into_iter()
            .map(|d| {
                picked.insert(d.uri.clone());
                PickedFile { name: files::sanitise_filename(&d.name), path: d.uri }
            })
            .collect())
    }
    #[cfg(not(target_os = "android"))]
    {
        let _ = app;
        let dialog = window.dialog().file().set_title("Insert File");
        #[cfg(desktop)]
        let dialog = dialog.set_parent(&window);
        let chosen: Vec<PathBuf> = tauri::async_runtime::spawn_blocking(move || {
            let _open = crate::updates::NativeDialog::open();
            dialog.blocking_pick_files().unwrap_or_default().into_iter().filter_map(|p| p.into_path().ok()).collect()
        })
        .await
        .map_err(internal)?;
        let mut picked = lock(&state.picked);
        Ok(chosen
            .into_iter()
            .map(|p| {
                let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "attachment".into());
                let path = p.to_string_lossy().into_owned();
                picked.insert(path.clone());
                PickedFile { path, name }
            })
            .collect())
    }
}

// --------------------------------------------------------------- Android extras

/// The full-screen composer (Android) closed: forgets what it was opened for. Composer
/// windows on desktop are forgotten when they're destroyed.
#[tauri::command]
pub async fn close_composer(state: State<'_, AppState>, key: String) -> CmdResult<()> {
    lock(&state.compose).remove(&key);
    Ok(())
}

/// Whether notifications can be shown: "granted", "ask" (Android 13 and later, not granted
/// yet) or "off" (turned off in the system settings). Always "granted" on desktop.
#[tauri::command]
pub async fn notification_permission() -> CmdResult<String> {
    #[cfg(target_os = "android")]
    return Ok(crate::android::notification_state());
    #[cfg(not(target_os = "android"))]
    Ok("granted".into())
}

/// Asks Android for the notification permission; returns the state afterwards.
#[tauri::command]
pub async fn request_notification_permission(app: AppHandle) -> CmdResult<String> {
    #[cfg(target_os = "android")]
    return crate::android::request_notifications(&app).await;
    #[cfg(not(target_os = "android"))]
    {
        let _ = app;
        Ok("granted".into())
    }
}

/// What a tapped (Android) or clicked (desktop) notification asked to open, taken once.
#[tauri::command]
pub async fn take_launch_target(state: State<'_, AppState>) -> CmdResult<Option<LaunchTarget>> {
    #[cfg(target_os = "android")]
    {
        let _ = state;
        return Ok(crate::android::take_launch_target());
    }
    #[cfg(not(target_os = "android"))]
    Ok(lock(&state.tapped).take())
}

#[tauri::command]
pub async fn open_url(app: AppHandle, url: String) -> CmdResult<()> {
    let url = links::parse_external(&url)?;
    app.opener().open_url(url.as_str(), None::<&str>).map_err(|e| format!("Couldn't open the link: {e}"))
}

// ------------------------------------------------- settings, signatures, templates

#[tauri::command]
pub async fn get_settings(engine: State<'_, Arc<Engine>>) -> CmdResult<HashMap<String, String>> {
    with_store(&engine, |s| s.get_settings()).await
}

/// Settings the UI may not write: changing the keychain scope would orphan every saved password,
/// the OtherLook Plus answer (`plus.`) only comes from checking a key, and the update records (the install id, the last install, where to come back to) are only
/// ever written by OtherLook (see updates.rs).
pub fn check_setting_key(key: &str) -> CmdResult<()> {
    if key == store::SECRETS_SCOPE_KEY || crate::updates::is_managed_setting(key) || key.starts_with("plus.") {
        return Err(format!("The setting {key} is managed by OtherLook and can't be changed."));
    }
    Ok(())
}

/// The settings a composer window may write: only what the composer itself remembers
/// (whether the Bcc line is shown). A composer shows mail from anyone, so a page in one
/// mustn't reach the rest (sign-in apps, trusted senders, aliases...).
const COMPOSER_SETTINGS: &[&str] = &["compose.showBcc"];

/// Whether the window labelled `label` may write setting `key`: the main window any the UI
/// may write at all ([`check_setting_key`]), a composer window (`compose-<n>`) only
/// [`COMPOSER_SETTINGS`], any other window none.
pub fn check_setting_write(label: &str, key: &str) -> CmdResult<()> {
    check_setting_key(key)?;
    if label == "main" || (label.starts_with("compose-") && COMPOSER_SETTINGS.contains(&key)) {
        return Ok(());
    }
    log::warn!("window {label} tried to change the setting {key}; refused");
    Err(format!("This window can't change the setting {key}."))
}

#[tauri::command]
pub async fn set_setting(window: WebviewWindow, engine: State<'_, Arc<Engine>>, key: String, value: String) -> CmdResult<()> {
    check_setting_write(window.label(), &key)?;
    #[cfg(target_os = "android")]
    let background = (key == crate::android::background::SETTING).then(|| crate::android::background::enabled(Some(&value)));
    with_store(&engine, move |s| s.set_setting(&key, &value)).await?;
    #[cfg(target_os = "android")]
    if let Some(on) = background {
        crate::android::set_background_check(on);
    }
    Ok(())
}

#[tauri::command]
pub async fn list_signatures(engine: State<'_, Arc<Engine>>) -> CmdResult<Vec<Signature>> {
    with_store(&engine, |s| s.list_signatures()).await
}

#[tauri::command]
pub async fn save_signature(engine: State<'_, Arc<Engine>>, signature: Signature) -> CmdResult<i64> {
    with_store(&engine, move |s| s.save_signature(&signature)).await
}

#[tauri::command]
pub async fn delete_signature(engine: State<'_, Arc<Engine>>, id: i64) -> CmdResult<()> {
    with_store(&engine, move |s| s.delete_signature(id)).await
}

#[tauri::command]
pub async fn list_templates(engine: State<'_, Arc<Engine>>) -> CmdResult<Vec<Template>> {
    with_store(&engine, |s| s.list_templates()).await
}

#[tauri::command]
pub async fn save_template(engine: State<'_, Arc<Engine>>, template: Template) -> CmdResult<i64> {
    with_store(&engine, move |s| s.save_template(&template)).await
}

#[tauri::command]
pub async fn delete_template(engine: State<'_, Arc<Engine>>, id: i64) -> CmdResult<()> {
    with_store(&engine, move |s| s.delete_template(id)).await
}

// ----------------------------------------------------------------------- rules

#[tauri::command]
pub async fn list_rules(engine: State<'_, Arc<Engine>>) -> CmdResult<Vec<Rule>> {
    with_store(&engine, |s| {
        let mut rules = Vec::new();
        for a in s.list_accounts()? {
            rules.extend(s.rules_for(a.id)?);
        }
        Ok(rules)
    })
    .await
}

#[tauri::command]
pub async fn delete_rule(engine: State<'_, Arc<Engine>>, id: i64) -> CmdResult<()> {
    with_store(&engine, move |s| s.delete_rule(id)).await
}

/// Opens a new message to the recipients of a mailto: link.
pub fn compose_mailto(app: &AppHandle, url: &tauri::Url) {
    let to: Vec<Address> = links::mailto_recipients(url).into_iter().map(|email| Address { name: None, email }).collect();
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let Some(state) = app.try_state::<AppState>() else { return };
        let has_account = match app.try_state::<Arc<Engine>>() {
            Some(engine) => with_store(&engine, |s| s.list_accounts()).await.map(|a| !a.is_empty()).unwrap_or(false),
            None => false,
        };
        if !has_account {
            return;
        }
        if let Err(e) = open_composer_window(&app, &state, ComposeContext::New { account_id: None, to }) {
            log::warn!("couldn't open a composer for a mailto link: {e}");
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use otherlook_engine::{AccountInput, Security};

    fn input() -> AccountInput {
        AccountInput {
            name: "Work".into(),
            email: "quinn@example.com".into(),
            display_name: "Quinn".into(),
            username: "quinn".into(),
            imap_host: "localhost".into(),
            imap_port: 143,
            imap_security: Security::None,
            smtp_host: "localhost".into(),
            smtp_port: 25,
            smtp_security: Security::None,
            smtp_auth: otherlook_engine::SmtpAuth::SameAsIncoming,
            smtp_username: String::new(),
            accept_invalid_certs: false,
            color: None,
        }
    }

    #[test]
    fn expunge_local_removes_and_queues() {
        let s = Store::open_in_memory().unwrap();
        let a = s.insert_account(&input()).unwrap().id;
        let drafts = s.upsert_folder(a, "Drafts", "Drafts", Some("/"), Some(FolderRole::Drafts)).unwrap();
        let raw = b"From: a@example.com\r\nSubject: d\r\nMessage-ID: <d@x>\r\n\r\nbody\r\n".to_vec();
        let id = s
            .upsert_message(&NewMessage {
                account_id: a,
                folder_id: drafts,
                uid: None,
                is_read: true,
                is_flagged: false,
                is_draft: true,
                is_answered: false,
                size: raw.len() as u32,
                internal_date: 0,
                parsed: mime::parse(&raw),
                raw,
            })
            .unwrap();
        assert_eq!(expunge_local(&s, id).unwrap(), Some(drafts));
        assert!(s.get_message(id).is_err());
        let actions = s.pending_actions().unwrap();
        assert!(matches!(&actions[0].1, Action::Expunge { folder_path, .. } if folder_path == "Drafts"));
        assert_eq!(expunge_local(&s, id).unwrap(), None);
    }

    #[test]
    fn whereabouts_finds_folders_and_skips_missing() {
        let s = Store::open_in_memory().unwrap();
        let a = s.insert_account(&input()).unwrap().id;
        let inbox = s.upsert_folder(a, "INBOX", "Inbox", Some("/"), Some(FolderRole::Inbox)).unwrap();
        let raw = b"From: b@example.com\r\nSubject: x\r\nMessage-ID: <x@x>\r\n\r\nbody\r\n".to_vec();
        let id = s
            .upsert_message(&NewMessage {
                account_id: a,
                folder_id: inbox,
                uid: Some(3),
                is_read: false,
                is_flagged: false,
                is_draft: false,
                is_answered: false,
                size: raw.len() as u32,
                internal_date: 0,
                parsed: mime::parse(&raw),
                raw,
            })
            .unwrap();
        assert_eq!(whereabouts(&s, &[id, 999]), (vec![inbox], vec![a]));
    }

    #[test]
    fn attachments_must_have_been_picked() {
        let dir = tempfile::tempdir().unwrap();
        let chosen = dir.path().join("chosen.txt");
        let other = dir.path().join("other.txt");
        std::fs::write(&chosen, b"a").unwrap();
        std::fs::write(&other, b"b").unwrap();
        let s = |p: &std::path::Path| p.to_string_lossy().into_owned();
        let picked: HashSet<String> = [s(&chosen)].into();
        assert!(check_attachments(&picked, &[]).is_ok());
        assert!(check_attachments(&picked, &[s(&chosen)]).is_ok());
        // Unpicked paths are refused without being looked up, UNC shares included.
        assert!(check_attachments(&picked, &[r"\attacker\share\x.txt".into()]).is_err());
        let err = check_attachments(&picked, &[s(&chosen), s(&other)]).unwrap_err();
        assert_eq!(err, "An attachment wasn't chosen through Attach File.");
        assert!(check_attachments(&picked, &[s(&dir.path().join("missing.txt"))]).is_err());
    }

    #[test]
    fn keychain_scope_setting_is_read_only() {
        assert!(check_setting_key("view.theme").is_ok());
        assert!(check_setting_key(store::SECRETS_SCOPE_KEY).is_err());
        assert!(check_setting_key(crate::updates::INSTALL_ID_KEY).is_err());
        assert!(check_setting_key(crate::updates::CHANNEL_KEY).is_ok());
    }

    #[test]
    fn composer_windows_write_only_their_own_settings() {
        // The main window: anything but the managed ones.
        for key in ["view.theme", "compose.showBcc", "oauth.microsoft.clientId", "images.trustedSenders"] {
            assert!(check_setting_write("main", key).is_ok(), "{key}");
        }
        assert!(check_setting_write("main", store::SECRETS_SCOPE_KEY).is_err());
        // A composer: whether Bcc is shown, nothing else.
        assert!(check_setting_write("compose-3", "compose.showBcc").is_ok());
        for key in ["view.theme", "oauth.microsoft.clientId", "images.trustedSenders", "identity.aliases", store::SECRETS_SCOPE_KEY] {
            let e = check_setting_write("compose-3", key).unwrap_err();
            assert!(e.contains("can't change") || e.contains("managed by OtherLook"), "{key}: {e}");
        }
        // Any other window: nothing.
        assert!(check_setting_write("updater", "compose.showBcc").is_err());
        assert!(check_setting_write("composer", "compose.showBcc").is_err());
    }

    #[test]
    fn launch_targets() {
        assert_eq!(parse_launch_target("message:12"), Some(LaunchTarget { kind: "message".into(), id: 12 }));
        assert_eq!(parse_launch_target("event:-3"), Some(LaunchTarget { kind: "event".into(), id: -3 }));
        assert_eq!(parse_launch_target("task: 7"), Some(LaunchTarget { kind: "task".into(), id: 7 }));
        assert_eq!(parse_launch_target("folder:1"), None);
        assert_eq!(parse_launch_target("message:x"), None);
        assert_eq!(parse_launch_target("message"), None);
    }

    #[test]
    fn documents_are_content_uris() {
        assert!(is_document("content://com.android.providers.downloads.documents/document/12"));
        assert!(!is_document("C:\\Users\\a\\report.pdf"));
        assert!(!is_document("/data/user/0/x/cache/a.pdf"));
    }

    #[test]
    fn friendly_errors() {
        assert!(friendly(Error::NotFound("message 4".into())).starts_with("Couldn't find message 4."));
        assert_eq!(friendly(Error::Invalid("Enter the server port".into())), "Enter the server port");
    }
}
