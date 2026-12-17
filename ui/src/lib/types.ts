// Mirror of crates/engine/src/model.rs. Keep in step with it; don't rename fields.

export type Security = "tls" | "startTls" | "none";

export interface Address {
  name: string | null;
  email: string;
}

export interface AccountInput {
  name: string;
  email: string;
  displayName: string;
  username: string;
  imapHost: string;
  imapPort: number;
  imapSecurity: Security;
  smtpHost: string;
  smtpPort: number;
  smtpSecurity: Security;
  /** How sending signs in; absent means "sameAsIncoming". */
  smtpAuth?: SmtpAuth;
  /** The outgoing server's user name, for "separate". Its password is passed on its own. */
  smtpUsername?: string;
  acceptInvalidCerts: boolean;
  color: string | null;
}

/**
 * How an account signs in to its outgoing (SMTP) server: with the incoming login (what every
 * account had before), its own user name and password, or not at all. OAuth accounts always
 * use their sign-in.
 */
export type SmtpAuth = "sameAsIncoming" | "separate" | "none";

/** An account's outgoing server settings, changed on their own. */
export interface OutgoingInput {
  smtpHost: string;
  smtpPort: number;
  smtpSecurity: Security;
  smtpAuth: SmtpAuth;
  smtpUsername: string;
}

export interface Account extends AccountInput {
  id: number;
  sortOrder: number;
  /** How the account signs in. Absent from older backends: treat as a password. */
  auth?: AuthMethod;
}

export type FolderRole = "inbox" | "sent" | "drafts" | "trash" | "junk" | "archive" | "snoozed";

export interface Folder {
  id: number;
  accountId: number;
  path: string;
  name: string;
  delimiter: string | null;
  role: FolderRole | null;
  unread: number;
  total: number;
  /** Holds copies of the other folders' mail (Gmail's All Mail or Starred). */
  aggregate?: boolean;
  /** Its messages aren't downloaded (an aggregate folder, unless the user turned it on). */
  notDownloaded?: boolean;
}

export interface MessageSummary {
  id: number;
  accountId: number;
  folderId: number;
  subject: string;
  fromName: string;
  fromEmail: string;
  toDisplay: string;
  /** Unix seconds. */
  date: number;
  snippet: string;
  isRead: boolean;
  isFlagged: boolean;
  /** Replied to (IMAP \Answered), here or in another mail app. */
  isAnswered: boolean;
  isDraft: boolean;
  hasAttachments: boolean;
  size: number;
  threadId: string;
}

export interface AttachmentInfo {
  index: number;
  filename: string;
  mimeType: string;
  size: number;
  contentId: string | null;
  inline: boolean;
}

export interface MessageDetail {
  summary: MessageSummary;
  from: Address;
  to: Address[];
  cc: Address[];
  replyTo: Address[];
  messageId: string | null;
  inReplyTo: string | null;
  references: string[];
  bodyText: string;
  /** Sanitised; remote images carry data-remote-src instead of src. */
  bodyHtml: string | null;
  hasRemoteImages: boolean;
  attachments: AttachmentInfo[];
  /** The whole message is stored. False for a large message synced without its
   *  attachments: they're fetched (needing a connection) when opened or saved. */
  downloaded?: boolean;
  /** Its text was cut short at sync; downloadMessage fetches the rest. */
  truncated?: boolean;
  /** When the user replied to it (Unix seconds), if it's marked replied and that's known. */
  repliedAt?: number | null;
}

export type SortOrder = "dateDesc" | "dateAsc" | "sender" | "sizeDesc";

export interface ListQuery {
  folderId: number | null;
  unifiedInbox: boolean;
  sort: SortOrder;
  unreadOnly: boolean;
  flaggedOnly: boolean;
  offset: number;
  limit: number;
}

export interface SearchQuery {
  text: string;
  accountId: number | null;
  folderId: number | null;
  from: string | null;
  since: number | null;
  until: number | null;
  limit: number;
}

export interface Draft {
  accountId: number;
  to: Address[];
  cc: Address[];
  bcc: Address[];
  subject: string;
  bodyHtml: string;
  bodyText: string;
  inReplyTo: string | null;
  references: string[];
  /** Absolute file paths. */
  attachments: string[];
  /** [message id, attachment index] carried over when forwarding. */
  forwardedAttachments: [number, number][];
  draftMessageId: number | null;
}

export interface Signature {
  id: number | null;
  name: string;
  bodyHtml: string;
  accountId: number | null;
  defaultNew: boolean;
  defaultReply: boolean;
  /** The Design tab's settings (see lib/signatureDesign.ts); null for a custom signature. */
  designJson: string | null;
}

export interface Template {
  id: number | null;
  name: string;
  subject: string;
  bodyHtml: string;
}

/** "Delete all from sender, also future mail" makes one of these. */
export interface Rule {
  id: number | null;
  accountId: number;
  /** Lower-cased sender address the rule matches. */
  fromEmail: string;
  action: "delete";
}

export type SyncState =
  | { state: "idle"; lastSync: number | null }
  | { state: "syncing"; folder: string; done: number; total: number }
  | { state: "offline"; message: string }
  | { state: "error"; message: string };
/** Where settings sync stands (command `sync_status`, and in the `settings-sync` event). */
export interface SyncStatusView {
  enabled: boolean;
  /** This computer has a space key (it signed in once, even if the session has ended). */
  signedIn: boolean;
  /** The server ended this computer's session: ask for the passphrase again. */
  needsSignIn: boolean;
  email: string | null;
  deviceLabel: string | null;
  /** The space as the last pass saw it; null until a pass has reached the server. */
  state: "active" | "paused" | "lapsed" | null;
  deleteAt: string | null;
  /** Unix ms of the last pass that reached the server. */
  lastRun: number | null;
  lastError: string | null;
  licence: { linked: boolean; keyHint: string | null } | null;
  bytesUsed: number;
  limits: { maxBytes: number; maxBlobBytes: number; maxItemsPerApp: number; maxSessions: number } | null;
  status: SettingsSyncStatus;
}

/** What one settings-sync pass did (`sync_settings_now`, and in the `settings-sync` event). */
export interface SyncReport {
  pulled: number;
  pushed: number;
  conflicts: number;
  removedAccounts: string[];
  keptAccounts: string[];
  /** Local ids of OAuth2 mail accounts the pass added: they need signing in here. */
  needsSignIn: number[];
  status: SettingsSyncStatus;
}

/** What making a sync space hands back (`sync_create`). */
export interface SyncCreated {
  /** The recovery key, shown once. */
  recoveryText: string;
  /** The space was made but this computer couldn't keep its sign-in: why. The user saves the
   *  recovery key, then signs in. */
  signInError: string | null;
}

/** Payload of the `settings-sync` Tauri event, sent to all windows after every pass. */
export interface SyncEvent {
  status: SyncStatusView;
  report: SyncReport | null;
}

export interface SyncDevice {
  id: string;
  deviceLabel: string;
  createdAt: string;
  lastSeenAt: string;
  current: boolean;
}

export interface SyncAccount {
  kind: "mail" | "dav";
  id: number;
  synced: boolean;
}

export interface SyncExclusion {
  itemId: string;
  label: string;
}

/** For `remove_account` / `remove_dav_account` when the account is synced. */
export type RemoveScope = "thisComputer" | "everywhere";

export type EngineEvent =
  | { type: "foldersChanged"; accountId: number }
  | { type: "messagesChanged"; folderIds: number[] }
  | { type: "syncStatus"; accountId: number; status: SyncState }
  | { type: "newMail"; accountId: number; count: number; latestSubject: string; latestFrom: string; latestId: number }
  | { type: "actionFailed"; accountId: number; message: string }
  | { type: "outboxChanged" }
  | { type: "notice"; accountId: number; message: string }
  | { type: "settingsSync"; status: SettingsSyncStatus };

/** How the last settings-sync pass went (engine `SettingsSyncStatus`); `at` is Unix ms. */
export type SettingsSyncStatus =
  | { state: "off" }
  | { state: "synced"; at: number }
  | { state: "readOnly"; at: number }
  | { state: "offline"; message: string }
  | { state: "signInAgain" }
  | { state: "error"; message: string };

export type ComposeContext =
  | { kind: "new"; accountId: number | null; to: Address[] }
  /** A new message with Bcc too (People's "Email group", d1032). */
  | { kind: "newWithBcc"; accountId: number | null; to: Address[]; bcc: Address[] }
  | { kind: "reply"; messageId: number; all: boolean }
  | { kind: "forward"; messageId: number }
  | { kind: "editDraft"; messageId: number };

/** What the composer window receives: the context resolved into a prefilled draft. */
export interface ComposeInit {
  draft: Draft;
  /** Accounts the user can send from. */
  accounts: Account[];
  /** True when replying or forwarding (signature choice uses defaultReply). */
  isReply: boolean;
}

/** Widens a bulk query (senderCounts, folderMessageIds) beyond one folder, or narrows it. */
export interface BulkScope {
  /** Every account's Inbox (pass folderId null). */
  unifiedInbox?: boolean;
  unreadOnly?: boolean;
  flaggedOnly?: boolean;
}

/** One sender's messages in a folder (sender_counts). */
export interface SenderCount {
  /** Lower case. */
  email: string;
  name: string;
  count: number;
  unread: number;
}

// ---- Snooze and Send Later -------------------------------------------------------------

/** A snoozed message (wokenAt null), or one lately back in the Inbox from snooze. */
export interface Snooze {
  /** Local id of the message. */
  messageId: number;
  accountId: number;
  /** Unix seconds it comes back. */
  wakeAt: number;
  /** Unix seconds it came back, if it has. */
  wokenAt: number | null;
}

/** "heldOverdue": found more than six hours past its time (OtherLook was closed, or the
 *  computer asleep), so it wasn't sent; it waits for Send Now, Edit or Don't Send. */
export type OutboxStatus = "scheduled" | "sending" | "failed" | "unconfirmed" | "heldOverdue";

/** A message scheduled with Send Later, as the Outbox lists it. */
export interface OutboxItem {
  id: number;
  accountId: number;
  subject: string;
  /** Display string of the To and Cc recipients. */
  toDisplay: string;
  /** Unix seconds. */
  sendAt: number;
  createdAt: number;
  status: OutboxStatus;
  attempts: number;
  lastError: string | null;
  /** Unix seconds of the next try after a failure. */
  nextAttempt: number | null;
}
// ------------------------------------------------------------ OAuth2 sign-in

/** A provider OtherLook can sign in with (Microsoft 365 / Outlook.com, Google). */
export type OAuthProvider = "microsoft" | "google";

// Importing from Thunderbird (desktop only); mirrors the engine's serde output.
export interface TbProfile {
  name: string;
  path: string;
  isDefault: boolean;
}
export type TbStatus = "ready" | "needsPassword" | "needsSignInApp" | "alreadyAdded" | "unsupported";
export interface TbAccount {
  /** Thunderbird's own id for the account; passed back to import it. */
  key: string;
  input: AccountInput;
  oauth: OAuthProvider | null;
  status: TbStatus;
  /** Why it can't be ticked, or what to do first. */
  note: string | null;
  /** The outgoing server signs in on its own and Thunderbird has no password saved for it. */
  smtpPasswordMissing: boolean;
  /** For "alreadyAdded": the OtherLook account with this address. */
  existingAccountId: number | null;
  /** For "alreadyAdded": Thunderbird's outgoing server settings differ and can be brought across. */
  outgoingDiffers: boolean;
  hasSignature: boolean;
}
export interface TbScan {
  /** The profile folder that was read. */
  profile: string;
  /** Protected by a primary password that hasn't been given (or was wrong, or has to wait). */
  locked: boolean;
  wrongPassword: boolean;
  /** A primary password was given but not tried, because a wrong one was tried too recently: the seconds to wait. */
  waitSecs: number | null;
  accounts: TbAccount[];
  notes: string[];
}

/** How an account signs in. The secret (password or refresh token) is only in the keychain. */
export type AuthMethod =
  | { kind: "password" }
  | { kind: "oauth2"; provider: OAuthProvider; clientId: string; tenant: string | null; scopes: string[] };

/** OtherLook Plus on this computer (plus_status). */
export type PlusStatus = "none" | "active" | "paused" | "ended" | "notEntitled" | "invalid";
export interface PlusView {
  status: PlusStatus;
  /** Last 4 characters of the key. */
  keyHint: string | null;
  /** When "active" next needs confirming (RFC 3339). */
  validUntil: string | null;
  checkedAt: string | null;
  /** Plus features are unlocked now. */
  isPlus: boolean;
  freeMailAccounts: number;
  checkoutMonthly: string;
  checkoutYearly: string;
}
