//! Contact groups (vCard CATEGORIES), as Nextcloud's Contacts app keeps them: a group is
//! just the cards that name it. Renaming or deleting a group, and adding cards to it or
//! taking them out, change only CATEGORIES on the cards involved (through `vcard::apply`),
//! in one local transaction; the next sync pushes them like any other edit. Cards in
//! read-only address books are left alone. Group names match without regard to case, as
//! the group list shows them.

use std::collections::BTreeMap;

use super::*;

fn same(a: &str, b: &str) -> bool {
    a.trim().to_lowercase() == b.trim().to_lowercase()
}

fn group_name(name: &str) -> Result<String> {
    let n = name.trim();
    if n.is_empty() {
        return Err(Error::Invalid("Enter a name for the group".into()));
    }
    Ok(n.to_string())
}

/// Ids of the cards in writable address books that are in group `name`.
fn members(store: &Store, name: &str) -> Result<Vec<i64>> {
    let mut out = Vec::new();
    for coll in store.list_collections(None)? {
        if coll.kind != CollectionKind::AddressBook || coll.read_only {
            continue;
        }
        for c in store.contact_summaries(Some(coll.id), None)? {
            if c.groups.iter().any(|g| same(g, name)) {
                out.push(c.id);
            }
        }
    }
    Ok(out)
}

/// Rewrites the groups of each card in `ids` with `f` (None: leave the card alone). Returns
/// how many cards changed.
fn regroup(store: &Store, ids: &[i64], f: impl Fn(&[String]) -> Option<Vec<String>>) -> Result<u32> {
    let mut ids = ids.to_vec();
    ids.sort_unstable();
    ids.dedup();
    let mut touched: BTreeMap<i64, (CollectionRow, Vec<i64>)> = BTreeMap::new();
    let changed = store.transaction(|s| {
        let ctx = s.index_ctx()?;
        let mut rows: BTreeMap<i64, Option<CollectionRow>> = BTreeMap::new();
        let mut changed = 0u32;
        for &id in &ids {
            let o = s.live_object(id, ObjKind::Contact)?;
            let row = match rows.get(&o.collection_id) {
                Some(r) => r.clone(),
                None => {
                    let r = writable(s, o.collection_id, ObjKind::Contact).ok();
                    rows.insert(o.collection_id, r.clone());
                    r
                }
            };
            let Some(row) = row else { continue };
            let mut c = vcard::parse(&o.raw)?;
            let Some(groups) = f(&c.groups) else { continue };
            if groups == c.groups {
                continue;
            }
            c.groups = groups;
            // Leave the photo as stored.
            c.photo = None;
            let raw = vcard::apply(Some(&o.raw), &c)?;
            if raw == o.raw {
                continue;
            }
            s.update_local_object(id, &raw, &ctx)?;
            changed += 1;
            let entry = touched.entry(row.dav_account_id).or_insert_with(|| (row.clone(), Vec::new()));
            entry.1.push(row.id);
        }
        Ok(changed)
    })?;
    for (_, (row, mut colls)) in touched {
        colls.sort_unstable();
        emit_changed(store, &row, &colls);
    }
    Ok(changed)
}

/// Renames a contact group on every card in it (merging into `new_name` if that group
/// exists too). Returns how many cards changed.
pub fn rename_contact_group(store: &Store, old_name: &str, new_name: &str) -> Result<u32> {
    let new_name = group_name(new_name)?;
    let old = old_name.trim().to_string();
    if old.is_empty() || old == new_name {
        return Ok(0);
    }
    let ids = members(store, &old)?;
    regroup(store, &ids, |groups| {
        let mut out: Vec<String> = Vec::new();
        for g in groups {
            let g = if same(g, &old) { new_name.clone() } else { g.clone() };
            if !out.iter().any(|x| same(x, &g)) {
                out.push(g);
            }
        }
        Some(out)
    })
}

/// Deletes a contact group: it's taken off every card in it (the cards stay). Returns how
/// many cards changed.
pub fn delete_contact_group(store: &Store, name: &str) -> Result<u32> {
    let ids = members(store, name)?;
    regroup(store, &ids, |groups| Some(groups.iter().filter(|g| !same(g, name)).cloned().collect()))
}

/// Adds the contacts `ids` to group `name` (making it, if it's new). Returns how many cards
/// changed: ones already in it, or in a read-only address book, aren't.
pub fn add_to_group(store: &Store, ids: &[i64], name: &str) -> Result<u32> {
    let name = group_name(name)?;
    // Spelled as the group already is, if it exists.
    let name = store.contact_group_names()?.into_iter().find(|g| same(g, &name)).unwrap_or(name);
    regroup(store, ids, |groups| {
        if groups.iter().any(|g| same(g, &name)) {
            return None;
        }
        let mut out = groups.to_vec();
        out.push(name.clone());
        Some(out)
    })
}

/// Takes the contacts `ids` out of group `name`. Returns how many cards changed.
pub fn remove_from_group(store: &Store, ids: &[i64], name: &str) -> Result<u32> {
    regroup(store, ids, |groups| {
        groups.iter().any(|g| same(g, name)).then(|| groups.iter().filter(|g| !same(g, name)).cloned().collect())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dav::discovery::{Homes, RemoteCollection};
    use crate::store::dav::Dirty;

    const BOOKS: &str = "/remote.php/dav/addressbooks/users/u/";

    /// A store with a writable and a read-only address book. Returns (store, writable, read-only).
    fn setup() -> (Store, i64, i64) {
        let s = Store::open_in_memory().unwrap();
        let input = DavAccountInput { name: "NC".into(), server_url: "https://nc.example".into(), username: "u".into(), accept_invalid_certs: false };
        let homes = Homes { principal: "/p/".into(), carddav_home: Some(BOOKS.into()), caldav_home: None };
        let acct = s.insert_dav_account(&input, &homes).unwrap();
        let book = |slug: &str, read_only: bool| RemoteCollection {
            href: format!("{BOOKS}{slug}/"),
            kind: CollectionKind::AddressBook,
            name: slug.into(),
            color: None,
            read_only,
            supports_events: false,
            supports_tasks: false,
            ctag: None,
            sync_token: None,
        };
        s.apply_collection_list(acct.id, "https://nc.example", &[book("contacts", false), book("shared", true)]).unwrap();
        let all = s.list_collections(None).unwrap();
        let id = |n: &str| all.iter().find(|c| c.name == n).unwrap().id;
        (s, id("contacts"), id("shared"))
    }

    fn pulled(s: &Store, book: i64, name: &str, raw: &str) -> i64 {
        let coll = s.collection_row(book).unwrap();
        let href = format!("{}{name}.vcf", coll.href);
        s.store_server_object(&coll, &href, Some("\"1\""), raw, &s.index_ctx().unwrap()).unwrap();
        s.object_by_href(book, &href).unwrap().unwrap().id
    }

    fn card(uid: &str, name: &str, extra: &str) -> String {
        format!(
            "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:{uid}\r\nFN:{name}\r\nN:{name};;;;\r\nitem1.EMAIL;TYPE=INTERNET:{uid}@example.com\r\nitem1.X-ABLabel:Old work\r\nX-CUSTOM:keep me\r\nPHOTO;ENCODING=b;TYPE=JPEG:/9j/4AAQSkZJRgABAQ\r\n{extra}REV:20200101T000000Z\r\nEND:VCARD\r\n"
        )
    }

    /// Lines that differ between two cards, apart from REV.
    fn changed(before: &str, after: &str) -> (Vec<String>, Vec<String>) {
        let a: Vec<&str> = before.split("\r\n").filter(|l| !l.starts_with("REV:")).collect();
        let b: Vec<&str> = after.split("\r\n").filter(|l| !l.starts_with("REV:")).collect();
        (
            b.iter().filter(|l| !a.contains(l)).map(|l| l.to_string()).collect(),
            a.iter().filter(|l| !b.contains(l)).map(|l| l.to_string()).collect(),
        )
    }

    fn groups(s: &Store, id: i64) -> Vec<String> {
        get_contact(s, id).unwrap().groups
    }

    #[test]
    fn dav_contact_groups_touch_only_categories() {
        let (s, book, shared) = setup();
        let ann_raw = card("alex", "Alex Example", "CATEGORIES:Family\r\n");
        let ann = pulled(&s, book, "alex", &ann_raw);
        let bob = pulled(&s, book, "sam", &card("sam", "Sam Sample", ""));
        let cy = pulled(&s, shared, "casey", &card("casey", "Casey Sample", "CATEGORIES:Friends\r\n"));

        // Add: Bob and Ann join; Cy's book is read-only, so it's skipped.
        assert_eq!(add_to_group(&s, &[ann, bob, cy], "Friends").unwrap(), 2);
        assert_eq!(groups(&s, ann), vec!["Family", "Friends"]);
        assert_eq!(groups(&s, bob), vec!["Friends"]);
        let o = s.get_object(ann).unwrap();
        assert_eq!(o.dirty, Dirty::Modified);
        let (added, removed) = changed(&ann_raw, &o.raw);
        assert_eq!((added, removed), (vec!["CATEGORIES:Family,Friends".to_string()], vec!["CATEGORIES:Family".to_string()]));
        // Already in it: nothing to do. The existing spelling wins.
        assert_eq!(add_to_group(&s, &[bob], "friends").unwrap(), 0);

        // Rename (any case), merging duplicates; the read-only card keeps its old name.
        assert_eq!(rename_contact_group(&s, "FRIENDS", "Pals").unwrap(), 2);
        assert_eq!(groups(&s, ann), vec!["Family", "Pals"]);
        assert_eq!(groups(&s, bob), vec!["Pals"]);
        assert_eq!(groups(&s, cy), vec!["Friends"]);
        assert_eq!(rename_contact_group(&s, "Family", "Pals").unwrap(), 1);
        assert_eq!(groups(&s, ann), vec!["Pals"]);
        assert!(rename_contact_group(&s, "Pals", "  ").is_err());

        // Remove one member, then delete the group: the cards stay, CATEGORIES goes.
        assert_eq!(remove_from_group(&s, &[bob], "pals").unwrap(), 1);
        assert!(groups(&s, bob).is_empty());
        assert!(!s.get_object(bob).unwrap().raw.contains("CATEGORIES"));
        assert_eq!(delete_contact_group(&s, "Pals").unwrap(), 1);
        assert!(groups(&s, ann).is_empty());
        let raw = s.get_object(ann).unwrap().raw;
        let (added, removed) = changed(&ann_raw, &raw);
        assert!(added.is_empty(), "{added:?}");
        assert_eq!(removed, vec!["CATEGORIES:Family".to_string()]);
        assert!(raw.contains("PHOTO;ENCODING=b;TYPE=JPEG:/9j/4AAQSkZJRgABAQ\r\n") && raw.contains("item1.X-ABLabel:Old work"));
        assert_eq!(get_contact(&s, cy).unwrap().groups, vec!["Friends"]);
        assert!(add_to_group(&s, &[ann], "").is_err());
    }
}
