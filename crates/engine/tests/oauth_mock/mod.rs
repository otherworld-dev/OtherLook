//! A mock OAuth2 provider for the OAuth tests (tests/oauth.rs): an authorize endpoint that
//! "signs in" at once and redirects back with a code, and a token endpoint that checks PKCE
//! (S256), issues HS256 JWT access tokens the otherlook-dovecot-oauth container validates
//! locally (key in tests/dovecot/oauth-keys), and handles refresh grants, rotation and
//! revocation (invalid_grant). Plain HTTP on 127.0.0.1, one request per connection.

#![allow(dead_code)]

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// The key in tests/dovecot/oauth-keys/default/HS256/default (there base64).
pub const JWT_KEY: &[u8] = b"otherlook-test-only-hmac-key-for-dovecot-oauth2";
pub const CLIENT_ID: &str = "otherlook-test-client";

#[derive(Default)]
struct State {
    /// code -> (challenge, redirect_uri, email)
    codes: HashMap<String, (String, String, String)>,
    /// refresh token -> email (absent once revoked)
    refresh_tokens: HashMap<String, String>,
    expires_in: u64,
    rotate: bool,
    /// The next this many access tokens are signed with the wrong key.
    bad_tokens: u32,
    deny_next: bool,
    exchanges: u32,
    refreshes: u32,
    pkce_failures: u32,
    counter: u64,
    token_forms: Vec<HashMap<String, String>>,
}

#[derive(Clone)]
pub struct MockOAuth {
    pub base: String,
    state: Arc<Mutex<State>>,
}

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs()
}

/// An HS256 JWT for `email`, valid until `exp`; `good: false` signs it with the wrong key.
pub fn jwt(email: &str, exp: u64, good: bool) -> String {
    let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"HS256","typ":"JWT"}"#);
    let iat = now().saturating_sub(5);
    let claims = serde_json::json!({ "email": email, "sub": email, "iat": iat, "nbf": iat, "exp": exp });
    let payload = URL_SAFE_NO_PAD.encode(claims.to_string());
    let key: &[u8] = if good { JWT_KEY } else { b"some-other-key" };
    let mut mac = Hmac::<Sha256>::new_from_slice(key).unwrap();
    mac.update(format!("{header}.{payload}").as_bytes());
    let sig = URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes());
    format!("{header}.{payload}.{sig}")
}

impl MockOAuth {
    /// Starts the provider on a free local port. Access tokens live an hour unless changed.
    pub async fn start() -> MockOAuth {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let state = Arc::new(Mutex::new(State { expires_in: 3600, ..State::default() }));
        let mock = MockOAuth { base, state };
        let server = mock.clone();
        tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                let server = server.clone();
                tokio::spawn(async move {
                    let Some((method, target, body)) = read_request(&mut sock).await else { return };
                    let (status, headers, body) = server.handle(&method, &target, &body);
                    let head = format!(
                        "HTTP/1.1 {status}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = sock.write_all(head.as_bytes()).await;
                    let _ = sock.write_all(body.as_bytes()).await;
                    let _ = sock.shutdown().await;
                });
            }
        });
        mock
    }

    pub fn authorize_url(&self) -> String {
        format!("{}/authorize", self.base)
    }

    pub fn token_url(&self) -> String {
        format!("{}/token", self.base)
    }

    fn with<T>(&self, f: impl FnOnce(&mut State) -> T) -> T {
        f(&mut self.state.lock().unwrap())
    }

    /// The lifetime (`expires_in` and the JWT's `exp`) of tokens issued from now on.
    pub fn set_expires_in(&self, secs: u64) {
        self.with(|s| s.expires_in = secs);
    }
    /// A new refresh token with every refresh (the old one is revoked), as Microsoft does.
    pub fn set_rotate(&self, on: bool) {
        self.with(|s| s.rotate = on);
    }
    /// The next `n` access tokens are signed with the wrong key, so the server refuses them.
    pub fn set_bad_tokens(&self, n: u32) {
        self.with(|s| s.bad_tokens = n);
    }
    /// The next sign-in is declined (redirects back with error=access_denied).
    pub fn deny_next(&self) {
        self.with(|s| s.deny_next = true);
    }
    /// Revokes every refresh token: the next refresh gets invalid_grant.
    pub fn revoke_all(&self) {
        self.with(|s| s.refresh_tokens.clear());
    }
    pub fn exchanges(&self) -> u32 {
        self.with(|s| s.exchanges)
    }
    pub fn refreshes(&self) -> u32 {
        self.with(|s| s.refreshes)
    }
    pub fn pkce_failures(&self) -> u32 {
        self.with(|s| s.pkce_failures)
    }
    /// Every form posted to the token endpoint, oldest first.
    pub fn token_forms(&self) -> Vec<HashMap<String, String>> {
        self.with(|s| s.token_forms.clone())
    }
    /// The refresh tokens currently valid.
    pub fn live_refresh_tokens(&self) -> Vec<String> {
        self.with(|s| s.refresh_tokens.keys().cloned().collect())
    }

    fn handle(&self, method: &str, target: &str, body: &str) -> (String, String, String) {
        let url = reqwest::Url::parse(&format!("http://mock{target}")).unwrap();
        match (method, url.path()) {
            ("GET", "/authorize") => self.authorize(&pairs(url.query().unwrap_or(""))),
            ("POST", "/token") => self.token(&pairs(body)),
            _ => ("404 Not Found".into(), String::new(), "not found".into()),
        }
    }

    /// Signs the "user" in at once (as `login_hint`) and redirects back with a code.
    fn authorize(&self, q: &HashMap<String, String>) -> (String, String, String) {
        let bad = |why: &str| ("400 Bad Request".to_string(), String::new(), why.to_string());
        if q.get("client_id").map(String::as_str) != Some(CLIENT_ID) {
            return bad("unknown client_id");
        }
        if q.get("response_type").map(String::as_str) != Some("code")
            || q.get("code_challenge_method").map(String::as_str) != Some("S256")
        {
            return bad("needs response_type=code with an S256 code_challenge");
        }
        let (Some(redirect), Some(challenge), Some(state)) = (q.get("redirect_uri"), q.get("code_challenge"), q.get("state"))
        else {
            return bad("missing redirect_uri, code_challenge or state");
        };
        let mut to = reqwest::Url::parse(redirect).unwrap();
        if self.with(|s| std::mem::take(&mut s.deny_next)) {
            to.query_pairs_mut()
                .append_pair("error", "access_denied")
                .append_pair("error_description", "The user declined to sign in.")
                .append_pair("state", state);
        } else {
            let email = q.get("login_hint").cloned().unwrap_or_default();
            let code = self.with(|s| {
                s.counter += 1;
                let code = format!("code-{}", s.counter);
                s.codes.insert(code.clone(), (challenge.clone(), redirect.clone(), email));
                code
            });
            to.query_pairs_mut().append_pair("code", &code).append_pair("state", state);
        }
        ("302 Found".into(), format!("Location: {to}\r\n"), String::new())
    }

    fn token(&self, f: &HashMap<String, String>) -> (String, String, String) {
        self.with(|s| s.token_forms.push(f.clone()));
        if f.get("client_id").map(String::as_str) != Some(CLIENT_ID) {
            return error("invalid_client", "AADSTS700016: Application not found in the directory.");
        }
        let email = match f.get("grant_type").map(String::as_str) {
            Some("authorization_code") => {
                let code = f.get("code").cloned().unwrap_or_default();
                let Some((challenge, redirect, email)) = self.with(|s| s.codes.remove(&code)) else {
                    return error("invalid_grant", "AADSTS70000: The code has expired or was already used.");
                };
                let verifier = f.get("code_verifier").cloned().unwrap_or_default();
                if URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes())) != challenge {
                    self.with(|s| s.pkce_failures += 1);
                    return error("invalid_grant", "AADSTS501481: The code_verifier does not match the code_challenge.");
                }
                if f.get("redirect_uri") != Some(&redirect) {
                    return error("invalid_grant", "AADSTS50011: The redirect URI does not match.");
                }
                self.with(|s| s.exchanges += 1);
                email
            }
            Some("refresh_token") => {
                let rt = f.get("refresh_token").cloned().unwrap_or_default();
                let found = self.with(|s| {
                    s.refreshes += 1;
                    s.refresh_tokens.get(&rt).cloned()
                });
                let Some(email) = found else {
                    return error(
                        "invalid_grant",
                        "AADSTS50173: The provided grant has expired due to it being revoked. Trace ID: 0000",
                    );
                };
                if !self.with(|s| s.rotate) {
                    return self.issue(&email, Some(rt));
                }
                self.with(|s| s.refresh_tokens.remove(&rt));
                email
            }
            _ => return error("unsupported_grant_type", "Only authorization_code and refresh_token."),
        };
        self.issue(&email, None)
    }

    /// Access token (and a refresh token unless `keep` is the one to stay valid).
    fn issue(&self, email: &str, keep: Option<String>) -> (String, String, String) {
        let (expires_in, good, refresh) = self.with(|s| {
            s.counter += 1;
            let good = if s.bad_tokens > 0 {
                s.bad_tokens -= 1;
                false
            } else {
                true
            };
            let refresh = match keep {
                Some(_) => None,
                None => {
                    let rt = format!("rt-{}-{}", s.counter, now());
                    s.refresh_tokens.insert(rt.clone(), email.to_string());
                    Some(rt)
                }
            };
            (s.expires_in, good, refresh)
        });
        let mut body = serde_json::json!({
            "token_type": "Bearer",
            "access_token": jwt(email, now() + expires_in, good),
            "expires_in": expires_in,
        });
        if let Some(rt) = refresh {
            body["refresh_token"] = serde_json::Value::String(rt);
        }
        ("200 OK".into(), "Content-Type: application/json\r\n".into(), body.to_string())
    }
}

fn error(code: &str, description: &str) -> (String, String, String) {
    let body = serde_json::json!({ "error": code, "error_description": description }).to_string();
    ("400 Bad Request".into(), "Content-Type: application/json\r\n".into(), body)
}

fn pairs(query: &str) -> HashMap<String, String> {
    reqwest::Url::parse(&format!("http://x/?{query}")).unwrap().query_pairs().into_owned().collect()
}

/// Reads one request: method, target and body (by Content-Length).
async fn read_request(sock: &mut tokio::net::TcpStream) -> Option<(String, String, String)> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let head_end = loop {
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i + 4;
        }
        let n = sock.read(&mut chunk).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
    let length = head
        .lines()
        .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap_or(0)))
        .unwrap_or(0);
    while buf.len() < head_end + length {
        let n = sock.read(&mut chunk).await.ok()?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    let mut first = head.lines().next()?.split_whitespace();
    let (method, target) = (first.next()?.to_string(), first.next()?.to_string());
    let body = String::from_utf8_lossy(&buf[head_end..]).to_string();
    Some((method, target, body))
}

/// The "browser": opens the sign-in page with reqwest, following the redirect back to the
/// app's loopback listener, and records what that page said.
pub struct Browser {
    pub pages: Arc<Mutex<Vec<(u16, String)>>>,
}

impl Browser {
    pub fn new() -> Browser {
        Browser { pages: Arc::new(Mutex::new(Vec::new())) }
    }

    pub fn opener(&self) -> otherlook_engine::oauth::OpenUrl {
        let pages = self.pages.clone();
        Arc::new(move |url: &str| {
            let (url, pages) = (url.to_string(), pages.clone());
            tokio::spawn(async move {
                match reqwest::get(&url).await {
                    Ok(r) => {
                        let status = r.status().as_u16();
                        let text = r.text().await.unwrap_or_default();
                        pages.lock().unwrap().push((status, text));
                    }
                    Err(e) => pages.lock().unwrap().push((0, e.to_string())),
                }
            });
            Ok(())
        })
    }

    /// The last page the browser landed on.
    pub fn last_page(&self) -> Option<(u16, String)> {
        self.pages.lock().unwrap().last().cloned()
    }
}

impl Browser {
    /// The page the browser landed on, waiting a little for it to arrive.
    pub async fn landed(&self) -> (u16, String) {
        for _ in 0..50 {
            if let Some(p) = self.last_page() {
                return p;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        panic!("the browser never came back");
    }
}
