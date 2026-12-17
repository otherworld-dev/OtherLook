//! OtherLook Plus: the commands the UI uses, the daily check, and the gate on adding mail
//! accounts (see `otherlook_engine::plus`). The licence check goes to the same endpoint as
//! settings sync.

use std::sync::Arc;
use std::time::Duration;

use otherlook_engine::plus::{self, PlusState, FREE_MAIL_ACCOUNTS};
use otherlook_engine::Engine;
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, State};

use crate::commands::{friendly, CmdResult};

/// The event sent to all windows when what we know about Plus changes.
pub const PLUS_EVENT: &str = "plus-changed";

/// How often the key is checked again while the app runs.
const RECHECK: Duration = Duration::from_secs(24 * 60 * 60);

/// What the UI shows on the OtherLook Plus page.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlusView {
    #[serde(flatten)]
    pub state: PlusState,
    /// Plus features are unlocked now.
    pub is_plus: bool,
    pub free_mail_accounts: usize,
    pub checkout_monthly: &'static str,
    pub checkout_yearly: &'static str,
}

fn view(state: PlusState) -> PlusView {
    PlusView {
        is_plus: state.is_plus(chrono::Utc::now()),
        state,
        free_mail_accounts: FREE_MAIL_ACCOUNTS,
        checkout_monthly: plus::CHECKOUT_MONTHLY,
        checkout_yearly: plus::CHECKOUT_YEARLY,
    }
}

fn changed(app: &AppHandle, v: &PlusView) {
    let _ = app.emit(PLUS_EVENT, v);
}

#[tauri::command]
pub async fn plus_status(engine: State<'_, Arc<Engine>>) -> CmdResult<PlusView> {
    Ok(view(engine.plus_state().map_err(friendly)?))
}

/// Checks the key and keeps it if it unlocks Plus. If this computer is signed in to settings
/// sync, the key is linked to the sync space too (best effort: Plus is unlocked either way).
#[tauri::command]
pub async fn plus_unlock(app: AppHandle, engine: State<'_, Arc<Engine>>, key: String) -> CmdResult<PlusView> {
    let state = engine.plus_unlock(&crate::sync_commands::endpoint(), &key).await.map_err(friendly)?;
    crate::sync_commands::link_plus_key(&app, &engine, key.trim()).await;
    let v = view(state);
    changed(&app, &v);
    Ok(v)
}

/// Asks the server about the stored key again.
#[tauri::command]
pub async fn plus_refresh(app: AppHandle, engine: State<'_, Arc<Engine>>) -> CmdResult<PlusView> {
    let v = view(engine.plus_refresh(&crate::sync_commands::endpoint()).await.map_err(friendly)?);
    changed(&app, &v);
    Ok(v)
}

/// Forgets the key on this computer. Accounts already added stay.
#[tauri::command]
pub async fn plus_remove(app: AppHandle, engine: State<'_, Arc<Engine>>) -> CmdResult<PlusView> {
    engine.plus_remove().map_err(friendly)?;
    let v = view(engine.plus_state().map_err(friendly)?);
    changed(&app, &v);
    Ok(v)
}

/// Refuses a new mail account beyond the free ones without Plus. Accounts already here stay,
/// however many there are.
pub fn check_can_add_mail_account(engine: &Engine) -> CmdResult<()> {
    let count = engine.store().lock().map_err(|_| "the database is busy".to_string())?.list_accounts().map_err(friendly)?.len();
    if count >= FREE_MAIL_ACCOUNTS && !engine.has_plus() {
        return Err(friendly(plus::needs_plus(&format!("for more than {FREE_MAIL_ACCOUNTS} mail accounts"))));
    }
    Ok(())
}

/// Checks the key at start and then daily. No answer changes nothing.
pub fn start(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        loop {
            let Some(engine) = app.try_state::<Arc<Engine>>().map(|e| e.inner().clone()) else { return };
            if engine.plus_key().is_some() {
                let before = engine.plus_state().ok();
                if let Ok(state) = engine.plus_refresh(&crate::sync_commands::endpoint()).await {
                    if before.as_ref() != Some(&state) {
                        changed(&app, &view(state));
                    }
                }
            }
            tokio::time::sleep(RECHECK).await;
        }
    });
}
