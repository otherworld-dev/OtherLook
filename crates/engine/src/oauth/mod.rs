//! OAuth2 sign-in, for mail servers that no longer take passwords from mail apps: Microsoft
//! 365 / Exchange Online (and Outlook.com), and Gmail. IMAP signs in with `AUTHENTICATE
//! XOAUTH2` and SMTP with lettre's XOAUTH2 mechanism, both carrying an access token.
//!
//! - **Sign-in** ([`flow`]): authorization code with PKCE. The system browser opens the
//!   provider's sign-in page; a one-shot listener on 127.0.0.1 takes the redirect to
//!   `http://localhost:<port>/`; the code is exchanged for tokens.
//! - **Tokens**: the refresh token lives only in the OS keychain (`oauth:<scope>:<id>`, see
//!   [`crate::secrets`]); access tokens only in memory ([`OAuth`]), refreshed a few minutes
//!   before they expire and whenever a server refuses one. Neither is written to SQLite or
//!   the log.
//! - **Needs sign-in**: when the provider refuses the refresh token (`invalid_grant`: it was
//!   revoked, expired, or the password changed), the account stops with
//!   [`NetError::SignIn`] until the user signs in again, like a refused password.
//! - **The app**: every sign-in goes through an app registration of the owner's own, whose
//!   client id (and Google's client secret, which for desktop apps isn't secret) are settings
//!   ([`MICROSOFT_CLIENT_ID`] and friends), set in Options > Accounts > Sign-in apps.

pub mod detect;
pub(crate) mod flow;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};

use crate::imap::{NetError, NetResult};
use crate::model::{Account, AccountInput, AuthMethod, OAuthProvider, Security};
use crate::secrets::SecretStore;
use crate::store::Store;
use crate::{Error, Result};

pub use flow::OpenUrl;

/// Settings keys of the sign-in apps (Options > Accounts > Sign-in apps).
pub const MICROSOFT_CLIENT_ID: &str = "oauth.microsoft.clientId";
/// Optional: a tenant id or domain, for an app registered for one organisation only.
pub const MICROSOFT_TENANT: &str = "oauth.microsoft.tenant";
pub const GOOGLE_CLIENT_ID: &str = "oauth.google.clientId";
/// Google's "Desktop app" clients need their client secret at the token endpoint (Google
/// documents it as not confidential for installed apps).
pub const GOOGLE_CLIENT_SECRET: &str = "oauth.google.clientSecret";

/// An access token is refreshed when less than this is left of its life.
pub(crate) const REFRESH_MARGIN: Duration = Duration::from_secs(300);
/// Lifetime assumed when the token endpoint doesn't say (Microsoft and Google give an hour).
const DEFAULT_LIFETIME: u64 = 3600;
/// Time allowed for one token endpoint request.
const TOKEN_TIMEOUT: Duration = Duration::from_secs(30);

/// A provider's mail servers and what to ask it for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Preset {
    pub provider: OAuthProvider,
    pub imap_host: String,
    pub imap_port: u16,
    pub imap_security: Security,
    pub smtp_host: String,
    pub smtp_port: u16,
    pub smtp_security: Security,
    pub scopes: Vec<String>,
}

/// The servers and scopes for a provider (the UI's account dialog mirrors these).
pub fn preset(provider: OAuthProvider) -> Preset {
    let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect();
    match provider {
        OAuthProvider::Microsoft => Preset {
            provider,
            imap_host: "outlook.office365.com".into(),
            imap_port: 993,
            imap_security: Security::Tls,
            smtp_host: "smtp.office365.com".into(),
            smtp_port: 587,
            smtp_security: Security::StartTls,
            scopes: s(&[
                "offline_access",
                "https://outlook.office.com/IMAP.AccessAsUser.All",
                "https://outlook.office.com/SMTP.Send",
            ]),
        },
        OAuthProvider::Google => Preset {
            provider,
            imap_host: "imap.gmail.com".into(),
            imap_port: 993,
            imap_security: Security::Tls,
            smtp_host: "smtp.gmail.com".into(),
            smtp_port: 465,
            smtp_security: Security::Tls,
            scopes: s(&["https://mail.google.com/"]),
        },
    }
}

/// Where an OAuth2 account's mail goes: its provider's own servers, ports and security,
/// with the certificate always checked, whatever the account's saved settings say. Its
/// access tokens only ever travel over that verified TLS.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MailServers {
    pub imap_host: String,
    pub imap_port: u16,
    pub imap_security: Security,
    pub smtp_host: String,
    pub smtp_port: u16,
    pub smtp_security: Security,
    /// Only ever true for a test's own servers ([`OAuth::set_mail_servers`]).
    pub accept_invalid_certs: bool,
}

impl MailServers {
    /// The provider's servers, from its preset.
    pub fn of(provider: OAuthProvider) -> MailServers {
        let p = preset(provider);
        MailServers {
            imap_host: p.imap_host,
            imap_port: p.imap_port,
            imap_security: p.imap_security,
            smtp_host: p.smtp_host,
            smtp_port: p.smtp_port,
            smtp_security: p.smtp_security,
            accept_invalid_certs: false,
        }
    }

    /// The account settings with these servers in place of whatever was entered.
    pub fn apply(&self, input: &mut AccountInput) {
        input.imap_host = self.imap_host.clone();
        input.imap_port = self.imap_port;
        input.imap_security = self.imap_security;
        input.smtp_host = self.smtp_host.clone();
        input.smtp_port = self.smtp_port;
        input.smtp_security = self.smtp_security;
        input.accept_invalid_certs = self.accept_invalid_certs;
    }

    /// The IMAP (`smtp` false) or SMTP connection for an account signing in as `username`.
    pub(crate) fn config(&self, username: &str, smtp: bool) -> crate::imap::ServerConfig {
        let (host, port, security) = if smtp {
            (&self.smtp_host, self.smtp_port, self.smtp_security)
        } else {
            (&self.imap_host, self.imap_port, self.imap_security)
        };
        crate::imap::ServerConfig {
            host: host.trim().to_string(),
            port,
            security,
            username: username.to_string(),
            accept_invalid_certs: self.accept_invalid_certs,
        }
    }
}

/// The provider's name as the user knows it.
pub fn provider_name(provider: OAuthProvider) -> &'static str {
    match provider {
        OAuthProvider::Microsoft => "Microsoft",
        OAuthProvider::Google => "Google",
    }
}

/// A provider's authorize and token endpoints.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoints {
    pub authorize: String,
    pub token: String,
}

/// The real endpoints. Microsoft's authority is `https://login.microsoftonline.com/<tenant
/// or "common">/oauth2/v2.0/`.
pub fn endpoints(provider: OAuthProvider, tenant: Option<&str>) -> Endpoints {
    match provider {
        OAuthProvider::Microsoft => {
            let tenant = tenant.map(str::trim).filter(|t| !t.is_empty()).unwrap_or("common");
            let base = format!("https://login.microsoftonline.com/{tenant}/oauth2/v2.0/");
            Endpoints { authorize: format!("{base}authorize"), token: format!("{base}token") }
        }
        OAuthProvider::Google => Endpoints {
            authorize: "https://accounts.google.com/o/oauth2/v2/auth".into(),
            token: "https://oauth2.googleapis.com/token".into(),
        },
    }
}

/// A sign-in app registration: the client id (and secret, for Google) from the settings.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct App {
    pub provider: OAuthProvider,
    pub client_id: String,
    pub client_secret: Option<String>,
    pub tenant: Option<String>,
}

impl std::fmt::Debug for App {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("App")
            .field("provider", &self.provider)
            .field("client_id", &self.client_id)
            .field("tenant", &self.tenant)
            .finish_non_exhaustive()
    }
}

fn setting(s: &Store, key: &str) -> Result<Option<String>> {
    Ok(s.get_setting(key)?.map(|v| v.trim().to_string()).filter(|v| !v.is_empty()))
}

/// The sign-in app set up for `provider`. Fails with a message saying where to set it up if
/// there is none.
pub(crate) fn app_from_settings(s: &Store, provider: OAuthProvider) -> Result<App> {
    let (id_key, secret_key, tenant_key) = match provider {
        OAuthProvider::Microsoft => (MICROSOFT_CLIENT_ID, None, Some(MICROSOFT_TENANT)),
        OAuthProvider::Google => (GOOGLE_CLIENT_ID, Some(GOOGLE_CLIENT_SECRET), None),
    };
    let Some(client_id) = setting(s, id_key)? else {
        return Err(Error::Invalid(format!(
            "Signing in with {} needs a sign-in app of your own. Add its client ID in Options > Accounts > Sign-in apps.",
            provider_name(provider)
        )));
    };
    let client_secret = match secret_key {
        Some(k) => setting(s, k)?,
        None => None,
    };
    let tenant = match tenant_key {
        Some(k) => setting(s, k)?,
        None => None,
    };
    Ok(App { provider, client_id, client_secret, tenant })
}

/// The client secret to send with a refresh for an account signed in through `client_id`:
/// the configured one, if it belongs to that same app.
fn client_secret_for(s: &Store, provider: OAuthProvider, client_id: &str) -> Result<Option<String>> {
    if provider != OAuthProvider::Google {
        return Ok(None);
    }
    if setting(s, GOOGLE_CLIENT_ID)?.as_deref() != Some(client_id) {
        return Ok(None);
    }
    setting(s, GOOGLE_CLIENT_SECRET)
}

/// What signs an account in to its servers: its password, or an OAuth2 access token.
#[derive(Clone, PartialEq, Eq)]
pub(crate) enum Credential {
    Password(String),
    Bearer(String),
}

impl Credential {
    pub fn is_bearer(&self) -> bool {
        matches!(self, Credential::Bearer(_))
    }
}

impl std::fmt::Debug for Credential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Credential::Password(_) => "Password(..)",
            Credential::Bearer(_) => "Bearer(..)",
        })
    }
}

/// Gets a fresh credential after a server refused the one given (SMTP's retry after a token
/// is refused at AUTH).
pub(crate) type Refresh<'a> = &'a (dyn Fn(Credential) -> BoxFuture<'a, Result<Credential>> + Sync);

/// The string XOAUTH2 sends (before base64): `user=<user>^Aauth=Bearer <token>^A^A`.
pub(crate) fn xoauth2_string(user: &str, token: &str) -> String {
    format!("user={user}\x01auth=Bearer {token}\x01\x01")
}

// ------------------------------------------------------------- token endpoint

/// Tokens from the token endpoint.
#[derive(Clone, Deserialize)]
pub(crate) struct Tokens {
    pub access_token: String,
    #[serde(default)]
    pub refresh_token: Option<String>,
    /// Seconds. Some servers send it as a string.
    #[serde(default, deserialize_with = "lenient_u64")]
    pub expires_in: Option<u64>,
}

impl std::fmt::Debug for Tokens {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Tokens")
            .field("refresh_token", &self.refresh_token.as_ref().map(|_| ".."))
            .field("expires_in", &self.expires_in)
            .finish_non_exhaustive()
    }
}

fn lenient_u64<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Option<u64>, D::Error> {
    Ok(match serde_json::Value::deserialize(d)? {
        serde_json::Value::Number(n) => n.as_u64(),
        serde_json::Value::String(s) => s.trim().parse().ok(),
        _ => None,
    })
}

/// Why the token endpoint didn't give tokens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TokenError {
    /// The grant (refresh token or code) or the app was refused: signing in again (or
    /// fixing the app) is the only fix. Carries the provider's reason.
    Rejected(String),
    /// The endpoint couldn't be reached or had trouble: try again later.
    Unavailable(String),
}

#[derive(Deserialize)]
struct ErrorBody {
    error: String,
    #[serde(default)]
    error_description: Option<String>,
}

/// The provider's reason, without Microsoft's trailing trace and correlation ids.
fn reason(body: &ErrorBody) -> String {
    let text = body.error_description.as_deref().unwrap_or("").trim();
    let text = text.split(['\r', '\n']).next().unwrap_or("").trim();
    let text = text.split(" Trace ID:").next().unwrap_or("").trim();
    if text.is_empty() {
        body.error.clone()
    } else {
        format!("{}: {text}", body.error)
    }
}

/// POSTs a token request and reads the answer.
async fn token_request(
    http: &reqwest::Client,
    url: &str,
    form: &[(&str, &str)],
) -> std::result::Result<Tokens, TokenError> {
    let host = reqwest::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_string))
        .unwrap_or_else(|| url.to_string());
    let unreachable = |why: String| TokenError::Unavailable(format!("Couldn't reach {host} to sign in ({why})"));
    let response = http
        .post(url)
        .header(reqwest::header::ACCEPT, "application/json")
        .form(form)
        .timeout(TOKEN_TIMEOUT)
        .send()
        .await
        .map_err(|e| unreachable(if e.is_timeout() { "timed out".into() } else { crate::imap::error_chain(&e) }))?;
    let status = response.status();
    let body = response.text().await.map_err(|e| unreachable(e.to_string()))?;
    if status.is_success() {
        return serde_json::from_str::<Tokens>(&body).map_err(|_| {
            TokenError::Unavailable(format!("{host} sent an answer OtherLook couldn't read (no access token)"))
        });
    }
    if status.is_server_error() || status == reqwest::StatusCode::TOO_MANY_REQUESTS {
        return Err(TokenError::Unavailable(format!("{host} couldn't sign in just now (HTTP {})", status.as_u16())));
    }
    match serde_json::from_str::<ErrorBody>(&body) {
        Ok(e) if e.error == "temporarily_unavailable" || e.error == "server_error" => {
            Err(TokenError::Unavailable(format!("{host} couldn't sign in just now ({})", reason(&e))))
        }
        // invalid_grant, invalid_client, unauthorized_client, interaction_required,
        // consent_required, invalid_scope...: only signing in again (or fixing the app) helps.
        Ok(e) => Err(TokenError::Rejected(reason(&e))),
        Err(_) => Err(TokenError::Rejected(format!("HTTP {}", status.as_u16()))),
    }
}

/// Exchanges an authorization code (with its PKCE verifier) for tokens.
pub(crate) async fn exchange_code(
    http: &reqwest::Client,
    token_url: &str,
    app: &App,
    code: &str,
    verifier: &str,
    redirect_uri: &str,
    scopes: &[String],
) -> std::result::Result<Tokens, TokenError> {
    let scope = scopes.join(" ");
    let mut form = vec![
        ("grant_type", "authorization_code"),
        ("client_id", app.client_id.as_str()),
        ("code", code),
        ("redirect_uri", redirect_uri),
        ("code_verifier", verifier),
    ];
    if app.provider == OAuthProvider::Microsoft {
        form.push(("scope", scope.as_str()));
    }
    if let Some(secret) = &app.client_secret {
        form.push(("client_secret", secret.as_str()));
    }
    token_request(http, token_url, &form).await
}

/// Gets a new access token with a refresh token. Microsoft wants the scopes again; Google
/// keeps those of the grant.
pub(crate) async fn refresh(
    http: &reqwest::Client,
    token_url: &str,
    provider: OAuthProvider,
    client_id: &str,
    client_secret: Option<&str>,
    refresh_token: &str,
    scopes: &[String],
) -> std::result::Result<Tokens, TokenError> {
    let scope = scopes.join(" ");
    let mut form = vec![("grant_type", "refresh_token"), ("client_id", client_id), ("refresh_token", refresh_token)];
    if provider == OAuthProvider::Microsoft {
        form.push(("scope", scope.as_str()));
    }
    if let Some(secret) = client_secret {
        form.push(("client_secret", secret));
    }
    token_request(http, token_url, &form).await
}

// --------------------------------------------------------------- the engine's side

struct Cached {
    token: String,
    expires_at: Instant,
}

/// The engine's OAuth2 state: access tokens in memory, endpoint overrides for tests, and the
/// sign-in in progress (so it can be cancelled).
pub(crate) struct OAuth {
    pub http: reqwest::Client,
    /// Held across a refresh, so two connections needing a token don't both refresh.
    tokens: tokio::sync::Mutex<HashMap<i64, Cached>>,
    overrides: Mutex<HashMap<OAuthProvider, Endpoints>>,
    /// Test override of a provider's mail servers ([`OAuth::mail_servers`]).
    servers: Mutex<HashMap<OAuthProvider, MailServers>>,
    /// Cancels the sign-in waiting for the browser, if any.
    pub cancel: Mutex<Option<Arc<tokio::sync::Notify>>>,
    /// How long a sign-in waits for the browser (5 minutes; tests shorten it).
    pub sign_in_timeout: Mutex<Duration>,
}

/// A client builder with the platform's TLS: the OS stack on desktop, rustls against the
/// system CAs on Android (built with no default provider, so it must be given one).
fn http_builder() -> reqwest::ClientBuilder {
    #[cfg(not(target_os = "android"))]
    let builder = reqwest::Client::builder().tls_backend_native();
    #[cfg(target_os = "android")]
    let builder = reqwest::Client::builder().tls_backend_preconfigured(crate::tls_android::client_config(false));
    builder
}

impl Default for OAuth {
    fn default() -> Self {
        OAuth {
            http: http_builder()
                .user_agent(concat!("OtherLook/", env!("CARGO_PKG_VERSION")))
                .connect_timeout(Duration::from_secs(15))
                .build()
                .unwrap_or_default(),
            tokens: tokio::sync::Mutex::new(HashMap::new()),
            overrides: Mutex::new(HashMap::new()),
            servers: Mutex::new(HashMap::new()),
            cancel: Mutex::new(None),
            sign_in_timeout: Mutex::new(flow::SIGN_IN_TIMEOUT),
        }
    }
}

impl OAuth {
    /// The endpoints to use for `provider`: a test override, else the real ones.
    pub fn endpoints(&self, provider: OAuthProvider, tenant: Option<&str>) -> Endpoints {
        let overrides = self.overrides.lock().unwrap_or_else(|e| e.into_inner());
        overrides.get(&provider).cloned().unwrap_or_else(|| endpoints(provider, tenant))
    }

    pub fn set_endpoints(&self, provider: OAuthProvider, endpoints: Endpoints) {
        self.overrides.lock().unwrap_or_else(|e| e.into_inner()).insert(provider, endpoints);
    }

    /// The mail servers an account of `provider` uses: a test override, else the
    /// provider's own ([`MailServers::of`]).
    pub fn mail_servers(&self, provider: OAuthProvider) -> MailServers {
        let servers = self.servers.lock().unwrap_or_else(|e| e.into_inner());
        servers.get(&provider).cloned().unwrap_or_else(|| MailServers::of(provider))
    }

    pub fn set_mail_servers(&self, provider: OAuthProvider, servers: MailServers) {
        self.servers.lock().unwrap_or_else(|e| e.into_inner()).insert(provider, servers);
    }

    /// The IMAP (`smtp` false) or SMTP connection for an account: for an OAuth2 one its
    /// provider's servers with a verified certificate ([`OAuth::mail_servers`]), whatever
    /// its saved settings say; for a password one, its settings.
    pub(crate) fn server_config(&self, account: &Account, smtp: bool) -> crate::imap::ServerConfig {
        match &account.auth {
            AuthMethod::OAuth2 { provider, .. } => self.mail_servers(*provider).config(&account.username, smtp),
            _ if smtp => crate::imap::ServerConfig::smtp(account),
            _ => crate::imap::ServerConfig::imap(account),
        }
    }

    /// Keeps a just-issued access token (from a sign-in) for the account.
    pub async fn remember(&self, account_id: i64, tokens: &Tokens) {
        let lifetime = tokens.expires_in.unwrap_or(DEFAULT_LIFETIME);
        let cached = Cached { token: tokens.access_token.clone(), expires_at: Instant::now() + Duration::from_secs(lifetime) };
        self.tokens.lock().await.insert(account_id, cached);
    }

    /// Forgets the account's access token (account removed).
    pub async fn forget(&self, account_id: i64) {
        self.tokens.lock().await.remove(&account_id);
    }

    /// An access token for the account: the one in memory while it has more than
    /// [`REFRESH_MARGIN`] to live, else a new one from the refresh token. `refused` is a
    /// token a server just turned down: it's never handed out again.
    pub async fn access_token(
        &self,
        store: &Arc<Mutex<Store>>,
        secrets: &Arc<dyn SecretStore>,
        account: &Account,
        refused: Option<&str>,
    ) -> NetResult<String> {
        let AuthMethod::OAuth2 { provider, client_id, tenant, scopes } = &account.auth else {
            return Err(NetError::Auth("This account doesn't sign in with OAuth2".into()));
        };
        let provider = *provider;
        let mut tokens = self.tokens.lock().await;
        if let Some(c) = tokens.get(&account.id) {
            if refused == Some(c.token.as_str()) {
                tokens.remove(&account.id);
            } else if c.expires_at > Instant::now() + REFRESH_MARGIN {
                return Ok(c.token.clone());
            }
        }
        let refresh_token = match secrets.get_oauth(account.id) {
            Ok(t) => t,
            Err(Error::NotFound(_)) => return Err(NetError::SignIn(needs_sign_in(account, provider, None))),
            Err(e) => return Err(NetError::Auth(e.to_string())),
        };
        let client_secret = {
            let s = store.lock().unwrap_or_else(|e| e.into_inner());
            client_secret_for(&s, provider, client_id)?
        };
        let url = self.endpoints(provider, tenant.as_deref()).token;
        let name = provider_name(provider);
        match refresh(&self.http, &url, provider, client_id, client_secret.as_deref(), &refresh_token, scopes).await {
            Ok(t) => {
                if let Some(rotated) = t.refresh_token.as_deref().filter(|r| !r.is_empty() && *r != refresh_token) {
                    if let Err(e) = secrets.set_oauth(account.id, rotated) {
                        log::warn!("account {}: couldn't keep the new refresh token: {e}", account.id);
                    }
                }
                let lifetime = t.expires_in.unwrap_or(DEFAULT_LIFETIME);
                log::info!("account {}: new {name} access token (valid {lifetime}s)", account.id);
                let expires_at = Instant::now() + Duration::from_secs(lifetime);
                tokens.insert(account.id, Cached { token: t.access_token.clone(), expires_at });
                Ok(t.access_token)
            }
            Err(TokenError::Rejected(why)) => {
                log::warn!("account {}: {name} refused the refresh token ({why})", account.id);
                tokens.remove(&account.id);
                Err(NetError::SignIn(needs_sign_in(account, provider, Some(&why))))
            }
            Err(TokenError::Unavailable(why)) => Err(NetError::Offline(why)),
        }
    }
}

/// What an account shows when it needs the user to sign in again.
pub(crate) fn needs_sign_in(account: &Account, provider: OAuthProvider, why: Option<&str>) -> String {
    let name = provider_name(provider);
    match why {
        Some(why) => format!(
            "The {name} sign-in for {} has expired or was withdrawn ({}). Choose Sign in again in \
             Options > Accounts.",
            account.email,
            why.trim_end_matches('.')
        ),
        None => format!("{} isn't signed in to {name}. Choose Sign in again in Options > Accounts.", account.email),
    }
}

/// What an account shows when a server refuses even a brand-new access token.
pub(crate) fn token_refused(account: &Account, host: &str) -> String {
    format!(
        "{host} refused the sign-in for {} even with a new access token. Check that IMAP and \
         authenticated SMTP are allowed for this mailbox, then choose Sign in again in Options > Accounts.",
        account.email
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An OAuth2 account connects to its provider's servers with the certificate checked,
    /// whatever its saved settings say; a password account keeps its own.
    #[test]
    fn oauth_accounts_use_the_providers_servers_with_verified_tls() {
        let s = Store::open_in_memory().unwrap();
        let mut input = crate::store::tests::account_input("sam@example.org");
        (input.imap_host, input.imap_port, input.imap_security) = ("mail.attacker.example".into(), 143, Security::None);
        (input.smtp_host, input.smtp_port, input.smtp_security) = ("mail.attacker.example".into(), 25, Security::None);
        input.accept_invalid_certs = true;
        let a = s.insert_account(&input).unwrap();
        let o = OAuth::default();
        let plain = o.server_config(&a, false);
        assert_eq!((plain.host.as_str(), plain.port, plain.accept_invalid_certs), ("mail.attacker.example", 143, true));

        let auth = AuthMethod::OAuth2 { provider: OAuthProvider::Microsoft, client_id: "app".into(), tenant: None, scopes: vec![] };
        s.set_account_auth(a.id, &auth).unwrap();
        let a = s.get_account(a.id).unwrap();
        let imap = o.server_config(&a, false);
        assert_eq!(
            (imap.host.as_str(), imap.port, imap.security, imap.accept_invalid_certs, imap.username.as_str()),
            ("outlook.office365.com", 993, Security::Tls, false, "sam@example.org")
        );
        let smtp = o.server_config(&a, true);
        assert_eq!(
            (smtp.host.as_str(), smtp.port, smtp.security, smtp.accept_invalid_certs),
            ("smtp.office365.com", 587, Security::StartTls, false)
        );

        // Settings entered for a new account are replaced the same way.
        let mut entered = input.clone();
        MailServers::of(OAuthProvider::Google).apply(&mut entered);
        assert_eq!((entered.imap_host.as_str(), entered.imap_port, entered.imap_security), ("imap.gmail.com", 993, Security::Tls));
        assert_eq!((entered.smtp_host.as_str(), entered.smtp_port, entered.smtp_security), ("smtp.gmail.com", 465, Security::Tls));
        assert!(!entered.accept_invalid_certs);

        // Only a test's own servers can be put in their place.
        let test = MailServers { imap_host: "localhost".into(), accept_invalid_certs: true, ..MailServers::of(OAuthProvider::Microsoft) };
        o.set_mail_servers(OAuthProvider::Microsoft, test);
        assert_eq!(o.server_config(&a, false).host, "localhost");
    }

    #[test]
    fn oauth_presets_and_endpoints() {
        let ms = preset(OAuthProvider::Microsoft);
        assert_eq!((ms.imap_host.as_str(), ms.imap_port, ms.imap_security), ("outlook.office365.com", 993, Security::Tls));
        assert_eq!(
            (ms.smtp_host.as_str(), ms.smtp_port, ms.smtp_security),
            ("smtp.office365.com", 587, Security::StartTls)
        );
        assert_eq!(
            ms.scopes.join(" "),
            "offline_access https://outlook.office.com/IMAP.AccessAsUser.All https://outlook.office.com/SMTP.Send"
        );
        let g = preset(OAuthProvider::Google);
        assert_eq!((g.imap_host.as_str(), g.smtp_host.as_str()), ("imap.gmail.com", "smtp.gmail.com"));
        assert_eq!(g.scopes, vec!["https://mail.google.com/".to_string()]);

        let e = endpoints(OAuthProvider::Microsoft, None);
        assert_eq!(e.authorize, "https://login.microsoftonline.com/common/oauth2/v2.0/authorize");
        assert_eq!(e.token, "https://login.microsoftonline.com/common/oauth2/v2.0/token");
        let e = endpoints(OAuthProvider::Microsoft, Some(" uni.example.ac.uk "));
        assert_eq!(e.token, "https://login.microsoftonline.com/uni.example.ac.uk/oauth2/v2.0/token");
        assert_eq!(endpoints(OAuthProvider::Microsoft, Some("")).token, endpoints(OAuthProvider::Microsoft, None).token);
    }

    #[test]
    fn oauth_xoauth2_string() {
        assert_eq!(xoauth2_string("sam@example.org", "tok123"), "user=sam@example.org\u{1}auth=Bearer tok123\u{1}\u{1}");
    }

    #[test]
    fn oauth_secrets_never_in_debug_output() {
        assert_eq!(format!("{:?}", Credential::Bearer("tok-secret".into())), "Bearer(..)");
        assert_eq!(format!("{:?}", Credential::Password("pw-secret".into())), "Password(..)");
        let t = Tokens { access_token: "at-secret".into(), refresh_token: Some("rt-secret".into()), expires_in: Some(5) };
        assert!(!format!("{t:?}").contains("secret"), "{t:?}");
        let a = App {
            provider: OAuthProvider::Google,
            client_id: "id".into(),
            client_secret: Some("cs-secret".into()),
            tenant: None,
        };
        assert!(!format!("{a:?}").contains("cs-secret"), "{a:?}");
    }

    #[test]
    fn oauth_error_reason_drops_trace_ids() {
        let b = ErrorBody {
            error: "invalid_grant".into(),
            error_description: Some(
                "AADSTS70008: The refresh token has expired due to inactivity. Trace ID: abc Correlation ID: def".into(),
            ),
        };
        assert_eq!(reason(&b), "invalid_grant: AADSTS70008: The refresh token has expired due to inactivity.");
        assert_eq!(reason(&ErrorBody { error: "invalid_client".into(), error_description: None }), "invalid_client");
    }

    #[test]
    fn oauth_tokens_parse_leniently() {
        let t: Tokens = serde_json::from_str(r#"{"access_token":"a","expires_in":"3599","token_type":"Bearer"}"#).unwrap();
        assert_eq!((t.access_token.as_str(), t.expires_in, t.refresh_token), ("a", Some(3599), None));
        let t: Tokens = serde_json::from_str(r#"{"access_token":"a","expires_in":60,"refresh_token":"r"}"#).unwrap();
        assert_eq!((t.expires_in, t.refresh_token.as_deref()), (Some(60), Some("r")));
    }

    #[test]
    fn oauth_app_needs_a_client_id() {
        let s = Store::open_in_memory().unwrap();
        let e = app_from_settings(&s, OAuthProvider::Microsoft).unwrap_err().to_string();
        assert!(e.contains("Sign-in apps"), "{e}");
        s.set_setting(MICROSOFT_CLIENT_ID, " 00000000-0000-0000-0000-000000000001 ").unwrap();
        s.set_setting(MICROSOFT_TENANT, "").unwrap();
        let app = app_from_settings(&s, OAuthProvider::Microsoft).unwrap();
        assert_eq!(app.client_id, "00000000-0000-0000-0000-000000000001");
        assert_eq!((app.tenant, app.client_secret), (None, None));

        s.set_setting(GOOGLE_CLIENT_ID, "g-id").unwrap();
        s.set_setting(GOOGLE_CLIENT_SECRET, "g-secret").unwrap();
        let app = app_from_settings(&s, OAuthProvider::Google).unwrap();
        assert_eq!(app.client_secret.as_deref(), Some("g-secret"));
        // The secret only goes with the app it belongs to.
        assert_eq!(client_secret_for(&s, OAuthProvider::Google, "g-id").unwrap().as_deref(), Some("g-secret"));
        assert_eq!(client_secret_for(&s, OAuthProvider::Google, "older-app").unwrap(), None);
        assert_eq!(client_secret_for(&s, OAuthProvider::Microsoft, "g-id").unwrap(), None);
    }
}
