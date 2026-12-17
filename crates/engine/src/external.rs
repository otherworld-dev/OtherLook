//! Changes another process makes to the database, which the app otherwise never hears about:
//! the MCP server deleting, moving or flagging mail, or adding events and contacts.

use crate::dav::sync::DavShared;
use crate::dav_model::DavEvent;
use crate::model::EngineEvent;
use crate::sync::Shared;
use std::collections::BTreeMap;
use std::time::Duration;

/// How often the database is checked for another process's changes.
const CHECK_EVERY: Duration = Duration::from_secs(1);

/// The database's version as the engine starts, for [`run`]. Read before the watcher is
/// spawned, so a change another process makes before the task first runs still counts.
pub(crate) fn starting_version(sh: &Shared) -> Option<i64> {
    sh.with_store(|s| s.data_version()).ok()
}

/// Watches for commits from other connections and tells the UI to reload: every folder and
/// every collection, since what changed isn't recorded. Runs until aborted.
pub(crate) async fn run(sh: Shared, dav: DavShared, mut seen: Option<i64>) {
    let mut tick = tokio::time::interval(CHECK_EVERY);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        let version = match sh.with_store(|s| s.data_version()) {
            Ok(v) => v,
            Err(e) => {
                log::warn!("external changes: {e}");
                continue;
            }
        };
        if seen.replace(version) == Some(version) {
            continue;
        }
        log::debug!("external changes: database changed by another process");
        if let Err(e) = announce(&sh, &dav) {
            log::warn!("external changes: {e}");
        }
    }
}

fn announce(sh: &Shared, dav: &DavShared) -> crate::Result<()> {
    let folder_ids: Vec<i64> = sh.with_store(|s| s.list_folders(None))?.iter().map(|f| f.id).collect();
    if !folder_ids.is_empty() {
        sh.emit(EngineEvent::MessagesChanged { folder_ids });
    }
    let mut collections: BTreeMap<i64, Vec<i64>> = BTreeMap::new();
    for c in dav.with_store(|s| s.list_collections(None))? {
        collections.entry(c.dav_account_id).or_default().push(c.id);
    }
    for (dav_account_id, collection_ids) in collections {
        dav.emit(DavEvent::CollectionsChanged { dav_account_id, collection_ids });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::model::{EngineEvent, FolderRole};
    use crate::{ops, Store};
    use std::sync::Arc;
    use std::time::Duration;

    /// Only another connection's commits move it on, so the app's own syncing never sets off
    /// a reload.
    #[test]
    fn external_data_version_ignores_own_writes() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("v.db");
        let app = Store::open(&db).unwrap();
        let v = app.data_version().unwrap();
        app.insert_account(&crate::store::tests::account_input("sam@example.org")).unwrap();
        assert_eq!(app.data_version().unwrap(), v);
        let other = Store::open(&db).unwrap();
        other.insert_account(&crate::store::tests::account_input("alex@example.com")).unwrap();
        assert_ne!(app.data_version().unwrap(), v);
    }

    /// Like the MCP server: its own connection to the same file deletes a message. The
    /// engine announces the Inbox changed, so the open message list drops it. On one thread the
    /// watcher can't run before the delete, so this also checks a change made straight after
    /// start is still seen.
    #[tokio::test(flavor = "current_thread")]
    async fn external_delete_is_announced() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("x.db");
        let engine = crate::Engine::new(&db, Arc::new(crate::MemorySecrets::new())).unwrap();
        let (inbox, id) = engine
            .with_store(|s| {
                let a = s.insert_account(&crate::store::tests::account_input("sam@example.org"))?.id;
                s.upsert_folder(a, "Trash", "Trash", Some("/"), Some(FolderRole::Trash))?;
                let inbox = s.upsert_folder(a, "INBOX", "Inbox", Some("/"), Some(FolderRole::Inbox))?;
                let m = crate::store::tests::msg(a, inbox, Some(1), "m@x", ("Alex Example", "alex@example.com"), "Sample", "x", 1);
                Ok((inbox, s.upsert_message(&m)?))
            })
            .unwrap();
        let mut events = engine.subscribe();
        engine.start();

        let other = Store::open(&db).unwrap();
        assert_eq!(ops::delete_messages(&other, &[id]).unwrap(), 1);
        drop(other);

        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            match tokio::time::timeout_at(deadline, events.recv()).await.expect("MessagesChanged for the Inbox") {
                Ok(EngineEvent::MessagesChanged { folder_ids }) if folder_ids.contains(&inbox) => break,
                _ => continue,
            }
        }
        engine.shutdown();
    }
}
