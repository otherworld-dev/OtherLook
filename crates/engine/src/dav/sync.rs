//! One task per Nextcloud (DAV) account: refresh the collection list, push local edits, pull
//! server changes. Runs on start, every 5 minutes, when asked, and about 2 seconds after a
//! local edit (dirty objects are polled for every second, so edits made by the MCP server in
//! another process are pushed too).
//!
//! Pull per collection: nothing if the collection's sync-token (from the listing) is the one
//! we have; else a `sync-collection` REPORT (RFC 6578) from our token, fetching changed
//! members with `addressbook-multiget` / `calendar-multiget` in batches of 100 and dropping
//! removed ones. If the server has no tokens, or refuses ours (`valid-sync-token`), or ours is
//! ahead of its own (a restored server), it falls back to listing every ETag and diffing.
//! A pull never overwrites an object with unpushed local changes.
//!
//! Push: new objects `PUT` with `If-None-Match: *`, changes `PUT` with `If-Match`, deletes
//! `DELETE` with `If-Match`. A 412 means the server's copy changed first: it's fetched, the
//! local change dropped and the user told (`DavEvent::ChangeFailed`).
//!
//! Same failure rules as mail: transient failures back off (5 s doubling to 5 minutes); a
//! refused password or untrusted certificate stops the account until an explicit sync.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use reqwest::Url;
use tokio::sync::{broadcast, mpsc};
use tokio::time::Instant;

use super::client::*;
use super::discovery::{self, Homes, RemoteCollection};
use crate::dav_model::*;
use crate::imap::{NetError, NetResult};
use crate::model::SyncState;
use crate::secrets::SecretStore;
use crate::store::dav::{content_hash, CollectionRow, DavObject, Dirty, ObjKind};
use crate::store::{now, Store};

const FULL_SYNC_EVERY: Duration = Duration::from_secs(300);
const PUSH_CHECK_EVERY: Duration = Duration::from_secs(1);
const BACKOFF_MIN: Duration = Duration::from_secs(5);
const BACKOFF_MAX: Duration = Duration::from_secs(300);
/// Hrefs per multiget REPORT.
pub(crate) const MULTIGET_BATCH: usize = 100;
/// sync-collection rounds followed when the server truncates its answer (507).
const MAX_SYNC_ROUNDS: usize = 50;
/// A push the server keeps failing with 5xx is given up after this many tries.
const MAX_PUSH_ATTEMPTS: i64 = 5;

/// Times a push that fails with 5xx is tried again straight away (after 1 s, then 2 s) before
/// it waits for [`push_retry_delay`].
const QUICK_PUSH_RETRIES: u64 = 2;

/// Seconds before a push that failed with 5xx is tried again, after `attempts` earlier
/// failures: 5 s, 20 s, 80 s, 320 s, about seven minutes before it's given up. The first retry
/// is soon because the usual 5xx passes at once: Nextcloud on SQLite answers 500 "database is
/// locked" whenever another client (the phone) writes at the same moment.
fn push_retry_delay(attempts: i64) -> i64 {
    5 * (1 << (2 * attempts.clamp(0, MAX_PUSH_ATTEMPTS - 1)))
}

/// What every DAV account task shares with the engine.
#[derive(Clone)]
pub(crate) struct DavShared {
    pub store: Arc<Mutex<Store>>,
    pub events: broadcast::Sender<DavEvent>,
    pub secrets: Arc<dyn SecretStore>,
}

impl DavShared {
    /// Runs `f` with the store locked. Never call this across an `.await`.
    pub fn with_store<T>(&self, f: impl FnOnce(&Store) -> crate::Result<T>) -> crate::Result<T> {
        let guard = self.store.lock().unwrap_or_else(|e| e.into_inner());
        f(&guard)
    }

    pub fn emit(&self, ev: DavEvent) {
        let _ = self.events.send(ev);
    }

    pub fn password(&self, id: i64) -> NetResult<String> {
        match self.secrets.get_dav(id) {
            Ok(p) => Ok(p),
            Err(crate::Error::NotFound(_)) => {
                Err(NetError::Auth("No app password is saved for this Nextcloud account".into()))
            }
            Err(e) => Err(NetError::Auth(e.to_string())),
        }
    }
}

/// Requests from the engine to a DAV account task.
#[derive(Debug, Clone, Copy)]
pub(crate) enum DavCommand {
    /// Sync now. Only `explicit` (the user asked) retries an account stopped by a sign-in
    /// failure.
    Sync { explicit: bool },
}

fn needs_the_user(e: &NetError) -> bool {
    matches!(e, NetError::Auth(_) | NetError::Security(_))
}

fn stopped_message(e: &NetError) -> String {
    match e {
        NetError::Auth(m) => format!(
            "{}. Sign in again or check the app password in Account Settings, then sync to try again.",
            m.trim_end_matches('.')
        ),
        other => other.message(),
    }
}

fn status_for(e: &NetError) -> SyncState {
    match e {
        NetError::Offline(m) => SyncState::Offline { message: m.clone() },
        other => SyncState::Error { message: other.message() },
    }
}

/// Discovers an account's homes and collections with these settings: what testing and
/// adding an account do before saving anything.
pub(crate) async fn probe(
    input: &DavAccountInput,
    password: &str,
) -> NetResult<(Url, Homes, Vec<RemoteCollection>)> {
    let base = normalize_server(&input.server_url)?;
    let http = Http::new(&base, input.username.trim(), password, input.accept_invalid_certs)?;
    let homes = discovery::find_homes(&http, &base).await?;
    let collections = discovery::list_collections(&http, &homes).await?;
    Ok((base, homes, collections))
}

/// One DAV account's task. Returns when the engine drops the command channel or the account
/// is deleted.
pub(crate) async fn run_account(sh: DavShared, id: i64, mut cmds: mpsc::UnboundedReceiver<DavCommand>) {
    let mut backoff = BACKOFF_MIN;
    loop {
        match session(&sh, id, &mut cmds, &mut backoff).await {
            Ok(()) => return,
            Err(NetError::Store(crate::Error::NotFound(what))) if what.starts_with("dav account") => return,
            Err(e) if needs_the_user(&e) => {
                let message = stopped_message(&e);
                log::warn!("dav account {id}: {message} (not retrying until asked)");
                sh.emit(DavEvent::SyncStatus { dav_account_id: id, status: SyncState::Error { message } });
                loop {
                    match cmds.recv().await {
                        None => return,
                        Some(DavCommand::Sync { explicit: true }) => break,
                        Some(DavCommand::Sync { explicit: false }) => {}
                    }
                }
                backoff = BACKOFF_MIN;
            }
            Err(e) => {
                log::warn!("dav account {id}: {e}");
                sh.emit(DavEvent::SyncStatus { dav_account_id: id, status: status_for(&e) });
                tokio::select! {
                    _ = tokio::time::sleep(backoff) => {}
                    c = cmds.recv() => if c.is_none() { return },
                }
                backoff = (backoff * 2).min(BACKOFF_MAX);
            }
        }
    }
}

async fn session(
    sh: &DavShared,
    id: i64,
    cmds: &mut mpsc::UnboundedReceiver<DavCommand>,
    backoff: &mut Duration,
) -> NetResult<()> {
    let account = sh.with_store(|s| s.get_dav_account(id))?;
    let password = sh.password(id)?;
    let base = normalize_server(&account.server_url)?;
    let http = Http::new(&base, &account.username, &password, account.accept_invalid_certs)?;
    let mut sy = Syncer { sh, id, http, base };
    sy.full_sync().await?;
    *backoff = BACKOFF_MIN;

    let mut next_full = Instant::now() + FULL_SYNC_EVERY;
    let mut tick = tokio::time::interval(PUSH_CHECK_EVERY);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            c = cmds.recv() => match c {
                None => return Ok(()),
                Some(DavCommand::Sync { .. }) => {
                    while cmds.try_recv().is_ok() {}
                    sy.full_sync().await?;
                    next_full = Instant::now() + FULL_SYNC_EVERY;
                }
            },
            _ = tokio::time::sleep_until(next_full) => {
                sy.full_sync().await?;
                next_full = Instant::now() + FULL_SYNC_EVERY;
            }
            _ = tick.tick() => {
                let due = sh.with_store(|s| s.next_push_at(id))?;
                if due.is_some_and(|t| t <= now()) {
                    let changed = sy.push_due(false).await?;
                    sy.announce(changed);
                }
            }
        }
    }
}

struct Syncer<'a> {
    sh: &'a DavShared,
    id: i64,
    http: Http,
    base: Url,
}

/// What a sync-collection attempt came to.
enum Delta {
    Done(bool),
    /// The server can't or won't sync from our token: list everything instead.
    Fallback,
}

impl Syncer<'_> {
    fn store<T>(&self, f: impl FnOnce(&Store) -> crate::Result<T>) -> NetResult<T> {
        Ok(self.sh.with_store(f)?)
    }

    fn status(&self, status: SyncState) {
        self.sh.emit(DavEvent::SyncStatus { dav_account_id: self.id, status });
    }

    fn announce(&self, mut ids: Vec<i64>) {
        if ids.is_empty() {
            return;
        }
        ids.sort_unstable();
        ids.dedup();
        self.sh.emit(DavEvent::CollectionsChanged { dav_account_id: self.id, collection_ids: ids });
    }

    fn failed(&self, message: String) {
        log::info!("dav account {}: {message}", self.id);
        self.sh.emit(DavEvent::ChangeFailed { dav_account_id: self.id, message });
    }

    /// Push, collection list, pull: one whole pass. Local changes go up before the list is
    /// refreshed, so a collection missing from one listing can't take them with it.
    async fn full_sync(&mut self) -> NetResult<()> {
        let mut changed = self.push_due(true).await?;
        let remote = self.refresh_collections().await?;
        self.store(|s| {
            let n = now();
            s.ensure_window(n - crate::store::dav::YEAR, n + 2 * crate::store::dav::YEAR)
        })?;
        // A moved object's original goes once its copy is up: usually in the pass above.
        changed.extend(self.push_due(true).await?);
        let collections = self.store(|s| s.account_collection_rows(self.id))?;
        let total = collections.len() as u32;
        for (i, coll) in collections.iter().enumerate() {
            self.status(SyncState::Syncing { folder: coll.name.clone(), done: i as u32, total });
            if self.pull(coll, remote.get(&coll.href)).await? {
                changed.push(coll.id);
            }
        }
        self.announce(changed);
        self.status(SyncState::Idle { last_sync: Some(now()) });
        Ok(())
    }

    /// Lists the collections and brings the local list in line. Rediscovers the homes once
    /// if they've moved.
    async fn refresh_collections(&mut self) -> NetResult<HashMap<String, RemoteCollection>> {
        let mut homes = self.store(|s| s.dav_homes(self.id))?;
        if homes.carddav_home.is_none() && homes.caldav_home.is_none() {
            homes = discovery::find_homes(&self.http, &self.base).await?;
            self.store(|s| s.set_dav_homes(self.id, &homes))?;
        }
        let remote = match discovery::list_collections(&self.http, &homes).await {
            Ok(r) => r,
            Err(NetError::Refused(m)) => {
                log::info!("dav account {}: {m}; looking for the collections again", self.id);
                homes = discovery::find_homes(&self.http, &self.base).await?;
                self.store(|s| s.set_dav_homes(self.id, &homes))?;
                discovery::list_collections(&self.http, &homes).await?
            }
            Err(e) => return Err(e),
        };
        let origin = origin_of(&self.base);
        if self.store(|s| s.apply_collection_list(self.id, &origin, &remote))? {
            self.sh.emit(DavEvent::CollectionListChanged { dav_account_id: self.id });
        }
        Ok(remote.into_iter().map(|c| (c.href.clone(), c)).collect())
    }

    // -------------------------------------------------------------- pull

    /// Pulls one collection's changes. Returns whether anything changed locally.
    async fn pull(&mut self, coll: &CollectionRow, remote: Option<&RemoteCollection>) -> NetResult<bool> {
        let server_token = remote.and_then(|r| r.sync_token.clone());
        let server_ctag = remote.and_then(|r| r.ctag.clone());
        if coll.sync_token.is_some() && coll.sync_token == server_token {
            return Ok(false);
        }
        if server_token.is_none() && coll.ctag.is_some() && coll.ctag == server_ctag {
            return Ok(false);
        }
        let ours = coll.sync_token.as_deref();
        let ahead = matches!((ours, server_token.as_deref()), (Some(a), Some(b)) if token_ahead(a, b));
        if ahead {
            log::warn!(
                "dav: {}: our sync token is ahead of the server's (restored from a backup?); listing everything",
                coll.href
            );
        } else if server_token.is_some() || ours.is_some() {
            match self.sync_collection(coll, ours, server_ctag.as_deref()).await? {
                Delta::Done(changed) => return Ok(changed),
                Delta::Fallback => {}
            }
        }
        self.full_listing(coll).await
    }

    /// sync-collection REPORT from `token` (None: everything).
    async fn sync_collection(&mut self, coll: &CollectionRow, token: Option<&str>, ctag: Option<&str>) -> NetResult<Delta> {
        let url = self.http.url(&coll.href)?;
        // From no token the server lists every member and reports no deletions, so what it
        // doesn't mention is gone.
        let initial = token.is_none();
        let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut token = token.map(str::to_string);
        let mut changed = false;
        for _ in 0..MAX_SYNC_ROUNDS {
            let resp = self.http.report(&url, Some(0), &sync_collection_body(token.as_deref())).await?;
            if resp.status != 207 {
                let why = dav_error_condition(&resp.body).unwrap_or_else(|| format!("HTTP {}", resp.status));
                log::info!("dav: {}: sync-collection refused ({why}); listing everything", coll.href);
                if token.is_some() {
                    self.store(|s| s.set_collection_sync(coll.id, None, None))?;
                }
                return Ok(Delta::Fallback);
            }
            let ms = parse_multistatus(&resp.body)?;
            let local = self.store(|s| s.object_etags(coll.id))?;
            let mut fetch = Vec::new();
            let mut removed = Vec::new();
            let mut truncated = false;
            for r in &ms.responses {
                let href = norm_href(&r.href);
                if href == coll.href || href.trim_end_matches('/') == coll.href.trim_end_matches('/') {
                    truncated |= r.status == Some(507);
                    continue;
                }
                if !member_of(&href, coll) {
                    continue;
                }
                if r.status == Some(404) {
                    removed.push(href);
                    continue;
                }
                let etag = r.prop_text(DAV, "getetag");
                if initial {
                    seen.insert(href.clone());
                }
                match local.get(&href) {
                    Some((_, d)) if *d != Dirty::None => {}
                    Some((have, _)) if etag.is_some() && *have == etag => {}
                    _ => fetch.push(href),
                }
            }
            changed |= self.fetch(coll, &fetch).await?;
            if initial && !truncated {
                removed.extend(
                    local.iter().filter(|(h, (_, d))| *d == Dirty::None && !seen.contains(*h)).map(|(h, _)| h.clone()),
                );
            }
            changed |= self.remove(coll, &removed)?;
            let Some(new_token) = ms.sync_token.clone() else {
                // A 207 without a token: nothing to continue from next time.
                self.store(|s| s.set_collection_sync(coll.id, ctag, None))?;
                return Ok(Delta::Done(changed));
            };
            self.store(|s| s.set_collection_sync(coll.id, ctag, Some(&new_token)))?;
            if !truncated {
                return Ok(Delta::Done(changed));
            }
            token = Some(new_token);
        }
        Ok(Delta::Done(changed))
    }

    /// Lists every member's ETag and fetches what differs; drops what's gone.
    async fn full_listing(&mut self, coll: &CollectionRow) -> NetResult<bool> {
        let url = self.http.url(&coll.href)?;
        // The token first: anything changing while we list is picked up next time.
        let (_, ms) = self.http.propfind(&url, 0, PROPFIND_TOKEN).await?;
        let (token, ctag) = ms
            .as_ref()
            .and_then(|ms| ms.responses.first())
            .map(|r| (r.prop_text(DAV, "sync-token"), r.prop_text(CS, "getctag")))
            .unwrap_or((None, None));
        let (resp, ms) = self.http.propfind(&url, 1, PROPFIND_ETAGS).await?;
        let ms = ms.ok_or_else(|| {
            NetError::Refused(format!("{} didn't list {} (HTTP {})", self.http.host(), coll.name, resp.status))
        })?;
        let mut server: HashMap<String, Option<String>> = HashMap::new();
        for r in &ms.responses {
            let href = norm_href(&r.href);
            if href.trim_end_matches('/') == coll.href.trim_end_matches('/') {
                continue;
            }
            let is_collection = r
                .prop(DAV, "resourcetype")
                .is_some_and(|t| t.children.iter().any(|c| c.is(DAV, "collection")));
            if !is_collection && member_of(&href, coll) && r.status.is_none_or(|s| (200..300).contains(&s)) {
                server.insert(href, r.prop_text(DAV, "getetag"));
            }
        }
        let local = self.store(|s| s.object_etags(coll.id))?;
        let removed: Vec<String> = local
            .iter()
            .filter(|(h, (_, d))| *d == Dirty::None && !server.contains_key(*h))
            .map(|(h, _)| h.clone())
            .collect();
        let fetch: Vec<String> = server
            .iter()
            .filter(|(h, etag)| match local.get(*h) {
                Some((_, d)) if *d != Dirty::None => false,
                Some((have, _)) => etag.is_none() || have != *etag,
                None => true,
            })
            .map(|(h, _)| h.clone())
            .collect();
        let mut changed = self.fetch(coll, &fetch).await?;
        changed |= self.remove(coll, &removed)?;
        self.store(|s| s.set_collection_sync(coll.id, ctag.as_deref(), token.as_deref()))?;
        Ok(changed)
    }

    fn remove(&self, coll: &CollectionRow, hrefs: &[String]) -> NetResult<bool> {
        if hrefs.is_empty() {
            return Ok(false);
        }
        self.store(|s| {
            s.transaction(|s| {
                let mut any = false;
                for h in hrefs {
                    any |= s.remove_server_object(coll.id, h)?;
                }
                Ok(any)
            })
        })
    }

    /// Fetches these members with multiget (batches of [`MULTIGET_BATCH`]) and stores them.
    /// A member the server doesn't return is gone.
    async fn fetch(&mut self, coll: &CollectionRow, hrefs: &[String]) -> NetResult<bool> {
        let url = self.http.url(&coll.href)?;
        let address_book = coll.kind == CollectionKind::AddressBook;
        let (ns, data) = if address_book { (CARDDAV, "address-data") } else { (CALDAV, "calendar-data") };
        let mut changed = false;
        for (n, batch) in hrefs.chunks(MULTIGET_BATCH).enumerate() {
            if hrefs.len() > MULTIGET_BATCH {
                self.status(SyncState::Syncing {
                    folder: coll.name.clone(),
                    done: (n * MULTIGET_BATCH) as u32,
                    total: hrefs.len() as u32,
                });
            }
            let resp = self.http.report(&url, Some(1), &multiget_body(address_book, batch)).await?;
            let multiget = resp.status == 207;
            let mut gone: Vec<String> = Vec::new();
            let got: Vec<(String, Option<String>, String)> = if multiget {
                parse_multistatus(&resp.body)?
                    .responses
                    .into_iter()
                    .filter_map(|r| {
                        let raw = r.prop_data(ns, data)?;
                        let href = norm_href(&r.href);
                        member_of(&href, coll).then(|| (href, r.prop_text(DAV, "getetag"), raw))
                    })
                    .collect()
            } else {
                // No multiget: one GET each. Only a 404 / 410 means it's gone; anything else
                // (403, a redirect ...) leaves our copy for the next sync.
                log::info!("dav: {}: multiget refused (HTTP {}); fetching one by one", coll.href, resp.status);
                let mut got = Vec::new();
                for h in batch {
                    let r = self.http.send_object("GET", &self.http.url(h)?, &[], None).await?;
                    if r.status >= 500 {
                        return Err(NetError::Offline(format!("{} had a problem ({})", self.http.host(), r.status)));
                    }
                    if r.ok() {
                        got.push((h.clone(), r.etag, r.body));
                    } else if r.status == 404 || r.status == 410 {
                        gone.push(h.clone());
                    } else {
                        log::info!("dav: {h}: HTTP {}; leaving it for the next sync", r.status);
                    }
                }
                got
            };
            let missing: Vec<String> = if multiget {
                batch.iter().filter(|h| !got.iter().any(|(g, ..)| g == *h)).cloned().collect()
            } else {
                std::mem::take(&mut gone)
            };
            changed |= self.store(|s| {
                s.transaction(|s| {
                    let ctx = s.index_ctx()?;
                    let mut any = false;
                    for (href, etag, raw) in &got {
                        any |= s.store_server_object(coll, href, etag.as_deref(), raw, &ctx)?;
                    }
                    for h in &missing {
                        any |= s.remove_server_object(coll.id, h)?;
                    }
                    Ok(any)
                })
            })?;
        }
        Ok(changed)
    }

    // -------------------------------------------------------------- push

    /// Pushes every dirty object that's due (`all`: every one not waiting to retry). Returns
    /// the collections whose contents changed as a result (a conflict or refusal brought the
    /// server's copy back).
    async fn push_due(&mut self, all: bool) -> NetResult<Vec<i64>> {
        let due = self.store(|s| s.due_pushes(self.id, now(), all))?;
        let mut changed = Vec::new();
        for o in due {
            let coll = o.collection_id;
            if self.push_one(o).await? {
                changed.push(coll);
            }
        }
        Ok(changed)
    }

    /// Pushes one object. Returns true if the local copy changed (server copy restored).
    async fn push_one(&mut self, o: DavObject) -> NetResult<bool> {
        let coll = self.store(|s| s.collection_row(o.collection_id))?;
        let url = self.http.url(&o.href)?;
        let ctype = if o.kind == ObjKind::Contact { "text/vcard; charset=utf-8" } else { "text/calendar; charset=utf-8" };
        let mut etag = o.etag.clone();
        if o.dirty != Dirty::New && etag.is_none() {
            // We never learned its ETag. Ask, and write only over the very copy our change
            // was made from (then conditionally on the ETag we're given); if the server's
            // copy is another one, it wins as in a 412.
            let r = self.http.send_object("GET", &url, &[], None).await?;
            match r.status {
                200..=299 => {
                    let same = o.base_hash.as_deref() == Some(content_hash(&r.body).as_str());
                    if !same {
                        log::info!("dav: {}: the server's copy isn't the one our change was made from", o.href);
                        return self.conflict_with(&o, &coll, r);
                    }
                    etag = r.etag;
                }
                404 | 410 => return self.gone(&o, &coll),
                s if s >= 500 => {
                    return Err(NetError::Offline(format!("{} had a problem ({s})", self.http.host())));
                }
                _ => {}
            }
            if etag.is_none() {
                return self.give_up(&o, &coll, "the server didn't say which version it has").await;
            }
        }
        // RFC 6638: tells the server not to send scheduling messages (iTIP replies) for this
        // change; OtherLook has answered the invitation by mail itself.
        let quiet: &[(&str, &str)] = if o.no_schedule { &[("Schedule-Reply", "F")] } else { &[] };
        let mut quick = 0;
        let resp = loop {
            let resp = match o.dirty {
                Dirty::New => {
                    let headers = [&[("If-None-Match", "*"), ("Content-Type", ctype)][..], quiet].concat();
                    self.http.send_object("PUT", &url, &headers, Some(o.raw.clone())).await?
                }
                Dirty::Modified => {
                    let m = etag.clone().unwrap_or_default();
                    let headers = [&[("If-Match", m.as_str()), ("Content-Type", ctype)][..], quiet].concat();
                    self.http.send_object("PUT", &url, &headers, Some(o.raw.clone())).await?
                }
                Dirty::Deleted => {
                    let m = etag.clone().unwrap_or_default();
                    let headers = [&[("If-Match", m.as_str())][..], quiet].concat();
                    self.http.send_object("DELETE", &url, &headers, None).await?
                }
                Dirty::None => return Ok(false),
            };
            // A 5xx is usually over in a moment ("database is locked", see
            // `push_retry_delay`): try again at once, twice, before putting it off.
            if resp.status >= 500 && quick < QUICK_PUSH_RETRIES {
                quick += 1;
                log::debug!("dav: push of {} failed with HTTP {}; trying again", o.href, resp.status);
                tokio::time::sleep(Duration::from_secs(quick)).await;
                continue;
            }
            break resp;
        };
        match (o.dirty, resp.status) {
            (Dirty::Deleted, 200..=299 | 404 | 410) => {
                self.store(|s| s.delete_object_row(o.id))?;
                Ok(false)
            }
            (_, 200..=299) => {
                match resp.etag {
                    Some(t) => {
                        self.store(|s| s.mark_pushed(o.id, o.local_rev, Some(&t), &o.raw))?;
                    }
                    None => {
                        // The server changed what we sent (or won't say): take its copy.
                        let r = self.http.send_object("GET", &url, &[], None).await?;
                        if r.ok() {
                            self.store(|s| {
                                s.transaction(|s| {
                                    let cur = s.get_object(o.id)?;
                                    if cur.local_rev == o.local_rev {
                                        // Clears the move link too: the copy is up.
                                        s.replace_with_server(o.id, r.etag.as_deref(), &r.body)
                                    } else {
                                        s.mark_pushed(o.id, o.local_rev, r.etag.as_deref(), &r.body).map(|_| ())
                                    }
                                })
                            })?;
                        } else {
                            self.store(|s| s.mark_pushed(o.id, o.local_rev, None, &o.raw))?;
                        }
                    }
                }
                Ok(false)
            }
            // A moved copy that already exists there: refused like a duplicate UID, so the
            // original stays where it is.
            (Dirty::New, 412) if o.moved_from.is_some() => {
                self.give_up(&o, &coll, "something with the same name is already there").await
            }
            (_, 412) => self.conflict(&o, &coll, &url).await,
            (Dirty::Modified, 404 | 410) => self.gone(&o, &coll),
            (_, s) if s >= 500 => {
                if o.push_attempts + 1 >= MAX_PUSH_ATTEMPTS {
                    return self.give_up(&o, &coll, &format!("the server kept failing (HTTP {s})")).await;
                }
                let retry = now() + push_retry_delay(o.push_attempts);
                log::info!("dav: push of {} failed with HTTP {s}; retrying later", o.href);
                self.store(|s| s.push_failed(o.id, retry))?;
                Ok(false)
            }
            (_, s) => {
                let why = server_message(&resp.body).unwrap_or_else(|| format!("HTTP {s}"));
                let why = if s == 403 {
                    format!("you can't change items in \"{}\" ({why})", coll.name)
                } else {
                    format!("the server refused it ({why})")
                };
                self.give_up(&o, &coll, &why).await
            }
        }
    }

    /// 412: someone else changed (or created, or deleted) it first. Their copy wins.
    async fn conflict(&mut self, o: &DavObject, coll: &CollectionRow, url: &Url) -> NetResult<bool> {
        let r = self.http.send_object("GET", url, &[], None).await?;
        if r.status == 404 || r.status == 410 {
            return self.gone(o, coll);
        }
        if !r.ok() {
            return Err(NetError::Offline(format!("{} had a problem ({})", self.http.host(), r.status)));
        }
        self.conflict_with(o, coll, r)
    }

    /// The server's copy `r` (a successful GET) wins over our change.
    fn conflict_with(&mut self, o: &DavObject, _coll: &CollectionRow, r: Resp) -> NetResult<bool> {
        self.store(|s| s.replace_with_server(o.id, r.etag.as_deref(), &r.body))?;
        let what = describe(o);
        self.failed(match o.dirty {
            Dirty::New => format!("{what} already exists on the server, so your new copy wasn't saved. The server's version is shown."),
            Dirty::Deleted => format!("{what} was changed on the server, so it wasn't deleted. The latest version is shown."),
            _ => format!("{what} was changed on the server, so your edit wasn't saved. The latest version is shown."),
        });
        Ok(true)
    }

    /// The object is gone from the server while we had changes to it.
    fn gone(&mut self, o: &DavObject, _coll: &CollectionRow) -> NetResult<bool> {
        self.store(|s| s.delete_object_row(o.id))?;
        if o.dirty != Dirty::Deleted {
            self.failed(format!("{} was deleted on the server, so your edit wasn't saved.", describe(o)));
        }
        Ok(true)
    }

    /// Drops a local change the server won't take, restoring its copy (or removing a new
    /// object), and tells the user why.
    async fn give_up(&mut self, o: &DavObject, coll: &CollectionRow, why: &str) -> NetResult<bool> {
        let what = describe(o);
        if o.dirty == Dirty::New {
            // A refused move: the original comes back where it was (its DELETE was waiting
            // for this copy), so nothing is lost on either side.
            let restored = self.store(|s| {
                s.transaction(|s| {
                    s.delete_object_row(o.id)?;
                    match o.moved_from {
                        Some(old) => {
                            let back = s.restore_moved(old, o.moved_from_dirty.unwrap_or(Dirty::None))?;
                            Ok(back.map(|c| s.collection_row(c)).transpose()?)
                        }
                        None => Ok(None),
                    }
                })
            })?;
            match restored {
                Some(from) => {
                    self.announce(vec![from.id]);
                    self.failed(format!(
                        "{what} couldn't be moved to \"{}\": {why}. It's still in \"{}\".",
                        coll.name, from.name
                    ));
                }
                None => self.failed(format!("{what} couldn't be saved to \"{}\": {why}.", coll.name)),
            }
            return Ok(true);
        }
        let url = self.http.url(&o.href)?;
        let r = self.http.send_object("GET", &url, &[], None).await?;
        if r.ok() {
            self.store(|s| s.replace_with_server(o.id, r.etag.as_deref(), &r.body))?;
        } else if r.status == 404 || r.status == 410 {
            self.store(|s| s.delete_object_row(o.id))?;
        } else {
            return Err(NetError::Offline(format!("{} had a problem ({})", self.http.host(), r.status)));
        }
        self.failed(format!("Your change to {what} couldn't be saved: {why}. The server's version is shown."));
        Ok(true)
    }
}

/// True for an href directly inside the collection; anything else in a response is ignored
/// (we only ever read and write members of the collections we list).
fn member_of(href: &str, coll: &CollectionRow) -> bool {
    href.strip_prefix(coll.href.as_str()).is_some_and(|rest| !rest.is_empty() && !rest.contains('/') && rest != "." && rest != "..")
}

/// `"Lunch"`, or "A contact" / "An event" / "A task" when it has no name.
fn describe(o: &DavObject) -> String {
    let t = o.title.trim();
    if !t.is_empty() {
        return format!("\"{t}\"");
    }
    match o.kind {
        ObjKind::Contact => "A contact".into(),
        ObjKind::Event => "An event".into(),
        _ => "A task".into(),
    }
}

/// Sabre's `<s:message>` from an error body.
fn server_message(body: &str) -> Option<String> {
    let root = parse_xml(body).ok()?;
    root.child_text("http://sabredav.org/ns", "message")
}

/// True when both are sabre-style tokens ("<prefix>/<number>") with the same prefix and ours
/// is the larger: the server has gone back in time and would silently report no changes.
pub(crate) fn token_ahead(ours: &str, server: &str) -> bool {
    let split = |t: &str| t.rsplit_once('/').and_then(|(p, n)| n.parse::<u64>().ok().map(|n| (p.to_string(), n)));
    match (split(ours), split(server)) {
        (Some((p1, a)), Some((p2, b))) => p1 == p2 && a > b,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dav_push_retries_soon_then_backs_off() {
        let delays: Vec<i64> = (0..MAX_PUSH_ATTEMPTS - 1).map(push_retry_delay).collect();
        assert_eq!(delays, vec![5, 20, 80, 320]);
        // Still several minutes of retrying before a change is given up.
        assert!(delays.iter().sum::<i64>() >= 6 * 60);
        assert_eq!(push_retry_delay(99), push_retry_delay(MAX_PUSH_ATTEMPTS - 1));
    }

    #[test]
    fn dav_token_ahead_of_server() {
        assert!(token_ahead("http://sabre.io/ns/sync/9", "http://sabre.io/ns/sync/5"));
        assert!(!token_ahead("http://sabre.io/ns/sync/5", "http://sabre.io/ns/sync/9"));
        assert!(!token_ahead("http://sabre.io/ns/sync/5", "http://sabre.io/ns/sync/5"));
        assert!(!token_ahead("http://a/ns/sync/9", "http://b/ns/sync/5"));
        assert!(!token_ahead("opaque-token", "other"));
    }

    #[test]
    fn dav_members_stay_inside_their_collection() {
        let coll = CollectionRow {
            id: 1,
            dav_account_id: 1,
            kind: CollectionKind::AddressBook,
            href: "/remote.php/dav/addressbooks/users/u/contacts/".into(),
            name: "Contacts".into(),
            read_only: false,
            supports_events: false,
            supports_tasks: false,
            ctag: None,
            sync_token: None,
        };
        assert!(member_of("/remote.php/dav/addressbooks/users/u/contacts/a.vcf", &coll));
        assert!(member_of("/remote.php/dav/addressbooks/users/u/contacts/default", &coll));
        assert!(!member_of("/remote.php/dav/addressbooks/users/u/contacts/", &coll));
        assert!(!member_of("/remote.php/dav/addressbooks/users/u/other/a.vcf", &coll));
        assert!(!member_of("/remote.php/dav/addressbooks/users/u/contacts/sub/a.vcf", &coll));
        assert!(!member_of("/remote.php/dav/addressbooks/users/u/contacts/..", &coll));
    }

    #[test]
    fn dav_server_message_from_error_body() {
        let body = r#"<?xml version="1.0" encoding="utf-8"?>
<d:error xmlns:d="DAV:" xmlns:s="http://sabredav.org/ns">
  <s:exception>Sabre\DAV\Exception\Forbidden</s:exception>
  <s:message>Access denied</s:message>
</d:error>"#;
        assert_eq!(server_message(body).as_deref(), Some("Access denied"));
        assert_eq!(server_message("nope"), None);
    }
}
