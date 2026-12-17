//! IMAP connection helpers: connect (TLS, STARTTLS or plain) and log in with friendly errors,
//! capability detection, folder roles, modified UTF-7 names and UID sets.

use std::fmt::Debug;
use std::future::Future;
use std::time::Duration;

use async_imap::types::NameAttribute;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;

use crate::model::{Account, AccountInput, FolderRole, OutgoingInput, Security, SmtpAuth};
use crate::oauth::{xoauth2_string, Credential};

/// Time allowed to connect, secure the connection and sign in.
pub(crate) const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// Time allowed for one ordinary command.
pub(crate) const COMMAND_TIMEOUT: Duration = Duration::from_secs(60);
/// Time allowed for one batch fetch of full messages.
pub(crate) const FETCH_TIMEOUT: Duration = Duration::from_secs(300);

pub(crate) trait Io: AsyncRead + AsyncWrite + Unpin + Send + Debug {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send + Debug> Io for T {}

pub(crate) type Stream = Box<dyn Io>;
pub(crate) type Session = async_imap::Session<Stream>;

/// A network failure, sorted by what the sync loop should do about it.
#[derive(Debug)]
pub(crate) enum NetError {
    /// Can't reach the server or the connection dropped: retry later.
    Offline(String),
    /// The server refused the credentials.
    Auth(String),
    /// An OAuth2 account must be signed in again (the provider refused its refresh token, or
    /// a server refused even a new access token). The message says so in full.
    SignIn(String),
    /// The connection can't be secured as configured (untrusted certificate, no STARTTLS).
    /// Retrying won't help until the settings change.
    Security(String),
    /// The server answered NO/BAD (or similar) to one command; the connection is still fine.
    Refused(String),
    /// A local (database) error.
    Store(crate::Error),
}

impl NetError {
    pub(crate) fn message(&self) -> String {
        match self {
            NetError::Offline(m)
            | NetError::Auth(m)
            | NetError::SignIn(m)
            | NetError::Security(m)
            | NetError::Refused(m) => {
                m.clone()
            }
            NetError::Store(e) => e.to_string(),
        }
    }
}

impl std::fmt::Display for NetError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message())
    }
}

impl From<crate::Error> for NetError {
    fn from(e: crate::Error) -> Self {
        NetError::Store(e)
    }
}

impl From<async_imap::error::Error> for NetError {
    fn from(e: async_imap::error::Error) -> Self {
        use async_imap::error::Error as E;
        match e {
            E::No(m) => NetError::Refused(format!("the server refused: {}", server_text(&m))),
            E::Bad(m) => NetError::Refused(format!("the server rejected the command: {}", server_text(&m))),
            E::Validate(v) => NetError::Refused(format!("invalid name: {v}")),
            E::Append => NetError::Refused("the server refused to store the message".into()),
            E::Io(io) => NetError::Offline(format!("connection lost ({io})")),
            E::ConnectionLost => NetError::Offline("connection lost".into()),
            E::Parse(p) => NetError::Offline(format!("unexpected server response ({p})")),
            other => NetError::Offline(other.to_string()),
        }
    }
}

/// The human part of a NO/BAD response. async-imap formats it as
/// `code: None, info: Some("...")`; keep just the text.
pub(crate) fn server_text(m: &str) -> String {
    if let Some(start) = m.find("info: Some(\"") {
        let rest = &m[start + "info: Some(\"".len()..];
        if let Some(end) = rest.rfind("\")") {
            return rest[..end].replace("\\\"", "\"").trim().to_string();
        }
    }
    if m.contains("info: None") {
        return "no reason given".to_string();
    }
    m.trim().to_string()
}

impl From<NetError> for crate::Error {
    fn from(e: NetError) -> Self {
        match e {
            NetError::Store(e) => e,
            other => crate::Error::Imap(other.message()),
        }
    }
}

pub(crate) type NetResult<T> = std::result::Result<T, NetError>;

/// Runs one IMAP command with a time limit.
pub(crate) async fn timed<T, E: Into<NetError>>(
    limit: Duration,
    fut: impl Future<Output = std::result::Result<T, E>>,
) -> NetResult<T> {
    match tokio::time::timeout(limit, fut).await {
        Ok(r) => r.map_err(Into::into),
        Err(_) => Err(NetError::Offline("the server stopped responding (timed out)".into())),
    }
}

/// Where and how to connect: the IMAP or SMTP half of an account.
#[derive(Debug, Clone)]
pub(crate) struct ServerConfig {
    pub host: String,
    pub port: u16,
    pub security: Security,
    pub username: String,
    pub accept_invalid_certs: bool,
}

impl ServerConfig {
    pub(crate) fn imap(a: &Account) -> Self {
        ServerConfig {
            host: a.imap_host.trim().to_string(),
            port: a.imap_port,
            security: a.imap_security,
            username: a.username.clone(),
            accept_invalid_certs: a.accept_invalid_certs,
        }
    }

    pub(crate) fn imap_input(a: &AccountInput) -> Self {
        ServerConfig {
            host: a.imap_host.trim().to_string(),
            port: a.imap_port,
            security: a.imap_security,
            username: a.username.clone(),
            accept_invalid_certs: a.accept_invalid_certs,
        }
    }

    /// The outgoing half of a password account. The user name follows its
    /// [`SmtpAuth`]: the incoming one, its own, or none (an empty one never signs in).
    pub(crate) fn smtp(a: &Account) -> Self {
        Self::smtp_parts(&a.smtp_host, a.smtp_port, a.smtp_security, smtp_login(a.smtp_auth, &a.username, &a.smtp_username), a.accept_invalid_certs)
    }

    pub(crate) fn smtp_input(a: &AccountInput) -> Self {
        Self::smtp_parts(&a.smtp_host, a.smtp_port, a.smtp_security, smtp_login(a.smtp_auth, &a.username, &a.smtp_username), a.accept_invalid_certs)
    }

    /// An account's outgoing server with these (new, not yet saved) settings.
    pub(crate) fn smtp_outgoing(a: &Account, out: &OutgoingInput) -> Self {
        Self::smtp_parts(&out.smtp_host, out.smtp_port, out.smtp_security, smtp_login(out.smtp_auth, &a.username, &out.smtp_username), a.accept_invalid_certs)
    }

    fn smtp_parts(host: &str, port: u16, security: Security, username: String, accept_invalid_certs: bool) -> Self {
        ServerConfig { host: host.trim().to_string(), port, security, username, accept_invalid_certs }
    }
}

/// The user name the outgoing server signs in with; empty for none.
fn smtp_login(auth: SmtpAuth, incoming: &str, outgoing: &str) -> String {
    match auth {
        SmtpAuth::SameAsIncoming => incoming.to_string(),
        SmtpAuth::Separate => outgoing.trim().to_string(),
        SmtpAuth::None => String::new(),
    }
}

/// Server extensions the sync code cares about.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Caps {
    pub mv: bool,
    pub uidplus: bool,
    pub idle: bool,
    pub condstore: bool,
}

fn unreachable_msg(cfg: &ServerConfig, why: &str) -> String {
    format!("Couldn't reach {}:{} ({why})", cfg.host, cfg.port)
}

/// Short reason for a failed TCP connect.
pub(crate) fn io_reason(e: &std::io::Error) -> String {
    use std::io::ErrorKind as K;
    match e.kind() {
        K::ConnectionRefused => "connection refused".into(),
        K::TimedOut => "timed out".into(),
        K::NotFound => "host not found".into(),
        K::ConnectionReset | K::ConnectionAborted => "connection reset".into(),
        _ => {
            let s = e.to_string();
            let lower = s.to_lowercase();
            if lower.contains("no such host")
                || lower.contains("failed to lookup")
                || lower.contains("not known")
                || lower.contains("nodename nor servname")
                || lower.contains("name or service")
            {
                "host not found".into()
            } else {
                s
            }
        }
    }
}

async fn tcp(cfg: &ServerConfig) -> NetResult<TcpStream> {
    if cfg.host.is_empty() {
        return Err(NetError::Offline("No server name given".into()));
    }
    match tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect((cfg.host.as_str(), cfg.port))).await
    {
        Err(_) => Err(NetError::Offline(unreachable_msg(cfg, "timed out"))),
        Ok(Err(e)) => Err(NetError::Offline(unreachable_msg(cfg, &io_reason(&e)))),
        Ok(Ok(s)) => {
            let _ = s.set_nodelay(true);
            Ok(s)
        }
    }
}

#[cfg(not(target_os = "android"))]
async fn tls<S: AsyncRead + AsyncWrite + Unpin>(
    cfg: &ServerConfig,
    stream: S,
) -> NetResult<async_native_tls::TlsStream<S>> {
    let connector = async_native_tls::TlsConnector::new()
        .danger_accept_invalid_certs(cfg.accept_invalid_certs)
        .danger_accept_invalid_hostnames(cfg.accept_invalid_certs);
    tls_result(cfg, tokio::time::timeout(CONNECT_TIMEOUT, connector.connect(cfg.host.as_str(), stream)).await)
}

/// Android: rustls against the system CAs (see `tls_android`).
#[cfg(target_os = "android")]
async fn tls<S: AsyncRead + AsyncWrite + Unpin>(
    cfg: &ServerConfig,
    stream: S,
) -> NetResult<tokio_rustls::client::TlsStream<S>> {
    let connector =
        tokio_rustls::TlsConnector::from(std::sync::Arc::new(crate::tls_android::client_config(cfg.accept_invalid_certs)));
    let name = rustls::pki_types::ServerName::try_from(cfg.host.clone())
        .map_err(|e| NetError::Offline(format!("{} isn't a valid server name: {e}", cfg.host)))?;
    tls_result(cfg, tokio::time::timeout(CONNECT_TIMEOUT, connector.connect(name, stream)).await)
}

/// Sorts the outcome of a TLS handshake into a stream or a friendly error.
fn tls_result<T, E: std::error::Error>(
    cfg: &ServerConfig,
    outcome: Result<Result<T, E>, tokio::time::error::Elapsed>,
) -> NetResult<T> {
    match outcome {
        Err(_) => Err(NetError::Offline(unreachable_msg(cfg, "timed out"))),
        Ok(Err(e)) => {
            let text = error_chain(&e);
            match certificate_problem(&text) {
                Some(why) => Err(NetError::Security(certificate_message(&cfg.host, why))),
                None => Err(NetError::Offline(format!("Couldn't make a secure connection to {}: {text}", cfg.host))),
            }
        }
        Ok(Ok(s)) => Ok(s),
    }
}

/// An error and all its sources, joined, so the root cause (often a certificate problem
/// buried two levels down) can be recognised.
pub(crate) fn error_chain(e: &dyn std::error::Error) -> String {
    let mut text = e.to_string();
    let mut source = e.source();
    while let Some(s) = source {
        let more = s.to_string();
        if !text.contains(&more) {
            text.push_str(": ");
            text.push_str(&more);
        }
        source = s.source();
    }
    text
}

/// Why a server's certificate was rejected, recognised from the TLS library's error text
/// (SChannel on Windows, Security.framework on macOS, OpenSSL on Linux). `None` if the
/// failure wasn't about the certificate.
pub(crate) fn certificate_problem(text: &str) -> Option<&'static str> {
    let l = text.to_lowercase();
    let any = |needles: &[&str]| needles.iter().any(|n| l.contains(n));
    // SChannel codes: CERT_E_EXPIRED, SEC_E_CERT_EXPIRED.
    if any(&["certificate has expired", "certificate expired", "not within its validity", "-2146762495", "-2146893016"]) {
        return Some("it has expired");
    }
    // CERT_E_CN_NO_MATCH, SEC_E_WRONG_PRINCIPAL.
    if any(&[
        "hostname mismatch",
        "name mismatch",
        "principal name is incorrect",
        "cn name does not match",
        "certificate not valid for",
        "-2146762481",
        "-2146893022",
    ]) {
        return Some("it was issued for a different server name");
    }
    // CERT_E_UNTRUSTEDROOT, SEC_E_UNTRUSTED_ROOT, CERT_E_CHAINING.
    if any(&[
        "self signed",
        "self-signed",
        "not trusted",
        "untrusted",
        "unable to get local issuer",
        "certificate verify failed",
        "unknown ca",
        "unknownissuer",
        "unknown issuer",
        "invalid peer certificate",
        "-2146762487",
        "-2146893019",
        "-2146762486",
    ]) {
        return Some("it's self-signed or from an unknown authority");
    }
    None
}

/// The message shown when a server's certificate is rejected.
pub(crate) fn certificate_message(host: &str, why: &str) -> String {
    format!(
        "Couldn't make a secure connection to {host}: the server's certificate isn't trusted ({why}). \
         If this is a server you run yourself, tick \"Accept invalid certificates\" in the account settings."
    )
}

/// The message shown when STARTTLS was asked for but the server doesn't offer it.
pub(crate) fn no_starttls_message(host: &str, port: u16) -> String {
    format!(
        "{host} doesn't support STARTTLS on port {port}. Try SSL/TLS instead (usually port 993 for \
         IMAP, 465 for SMTP)."
    )
}

/// True if a refused sign-in was refused because the connection isn't encrypted (Dovecot's
/// default: "[PRIVACYREQUIRED] Cleartext authentication disallowed on non-secure (SSL/TLS)
/// connections"), not because of the password.
pub(crate) fn needs_encryption(security: Security, server_text: &str) -> bool {
    let l = server_text.to_lowercase();
    l.contains("[privacyrequired]")
        || (security == Security::None
            && ["cleartext", "plaintext", "logindisabled", "ssl/tls", "encrypt"].iter().any(|n| l.contains(n)))
}

/// The message shown when the server only takes passwords over an encrypted connection.
pub(crate) fn encryption_required_message(host: &str) -> String {
    format!(
        "{host} only accepts passwords over an encrypted connection. Choose STARTTLS (usually port \
         143 for IMAP, 587 for SMTP) or SSL/TLS (usually port 993 for IMAP, 465 for SMTP)."
    )
}

/// SASL XOAUTH2 for `AUTHENTICATE`: the first (empty) challenge gets the token string; a
/// second challenge is the server's error report (base64 JSON), which takes an empty answer
/// before the server's NO.
pub(crate) struct XOAuth2 {
    response: Option<String>,
}

impl XOAuth2 {
    pub(crate) fn new(user: &str, token: &str) -> Self {
        XOAuth2 { response: Some(xoauth2_string(user, token)) }
    }
}

impl async_imap::Authenticator for XOAuth2 {
    type Response = String;
    fn process(&mut self, challenge: &[u8]) -> String {
        match self.response.take() {
            Some(r) => r,
            None => {
                log::info!("XOAUTH2 refused: {}", String::from_utf8_lossy(challenge));
                String::new()
            }
        }
    }
}

/// Opens a connection and signs in: LOGIN with a password, AUTHENTICATE XOAUTH2 with an
/// access token. `disabled` lists capabilities to ignore even if the server offers them
/// (tests use it to exercise fallbacks).
pub(crate) async fn connect(
    cfg: &ServerConfig,
    credential: &Credential,
    disabled: &[String],
) -> NetResult<(Session, Caps)> {
    let tcp = tcp(cfg).await?;
    let stream: Stream = match cfg.security {
        Security::Tls => Box::new(tls(cfg, tcp).await?),
        Security::None => Box::new(tcp),
        Security::StartTls => {
            let mut client = async_imap::Client::new(tcp);
            greeting(cfg, &mut client).await?;
            match tokio::time::timeout(CONNECT_TIMEOUT, client.run_command_and_check_ok("STARTTLS", None))
                .await
            {
                Err(_) => return Err(NetError::Offline(unreachable_msg(cfg, "timed out"))),
                Ok(Err(async_imap::error::Error::Io(e))) => {
                    return Err(NetError::Offline(unreachable_msg(cfg, &io_reason(&e))))
                }
                Ok(Err(async_imap::error::Error::ConnectionLost)) => {
                    return Err(NetError::Offline(unreachable_msg(cfg, "the server closed the connection")))
                }
                Ok(Err(e)) => {
                    log::info!("STARTTLS refused by {}: {e}", cfg.host);
                    return Err(NetError::Security(no_starttls_message(&cfg.host, cfg.port)));
                }
                Ok(Ok(_)) => {}
            }
            Box::new(tls(cfg, client.into_inner()).await?)
        }
    };
    let mut client = async_imap::Client::new(stream);
    if cfg.security != Security::StartTls {
        greeting(cfg, &mut client).await?;
    }
    let sign_in = async {
        match credential {
            Credential::Password(p) => client.login(&cfg.username, p).await,
            Credential::Bearer(t) => client.authenticate("XOAUTH2", XOAuth2::new(&cfg.username, t)).await,
        }
    };
    let mut session = match tokio::time::timeout(CONNECT_TIMEOUT, sign_in).await {
        Err(_) => return Err(NetError::Offline(unreachable_msg(cfg, "timed out"))),
        Ok(Err((async_imap::error::Error::No(m) | async_imap::error::Error::Bad(m), _))) => {
            let text = server_text(&m);
            let how = if credential.is_bearer() { "AUTHENTICATE XOAUTH2" } else { "LOGIN" };
            log::info!("{how} refused by {}: {text}", cfg.host);
            if !credential.is_bearer() && needs_encryption(cfg.security, &text) {
                return Err(NetError::Security(encryption_required_message(&cfg.host)));
            }
            return Err(NetError::Auth(format!(
                "Couldn't sign in to {}: authentication failed",
                cfg.host
            )))
        }
        Ok(Err((e, _))) => {
            return Err(NetError::Offline(format!("Couldn't sign in to {}: {e}", cfg.host)))
        }
        Ok(Ok(s)) => s,
    };
    let caps = timed(CONNECT_TIMEOUT, session.capabilities()).await?;
    let has = |name: &str| caps.has_str(name) && !disabled.iter().any(|d| d.eq_ignore_ascii_case(name));
    let caps = Caps { mv: has("MOVE"), uidplus: has("UIDPLUS"), idle: has("IDLE"), condstore: has("CONDSTORE") };
    Ok((session, caps))
}

async fn greeting<T: AsyncRead + AsyncWrite + Unpin + Debug + Send>(
    cfg: &ServerConfig,
    client: &mut async_imap::Client<T>,
) -> NetResult<()> {
    match tokio::time::timeout(CONNECT_TIMEOUT, client.read_response()).await {
        Err(_) => Err(NetError::Offline(unreachable_msg(cfg, "no greeting from the server"))),
        Ok(Err(e)) => Err(NetError::Offline(unreachable_msg(cfg, &io_reason(&e)))),
        Ok(Ok(None)) => Err(NetError::Offline(unreachable_msg(cfg, "the server closed the connection"))),
        Ok(Ok(Some(_))) => Ok(()),
    }
}

/// Signs out politely, ignoring errors (the connection is being dropped anyway).
pub(crate) async fn logout(mut session: Session) {
    let _ = tokio::time::timeout(Duration::from_secs(5), session.logout()).await;
}

// ------------------------------------------------------------------ folders

/// LIST attributes as plain strings ("\\Sent", "\\Noselect", ...), lower-cased.
pub(crate) fn attribute_names(attrs: &[NameAttribute<'_>]) -> Vec<String> {
    attrs
        .iter()
        .map(|a| match a {
            NameAttribute::NoInferiors => "\\noinferiors".to_string(),
            NameAttribute::NoSelect => "\\noselect".to_string(),
            NameAttribute::Marked => "\\marked".to_string(),
            NameAttribute::Unmarked => "\\unmarked".to_string(),
            NameAttribute::All => "\\all".to_string(),
            NameAttribute::Archive => "\\archive".to_string(),
            NameAttribute::Drafts => "\\drafts".to_string(),
            NameAttribute::Flagged => "\\flagged".to_string(),
            NameAttribute::Junk => "\\junk".to_string(),
            NameAttribute::Sent => "\\sent".to_string(),
            NameAttribute::Trash => "\\trash".to_string(),
            NameAttribute::Extension(s) => s.to_lowercase(),
            #[allow(unreachable_patterns)]
            _ => String::new(),
        })
        .collect()
}

/// True if `s` can go in a STORE as a keyword: an IMAP atom, optionally starting with `$`
/// (no system flags, spaces or brackets).
pub(crate) fn is_keyword(s: &str) -> bool {
    let rest = s.strip_prefix('$').unwrap_or(s);
    !rest.is_empty() && s.len() <= 64 && rest.chars().all(|c| c.is_ascii_alphanumeric() || "_-.".contains(c))
}

/// True if the folder can't be selected (a pure container).
pub(crate) fn is_noselect(attrs: &[String]) -> bool {
    attrs.iter().any(|a| a == "\\noselect" || a == "\\nonexistent")
}

/// Role from SPECIAL-USE attributes (RFC 6154). `\All` is ignored on purpose.
pub(crate) fn special_use_role(path: &str, attrs: &[String]) -> Option<FolderRole> {
    if path.eq_ignore_ascii_case("INBOX") {
        return Some(FolderRole::Inbox);
    }
    attrs.iter().find_map(|a| match a.as_str() {
        "\\sent" => Some(FolderRole::Sent),
        "\\drafts" => Some(FolderRole::Drafts),
        "\\trash" => Some(FolderRole::Trash),
        "\\junk" => Some(FolderRole::Junk),
        "\\archive" => Some(FolderRole::Archive),
        _ => None,
    })
}

/// Whether a folder holds copies of mail kept in the other folders, so downloading it
/// would duplicate them: `"all"` for SPECIAL-USE `\All` (Gmail's All Mail), `"flagged"` for
/// `\Flagged` (Gmail's Starred), or the same by Gmail's names when the server doesn't mark
/// them ("[Gmail]/All Mail", "[Google Mail]/All Mail", and Starred likewise).
pub(crate) fn aggregate_kind(path: &str, attrs: &[String]) -> Option<&'static str> {
    if path.eq_ignore_ascii_case("INBOX") {
        return None;
    }
    if attrs.iter().any(|a| a == "\\all") {
        return Some("all");
    }
    if attrs.iter().any(|a| a == "\\flagged") {
        return Some("flagged");
    }
    let name = decode_utf7(path).to_lowercase();
    let (top, leaf) = name.split_once('/')?;
    if top != "[gmail]" && top != "[google mail]" {
        return None;
    }
    match leaf {
        "all mail" => Some("all"),
        "starred" => Some("flagged"),
        _ => None,
    }
}

/// Role guessed from the folder's name, for servers without SPECIAL-USE. Only top-level
/// folders and direct children of INBOX count ("Projects/Archive" is just a folder).
pub(crate) fn name_role(path: &str, delimiter: Option<&str>) -> Option<FolderRole> {
    if path.eq_ignore_ascii_case("INBOX") {
        return Some(FolderRole::Inbox);
    }
    let leaf = role_leaf(path, delimiter)?;
    Some(match leaf.as_str() {
        "sent" | "sent items" | "sent messages" | "sent mail" => FolderRole::Sent,
        "drafts" | "draft" => FolderRole::Drafts,
        "trash" | "deleted items" | "deleted messages" | "bin" | "deleted" => FolderRole::Trash,
        "junk" | "junk email" | "junk e-mail" | "spam" => FolderRole::Junk,
        "archive" | "archives" => FolderRole::Archive,
        "snoozed" => FolderRole::Snoozed,
        _ => return None,
    })
}

/// The decoded, lower-cased name of a top-level folder or a direct child of INBOX, the only
/// places a special folder's name counts ("Projects/Archive" is just a folder).
fn role_leaf(path: &str, delimiter: Option<&str>) -> Option<String> {
    let segments: Vec<&str> = match delimiter.filter(|d| !d.is_empty()) {
        Some(d) => path.split(d).collect(),
        None => vec![path],
    };
    let leaf = match segments.as_slice() {
        [one] => *one,
        [parent, leaf] if parent.eq_ignore_ascii_case("INBOX") => *leaf,
        _ => return None,
    };
    Some(decode_utf7(leaf).to_lowercase())
}

/// True if the folder's name is one a server gives a special folder with `role` in English
/// (Dovecot's `@mailbox_defaults = english`, Exchange, Gmail...) or German. Breaks ties when
/// several folders claim one role with SPECIAL-USE.
pub(crate) fn known_role_name(role: FolderRole, path: &str, delimiter: Option<&str>) -> bool {
    if name_role(path, delimiter) == Some(role) {
        return true;
    }
    let Some(leaf) = role_leaf(path, delimiter) else { return false };
    let german: &[&str] = match role {
        FolderRole::Sent => &["gesendet", "gesendete elemente", "gesendete objekte"],
        FolderRole::Drafts => &["entwürfe", "entwurf"],
        FolderRole::Trash => &["papierkorb", "gelöschte elemente", "gelöschte objekte"],
        FolderRole::Junk => &["junk-e-mail", "spamverdacht"],
        FolderRole::Archive => &["archiv"],
        FolderRole::Snoozed => &[],
        FolderRole::Inbox => &[],
    };
    german.contains(&leaf.as_str())
}

/// Display name: the last path segment, modified UTF-7 decoded. INBOX shows as "Inbox".
pub(crate) fn display_name(path: &str, delimiter: Option<&str>) -> String {
    if path.eq_ignore_ascii_case("INBOX") {
        return "Inbox".to_string();
    }
    let leaf = match delimiter.filter(|d| !d.is_empty()) {
        Some(d) => path.rsplit(d).next().unwrap_or(path),
        None => path,
    };
    let name = decode_utf7(leaf);
    if name.is_empty() {
        decode_utf7(path)
    } else {
        name
    }
}

/// Decodes an IMAP modified UTF-7 mailbox name (RFC 3501 5.1.3). Anything malformed is
/// left as it was.
pub fn decode_utf7(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(start) = rest.find('&') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        let Some(end) = after.find('-') else {
            out.push_str(&rest[start..]);
            return out;
        };
        let chunk = &after[..end];
        if chunk.is_empty() {
            out.push('&');
        } else {
            match decode_utf7_chunk(chunk) {
                Some(decoded) => out.push_str(&decoded),
                None => out.push_str(&rest[start..start + 1 + end + 1]),
            }
        }
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    out
}

fn decode_utf7_chunk(chunk: &str) -> Option<String> {
    let mut bits: u32 = 0;
    let mut nbits = 0;
    let mut bytes = Vec::new();
    for c in chunk.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b',' => 63,
            _ => return None,
        } as u32;
        bits = (bits << 6) | v;
        nbits += 6;
        if nbits >= 8 {
            nbits -= 8;
            bytes.push((bits >> nbits) as u8);
            bits &= (1 << nbits) - 1;
        }
    }
    if bytes.len() % 2 != 0 {
        return None;
    }
    let units: Vec<u16> = bytes.chunks(2).map(|b| u16::from_be_bytes([b[0], b[1]])).collect();
    String::from_utf16(&units).ok()
}

/// Encodes a name as IMAP modified UTF-7 (for creating folders with non-ASCII names).
pub fn encode_utf7(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut pending: Vec<u16> = Vec::new();
    fn flush(out: &mut String, pending: &mut Vec<u16>) {
        if pending.is_empty() {
            return;
        }
        const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+,";
        let bytes: Vec<u8> = pending.iter().flat_map(|u| u.to_be_bytes()).collect();
        out.push('&');
        let mut bits: u32 = 0;
        let mut nbits = 0;
        for b in bytes {
            bits = (bits << 8) | b as u32;
            nbits += 8;
            while nbits >= 6 {
                nbits -= 6;
                out.push(ALPHABET[((bits >> nbits) & 63) as usize] as char);
            }
        }
        if nbits > 0 {
            out.push(ALPHABET[((bits << (6 - nbits)) & 63) as usize] as char);
        }
        out.push('-');
        pending.clear();
    }
    for c in s.chars() {
        if (' '..='~').contains(&c) {
            flush(&mut out, &mut pending);
            if c == '&' {
                out.push_str("&-");
            } else {
                out.push(c);
            }
        } else {
            let mut buf = [0u16; 2];
            pending.extend_from_slice(c.encode_utf16(&mut buf));
        }
    }
    flush(&mut out, &mut pending);
    out
}

/// A folder path as it goes to the server. Paths the server listed are already modified
/// UTF-7 (pure ASCII) and pass through unchanged; a path with non-ASCII characters can only
/// have been made locally, so it is encoded.
pub(crate) fn wire_path(path: &str) -> String {
    if path.is_ascii() {
        path.to_string()
    } else {
        encode_utf7(path)
    }
}

// ---------------------------------------------------------------- uid sets

/// Compresses UIDs into IMAP sequence sets ("1:5,9,12:14"), each holding at most
/// `max_ranges` ranges so command lines stay short. Input order and duplicates don't matter.
pub fn uid_sets(uids: &[u32], max_ranges: usize) -> Vec<String> {
    let mut sorted: Vec<u32> = uids.iter().copied().filter(|&u| u > 0).collect();
    sorted.sort_unstable();
    sorted.dedup();
    let mut ranges: Vec<(u32, u32)> = Vec::new();
    for u in sorted {
        match ranges.last_mut() {
            Some((_, end)) if *end + 1 == u => *end = u,
            _ => ranges.push((u, u)),
        }
    }
    ranges
        .chunks(max_ranges.max(1))
        .map(|chunk| {
            chunk
                .iter()
                .map(|&(a, b)| if a == b { a.to_string() } else { format!("{a}:{b}") })
                .collect::<Vec<_>>()
                .join(",")
        })
        .collect()
}

/// Like [`uid_sets`], each set with the UIDs it holds.
pub fn uid_chunks(uids: &[u32], max_ranges: usize) -> Vec<(String, Vec<u32>)> {
    let mut sorted: Vec<u32> = uids.iter().copied().filter(|&u| u > 0).collect();
    sorted.sort_unstable();
    sorted.dedup();
    uid_sets(&sorted, max_ranges)
        .into_iter()
        .scan(0usize, |start, set| {
            let ranges = set.split(',').count();
            // Each set covers the next `ranges` runs of consecutive uids.
            let mut end = *start;
            for _ in 0..ranges {
                end += 1;
                while end < sorted.len() && sorted[end] == sorted[end - 1] + 1 {
                    end += 1;
                }
            }
            let chunk = sorted[*start..end].to_vec();
            *start = end;
            Some((set, chunk))
        })
        .collect()
}

/// One sequence set for all of `uids` (empty string if there are none).
pub fn uid_set(uids: &[u32]) -> String {
    uid_sets(uids, usize::MAX).into_iter().next().unwrap_or_default()
}

/// Quotes a string for use in an IMAP command.
pub(crate) fn quote(s: &str) -> String {
    let clean: String = s.chars().filter(|c| *c != '\r' && *c != '\n').collect();
    format!("\"{}\"", clean.replace('\\', "\\\\").replace('"', "\\\""))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A plain-text IMAP server for one connection that takes AUTHENTICATE XOAUTH2. Returns
    /// its config and the lines the client sent after the command (the SASL exchange).
    async fn fake_xoauth2_server(accept: bool) -> (ServerConfig, tokio::task::JoinHandle<Vec<String>>) {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let task = tokio::spawn(async move {
            let (sock, _) = listener.accept().await.unwrap();
            let (r, mut w) = sock.into_split();
            let mut r = BufReader::new(r);
            async fn read(r: &mut (impl tokio::io::AsyncBufRead + Unpin)) -> String {
                let mut line = String::new();
                let _ = r.read_line(&mut line).await;
                line.trim_end().to_string()
            }
            let mut seen = Vec::new();
            w.write_all(b"* OK [CAPABILITY IMAP4rev1 AUTH=XOAUTH2] fake ready\r\n").await.unwrap();
            let cmd = read(&mut r).await;
            let tag = cmd.split(' ').next().unwrap_or("").to_string();
            assert!(cmd.ends_with(" AUTHENTICATE XOAUTH2"), "{cmd}");
            w.write_all(b"+ \r\n").await.unwrap();
            seen.push(read(&mut r).await);
            if accept {
                w.write_all(format!("{tag} OK [CAPABILITY IMAP4rev1 IDLE] signed in\r\n").as_bytes()).await.unwrap();
                let cap = read(&mut r).await;
                let tag = cap.split(' ').next().unwrap_or("").to_string();
                w.write_all(format!("* CAPABILITY IMAP4rev1 IDLE\r\n{tag} OK done\r\n").as_bytes()).await.unwrap();
            } else {
                // Gmail's way: a challenge with the error, an empty answer, then NO.
                w.write_all(b"+ eyJzdGF0dXMiOiI0MDEiLCJzY2hlbWVzIjoiYmVhcmVyIn0=\r\n").await.unwrap();
                seen.push(read(&mut r).await);
                w.write_all(format!("{tag} NO [AUTHENTICATIONFAILED] Invalid credentials\r\n").as_bytes()).await.unwrap();
            }
            seen
        });
        let cfg = ServerConfig {
            host: "127.0.0.1".into(),
            port,
            security: Security::None,
            username: "sam@example.org".into(),
            accept_invalid_certs: false,
        };
        (cfg, task)
    }

    #[tokio::test]
    async fn imap_xoauth2_sends_the_exact_sasl_string() {
        use base64::Engine as _;
        let (cfg, server) = fake_xoauth2_server(true).await;
        let (session, caps) = connect(&cfg, &Credential::Bearer("tok-123".into()), &[]).await.unwrap();
        assert!(caps.idle);
        drop(session);
        let seen = server.await.unwrap();
        let sent = base64::engine::general_purpose::STANDARD.decode(&seen[0]).unwrap();
        assert_eq!(sent, b"user=sam@example.org\x01auth=Bearer tok-123\x01\x01");
    }

    #[tokio::test]
    async fn imap_xoauth2_refusal_is_an_auth_failure() {
        let (cfg, server) = fake_xoauth2_server(false).await;
        let e = connect(&cfg, &Credential::Bearer("stale".into()), &[]).await.unwrap_err();
        assert!(matches!(&e, NetError::Auth(m) if m.contains("authentication failed")), "{e:?}");
        let seen = server.await.unwrap();
        // The error challenge got the empty answer SASL expects.
        assert_eq!(seen[1], "");
    }

    #[test]
    fn imap_uid_set_compression() {
        assert_eq!(uid_set(&[]), "");
        assert_eq!(uid_set(&[7]), "7");
        assert_eq!(uid_set(&[14, 1, 2, 3, 4, 5, 9, 12, 13, 3]), "1:5,9,12:14");
        assert_eq!(uid_set(&[0, 2, 4]), "2,4");
        assert_eq!(uid_sets(&[1, 2, 4, 6, 7, 9], 2), vec!["1:2,4", "6:7,9"]);
        assert_eq!(
            uid_chunks(&[9, 1, 2, 4, 6, 7, 2], 2),
            vec![("1:2,4".to_string(), vec![1, 2, 4]), ("6:7,9".to_string(), vec![6, 7, 9])]
        );
        assert!(uid_chunks(&[], 2).is_empty());
    }

    #[test]
    fn imap_modified_utf7() {
        assert_eq!(decode_utf7("INBOX"), "INBOX");
        assert_eq!(decode_utf7("Entw&APw-rfe"), "Entwürfe");
        assert_eq!(decode_utf7("Gel&APY-schte Elemente"), "Gelöschte Elemente");
        assert_eq!(decode_utf7("&-Tom &- Jerry"), "&Tom & Jerry");
        assert_eq!(decode_utf7("&ZeVnLIqe-"), "日本語");
        assert_eq!(decode_utf7("&2D3eAA-"), "\u{1F600}"[..].to_string());
        // Malformed input is left alone.
        assert_eq!(decode_utf7("a&b"), "a&b");
        assert_eq!(decode_utf7("x&!!-y"), "x&!!-y");
        for s in ["Entwürfe", "日本語", "Tom & Jerry", "\u{1F600} mail", "plain"] {
            assert_eq!(decode_utf7(&encode_utf7(s)), s);
        }
        assert_eq!(encode_utf7("Entwürfe"), "Entw&APw-rfe");
        assert_eq!(encode_utf7("日本語"), "&ZeVnLIqe-");
        assert_eq!(encode_utf7("Café"), "Caf&AOk-");
        // Server paths pass through; only locally made non-ASCII ones are encoded.
        assert_eq!(wire_path("Entw&APw-rfe"), "Entw&APw-rfe");
        assert_eq!(wire_path("Tom &- Jerry"), "Tom &- Jerry");
        assert_eq!(wire_path("Archive/Café"), "Archive/Caf&AOk-");
    }

    #[test]
    fn imap_folder_roles() {
        let attrs = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(special_use_role("inbox", &[]), Some(FolderRole::Inbox));
        assert_eq!(special_use_role("Gesendet", &attrs(&["\\hasnochildren", "\\sent"])), Some(FolderRole::Sent));
        assert_eq!(special_use_role("[Gmail]/All Mail", &attrs(&["\\all"])), None);
        assert_eq!(special_use_role("Bin", &attrs(&["\\trash"])), Some(FolderRole::Trash));
        assert_eq!(special_use_role("X", &attrs(&["\\junk"])), Some(FolderRole::Junk));
        assert_eq!(special_use_role("X", &attrs(&["\\archive"])), Some(FolderRole::Archive));
        assert_eq!(special_use_role("X", &attrs(&["\\drafts"])), Some(FolderRole::Drafts));

        assert_eq!(name_role("INBOX", Some("/")), Some(FolderRole::Inbox));
        assert_eq!(name_role("Sent Items", Some("/")), Some(FolderRole::Sent));
        assert_eq!(name_role("Sent Messages", None), Some(FolderRole::Sent));
        assert_eq!(name_role("INBOX.Sent", Some(".")), Some(FolderRole::Sent));
        assert_eq!(name_role("drafts", Some(".")), Some(FolderRole::Drafts));
        assert_eq!(name_role("Deleted Items", Some("/")), Some(FolderRole::Trash));
        assert_eq!(name_role("Deleted Messages", Some("/")), Some(FolderRole::Trash));
        assert_eq!(name_role("Bin", Some("/")), Some(FolderRole::Trash));
        assert_eq!(name_role("Junk Email", Some("/")), Some(FolderRole::Junk));
        assert_eq!(name_role("Spam", Some("/")), Some(FolderRole::Junk));
        assert_eq!(name_role("Archives", Some("/")), Some(FolderRole::Archive));
        assert_eq!(name_role("Projects/Archive", Some("/")), None);
        assert_eq!(name_role("Receipts", Some("/")), None);

        assert!(known_role_name(FolderRole::Sent, "INBOX.Gesendet", Some(".")));
        assert!(known_role_name(FolderRole::Sent, "Sent Items", Some("/")));
        assert!(known_role_name(FolderRole::Drafts, "INBOX.Entw&APw-rfe", Some(".")));
        assert!(known_role_name(FolderRole::Trash, "Papierkorb", Some("/")));
        assert!(known_role_name(FolderRole::Archive, "Archiv", Some("/")));
        assert!(!known_role_name(FolderRole::Archive, "Projekte/Archiv", Some("/")));
        assert!(!known_role_name(FolderRole::Sent, "Papierkorb", Some("/")));

        assert_eq!(aggregate_kind("[Gmail]/All Mail", &attrs(&["\\all", "\\hasnochildren"])), Some("all"));
        assert_eq!(aggregate_kind("Alles", &attrs(&["\\all"])), Some("all"), "SPECIAL-USE whatever the name");
        assert_eq!(aggregate_kind("[Gmail]/Starred", &attrs(&["\\flagged"])), Some("flagged"));
        assert_eq!(aggregate_kind("Virtual/Flagged", &attrs(&["\\flagged"])), Some("flagged"));
        // Gmail without SPECIAL-USE: by name.
        assert_eq!(aggregate_kind("[Gmail]/All Mail", &[]), Some("all"));
        assert_eq!(aggregate_kind("[Google Mail]/All Mail", &[]), Some("all"));
        assert_eq!(aggregate_kind("[gmail]/all mail", &[]), Some("all"));
        assert_eq!(aggregate_kind("[Google Mail]/Starred", &[]), Some("flagged"));
        // Ordinary folders, and look-alikes elsewhere in the tree.
        assert_eq!(aggregate_kind("[Gmail]/Sent Mail", &attrs(&["\\sent"])), None);
        assert_eq!(aggregate_kind("All Mail", &[]), None);
        assert_eq!(aggregate_kind("Projects/[Gmail]/All Mail", &[]), None);
        assert_eq!(aggregate_kind("INBOX", &attrs(&["\\all"])), None);
        assert_eq!(aggregate_kind("Archive", &attrs(&["\\archive"])), None);

        assert!(is_noselect(&attrs(&["\\noselect"])));
        assert!(!is_noselect(&attrs(&["\\haschildren"])));
    }

    #[test]
    fn imap_display_names() {
        assert_eq!(display_name("INBOX", Some(".")), "Inbox");
        assert_eq!(display_name("INBOX.Receipts", Some(".")), "Receipts");
        assert_eq!(display_name("Archive/2024/Entw&APw-rfe", Some("/")), "Entwürfe");
        assert_eq!(display_name("Flat", None), "Flat");
    }

    #[test]
    fn imap_server_text() {
        assert_eq!(
            server_text("code: None, info: Some(\"CREATE failed. Mailbox  already exists.\")"),
            "CREATE failed. Mailbox  already exists."
        );
        assert_eq!(server_text("code: None, info: None"), "no reason given");
        assert_eq!(server_text(" plain "), "plain");
    }

    #[test]
    fn imap_certificate_problems() {
        let untrusted = Some("it's self-signed or from an unknown authority");
        // SChannel (Windows), as seen against GreenMail.
        assert_eq!(
            certificate_problem(
                "A certificate chain processed, but terminated in a root certificate which is not \
                 trusted by the trust provider. (os error -2146762487)"
            ),
            untrusted
        );
        // OpenSSL and Security.framework.
        assert_eq!(
            certificate_problem("error:0A000086:SSL routines::certificate verify failed: self-signed certificate"),
            untrusted
        );
        assert_eq!(certificate_problem("The certificate was not trusted."), untrusted);
        assert_eq!(
            certificate_problem("certificate verify failed: certificate has expired"),
            Some("it has expired")
        );
        assert_eq!(
            certificate_problem("The target principal name is incorrect. (os error -2146893022)"),
            Some("it was issued for a different server name")
        );
        assert_eq!(certificate_problem("hostname mismatch"), Some("it was issued for a different server name"));
        assert_eq!(certificate_problem("connection reset by peer"), None);
        let m = certificate_message("mail.example.com", "it has expired");
        assert!(m.contains("mail.example.com") && m.contains("certificate isn't trusted (it has expired)"), "{m}");
    }

    #[test]
    fn imap_encryption_required() {
        let dovecot = "[PRIVACYREQUIRED] Cleartext authentication disallowed on non-secure (SSL/TLS) connections.";
        assert!(needs_encryption(Security::None, dovecot));
        assert!(needs_encryption(Security::StartTls, dovecot));
        assert!(needs_encryption(Security::None, "Plaintext authentication disallowed"));
        assert!(!needs_encryption(Security::Tls, "Plaintext authentication disallowed"));
        assert!(!needs_encryption(Security::None, "[AUTHENTICATIONFAILED] Authentication failed."));
        let m = encryption_required_message("mail.example.com");
        assert!(m.starts_with("mail.example.com only accepts") && m.contains("STARTTLS") && m.contains("SSL/TLS"), "{m}");
    }

    #[test]
    fn imap_quote() {
        assert_eq!(quote("<a@b>"), "\"<a@b>\"");
        assert_eq!(quote("a\"b\\c\r\n"), "\"a\\\"b\\\\c\"");
    }
}

/// A fake IMAP server for the engine's tests: plain text on a free local port, LOGIN with
/// one user name and password (which a test can change), recording every login tried.
#[cfg(test)]
pub(crate) mod fake {
    use std::sync::{Arc, Mutex};

    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    /// One sign-in attempt: (user name, password, accepted).
    pub(crate) type Login = (String, String, bool);

    pub(crate) struct FakeImap {
        pub port: u16,
        logins: Arc<Mutex<Vec<Login>>>,
        password: Arc<Mutex<String>>,
    }

    impl FakeImap {
        pub(crate) fn logins(&self) -> Vec<Login> {
            self.logins.lock().unwrap().clone()
        }
        pub(crate) fn set_password(&self, password: &str) {
            *self.password.lock().unwrap() = password.to_string();
        }
    }

    /// The quoted string or atom at the front of `s`, and what follows it.
    fn word(s: &str) -> (String, &str) {
        let s = s.trim_start();
        let Some(rest) = s.strip_prefix('"') else {
            let end = s.find(' ').unwrap_or(s.len());
            return (s[..end].to_string(), &s[end..]);
        };
        let mut out = String::new();
        let mut chars = rest.char_indices();
        while let Some((i, c)) = chars.next() {
            match c {
                '\\' => {
                    if let Some((_, next)) = chars.next() {
                        out.push(next);
                    }
                }
                '"' => return (out, &rest[i + 1..]),
                _ => out.push(c),
            }
        }
        (out, "")
    }

    pub(crate) async fn start(user: &str, password: &str) -> FakeImap {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let logins = Arc::new(Mutex::new(Vec::new()));
        let password = Arc::new(Mutex::new(password.to_string()));
        let (log, want_pass, want_user) = (logins.clone(), password.clone(), user.to_string());
        tokio::spawn(async move {
            while let Ok((sock, _)) = listener.accept().await {
                let (log, want_pass, want_user) = (log.clone(), want_pass.clone(), want_user.clone());
                tokio::spawn(async move {
                    let (r, mut w) = sock.into_split();
                    let mut r = BufReader::new(r);
                    let _ = w.write_all(b"* OK fake IMAP ready\r\n").await;
                    loop {
                        let mut line = String::new();
                        if r.read_line(&mut line).await.unwrap_or(0) == 0 {
                            return;
                        }
                        let (tag, rest) = word(line.trim_end());
                        let (command, args) = word(rest);
                        let reply = match command.to_ascii_uppercase().as_str() {
                            "LOGIN" => {
                                let (u, args) = word(args);
                                let (p, _) = word(args);
                                let ok = u == want_user && p == *want_pass.lock().unwrap();
                                log.lock().unwrap().push((u, p, ok));
                                if ok {
                                    format!("{tag} OK LOGIN completed\r\n")
                                } else {
                                    format!("{tag} NO [AUTHENTICATIONFAILED] Invalid credentials\r\n")
                                }
                            }
                            "CAPABILITY" => format!("* CAPABILITY IMAP4rev1\r\n{tag} OK done\r\n"),
                            "LOGOUT" => {
                                let _ = w.write_all(format!("* BYE\r\n{tag} OK done\r\n").as_bytes()).await;
                                return;
                            }
                            _ => format!("{tag} OK done\r\n"),
                        };
                        let _ = w.write_all(reply.as_bytes()).await;
                    }
                });
            }
        });
        FakeImap { port, logins, password }
    }
}
