//! Map Thunderbird's account, server, identity and SMTP prefs onto OtherLook's account types.

use std::io::Read;
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::prefs::Prefs;
use crate::model::{AccountInput, OAuthProvider, Security, SmtpAuth};
use crate::Result;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TbServerKind {
    Imap,
    Pop3,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TbSignature {
    pub body_html: String,
    pub default_reply: bool,
}

#[derive(Debug, Clone)]
pub struct TbAccountPrefs {
    /// Thunderbird's key for the account, e.g. `account1`.
    pub key: String,
    pub kind: TbServerKind,
    pub input: AccountInput,
    pub oauth: Option<OAuthProvider>,
    pub unsupported_auth: bool,
    /// The outgoing server's user name, when it isn't the incoming one's (also in
    /// `input.smtp_username`, with `input.smtp_auth` [`SmtpAuth::Separate`]).
    pub smtp_username: Option<String>,
    /// The outgoing server takes mail without signing in (`input.smtp_auth` is
    /// [`SmtpAuth::None`]).
    pub smtp_no_auth: bool,
    /// The incoming server as `imap://host`, used to find its saved password.
    pub imap_origin: String,
    pub smtp_origin: Option<String>,
    pub signature: Option<TbSignature>,
}

/// Outgoing servers live under `mail.smtpserver.*` (default in `mail.smtp.defaultserver`).
/// `mail.outgoingserver.*` is also accepted, in case a newer version renames them.
const SMTP_FAMILIES: [(&str, &str); 2] = [
    ("mail.smtpserver", "mail.smtp.defaultserver"),
    ("mail.outgoingserver", "mail.outgoingserver.defaultserver"),
];

/// Values of the `authMethod` pref.
const AUTH_GSSAPI: i64 = 5;
const AUTH_NTLM: i64 = 6;
const AUTH_TLS_CERT: i64 = 7;
const AUTH_OAUTH2: i64 = 10;
/// SMTP `authMethod` for no authentication.
const SMTP_AUTH_NONE: i64 = 1;

/// Read the accounts in a profile prefs.js, in the order Thunderbird lists them, with
/// user-facing notes about anything that was skipped.
pub fn read_accounts(profile: &Path) -> Result<(Vec<TbAccountPrefs>, Vec<String>)> {
    let path = profile.join("prefs.js");
    let bytes = std::fs::read(&path).map_err(|e| {
        crate::Error::Invalid(format!("Could not read prefs.js in the profile: {e}"))
    })?;
    let prefs = Prefs::parse(&String::from_utf8_lossy(&bytes));

    let mut accounts = Vec::new();
    let mut notes = Vec::new();
    for key in list(prefs.str("mail.accountmanager.accounts").unwrap_or("")) {
        let Some(server) = prefs.str(&format!("mail.account.{key}.server")) else {
            continue;
        };
        let kind = match prefs.str(&format!("mail.server.{server}.type")) {
            Some("imap") => TbServerKind::Imap,
            Some("pop3") => TbServerKind::Pop3,
            _ => continue,
        };
        let s = |field: &str| prefs.str(&format!("mail.server.{server}.{field}"));
        let host = s("hostname").unwrap_or("").trim().to_string();
        if host.is_empty() {
            let name = s("name").filter(|n| !n.trim().is_empty()).unwrap_or(&key);
            notes.push(format!(
                "{name}: Thunderbird has no incoming server for this account, skipped."
            ));
            continue;
        }
        let username = s("userName").unwrap_or("").to_string();
        let imap_security = security(
            prefs.int(&format!("mail.server.{server}.socketType")),
            Security::None,
        );
        let imap_port = port(
            prefs.int(&format!("mail.server.{server}.port")),
            if imap_security == Security::Tls {
                993
            } else {
                143
            },
        );

        // Only the first identity is used.
        let identity = prefs
            .str(&format!("mail.account.{key}.identities"))
            .and_then(|ids| list(ids).into_iter().next());
        let id = |field: &str| {
            identity
                .as_deref()
                .and_then(|i| prefs.str(&format!("mail.identity.{i}.{field}")))
        };
        let display_name = id("fullName").unwrap_or("").trim().to_string();
        let email = id("useremail")
            .map(|e| e.trim().to_string())
            .filter(|e| !e.is_empty())
            .unwrap_or_else(|| {
                if username.contains('@') {
                    username.clone()
                } else {
                    String::new()
                }
            });
        let name = s("name")
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| {
                if email.is_empty() {
                    host.clone()
                } else {
                    email.clone()
                }
            });
        let label = if display_name.is_empty() {
            name.clone()
        } else {
            display_name.clone()
        };

        let auth = prefs.int(&format!("mail.server.{server}.authMethod"));
        let mut oauth = None;
        let mut unsupported_auth = matches!(auth, Some(AUTH_GSSAPI | AUTH_NTLM | AUTH_TLS_CERT));
        if auth == Some(AUTH_OAUTH2) {
            oauth = provider_for_host(&host);
            unsupported_auth = oauth.is_none();
        }

        let smtp = find_smtp(&prefs, id("smtpServer"));
        if smtp.is_none() && kind == TbServerKind::Imap {
            notes.push(format!("No outgoing server found for {label}."));
        }
        let (smtp_host, smtp_port, smtp_security, smtp_username, smtp_no_auth, smtp_origin) =
            match smtp {
                Some((fam, sid)) => {
                    let p = |field: &str| prefs.str(&format!("{fam}.{sid}.{field}"));
                    let host = p("hostname").unwrap_or("").to_string();
                    // Deliberately unlike Thunderbird, which treats a missing try_ssl as
                    // plain and a missing port as the protocol's default: assume STARTTLS
                    // on 587 (465 for implicit TLS), the safe modern choice.
                    let security = security(
                        prefs.int(&format!("{fam}.{sid}.try_ssl")),
                        Security::StartTls,
                    );
                    let port = port(
                        prefs.int(&format!("{fam}.{sid}.port")),
                        if security == Security::Tls { 465 } else { 587 },
                    );
                    let login = p("username")
                        .map(str::trim)
                        .filter(|u| !u.is_empty() && !u.eq_ignore_ascii_case(&username))
                        .map(str::to_string);
                    let no_auth =
                        prefs.int(&format!("{fam}.{sid}.authMethod")) == Some(SMTP_AUTH_NONE);
                    let origin = Some(format!("smtp://{host}"));
                    (host, port, security, login, no_auth, origin)
                }
                None => (String::new(), 465, Security::Tls, None, false, None),
            };

        let signature = read_signature(profile, &prefs, identity.as_deref(), &label, &mut notes);

        accounts.push(TbAccountPrefs {
            key,
            kind,
            input: AccountInput {
                name,
                email,
                display_name,
                username,
                imap_host: host.clone(),
                imap_port,
                imap_security,
                smtp_host,
                smtp_port,
                smtp_security,
                smtp_auth: if smtp_no_auth {
                    SmtpAuth::None
                } else if smtp_username.is_some() {
                    SmtpAuth::Separate
                } else {
                    SmtpAuth::SameAsIncoming
                },
                smtp_username: smtp_username.clone().filter(|_| !smtp_no_auth).unwrap_or_default(),
                accept_invalid_certs: false,
                color: None,
            },
            oauth,
            unsupported_auth,
            smtp_username,
            smtp_no_auth,
            imap_origin: format!("imap://{host}"),
            smtp_origin,
            signature,
        });
    }
    Ok((accounts, notes))
}

/// A comma-separated pref value as a list of trimmed, non-empty items.
fn list(value: &str) -> Vec<String> {
    value
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

/// The socketType / try_ssl pref: 0 plain, 1 and 2 STARTTLS, 3 implicit TLS.
fn security(value: Option<i64>, missing: Security) -> Security {
    match value {
        None => missing,
        Some(1 | 2) => Security::StartTls,
        Some(3) => Security::Tls,
        Some(_) => Security::None,
    }
}

fn port(value: Option<i64>, default: u16) -> u16 {
    value
        .and_then(|p| u16::try_from(p).ok())
        .filter(|p| *p != 0)
        .unwrap_or(default)
}

fn provider_for_host(host: &str) -> Option<OAuthProvider> {
    let host = host.to_ascii_lowercase();
    let ends = |suffixes: &[&str]| {
        suffixes
            .iter()
            .any(|s| host == *s || host.ends_with(&format!(".{s}")))
    };
    if ends(&["gmail.com", "googlemail.com"]) {
        Some(OAuthProvider::Google)
    } else if ends(&["office365.com", "outlook.com", "hotmail.com"]) {
        Some(OAuthProvider::Microsoft)
    } else {
        None
    }
}

/// The outgoing server for an identity: its own choice, else the profile default. Returns the
/// pref family and the server key.
fn find_smtp(prefs: &Prefs, chosen: Option<&str>) -> Option<(&'static str, String)> {
    let exists = |fam: &str, id: &str| {
        prefs
            .str(&format!("{fam}.{id}.hostname"))
            .is_some_and(|h| !h.trim().is_empty())
    };
    let from = |id: Option<&str>| -> Option<(&'static str, String)> {
        let id = id.map(str::trim).filter(|i| !i.is_empty())?;
        SMTP_FAMILIES
            .iter()
            .find(|(fam, _)| exists(fam, id))
            .map(|(fam, _)| (*fam, id.to_string()))
    };
    from(chosen).or_else(|| {
        SMTP_FAMILIES
            .iter()
            .find_map(|(_, default_key)| from(prefs.str(default_key)))
    })
}

fn escape_plain(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace("\r\n", "\n")
        .replace('\n', "<br>")
}

/// The largest signature file read.
const MAX_SIGNATURE_FILE: u64 = 64 * 1024;

/// A signature file's bytes. prefs.js can name any file, anywhere (real signatures often live
/// in Documents), so only a .txt, .htm or .html file of at most 64 KiB is read; anything else
/// is noted and skipped, as is a file that can't be read.
fn read_signature_file(file: &Path, label: &str, notes: &mut Vec<String>) -> Option<Vec<u8>> {
    let skipped = || format!("Signature file for {label} skipped: not a text or HTML file under 64 KB.");
    let text_or_html = file
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| ["txt", "htm", "html"].iter().any(|x| e.eq_ignore_ascii_case(x)));
    if !text_or_html {
        notes.push(skipped());
        return None;
    }
    let Ok(meta) = std::fs::metadata(file) else {
        notes.push(format!("Signature file for {label} not found, skipped."));
        return None;
    };
    if !meta.is_file() || meta.len() > MAX_SIGNATURE_FILE {
        notes.push(skipped());
        return None;
    }
    // Read no more than the limit even if the file grew since.
    let mut bytes = Vec::new();
    let read = std::fs::File::open(file).and_then(|f| f.take(MAX_SIGNATURE_FILE + 1).read_to_end(&mut bytes));
    match read {
        Ok(_) if bytes.len() as u64 <= MAX_SIGNATURE_FILE => Some(bytes),
        Ok(_) => {
            notes.push(skipped());
            None
        }
        Err(_) => {
            notes.push(format!("Signature file for {label} not found, skipped."));
            None
        }
    }
}

/// The identity signature as HTML, from the attached file or the inline text. A signature
/// file that cannot be read, or isn't a small text or HTML file, is noted and skipped.
fn read_signature(
    profile: &Path,
    prefs: &Prefs,
    identity: Option<&str>,
    label: &str,
    notes: &mut Vec<String>,
) -> Option<TbSignature> {
    let identity = identity?;
    let id = |field: &str| prefs.str(&format!("mail.identity.{identity}.{field}"));
    let flag = |field: &str| prefs.bool(&format!("mail.identity.{identity}.{field}"));
    let default_reply = flag("sig_on_reply").unwrap_or(true);

    let file = if flag("attach_signature").unwrap_or(false) {
        id("sig_file-rel")
            .map(|rel| profile.join(rel.strip_prefix("[ProfD]").unwrap_or(rel)))
            .or_else(|| id("sig_file").map(std::path::PathBuf::from))
    } else {
        None
    };

    let body_html = if let Some(file) = file {
        let bytes = read_signature_file(&file, label, notes)?;
        let text = String::from_utf8_lossy(&bytes);
        let html_ext = file
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("html") || e.eq_ignore_ascii_case("htm"));
        if html_ext || text.trim_start().starts_with('<') {
            text.trim().to_string()
        } else {
            escape_plain(text.trim())
        }
    } else {
        // Thunderbird shows HTML pasted into the box as HTML even with "Use HTML" unticked
        // (htmlSigFormat unset), so text that starts as a tag is HTML, as for files.
        let text = id("htmlSigText").unwrap_or("").trim();
        if flag("htmlSigFormat").unwrap_or(false) || text.starts_with('<') {
            text.to_string()
        } else {
            escape_plain(text)
        }
    };
    let (body_html, dropped_remote) = crate::mime::sanitise_signature(&body_html);
    if dropped_remote {
        notes.push(format!(
            "Signature for {label}: picture from the internet left out; add it as a logo instead."
        ));
    }
    if body_html.trim().is_empty() {
        return None;
    }
    Some(TbSignature {
        body_html,
        default_reply,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile_with(prefs: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("prefs.js"), prefs).unwrap();
        dir
    }

    const BASE: &str = r#"
user_pref("mail.accountmanager.accounts", "account1");
user_pref("mail.account.account1.server", "server1");
user_pref("mail.account.account1.identities", "id1");
user_pref("mail.server.server1.type", "imap");
user_pref("mail.server.server1.hostname", "imap.example.com");
user_pref("mail.server.server1.port", 993);
user_pref("mail.server.server1.socketType", 3);
user_pref("mail.server.server1.userName", "alex@example.com");
user_pref("mail.server.server1.name", "Alex at Example");
user_pref("mail.identity.id1.useremail", "alex@example.com");
user_pref("mail.identity.id1.fullName", "Alex Example");
user_pref("mail.identity.id1.smtpServer", "smtp1");
user_pref("mail.smtpserver.smtp1.hostname", "smtp.example.com");
user_pref("mail.smtpserver.smtp1.port", 465);
user_pref("mail.smtpserver.smtp1.try_ssl", 3);
user_pref("mail.smtpserver.smtp1.username", "alex@example.com");
"#;

    /// BASE plus extra prefs (later lines win).
    fn one(extra: &str) -> (TbAccountPrefs, Vec<String>) {
        one_without(&[], extra)
    }

    /// BASE minus any line containing one of `drop`, plus extra prefs.
    fn one_without(drop: &[&str], extra: &str) -> (TbAccountPrefs, Vec<String>) {
        let base: String = BASE
            .lines()
            .filter(|l| !drop.iter().any(|d| l.contains(d)))
            .collect::<Vec<_>>()
            .join("\n");
        let dir = profile_with(&format!("{base}\n{extra}"));
        let (mut accounts, notes) = read_accounts(dir.path()).unwrap();
        assert_eq!(accounts.len(), 1);
        (accounts.remove(0), notes)
    }

    #[test]
    fn imap_account_mapping() {
        let (a, notes) = one("");
        assert!(notes.is_empty());
        assert_eq!(a.key, "account1");
        assert_eq!(a.kind, TbServerKind::Imap);
        assert_eq!(a.input.name, "Alex at Example");
        assert_eq!(a.input.email, "alex@example.com");
        assert_eq!(a.input.display_name, "Alex Example");
        assert_eq!(a.input.username, "alex@example.com");
        assert_eq!(a.input.imap_host, "imap.example.com");
        assert_eq!(a.input.imap_port, 993);
        assert_eq!(a.input.imap_security, Security::Tls);
        assert_eq!(a.input.smtp_host, "smtp.example.com");
        assert_eq!(a.input.smtp_port, 465);
        assert_eq!(a.input.smtp_security, Security::Tls);
        assert!(!a.input.accept_invalid_certs);
        assert_eq!(a.input.color, None);
        assert_eq!(a.imap_origin, "imap://imap.example.com");
        assert_eq!(a.smtp_origin.as_deref(), Some("smtp://smtp.example.com"));
        assert_eq!(a.oauth, None);
        assert!(!a.unsupported_auth);
        assert_eq!(a.smtp_username, None);
        assert!(!a.smtp_no_auth);
        assert_eq!(a.input.smtp_auth, SmtpAuth::SameAsIncoming);
        assert_eq!(a.input.smtp_username, "");
        assert!(a.signature.is_none());
    }

    #[test]
    fn security_and_default_ports() {
        for (sock, want) in [
            (0, Security::None),
            (1, Security::StartTls),
            (2, Security::StartTls),
            (3, Security::Tls),
        ] {
            let (a, _) = one(&format!(
                "user_pref(\"mail.server.server1.socketType\", {sock});\n\
                 user_pref(\"mail.smtpserver.smtp1.try_ssl\", {sock});\n"
            ));
            assert_eq!(a.input.imap_security, want, "imap {sock}");
            assert_eq!(a.input.smtp_security, want, "smtp {sock}");
        }
        let (a, _) = one_without(&["server1.port", "smtp1.port"], "");
        assert_eq!((a.input.imap_port, a.input.smtp_port), (993, 465));
        let (a, _) = one_without(
            &["server1.port", "smtp1.port"],
            "user_pref(\"mail.server.server1.socketType\", 2);\n\
             user_pref(\"mail.smtpserver.smtp1.try_ssl\", 2);",
        );
        assert_eq!((a.input.imap_port, a.input.smtp_port), (143, 587));
    }

    #[test]
    fn default_smtp_server_used_when_identity_has_none() {
        let (a, _) = one_without(
            &["id1.smtpServer"],
            "user_pref(\"mail.smtp.defaultserver\", \"smtp1\");",
        );
        assert_eq!(a.input.smtp_host, "smtp.example.com");
        assert_eq!(a.smtp_origin.as_deref(), Some("smtp://smtp.example.com"));
    }

    #[test]
    fn outgoingserver_family_is_a_fallback() {
        let base: String = BASE.replace("mail.smtpserver.", "mail.outgoingserver.");
        let dir = profile_with(&base);
        let (accounts, _) = read_accounts(dir.path()).unwrap();
        assert_eq!(accounts[0].input.smtp_host, "smtp.example.com");
        let base = base.replace("mail.identity.id1.smtpServer", "x.y")
            + "user_pref(\"mail.outgoingserver.defaultserver\", \"smtp1\");\n";
        let dir = profile_with(&base);
        let (accounts, _) = read_accounts(dir.path()).unwrap();
        assert_eq!(accounts[0].input.smtp_host, "smtp.example.com");
    }

    #[test]
    fn oauth_account_detected() {
        let (a, _) = one("user_pref(\"mail.server.server1.authMethod\", 10);\n\
             user_pref(\"mail.server.server1.hostname\", \"imap.gmail.com\");\n");
        assert_eq!(a.oauth, Some(OAuthProvider::Google));
        assert!(!a.unsupported_auth);
        let (a, _) = one("user_pref(\"mail.server.server1.authMethod\", 10);\n\
             user_pref(\"mail.server.server1.hostname\", \"outlook.office365.com\");\n");
        assert_eq!(a.oauth, Some(OAuthProvider::Microsoft));
        let (a, _) = one("user_pref(\"mail.server.server1.authMethod\", 10);\n");
        assert_eq!(a.oauth, None);
        assert!(a.unsupported_auth);
    }

    #[test]
    fn unsupported_auth_methods() {
        for m in [5, 6, 7] {
            let (a, _) = one(&format!(
                "user_pref(\"mail.server.server1.authMethod\", {m});\n"
            ));
            assert!(a.unsupported_auth, "{m}");
            assert_eq!(a.oauth, None);
        }
        let (a, _) = one("user_pref(\"mail.server.server1.authMethod\", 3);\n");
        assert!(!a.unsupported_auth);
    }

    #[test]
    fn smtp_login_differs() {
        let (a, _) = one(
            "user_pref(\"mail.smtpserver.smtp1.username\", \"alex.smtp\");\n\
             user_pref(\"mail.smtpserver.smtp1.authMethod\", 1);\n",
        );
        assert_eq!(a.smtp_username.as_deref(), Some("alex.smtp"));
        assert!(a.smtp_no_auth);
        // No sign-in wins: Thunderbird doesn't use the user name then.
        assert_eq!(a.input.smtp_auth, SmtpAuth::None);
    }

    /// An outgoing relay with its own login (say an API key with a fixed user name) is
    /// carried into the account as a separate sign-in.
    #[test]
    fn smtp_separate_login_carried_into_the_input() {
        let (a, _) = one(
            "user_pref(\"mail.smtpserver.smtp1.hostname\", \"smtp.example.net\");\n\
             user_pref(\"mail.smtpserver.smtp1.username\", \"relay\");\n",
        );
        assert_eq!(a.input.smtp_host, "smtp.example.net");
        assert_eq!(a.smtp_origin.as_deref(), Some("smtp://smtp.example.net"));
        assert_eq!(a.input.smtp_auth, SmtpAuth::Separate);
        assert_eq!(a.input.smtp_username, "relay");
        assert_eq!(a.input.username, "alex@example.com", "the incoming login is untouched");
    }

    #[test]
    fn pop3_and_others() {
        let text = r#"
user_pref("mail.accountmanager.accounts", "account1,account2,account3,account4,account5");
user_pref("mail.account.account1.server", "server1");
user_pref("mail.account.account2.server", "server2");
user_pref("mail.account.account3.server", "server3");
user_pref("mail.account.account4.server", "server4");
user_pref("mail.account.account5.server", "server5");
user_pref("mail.server.server1.type", "pop3");
user_pref("mail.server.server1.hostname", "pop.example.com");
user_pref("mail.server.server2.type", "none");
user_pref("mail.server.server3.type", "rss");
user_pref("mail.server.server4.type", "nntp");
user_pref("mail.server.server5.type", "imap");
user_pref("mail.server.server5.hostname", "imap.example.org");
"#;
        let dir = profile_with(text);
        let (accounts, _) = read_accounts(dir.path()).unwrap();
        let kinds: Vec<_> = accounts.iter().map(|a| (a.key.as_str(), a.kind)).collect();
        assert_eq!(
            kinds,
            vec![
                ("account1", TbServerKind::Pop3),
                ("account5", TbServerKind::Imap)
            ]
        );
    }

    #[test]
    fn inline_signatures() {
        let (a, _) = one(
            "user_pref(\"mail.identity.id1.htmlSigText\", \"<b>Alex</b>\");\n\
             user_pref(\"mail.identity.id1.htmlSigFormat\", true);\n",
        );
        let s = a.signature.unwrap();
        assert_eq!(s.body_html, "<b>Alex</b>");
        assert!(s.default_reply);
        let (a, _) = one(
            "user_pref(\"mail.identity.id1.htmlSigText\", \"A & B <c>\\nBye\");\n\
             user_pref(\"mail.identity.id1.sig_on_reply\", false);\n",
        );
        let s = a.signature.unwrap();
        assert_eq!(s.body_html, "A &amp; B &lt;c&gt;<br>Bye");
        assert!(!s.default_reply);
        let (a, _) = one("user_pref(\"mail.identity.id1.htmlSigText\", \"  \n \");\n");
        assert!(a.signature.is_none());
    }

    #[test]
    fn file_signature() {
        let dir = tempfile::tempdir().unwrap();
        let plain = dir.path().join("sig.txt");
        std::fs::write(&plain, "Alex & co\nExample Ltd\n").unwrap();
        let html = dir.path().join("sig.html");
        std::fs::write(&html, "<p>Alex</p>").unwrap();
        let sniffed = dir.path().join("sig2.txt");
        std::fs::write(&sniffed, "  <i>Alex</i>").unwrap();
        for (path, want) in [
            (plain, "Alex &amp; co<br>Example Ltd"),
            (html, "<p>Alex</p>"),
            (sniffed, "<i>Alex</i>"),
        ] {
            let p = path.to_string_lossy().replace("\\", "\\\\");
            let (a, notes) = one(&format!(
                "user_pref(\"mail.identity.id1.attach_signature\", true);\n\
                 user_pref(\"mail.identity.id1.sig_file\", \"{p}\");\n"
            ));
            assert!(notes.is_empty(), "{notes:?}");
            assert_eq!(a.signature.unwrap().body_html.trim(), want);
        }
    }

    #[test]
    fn missing_signature_file_is_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir
            .path()
            .join("nope.txt")
            .to_string_lossy()
            .replace("\\", "\\\\");
        let (a, notes) = one(&format!(
            "user_pref(\"mail.identity.id1.attach_signature\", true);\n\
             user_pref(\"mail.identity.id1.sig_file\", \"{p}\");\n"
        ));
        assert!(a.signature.is_none());
        assert_eq!(
            notes,
            vec!["Signature file for Alex Example not found, skipped."]
        );
    }

    /// prefs.js can name any file as the signature: only small text or HTML files are read,
    /// wherever they are.
    #[test]
    fn signature_file_must_be_small_text_or_html() {
        let dir = tempfile::tempdir().unwrap();
        let sig = |name: &str, body: &[u8]| {
            let path = dir.path().join(name);
            std::fs::write(&path, body).unwrap();
            let p = path.to_string_lossy().replace("\\", "\\\\");
            one(&format!(
                "user_pref(\"mail.identity.id1.attach_signature\", true);\n\
                 user_pref(\"mail.identity.id1.sig_file\", \"{p}\");\n"
            ))
        };
        let skipped = vec!["Signature file for Alex Example skipped: not a text or HTML file under 64 KB.".to_string()];

        for name in ["sig.TXT", "sig.Htm", "sig.HTML"] {
            let (a, notes) = sig(name, b"Alex");
            assert!(notes.is_empty(), "{name}: {notes:?}");
            assert_eq!(a.signature.unwrap().body_html, "Alex", "{name}");
        }
        for name in ["key4.db", "logins.json", "id_rsa", "sig.txt.exe", "sig.svg"] {
            let (a, notes) = sig(name, b"Alex");
            assert!(a.signature.is_none(), "{name}");
            assert_eq!(notes, skipped, "{name}");
        }
        let (a, notes) = sig("max.txt", &vec![b'a'; 64 * 1024]);
        assert!(notes.is_empty() && a.signature.is_some(), "64 KiB is allowed: {notes:?}");
        let (a, notes) = sig("big.txt", &vec![b'a'; 64 * 1024 + 1]);
        assert!(a.signature.is_none());
        assert_eq!(notes, skipped);
        // A folder with a signature's name isn't read either.
        std::fs::create_dir(dir.path().join("folder.html")).unwrap();
        let p = dir.path().join("folder.html").to_string_lossy().replace("\\", "\\\\");
        let (a, notes) = one(&format!(
            "user_pref(\"mail.identity.id1.attach_signature\", true);\n\
             user_pref(\"mail.identity.id1.sig_file\", \"{p}\");\n"
        ));
        assert!(a.signature.is_none());
        assert_eq!(notes, skipped);
    }
    #[test]
    fn relative_signature_path() {
        let profile = tempfile::tempdir().unwrap();
        std::fs::create_dir(profile.path().join("sigs")).unwrap();
        std::fs::write(profile.path().join("sigs/alex.html"), "<p>Rel</p>").unwrap();
        std::fs::write(
            profile.path().join("prefs.js"),
            format!(
                "{BASE}user_pref(\"mail.identity.id1.attach_signature\", true);\n\
                 user_pref(\"mail.identity.id1.sig_file-rel\", \"[ProfD]sigs/alex.html\");\n"
            ),
        )
        .unwrap();
        let (accounts, notes) = read_accounts(profile.path()).unwrap();
        assert!(notes.is_empty());
        assert_eq!(
            accounts[0].signature.as_ref().unwrap().body_html,
            "<p>Rel</p>"
        );
    }

    #[test]
    fn provider_needs_dot_boundary() {
        for host in ["notgmail.com", "imap.notgmail.example", "evil-outlook.com"] {
            let (a, _) = one(&format!(
                "user_pref(\"mail.server.server1.authMethod\", 10);\n\
                 user_pref(\"mail.server.server1.hostname\", \"{host}\");\n"
            ));
            assert_eq!(a.oauth, None, "{host}");
            assert!(a.unsupported_auth, "{host}");
        }
        let (a, _) = one("user_pref(\"mail.server.server1.authMethod\", 10);\n\
             user_pref(\"mail.server.server1.hostname\", \"IMAP.GMAIL.COM\");\n");
        assert_eq!(a.oauth, Some(OAuthProvider::Google));
    }

    #[test]
    fn empty_hosts_are_not_importable() {
        let dir = profile_with(&BASE.replace("imap.example.com", ""));
        let (accounts, notes) = read_accounts(dir.path()).unwrap();
        assert!(accounts.is_empty());
        assert_eq!(
            notes,
            vec!["Alex at Example: Thunderbird has no incoming server for this account, skipped."]
        );
        let dir = profile_with(&BASE.replace("smtp.example.com", ""));
        let (accounts, notes) = read_accounts(dir.path()).unwrap();
        assert_eq!(accounts.len(), 1);
        assert!(accounts[0].smtp_origin.is_none());
        assert_eq!(notes, vec!["No outgoing server found for Alex Example."]);
    }

    #[test]
    fn signature_html_is_sanitised() {
        let (a, _) = one(
            "user_pref(\"mail.identity.id1.htmlSigFormat\", true);\n\
             user_pref(\"mail.identity.id1.htmlSigText\", \"<b onclick=alert(1)>Alex</b><script>x()</script>\");\n",
        );
        let html = a.signature.unwrap().body_html;
        assert!(html.contains("<b>Alex</b>"), "{html}");
        assert!(
            !html.contains("script") && !html.contains("onclick"),
            "{html}"
        );
    }

    /// Thunderbird only sets htmlSigFormat when "Use HTML" is ticked, but people paste HTML
    /// signatures into the box without ticking it and they still show as HTML there.
    #[test]
    fn inline_html_signature_without_html_flag() {
        let (a, notes) = one(
            "user_pref(\"mail.identity.id1.htmlSigText\", \"<table cellpadding=\\\"0\\\" border=\\\"0\\\"><tr>\
             <td style=\\\"border-left: 3px solid #22D3C4; padding-left: 12px;\\\">Alex Example</td></tr></table>\");\n",
        );
        let html = a.signature.unwrap().body_html;
        assert!(html.contains("<table"), "{html}");
        assert!(html.contains("cellpadding=\"0\""), "{html}");
        assert!(html.contains("border=\"0\""), "{html}");
        assert!(html.contains("border-left: 3px solid #22D3C4"), "{html}");
        assert!(!html.contains("&lt;"), "{html}");
        assert!(notes.is_empty(), "{notes:?}");
    }

    #[test]
    fn inline_plain_signature_with_angle_bracket() {
        let (a, _) = one("user_pref(\"mail.identity.id1.htmlSigText\", \"Alex <alex@example.com>\");\n");
        let html = a.signature.unwrap().body_html;
        assert!(html.contains("&lt;alex@example.com&gt;"), "{html}");
    }

    #[test]
    fn signature_drops_remote_picture_style_and_class() {
        let (a, notes) = one(
            "user_pref(\"mail.identity.id1.htmlSigFormat\", true);\n\
             user_pref(\"mail.identity.id1.htmlSigText\", \"<style>p{color:red}</style><p class=\\\"x\\\" id=\\\"y\\\">Hi</p>\
             <img src=\\\"https://example.com/logo.png\\\" alt=\\\"Logo\\\"><a href=\\\"https://example.com\\\">site</a>\");\n",
        );
        let html = a.signature.unwrap().body_html;
        for gone in ["<style", "color:red", "class=", "id=", "<img", "target="] {
            assert!(!html.contains(gone), "{gone} in {html}");
        }
        assert!(html.contains("<p>Hi</p>"), "{html}");
        assert!(html.contains("<a href=\"https://example.com\""), "{html}");
        assert_eq!(
            notes,
            vec!["Signature for Alex Example: picture from the internet left out; add it as a logo instead."]
        );
    }

    #[test]
    fn signature_keeps_embedded_picture() {
        let (a, notes) = one(
            "user_pref(\"mail.identity.id1.htmlSigFormat\", true);\n\
             user_pref(\"mail.identity.id1.htmlSigText\", \"<img src=\\\"data:image/png;base64,iVBORw0KGgo=\\\">\");\n",
        );
        let html = a.signature.unwrap().body_html;
        assert!(html.contains("src=\"data:image/png;base64,iVBORw0KGgo=\""), "{html}");
        assert!(notes.is_empty(), "{notes:?}");
    }

    #[test]
    fn smtp_username_compare_ignores_case() {
        let (a, _) = one("user_pref(\"mail.smtpserver.smtp1.username\", \"ALEX@example.com\");\n");
        assert_eq!(a.smtp_username, None);
    }

    #[test]
    fn smtpserver_family_wins_over_outgoingserver() {
        let extra = BASE
            .replace("mail.smtpserver.", "mail.outgoingserver.")
            .replace("smtp.example.com", "other.example.org");
        let (a, _) = one(&extra);
        assert_eq!(a.input.smtp_host, "smtp.example.com");
    }
}
