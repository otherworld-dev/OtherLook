//! Sync spaces on this device: create, sign in, recover, change passphrase, sign out. Each
//! "device" is a throwaway database with in-memory secrets; the server is the in-memory fake.

use std::sync::{Arc, Mutex};

use otherlook_engine::settings_sync::api::{Session, SyncApi};
use otherlook_engine::settings_sync::crypto::{derive_pass_keys, Kdf};
use otherlook_engine::settings_sync::fake::FakeSyncServer;
use otherlook_engine::settings_sync::space::{Loaded, SyncSpace};
use otherlook_engine::{Error, MemorySecrets, SecretStore, Signature, Store, Template};

const EMAIL: &str = "alex@example.com";
const PASS: &str = "correct horse battery";
const LICENCE: &str = "owr_test_AAAAAAAAAAAAAAAA";

struct Device {
    store: Arc<Mutex<Store>>,
    secrets: Arc<dyn SecretStore>,
    path: std::path::PathBuf,
    _dir: tempfile::TempDir,
}

impl Device {
    fn new() -> Device {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("otherlook.db");
        let store = Arc::new(Mutex::new(Store::open(&path).unwrap()));
        Device { store, secrets: Arc::new(MemorySecrets::new()), path, _dir: dir }
    }

    /// An engine on this device's database and secrets, for what goes through the engine.
    fn engine(&self) -> otherlook_engine::Engine {
        otherlook_engine::Engine::new(&self.path, self.secrets.clone()).unwrap()
    }

    fn setting(&self, key: &str) -> Option<String> {
        self.store.lock().unwrap().get_setting(key).unwrap()
    }

    fn loaded(&self) -> Option<Loaded> {
        SyncSpace::loaded(&self.store, &self.secrets).unwrap()
    }
}

fn server() -> FakeSyncServer {
    let server = FakeSyncServer::new();
    server.add_licence(LICENCE, 3);
    server
}

async fn create(api: &FakeSyncServer, d: &Device) -> String {
    SyncSpace::create(api, &d.store, &d.secrets, EMAIL, PASS, "Alex laptop", LICENCE).await.unwrap().recovery_text
}

fn assert_signed_out(d: &Device) {
    assert!(d.loaded().is_none());
    assert_eq!(d.setting("sync.spaceId"), None);
    assert_eq!(d.setting("sync.enabled"), None);
}

#[tokio::test]
async fn create_then_sign_in_elsewhere_gives_the_same_space_key() {
    let api = server();
    let (a, b) = (Device::new(), Device::new());
    let recovery = create(&api, &a).await;
    assert!(!recovery.is_empty());
    SyncSpace::sign_in(&api, &b.store, &b.secrets, EMAIL, PASS, "Alex phone").await.unwrap();

    let (la, lb) = (a.loaded().unwrap(), b.loaded().unwrap());
    assert_eq!(la.space_key, lb.space_key);
    assert_eq!(la.space_id, lb.space_id);
    assert_ne!(la.token, lb.token);
    assert_eq!(b.setting("sync.enabled").as_deref(), Some("1"));
    assert_eq!(b.setting("sync.email").as_deref(), Some(EMAIL));
    assert_eq!(b.setting("sync.deviceLabel").as_deref(), Some("Alex phone"));
    assert_eq!(b.setting("sync.maxSeq").as_deref(), Some("0"));
    assert_ne!(a.setting("sync.machineId"), None);
    assert_ne!(a.setting("sync.machineId"), b.setting("sync.machineId"));
}

#[tokio::test]
async fn the_signed_in_state_survives_reopening_the_database() {
    let api = server();
    let a = Device::new();
    create(&api, &a).await;
    let before = a.loaded().unwrap();
    let reopened = Arc::new(Mutex::new(Store::open(&a.path).unwrap()));
    let after = SyncSpace::loaded(&reopened, &a.secrets).unwrap().unwrap();
    assert_eq!((after.space_id, after.token, after.space_key), (before.space_id, before.token, before.space_key));
}

#[tokio::test]
async fn a_wrong_passphrase_fails_and_saves_nothing() {
    let api = server();
    let (a, b) = (Device::new(), Device::new());
    create(&api, &a).await;
    let err = SyncSpace::sign_in(&api, &b.store, &b.secrets, EMAIL, "wrong battery", "Alex phone").await;
    assert!(err.is_err());
    assert_signed_out(&b);
    assert!(b.secrets.get_named("sync-session").is_err());
    assert!(b.secrets.get_named("sync-space-key").is_err());
    assert_eq!(b.setting("sync.email"), None);
}

#[tokio::test]
async fn create_twice_is_refused_and_saves_nothing() {
    let api = server();
    let (a, b) = (Device::new(), Device::new());
    create(&api, &a).await;
    let err = SyncSpace::create(&api, &b.store, &b.secrets, EMAIL, "another passphrase", "Alex phone", LICENCE).await;
    assert!(err.is_err());
    assert_signed_out(&b);
}

#[tokio::test]
async fn recover_sets_a_new_passphrase_and_signs_the_others_out() {
    let api = server();
    let (a, b) = (Device::new(), Device::new());
    let recovery = create(&api, &a).await;
    let original_key = a.loaded().unwrap().space_key;

    SyncSpace::recover(&api, &b.store, &b.secrets, EMAIL, &recovery.to_lowercase(), "new staple battery", "Alex phone")
        .await
        .unwrap();
    assert_eq!(b.loaded().unwrap().space_key, original_key, "recovery keeps the space key");

    // The old passphrase no longer signs in; the new one does.
    let c = Device::new();
    assert!(SyncSpace::sign_in(&api, &c.store, &c.secrets, EMAIL, PASS, "x").await.is_err());
    SyncSpace::sign_in(&api, &c.store, &c.secrets, EMAIL, "new staple battery", "x").await.unwrap();
    assert_eq!(c.loaded().unwrap().space_key, original_key);

    // The first device's session was revoked.
    let stale = a.loaded().unwrap();
    assert!(api.status(&stale.token).await.is_err());
    assert!(api.status(&b.loaded().unwrap().token).await.is_ok());
}

#[tokio::test]
async fn recover_with_the_wrong_key_fails_and_saves_nothing() {
    let api = server();
    let (a, b) = (Device::new(), Device::new());
    create(&api, &a).await;
    let wrong = otherlook_engine::settings_sync::crypto::recovery_to_text(
        &otherlook_engine::settings_sync::crypto::new_key(),
    );
    assert!(SyncSpace::recover(&api, &b.store, &b.secrets, EMAIL, &wrong, "new", "x").await.is_err());
    assert!(SyncSpace::recover(&api, &b.store, &b.secrets, EMAIL, "not a key", "new", "x").await.is_err());
    assert_signed_out(&b);
}

#[tokio::test]
async fn change_passphrase_checks_the_current_one() {
    let api = server();
    let (a, b) = (Device::new(), Device::new());
    create(&api, &a).await;
    SyncSpace::sign_in(&api, &b.store, &b.secrets, EMAIL, PASS, "Alex phone").await.unwrap();

    let wrong = SyncSpace::change_passphrase(&api, &a.store, &a.secrets, "wrong battery", "next battery").await;
    assert!(wrong.is_err());
    assert!(api.status(&b.loaded().unwrap().token).await.is_ok(), "a failed change signs nobody out");

    SyncSpace::change_passphrase(&api, &a.store, &a.secrets, PASS, "next battery").await.unwrap();
    // This device stays in, the other is signed out, and the key is unchanged.
    assert!(api.status(&a.loaded().unwrap().token).await.is_ok());
    assert!(api.status(&b.loaded().unwrap().token).await.is_err());
    let c = Device::new();
    assert!(SyncSpace::sign_in(&api, &c.store, &c.secrets, EMAIL, PASS, "x").await.is_err());
    SyncSpace::sign_in(&api, &c.store, &c.secrets, EMAIL, "next battery", "x").await.unwrap();
    assert_eq!(c.loaded().unwrap().space_key, a.loaded().unwrap().space_key);
}

#[tokio::test]
async fn change_passphrase_needs_a_sign_in() {
    let api = server();
    let a = Device::new();
    let err = SyncSpace::change_passphrase(&api, &a.store, &a.secrets, PASS, "next").await.unwrap_err();
    assert!(matches!(err, Error::Invalid(_)));
}

#[tokio::test]
async fn a_new_recovery_key_replaces_the_old_one() {
    let api = server();
    let (a, b, c) = (Device::new(), Device::new(), Device::new());
    let old = create(&api, &a).await;

    assert!(SyncSpace::new_recovery_key(&api, &a.store, &a.secrets, "wrong battery").await.is_err());
    // The failed attempt changed nothing: the old key still works.
    SyncSpace::recover(&api, &b.store, &b.secrets, EMAIL, &old, "recovered battery", "x").await.unwrap();

    let new = SyncSpace::new_recovery_key(&api, &b.store, &b.secrets, "recovered battery").await.unwrap();
    assert_ne!(new, old);
    assert!(SyncSpace::recover(&api, &c.store, &c.secrets, EMAIL, &old, "third battery", "x").await.is_err());
    SyncSpace::recover(&api, &c.store, &c.secrets, EMAIL, &new, "third battery", "x").await.unwrap();
    assert_eq!(c.loaded().unwrap().space_key, b.loaded().unwrap().space_key);
}

#[tokio::test]
async fn sign_out_forgets_the_sign_in_but_not_the_accounts() {
    let api = server();
    let a = Device::new();
    create(&api, &a).await;
    let machine = a.setting("sync.machineId").unwrap();
    {
        let s = a.store.lock().unwrap();
        s.set_sync_account("mail", 7, true).unwrap();
        s.set_sync_account("dav", 2, false).unwrap();
        s.set_sync_state(&otherlook_engine::store::settings_sync::SyncStateRow {
            item_id: "x".into(),
            seq: 4,
            modified: 5,
            digest: "d".into(),
        })
        .unwrap();
        s.set_setting("theme", "dark").unwrap();
    }
    a.secrets.set(1, "mail password").unwrap();

    a.engine().settings_sync_sign_out().await.unwrap();

    assert_signed_out(&a);
    assert!(a.secrets.get_named("sync-session").is_err());
    assert!(a.secrets.get_named("sync-space-key").is_err());
    assert_eq!(a.setting("sync.machineId").as_deref(), Some(machine.as_str()));
    assert_eq!(a.setting("sync.email"), None);
    assert_eq!(a.setting("sync.maxSeq"), None);
    assert_eq!(a.setting("theme").as_deref(), Some("dark"));
    {
        let s = a.store.lock().unwrap();
        assert_eq!(s.sync_accounts("mail").unwrap(), vec![(7, true)]);
        assert_eq!(s.sync_accounts("dav").unwrap(), vec![(2, false)]);
        assert!(s.all_sync_state().unwrap().is_empty());
    }
    assert_eq!(a.secrets.get(1).unwrap(), "mail password");
    // Signing out twice is fine.
    a.engine().settings_sync_sign_out().await.unwrap();
}

#[tokio::test]
async fn signing_in_to_a_different_space_forgets_the_old_sync_state() {
    let api = server();
    let a = Device::new();
    create(&api, &a).await;
    a.store
        .lock()
        .unwrap()
        .set_sync_state(&otherlook_engine::store::settings_sync::SyncStateRow {
            item_id: "x".into(),
            seq: 4,
            modified: 5,
            digest: "d".into(),
        })
        .unwrap();
    // Same device, same space: the state stays.
    SyncSpace::sign_in(&api, &a.store, &a.secrets, EMAIL, PASS, "Alex laptop").await.unwrap();
    assert_eq!(a.store.lock().unwrap().all_sync_state().unwrap().len(), 1);
    // A different space: it goes.
    api.add_licence("owr_test_BBBBBBBBBBBBBBBB", 1);
    SyncSpace::create(&api, &a.store, &a.secrets, "sam@example.org", PASS, "Alex laptop", "owr_test_BBBBBBBBBBBBBBBB")
        .await
        .unwrap();
    assert!(a.store.lock().unwrap().all_sync_state().unwrap().is_empty());
}

#[tokio::test]
async fn delete_space_removes_it_and_signs_out() {
    let api = server();
    let (a, b) = (Device::new(), Device::new());
    create(&api, &a).await;
    let token = a.loaded().unwrap().token;
    a.engine().settings_sync_delete_space(&api).await.unwrap();
    assert_signed_out(&a);
    assert!(api.status(&token).await.is_err());
    assert!(SyncSpace::sign_in(&api, &b.store, &b.secrets, EMAIL, PASS, "x").await.is_err());
    // Nothing to delete now.
    assert!(a.engine().settings_sync_delete_space(&api).await.is_err());
}

#[tokio::test]
async fn nothing_secret_reaches_the_database() {
    let api = server();
    let (a, b) = (Device::new(), Device::new());
    let recovery = create(&api, &a).await;
    SyncSpace::sign_in(&api, &b.store, &b.secrets, EMAIL, PASS, "Alex phone").await.unwrap();
    SyncSpace::change_passphrase(&api, &b.store, &b.secrets, PASS, "next battery").await.unwrap();
    let recovery2 = SyncSpace::new_recovery_key(&api, &b.store, &b.secrets, "next battery").await.unwrap();

    use base64::{engine::general_purpose::STANDARD, Engine as _};
    let loaded = b.loaded().unwrap();
    let mut needles: Vec<(&str, Vec<u8>)> = vec![
        ("passphrase", PASS.as_bytes().to_vec()),
        ("new passphrase", b"next battery".to_vec()),
        ("token", loaded.token.as_bytes().to_vec()),
        ("space key", loaded.space_key.to_vec()),
        ("space key b64", STANDARD.encode(loaded.space_key).into_bytes()),
        ("recovery", recovery.as_bytes().to_vec()),
        ("recovery 2", recovery2.as_bytes().to_vec()),
        ("licence", LICENCE.as_bytes().to_vec()),
    ];
    for (name, pass) in [("auth key", PASS), ("auth key 2", "next battery")] {
        let k = derive_pass_keys(EMAIL, pass, &Kdf::default()).unwrap();
        needles.push((name, k.auth_key.to_vec()));
        needles.push((name, STANDARD.encode(k.auth_key).into_bytes()));
        needles.push((name, k.auth_key.iter().map(|x| format!("{x:02x}")).collect::<String>().into_bytes()));
    }

    // Every setting, and the database file with its write-ahead log.
    let settings = b.store.lock().unwrap().get_settings().unwrap();
    let mut haystacks: Vec<Vec<u8>> = settings.iter().map(|(k, v)| format!("{k}={v}").into_bytes()).collect();
    for ext in ["", "-wal"] {
        let mut name = b.path.clone().into_os_string();
        name.push(ext);
        if let Ok(bytes) = std::fs::read(&name) {
            haystacks.push(bytes);
        }
    }
    assert!(haystacks.len() >= 2);
    for (name, needle) in &needles {
        for hay in &haystacks {
            assert!(!hay.windows(needle.len()).any(|w| w == needle.as_slice()), "{name} found in the database");
        }
    }
}

#[tokio::test]
async fn debug_output_hides_secrets() {
    let session = Session { space_id: "sp1".into(), session_id: "se1".into(), session_token: "tok-secret-123".into() };
    let shown = format!("{session:?}");
    assert!(!shown.contains("tok-secret-123"));
    assert!(shown.contains("sp1"));

    let loaded = Loaded { space_id: "sp1".into(), token: "tok-secret-123".into(), space_key: [7u8; 32] };
    let shown = format!("{loaded:?}");
    assert!(!shown.contains("tok-secret-123") && !shown.contains("7, 7"));

    let api = server();
    let a = Device::new();
    let setup = SyncSpace::create(&api, &a.store, &a.secrets, EMAIL, PASS, "x", LICENCE).await.unwrap();
    assert!(!format!("{setup:?}").contains(&setup.recovery_text));
}

#[test]
fn a_version_12_database_gets_distinct_sync_ids() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v12.db");
    drop(Store::open(&path).unwrap());
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(
            "ALTER TABLE outbox DROP COLUMN transmitted_at; DROP INDEX messages_in_reply_to; ALTER TABLE messages DROP COLUMN answered_at;
             ALTER TABLE signatures DROP COLUMN design_json;
             DROP INDEX signatures_sync_id; DROP INDEX templates_sync_id; DROP INDEX rules_sync_id;
             ALTER TABLE signatures DROP COLUMN sync_id;
             ALTER TABLE templates DROP COLUMN sync_id;
             ALTER TABLE rules DROP COLUMN sync_id;
             DROP TABLE sync_accounts; DROP TABLE sync_state; DROP TABLE sync_exclusions;
             INSERT INTO signatures (name, body_html) VALUES ('One', '<p>1</p>'), ('Two', '<p>2</p>'), ('Three', '<p>3</p>');
             INSERT INTO templates (name, subject, body_html) VALUES ('A', 's', 'b'), ('B', 's', 'b');
             PRAGMA user_version = 12;",
        )
        .unwrap();
    }
    let store = Store::open(&path).unwrap();
    let sigs = store.list_signatures().unwrap();
    let tpls = store.list_templates().unwrap();
    assert_eq!((sigs.len(), tpls.len()), (3, 2));
    let mut ids: Vec<String> = sigs.iter().filter_map(|s| s.sync_id.clone()).collect();
    ids.extend(tpls.iter().filter_map(|t| t.sync_id.clone()));
    assert_eq!(ids.len(), 5, "every row has an id");
    assert!(ids.iter().all(|i| i.len() == 32));
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), 5, "and they are all different");
    assert!(store.sync_accounts("mail").unwrap().is_empty());
}

#[test]
fn new_rows_get_a_sync_id_and_saving_keeps_it() {
    let store = Store::open_in_memory().unwrap();
    let sig = Signature {
        id: None,
        name: "Work".into(),
        body_html: "<p>Alex</p>".into(),
        account_id: None,
        default_new: false,
        default_reply: false,
        sync_id: None,
        design_json: None,
    };
    let id = store.save_signature(&sig).unwrap();
    let id2 = store.save_signature(&Signature { name: "Home".into(), ..sig.clone() }).unwrap();
    let saved = store.list_signatures().unwrap();
    let work = saved.iter().find(|s| s.id == Some(id)).unwrap();
    let home = saved.iter().find(|s| s.id == Some(id2)).unwrap();
    let work_id = work.sync_id.clone().expect("a new signature gets a sync id");
    assert_ne!(Some(&work_id), home.sync_id.as_ref());

    // Saving an edit, even from a copy that carries no sync id, keeps the stored one.
    store.save_signature(&Signature { id: Some(id), name: "Work 2".into(), ..sig.clone() }).unwrap();
    let after = store.list_signatures().unwrap().into_iter().find(|s| s.id == Some(id)).unwrap();
    assert_eq!((after.name.as_str(), after.sync_id), ("Work 2", Some(work_id)));

    let t = Template { id: None, name: "Thanks".into(), subject: "Re".into(), body_html: "Thanks!".into(), sync_id: None };
    let tid = store.save_template(&t).unwrap();
    let before = store.list_templates().unwrap().remove(0).sync_id.expect("a new template gets a sync id");
    store.save_template(&Template { id: Some(tid), name: "Thanks 2".into(), ..t }).unwrap();
    assert_eq!(store.list_templates().unwrap()[0].sync_id, Some(before));
}
#[test]
fn a_given_sync_id_is_kept_on_insert() {
    use otherlook_engine::{Rule, RuleAction};
    let store = Store::open_in_memory().unwrap();
    let sig = Signature {
        id: None,
        name: "Work".into(),
        body_html: "<p>Alex</p>".into(),
        account_id: None,
        default_new: false,
        default_reply: false,
        sync_id: Some("sig-from-elsewhere".into()),
        design_json: None,
    };
    store.save_signature(&sig).unwrap();
    assert_eq!(store.list_signatures().unwrap()[0].sync_id.as_deref(), Some("sig-from-elsewhere"));

    let t = Template { id: None, name: "T".into(), subject: "s".into(), body_html: "b".into(), sync_id: Some("tpl-elsewhere".into()) };
    store.save_template(&t).unwrap();
    assert_eq!(store.list_templates().unwrap()[0].sync_id.as_deref(), Some("tpl-elsewhere"));

    // An empty id counts as none.
    store.save_template(&Template { name: "U".into(), sync_id: Some(String::new()), ..t }).unwrap();
    assert!(store.list_templates().unwrap().iter().all(|t| t.sync_id.as_deref().is_some_and(|i| !i.is_empty())));

    let account = store
        .insert_account(&otherlook_engine::model::AccountInput {
            name: "A".into(),
            email: "alex@example.com".into(),
            display_name: "Alex Example".into(),
            username: "alex@example.com".into(),
            imap_host: "imap.example.com".into(),
            imap_port: 993,
            imap_security: otherlook_engine::model::Security::Tls,
            smtp_host: "smtp.example.com".into(),
            smtp_port: 587,
            smtp_security: otherlook_engine::model::Security::StartTls,
            smtp_auth: otherlook_engine::model::SmtpAuth::SameAsIncoming,
            smtp_username: String::new(),
            accept_invalid_certs: false,
            color: None,
        })
        .unwrap()
        .id;
    let rule = |sync_id: Option<&str>| Rule {
        id: None,
        account_id: account,
        from_email: "spam@example.com".into(),
        action: RuleAction::Delete,
        sync_id: sync_id.map(String::from),
    };
    let id = store.add_rule(&rule(Some("rule-elsewhere"))).unwrap();
    assert_eq!(store.rules_for(account).unwrap()[0].sync_id.as_deref(), Some("rule-elsewhere"));
    // The same rule again, pulled with another id: the existing row takes it.
    assert_eq!(store.add_rule(&rule(Some("rule-converged"))).unwrap(), id);
    assert_eq!(store.rules_for(account).unwrap()[0].sync_id.as_deref(), Some("rule-converged"));
    // Added locally without an id: the stored one stays.
    assert_eq!(store.add_rule(&rule(None)).unwrap(), id);
    assert_eq!(store.rules_for(account).unwrap()[0].sync_id.as_deref(), Some("rule-converged"));
}

#[tokio::test]
async fn signing_in_again_revokes_the_previous_session() {
    let api = server();
    let a = Device::new();
    create(&api, &a).await;
    let old = a.loaded().unwrap().token;
    SyncSpace::sign_in(&api, &a.store, &a.secrets, EMAIL, PASS, "Alex laptop").await.unwrap();
    assert!(api.status(&old).await.is_err());
    assert!(api.status(&a.loaded().unwrap().token).await.is_ok());
}

/// A keychain that won't keep named secrets (the session and space key), as a broken one
/// might not.
#[derive(Default)]
struct RefusesNamed {
    inner: MemorySecrets,
}

impl SecretStore for RefusesNamed {
    fn get(&self, id: i64) -> otherlook_engine::Result<String> {
        self.inner.get(id)
    }
    fn set(&self, id: i64, secret: &str) -> otherlook_engine::Result<()> {
        self.inner.set(id, secret)
    }
    fn delete(&self, id: i64) -> otherlook_engine::Result<()> {
        self.inner.delete(id)
    }
    fn get_named(&self, name: &str) -> otherlook_engine::Result<String> {
        self.inner.get_named(name)
    }
    fn set_named(&self, _name: &str, _secret: &str) -> otherlook_engine::Result<()> {
        Err(Error::Secret("the keychain is locked".into()))
    }
    fn delete_named(&self, name: &str) -> otherlook_engine::Result<()> {
        self.inner.delete_named(name)
    }
}

#[tokio::test]
async fn a_space_made_but_not_kept_here_still_hands_back_its_recovery_key() {
    let api = server();
    let a = Device { secrets: Arc::new(RefusesNamed::default()), ..Device::new() };
    let setup = SyncSpace::create(&api, &a.store, &a.secrets, EMAIL, PASS, "Alex laptop", LICENCE).await.unwrap();
    assert!(setup.not_saved.is_some(), "{setup:?}");
    assert_signed_out(&a);

    // The key it handed back is the space's, and the session it couldn't keep was signed out.
    let b = Device::new();
    SyncSpace::sign_in(&api, &b.store, &b.secrets, EMAIL, PASS, "Alex phone").await.unwrap();
    let devices = api.devices(&b.loaded().unwrap().token).await.unwrap();
    assert_eq!(devices.len(), 1, "{devices:?}");
    let key = b.loaded().unwrap().space_key;
    let c = Device::new();
    SyncSpace::recover(&api, &c.store, &c.secrets, EMAIL, &setup.recovery_text, "new staple battery", "Alex desktop")
        .await
        .unwrap();
    assert_eq!(c.loaded().unwrap().space_key, key);
}
