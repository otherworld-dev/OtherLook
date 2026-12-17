//! Snooze: a message leaves the Inbox for its account's Snoozed folder until a chosen time,
//! then comes back unread.
//!
//! The move is a real IMAP move (queued like any other, see [`crate::ops`]), so other clients
//! see the message in Snoozed rather than in the Inbox, and the `$Snoozed` keyword marks it
//! where the server keeps keywords. The wake time is local: the `snoozes` table, keyed by
//! account and Message-ID (sync may re-create a moved message's row, so its local id isn't
//! stable). The engine's scheduler calls [`wake_due`] every second; if the message has left
//! Snoozed by then (moved or deleted, here or on another device) the snooze is dropped
//! quietly.

use crate::model::*;
use crate::ops::{by_folder, move_located, role_folder};
use crate::store::{Location, Store};
use crate::{Error, Result};

/// The IMAP keyword a snoozed message carries while it waits in Snoozed.
pub const SNOOZED_KEYWORD: &str = "$Snoozed";

/// How long a message that came back from snooze is listed as "Snoozed" in the Inbox.
pub const SHOWN_AFTER_WAKE: i64 = 24 * 60 * 60;

/// A message that came back from snooze.
#[derive(Debug, Clone, PartialEq)]
pub struct Woken {
    pub account_id: i64,
    /// Local id of the message (now in the Inbox).
    pub id: i64,
    pub subject: String,
    /// Sender's name, or address when there's no name.
    pub from: String,
    /// The Snoozed folder it left and the Inbox it went to.
    pub folder_ids: Vec<i64>,
}

fn bare_mid(l: &Location) -> Option<String> {
    let mid = l.target.message_id.as_deref()?.trim().trim_start_matches('<').trim_end_matches('>').trim();
    (!mid.is_empty()).then(|| mid.to_string())
}

fn accounts_of(locs: &[Location]) -> Vec<i64> {
    let mut out: Vec<i64> = Vec::new();
    for l in locs {
        if !out.contains(&l.account_id) {
            out.push(l.account_id);
        }
    }
    out
}

fn inbox_of(s: &Store, account_id: i64) -> Result<Option<Folder>> {
    match s.folder_by_role(account_id, FolderRole::Inbox)? {
        Some(f) => Ok(Some(f)),
        None => s.folder_by_path(account_id, "INBOX"),
    }
}

fn keyword(s: &Store, locs: &[Location], on: bool) -> Result<()> {
    for ((account_id, folder_path), targets) in by_folder(locs) {
        s.enqueue(&Action::SetKeyword {
            account_id,
            folder_path,
            targets,
            keyword: SNOOZED_KEYWORD.to_string(),
            on,
        })?;
    }
    Ok(())
}

/// Snoozes messages until `wake_at` (Unix seconds, after `now`): each moves to its
/// account's Snoozed folder (made locally if the account has none, "INBOX.Snoozed" where
/// every folder is under INBOX; replay creates it on the server), gets `$Snoozed`, and its
/// wake time is recorded. A message already in Snoozed just gets the new time. Refused for a
/// message without a Message-ID. All or nothing. Returns the folders whose contents changed.
pub fn snooze_messages(store: &Store, ids: &[i64], wake_at: i64, now: i64) -> Result<Vec<i64>> {
    if wake_at <= now {
        return Err(Error::Invalid("Choose a time in the future to snooze until.".into()));
    }
    store.transaction(|s| {
        let locs = s.locations(ids)?;
        if locs.iter().any(|l| bare_mid(l).is_none()) {
            return Err(Error::Invalid(
                "This message has no Message-ID, so OtherLook can't keep track of it while it's snoozed.".into(),
            ));
        }
        let mut touched: Vec<i64> = Vec::new();
        for account_id in accounts_of(&locs) {
            let folder = role_folder(s, account_id, FolderRole::Snoozed, "Snoozed")?;
            let group: Vec<Location> = locs.iter().filter(|l| l.account_id == account_id).cloned().collect();
            for l in &group {
                s.upsert_snooze(account_id, &bare_mid(l).unwrap_or_default(), wake_at, now)?;
            }
            let moving: Vec<Location> = group.into_iter().filter(|l| l.folder_id != folder.id).collect();
            for l in &moving {
                if !touched.contains(&l.folder_id) {
                    touched.push(l.folder_id);
                }
            }
            // Set where the message is now, before the move: the keyword travels with it.
            keyword(s, &moving, true)?;
            move_located(s, &moving, &folder)?;
            touched.push(folder.id);
        }
        Ok(touched)
    })
}

/// Brings snoozed messages back to the Inbox now, as they are (no unread, no "came back"
/// mark), and forgets their snoozes. Messages not in Snoozed only lose the snooze. Returns
/// the folders whose contents changed.
pub fn unsnooze_messages(store: &Store, ids: &[i64]) -> Result<Vec<i64>> {
    store.transaction(|s| {
        let locs = s.locations(ids)?;
        let mut touched: Vec<i64> = Vec::new();
        for account_id in accounts_of(&locs) {
            let group: Vec<Location> = locs.iter().filter(|l| l.account_id == account_id).cloned().collect();
            for mid in group.iter().filter_map(bare_mid) {
                s.delete_snooze(account_id, &mid)?;
            }
            let snoozed: Vec<Location> =
                group.into_iter().filter(|l| l.folder_role == Some(FolderRole::Snoozed)).collect();
            if snoozed.is_empty() {
                continue;
            }
            let inbox = inbox_of(s, account_id)?
                .ok_or_else(|| Error::Invalid("This account has no Inbox to bring the message back to.".into()))?;
            keyword(s, &snoozed, false)?;
            move_located(s, &snoozed, &inbox)?;
            for l in &snoozed {
                if !touched.contains(&l.folder_id) {
                    touched.push(l.folder_id);
                }
            }
            touched.push(inbox.id);
        }
        Ok(touched)
    })
}

/// Wakes every snooze due by `now`: the message goes back to the Inbox, unread, without
/// `$Snoozed`, and its snooze is kept (woken) so the list can show "Snoozed" for
/// [`SHOWN_AFTER_WAKE`]. A snooze whose message is no longer in Snoozed is dropped. Older
/// woken snoozes are forgotten. One transaction.
pub fn wake_due(store: &Store, now: i64) -> Result<Vec<Woken>> {
    store.transaction(|s| {
        s.prune_woken_snoozes(now - SHOWN_AFTER_WAKE)?;
        let mut out = Vec::new();
        for due in s.due_snoozes(now)? {
            let found = match s.folder_by_role(due.account_id, FolderRole::Snoozed)? {
                Some(folder) => s.message_in_folder_by_mid(folder.id, &due.message_id)?.map(|id| (folder, id)),
                None => None,
            };
            let inbox = inbox_of(s, due.account_id)?;
            let (Some((snoozed, id)), Some(inbox)) = (found, inbox) else {
                log::info!("snooze: <{}> has left Snoozed; dropping its snooze", due.message_id);
                s.delete_snooze(due.account_id, &due.message_id)?;
                continue;
            };
            let locs = s.locations(&[id])?;
            s.set_read(&[id], false)?;
            for ((account_id, folder_path), targets) in by_folder(&locs) {
                s.enqueue(&Action::SetFlags { account_id, folder_path, targets, read: Some(false), flagged: None, answered: None })?;
            }
            keyword(s, &locs, false)?;
            move_located(s, &locs, &inbox)?;
            s.mark_snooze_woken(due.account_id, &due.message_id, now)?;
            let m = s.get_message(id)?.summary;
            out.push(Woken {
                account_id: due.account_id,
                id,
                subject: m.subject,
                from: if m.from_name.trim().is_empty() { m.from_email } else { m.from_name },
                folder_ids: vec![snoozed.id, inbox.id],
            });
        }
        Ok(out)
    })
}

/// Snoozed messages, and ones back in the Inbox from snooze within [`SHOWN_AFTER_WAKE`].
pub fn list_snoozes(store: &Store, now: i64) -> Result<Vec<Snooze>> {
    store.list_snoozes(now - SHOWN_AFTER_WAKE)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::tests::{msg, setup};

    const NOW: i64 = 1_800_000_000;

    fn actions(s: &Store) -> Vec<Action> {
        s.pending_actions().unwrap().into_iter().map(|(_, a, _)| a).collect()
    }

    fn summary(s: &Store, id: i64) -> MessageSummary {
        s.get_message(id).unwrap().summary
    }

    #[test]
    fn snooze_moves_to_a_new_snoozed_folder_and_wakes_unread() {
        let (s, a, inbox, _) = setup();
        let id = s.upsert_message(&msg(a, inbox, Some(4), "z@x", ("Zoe", "z@x.example"), "Later", "x", 1)).unwrap();
        s.set_read(&[id], true).unwrap();

        let touched = snooze_messages(&s, &[id], NOW + 3600, NOW).unwrap();
        let folder = s.folder_by_role(a, FolderRole::Snoozed).unwrap().expect("Snoozed folder made");
        assert_eq!((folder.path.as_str(), folder.name.as_str()), ("Snoozed", "Snoozed"));
        assert_eq!(touched, vec![inbox, folder.id]);
        assert_eq!(summary(&s, id).folder_id, folder.id);
        let acts = actions(&s);
        assert!(matches!(&acts[0], Action::SetKeyword { folder_path, keyword, on: true, .. }
            if folder_path == "INBOX" && keyword == "$Snoozed"));
        assert!(matches!(&acts[1], Action::Move { folder_path, to_path, .. } if folder_path == "INBOX" && to_path == "Snoozed"));
        assert_eq!(
            list_snoozes(&s, NOW).unwrap(),
            vec![Snooze { message_id: id, account_id: a, wake_at: NOW + 3600, woken_at: None }]
        );

        // Not yet.
        assert!(wake_due(&s, NOW + 3599).unwrap().is_empty());
        assert_eq!(summary(&s, id).folder_id, folder.id);

        let woken = wake_due(&s, NOW + 3600).unwrap();
        assert_eq!(woken.len(), 1);
        assert_eq!((woken[0].id, woken[0].subject.as_str(), woken[0].from.as_str()), (id, "Later", "Zoe"));
        assert_eq!(woken[0].folder_ids, vec![folder.id, inbox]);
        let m = summary(&s, id);
        assert_eq!(m.folder_id, inbox);
        assert!(!m.is_read, "comes back unread");
        let acts = actions(&s);
        assert!(matches!(&acts[2], Action::SetFlags { folder_path, read: Some(false), .. } if folder_path == "Snoozed"));
        assert!(matches!(&acts[3], Action::SetKeyword { folder_path, on: false, .. } if folder_path == "Snoozed"));
        assert!(matches!(&acts[4], Action::Move { folder_path, to_path, .. } if folder_path == "Snoozed" && to_path == "INBOX"));

        // Shown as back from snooze for a day, then forgotten.
        assert_eq!(
            list_snoozes(&s, NOW + 3600 + 60).unwrap(),
            vec![Snooze { message_id: id, account_id: a, wake_at: NOW + 3600, woken_at: Some(NOW + 3600) }]
        );
        assert!(wake_due(&s, NOW + 3600 + SHOWN_AFTER_WAKE + 1).unwrap().is_empty());
        assert!(list_snoozes(&s, NOW + 3600 + SHOWN_AFTER_WAKE + 1).unwrap().is_empty());
        assert_eq!(s.next_snooze_wake().unwrap(), None);
    }

    #[test]
    fn snooze_under_inbox_where_every_folder_is() {
        let s = Store::open_in_memory().unwrap();
        let a = s.insert_account(&crate::store::tests::account_input("a@x.example")).unwrap().id;
        let inbox = s.upsert_folder(a, "INBOX", "Inbox", Some("."), Some(FolderRole::Inbox)).unwrap();
        s.upsert_folder(a, "INBOX.Sent", "Sent", Some("."), Some(FolderRole::Sent)).unwrap();
        let id = s.upsert_message(&msg(a, inbox, Some(1), "m@x", ("B", "b@x.example"), "S", "x", 1)).unwrap();
        snooze_messages(&s, &[id], NOW + 10, NOW).unwrap();
        let folder = s.folder_by_role(a, FolderRole::Snoozed).unwrap().unwrap();
        assert_eq!(folder.path, "INBOX.Snoozed");
    }

    #[test]
    fn snooze_needs_a_future_time_and_a_message_id() {
        let (s, a, inbox, _) = setup();
        let id = s.upsert_message(&msg(a, inbox, Some(1), "m@x", ("B", "b@x.example"), "S", "x", 1)).unwrap();
        assert!(matches!(snooze_messages(&s, &[id], NOW, NOW), Err(Error::Invalid(_))));
        let mut no_mid = msg(a, inbox, Some(2), "", ("B", "b@x.example"), "T", "x", 1);
        no_mid.parsed.message_id = None;
        let bare = s.upsert_message(&no_mid).unwrap();
        assert!(matches!(snooze_messages(&s, &[id, bare], NOW + 60, NOW), Err(Error::Invalid(_))));
        // All or nothing: the good one didn't move either.
        assert_eq!(summary(&s, id).folder_id, inbox);
        assert!(actions(&s).is_empty());
        assert!(list_snoozes(&s, NOW).unwrap().is_empty());
    }

    #[test]
    fn snooze_again_changes_the_time_without_moving() {
        let (s, a, inbox, _) = setup();
        let id = s.upsert_message(&msg(a, inbox, Some(1), "m@x", ("B", "b@x.example"), "S", "x", 1)).unwrap();
        snooze_messages(&s, &[id], NOW + 60, NOW).unwrap();
        let before = actions(&s).len();
        snooze_messages(&s, &[id], NOW + 7200, NOW + 1).unwrap();
        assert_eq!(actions(&s).len(), before, "already in Snoozed");
        assert!(wake_due(&s, NOW + 61).unwrap().is_empty());
        assert_eq!(list_snoozes(&s, NOW).unwrap()[0].wake_at, NOW + 7200);
    }

    #[test]
    fn snooze_dropped_quietly_when_the_message_left_snoozed() {
        let (s, a, inbox, trash) = setup();
        let id1 = s.upsert_message(&msg(a, inbox, Some(1), "1@x", ("B", "b@x.example"), "One", "x", 1)).unwrap();
        let id2 = s.upsert_message(&msg(a, inbox, Some(2), "2@x", ("B", "b@x.example"), "Two", "x", 1)).unwrap();
        snooze_messages(&s, &[id1, id2], NOW + 60, NOW).unwrap();
        // One moved to Trash here (or on another device), the other gone from the server.
        crate::ops::move_messages(&s, &[id1], trash).unwrap();
        s.delete_local(&[id2]).unwrap();
        let before = actions(&s).len();
        assert!(wake_due(&s, NOW + 60).unwrap().is_empty());
        assert_eq!(summary(&s, id1).folder_id, trash, "left where the user put it");
        assert_eq!(actions(&s).len(), before);
        assert!(s.due_snoozes(NOW + 60).unwrap().is_empty(), "snoozes dropped");
    }

    #[test]
    fn unsnooze_brings_it_back_as_it_was() {
        let (s, a, inbox, _) = setup();
        let id = s.upsert_message(&msg(a, inbox, Some(1), "m@x", ("B", "b@x.example"), "S", "x", 1)).unwrap();
        s.set_read(&[id], true).unwrap();
        snooze_messages(&s, &[id], NOW + 60, NOW).unwrap();
        let snoozed = s.folder_by_role(a, FolderRole::Snoozed).unwrap().unwrap();
        let touched = unsnooze_messages(&s, &[id]).unwrap();
        assert_eq!(touched, vec![snoozed.id, inbox]);
        let m = summary(&s, id);
        assert_eq!(m.folder_id, inbox);
        assert!(m.is_read, "unsnoozing by hand doesn't mark it unread");
        assert!(matches!(actions(&s).last().unwrap(), Action::Move { to_path, .. } if to_path == "INBOX"));
        assert!(list_snoozes(&s, NOW).unwrap().is_empty());
        assert!(wake_due(&s, NOW + 60).unwrap().is_empty());
    }

    #[test]
    fn snooze_wake_survives_sync_recreating_the_row() {
        // Keyed by Message-ID: the row sync stores in Snoozed after the move replays is found.
        let (s, a, inbox, _) = setup();
        let id = s.upsert_message(&msg(a, inbox, Some(1), "m@x", ("B", "b@x.example"), "S", "x", 1)).unwrap();
        snooze_messages(&s, &[id], NOW + 60, NOW).unwrap();
        let snoozed = s.folder_by_role(a, FolderRole::Snoozed).unwrap().unwrap();
        s.delete_local(&[id]).unwrap();
        let again = s.upsert_message(&msg(a, snoozed.id, Some(9), "m@x", ("B", "b@x.example"), "S", "x", 1)).unwrap();
        let woken = wake_due(&s, NOW + 60).unwrap();
        assert_eq!(woken.len(), 1);
        assert_eq!(woken[0].id, again);
        assert_eq!(summary(&s, again).folder_id, inbox);
    }
}
