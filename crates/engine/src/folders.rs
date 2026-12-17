//! Folder management: create, rename and delete folders on the server, then locally.
//!
//! Unlike message operations these are not queued: they run straight away on a connection
//! of their own and fail if the server can't be reached, so the folder tree never shows a
//! folder the server doesn't have (or lacks one it does). The exception is [`queue_create`],
//! for the MCP server, which has no connection: its folder is created at the next replay.
//!
//! Rules:
//! - Names are trimmed, must not be empty, contain the account's hierarchy delimiter or
//!   control characters. They are sent as modified UTF-7.
//! - INBOX and folders with a special role (Sent, Drafts, Trash, Junk, Archive) can't be
//!   renamed or deleted.
//! - A folder with subfolders can't be deleted: the subfolders have to go first. (Deleting a
//!   whole tree in one go is too easy to do by accident, and servers differ in what they do
//!   with a parent whose children remain: some refuse, GreenMail leaves it as `\Noselect`.)
//! - A folder (or one below it) that queued actions still refer to can't be renamed or
//!   deleted until they have reached the server; replay would otherwise recreate it.
//! - Each operation holds `Shared::folder_lock` from its server command until the local
//!   folders match, so a background sync can't list the server half-way and drop the folder.

use futures::TryStreamExt;

use crate::imap::{self, timed, NetError, NetResult, Session, COMMAND_TIMEOUT};
use crate::model::*;
use crate::store::Store;
use crate::sync::{action_account, action_paths, Shared};
use crate::{Error, Result};

/// What the user sees when a folder operation can't reach the server.
pub(crate) const OFFLINE: &str = "You're offline; try again when connected";

/// The account's hierarchy delimiter: INBOX's, else the first folder that has one.
pub(crate) fn account_delimiter(folders: &[Folder]) -> Option<String> {
    folders
        .iter()
        .find(|f| f.path.eq_ignore_ascii_case("INBOX") && f.delimiter.is_some())
        .or_else(|| folders.iter().find(|f| f.delimiter.is_some()))
        .and_then(|f| f.delimiter.clone())
        .filter(|d| !d.is_empty())
}

/// Checks a folder name typed by the user and returns it trimmed.
pub(crate) fn validate_name(name: &str, delimiter: Option<&str>) -> Result<String> {
    let name = name.trim();
    if name.is_empty() {
        return Err(Error::Invalid("Enter a name for the folder".into()));
    }
    if let Some(d) = delimiter.filter(|d| !d.is_empty()) {
        if name.contains(d) {
            return Err(Error::Invalid(format!("Folder names can't contain \"{d}\"")));
        }
    }
    if name.chars().any(char::is_control) {
        return Err(Error::Invalid("Folder names can't contain control characters".into()));
    }
    Ok(name.to_string())
}

/// True if `path` is `root` or lies below it.
pub(crate) fn in_tree(path: &str, root: &str, delimiter: Option<&str>) -> bool {
    path == root || is_below(path, root, delimiter)
}

/// True if `path` lies below `root` (a subfolder at any depth).
pub(crate) fn is_below(path: &str, root: &str, delimiter: Option<&str>) -> bool {
    match delimiter.filter(|d| !d.is_empty()) {
        Some(d) => path.len() > root.len() + d.len() && path.starts_with(root) && path[root.len()..].starts_with(d),
        None => false,
    }
}

/// Where new top-level folders go. Some servers (Courier, older Dovecot setups) keep every
/// folder under "INBOX."; if all of the account's other folders are there, so is the new one.
pub(crate) fn top_level_prefix(folders: &[Folder], delimiter: Option<&str>) -> String {
    let Some(d) = delimiter.filter(|d| !d.is_empty()) else { return String::new() };
    let mut others = folders.iter().filter(|f| !f.path.eq_ignore_ascii_case("INBOX")).peekable();
    if others.peek().is_none() {
        return String::new();
    }
    // `get` rather than slicing: a path made locally can hold non-ASCII, and byte 5 needn't
    // be a character boundary.
    let all_under_inbox = others.all(|f| {
        f.path.get(..5).is_some_and(|p| p.eq_ignore_ascii_case("INBOX"))
            && f.path.get(5..).is_some_and(|rest| rest.len() > d.len() && rest.starts_with(d))
    });
    if all_under_inbox {
        let inbox = folders.iter().find(|f| f.path.eq_ignore_ascii_case("INBOX")).map(|f| f.path.as_str());
        format!("{}{d}", inbox.unwrap_or("INBOX"))
    } else {
        String::new()
    }
}

/// The parent part of `path` including the trailing delimiter ("" for a top-level folder).
pub(crate) fn parent_prefix(path: &str, delimiter: Option<&str>) -> String {
    match delimiter.filter(|d| !d.is_empty()).and_then(|d| path.rfind(d).map(|i| (i, d))) {
        Some((i, d)) => path[..i + d.len()].to_string(),
        None => String::new(),
    }
}

/// True if a queued action of this account still refers to `root` or a folder below it.
fn pending_in_tree(s: &Store, account_id: i64, root: &str, delimiter: Option<&str>) -> Result<bool> {
    Ok(s.pending_actions()?.iter().any(|(_, a, _)| {
        action_account(a) == account_id && action_paths(a).iter().any(|p| in_tree(p, root, delimiter))
    }))
}

/// Refuses special folders.
fn check_ordinary(folder: &Folder, verb: &str) -> Result<()> {
    if folder.path.eq_ignore_ascii_case("INBOX") || folder.role == Some(FolderRole::Inbox) {
        return Err(Error::Invalid(format!("The Inbox can't be {verb}")));
    }
    if folder.role.is_some() {
        return Err(Error::Invalid(format!("\"{}\" is a special folder and can't be {verb}", folder.name)));
    }
    Ok(())
}

/// Turns a network failure into what the user sees. `what` describes the operation
/// ("create the folder \"Receipts\"").
fn user_error(e: NetError, what: &str) -> Error {
    match e {
        NetError::Offline(m) => {
            log::info!("folders: can't {what}: {m}");
            Error::Imap(OFFLINE.to_string())
        }
        NetError::Refused(m) => Error::Imap(format!("Couldn't {what}: {m}")),
        NetError::Auth(m) | NetError::SignIn(m) | NetError::Security(m) => Error::Imap(m),
        NetError::Store(e) => e,
    }
}

async fn open(sh: &Shared, account: &Account) -> NetResult<Session> {
    let (session, _) = sh.connect_imap(account).await?;
    Ok(session)
}

/// Opens a connection, runs one of the `server_*` steps on it, then signs out.
macro_rules! on_server {
    ($sh:expr, $account:expr, $what:expr, |$session:ident| $step:expr) => {{
        let mut $session = open($sh, $account).await.map_err(|e| user_error(e, $what))?;
        let result = $step.await;
        imap::logout($session).await;
        result.map_err(|e| user_error(e, $what))
    }};
}

async fn server_create(session: &mut Session, path: &str) -> NetResult<()> {
    timed(COMMAND_TIMEOUT, session.create(path)).await?;
    subscribe(session, path, true).await;
    Ok(())
}

/// RENAME, then moves the subscriptions of `subtree` (the folder and its subfolders), which
/// don't follow a rename (RFC 3501 6.3.5).
async fn server_rename(session: &mut Session, old_path: &str, new_path: &str, subtree: &[String]) -> NetResult<()> {
    timed(COMMAND_TIMEOUT, session.rename(old_path, new_path)).await?;
    for p in subtree {
        let moved = format!("{new_path}{}", &p[old_path.len()..]);
        subscribe(session, p, false).await;
        subscribe(session, &moved, true).await;
    }
    Ok(())
}

/// DELETE, unless the server has subfolders the local list doesn't know about yet (then
/// `Ok(false)` and nothing is deleted). A folder that is already gone counts as deleted.
async fn server_delete(session: &mut Session, path: &str, delimiter: Option<&str>) -> NetResult<bool> {
    if let Some(d) = delimiter {
        let below = list(session, &imap::quote(&format!("{path}{d}*"))).await?;
        if below.iter().any(|p| is_below(p, path, Some(d))) {
            return Ok(false);
        }
    }
    match timed(COMMAND_TIMEOUT, session.delete(path)).await {
        Ok(()) => {}
        Err(NetError::Refused(m)) => {
            if list(session, &imap::quote(path)).await?.iter().any(|p| p == path) {
                return Err(NetError::Refused(m));
            }
        }
        Err(e) => return Err(e),
    }
    subscribe(session, path, false).await;
    Ok(true)
}

/// Paths the server lists for `pattern` (a quoted LIST pattern).
async fn list(session: &mut Session, pattern: &str) -> NetResult<Vec<String>> {
    timed(COMMAND_TIMEOUT, async {
        let stream = session.list(Some(""), Some(pattern)).await?;
        let names: Vec<_> = stream.try_collect().await?;
        Ok::<_, async_imap::error::Error>(names.iter().map(|n| n.name().to_string()).collect())
    })
    .await
}

/// Best effort: subscription changes never fail an operation that already succeeded.
async fn subscribe(session: &mut Session, path: &str, on: bool) {
    let r = if on {
        timed(COMMAND_TIMEOUT, session.subscribe(path)).await
    } else {
        timed(COMMAND_TIMEOUT, session.unsubscribe(path)).await
    };
    if let Err(e) = r {
        log::info!("folders: {} {path}: {e}", if on { "SUBSCRIBE" } else { "UNSUBSCRIBE" });
    }
}

/// Where a new folder `name` goes (server path, modified UTF-7) and the account's
/// delimiter. Checks the name, the parent (same account, server supports subfolders) and
/// that nothing of that name is there already.
pub(crate) fn new_folder_path(
    s: &Store,
    account_id: i64,
    parent_folder_id: Option<i64>,
    name: &str,
) -> Result<(String, Option<String>)> {
    s.get_account(account_id)?;
    let parent = parent_folder_id.map(|id| s.get_folder(id)).transpose()?;
    let folders = s.list_folders(Some(account_id))?;
    let delimiter = account_delimiter(&folders);
    let d = delimiter.as_deref();
    let name = validate_name(name, d)?;
    let prefix = match &parent {
        Some(p) if p.account_id != account_id => {
            return Err(Error::Invalid("The parent folder belongs to another account".into()))
        }
        Some(p) => match d {
            Some(d) => format!("{}{d}", p.path),
            None => return Err(Error::Invalid("This server doesn't support subfolders".into())),
        },
        None => top_level_prefix(&folders, d),
    };
    let path = format!("{prefix}{}", imap::encode_utf7(&name));
    let clash = folders.iter().any(|f| {
        f.path == path || (path.eq_ignore_ascii_case("INBOX") && f.path.eq_ignore_ascii_case("INBOX"))
    });
    if clash {
        return Err(Error::Invalid(format!("A folder named \"{name}\" already exists there")));
    }
    Ok((path, delimiter))
}

/// Adds the local folder for `path`, made on (or queued for) the server. Like sync, its role
/// is guessed from the name unless another folder has that role already.
fn add_local(s: &Store, account_id: i64, path: &str, delimiter: Option<&str>) -> Result<i64> {
    let role = match imap::name_role(path, delimiter) {
        Some(r) if s.folder_by_role(account_id, r)?.is_none() => Some(r),
        _ => None,
    };
    s.upsert_folder(account_id, path, &imap::display_name(path, delimiter), delimiter, role)
}

pub(crate) async fn create(sh: &Shared, account_id: i64, parent_folder_id: Option<i64>, name: &str) -> Result<Folder> {
    let (account, (path, delimiter)) = sh.with_store(|s| {
        let account = s.get_account(account_id)?;
        Ok((account, new_folder_path(s, account_id, parent_folder_id, name)?))
    })?;
    let d = delimiter.as_deref();

    let what = format!("create the folder \"{}\"", name.trim());
    let _guard = sh.folder_lock.lock().await;
    on_server!(sh, &account, &what, |session| server_create(&mut session, &path))?;

    let id = sh.with_store(|s| s.transaction(|s| add_local(s, account_id, &path, d)))?;
    sh.emit(EngineEvent::FoldersChanged { account_id });
    sh.with_store(|s| s.get_folder(id))
}

/// Creates a folder locally and queues it for the server ([`Action::CreateFolder`]), for
/// callers with only the database (the MCP server). Same rules as [`create`]; the folder
/// stays while the action is queued, and is created on the server by the next replay.
pub(crate) fn queue_create(store: &Store, account_id: i64, parent_folder_id: Option<i64>, name: &str) -> Result<Folder> {
    store.transaction(|s| {
        let (path, delimiter) = new_folder_path(s, account_id, parent_folder_id, name)?;
        let id = add_local(s, account_id, &path, delimiter.as_deref())?;
        s.enqueue(&Action::CreateFolder { account_id, folder_path: path })?;
        s.get_folder(id)
    })
}

pub(crate) async fn rename(sh: &Shared, folder_id: i64, new_name: &str) -> Result<()> {
    let (folder, account, folders) = sh.with_store(|s| {
        let folder = s.get_folder(folder_id)?;
        let account = s.get_account(folder.account_id)?;
        let folders = s.list_folders(Some(account.id))?;
        Ok((folder, account, folders))
    })?;
    check_ordinary(&folder, "renamed")?;
    let delimiter = folder.delimiter.clone().filter(|d| !d.is_empty()).or_else(|| account_delimiter(&folders));
    let d = delimiter.as_deref();
    let name = validate_name(new_name, d)?;
    let old_path = folder.path.clone();
    let new_path = format!("{}{}", parent_prefix(&old_path, d), imap::encode_utf7(&name));
    if new_path == old_path {
        return Ok(());
    }
    if folders.iter().any(|f| f.path == new_path) {
        return Err(Error::Invalid(format!("A folder named \"{name}\" already exists there")));
    }
    if sh.with_store(|s| pending_in_tree(s, account.id, &old_path, d))? {
        return Err(Error::Invalid(format!(
            "Some changes to \"{}\" haven't reached the server yet; try again in a moment",
            folder.name
        )));
    }

    let what = format!("rename \"{}\"", folder.name);
    let _guard = sh.folder_lock.lock().await;
    let subtree: Vec<String> = folders.iter().filter(|f| in_tree(&f.path, &old_path, d)).map(|f| f.path.clone()).collect();
    on_server!(sh, &account, &what, |session| server_rename(&mut session, &old_path, &new_path, &subtree))?;

    sh.with_store(|s| s.rename_folder_tree(account.id, &old_path, &new_path, d, &name))?;
    sh.emit(EngineEvent::FoldersChanged { account_id: account.id });
    Ok(())
}

pub(crate) async fn delete(sh: &Shared, folder_id: i64) -> Result<()> {
    let (folder, account, folders) = sh.with_store(|s| {
        let folder = s.get_folder(folder_id)?;
        let account = s.get_account(folder.account_id)?;
        let folders = s.list_folders(Some(account.id))?;
        Ok((folder, account, folders))
    })?;
    check_ordinary(&folder, "deleted")?;
    let delimiter = folder.delimiter.clone().filter(|d| !d.is_empty()).or_else(|| account_delimiter(&folders));
    let d = delimiter.as_deref();
    let subfolders_error =
        || Error::Invalid(format!("\"{}\" has subfolders. Delete or move them first.", folder.name));
    if folders.iter().any(|f| is_below(&f.path, &folder.path, d)) {
        return Err(subfolders_error());
    }
    if sh.with_store(|s| pending_in_tree(s, account.id, &folder.path, d))? {
        return Err(Error::Invalid(format!(
            "Some changes to \"{}\" haven't reached the server yet; try again in a moment",
            folder.name
        )));
    }

    let what = format!("delete \"{}\"", folder.name);
    let _guard = sh.folder_lock.lock().await;
    let deleted = on_server!(sh, &account, &what, |session| server_delete(&mut session, &folder.path, d))?;
    if !deleted {
        return Err(subfolders_error());
    }

    // A background sync that listed the server just after the DELETE may have removed the
    // local folder already; that's the outcome we want, not an error.
    match sh.with_store(|s| s.delete_folder(folder.id)) {
        Ok(()) | Err(Error::NotFound(_)) => {}
        Err(e) => return Err(e),
    }
    sh.emit(EngineEvent::FoldersChanged { account_id: account.id });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(path: &str, delimiter: Option<&str>) -> Folder {
        Folder {
            id: 0,
            account_id: 1,
            path: path.into(),
            name: imap::display_name(path, delimiter),
            delimiter: delimiter.map(str::to_string),
            role: None,
            unread: 0,
            total: 0,
            aggregate: false,
            not_downloaded: false,
        }
    }

    #[test]
    fn folders_validate_name() {
        assert_eq!(validate_name("  Receipts ", Some(".")).unwrap(), "Receipts");
        assert_eq!(validate_name("Café", Some("/")).unwrap(), "Café");
        assert_eq!(validate_name("a.b", Some("/")).unwrap(), "a.b");
        assert!(matches!(validate_name("   ", Some(".")), Err(Error::Invalid(_))));
        assert!(matches!(validate_name("a.b", Some(".")), Err(Error::Invalid(m)) if m.contains("\".\"")));
        assert!(matches!(validate_name("a/b", Some("/")), Err(Error::Invalid(_))));
        assert!(matches!(validate_name("a\r\nb", None), Err(Error::Invalid(_))));
    }

    #[test]
    fn folders_tree_paths() {
        assert!(in_tree("A", "A", Some(".")));
        assert!(in_tree("A.B", "A", Some(".")));
        assert!(in_tree("A.B.C", "A", Some(".")));
        assert!(!in_tree("AB", "A", Some(".")));
        assert!(!in_tree("A.", "A", Some(".")));
        assert!(!is_below("A", "A", Some(".")));
        assert!(!is_below("A/B", "A", None));
        assert_eq!(parent_prefix("A.B.C", Some(".")), "A.B.");
        assert_eq!(parent_prefix("Top", Some(".")), "");
        assert_eq!(parent_prefix("Top.x", None), "");
    }

    #[test]
    fn folders_delimiter_and_top_level_prefix() {
        let flat = vec![f("INBOX", Some("/")), f("Sent", Some("/")), f("Work/2024", Some("/"))];
        assert_eq!(account_delimiter(&flat).as_deref(), Some("/"));
        assert_eq!(top_level_prefix(&flat, Some("/")), "");
        assert_eq!(account_delimiter(&[f("Other", Some(".")), f("INBOX", None)]).as_deref(), Some("."));
        assert_eq!(account_delimiter(&[f("INBOX", None)]), None);

        // Everything under INBOX: new top-level folders go there too.
        let nested = vec![f("INBOX", Some(".")), f("INBOX.Sent", Some(".")), f("INBOX.Trash", Some("."))];
        assert_eq!(top_level_prefix(&nested, Some(".")), "INBOX.");
        // Only INBOX so far: no evidence, top level.
        assert_eq!(top_level_prefix(&nested[..1], Some(".")), "");
        assert_eq!(top_level_prefix(&nested, None), "");

        // Non-ASCII near the start (byte 5 inside a character) mustn't panic.
        let odd = vec![f("INBOX", Some(".")), f("Entwürfe", Some(".")), f("Ça va", Some(".")), f("INBOü.x", Some("."))];
        assert_eq!(top_level_prefix(&odd, Some(".")), "");
        let under = vec![f("INBOX", Some(".")), f("INBOX.Entwürfe", Some(".")), f("INBOX.Ça", Some("."))];
        assert_eq!(top_level_prefix(&under, Some(".")), "INBOX.");
        assert_eq!(top_level_prefix(&[f("INBOX", Some(".")), f("INBOX.", Some("."))], Some(".")), "");
    }
}
