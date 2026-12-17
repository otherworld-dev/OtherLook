//! Sending mail over SMTP (lettre).

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use lettre::address::Envelope;
use lettre::transport::smtp::authentication::{Credentials, Mechanism, DEFAULT_MECHANISMS};
use lettre::transport::smtp::client::{AsyncSmtpConnection, Tls, TlsParameters};
use lettre::transport::smtp::commands::{Data, Mail, Rcpt};
use lettre::transport::smtp::extension::{ClientId, Extension, MailBodyParameter, MailParameter};
use lettre::{AsyncSmtpTransport, Tokio1Executor};

use crate::imap::ServerConfig;
use crate::model::Security;
use crate::oauth::{Credential, Refresh};
use crate::{Error, Result};

/// Time allowed for connecting (and, when testing an account, each SMTP command).
const SMTP_TIMEOUT: Duration = Duration::from_secs(15);

/// The TLS settings for the account's outgoing server.
#[cfg(not(target_os = "android"))]
fn tls_parameters(cfg: &ServerConfig) -> std::result::Result<TlsParameters, lettre::transport::smtp::Error> {
    TlsParameters::builder(cfg.host.clone())
        .dangerous_accept_invalid_certs(cfg.accept_invalid_certs)
        .dangerous_accept_invalid_hostnames(cfg.accept_invalid_certs)
        .build()
}

#[cfg(target_os = "android")]
fn tls_parameters(cfg: &ServerConfig) -> std::result::Result<TlsParameters, lettre::transport::smtp::Error> {
    crate::tls_android::smtp_params(&cfg.host, cfg.accept_invalid_certs)
}

/// The SASL mechanisms for a credential: PLAIN or LOGIN with a password, XOAUTH2 (the access
/// token in the password's place) with a token.
fn mechanisms(credential: &Credential) -> &'static [Mechanism] {
    match credential {
        Credential::Password(_) => DEFAULT_MECHANISMS,
        Credential::Bearer(_) => &[Mechanism::Xoauth2],
    }
}

fn credentials(cfg: &ServerConfig, credential: &Credential) -> Credentials {
    let secret = match credential {
        Credential::Password(p) | Credential::Bearer(p) => p,
    };
    Credentials::new(cfg.username.clone(), secret.clone())
}

fn transport(cfg: &ServerConfig, credential: &Credential, timeout: Duration) -> Result<AsyncSmtpTransport<Tokio1Executor>> {
    if cfg.host.is_empty() {
        return Err(Error::Smtp("No outgoing (SMTP) server name given".into()));
    }
    let tls_params = || {
        tls_parameters(cfg).map_err(|e| Error::Smtp(format!("Couldn't set up a secure connection to {}: {e}", cfg.host)))
    };
    let builder = AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(cfg.host.as_str()).port(cfg.port);
    let builder = match cfg.security {
        Security::Tls => builder.tls(Tls::Wrapper(tls_params()?)),
        Security::StartTls => builder.tls(Tls::Required(tls_params()?)),
        Security::None => builder.tls(Tls::None),
    };
    let mut builder = builder.timeout(Some(timeout));
    if !cfg.username.is_empty() {
        builder = builder.credentials(credentials(cfg, credential)).authentication(mechanisms(credential).to_vec());
    }
    Ok(builder.build())
}

/// True if a failure on an unencrypted connection means the server wants TLS before a
/// password: Dovecot and Postfix offer no AUTH mechanisms until STARTTLS (lettre then finds
/// "no compatible authentication mechanism"), others answer 530 "Must issue a STARTTLS
/// command first" or 538 "Encryption required".
fn needs_encryption(code: Option<&str>, chain: &str) -> bool {
    let l = chain.to_lowercase();
    l.contains("no compatible authentication mechanism")
        || code == Some("538")
        || (code == Some("530") && l.contains("starttls"))
}

/// Turns a lettre error into a message the user can act on.
fn friendly(cfg: &ServerConfig, e: lettre::transport::smtp::Error) -> Error {
    log::info!("SMTP {}:{}: {e}", cfg.host, cfg.port);
    let code = e.status().map(|c| c.to_string());
    let text = e.to_string();
    let lower = text.to_lowercase();
    let chain = crate::imap::error_chain(&e);
    // Only for connection-level failures: a server reply such as "550 ... not trusted" is
    // about the message, not the certificate.
    let server_reply = e.is_permanent() || e.is_transient();
    if let Some(why) = crate::imap::certificate_problem(&chain).filter(|_| !server_reply) {
        return Error::Smtp(crate::imap::certificate_message(&cfg.host, why));
    }
    if chain.to_lowercase().contains("starttls is not supported") {
        return Error::Smtp(crate::imap::no_starttls_message(&cfg.host, cfg.port));
    }
    if cfg.security == Security::None && needs_encryption(code.as_deref(), &chain) {
        return Error::Smtp(crate::imap::encryption_required_message(&cfg.host));
    }
    if matches!(code.as_deref(), Some("535") | Some("534") | Some("530") | Some("454"))
        || lower.contains("authentication")
    {
        return Error::Smtp(format!("Couldn't sign in to {}: authentication failed", cfg.host));
    }
    if e.is_timeout() || lower.contains("timed out") {
        return Error::Smtp(format!("Couldn't reach {}:{} (timed out)", cfg.host, cfg.port));
    }
    if e.is_tls() {
        return Error::Smtp(format!("Couldn't make a secure connection to {}: {chain}", cfg.host));
    }
    if let Some(io) = std::error::Error::source(&e).and_then(|s| s.downcast_ref::<std::io::Error>()) {
        return Error::Smtp(format!(
            "Couldn't reach {}:{} ({})",
            cfg.host,
            cfg.port,
            crate::imap::io_reason(io)
        ));
    }
    if e.is_permanent() || e.is_transient() {
        return Error::Smtp(format!("{} refused the message: {text}", cfg.host));
    }
    if lower.contains("connection") || lower.contains("network") || lower.contains("resolve") {
        return Error::Smtp(format!("Couldn't reach {}:{} ({text})", cfg.host, cfg.port));
    }
    Error::Smtp(format!("Sending through {} failed: {text}", cfg.host))
}

/// Connects, secures the connection and signs in, then disconnects.
pub(crate) async fn test(cfg: &ServerConfig, credential: &Credential) -> Result<()> {
    let t = transport(cfg, credential, SMTP_TIMEOUT)?;
    match tokio::time::timeout(SMTP_TIMEOUT * 2, t.test_connection()).await {
        Err(_) => Err(Error::Smtp(format!("Couldn't reach {}:{} (timed out)", cfg.host, cfg.port))),
        Ok(Err(e)) => Err(friendly(cfg, e)),
        Ok(Ok(true)) => Ok(()),
        Ok(Ok(false)) => Err(Error::Smtp(format!("Couldn't reach {}:{}", cfg.host, cfg.port))),
    }
}

/// What the user sees when the whole message reached the server but its reply didn't come:
/// the server may well have sent it, so sending again could send it twice.
pub(crate) const UNCONFIRMED: &str =
    "The server didn't confirm the message was sent. Check Sent Items before sending it again.";

/// Time allowed for a whole send: two minutes, plus a second per 50 KB of message.
fn send_timeout(bytes: usize) -> Duration {
    Duration::from_secs(120 + bytes as u64 / (50 * 1024))
}

/// Sends `raw` from `from` to every address in `recipients`. If the server refuses an
/// access token at AUTH, `refresh` gets a new one and it's tried once more (nothing has been
/// sent at that point).
///
/// Fails with [`UNCONFIRMED`] if the connection broke or timed out after the whole message
/// had been handed over, while waiting for the server's final reply. The message may have
/// gone, so the caller must neither file a Sent copy nor treat it as unsent.
///
/// `before_data` is called just before the message itself is handed over (after
/// the server has accepted the sender and every recipient). If it fails nothing is sent and
/// its error is returned. Until then a failure (or the app closing) leaves the message
/// unsent; from then on it may have gone.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn send_marked(
    cfg: &ServerConfig,
    credential: &Credential,
    refresh: Option<Refresh<'_>>,
    from: &str,
    recipients: &[String],
    raw: &[u8],
    before_data: &(dyn Fn() -> Result<()> + Sync),
) -> Result<()> {
    send_within(cfg, credential, refresh, from, recipients, raw, send_timeout(raw.len()), before_data).await
}

#[allow(clippy::too_many_arguments)]
async fn send_within(
    cfg: &ServerConfig,
    credential: &Credential,
    refresh: Option<Refresh<'_>>,
    from: &str,
    recipients: &[String],
    raw: &[u8],
    limit: Duration,
    before_data: &(dyn Fn() -> Result<()> + Sync),
) -> Result<()> {
    if recipients.is_empty() {
        return Err(Error::Invalid("Add at least one recipient".into()));
    }
    if cfg.host.is_empty() {
        return Err(Error::Smtp("No outgoing (SMTP) server name given".into()));
    }
    let parse = |s: &str| {
        s.trim()
            .parse::<lettre::Address>()
            .map_err(|_| Error::Invalid(format!("\"{s}\" isn't a valid email address")))
    };
    let to = recipients.iter().map(|r| parse(r)).collect::<Result<Vec<_>>>()?;
    let envelope = Envelope::new(Some(parse(from)?), to).map_err(|e| Error::Invalid(e.to_string()))?;
    // Set once every byte of the message is written: from then on a failure that isn't a
    // reply from the server leaves it unknown whether the message went.
    let handed_over = AtomicBool::new(false);
    let attempts = async {
        match transmit(cfg, credential, &envelope, raw, &handed_over, before_data).await {
            // Refused at AUTH, before anything was sent: a stale or revoked access token.
            Err(Failure::Auth(e)) if credential.is_bearer() && refresh.is_some() => {
                log::info!("SMTP {}: the access token was refused ({e}); getting a new one", cfg.host);
                let fresh = (refresh.expect("checked"))(credential.clone()).await.map_err(Failure::Other)?;
                transmit(cfg, &fresh, &envelope, raw, &handed_over, before_data).await
            }
            other => other,
        }
    };
    let outcome = tokio::time::timeout(limit, attempts).await;
    let unknown = handed_over.load(Ordering::SeqCst);
    match outcome {
        Ok(Ok(mut conn)) => {
            let _ = tokio::time::timeout(Duration::from_secs(5), conn.quit()).await;
            Ok(())
        }
        Ok(Err(Failure::Smtp(e))) if unknown && !(e.is_permanent() || e.is_transient()) => {
            log::warn!("SMTP {}: no reply after the message was sent: {e}", cfg.host);
            Err(Error::Smtp(UNCONFIRMED.into()))
        }
        Ok(Err(Failure::Smtp(e) | Failure::Auth(e))) => Err(friendly(cfg, e)),
        Ok(Err(Failure::Other(e))) => Err(e),
        Err(_) if unknown => {
            log::warn!("SMTP {}: timed out waiting for the reply to the message", cfg.host);
            Err(Error::Smtp(UNCONFIRMED.into()))
        }
        Err(_) => Err(Error::Smtp(format!("Couldn't reach {}:{} (timed out)", cfg.host, cfg.port))),
    }
}

enum Failure {
    Smtp(lettre::transport::smtp::Error),
    /// Refused at AUTH (nothing sent yet).
    Auth(lettre::transport::smtp::Error),
    Other(Error),
}

impl From<lettre::transport::smtp::Error> for Failure {
    fn from(e: lettre::transport::smtp::Error) -> Self {
        Failure::Smtp(e)
    }
}

/// Connects, secures the connection, signs in and sends one message, as lettre's
/// `send_raw` does, but step by step so `handed_over` can say when the message itself has
/// been written. Returns the open connection for a polite QUIT.
async fn transmit(
    cfg: &ServerConfig,
    credential: &Credential,
    envelope: &Envelope,
    raw: &[u8],
    handed_over: &AtomicBool,
    before_data: &(dyn Fn() -> Result<()> + Sync),
) -> std::result::Result<AsyncSmtpConnection, Failure> {
    let tls_params = || {
        tls_parameters(cfg)
            .map_err(|e| Failure::Other(Error::Smtp(format!("Couldn't set up a secure connection to {}: {e}", cfg.host))))
    };
    let hello = ClientId::default();
    let wrapper = if cfg.security == Security::Tls { Some(tls_params()?) } else { None };
    let mut conn =
        AsyncSmtpConnection::connect_tokio1((cfg.host.as_str(), cfg.port), Some(SMTP_TIMEOUT), &hello, wrapper, None)
            .await?;
    if cfg.security == Security::StartTls {
        conn.starttls(tls_params()?, &hello).await?;
    }
    if !cfg.username.is_empty() {
        conn.auth(mechanisms(credential), &credentials(cfg, credential)).await.map_err(Failure::Auth)?;
    }

    // As AsyncSmtpConnection::send: SMTPUTF8 and 8BITMIME when the envelope or message
    // needs them, refused if the server can't take them.
    let info = conn.server_info();
    let mut options = Vec::new();
    let ascii_addresses =
        envelope.from().into_iter().chain(envelope.to()).all(|a| AsRef::<str>::as_ref(a).is_ascii());
    if !ascii_addresses {
        if !info.supports_feature(Extension::SmtpUtfEight) {
            return Err(Failure::Other(Error::Smtp(format!(
                "{} can't take email addresses with non-ASCII characters",
                cfg.host
            ))));
        }
        options.push(MailParameter::SmtpUtfEight);
    }
    if !raw.is_ascii() {
        if !info.supports_feature(Extension::EightBitMime) {
            return Err(Failure::Other(Error::Smtp(format!("{} can't take 8-bit messages", cfg.host))));
        }
        options.push(MailParameter::Body(MailBodyParameter::EightBitMime));
    }
    conn.command(Mail::new(envelope.from().cloned(), options)).await?;
    for to in envelope.to() {
        conn.command(Rcpt::new(to.clone(), vec![])).await?;
    }
    before_data().map_err(Failure::Other)?;
    conn.command(Data).await?;
    // message_iter writes each part, then the closing dot, then reads the reply. Our single
    // part has all been written by the time it asks for the next one.
    let body = HandOver { part: Some(raw), handed_over };
    conn.message_iter(body).await?;
    Ok(conn)
}

/// The message as one part, noting when it has been taken in full.
struct HandOver<'a> {
    part: Option<&'a [u8]>,
    handed_over: &'a AtomicBool,
}

impl<'a> Iterator for HandOver<'a> {
    type Item = &'a [u8];
    fn next(&mut self) -> Option<&'a [u8]> {
        let part = self.part.take();
        if part.is_none() {
            self.handed_over.store(true, Ordering::SeqCst);
        }
        part
    }
}

/// A fake SMTP server for the engine's tests: plain text on a free local port, AUTH PLAIN
/// and LOGIN with one user name and password (or no sign-in at all), recording every login
/// tried and every message taken.
#[cfg(test)]
pub(crate) mod fake {
    use std::sync::{Arc, Mutex};

    use base64::Engine as _;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    /// One sign-in attempt: (user name, password, accepted).
    pub(crate) type Login = (String, String, bool);

    pub(crate) struct FakeSmtp {
        pub port: u16,
        pub logins: Arc<Mutex<Vec<Login>>>,
        /// MAIL FROM of each message taken, with whether it came after a sign-in.
        pub sent: Arc<Mutex<Vec<(String, bool)>>>,
    }

    impl FakeSmtp {
        pub(crate) fn logins(&self) -> Vec<Login> {
            self.logins.lock().unwrap().clone()
        }
        pub(crate) fn sent(&self) -> Vec<(String, bool)> {
            self.sent.lock().unwrap().clone()
        }
    }

    fn b64(s: &str) -> String {
        let raw = base64::engine::general_purpose::STANDARD.decode(s.trim()).unwrap_or_default();
        String::from_utf8_lossy(&raw).into_owned()
    }

    /// `login`: the one user name and password taken; `None` takes mail without signing in
    /// (and refuses any sign-in, as a relay that offers none would).
    pub(crate) async fn start(login: Option<(&str, &str)>) -> FakeSmtp {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let logins = Arc::new(Mutex::new(Vec::new()));
        let sent = Arc::new(Mutex::new(Vec::new()));
        let want = login.map(|(u, p)| (u.to_string(), p.to_string()));
        let (log, taken) = (logins.clone(), sent.clone());
        tokio::spawn(async move {
            while let Ok((sock, _)) = listener.accept().await {
                let (log, taken, want) = (log.clone(), taken.clone(), want.clone());
                tokio::spawn(async move {
                    let (r, mut w) = sock.into_split();
                    let mut r = BufReader::new(r);
                    let _ = w.write_all(b"220 fake ESMTP\r\n").await;
                    let (mut signed_in, mut in_data, mut from) = (false, false, String::new());
                    // AUTH LOGIN asks for the user name, then the password.
                    let mut login_user: Option<Option<String>> = None;
                    let check = |user: String, pass: String| -> &'static [u8] {
                        let ok = want.as_ref().is_some_and(|(u, p)| *u == user && *p == pass);
                        log.lock().unwrap().push((user, pass, ok));
                        if ok { b"235 2.7.0 accepted\r\n" } else { b"535 5.7.8 Invalid username\r\n" }
                    };
                    loop {
                        let mut line = String::new();
                        if r.read_line(&mut line).await.unwrap_or(0) == 0 {
                            return;
                        }
                        if in_data {
                            if line == ".\r\n" {
                                taken.lock().unwrap().push((from.clone(), signed_in));
                                let _ = w.write_all(b"250 2.0.0 queued\r\n").await;
                                in_data = false;
                            }
                            continue;
                        }
                        let upper = line.to_ascii_uppercase();
                        let reply: &[u8] = if let Some(step) = login_user.take() {
                            match step {
                                None => {
                                    login_user = Some(Some(b64(&line)));
                                    b"334 UGFzc3dvcmQ6\r\n"
                                }
                                Some(user) => {
                                    let reply = check(user, b64(&line));
                                    signed_in = reply.starts_with(b"235");
                                    reply
                                }
                            }
                        } else if upper.starts_with("EHLO") {
                            if want.is_some() { b"250-fake\r\n250 AUTH PLAIN LOGIN\r\n" } else { b"250-fake\r\n250 8BITMIME\r\n" }
                        } else if upper.starts_with("AUTH PLAIN ") {
                            let text = b64(&line[11..]);
                            let mut parts = text.split('\0').skip(1);
                            let user = parts.next().unwrap_or_default().to_string();
                            let pass = parts.next().unwrap_or_default().to_string();
                            let reply = check(user, pass);
                            signed_in = reply.starts_with(b"235");
                            reply
                        } else if upper.starts_with("AUTH LOGIN") {
                            login_user = Some(None);
                            b"334 VXNlcm5hbWU6\r\n"
                        } else if upper.starts_with("MAIL") {
                            if want.is_some() && !signed_in {
                                b"530 5.7.0 Authentication required\r\n"
                            } else {
                                from = line[5..].trim().to_string();
                                b"250 OK\r\n"
                            }
                        } else if upper.starts_with("RCPT") || upper.starts_with("NOOP") || upper.starts_with("RSET") {
                            b"250 OK\r\n"
                        } else if upper.starts_with("DATA") {
                            in_data = true;
                            b"354 go ahead\r\n"
                        } else if upper.starts_with("QUIT") {
                            let _ = w.write_all(b"221 bye\r\n").await;
                            return;
                        } else {
                            b"500 what\r\n"
                        };
                        let _ = w.write_all(reply).await;
                    }
                });
            }
        });
        FakeSmtp { port, logins, sent }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    /// How the fake server behaves.
    #[derive(Clone, Copy)]
    enum After {
        /// Accepts the message.
        Accept,
        /// Rejects the message after the closing dot.
        Reject,
        /// Never answers the closing dot.
        Silent,
        /// Hangs up at the closing dot.
        HangUp,
        /// Never answers MAIL FROM.
        StallAtMail,
    }

    /// A plain-text SMTP server on a free local port, for one connection.
    async fn fake_server(after: After) -> ServerConfig {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (sock, _) = listener.accept().await.unwrap();
            let (r, mut w) = sock.into_split();
            let mut r = BufReader::new(r);
            w.write_all(b"220 fake ESMTP\r\n").await.unwrap();
            let mut in_data = false;
            loop {
                let mut line = String::new();
                if r.read_line(&mut line).await.unwrap_or(0) == 0 {
                    return;
                }
                if in_data {
                    if line == ".\r\n" {
                        match after {
                            After::Accept => w.write_all(b"250 2.0.0 queued\r\n").await.unwrap(),
                            After::Reject => w.write_all(b"554 5.7.1 rejected as spam\r\n").await.unwrap(),
                            After::Silent => std::future::pending::<()>().await,
                            After::HangUp | After::StallAtMail => return,
                        }
                        in_data = false;
                    }
                    continue;
                }
                let reply: &[u8] = match line.get(..4).unwrap_or("").to_ascii_uppercase().as_str() {
                    "EHLO" => b"250-fake\r\n250 8BITMIME\r\n",
                    "MAIL" if matches!(after, After::StallAtMail) => std::future::pending().await,
                    "MAIL" | "RCPT" => b"250 OK\r\n",
                    "DATA" => {
                        in_data = true;
                        b"354 go ahead\r\n"
                    }
                    "QUIT" => b"221 bye\r\n",
                    _ => b"500 what\r\n",
                };
                w.write_all(reply).await.unwrap();
            }
        });
        ServerConfig {
            host: "127.0.0.1".into(),
            port,
            security: Security::None,
            username: String::new(),
            accept_invalid_certs: false,
        }
    }

    /// A plain-text SMTP server taking AUTH XOAUTH2 with token `good` only. Returns its
    /// config and the decoded AUTH strings it saw, one per connection.
    async fn fake_xoauth2_server() -> (ServerConfig, Arc<Mutex<Vec<String>>>) {
        use base64::Engine as _;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        tokio::spawn(async move {
            while let Ok((sock, _)) = listener.accept().await {
                let log = log.clone();
                tokio::spawn(async move {
                    let (r, mut w) = sock.into_split();
                    let mut r = BufReader::new(r);
                    w.write_all(b"220 fake ESMTP\r\n").await.unwrap();
                    let mut in_data = false;
                    loop {
                        let mut line = String::new();
                        if r.read_line(&mut line).await.unwrap_or(0) == 0 {
                            return;
                        }
                        if in_data {
                            if line == ".\r\n" {
                                w.write_all(b"250 queued\r\n").await.unwrap();
                                in_data = false;
                            }
                            continue;
                        }
                        let upper = line.to_ascii_uppercase();
                        let reply: &[u8] = if upper.starts_with("EHLO") {
                            b"250-fake\r\n250 AUTH XOAUTH2 PLAIN\r\n"
                        } else if upper.starts_with("AUTH XOAUTH2 ") {
                            let b64 = line[13..].trim();
                            let raw = base64::engine::general_purpose::STANDARD.decode(b64).unwrap();
                            let text = String::from_utf8(raw).unwrap();
                            let ok = text.contains("auth=Bearer good\u{1}");
                            log.lock().unwrap().push(text);
                            if ok { b"235 2.7.0 accepted\r\n" } else { b"535 5.7.3 Authentication unsuccessful\r\n" }
                        } else if upper.starts_with("MAIL") || upper.starts_with("RCPT") || upper.starts_with("NOOP") {
                            b"250 OK\r\n"
                        } else if upper.starts_with("DATA") {
                            in_data = true;
                            b"354 go ahead\r\n"
                        } else if upper.starts_with("QUIT") {
                            b"221 bye\r\n"
                        } else {
                            b"500 what\r\n"
                        };
                        w.write_all(reply).await.unwrap();
                    }
                });
            }
        });
        let cfg = ServerConfig {
            host: "127.0.0.1".into(),
            port,
            security: Security::None,
            username: "sam@example.org".into(),
            accept_invalid_certs: false,
        };
        (cfg, seen)
    }

    #[tokio::test]
    async fn smtp_xoauth2_retries_once_with_a_new_token() {
        let (cfg, seen) = fake_xoauth2_server().await;
        let raw = b"From: sam@example.org\r\nTo: b@example.org\r\nSubject: hi\r\n\r\nbody\r\n";
        let to = ["b@example.org".to_string()];
        let calls = std::sync::atomic::AtomicU32::new(0);
        let refresh = |refused: Credential| -> futures::future::BoxFuture<'_, Result<Credential>> {
            calls.fetch_add(1, Ordering::SeqCst);
            assert_eq!(refused, Credential::Bearer("stale".into()));
            Box::pin(async { Ok(Credential::Bearer("good".into())) })
        };
        let stale = Credential::Bearer("stale".into());
        send_within(&cfg, &stale, Some(&refresh), "sam@example.org", &to, raw, Duration::from_secs(5), &|| Ok(()))
            .await
            .unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            *seen.lock().unwrap(),
            vec![
                "user=sam@example.org\u{1}auth=Bearer stale\u{1}\u{1}".to_string(),
                "user=sam@example.org\u{1}auth=Bearer good\u{1}\u{1}".to_string(),
            ]
        );

        // Without a way to refresh, a refused token is a sign-in failure.
        let e = send_within(&cfg, &stale, None, "sam@example.org", &to, raw, Duration::from_secs(5), &|| Ok(()))
            .await
            .unwrap_err()
            .to_string();
        assert_eq!(e, "Couldn't sign in to 127.0.0.1: authentication failed");
        // And the account test signs in with XOAUTH2 too.
        test(&cfg, &Credential::Bearer("good".into())).await.unwrap();
        assert!(test(&cfg, &stale).await.is_err());
    }

    fn none() -> Credential {
        Credential::Password(String::new())
    }

    async fn send_to(after: After) -> Result<()> {
        let cfg = fake_server(after).await;
        let raw = b"From: a@x.example\r\nTo: b@x.example\r\nSubject: hi\r\n\r\nbody\r\n";
        send_within(&cfg, &none(), None, "a@x.example", &["b@x.example".to_string()], raw, Duration::from_secs(3), &|| Ok(())).await
    }

    #[tokio::test]
    async fn smtp_reply_lost_after_the_message_is_reported_as_unconfirmed() {
        send_to(After::Accept).await.unwrap();
        let unconfirmed = |r: Result<()>| matches!(r, Err(Error::Smtp(m)) if m == UNCONFIRMED);
        // The whole message went over, then nothing: it may have been sent.
        assert!(unconfirmed(send_to(After::Silent).await));
        assert!(unconfirmed(send_to(After::HangUp).await));
        // A refusal is a refusal: not sent.
        let e = send_to(After::Reject).await.unwrap_err().to_string();
        assert!(e.contains("refused the message") && e.contains("554"), "{e}");
        // Stuck before the message was sent: a plain timeout.
        let e = send_to(After::StallAtMail).await.unwrap_err().to_string();
        assert!(e.starts_with("Couldn't reach 127.0.0.1:") && e.ends_with("(timed out)"), "{e}");
    }

    #[tokio::test]
    async fn smtp_marks_just_before_the_message_goes() {
        let raw = b"From: a@x.example\r\nTo: b@x.example\r\nSubject: hi\r\n\r\nbody\r\n";
        let to = ["b@x.example".to_string()];
        let calls = std::sync::atomic::AtomicU32::new(0);
        let mark = || {
            calls.fetch_add(1, Ordering::SeqCst);
            Ok(())
        };
        let cfg = fake_server(After::Accept).await;
        send_within(&cfg, &none(), None, "a@x.example", &to, raw, Duration::from_secs(3), &mark).await.unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // Not reached when the server stalls before the message.
        let cfg = fake_server(After::StallAtMail).await;
        assert!(send_within(&cfg, &none(), None, "a@x.example", &to, raw, Duration::from_secs(2), &mark).await.is_err());
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // A mark that fails stops the send with its error.
        let cfg = fake_server(After::Accept).await;
        let refuse = || Err(Error::Invalid("cancelled".into()));
        let e = send_within(&cfg, &none(), None, "a@x.example", &to, raw, Duration::from_secs(3), &refuse).await.unwrap_err();
        assert!(matches!(e, Error::Invalid(m) if m == "cancelled"));
    }

    #[test]
    fn smtp_send_timeout_grows_with_size() {
        assert_eq!(send_timeout(0), Duration::from_secs(120));
        assert_eq!(send_timeout(10 * 1024 * 1024), Duration::from_secs(120 + 204));
    }

    #[test]
    fn smtp_encryption_required() {
        assert!(needs_encryption(None, "No compatible authentication mechanism was found"));
        assert!(needs_encryption(Some("530"), "530 5.7.0 Must issue a STARTTLS command first"));
        assert!(needs_encryption(Some("538"), "538 5.7.11 Encryption required for requested authentication mechanism"));
        assert!(!needs_encryption(Some("530"), "530 5.7.0 Authentication required"));
        assert!(!needs_encryption(Some("535"), "535 5.7.8 Authentication credentials invalid"));
    }
}
