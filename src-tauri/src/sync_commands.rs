//! Settings sync: the commands the UI uses, and the background loop that keeps this
//! computer's settings in step with the sync space (see `otherlook_engine::settings_sync`).
//!
//! The loop runs a pass on start, [`DEBOUNCE`] after the last local change, and every
//! [`INTERVAL`] (every [`RETRY`] while the server can't be reached or a pass fails); it does
//! nothing while `sync.enabled` isn't "1". Network and server problems
//! are never errors here: they come back in the report's status and show up as
//! `SyncStatusView.lastError`. After every pass the `settings-sync` event goes to all windows
//! with the status and what the pass did.
//!
//! The endpoint is `https://api.otherworld.dev`; debug builds also honour
//! `OTHERLOOK_SYNC_ENDPOINT` (a test-only override, so a test build can use a local server).

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use otherlook_engine::settings_sync::api::{DeviceInfo, LicenceInfo, Limits, SpaceState, Status, SyncApi, SyncError};
use otherlook_engine::settings_sync::http::HttpSyncApi;
use otherlook_engine::settings_sync::space::SyncSpace;
use otherlook_engine::settings_sync::{RemoveScope, SyncReport};
use otherlook_engine::store::settings_sync::{KIND_DAV, KIND_MAIL, SYNC_DEVICE_LABEL, SYNC_EMAIL, SYNC_ENABLED};
use otherlook_engine::{Engine, EngineEvent, Error, SettingsSyncStatus, Store};
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, State};

use crate::commands::{emit, friendly, CmdResult};

/// The event sent to all windows after every pass.
pub const SYNC_EVENT: &str = "settings-sync";

/// The test-only endpoint override (debug builds).
pub const ENDPOINT_ENV: &str = "OTHERLOOK_SYNC_ENDPOINT";

/// Otherworld Web Services.
pub const DEFAULT_ENDPOINT: &str = "https://api.otherworld.dev";

/// How long after a local change the pass runs (more changes in that time push it back).
pub const DEBOUNCE: Duration = Duration::from_secs(5);

/// How often a pass runs with nothing changed here, to pick up changes made elsewhere.
pub const INTERVAL: Duration = Duration::from_secs(15 * 60);

/// How soon the next pass runs after one that couldn't reach the server or failed.
pub const RETRY: Duration = Duration::from_secs(2 * 60);

/// Which endpoint to use, given the override variable's value. Blank means none; release
/// builds ignore it.
fn endpoint_from(override_value: Option<String>) -> String {
    let given = override_value.map(|s| s.trim().trim_end_matches('/').to_string()).filter(|s| !s.is_empty());
    match given {
        Some(url) if cfg!(debug_assertions) => url,
        _ => DEFAULT_ENDPOINT.to_string(),
    }
}

pub(crate) fn endpoint() -> String {
    endpoint_from(std::env::var(ENDPOINT_ENV).ok())
}

fn api() -> CmdResult<HttpSyncApi> {
    HttpSyncApi::new(&endpoint()).map_err(friendly)
}

/// How long after a pass the next one is due: [`RETRY`] if it couldn't reach the server or
/// failed (`None`: it failed locally), otherwise [`INTERVAL`].
pub fn interval_after(status: Option<&SettingsSyncStatus>) -> Duration {
    match status {
        None | Some(SettingsSyncStatus::Offline { .. } | SettingsSyncStatus::Error { .. }) => RETRY,
        Some(_) => INTERVAL,
    }
}

/// How long the loop waits before the next pass. Never run: now. A change waits out the
/// debounce; otherwise the pass is due `interval` after the last one (whichever is sooner).
pub fn next_wait(last_run: Option<Instant>, changed_at: Option<Instant>, now: Instant, interval: Duration) -> Duration {
    let Some(last) = last_run else { return Duration::ZERO };
    let due = interval.saturating_sub(now.saturating_duration_since(last));
    match changed_at {
        Some(changed) => due.min(DEBOUNCE.saturating_sub(now.saturating_duration_since(changed))),
        None => due,
    }
}

// ---------------------------------------------------------------------------- state

#[derive(Default)]
struct Inner {
    /// Unix ms of the last pass that reached the server.
    last_run: Option<i64>,
    last_error: Option<String>,
    /// How the last pass went.
    status: Option<SettingsSyncStatus>,
    /// The space as the last pass saw it; the UI reads this, not the network.
    space: Option<Status>,
}

/// What the commands and the loop share. Managed by the app.
#[derive(Default)]
pub struct SyncRuntime {
    inner: Mutex<Inner>,
}

impl SyncRuntime {
    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }
}

// ---------------------------------------------------------------------------- views

/// Where sync stands, for the Settings page.
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SyncStatusView {
    /// Sync is switched on (`sync.enabled`).
    pub enabled: bool,
    /// This computer has a space key (it has signed in to a space, even if the session ended).
    pub signed_in: bool,
    /// The server ended this computer's session: ask for the passphrase again.
    pub needs_sign_in: bool,
    pub email: Option<String>,
    pub device_label: Option<String>,
    /// The space as the last pass saw it; `None` until a pass has reached the server.
    pub state: Option<SpaceState>,
    pub delete_at: Option<String>,
    pub last_run: Option<i64>,
    pub last_error: Option<String>,
    pub licence: Option<LicenceInfo>,
    pub bytes_used: u64,
    pub limits: Option<Limits>,
    /// The engine's own status of the last pass.
    pub status: SettingsSyncStatus,
}

/// What one pass did.
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SyncReportView {
    pub pulled: u32,
    pub pushed: u32,
    pub conflicts: u32,
    pub removed_accounts: Vec<String>,
    pub kept_accounts: Vec<String>,
    /// Local ids of OAuth2 mail accounts the pass added: they need signing in here.
    pub needs_sign_in: Vec<i64>,
    pub status: SettingsSyncStatus,
}

impl From<&SyncReport> for SyncReportView {
    fn from(r: &SyncReport) -> Self {
        SyncReportView {
            pulled: r.pulled,
            pushed: r.pushed,
            conflicts: r.conflicts,
            removed_accounts: r.removed_accounts.clone(),
            kept_accounts: r.kept_accounts.clone(),
            needs_sign_in: r.needs_sign_in.clone(),
            status: r.status.clone(),
        }
    }
}

/// The payload of the `settings-sync` event.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncEvent {
    pub status: SyncStatusView,
    pub report: Option<SyncReportView>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SyncAccount {
    /// `"mail"` or `"dav"`.
    pub kind: String,
    pub id: i64,
    pub synced: bool,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SyncExclusion {
    pub item_id: String,
    pub label: String,
}

const SIGN_IN_AGAIN: &str = "This computer was signed out of sync. Sign in again to carry on.";

/// The text for a pass's status, if it is a problem.
fn error_text(status: &SettingsSyncStatus) -> Option<String> {
    match status {
        SettingsSyncStatus::Offline { message } | SettingsSyncStatus::Error { message } => Some(message.clone()),
        SettingsSyncStatus::SignInAgain => Some(SIGN_IN_AGAIN.to_string()),
        SettingsSyncStatus::Off | SettingsSyncStatus::Synced { .. } | SettingsSyncStatus::ReadOnly { .. } => None,
    }
}

/// Runs  on the engine's database.
fn with_store<T>(engine: &Engine, f: impl FnOnce(&Store) -> otherlook_engine::Result<T>) -> otherlook_engine::Result<T> {
    let store = engine.store();
    let guard = store.lock().unwrap_or_else(|e| e.into_inner());
    f(&guard)
}

fn setting(engine: &Engine, key: &str) -> Option<String> {
    with_store(engine, |s| s.get_setting(key)).ok().flatten().filter(|v| !v.is_empty())
}

fn build_view(engine: &Engine, rt: &SyncRuntime) -> SyncStatusView {
    let enabled = setting(engine, SYNC_ENABLED).as_deref() == Some("1");
    let store = engine.store();
    let secrets = engine.secrets();
    let signed_in = matches!(SyncSpace::space_key(&store, &secrets), Ok(Some(_)));
    let session = matches!(SyncSpace::loaded(&store, &secrets), Ok(Some(_)));
    let inner = rt.lock();
    // A session the server ended is dropped, so later passes see "off": keep saying so.
    let needs_sign_in = enabled && signed_in && !session;
    let status = if needs_sign_in {
        SettingsSyncStatus::SignInAgain
    } else {
        inner.status.clone().unwrap_or(SettingsSyncStatus::Off)
    };
    let last_error = if needs_sign_in { Some(SIGN_IN_AGAIN.to_string()) } else { inner.last_error.clone() };
    let space = inner.space.clone();
    SyncStatusView {
        enabled,
        signed_in,
        needs_sign_in,
        email: setting(engine, SYNC_EMAIL),
        device_label: setting(engine, SYNC_DEVICE_LABEL),
        state: space.as_ref().map(|s| s.state),
        delete_at: space.as_ref().and_then(|s| s.delete_at.clone()),
        last_run: inner.last_run,
        last_error,
        licence: space.as_ref().map(|s| s.licence.clone()),
        bytes_used: space.as_ref().map_or(0, |s| s.bytes_used),
        limits: space.as_ref().map(|s| s.limits.clone()),
        status,
    }
}

fn send_event(app: &AppHandle, engine: &Engine, rt: &SyncRuntime, report: Option<&SyncReport>) {
    let payload = SyncEvent { status: build_view(engine, rt), report: report.map(SyncReportView::from) };
    if let Err(e) = app.emit(SYNC_EVENT, &payload) {
        log::warn!("couldn't send the sync status to the UI: {e}");
    }
}

// ---------------------------------------------------------------------------- one pass

/// Runs one pass and reports it to every window. A failure of the local database or keychain
/// is kept as `lastError`; nothing here shows a dialog.
async fn run_pass(app: &AppHandle) -> Option<SyncReport> {
    let engine = app.try_state::<Arc<Engine>>()?;
    let rt = app.state::<SyncRuntime>();
    let api = match api() {
        Ok(api) => api,
        Err(message) => {
            log::warn!("settings sync couldn't start: {message}");
            rt.lock().last_error = Some(message);
            send_event(app, &engine, &rt, None);
            return None;
        }
    };
    let report = match engine.sync_settings_now(&api).await {
        Ok(report) => Some(report),
        Err(e) => {
            log::warn!("settings sync failed locally: {e}");
            rt.lock().last_error = Some(friendly(e));
            None
        }
    };
    if let Some(report) = &report {
        record(&engine, &rt, &api, report).await;
        notices(app, report);
    }
    send_event(app, &engine, &rt, report.as_ref());
    report
}

/// Keeps what the Settings page shows between passes.
async fn record(engine: &Engine, rt: &SyncRuntime, api: &dyn SyncApi, report: &SyncReport) {
    let reached = matches!(report.status, SettingsSyncStatus::Synced { .. } | SettingsSyncStatus::ReadOnly { .. });
    // Where the space stands (state, size, licence): one call, only after a good pass.
    let space = if reached {
        match SyncSpace::loaded(&engine.store(), &engine.secrets()) {
            Ok(Some(loaded)) => api.status(&loaded.token).await.ok(),
            _ => None,
        }
    } else {
        None
    };
    let mut inner = rt.lock();
    match &report.status {
        SettingsSyncStatus::Synced { at } | SettingsSyncStatus::ReadOnly { at } => inner.last_run = Some(*at),
        SettingsSyncStatus::Off => {
            inner.last_run = None;
            inner.space = None;
        }
        _ => {}
    }
    if space.is_some() {
        inner.space = space;
    }
    inner.last_error = error_text(&report.status);
    inner.status = Some(report.status.clone());
}

/// Accounts removed or kept by a pass, as notices.
fn notices(app: &AppHandle, report: &SyncReport) {
    for name in &report.removed_accounts {
        let message = format!("{name} was removed on another computer, so it was removed here too.");
        emit(app, EngineEvent::Notice { account_id: 0, message });
    }
    for name in &report.kept_accounts {
        let message = format!(
            "{name} was removed on another computer but has mail waiting to send, so it was kept here and is no longer synced."
        );
        emit(app, EngineEvent::Notice { account_id: 0, message });
    }
}

/// Asks the loop for a pass soon (after signing in or switching sync on).
fn run_soon(engine: &Engine) {
    engine.settings_changed();
}

/// Starts the loop. Call once the engine is managed.
pub fn start(app: &AppHandle) {
    let Some(engine) = app.try_state::<Arc<Engine>>() else { return };
    let notify = engine.settings_changes();
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let mut last_run: Option<Instant> = None;
        let mut changed_at: Option<Instant> = None;
        let mut interval = INTERVAL;
        loop {
            let enabled = match app.try_state::<Arc<Engine>>() {
                Some(engine) => setting(&engine, SYNC_ENABLED).as_deref() == Some("1"),
                None => return,
            };
            if !enabled {
                // Off: wait to be switched on (a sign-in or the switch pokes `notify`).
                notify.notified().await;
                last_run = None;
                changed_at = None;
                continue;
            }
            let wait = next_wait(last_run, changed_at, Instant::now(), interval);
            if wait.is_zero() {
                let report = run_pass(&app).await;
                interval = interval_after(report.as_ref().map(|r| &r.status));
                last_run = Some(Instant::now());
                changed_at = None;
                continue;
            }
            tokio::select! {
                _ = notify.notified() => changed_at = Some(Instant::now()),
                _ = tokio::time::sleep(wait) => {}
            }
        }
    });
}

// ---------------------------------------------------------------------------- commands

fn sync_err(e: SyncError) -> String {
    friendly(Error::from(e))
}

fn token(engine: &Engine) -> CmdResult<String> {
    match SyncSpace::loaded(&engine.store(), &engine.secrets()) {
        Ok(Some(loaded)) => Ok(loaded.token),
        Ok(None) => Err("This computer is not signed in to sync.".into()),
        Err(e) => Err(friendly(e)),
    }
}

#[tauri::command]
pub async fn sync_status(engine: State<'_, Arc<Engine>>, rt: State<'_, SyncRuntime>) -> CmdResult<SyncStatusView> {
    Ok(build_view(&engine, &rt))
}

/// What making a space hands back.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncCreated {
    /// The recovery key as text, to show once.
    pub recovery_text: String,
    /// The space was made but this computer couldn't keep its sign-in: why, for the user, who
    /// must save the recovery key and then sign in.
    pub sign_in_error: Option<String>,
}

/// Makes a new space under a licence and signs this computer in. Once the space is made the
/// recovery key always comes back, even if this computer couldn't keep the sign-in.
#[tauri::command]
pub async fn sync_create(
    engine: State<'_, Arc<Engine>>,
    email: String,
    passphrase: String,
    device_label: String,
    licence_key: String,
) -> CmdResult<SyncCreated> {
    let licence_key = licence_or_plus(&engine, licence_key);
    let done = engine
        .settings_sync_create(&api()?, &email, &passphrase, &device_label, &licence_key)
        .await
        .map_err(friendly)?;
    let sign_in_error = done.not_saved.map(friendly);
    if sign_in_error.is_none() {
        run_soon(&engine);
    }
    Ok(SyncCreated { recovery_text: done.recovery_text, sign_in_error })
}

#[tauri::command]
pub async fn sync_sign_in(
    engine: State<'_, Arc<Engine>>,
    email: String,
    passphrase: String,
    device_label: String,
) -> CmdResult<()> {
    engine.settings_sync_sign_in(&api()?, &email, &passphrase, &device_label).await.map_err(friendly)?;
    run_soon(&engine);
    Ok(())
}

#[tauri::command]
pub async fn sync_recover(
    engine: State<'_, Arc<Engine>>,
    email: String,
    recovery_text: String,
    new_passphrase: String,
    device_label: String,
) -> CmdResult<()> {
    engine
        .settings_sync_recover(&api()?, &email, &recovery_text, &new_passphrase, &device_label)
        .await
        .map_err(friendly)?;
    run_soon(&engine);
    Ok(())
}

#[tauri::command]
pub async fn sync_change_passphrase(engine: State<'_, Arc<Engine>>, current: String, new: String) -> CmdResult<()> {
    SyncSpace::change_passphrase(&api()?, &engine.store(), &engine.secrets(), &current, &new).await.map_err(friendly)
}

/// Makes a new recovery key (the old one stops working). Returns it as text, to show once.
#[tauri::command]
pub async fn sync_new_recovery_key(engine: State<'_, Arc<Engine>>, passphrase: String) -> CmdResult<String> {
    SyncSpace::new_recovery_key(&api()?, &engine.store(), &engine.secrets(), &passphrase).await.map_err(friendly)
}

#[tauri::command]
pub async fn sync_link_licence(
    app: AppHandle,
    engine: State<'_, Arc<Engine>>,
    rt: State<'_, SyncRuntime>,
    licence_key: String,
) -> CmdResult<()> {
    let licence_key = licence_or_plus(&engine, licence_key);
    let status = api()?.link_licence(&token(&engine)?, licence_key.trim()).await.map_err(sync_err)?;
    rt.lock().space = Some(status);
    send_event(&app, &engine, &rt, None);
    Ok(())
}

/// The licence key typed, or the OtherLook Plus key (which includes sync) when none was.
fn licence_or_plus(engine: &Engine, typed: String) -> String {
    if typed.trim().is_empty() {
        engine.plus_key().unwrap_or(typed)
    } else {
        typed
    }
}

/// Links a newly added Plus key to the sync space, if this computer is signed in to one.
/// Best effort: a failure here leaves sync's licence as it was.
pub(crate) async fn link_plus_key(app: &AppHandle, engine: &Engine, key: &str) {
    let Ok(token) = token(engine) else { return };
    let Ok(api) = api() else { return };
    match api.link_licence(&token, key).await {
        Ok(status) => {
            if let Some(rt) = app.try_state::<SyncRuntime>() {
                rt.lock().space = Some(status);
                send_event(app, engine, &rt, None);
            }
        }
        Err(e) => log::warn!("couldn't link the Plus key to settings sync: {e}"),
    }
}

#[tauri::command]
pub async fn sync_devices(engine: State<'_, Arc<Engine>>) -> CmdResult<Vec<DeviceInfo>> {
    api()?.devices(&token(&engine)?).await.map_err(sync_err)
}

#[tauri::command]
pub async fn sync_revoke_device(engine: State<'_, Arc<Engine>>, id: String) -> CmdResult<()> {
    api()?.revoke_device(&token(&engine)?, &id).await.map_err(sync_err)
}

/// Switches sync on or off on this computer. Switching on needs a sign-in already made.
#[tauri::command]
pub async fn sync_set_enabled(
    app: AppHandle,
    engine: State<'_, Arc<Engine>>,
    rt: State<'_, SyncRuntime>,
    enabled: bool,
) -> CmdResult<()> {
    if enabled && !matches!(SyncSpace::space_key(&engine.store(), &engine.secrets()), Ok(Some(_))) {
        return Err("Sign in to a sync space first.".into());
    }
    with_store(&engine, |s| s.set_setting(SYNC_ENABLED, if enabled { "1" } else { "0" })).map_err(friendly)?;
    if enabled {
        run_soon(&engine);
    } else {
        rt.lock().status = Some(SettingsSyncStatus::Off);
    }
    send_event(&app, &engine, &rt, None);
    Ok(())
}

/// Syncs settings now and returns what the pass did. (sync_now is taken by mail sync.)
#[tauri::command]
pub async fn sync_settings_now(app: AppHandle) -> CmdResult<SyncReportView> {
    match run_pass(&app).await {
        Some(report) => Ok(SyncReportView::from(&report)),
        None => {
            let rt = app.state::<SyncRuntime>();
            let message = rt.lock().last_error.clone();
            Err(message.unwrap_or_else(|| "Sync couldn't run.".into()))
        }
    }
}

/// Signs this computer out of sync. Accounts and settings stay, and so does the space.
#[tauri::command]
pub async fn sync_sign_out(
    app: AppHandle,
    engine: State<'_, Arc<Engine>>,
    rt: State<'_, SyncRuntime>,
) -> CmdResult<()> {
    engine.settings_sync_sign_out().await.map_err(friendly)?;
    *rt.lock() = Inner::default();
    send_event(&app, &engine, &rt, None);
    Ok(())
}

/// Deletes the space on the server (every computer loses it), then signs out.
#[tauri::command]
pub async fn sync_delete_space(
    app: AppHandle,
    engine: State<'_, Arc<Engine>>,
    rt: State<'_, SyncRuntime>,
) -> CmdResult<()> {
    engine.settings_sync_delete_space(&api()?).await.map_err(friendly)?;
    *rt.lock() = Inner::default();
    send_event(&app, &engine, &rt, None);
    Ok(())
}

/// Ticks or unticks a mail (`"mail"`) or Nextcloud (`"dav"`) account for sync.
#[tauri::command]
pub async fn sync_set_account_synced(
    engine: State<'_, Arc<Engine>>,
    kind: String,
    id: i64,
    synced: bool,
) -> CmdResult<()> {
    engine.set_account_synced(&kind, id, synced).await.map_err(friendly)
}

/// Every account with whether it is synced here (an account nobody has chosen for is not).
#[tauri::command]
pub async fn sync_accounts(engine: State<'_, Arc<Engine>>) -> CmdResult<Vec<SyncAccount>> {
    with_store(&engine, |s| {
            let mut out = Vec::new();
            let mail: Vec<i64> = s.list_accounts()?.into_iter().map(|a| a.id).collect();
            let dav: Vec<i64> = s.list_dav_accounts()?.into_iter().map(|a| a.id).collect();
            for (kind, ids) in [(KIND_MAIL, mail), (KIND_DAV, dav)] {
                let chosen = s.sync_accounts(kind)?;
                for id in ids {
                    let synced = chosen.iter().any(|(c, on)| *c == id && *on);
                    out.push(SyncAccount { kind: kind.to_string(), id, synced });
                }
            }
            Ok(out)
        })
        .map_err(friendly)
}

/// Items kept out of sync on this computer (an account removed here only).
#[tauri::command]
pub async fn sync_exclusions(engine: State<'_, Arc<Engine>>) -> CmdResult<Vec<SyncExclusion>> {
    let rows = engine.exclusions().map_err(friendly)?;
    Ok(rows.into_iter().map(|(item_id, label)| SyncExclusion { item_id, label }).collect())
}

#[tauri::command]
pub async fn sync_clear_exclusion(engine: State<'_, Arc<Engine>>, item_id: String) -> CmdResult<()> {
    engine.clear_exclusion(&item_id).await.map_err(friendly)
}

/// Which way a removal goes; `None` is this computer only (a plain removal when sync is off).
pub fn scope_or_default(scope: Option<RemoveScope>) -> RemoveScope {
    scope.unwrap_or(RemoveScope::ThisComputer)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(base: Instant, secs: u64) -> Instant {
        base + Duration::from_secs(secs)
    }

    #[test]
    fn a_change_waits_out_the_debounce() {
        let t0 = Instant::now();
        assert_eq!(next_wait(Some(t0), Some(at(t0, 98)), at(t0, 100), INTERVAL), Duration::from_secs(3));
    }

    #[test]
    fn with_no_change_the_next_pass_is_fifteen_minutes_after_the_last() {
        let t0 = Instant::now();
        assert_eq!(next_wait(Some(t0), None, at(t0, 60), INTERVAL), Duration::from_secs(14 * 60));
    }

    #[test]
    fn after_a_pass_that_could_not_reach_the_server_or_failed_the_next_is_two_minutes_later() {
        let t0 = Instant::now();
        let offline = SettingsSyncStatus::Offline { message: "down".into() };
        let error = SettingsSyncStatus::Error { message: "oops".into() };
        for status in [Some(&offline), Some(&error), None] {
            let interval = interval_after(status);
            assert_eq!(interval, RETRY);
            assert_eq!(next_wait(Some(t0), None, at(t0, 30), interval), Duration::from_secs(90));
            assert_eq!(next_wait(Some(t0), None, at(t0, 3 * 60), interval), Duration::ZERO);
        }
        for status in [
            SettingsSyncStatus::Synced { at: 1 },
            SettingsSyncStatus::ReadOnly { at: 1 },
            SettingsSyncStatus::SignInAgain,
            SettingsSyncStatus::Off,
        ] {
            assert_eq!(interval_after(Some(&status)), INTERVAL, "{status:?}");
        }
    }

    #[test]
    fn never_run_means_now() {
        let t0 = Instant::now();
        assert_eq!(next_wait(None, None, t0, INTERVAL), Duration::ZERO);
        assert_eq!(next_wait(None, Some(t0), t0, INTERVAL), Duration::ZERO);
    }

    #[test]
    fn a_pass_that_is_overdue_or_debounced_long_ago_is_due_now() {
        let t0 = Instant::now();
        assert_eq!(next_wait(Some(t0), None, at(t0, 20 * 60), INTERVAL), Duration::ZERO);
        assert_eq!(next_wait(Some(t0), Some(at(t0, 10)), at(t0, 30), INTERVAL), Duration::ZERO);
    }

    #[test]
    fn a_change_never_waits_longer_than_the_interval_allows() {
        let t0 = Instant::now();
        // Last pass 14m59s ago, change just now: the regular pass is due in 1 s.
        let now = at(t0, 14 * 60 + 59);
        assert_eq!(next_wait(Some(t0), Some(now), now, INTERVAL), Duration::from_secs(1));
    }

    #[test]
    fn the_endpoint_override_is_debug_only_and_ignores_blanks() {
        let got = endpoint_from(Some("  http://127.0.0.1:8765/  ".into()));
        if cfg!(debug_assertions) {
            assert_eq!(got, "http://127.0.0.1:8765");
        } else {
            assert_eq!(got, DEFAULT_ENDPOINT);
        }
        assert_eq!(endpoint_from(Some("   ".into())), DEFAULT_ENDPOINT);
        assert_eq!(endpoint_from(None), DEFAULT_ENDPOINT);
    }

    #[test]
    fn problems_become_last_error_text() {
        assert_eq!(error_text(&SettingsSyncStatus::Synced { at: 1 }), None);
        assert_eq!(error_text(&SettingsSyncStatus::ReadOnly { at: 1 }), None);
        assert_eq!(error_text(&SettingsSyncStatus::Offline { message: "down".into() }).as_deref(), Some("down"));
        assert_eq!(error_text(&SettingsSyncStatus::SignInAgain).as_deref(), Some(SIGN_IN_AGAIN));
    }

    #[test]
    fn removal_defaults_to_this_computer() {
        assert_eq!(scope_or_default(None), RemoveScope::ThisComputer);
        assert_eq!(scope_or_default(Some(RemoveScope::Everywhere)), RemoveScope::Everywhere);
    }
}