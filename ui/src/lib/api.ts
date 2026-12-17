// Typed wrappers for every Tauri command. Outside Tauri (plain browser) calls go to
// the mock backend so the UI can be developed and screenshotted without the engine.
// Command names are snake_case on the Rust side; arguments are camelCase here.

import type {
  Account, AccountInput, Address, ComposeContext, ComposeInit, Draft, EngineEvent, Folder,
  ListQuery, MessageDetail, MessageSummary, Rule, SearchQuery, SenderCount, Signature, Template,
  OutboxItem, Snooze, OAuthProvider, OutgoingInput, RemoveScope, SyncAccount, SyncCreated, SyncDevice, SyncEvent,
  SyncExclusion, SyncReport, SyncStatusView, PlusView,
} from "./types";
import type { BulkScope, TbProfile, TbScan } from "./types";

export const inTauri = typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;

async function call<T>(cmd: string, args: Record<string, unknown> = {}): Promise<T> {
  if (inTauri) {
    const { invoke } = await import("@tauri-apps/api/core");
    return invoke<T>(cmd, args);
  }
  const { mockInvoke } = await import("./mock");
  return mockInvoke<T>(cmd, args);
}

// Accounts
export const listAccounts = () => call<Account[]>("list_accounts");
/** `smtpPassword`: the outgoing server's own password, when it signs in separately. */
export const testAccount = (input: AccountInput, password: string, smtpPassword?: string | null) =>
  call<void>("test_account", { input, password, smtpPassword: smtpPassword || null });
export const addAccount = (input: AccountInput, password: string, smtpPassword?: string | null) =>
  call<Account>("add_account", { input, password, smtpPassword: smtpPassword || null });
/**
 * Changes only the account's outgoing server and how it signs in, once a test of the new settings
 * passes. No `smtpPassword` keeps the saved outgoing password.
 */
export const updateOutgoing = (id: number, outgoing: OutgoingInput, smtpPassword?: string | null) =>
  call<Account>("update_outgoing", { id, outgoing, smtpPassword: smtpPassword || null });
export const reorderAccounts = (ids: number[]) => call<void>("reorder_accounts", { ids });
/** `scope` only matters when the account is synced: "everywhere" also removes it from the
 *  user's other computers; the default is this computer only. */
export const removeAccount = (id: number, scope?: RemoveScope) => call<void>("remove_account", { id, scope });

// OAuth2 sign-in (Microsoft 365, Gmail). Settings keys of the sign-in apps:
// oauth.microsoft.clientId, oauth.microsoft.tenant, oauth.google.clientId, oauth.google.clientSecret.
/** The provider the address most likely belongs to (domain, then MX/autodiscover), or null. */
export const detectOAuthProvider = (email: string) => call<OAuthProvider | null>("detect_oauth_provider", { email });
/** Opens the provider's sign-in page in the browser and adds the account once it comes back
 *  (up to 5 minutes). Rejects with a sentence: no sign-in app set up, declined, timed out... */
export const addOAuthAccount = (input: AccountInput, provider: OAuthProvider) =>
  call<Account>("add_oauth_account", { input, provider });
/** Signs an OAuth2 account in again (its sign-in expired or was withdrawn). */
export const reauthorizeAccount = (id: number) => call<void>("reauthorize_account", { id });
/** Stops a sign-in waiting for the browser (it rejects with "Sign-in cancelled."). */
export const cancelSignIn = () => call<void>("cancel_sign_in");

// Import from Thunderbird (desktop only; on Android these reject).
/** The Thunderbird profiles found on this machine, defaults first. */
export const findThunderbirdProfiles = () => call<TbProfile[]>("find_thunderbird_profiles");
/** Folder picker for a profile; null when cancelled, rejects if the folder has no prefs.js. */
export const pickThunderbirdProfile = () => call<TbProfile | null>("pick_thunderbird_profile");
/** Reads the profile's accounts; `locked` until the primary password is given if it has one. */
export const scanThunderbird = (path: string, primaryPassword?: string | null) =>
  call<TbScan>("scan_thunderbird", { path, primaryPassword: primaryPassword ?? null });
/** Adds one Thunderbird account (and its signature) once its connection test passes; `password`
 *  overrides the saved one. */
export const importThunderbirdAccount = (
  path: string,
  primaryPassword: string | null,
  key: string,
  password?: string | null,
  smtpPassword?: string | null,
) =>
  call<Account>("import_thunderbird_account", {
    path,
    primaryPassword,
    key,
    password: password ?? null,
    smtpPassword: smtpPassword || null,
  });
/**
 * For a Thunderbird account already in OtherLook: brings only its outgoing server settings across
 * (with Thunderbird's saved outgoing password, or `smtpPassword`), once a test of them passes.
 */
export const repairThunderbirdOutgoing = (path: string, primaryPassword: string | null, key: string, smtpPassword?: string | null) =>
  call<Account>("repair_thunderbird_outgoing", { path, primaryPassword, key, smtpPassword: smtpPassword || null });
/** Brings one account's Thunderbird signature across into an existing account. */
export const importThunderbirdSignature = (path: string, key: string, accountId: number) =>
  call<void>("import_thunderbird_signature", { path, key, accountId });

// Folders and messages
export const listFolders = () => call<Folder[]>("list_folders");
export const listMessages = (query: ListQuery) => call<MessageSummary[]>("list_messages", { query });
export const getMessage = (id: number) => call<MessageDetail>("get_message", { id });
export const getThread = (id: number) => call<MessageSummary[]>("get_thread", { id });
export const search = (query: SearchQuery) => call<MessageSummary[]>("search", { query });

// Whole-list answers for bulk actions (the list only loads a page at a time). `scope`
// widens them from one folder to All Inboxes (folderId null, unifiedInbox) and narrows them
// to the unread or flagged messages, matching the list being shown.
/** Every sender in a folder with their message and unread counts; email is lower case. */
export const senderCounts = (folderId: number | null, scope: BulkScope = {}) =>
  call<SenderCount[]>("sender_counts", { folderId, ...scope });
/** Ids of every message in the folder (newest first), or only those from fromEmail. */
export const folderMessageIds = (folderId: number | null, fromEmail: string | null = null, scope: BulkScope = {}) =>
  call<number[]>("folder_message_ids", { folderId, fromEmail, ...scope });

// Folder management. These need the server (not local-first) and reject with a sentence
// the user can act on: offline, a bad or duplicate name, INBOX or a special folder, or a
// folder that still has subfolders.
/** parentFolderId null makes a top-level folder. */
export const createFolder = (accountId: number, parentFolderId: number | null, name: string) =>
  call<Folder>("create_folder", { accountId, parentFolderId, name });
export const renameFolder = (folderId: number, name: string) => call<void>("rename_folder", { folderId, name });
/** Permanent: the folder and every message in it are deleted on the server. */
export const deleteFolder = (folderId: number) => call<void>("delete_folder", { folderId });

// Local-first actions (applied at once, synced in the background)
export const markRead = (ids: number[], read: boolean) => call<void>("mark_read", { ids, read });
export const setFlagged = (ids: number[], flagged: boolean) => call<void>("set_flagged", { ids, flagged });
export const moveMessages = (ids: number[], folderId: number) => call<void>("move_messages", { ids, folderId });
export const deleteMessages = (ids: number[]) => call<void>("delete_messages", { ids });
export const archiveMessages = (ids: number[]) => call<void>("archive_messages", { ids });
/** Returns how many messages were deleted. */
export const deleteFromSender = (folderId: number, email: string, alsoFuture: boolean) =>
  call<number>("delete_from_sender", { folderId, email, alsoFuture });
export const markFolderRead = (folderId: number) => call<void>("mark_folder_read", { folderId });

// Sync
export const syncNow = (accountId: number | null) => call<void>("sync_now", { accountId });

// Compose
export const openComposer = (context: ComposeContext) => call<void>("open_composer", { context });
/** Called by a composer window with the key from its URL hash. */
export const composeInit = (key: string) => call<ComposeInit>("compose_init", { key });
export const sendMessage = (draft: Draft) => call<void>("send_message", { draft });
/** Saves (or replaces, when draft.draftMessageId is set) the local draft. Resolves to the
 *  new local draft message id when the backend returns one, so the next save replaces it. */
export const saveDraft = (draft: Draft) => call<number | null | void>("save_draft", { draft });
export const suggestAddresses = (prefix: string) => call<Address[]>("suggest_addresses", { prefix });

// Message windows (desktop)
/** Opens a message in a window of its own, or brings the one already open to the front. */
export const openMessageWindow = (id: number) => call<void>("open_message_window", { id });
/** Brings the main window to the front (a message window handing it something to show). */
export const showMainWindow = () => call<void>("show_main_window");

// Attachments
export const openAttachment = (messageId: number, index: number) =>
  call<void>("open_attachment", { messageId, index });
/** Shows a save dialog; returns the saved path (on Android the saved document's name) or
 *  null if cancelled. */
export const saveAttachment = (messageId: number, index: number) =>
  call<string | null>("save_attachment", { messageId, index });
/** A file chosen with pickFiles: `path` is what to attach (an absolute path, or on Android
 *  the document's content URI) and `name` what to show. */
export interface PickedFile {
  path: string;
  name: string;
}
/** Shows an open-file dialog (Android: the system document picker); returns what was chosen. */
export const pickFiles = () => call<PickedFile[]>("pick_files");
/** A picture chosen with pickFiles as a data: URL (PNG, JPEG, GIF, WebP or BMP, up to 5 MB). */
export const readPickedImage = (path: string) => call<string>("read_picked_image", { path });

// Android
/** The full-screen composer closed: the backend forgets what it was opened for. */
export const closeComposer = (key: string) => call<void>("close_composer", { key });
/** "granted", "ask" (Android 13+, not asked or not granted yet) or "off". */
export const notificationPermission = () => call<"granted" | "ask" | "off">("notification_permission");
/** Shows Android's notification permission prompt; resolves to the state afterwards. */
export const requestNotificationPermission = () => call<"granted" | "ask" | "off">("request_notification_permission");
/** What a tapped notification asked to open (taken once), or null. */
export const takeLaunchTarget = () =>
  call<{ kind: "message" | "event" | "task"; id: number } | null>("take_launch_target");

/** Opens an http(s) or mailto: link in the system browser / mail handler. */
export const openUrl = (url: string) => call<void>("open_url", { url });

// Settings, signatures, templates
export const getSettings = () => call<Record<string, string>>("get_settings");
export const setSetting = (key: string, value: string) => call<void>("set_setting", { key, value });
export const listSignatures = () => call<Signature[]>("list_signatures");
export const saveSignature = (signature: Signature) => call<number>("save_signature", { signature });
export const deleteSignature = (id: number) => call<void>("delete_signature", { id });
export const listTemplates = () => call<Template[]>("list_templates");
export const saveTemplate = (template: Template) => call<number>("save_template", { template });
export const deleteTemplate = (id: number) => call<void>("delete_template", { id });

// Rules ("delete future mail from sender")
export const listRules = () => call<Rule[]>("list_rules");
export const deleteRule = (id: number) => call<void>("delete_rule", { id });

// Snooze and Send Later
/** Moves the messages to Snoozed until `until` (Unix seconds); they come back unread. */
export const snoozeMessages = (ids: number[], until: number) => call<void>("snooze_messages", { ids, until });
export const unsnoozeMessages = (ids: number[]) => call<void>("unsnooze_messages", { ids });
/** Snoozed messages, and ones back from snooze in the last day. */
export const listSnoozes = () => call<Snooze[]>("list_snoozes");
/** Send Later from the composer: built now, sent at `sendAt` (Unix seconds). */
export const scheduleSend = (draft: Draft, sendAt: number) => call<OutboxItem>("schedule_send", { draft, sendAt });
export const listOutbox = () => call<OutboxItem[]>("list_outbox");
export const sendScheduledNow = (id: number) => call<void>("send_scheduled_now", { id });
export const cancelScheduled = (id: number) => call<void>("cancel_scheduled", { id });
/** Takes it out of the Outbox, back into Drafts, and opens it in a composer window. */
export const editScheduled = (id: number) => call<void>("edit_scheduled", { id });

// Mail: folders that aren't downloaded, bodies fetched on demand.
/** "Download this folder" (true) or stop downloading it (false); see Folder.notDownloaded. */
export const setFolderDownload = (folderId: number, download: boolean) =>
  call<void>("set_folder_download", { folderId, download });
/** Fetches the rest of a partly downloaded message (attachments, cut-off text) and returns
 *  it complete. Rejects with a sentence to show when offline. */
export const downloadMessage = (id: number) => call<MessageDetail>("download_message", { id });

// Settings sync (end-to-end encrypted; the engine runs the passes in the background).
/** Where sync stands, from what the last pass saw (no network). */
export const syncStatus = () => call<SyncStatusView>("sync_status");
/** Creates the space and signs this computer in; resolves to the recovery key text, shown once,
 *  and, if the space was made but this computer couldn't keep the sign-in, why. */
export const syncCreate = (email: string, passphrase: string, deviceLabel: string, licenceKey: string) =>
  call<SyncCreated>("sync_create", { email, passphrase, deviceLabel, licenceKey });
export const syncSignIn = (email: string, passphrase: string, deviceLabel: string) =>
  call<void>("sync_sign_in", { email, passphrase, deviceLabel });
export const syncRecover = (email: string, recoveryText: string, newPassphrase: string, deviceLabel: string) =>
  call<void>("sync_recover", { email, recoveryText, newPassphrase, deviceLabel });
export const syncChangePassphrase = (current: string, next: string) =>
  call<void>("sync_change_passphrase", { current, new: next });
/** Replaces the recovery key; resolves to the new one's text. */
export const syncNewRecoveryKey = (passphrase: string) => call<string>("sync_new_recovery_key", { passphrase });
export const syncLinkLicence = (licenceKey: string) => call<void>("sync_link_licence", { licenceKey });
export const syncDevices = () => call<SyncDevice[]>("sync_devices");
export const syncRevokeDevice = (id: string) => call<void>("sync_revoke_device", { id });
export const syncSetEnabled = (enabled: boolean) => call<void>("sync_set_enabled", { enabled });
export const syncSettingsNow = () => call<SyncReport>("sync_settings_now");
export const syncSignOut = () => call<void>("sync_sign_out");
export const syncDeleteSpace = () => call<void>("sync_delete_space");
export const syncSetAccountSynced = (kind: "mail" | "dav", id: number, synced: boolean) =>
  call<void>("sync_set_account_synced", { kind, id, synced });
export const syncAccounts = () => call<SyncAccount[]>("sync_accounts");
export const syncExclusions = () => call<SyncExclusion[]>("sync_exclusions");
export const syncClearExclusion = (itemId: string) => call<void>("sync_clear_exclusion", { itemId });

// OtherLook Plus (licence key checked with Otherworld Web Services).
export const plusStatus = () => call<PlusView>("plus_status");
/** Checks the key and keeps it if it unlocks Plus; rejects with a sentence to show. */
export const plusUnlock = (key: string) => call<PlusView>("plus_unlock", { key });
export const plusRefresh = () => call<PlusView>("plus_refresh");
export const plusRemove = () => call<PlusView>("plus_remove");

/** Fires when what OtherLook knows about Plus changes (a key added or removed, a daily check). */
export async function onPlusChanged(handler: (v: PlusView) => void): Promise<() => void> {
  if (inTauri) {
    const { listen } = await import("@tauri-apps/api/event");
    return listen<PlusView>("plus-changed", (ev) => handler(ev.payload));
  }
  const { mockPlusListen } = await import("./mock-plus");
  return mockPlusListen(handler);
}

/** Fires after every settings-sync pass and when sign-in or the licence changes. */
export async function onSettingsSync(handler: (e: SyncEvent) => void): Promise<() => void> {
  if (inTauri) {
    const { listen } = await import("@tauri-apps/api/event");
    return listen<SyncEvent>("settings-sync", (ev) => handler(ev.payload));
  }
  const { mockSyncListen } = await import("./mock-sync");
  return mockSyncListen(handler);
}

// Events
export async function onEngineEvent(handler: (e: EngineEvent) => void): Promise<() => void> {
  if (inTauri) {
    const { listen } = await import("@tauri-apps/api/event");
    return listen<EngineEvent>("engine-event", (ev) => handler(ev.payload));
  }
  const { mockListen } = await import("./mock");
  return mockListen(handler);
}
