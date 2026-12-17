//! Shared types. This file is the contract between the engine, the Tauri commands,
//! the MCP server and the UI (`ui/src/lib/types.ts` mirrors it). Don't rename fields.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Security {
    /// Implicit TLS (IMAPS 993, SMTPS 465).
    Tls,
    StartTls,
    /// Plain text. Only for local test servers.
    None,
}

/// How an account signs in to its outgoing (SMTP) server. Accounts saved before this
/// existed have `SameAsIncoming`. OAuth2 accounts always use their token for both.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SmtpAuth {
    /// The incoming server's user name and password.
    #[default]
    SameAsIncoming,
    /// Its own user name ([`AccountInput::smtp_username`]) and password, kept in the
    /// keychain apart from the incoming one (`smtp:<scope>:<id>`).
    Separate,
    /// No sign-in at all (a relay that trusts the network).
    None,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Address {
    pub name: Option<String>,
    pub email: String,
}

/// What the user enters to add an account. The password is passed separately.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountInput {
    pub name: String,
    pub email: String,
    pub display_name: String,
    pub username: String,
    pub imap_host: String,
    pub imap_port: u16,
    pub imap_security: Security,
    pub smtp_host: String,
    pub smtp_port: u16,
    pub smtp_security: Security,
    /// How sending signs in. With `Separate` the password is passed separately too.
    #[serde(default)]
    pub smtp_auth: SmtpAuth,
    /// The outgoing server's user name; only used with [`SmtpAuth::Separate`].
    #[serde(default)]
    pub smtp_username: String,
    #[serde(default)]
    pub accept_invalid_certs: bool,
    pub color: Option<String>,
}

/// An account's outgoing server settings, changed on their own (Account Settings, or a
/// Thunderbird import repairing an account it added before). Nothing about the incoming
/// server or the mail changes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OutgoingInput {
    pub smtp_host: String,
    pub smtp_port: u16,
    pub smtp_security: Security,
    #[serde(default)]
    pub smtp_auth: SmtpAuth,
    #[serde(default)]
    pub smtp_username: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Account {
    pub id: i64,
    pub name: String,
    pub email: String,
    pub display_name: String,
    pub username: String,
    pub imap_host: String,
    pub imap_port: u16,
    pub imap_security: Security,
    pub smtp_host: String,
    pub smtp_port: u16,
    pub smtp_security: Security,
    /// How sending signs in (see [`SmtpAuth`]). The outgoing password, if any, is only in
    /// the keychain.
    #[serde(default)]
    pub smtp_auth: SmtpAuth,
    #[serde(default)]
    pub smtp_username: String,
    pub accept_invalid_certs: bool,
    pub color: Option<String>,
    /// Display order in the folder pane.
    pub sort_order: i64,
    /// How the account signs in to its servers. Accounts saved before OAuth2 existed (and
    /// every account added with a password) have `Password`.
    #[serde(default)]
    pub auth: AuthMethod,
}

/// A provider OtherLook can sign in with (OAuth2), for mail servers that no longer take
/// passwords from mail apps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum OAuthProvider {
    /// Microsoft 365 / Exchange Online, Outlook.com.
    Microsoft,
    Google,
}

/// How an account signs in. The secret (password, or the OAuth2 refresh token) lives only
/// in the OS keychain; access tokens only in memory.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", rename_all_fields = "camelCase", tag = "kind")]
pub enum AuthMethod {
    /// The password in the keychain (LOGIN for IMAP, PLAIN/LOGIN for SMTP).
    #[default]
    Password,
    /// XOAUTH2 with an access token from the provider, refreshed with the refresh token kept
    /// in the keychain in place of a password.
    #[serde(rename = "oauth2")]
    OAuth2 {
        provider: OAuthProvider,
        /// The app registration the refresh token belongs to.
        client_id: String,
        /// Microsoft tenant (directory id or domain); `None` means "common".
        tenant: Option<String>,
        scopes: Vec<String>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum FolderRole {
    Inbox,
    Sent,
    Drafts,
    Trash,
    Junk,
    Archive,
    /// Where snoozed mail waits ("Snoozed", or "INBOX.Snoozed" where every folder is under
    /// INBOX), so other clients see it out of the Inbox too.
    Snoozed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Folder {
    pub id: i64,
    pub account_id: i64,
    /// Full IMAP path, e.g. "INBOX/Receipts".
    pub path: String,
    /// Last path segment, decoded for display.
    pub name: String,
    pub delimiter: Option<String>,
    pub role: Option<FolderRole>,
    pub unread: u32,
    pub total: u32,
    /// Holds copies of mail kept in the other folders: SPECIAL-USE `\All` or `\Flagged`
    /// (Gmail's All Mail and Starred), or the Gmail name where the server has no SPECIAL-USE.
    #[serde(default)]
    pub aggregate: bool,
    /// Its messages aren't downloaded: an aggregate folder by default (it would duplicate
    /// every other folder), or a folder the user stopped downloading.
    #[serde(default)]
    pub not_downloaded: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FolderSyncState {
    pub uidvalidity: Option<u32>,
    pub uidnext: Option<u32>,
    /// Unix seconds of the last completed sync.
    pub last_sync: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MessageSummary {
    pub id: i64,
    pub account_id: i64,
    pub folder_id: i64,
    pub subject: String,
    pub from_name: String,
    pub from_email: String,
    /// Display string of the To recipients ("Alice, bob@x.example").
    pub to_display: String,
    /// Unix seconds.
    pub date: i64,
    pub snippet: String,
    pub is_read: bool,
    pub is_flagged: bool,
    /// Replied to (IMAP `\Answered`): set here when a reply is sent, or by another client.
    #[serde(default)]
    pub is_answered: bool,
    pub is_draft: bool,
    pub has_attachments: bool,
    pub size: u32,
    pub thread_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AttachmentInfo {
    /// Index within the message's attachment list (stable for a given raw message).
    pub index: u32,
    pub filename: String,
    pub mime_type: String,
    pub size: u32,
    /// Content-ID for inline parts, without angle brackets.
    pub content_id: Option<String>,
    pub inline: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MessageDetail {
    pub summary: MessageSummary,
    pub from: Address,
    pub to: Vec<Address>,
    pub cc: Vec<Address>,
    pub reply_to: Vec<Address>,
    pub message_id: Option<String>,
    pub in_reply_to: Option<String>,
    pub references: Vec<String>,
    pub body_text: String,
    /// Sanitised HTML; remote images carry `data-remote-src` instead of `src`.
    pub body_html: Option<String>,
    pub has_remote_images: bool,
    pub attachments: Vec<AttachmentInfo>,
    /// The whole message is stored. False for a large message synced without its
    /// attachments ([`crate::partial`]): they're fetched from the server when opened.
    #[serde(default = "yes")]
    pub downloaded: bool,
    /// Its text was cut short when it was synced; `Engine::download_message` fetches the rest.
    #[serde(default)]
    pub truncated: bool,
    /// When the user replied to it (Unix seconds), if it's marked answered and that's known.
    #[serde(default)]
    pub replied_at: Option<i64>,
}

fn yes() -> bool {
    true
}

/// Result of parsing a raw RFC 822 message.
#[derive(Debug, Clone, Default)]
pub struct ParsedMessage {
    pub subject: String,
    pub from: Option<Address>,
    pub to: Vec<Address>,
    pub cc: Vec<Address>,
    pub reply_to: Vec<Address>,
    /// Unix seconds, 0 if missing.
    pub date: i64,
    pub message_id: Option<String>,
    pub in_reply_to: Option<String>,
    pub references: Vec<String>,
    pub body_text: String,
    pub body_html: Option<String>,
    pub has_remote_images: bool,
    pub attachments: Vec<AttachmentInfo>,
    pub snippet: String,
    pub thread_id: String,
}

/// A message as stored by sync.
#[derive(Debug, Clone)]
pub struct NewMessage {
    pub account_id: i64,
    pub folder_id: i64,
    pub uid: Option<u32>,
    pub is_read: bool,
    pub is_flagged: bool,
    pub is_draft: bool,
    pub is_answered: bool,
    pub size: u32,
    /// INTERNALDATE, used when the Date header is missing.
    pub internal_date: i64,
    pub parsed: ParsedMessage,
    pub raw: Vec<u8>,
}

/// The system flags sync keeps in step with the server for a message already stored.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ServerFlags {
    pub read: bool,
    pub flagged: bool,
    pub answered: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SortOrder {
    DateDesc,
    DateAsc,
    /// By sender name/email, then date desc. Used for "Arrange by From".
    Sender,
    SizeDesc,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListQuery {
    /// Required unless `unified_inbox` is true.
    pub folder_id: Option<i64>,
    #[serde(default)]
    pub unified_inbox: bool,
    pub sort: SortOrder,
    #[serde(default)]
    pub unread_only: bool,
    #[serde(default)]
    pub flagged_only: bool,
    #[serde(default)]
    pub offset: u32,
    pub limit: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchQuery {
    /// Free text, matched against subject, sender, recipients and body (prefix match on words).
    pub text: String,
    pub account_id: Option<i64>,
    pub folder_id: Option<i64>,
    /// Substring of sender email or name.
    pub from: Option<String>,
    /// Unix seconds, inclusive.
    pub since: Option<i64>,
    pub until: Option<i64>,
    pub limit: u32,
}

/// Mail being composed (draft) or sent.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Draft {
    pub account_id: i64,
    pub to: Vec<Address>,
    #[serde(default)]
    pub cc: Vec<Address>,
    #[serde(default)]
    pub bcc: Vec<Address>,
    pub subject: String,
    pub body_html: String,
    pub body_text: String,
    pub in_reply_to: Option<String>,
    #[serde(default)]
    pub references: Vec<String>,
    /// Absolute paths of files to attach.
    #[serde(default)]
    pub attachments: Vec<String>,
    /// Attachments carried over from another message (forward), as (message id, attachment index).
    #[serde(default)]
    pub forwarded_attachments: Vec<(i64, u32)>,
    /// Local id of the draft message this was opened from; deleted after send.
    pub draft_message_id: Option<i64>,
}

/// How to find a message on the server when replaying an action.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActionTarget {
    pub uid: Option<u32>,
    pub message_id: Option<String>,
    /// The folder's UIDVALIDITY when `uid` was recorded: under any other the uid may belong
    /// to a different message. Absent in actions queued by older versions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uidvalidity: Option<u32>,
    /// RFC822.SIZE of the local copy: tells apart server messages sharing a Message-ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u32>,
}

/// Where the original of a message being copied to another account is (see
/// [`Action::AppendCopy`]).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CopySource {
    pub account_id: i64,
    pub folder_path: String,
    pub target: ActionTarget,
}

/// A change queued for replay to the IMAP server. Payload is self-contained:
/// it records the server-side location at the time the change was made locally.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", rename_all_fields = "camelCase", tag = "type")]
pub enum Action {
    SetFlags {
        account_id: i64,
        folder_path: String,
        targets: Vec<ActionTarget>,
        read: Option<bool>,
        flagged: Option<bool>,
        /// `\Answered`. Absent in actions queued by older versions.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        answered: Option<bool>,
    },
    Move {
        account_id: i64,
        folder_path: String,
        targets: Vec<ActionTarget>,
        to_path: String,
    },
    Expunge {
        account_id: i64,
        folder_path: String,
        targets: Vec<ActionTarget>,
    },
    AppendDraft {
        account_id: i64,
        folder_path: String,
        /// Raw RFC 822, base64 so the JSON stays printable.
        raw_base64: String,
    },
    /// Uploads a copy of a message to a folder of `account_id`: the first half of a move to
    /// another account. The source is queued beside it (`Store::action_blob`). Once the
    /// server has the copy, the original (`source`) is queued for deletion in its own
    /// account; if the upload gives up, the original stays where it was.
    AppendCopy {
        account_id: i64,
        folder_path: String,
        read: bool,
        flagged: bool,
        answered: bool,
        source: CopySource,
    },
    /// Sets or clears an IMAP keyword (e.g. `$Snoozed`). Skipped quietly where the server
    /// doesn't keep keywords.
    SetKeyword {
        account_id: i64,
        folder_path: String,
        targets: Vec<ActionTarget>,
        keyword: String,
        on: bool,
    },
    /// Creates (and subscribes to) a folder made locally by something with no connection of
    /// its own (the MCP server). Nothing happens if the server has it already.
    CreateFolder {
        account_id: i64,
        folder_path: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Signature {
    pub id: Option<i64>,
    pub name: String,
    pub body_html: String,
    /// None = available to all accounts.
    pub account_id: Option<i64>,
    /// Inserted automatically into new mail for this account.
    pub default_new: bool,
    /// Inserted automatically into replies and forwards.
    pub default_reply: bool,
    /// The id shared by every device that syncs settings; made when the row is inserted.
    #[serde(default)]
    pub sync_id: Option<String>,
    /// The Design tab's settings it was made from (JSON the UI owns); None for a custom one.
    #[serde(default)]
    pub design_json: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Template {
    pub id: Option<i64>,
    pub name: String,
    pub subject: String,
    pub body_html: String,
    /// The id shared by every device that syncs settings; made when the row is inserted.
    #[serde(default)]
    pub sync_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RuleAction {
    Delete,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Rule {
    pub id: Option<i64>,
    pub account_id: i64,
    /// Lower-cased sender email this rule matches.
    pub from_email: String,
    pub action: RuleAction,
    /// The id shared by every device that syncs settings; made when the row is inserted.
    #[serde(default)]
    pub sync_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", rename_all_fields = "camelCase", tag = "state")]
pub enum SyncState {
    Idle { last_sync: Option<i64> },
    Syncing { folder: String, done: u32, total: u32 },
    Offline { message: String },
    Error { message: String },
}

/// Events from the engine to the UI (Tauri event "engine-event").
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", rename_all_fields = "camelCase", tag = "type")]
pub enum EngineEvent {
    FoldersChanged { account_id: i64 },
    MessagesChanged { folder_ids: Vec<i64> },
    SyncStatus { account_id: i64, status: SyncState },
    /// Unread mail arrived in an account's INBOX; `latest_id` is the local id of the newest
    /// message (what tapping a notification opens).
    NewMail { account_id: i64, count: u32, latest_subject: String, latest_from: String, latest_id: i64 },
    ActionFailed { account_id: i64, message: String },
    /// Scheduled messages (the Outbox) were added, sent, changed or removed.
    OutboxChanged,
    /// Something the user should know that isn't a failure (e.g. "Sent late: ...").
    Notice { account_id: i64, message: String },
    /// How the last settings-sync pass went.
    SettingsSync { status: SettingsSyncStatus },
}

/// How the last settings-sync pass went. Sync is an extra: none of these stop anything else.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", rename_all_fields = "camelCase", tag = "state")]
pub enum SettingsSyncStatus {
    /// Sync is off, or this device isn't signed in to a sync space.
    Off,
    /// Everything was pulled and pushed. `at` is Unix milliseconds.
    Synced { at: i64 },
    /// Pulled, but the space is paused or its licence lapsed, so local changes wait.
    ReadOnly { at: i64 },
    /// Otherworld Web Services couldn't be reached; changes wait for the next pass.
    Offline { message: String },
    /// The server ended this device's session (signed out from another device, or after a
    /// passphrase change elsewhere): sign in again. Nothing local was lost.
    SignInAgain,
    /// Anything else (a server error, or too much data to sync).
    Error { message: String },
}

/// Context handed to a new composer window.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", rename_all_fields = "camelCase", tag = "kind")]
pub enum ComposeContext {
    New { account_id: Option<i64>, to: Vec<Address> },
    /// A new message with Bcc too (People's "Email group").
    NewWithBcc { account_id: Option<i64>, to: Vec<Address>, bcc: Vec<Address> },
    Reply { message_id: i64, all: bool },
    Forward { message_id: i64 },
    EditDraft { message_id: i64 },
}

/// What a composer window receives: the context resolved into a prefilled draft.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ComposeInit {
    pub draft: Draft,
    /// Accounts the user can send from.
    pub accounts: Vec<Account>,
    /// True when replying or forwarding (signature choice uses `default_reply`).
    pub is_reply: bool,
}

// ------------------------------------------------------------ snooze and send later

/// A snoozed message (`woken_at` unset), or one that came back to the Inbox from snooze
/// lately (`woken_at` set; shown as "Snoozed" for a while).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Snooze {
    /// Local id of the message.
    pub message_id: i64,
    pub account_id: i64,
    /// Unix seconds it comes back to the Inbox.
    pub wake_at: i64,
    /// Unix seconds it came back, if it has.
    pub woken_at: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum OutboxStatus {
    /// Waiting for its time (or for a retry after a failure).
    Scheduled,
    /// Being sent now.
    Sending,
    /// Gave up after failures; stays until the user sends it now, edits or cancels it.
    Failed,
    /// May or may not have gone (the server never confirmed it, or OtherLook closed while
    /// sending it and it isn't in Sent). Never retried by itself.
    Unconfirmed,
    /// Found more than six hours past its time (OtherLook was closed, or the computer
    /// asleep), so it wasn't sent: it waits for the user to send it now, edit it or drop it.
    HeldOverdue,
}

/// A message scheduled with Send Later, as the Outbox lists it.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OutboxItem {
    pub id: i64,
    pub account_id: i64,
    pub subject: String,
    /// Display string of the To (and Cc) recipients.
    pub to_display: String,
    /// Unix seconds.
    pub send_at: i64,
    pub created_at: i64,
    pub status: OutboxStatus,
    pub attempts: u32,
    pub last_error: Option<String>,
    /// Unix seconds of the next try after a failure.
    pub next_attempt: Option<i64>,
}
