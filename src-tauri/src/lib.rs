//! OtherLook app: the Tauri shell around `otherlook-engine`. Desktop (Windows, Linux) and
//! Android; see the README's Android section for what differs there.

#[cfg(target_os = "android")]
mod android;
#[cfg(target_os = "android")]
mod android_keystore;
mod commands;
mod compose;
mod dav_commands;
mod files;
mod links;
mod logging;
mod import_commands;
mod oauth_commands;
mod plus_commands;
mod schedule_commands;
mod sync_commands;
mod updates;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use otherlook_engine::{Engine, EngineEvent, SecretStore};
use tauri::webview::NewWindowResponse;
#[cfg(not(target_os = "android"))]
use tauri::Emitter;
use tauri::{AppHandle, Manager, RunEvent, Runtime, WebviewWindowBuilder};
use tauri_plugin_dialog::{DialogExt, MessageDialogKind};
#[cfg(not(target_os = "android"))]
use tauri_plugin_notification::NotificationExt;
use tauri_plugin_opener::OpenerExt;

use commands::AppState;

/// Hands a link to the system: mailto: opens our own composer, web links the browser.
fn open_external(app: &AppHandle, url: &tauri::Url) {
    if url.scheme() == "mailto" {
        commands::compose_mailto(app, url);
        return;
    }
    // On Android the navigation and new-window handlers run on the main thread, and the opener
    // plugin waits for that same thread to start the browser, so calling it here froze the app.
    #[cfg(mobile)]
    {
        let (app, url) = (app.clone(), url.clone());
        std::thread::spawn(move || {
            if let Err(e) = app.opener().open_url(url.as_str(), None::<&str>) {
                log::warn!("couldn't open {url}: {e}");
            }
        });
    }
    #[cfg(desktop)]
    if let Err(e) = app.opener().open_url(url.as_str(), None::<&str>) {
        log::warn!("couldn't open {url}: {e}");
    }
}

/// Keeps a window on the app's own pages. Links that would open a new window (mail links
/// carry target=_blank) or navigate away go to the system browser instead; anything that
/// isn't http(s) or mailto is dropped.
pub(crate) fn guard_links<'a, R: Runtime, M: Manager<R>>(
    app: &AppHandle,
    builder: WebviewWindowBuilder<'a, R, M>,
) -> WebviewWindowBuilder<'a, R, M> {
    let dev_url = if tauri::is_dev() { app.config().build.dev_url.clone() } else { None };
    let nav_app = app.clone();
    let win_app = app.clone();
    builder
        .on_navigation(move |url| {
            if links::is_app_url(url, dev_url.as_ref()) {
                return true;
            }
            if links::is_external(url) {
                open_external(&nav_app, url);
            } else {
                log::info!("blocked navigation to {}", url.scheme());
            }
            false
        })
        .on_new_window(move |url, _features| {
            if links::is_external(&url) {
                open_external(&win_app, &url);
            } else {
                log::info!("blocked new window for {}", url.scheme());
            }
            NewWindowResponse::Deny
        })
}

/// Turns off WebView2's browser shortcuts (F5 / Ctrl+R reload, Ctrl+F find, Ctrl+P print,
/// zoom and so on), which tauri doesn't expose: a reload throws away a half-written message,
/// even from inside the reading pane's frame, where the page's own key handlers can't see the
/// keys. Editing keys (Ctrl+C/V/X/A/Z/Y, Home/End, arrows) aren't browser accelerators and keep
/// working in fields. Left on under `tauri dev` so DevTools (F12) still opens.
pub(crate) fn disable_browser_keys<R: Runtime>(window: &tauri::WebviewWindow<R>) {
    #[cfg(windows)]
    {
        if tauri::is_dev() {
            return;
        }
        let label = window.label().to_string();
        let result = window.with_webview(move |webview| {
            use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2Settings3;
            use windows::core::Interface;
            // SAFETY: plain COM calls on the live controller, on the thread tauri runs this on.
            let outcome = unsafe {
                webview
                    .controller()
                    .CoreWebView2()
                    .and_then(|core| core.Settings())
                    .and_then(|settings| settings.cast::<ICoreWebView2Settings3>())
                    .and_then(|settings| settings.SetAreBrowserAcceleratorKeysEnabled(false))
            };
            if let Err(e) = outcome {
                log::warn!("couldn't turn off browser shortcuts in {label}: {e}");
            }
        });
        if let Err(e) = result {
            log::warn!("couldn't reach the webview of {}: {e}", window.label());
        }
    }
    #[cfg(not(windows))]
    let _ = window;
}

/// Shows the main window, creating it if it was closed (e.g. a composer is still open and
/// the user starts OtherLook again).
pub(crate) fn show_main(app: &AppHandle) -> tauri::Result<()> {
    open_main(app, None)
}

/// Shows or creates the main window. `after_update` is for a start by the installer after an
/// update (`updates::on_start`): the window then opens without taking the focus, minimised
/// if it was minimised before (`Some(true)`).
fn open_main(app: &AppHandle, after_update: Option<bool>) -> tauri::Result<()> {
    if let Some(w) = app.get_webview_window("main") {
        #[cfg(desktop)]
        let _ = w.unminimize();
        let _ = w.show();
        let _ = w.set_focus();
        return Ok(());
    }
    let config = app
        .config()
        .app
        .windows
        .iter()
        .find(|w| w.label == "main")
        .cloned()
        .ok_or_else(|| tauri::Error::WindowNotFound)?;
    let builder = WebviewWindowBuilder::from_config(app, &config)?;
    #[cfg(desktop)]
    let builder = builder.focused(after_update.is_none());
    let window = guard_links(app, builder).build()?;
    disable_browser_keys(&window);
    #[cfg(mobile)]
    let _ = after_update;
    #[cfg(desktop)]
    if after_update == Some(true) {
        if let Err(e) = window.minimize() {
            log::warn!("couldn't minimise the main window: {e}");
        }
    }
    Ok(())
}

/// A new-mail notification's title and text: "New mail" / "3 new messages", and
/// "Sender: Subject".
pub(crate) fn new_mail_text(count: u32, subject: &str, from: &str) -> (String, String) {
    let title = if count > 1 { format!("{count} new messages") } else { "New mail".to_string() };
    let body = match (from.trim(), subject.trim()) {
        ("", "") => String::new(),
        ("", s) => s.to_string(),
        (f, "") => format!("From {f}"),
        (f, s) => format!("{f}: {s}"),
    };
    (title, body)
}

/// The key of a desktop notification's `extra` that holds what clicking it opens
/// ("message:12", as [`commands::parse_launch_target`] reads).
#[cfg(not(target_os = "android"))]
pub(crate) const OPEN_EXTRA: &str = "open";

/// Desktop: a click on one of our notifications remembers what it's about, brings the main
/// window up (creating it if it was closed) and tells it to open that. A window that's still
/// starting takes the target when it's ready instead. On Windows a click only reaches us while
/// the toast is on screen, not from the Action Center.
#[cfg(not(target_os = "android"))]
fn watch_notification_clicks(app: &AppHandle) {
    let handle = app.clone();
    let result = app.notification().on_action(move |performed| {
        if performed.action_id() != "tap" {
            return;
        }
        let Some(target) = performed
            .notification()
            .and_then(|n| n.extra().get(OPEN_EXTRA))
            .and_then(|v| v.as_str())
            .and_then(commands::parse_launch_target)
        else {
            return;
        };
        *commands::lock(&handle.state::<AppState>().tapped) = Some(target);
        let app = handle.clone();
        let shown = handle.run_on_main_thread(move || {
            if let Err(e) = show_main(&app) {
                log::warn!("couldn't show the main window: {e}");
            }
            let _ = app.emit_to("main", commands::LAUNCH_TARGET_EVENT, ());
        });
        if let Err(e) = shown {
            log::warn!("couldn't open the clicked notification: {e}");
        }
    });
    if let Err(e) = result {
        log::warn!("couldn't watch notification clicks: {e}");
    }
}

/// A notification for new mail, unless OtherLook is in front. Clicking (or tapping) it opens
/// the newest message.
fn notify_new_mail(app: &AppHandle, account_id: i64, count: u32, subject: &str, from: &str, latest_id: i64) {
    let (title, body) = new_mail_text(count, subject, from);
    #[cfg(target_os = "android")]
    {
        // Notifier.show leaves it out while the app is on screen.
        let _ = app;
        android::notify(&android::Note {
            id: android::mail_note_id(account_id),
            channel: android::MAIL_CHANNEL,
            title: &title,
            body: &body,
            open_kind: "message",
            open_id: latest_id,
        });
    }
    #[cfg(not(target_os = "android"))]
    {
        let _ = account_id;
        let focused = app.webview_windows().values().any(|w| w.is_focused().unwrap_or(false));
        if focused {
            return;
        }
        let shown = app
            .notification()
            .builder()
            .title(title)
            .body(body)
            .extra(OPEN_EXTRA, format!("message:{latest_id}"))
            .show();
        if let Err(e) = shown {
            log::debug!("notification failed: {e}");
        }
    }
}

/// Forwards every engine event to the UI (all windows). Lagging just skips ahead: the UI
/// reloads what it shows on the next event anyway.
fn forward_events(app: AppHandle, engine: &Engine) {
    let mut rx = engine.subscribe();
    tauri::async_runtime::spawn(async move {
        use tokio::sync::broadcast::error::RecvError;
        loop {
            match rx.recv().await {
                Ok(event) => {
                    if let EngineEvent::NewMail { account_id, count, latest_subject, latest_from, latest_id } = &event {
                        notify_new_mail(&app, *account_id, *count, latest_subject, latest_from, *latest_id);
                    }
                    commands::emit(&app, event);
                }
                Err(RecvError::Lagged(n)) => log::warn!("UI missed {n} engine events"),
                Err(RecvError::Closed) => break,
            }
        }
    });
}

/// Where the mail database lives. On Android `dirs` knows no data folder, so it's the app's
/// own private data folder from Tauri's path API.
fn db_path(app: &AppHandle) -> Result<PathBuf, String> {
    #[cfg(target_os = "android")]
    {
        app.path()
            .app_data_dir()
            .map(|dir| dir.join("otherlook.db"))
            .map_err(|e| format!("OtherLook couldn't find its data folder: {e}"))
    }
    #[cfg(not(target_os = "android"))]
    {
        let _ = app;
        Ok(otherlook_engine::paths::default_db_path())
    }
}

/// Where passwords are kept: the OS keychain on desktop; on Android, a file next to the
/// database sealed with a Keystore key (see `android_keystore`).
fn secret_store(db: &Path, scope: String) -> Arc<dyn SecretStore> {
    #[cfg(target_os = "android")]
    {
        android_keystore::secrets(db.parent().unwrap_or(Path::new(".")), scope)
    }
    #[cfg(not(target_os = "android"))]
    {
        let _ = db;
        Arc::new(otherlook_engine::KeyringSecrets::new(scope))
    }
}

fn start_engine(app: &AppHandle) -> Result<Arc<Engine>, String> {
    let db = db_path(app)?;
    if let Some(dir) = db.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("Couldn't create {}: {e}", dir.display()))?;
        logging::init(&dir.join("otherlook.log"));
    }
    log::info!("OtherLook {} starting with {}", env!("CARGO_PKG_VERSION"), db.display());
    // Created inside Tauri's runtime so the engine spawns its sync tasks there.
    let engine = tauri::async_runtime::block_on(async {
        Engine::new_scoped(&db, |scope| secret_store(&db, scope)).map(Arc::new)
    })
    .map_err(|e| format!("OtherLook couldn't open its mail database at {}:\n\n{e}", db.display()))?;
    forward_events(app.clone(), &engine);
    dav_commands::forward_events(app.clone(), &engine);
    #[cfg(not(target_os = "android"))]
    {
        let started = engine.clone();
        tauri::async_runtime::block_on(async move { started.start() });
    }
    #[cfg(target_os = "android")]
    android_start(app, &engine);
    dav_commands::start_reminders(app.clone(), engine.clone());
    Ok(engine)
}

/// Android: starts syncing once any background check that's running has finished (the two
/// mustn't sync an account at once), lets background checks try every account again, and
/// schedules the periodic background check if it's on. Also clears out attachment copies
/// left in the cache by an earlier run.
#[cfg(target_os = "android")]
fn android_start(app: &AppHandle, engine: &Arc<Engine>) {
    log::info!("{}", android::tls_status());
    match app.path().app_cache_dir() {
        Ok(cache) => {
            let _ = std::fs::remove_dir_all(cache.join("OtherLook"));
            let _ = std::fs::remove_dir_all(cache.join("open").join("OtherLook"));
            files::set_scratch_dir(cache);
        }
        Err(e) => log::warn!("no cache folder: {e}"),
    }
    let engine = engine.clone();
    tauri::async_runtime::spawn(async move {
        let _checked = android::background::CHECKING.lock().await;
        engine.start();
        if let Err(e) = engine.clear_background_pauses() {
            log::warn!("couldn't reset the background check: {e}");
        }
        let store = engine.store();
        let setting = store.lock().unwrap_or_else(|e| e.into_inner()).get_setting(android::background::SETTING).ok().flatten();
        android::set_background_check(android::background::enabled(setting.as_deref()));
    });
}

/// Android: back in front after a while away. The process may have been frozen and its
/// connections dropped, so sync now rather than wait for IDLE to notice.
#[cfg(target_os = "android")]
fn android_resumed(app: &AppHandle) {
    use std::sync::atomic::{AtomicI64, Ordering};
    static LAST: AtomicI64 = AtomicI64::new(0);
    let now = chrono::Utc::now().timestamp();
    // The first resume is the start, which syncs anyway; then at most once a minute.
    let last = LAST.swap(now, Ordering::SeqCst);
    if last == 0 || now - last < 60 {
        if last != 0 {
            LAST.store(last, Ordering::SeqCst);
        }
        return;
    }
    if let Some(engine) = app.try_state::<Arc<Engine>>() {
        log::info!("resumed: syncing");
        engine.nudge_sync(None);
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let builder = tauri::Builder::default();
    // First, so a second launch hands over before anything else starts.
    #[cfg(desktop)]
    let builder = builder.plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
        if let Err(e) = show_main(app) {
            log::warn!("couldn't show the main window: {e}");
        }
    }));
    let builder = builder.plugin(tauri_plugin_opener::init()).plugin(tauri_plugin_dialog::init());
    #[cfg(not(target_os = "android"))]
    let builder = builder.plugin(tauri_plugin_notification::init());
    #[cfg(target_os = "android")]
    let builder = builder.plugin(android::plugin());
    #[cfg(desktop)]
    let builder = builder.plugin(
        tauri_plugin_window_state::Builder::new()
            .with_state_flags(
                tauri_plugin_window_state::StateFlags::SIZE
                    | tauri_plugin_window_state::StateFlags::POSITION
                    | tauri_plugin_window_state::StateFlags::MAXIMIZED,
            )
            .with_filter(|label| label == "main")
            .build(),
    );
    // Mobile builds are updated by their app store.
    #[cfg(desktop)]
    let builder = builder.plugin(tauri_plugin_updater::Builder::new().build());
    let app = builder
        .manage(AppState::default())
        .manage(updates::UpdateState::default())
        .manage(sync_commands::SyncRuntime::default())
        .setup(|app| {
            let handle = app.handle().clone();
            // JNI access (the Keystore, notifications, TLS) before anything needs it.
            #[cfg(target_os = "android")]
            {
                android::init_from_activity();
                android::set_app(&handle);
            }
            match start_engine(&handle) {
                Ok(engine) => {
                    app.manage(engine);
                }
                Err(message) => {
                    // No windows: tell the user why and quit once they've read it. (A blocking
                    // dialog here would deadlock: setup runs on the main thread.)
                    log::error!("{message}");
                    let quit = handle.clone();
                    handle
                        .dialog()
                        .message(message)
                        .title("OtherLook")
                        .kind(MessageDialogKind::Error)
                        .show(move |_| quit.exit(1));
                    return Ok(());
                }
            }
            #[cfg(not(target_os = "android"))]
            watch_notification_clicks(&handle);
            let after_update = updates::on_start(&handle);
            open_main(&handle, after_update)?;
            sync_commands::start(&handle);
            plus_commands::start(&handle);
            updates::start_idle_watch(&handle);
            updates::start_session_watch(&handle);
            #[cfg(all(desktop, windows))]
            std::thread::spawn(updates::remove_replaced_mcp);
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::list_accounts,
            commands::test_account,
            commands::add_account,
            commands::update_outgoing,
            commands::remove_account,
            commands::reorder_accounts,
            commands::list_folders,
            commands::list_messages,
            commands::get_message,
            commands::get_thread,
            commands::search,
            commands::sender_counts,
            commands::folder_message_ids,
            commands::create_folder,
            commands::rename_folder,
            commands::delete_folder,
            commands::mark_read,
            commands::set_flagged,
            commands::move_messages,
            commands::delete_messages,
            commands::archive_messages,
            commands::delete_from_sender,
            commands::mark_folder_read,
            commands::sync_now,
            commands::open_composer,
            commands::open_message_window,
            commands::show_main_window,
            commands::compose_init,
            commands::send_message,
            commands::save_draft,
            commands::suggest_addresses,
            commands::open_attachment,
            commands::save_attachment,
            commands::pick_files,
            commands::close_composer,
            commands::notification_permission,
            commands::request_notification_permission,
            commands::take_launch_target,
            commands::open_url,
            commands::get_settings,
            commands::set_setting,
            commands::list_signatures,
            commands::save_signature,
            commands::delete_signature,
            commands::list_templates,
            commands::save_template,
            commands::delete_template,
            commands::list_rules,
            commands::delete_rule,
            dav_commands::list_dav_accounts,
            dav_commands::start_login_flow,
            dav_commands::poll_login_flow,
            dav_commands::test_dav_account,
            dav_commands::add_dav_account,
            dav_commands::remove_dav_account,
            dav_commands::sync_dav_now,
            dav_commands::list_collections,
            dav_commands::set_collection_visible,
            dav_commands::set_collection_tasks_visible,
            dav_commands::list_contacts,
            dav_commands::get_contact,
            dav_commands::save_contact,
            dav_commands::delete_contact,
            dav_commands::contact_groups,
            dav_commands::contact_photo,
            dav_commands::contacts_for_email,
            dav_commands::recent_mail_with,
            dav_commands::list_events,
            dav_commands::get_event,
            dav_commands::save_event,
            dav_commands::delete_event,
            dav_commands::list_tasks,
            dav_commands::save_task,
            dav_commands::set_task_completed,
            dav_commands::delete_task,
            dav_commands::task_from_message,
            dav_commands::message_by_message_id,
            dav_commands::get_invitation,
            dav_commands::respond_invitation,
            dav_commands::read_picked_image,
            schedule_commands::snooze_messages,
            schedule_commands::unsnooze_messages,
            schedule_commands::list_snoozes,
            schedule_commands::schedule_send,
            schedule_commands::list_outbox,
            schedule_commands::send_scheduled_now,
            schedule_commands::cancel_scheduled,
            schedule_commands::edit_scheduled,
            commands::set_folder_download,
            commands::download_message,
            dav_commands::rename_contact_group,
            dav_commands::delete_contact_group,
            dav_commands::add_to_group,
            dav_commands::remove_from_group,
            dav_commands::send_meeting,
            dav_commands::cancel_meeting,
            dav_commands::get_meeting_reply,
            dav_commands::track_meeting_reply,
            updates::check_for_update,
            updates::install_update,
            updates::report_ui_state,
            updates::update_launch_info,
            updates::update_nudge,
            updates::snooze_update_nudge,
            #[cfg(debug_assertions)]
            updates::debug_session_event,
            updates::third_party_notices,
            oauth_commands::detect_oauth_provider,
            oauth_commands::add_oauth_account,
            oauth_commands::reauthorize_account,
            oauth_commands::cancel_sign_in,
            import_commands::find_thunderbird_profiles,
            import_commands::pick_thunderbird_profile,
            import_commands::scan_thunderbird,
            import_commands::import_thunderbird_account,
            import_commands::repair_thunderbird_outgoing,
            import_commands::import_thunderbird_signature,
            plus_commands::plus_status,
            plus_commands::plus_unlock,
            plus_commands::plus_refresh,
            plus_commands::plus_remove,
            sync_commands::sync_status,
            sync_commands::sync_create,
            sync_commands::sync_sign_in,
            sync_commands::sync_recover,
            sync_commands::sync_change_passphrase,
            sync_commands::sync_new_recovery_key,
            sync_commands::sync_link_licence,
            sync_commands::sync_devices,
            sync_commands::sync_revoke_device,
            sync_commands::sync_set_enabled,
            sync_commands::sync_settings_now,
            sync_commands::sync_sign_out,
            sync_commands::sync_delete_space,
            sync_commands::sync_set_account_synced,
            sync_commands::sync_accounts,
            sync_commands::sync_exclusions,
            sync_commands::sync_clear_exclusion,
        ])
        .build(tauri::generate_context!())
        .expect("error while building OtherLook");

    app.run(|app, event| match event {
        // The user is closing OtherLook (not a restart): a pending update may install on the
        // way out.
        RunEvent::ExitRequested { code, .. } if code != Some(tauri::RESTART_EXIT_CODE) => {
            updates::on_exit_requested(app)
        }
        RunEvent::Exit => {
            if let Some(engine) = app.try_state::<Arc<Engine>>() {
                engine.shutdown();
            }
            log::info!("OtherLook exiting");
            // Last, once sync has stopped and the plugins have saved their state; it starts
            // the installer (if one is due) and ends the process.
            updates::on_exit(app);
        }
        #[cfg(target_os = "android")]
        RunEvent::Resumed => android_resumed(app),
        _ => {}
    });
}

#[cfg(test)]
mod tests {
    /// The command names registered with `generate_handler!`.
    fn handler_commands() -> Vec<String> {
        let lib = include_str!("lib.rs");
        let start = lib.find("generate_handler![").expect("handler list");
        let end = start + lib[start..].find("])").expect("end of handler list");
        lib[start + "generate_handler![".len()..end]
            .split(',')
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(|s| s.rsplit("::").next().unwrap_or(s).to_string())
            .collect()
    }

    fn allowed(capability: &str) -> Vec<String> {
        let v: serde_json::Value = serde_json::from_str(capability).expect("capability JSON");
        v["permissions"]
            .as_array()
            .expect("permissions")
            .iter()
            .filter_map(|p| p.as_str())
            .filter_map(|p| p.strip_prefix("allow-"))
            .map(|p| p.replace('-', "_"))
            .collect()
    }

    /// With an app manifest the ACL refuses any command it doesn't list, in every window: each
    /// registered command must be in build.rs and allowed in the main window.
    #[test]
    fn every_command_is_in_the_manifest_and_the_main_window() {
        let build = include_str!("../build.rs");
        let main = allowed(include_str!("../capabilities/main.json"));
        let commands = handler_commands();
        assert!(commands.len() > 30, "{commands:?}");
        for c in &commands {
            assert!(build.contains(&format!("\"{c}\",")), "{c} is missing from build.rs COMMANDS");
            assert!(main.contains(c), "{c} isn't allowed in capabilities/main.json");
        }
        assert_eq!(main.len(), commands.len(), "main.json allows a command that isn't registered");
    }

    /// Composer windows get only what writing a message needs.
    #[test]
    fn composers_can_only_write_messages() {
        let mut compose = allowed(include_str!("../capabilities/compose.json"));
        compose.sort();
        assert_eq!(
            compose,
            [
                "compose_init", "get_message", "get_settings", "list_signatures", "list_templates", "pick_files",
                "save_draft", "schedule_send", "send_message", "set_setting", "suggest_addresses",
            ]
        );
        let commands = handler_commands();
        assert!(compose.iter().all(|c| commands.contains(c)));
    }

    /// Message windows read and file the one message; they can't change settings or
    /// accounts, send, or edit contacts, events and tasks (the main window does those).
    #[test]
    fn message_windows_only_read_and_file_mail() {
        let message = allowed(include_str!("../capabilities/message.json"));
        let commands = handler_commands();
        assert!(message.iter().all(|c| commands.contains(c)), "{message:?}");
        for c in [
            "set_setting", "send_message", "save_draft", "add_account", "remove_account", "save_contact",
            "delete_contact", "save_event", "delete_event", "save_task", "delete_task", "open_message_window",
        ] {
            assert!(!message.contains(&c.to_string()), "message windows mustn't call {c}");
        }
    }

    /// The Android app is never backed up: not by Auto Backup or adb before Android 12, not
    /// to the cloud or onto a new device from it on.
    #[test]
    fn android_backups_are_off() {
        let manifest = include_str!("../gen/android/app/src/main/AndroidManifest.xml");
        for attr in [
            "android:allowBackup=\"false\"",
            "android:fullBackupContent=\"false\"",
            "android:dataExtractionRules=\"@xml/data_extraction_rules\"",
        ] {
            assert!(manifest.contains(attr), "{attr} missing from AndroidManifest.xml");
        }
        let rules = include_str!("../gen/android/app/src/main/res/xml/data_extraction_rules.xml");
        assert!(!rules.contains("<include"), "nothing is included");
        for section in ["cloud-backup", "device-transfer"] {
            let start = rules.find(&format!("<{section}>")).unwrap_or_else(|| panic!("no {section}"));
            let end = rules.find(&format!("</{section}>")).unwrap();
            let body = &rules[start..end];
            for domain in ["root", "file", "database", "sharedpref", "external"] {
                assert!(body.contains(&format!("<exclude domain=\"{domain}\" path=\".\" />")), "{section} keeps {domain}");
            }
        }
    }
}
