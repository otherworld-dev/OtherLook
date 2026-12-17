//! Snooze and Send Later commands (`ui/src/lib/api.ts`). The engine does the work
//! (`otherlook_engine::snooze`, and the Outbox in `Engine::schedule_send` and friends);
//! these run it off the main thread and tell the UI what changed.

use std::sync::Arc;

use otherlook_engine::{ComposeContext, Draft, Engine, EngineEvent, FolderRole, OutboxItem, Snooze};
use tauri::{AppHandle, State};

use crate::commands::{emit, friendly, lock, open_composer_window, AppState, CmdResult};

/// Runs `f` with the engine on the blocking pool (engine calls lock the store).
async fn blocking<T, F>(engine: &Arc<Engine>, f: F) -> CmdResult<T>
where
    T: Send + 'static,
    F: FnOnce(&Engine) -> otherlook_engine::Result<T> + Send + 'static,
{
    let engine = engine.clone();
    tauri::async_runtime::spawn_blocking(move || f(&engine))
        .await
        .map_err(|e| format!("Something went wrong inside OtherLook: {e}"))?
        .map_err(friendly)
}

fn messages_changed(app: &AppHandle, mut folder_ids: Vec<i64>) {
    let mut seen = std::collections::HashSet::new();
    folder_ids.retain(|id| seen.insert(*id));
    if !folder_ids.is_empty() {
        emit(app, EngineEvent::MessagesChanged { folder_ids });
    }
}

/// Snoozes messages until `until` (Unix seconds): they go to the account's Snoozed folder
/// (made if it has none) and come back to the Inbox, unread, at that time.
#[tauri::command]
pub async fn snooze_messages(app: AppHandle, engine: State<'_, Arc<Engine>>, ids: Vec<i64>, until: i64) -> CmdResult<()> {
    let (folders, created) = blocking(&engine, move |e| {
        let had = |e: &Engine| -> otherlook_engine::Result<Vec<i64>> {
            let store = e.store();
            let s = lock(&store);
            Ok(s.list_accounts()?
                .into_iter()
                .filter(|a| s.folder_by_role(a.id, FolderRole::Snoozed).ok().flatten().is_some())
                .map(|a| a.id)
                .collect())
        };
        let before = had(e)?;
        let folders = e.snooze(&ids, until)?;
        let created: Vec<i64> = had(e)?.into_iter().filter(|a| !before.contains(a)).collect();
        Ok((folders, created))
    })
    .await?;
    for account_id in created {
        emit(&app, EngineEvent::FoldersChanged { account_id });
    }
    messages_changed(&app, folders);
    Ok(())
}

/// Brings snoozed messages back to the Inbox now.
#[tauri::command]
pub async fn unsnooze_messages(app: AppHandle, engine: State<'_, Arc<Engine>>, ids: Vec<i64>) -> CmdResult<()> {
    let folders = blocking(&engine, move |e| e.unsnooze(&ids)).await?;
    messages_changed(&app, folders);
    Ok(())
}

/// Snoozed messages, and ones lately back from snooze.
#[tauri::command]
pub async fn list_snoozes(engine: State<'_, Arc<Engine>>) -> CmdResult<Vec<Snooze>> {
    blocking(&engine, |e| e.snoozes()).await
}

/// Send Later from the composer: built now, the way Send would, and sent at `send_at`
/// (Unix seconds) by the engine, even if the app is closed then (it goes on the next start).
#[tauri::command]
pub async fn schedule_send(
    engine: State<'_, Arc<Engine>>,
    state: State<'_, AppState>,
    draft: Draft,
    send_at: i64,
) -> CmdResult<OutboxItem> {
    // As send_message: only files the user chose with Attach File.
    if draft.attachments.iter().any(|p| !state.was_picked(p)) {
        return Err("An attachment wasn't chosen through Attach File.".into());
    }
    let mut draft = draft;
    let cleanup = {
        let store = engine.store();
        let s = lock(&store);
        crate::commands::materialise_replaced(&state, &s, &mut draft)?
    };
    let result = engine.schedule_send(draft, send_at).await.map_err(friendly);
    if let Some(dir) = cleanup {
        let _ = std::fs::remove_dir_all(dir);
    }
    result
}

/// The Outbox: scheduled messages, soonest first.
#[tauri::command]
pub async fn list_outbox(engine: State<'_, Arc<Engine>>) -> CmdResult<Vec<OutboxItem>> {
    blocking(&engine, |e| e.outbox()).await
}

#[tauri::command]
pub async fn send_scheduled_now(engine: State<'_, Arc<Engine>>, id: i64) -> CmdResult<()> {
    blocking(&engine, move |e| e.send_scheduled_now(id)).await
}

#[tauri::command]
pub async fn cancel_scheduled(engine: State<'_, Arc<Engine>>, id: i64) -> CmdResult<()> {
    blocking(&engine, move |e| e.cancel_scheduled(id)).await
}

/// Edit: takes the message out of the Outbox, makes it a draft again and opens it in a
/// composer window.
#[tauri::command]
pub async fn edit_scheduled(
    app: AppHandle,
    engine: State<'_, Arc<Engine>>,
    state: State<'_, AppState>,
    id: i64,
) -> CmdResult<()> {
    let message_id = blocking(&engine, move |e| e.edit_scheduled(id)).await?;
    open_composer_window(&app, &state, ComposeContext::EditDraft { message_id })
        .map_err(|e| format!("The message is in Drafts now, but its window couldn't open: {e}"))
}
