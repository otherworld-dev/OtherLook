//! WebDAV over HTTP: one `reqwest` client per account, the XML request bodies, and a small
//! namespace-aware parser for `multistatus` responses.
//!
//! Every request carries the app password, so every URL is pinned to the account's own
//! origin: hrefs come from server XML and are never followed to another host
//! ([`Http::url`]). Redirects aren't followed automatically for the same reason; discovery
//! follows them itself.

use std::time::Duration;

use quick_xml::events::Event as XmlEvent;
use quick_xml::name::ResolveResult;
use reqwest::{Method, StatusCode, Url};

use crate::imap::{NetError, NetResult};

pub(crate) const DAV: &str = "DAV:";
pub(crate) const CALDAV: &str = "urn:ietf:params:xml:ns:caldav";
pub(crate) const CARDDAV: &str = "urn:ietf:params:xml:ns:carddav";
pub(crate) const CS: &str = "http://calendarserver.org/ns/";
pub(crate) const APPLE: &str = "http://apple.com/ns/ical/";
/// Nextcloud uses both for its own properties (e.g. `deleted-calendar`).
pub(crate) const NEXTCLOUD: [&str; 2] = ["http://nextcloud.com/ns", "http://nextcloud.org/ns"];

const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);

/// Largest multistatus (PROPFIND, sync-collection, multiget) body read.
pub(crate) const MULTISTATUS_LIMIT: usize = 64 * 1024 * 1024;
/// Largest single object (a GET of one vCard or iCalendar file) read.
pub(crate) const OBJECT_LIMIT: usize = 16 * 1024 * 1024;
/// Deepest XML element nesting accepted (a multistatus needs about 8).
const MAX_XML_DEPTH: usize = 64;
/// Most XML elements accepted in one document.
const MAX_XML_NODES: usize = 2_000_000;

pub(crate) fn user_agent() -> String {
    format!("OtherLook/{}", env!("CARGO_PKG_VERSION"))
}

// ------------------------------------------------------------------ XML tree

/// One XML element: namespace URI, local name, child elements and its own text.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Node {
    pub ns: String,
    pub name: String,
    pub children: Vec<Node>,
    pub text: String,
    /// Attributes by local name.
    pub attrs: Vec<(String, String)>,
}

impl Node {
    pub fn is(&self, ns: &str, name: &str) -> bool {
        self.ns == ns && self.name == name
    }

    pub fn attr(&self, name: &str) -> Option<&str> {
        self.attrs.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }

    pub fn child(&self, ns: &str, name: &str) -> Option<&Node> {
        self.children.iter().find(|c| c.is(ns, name))
    }

    pub fn children_named<'a>(&'a self, ns: &'a str, name: &'a str) -> impl Iterator<Item = &'a Node> + 'a {
        self.children.iter().filter(move |c| c.is(ns, name))
    }

    /// Trimmed text of a child element, if present and not empty.
    pub fn child_text(&self, ns: &str, name: &str) -> Option<String> {
        self.child(ns, name).map(|n| n.text.trim().to_string()).filter(|t| !t.is_empty())
    }
}

/// Parses an XML document into a tree. Refuses a DTD (a DAV response never has one, and
/// that closes entity-expansion tricks), unknown entity references, and documents nested
/// deeper than [`MAX_XML_DEPTH`] or with more than [`MAX_XML_NODES`] elements (a hostile or
/// broken server can't make us build an unbounded tree).
pub(crate) fn parse_xml(text: &str) -> NetResult<Node> {
    let bad = |m: String| NetError::Refused(format!("the server sent XML that couldn't be read ({m})"));
    let mut reader = quick_xml::reader::NsReader::from_str(text);
    let mut stack: Vec<Node> = vec![Node::default()];
    let mut nodes = 0usize;
    loop {
        let (ns, ev) = reader.read_resolved_event().map_err(|e| bad(e.to_string()))?;
        let ns = match ns {
            ResolveResult::Bound(n) => n.as_ref().to_string(),
            _ => String::new(),
        };
        if matches!(ev, XmlEvent::Start(_) | XmlEvent::Empty(_)) {
            nodes += 1;
            if nodes > MAX_XML_NODES {
                return Err(bad(format!("more than {MAX_XML_NODES} elements")));
            }
            // stack[0] is the document; an element at depth d makes the stack d + 1 long.
            if matches!(ev, XmlEvent::Start(_)) && stack.len() > MAX_XML_DEPTH {
                return Err(bad(format!("elements nested more than {MAX_XML_DEPTH} deep")));
            }
        }
        match ev {
            XmlEvent::Start(e) => stack.push(Node {
                ns,
                name: e.local_name().as_ref().to_string(),
                attrs: attributes(&e),
                ..Default::default()
            }),
            XmlEvent::Empty(e) => {
                let node = Node {
                    ns,
                    name: e.local_name().as_ref().to_string(),
                    attrs: attributes(&e),
                    ..Default::default()
                };
                stack.last_mut().expect("root").children.push(node);
            }
            XmlEvent::End(_) => {
                let node = stack.pop().expect("element");
                match stack.last_mut() {
                    Some(parent) => parent.children.push(node),
                    None => return Err(bad("unbalanced elements".into())),
                }
            }
            XmlEvent::Text(t) => {
                let s = t.xml10_content();
                stack.last_mut().expect("root").text.push_str(&s);
            }
            XmlEvent::CData(t) => {
                stack.last_mut().expect("root").text.push_str(&t.into_inner());
            }
            XmlEvent::GeneralRef(r) => {
                let c = if r.is_char_ref() {
                    r.resolve_char_ref().map_err(|e| bad(e.to_string()))?
                } else {
                    match r.as_ref() {
                        "amp" => Some('&'),
                        "lt" => Some('<'),
                        "gt" => Some('>'),
                        "quot" => Some('"'),
                        "apos" => Some('\''),
                        other => return Err(bad(format!("unknown entity &{other};"))),
                    }
                };
                if let Some(c) = c {
                    stack.last_mut().expect("root").text.push(c);
                }
            }
            XmlEvent::DocType(_) => return Err(bad("a DTD isn't allowed".into())),
            XmlEvent::Eof => break,
            _ => {}
        }
    }
    if stack.len() != 1 {
        return Err(bad("the document ended early".into()));
    }
    let root = stack.pop().expect("root");
    root.children.into_iter().next().ok_or_else(|| bad("empty document".into()))
}

fn attributes(e: &quick_xml::events::BytesStart) -> Vec<(String, String)> {
    e.attributes()
        .flatten()
        .filter(|a| a.key.as_namespace_binding().is_none())
        .map(|a| {
            let v = a.value.as_ref()
                .replace("&lt;", "<")
                .replace("&gt;", ">")
                .replace("&quot;", "\"")
                .replace("&apos;", "'")
                .replace("&amp;", "&");
            (a.key.local_name().as_ref().to_string(), v)
        })
        .collect()
}

/// Escapes text for an XML body.
pub(crate) fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

// --------------------------------------------------------------- multistatus

/// One `<response>` of a multistatus.
#[derive(Debug, Clone, Default)]
pub(crate) struct MsResponse {
    pub href: String,
    /// The response-level status (e.g. 404 for a member removed in sync-collection).
    pub status: Option<u16>,
    /// Props from `propstat`s with a 2xx status.
    pub props: Vec<Node>,
    /// Props reported with an error status (403, 404...), by local name.
    pub missing: Vec<String>,
}

impl MsResponse {
    pub fn prop(&self, ns: &str, name: &str) -> Option<&Node> {
        self.props.iter().find(|p| p.is(ns, name))
    }

    pub fn prop_text(&self, ns: &str, name: &str) -> Option<String> {
        self.prop(ns, name).map(|n| n.text.trim().to_string()).filter(|t| !t.is_empty())
    }

    /// The prop's text, untrimmed (calendar and address data keep their line ends).
    pub fn prop_data(&self, ns: &str, name: &str) -> Option<String> {
        self.prop(ns, name).map(|n| n.text.clone()).filter(|t| !t.trim().is_empty())
    }
}

#[derive(Debug, Clone, Default)]
pub(crate) struct Multistatus {
    pub responses: Vec<MsResponse>,
    /// The new token of a sync-collection REPORT.
    pub sync_token: Option<String>,
}

/// "HTTP/1.1 404 Not Found" → 404.
pub(crate) fn status_code(line: &str) -> Option<u16> {
    line.split_whitespace().nth(1).and_then(|c| c.parse().ok())
}

pub(crate) fn parse_multistatus(text: &str) -> NetResult<Multistatus> {
    let root = parse_xml(text)?;
    if !root.is(DAV, "multistatus") {
        return Err(NetError::Refused(format!(
            "the server answered with <{}> instead of a DAV multistatus",
            root.name
        )));
    }
    let mut ms = Multistatus { sync_token: root.child_text(DAV, "sync-token"), ..Default::default() };
    for r in root.children_named(DAV, "response") {
        let mut resp = MsResponse {
            href: r.child_text(DAV, "href").unwrap_or_default(),
            status: r.child_text(DAV, "status").as_deref().and_then(status_code),
            ..Default::default()
        };
        for ps in r.children_named(DAV, "propstat") {
            let code = ps.child_text(DAV, "status").as_deref().and_then(status_code).unwrap_or(200);
            if let Some(prop) = ps.child(DAV, "prop") {
                if (200..300).contains(&code) {
                    resp.props.extend(prop.children.iter().cloned());
                } else {
                    resp.missing.extend(prop.children.iter().map(|c| c.name.clone()));
                }
            }
        }
        ms.responses.push(resp);
    }
    Ok(ms)
}

/// The precondition element of a DAV `<error>` body, e.g. "valid-sync-token".
pub(crate) fn dav_error_condition(body: &str) -> Option<String> {
    let root = parse_xml(body).ok()?;
    if !root.is(DAV, "error") {
        return None;
    }
    root.children.iter().find(|c| c.ns != "http://sabredav.org/ns").map(|c| c.name.clone())
}

// ----------------------------------------------------------------- hrefs

/// Characters left as they are in a path segment; everything else is percent-encoded.
fn keep_in_path(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b"-._~!$&'()*+,;=:@/".contains(&b)
}

/// Percent-decodes a path (invalid escapes are kept as they are).
pub(crate) fn pct_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = &bytes[i + 1..i + 3];
            let v = hex.iter().all(u8::is_ascii_hexdigit).then(|| std::str::from_utf8(hex).ok()).flatten();
            if let Some(v) = v.and_then(|h| u8::from_str_radix(h, 16).ok()) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Percent-encodes a path, leaving `/` and the usual safe characters.
pub(crate) fn pct_encode_path(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for &b in s.as_bytes() {
        if keep_in_path(b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// One canonical spelling of a server path, so hrefs from different responses (and the ones
/// we make) compare equal: the path part only, decoded and re-encoded the same way.
pub(crate) fn norm_href(href: &str) -> String {
    let path = match href.find("://") {
        Some(i) => {
            let rest = &href[i + 3..];
            rest.find('/').map(|j| &rest[j..]).unwrap_or("/")
        }
        None => href,
    };
    let path = path.split(['?', '#']).next().unwrap_or("");
    pct_encode_path(&pct_decode(path))
}

/// The file name for a new object: the UID when it's plain enough, else a fresh one.
pub(crate) fn object_name(uid: &str, ext: &str) -> String {
    let plain = !uid.is_empty()
        && uid.len() <= 200
        && uid.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.@".contains(&b))
        && !uid.starts_with('.');
    if plain {
        format!("{uid}.{ext}")
    } else {
        format!("{}.{ext}", uuid::Uuid::new_v4().to_string().to_uppercase())
    }
}

// ------------------------------------------------------------------ HTTP

/// A finished HTTP exchange that wasn't a transport, sign-in or server failure.
#[derive(Debug, Clone)]
pub(crate) struct Resp {
    pub status: u16,
    pub etag: Option<String>,
    pub location: Option<String>,
    pub body: String,
}

impl Resp {
    pub fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }
}

/// One account's HTTP client: Basic auth with the app password, pinned to one origin.
#[derive(Clone)]
pub(crate) struct Http {
    client: reqwest::Client,
    /// scheme://host:port of the account; every request goes here.
    origin: Url,
    user: String,
    password: String,
}

impl std::fmt::Debug for Http {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Http").field("origin", &self.origin.as_str()).field("user", &self.user).finish()
    }
}

/// Turns what the user typed into a base URL: adds https:// when there's no scheme and
/// drops a trailing slash, query and fragment.
pub(crate) fn normalize_server(s: &str) -> NetResult<Url> {
    let s = s.trim();
    if s.is_empty() {
        return Err(NetError::Refused("Enter the Nextcloud server address".into()));
    }
    let with_scheme = if s.contains("://") { s.to_string() } else { format!("https://{s}") };
    let mut url = Url::parse(&with_scheme)
        .map_err(|_| NetError::Refused(format!("\"{s}\" isn't a valid server address")))?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return Err(NetError::Refused(format!("\"{s}\" isn't a valid server address")));
    }
    url.set_query(None);
    url.set_fragment(None);
    let path = url.path().trim_end_matches('/').to_string();
    let path = path.strip_suffix("/index.php").unwrap_or(&path).to_string();
    url.set_path(&path);
    Ok(url)
}

/// "https://host:port" of a URL (the part requests are pinned to).
pub(crate) fn origin_of(url: &Url) -> String {
    let mut o = format!("{}://{}", url.scheme(), url.host_str().unwrap_or(""));
    if let Some(p) = url.port() {
        o.push_str(&format!(":{p}"));
    }
    o
}

pub(crate) fn build_client(accept_invalid_certs: bool) -> NetResult<reqwest::Client> {
    #[cfg(not(target_os = "android"))]
    let builder = reqwest::Client::builder()
        .tls_backend_native()
        .tls_danger_accept_invalid_certs(accept_invalid_certs);
    #[cfg(target_os = "android")]
    let builder = reqwest::Client::builder()
        .tls_backend_preconfigured(crate::tls_android::client_config(accept_invalid_certs));
    builder
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(REQUEST_TIMEOUT)
        .user_agent(user_agent())
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| NetError::Offline(format!("can't set up HTTPS: {e}")))
}

/// Maps a transport failure to the engine's error kinds.
pub(crate) fn transport_error(e: reqwest::Error, host: &str) -> NetError {
    let mut chain = e.to_string();
    let mut src: Option<&dyn std::error::Error> = std::error::Error::source(&e);
    while let Some(s) = src {
        chain.push_str(": ");
        chain.push_str(&s.to_string());
        src = s.source();
    }
    let lower = chain.to_lowercase();
    if lower.contains("certificate") || lower.contains("cert verify") || lower.contains("trust") {
        return NetError::Security(format!(
            "The certificate of {host} isn't trusted. If it's your own server with a self-signed \
             certificate, tick \"Accept invalid certificates\"."
        ));
    }
    if e.is_timeout() {
        return NetError::Offline(format!("{host} stopped responding (timed out)"));
    }
    if e.is_connect() {
        return NetError::Offline(format!("can't reach {host}"));
    }
    NetError::Offline(format!("connection to {host} failed ({chain})"))
}

impl Http {
    pub fn new(server: &Url, user: &str, password: &str, accept_invalid_certs: bool) -> NetResult<Http> {
        let origin = Url::parse(&origin_of(server))
            .map_err(|_| NetError::Refused(format!("\"{server}\" isn't a valid server address")))?;
        Ok(Http {
            client: build_client(accept_invalid_certs)?,
            origin,
            user: user.to_string(),
            password: password.to_string(),
        })
    }

    pub fn host(&self) -> String {
        self.origin.host_str().unwrap_or("the server").to_string()
    }

    pub fn origin(&self) -> &Url {
        &self.origin
    }

    /// Resolves an href (absolute path or URL) against the account's origin. A URL to any
    /// other host, port or scheme is refused: it would receive the app password.
    pub fn url(&self, href: &str) -> NetResult<Url> {
        let url = self
            .origin
            .join(href)
            .map_err(|_| NetError::Refused(format!("the server gave an invalid address ({href})")))?;
        if origin_of(&url) != origin_of(&self.origin) {
            return Err(NetError::Refused(format!(
                "refusing to follow an address on {} (not {}): every request carries the app password",
                url.host_str().unwrap_or("another host"),
                self.host()
            )));
        }
        Ok(url)
    }

    /// Sends one request, reading at most [`MULTISTATUS_LIMIT`] bytes of response. 401
    /// becomes `Auth`, 5xx and transport failures `Offline`; any other status comes back for
    /// the caller to judge.
    pub async fn send(
        &self,
        method: &str,
        url: &Url,
        headers: &[(&str, &str)],
        body: Option<String>,
    ) -> NetResult<Resp> {
        self.send_limited(method, url, headers, body, MULTISTATUS_LIMIT).await
    }

    /// [`Http::send`] for a single object (GET, PUT, DELETE): at most [`OBJECT_LIMIT`] bytes,
    /// and a 5xx comes back as a response, so sync can retry that one object later instead
    /// of stopping the whole account.
    pub async fn send_object(
        &self,
        method: &str,
        url: &Url,
        headers: &[(&str, &str)],
        body: Option<String>,
    ) -> NetResult<Resp> {
        self.exchange(method, url, headers, body, OBJECT_LIMIT, true).await
    }

    /// [`Http::send`] reading at most `limit` bytes of response body.
    pub async fn send_limited(
        &self,
        method: &str,
        url: &Url,
        headers: &[(&str, &str)],
        body: Option<String>,
        limit: usize,
    ) -> NetResult<Resp> {
        self.exchange(method, url, headers, body, limit, false).await
    }

    async fn exchange(
        &self,
        method: &str,
        url: &Url,
        headers: &[(&str, &str)],
        body: Option<String>,
        limit: usize,
        server_errors_ok: bool,
    ) -> NetResult<Resp> {
        if origin_of(url) != origin_of(&self.origin) {
            return Err(NetError::Refused(format!("refusing a request to {}", url.host_str().unwrap_or("?"))));
        }
        let method = Method::from_bytes(method.as_bytes()).expect("valid method");
        let mut req = self.client.request(method.clone(), url.clone()).basic_auth(&self.user, Some(&self.password));
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        if let Some(b) = body {
            req = req.body(b);
        }
        let resp = req.send().await.map_err(|e| transport_error(e, &self.host()))?;
        let status = resp.status();
        let header = |name: &str| resp.headers().get(name).and_then(|v| v.to_str().ok()).map(str::to_string);
        let etag = header("etag");
        let location = header("location");
        if status == StatusCode::UNAUTHORIZED {
            return Err(NetError::Auth(format!(
                "{} refused the user name or app password",
                self.host()
            )));
        }
        let body = read_capped(resp, limit, &self.host()).await?;
        if status.is_server_error() && !server_errors_ok {
            log::debug!("dav: {method} {url} -> {status}: {}", body.chars().take(300).collect::<String>());
            return Err(NetError::Offline(format!(
                "{} had a problem ({}); will try again later",
                self.host(),
                status
            )));
        }
        Ok(Resp { status: status.as_u16(), etag, location, body })
    }

    /// PROPFIND with the given Depth and props body; expects a multistatus.
    pub async fn propfind(&self, url: &Url, depth: u8, body: &str) -> NetResult<(Resp, Option<Multistatus>)> {
        let depth = depth.to_string();
        let resp = self
            .send(
                "PROPFIND",
                url,
                &[("Depth", &depth), ("Content-Type", "application/xml; charset=utf-8")],
                Some(body.to_string()),
            )
            .await?;
        let ms = if resp.status == 207 { Some(parse_multistatus(&resp.body)?) } else { None };
        Ok((resp, ms))
    }

    /// REPORT with the given body and Depth.
    pub async fn report(&self, url: &Url, depth: Option<u8>, body: &str) -> NetResult<Resp> {
        let depth = depth.map(|d| d.to_string());
        let mut headers = vec![("Content-Type", "application/xml; charset=utf-8")];
        if let Some(d) = &depth {
            headers.push(("Depth", d));
        }
        self.send("REPORT", url, &headers, Some(body.to_string())).await
    }
}

/// Reads a response body as text, giving up (and dropping the connection) once it passes
/// `limit` bytes: up front from Content-Length when the server sends one, else while
/// streaming. Counts the decoded bytes, so a small gzip bomb is caught too.
pub(crate) async fn read_capped(mut resp: reqwest::Response, limit: usize, host: &str) -> NetResult<String> {
    let too_big = || {
        NetError::Refused(format!(
            "{host} sent a response larger than {} MB; it was not read",
            (limit / (1024 * 1024)).max(1)
        ))
    };
    if resp.content_length().is_some_and(|n| n > limit as u64) {
        return Err(too_big());
    }
    let mut buf: Vec<u8> = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(|e| transport_error(e, host))? {
        if buf.len() + chunk.len() > limit {
            return Err(too_big());
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(match String::from_utf8(buf) {
        Ok(s) => s,
        Err(e) => String::from_utf8_lossy(e.as_bytes()).into_owned(),
    })
}

// ------------------------------------------------------------- request bodies

pub(crate) const PROPFIND_PRINCIPAL: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<d:propfind xmlns:d="DAV:"><d:prop><d:current-user-principal/></d:prop></d:propfind>"#;

pub(crate) const PROPFIND_HOMES: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<d:propfind xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav" xmlns:card="urn:ietf:params:xml:ns:carddav">
<d:prop><c:calendar-home-set/><card:addressbook-home-set/><c:calendar-user-address-set/></d:prop></d:propfind>"#;

pub(crate) const PROPFIND_COLLECTIONS: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<d:propfind xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav" xmlns:cs="http://calendarserver.org/ns/" xmlns:a="http://apple.com/ns/ical/">
<d:prop><d:resourcetype/><d:displayname/><a:calendar-color/><c:supported-calendar-component-set/>
<d:current-user-privilege-set/><cs:getctag/><d:sync-token/></d:prop></d:propfind>"#;

/// The collection's own sync-token and ctag (Depth 0).
pub(crate) const PROPFIND_TOKEN: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<d:propfind xmlns:d="DAV:" xmlns:cs="http://calendarserver.org/ns/"><d:prop><d:sync-token/><cs:getctag/></d:prop></d:propfind>"#;

/// Every member's ETag (Depth 1), for the full-listing fallback.
pub(crate) const PROPFIND_ETAGS: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<d:propfind xmlns:d="DAV:"><d:prop><d:getetag/><d:resourcetype/></d:prop></d:propfind>"#;

pub(crate) fn sync_collection_body(token: Option<&str>) -> String {
    format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<d:sync-collection xmlns:d="DAV:"><d:sync-token>{}</d:sync-token><d:sync-level>1</d:sync-level><d:prop><d:getetag/></d:prop></d:sync-collection>"#,
        xml_escape(token.unwrap_or(""))
    )
}

/// addressbook-multiget / calendar-multiget for these hrefs.
pub(crate) fn multiget_body(address_book: bool, hrefs: &[String]) -> String {
    let (root, ns, data) = if address_book {
        ("addressbook-multiget", CARDDAV, "address-data")
    } else {
        ("calendar-multiget", CALDAV, "calendar-data")
    };
    let mut body = format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<x:{root} xmlns:d="DAV:" xmlns:x="{ns}"><d:prop><d:getetag/><x:{data}/></d:prop>"#
    );
    for h in hrefs {
        body.push_str(&format!("<d:href>{}</d:href>", xml_escape(h)));
    }
    body.push_str(&format!("</x:{root}>"));
    body
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dav_xml_entities_and_char_refs() {
        let n = parse_xml(
            r#"<?xml version="1.0"?><a xmlns="DAV:"><b>x &amp; y&#13;&#10;&lt;z&gt;</b><c/></a>"#,
        )
        .unwrap();
        assert!(n.is(DAV, "a"));
        assert_eq!(n.child(DAV, "b").unwrap().text, "x & y\r\n<z>");
        assert!(n.child(DAV, "c").is_some());
    }

    #[test]
    fn dav_xml_refuses_dtd_and_unknown_entities() {
        assert!(parse_xml(r#"<?xml version="1.0"?><!DOCTYPE a [<!ENTITY x "y">]><a>&x;</a>"#).is_err());
        assert!(parse_xml(r#"<a>&nope;</a>"#).is_err());
        assert!(parse_xml(r#"<a><b></a>"#).is_err());
    }

    #[test]
    fn dav_href_normalisation() {
        assert_eq!(norm_href("/remote.php/dav/a%40b/x%20y.ics"), "/remote.php/dav/a@b/x%20y.ics");
        assert_eq!(norm_href("http://h:8088/remote.php/dav/a@b/x y.ics"), "/remote.php/dav/a@b/x%20y.ics");
        assert_eq!(norm_href("/p/%e2%82%ac.vcf"), "/p/%E2%82%AC.vcf");
        assert_eq!(norm_href("/p/50%"), "/p/50%25");
        assert_eq!(object_name("ABC-123@x", "ics"), "ABC-123@x.ics");
        assert!(object_name("a/../b", "vcf").ends_with(".vcf"));
        assert!(!object_name("a/../b", "vcf").contains('/'));
    }

    #[test]
    fn dav_server_url_normalisation_and_origin_pin() {
        assert_eq!(normalize_server("cloud.example.com/").unwrap().as_str(), "https://cloud.example.com/");
        assert_eq!(normalize_server("http://localhost:8088/index.php/").unwrap().as_str(), "http://localhost:8088/");
        assert_eq!(normalize_server("https://h/nextcloud/").unwrap().as_str(), "https://h/nextcloud");
        assert!(normalize_server("").is_err());
        assert!(normalize_server("ftp://h").is_err());
        let http = Http::new(&normalize_server("http://localhost:8088").unwrap(), "u", "p", false).unwrap();
        assert_eq!(http.url("/remote.php/dav/").unwrap().as_str(), "http://localhost:8088/remote.php/dav/");
        assert!(http.url("http://evil.example/remote.php/dav/").is_err());
        assert!(http.url("//evil.example/x").is_err());
        assert!(http.url("https://localhost:8088/x").is_err());
    }

    #[test]
    fn dav_multiget_body_escapes_hrefs() {
        let b = multiget_body(true, &["/a&b.vcf".into()]);
        assert!(b.contains("addressbook-multiget"));
        assert!(b.contains("<d:href>/a&amp;b.vcf</d:href>"));
        assert!(multiget_body(false, &[]).contains("calendar-data"));
        assert!(sync_collection_body(Some("http://x/&1")).contains("http://x/&amp;1"));
    }

    #[test]
    fn dav_xml_depth_and_size_limits() {
        let nest = |d: usize| format!("{}{}", "<a>".repeat(d), "</a>".repeat(d));
        assert!(parse_xml(&nest(MAX_XML_DEPTH)).is_ok());
        let err = parse_xml(&nest(MAX_XML_DEPTH + 1)).unwrap_err().to_string();
        assert!(err.contains("nested more than 64 deep"), "{err}");
        let wide = format!("<a>{}</a>", "<b/>".repeat(MAX_XML_NODES));
        let err = parse_xml(&wide).unwrap_err().to_string();
        assert!(err.contains("more than 2000000 elements"), "{err}");
    }

    /// Serves one canned HTTP response on a local port; returns its URL.
    async fn serve_once(response: Vec<u8>) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut req = [0u8; 4096];
            let _ = sock.read(&mut req).await;
            let _ = sock.write_all(&response).await;
            let _ = sock.shutdown().await;
        });
        format!("http://{addr}/")
    }

    #[tokio::test]
    async fn dav_response_body_limits() {
        let http = |url: &str| Http::new(&Url::parse(url).unwrap(), "u", "p", false).unwrap();

        // Content-Length over the limit: refused before reading.
        let url = serve_once(b"HTTP/1.1 200 OK\r\nContent-Length: 5000\r\n\r\n".to_vec()).await;
        let h = http(&url);
        let err = h.send_limited("GET", &Url::parse(&url).unwrap(), &[], None, 1024).await.unwrap_err();
        assert!(err.to_string().contains("larger than"), "{err}");

        // No Content-Length (chunked), streaming past the limit: refused part-way.
        let mut chunked = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n".to_vec();
        for _ in 0..8 {
            chunked.extend_from_slice(format!("{:x}\r\n{}\r\n", 512, "x".repeat(512)).as_bytes());
        }
        chunked.extend_from_slice(b"0\r\n\r\n");
        let url = serve_once(chunked.clone()).await;
        let h = http(&url);
        let err = h.send_limited("GET", &Url::parse(&url).unwrap(), &[], None, 1024).await.unwrap_err();
        assert!(err.to_string().contains("larger than"), "{err}");

        // Within the limit: read in full.
        let url = serve_once(chunked).await;
        let h = http(&url);
        let resp = h.send_limited("GET", &Url::parse(&url).unwrap(), &[], None, 8192).await.unwrap();
        assert_eq!(resp.body.len(), 4096);

        // The default caps are the agreed sizes.
        assert_eq!(MULTISTATUS_LIMIT, 64 * 1024 * 1024);
        assert_eq!(OBJECT_LIMIT, 16 * 1024 * 1024);
    }

    #[test]
    fn dav_error_condition_found() {
        let body = r#"<?xml version="1.0" encoding="utf-8"?>
<d:error xmlns:d="DAV:" xmlns:s="http://sabredav.org/ns">
  <s:exception>Sabre\DAV\Exception\InvalidSyncToken</s:exception>
  <s:message>Invalid or unknown sync token</s:message>
  <d:valid-sync-token/>
</d:error>"#;
        assert_eq!(dav_error_condition(body).as_deref(), Some("valid-sync-token"));
        assert_eq!(dav_error_condition("<html/>"), None);
    }
}
