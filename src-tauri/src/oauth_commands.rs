//! OAuth2 sign-in for mail accounts (Microsoft 365, Gmail): spotting which provider an
//! address belongs to, signing in through the system browser, and signing in again.

use std::sync::Arc;

use otherlook_engine::oauth::{self, OpenUrl};
use otherlook_engine::{Account, AccountInput, Engine, EngineEvent, Error, OAuthProvider};
use tauri::{AppHandle, State};
use tauri_plugin_opener::OpenerExt;

use crate::commands::{emit, friendly, CmdResult};

/// Opens the provider's sign-in page in the user's browser.
pub(crate) fn browser(app: &AppHandle) -> OpenUrl {
    let app = app.clone();
    Arc::new(move |url: &str| {
        app.opener().open_url(url, None::<&str>).map_err(|e| Error::Invalid(e.to_string()))
    })
}

/// The provider the address most likely belongs to (well-known domains, then MX and
/// autodiscover records), or null.
#[tauri::command]
pub async fn detect_oauth_provider(email: String) -> CmdResult<Option<OAuthProvider>> {
    Ok(oauth::detect::detect(&email).await)
}

/// Signs in with the provider in the browser and adds the account. Takes up to 5 minutes
/// (until the browser comes back), or until `cancel_sign_in`.
#[tauri::command]
pub async fn add_oauth_account(
    app: AppHandle,
    engine: State<'_, Arc<Engine>>,
    input: AccountInput,
    provider: OAuthProvider,
) -> CmdResult<Account> {
    crate::plus_commands::check_can_add_mail_account(&engine)?;
    let account = engine.add_oauth_account(input, provider, browser(&app)).await.map_err(friendly)?;
    emit(&app, EngineEvent::FoldersChanged { account_id: account.id });
    Ok(account)
}

/// Signs an OAuth2 account in again (its sign-in expired or was withdrawn).
#[tauri::command]
pub async fn reauthorize_account(app: AppHandle, engine: State<'_, Arc<Engine>>, id: i64) -> CmdResult<()> {
    engine.reauthorize_account(id, browser(&app)).await.map_err(friendly)
}

/// Stops a sign-in that is waiting for the browser.
#[tauri::command]
pub fn cancel_sign_in(engine: State<'_, Arc<Engine>>) {
    engine.cancel_sign_in();
}
