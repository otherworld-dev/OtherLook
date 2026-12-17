//! An in-memory sync server for tests, built to the same contract as the real one.
//!
//! It is `pub` (not test-only) so the app's tests and the mock backend can use it too. It skips
//! slow hashing: auth keys are kept as given. Clones share one server.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, MutexGuard};

use async_trait::async_trait;

use super::api::*;
use super::crypto::Kdf;

const MAX_BYTES: u64 = 5 * 1024 * 1024;
const MAX_BLOB_BYTES: u64 = 64 * 1024;
const MAX_ITEMS_PER_APP: u64 = 1000;
const MAX_SESSIONS: u64 = 20;
const MAX_PAGE: u32 = 500;
const MAX_CHANGES: usize = 200;

struct Space {
    id: String,
    email_hash: String,
    auth_key: Vec<u8>,
    recovery_auth_key: Vec<u8>,
    wrapped_key_pass: Vec<u8>,
    wrapped_key_recovery: Vec<u8>,
    kdf: Kdf,
    state: SpaceState,
    licence_key: Option<String>,
    /// The last seq handed out; shared by every app in the space.
    last_seq: i64,
    items: HashMap<String, BTreeMap<String, RemoteItem>>,
}

struct SessionRec {
    id: String,
    space_id: String,
    device_label: String,
    created_at: String,
    last_seen_at: String,
    order: u64,
}

#[derive(Default)]
struct Inner {
    offline: bool,
    spaces: HashMap<String, Space>,
    /// Session token to session.
    sessions: HashMap<String, SessionRec>,
    /// Licence key to seat count.
    licences: HashMap<String, u32>,
    counter: u64,
}

/// A fake sync server. Clones share state.
#[derive(Clone, Default)]
pub struct FakeSyncServer {
    inner: Arc<Mutex<Inner>>,
}

fn now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

fn bad_request(msg: &str) -> SyncError {
    SyncError::Server(400, msg.into())
}

impl Inner {
    fn next_id(&mut self, prefix: &str) -> String {
        self.counter += 1;
        format!("{prefix}-{}-{}", self.counter, uuid::Uuid::new_v4().simple())
    }

    fn new_session(&mut self, space_id: &str, device_label: &str) -> Session {
        let session_id = self.next_id("sess");
        let session_token = self.next_id("tok");
        let at = now();
        let order = self.counter;
        self.sessions.insert(
            session_token.clone(),
            SessionRec {
                id: session_id.clone(),
                space_id: space_id.into(),
                device_label: device_label.into(),
                created_at: at.clone(),
                last_seen_at: at,
                order,
            },
        );
        Session { space_id: space_id.into(), session_id, session_token }
    }

    /// Resolve a token to (space id, session id), or `SessionInvalid`.
    fn auth(&mut self, token: &str) -> Result<(String, String), SyncError> {
        let rec = self.sessions.get_mut(token).ok_or(SyncError::SessionInvalid)?;
        if !self.spaces.contains_key(&rec.space_id) {
            return Err(SyncError::SessionInvalid);
        }
        rec.last_seen_at = now();
        Ok((rec.space_id.clone(), rec.id.clone()))
    }

    fn space_by_email(&mut self, email_hash: &str) -> Option<&mut Space> {
        self.spaces.values_mut().find(|s| s.email_hash == email_hash)
    }

    fn revoke_all(&mut self, space_id: &str) {
        self.sessions.retain(|_, s| s.space_id != space_id);
    }

    fn check_licence(&self, key: &str, space_id: Option<&str>) -> Result<(), SyncError> {
        let seats = *self.licences.get(key).ok_or_else(|| SyncError::Licence("licence_inactive".into()))?;
        let used = self
            .spaces
            .values()
            .filter(|s| s.licence_key.as_deref() == Some(key) && Some(s.id.as_str()) != space_id)
            .count();
        if used >= seats as usize {
            return Err(SyncError::Licence("licence_seats_full".into()));
        }
        Ok(())
    }

    fn status_of(&self, space_id: &str) -> Status {
        let space = &self.spaces[space_id];
        let all = space.items.values().flat_map(|m| m.values());
        let (count, bytes) = all.fold((0u64, 0u64), |(c, b), i| (c + 1, b + i.blob.len() as u64));
        Status {
            state: space.state,
            delete_at: None,
            bytes_used: bytes,
            item_count: count,
            limits: Limits {
                max_bytes: MAX_BYTES,
                max_blob_bytes: MAX_BLOB_BYTES,
                max_items_per_app: MAX_ITEMS_PER_APP,
                max_sessions: MAX_SESSIONS,
            },
            licence: LicenceInfo {
                linked: space.licence_key.is_some(),
                key_hint: space.licence_key.as_ref().map(|k| {
                    let chars: Vec<char> = k.chars().collect();
                    chars[chars.len().saturating_sub(4)..].iter().collect()
                }),
            },
        }
    }
}

impl FakeSyncServer {
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a licence key with a number of seats (spaces that may be linked to it).
    pub fn add_licence(&self, key: &str, seats: u32) {
        self.inner.lock().unwrap().licences.insert(key.to_string(), seats);
    }

    /// Put every space into this state (Paused and Lapsed make pushes read-only).
    pub fn set_state(&self, state: SpaceState) {
        for space in self.inner.lock().unwrap().spaces.values_mut() {
            space.state = state;
        }
    }

    /// While offline, every call fails with `SyncError::Offline`.
    pub fn set_offline(&self, offline: bool) {
        self.inner.lock().unwrap().offline = offline;
    }

    /// Every stored item of an app across all spaces, oldest seq first.
    pub fn raw_items(&self, app: &str) -> Vec<RemoteItem> {
        let inner = self.inner.lock().unwrap();
        let mut items: Vec<RemoteItem> =
            inner.spaces.values().filter_map(|s| s.items.get(app)).flat_map(|m| m.values().cloned()).collect();
        items.sort_by_key(|i| i.seq);
        items
    }

    fn lock(&self) -> Result<MutexGuard<'_, Inner>, SyncError> {
        let inner = self.inner.lock().unwrap();
        if inner.offline {
            return Err(SyncError::Offline("the fake server is offline".into()));
        }
        Ok(inner)
    }
}

#[async_trait]
impl SyncApi for FakeSyncServer {
    async fn prelogin(&self, email_hash: &str) -> Result<Kdf, SyncError> {
        let mut inner = self.lock()?;
        Ok(inner.space_by_email(email_hash).map(|s| s.kdf.clone()).unwrap_or_default())
    }

    async fn create_space(&self, req: &CreateSpace) -> Result<Session, SyncError> {
        let mut inner = self.lock()?;
        if inner.space_by_email(&req.email_hash).is_some() {
            return Err(SyncError::Exists);
        }
        inner.check_licence(&req.licence_key, None)?;
        let id = inner.next_id("space");
        inner.spaces.insert(
            id.clone(),
            Space {
                id: id.clone(),
                email_hash: req.email_hash.clone(),
                auth_key: req.auth_key.clone(),
                recovery_auth_key: req.recovery_auth_key.clone(),
                wrapped_key_pass: req.wrapped_key_pass.clone(),
                wrapped_key_recovery: req.wrapped_key_recovery.clone(),
                kdf: req.kdf.clone(),
                state: SpaceState::Active,
                licence_key: Some(req.licence_key.clone()),
                last_seq: 0,
                items: HashMap::new(),
            },
        );
        Ok(inner.new_session(&id, &req.device_label))
    }

    async fn sign_in(&self, email_hash: &str, auth_key: &[u8], device_label: &str) -> Result<SignIn, SyncError> {
        let mut inner = self.lock()?;
        let (id, wrapped_key_pass, kdf) = match inner.space_by_email(email_hash) {
            Some(s) if s.auth_key == auth_key => (s.id.clone(), s.wrapped_key_pass.clone(), s.kdf.clone()),
            _ => return Err(SyncError::BadCredentials),
        };
        let session = inner.new_session(&id, device_label);
        Ok(SignIn { session, wrapped_key_pass, kdf, status: inner.status_of(&id) })
    }

    async fn devices(&self, token: &str) -> Result<Vec<DeviceInfo>, SyncError> {
        let mut inner = self.lock()?;
        let (space_id, current) = inner.auth(token)?;
        let mut recs: Vec<&SessionRec> = inner.sessions.values().filter(|s| s.space_id == space_id).collect();
        recs.sort_by_key(|s| s.order);
        Ok(recs
            .into_iter()
            .map(|s| DeviceInfo {
                id: s.id.clone(),
                device_label: s.device_label.clone(),
                created_at: s.created_at.clone(),
                last_seen_at: s.last_seen_at.clone(),
                current: s.id == current,
            })
            .collect())
    }

    async fn revoke_device(&self, token: &str, session_id: &str) -> Result<(), SyncError> {
        let mut inner = self.lock()?;
        let (space_id, _) = inner.auth(token)?;
        inner.sessions.retain(|_, s| !(s.space_id == space_id && s.id == session_id));
        Ok(())
    }

    async fn recover_start(&self, email_hash: &str, recovery_auth_key: &[u8]) -> Result<RecoverStart, SyncError> {
        let mut inner = self.lock()?;
        match inner.space_by_email(email_hash) {
            Some(s) if s.recovery_auth_key == recovery_auth_key => {
                Ok(RecoverStart { wrapped_key_recovery: s.wrapped_key_recovery.clone(), kdf: s.kdf.clone() })
            }
            _ => Err(SyncError::BadCredentials),
        }
    }

    async fn recover(&self, req: &Recover) -> Result<Recovered, SyncError> {
        let mut inner = self.lock()?;
        let id = match inner.space_by_email(&req.email_hash) {
            Some(s) if s.recovery_auth_key == req.recovery_auth_key => {
                s.auth_key = req.new_auth_key.clone();
                s.wrapped_key_pass = req.new_wrapped_key_pass.clone();
                s.kdf = req.kdf.clone();
                s.id.clone()
            }
            _ => return Err(SyncError::BadCredentials),
        };
        inner.revoke_all(&id);
        let session = inner.new_session(&id, &req.device_label);
        Ok(Recovered { session, status: inner.status_of(&id) })
    }

    async fn change_passphrase(&self, token: &str, req: &ChangePassphrase) -> Result<(), SyncError> {
        let mut inner = self.lock()?;
        let (space_id, session_id) = inner.auth(token)?;
        let space = inner.spaces.get_mut(&space_id).unwrap();
        if space.auth_key != req.auth_key {
            return Err(SyncError::BadCredentials);
        }
        space.auth_key = req.new_auth_key.clone();
        space.wrapped_key_pass = req.new_wrapped_key_pass.clone();
        space.kdf = req.kdf.clone();
        inner.sessions.retain(|_, s| s.space_id != space_id || s.id == session_id);
        Ok(())
    }

    async fn change_recovery(&self, token: &str, req: &ChangeRecovery) -> Result<(), SyncError> {
        let mut inner = self.lock()?;
        let (space_id, _) = inner.auth(token)?;
        let space = inner.spaces.get_mut(&space_id).unwrap();
        if space.auth_key != req.auth_key {
            return Err(SyncError::BadCredentials);
        }
        space.recovery_auth_key = req.new_recovery_auth_key.clone();
        space.wrapped_key_recovery = req.new_wrapped_key_recovery.clone();
        Ok(())
    }

    async fn link_licence(&self, token: &str, licence_key: &str) -> Result<Status, SyncError> {
        let mut inner = self.lock()?;
        let (space_id, _) = inner.auth(token)?;
        inner.check_licence(licence_key, Some(&space_id))?;
        inner.spaces.get_mut(&space_id).unwrap().licence_key = Some(licence_key.to_string());
        Ok(inner.status_of(&space_id))
    }

    async fn unlink_licence(&self, token: &str) -> Result<(), SyncError> {
        let mut inner = self.lock()?;
        let (space_id, _) = inner.auth(token)?;
        inner.spaces.get_mut(&space_id).unwrap().licence_key = None;
        Ok(())
    }

    async fn status(&self, token: &str) -> Result<Status, SyncError> {
        let mut inner = self.lock()?;
        let (space_id, _) = inner.auth(token)?;
        Ok(inner.status_of(&space_id))
    }

    async fn pull(&self, token: &str, app: &str, since: i64, limit: u32) -> Result<Page, SyncError> {
        let mut inner = self.lock()?;
        let (space_id, _) = inner.auth(token)?;
        if !valid_app(app) {
            return Err(bad_request("bad app name"));
        }
        let limit = if limit == 0 { MAX_PAGE } else { limit.min(MAX_PAGE) } as usize;
        let space = &inner.spaces[&space_id];
        let mut newer: Vec<RemoteItem> = space
            .items
            .get(app)
            .map(|m| m.values().filter(|i| i.seq > since).cloned().collect())
            .unwrap_or_default();
        newer.sort_by_key(|i| i.seq);
        let more = newer.len() > limit;
        newer.truncate(limit);
        // Mid-paging the cursor is the last item sent; once caught up it is the space's latest
        // seq, which is safe because everything at or below it for this app has been delivered.
        let max_seq = if more { newer.last().map(|i| i.seq).unwrap_or(since) } else { space.last_seq.max(since) };
        Ok(Page { items: newer, max_seq, more })
    }

    async fn push(&self, token: &str, app: &str, changes: Vec<Change>) -> Result<PushResult, SyncError> {
        let mut inner = self.lock()?;
        let (space_id, _) = inner.auth(token)?;
        if inner.spaces[&space_id].state != SpaceState::Active {
            return Err(SyncError::ReadOnly);
        }
        if !valid_app(app) {
            return Err(bad_request("bad app name"));
        }
        if changes.len() > MAX_CHANGES {
            return Err(bad_request("too many changes"));
        }
        for c in &changes {
            if !valid_item_id(&c.id) {
                return Err(bad_request("bad item id"));
            }
            if c.blob.len() as u64 > MAX_BLOB_BYTES {
                return Err(SyncError::TooLarge("blob_too_large".into()));
            }
        }

        // Work on copies so a 413 part-way through leaves the space untouched.
        let space = &inner.spaces[&space_id];
        let mut items = space.items.get(app).cloned().unwrap_or_default();
        let mut bytes: u64 = space.items.values().flat_map(|m| m.values()).map(|i| i.blob.len() as u64).sum();
        let mut seq = space.last_seq;
        let mut applied = Vec::new();
        let mut conflicts = Vec::new();
        for c in changes {
            let current = items.get(&c.id).map(|i| i.seq);
            // A change applies when its baseSeq is the current seq. 0 is the current seq of an
            // item that does not exist yet, and an unknown nonzero baseSeq also creates it.
            let fresh = match current {
                Some(cur) => c.base_seq == cur,
                None => true,
            };
            if !fresh {
                conflicts.push(items[&c.id].clone());
                continue;
            }
            let old_len = items.get(&c.id).map(|i| i.blob.len() as u64).unwrap_or(0);
            if current.is_none() && items.len() as u64 >= MAX_ITEMS_PER_APP {
                return Err(SyncError::TooLarge("too_many_items".into()));
            }
            bytes = bytes - old_len + c.blob.len() as u64;
            if bytes > MAX_BYTES {
                return Err(SyncError::TooLarge("space_full".into()));
            }
            seq += 1;
            applied.push((c.id.clone(), seq));
            items.insert(c.id.clone(), RemoteItem { id: c.id, seq, blob: c.blob, updated_at: now() });
        }
        let space = inner.spaces.get_mut(&space_id).unwrap();
        space.items.insert(app.to_string(), items);
        space.last_seq = seq;
        Ok(PushResult { applied, conflicts, max_seq: seq })
    }

    async fn delete_space(&self, token: &str) -> Result<(), SyncError> {
        let mut inner = self.lock()?;
        let (space_id, _) = inner.auth(token)?;
        inner.revoke_all(&space_id);
        inner.spaces.remove(&space_id);
        Ok(())
    }
}