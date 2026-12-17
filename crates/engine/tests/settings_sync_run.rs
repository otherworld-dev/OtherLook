//! One settings-sync pass, end to end: two throwaway "machines" (each an engine on its own
//! database with in-memory secrets) sharing one in-memory fake sync server. Every name, address
//! and server here is fictional.

use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use otherlook_engine::settings_sync::api::{
    Change, ChangePassphrase, ChangeRecovery, CreateSpace, DeviceInfo, Page, PushResult, Recover, RecoverStart,
    Recovered, Session, SignIn, SpaceState, Status, SyncApi, SyncError,
};
use otherlook_engine::settings_sync::crypto::{app_keys, Kdf};
use otherlook_engine::settings_sync::fake::FakeSyncServer;
use otherlook_engine::settings_sync::items::{mail_natural_key, APP};
use otherlook_engine::settings_sync::run::{run_once, SyncReport};
use otherlook_engine::settings_sync::space::SyncSpace;
use otherlook_engine::settings_sync::RemoveScope;
use otherlook_engine::store::settings_sync::KIND_MAIL;
use otherlook_engine::{
    AccountInput, Address, AuthMethod, Draft, Engine, MemorySecrets, OAuthProvider, SecretStore, Security,
    Rule, RuleAction, SettingsSyncStatus, Signature, SmtpAuth, Store, Template,
};

const EMAIL: &str = "alex@example.com";
const PASS: &str = "correct horse battery";
const LICENCE: &str = "owr_test_AAAAAAAAAAAAAAAA";

struct Machine {
    engine: Engine,
    secrets: Arc<dyn SecretStore>,
    now: Arc<AtomicI64>,
    _dir: tempfile::TempDir,
}

impl Machine {
    fn new() -> Machine {
        Machine::with_secrets(Arc::new(MemorySecrets::new()))
    }

    fn with_secrets(secrets: Arc<dyn SecretStore>) -> Machine {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::new(&dir.path().join("otherlook.db"), secrets.clone()).unwrap();
        let now = Arc::new(AtomicI64::new(1_000));
        let clock = now.clone();
        engine.set_clock(Arc::new(move || clock.load(Ordering::SeqCst)));
        Machine { engine, secrets, now, _dir: dir }
    }

    /// Sets this machine's clock (Unix seconds).
    fn at(&self, secs: i64) {
        self.now.store(secs, Ordering::SeqCst);
    }

    fn s<T>(&self, f: impl FnOnce(&Store) -> T) -> T {
        let store = self.engine.store();
        let guard = store.lock().unwrap();
        f(&guard)
    }

    fn add_account(&self, input: AccountInput, password: &str, ticked: bool) -> i64 {
        let id = self.s(|s| s.insert_account(&input).unwrap().id);
        self.secrets.set(id, password).unwrap();
        if ticked {
            // Straight to the store: a test account is new, so there's nothing to re-pull.
            self.s(|s| s.set_sync_account(KIND_MAIL, id, true).unwrap());
        }
        id
    }

    fn accounts(&self) -> Vec<otherlook_engine::Account> {
        self.s(|s| s.list_accounts().unwrap())
    }

    fn setting(&self, key: &str) -> Option<String> {
        self.s(|s| s.get_setting(key).unwrap())
    }

    async fn create(&self, api: &dyn SyncApi) {
        SyncSpace::create(api, &self.engine.store(), &self.secrets, EMAIL, PASS, "Alex laptop", LICENCE).await.unwrap();
    }

    async fn sign_in(&self, api: &dyn SyncApi) {
        SyncSpace::sign_in(api, &self.engine.store(), &self.secrets, EMAIL, PASS, "Alex desktop").await.unwrap();
    }

    async fn run(&self, api: &dyn SyncApi) -> SyncReport {
        run_once(&self.engine, api).await.unwrap()
    }

    fn item_id(&self, natural_key: &str) -> String {
        let loaded = SyncSpace::loaded(&self.engine.store(), &self.secrets).unwrap().unwrap();
        app_keys(&loaded.space_key, APP).item_id(natural_key)
    }

    fn token(&self) -> String {
        SyncSpace::loaded(&self.engine.store(), &self.secrets).unwrap().unwrap().token
    }
}

fn server() -> FakeSyncServer {
    let server = FakeSyncServer::new();
    server.add_licence(LICENCE, 3);
    server
}

fn alex(color: Option<&str>) -> AccountInput {
    AccountInput {
        name: "Alex Example".into(),
        email: "alex@example.com".into(),
        display_name: "Alex Example".into(),
        username: "alex@example.com".into(),
        imap_host: "imap.example.com".into(),
        imap_port: 993,
        imap_security: Security::Tls,
        smtp_host: "smtp.example.com".into(),
        smtp_port: 465,
        smtp_security: Security::Tls,
        smtp_auth: SmtpAuth::SameAsIncoming,
        smtp_username: String::new(),
        accept_invalid_certs: false,
        color: color.map(Into::into),
    }
}

fn sam() -> AccountInput {
    AccountInput {
        name: "Sam Sample".into(),
        email: "sam@example.org".into(),
        display_name: "Sam Sample".into(),
        username: "sam".into(),
        imap_host: "mail.example.org".into(),
        smtp_host: "mail.example.org".into(),
        ..alex(None)
    }
}

fn signature(name: &str, body: &str, account_id: Option<i64>) -> Signature {
    Signature {
        id: None,
        name: name.into(),
        body_html: body.into(),
        account_id,
        default_new: true,
        default_reply: false,
        sync_id: None,
        design_json: None,
    }
}

/// Two machines in one space: A made it, B signed in. Neither has run yet.
async fn pair(api: &FakeSyncServer) -> (Machine, Machine) {
    let (a, b) = (Machine::new(), Machine::new());
    a.create(api).await;
    b.sign_in(api).await;
    (a, b)
}

#[tokio::test]
async fn a_signature_design_reaches_the_other_machine() {
    let api = server();
    let (a, b) = pair(&api).await;
    let design = Some(r#"{"v":1,"layout":"accentBar","name":"Alex Example"}"#.to_string());
    a.s(|s| s.save_signature(&Signature { design_json: design.clone(), ..signature("Work", "<p>Alex Example</p>", None) }).unwrap());
    a.run(&api).await;
    b.run(&api).await;
    let sigs = b.s(|s| s.list_signatures().unwrap());
    assert_eq!(sigs.len(), 1);
    assert_eq!(sigs[0].design_json, design);
    assert_eq!(sigs[0].body_html, "<p>Alex Example</p>");
}

#[tokio::test]
async fn a_ticked_account_its_signature_and_settings_reach_the_other_machine() {
    let api = server();
    let a = Machine::new();
    let a_acc = a.add_account(alex(Some("#336699")), "pw-alex-1", true);
    a.s(|s| {
        s.save_signature(&signature("Work", "<p>Alex</p>", Some(a_acc))).unwrap();
        s.set_setting("view.density", "compact").unwrap();
        s.set_setting("layout.listWidth", "300").unwrap();
        let _other = s.upsert_folder(a_acc, "Archive", "Archive", Some("/"), None).unwrap();
        let inbox = s.upsert_folder(a_acc, "INBOX", "Inbox", Some("/"), None).unwrap();
        let projects = s.upsert_folder(a_acc, "INBOX/Projects", "Projects", Some("/"), None).unwrap();
        s.set_setting("favourites", &format!("[{projects},{inbox}]")).unwrap();
    });
    a.create(&api).await;
    let report = a.run(&api).await;
    assert!(matches!(report.status, SettingsSyncStatus::Synced { .. }), "{:?}", report.status);
    assert!(report.pushed >= 4, "account, signature, two settings: {report:?}");

    let b = Machine::new();
    let b_scope = b.setting("secrets.scope");
    b.sign_in(&api).await;
    let report = b.run(&api).await;
    assert!(report.pulled >= 4, "{report:?}");

    let accounts = b.accounts();
    assert_eq!(accounts.len(), 1);
    let b_acc = &accounts[0];
    assert_eq!(b_acc.email, "alex@example.com");
    assert_eq!(b_acc.color.as_deref(), Some("#336699"));
    assert_eq!(b.secrets.get(b_acc.id).unwrap(), "pw-alex-1");
    let sigs = b.s(|s| s.list_signatures().unwrap());
    assert_eq!(sigs.len(), 1);
    assert_eq!(sigs[0].account_id, Some(b_acc.id));
    assert_eq!(sigs[0].body_html, "<p>Alex</p>");
    assert_eq!(b.setting("view.density").as_deref(), Some("compact"));
    assert_eq!(b.setting("layout.listWidth"), None);
    assert_eq!(b.setting("secrets.scope"), b_scope, "the keychain scope is never synced");
    let synced: Vec<(i64, bool)> = b.s(|s| s.sync_accounts(KIND_MAIL).unwrap());
    assert_eq!(synced, vec![(b_acc.id, true)], "an account added by a pull is ticked");

    // B has no folders yet, so the favourites wait. Once its folders exist (with ids that
    // differ from A's), the next pass fills them in.
    let (b_projects, b_inbox) = b.s(|s| {
        s.upsert_folder(b_acc.id, "Drafts", "Drafts", Some("/"), None).unwrap();
        let p = s.upsert_folder(b_acc.id, "INBOX/Projects", "Projects", Some("/"), None).unwrap();
        let i = s.upsert_folder(b_acc.id, "INBOX", "Inbox", Some("/"), None).unwrap();
        (p, i)
    });
    let stored_before = api.raw_items(APP);
    b.run(&api).await;
    assert_eq!(b.setting("favourites"), Some(format!("[{b_projects},{b_inbox}]")));
    assert_eq!(api.raw_items(APP), stored_before, "nothing new to push");

    // A runs again: nothing comes back changed.
    let a_favs = a.setting("favourites");
    a.run(&api).await;
    assert_eq!(a.setting("favourites"), a_favs);
    assert_eq!(a.accounts().len(), 1);
}

#[tokio::test]
async fn an_unticked_account_never_reaches_the_server() {
    let api = server();
    let a = Machine::new();
    let acc = a.add_account(alex(None), "pw-alex-1", false);
    a.engine.set_account_synced(KIND_MAIL, acc, false).await.unwrap();
    a.create(&api).await;
    a.run(&api).await;
    let account = a.accounts().remove(0);
    let id = a.item_id(&mail_natural_key(&account));
    assert!(api.raw_items(APP).iter().all(|i| i.id != id));

    // A local edit changes nothing.
    a.secrets.set(acc, "pw-alex-2").unwrap();
    a.run(&api).await;
    assert!(api.raw_items(APP).iter().all(|i| i.id != id));

    // Neither does an account with no choice made.
    let other = a.add_account(sam(), "pw-sam", false);
    a.run(&api).await;
    let sam_account = a.s(|s| s.get_account(other).unwrap());
    let sam_id = a.item_id(&mail_natural_key(&sam_account));
    assert!(api.raw_items(APP).iter().all(|i| i.id != sam_id && i.id != id));
}

#[tokio::test]
async fn the_same_account_set_up_on_both_machines_matches_and_then_the_later_edit_wins() {
    let api = server();
    let (a, b) = pair(&api).await;
    a.at(2_000);
    let a_alex = a.add_account(alex(Some("#aa0000")), "pw-alex-1", true);
    b.at(3_000);
    let b_alex = b.add_account(alex(Some("#00bb00")), "pw-alex-1", true);

    // B meets the space's copy first time round: the space's wins, and B's matches it.
    a.run(&api).await;
    b.run(&api).await;
    for m in [&a, &b] {
        let accounts = m.accounts();
        assert_eq!(accounts.len(), 1);
        assert_eq!(accounts[0].color.as_deref(), Some("#aa0000"));
    }

    // From then on the later edit wins.
    a.at(5_000);
    a.s(|s| s.update_account_from_sync(a_alex, &alex(Some("#cc0000")), 0, &AuthMethod::Password).unwrap());
    b.at(6_000);
    b.s(|s| s.update_account_from_sync(b_alex, &alex(Some("#00dd00")), 0, &AuthMethod::Password).unwrap());
    a.run(&api).await;
    b.run(&api).await;
    a.run(&api).await;
    for m in [&a, &b] {
        let accounts = m.accounts();
        assert_eq!(accounts.len(), 1);
        assert_eq!(accounts[0].color.as_deref(), Some("#00dd00"));
    }
}

#[tokio::test]
async fn a_signature_edited_on_both_machines_ends_with_the_later_edit_on_both() {
    let api = server();
    let (a, b) = pair(&api).await;
    a.s(|s| s.save_signature(&signature("Plain", "<p>v1</p>", None)).unwrap());
    a.run(&api).await;
    b.run(&api).await;
    let a_sig = a.s(|s| s.list_signatures().unwrap().remove(0));
    let b_sig = b.s(|s| s.list_signatures().unwrap().remove(0));
    assert_eq!(a_sig.sync_id, b_sig.sync_id);

    // B edits later than A, but runs first.
    a.at(5_000);
    a.s(|s| s.save_signature(&Signature { body_html: "<p>from A</p>".into(), ..a_sig.clone() }).unwrap());
    b.at(6_000);
    b.s(|s| s.save_signature(&Signature { body_html: "<p>from B</p>".into(), ..b_sig.clone() }).unwrap());
    for _ in 0..2 {
        b.run(&api).await;
        a.run(&api).await;
    }
    for m in [&a, &b] {
        let sigs = m.s(|s| s.list_signatures().unwrap());
        assert_eq!(sigs.len(), 1);
        assert_eq!(sigs[0].body_html, "<p>from B</p>");
    }

    // And when A's edit is the later one, A's wins.
    b.at(7_000);
    b.s(|s| s.save_signature(&Signature { body_html: "<p>B again</p>".into(), ..b_sig.clone() }).unwrap());
    a.at(8_000);
    a.s(|s| s.save_signature(&Signature { body_html: "<p>A again</p>".into(), ..a_sig.clone() }).unwrap());
    for _ in 0..2 {
        b.run(&api).await;
        a.run(&api).await;
    }
    for m in [&a, &b] {
        assert_eq!(m.s(|s| s.list_signatures().unwrap()[0].body_html.clone()), "<p>A again</p>");
    }
}

/// A server whose pulls see nothing new while `stale` is set, so a push lands on a newer
/// item: the push conflict path. Pulls are counted, and wait at `gate` (open unless made
/// with [`StalePulls::gated`]).
struct StalePulls {
    inner: FakeSyncServer,
    stale: Mutex<bool>,
    pulls: std::sync::atomic::AtomicUsize,
    gate: tokio::sync::Semaphore,
}

impl StalePulls {
    fn new(inner: &FakeSyncServer, stale: bool) -> StalePulls {
        StalePulls {
            inner: inner.clone(),
            stale: Mutex::new(stale),
            pulls: Default::default(),
            gate: tokio::sync::Semaphore::new(tokio::sync::Semaphore::MAX_PERMITS),
        }
    }

    /// Pulls wait until `gate.add_permits` is called.
    fn gated(inner: &FakeSyncServer) -> StalePulls {
        StalePulls { gate: tokio::sync::Semaphore::new(0), ..StalePulls::new(inner, false) }
    }
}

#[async_trait::async_trait]
impl SyncApi for StalePulls {
    async fn prelogin(&self, h: &str) -> Result<Kdf, SyncError> {
        self.inner.prelogin(h).await
    }
    async fn create_space(&self, r: &CreateSpace) -> Result<Session, SyncError> {
        self.inner.create_space(r).await
    }
    async fn sign_in(&self, h: &str, k: &[u8], l: &str) -> Result<SignIn, SyncError> {
        self.inner.sign_in(h, k, l).await
    }
    async fn devices(&self, t: &str) -> Result<Vec<DeviceInfo>, SyncError> {
        self.inner.devices(t).await
    }
    async fn revoke_device(&self, t: &str, id: &str) -> Result<(), SyncError> {
        self.inner.revoke_device(t, id).await
    }
    async fn recover_start(&self, h: &str, k: &[u8]) -> Result<RecoverStart, SyncError> {
        self.inner.recover_start(h, k).await
    }
    async fn recover(&self, r: &Recover) -> Result<Recovered, SyncError> {
        self.inner.recover(r).await
    }
    async fn change_passphrase(&self, t: &str, r: &ChangePassphrase) -> Result<(), SyncError> {
        self.inner.change_passphrase(t, r).await
    }
    async fn change_recovery(&self, t: &str, r: &ChangeRecovery) -> Result<(), SyncError> {
        self.inner.change_recovery(t, r).await
    }
    async fn link_licence(&self, t: &str, k: &str) -> Result<Status, SyncError> {
        self.inner.link_licence(t, k).await
    }
    async fn unlink_licence(&self, t: &str) -> Result<(), SyncError> {
        self.inner.unlink_licence(t).await
    }
    async fn status(&self, t: &str) -> Result<Status, SyncError> {
        self.inner.status(t).await
    }
    async fn pull(&self, t: &str, app: &str, since: i64, limit: u32) -> Result<Page, SyncError> {
        self.pulls.fetch_add(1, Ordering::SeqCst);
        drop(self.gate.acquire().await.unwrap());
        if *self.stale.lock().unwrap() {
            return Ok(Page { items: vec![], max_seq: since, more: false });
        }
        self.inner.pull(t, app, since, limit).await
    }
    async fn push(&self, t: &str, app: &str, changes: Vec<Change>) -> Result<PushResult, SyncError> {
        self.inner.push(t, app, changes).await
    }
    async fn delete_space(&self, t: &str) -> Result<(), SyncError> {
        self.inner.delete_space(t).await
    }
}

#[tokio::test]
async fn a_push_conflict_is_settled_by_the_newer_edit() {
    let api = server();
    let (a, b) = pair(&api).await;
    a.s(|s| s.save_signature(&signature("Plain", "<p>v1</p>", None)).unwrap());
    a.run(&api).await;
    b.run(&api).await;
    let a_sig = a.s(|s| s.list_signatures().unwrap().remove(0));
    let b_sig = b.s(|s| s.list_signatures().unwrap().remove(0));

    a.at(5_000);
    a.s(|s| s.save_signature(&Signature { body_html: "<p>A, older</p>".into(), ..a_sig.clone() }).unwrap());
    a.run(&api).await;
    // B's newer edit is pushed without B having seen A's: a conflict, which B wins.
    b.at(6_000);
    b.s(|s| s.save_signature(&Signature { body_html: "<p>B, newer</p>".into(), ..b_sig.clone() }).unwrap());
    let stale = StalePulls::new(&api, true);
    let report = b.run(&stale).await;
    assert_eq!(report.conflicts, 1, "{report:?}");
    assert_eq!(report.pushed, 1, "the retry went through: {report:?}");
    a.run(&api).await;
    assert_eq!(a.s(|s| s.list_signatures().unwrap()[0].body_html.clone()), "<p>B, newer</p>");

    // Now B pushes an older edit without seeing A's newer one: A's stays.
    a.at(9_000);
    a.s(|s| s.save_signature(&Signature { body_html: "<p>A, newest</p>".into(), ..a_sig.clone() }).unwrap());
    a.run(&api).await;
    b.at(8_000);
    b.s(|s| s.save_signature(&Signature { body_html: "<p>B, stale</p>".into(), ..b_sig.clone() }).unwrap());
    let report = b.run(&stale).await;
    assert_eq!(report.conflicts, 1, "{report:?}");
    assert_eq!(b.s(|s| s.list_signatures().unwrap()[0].body_html.clone()), "<p>A, newest</p>");
    *stale.stale.lock().unwrap() = false;
    b.run(&api).await;
    a.run(&api).await;
    for m in [&a, &b] {
        assert_eq!(m.s(|s| s.list_signatures().unwrap()[0].body_html.clone()), "<p>A, newest</p>");
    }
}

#[tokio::test]
async fn removing_everywhere_reaches_the_other_machine_and_this_computer_only_does_not() {
    let api = server();
    let (a, b) = pair(&api).await;
    let a_alex = a.add_account(alex(None), "pw-alex-1", true);
    let a_sam = a.add_account(sam(), "pw-sam", true);
    a.run(&api).await;
    b.run(&api).await;
    assert_eq!(b.accounts().len(), 2);

    a.engine.remove_account_synced(a_alex, RemoveScope::Everywhere).await.unwrap();
    assert_eq!(a.accounts().len(), 1);
    a.run(&api).await;
    let report = b.run(&api).await;
    let left: Vec<String> = b.accounts().into_iter().map(|x| x.email).collect();
    assert_eq!(left, vec!["sam@example.org".to_string()]);
    assert_eq!(report.removed_accounts.len(), 1, "{report:?}");

    // This computer only: B drops Sam, A keeps it, and A's later changes don't bring it back.
    let b_sam = b.accounts()[0].id;
    b.engine.remove_account_synced(b_sam, RemoveScope::ThisComputer).await.unwrap();
    b.run(&api).await;
    a.secrets.set(a_sam, "pw-sam-2").unwrap();
    a.run(&api).await;
    b.run(&api).await;
    assert!(b.accounts().is_empty());
    assert_eq!(b.engine.exclusions().unwrap().len(), 1);
    a.run(&api).await;
    assert_eq!(a.accounts().len(), 1);
    assert_eq!(a.accounts()[0].email, "sam@example.org");

    // Clearing the exclusion brings it back, with the newer password.
    let (item, _) = b.engine.exclusions().unwrap().remove(0);
    b.engine.clear_exclusion(&item).await.unwrap();
    b.run(&api).await;
    let back = b.accounts();
    assert_eq!(back.len(), 1);
    assert_eq!(b.secrets.get(back[0].id).unwrap(), "pw-sam-2");
}

#[tokio::test]
async fn removing_everywhere_while_offline_waits_for_the_next_pass() {
    let api = server();
    let (a, b) = pair(&api).await;
    let a_alex = a.add_account(alex(None), "pw-alex-1", true);
    a.run(&api).await;
    b.run(&api).await;
    api.set_offline(true);
    a.engine.remove_account_synced(a_alex, RemoveScope::Everywhere).await.unwrap();
    let report = a.run(&api).await;
    assert!(matches!(report.status, SettingsSyncStatus::Offline { .. }), "{:?}", report.status);
    api.set_offline(false);
    a.run(&api).await;
    b.run(&api).await;
    assert!(b.accounts().is_empty());
}

#[tokio::test]
async fn a_removal_arriving_while_mail_waits_in_the_outbox_keeps_the_account() {
    let api = server();
    let (a, b) = pair(&api).await;
    let a_alex = a.add_account(alex(None), "pw-alex-1", true);
    a.run(&api).await;
    b.run(&api).await;
    let b_alex = b.accounts()[0].id;
    let draft = Draft {
        account_id: b_alex,
        to: vec![Address { name: Some("Sam Sample".into()), email: "sam@example.org".into() }],
        cc: vec![],
        bcc: vec![],
        subject: "Sample message".into(),
        body_html: "<p>Sample</p>".into(),
        body_text: "Sample".into(),
        in_reply_to: None,
        references: vec![],
        attachments: vec![],
        forwarded_attachments: vec![],
        draft_message_id: None,
    };
    b.engine.schedule_send(draft, 4_000_000_000).await.unwrap();

    a.engine.remove_account_synced(a_alex, RemoveScope::Everywhere).await.unwrap();
    a.run(&api).await;
    let report = b.run(&api).await;
    assert_eq!(b.accounts().len(), 1, "kept: it has unsent mail");
    assert_eq!(report.kept_accounts.len(), 1, "{report:?}");
    assert!(report.removed_accounts.is_empty());
    let id = b.item_id(&mail_natural_key(&b.accounts()[0]));
    assert!(b.engine.exclusions().unwrap().iter().any(|(i, _)| *i == id));
    // And it stays: the next pass neither pushes it back up nor removes it.
    b.run(&api).await;
    assert_eq!(b.accounts().len(), 1);
    a.run(&api).await;
    assert!(a.accounts().is_empty());
}

#[tokio::test]
async fn an_oauth_account_arrives_without_a_secret_and_needs_sign_in() {
    let api = server();
    let (a, b) = pair(&api).await;
    let input = AccountInput { imap_host: "imap.example.net".into(), smtp_host: "smtp.example.net".into(), ..alex(None) };
    let id = a.s(|s| {
        let acc = s.insert_account(&input).unwrap();
        s.set_account_auth(
            acc.id,
            &AuthMethod::OAuth2 {
                provider: OAuthProvider::Microsoft,
                client_id: "test-client-id".into(),
                tenant: None,
                scopes: vec!["offline_access".into()],
            },
        )
        .unwrap();
        acc.id
    });
    a.secrets.set_oauth(id, "refresh-token-a").unwrap();
    a.engine.set_account_synced(KIND_MAIL, id, true).await.unwrap();
    a.run(&api).await;
    let report = b.run(&api).await;
    let accounts = b.accounts();
    assert_eq!(accounts.len(), 1);
    let b_id = accounts[0].id;
    assert!(matches!(accounts[0].auth, AuthMethod::OAuth2 { .. }));
    assert_eq!(report.needs_sign_in, vec![b_id]);
    assert!(b.secrets.get(b_id).is_err());
    assert!(b.secrets.get_oauth(b_id).is_err(), "tokens are never synced");
}

#[tokio::test]
async fn a_lapsed_space_still_pulls_and_keeps_local_changes_until_it_is_active() {
    let api = server();
    let (a, b) = pair(&api).await;
    a.s(|s| s.set_setting("view.theme", "dark").unwrap());
    a.run(&api).await;
    api.set_state(SpaceState::Lapsed);
    let report = b.run(&api).await;
    assert!(matches!(report.status, SettingsSyncStatus::Synced { .. }), "nothing to push yet: {:?}", report.status);
    assert_eq!(b.setting("view.theme").as_deref(), Some("dark"), "pulls still apply");

    b.s(|s| s.set_setting("view.density", "roomy").unwrap());
    let before = api.raw_items(APP);
    let report = b.run(&api).await;
    assert!(matches!(report.status, SettingsSyncStatus::ReadOnly { .. }), "{:?}", report.status);
    assert_eq!(report.pushed, 0);
    assert_eq!(api.raw_items(APP), before);

    api.set_state(SpaceState::Active);
    let report = b.run(&api).await;
    assert!(matches!(report.status, SettingsSyncStatus::Synced { .. }));
    assert_eq!(report.pushed, 1);
    a.run(&api).await;
    assert_eq!(a.setting("view.density").as_deref(), Some("roomy"));
}

#[tokio::test]
async fn a_revoked_session_asks_to_sign_in_again_and_keeps_the_key() {
    let api = server();
    let (a, b) = pair(&api).await;
    let devices = api.devices(&a.token()).await.unwrap();
    let b_session = devices.iter().find(|d| !d.current).unwrap().id.clone();
    api.revoke_device(&a.token(), &b_session).await.unwrap();
    b.s(|s| s.set_setting("view.theme", "dark").unwrap());
    let report = b.run(&api).await;
    assert!(matches!(report.status, SettingsSyncStatus::SignInAgain), "{:?}", report.status);
    assert!(b.secrets.get_named("sync-session").is_err());
    assert!(b.secrets.get_named("sync-space-key").is_ok());
}

#[tokio::test]
async fn nothing_happens_when_sync_is_off() {
    let api = server();
    let a = Machine::new();
    a.add_account(alex(None), "pw-alex-1", true);
    let report = a.run(&api).await;
    assert!(matches!(report.status, SettingsSyncStatus::Off));
    assert_eq!((report.pulled, report.pushed), (0, 0));
    a.create(&api).await;
    a.s(|s| s.set_setting("sync.enabled", "0").unwrap());
    let report = a.run(&api).await;
    assert!(matches!(report.status, SettingsSyncStatus::Off));
    assert!(api.raw_items(APP).is_empty());
}

#[tokio::test]
async fn templates_rules_and_deleted_settings_follow() {
    let api = server();
    let (a, b) = pair(&api).await;
    let a_alex = a.add_account(alex(None), "pw-alex-1", true);
    a.s(|s| {
        s.save_template(&Template { id: None, name: "Thanks".into(), subject: "Thanks".into(), body_html: "<p>Thanks</p>".into(), sync_id: None })
            .unwrap();
        s.add_rule(&Rule { id: None, account_id: a_alex, from_email: "noise@example.net".into(), action: RuleAction::Delete, sync_id: None })
            .unwrap();
        s.set_setting("view.theme", "dark").unwrap();
    });
    a.run(&api).await;
    b.run(&api).await;
    let b_alex = b.accounts()[0].id;
    let templates = b.s(|s| s.list_templates().unwrap());
    assert_eq!(templates.len(), 1);
    assert_eq!(templates[0].body_html, "<p>Thanks</p>");
    let rules = b.s(|s| s.rules_for(b_alex).unwrap());
    assert_eq!(rules.len(), 1);
    assert_eq!(rules[0].from_email, "noise@example.net");
    assert_eq!(b.setting("view.theme").as_deref(), Some("dark"));

    // Deleting each on B deletes it on A.
    b.s(|s| {
        s.delete_template(templates[0].id.unwrap()).unwrap();
        s.delete_rule(rules[0].id.unwrap()).unwrap();
        s.delete_setting("view.theme").unwrap();
    });
    b.run(&api).await;
    a.run(&api).await;
    assert!(a.s(|s| s.list_templates().unwrap()).is_empty());
    assert!(a.s(|s| s.rules_for(a_alex).unwrap()).is_empty());
    assert_eq!(a.setting("view.theme"), None);
    assert_eq!(a.accounts().len(), 1, "the account stays");
}

#[tokio::test]
async fn an_unticked_account_ignores_changes_from_elsewhere_until_ticked_again() {
    let api = server();
    let (a, b) = pair(&api).await;
    let a_alex = a.add_account(alex(Some("#111111")), "pw-alex-1", true);
    a.run(&api).await;
    b.run(&api).await;
    let b_alex = b.accounts()[0].id;
    b.engine.set_account_synced(KIND_MAIL, b_alex, false).await.unwrap();

    a.secrets.set(a_alex, "pw-alex-2").unwrap();
    a.run(&api).await;
    b.run(&api).await;
    assert_eq!(b.secrets.get(b_alex).unwrap(), "pw-alex-1", "ignored while unticked");
    assert_eq!(b.accounts().len(), 1);

    b.engine.set_account_synced(KIND_MAIL, b_alex, true).await.unwrap();
    b.run(&api).await;
    assert_eq!(b.secrets.get(b_alex).unwrap(), "pw-alex-2", "caught up once ticked");
}

/// Secrets that can be made to fail reads or writes of incoming passwords, as a locked or
/// broken keychain would.
#[derive(Default)]
struct FlakySecrets {
    inner: MemorySecrets,
    fail_get: AtomicBool,
    fail_set: AtomicBool,
    fail_set_smtp: AtomicBool,
    /// Once set, every read of an account's password is counted, and so is every one made
    /// while this store is locked (a slow keychain would then hold up the whole app).
    watch: OnceLock<Arc<Mutex<Store>>>,
    reads: AtomicUsize,
    reads_under_lock: AtomicUsize,
}

impl FlakySecrets {
    fn refuse() -> otherlook_engine::Error {
        otherlook_engine::Error::Secret("the keychain is locked".into())
    }

    fn note_read(&self) {
        if let Some(store) = self.watch.get() {
            self.reads.fetch_add(1, Ordering::SeqCst);
            if store.try_lock().is_err() {
                self.reads_under_lock.fetch_add(1, Ordering::SeqCst);
            }
        }
    }
}

impl SecretStore for FlakySecrets {
    fn get(&self, id: i64) -> otherlook_engine::Result<String> {
        self.note_read();
        if self.fail_get.load(Ordering::SeqCst) {
            return Err(Self::refuse());
        }
        self.inner.get(id)
    }
    fn set(&self, id: i64, secret: &str) -> otherlook_engine::Result<()> {
        if self.fail_set.load(Ordering::SeqCst) {
            return Err(Self::refuse());
        }
        self.inner.set(id, secret)
    }
    fn delete(&self, id: i64) -> otherlook_engine::Result<()> {
        self.inner.delete(id)
    }
    fn get_dav(&self, id: i64) -> otherlook_engine::Result<String> {
        self.note_read();
        self.inner.get_dav(id)
    }
    fn set_dav(&self, id: i64, secret: &str) -> otherlook_engine::Result<()> {
        self.inner.set_dav(id, secret)
    }
    fn delete_dav(&self, id: i64) -> otherlook_engine::Result<()> {
        self.inner.delete_dav(id)
    }
    fn get_oauth(&self, id: i64) -> otherlook_engine::Result<String> {
        self.inner.get_oauth(id)
    }
    fn set_oauth(&self, id: i64, token: &str) -> otherlook_engine::Result<()> {
        self.inner.set_oauth(id, token)
    }
    fn delete_oauth(&self, id: i64) -> otherlook_engine::Result<()> {
        self.inner.delete_oauth(id)
    }
    fn get_smtp(&self, id: i64) -> otherlook_engine::Result<String> {
        self.note_read();
        self.inner.get_smtp(id)
    }
    fn set_smtp(&self, id: i64, secret: &str) -> otherlook_engine::Result<()> {
        if self.fail_set_smtp.load(Ordering::SeqCst) {
            return Err(Self::refuse());
        }
        self.inner.set_smtp(id, secret)
    }
    fn delete_smtp(&self, id: i64) -> otherlook_engine::Result<()> {
        self.inner.delete_smtp(id)
    }
    fn get_named(&self, name: &str) -> otherlook_engine::Result<String> {
        self.inner.get_named(name)
    }
    fn set_named(&self, name: &str, secret: &str) -> otherlook_engine::Result<()> {
        self.inner.set_named(name, secret)
    }
    fn delete_named(&self, name: &str) -> otherlook_engine::Result<()> {
        self.inner.delete_named(name)
    }
}

/// A machine whose keychain can be made to fail.
fn flaky_machine() -> (Machine, Arc<FlakySecrets>) {
    let flaky = Arc::new(FlakySecrets::default());
    (Machine::with_secrets(flaky.clone()), flaky)
}

/// The stored blob of one item.
fn blob_of(api: &FakeSyncServer, id: &str) -> Option<Vec<u8>> {
    api.raw_items(APP).into_iter().find(|i| i.id == id).map(|i| i.blob)
}

#[tokio::test]
async fn an_old_removal_never_deletes_an_account_this_machine_had_not_synced() {
    let api = server();
    let a = Machine::new();
    a.create(&api).await;
    a.at(2_000);
    let a_alex = a.add_account(alex(None), "pw-alex-1", true);
    a.run(&api).await;
    a.engine.remove_account_synced(a_alex, RemoveScope::Everywhere).await.unwrap();
    a.run(&api).await;

    // B set Alex's account up by hand, without choosing to sync it, then signs in.
    let b = Machine::new();
    b.at(3_000);
    let b_alex = b.add_account(alex(None), "pw-alex-1", false);
    b.sign_in(&api).await;
    let report = b.run(&api).await;
    assert_eq!(b.accounts().len(), 1, "an unchosen account stays");
    assert!(report.removed_accounts.is_empty());

    // Ticked later, it stays too, and goes up to the space again.
    b.at(4_000);
    b.engine.set_account_synced(KIND_MAIL, b_alex, true).await.unwrap();
    b.run(&api).await;
    assert_eq!(b.accounts().len(), 1);
    a.run(&api).await;
    assert_eq!(a.accounts().len(), 1, "B chose to sync it again");

    // A third machine with the account ticked before its first pass keeps it as well.
    let c = Machine::new();
    a.engine.remove_account_synced(a.accounts()[0].id, RemoveScope::Everywhere).await.unwrap();
    a.at(5_000);
    a.run(&api).await;
    c.at(6_000);
    c.add_account(alex(None), "pw-alex-1", true);
    c.sign_in(&api).await;
    let report = c.run(&api).await;
    assert_eq!(c.accounts().len(), 1);
    assert!(report.removed_accounts.is_empty());
}

#[tokio::test]
async fn choices_made_while_the_session_has_ended_are_kept() {
    let api = server();
    let (a, b) = pair(&api).await;
    a.add_account(alex(None), "pw-alex-1", true);
    a.add_account(sam(), "pw-sam", true);
    a.run(&api).await;
    b.run(&api).await;
    let devices = api.devices(&a.token()).await.unwrap();
    let b_session = devices.iter().find(|d| !d.current).unwrap().id.clone();
    api.revoke_device(&a.token(), &b_session).await.unwrap();
    assert!(matches!(b.run(&api).await.status, SettingsSyncStatus::SignInAgain));

    let ids: Vec<(String, i64)> = b.accounts().into_iter().map(|x| (x.email, x.id)).collect();
    let id_of = |email: &str| ids.iter().find(|(e, _)| e == email).unwrap().1;
    b.engine.remove_account_synced(id_of("alex@example.com"), RemoveScope::ThisComputer).await.unwrap();
    b.engine.remove_account_synced(id_of("sam@example.org"), RemoveScope::Everywhere).await.unwrap();
    assert_eq!(b.engine.exclusions().unwrap().len(), 1, "this computer only, remembered");

    b.sign_in(&api).await;
    b.run(&api).await;
    a.run(&api).await;
    let left: Vec<String> = a.accounts().into_iter().map(|x| x.email).collect();
    assert_eq!(left, vec!["alex@example.com".to_string()], "Sam went everywhere, Alex only from B");
    assert!(b.accounts().is_empty());
}

#[tokio::test]
async fn a_value_reverted_after_keeping_a_local_change_is_still_pushed() {
    let api = server();
    let (a, b) = pair(&api).await;
    a.s(|s| s.set_setting("view.theme", "dark").unwrap());
    a.run(&api).await;
    b.run(&api).await;

    a.at(5_000);
    a.s(|s| s.set_setting("view.theme", "blue").unwrap());
    a.run(&api).await;
    api.set_state(SpaceState::Lapsed);
    b.at(6_000);
    b.s(|s| s.set_setting("view.theme", "light").unwrap());
    assert!(matches!(b.run(&api).await.status, SettingsSyncStatus::ReadOnly { .. }), "B's newer value is kept, not pushed");
    b.at(7_000);
    b.s(|s| s.set_setting("view.theme", "dark").unwrap());
    b.run(&api).await;

    api.set_state(SpaceState::Active);
    b.run(&api).await;
    a.run(&api).await;
    assert_eq!(a.setting("view.theme").as_deref(), Some("dark"));
    assert_eq!(b.setting("view.theme").as_deref(), Some("dark"));
}

#[tokio::test]
async fn two_passes_at_once_add_a_pulled_account_once() {
    let api = server();
    let (a, b) = pair(&api).await;
    a.add_account(alex(None), "pw-alex-1", true);
    a.run(&api).await;
    let gated = StalePulls::gated(&api);
    let open = async {
        for _ in 0..50 {
            tokio::task::yield_now().await;
        }
        let pulling = gated.pulls.load(Ordering::SeqCst);
        gated.gate.add_permits(1000);
        pulling
    };
    let (one, two, pulling) = tokio::join!(run_once(&b.engine, &gated), run_once(&b.engine, &gated), open);
    assert_eq!(pulling, 1, "the second pass waits for the first");
    one.unwrap();
    two.unwrap();
    assert_eq!(b.accounts().len(), 1);
}

#[tokio::test]
async fn an_account_whose_password_cannot_be_read_is_not_pushed_without_it() {
    let api = server();
    let (a, flaky) = flaky_machine();
    let b = Machine::new();
    a.create(&api).await;
    b.sign_in(&api).await;
    let a_alex = a.add_account(alex(None), "pw-alex-1", true);
    a.run(&api).await;
    b.run(&api).await;
    let id = a.item_id(&mail_natural_key(&a.accounts()[0]));
    let before = blob_of(&api, &id);

    a.secrets.set(a_alex, "pw-alex-2").unwrap();
    flaky.fail_get.store(true, Ordering::SeqCst);
    a.run(&api).await;
    assert_eq!(blob_of(&api, &id), before, "nothing pushed while the keychain can't be read");
    b.run(&api).await;
    assert_eq!(b.secrets.get(b.accounts()[0].id).unwrap(), "pw-alex-1");

    flaky.fail_get.store(false, Ordering::SeqCst);
    a.run(&api).await;
    b.run(&api).await;
    assert_eq!(b.secrets.get(b.accounts()[0].id).unwrap(), "pw-alex-2");
}

#[tokio::test]
async fn a_failed_password_write_never_sends_the_old_password_back() {
    let api = server();
    let a = Machine::new();
    let (b, flaky) = flaky_machine();
    a.create(&api).await;
    b.sign_in(&api).await;
    let a_alex = a.add_account(alex(Some("#111111")), "pw-alex-1", true);
    a.run(&api).await;
    b.run(&api).await;

    a.at(5_000);
    a.s(|s| s.update_account_from_sync(a_alex, &alex(Some("#222222")), 0, &AuthMethod::Password).unwrap());
    a.secrets.set(a_alex, "pw-alex-2").unwrap();
    a.run(&api).await;
    b.at(9_000);
    flaky.fail_set.store(true, Ordering::SeqCst);
    assert!(run_once(&b.engine, &api).await.is_err(), "a keychain failure is a local error");
    flaky.fail_set.store(false, Ordering::SeqCst);
    b.run(&api).await;
    let b_alex = &b.accounts()[0];
    assert_eq!(b.secrets.get(b_alex.id).unwrap(), "pw-alex-2");
    assert_eq!(b_alex.color.as_deref(), Some("#222222"));
    a.run(&api).await;
    assert_eq!(a.secrets.get(a_alex).unwrap(), "pw-alex-2");
}

#[tokio::test]
async fn on_its_first_pass_a_machine_takes_the_space_s_settings() {
    let api = server();
    let a = Machine::new();
    a.s(|s| s.set_setting("view.density", "compact").unwrap());
    a.create(&api).await;
    a.run(&api).await;

    let b = Machine::new();
    b.at(9_000);
    b.s(|s| {
        s.set_setting("view.density", "comfortable").unwrap();
        s.set_setting("view.theme", "dark").unwrap();
    });
    b.sign_in(&api).await;
    b.run(&api).await;
    assert_eq!(b.setting("view.density").as_deref(), Some("compact"));
    a.run(&api).await;
    assert_eq!(a.setting("view.density").as_deref(), Some("compact"), "the space still has compact");
    assert_eq!(a.setting("view.theme").as_deref(), Some("dark"), "B's own settings still go up");

    // After that, the newer edit wins as usual.
    b.at(10_000);
    b.s(|s| s.set_setting("view.density", "comfortable").unwrap());
    b.run(&api).await;
    a.run(&api).await;
    assert_eq!(a.setting("view.density").as_deref(), Some("comfortable"));
}

#[tokio::test]
async fn signing_out_clears_only_settings_sync_s_own_settings() {
    let api = server();
    let a = Machine::new();
    a.create(&api).await;
    a.s(|s| {
        s.set_setting("sync.downloadFull", "true").unwrap();
        s.set_setting("sync.backgroundPaused.3", "refused").unwrap();
        s.set_setting("sync.pending.abc", "1 setting:x").unwrap();
    });
    let machine_id = a.setting("sync.machineId");
    a.engine.settings_sync_sign_out().await.unwrap();
    for key in ["sync.enabled", "sync.email", "sync.spaceId", "sync.deviceLabel", "sync.maxSeq", "sync.pending.abc"] {
        assert_eq!(a.setting(key), None, "{key}");
    }
    assert_eq!(a.setting("sync.downloadFull").as_deref(), Some("true"));
    assert_eq!(a.setting("sync.backgroundPaused.3").as_deref(), Some("refused"));
    assert_eq!(a.setting("sync.machineId"), machine_id);
}

#[tokio::test]
async fn what_a_pass_writes_does_not_ask_for_another_pass() {
    let api = server();
    let (a, b) = pair(&api).await;
    a.add_account(alex(None), "pw-alex-1", true);
    a.s(|s| s.set_setting("view.theme", "dark").unwrap());
    a.run(&api).await;
    let changes = b.engine.settings_changes();
    let _ = tokio::time::timeout(std::time::Duration::from_millis(5), changes.notified()).await;
    b.run(&api).await;
    assert_eq!(b.setting("view.theme").as_deref(), Some("dark"));
    let poked = tokio::time::timeout(std::time::Duration::from_millis(5), changes.notified()).await;
    assert!(poked.is_err(), "no change notification for the pass's own writes");
    // A change made here still asks for one.
    b.s(|s| s.set_setting("view.theme", "light").unwrap());
    let poked = tokio::time::timeout(std::time::Duration::from_millis(5), changes.notified()).await;
    assert!(poked.is_ok());
}

#[tokio::test]
async fn a_password_change_arrives_while_the_keychain_cannot_be_read() {
    let api = server();
    let a = Machine::new();
    let (b, flaky) = flaky_machine();
    a.create(&api).await;
    b.sign_in(&api).await;
    let a_alex = a.add_account(alex(None), "pw-alex-1", true);
    a.run(&api).await;
    b.run(&api).await;

    flaky.fail_get.store(true, Ordering::SeqCst);
    a.secrets.set(a_alex, "pw-alex-2").unwrap();
    a.run(&api).await;
    b.run(&api).await;
    flaky.fail_get.store(false, Ordering::SeqCst);
    let b_alex = b.accounts()[0].id;
    assert_eq!(b.secrets.get(b_alex).unwrap(), "pw-alex-2", "pulled even though B couldn't read its own");
    b.run(&api).await;
    a.run(&api).await;
    assert_eq!(a.secrets.get(a_alex).unwrap(), "pw-alex-2");
}

#[tokio::test]
async fn an_account_applied_half_way_is_applied_whole_next_time() {
    let api = server();
    let a = Machine::new();
    let (b, flaky) = flaky_machine();
    a.create(&api).await;
    b.sign_in(&api).await;
    let input = |color: &str| AccountInput {
        smtp_auth: SmtpAuth::Separate,
        smtp_username: "alex-out".into(),
        ..alex(Some(color))
    };
    let a_alex = a.add_account(input("#111111"), "pw-in-1", true);
    a.secrets.set_smtp(a_alex, "pw-out-1").unwrap();
    a.run(&api).await;
    b.run(&api).await;

    a.at(5_000);
    a.s(|s| s.update_account_from_sync(a_alex, &input("#222222"), 0, &AuthMethod::Password).unwrap());
    a.secrets.set(a_alex, "pw-in-2").unwrap();
    a.secrets.set_smtp(a_alex, "pw-out-2").unwrap();
    a.run(&api).await;

    // B writes the incoming password, then the keychain refuses the outgoing one.
    b.at(9_000);
    flaky.fail_set_smtp.store(true, Ordering::SeqCst);
    assert!(run_once(&b.engine, &api).await.is_err());
    flaky.fail_set_smtp.store(false, Ordering::SeqCst);
    b.run(&api).await;
    let b_alex = b.accounts()[0].clone();
    assert_eq!(b.secrets.get(b_alex.id).unwrap(), "pw-in-2");
    assert_eq!(b.secrets.get_smtp(b_alex.id).unwrap(), "pw-out-2");
    assert_eq!(b_alex.color.as_deref(), Some("#222222"));
    a.run(&api).await;
    assert_eq!(a.secrets.get_smtp(a_alex).unwrap(), "pw-out-2", "nothing old pushed back");
    assert_eq!(a.accounts()[0].color.as_deref(), Some("#222222"));
}

#[tokio::test]
async fn ticking_an_account_during_a_pass_still_asks_for_everything_again() {
    let api = server();
    let (a, b) = pair(&api).await;
    a.s(|s| s.set_setting("view.theme", "dark").unwrap());
    a.run(&api).await;
    let b_sam = b.add_account(sam(), "pw-sam", false);
    let gated = StalePulls::gated(&api);
    let tick = async {
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
        b.engine.set_account_synced(KIND_MAIL, b_sam, true).await.unwrap();
    };
    let open = async {
        for _ in 0..40 {
            tokio::task::yield_now().await;
        }
        gated.gate.add_permits(1000);
    };
    let (report, (), ()) = tokio::join!(run_once(&b.engine, &gated), tick, open);
    report.unwrap();
    assert_eq!(b.setting("view.theme").as_deref(), Some("dark"));
    assert_eq!(b.setting("sync.maxSeq"), None, "the pass didn't save its max seq over the reset");
}

#[tokio::test]
async fn signing_out_waits_for_a_running_pass() {
    let api = server();
    let (a, b) = pair(&api).await;
    a.s(|s| s.set_setting("view.theme", "dark").unwrap());
    a.run(&api).await;
    let gated = StalePulls::gated(&api);
    let sign_out = async {
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        b.engine.settings_sync_sign_out().await.unwrap();
    };
    let open = async {
        for _ in 0..40 {
            tokio::task::yield_now().await;
        }
        gated.gate.add_permits(1000);
    };
    let (report, (), ()) = tokio::join!(run_once(&b.engine, &gated), sign_out, open);
    report.unwrap();
    assert!(b.s(|s| s.all_sync_state().unwrap()).is_empty(), "nothing written back after signing out");
    assert_eq!(b.setting("sync.maxSeq"), None);
    assert_eq!(b.setting("sync.enabled"), None);
}

#[tokio::test]
async fn a_removal_asked_for_during_a_pass_is_still_pushed_everywhere() {
    let api = server();
    let (a, b) = pair(&api).await;
    a.add_account(alex(None), "pw-alex-1", true);
    a.run(&api).await;
    b.run(&api).await;
    let b_alex = b.accounts()[0].id;
    // B pulls everything again, so its pass meets Alex's account while the removal waits.
    b.s(|s| s.delete_setting("sync.maxSeq").unwrap());
    let gated = StalePulls::gated(&api);
    let remove = async {
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        b.engine.remove_account_synced(b_alex, RemoveScope::Everywhere).await.unwrap();
    };
    let open = async {
        for _ in 0..40 {
            tokio::task::yield_now().await;
        }
        gated.gate.add_permits(1000);
    };
    let (report, (), ()) = tokio::join!(run_once(&b.engine, &gated), remove, open);
    report.unwrap();
    assert!(b.accounts().is_empty());
    b.run(&api).await;
    a.run(&api).await;
    assert!(a.accounts().is_empty(), "the removal reached A");
}

#[tokio::test]
async fn removing_an_account_while_sync_is_paused_leaves_it_on_the_other_computers() {
    let api = server();
    let (a, b) = pair(&api).await;
    let a_alex = a.add_account(alex(None), "pw-alex-1", true);
    let a_sam = a.add_account(sam(), "pw-sam", true);
    a.s(|s| {
        s.save_signature(&signature("Work", "<p>Alex</p>", Some(a_alex))).unwrap();
        s.add_rule(&Rule { id: None, account_id: a_alex, from_email: "noise@example.net".into(), action: RuleAction::Delete, sync_id: None })
            .unwrap();
        s.save_signature(&signature("Sam", "<p>Sam</p>", Some(a_sam))).unwrap();
    });
    a.run(&api).await;
    b.run(&api).await;
    assert_eq!(b.accounts().len(), 2);

    // Paused on A: both removals stay on A, whichever way they were asked for.
    a.s(|s| s.set_setting("sync.enabled", "0").unwrap());
    a.engine.remove_account_synced(a_alex, RemoveScope::ThisComputer).await.unwrap();
    a.engine.remove_account_synced(a_sam, RemoveScope::Everywhere).await.unwrap();
    assert!(a.accounts().is_empty());
    assert_eq!(a.engine.exclusions().unwrap().len(), 2, "kept out of sync here");
    a.s(|s| s.set_setting("sync.enabled", "1").unwrap());
    a.run(&api).await;
    b.run(&api).await;

    let mut left: Vec<String> = b.accounts().into_iter().map(|x| x.email).collect();
    left.sort();
    assert_eq!(left, vec!["alex@example.com".to_string(), "sam@example.org".to_string()]);
    let b_alex = b.accounts().into_iter().find(|x| x.email == "alex@example.com").unwrap().id;
    let mut sigs: Vec<String> = b.s(|s| s.list_signatures().unwrap()).into_iter().map(|x| x.name).collect();
    sigs.sort();
    assert_eq!(sigs, vec!["Sam".to_string(), "Work".to_string()], "the signatures stay on B");
    assert_eq!(b.s(|s| s.rules_for(b_alex).unwrap()).len(), 1, "the rule stays on B");
    assert!(a.accounts().is_empty(), "and nothing comes back to A");
}

#[tokio::test]
async fn passwords_are_read_once_a_pass_and_never_with_the_database_locked() {
    let api = server();
    let (a, flaky) = flaky_machine();
    a.add_account(alex(None), "pw-alex-1", true);
    let sam_id = a.add_account(AccountInput { smtp_auth: SmtpAuth::Separate, smtp_username: "sam-out".into(), ..sam() }, "pw-sam", true);
    a.secrets.set_smtp(sam_id, "pw-sam-out").unwrap();
    a.create(&api).await;
    a.run(&api).await;
    let b = Machine::new();
    b.sign_in(&api).await;
    b.run(&api).await;
    assert_eq!(b.accounts().len(), 2);

    // A changes a setting and B a password, so A's pass pulls, applies and pushes.
    b.secrets.set(b.accounts()[0].id, "pw-changed").unwrap();
    b.run(&api).await;
    a.s(|s| s.set_setting("view.density", "compact").unwrap());
    flaky.watch.set(a.engine.store()).ok().unwrap();
    let report = a.run(&api).await;
    assert!(report.pulled >= 1 && report.pushed >= 1, "{report:?}");
    assert_eq!(flaky.reads_under_lock.load(Ordering::SeqCst), 0, "no keychain read with the database locked");

    // A quiet pass reads each password once: Alex's, and Sam's two.
    flaky.reads.store(0, Ordering::SeqCst);
    a.run(&api).await;
    assert_eq!(flaky.reads.load(Ordering::SeqCst), 3);
    assert_eq!(flaky.reads_under_lock.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn signing_in_to_another_space_waits_for_a_running_pass() {
    let api = server();
    api.add_licence("owr_test_BBBBBBBBBBBBBBBB", 3);
    let (a, b) = pair(&api).await;
    a.s(|s| s.set_setting("view.theme", "dark").unwrap());
    a.run(&api).await;
    // Sam's space, made elsewhere.
    let c = Machine::new();
    SyncSpace::create(&api, &c.engine.store(), &c.secrets, "sam@example.org", PASS, "Sam laptop", "owr_test_BBBBBBBBBBBBBBBB")
        .await
        .unwrap();

    // B's pass waits on its pull while B signs in to Sam's space; the gate opens once the
    // sign-in is done, or after a while if the sign-in is (rightly) waiting for the pass.
    let gated = StalePulls::gated(&api);
    let signed_in = AtomicBool::new(false);
    let sign_in = async {
        b.engine.settings_sync_sign_in(&api, "sam@example.org", PASS, "Alex desktop").await.unwrap();
        signed_in.store(true, Ordering::SeqCst);
    };
    let open = async {
        let start = std::time::Instant::now();
        while !signed_in.load(Ordering::SeqCst) && start.elapsed() < std::time::Duration::from_secs(2) {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        gated.gate.add_permits(1000);
    };
    let (report, (), ()) = tokio::join!(run_once(&b.engine, &gated), sign_in, open);
    report.unwrap();
    assert!(b.s(|s| s.all_sync_state().unwrap()).is_empty(), "nothing from the old space written over the new one");
    assert_eq!(b.setting("sync.maxSeq").as_deref(), Some("0"));
    assert_eq!(b.setting("sync.email").as_deref(), Some("sam@example.org"));
    assert!(
        SyncSpace::loaded(&b.engine.store(), &b.secrets).unwrap().is_some(),
        "the old pass's ended session didn't sign B out of the new space"
    );
}
