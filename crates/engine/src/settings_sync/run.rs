//! One settings-sync pass: pull → apply → collect → push.
//!
//! 1. Local changes are noticed first, before any network: each item whose payload differs
//!    from what was last pushed or applied (`sync_state.digest`) gets a pending record with the
//!    time it was first seen ([`crate::store::settings_sync::SYNC_PENDING_PREFIX`]). That time
//!    is the change's `modified`, so an edit made offline keeps the time it was made (to
//!    within one pass; the app runs a pass a few seconds after any change).
//! 2. Every page since `sync.maxSeq` is pulled and applied, accounts first. An item with a
//!    local change not yet pushed keeps whichever side has the newer `modified` (ties go to
//!    the larger machine id, the same answer on both machines).
//! 3. What differs from `sync_state` is pushed in batches of 200 with the seq last seen as
//!    `baseSeq`. A conflict is settled the same way and the winner retried once.
//!
//! Network and server problems never fail the pass: they end it early with a status in the
//! report (`Offline`, `ReadOnly`, `SignInAgain`, `Error`), leaving what wasn't pushed to the
//! next pass. Only local database or keychain errors are returned as errors.

use std::collections::{BTreeSet, HashMap};

use super::api::{Change, RemoteItem, SyncApi, SyncError};
use super::crypto::{app_keys, AppKeys};
use super::items::{
    self, apply_dav_hidden, apply_favourites, collect, is_account_digest, is_machine_local, Envelope, KeychainReads,
    Local, LocalView, Payload, Presence, Target, DELETED, FAVOURITES, FAVOURITES_PENDING, PENDING_DELETE, VERSION,
};
use super::space::{SyncSpace, SESSION_SECRET};
use crate::dav_model::DavAccountInput;
use crate::model::{AccountInput, AuthMethod, Rule, SettingsSyncStatus, Signature, Template};
use crate::store::settings_sync::{SyncStateRow, KIND_DAV, KIND_MAIL, SYNC_ENABLED, SYNC_MAX_SEQ};
use crate::{Engine, Error, Result, Store};

/// After the kind, the `sync_state.digest` when the server's version of an item couldn't be
/// read ([`unreadable`]).
const UNREADABLE: &str = "unreadable";

/// `sync_state.digest` when the server's version of an item of this kind couldn't be read:
/// matches nothing this machine has, so its own version is pushed. It keeps the kind
/// (`mail:unreadable`), so an account's row is still known as one: an account later removed
/// outside the engine is then removed from this computer only, never from every computer.
fn unreadable(kind: &str) -> String {
    format!("{kind}:{UNREADABLE}")
}

/// The kind an item's `sync_state.digest` starts with (`mail`, `sig`, ...), if it has one.
fn digest_kind(digest: &str) -> Option<&str> {
    digest.split_once(':').map(|(kind, _)| kind)
}

/// A pending-change marker (`sync.pending.<id>`) for when applying the server's version failed
/// part-way and what's here couldn't be fingerprinted: whatever this machine has for the item
/// counts as older than anything, so the re-pulled version wins next pass. (Normally the
/// marker is the digest of what's here, stamped at time 0.)
const APPLY_FAILED: &str = "apply-failed";

/// Items per pull request.
const PULL_LIMIT: u32 = 500;
/// Changes per push request.
const PUSH_BATCH: usize = 200;

/// What one pass did.
#[derive(Debug, Clone)]
pub struct SyncReport {
    /// Items pulled from the server (including this machine's own, coming back).
    pub pulled: u32,
    /// Changes the server took.
    pub pushed: u32,
    /// Pushes the server refused because the item had changed there first.
    pub conflicts: u32,
    /// Accounts removed here because they were removed "from all my computers" elsewhere.
    pub removed_accounts: Vec<String>,
    /// Accounts removed elsewhere but kept here because they have unsent mail in the Outbox;
    /// they're now excluded from sync on this machine.
    pub kept_accounts: Vec<String>,
    /// Local ids of OAuth2 mail accounts added by this pass: they need signing in here.
    pub needs_sign_in: Vec<i64>,
    pub status: SettingsSyncStatus,
}

impl SyncReport {
    fn new(status: SettingsSyncStatus) -> SyncReport {
        SyncReport {
            pulled: 0,
            pushed: 0,
            conflicts: 0,
            removed_accounts: Vec::new(),
            kept_accounts: Vec::new(),
            needs_sign_in: Vec::new(),
            status,
        }
    }
}

/// Removing a synced account: from this computer only, or from every computer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RemoveScope {
    /// The account goes from here and is kept out of sync here (an exclusion the user can
    /// clear); other machines keep it.
    ThisComputer,
    /// A tombstone is pushed (by the next pass, so it waits while offline); every machine
    /// removes it, except one with unsent mail for it.
    Everywhere,
}

/// Runs one pass. A no-op returning an `Off` report when sync is off or this device isn't
/// signed in.
pub async fn run_once(engine: &Engine, api: &dyn SyncApi) -> Result<SyncReport> {
    // One pass at a time (the background loop and "Sync now" could otherwise both add the
    // same pulled account).
    let _pass = engine.settings_pass().lock().await;
    let store = engine.store();
    let secrets = engine.secrets();
    let enabled = engine.with_store(|s| s.get_setting(SYNC_ENABLED))?.as_deref() == Some("1");
    if !enabled {
        return Ok(SyncReport::new(SettingsSyncStatus::Off));
    }
    let Some(loaded) = SyncSpace::loaded(&store, &secrets)? else {
        return Ok(SyncReport::new(SettingsSyncStatus::Off));
    };
    let machine = engine.with_store(|s| s.sync_machine_id())?;
    let mut pass = Pass {
        engine,
        keys: app_keys(&loaded.space_key, items::APP),
        space_id: loaded.space_id.clone(),
        token: loaded.token.clone(),
        machine,
        report: SyncReport::new(SettingsSyncStatus::Off),
        reads: std::sync::Mutex::new(KeychainReads::default()),
    };
    pass.run(api).await
}

/// The app's item keys, if this device has a space key, whether sync is on or paused. A
/// session the server ended doesn't matter either: choices made meanwhile are kept for when
/// the user signs in again or switches sync back on.
fn sync_keys(engine: &Engine) -> Result<Option<AppKeys>> {
    Ok(SyncSpace::space_key(&engine.store(), &engine.secrets())?.map(|(_, key)| app_keys(&key, items::APP)))
}

/// A change to push.
struct Outgoing {
    id: String,
    base_seq: i64,
    envelope: Envelope,
    digest: String,
}

/// Whether a pulled version beats a local one: the newer `modified`, then the larger machine id.
fn remote_wins(remote: &Envelope, local_modified: i64, local_machine: &str) -> bool {
    (remote.modified, remote.machine.as_str()) > (local_modified, local_machine)
}

/// What this machine has for an item, compared with `sync_state`.
#[allow(clippy::large_enum_variant)]
enum LocalChange {
    /// Not this machine's to sync (unticked, unchosen, or nothing to push).
    None,
    /// A change not yet pushed: the digest it would have, and its payload (`None`: deleted).
    Changed(String, Option<Payload>),
}

struct Pass<'a> {
    engine: &'a Engine,
    keys: AppKeys,
    space_id: String,
    token: String,
    machine: String,
    report: SyncReport,
    /// The synced accounts' passwords, read once a pass with the store unlocked.
    reads: std::sync::Mutex<KeychainReads>,
}

impl Pass<'_> {
    async fn run(&mut self, api: &dyn SyncApi) -> Result<SyncReport> {
        let since_raw = self.with_store(|s| s.get_setting(SYNC_MAX_SEQ))?;
        let view = self.prepare()?;
        let since = since_raw.as_deref().and_then(|v| v.parse::<i64>().ok()).unwrap_or(0);
        let (pulled, max_seq) = match self.pull_all(api, since).await {
            Ok(p) => p,
            Err(e) => return self.stop(e),
        };
        self.report.pulled = pulled.len() as u32;
        self.apply_pulled(pulled, view)?;
        // Only if nothing reset it meanwhile. Ticking an account and clearing an exclusion,
        // which reset it, wait for the pass lock, so this always holds; it is a cheap guard.
        self.with_store(|s| {
            if s.get_setting(SYNC_MAX_SEQ)? == since_raw {
                s.set_setting(SYNC_MAX_SEQ, &max_seq.to_string())?;
            }
            Ok(())
        })?;

        let view = self.view()?;
        let outgoing = self.outgoing(&view)?;
        if !outgoing.is_empty() {
            match self.push_all(api, outgoing).await {
                Ok(()) => {}
                Err(PushStop::Sync(e)) => return self.stop(e),
                Err(PushStop::Local(e)) => return Err(e),
            }
        }
        self.report.status = SettingsSyncStatus::Synced { at: self.engine.now_ms() };
        Ok(std::mem::replace(&mut self.report, SyncReport::new(SettingsSyncStatus::Off)))
    }

    /// The pass's own writes (what it pulled, its state) don't poke the sync loop again.
    fn with_store<T>(&self, f: impl FnOnce(&Store) -> Result<T>) -> Result<T> {
        self.engine.with_store(|s| s.quietly(f))
    }

    /// The local view. Which accounts need their passwords is read with the store locked;
    /// the keychain (only for what this pass hasn't read yet) with it unlocked, since a locked
    /// keychain can take a long time to answer and the mail UI waits on the store.
    fn view(&self) -> Result<LocalView> {
        let needed = self.with_store(|s| items::secrets_needed(s, &self.keys))?;
        let mut reads = self.reads();
        reads.read(&needed, self.engine.secrets().as_ref());
        self.with_store(|s| collect(s, &reads, &self.keys))
    }

    fn reads(&self) -> std::sync::MutexGuard<'_, KeychainReads> {
        self.reads.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Settles pulled favourites and hidden collections that can be now, then records when
    /// each local change was first seen.
    fn prepare(&self) -> Result<LocalView> {
        let mut view = self.view()?;
        if self.with_store(|s| items::settle_pending(s, &view))? {
            view = self.view()?;
        }
        let now = self.engine.now_ms();
        self.with_store(|s| {
            s.transaction(|s| {
                let states: HashMap<String, SyncStateRow> =
                    s.all_sync_state()?.into_iter().map(|r| (r.item_id.clone(), r)).collect();
                let mut ids: BTreeSet<&String> = view.items.keys().collect();
                ids.extend(states.keys());
                let mut changed: BTreeSet<String> = BTreeSet::new();
                for id in ids {
                    if view.excluded.contains(id) {
                        continue;
                    }
                    let state = states.get(id);
                    if let LocalChange::Changed(digest, _) = local_change(&self.keys, view.items.get(id), state) {
                        let modified = match state {
                            Some(st) if st.digest == PENDING_DELETE => st.modified,
                            _ => now,
                        };
                        match s.sync_pending(id)? {
                            Some((_, d)) if d == digest || d == APPLY_FAILED => {}
                            _ => s.set_sync_pending(id, modified, &digest)?,
                        }
                        changed.insert(id.clone());
                    }
                }
                for id in s.sync_pending_ids()? {
                    if !changed.contains(&id) {
                        s.clear_sync_pending(&id)?;
                    }
                }
                Ok(())
            })
        })?;
        Ok(view)
    }

    /// Pulls every page since `since`. Returns the items and the seq to save as `sync.maxSeq`.
    async fn pull_all(&self, api: &dyn SyncApi, mut since: i64) -> std::result::Result<(Vec<RemoteItem>, i64), SyncError> {
        let mut items = Vec::new();
        loop {
            let page = api.pull(&self.token, items::APP, since, PULL_LIMIT).await?;
            let more = page.more;
            // While paging, the cursor is the last item returned; the page's max seq is
            // space-wide and only safe to keep once the last page is in.
            let last = page.items.last().map(|i| i.seq);
            items.extend(page.items);
            if !more {
                return Ok((items, page.max_seq.max(since)));
            }
            match last {
                Some(seq) if seq > since => since = seq,
                _ => return Ok((items, since)),
            }
        }
    }

    /// Ends the pass early on a server or network problem; never an error.
    fn stop(&mut self, e: SyncError) -> Result<SyncReport> {
        self.report.status = match &e {
            SyncError::SessionInvalid => {
                // Only the session goes: the space key and what was synced stay, so signing in
                // again carries on where this left off.
                if let Err(err) = self.engine.secrets().delete_named(SESSION_SECRET) {
                    if !matches!(err, Error::NotFound(_)) {
                        return Err(err);
                    }
                }
                SettingsSyncStatus::SignInAgain
            }
            SyncError::ReadOnly => SettingsSyncStatus::ReadOnly { at: self.engine.now_ms() },
            SyncError::Offline(_) => SettingsSyncStatus::Offline { message: e.to_string() },
            _ => SettingsSyncStatus::Error { message: e.to_string() },
        };
        log::info!("settings sync: {e}");
        Ok(std::mem::replace(&mut self.report, SyncReport::new(SettingsSyncStatus::Off)))
    }

    fn open(&self, id: &str, blob: &[u8]) -> Option<Envelope> {
        let plain = match self.keys.open(&self.space_id, items::APP, id, blob) {
            Ok(p) => p,
            Err(e) => {
                log::warn!("settings sync: can't open item {id}: {e}");
                return None;
            }
        };
        let env: Envelope = match serde_json::from_slice(&plain) {
            Ok(env) => env,
            Err(e) => {
                log::warn!("settings sync: item {id} isn't one this version understands ({})", parse_failure(&e));
                return None;
            }
        };
        if env.v != VERSION {
            log::warn!("settings sync: item {id} is format {} (this version reads {VERSION}); ignoring it", env.v);
            return None;
        }
        if let Some(key) = env.payload().and_then(Payload::natural_key) {
            if self.keys.item_id(&key) != id {
                log::warn!("settings sync: item {id} doesn't match what it holds; ignoring it");
                return None;
            }
        }
        Some(env)
    }

    fn apply_pulled(&mut self, pulled: Vec<RemoteItem>, view: LocalView) -> Result<()> {
        let opened: Vec<(RemoteItem, Envelope)> =
            pulled.into_iter().filter_map(|r| self.open(&r.id, &r.blob).map(|env| (r, env))).collect();
        // Accounts first, so signatures, rules and favourites can find theirs.
        let is_account = |r: &RemoteItem, env: &Envelope| match env.payload() {
            Some(p) => p.is_account(),
            None => view.items.get(&r.id).is_some_and(|l| matches!(l.target, Target::Mail(_) | Target::Dav(_))),
        };
        let (accounts, rest): (Vec<_>, Vec<_>) = opened.into_iter().partition(|(r, env)| is_account(r, env));
        for (r, env) in accounts {
            self.take_pulled(&view, &r, &env)?;
        }
        let view = self.view()?;
        for (r, env) in rest {
            self.take_pulled(&view, &r, &env)?;
        }
        Ok(())
    }

    /// A pulled item: kept local change, or applied.
    fn take_pulled(&mut self, view: &LocalView, r: &RemoteItem, env: &Envelope) -> Result<()> {
        if view.excluded.contains(&r.id) {
            return Ok(());
        }
        let local = view.items.get(&r.id);
        if local.is_some_and(|l| matches!(l.presence, Presence::Ignored)) {
            return Ok(());
        }
        let state = self.with_store(|s| s.sync_state(&r.id))?;
        let remote_digest = env.digest(&self.keys);
        match local_change(&self.keys, local, state.as_ref()) {
            // Both sides already agree.
            LocalChange::Changed(digest, _) if digest == remote_digest => {
                return self.record(&r.id, r.seq, env.modified, &remote_digest);
            }
            // First contact (nothing recorded for this item here yet): the space's version
            // wins over what this machine had before it synced.
            LocalChange::Changed(..) if state.is_none() => {}
            LocalChange::Changed(digest, _) => {
                let local_modified = self.local_modified(&r.id, &digest)?;
                if !remote_wins(env, local_modified, &self.machine) {
                    // Ours is newer: keep it, and push it on top of the server's version.
                    let st = state.expect("handled above");
                    return self.keep_ours(st, r.seq, remote_digest);
                }
            }
            LocalChange::None if state.as_ref().is_some_and(|st| st.digest == remote_digest) => {
                return self.record(&r.id, r.seq, env.modified, &remote_digest);
            }
            LocalChange::None => {}
        }
        self.adopt(view, &r.id, r.seq, env, state.as_ref())
    }

    /// Takes the server's version of an item. A deletion of an account this machine never
    /// synced (no choice made, or nothing recorded for it) is noted but leaves the account
    /// alone: an old removal elsewhere never deletes an account set up here by hand.
    fn adopt(&mut self, view: &LocalView, id: &str, seq: i64, env: &Envelope, state: Option<&SyncStateRow>) -> Result<()> {
        let digest = env.digest(&self.keys);
        if env.payload().is_none() {
            if let Some(local) = view.items.get(id) {
                let account = matches!(local.target, Target::Mail(_) | Target::Dav(_));
                if account && (state.is_none() || matches!(local.presence, Presence::Unchosen)) {
                    return self.record(id, seq, env.modified, &digest);
                }
            }
        }
        match self.apply(view, id, env) {
            Ok(true) => self.record(id, seq, env.modified, &digest),
            Ok(false) => Ok(()),
            Err(e) => {
                // Part of it may be written (one password but not the other, say). Stamp what's
                // here now as older than anything, so it isn't pushed back as a newer local
                // change; this pass ends before saving its max seq, so the next one pulls this
                // item again and applies it whole. A real edit made after this has another
                // digest and gets a fresh time.
                let here = self.view().and_then(|view| {
                    let state = self.with_store(|s| s.sync_state(id))?;
                    Ok(match local_change(&self.keys, view.items.get(id), state.as_ref()) {
                        LocalChange::Changed(digest, _) => digest,
                        LocalChange::None => APPLY_FAILED.to_string(),
                    })
                });
                let digest = here.unwrap_or_else(|_| APPLY_FAILED.to_string());
                if let Err(mark) = self.with_store(|s| s.set_sync_pending(id, 0, &digest)) {
                    log::warn!("settings sync: couldn't mark item {id} after a failed apply: {mark}");
                }
                Err(e)
            }
        }
    }

    /// Ours beats the server's version (at `seq`): keep ours to push on top of it. The state
    /// takes the server's digest (or [`unreadable`]), so whatever this machine has next is
    /// compared with what the server really has. A pending account removal stays pending.
    fn keep_ours(&self, st: SyncStateRow, seq: i64, remote_digest: String) -> Result<()> {
        let row = if st.digest == PENDING_DELETE {
            SyncStateRow { seq, ..st }
        } else {
            SyncStateRow { seq, digest: remote_digest, ..st }
        };
        self.with_store(|s| s.set_sync_state(&row))
    }

    /// When the local change with this digest was first seen.
    fn local_modified(&self, id: &str, digest: &str) -> Result<i64> {
        self.with_store(|s| {
            if let Some((at, d)) = s.sync_pending(id)? {
                if d == digest || d == APPLY_FAILED {
                    return Ok(at);
                }
            }
            if let Some(st) = s.sync_state(id)?.filter(|st| st.digest == PENDING_DELETE) {
                return Ok(st.modified);
            }
            let now = self.engine.now_ms();
            s.set_sync_pending(id, now, digest)?;
            Ok(now)
        })
    }

    /// Notes that the item is now in step with the server at `seq`. (Removals and ticks wait
    /// for the pass lock, so nothing changes an item's state behind a running pass.)
    fn record(&self, id: &str, seq: i64, modified: i64, digest: &str) -> Result<()> {
        self.with_store(|s| {
            s.transaction(|s| {
                s.set_sync_state(&SyncStateRow { item_id: id.to_string(), seq, modified, digest: digest.to_string() })?;
                s.clear_sync_pending(id)
            })
        })
    }

    /// Applies a pulled version here. Returns false if it can't be yet (a signature or rule
    /// whose account isn't synced here), so nothing is recorded for it.
    fn apply(&mut self, view: &LocalView, id: &str, env: &Envelope) -> Result<bool> {
        let local = view.items.get(id);
        let Some(payload) = env.payload() else {
            return self.apply_delete(id, local);
        };
        match payload {
            Payload::Setting { key, value } => {
                if is_machine_local(key) {
                    return Ok(false);
                }
                if key == FAVOURITES {
                    self.with_store(|s| apply_favourites(s, value, view))?;
                } else {
                    self.with_store(|s| s.set_setting(key, value))?;
                }
            }
            Payload::MailAccount { account, sort_order, auth, password, smtp_password } => {
                let existing = local.and_then(|l| match l.target {
                    Target::Mail(a) => Some(a),
                    _ => None,
                });
                let pw = password.as_ref().map(|p| p.0.as_str());
                let smtp_pw = smtp_password.as_ref().map(|p| p.0.as_str());
                match existing {
                    Some(a) => self.update_mail(a, account, *sort_order, auth, pw, smtp_pw)?,
                    None => {
                        if !self.add_mail(account, *sort_order, auth, pw, smtp_pw)? {
                            return Ok(false);
                        }
                    }
                }
            }
            Payload::DavAccount { name, server_url, username, accept_invalid_certs, password, hidden_collections } => {
                let input = DavAccountInput {
                    name: name.clone(),
                    server_url: server_url.trim().trim_end_matches('/').to_string(),
                    username: username.clone(),
                    accept_invalid_certs: *accept_invalid_certs,
                };
                let existing = local.and_then(|l| match l.target {
                    Target::Dav(a) => Some(a),
                    _ => None,
                });
                match existing {
                    Some(a) => self.update_dav(id, a, &input, &password.0, hidden_collections)?,
                    None => {
                        if !self.add_dav(id, &input, &password.0, hidden_collections)? {
                            return Ok(false);
                        }
                    }
                }
            }
            Payload::Signature { sync_id, name, body_html, account, default_new, default_reply, design } => {
                let account_id = match account {
                    None => None,
                    Some(item) => match view.mail_ids.get(item) {
                        Some(a) => Some(*a),
                        None => return Ok(false),
                    },
                };
                self.with_store(|s| {
                    let id = s.signature_by_sync_id(sync_id)?.and_then(|x| x.id);
                    s.store_signature(&Signature {
                        id,
                        name: name.clone(),
                        body_html: body_html.clone(),
                        account_id,
                        default_new: *default_new,
                        default_reply: *default_reply,
                        sync_id: Some(sync_id.clone()),
                        design_json: design.clone(),
                    })
                })?;
            }
            Payload::Template { sync_id, name, subject, body_html } => {
                self.with_store(|s| {
                    let id = s.template_by_sync_id(sync_id)?.and_then(|x| x.id);
                    s.store_template(&Template {
                        id,
                        name: name.clone(),
                        subject: subject.clone(),
                        body_html: body_html.clone(),
                        sync_id: Some(sync_id.clone()),
                    })
                })?;
            }
            Payload::Rule { sync_id, account, from_email, action } => {
                let Some(account_id) = view.mail_ids.get(account).copied() else { return Ok(false) };
                self.with_store(|s| {
                    s.transaction(|s| {
                        let rule = Rule {
                            id: None,
                            account_id,
                            from_email: from_email.clone(),
                            action: action.clone(),
                            sync_id: Some(sync_id.clone()),
                        };
                        if let Some(old) = s.rule_by_sync_id(sync_id)? {
                            let same = old.account_id == account_id
                                && old.from_email == from_email.trim().to_lowercase()
                                && serde_json::to_value(&old.action)? == serde_json::to_value(action)?;
                            if same {
                                return Ok(());
                            }
                            if let Some(old_id) = old.id {
                                s.delete_rule(old_id)?;
                            }
                        }
                        s.add_rule(&rule).map(|_| ())
                    })
                })?;
            }
            Payload::Tombstone => unreachable!("payload() never returns a tombstone"),
        }
        Ok(true)
    }

    fn apply_delete(&mut self, id: &str, local: Option<&Local>) -> Result<bool> {
        let Some(local) = local else { return Ok(true) };
        match &local.target {
            Target::Setting(key) => self.with_store(|s| {
                if key == FAVOURITES {
                    s.delete_setting(FAVOURITES_PENDING)?;
                }
                s.delete_setting(key)
            })?,
            Target::Signature(sid) => self.with_store(|s| s.delete_signature(*sid))?,
            Target::Template(tid) => self.with_store(|s| s.delete_template(*tid))?,
            Target::Rule(rid) => self.with_store(|s| s.delete_rule(*rid))?,
            Target::Mail(aid) => {
                self.reads().forget_mail(*aid);
                let unsent = self.with_store(|s| Ok(s.list_outbox()?.iter().any(|o| o.account_id == *aid)))?;
                if unsent {
                    self.keep_account(id, &local.label)?;
                } else {
                    self.engine.remove_account_here(*aid)?;
                    self.report.removed_accounts.push(local.label.clone());
                }
            }
            Target::Dav(did) => {
                self.reads().forget_dav(*did);
                if self.with_store(|s| s.dav_has_unpushed(*did))? {
                    self.keep_account(id, &local.label)?;
                } else {
                    self.engine.remove_dav_account_here(*did)?;
                    self.report.removed_accounts.push(local.label.clone());
                }
            }
        }
        Ok(true)
    }

    /// An account removed elsewhere that has unsent work here: kept, and kept out of sync.
    fn keep_account(&mut self, id: &str, label: &str) -> Result<()> {
        self.with_store(|s| s.add_sync_exclusion(id, label))?;
        self.report.kept_accounts.push(label.to_string());
        Ok(())
    }

    fn add_mail(
        &mut self,
        input: &AccountInput,
        sort_order: i64,
        auth: &AuthMethod,
        password: Option<&str>,
        smtp_password: Option<&str>,
    ) -> Result<bool> {
        let account = self.with_store(|s| {
            s.transaction(|s| {
                let a = s.insert_account(input)?;
                s.update_account_from_sync(a.id, input, sort_order, auth)?;
                s.set_sync_account(KIND_MAIL, a.id, true)?;
                Ok(a)
            })
        })?;
        let secrets = self.engine.secrets();
        self.reads().forget_mail(account.id);
        let saved = match auth {
            AuthMethod::Password => password
                .map_or(Ok(()), |p| secrets.set(account.id, p))
                .and_then(|()| smtp_password.map_or(Ok(()), |p| secrets.set_smtp(account.id, p))),
            AuthMethod::OAuth2 { .. } => Ok(()),
        };
        if let Err(e) = saved {
            log::warn!("settings sync: couldn't save the password of a synced account; not adding it: {e}");
            let _ = secrets.delete(account.id);
            let _ = secrets.delete_smtp(account.id);
            self.with_store(|s| {
                s.delete_sync_account(KIND_MAIL, account.id)?;
                s.delete_account(account.id)
            })?;
            return Ok(false);
        }
        if matches!(auth, AuthMethod::OAuth2 { .. }) {
            self.report.needs_sign_in.push(account.id);
        }
        self.engine.mail_account_added(account.id);
        Ok(true)
    }

    fn update_mail(
        &mut self,
        id: i64,
        input: &AccountInput,
        sort_order: i64,
        auth: &AuthMethod,
        password: Option<&str>,
        smtp_password: Option<&str>,
    ) -> Result<()> {
        // Passwords first: if the keychain refuses, nothing here has changed, so the next pass
        // neither sees a local change nor pushes the old password back.
        let secrets = self.engine.secrets();
        self.reads().forget_mail(id);
        let mut restart = false;
        if matches!(auth, AuthMethod::Password) {
            if let Some(p) = password {
                if secrets.get(id).ok().as_deref() != Some(p) {
                    secrets.set(id, p)?;
                    restart = true;
                }
            }
            if let Some(p) = smtp_password {
                if secrets.get_smtp(id).ok().as_deref() != Some(p) {
                    secrets.set_smtp(id, p)?;
                }
            }
        }
        let before = self.with_store(|s| s.get_account(id))?;
        self.with_store(|s| {
            s.transaction(|s| {
                s.update_account_from_sync(id, input, sort_order, auth)?;
                s.set_sync_account(KIND_MAIL, id, true)
            })
        })?;
        let after = self.with_store(|s| s.get_account(id))?;
        restart |= connection_of(&before) != connection_of(&after);
        self.engine.mail_account_changed(id, restart);
        Ok(())
    }

    fn add_dav(&mut self, item_id: &str, input: &DavAccountInput, password: &str, hidden: &[String]) -> Result<bool> {
        let account = self.with_store(|s| {
            s.transaction(|s| {
                let a = s.insert_dav_account(input, &crate::dav::discovery::Homes::default())?;
                s.set_sync_account(KIND_DAV, a.id, true)?;
                Ok(a)
            })
        })?;
        let secrets = self.engine.secrets();
        self.reads().forget_dav(account.id);
        if let Err(e) = secrets.set_dav(account.id, password) {
            log::warn!("settings sync: couldn't save the app password of a synced Nextcloud account; not adding it: {e}");
            self.with_store(|s| {
                s.delete_sync_account(KIND_DAV, account.id)?;
                s.delete_dav_account(account.id)
            })?;
            return Ok(false);
        }
        // Nothing is discovered yet, so every hidden href waits until it is.
        self.with_store(|s| apply_dav_hidden(s, item_id, account.id, hidden))?;
        self.engine.dav_account_added(account.id);
        Ok(true)
    }

    fn update_dav(&mut self, item_id: &str, id: i64, input: &DavAccountInput, password: &str, hidden: &[String]) -> Result<()> {
        // The password first, as for mail accounts.
        let secrets = self.engine.secrets();
        self.reads().forget_dav(id);
        let mut restart = false;
        if secrets.get_dav(id).ok().as_deref() != Some(password) {
            secrets.set_dav(id, password)?;
            restart = true;
        }
        let before = self.with_store(|s| s.get_dav_account(id))?;
        self.with_store(|s| {
            s.transaction(|s| {
                s.update_dav_account_from_sync(id, &input.name, input.accept_invalid_certs)?;
                s.set_sync_account(KIND_DAV, id, true)?;
                apply_dav_hidden(s, item_id, id, hidden)
            })
        })?;
        restart |= before.accept_invalid_certs != input.accept_invalid_certs;
        self.engine.dav_account_changed(id, restart);
        Ok(())
    }

    /// Everything that differs from what the server last had from or gave this machine.
    fn outgoing(&self, view: &LocalView) -> Result<Vec<Outgoing>> {
        let states: HashMap<String, SyncStateRow> =
            self.with_store(|s| s.all_sync_state())?.into_iter().map(|r| (r.item_id.clone(), r)).collect();
        let mut ids: BTreeSet<&String> = view.items.keys().collect();
        ids.extend(states.keys());
        let mut out = Vec::new();
        for id in ids {
            if view.excluded.contains(id) {
                continue;
            }
            let state = states.get(id);
            let LocalChange::Changed(digest, payload) = local_change(&self.keys, view.items.get(id), state) else {
                // An account gone from here without a choice recorded for sync (it can only
                // happen outside this engine): treat it as removed from this computer only.
                if let (None, Some(st)) = (view.items.get(id), state) {
                    if is_account_digest(&st.digest) {
                        self.with_store(|s| {
                            s.add_sync_exclusion(id, "An account removed from this computer")?;
                            s.delete_sync_state(id)
                        })?;
                    }
                }
                continue;
            };
            let modified = self.local_modified(id, &digest)?;
            let envelope =
                Envelope { v: VERSION, modified, machine: self.machine.clone(), deleted: payload.is_none(), data: payload };
            let digest = if envelope.payload().is_none() { DELETED.to_string() } else { digest };
            out.push(Outgoing { id: id.clone(), base_seq: state.map_or(0, |s| s.seq), envelope, digest });
        }
        Ok(out)
    }

    fn seal(&self, o: &Outgoing) -> Result<Change> {
        let plain = serde_json::to_vec(&o.envelope)?;
        Ok(Change { id: o.id.clone(), base_seq: o.base_seq, blob: self.keys.seal(&self.space_id, items::APP, &o.id, &plain) })
    }

    async fn push_all(&mut self, api: &dyn SyncApi, outgoing: Vec<Outgoing>) -> std::result::Result<(), PushStop> {
        let mut outgoing = outgoing;
        while !outgoing.is_empty() {
            let rest = outgoing.split_off(outgoing.len().min(PUSH_BATCH));
            let retry = self.push_batch(api, outgoing, true).await?;
            if !retry.is_empty() {
                self.push_batch(api, retry, false).await?;
            }
            outgoing = rest;
        }
        Ok(())
    }

    /// Pushes one batch. Conflicts are settled: a pulled version that wins is applied here,
    /// and ours, if it wins, is returned to retry (when `settle` is set; otherwise it waits for
    /// the next pass).
    async fn push_batch(&mut self, api: &dyn SyncApi, batch: Vec<Outgoing>, settle: bool) -> std::result::Result<Vec<Outgoing>, PushStop> {
        let changes = batch.iter().map(|o| self.seal(o)).collect::<Result<Vec<_>>>()?;
        let result = api.push(&self.token, items::APP, changes).await?;
        let mut by_id: HashMap<String, Outgoing> = batch.into_iter().map(|o| (o.id.clone(), o)).collect();
        for (id, seq) in result.applied {
            if let Some(o) = by_id.remove(&id) {
                self.record(&id, seq, o.envelope.modified, &o.digest)?;
                self.report.pushed += 1;
            }
        }
        let mut retry = Vec::new();
        for current in result.conflicts {
            self.report.conflicts += 1;
            let Some(ours) = by_id.remove(&current.id) else { continue };
            let theirs = self.open(&current.id, &current.blob);
            let state = self.with_store(|s| s.sync_state(&current.id))?;
            match theirs {
                // Theirs is newer, or this machine had never synced the item (first contact:
                // the space's version wins).
                Some(env) if state.is_none() || remote_wins(&env, ours.envelope.modified, &self.machine) => {
                    let view = self.view()?;
                    self.adopt(&view, &current.id, current.seq, &env, state.as_ref())?;
                }
                theirs => {
                    // Ours wins (or theirs can't be read): base the retry on their seq, and
                    // remember it in case the retry has to wait.
                    let remote_digest = match theirs {
                        Some(env) => env.digest(&self.keys),
                        None => {
                            // The kind of what we're pushing; a deletion has no payload, so the
                            // kind recorded for it before.
                            let kind = ours
                                .envelope
                                .payload()
                                .map(Payload::kind)
                                .or_else(|| state.as_ref().and_then(|st| digest_kind(&st.digest)))
                                .unwrap_or("item");
                            unreadable(kind)
                        }
                    };
                    let st = state.unwrap_or(SyncStateRow {
                        item_id: current.id.clone(),
                        seq: current.seq,
                        modified: 0,
                        digest: remote_digest.clone(),
                    });
                    self.keep_ours(st, current.seq, remote_digest)?;
                    if settle {
                        retry.push(Outgoing { base_seq: current.seq, ..ours });
                    }
                }
            }
        }
        Ok(retry)
    }
}

/// Why pushing stopped: the server said no (the pass ends with a status) or a local error.
enum PushStop {
    Sync(SyncError),
    Local(Error),
}

impl From<SyncError> for PushStop {
    fn from(e: SyncError) -> Self {
        PushStop::Sync(e)
    }
}

impl From<Error> for PushStop {
    fn from(e: Error) -> Self {
        PushStop::Local(e)
    }
}

/// What went wrong reading a decrypted item, for the log: the category and where, never the
/// error's own text, which can quote the item's values (a password).
fn parse_failure(e: &serde_json::Error) -> String {
    let category = match e.classify() {
        serde_json::error::Category::Io => "read error",
        serde_json::error::Category::Syntax => "not JSON",
        serde_json::error::Category::Data => "unexpected contents",
        serde_json::error::Category::Eof => "cut short",
    };
    format!("{category} at line {}, column {}", e.line(), e.column())
}

/// Compares what this machine has for an item with `sync_state`.
fn local_change(keys: &AppKeys, local: Option<&Local>, state: Option<&SyncStateRow>) -> LocalChange {
    match local.map(|l| &l.presence) {
        Some(Presence::Synced(p)) => {
            let digest = items::digest(keys, p);
            if state.is_some_and(|s| s.digest == digest) {
                LocalChange::None
            } else {
                LocalChange::Changed(digest, Some(p.clone()))
            }
        }
        Some(Presence::Unchosen | Presence::Ignored | Presence::Unreadable) => LocalChange::None,
        None => match state {
            Some(st) if st.digest == PENDING_DELETE => LocalChange::Changed(DELETED.into(), None),
            // A signature, template, rule or setting deleted here. (An account that's gone
            // without a pending delete was removed from this computer only.)
            Some(st) if st.digest != DELETED && !st.digest.is_empty() && !is_account_digest(&st.digest) => {
                LocalChange::Changed(DELETED.into(), None)
            }
            _ => LocalChange::None,
        },
    }
}

/// The parts of an account that its sync task connects with.
fn connection_of(a: &crate::model::Account) -> String {
    serde_json::json!([
        a.username,
        a.imap_host,
        a.imap_port,
        a.imap_security,
        a.smtp_host,
        a.smtp_port,
        a.smtp_security,
        a.smtp_auth,
        a.smtp_username,
        a.accept_invalid_certs,
        a.auth,
    ])
    .to_string()
}

// ---------------------------------------------------------------- engine-side choices

/// Sync bookkeeping before an account is removed here. `kind` is [`KIND_MAIL`] or
/// [`KIND_DAV`]. Does nothing when this device has never signed in to a space (or signed out).
///
/// `ThisComputer` keeps the account's item out of sync here (an exclusion) and forgets its
/// state and that of the signatures and rules that go with it, so none of them is pushed as
/// deleted. `Everywhere` marks the account `pending-delete` so the next pass pushes a
/// tombstone; its signatures and rules, deleted with it, are pushed as deleted too. With sync
/// paused on this computer a removal is always `ThisComputer`: the user wasn't asked, and
/// what was synced must not turn into deletions when sync is switched back on.
pub(crate) fn before_removal(engine: &Engine, kind: &str, local_id: i64, scope: RemoveScope) -> Result<()> {
    let Some(keys) = sync_keys(engine)? else { return Ok(()) };
    let enabled = engine.with_store(|s| s.get_setting(SYNC_ENABLED))?.as_deref() == Some("1");
    let scope = if enabled { scope } else { RemoveScope::ThisComputer };
    let now = engine.now_ms();
    engine.with_store(|s| {
        s.transaction(|s| {
            let (item, label, tied) = if kind == KIND_MAIL {
                let a = s.get_account(local_id)?;
                let mut tied = Vec::new();
                for sig in s.list_signatures()? {
                    if sig.account_id == Some(local_id) {
                        if let Some(sync_id) = sig.sync_id {
                            tied.push(keys.item_id(&format!("sig:{sync_id}")));
                        }
                    }
                }
                for r in s.rules_for(local_id)? {
                    if let Some(sync_id) = r.sync_id {
                        tied.push(keys.item_id(&format!("rule:{sync_id}")));
                    }
                }
                (keys.item_id(&items::mail_natural_key(&a)), items::account_label(&a), tied)
            } else {
                let a = s.get_dav_account(local_id)?;
                (keys.item_id(&items::dav_natural_key(&a)), items::dav_label(&a), Vec::new())
            };
            s.clear_sync_pending(&item)?;
            match scope {
                RemoveScope::ThisComputer => {
                    s.add_sync_exclusion(&item, &label)?;
                    s.delete_sync_state(&item)?;
                    for t in tied {
                        s.delete_sync_state(&t)?;
                        s.clear_sync_pending(&t)?;
                    }
                }
                RemoveScope::Everywhere => {
                    s.remove_sync_exclusion(&item)?;
                    let seq = s.sync_state(&item)?.map_or(0, |st| st.seq);
                    s.set_sync_state(&SyncStateRow { item_id: item, seq, modified: now, digest: PENDING_DELETE.into() })?;
                }
            }
            Ok(())
        })
    })
}

/// After an account is ticked: its exclusion (if any) goes, and the next pass pulls
/// everything again so changes ignored while it was unticked arrive.
pub(crate) fn after_ticked(engine: &Engine, kind: &str, local_id: i64) -> Result<()> {
    let Some(keys) = sync_keys(engine)? else { return Ok(()) };
    engine.with_store(|s| {
        let item = if kind == KIND_MAIL {
            keys.item_id(&items::mail_natural_key(&s.get_account(local_id)?))
        } else {
            keys.item_id(&items::dav_natural_key(&s.get_dav_account(local_id)?))
        };
        s.remove_sync_exclusion(&item)?;
        // Removed rather than set to 0, so a pass running now can tell and doesn't save its own.
        s.delete_setting(SYNC_MAX_SEQ)
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::dav::discovery::{Homes, RemoteCollection};
    use crate::dav_model::CollectionKind;
    use crate::settings_sync::fake::FakeSyncServer;
    use crate::{MemorySecrets, SecretStore};

    const EMAIL: &str = "alex@example.com";
    const PASS: &str = "correct horse battery";
    const LICENCE: &str = "owr_test_AAAAAAAAAAAAAAAA";
    const ORIGIN: &str = "https://cloud.example.com";

    fn machine() -> (Engine, Arc<dyn SecretStore>, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let secrets: Arc<dyn SecretStore> = Arc::new(MemorySecrets::new());
        let engine = Engine::new(&dir.path().join("otherlook.db"), secrets.clone()).unwrap();
        (engine, secrets, dir)
    }

    fn calendar(href: &str, name: &str) -> RemoteCollection {
        RemoteCollection {
            href: href.into(),
            kind: CollectionKind::Calendar,
            name: name.into(),
            color: None,
            read_only: false,
            supports_events: true,
            supports_tasks: true,
            ctag: None,
            sync_token: None,
        }
    }

    const PERSONAL: &str = "/remote.php/dav/calendars/alex/personal/";
    const WORK: &str = "/remote.php/dav/calendars/alex/work/";

    #[tokio::test]
    async fn a_nextcloud_account_arrives_with_its_password_and_hidden_calendars() {
        let api = FakeSyncServer::new();
        api.add_licence(LICENCE, 3);
        let cols = vec![calendar(PERSONAL, "Personal"), calendar(WORK, "Work")];

        let (a, a_secrets, _a_dir) = machine();
        let a_id = a
            .with_store(|s| {
                let acc = s.insert_dav_account(
                    &DavAccountInput {
                        name: "Example Cloud".into(),
                        server_url: ORIGIN.into(),
                        username: "alex".into(),
                        accept_invalid_certs: false,
                    },
                    &Homes::default(),
                )?;
                s.apply_collection_list(acc.id, ORIGIN, &cols)?;
                let work = s.collection_visibility(acc.id)?.into_iter().find(|(_, h, _)| h == WORK).unwrap().0;
                s.set_collection_visible(work, false)?;
                Ok(acc.id)
            })
            .unwrap();
        a_secrets.set_dav(a_id, "app-password-1").unwrap();
        a.set_account_synced(KIND_DAV, a_id, true).await.unwrap();
        SyncSpace::create(&api, &a.store(), &a_secrets, EMAIL, PASS, "Alex laptop", LICENCE).await.unwrap();
        let report = run_once(&a, &api).await.unwrap();
        assert_eq!(report.pushed, 1, "{report:?}");

        let (b, b_secrets, _b_dir) = machine();
        SyncSpace::sign_in(&api, &b.store(), &b_secrets, EMAIL, PASS, "Alex desktop").await.unwrap();
        run_once(&b, &api).await.unwrap();
        let accounts = b.with_store(|s| s.list_dav_accounts()).unwrap();
        assert_eq!(accounts.len(), 1);
        let b_id = accounts[0].id;
        assert_eq!(accounts[0].server_url, ORIGIN);
        assert_eq!(b_secrets.get_dav(b_id).unwrap(), "app-password-1");
        assert_eq!(b.with_store(|s| s.sync_accounts(KIND_DAV)).unwrap(), vec![(b_id, true)]);

        // Discovery hasn't run on B: the hidden calendar waits, and nothing is pushed back.
        let stored = api.raw_items(items::APP);
        b.with_store(|s| s.apply_collection_list(b_id, ORIGIN, &cols)).unwrap();
        run_once(&b, &api).await.unwrap();
        let vis = b.with_store(|s| s.collection_visibility(b_id)).unwrap();
        let visible: Vec<(String, bool)> = vis.into_iter().map(|(_, h, v)| (h, v)).collect();
        assert_eq!(visible, vec![(PERSONAL.to_string(), true), (WORK.to_string(), false)]);
        assert_eq!(api.raw_items(items::APP), stored);

        // Removed everywhere from B: A's goes too.
        b.remove_dav_account_synced(b_id, RemoveScope::Everywhere).await.unwrap();
        run_once(&b, &api).await.unwrap();
        let report = run_once(&a, &api).await.unwrap();
        assert_eq!(report.removed_accounts.len(), 1);
        assert!(a.with_store(|s| s.list_dav_accounts()).unwrap().is_empty());
        assert!(a_secrets.get_dav(a_id).is_err());
    }

    #[test]
    fn a_local_change_is_only_one_when_the_digest_moved() {
        let p = Payload::Setting { key: "view.theme".into(), value: "dark".into() };
        let local = Local { target: Target::Setting("view.theme".into()), presence: Presence::Synced(p.clone()), label: String::new() };
        let keys = app_keys(&[7u8; 32], items::APP);
        let same = SyncStateRow { item_id: "x".into(), seq: 3, modified: 1, digest: items::digest(&keys, &p) };
        assert!(matches!(local_change(&keys, Some(&local), Some(&same)), LocalChange::None));
        assert!(matches!(local_change(&keys, Some(&local), None), LocalChange::Changed(..)));
        // Gone from here: a setting is a deletion to push, an account isn't.
        assert!(matches!(local_change(&keys, None, Some(&same)), LocalChange::Changed(d, None) if d == DELETED));
        let account = SyncStateRow { digest: "mail:abc".into(), ..same.clone() };
        assert!(matches!(local_change(&keys, None, Some(&account)), LocalChange::None));
        // The server's copy couldn't be read: the kind is kept, so a signature gone from here
        // is still pushed as deleted and an account gone from here still isn't.
        let unreadable_sig = SyncStateRow { digest: unreadable("sig"), ..same.clone() };
        assert!(matches!(local_change(&keys, None, Some(&unreadable_sig)), LocalChange::Changed(d, None) if d == DELETED));
        for kind in [KIND_MAIL, KIND_DAV] {
            let unreadable_account = SyncStateRow { digest: unreadable(kind), ..same.clone() };
            assert!(is_account_digest(&unreadable_account.digest));
            assert!(matches!(local_change(&keys, None, Some(&unreadable_account)), LocalChange::None));
        }
        // A local account still differs from it, so it is pushed.
        assert!(matches!(local_change(&keys, Some(&local), Some(&unreadable_sig)), LocalChange::Changed(..)));
        let pending = SyncStateRow { digest: PENDING_DELETE.into(), ..same };
        assert!(matches!(local_change(&keys, None, Some(&pending)), LocalChange::Changed(d, None) if d == DELETED));
    }

    /// A background loop spawns passes, so their futures must be `Send`.
    #[allow(dead_code)]
    fn passes_can_be_spawned(engine: &Engine, api: &FakeSyncServer) {
        fn is_send<T: Send>(_: T) {}
        is_send(run_once(engine, api));
        is_send(engine.sync_settings_now(api));
    }

    #[test]
    fn a_parse_failure_never_logs_the_item_s_values() {
        // A flag holding a string instead: serde's own message quotes the value it found.
        let plain = r#"{"v":1,"modified":1,"machine":"m","deleted":false,"data":{"kind":"davAccount","name":"x","serverUrl":"https://cloud.example.com","username":"alex","acceptInvalidCerts":"pw-secret-1","password":"pw-secret-1","hiddenCollections":[]}}"#;
        let e = serde_json::from_str::<Envelope>(plain).unwrap_err();
        assert!(e.to_string().contains("pw-secret-1"), "the check is meaningful: {e}");
        let logged = parse_failure(&e);
        assert!(!logged.contains("pw-secret-1"), "{logged}");
        assert!(logged.starts_with("unexpected contents at line 1, column "), "{logged}");
    }

    #[test]
    fn ties_go_to_the_larger_machine_id_on_both_sides() {
        let env = |machine: &str| Envelope { v: VERSION, modified: 10, machine: machine.into(), deleted: false, data: None };
        assert!(remote_wins(&env("b"), 10, "a"));
        assert!(!remote_wins(&env("a"), 10, "b"));
        assert!(remote_wins(&env("a"), 9, "b"));
    }
}
