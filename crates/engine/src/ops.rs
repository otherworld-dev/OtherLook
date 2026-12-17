//! Local-first operations: apply a change to the store at once, then queue it for replay to
//! the IMAP server.
//!
//! Every operation runs in a single store transaction: it captures where each message lives on
//! the server (uid and Message-ID, folder path), applies the change locally and enqueues one
//! [`Action`] per (account, folder). Either all of that happens or none of it does.
//!
//! The functions take `&Store`; atomicity comes from [`Store::transaction`], which nests, so ops
//! can also be composed inside a caller's own transaction.

use std::collections::HashMap;

use base64::Engine as _;

use crate::model::*;
use crate::store::{Location, Store};
use crate::{Error, Result};

/// Groups locations by (account, folder path), keeping first-seen order.
pub(crate) fn by_folder(locs: &[Location]) -> Vec<((i64, String), Vec<ActionTarget>)> {
    let mut order: Vec<((i64, String), Vec<ActionTarget>)> = Vec::new();
    let mut index: HashMap<(i64, String), usize> = HashMap::new();
    for l in locs {
        let key = (l.account_id, l.folder_path.clone());
        let i = *index.entry(key.clone()).or_insert_with(|| {
            order.push((key, Vec::new()));
            order.len() - 1
        });
        order[i].1.push(l.target.clone());
    }
    order
}

fn ids_of(locs: &[Location]) -> Vec<i64> {
    locs.iter().map(|l| l.id).collect()
}

fn set_flags(store: &Store, ids: &[i64], read: Option<bool>, flagged: Option<bool>) -> Result<()> {
    set_flags_with(store, ids, read, flagged, None)
}

fn set_flags_with(
    store: &Store,
    ids: &[i64],
    read: Option<bool>,
    flagged: Option<bool>,
    answered: Option<bool>,
) -> Result<()> {
    store.transaction(|s| {
        let locs = s.locations(ids)?;
        let ids = ids_of(&locs);
        if let Some(r) = read {
            s.set_read(&ids, r)?;
        }
        if let Some(f) = flagged {
            s.set_flagged(&ids, f)?;
        }
        if let Some(a) = answered {
            s.set_answered(&ids, a)?;
        }
        for ((account_id, folder_path), targets) in by_folder(&locs) {
            s.enqueue(&Action::SetFlags { account_id, folder_path, targets, read, flagged, answered })?;
        }
        Ok(())
    })
}

/// Marks messages read or unread.
pub fn mark_read(store: &Store, ids: &[i64], read: bool) -> Result<()> {
    set_flags(store, ids, Some(read), None)
}

/// Flags or unflags messages.
pub fn set_flagged(store: &Store, ids: &[i64], flagged: bool) -> Result<()> {
    set_flags(store, ids, None, Some(flagged))
}

/// Marks the message a reply was sent to (`in_reply_to`, its Message-ID) as answered: every
/// copy of it, in any account, not marked already, with the time the reply went (`at`, Unix
/// seconds) if that's known. Returns the (account, folder) pairs that changed.
pub fn mark_answered(store: &Store, in_reply_to: &str, at: Option<i64>) -> Result<Vec<(i64, i64)>> {
    let mid = in_reply_to.trim().trim_start_matches('<').trim_end_matches('>');
    if mid.is_empty() {
        return Ok(Vec::new());
    }
    store.transaction(|s| {
        let ids = s.unanswered_ids_by_message_id(mid)?;
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut folders: Vec<(i64, i64)> = s.locations(&ids)?.iter().map(|l| (l.account_id, l.folder_id)).collect();
        folders.sort_unstable();
        folders.dedup();
        set_flags_with(s, &ids, None, None, Some(true))?;
        if let Some(at) = at {
            s.set_answered_at(&ids, at)?;
        }
        Ok(folders)
    })
}

/// Marks every unread message in a folder read. Returns how many changed.
pub fn mark_folder_read(store: &Store, folder_id: i64) -> Result<usize> {
    store.transaction(|s| {
        s.get_folder(folder_id)?;
        let ids = s.unread_ids(folder_id)?;
        set_flags(s, &ids, Some(true), None)?;
        Ok(ids.len())
    })
}

/// Moves already-located messages to `dest` and queues one Move per source folder.
pub(crate) fn move_located(s: &Store, locs: &[Location], dest: &Folder) -> Result<()> {
    if locs.is_empty() {
        return Ok(());
    }
    s.move_local(&ids_of(locs), dest.id)?;
    for ((account_id, folder_path), targets) in by_folder(locs) {
        s.enqueue(&Action::Move { account_id, folder_path, targets, to_path: dest.path.clone() })?;
    }
    Ok(())
}

/// Moves messages to a folder. Messages already there are skipped.
///
/// Within an account that's an IMAP move. To another account (IMAP can't move between
/// servers) each message is uploaded there ([`Action::AppendCopy`]), and only once the new
/// server has it is the original deleted. That needs the whole message stored: one only
/// partly downloaded fails with `Invalid` and nothing changes ([`cross_account_ids`] lists
/// the ones to fetch first).
pub fn move_messages(store: &Store, ids: &[i64], to_folder_id: i64) -> Result<()> {
    store.transaction(|s| {
        let dest = s.get_folder(to_folder_id)?;
        let (same, other): (Vec<Location>, Vec<Location>) = s
            .locations(ids)?
            .into_iter()
            .filter(|l| l.folder_id != dest.id)
            .partition(|l| l.account_id == dest.account_id);
        move_located(s, &same, &dest)?;
        for l in &other {
            copy_to_account(s, l, &dest)?;
        }
        Ok(())
    })
}

/// Ids among `ids` that a move to `to_folder_id` takes to another account, so need their
/// whole source stored first (`Engine::message_source` fetches it).
pub fn cross_account_ids(store: &Store, ids: &[i64], to_folder_id: i64) -> Result<Vec<i64>> {
    let dest = store.get_folder(to_folder_id)?;
    Ok(store.locations(ids)?.into_iter().filter(|l| l.account_id != dest.account_id).map(|l| l.id).collect())
}

/// Moves one message to `dest` in another account locally and queues its upload there.
fn copy_to_account(s: &Store, l: &Location, dest: &Folder) -> Result<()> {
    // The original is deleted once the copy lands, so it must be findable on its server:
    // by uid, or by Message-ID. One just moved there (no uid yet) without a Message-ID
    // can't be, and would be left behind as a duplicate.
    if l.target.uid.is_none() && l.target.message_id.is_none() {
        return Err(Error::Invalid(
            "a message is still settling into its folder; try moving it again in a moment".into(),
        ));
    }
    let raw = s.full_raw(l.id)?.ok_or_else(|| {
        Error::Invalid("a message moving to another account hasn't been fully downloaded yet".into())
    })?;
    let (read, flagged, answered): (bool, bool, bool) = s.conn.query_row(
        "SELECT is_read, is_flagged, is_answered FROM messages WHERE id = ?1",
        [l.id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    s.move_local(&[l.id], dest.id)?;
    s.enqueue_with_blob(
        &Action::AppendCopy {
            account_id: dest.account_id,
            folder_path: dest.path.clone(),
            read,
            flagged,
            answered,
            source: CopySource { account_id: l.account_id, folder_path: l.folder_path.clone(), target: l.target.clone() },
        },
        &raw,
    )?;
    Ok(())
}

/// Creates a folder locally and queues its creation on the server, for callers with no
/// connection (the MCP server); replay creates it, so a move into it straight away works.
/// `parent_folder_id` puts it below a folder of the same account; `None` makes it top-level
/// (or under INBOX where every folder is there). Same naming rules as `Engine::create_folder`.
pub fn create_folder(store: &Store, account_id: i64, parent_folder_id: Option<i64>, name: &str) -> Result<Folder> {
    crate::folders::queue_create(store, account_id, parent_folder_id, name)
}

/// Deletes messages: moved to the account's Trash, or removed for good (Expunge) when they are
/// already in Trash. An account with no Trash folder gets a local "Trash" (role Trash;
/// "INBOX.Trash" where every folder is under INBOX), which replay creates on the server, so
/// a delete is never silently permanent. Returns how many were deleted.
pub fn delete_messages(store: &Store, ids: &[i64]) -> Result<usize> {
    store.transaction(|s| delete_in_tx(s, ids))
}

fn delete_in_tx(s: &Store, ids: &[i64]) -> Result<usize> {
    let locs = s.locations(ids)?;
    let mut trash_of: HashMap<i64, Folder> = HashMap::new();
    let mut expunge: Vec<Location> = Vec::new();
    // Per account, in first-seen order: (trash folder, messages going there).
    let mut to_trash: Vec<(Folder, Vec<Location>)> = Vec::new();
    for l in &locs {
        if l.folder_role == Some(FolderRole::Trash) {
            expunge.push(l.clone());
            continue;
        }
        if let std::collections::hash_map::Entry::Vacant(e) = trash_of.entry(l.account_id) {
            e.insert(role_folder(s, l.account_id, FolderRole::Trash, "Trash")?);
        }
        let trash = &trash_of[&l.account_id];
        if l.folder_id == trash.id {
            expunge.push(l.clone());
            continue;
        }
        match to_trash.iter_mut().find(|(f, _)| f.id == trash.id) {
            Some((_, v)) => v.push(l.clone()),
            None => to_trash.push((trash.clone(), vec![l.clone()])),
        }
    }
    for (trash, group) in &to_trash {
        move_located(s, group, trash)?;
    }
    if !expunge.is_empty() {
        s.delete_local(&ids_of(&expunge))?;
        for ((account_id, folder_path), targets) in by_folder(&expunge) {
            s.enqueue(&Action::Expunge { account_id, folder_path, targets })?;
        }
    }
    Ok(locs.len())
}

/// Moves messages to the account's Archive folder. If the account has none, a local
/// "Archive" folder (role Archive; "INBOX.Archive" where every folder is under INBOX) is
/// created and the queued Move targets it; replay creates it on the server.
pub fn archive_messages(store: &Store, ids: &[i64]) -> Result<()> {
    store.transaction(|s| {
        let locs = s.locations(ids)?;
        let mut accounts: Vec<i64> = Vec::new();
        for l in &locs {
            if !accounts.contains(&l.account_id) {
                accounts.push(l.account_id);
            }
        }
        for account_id in accounts {
            let archive = archive_folder(s, account_id)?;
            let group: Vec<Location> = locs
                .iter()
                .filter(|l| l.account_id == account_id && l.folder_id != archive.id)
                .cloned()
                .collect();
            move_located(s, &group, &archive)?;
        }
        Ok(())
    })
}

/// Where a special folder the account doesn't have yet goes, and the account's delimiter:
/// `name` at the top level, or under "INBOX." (with the account's delimiter) when every
/// other folder the account has is there, as on servers that keep all folders under INBOX.
pub(crate) fn default_folder_path(s: &Store, account_id: i64, name: &str) -> Result<(String, Option<String>)> {
    let folders = s.list_folders(Some(account_id))?;
    let delimiter = crate::folders::account_delimiter(&folders);
    let prefix = crate::folders::top_level_prefix(&folders, delimiter.as_deref());
    Ok((format!("{prefix}{name}"), delimiter))
}

/// The account's folder with `role`. If it has none, a local folder `name` (see
/// [`default_folder_path`]) is made with that role; replay creates it on the server.
pub(crate) fn role_folder(s: &Store, account_id: i64, role: FolderRole, name: &str) -> Result<Folder> {
    if let Some(f) = s.folder_by_role(account_id, role)? {
        return Ok(f);
    }
    let (path, delimiter) = default_folder_path(s, account_id, name)?;
    let id = s.upsert_folder(account_id, &path, name, delimiter.as_deref(), Some(role))?;
    s.get_folder(id)
}

fn archive_folder(s: &Store, account_id: i64) -> Result<Folder> {
    role_folder(s, account_id, FolderRole::Archive, "Archive")
}

/// Deletes every message in `folder_id` from `email` (case-insensitive). With `also_future`
/// a rule is added so later mail from that sender is deleted on arrival. Returns the count.
pub fn delete_from_sender(store: &Store, folder_id: i64, email: &str, also_future: bool) -> Result<usize> {
    let email = email.trim();
    if email.is_empty() {
        return Err(Error::Invalid("sender email is empty".into()));
    }
    store.transaction(|s| {
        let folder = s.get_folder(folder_id)?;
        let ids = s.message_ids_from_sender(folder_id, email)?;
        let n = delete_in_tx(s, &ids)?;
        if also_future {
            s.add_rule(&Rule {
                id: None,
                account_id: folder.account_id,
                from_email: email.to_lowercase(),
                action: RuleAction::Delete,
                sync_id: None,
            })?;
        }
        Ok(n)
    })
}

/// Queues a draft (raw RFC 822) to be appended to the account's Drafts folder (path "Drafts",
/// or "INBOX.Drafts" where every folder is under INBOX, if the account has no Drafts-role
/// folder). Returns the action id.
pub fn queue_draft(store: &Store, account_id: i64, raw: Vec<u8>) -> Result<i64> {
    store.transaction(|s| {
        s.get_account(account_id)?;
        let folder_path = match s.folder_by_role(account_id, FolderRole::Drafts)? {
            Some(f) => f.path,
            None => default_folder_path(s, account_id, "Drafts")?.0,
        };
        s.enqueue(&Action::AppendDraft {
            account_id,
            folder_path,
            raw_base64: base64::engine::general_purpose::STANDARD.encode(raw),
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::tests::{account_input, fts_ok, msg, setup};

    fn actions(s: &Store) -> Vec<Action> {
        s.pending_actions().unwrap().into_iter().map(|(_, a, _)| a).collect()
    }

    /// A target as ops record it for a `msg(..)` with body "x" (size 101) in a folder
    /// never synced (no UIDVALIDITY yet).
    fn t(uid: Option<u32>, mid: &str) -> ActionTarget {
        ActionTarget { uid, message_id: Some(mid.into()), uidvalidity: None, size: Some(101) }
    }

    fn summary(s: &Store, id: i64) -> MessageSummary {
        s.get_message(id).unwrap().summary
    }

    #[test]
    fn ops_mark_answered_marks_every_copy_once() {
        let (s, a, inbox, trash) = setup();
        let id1 = s.upsert_message(&msg(a, inbox, Some(1), "orig@x", ("B", "b@x.example"), "Q", "x", 1)).unwrap();
        let id2 = s.upsert_message(&msg(a, trash, Some(2), "orig@x", ("B", "b@x.example"), "Q", "x", 1)).unwrap();
        let other = s.upsert_message(&msg(a, inbox, Some(3), "other@x", ("B", "b@x.example"), "P", "x", 2)).unwrap();
        assert!(!summary(&s, id1).is_answered);

        let mut changed = mark_answered(&s, "<orig@x>", Some(1_000)).unwrap();
        changed.sort_unstable();
        let mut want = vec![(a, inbox), (a, trash)];
        want.sort_unstable();
        assert_eq!(changed, want);
        assert!(summary(&s, id1).is_answered && summary(&s, id2).is_answered);
        assert!(!summary(&s, other).is_answered);
        assert_eq!(s.get_message(id1).unwrap().replied_at, Some(1_000));
        assert_eq!(s.get_message(other).unwrap().replied_at, None);
        let answered = |path: &str, uid: u32| Action::SetFlags {
            account_id: a,
            folder_path: path.into(),
            targets: vec![t(Some(uid), "orig@x")],
            read: None,
            flagged: None,
            answered: Some(true),
        };
        assert_eq!(actions(&s), vec![answered("INBOX", 1), answered("Trash", 2)]);

        // Replying again, or to something not here, changes nothing.
        assert!(mark_answered(&s, "orig@x", Some(2_000)).unwrap().is_empty());
        assert!(mark_answered(&s, "missing@x", Some(2_000)).unwrap().is_empty());
        assert!(mark_answered(&s, " <> ", Some(2_000)).unwrap().is_empty());
        assert_eq!(actions(&s).len(), 2);
        assert_eq!(s.get_message(id1).unwrap().replied_at, Some(1_000), "the first reply's time stays");
        fts_ok(&s);
    }

    #[test]
    fn ops_replied_at_falls_back_to_the_reply_in_sent() {
        let (s, a, inbox, _) = setup();
        let sent = s.upsert_folder(a, "Sent", "Sent", Some("/"), Some(FolderRole::Sent)).unwrap();
        let id = s.upsert_message(&msg(a, inbox, Some(1), "orig@x", ("B", "b@x.example"), "Q", "x", 100)).unwrap();
        // Someone else's reply to the same message, in the Inbox, doesn't count.
        let mut theirs = msg(a, inbox, Some(2), "theirs@x", ("C", "c@x.example"), "RE: Q", "x", 300);
        theirs.parsed.in_reply_to = Some("orig@x".into());
        s.upsert_message(&theirs).unwrap();
        // Replied to in another mail app: the flag comes down from the server.
        let flags = |answered| ServerFlags { read: true, flagged: false, answered };
        s.set_flags_by_uid(inbox, 1, flags(true)).unwrap();
        assert_eq!(s.get_message(id).unwrap().replied_at, None, "no reply to date it by yet");
        for (uid, date) in [(5, 200), (6, 250)] {
            let mut mine = msg(a, sent, Some(uid), &format!("mine{uid}@x"), ("Me", "me@x.example"), "RE: Q", "x", date);
            mine.parsed.in_reply_to = Some("orig@x".into());
            s.upsert_message(&mine).unwrap();
        }
        assert_eq!(s.get_message(id).unwrap().replied_at, Some(250), "the latest reply in Sent");

        // A time OtherLook recorded wins, and goes when the flag is cleared elsewhere.
        s.set_answered_at(&[id], 260).unwrap();
        assert_eq!(s.get_message(id).unwrap().replied_at, Some(260));
        s.set_flags_by_uid(inbox, 1, flags(false)).unwrap();
        let d = s.get_message(id).unwrap();
        assert!(!d.summary.is_answered);
        assert_eq!(d.replied_at, None);
        s.set_flags_by_uid(inbox, 1, flags(true)).unwrap();
        assert_eq!(s.get_message(id).unwrap().replied_at, Some(250));
    }

    #[test]
    fn ops_set_flags_queued_by_an_older_version_still_reads() {
        let old = r#"{"type":"setFlags","accountId":1,"folderPath":"INBOX","targets":[],"read":true,"flagged":null}"#;
        let act: Action = serde_json::from_str(old).unwrap();
        assert!(matches!(act, Action::SetFlags { read: Some(true), flagged: None, answered: None, .. }));
        // A change that isn't about replies writes no answered field.
        assert!(!serde_json::to_string(&act).unwrap().contains("answered"));
    }

    #[test]
    fn ops_mark_read_and_flag_one_action_per_folder() {
        let (s, a, inbox, trash) = setup();
        let id1 = s.upsert_message(&msg(a, inbox, Some(1), "1@x", ("B", "b@x.example"), "1", "x", 1)).unwrap();
        let id2 = s.upsert_message(&msg(a, trash, Some(2), "2@x", ("B", "b@x.example"), "2", "x", 2)).unwrap();
        let id3 = s.upsert_message(&msg(a, inbox, Some(3), "3@x", ("B", "b@x.example"), "3", "x", 3)).unwrap();
        mark_read(&s, &[id1, id2, id3, id1], true).unwrap();
        assert!(summary(&s, id1).is_read && summary(&s, id2).is_read && summary(&s, id3).is_read);
        assert_eq!(
            actions(&s),
            vec![
                Action::SetFlags {
                    account_id: a,
                    folder_path: "INBOX".into(),
                    targets: vec![t(Some(1), "1@x"), t(Some(3), "3@x")],
                    read: Some(true),
                    flagged: None,
                    answered: None,
                },
                Action::SetFlags {
                    account_id: a,
                    folder_path: "Trash".into(),
                    targets: vec![t(Some(2), "2@x")],
                    read: Some(true),
                    flagged: None,
                    answered: None,
                },
            ]
        );
        set_flagged(&s, &[id3], true).unwrap();
        assert!(summary(&s, id3).is_flagged);
        assert_eq!(
            actions(&s).last().unwrap(),
            &Action::SetFlags {
                account_id: a,
                folder_path: "INBOX".into(),
                targets: vec![t(Some(3), "3@x")],
                read: None,
                flagged: Some(true),
                answered: None,
            }
        );
        // Empty input does nothing.
        mark_read(&s, &[], true).unwrap();
        assert_eq!(actions(&s).len(), 3);
    }

    #[test]
    fn ops_missing_id_changes_nothing() {
        let (s, a, inbox, _) = setup();
        let id = s.upsert_message(&msg(a, inbox, Some(1), "1@x", ("B", "b@x.example"), "1", "x", 1)).unwrap();
        assert!(matches!(mark_read(&s, &[id, 999], true), Err(Error::NotFound(_))));
        assert!(!summary(&s, id).is_read);
        assert!(matches!(delete_messages(&s, &[id, 999]), Err(Error::NotFound(_))));
        assert!(matches!(move_messages(&s, &[id], 999), Err(Error::NotFound(_))));
        assert!(matches!(mark_folder_read(&s, 999), Err(Error::NotFound(_))));
        assert!(matches!(queue_draft(&s, 999, vec![1]), Err(Error::NotFound(_))));
        assert_eq!(summary(&s, id).folder_id, inbox);
        assert!(actions(&s).is_empty());
    }

    #[test]
    fn ops_move_then_delete_before_sync_targets_by_message_id() {
        let (s, a, inbox, trash) = setup();
        let t = |uid, mid| ActionTarget { size: Some(104), ..t(uid, mid) };
        let receipts = s.upsert_folder(a, "INBOX/Receipts", "Receipts", Some("/"), None).unwrap();
        let id = s.upsert_message(&msg(a, inbox, Some(42), "r@x", ("Shop", "shop@x.example"), "Receipt", "paid", 1)).unwrap();

        move_messages(&s, &[id], receipts).unwrap();
        let m = summary(&s, id);
        assert_eq!(m.folder_id, receipts);
        assert!(s.folder_uids(receipts).unwrap().is_empty());

        delete_messages(&s, &[id]).unwrap();
        assert_eq!(summary(&s, id).folder_id, trash);
        assert_eq!(
            actions(&s),
            vec![
                Action::Move {
                    account_id: a,
                    folder_path: "INBOX".into(),
                    targets: vec![t(Some(42), "r@x")],
                    to_path: "INBOX/Receipts".into(),
                },
                Action::Move {
                    account_id: a,
                    folder_path: "INBOX/Receipts".into(),
                    targets: vec![t(None, "r@x")],
                    to_path: "Trash".into(),
                },
            ]
        );
        // And once more from Trash: gone for good, still targeted by Message-ID.
        delete_messages(&s, &[id]).unwrap();
        assert!(matches!(s.get_message(id), Err(Error::NotFound(_))));
        assert_eq!(
            actions(&s).last().unwrap(),
            &Action::Expunge { account_id: a, folder_path: "Trash".into(), targets: vec![t(None, "r@x")] }
        );
        fts_ok(&s);
    }

    #[test]
    fn ops_move_rules() {
        let (s, a, inbox, trash) = setup();
        let id1 = s.upsert_message(&msg(a, inbox, Some(1), "1@x", ("B", "b@x.example"), "1", "x", 1)).unwrap();
        let id2 = s.upsert_message(&msg(a, trash, Some(2), "2@x", ("B", "b@x.example"), "2", "x", 2)).unwrap();
        // Already in the destination: skipped, uid kept.
        move_messages(&s, &[id1, id2], trash).unwrap();
        assert_eq!(s.folder_uids(trash).unwrap(), vec![2]);
        assert_eq!(actions(&s).len(), 1);

    }

    #[test]
    fn ops_move_to_another_account_uploads_a_copy() {
        let (s, a, inbox, trash) = setup();
        let b = s.insert_account(&account_input("b@x.example")).unwrap().id;
        let other = s.upsert_folder(b, "Projects", "Projects", None, None).unwrap();
        let mut m1 = msg(a, inbox, Some(1), "1@x", ("B", "b@x.example"), "1", "x", 1);
        m1.is_read = true;
        let id1 = s.upsert_message(&m1).unwrap();
        let id2 = s.upsert_message(&msg(a, trash, Some(2), "2@x", ("B", "b@x.example"), "2", "x", 2)).unwrap();
        let ids = [id1, id2];
        assert_eq!(cross_account_ids(&s, &ids, other).unwrap(), ids.to_vec());
        assert!(cross_account_ids(&s, &ids, inbox).unwrap().is_empty());

        move_messages(&s, &ids, other).unwrap();
        for id in ids {
            let m = summary(&s, id);
            assert_eq!((m.account_id, m.folder_id), (b, other));
        }
        assert!(s.folder_uids(other).unwrap().is_empty());
        let pending = s.pending_actions().unwrap();
        assert_eq!(pending.len(), 2);
        let (aid, act, _) = &pending[0];
        assert_eq!(
            act,
            &Action::AppendCopy {
                account_id: b,
                folder_path: "Projects".into(),
                read: true,
                flagged: false,
                answered: false,
                source: CopySource { account_id: a, folder_path: "INBOX".into(), target: t(Some(1), "1@x") },
            }
        );
        assert_eq!(s.action_blob(*aid).unwrap().unwrap(), m1.raw);
        assert!(matches!(&pending[1].1, Action::AppendCopy { source, .. } if source.folder_path == "Trash"));

        // The blob goes with its action, whether it completes or fails.
        s.complete_action(*aid).unwrap();
        assert!(s.action_blob(*aid).unwrap().is_none());
        let other_id = pending[1].0;
        s.fail_action(other_id, "no").unwrap();
        assert!(s.action_blob(other_id).unwrap().is_none());
    }

    #[test]
    fn ops_move_to_another_account_needs_a_findable_original() {
        let (s, a, inbox, _) = setup();
        let b = s.insert_account(&account_input("b@x.example")).unwrap().id;
        let other = s.upsert_folder(b, "INBOX", "Inbox", None, Some(FolderRole::Inbox)).unwrap();
        let mut m = msg(a, inbox, None, "x", ("B", "b@x.example"), "No id", "x", 1);
        m.parsed.message_id = None;
        let id = s.upsert_message(&m).unwrap();
        assert!(matches!(move_messages(&s, &[id], other), Err(Error::Invalid(_))));
        assert_eq!(summary(&s, id).folder_id, inbox);
        assert!(actions(&s).is_empty());
        // With a uid it can be found, Message-ID or not.
        let mut m2 = msg(a, inbox, Some(9), "y", ("B", "b@x.example"), "Has uid", "x", 2);
        m2.parsed.message_id = None;
        let id2 = s.upsert_message(&m2).unwrap();
        move_messages(&s, &[id2], other).unwrap();
        assert_eq!(summary(&s, id2).folder_id, other);
    }

    #[test]
    fn ops_move_to_another_account_needs_the_whole_message() {
        let (s, a, inbox, _) = setup();
        let b = s.insert_account(&account_input("b@x.example")).unwrap().id;
        let other = s.upsert_folder(b, "INBOX", "Inbox", None, Some(FolderRole::Inbox)).unwrap();
        let id = s
            .upsert_partial_message(&msg(a, inbox, Some(1), "1@x", ("B", "b@x.example"), "1", "x", 1), crate::partial::SKELETON)
            .unwrap();
        let receipts = s.upsert_folder(a, "Receipts", "Receipts", None, None).unwrap();
        let id2 = s.upsert_message(&msg(a, inbox, Some(2), "2@x", ("B", "b@x.example"), "2", "x", 2)).unwrap();
        s.move_local(&[id2], receipts).unwrap();
        assert!(matches!(move_messages(&s, &[id2, id], other), Err(Error::Invalid(_))));
        // Nothing changed: not even the message that could have moved.
        assert_eq!(summary(&s, id).folder_id, inbox);
        assert_eq!(summary(&s, id2).folder_id, receipts);
        assert!(actions(&s).is_empty());
    }

    #[test]
    fn ops_delete_in_trash_expunges() {
        let (s, a, inbox, trash) = setup();
        let id1 = s.upsert_message(&msg(a, trash, Some(7), "t@x", ("B", "b@x.example"), "1", "x", 1)).unwrap();
        let id2 = s.upsert_message(&msg(a, inbox, Some(8), "i@x", ("B", "b@x.example"), "2", "x", 2)).unwrap();
        assert_eq!(delete_messages(&s, &[id1, id2]).unwrap(), 2);
        assert!(matches!(s.get_message(id1), Err(Error::NotFound(_))));
        assert_eq!(summary(&s, id2).folder_id, trash);
        assert_eq!(
            actions(&s),
            vec![
                Action::Move {
                    account_id: a,
                    folder_path: "INBOX".into(),
                    targets: vec![t(Some(8), "i@x")],
                    to_path: "Trash".into(),
                },
                Action::Expunge { account_id: a, folder_path: "Trash".into(), targets: vec![t(Some(7), "t@x")] },
            ]
        );

        fts_ok(&s);
    }

    #[test]
    fn ops_delete_then_move_back_keeps_the_id() {
        // Undo in the app is a move back to where the message came from.
        let (s, a, inbox, trash) = setup();
        let id = s.upsert_message(&msg(a, inbox, Some(9), "u@x", ("B", "b@x.example"), "Oops", "x", 1)).unwrap();
        delete_messages(&s, &[id]).unwrap();
        assert_eq!(summary(&s, id).folder_id, trash);
        move_messages(&s, &[id], inbox).unwrap();
        assert_eq!(summary(&s, id).folder_id, inbox);
        let moves: Vec<(String, String)> = actions(&s)
            .into_iter()
            .map(|act| match act {
                Action::Move { folder_path, to_path, .. } => (folder_path, to_path),
                other => panic!("unexpected action {other:?}"),
            })
            .collect();
        assert_eq!(moves, vec![("INBOX".into(), "Trash".into()), ("Trash".into(), "INBOX".into())]);
        fts_ok(&s);
    }

    #[test]
    fn ops_delete_without_trash_creates_one() {
        let s = Store::open_in_memory().unwrap();
        let b = s.insert_account(&account_input("b@x.example")).unwrap().id;
        let inbox = s.upsert_folder(b, "INBOX", "Inbox", Some("/"), Some(FolderRole::Inbox)).unwrap();
        s.upsert_folder(b, "Work", "Work", Some("/"), None).unwrap();
        let id = s.upsert_message(&msg(b, inbox, Some(1), "b@x", ("B", "b@x.example"), "3", "x", 3)).unwrap();
        delete_messages(&s, &[id]).unwrap();
        // Not gone for good: moved to a new local Trash, which replay creates on the server.
        let trash = s.folder_by_role(b, FolderRole::Trash).unwrap().expect("Trash created");
        assert_eq!((trash.path.as_str(), trash.name.as_str(), trash.delimiter.as_deref()), ("Trash", "Trash", Some("/")));
        assert_eq!(summary(&s, id).folder_id, trash.id);
        assert_eq!(
            actions(&s),
            vec![Action::Move { account_id: b, folder_path: "INBOX".into(), targets: vec![t(Some(1), "b@x")], to_path: "Trash".into() }]
        );
        // From there, deleting is for good.
        delete_messages(&s, &[id]).unwrap();
        assert!(matches!(s.get_message(id), Err(Error::NotFound(_))));
        assert!(matches!(actions(&s).last().unwrap(), Action::Expunge { folder_path, .. } if folder_path == "Trash"));
        assert_eq!(s.list_folders(Some(b)).unwrap().len(), 3);
        fts_ok(&s);
    }

    #[test]
    fn ops_new_special_folders_follow_the_inbox_prefix() {
        // A server that keeps every folder under "INBOX." with "." between levels, and has
        // no Trash, Archive or Drafts of its own yet.
        let s = Store::open_in_memory().unwrap();
        let a = s.insert_account(&account_input("a@x.example")).unwrap().id;
        let inbox = s.upsert_folder(a, "INBOX", "Inbox", Some("."), Some(FolderRole::Inbox)).unwrap();
        s.upsert_folder(a, "INBOX.Gesendet", "Gesendet", Some("."), Some(FolderRole::Sent)).unwrap();
        s.upsert_folder(a, "INBOX.Projekte", "Projekte", Some("."), None).unwrap();
        let id1 = s.upsert_message(&msg(a, inbox, Some(1), "1@x", ("B", "b@x.example"), "1", "x", 1)).unwrap();
        let id2 = s.upsert_message(&msg(a, inbox, Some(2), "2@x", ("B", "b@x.example"), "2", "x", 2)).unwrap();
        archive_messages(&s, &[id1]).unwrap();
        delete_messages(&s, &[id2]).unwrap();
        queue_draft(&s, a, b"x".to_vec()).unwrap();
        let archive = s.folder_by_role(a, FolderRole::Archive).unwrap().unwrap();
        let trash = s.folder_by_role(a, FolderRole::Trash).unwrap().unwrap();
        assert_eq!((archive.path.as_str(), archive.name.as_str()), ("INBOX.Archive", "Archive"));
        assert_eq!((trash.path.as_str(), trash.name.as_str()), ("INBOX.Trash", "Trash"));
        let acts = actions(&s);
        assert!(matches!(&acts[0], Action::Move { to_path, .. } if to_path == "INBOX.Archive"));
        assert!(matches!(&acts[1], Action::Move { to_path, .. } if to_path == "INBOX.Trash"));
        assert!(matches!(&acts[2], Action::AppendDraft { folder_path, .. } if folder_path == "INBOX.Drafts"));
        assert_eq!(default_folder_path(&s, a, "Sent").unwrap(), ("INBOX.Sent".to_string(), Some(".".to_string())));

        // One folder outside INBOX and the server is a flat one: top level.
        s.upsert_folder(a, "Elsewhere", "Elsewhere", Some("."), None).unwrap();
        assert_eq!(default_folder_path(&s, a, "Sent").unwrap().0, "Sent");
    }

    #[test]
    fn ops_archive_uses_role_folder_or_creates_archive() {
        let (s, a, inbox, _) = setup();
        let id1 = s.upsert_message(&msg(a, inbox, Some(1), "1@x", ("B", "b@x.example"), "1", "x", 1)).unwrap();
        archive_messages(&s, &[id1]).unwrap();
        let archive = s.folder_by_role(a, FolderRole::Archive).unwrap().expect("archive folder created");
        assert_eq!(archive.path, "Archive");
        assert_eq!(archive.delimiter.as_deref(), Some("/"));
        assert_eq!(summary(&s, id1).folder_id, archive.id);
        assert_eq!(
            actions(&s),
            vec![Action::Move {
                account_id: a,
                folder_path: "INBOX".into(),
                targets: vec![t(Some(1), "1@x")],
                to_path: "Archive".into(),
            }]
        );
        // Archiving something already archived does nothing.
        archive_messages(&s, &[id1]).unwrap();
        assert_eq!(actions(&s).len(), 1);

        // An account with its own Archive-role folder uses that path.
        let b = s.insert_account(&account_input("b@x.example")).unwrap().id;
        let inbox_b = s.upsert_folder(b, "INBOX", "Inbox", Some("."), Some(FolderRole::Inbox)).unwrap();
        let arch_b = s.upsert_folder(b, "INBOX.Archives", "Archives", Some("."), Some(FolderRole::Archive)).unwrap();
        let id2 = s.upsert_message(&msg(b, inbox_b, Some(5), "5@x", ("B", "b@x.example"), "5", "x", 5)).unwrap();
        archive_messages(&s, &[id2]).unwrap();
        assert_eq!(summary(&s, id2).folder_id, arch_b);
        assert_eq!(
            actions(&s).last().unwrap(),
            &Action::Move {
                account_id: b,
                folder_path: "INBOX".into(),
                targets: vec![t(Some(5), "5@x")],
                to_path: "INBOX.Archives".into(),
            }
        );
    }

    #[test]
    fn ops_delete_from_sender_with_rule() {
        let (s, a, inbox, trash) = setup();
        s.upsert_message(&msg(a, inbox, Some(1), "1@x", ("N", "News@Shop.example"), "1", "x", 1)).unwrap();
        s.upsert_message(&msg(a, inbox, Some(2), "2@x", ("N", "news@shop.example"), "2", "x", 2)).unwrap();
        let keep = s.upsert_message(&msg(a, inbox, Some(3), "3@x", ("B", "bob@x.example"), "3", "x", 3)).unwrap();

        assert_eq!(delete_from_sender(&s, inbox, "news@shop.example", false).unwrap(), 2);
        assert!(s.rules_for(a).unwrap().is_empty());
        assert_eq!(s.get_folder(inbox).unwrap().total, 1);
        assert_eq!(s.get_folder(trash).unwrap().total, 2);
        assert_eq!(summary(&s, keep).folder_id, inbox);
        // One Move for the whole group.
        let acts = actions(&s);
        assert_eq!(acts.len(), 1);
        assert!(matches!(&acts[0], Action::Move { targets, to_path, .. } if targets.len() == 2 && to_path == "Trash"));

        assert_eq!(delete_from_sender(&s, inbox, "  BOB@x.example ", true).unwrap(), 1);
        let rules = s.rules_for(a).unwrap();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].from_email, "bob@x.example");
        assert!(matches!(rules[0].action, RuleAction::Delete));

        // Nothing left from that sender: still adds the rule, returns 0.
        assert_eq!(delete_from_sender(&s, inbox, "gone@x.example", true).unwrap(), 0);
        assert_eq!(s.rules_for(a).unwrap().len(), 2);
        assert!(matches!(delete_from_sender(&s, inbox, " ", true), Err(Error::Invalid(_))));
    }

    #[test]
    fn ops_mark_folder_read() {
        let (s, a, inbox, _) = setup();
        let id1 = s.upsert_message(&msg(a, inbox, Some(1), "1@x", ("B", "b@x.example"), "1", "x", 1)).unwrap();
        s.upsert_message(&msg(a, inbox, Some(2), "2@x", ("B", "b@x.example"), "2", "x", 2)).unwrap();
        s.set_read(&[id1], true).unwrap();
        assert_eq!(mark_folder_read(&s, inbox).unwrap(), 1);
        assert_eq!(s.get_folder(inbox).unwrap().unread, 0);
        assert_eq!(
            actions(&s),
            vec![Action::SetFlags {
                account_id: a,
                folder_path: "INBOX".into(),
                targets: vec![t(Some(2), "2@x")],
                read: Some(true),
                flagged: None,
                answered: None,
            }]
        );
        assert_eq!(mark_folder_read(&s, inbox).unwrap(), 0);
        assert_eq!(actions(&s).len(), 1);
    }

    #[test]
    fn ops_queue_draft_targets_drafts_folder() {
        let (s, a, _, _) = setup();
        queue_draft(&s, a, b"Subject: hi\r\n\r\nbody".to_vec()).unwrap();
        s.upsert_folder(a, "INBOX.Drafts", "Drafts", Some("."), Some(FolderRole::Drafts)).unwrap();
        queue_draft(&s, a, b"x".to_vec()).unwrap();
        let acts = actions(&s);
        let Action::AppendDraft { folder_path, raw_base64, account_id } = &acts[0] else { panic!() };
        assert_eq!((folder_path.as_str(), *account_id), ("Drafts", a));
        assert_eq!(
            base64::engine::general_purpose::STANDARD.decode(raw_base64).unwrap(),
            b"Subject: hi\r\n\r\nbody"
        );
        assert!(matches!(&acts[1], Action::AppendDraft { folder_path, .. } if folder_path == "INBOX.Drafts"));
    }

    #[test]
    fn ops_action_json_is_camel_case() {
        let json = serde_json::to_value(Action::Move {
            account_id: 1,
            folder_path: "INBOX".into(),
            targets: vec![ActionTarget { uid: None, message_id: Some("m@x".into()), uidvalidity: None, size: None }],
            to_path: "Trash".into(),
        })
        .unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "type": "move", "accountId": 1, "folderPath": "INBOX",
                "targets": [{"uid": null, "messageId": "m@x"}], "toPath": "Trash"
            })
        );
        let ev = serde_json::to_value(EngineEvent::MessagesChanged { folder_ids: vec![1] }).unwrap();
        assert_eq!(ev, serde_json::json!({"type": "messagesChanged", "folderIds": [1]}));
        let ctx: ComposeContext =
            serde_json::from_value(serde_json::json!({"kind": "new", "accountId": 2, "to": []})).unwrap();
        assert!(matches!(ctx, ComposeContext::New { account_id: Some(2), .. }));
    }
}
