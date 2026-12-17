//! Scan a Thunderbird profile into the accounts OtherLook can import, and the
//! logic behind `Engine::import_thunderbird_account`. Free functions over plain data so the
//! engine's wrappers stay thin and the store lock is never held across slow work.

use std::path::{Path, PathBuf};

use serde::Serialize;

use super::accounts::{read_accounts, TbAccountPrefs, TbServerKind};
use super::nss::{unlock, Logins, Unlock};
use super::throttle::{wait_secs, UnlockThrottle};
use crate::model::{Account, AccountInput, AuthMethod, OAuthProvider, OutgoingInput, Signature, SmtpAuth};
use crate::oauth;
use crate::store::Store;
use crate::{Error, Result};

/// Whether an account can be imported, and if not why.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum TbStatus {
    /// Importable with the password (or sign-in app) at hand.
    Ready,
    /// Importable once the user types the password.
    NeedsPassword,
    /// A Google or Microsoft account and no sign-in app is set up for it yet.
    NeedsSignInApp,
    AlreadyAdded,
    Unsupported,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TbAccount {
    /// Thunderbird's key for the account, e.g. `account1`.
    pub key: String,
    pub input: AccountInput,
    pub oauth: Option<OAuthProvider>,
    pub status: TbStatus,
    /// The reason, for `NeedsSignInApp`, `Unsupported` and `AlreadyAdded`; a heads-up for a
    /// ready account with no outgoing server.
    pub note: Option<String>,
    /// The outgoing server signs in on its own (`input.smtp_auth` is
    /// [`SmtpAuth::Separate`]) and Thunderbird has no password saved for it (or its saved
    /// passwords can't be read yet): it has to be typed.
    pub smtp_password_missing: bool,
    /// For `AlreadyAdded`: the OtherLook account with this address.
    pub existing_account_id: Option<i64>,
    /// For `AlreadyAdded`: Thunderbird's outgoing server settings aren't the ones that
    /// account has, and can be brought across ([`crate::Engine::repair_thunderbird_outgoing`]).
    pub outgoing_differs: bool,
    pub has_signature: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TbScan {
    pub profile: PathBuf,
    /// A primary password is needed and wasn't given, or was wrong, or has to wait.
    pub locked: bool,
    pub wrong_password: bool,
    /// A primary password was given but not tried, because a wrong one (for this or any
    /// other profile) was tried too recently: the seconds to wait before trying again.
    pub wait_secs: Option<u64>,
    pub accounts: Vec<TbAccount>,
    pub notes: Vec<String>,
}

/// What a scan needs to know about OtherLook itself, read from the store up front.
pub struct Context {
    /// The accounts already in OtherLook.
    existing: Vec<Account>,
    google_app: bool,
    microsoft_app: bool,
}

impl Context {
    pub fn read(store: &Store) -> Result<Context> {
        Ok(Context {
            existing: store.list_accounts()?,
            google_app: oauth::app_from_settings(store, OAuthProvider::Google).is_ok(),
            microsoft_app: oauth::app_from_settings(store, OAuthProvider::Microsoft).is_ok(),
        })
    }

    fn has_app(&self, provider: OAuthProvider) -> bool {
        match provider {
            OAuthProvider::Google => self.google_app,
            OAuthProvider::Microsoft => self.microsoft_app,
        }
    }
}

/// A scan together with what an import needs from it. Holds decrypted logins: never
/// serialised, and `Logins` prints nothing secret.
pub struct Scanned {
    pub scan: TbScan,
    pub prefs: Vec<TbAccountPrefs>,
    pub logins: Option<Logins>,
}

const UNREADABLE_NOTE: &str = "Couldn't read Thunderbird's saved passwords, so type each one in.";
const NO_SMTP_NOTE: &str = "No outgoing server found; you'll need to add one after import.";

/// Why an import or update was refused while a wrong primary password's wait runs.
pub fn wait_message(secs: u64) -> String {
    format!(
        "Too many wrong tries of Thunderbird's primary password. Wait {secs} second{} and try again.",
        if secs == 1 { "" } else { "s" }
    )
}

/// Read the profile. Blocking: reads files and runs the password store's key derivation.
/// A primary password is only tried if `throttle` allows it (see [`UnlockThrottle`]); with
/// none, only the empty one Thunderbird uses when none is set is tried, and that's no guess.
pub fn scan_profile(
    ctx: &Context,
    throttle: &UnlockThrottle,
    profile: &Path,
    primary_password: Option<&str>,
) -> Result<Scanned> {
    let (prefs, mut notes) = read_accounts(profile)?;
    let unlocked = match primary_password {
        None => Ok(unlock(profile, None)),
        Some(_) => throttle.attempt(
            || unlock(profile, primary_password),
            |r| matches!(r, Ok(Unlock::WrongPrimaryPassword)),
        ),
    };
    let (logins, locked, wrong_password, wait) = match unlocked {
        Err(wait) => (None, true, false, Some(wait_secs(wait))),
        Ok(unlocked) => {
            let (logins, locked, wrong_password) = opened(unlocked, &mut notes);
            (logins, locked, wrong_password, None)
        }
    };
    let accounts = prefs
        .iter()
        .map(|p| describe(ctx, p, logins.as_ref()))
        .collect();
    Ok(Scanned {
        scan: TbScan { profile: profile.to_path_buf(), locked, wrong_password, wait_secs: wait, accounts, notes },
        prefs,
        logins,
    })
}

/// The logins, if open, and whether the store is still locked and the password was wrong.
fn opened(unlocked: Result<Unlock>, notes: &mut Vec<String>) -> (Option<Logins>, bool, bool) {
    match unlocked {
        Ok(Unlock::Open(l)) => (Some(l), false, false),
        Ok(Unlock::NeedsPrimaryPassword) => (None, true, false),
        Ok(Unlock::WrongPrimaryPassword) => (None, true, true),
        Ok(Unlock::NoStore) => (None, false, false),
        // Anything else wrong with the password store: type each password instead. The error
        // names no decrypted data.
        Err(e) => {
            log::warn!("Thunderbird import: couldn't read the password store: {e}");
            notes.push(UNREADABLE_NOTE.to_string());
            (None, false, false)
        }
    }
}

fn describe(ctx: &Context, p: &TbAccountPrefs, logins: Option<&Logins>) -> TbAccount {
    let mut input = p.input.clone();
    if p.oauth.is_none() {
        same_user_own_password(&mut input, p, logins);
    }
    let existing = existing_account(ctx, &input);
    let outgoing_differs = existing.is_some_and(|a| p.oauth.is_none() && outgoing_differs(a, &input));
    let (status, note) = if existing.is_some() {
        let note = if outgoing_differs {
            format!(
                "Already added. Thunderbird sends through {}{}; you can update this account's outgoing server settings to match.",
                input.smtp_host,
                match input.smtp_auth {
                    SmtpAuth::Separate => format!(" as {}", input.smtp_username),
                    SmtpAuth::None => " without signing in".to_string(),
                    SmtpAuth::SameAsIncoming => String::new(),
                }
            )
        } else {
            "Already added to OtherLook.".to_string()
        };
        (TbStatus::AlreadyAdded, Some(note))
    } else if p.kind == TbServerKind::Pop3 {
        (TbStatus::Unsupported, Some("POP accounts aren't supported".to_string()))
    } else if p.unsupported_auth {
        (
            TbStatus::Unsupported,
            Some("Thunderbird signs in to this account in a way OtherLook doesn't support.".to_string()),
        )
    } else if let Some(provider) = p.oauth {
        if ctx.has_app(provider) {
            (TbStatus::Ready, None)
        } else {
            (
                TbStatus::NeedsSignInApp,
                Some(format!(
                    "Set up a sign-in app for {} in Options > Accounts > Sign-in apps first, then import again.",
                    oauth::provider_name(provider)
                )),
            )
        }
    } else if logins.is_some_and(|l| l.has_password_for(&p.imap_origin, &p.input.username)) {
        (TbStatus::Ready, None)
    } else {
        (TbStatus::NeedsPassword, None)
    };
    // An importable account with nothing to send mail through says so on its own row.
    let note = match (status, note) {
        (TbStatus::Ready | TbStatus::NeedsPassword, None) if p.smtp_origin.is_none() => {
            Some(NO_SMTP_NOTE.to_string())
        }
        (_, note) => note,
    };
    let smtp_password_missing = p.oauth.is_none()
        && input.smtp_auth == SmtpAuth::Separate
        && saved_smtp_password(p, &input, logins).is_none();
    TbAccount {
        key: p.key.clone(),
        input,
        oauth: p.oauth,
        status,
        note,
        smtp_password_missing,
        existing_account_id: existing.map(|a| a.id),
        outgoing_differs,
        has_signature: p.signature.is_some(),
    }
}

/// Thunderbird keeps a password per server, so an outgoing server with the incoming user
/// name can still have a password of its own. Then the account needs a separate outgoing
/// sign-in (with that same user name), or sending would be refused.
fn same_user_own_password(input: &mut AccountInput, p: &TbAccountPrefs, logins: Option<&Logins>) {
    if input.smtp_auth != SmtpAuth::SameAsIncoming {
        return;
    }
    let (Some(logins), Some(origin)) = (logins, p.smtp_origin.as_deref()) else {
        return;
    };
    let outgoing = logins.password_for(origin, &input.username);
    let incoming = logins.password_for(&p.imap_origin, &input.username);
    if outgoing.is_some() && incoming.is_some() && outgoing != incoming {
        input.smtp_auth = SmtpAuth::Separate;
        input.smtp_username = input.username.clone();
    }
}

/// The outgoing server's saved password, for a separate outgoing sign-in.
fn saved_smtp_password(p: &TbAccountPrefs, input: &AccountInput, logins: Option<&Logins>) -> Option<String> {
    let origin = p.smtp_origin.as_deref()?;
    logins?.password_for(origin, &input.smtp_username)
}

/// The OtherLook account with this address: the one on the same incoming server if there
/// are several.
fn existing_account<'a>(ctx: &'a Context, input: &AccountInput) -> Option<&'a Account> {
    let same_email = |a: &&Account| a.email.trim().eq_ignore_ascii_case(input.email.trim());
    ctx.existing
        .iter()
        .filter(same_email)
        .find(|a| a.imap_host.trim().eq_ignore_ascii_case(input.imap_host.trim()))
        .or_else(|| ctx.existing.iter().find(same_email))
}

/// True if Thunderbird sends differently from the OtherLook account `a` (a password
/// account, with an outgoing server to send through).
fn outgoing_differs(a: &Account, input: &AccountInput) -> bool {
    if !matches!(a.auth, AuthMethod::Password) || input.smtp_host.trim().is_empty() {
        return false;
    }
    !a.smtp_host.trim().eq_ignore_ascii_case(input.smtp_host.trim())
        || a.smtp_port != input.smtp_port
        || a.smtp_security != input.smtp_security
        || a.smtp_auth != input.smtp_auth
        || (input.smtp_auth == SmtpAuth::Separate && a.smtp_username.trim() != input.smtp_username.trim())
}

/// What to add for `key`.
pub struct Picked {
    pub account: TbAccount,
    /// The incoming password; `None` for a sign-in app account.
    pub password: Option<String>,
    /// The outgoing server's own password, for a separate outgoing sign-in.
    pub smtp_password: Option<String>,
}

fn find<'a>(scanned: &'a Scanned, key: &str) -> Result<(&'a TbAccount, &'a TbAccountPrefs)> {
    scanned
        .scan
        .accounts
        .iter()
        .zip(&scanned.prefs)
        .find(|(a, _)| a.key == key)
        .ok_or_else(|| Error::Invalid("That account isn't in the Thunderbird profile any more.".into()))
}

/// The outgoing password for a separate outgoing sign-in: the one typed, else Thunderbird's.
fn smtp_password_for(scanned: &Scanned, account: &TbAccount, prefs: &TbAccountPrefs, typed: Option<String>) -> Option<String> {
    if account.input.smtp_auth != SmtpAuth::Separate {
        return None;
    }
    typed
        .filter(|p| !p.is_empty())
        .or_else(|| saved_smtp_password(prefs, &account.input, scanned.logins.as_ref()))
}

/// What to add for `key`: the account and the passwords to add it with. Fails with the
/// account's own reason if it can't be imported.
pub fn pick_for_import(
    scanned: &Scanned,
    key: &str,
    password: Option<String>,
    smtp_password: Option<String>,
) -> Result<Picked> {
    let (account, prefs) = find(scanned, key)?;
    match account.status {
        TbStatus::Ready | TbStatus::NeedsPassword => {}
        _ => {
            return Err(Error::Invalid(
                account
                    .note
                    .clone()
                    .unwrap_or_else(|| format!("{} can't be imported.", account.input.email)),
            ))
        }
    }
    if account.oauth.is_some() {
        return Ok(Picked { account: account.clone(), password: None, smtp_password: None });
    }
    let password = password.filter(|p| !p.is_empty()).or_else(|| {
        scanned
            .logins
            .as_ref()
            .and_then(|l| l.password_for(&prefs.imap_origin, &account.input.username))
    });
    let Some(password) = password else {
        return Err(Error::Invalid(format!("Enter the password for {}.", account.input.email)));
    };
    let smtp_password = smtp_password_for(scanned, account, prefs, smtp_password);
    if account.input.smtp_auth == SmtpAuth::Separate && smtp_password.is_none() {
        return Err(Error::Invalid(format!(
            "Enter the outgoing server password for {} ({} on {}).",
            account.input.email, account.input.smtp_username, account.input.smtp_host
        )));
    }
    Ok(Picked { account: account.clone(), password: Some(password), smtp_password })
}

/// What to change for `key`, an account already in OtherLook: the account's id, Thunderbird's
/// outgoing server settings and the outgoing password (`None`: keep the one saved). For the
/// incoming login it is the account's own password instead, which a new outgoing server
/// needs as proof.
pub fn pick_for_repair(
    scanned: &Scanned,
    key: &str,
    smtp_password: Option<String>,
) -> Result<(i64, OutgoingInput, Option<String>)> {
    let (account, prefs) = find(scanned, key)?;
    let id = match (account.status, account.existing_account_id) {
        (TbStatus::AlreadyAdded, Some(id)) => id,
        _ => {
            return Err(Error::Invalid(format!(
                "{} isn't in OtherLook yet; import it instead.",
                account.input.email
            )))
        }
    };
    if account.oauth.is_some() || account.input.smtp_host.trim().is_empty() {
        return Err(Error::Invalid(format!(
            "Thunderbird has no outgoing server settings for {} that OtherLook can use.",
            account.input.email
        )));
    }
    let i = &account.input;
    let out = OutgoingInput {
        smtp_host: i.smtp_host.clone(),
        smtp_port: i.smtp_port,
        smtp_security: i.smtp_security,
        smtp_auth: i.smtp_auth,
        smtp_username: i.smtp_username.clone(),
    };
    let password = match i.smtp_auth {
        // Proof the account's own password may go to Thunderbird's outgoing server (see
        // `Engine::update_outgoing`): the one typed, else Thunderbird's saved one.
        SmtpAuth::SameAsIncoming => smtp_password.filter(|p| !p.is_empty()).or_else(|| {
            scanned.logins.as_ref().and_then(|l| l.password_for(&prefs.imap_origin, &i.username))
        }),
        _ => smtp_password_for(scanned, account, prefs, smtp_password),
    };
    Ok((id, out, password))
}
/// Save the account's Thunderbird signature for it. No-op if it has none. A signature an
/// earlier import made for the account (same name, same account) is replaced in place, keeping
/// its default ticks, so importing again repairs it rather than adding a second one.
pub fn save_signature(store: &Store, prefs: &[TbAccountPrefs], key: &str, account: &Account) -> Result<()> {
    let Some(sig) = prefs.iter().find(|p| p.key == key).and_then(|p| p.signature.as_ref()) else {
        return Ok(());
    };
    let name = format!("{} (Thunderbird)", account.name);
    let earlier = store
        .list_signatures()?
        .into_iter()
        .find(|s| s.name == name && s.account_id == Some(account.id));
    let signature = match earlier {
        Some(old) => Signature { body_html: sig.body_html.clone(), design_json: None, ..old },
        None => Signature {
            id: None,
            name,
            body_html: sig.body_html.clone(),
            account_id: Some(account.id),
            default_new: true,
            default_reply: sig.default_reply,
            sync_id: None,
            design_json: None,
        },
    };
    store.save_signature(&signature)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use super::*;
    use crate::engine::Engine;
    use crate::import::thunderbird::throttle::TestClock;
    use crate::model::Security;
    use crate::oauth::OpenUrl;
    use crate::secrets::SecretStore;

    const PRIMARY: &str = "fixture-primary";

    fn fixture(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/thunderbird").join(name)
    }

    /// A temp copy of a fixture profile, free to edit.
    fn copy_of(name: &str) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("profile");
        std::fs::create_dir(&dest).unwrap();
        for entry in std::fs::read_dir(fixture(name)).unwrap() {
            let entry = entry.unwrap();
            std::fs::copy(entry.path(), dest.join(entry.file_name())).unwrap();
        }
        (dir, dest)
    }

    fn edited(name: &str, edit: impl FnOnce(String) -> String) -> (tempfile::TempDir, PathBuf) {
        let (d, p) = copy_of(name);
        let prefs = std::fs::read_to_string(p.join("prefs.js")).unwrap();
        std::fs::write(p.join("prefs.js"), edit(prefs)).unwrap();
        (d, p)
    }

    fn engine() -> (Engine, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let e = Engine::new(&dir.path().join("t.db"), Arc::new(crate::MemorySecrets::new())).unwrap();
        (e, dir)
    }

    fn status(scan: &TbScan, key: &str) -> TbStatus {
        scan.accounts.iter().find(|a| a.key == key).unwrap().status
    }

    fn insert(e: &Engine, email: &str, host: &str) -> Account {
        let mut input = crate::store::tests::account_input(email);
        input.imap_host = host.into();
        input.imap_security = Security::Tls;
        e.with_store(|s| s.insert_account(&input)).unwrap()
    }

    #[test]
    fn scan_reports_ready_accounts() {
        let (e, _d) = engine();
        let scan = e.scan_thunderbird(&fixture("aes-nopw"), None).unwrap();
        assert!(!scan.locked && !scan.wrong_password);
        assert_eq!(scan.accounts.len(), 2);
        assert_eq!(status(&scan, "account1"), TbStatus::Ready);
        assert_eq!(status(&scan, "account2"), TbStatus::Ready);
        let alex = &scan.accounts[0];
        assert!(alex.has_signature);
        assert_eq!(alex.input.smtp_auth, SmtpAuth::SameAsIncoming);
        // Sam's outgoing server has its own login, and Thunderbird saved its password.
        let sam = &scan.accounts[1];
        assert_eq!(sam.input.smtp_auth, SmtpAuth::Separate);
        assert_eq!(sam.input.smtp_username, "sam.smtp@example.org");
        assert!(!sam.smtp_password_missing);
        assert!(scan.accounts.iter().all(|a| a.existing_account_id.is_none() && !a.outgoing_differs));
    }

    /// Sam's outgoing server pointed at a relay with a fixed user name and an API key for a
    /// password (`smtp://smtp.example.net`, `relay` in the fixture's saved logins).
    fn relay_profile() -> (tempfile::TempDir, PathBuf) {
        edited("aes-nopw", |s| {
            s.replace("smtp2.hostname\", \"mail.example.org", "smtp2.hostname\", \"smtp.example.net")
                .replace("smtp2.username\", \"sam.smtp@example.org", "smtp2.username\", \"relay")
        })
    }

    #[test]
    fn import_carries_the_outgoing_login_and_its_saved_password() {
        let (e, _d) = engine();
        let (_t, p) = relay_profile();
        let ctx = e.with_store(Context::read).unwrap();
        let scanned = scan_profile(&ctx, &UnlockThrottle::new(), &p, None).unwrap();
        let sam = scanned.scan.accounts.iter().find(|a| a.key == "account2").unwrap();
        assert_eq!(sam.status, TbStatus::Ready);
        assert_eq!((sam.input.smtp_host.as_str(), sam.input.smtp_auth), ("smtp.example.net", SmtpAuth::Separate));
        assert_eq!(sam.input.smtp_username, "relay");
        assert_eq!(sam.input.username, "sam@example.org");
        assert!(!sam.smtp_password_missing && sam.note.is_none());

        let picked = pick_for_import(&scanned, "account2", None, None).unwrap();
        assert_eq!(picked.password.as_deref(), Some("fixture-pass-2"));
        assert_eq!(picked.smtp_password.as_deref(), Some("fixture-pass-6"));
        // A typed one wins.
        let picked = pick_for_import(&scanned, "account2", None, Some("typed".into())).unwrap();
        assert_eq!(picked.smtp_password.as_deref(), Some("typed"));
        // Alex signs in to both with the same login: no outgoing password of its own.
        let alex = pick_for_import(&scanned, "account1", None, Some("typed".into())).unwrap();
        assert_eq!((alex.account.input.smtp_auth, alex.smtp_password), (SmtpAuth::SameAsIncoming, None));
    }

    #[test]
    fn import_carries_no_sign_in() {
        let (e, _d) = engine();
        let (_t, p) = edited("aes-nopw", |s| s.replace("smtp2.authMethod\", 3", "smtp2.authMethod\", 1"));
        let ctx = e.with_store(Context::read).unwrap();
        let scanned = scan_profile(&ctx, &UnlockThrottle::new(), &p, None).unwrap();
        let picked = pick_for_import(&scanned, "account2", None, None).unwrap();
        assert_eq!(picked.account.input.smtp_auth, SmtpAuth::None);
        assert_eq!((picked.account.input.smtp_username.as_str(), picked.smtp_password), ("", None));
        assert!(!picked.account.smtp_password_missing);
    }

    /// No saved password for the outgoing login: only then does the row ask for it.
    #[test]
    fn missing_outgoing_password_is_asked_for() {
        let (e, _d) = engine();
        let (_t, p) = edited("aes-nopw", |s| s.replace("smtp2.username\", \"sam.smtp@example.org", "smtp2.username\", \"unsaved"));
        let ctx = e.with_store(Context::read).unwrap();
        let scanned = scan_profile(&ctx, &UnlockThrottle::new(), &p, None).unwrap();
        let sam = &scanned.scan.accounts[1];
        assert!(sam.smtp_password_missing);
        assert_eq!(sam.status, TbStatus::Ready, "the incoming password is there");
        let err = pick_for_import(&scanned, "account2", None, None).err().unwrap().to_string();
        assert!(err.contains("Enter the outgoing server password for sam@example.org"), "{err}");
        let picked = pick_for_import(&scanned, "account2", None, Some("typed".into())).unwrap();
        assert_eq!(picked.smtp_password.as_deref(), Some("typed"));
    }

    /// Same user name for both servers, but Thunderbird saved a different password for the
    /// outgoing one: it becomes a separate sign-in with that user name.
    #[test]
    fn same_user_with_its_own_outgoing_password_signs_in_separately() {
        let (e, _d) = engine();
        // relay.example.test has one saved login with no user name (fixture-pass-5).
        let (_t, p) = edited("aes-nopw", |s| s.replace("smtp1.hostname\", \"smtp.example.com", "smtp1.hostname\", \"relay.example.test"));
        let ctx = e.with_store(Context::read).unwrap();
        let scanned = scan_profile(&ctx, &UnlockThrottle::new(), &p, None).unwrap();
        let picked = pick_for_import(&scanned, "account1", None, None).unwrap();
        assert_eq!(picked.account.input.smtp_auth, SmtpAuth::Separate);
        assert_eq!(picked.account.input.smtp_username, "alex@example.com");
        assert_eq!(picked.smtp_password.as_deref(), Some("fixture-pass-5"));
    }

    /// An account added before (from Thunderbird, with the incoming login for sending) is
    /// offered its outgoing settings, not a duplicate.
    #[test]
    fn already_added_account_offered_its_outgoing_settings() {
        let (e, _d) = engine();
        let mut input = crate::store::tests::account_input("sam@example.org");
        (input.imap_host, input.smtp_host) = ("mail.example.org".into(), "smtp.example.net".into());
        let existing = e.with_store(|s| s.insert_account(&input)).unwrap();
        let (_t, p) = relay_profile();
        let ctx = e.with_store(Context::read).unwrap();
        let scanned = scan_profile(&ctx, &UnlockThrottle::new(), &p, None).unwrap();
        let sam = &scanned.scan.accounts[1];
        assert_eq!(sam.status, TbStatus::AlreadyAdded);
        assert_eq!(sam.existing_account_id, Some(existing.id));
        assert!(sam.outgoing_differs);
        assert!(sam.note.as_deref().unwrap().contains("smtp.example.net as relay"), "{:?}", sam.note);
        let err = pick_for_import(&scanned, "account2", None, None).err().unwrap().to_string();
        assert!(err.starts_with("Already added"), "{err}");

        let (id, out, smtp_password) = pick_for_repair(&scanned, "account2", None).unwrap();
        assert_eq!(id, existing.id);
        assert_eq!(
            out,
            OutgoingInput {
                smtp_host: "smtp.example.net".into(),
                smtp_port: 587,
                smtp_security: crate::model::Security::StartTls,
                smtp_auth: SmtpAuth::Separate,
                smtp_username: "relay".into(),
            }
        );
        assert_eq!(smtp_password.as_deref(), Some("fixture-pass-6"));
        assert!(pick_for_repair(&scanned, "account1", None).is_err(), "Alex isn't in OtherLook");

        // Once it matches, there's nothing to offer.
        e.with_store(|s| s.set_account_outgoing(existing.id, &out)).unwrap();
        let ctx = e.with_store(Context::read).unwrap();
        let sam = scan_profile(&ctx, &UnlockThrottle::new(), &p, None).unwrap().scan.accounts.remove(1);
        assert_eq!(sam.status, TbStatus::AlreadyAdded);
        assert!(!sam.outgoing_differs);
        assert_eq!(sam.note.as_deref(), Some("Already added to OtherLook."));
    }

    /// The repair through the engine: tested against the (fake) outgoing server, then only
    /// the outgoing settings and password change.
    #[tokio::test(flavor = "multi_thread")]
    async fn repair_updates_only_the_outgoing_server() {
        let dir = tempfile::tempdir().unwrap();
        let secrets = Arc::new(crate::MemorySecrets::new());
        let e = Engine::new(&dir.path().join("t.db"), secrets.clone()).unwrap();
        let mut input = crate::store::tests::account_input("sam@example.org");
        input.imap_host = "mail.example.org".into();
        let before = e.with_store(|s| s.insert_account(&input)).unwrap();
        secrets.set(before.id, "incoming-pass").unwrap();
        let inbox = e.with_store(|s| s.upsert_folder(before.id, "INBOX", "Inbox", Some("/"), None)).unwrap();

        let server = crate::smtp::fake::start(Some(("relay", "sample-api-key"))).await;
        let port = server.port;
        let (_t, p) = edited("aes-nopw", move |s| {
            s.replace("smtp2.hostname\", \"mail.example.org", "smtp2.hostname\", \"127.0.0.1")
                .replace("smtp2.port\", 587", &format!("smtp2.port\", {port}"))
                .replace("smtp2.try_ssl\", 2", "smtp2.try_ssl\", 0")
                .replace("smtp2.username\", \"sam.smtp@example.org", "smtp2.username\", \"relay")
        });
        let scan = e.scan_thunderbird(&p, None).unwrap();
        assert!(scan.accounts[1].outgoing_differs && scan.accounts[1].smtp_password_missing);

        let err = e.repair_thunderbird_outgoing(&p, None, "account2", None).await.unwrap_err().to_string();
        assert!(err.contains("outgoing server password"), "{err}");
        let after = e.repair_thunderbird_outgoing(&p, None, "account2", Some("sample-api-key".into())).await.unwrap();
        assert_eq!(server.logins(), [("relay".to_string(), "sample-api-key".to_string(), true)]);
        assert_eq!((after.smtp_host.as_str(), after.smtp_port, after.smtp_auth), ("127.0.0.1", port, SmtpAuth::Separate));
        assert_eq!(after.smtp_username, "relay");
        assert_eq!(
            (&after.email, &after.username, &after.imap_host, after.imap_port, &after.name, &after.color),
            (&before.email, &before.username, &before.imap_host, before.imap_port, &before.name, &before.color)
        );
        assert_eq!(secrets.get(before.id).unwrap(), "incoming-pass");
        assert_eq!(secrets.get_smtp(before.id).unwrap(), "sample-api-key");
        let accounts = e.with_store(|s| s.list_accounts()).unwrap();
        assert_eq!(accounts.len(), 1, "no duplicate");
        assert!(e.with_store(|s| s.get_folder(inbox)).is_ok());
        assert!(!e.scan_thunderbird(&p, None).unwrap().accounts[1].outgoing_differs);
    }

    /// Thunderbird sends Alex's mail through a new server with the incoming login: the
    /// saved incoming password only goes there once Thunderbird's own saved (or a typed)
    /// password signs in to the account's incoming server.
    #[tokio::test(flavor = "multi_thread")]
    async fn repair_with_the_incoming_login_needs_the_incoming_password() {
        let dir = tempfile::tempdir().unwrap();
        let secrets = Arc::new(crate::MemorySecrets::new());
        let e = Engine::new(&dir.path().join("t.db"), secrets.clone()).unwrap();
        let imap = crate::imap::fake::start("alex@example.com", "changed-since").await;
        let mut input = crate::store::tests::account_input("alex@example.com");
        (input.imap_host, input.imap_port, input.imap_security) = ("localhost".into(), imap.port, Security::None);
        let before = e.with_store(|s| s.insert_account(&input)).unwrap();
        secrets.set(before.id, "changed-since").unwrap();

        let server = crate::smtp::fake::start(Some(("alex@example.com", "fixture-pass-1"))).await;
        let port = server.port;
        let (_t, p) = edited("aes-nopw", move |s| {
            s.replace("smtp1.hostname\", \"smtp.example.com", "smtp1.hostname\", \"127.0.0.1")
                .replace("smtp1.port\", 465", &format!("smtp1.port\", {port}"))
                .replace("smtp1.try_ssl\", 3", "smtp1.try_ssl\", 0")
        });
        let ctx = e.with_store(Context::read).unwrap();
        let scanned = scan_profile(&ctx, &UnlockThrottle::new(), &p, None).unwrap();
        let (_, out, password) = pick_for_repair(&scanned, "account1", None).unwrap();
        assert_eq!((out.smtp_host.as_str(), out.smtp_auth), ("127.0.0.1", SmtpAuth::SameAsIncoming));
        assert_eq!(password.as_deref(), Some("fixture-pass-1"), "Thunderbird's saved incoming password");
        let (_, _, password) = pick_for_repair(&scanned, "account1", Some("typed".into())).unwrap();
        assert_eq!(password.as_deref(), Some("typed"), "a typed one wins");

        // The incoming server doesn't take Thunderbird's password: refused, nothing sent to
        // the new outgoing server, nothing changed.
        let err = e.repair_thunderbird_outgoing(&p, None, "account1", None).await.unwrap_err().to_string();
        assert!(err.starts_with("The incoming server didn't accept that password."), "{err}");
        assert_eq!(imap.logins(), [("alex@example.com".to_string(), "fixture-pass-1".to_string(), false)]);
        assert!(server.logins().is_empty());
        assert_eq!(e.with_store(|s| s.get_account(before.id)).unwrap().smtp_host, "smtp.example.com");

        // It does: the saved password is tested on the new server and the settings saved.
        imap.set_password("fixture-pass-1");
        secrets.set(before.id, "fixture-pass-1").unwrap();
        let after = e.repair_thunderbird_outgoing(&p, None, "account1", None).await.unwrap();
        assert_eq!((after.smtp_host.as_str(), after.smtp_port, after.smtp_auth), ("127.0.0.1", port, SmtpAuth::SameAsIncoming));
        assert_eq!(server.logins(), [("alex@example.com".to_string(), "fixture-pass-1".to_string(), true)]);
        assert!(secrets.smtp_account_ids().is_empty());
    }
    #[test]
    fn unreadable_password_store_falls_back_to_typing() {
        let (e, _d) = engine();
        let (_t, p) = copy_of("aes-nopw");
        std::fs::write(p.join("key4.db"), b"this is not a database").unwrap();
        let scan = e.scan_thunderbird(&p, None).unwrap();
        assert!(!scan.locked && !scan.wrong_password);
        assert_eq!(scan.accounts.len(), 2);
        assert!(scan.accounts.iter().all(|a| a.status == TbStatus::NeedsPassword));
        assert!(scan.notes.iter().any(|n| n == UNREADABLE_NOTE), "{:?}", scan.notes);
    }

    #[test]
    fn missing_outgoing_server_noted_on_the_row() {
        let (e, _d) = engine();
        let (_t, p) = edited("aes-nopw", |s| {
            s.lines()
                .filter(|l| !l.contains("smtp1") && !l.contains("defaultserver"))
                .collect::<Vec<_>>()
                .join("\n")
        });
        let scan = e.scan_thunderbird(&p, None).unwrap();
        let alex = &scan.accounts[0];
        assert_eq!(alex.note.as_deref(), Some(NO_SMTP_NOTE), "{:?}", scan.notes);
        assert_eq!(scan.accounts[1].note, None);
    }

    #[test]
    fn scan_locked_profile() {
        let (mut e, _d) = engine();
        let clock = TestClock::new();
        e.set_tb_unlock_clock(clock.now());
        let p = fixture("aes-pw");
        let scan = e.scan_thunderbird(&p, None).unwrap();
        assert!(scan.locked && !scan.wrong_password && scan.wait_secs.is_none());
        assert!(scan.accounts.iter().all(|a| a.status == TbStatus::NeedsPassword));
        let scan = e.scan_thunderbird(&p, Some("nope")).unwrap();
        assert!(scan.locked && scan.wrong_password && scan.wait_secs.is_none());
        assert!(scan.accounts.iter().all(|a| a.status == TbStatus::NeedsPassword));
        clock.advance(Duration::from_secs(1));
        let scan = e.scan_thunderbird(&p, Some(PRIMARY)).unwrap();
        assert!(!scan.locked);
        assert_eq!(status(&scan, "account1"), TbStatus::Ready);
    }

    #[test]
    fn wrong_primary_password_on_one_profile_delays_every_profile() {
        let (mut e, _d) = engine();
        let clock = TestClock::new();
        e.set_tb_unlock_clock(clock.now());
        // One wait for all profiles: a folder reached by another path (or a copy of it)
        // gets no fresh set of tries.
        let (_t, copy) = copy_of("aes-pw");
        assert!(e.scan_thunderbird(&fixture("aes-pw"), Some("nope")).unwrap().wrong_password);
        let scan = e.scan_thunderbird(&copy, Some(PRIMARY)).unwrap();
        assert!(scan.locked && scan.wait_secs == Some(1), "{scan:?}");
        clock.advance(Duration::from_secs(1));
        let scan = e.scan_thunderbird(&copy, Some(PRIMARY)).unwrap();
        assert!(!scan.locked && scan.wait_secs.is_none());
        // Once the wait is over the original opens too.
        assert!(e.scan_thunderbird(&fixture("aes-pw"), Some(PRIMARY)).unwrap().wait_secs.is_none());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn wrong_primary_passwords_are_slowed() {
        let (mut e, _d) = engine();
        let clock = TestClock::new();
        e.set_tb_unlock_clock(clock.now());
        let p = fixture("aes-pw");
        assert!(e.scan_thunderbird(&p, Some("nope")).unwrap().wrong_password);

        // Straight after, even the right password isn't tried: the scan says how long to wait.
        let scan = e.scan_thunderbird(&p, Some(PRIMARY)).unwrap();
        assert!(scan.locked && !scan.wrong_password, "{scan:?}");
        assert_eq!(scan.wait_secs, Some(1));
        assert!(scan.accounts.iter().all(|a| a.status == TbStatus::NeedsPassword));
        // Importing and updating an account go through the same wait.
        let open: OpenUrl = Arc::new(|_| Ok(()));
        let err = e.import_thunderbird_account(&p, Some(PRIMARY), "account1", None, None, open).await.unwrap_err();
        assert_eq!(err.to_string(), wait_message(1));
        let err = e.repair_thunderbird_outgoing(&p, Some(PRIMARY), "account1", None).await.unwrap_err();
        assert_eq!(err.to_string(), wait_message(1));
        // Without a primary password nothing is guessed, so nothing waits.
        let scan = e.scan_thunderbird(&p, None).unwrap();
        assert!(scan.locked && scan.wait_secs.is_none());

        // A second wrong one, once the wait is over, doubles it.
        clock.advance(Duration::from_secs(1));
        assert!(e.scan_thunderbird(&p, Some("still nope")).unwrap().wrong_password);
        clock.advance(Duration::from_millis(1500));
        assert_eq!(e.scan_thunderbird(&p, Some(PRIMARY)).unwrap().wait_secs, Some(1));
        clock.advance(Duration::from_millis(500));
        let scan = e.scan_thunderbird(&p, Some(PRIMARY)).unwrap();
        assert!(!scan.locked && scan.wait_secs.is_none());
        assert_eq!(status(&scan, "account1"), TbStatus::Ready);
    }

    #[test]
    fn scan_marks_already_added() {
        let (e, _d) = engine();
        insert(&e, "alex@example.com", "IMAP.example.com");
        let scan = e.scan_thunderbird(&fixture("aes-nopw"), None).unwrap();
        assert_eq!(status(&scan, "account1"), TbStatus::AlreadyAdded);
        assert_eq!(status(&scan, "account2"), TbStatus::Ready);
    }

    #[test]
    fn scan_oauth_without_sign_in_app() {
        let (e, _d) = engine();
        let (_t, p) = edited("aes-nopw", |s| {
            s.replace("server1.authMethod\", 3", "server1.authMethod\", 10")
                .replace("imap.example.com", "imap.gmail.com")
        });
        let scan = e.scan_thunderbird(&p, None).unwrap();
        let alex = &scan.accounts[0];
        assert_eq!(alex.status, TbStatus::NeedsSignInApp);
        assert_eq!(alex.oauth, Some(OAuthProvider::Google));
        assert_eq!(
            alex.note.as_deref(),
            Some("Set up a sign-in app for Google in Options > Accounts > Sign-in apps first, then import again.")
        );
        e.with_store(|s| s.set_setting(oauth::GOOGLE_CLIENT_ID, "g-id")).unwrap();
        let scan = e.scan_thunderbird(&p, None).unwrap();
        assert_eq!(scan.accounts[0].status, TbStatus::Ready);
    }

    #[test]
    fn scan_pop3_unsupported() {
        let (e, _d) = engine();
        let (_t, p) = edited("aes-nopw", |s| s.replace("server2.type\", \"imap", "server2.type\", \"pop3"));
        let scan = e.scan_thunderbird(&p, None).unwrap();
        let sam = &scan.accounts[1];
        assert_eq!(sam.status, TbStatus::Unsupported);
        assert_eq!(sam.note.as_deref(), Some("POP accounts aren't supported"));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn import_refuses_already_added() {
        let (e, _d) = engine();
        insert(&e, "alex@example.com", "imap.example.com");
        let err = e
            .import_thunderbird_account(&fixture("aes-nopw"), None, "account1", None, None, Arc::new(|_| Ok(())))
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("Already added"), "{err}");
        assert_eq!(e.with_store(|s| s.list_accounts()).unwrap().len(), 1);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn import_needs_password_when_none_saved() {
        let (e, _d) = engine();
        let (_t, p) = copy_of("aes-nopw");
        std::fs::remove_file(p.join("logins.json")).unwrap();
        let err = e
            .import_thunderbird_account(&p, None, "account1", None, None, Arc::new(|_| Ok(())))
            .await
            .unwrap_err()
            .to_string();
        assert_eq!(err, "Enter the password for alex@example.com.");
        assert!(e.with_store(|s| s.list_accounts()).unwrap().is_empty());
    }

    #[test]
    fn signature_saved_for_account() {
        let (e, _d) = engine();
        let a = insert(&e, "alex@example.com", "imap.example.com");
        e.import_thunderbird_signature(&fixture("aes-nopw"), "account1", a.id).unwrap();
        let sigs = e.with_store(|s| s.list_signatures()).unwrap();
        assert_eq!(sigs.len(), 1);
        assert_eq!(sigs[0].name, format!("{} (Thunderbird)", a.name));
        assert_eq!(sigs[0].account_id, Some(a.id));
        assert!(sigs[0].default_new);
        assert!(sigs[0].body_html.contains("Alex Example"));
        // Sam has none: nothing more is saved.
        e.import_thunderbird_signature(&fixture("aes-nopw"), "account2", a.id).unwrap();
        assert_eq!(e.with_store(|s| s.list_signatures()).unwrap().len(), 1);
    }

    /// Importing again (an account added before an import fix, say) replaces the signature an
    /// earlier import made for that account, keeping its id and default ticks, rather than
    /// adding a second one with the same name.
    #[test]
    fn signature_imported_again_replaces_the_earlier_one() {
        let (e, _d) = engine();
        let a = insert(&e, "alex@example.com", "imap.example.com");
        e.import_thunderbird_signature(&fixture("aes-nopw"), "account1", a.id).unwrap();
        let mut first = e.with_store(|s| s.list_signatures()).unwrap().remove(0);
        first.body_html = "&lt;p&gt;broken&lt;/p&gt;".into();
        first.default_new = false;
        first.default_reply = true;
        e.with_store(|s| s.save_signature(&first)).unwrap();
        // One the user made themselves, for the same account, is left alone.
        let own = Signature { id: None, name: "Work".into(), body_html: "<p>Mine</p>".into(), account_id: Some(a.id), default_new: false, default_reply: false, sync_id: None, design_json: None };
        e.with_store(|s| s.save_signature(&own)).unwrap();

        e.import_thunderbird_signature(&fixture("aes-nopw"), "account1", a.id).unwrap();
        let sigs = e.with_store(|s| s.list_signatures()).unwrap();
        assert_eq!(sigs.len(), 2, "{sigs:?}");
        let again = sigs.iter().find(|x| x.name == first.name).unwrap();
        assert_eq!(again.id, first.id);
        assert!(again.body_html.contains("Alex Example"), "{}", again.body_html);
        assert!(!again.default_new && again.default_reply, "ticks kept");
        assert!(sigs.iter().any(|x| x.name == "Work" && x.body_html == "<p>Mine</p>"));
    }
}