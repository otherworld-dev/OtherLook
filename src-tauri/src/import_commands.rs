//! Importing accounts from a Thunderbird profile (desktop only). The commands exist on
//! every platform so the command list is one; on Android they only say so.

#[cfg(not(target_os = "android"))]
use std::collections::HashSet;
#[cfg(not(target_os = "android"))]
use std::path::PathBuf;
use std::sync::Arc;

#[cfg(not(target_os = "android"))]
use otherlook_engine::import::thunderbird::{self as tb, TbProfile, TbScan};
use otherlook_engine::{Account, Engine};
#[cfg(not(target_os = "android"))]
use otherlook_engine::EngineEvent;
use tauri::{AppHandle, State, WebviewWindow};
#[cfg(not(target_os = "android"))]
use tauri::Manager;
#[cfg(not(target_os = "android"))]
use tauri_plugin_dialog::DialogExt;

#[cfg(not(target_os = "android"))]
use crate::commands::{emit, friendly, lock};
use crate::commands::{AppState, CmdResult};
#[cfg(not(target_os = "android"))]
use crate::oauth_commands::browser;

#[cfg(target_os = "android")]
const DESKTOP_ONLY: &str = "Importing from Thunderbird is only on the desktop.";

/// The Thunderbird profiles found in the usual places on this machine, defaults first. Only
/// these and ones the user picks can be read by the other import commands.
#[cfg(not(target_os = "android"))]
#[tauri::command]
pub async fn find_thunderbird_profiles(state: State<'_, AppState>) -> CmdResult<Vec<TbProfile>> {
    let found = tauri::async_runtime::spawn_blocking(tb::find_profiles).await.map_err(crate::commands::internal)?;
    allow_profiles(&state, &found);
    Ok(found)
}

#[cfg(target_os = "android")]
#[tauri::command]
pub async fn find_thunderbird_profiles(state: State<'_, AppState>) -> CmdResult<Vec<serde_json::Value>> {
    let _ = state;
    Err(DESKTOP_ONLY.into())
}

/// Lets the user choose a profile folder; null when they cancel.
#[cfg(not(target_os = "android"))]
#[tauri::command]
pub async fn pick_thunderbird_profile(
    app: AppHandle,
    window: WebviewWindow,
    state: State<'_, AppState>,
) -> CmdResult<Option<TbProfile>> {
    let _ = app;
    let dialog = window.dialog().file().set_title("Choose a Thunderbird profile folder");
    #[cfg(desktop)]
    let dialog = dialog.set_parent(&window);
    let chosen: Option<PathBuf> = tauri::async_runtime::spawn_blocking(move || {
        let _open = crate::updates::NativeDialog::open();
        dialog.blocking_pick_folder().and_then(|p| p.into_path().ok())
    })
    .await
    .map_err(crate::commands::internal)?;
    let Some(path) = chosen else { return Ok(None) };
    if !tb::is_profile(&path) {
        return Err("That folder isn't a Thunderbird profile (it has no prefs.js).".into());
    }
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "Thunderbird".into());
    let profile = TbProfile { name, path, is_default: false };
    allow_profiles(&state, [&profile]);
    Ok(Some(profile))
}

#[cfg(target_os = "android")]
#[tauri::command]
pub async fn pick_thunderbird_profile(
    app: AppHandle,
    window: WebviewWindow,
    state: State<'_, AppState>,
) -> CmdResult<Option<serde_json::Value>> {
    let _ = (app, window, state);
    Err(DESKTOP_ONLY.into())
}

/// Reads the profile's mail accounts and says which can be imported. Blocking work (file
/// IO, SQLite, the primary-password key derivation) runs off the async threads. After a
/// wrong primary password the engine refuses the next one, for any profile, until a wait
/// has passed, and the scan's `wait_secs` says how long; the window can't reset that.
#[cfg(not(target_os = "android"))]
#[tauri::command]
pub async fn scan_thunderbird(
    engine: State<'_, Arc<Engine>>,
    state: State<'_, AppState>,
    path: String,
    primary_password: Option<String>,
) -> CmdResult<TbScan> {
    let profile = allowed_profile(&state, &path)?;
    let engine = engine.inner().clone();
    tauri::async_runtime::spawn_blocking(move || engine.scan_thunderbird(&profile, primary_password.as_deref()))
    .await
    .map_err(crate::commands::internal)?
    .map_err(friendly)
}

#[cfg(target_os = "android")]
#[tauri::command]
pub async fn scan_thunderbird(
    engine: State<'_, Arc<Engine>>,
    state: State<'_, AppState>,
    path: String,
    primary_password: Option<String>,
) -> CmdResult<serde_json::Value> {
    let _ = (engine, state, path, primary_password);
    Err(DESKTOP_ONLY.into())
}

/// Adds one Thunderbird account (and its signature). Saved only once its connection test
/// passes.
#[cfg(not(target_os = "android"))]
#[tauri::command]
pub async fn import_thunderbird_account(
    app: AppHandle,
    state: State<'_, AppState>,
    path: String,
    primary_password: Option<String>,
    key: String,
    password: Option<String>,
    smtp_password: Option<String>,
) -> CmdResult<Account> {
    let profile = allowed_profile(&state, &path)?;
    let engine = app.state::<Arc<Engine>>().inner().clone();
    let account = engine
        .import_thunderbird_account(
            &profile,
            primary_password.as_deref(),
            &key,
            password,
            smtp_password,
            browser(&app),
        )
        .await
        .map_err(friendly)?;
    emit(&app, EngineEvent::FoldersChanged { account_id: account.id });
    Ok(account)
}

#[cfg(target_os = "android")]
#[tauri::command]
pub async fn import_thunderbird_account(
    app: AppHandle,
    state: State<'_, AppState>,
    path: String,
    primary_password: Option<String>,
    key: String,
    password: Option<String>,
    smtp_password: Option<String>,
) -> CmdResult<Account> {
    let _ = (app, state, path, primary_password, key, password, smtp_password);
    Err(DESKTOP_ONLY.into())
}

/// For a Thunderbird account already in OtherLook: brings Thunderbird's outgoing server
/// settings (and its saved outgoing password, or `smtp_password`) across to that account,
/// once a test of them passes. Nothing else about the account changes.
#[cfg(not(target_os = "android"))]
#[tauri::command]
pub async fn repair_thunderbird_outgoing(
    engine: State<'_, Arc<Engine>>,
    state: State<'_, AppState>,
    path: String,
    primary_password: Option<String>,
    key: String,
    smtp_password: Option<String>,
) -> CmdResult<Account> {
    let profile = allowed_profile(&state, &path)?;
    engine
        .repair_thunderbird_outgoing(&profile, primary_password.as_deref(), &key, smtp_password)
        .await
        .map_err(friendly)
}

#[cfg(target_os = "android")]
#[tauri::command]
pub async fn repair_thunderbird_outgoing(
    engine: State<'_, Arc<Engine>>,
    state: State<'_, AppState>,
    path: String,
    primary_password: Option<String>,
    key: String,
    smtp_password: Option<String>,
) -> CmdResult<Account> {
    let _ = (engine, state, path, primary_password, key, smtp_password);
    Err(DESKTOP_ONLY.into())
}

/// Brings the account's Thunderbird signature across (used when the account was added
/// another way, e.g. after editing its settings).
#[cfg(not(target_os = "android"))]
#[tauri::command]
pub async fn import_thunderbird_signature(
    engine: State<'_, Arc<Engine>>,
    state: State<'_, AppState>,
    path: String,
    key: String,
    account_id: i64,
) -> CmdResult<()> {
    let profile = allowed_profile(&state, &path)?;
    let engine = engine.inner().clone();
    tauri::async_runtime::spawn_blocking(move || engine.import_thunderbird_signature(&profile, &key, account_id))
    .await
    .map_err(crate::commands::internal)?
    .map_err(friendly)
}

#[cfg(target_os = "android")]
#[tauri::command]
pub async fn import_thunderbird_signature(
    engine: State<'_, Arc<Engine>>,
    state: State<'_, AppState>,
    path: String,
    key: String,
    account_id: i64,
) -> CmdResult<()> {
    let _ = (engine, state, path, key, account_id);
    Err(DESKTOP_ONLY.into())
}

/// Refused for any profile path OtherLook didn't find or the user didn't choose.
#[cfg(not(target_os = "android"))]
pub const UNKNOWN_PROFILE: &str = "That Thunderbird profile wasn't found or chosen in OtherLook.";

/// Refuses a profile path that `find_thunderbird_profiles` didn't return and the user didn't
/// choose with `pick_thunderbird_profile`. Matching is on the exact string, before any
/// filesystem access, so a compromised webview can't have OtherLook read (or reach over the
/// network for) any other folder.
#[cfg(not(target_os = "android"))]
pub fn check_tb_profile(allowed: &HashSet<String>, path: &str) -> CmdResult<()> {
    if allowed.contains(path) {
        Ok(())
    } else {
        Err(UNKNOWN_PROFILE.into())
    }
}

/// Remembers profiles found or chosen, exactly as the UI is given their paths.
#[cfg(not(target_os = "android"))]
fn allow_profiles<'a>(state: &AppState, profiles: impl IntoIterator<Item = &'a TbProfile>) {
    let mut allowed = lock(&state.tb_profiles);
    for p in profiles {
        allowed.insert(p.path.to_string_lossy().into_owned());
    }
}

#[cfg(not(target_os = "android"))]
fn allowed_profile(state: &AppState, path: &str) -> CmdResult<PathBuf> {
    check_tb_profile(&lock(&state.tb_profiles), path)?;
    Ok(PathBuf::from(path))
}

#[cfg(all(test, not(target_os = "android")))]
mod tests {
    use super::*;

    #[test]
    fn profile_must_have_been_found_or_chosen() {
        let dir = tempfile::tempdir().unwrap();
        let found = dir.path().join("abcd.default-release");
        let other = dir.path().join("efgh.other");
        std::fs::create_dir(&found).unwrap();
        std::fs::create_dir(&other).unwrap();
        let s = |p: &std::path::Path| p.to_string_lossy().into_owned();
        let allowed: HashSet<String> = [s(&found)].into();
        assert!(check_tb_profile(&allowed, &s(&found)).is_ok());
        // Anything else is refused without being looked up: real folders, UNC shares, and
        // the same folder spelt differently.
        assert_eq!(check_tb_profile(&allowed, &s(&other)).unwrap_err(), UNKNOWN_PROFILE);
        assert!(check_tb_profile(&allowed, r"\\attacker\share\profile").is_err());
        assert!(check_tb_profile(&allowed, &format!("{}/", s(&found))).is_err());
        assert!(check_tb_profile(&allowed, &s(&found).to_uppercase()).is_err());
        assert!(check_tb_profile(&allowed, "").is_err());
        assert!(check_tb_profile(&HashSet::new(), &s(&found)).is_err());
    }
}
