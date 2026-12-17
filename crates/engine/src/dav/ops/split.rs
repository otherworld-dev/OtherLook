//! "This and following" on a recurring event (d1031): the series is split at the
//! occurrence (see `ical::split_series`). Both halves are written locally in one
//! transaction and pushed by the next sync: the original changed, the new series created.

use super::*;

/// Saves `event` (one occurrence of a series, `recurrence_id` set) as a change to that
/// occurrence and every later one. Returns the id of the event that holds them: the new
/// series, or the event itself when the occurrence is its first.
///
/// Refused with [`ical::CHANGED_OCCURRENCES_LOST`] when the change would drop changed
/// occurrences, unless `drop_changed_occurrences` (the user said to go on).
pub fn save_this_and_following(store: &Store, event: &Event, drop_changed_occurrences: bool) -> Result<i64> {
    let id = event.id.ok_or_else(|| Error::Invalid("Save the event before changing its later occurrences".into()))?;
    if event.recurrence_id.is_none() {
        return Err(Error::Invalid("Choose the occurrence the change starts from".into()));
    }
    if event.end < event.start {
        return Err(Error::Invalid("The event ends before it starts".into()));
    }
    let me = store.my_emails()?;
    let o = store.live_object(id, ObjKind::Event)?;
    writable(store, o.collection_id, ObjKind::Event)?;
    match ical::split_series_dropping(&o.raw, event, &me, drop_changed_occurrences)? {
        ical::Split::Whole(_) => {
            // Saved through the usual path (moves between calendars and all).
            let uid = o.uid.clone();
            let e = event.clone();
            save_object(store, event.collection_id, Some(id), ObjKind::Event, &uid, |raw| match raw {
                Some(raw) => match ical::split_series_dropping(raw, &e, &me, drop_changed_occurrences)? {
                    ical::Split::Whole(text) => Ok(text),
                    ical::Split::Parts { .. } => Err(Error::Invalid("The event changed while saving; try again".into())),
                },
                None => Err(Error::Invalid("The event is gone".into())),
            })
        }
        ical::Split::Parts { .. } => {
            let source = writable(store, o.collection_id, ObjKind::Event)?;
            let target = writable(store, event.collection_id, ObjKind::Event)?;
            let new_id = store.transaction(|s| {
                // Split the stored text as it is now, inside the transaction.
                let o = s.live_object(id, ObjKind::Event)?;
                let ical::Split::Parts { old, new, new_uid } = ical::split_series_dropping(&o.raw, event, &me, drop_changed_occurrences)? else {
                    return Err(Error::Invalid("The event changed while saving; try again".into()));
                };
                check_attendees(Some(&o.raw), &old, &me, false)?;
                check_attendees(None, &new, &me, false)?;
                let ctx = s.index_ctx()?;
                s.update_local_object(id, &old, &ctx)?;
                let new_id = s.insert_local_object(&target, &new_uid, ObjKind::Event, &new, &ctx)?;
                // Meetings are never split (`ical::split_series`); should one get here, the
                // server must still email nobody.
                if involves_others(&o.raw) || involves_others(&old) {
                    s.set_no_schedule(id)?;
                }
                if involves_others(&new) {
                    s.set_no_schedule(new_id)?;
                }
                Ok(new_id)
            })?;
            emit_changed(store, &source, &[source.id]);
            if target.id != source.id {
                emit_changed(store, &target, &[target.id]);
            }
            Ok(new_id)
        }
    }
}

/// Deletes occurrence `recurrence_id` and every later one: the series ends before it (the
/// whole event goes when that is its first occurrence).
pub(super) fn delete_this_and_following(store: &Store, id: i64, recurrence_id: Option<i64>) -> Result<()> {
    let rid = recurrence_id.ok_or_else(|| Error::Invalid("Choose the occurrence to delete from".into()))?;
    let o = store.live_object(id, ObjKind::Event)?;
    let coll = writable(store, o.collection_id, ObjKind::Event)?;
    let me = store.my_emails()?;
    match ical::end_series_before(&o.raw, rid, &me)? {
        None => delete_object(store, id, ObjKind::Event),
        Some(raw) => {
            check_attendees(Some(&o.raw), &raw, &me, false)?;
            store.transaction(|s| {
                s.update_local_object(id, &raw, &s.index_ctx()?)?;
                if involves_others(&o.raw) || involves_others(&raw) {
                    s.set_no_schedule(id)?;
                }
                Ok(())
            })?;
            emit_changed(store, &coll, &[coll.id]);
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dav::discovery::{Homes, RemoteCollection};
    use crate::store::dav::Dirty;

    const HOME: &str = "/remote.php/dav/calendars/u/";
    const DAILY: &str = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//T//EN\r\nBEGIN:VEVENT\r\nUID:daily-1\r\nDTSTAMP:20261101T000000Z\r\nDTSTART:20261102T100000Z\r\nDTEND:20261102T110000Z\r\nRRULE:FREQ=DAILY;COUNT=6\r\nSUMMARY:Daily\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";

    fn setup() -> (Store, i64) {
        let s = Store::open_in_memory().unwrap();
        let input = DavAccountInput { name: "NC".into(), server_url: "https://nc.example".into(), username: "u".into(), accept_invalid_certs: false };
        let homes = Homes { principal: "/p/".into(), carddav_home: None, caldav_home: Some(HOME.into()) };
        let acct = s.insert_dav_account(&input, &homes).unwrap();
        let cal = RemoteCollection {
            href: format!("{HOME}personal/"),
            kind: CollectionKind::Calendar,
            name: "personal".into(),
            color: None,
            read_only: false,
            supports_events: true,
            supports_tasks: true,
            ctag: None,
            sync_token: None,
        };
        s.apply_collection_list(acct.id, "https://nc.example", &[cal]).unwrap();
        let id = s.list_collections(None).unwrap()[0].id;
        (s, id)
    }

    fn pulled(s: &Store, cal: i64, raw: &str) -> i64 {
        let coll = s.collection_row(cal).unwrap();
        let href = format!("{}daily.ics", coll.href);
        s.store_server_object(&coll, &href, Some("\"1\""), raw, &s.index_ctx().unwrap()).unwrap();
        s.object_by_href(cal, &href).unwrap().unwrap().id
    }

    const DAY: i64 = 86_400;
    const FIRST: i64 = 1_793_613_600; // 2026-11-02T10:00:00Z

    #[test]
    fn dav_this_and_following_splits_the_series() {
        let (s, cal) = setup();
        let id = pulled(&s, cal, DAILY);
        let mut e = get_event(&s, id, Some(FIRST + 3 * DAY)).unwrap();
        e.title = "Daily, later".into();
        e.start += 1800;
        e.end += 1800;
        let new_id = save_event(&s, &e, EditScope::ThisAndFollowing).unwrap();
        assert_ne!(new_id, id);
        assert_eq!(s.get_object(id).unwrap().dirty, Dirty::Modified);
        let n = s.get_object(new_id).unwrap();
        assert_eq!(n.dirty, Dirty::New);
        assert_ne!(n.uid, "daily-1");
        let occ = list_events(&s, FIRST - DAY, FIRST + 10 * DAY).unwrap();
        let got: Vec<(i64, i64, String)> = occ.iter().map(|o| (o.event_id, o.start, o.title.clone())).collect();
        assert_eq!(
            got,
            vec![
                (id, FIRST, "Daily".to_string()),
                (id, FIRST + DAY, "Daily".to_string()),
                (id, FIRST + 2 * DAY, "Daily".to_string()),
                (new_id, FIRST + 3 * DAY + 1800, "Daily, later".to_string()),
                (new_id, FIRST + 4 * DAY + 1800, "Daily, later".to_string()),
                (new_id, FIRST + 5 * DAY + 1800, "Daily, later".to_string()),
            ]
        );
        // Deleting this and following ends the new series after its first.
        delete_event(&s, new_id, Some(FIRST + 4 * DAY + 1800), EditScope::ThisAndFollowing).unwrap();
        assert_eq!(list_events(&s, FIRST - DAY, FIRST + 10 * DAY).unwrap().len(), 4);
        // From its first occurrence: the whole event goes.
        delete_event(&s, new_id, Some(FIRST + 3 * DAY + 1800), EditScope::ThisAndFollowing).unwrap();
        assert_eq!(list_events(&s, FIRST - DAY, FIRST + 10 * DAY).unwrap().len(), 3);
        // An occurrence is needed.
        let mut whole = get_event(&s, id, None).unwrap();
        whole.recurrence_id = None;
        assert!(save_event(&s, &whole, EditScope::ThisAndFollowing).is_err());
        // The first occurrence on is the series itself: same object.
        let mut first = get_event(&s, id, Some(FIRST)).unwrap();
        first.location = "Hall".into();
        assert_eq!(save_event(&s, &first, EditScope::ThisAndFollowing).unwrap(), id);
        assert_eq!(get_event(&s, id, None).unwrap().location, "Hall");
        assert!(get_event(&s, id, None).unwrap().repeat.is_some(), "still repeats");
    }

    /// A changed occurrence the new repeat leaves out: nothing is saved until the user says
    /// to go on, then it goes.
    #[test]
    fn dav_this_and_following_asks_before_dropping_changed_occurrences() {
        let (s, cal) = setup();
        let id = pulled(&s, cal, DAILY);
        // The fifth occurrence changed on its own.
        let mut fifth = get_event(&s, id, Some(FIRST + 4 * DAY)).unwrap();
        fifth.title = "Daily (changed)".into();
        save_event(&s, &fifth, EditScope::ThisOccurrence).unwrap();
        let before = s.get_object(id).unwrap().raw;

        // From the third on, every third day: that leaves the fifth out.
        let mut e = get_event(&s, id, Some(FIRST + 2 * DAY)).unwrap();
        let mut r = get_event(&s, id, None).unwrap().repeat.unwrap();
        r.interval = 3;
        e.repeat = Some(r);
        let err = save_event(&s, &e, EditScope::ThisAndFollowing).unwrap_err();
        assert!(matches!(&err, Error::Invalid(m) if m == ical::CHANGED_OCCURRENCES_LOST), "{err}");
        assert_eq!(s.get_object(id).unwrap().raw, before, "nothing saved");
        assert_eq!(s.list_collections(None).unwrap().len(), 1);

        let new_id = save_event_with(&s, &e, EditScope::ThisAndFollowing, true).unwrap();
        assert_ne!(new_id, id);
        let titles: Vec<String> = list_events(&s, FIRST - DAY, FIRST + 10 * DAY).unwrap().into_iter().map(|o| o.title).collect();
        assert!(!titles.contains(&"Daily (changed)".to_string()), "{titles:?}");
    }
}
