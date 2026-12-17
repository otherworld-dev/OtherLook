//! Settings sync against a real Otherworld Web Services server, with the real HTTP client
//! (`HttpSyncApi`) and two throwaway "machines" (an engine each, on its own database, with
//! in-memory secrets). Every name, address and server here is fictional; the space is made
//! under a random `alex+<random>@example.com` so reruns do not collide.
//!
//! Needs a server with settings sync, for example the otherworld-web-services checkout run
//! locally (`docker compose up -d --build`, serving on port 8787 unless you remap it), and a
//! licence key with the `sync` entitlement for it (`node dist/admin/cli.js mint --tier sync`
//! inside the relay container). A key backs one space at a time, so mint a fresh one per run.
//!
//! ```text
//! OTHERLOOK_TEST_SYNC=1 OTHERLOOK_SYNC_ENDPOINT=http://127.0.0.1:8787 \
//!   OTHERLOOK_SYNC_TEST_KEY=<licence key> \
//!   cargo test -p otherlook-engine --test settings_sync_live -- --include-ignored --test-threads=1
//! ```
//!
//! `OTHERLOOK_SYNC_ENDPOINT` is the server base URL, without a trailing slash.

use std::sync::Arc;

use otherlook_engine::settings_sync::api::SyncApi;
use otherlook_engine::settings_sync::http::HttpSyncApi;
use otherlook_engine::settings_sync::run::run_once;
use otherlook_engine::settings_sync::space::SyncSpace;
use otherlook_engine::store::settings_sync::KIND_MAIL;
use otherlook_engine::{
    AccountInput, Engine, MemorySecrets, SecretStore, Security, SettingsSyncStatus, Signature, SmtpAuth, Store,
};

const PASS: &str = "correct horse battery staple";
const NEW_PASS: &str = "new staple battery horse";

fn enabled() -> Option<(HttpSyncApi, String)> {
    if std::env::var("OTHERLOOK_TEST_SYNC").as_deref() != Ok("1") {
        eprintln!("skipped: set OTHERLOOK_TEST_SYNC=1 with a settings-sync server running");
        return None;
    }
    let endpoint = std::env::var("OTHERLOOK_SYNC_ENDPOINT").expect("OTHERLOOK_SYNC_ENDPOINT");
    let key = std::env::var("OTHERLOOK_SYNC_TEST_KEY").expect("OTHERLOOK_SYNC_TEST_KEY");
    Some((HttpSyncApi::new(&endpoint).unwrap(), key))
}

fn unique_email() -> String {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    format!("alex+{nanos:x}{:x}@example.com", std::process::id())
}

struct Machine {
    engine: Engine,
    secrets: Arc<dyn SecretStore>,
    _dir: tempfile::TempDir,
}

impl Machine {
    fn new() -> Machine {
        let secrets: Arc<dyn SecretStore> = Arc::new(MemorySecrets::new());
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::new(&dir.path().join("otherlook.db"), secrets.clone()).unwrap();
        Machine { engine, secrets, _dir: dir }
    }

    fn s<T>(&self, f: impl FnOnce(&Store) -> T) -> T {
        let store = self.engine.store();
        let guard = store.lock().unwrap();
        f(&guard)
    }

    fn setting(&self, key: &str) -> Option<String> {
        self.s(|s| s.get_setting(key).unwrap())
    }

    async fn run(&self, api: &dyn SyncApi) -> SettingsSyncStatus {
        run_once(&self.engine, api).await.unwrap().status
    }
}

fn alex() -> AccountInput {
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
        color: None,
    }
}

#[tokio::test]
#[ignore]
async fn an_unknown_licence_key_cannot_create_a_space() {
    let Some((api, _)) = enabled() else { return };
    let a = Machine::new();
    let err = SyncSpace::create(
        &api,
        &a.engine.store(),
        &a.secrets,
        &unique_email(),
        PASS,
        "Alex laptop",
        "owr_live_0000000000000000000000000000000000000000",
    )
    .await
    .unwrap_err();
    eprintln!("unknown key: {err}");
    let text = err.to_string().to_lowercase();
    assert!(text.contains("licence") || text.contains("license"), "expected a licence error, got: {err}");
    assert!(a.s(|s| s.all_sync_state().unwrap().is_empty()), "a refused create saves nothing");
}

#[tokio::test]
#[ignore]
async fn two_machines_share_an_account_then_recover_and_delete() {
    let Some((api, key)) = enabled() else { return };
    let email = unique_email();

    // A makes the space and uploads a password account, a signature and a setting.
    let a = Machine::new();
    let setup = a.engine.settings_sync_create(&api, &email, PASS, "Alex laptop", &key).await.unwrap();
    assert!(setup.not_saved.is_none(), "{setup:?}");
    let recovery = setup.recovery_text;
    let a_acc = a.s(|s| s.insert_account(&alex()).unwrap().id);
    a.secrets.set(a_acc, "sample-password-1").unwrap();
    a.s(|s| {
        s.set_sync_account(KIND_MAIL, a_acc, true).unwrap();
        s.save_signature(&Signature {
            id: None,
            name: "Work".into(),
            body_html: "<p>Alex Example</p>".into(),
            account_id: Some(a_acc),
            default_new: true,
            default_reply: false,
            sync_id: None,
            design_json: None,
        })
        .unwrap();
        s.set_setting("view.density", "compact").unwrap();
    });
    let status = a.run(&api).await;
    assert!(matches!(status, SettingsSyncStatus::Synced { .. }), "A first pass: {status:?}");

    // B signs in and gets all of it.
    let b = Machine::new();
    SyncSpace::sign_in(&api, &b.engine.store(), &b.secrets, &email, PASS, "Alex desktop").await.unwrap();
    let status = b.run(&api).await;
    assert!(matches!(status, SettingsSyncStatus::Synced { .. }), "B first pass: {status:?}");
    let accounts = b.s(|s| s.list_accounts().unwrap());
    assert_eq!(accounts.len(), 1);
    assert_eq!(accounts[0].email, "alex@example.com");
    assert_eq!(accounts[0].imap_host, "imap.example.com");
    let b_acc = accounts[0].id;
    assert_eq!(b.secrets.get(b_acc).unwrap(), "sample-password-1");
    let sigs = b.s(|s| s.list_signatures().unwrap());
    assert_eq!(sigs.len(), 1);
    assert_eq!(sigs[0].body_html, "<p>Alex Example</p>");
    assert_eq!(sigs[0].account_id, Some(b_acc));
    assert_eq!(b.setting("view.density").as_deref(), Some("compact"));

    // A changes the password; both run; B has the new one.
    a.secrets.set(a_acc, "sample-password-2").unwrap();
    a.engine.settings_changed();
    a.run(&api).await;
    b.run(&api).await;
    assert_eq!(b.secrets.get(b_acc).unwrap(), "sample-password-2");

    // B recovers with the recovery text and a new passphrase; A is then told to sign in again.
    SyncSpace::recover(&api, &b.engine.store(), &b.secrets, &email, &recovery, NEW_PASS, "Alex desktop")
        .await
        .unwrap();
    let status = a.run(&api).await;
    assert!(matches!(status, SettingsSyncStatus::SignInAgain), "A after recovery: {status:?}");
    let status = b.run(&api).await;
    assert!(matches!(status, SettingsSyncStatus::Synced { .. }), "B after recovery: {status:?}");

    // The old passphrase no longer works, the new one does.
    let c = Machine::new();
    assert!(SyncSpace::sign_in(&api, &c.engine.store(), &c.secrets, &email, PASS, "Alex phone").await.is_err());
    SyncSpace::sign_in(&api, &c.engine.store(), &c.secrets, &email, NEW_PASS, "Alex phone").await.unwrap();

    // Deleting the space ends it.
    b.engine.settings_sync_delete_space(&api).await.unwrap();
    let d = Machine::new();
    let err = SyncSpace::sign_in(&api, &d.engine.store(), &d.secrets, &email, NEW_PASS, "x").await.unwrap_err();
    eprintln!("sign in after delete: {err}");
}
