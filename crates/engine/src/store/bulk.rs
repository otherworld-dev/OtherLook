//! Whole-list answers for bulk actions: the list only loads a page at a time, so Arrange by
//! From's group counts and "select everything (from this sender)" come from here instead.
//!
//! A [`BulkScope`] is the list being shown: one folder or every Inbox (All Inboxes), all of
//! it or only the unread (or flagged) messages, as [`crate::model::ListQuery`] has them.
//!
//! Senders are matched on their address, case-insensitively (Unicode lower case, done here
//! rather than with SQLite's ASCII-only `lower()`), which is how the UI groups them.

use std::collections::HashMap;

use rusqlite::params_from_iter;
use rusqlite::types::Value;
use serde::{Deserialize, Serialize};

use super::Store;
use crate::{Error, Result};

/// One sender in a list: (address in lower case, display name, messages, unread).
pub type SenderCount = (String, String, u32, u32);

/// Which messages a bulk query covers: the same set `list_messages` pages through.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BulkScope {
    /// The folder; ignored when `unified_inbox` is set.
    pub folder_id: Option<i64>,
    /// Every account's Inbox together (All Inboxes).
    #[serde(default)]
    pub unified_inbox: bool,
    /// Only unread messages (the Unread filter).
    #[serde(default)]
    pub unread_only: bool,
    /// Only flagged messages.
    #[serde(default)]
    pub flagged_only: bool,
}

impl BulkScope {
    /// Every message of one folder.
    pub fn folder(folder_id: i64) -> BulkScope {
        BulkScope { folder_id: Some(folder_id), ..BulkScope::default() }
    }

    /// Every message in every Inbox.
    pub fn unified() -> BulkScope {
        BulkScope { unified_inbox: true, ..BulkScope::default() }
    }

    /// The `WHERE` clause (on `messages`, unaliased) and its arguments.
    fn condition(&self) -> Result<(String, Vec<Value>)> {
        let mut sql = String::new();
        let mut args: Vec<Value> = Vec::new();
        if self.unified_inbox {
            sql.push_str("folder_id IN (SELECT id FROM folders WHERE role = 'inbox')");
        } else if let Some(folder_id) = self.folder_id {
            sql.push_str("folder_id = ?");
            args.push(folder_id.into());
        } else {
            return Err(Error::Invalid("a bulk query needs a folder or the unified inbox".into()));
        }
        if self.unread_only {
            sql.push_str(" AND is_read = 0");
        }
        if self.flagged_only {
            sql.push_str(" AND is_flagged = 1");
        }
        Ok((sql, args))
    }
}

impl Store {
    /// Every sender in a folder with how many messages they have there and how many are
    /// unread. See [`Store::sender_counts_in`].
    pub fn sender_counts(&self, folder_id: i64) -> Result<Vec<SenderCount>> {
        self.sender_counts_in(&BulkScope::folder(folder_id))
    }

    /// Every sender in the scope with how many of its messages they sent and how many of
    /// those are unread. The name is the one on their newest message there (empty if it had
    /// none). Sorted like the list's sender order: by name (or address), case-insensitively.
    pub fn sender_counts_in(&self, scope: &BulkScope) -> Result<Vec<SenderCount>> {
        let (cond, args) = scope.condition()?;
        // Grouped on the exact address first; SQLite's bare column with MAX() takes the
        // name from the newest row of each group.
        let mut stmt = self.conn.prepare_cached(&format!(
            "SELECT from_email, from_name, MAX(date), COUNT(*), SUM(is_read = 0)
             FROM messages WHERE {cond} GROUP BY from_email"
        ))?;
        let rows = stmt.query_map(params_from_iter(args), |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, Option<i64>>(4)?.unwrap_or(0),
            ))
        })?;
        // Then merged on the lower-cased address: (name, newest date, count, unread).
        let mut merged: HashMap<String, (String, i64, u32, u32)> = HashMap::new();
        let mut order: Vec<String> = Vec::new();
        for row in rows {
            let (email, name, date, count, unread) = row?;
            let key = email.trim().to_lowercase();
            let count = u32::try_from(count).unwrap_or(u32::MAX);
            let unread = u32::try_from(unread).unwrap_or(u32::MAX);
            match merged.get_mut(&key) {
                Some(entry) => {
                    if date > entry.1 {
                        entry.0 = name;
                        entry.1 = date;
                    }
                    entry.2 = entry.2.saturating_add(count);
                    entry.3 = entry.3.saturating_add(unread);
                }
                None => {
                    order.push(key.clone());
                    merged.insert(key, (name, date, count, unread));
                }
            }
        }
        let mut out: Vec<SenderCount> = order
            .into_iter()
            .map(|key| {
                let (name, _, count, unread) = merged.remove(&key).unwrap_or_default();
                (key, name.trim().to_string(), count, unread)
            })
            .collect();
        let label = |s: &SenderCount| if s.1.is_empty() { s.0.clone() } else { s.1.to_lowercase() };
        out.sort_by(|a, b| label(a).cmp(&label(b)).then_with(|| a.0.cmp(&b.0)));
        Ok(out)
    }

    /// Ids of every message in a folder, newest first; only those from `from_email`
    /// (case-insensitive) when given.
    pub fn folder_message_ids(&self, folder_id: i64, from_email: Option<&str>) -> Result<Vec<i64>> {
        self.message_ids_in(&BulkScope::folder(folder_id), from_email)
    }

    /// Ids of every message in the scope, newest first (the list's date order); only those
    /// from `from_email` (case-insensitive) when given.
    pub fn message_ids_in(&self, scope: &BulkScope, from_email: Option<&str>) -> Result<Vec<i64>> {
        let (cond, args) = scope.condition()?;
        let mut stmt = self.conn.prepare_cached(&format!(
            "SELECT id, from_email FROM messages WHERE {cond} ORDER BY date DESC, id DESC"
        ))?;
        let want = from_email.map(|e| e.trim().to_lowercase());
        let rows =
            stmt.query_map(params_from_iter(args), |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
        let mut out = Vec::new();
        for row in rows {
            let (id, email) = row?;
            if want.as_ref().is_none_or(|w| email.trim().to_lowercase() == *w) {
                out.push(id);
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::BulkScope;
    use crate::model::*;
    use crate::store::tests::{account_input, msg, setup};

    #[test]
    fn sender_counts_and_ids_cover_the_whole_folder() {
        let (s, a, inbox, trash) = setup();
        let mut ids = Vec::new();
        for i in 0..1200i64 {
            // Bob in two spellings of his address, then Carol, then a nameless sender.
            let (name, email) = match i % 4 {
                0 => ("Bob Old", "bob@example.com"),
                1 => ("Bob Example", "BOB@Example.com"),
                2 => ("Carol", "carol@example.org"),
                _ => ("", "noreply@example.net"),
            };
            let mut m = msg(a, inbox, Some(i as u32 + 1), &format!("m{i}@x"), (name, email), "s", "b", 1000 + i);
            m.is_read = i % 3 == 0;
            ids.push(s.upsert_message(&m).unwrap());
        }
        s.upsert_message(&msg(a, trash, Some(1), "t@x", ("Bob", "bob@example.com"), "s", "b", 5)).unwrap();

        let counts = s.sender_counts(inbox).unwrap();
        assert_eq!(counts.len(), 3, "{counts:?}");
        let bob = counts.iter().find(|c| c.0 == "bob@example.com").unwrap();
        assert_eq!(bob.2, 600);
        // Unread: i % 4 in {0, 1} and i % 3 != 0.
        let unread = (0..1200).filter(|i| i % 4 < 2 && i % 3 != 0).count() as u32;
        assert_eq!(bob.3, unread);
        // The newest of Bob's messages (i = 1197, i % 4 == 1) names him.
        assert_eq!(bob.1, "Bob Example");
        let nobody = counts.iter().find(|c| c.0 == "noreply@example.net").unwrap();
        assert_eq!((nobody.1.as_str(), nobody.2), ("", 300));
        // Sorted by name, falling back to the address.
        let order: Vec<&str> = counts.iter().map(|c| c.0.as_str()).collect();
        assert_eq!(order, ["bob@example.com", "carol@example.org", "noreply@example.net"]);

        let all = s.folder_message_ids(inbox, None).unwrap();
        assert_eq!(all.len(), 1200);
        assert_eq!(all[0], *ids.last().unwrap(), "newest first");
        let bobs = s.folder_message_ids(inbox, Some(" Bob@EXAMPLE.com ")).unwrap();
        assert_eq!(bobs.len(), 600);
        assert!(bobs.iter().all(|id| ids.iter().position(|x| x == id).unwrap() % 4 < 2));
        assert!(s.folder_message_ids(inbox, Some("nobody@example.com")).unwrap().is_empty());
        assert!(s.sender_counts(9999).unwrap().is_empty());
    }

    #[test]
    fn bulk_scopes_cover_all_inboxes_and_the_unread_and_flagged_views() {
        let (s, a, inbox, trash) = setup();
        let b = s.insert_account(&account_input("second@example.org")).unwrap().id;
        let inbox2 = s.upsert_folder(b, "INBOX", "Inbox", Some("/"), Some(FolderRole::Inbox)).unwrap();
        let put = |acc: i64, folder: i64, n: u32, from: (&str, &str), read: bool, flagged: bool| {
            let mut m = msg(acc, folder, Some(n), &format!("{folder}-{n}@x"), from, "s", "b", 1000 + n as i64);
            m.is_read = read;
            m.is_flagged = flagged;
            s.upsert_message(&m).unwrap()
        };
        let sam1 = put(a, inbox, 1, ("Sam Sample", "sam@example.com"), false, false);
        let sam2 = put(a, inbox, 2, ("Sam Sample", "sam@example.com"), true, true);
        let alex = put(a, inbox, 3, ("Alex Example", "alex@example.org"), false, true);
        let sam3 = put(b, inbox2, 4, ("Sam S", "SAM@example.com"), false, false);
        let pat = put(b, inbox2, 5, ("Pat Placeholder", "pat@example.net"), true, false);
        put(a, trash, 6, ("Sam Sample", "sam@example.com"), false, false); // not an Inbox

        // All Inboxes: both accounts' Inboxes, nothing else, newest first.
        let all = BulkScope::unified();
        assert_eq!(s.message_ids_in(&all, None).unwrap(), vec![pat, sam3, alex, sam2, sam1]);
        assert_eq!(s.message_ids_in(&all, Some("sam@EXAMPLE.com")).unwrap(), vec![sam3, sam2, sam1]);
        let counts = s.sender_counts_in(&all).unwrap();
        let sam = counts.iter().find(|c| c.0 == "sam@example.com").unwrap();
        assert_eq!((sam.1.as_str(), sam.2, sam.3), ("Sam S", 3, 2), "{counts:?}");
        assert_eq!(counts.len(), 3);

        // The Unread view of All Inboxes.
        let unread = BulkScope { unread_only: true, ..BulkScope::unified() };
        assert_eq!(s.message_ids_in(&unread, None).unwrap(), vec![sam3, alex, sam1]);
        let counts = s.sender_counts_in(&unread).unwrap();
        assert_eq!(
            counts.iter().map(|c| (c.0.as_str(), c.2, c.3)).collect::<Vec<_>>(),
            [("alex@example.org", 1, 1), ("sam@example.com", 2, 2)]
        );

        // The Unread view of one folder, and flagged only.
        let folder_unread = BulkScope { unread_only: true, ..BulkScope::folder(inbox) };
        assert_eq!(s.message_ids_in(&folder_unread, None).unwrap(), vec![alex, sam1]);
        let flagged = BulkScope { flagged_only: true, ..BulkScope::folder(inbox) };
        assert_eq!(s.message_ids_in(&flagged, None).unwrap(), vec![alex, sam2]);
        let both = BulkScope { flagged_only: true, unread_only: true, ..BulkScope::unified() };
        assert_eq!(s.message_ids_in(&both, None).unwrap(), vec![alex]);

        // The ids match what the list shows for the same query.
        let listed: Vec<i64> = s
            .list_messages(&ListQuery {
                folder_id: None,
                unified_inbox: true,
                sort: SortOrder::DateDesc,
                unread_only: true,
                flagged_only: false,
                offset: 0,
                limit: 0,
            })
            .unwrap()
            .into_iter()
            .map(|m| m.id)
            .collect();
        assert_eq!(listed, s.message_ids_in(&unread, None).unwrap());

        // A scope with neither a folder nor the unified inbox is refused.
        assert!(s.message_ids_in(&BulkScope::default(), None).is_err());
        assert!(s.sender_counts_in(&BulkScope { unread_only: true, ..BulkScope::default() }).is_err());
    }
}
