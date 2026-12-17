//! OAuth2 sign-in (Microsoft 365 / Gmail style) against a mock provider (tests/oauth_mock):
//! the PKCE flow through the loopback listener with reqwest as the browser, declines,
//! timeouts and cancelling, and a refused refresh token stopping the account. These need
//! nothing else and always run.
//!
//! The rest sign in for real against Dovecot's oauth2 passdb, which checks the mock's JWT
//! access tokens locally, then sync and send (submission relays through `otherlook-smtp` to
//! the main `otherlook-dovecot`, see tests/dovecot.rs). With the containers of dovecot.rs
//! running, start this one too (Windows Git Bash: prefix with `MSYS_NO_PATHCONV=1` and use
//! `$(pwd -W)` for `$PWD`):
//!
//! ```text
//! # IMAP 33143 (STARTTLS), IMAPS 33993, submission 33587 (STARTTLS). XOAUTH2 with the mock's
//! # tokens; password "secret" still works for PLAIN/LOGIN (used to put test mail in place).
//! docker run -d --name otherlook-dovecot-oauth --network otherlook-test \
//!   -p 33143:31143 -p 33993:31993 -p 33587:31587 -e USER_PASSWORD=secret \
//!   -v "$PWD/crates/engine/tests/dovecot/otherlook-oauth.conf:/etc/dovecot/conf.d/otherlook.conf:ro" \
//!   -v "$PWD/crates/engine/tests/dovecot/oauth-keys:/etc/dovecot/oauth-keys:ro" \
//!   dovecot/dovecot:latest
//!
//! OTHERLOOK_TEST_DOVECOT=1 cargo test -p otherlook-engine --test oauth -- --test-threads=1
//! ```

mod common;
mod oauth_mock;

use std::time::Duration;

use common::*;
use oauth_mock::{Browser, MockOAuth, CLIENT_ID};
use otherlook_engine::oauth::{MICROSOFT_CLIENT_ID, MICROSOFT_TENANT};
use otherlook_engine::*;

const OAUTH_IMAPS: u16 = 33993;
const OAUTH_SUBMISSION: u16 = 33587;
/// The oauth server as another client sees it (password sign-in).
const OS: ImapServer = ImapServer { port: OAUTH_IMAPS, tls: true, password: "secret" };
/// The main Dovecot, where mail sent through the oauth server's submission lands.
const DC: ImapServer = ImapServer { port: 31993, tls: true, password: "secret" };

fn dovecot() -> bool {
    if std::env::var("OTHERLOOK_TEST_DOVECOT").as_deref() == Ok("1") {
        true
    } else {
        eprintln!("skipped: set OTHERLOOK_TEST_DOVECOT=1 with otherlook-dovecot-oauth running");
        false
    }
}

fn user(tag: &str) -> String {
    format!("{tag}-{}@localhost", uuid::Uuid::new_v4().simple())
}

/// The oauth Dovecot: IMAPS and submission with STARTTLS, self-signed certificate accepted.
fn input(email: &str) -> AccountInput {
    AccountInput {
        name: "Work".into(),
        email: email.into(),
        display_name: "Sam Sample".into(),
        username: email.into(),
        imap_host: "localhost".into(),
        imap_port: OAUTH_IMAPS,
        imap_security: Security::Tls,
        smtp_host: "localhost".into(),
        smtp_port: OAUTH_SUBMISSION,
        smtp_security: Security::StartTls,
        smtp_auth: SmtpAuth::SameAsIncoming,
        smtp_username: String::new(),
        accept_invalid_certs: true,
        color: None,
    }
}

/// The oauth Dovecot as a provider's mail servers (OAuth2 accounts ignore the servers in
/// their settings), its self-signed certificate accepted or not.
fn oauth_dovecot(accept_invalid_certs: bool) -> oauth::MailServers {
    oauth::MailServers {
        imap_host: "localhost".into(),
        imap_port: OAUTH_IMAPS,
        imap_security: Security::Tls,
        smtp_host: "localhost".into(),
        smtp_port: OAUTH_SUBMISSION,
        smtp_security: Security::StartTls,
        accept_invalid_certs,
    }
}

/// A fixture whose Microsoft sign-in goes to `mock`, with the test app set up, and whose
/// Microsoft accounts use the oauth Dovecot.
fn with_mock(mock: &MockOAuth) -> Fixture {
    let fx = fixture();
    fx.engine.set_oauth_endpoints(OAuthProvider::Microsoft, &mock.authorize_url(), &mock.token_url());
    fx.engine.set_oauth_mail_servers(OAuthProvider::Microsoft, oauth_dovecot(true));
    fx.with(|s| s.set_setting(MICROSOFT_CLIENT_ID, CLIENT_ID).unwrap());
    fx
}

fn accounts(fx: &Fixture) -> Vec<Account> {
    fx.with(|s| s.list_accounts().unwrap())
}

fn microsoft(scopes: &[&str]) -> AuthMethod {
    AuthMethod::OAuth2 {
        provider: OAuthProvider::Microsoft,
        client_id: CLIENT_ID.into(),
        tenant: None,
        scopes: scopes.iter().map(|s| s.to_string()).collect(),
    }
}

// ------------------------------------------------------------- no server needed

#[tokio::test]
async fn oauth_sign_in_needs_a_sign_in_app() {
    let mock = MockOAuth::start().await;
    let fx = with_mock(&mock);
    fx.with(|s| s.set_setting(MICROSOFT_CLIENT_ID, "  ").unwrap());
    let browser = Browser::new();
    let e = fx.engine.add_oauth_account(input("sam@example.org"), OAuthProvider::Microsoft, browser.opener()).await;
    let e = e.unwrap_err().to_string();
    assert!(e.contains("needs a sign-in app") && e.contains("Options > Accounts > Sign-in apps"), "{e}");
    assert!(browser.last_page().is_none(), "no browser without an app");
    assert!(accounts(&fx).is_empty());
}

/// The whole PKCE flow up to the mail servers: the browser lands on the "close this tab"
/// page, the code is exchanged with its verifier at the token endpoint. The mail server
/// can't be reached here, so nothing is saved.
#[tokio::test]
async fn oauth_pkce_flow_through_the_loopback_listener() {
    let mock = MockOAuth::start().await;
    let fx = with_mock(&mock);
    fx.with(|s| s.set_setting(MICROSOFT_TENANT, "organizations").unwrap());
    let browser = Browser::new();
    // The provider's IMAP server can't be reached. The servers typed in are ignored.
    fx.engine.set_oauth_mail_servers(
        OAuthProvider::Microsoft,
        oauth::MailServers { imap_host: "127.0.0.1".into(), imap_port: 1, ..oauth_dovecot(true) },
    );
    let typed = AccountInput { imap_host: "imap.typed-in.test".into(), imap_port: 143, ..input("sam@example.org") };
    let e = fx.engine.add_oauth_account(typed, OAuthProvider::Microsoft, browser.opener()).await;
    let e = e.unwrap_err().to_string();
    assert!(e.contains("Couldn't reach 127.0.0.1:1"), "{e}");

    let (status, page) = browser.landed().await;
    assert_eq!(status, 200);
    assert!(page.contains("You can close this tab and return to OtherLook"), "{page}");
    assert_eq!((mock.exchanges(), mock.pkce_failures()), (1, 0));
    let form = &mock.token_forms()[0];
    assert_eq!(form["grant_type"], "authorization_code");
    assert_eq!(form["client_id"], CLIENT_ID);
    assert_eq!(form["code_verifier"].len(), 43);
    let redirect = &form["redirect_uri"];
    assert!(redirect.starts_with("http://localhost:") && redirect.ends_with('/'), "{redirect}");
    assert_eq!(
        form["scope"],
        "offline_access https://outlook.office.com/IMAP.AccessAsUser.All https://outlook.office.com/SMTP.Send"
    );
    assert!(accounts(&fx).is_empty(), "nothing is saved when the servers can't be reached");
    assert!(fx.secrets.get_oauth(1).is_err());
}

#[tokio::test]
async fn oauth_sign_in_declined_in_the_browser() {
    let mock = MockOAuth::start().await;
    let fx = with_mock(&mock);
    mock.deny_next();
    let browser = Browser::new();
    let e = fx.engine.add_oauth_account(input("sam@example.org"), OAuthProvider::Microsoft, browser.opener()).await;
    assert_eq!(e.unwrap_err().to_string(), "Sign-in didn't finish: access_denied: The user declined to sign in.");
    let (_, page) = browser.landed().await;
    assert!(page.contains("You can close this tab and return to OtherLook"), "{page}");
    assert_eq!(mock.exchanges(), 0);
}

#[tokio::test]
async fn oauth_sign_in_times_out_or_is_cancelled() {
    let mock = MockOAuth::start().await;
    let fx = with_mock(&mock);
    // A browser that never comes back.
    let nowhere: oauth::OpenUrl = std::sync::Arc::new(|_| Ok(()));
    fx.engine.set_sign_in_timeout(Duration::from_secs(1));
    let e = fx.engine.add_oauth_account(input("sam@example.org"), OAuthProvider::Microsoft, nowhere.clone()).await;
    let e = e.unwrap_err().to_string();
    assert!(e.starts_with("Sign-in timed out: nothing came back from Microsoft"), "{e}");

    fx.engine.set_sign_in_timeout(Duration::from_secs(60));
    let engine = &fx.engine;
    let (r, _) = tokio::join!(engine.add_oauth_account(input("sam@example.org"), OAuthProvider::Microsoft, nowhere), async {
        tokio::time::sleep(Duration::from_millis(300)).await;
        engine.cancel_sign_in();
    });
    assert_eq!(r.unwrap_err().to_string(), "Sign-in cancelled.");
    assert!(accounts(&fx).is_empty());
}

/// The provider refuses the refresh token (invalid_grant): the account shows it needs
/// signing in and stops, with no retries of its own, until the user asks.
#[tokio::test]
async fn oauth_refused_refresh_token_stops_the_account() {
    let mock = MockOAuth::start().await;
    let fx = with_mock(&mock);
    let account = fx.with(|s| {
        let a = s.insert_account(&input("sam@example.org")).unwrap();
        s.set_account_auth(a.id, &microsoft(&["offline_access"])).unwrap();
        s.get_account(a.id).unwrap()
    });
    assert!(matches!(account.auth, AuthMethod::OAuth2 { provider: OAuthProvider::Microsoft, .. }));
    fx.secrets.set_oauth(account.id, "rt-the-provider-never-issued").unwrap();

    let mut events = fx.engine.subscribe();
    fx.engine.start();
    let needs_sign_in = |e: &EngineEvent| {
        matches!(e, EngineEvent::SyncStatus { account_id, status: SyncState::Error { message } }
            if *account_id == account.id
                && message.starts_with("The Microsoft sign-in for sam@example.org has expired or was withdrawn (invalid_grant: AADSTS50173")
                && message.ends_with("Choose Sign in again in Options > Accounts."))
    };
    wait_event(&mut events, 15, needs_sign_in).await;
    assert_eq!(mock.refreshes(), 1);
    let form = &mock.token_forms()[0];
    assert_eq!((form["grant_type"].as_str(), form["refresh_token"].as_str()), ("refresh_token", "rt-the-provider-never-issued"));
    assert_eq!(form["scope"], "offline_access");

    // Longer than the shortest reconnect backoff (5 s), and a background nudge: no retries.
    fx.engine.nudge_sync(Some(account.id));
    tokio::time::sleep(Duration::from_secs(7)).await;
    assert_eq!(mock.refreshes(), 1, "a refused sign-in is not retried by itself");

    // The user's "try again" tries once.
    fx.engine.sync_now(Some(account.id));
    wait_event(&mut events, 15, needs_sign_in).await;
    assert_eq!(mock.refreshes(), 2);

    // Without any refresh token it says so too.
    fx.secrets.delete_oauth(account.id).unwrap();
    fx.engine.sync_now(Some(account.id));
    wait_event(&mut events, 15, |e| {
        matches!(e, EngineEvent::SyncStatus { status: SyncState::Error { message }, .. }
            if message == "sam@example.org isn't signed in to Microsoft. Choose Sign in again in Options > Accounts.")
    })
    .await;
    assert_eq!(mock.refreshes(), 2);
}

// ------------------------------------------------- against Dovecot's oauth2 passdb

/// Signs in through the mock and adds an account on the oauth Dovecot, then starts the
/// engine and waits for the first sync.
async fn signed_in(fx: &Fixture, email: &str) -> Account {
    let browser = Browser::new();
    let mut events = fx.engine.subscribe();
    let account = fx.engine.add_oauth_account(input(email), OAuthProvider::Microsoft, browser.opener()).await.unwrap();
    fx.engine.start();
    wait_event(&mut events, 30, |e| {
        matches!(e, EngineEvent::SyncStatus { account_id, status: SyncState::Idle { .. } } if *account_id == account.id)
    })
    .await;
    account
}

fn draft(account_id: i64, to: &str, subject: &str) -> Draft {
    Draft {
        account_id,
        to: vec![Address { name: None, email: to.into() }],
        subject: subject.into(),
        body_html: "<p>Sample text.</p>".into(),
        body_text: "Sample text.".into(),
        ..Default::default()
    }
}

#[tokio::test]
async fn oauth_account_syncs_and_sends_with_xoauth2() {
    if !dovecot() {
        return;
    }
    let mock = MockOAuth::start().await;
    let fx = with_mock(&mock);
    let me = user("oauth");
    // Mail waiting before the account is added.
    OS.append(&me, "INBOX", "Welcome sample", "Sample text.").await;

    let account = signed_in(&fx, &me).await;
    assert_eq!((mock.exchanges(), mock.pkce_failures()), (1, 0));
    assert!(matches!(&account.auth, AuthMethod::OAuth2 { provider: OAuthProvider::Microsoft, client_id, tenant: None, .. } if client_id == CLIENT_ID));
    // The refresh token is in the keychain, under its own entry; no password is.
    assert_eq!(mock.live_refresh_tokens(), vec![fx.secrets.get_oauth(account.id).unwrap()]);
    assert!(fx.secrets.get(account.id).is_err());
    // And nowhere in the database.
    let rt = fx.secrets.get_oauth(account.id).unwrap();
    let db = std::fs::read(&fx.db).unwrap();
    assert!(!db.windows(rt.len()).any(|w| w == rt.as_bytes()), "the refresh token is not in SQLite");

    let inbox = fx.role(account.id, FolderRole::Inbox).unwrap();
    assert_eq!(fx.messages(inbox.id).iter().map(|m| m.subject.as_str()).collect::<Vec<_>>(), vec!["Welcome sample"]);

    // New mail arrives (IDLE on its own XOAUTH2 connection).
    OS.append(&me, "INBOX", "Second sample", "More sample text.").await;
    wait_until(20, "the second message", || fx.messages(inbox.id).len() == 2).await;

    // Sending: XOAUTH2 at submission, relayed to the main Dovecot; Sent copy over IMAP.
    let them = user("rcpt");
    fx.engine.send(draft(account.id, &them, "Sent with a token")).await.unwrap();
    wait_server(20, "delivery to the recipient", || async {
        DC.subjects(&them, "INBOX").await.iter().any(|(s, _)| s == "Sent with a token")
    })
    .await;
    assert!(OS.subjects(&me, "Sent").await.iter().any(|(s, _)| s == "Sent with a token"));
    // The first token served everything: no refresh yet.
    assert_eq!(mock.refreshes(), 0);
}

/// Access tokens that live 302 s are within the 5-minute refresh margin 2 s later: the next
/// connection refreshes first. With rotation on, the new refresh token replaces the old one.
#[tokio::test]
async fn oauth_token_refreshed_before_it_expires() {
    if !dovecot() {
        return;
    }
    let mock = MockOAuth::start().await;
    mock.set_expires_in(302);
    mock.set_rotate(true);
    let fx = with_mock(&mock);
    let me = user("expiry");
    let account = signed_in(&fx, &me).await;
    let first_rt = fx.secrets.get_oauth(account.id).unwrap();
    assert_eq!(mock.refreshes(), 0);

    tokio::time::sleep(Duration::from_millis(2500)).await;
    fx.engine.send(draft(account.id, &user("rcpt"), "After a refresh")).await.unwrap();
    assert!(mock.refreshes() >= 1, "the token near expiry was refreshed before use");
    let form = mock.token_forms().into_iter().find(|f| f["grant_type"] == "refresh_token").unwrap();
    assert_eq!((form["client_id"].as_str(), form["refresh_token"].as_str()), (CLIENT_ID, first_rt.as_str()));
    assert!(form["scope"].contains("https://outlook.office.com/SMTP.Send"));
    // Rotated: the keychain holds the one the provider still accepts.
    let now_rt = fx.secrets.get_oauth(account.id).unwrap();
    assert_ne!(now_rt, first_rt);
    assert_eq!(mock.live_refresh_tokens(), vec![now_rt]);
    assert!(OS.subjects(&me, "Sent").await.iter().any(|(s, _)| s == "After a refresh"));
}

/// The server refuses an access token (here: signed with the wrong key, like a revoked one):
/// a new one is fetched and the sign-in tried once more, for SMTP and for IMAP.
#[tokio::test]
async fn oauth_refused_token_is_replaced_once() {
    if !dovecot() {
        return;
    }
    let mock = MockOAuth::start().await;
    // Tokens live 306 s: within the 300 s margin 6 s on, and good for 6 s after a refresh.
    mock.set_expires_in(306);
    let fx = with_mock(&mock);
    let me = user("refused");
    let account = signed_in(&fx, &me).await;

    // SMTP: the refresh hands out a bad token; AUTH fails; the next one is good.
    tokio::time::sleep(Duration::from_millis(6200)).await;
    mock.set_bad_tokens(1);
    fx.engine.send(draft(account.id, &user("rcpt"), "Second token")).await.unwrap();
    assert_eq!(mock.refreshes(), 2);

    // IMAP: the same, on a new connection (creating a folder opens one).
    tokio::time::sleep(Duration::from_millis(6200)).await;
    mock.set_bad_tokens(1);
    let before = mock.refreshes();
    fx.engine.create_folder(account.id, None, "Projects").await.unwrap();
    assert_eq!(mock.refreshes(), before + 2);
    assert!(OS.folders(&me).await.contains("Projects"));

    // Refused even when new: that needs the user (no loop of refreshes).
    tokio::time::sleep(Duration::from_millis(6200)).await;
    mock.set_bad_tokens(2);
    let before = mock.refreshes();
    let e = fx.engine.create_folder(account.id, None, "Later").await.unwrap_err().to_string();
    assert!(e.contains("refused the sign-in") && e.contains("Sign in again"), "{e}");
    assert_eq!(mock.refreshes(), before + 2);
}

/// Signed out at the provider (every refresh token revoked) while connected: once the
/// server drops the session, the account can't get a new token and stops with "Sign in
/// again". Signing in again (Options > Accounts) brings it back.
#[tokio::test]
async fn oauth_revoked_sign_in_then_signing_in_again() {
    if !dovecot() {
        return;
    }
    let mock = MockOAuth::start().await;
    mock.set_expires_in(302);
    let fx = with_mock(&mock);
    let me = user("revoked");
    let account = signed_in(&fx, &me).await;

    mock.revoke_all();
    tokio::time::sleep(Duration::from_millis(2500)).await;
    let mut events = fx.engine.subscribe();
    // Exchange Online ends sessions whose token has expired; here the server kicks them.
    let kicked = std::process::Command::new("docker")
        .args(["exec", "otherlook-dovecot-oauth", "doveadm", "kick", &me])
        .output()
        .expect("docker");
    assert!(kicked.status.success(), "doveadm kick: {}", String::from_utf8_lossy(&kicked.stderr));
    let message = match wait_event(&mut events, 30, |e| {
        matches!(e, EngineEvent::SyncStatus { account_id, status: SyncState::Error { .. } } if *account_id == account.id)
    })
    .await
    {
        EngineEvent::SyncStatus { status: SyncState::Error { message }, .. } => message,
        _ => unreachable!(),
    };
    assert!(message.contains("invalid_grant") && message.ends_with("Choose Sign in again in Options > Accounts."), "{message}");
    let refreshes = mock.refreshes();

    // Sign in again: a new grant, and the account syncs once more.
    OS.append(&me, "INBOX", "While signed out", "Sample text.").await;
    let browser = Browser::new();
    fx.engine.reauthorize_account(account.id, browser.opener()).await.unwrap();
    assert_eq!(mock.exchanges(), 2);
    assert_eq!(mock.live_refresh_tokens(), vec![fx.secrets.get_oauth(account.id).unwrap()]);
    let inbox = fx.role(account.id, FolderRole::Inbox).unwrap();
    wait_until(30, "mail after signing in again", || {
        fx.messages(inbox.id).iter().any(|m| m.subject == "While signed out")
    })
    .await;
    assert_eq!(mock.refreshes(), refreshes, "the new sign-in's token is used as it is");
}

/// An OAuth2 account's token only goes over verified TLS: "accept invalid certificates" in
/// its settings is ignored, so the oauth Dovecot's self-signed certificate is refused
/// before any token is sent, and nothing is saved.
#[tokio::test]
async fn oauth_token_never_goes_over_unverified_tls() {
    if !dovecot() {
        return;
    }
    let mock = MockOAuth::start().await;
    let fx = with_mock(&mock);
    fx.engine.set_oauth_mail_servers(OAuthProvider::Microsoft, oauth_dovecot(false));
    let me = user("verified");
    let lax = AccountInput { accept_invalid_certs: true, ..input(&me) };
    let e = fx.engine.add_oauth_account(lax, OAuthProvider::Microsoft, Browser::new().opener()).await.unwrap_err().to_string();
    assert!(e.to_lowercase().contains("certificate"), "{e}");
    assert_eq!(mock.exchanges(), 1, "signed in, then refused at the mail server");
    assert!(accounts(&fx).is_empty());
}

/// A password account can't be "signed in again".
#[tokio::test]
async fn oauth_reauthorize_is_only_for_oauth_accounts() {
    let mock = MockOAuth::start().await;
    let fx = with_mock(&mock);
    let id = fx.with(|s| s.insert_account(&input("sam@example.org")).unwrap().id);
    let e = fx.engine.reauthorize_account(id, Browser::new().opener()).await.unwrap_err().to_string();
    assert_eq!(e, "sam@example.org signs in with a password, not a sign-in app.");
}
