//! Nextcloud Login Flow v2: `POST <server>/index.php/login/v2` gives a browser login URL and
//! a poll token; polling `POST <endpoint>` with `token=...` answers 404 until the user has
//! signed in and granted access, then 200 with the server, login name and a new app password
//! (named after our User-Agent, "OtherLook/<version>", in the user's security settings).

use reqwest::Url;

use super::client::{build_client, normalize_server, origin_of, read_capped, transport_error};
use crate::dav_model::{LoginFlow, LoginFlowResult};
use crate::imap::{NetError, NetResult};

/// Login flow responses are tiny.
const LIMIT: usize = 64 * 1024;

/// A URL the server handed us, kept on the server's host (scheme and port fixed up to ours
/// when a TLS proxy makes Nextcloud say http).
fn same_host(server: &Url, s: &str, what: &str) -> NetResult<Url> {
    let mut url = server
        .join(s)
        .map_err(|_| NetError::Refused(format!("the server sent an invalid {what} ({s})")))?;
    if url.host_str() != server.host_str() {
        return Err(NetError::Refused(format!(
            "the server sent a {what} on another host ({}); not following it",
            url.host_str().unwrap_or("?")
        )));
    }
    if origin_of(&url) != origin_of(server) {
        let _ = url.set_scheme(server.scheme());
        let _ = url.set_port(server.port());
    }
    Ok(url)
}

fn json_str<'a>(v: &'a serde_json::Value, path: &[&str]) -> Option<&'a str> {
    let mut v = v;
    for p in path {
        v = v.get(p)?;
    }
    v.as_str().filter(|s| !s.is_empty())
}

/// Starts a login: returns the page to open in the browser and what to poll. With
/// `accept_invalid_certs` (a self-signed server) the start and every poll of the returned
/// flow accept an invalid certificate.
pub(crate) async fn start(server_url: &str, accept_invalid_certs: bool) -> NetResult<LoginFlow> {
    let base = normalize_server(server_url)?;
    let host = base.host_str().unwrap_or("the server").to_string();
    let mut dir = base.clone();
    if !dir.path().ends_with('/') {
        let p = format!("{}/", dir.path());
        dir.set_path(&p);
    }
    let url = dir.join("index.php/login/v2").map_err(|_| NetError::Refused("invalid server address".into()))?;
    let resp = build_client(accept_invalid_certs)?.post(url).send().await.map_err(|e| transport_error(e, &host))?;
    let status = resp.status();
    let body = read_capped(resp, LIMIT, &host).await?;
    if status.is_server_error() {
        return Err(NetError::Offline(format!("{host} had a problem ({status}); try again later")));
    }
    if !status.is_success() {
        return Err(NetError::Refused(format!(
            "{host} doesn't offer Nextcloud sign-in (HTTP {status}). Check the address, or use an app password."
        )));
    }
    let v: serde_json::Value = serde_json::from_str(&body)
        .map_err(|_| NetError::Refused(format!("{host} doesn't look like a Nextcloud server")))?;
    let (Some(login), Some(token), Some(endpoint)) =
        (json_str(&v, &["login"]), json_str(&v, &["poll", "token"]), json_str(&v, &["poll", "endpoint"]))
    else {
        return Err(NetError::Refused(format!("{host} sent an incomplete sign-in answer")));
    };
    Ok(LoginFlow {
        login_url: same_host(&base, login, "sign-in address")?.to_string(),
        poll_token: token.to_string(),
        poll_endpoint: same_host(&base, endpoint, "poll address")?.to_string(),
        accept_invalid_certs,
    })
}

/// Polls once: `None` while the user hasn't finished signing in.
pub(crate) async fn poll(flow: &LoginFlow) -> NetResult<Option<LoginFlowResult>> {
    let endpoint = Url::parse(&flow.poll_endpoint)
        .map_err(|_| NetError::Refused("the sign-in poll address is invalid".into()))?;
    let host = endpoint.host_str().unwrap_or("the server").to_string();
    let body = format!("token={}", form_encode(&flow.poll_token));
    let resp = build_client(flow.accept_invalid_certs)?
        .post(endpoint.clone())
        .header("Content-Type", "application/x-www-form-urlencoded")
        .body(body)
        .send()
        .await
        .map_err(|e| transport_error(e, &host))?;
    let status = resp.status().as_u16();
    let body = read_capped(resp, LIMIT, &host).await?;
    match status {
        200 => {
            let v: serde_json::Value = serde_json::from_str(&body)
                .map_err(|_| NetError::Refused(format!("{host} sent an unreadable sign-in result")))?;
            let (Some(server), Some(user), Some(password)) =
                (json_str(&v, &["server"]), json_str(&v, &["loginName"]), json_str(&v, &["appPassword"]))
            else {
                return Err(NetError::Refused(format!("{host} sent an incomplete sign-in result")));
            };
            let server_url = server_address(&endpoint, server);
            Ok(Some(LoginFlowResult { server_url, username: user.to_string(), app_password: password.to_string() }))
        }
        404 => Ok(None),
        s if s >= 500 => Err(NetError::Offline(format!("{host} had a problem ({s}); try again later"))),
        s => Err(NetError::Refused(format!("{host} refused the sign-in poll (HTTP {s}); start again"))),
    }
}

/// The account's server address from a finished login: the `server` the result names, kept
/// on the host and scheme we polled (behind a TLS proxy Nextcloud may say http://; we never
/// go from https to http). A result naming another host isn't followed: the address is
/// worked out from the poll endpoint instead.
fn server_address(endpoint: &Url, server: &str) -> String {
    let url = match same_host(endpoint, server, "server address") {
        Ok(u) => u,
        Err(e) => {
            log::warn!("login flow: {}; using the address we signed in at", e.message());
            let mut base = endpoint.clone();
            let path = base.path().trim_end_matches('/');
            let path = path.strip_suffix("/login/v2/poll").unwrap_or(path);
            let path = path.strip_suffix("/index.php").unwrap_or(path).to_string();
            base.set_path(&path);
            base
        }
    };
    let mut url = url;
    url.set_query(None);
    url.set_fragment(None);
    url.to_string().trim_end_matches('/').to_string()
}

fn form_encode(s: &str) -> String {
    let mut out = String::new();
    for &b in s.as_bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dav_login_flow_urls_stay_on_the_server() {
        let base = Url::parse("https://cloud.example.com/").unwrap();
        assert_eq!(
            same_host(&base, "http://cloud.example.com/login/v2/poll", "x").unwrap().as_str(),
            "https://cloud.example.com/login/v2/poll"
        );
        assert!(same_host(&base, "https://evil.example/login/v2/poll", "x").is_err());
        assert_eq!(form_encode("a b+c/="), "a%20b%2Bc%2F%3D");
    }

    #[test]
    fn dav_login_flow_remembers_accept_invalid_certs() {
        // A flow from before the field (or from the UI without it) polls strictly.
        let old: LoginFlow = serde_json::from_str(r#"{"loginUrl":"https://a/x","pollToken":"t","pollEndpoint":"https://a/p"}"#).unwrap();
        assert!(!old.accept_invalid_certs);
        let flow: LoginFlow =
            serde_json::from_str(r#"{"loginUrl":"https://a/x","pollToken":"t","pollEndpoint":"https://a/p","acceptInvalidCerts":true}"#).unwrap();
        assert!(flow.accept_invalid_certs);
        assert!(serde_json::to_string(&flow).unwrap().contains("\"acceptInvalidCerts\":true"));
    }

    #[test]
    fn dav_login_flow_result_stays_on_the_polled_host() {
        let poll = Url::parse("https://cloud.example.com/nextcloud/index.php/login/v2/poll").unwrap();
        // Same host: its path, our scheme (a TLS proxy makes Nextcloud say http).
        assert_eq!(server_address(&poll, "http://cloud.example.com/nextcloud"), "https://cloud.example.com/nextcloud");
        assert_eq!(server_address(&poll, "https://cloud.example.com/nextcloud/"), "https://cloud.example.com/nextcloud");
        // Another host: not followed; the address we polled at instead.
        assert_eq!(server_address(&poll, "https://evil.example/nextcloud"), "https://cloud.example.com/nextcloud");
        let root = Url::parse("https://cloud.example.com/login/v2/poll").unwrap();
        assert_eq!(server_address(&root, "http://evil.example"), "https://cloud.example.com");
        // Polled over http (a local test server): stays http, never upgraded or downgraded.
        let plain = Url::parse("http://localhost:8088/login/v2/poll").unwrap();
        assert_eq!(server_address(&plain, "http://localhost:8088"), "http://localhost:8088");
    }
}
