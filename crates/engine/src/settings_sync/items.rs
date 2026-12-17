//! What settings sync carries, and how this machine's accounts, signatures, templates, rules
//! and settings map to and from synced items.
//!
//! Each item is one JSON [`Envelope`] around a [`Payload`], sealed with the app's key. Its id
//! is `AppKeys::item_id` of a natural key that is the same on every machine for the same
//! thing (see [`Payload::natural_key`]). Nothing here talks to the server; [`super::run`]
//! does that.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt;

use serde::{Deserialize, Serialize};

use super::crypto::{email_norm, AppKeys};
use crate::dav_model::DavAccount;
use crate::model::{Account, AccountInput, AuthMethod, RuleAction, SmtpAuth};
use crate::secrets::SecretStore;
use crate::store::settings_sync::{KIND_DAV, KIND_MAIL};
use crate::{Error, Result, Store};

/// The app namespace OtherLook's items live under on the server.
pub const APP: &str = "otherlook";

/// The envelope format version.
pub const VERSION: u32 = 1;

/// The `sync_state.digest` of an item that is deleted everywhere (a tombstone was pushed or
/// applied).
pub const DELETED: &str = "deleted";
/// The `sync_state.digest` of an account removed here "from all my computers" whose tombstone
/// hasn't been pushed yet.
pub const PENDING_DELETE: &str = "pending-delete";

/// The settings key holding the folder pane's favourites: a JSON list of local folder ids.
pub const FAVOURITES: &str = "favourites";
/// Machine-local: favourites pulled from another machine whose folders don't exist here yet,
/// as JSON [`FavouriteRef`]s. Each pass tries them again.
pub const FAVOURITES_PENDING: &str = crate::store::settings_sync::SYNC_FAVOURITES_PENDING;
/// Machine-local prefix (then a Nextcloud account's item id): hidden collections pulled from
/// another machine that this machine hasn't discovered yet, as a JSON list of hrefs.
pub const DAV_HIDDEN_PREFIX: &str = crate::store::settings_sync::SYNC_DAV_HIDDEN_PREFIX;

/// Settings key prefixes that never sync.
const LOCAL_PREFIXES: &[&str] = &[
    "layout.",
    "folderPane.",
    "android.",
    "updates.",
    "sync.",
    // OtherLook Plus: the cached licence answer belongs to this machine's keychain key.
    "plus.",
    // The key itself ends in a local account id (`identity.accountAliases.<id>`).
    "identity.accountAliases.",
];

/// Settings keys that never sync.
const LOCAL_KEYS: &[&str] = &[
    "mail.lastFolder",
    "calendar.lastCollection",
    "move.recent",
    "ribbon.hidden",
    // This database's keychain scope: another machine's would orphan every saved password.
    "secrets.scope",
    // Comma-separated local collection ids, which differ on every machine.
    "tasks.hiddenLists",
    // A local collection id.
    "tasks.defaultList",
    // When this machine last looked for due reminders.
    "reminders.lastChecked",
];

/// Whether a settings key belongs to this machine only and is never synced.
pub fn is_machine_local(key: &str) -> bool {
    LOCAL_KEYS.contains(&key) || LOCAL_PREFIXES.iter().any(|p| key.starts_with(p))
}

/// A password inside a payload. Serialised as a plain string (it is only ever serialised to be
/// encrypted); `Debug` never shows it.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SecretText(pub String);

impl fmt::Debug for SecretText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

/// One synced thing.
#[allow(clippy::large_enum_variant)] // short-lived, one per item
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum Payload {
    /// A settings key that isn't machine-local. `favourites` carries a JSON list of
    /// [`FavouriteRef`]s rather than local folder ids.
    Setting { key: String, value: String },
    /// A mail account and its passwords from the keychain. OAuth2 accounts carry how they sign
    /// in but no token and no password.
    MailAccount {
        account: AccountInput,
        sort_order: i64,
        auth: AuthMethod,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        password: Option<SecretText>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        smtp_password: Option<SecretText>,
    },
    /// A Nextcloud account with its app password, and the hrefs of its hidden calendars and
    /// address books.
    DavAccount {
        name: String,
        server_url: String,
        username: String,
        accept_invalid_certs: bool,
        password: SecretText,
        hidden_collections: Vec<String>,
    },
    /// `account` is the item id of the mail account it belongs to (`None`: every account).
    Signature {
        sync_id: String,
        name: String,
        body_html: String,
        account: Option<String>,
        default_new: bool,
        default_reply: bool,
        /// The Design tab's settings (opaque JSON); absent for a custom signature and from
        /// devices that predate it, so neither changes what older devices see.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        design: Option<String>,
    },
    Template { sync_id: String, name: String, subject: String, body_html: String },
    /// `account` is the item id of the mail account it belongs to.
    Rule { sync_id: String, account: String, from_email: String, action: RuleAction },
    /// Deleted. Envelopes say so with `deleted: true` and no data; this is accepted too.
    Tombstone,
}

impl Payload {
    /// The natural key the item id is made from; `None` for a tombstone.
    pub fn natural_key(&self) -> Option<String> {
        Some(match self {
            Payload::Setting { key, .. } => format!("setting:{key}"),
            Payload::MailAccount { account, .. } => mail_key(&account.email, &account.imap_host, &account.username),
            Payload::DavAccount { server_url, username, .. } => dav_key(server_url, username),
            Payload::Signature { sync_id, .. } => format!("sig:{sync_id}"),
            Payload::Template { sync_id, .. } => format!("tpl:{sync_id}"),
            Payload::Rule { sync_id, .. } => format!("rule:{sync_id}"),
            Payload::Tombstone => return None,
        })
    }

    /// The kind its `sync_state.digest` starts with.
    pub fn kind(&self) -> &'static str {
        match self {
            Payload::Setting { .. } => "setting",
            Payload::MailAccount { .. } => KIND_MAIL,
            Payload::DavAccount { .. } => KIND_DAV,
            Payload::Signature { .. } => "sig",
            Payload::Template { .. } => "tpl",
            Payload::Rule { .. } => "rule",
            Payload::Tombstone => DELETED,
        }
    }

    pub fn is_account(&self) -> bool {
        matches!(self, Payload::MailAccount { .. } | Payload::DavAccount { .. })
    }
}

/// What is encrypted for each item.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Envelope {
    pub v: u32,
    /// Unix milliseconds of the change, from the machine that made it. The newer one wins.
    pub modified: i64,
    /// The sync machine id of the machine that made it; breaks a tie in `modified`.
    pub machine: String,
    pub deleted: bool,
    pub data: Option<Payload>,
}

impl Envelope {
    /// The payload, or `None` if this is a deletion.
    pub fn payload(&self) -> Option<&Payload> {
        match &self.data {
            Some(Payload::Tombstone) | None => None,
            Some(_) if self.deleted => None,
            Some(p) => Some(p),
        }
    }

    pub fn digest(&self, keys: &AppKeys) -> String {
        self.payload().map(|p| digest(keys, p)).unwrap_or_else(|| DELETED.to_string())
    }
}

/// `sync_state.digest` of a payload: its kind, then the keyed digest of its JSON
/// ([`AppKeys::digest`]; payloads hold passwords, so never a plain hash). The kind prefix
/// tells, for an item gone from this machine, whether it was an account.
pub fn digest(keys: &AppKeys, p: &Payload) -> String {
    let json = serde_json::to_vec(p).expect("payloads always serialise");
    format!("{}:{}", p.kind(), keys.digest(&json))
}

/// Whether a `sync_state.digest` is that of a mail or Nextcloud account.
pub fn is_account_digest(d: &str) -> bool {
    d.starts_with("mail:") || d.starts_with("dav:")
}

fn mail_key(email: &str, imap_host: &str, username: &str) -> String {
    format!("mail:{}|{}|{}", email_norm(email), imap_host.trim().to_lowercase(), username.trim())
}

fn dav_key(server_url: &str, username: &str) -> String {
    format!("dav:{}|{}", server_url.trim().trim_end_matches('/').to_lowercase(), username.trim())
}

/// `mail:<email_norm>|<imap_host lower>|<username>`: the same account set up by hand on two
/// machines has the same key.
pub fn mail_natural_key(a: &Account) -> String {
    mail_key(&a.email, &a.imap_host, &a.username)
}

/// `dav:<server_url lower, no trailing slash>|<username>`.
pub fn dav_natural_key(a: &DavAccount) -> String {
    dav_key(&a.server_url, &a.username)
}

pub fn account_label(a: &Account) -> String {
    if a.name.trim().is_empty() || a.name.trim() == a.email.trim() {
        a.email.trim().to_string()
    } else {
        format!("{} ({})", a.name.trim(), a.email.trim())
    }
}

pub fn dav_label(a: &DavAccount) -> String {
    format!("{} ({})", a.username, a.server_url)
}

/// A favourite folder as synced: the account's item id and the folder's path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FavouriteRef {
    pub account: String,
    pub path: String,
}

// ------------------------------------------------------------------- the local view

/// The local row an item id stands for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    Setting(String),
    Mail(i64),
    Dav(i64),
    Signature(i64),
    Template(i64),
    Rule(i64),
}

#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone)]
pub enum Presence {
    /// Synced from this machine, with what it would push now.
    Synced(Payload),
    /// An account here with no sync choice recorded. A pulled copy matches it, ticks it and
    /// replaces it; until then nothing of it is pushed.
    Unchosen,
    /// Here but not synced from here (an unticked or excluded account, or a signature or rule
    /// tied to one). Pulled changes to it are ignored.
    Ignored,
    /// A synced account whose password the keychain wouldn't give up this time: nothing of it
    /// is pushed (it would go without its password), but pulled changes still apply.
    Unreadable,
}

#[derive(Debug, Clone)]
pub struct Local {
    pub target: Target,
    pub presence: Presence,
    pub label: String,
}

/// Everything on this machine that maps to an item, by item id.
#[derive(Debug, Default)]
pub struct LocalView {
    pub items: HashMap<String, Local>,
    /// Item id to local id of every mail account synced from here.
    pub mail_ids: HashMap<String, i64>,
    /// Item id to local id of every Nextcloud account synced from here.
    pub dav_ids: HashMap<String, i64>,
    pub excluded: HashSet<String>,
}

fn input_of(a: &Account) -> AccountInput {
    AccountInput {
        name: a.name.clone(),
        email: a.email.clone(),
        display_name: a.display_name.clone(),
        username: a.username.clone(),
        imap_host: a.imap_host.clone(),
        imap_port: a.imap_port,
        imap_security: a.imap_security,
        smtp_host: a.smtp_host.clone(),
        smtp_port: a.smtp_port,
        smtp_security: a.smtp_security,
        smtp_auth: a.smtp_auth,
        smtp_username: a.smtp_username.clone(),
        accept_invalid_certs: a.accept_invalid_certs,
        color: a.color.clone(),
    }
}

/// A secret that may be missing (`None`), or `Err` if the keychain couldn't be read.
fn optional_secret(read: Result<String>) -> Result<Option<SecretText>> {
    match read {
        Ok(p) => Ok(Some(SecretText(p))),
        Err(Error::NotFound(_)) => Ok(None),
        Err(e) => Err(e),
    }
}

/// The accounts whose passwords [`collect`] needs: every synced (ticked, not excluded) mail
/// account that signs in with a password, and every synced Nextcloud account. Listed with the
/// store locked; the keychain is then read with it unlocked ([`KeychainReads::read`]).
#[derive(Debug, Default)]
pub struct SecretsNeeded {
    /// Local id, and whether the outgoing server has its own password.
    mail: Vec<(i64, bool)>,
    dav: Vec<i64>,
}

pub fn secrets_needed(s: &Store, keys: &AppKeys) -> Result<SecretsNeeded> {
    let excluded: HashSet<String> = s.sync_exclusions()?.into_iter().map(|(id, _)| id).collect();
    let ticked = |kind: &str| -> Result<HashSet<i64>> {
        Ok(s.sync_accounts(kind)?.into_iter().filter(|(_, on)| *on).map(|(id, _)| id).collect())
    };
    let mut needed = SecretsNeeded::default();
    let mail = ticked(KIND_MAIL)?;
    for a in s.list_accounts()? {
        if mail.contains(&a.id)
            && matches!(a.auth, AuthMethod::Password)
            && !excluded.contains(&keys.item_id(&mail_natural_key(&a)))
        {
            needed.mail.push((a.id, a.smtp_auth == SmtpAuth::Separate));
        }
    }
    let dav = ticked(KIND_DAV)?;
    for a in s.list_dav_accounts()? {
        if dav.contains(&a.id) && !excluded.contains(&keys.item_id(&dav_natural_key(&a))) {
            needed.dav.push(a.id);
        }
    }
    Ok(needed)
}

/// A mail account's passwords as read: (password, outgoing password).
type MailSecrets = (Option<SecretText>, Option<SecretText>);

/// What a pass has read from the keychain for the synced accounts, kept for the whole pass so
/// each password is read once. `None` is a read the keychain refused: that account isn't
/// pushed this pass (it would go without its password). A missing password (`NotFound`) is
/// read as no password. Whoever writes an account's passwords forgets them here first.
#[derive(Debug, Default)]
pub struct KeychainReads {
    /// Local id to (whether the outgoing password was read too, the passwords).
    mail: HashMap<i64, (bool, Option<MailSecrets>)>,
    dav: HashMap<i64, Option<SecretText>>,
}

impl KeychainReads {
    /// Reads what's needed and not read yet. Call with the store unlocked: a locked keychain
    /// can take a long time to answer.
    pub fn read(&mut self, needed: &SecretsNeeded, secrets: &dyn SecretStore) {
        for &(id, separate) in &needed.mail {
            if self.mail.get(&id).is_some_and(|(read_separate, _)| *read_separate == separate) {
                continue;
            }
            let read = optional_secret(secrets.get(id)).and_then(|password| {
                let smtp = if separate { optional_secret(secrets.get_smtp(id))? } else { None };
                Ok((password, smtp))
            });
            let read = match read {
                Ok(r) => Some(r),
                Err(e) => {
                    log::warn!("settings sync: can't read the passwords of account {id}; not syncing it this time: {e}");
                    None
                }
            };
            self.mail.insert(id, (separate, read));
        }
        for &id in &needed.dav {
            if self.dav.contains_key(&id) {
                continue;
            }
            let read = match secrets.get_dav(id) {
                Ok(p) => Some(SecretText(p)),
                Err(e) => {
                    log::warn!("settings sync: can't read the app password of Nextcloud account {id}; not pushing it this time: {e}");
                    None
                }
            };
            self.dav.insert(id, read);
        }
    }

    /// Forgets a mail account's passwords, so the next view reads them again.
    pub fn forget_mail(&mut self, id: i64) {
        self.mail.remove(&id);
    }

    /// Forgets a Nextcloud account's app password.
    pub fn forget_dav(&mut self, id: i64) {
        self.dav.remove(&id);
    }
}

/// The account as synced, or `None` if its passwords weren't read from the keychain (it
/// refused, or the account changed since): then it isn't pushed this pass, rather than pushed
/// without them.
fn mail_payload(a: &Account, reads: &KeychainReads) -> Option<Payload> {
    let (password, smtp_password) = match a.auth {
        AuthMethod::Password => {
            let separate = a.smtp_auth == SmtpAuth::Separate;
            match reads.mail.get(&a.id) {
                Some((read_separate, Some(read))) if *read_separate == separate => read.clone(),
                _ => return None,
            }
        }
        AuthMethod::OAuth2 { .. } => (None, None),
    };
    Some(Payload::MailAccount { account: input_of(a), sort_order: a.sort_order, auth: a.auth.clone(), password, smtp_password })
}

fn json_list<T: serde::de::DeserializeOwned>(v: Option<String>) -> Vec<T> {
    v.and_then(|v| serde_json::from_str(&v).ok()).unwrap_or_default()
}

/// Hidden collections pulled for a Nextcloud account that this machine hasn't discovered yet.
pub fn dav_hidden_pending(s: &Store, item_id: &str) -> Result<Vec<String>> {
    Ok(json_list(s.get_setting(&format!("{DAV_HIDDEN_PREFIX}{item_id}"))?))
}

fn set_json_or_delete<T: Serialize>(s: &Store, key: &str, list: &[T]) -> Result<()> {
    if list.is_empty() {
        s.delete_setting(key)
    } else {
        s.set_setting(key, &serde_json::to_string(list)?)
    }
}

/// Builds the local view: every account, signature, template, rule and synced setting here,
/// with what it would push. The synced accounts' passwords come from `reads`, made beforehand
/// with the store unlocked; this never touches the keychain.
pub fn collect(s: &Store, reads: &KeychainReads, keys: &AppKeys) -> Result<LocalView> {
    let mut view =
        LocalView { excluded: s.sync_exclusions()?.into_iter().map(|(id, _)| id).collect(), ..LocalView::default() };

    // Mail accounts; `mail_of` maps a local account id to its item id if it's synced.
    let choices: HashMap<i64, bool> = s.sync_accounts(KIND_MAIL)?.into_iter().collect();
    let mut mail_of: HashMap<i64, String> = HashMap::new();
    for a in s.list_accounts()? {
        let id = keys.item_id(&mail_natural_key(&a));
        if view.items.contains_key(&id) {
            continue; // the same account twice here: the first one stands for it
        }
        let presence = if view.excluded.contains(&id) {
            Presence::Ignored
        } else {
            match choices.get(&a.id) {
                Some(true) => mail_payload(&a, reads).map_or(Presence::Unreadable, Presence::Synced),
                Some(false) => Presence::Ignored,
                None => Presence::Unchosen,
            }
        };
        if matches!(presence, Presence::Synced(_) | Presence::Unreadable) {
            view.mail_ids.insert(id.clone(), a.id);
            mail_of.insert(a.id, id.clone());
        }
        view.items.insert(id, Local { target: Target::Mail(a.id), presence, label: account_label(&a) });
    }

    // Nextcloud accounts.
    let choices: HashMap<i64, bool> = s.sync_accounts(KIND_DAV)?.into_iter().collect();
    for a in s.list_dav_accounts()? {
        let id = keys.item_id(&dav_natural_key(&a));
        if view.items.contains_key(&id) {
            continue;
        }
        let presence = if view.excluded.contains(&id) {
            Presence::Ignored
        } else {
            match choices.get(&a.id) {
                Some(true) => match reads.dav.get(&a.id) {
                    Some(Some(password)) => {
                        let mut hidden: BTreeSet<String> = s
                            .collection_visibility(a.id)?
                            .into_iter()
                            .filter(|(_, _, visible)| !visible)
                            .map(|(_, href, _)| href)
                            .collect();
                        hidden.extend(dav_hidden_pending(s, &id)?);
                        Presence::Synced(Payload::DavAccount {
                            name: a.name.clone(),
                            server_url: a.server_url.clone(),
                            username: a.username.clone(),
                            accept_invalid_certs: a.accept_invalid_certs,
                            password: password.clone(),
                            hidden_collections: hidden.into_iter().collect(),
                        })
                    }
                    // The keychain refused, or the account was ticked since the reads.
                    _ => Presence::Unreadable,
                },
                Some(false) => Presence::Ignored,
                None => Presence::Unchosen,
            }
        };
        if matches!(presence, Presence::Synced(_) | Presence::Unreadable) {
            view.dav_ids.insert(id.clone(), a.id);
        }
        view.items.insert(id, Local { target: Target::Dav(a.id), presence, label: dav_label(&a) });
    }

    for sig in s.list_signatures()? {
        let (Some(sync_id), Some(local)) = (sig.sync_id.clone(), sig.id) else { continue };
        let account = sig.account_id.map(|a| mail_of.get(&a).cloned());
        let presence = match account {
            Some(None) => Presence::Ignored,
            Some(Some(account)) => Presence::Synced(signature_payload(&sync_id, &sig, Some(account))),
            None => Presence::Synced(signature_payload(&sync_id, &sig, None)),
        };
        let id = keys.item_id(&format!("sig:{sync_id}"));
        view.items.insert(id, Local { target: Target::Signature(local), presence, label: format!("Signature {}", sig.name) });
    }

    for t in s.list_templates()? {
        let (Some(sync_id), Some(local)) = (t.sync_id.clone(), t.id) else { continue };
        let payload = Payload::Template { sync_id: sync_id.clone(), name: t.name.clone(), subject: t.subject, body_html: t.body_html };
        let id = keys.item_id(&format!("tpl:{sync_id}"));
        view.items.insert(id, Local { target: Target::Template(local), presence: Presence::Synced(payload), label: format!("Template {}", t.name) });
    }

    for r in s.all_rules()? {
        let (Some(sync_id), Some(local)) = (r.sync_id.clone(), r.id) else { continue };
        let presence = match mail_of.get(&r.account_id) {
            Some(account) => Presence::Synced(Payload::Rule {
                sync_id: sync_id.clone(),
                account: account.clone(),
                from_email: r.from_email.clone(),
                action: r.action.clone(),
            }),
            None => Presence::Ignored,
        };
        let id = keys.item_id(&format!("rule:{sync_id}"));
        view.items.insert(id, Local { target: Target::Rule(local), presence, label: format!("Rule for {}", r.from_email) });
    }

    let settings = s.get_settings()?;
    for (key, value) in &settings {
        if is_machine_local(key) || key == FAVOURITES {
            continue;
        }
        let payload = Payload::Setting { key: key.clone(), value: value.clone() };
        let id = keys.item_id(&format!("setting:{key}"));
        view.items.insert(id, Local { target: Target::Setting(key.clone()), presence: Presence::Synced(payload), label: key.clone() });
    }
    if let Some(value) = favourites_value(s, settings.get(FAVOURITES), &mail_of)? {
        let payload = Payload::Setting { key: FAVOURITES.into(), value };
        let id = keys.item_id(&format!("setting:{FAVOURITES}"));
        view.items.insert(
            id,
            Local { target: Target::Setting(FAVOURITES.into()), presence: Presence::Synced(payload), label: FAVOURITES.into() },
        );
    }
    Ok(view)
}

fn signature_payload(sync_id: &str, sig: &crate::model::Signature, account: Option<String>) -> Payload {
    Payload::Signature {
        sync_id: sync_id.to_string(),
        name: sig.name.clone(),
        body_html: sig.body_html.clone(),
        account,
        default_new: sig.default_new,
        default_reply: sig.default_reply,
        design: sig.design_json.clone(),
    }
}

/// The synced form of the favourites: the local ones whose account is synced, as
/// [`FavouriteRef`]s, then any pulled ones still waiting for their folder here. `None` when
/// there are neither (the setting was never made, so the UI's default applies).
fn favourites_value(s: &Store, local: Option<&String>, mail_of: &HashMap<i64, String>) -> Result<Option<String>> {
    let pending: Vec<FavouriteRef> = json_list(s.get_setting(FAVOURITES_PENDING)?);
    let Some(local) = local else {
        return Ok((!pending.is_empty()).then(|| serde_json::to_string(&pending)).transpose()?);
    };
    let Ok(ids) = serde_json::from_str::<Vec<i64>>(local) else {
        log::warn!("settings sync: the favourites setting isn't a list of folders; not syncing it");
        return Ok(None);
    };
    let folders: HashMap<i64, (i64, String)> =
        s.list_folders(None)?.into_iter().map(|f| (f.id, (f.account_id, f.path))).collect();
    let mut refs: Vec<FavouriteRef> = Vec::new();
    for id in ids {
        let Some((account_id, path)) = folders.get(&id) else { continue };
        let Some(account) = mail_of.get(account_id) else { continue };
        let r = FavouriteRef { account: account.clone(), path: path.clone() };
        if !refs.contains(&r) {
            refs.push(r);
        }
    }
    for r in pending {
        if !refs.contains(&r) {
            refs.push(r);
        }
    }
    Ok(Some(serde_json::to_string(&refs)?))
}

/// Applies pulled favourites: those whose folder exists here become local favourites (in
/// order, followed by local ones this machine doesn't sync), the rest wait in
/// [`FAVOURITES_PENDING`].
pub fn apply_favourites(s: &Store, value: &str, view: &LocalView) -> Result<()> {
    let refs: Vec<FavouriteRef> = serde_json::from_str(value)?;
    let mut ids: Vec<i64> = Vec::new();
    let mut pending: Vec<FavouriteRef> = Vec::new();
    for r in refs {
        match folder_for(s, &r, view)? {
            Some(id) if !ids.contains(&id) => ids.push(id),
            Some(_) => {}
            None => pending.push(r),
        }
    }
    let local = s.get_setting(FAVOURITES)?;
    let synced_accounts: HashSet<i64> = view.mail_ids.values().copied().collect();
    if let Some(Ok(old)) = local.as_deref().map(serde_json::from_str::<Vec<i64>>) {
        // Keep favourites of accounts this machine doesn't sync: the pull can't know them.
        for id in old {
            let account = s.get_folder(id).ok().map(|f| f.account_id);
            if account.is_some_and(|a| !synced_accounts.contains(&a)) && !ids.contains(&id) {
                ids.push(id);
            }
        }
    }
    if local.is_some() || !ids.is_empty() {
        s.set_setting(FAVOURITES, &serde_json::to_string(&ids)?)?;
    }
    set_json_or_delete(s, FAVOURITES_PENDING, &pending)
}

fn folder_for(s: &Store, r: &FavouriteRef, view: &LocalView) -> Result<Option<i64>> {
    let Some(account_id) = view.mail_ids.get(&r.account) else { return Ok(None) };
    Ok(s.folder_by_path(*account_id, &r.path)?.map(|f| f.id))
}

/// Applies a Nextcloud account's pulled hidden collections: each collection here is shown or
/// hidden to match; hrefs not discovered here yet wait under [`DAV_HIDDEN_PREFIX`].
pub fn apply_dav_hidden(s: &Store, item_id: &str, dav_account_id: i64, hidden: &[String]) -> Result<()> {
    let local = s.collection_visibility(dav_account_id)?;
    for (id, href, visible) in &local {
        let want = !hidden.contains(href);
        if *visible != want {
            s.set_collection_visible(*id, want)?;
        }
    }
    let pending: Vec<&String> = hidden.iter().filter(|h| !local.iter().any(|(_, href, _)| href == *h)).collect();
    set_json_or_delete(s, &format!("{DAV_HIDDEN_PREFIX}{item_id}"), &pending)
}

/// Tries the pulled favourites and hidden collections that were waiting for folders or
/// collections this machine didn't have. Returns whether anything changed.
pub fn settle_pending(s: &Store, view: &LocalView) -> Result<bool> {
    let mut changed = false;
    let pending: Vec<FavouriteRef> = json_list(s.get_setting(FAVOURITES_PENDING)?);
    if !pending.is_empty() {
        let mut ids: Vec<i64> = json_list(s.get_setting(FAVOURITES)?);
        let mut still = Vec::new();
        for r in pending {
            match folder_for(s, &r, view)? {
                Some(id) => {
                    if !ids.contains(&id) {
                        ids.push(id);
                    }
                    changed = true;
                }
                None => still.push(r),
            }
        }
        if changed {
            s.set_setting(FAVOURITES, &serde_json::to_string(&ids)?)?;
            set_json_or_delete(s, FAVOURITES_PENDING, &still)?;
        }
    }
    for (item_id, dav_id) in &view.dav_ids {
        let pending = dav_hidden_pending(s, item_id)?;
        if pending.is_empty() {
            continue;
        }
        let local = s.collection_visibility(*dav_id)?;
        let mut still = Vec::new();
        for href in pending {
            match local.iter().find(|(_, h, _)| *h == href) {
                Some((id, _, visible)) => {
                    if *visible {
                        s.set_collection_visible(*id, false)?;
                    }
                    changed = true;
                }
                None => still.push(href),
            }
        }
        set_json_or_delete(s, &format!("{DAV_HIDDEN_PREFIX}{item_id}"), &still)?;
    }
    Ok(changed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn machine_local_keys() {
        for key in [
            "layout.listWidth",
            "folderPane.collapsed",
            "android.backgroundCheck",
            "updates.channel",
            "sync.enabled",
            "mail.lastFolder",
            "calendar.lastCollection",
            "move.recent",
            "ribbon.hidden",
            "secrets.scope",
            "tasks.hiddenLists",
            "tasks.defaultList",
            "reminders.lastChecked",
            "identity.accountAliases.3",
        ] {
            assert!(is_machine_local(key), "{key}");
        }
        for key in ["view.density", "favourites", "ribbon.mode", "identity.aliases", "images.trustedSenders", "markReadDelay"] {
            assert!(!is_machine_local(key), "{key}");
        }
    }

    /// An older device sends signatures without `design` and must still be read; a custom
    /// signature's payload is unchanged, so its digest doesn't change and nothing re-pushes.
    #[test]
    fn signature_design_is_optional_on_the_wire() {
        let old = r#"{"kind":"signature","syncId":"s1","name":"Work","bodyHtml":"<p>Alex</p>","account":null,"defaultNew":true,"defaultReply":false}"#;
        match serde_json::from_str::<Payload>(old).unwrap() {
            Payload::Signature { design, .. } => assert_eq!(design, None),
            other => panic!("{other:?}"),
        }
        let custom = Payload::Signature {
            sync_id: "s1".into(),
            name: "Work".into(),
            body_html: "<p>Alex</p>".into(),
            account: None,
            default_new: true,
            default_reply: false,
            design: None,
        };
        assert!(!serde_json::to_string(&custom).unwrap().contains("design"));
        let designed = Payload::Signature {
            sync_id: "s1".into(),
            name: "Work".into(),
            body_html: "<p>Alex</p>".into(),
            account: None,
            default_new: true,
            default_reply: false,
            design: Some("{\"v\":1}".into()),
        };
        assert_eq!(serde_json::to_value(&designed).unwrap()["design"], "{\"v\":1}");
    }

    #[test]
    fn payloads_are_tagged_and_hide_passwords_in_debug() {
        let p = Payload::DavAccount {
            name: "Cloud".into(),
            server_url: "https://cloud.example.com/".into(),
            username: "alex".into(),
            accept_invalid_certs: false,
            password: SecretText("app-password-1".into()),
            hidden_collections: vec![],
        };
        let json = serde_json::to_value(&p).unwrap();
        assert_eq!(json["kind"], "davAccount");
        assert_eq!(json["serverUrl"], "https://cloud.example.com/");
        assert!(!format!("{p:?}").contains("app-password-1"));
        assert_eq!(p.natural_key().unwrap(), "dav:https://cloud.example.com|alex");
        let keys = super::super::crypto::app_keys(&[7u8; 32], APP);
        let d = digest(&keys, &p);
        assert!(d.starts_with("dav:"));
        let other = super::super::crypto::app_keys(&[8u8; 32], APP);
        assert_ne!(d, digest(&other, &p), "keyed by the space");
        let env = Envelope { v: VERSION, modified: 5, machine: "m".into(), deleted: true, data: None };
        assert_eq!(env.digest(&keys), DELETED);
        let back: Envelope = serde_json::from_str(&serde_json::to_string(&env).unwrap()).unwrap();
        assert!(back.payload().is_none());
    }
}
