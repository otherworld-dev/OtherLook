//! The sign-in itself: the authorization code flow with PKCE (RFC 7636), through the system
//! browser and a one-shot loopback listener (RFC 8252). The redirect URI is
//! `http://localhost:<port>/`, which Microsoft and Google both allow for desktop apps on any
//! port; the listener takes it on 127.0.0.1 (and [::1] where it can, as browsers may try
//! that first for "localhost"), checks `state`, and shows a page saying the tab can be closed.

use std::sync::Arc;
use std::time::Duration;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, Notify};

use super::{exchange_code, provider_name, App, Endpoints, TokenError, Tokens};
use crate::model::OAuthProvider;
use crate::{Error, Result};

/// How long a sign-in waits for the browser to come back.
pub(crate) const SIGN_IN_TIMEOUT: Duration = Duration::from_secs(300);
/// Time allowed for the browser to send its request once connected.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
/// The most of a request read (the redirect is a GET with a query of a few KB at most).
const MAX_REQUEST: usize = 16 * 1024;

/// Opens a URL in the user's browser. The app uses the opener plugin; tests drive a
/// "browser" of their own.
pub type OpenUrl = Arc<dyn Fn(&str) -> Result<()> + Send + Sync>;

/// A PKCE verifier and its S256 challenge.
pub(crate) struct Pkce {
    pub verifier: String,
    pub challenge: String,
}

/// `bytes` random bytes, base64url without padding.
pub(crate) fn random_token(bytes: usize) -> Result<String> {
    let mut buf = vec![0u8; bytes];
    getrandom::fill(&mut buf).map_err(|e| Error::Invalid(format!("Couldn't get random numbers for the sign-in: {e}")))?;
    Ok(URL_SAFE_NO_PAD.encode(buf))
}

pub(crate) fn challenge_for(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

/// A new verifier (43 characters from 32 random bytes) and its challenge.
pub(crate) fn pkce() -> Result<Pkce> {
    let verifier = random_token(32)?;
    let challenge = challenge_for(&verifier);
    Ok(Pkce { verifier, challenge })
}

/// The provider's sign-in page for this request.
pub(crate) fn authorize_url(
    authorize: &str,
    app: &App,
    redirect_uri: &str,
    scopes: &[String],
    state: &str,
    challenge: &str,
    login_hint: &str,
) -> Result<String> {
    let mut url = reqwest::Url::parse(authorize)
        .map_err(|e| Error::Invalid(format!("The sign-in address {authorize} isn't valid: {e}")))?;
    {
        let mut q = url.query_pairs_mut();
        q.append_pair("client_id", &app.client_id)
            .append_pair("response_type", "code")
            .append_pair("redirect_uri", redirect_uri)
            .append_pair("scope", &scopes.join(" "))
            .append_pair("state", state)
            .append_pair("code_challenge", challenge)
            .append_pair("code_challenge_method", "S256");
        if !login_hint.trim().is_empty() {
            q.append_pair("login_hint", login_hint.trim());
        }
        match app.provider {
            OAuthProvider::Microsoft => {
                q.append_pair("prompt", "select_account");
            }
            // A refresh token only comes with offline access, and only on consent.
            OAuthProvider::Google => {
                q.append_pair("access_type", "offline").append_pair("prompt", "consent");
            }
        }
    }
    Ok(url.into())
}

/// Runs a sign-in: opens the provider's page with `open`, waits (up to `timeout`, or until
/// `cancel`) for the browser to come back to the loopback listener, and exchanges the code.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn sign_in(
    http: &reqwest::Client,
    endpoints: &Endpoints,
    app: &App,
    scopes: &[String],
    login_hint: &str,
    open: &OpenUrl,
    cancel: &Notify,
    timeout: Duration,
) -> Result<Tokens> {
    let name = provider_name(app.provider);
    let loopback = Loopback::bind().await?;
    let redirect_uri = format!("http://localhost:{}/", loopback.port);
    let pkce = pkce()?;
    let state = random_token(24)?;
    let url = authorize_url(&endpoints.authorize, app, &redirect_uri, scopes, &state, &pkce.challenge, login_hint)?;
    log::info!("oauth: {name} sign-in started, waiting on port {}", loopback.port);
    open(&url).map_err(|e| Error::Invalid(format!("Couldn't open your browser to sign in: {e}")))?;

    let code = tokio::select! {
        r = loopback.wait(state) => r?,
        _ = cancel.notified() => return Err(Error::Invalid("Sign-in cancelled.".into())),
        _ = tokio::time::sleep(timeout) => return Err(Error::Invalid(format!(
            "Sign-in timed out: nothing came back from {name} within {} minutes. Try again.",
            timeout.as_secs().div_ceil(60)
        ))),
    };
    match exchange_code(http, &endpoints.token, app, &code, &pkce.verifier, &redirect_uri, scopes).await {
        Ok(t) if t.refresh_token.as_deref().is_some_and(|r| !r.is_empty()) => {
            log::info!("oauth: {name} sign-in finished");
            Ok(t)
        }
        Ok(_) => Err(Error::Invalid(format!(
            "{name} signed you in but gave no refresh token, so OtherLook couldn't stay signed in. \
             Check that the sign-in app asks for offline access."
        ))),
        Err(TokenError::Rejected(why)) => Err(Error::Invalid(format!("{name} refused the sign-in: {why}"))),
        Err(TokenError::Unavailable(why)) => Err(Error::Invalid(why)),
    }
}

/// What came back to the redirect URI: the code, or the provider's error.
type Callback = std::result::Result<String, String>;

/// The one-shot listener for the redirect.
struct Loopback {
    port: u16,
    listeners: Vec<TcpListener>,
}

impl Loopback {
    async fn bind() -> Result<Loopback> {
        let v4 = TcpListener::bind(("127.0.0.1", 0))
            .await
            .map_err(|e| Error::Invalid(format!("Couldn't start listening for the sign-in: {e}")))?;
        let port = v4.local_addr()?.port();
        let mut listeners = vec![v4];
        // Best effort: a browser that tries [::1] first falls back to 127.0.0.1 anyway.
        if let Ok(v6) = TcpListener::bind(("::1", port)).await {
            listeners.push(v6);
        }
        Ok(Loopback { port, listeners })
    }

    /// Serves requests until one carries `state` with a code (or an error).
    async fn wait(self, state: String) -> Result<String> {
        let state = Arc::new(state);
        let (tx, mut rx) = mpsc::unbounded_channel::<Callback>();
        // Dropped on return, which stops the listeners and their connections: one shot.
        let mut tasks = tokio::task::JoinSet::new();
        for listener in self.listeners {
            let (tx, state) = (tx.clone(), state.clone());
            tasks.spawn(async move {
                let mut conns = tokio::task::JoinSet::new();
                while let Ok((sock, _)) = listener.accept().await {
                    let (tx, state) = (tx.clone(), state.clone());
                    conns.spawn(async move {
                        if let Some(cb) = serve(sock, &state).await {
                            let _ = tx.send(cb);
                        }
                    });
                }
            });
        }
        drop(tx);
        match rx.recv().await {
            Some(Ok(code)) => Ok(code),
            Some(Err(why)) => Err(Error::Invalid(format!("Sign-in didn't finish: {why}"))),
            None => Err(Error::Invalid("Stopped listening for the sign-in.".into())),
        }
    }
}

const NOT_HERE: &str = "OtherLook is only waiting for a sign-in here.";

/// Answers one browser request. Returns the callback if it's the redirect for this sign-in.
async fn serve(mut sock: TcpStream, state: &str) -> Option<Callback> {
    let mut buf = Vec::new();
    let read = tokio::time::timeout(REQUEST_TIMEOUT, async {
        let mut chunk = [0u8; 2048];
        while !buf.windows(4).any(|w| w == b"\r\n\r\n") && buf.len() < MAX_REQUEST {
            match sock.read(&mut chunk).await {
                Ok(0) | Err(_) => break,
                Ok(n) => buf.extend_from_slice(&chunk[..n]),
            }
        }
    })
    .await;
    if read.is_err() {
        return None;
    }
    let head = String::from_utf8_lossy(&buf);
    let mut parts = head.lines().next().unwrap_or("").split_whitespace();
    let (method, target) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
    if method != "GET" {
        reply(&mut sock, "405 Method Not Allowed", "Not here", NOT_HERE).await;
        return None;
    }
    let url = match reqwest::Url::parse(&format!("http://localhost{target}")) {
        Ok(u) if u.path() == "/" => u,
        _ => {
            reply(&mut sock, "404 Not Found", "Not here", NOT_HERE).await;
            return None;
        }
    };
    let get = |key: &str| url.query_pairs().find(|(k, _)| k == key).map(|(_, v)| v.into_owned());
    if get("state").as_deref() != Some(state) {
        // Not from the sign-in OtherLook started (an old tab, or someone else's page).
        log::warn!("oauth: ignored a sign-in response with the wrong state");
        let text = "This page isn't from the sign-in OtherLook is waiting for. Close it and try again from OtherLook.";
        reply(&mut sock, "400 Bad Request", "This sign-in doesn't match", text).await;
        return None;
    }
    if let Some(error) = get("error") {
        let why = match get("error_description").map(|d| d.trim().to_string()).filter(|d| !d.is_empty()) {
            Some(d) => format!("{error}: {}", d.lines().next().unwrap_or("")),
            None => error,
        };
        let text = "You can close this tab and return to OtherLook, which says what went wrong.";
        reply(&mut sock, "200 OK", "Sign-in didn't finish", text).await;
        return Some(Err(why));
    }
    match get("code").filter(|c| !c.is_empty()) {
        Some(code) => {
            reply(&mut sock, "200 OK", "You're signed in", "You can close this tab and return to OtherLook.").await;
            Some(Ok(code))
        }
        None => {
            let text = "No sign-in code came back. Try again from OtherLook.";
            reply(&mut sock, "400 Bad Request", "Sign-in didn't finish", text).await;
            None
        }
    }
}

const STYLE: &str = "body{font:16px/1.5 system-ui,sans-serif;margin:0;display:grid;place-items:center;\
    min-height:100vh;background:#f3f4f6;color:#1f2328}main{background:#fff;padding:32px 40px;\
    border-radius:8px;box-shadow:0 1px 3px #0002;max-width:440px}h1{font-size:20px;margin:0 0 8px}";

async fn reply(sock: &mut TcpStream, status: &str, title: &str, text: &str) {
    let body = format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><title>OtherLook: {title}</title>\
         <style>{STYLE}</style></head><body><main><h1>{title}</h1><p>{text}</p></main></body></html>"
    );
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\n\
         Cache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = tokio::time::timeout(REQUEST_TIMEOUT, async {
        sock.write_all(head.as_bytes()).await?;
        sock.write_all(body.as_bytes()).await?;
        sock.shutdown().await
    })
    .await;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(provider: OAuthProvider) -> App {
        App { provider, client_id: "test-client".into(), client_secret: None, tenant: None }
    }

    #[test]
    fn oauth_pkce_matches_rfc_7636() {
        // RFC 7636 appendix B.
        assert_eq!(
            challenge_for("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
        let p = pkce().unwrap();
        assert_eq!(p.verifier.len(), 43);
        assert!(p.verifier.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'));
        assert_eq!(p.challenge, challenge_for(&p.verifier));
        assert_ne!(pkce().unwrap().verifier, p.verifier);
    }

    #[test]
    fn oauth_authorize_url_carries_pkce_and_state() {
        let scopes = vec!["offline_access".to_string(), "https://outlook.office.com/IMAP.AccessAsUser.All".to_string()];
        let url = authorize_url(
            "https://login.example.test/common/oauth2/v2.0/authorize",
            &app(OAuthProvider::Microsoft),
            "http://localhost:4321/",
            &scopes,
            "st",
            "ch",
            "sam@example.org",
        )
        .unwrap();
        let u = reqwest::Url::parse(&url).unwrap();
        let q: std::collections::HashMap<_, _> = u.query_pairs().into_owned().collect();
        assert_eq!(q["client_id"], "test-client");
        assert_eq!(q["response_type"], "code");
        assert_eq!(q["redirect_uri"], "http://localhost:4321/");
        assert_eq!(q["scope"], "offline_access https://outlook.office.com/IMAP.AccessAsUser.All");
        assert_eq!((q["state"].as_str(), q["code_challenge"].as_str()), ("st", "ch"));
        assert_eq!(q["code_challenge_method"], "S256");
        assert_eq!(q["login_hint"], "sam@example.org");
        assert_eq!(q["prompt"], "select_account");

        let url = authorize_url("https://g.example.test/auth", &app(OAuthProvider::Google), "r", &[], "s", "c", "").unwrap();
        let q: std::collections::HashMap<_, _> = reqwest::Url::parse(&url).unwrap().query_pairs().into_owned().collect();
        assert_eq!((q["access_type"].as_str(), q["prompt"].as_str()), ("offline", "consent"));
        assert!(!q.contains_key("login_hint"));
    }

    async fn get(port: u16, path: &str) -> (u16, String) {
        let r = reqwest::get(format!("http://127.0.0.1:{port}{path}")).await.unwrap();
        (r.status().as_u16(), r.text().await.unwrap())
    }

    #[tokio::test]
    async fn oauth_loopback_takes_only_its_own_redirect() {
        let lb = Loopback::bind().await.unwrap();
        let port = lb.port;
        let waiting = tokio::spawn(lb.wait("expected-state".into()));

        let (status, body) = get(port, "/favicon.ico").await;
        assert_eq!(status, 404, "{body}");
        let (status, body) = get(port, "/?code=stolen&state=other").await;
        assert_eq!(status, 400);
        assert!(body.contains("isn't from the sign-in"), "{body}");
        let (status, _) = get(port, "/?state=expected-state").await;
        assert_eq!(status, 400);
        assert!(!waiting.is_finished());

        let (status, body) = get(port, "/?code=the-code&state=expected-state").await;
        assert_eq!(status, 200);
        assert!(body.contains("You can close this tab and return to OtherLook"), "{body}");
        assert_eq!(waiting.await.unwrap().unwrap(), "the-code");

        // One shot: nothing listens any more.
        assert!(reqwest::get(format!("http://127.0.0.1:{port}/")).await.is_err());
    }

    #[tokio::test]
    async fn oauth_loopback_reports_the_providers_error() {
        let lb = Loopback::bind().await.unwrap();
        let port = lb.port;
        let waiting = tokio::spawn(lb.wait("s1".into()));
        let (status, body) =
            get(port, "/?error=access_denied&error_description=The+user+declined.%0D%0ATrace+ID%3A+x&state=s1").await;
        assert_eq!(status, 200);
        assert!(body.contains("return to OtherLook"));
        let e = waiting.await.unwrap().unwrap_err().to_string();
        assert_eq!(e, "Sign-in didn't finish: access_denied: The user declined.");
    }
}
