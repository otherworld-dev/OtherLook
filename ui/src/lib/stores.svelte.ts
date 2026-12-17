// Application state (Svelte 5 runes). One instance, imported as `app`.
// The UI never waits on the network: actions update local state first, then call the
// engine, and the engine's events reconcile.

import * as api from "./api";
import { inTauri } from "./api";
import type {
  Account, EngineEvent, Folder, ListQuery, MessageDetail, MessageSummary, SenderCount, SortOrder, SyncState,
  OutboxItem, Snooze, BulkScope, AccountInput,
} from "./types";
import { snoozePicks, pickHint, whenShort } from "./schedule";
import { buildRows, type Arrange, type MsgRow, type Row } from "./listmodel";
import { errText } from "./format";
import { folderAncestors, folderEditable } from "./foldertree";
import { applyLook, normaliseLook } from "./look";
import { inMessageWindow, messageWindows, toMain } from "./windows";
import {
  UndoHistory,
  completeItems,
  countLabel,
  flagItems,
  groupByFolder,
  groupByPrevious,
  sourceFolders,
  serial,
  splitTrash,
  type MoveItem,
  type NewEntry,
  type UndoEntry,
} from "./undo";
import { trimNotices } from "./notices";

export type Section = "mail" | "calendar" | "people" | "tasks";
/** A folder id, every Inbox, or the Outbox (Send Later; not an IMAP folder). */
export type FolderSel = number | "unified" | "outbox";
export type PaneMode = "right" | "bottom" | "off";
export type Density = "compact" | "comfortable";
export type ThemeChoice = "light" | "dark" | "system";
export type CalView = "day" | "workweek" | "week" | "month";
export type SearchScope = "folder" | "mailbox" | "all";

export interface MenuItem {
  label?: string;
  icon?: string;
  shortcut?: string;
  checked?: boolean;
  disabled?: boolean;
  separator?: boolean;
  danger?: boolean;
  /** Indented sub-item (used for folder pickers). */
  indent?: number;
  action?: () => void;
}

export interface MenuState {
  x: number;
  y: number;
  items: MenuItem[];
  minWidth?: number;
}

export type DialogState =
  | {
      kind: "account";
      firstRun?: boolean;
      prefill?: AccountInput;
      /** Change this account's outgoing server settings instead of adding one. */
      edit?: Account;
      onadded?: (a: Account) => void | Promise<void>;
      onback?: () => void;
    }
  | { kind: "thunderbirdImport"; firstRun?: boolean }
  | { kind: "nextcloud" }
  | { kind: "options"; tab?: "general" | "signatures" | "templates" | "rules" | "accounts"; focus?: "signInApps" }
  | { kind: "move"; ids: number[] }
  | { kind: "newFolder"; accountId: number; parentId: number | null }
  | { kind: "customise" }
  | { kind: "deleteSender"; folderId: number; email: string; name: string; count: number }
  | { kind: "message"; id: number }
  | { kind: "snoozeUntil"; ids: number[] }
  | { kind: "about" }
  | { kind: "syncSetup"; mode?: "create" | "signIn" | "recover" | "choose"; email?: string }
  | { kind: "syncManage"; what: "devices" | "passphrase" | "recoveryKey" | "licence" }
  | { kind: "syncSettings" }
  | { kind: "notes"; title: string; text: string }
  | {
      kind: "confirm";
      title: string;
      message: string;
      confirmLabel: string;
      danger?: boolean;
      onConfirm: () => void | Promise<void>;
    };

export interface Notice {
  id: number;
  text: string;
  kind: "warning" | "info";
  /** A button on the bar (e.g. "Restart to update"); such a notice stays until dismissed. */
  action?: { label: string; run: () => void };
  /** A second button after it (e.g. "Later"). */
  secondary?: { label: string; run: () => void };
  /** Runs when the bar's close button dismisses it. */
  onClose?: () => void;
  /** The undo entry its Undo button reverses; only one such notice shows at a time. */
  undoId?: number;
}

const PAGE = 500;
/** How long an Undo notice stays (Ctrl+Z still works after it has gone). */
const UNDO_NOTICE_MS = 10_000;

/** A list the engine can answer bulk queries for (see AppState.wholeList). */
interface BulkList {
  folderId: number | null;
  scope: BulkScope;
  key: string;
}

function parseJson<T>(raw: string | undefined, fallback: T): T {
  if (!raw) return fallback;
  try {
    return JSON.parse(raw) as T;
  } catch {
    return fallback;
  }
}

/** URL overrides for screenshots and development; ignored inside Tauri. */
function mockOverrides(): { settings: Record<string, string>; extra: URLSearchParams } {
  const p = new URLSearchParams(location.search);
  const s: Record<string, string> = {};
  if (inTauri) return { settings: s, extra: new URLSearchParams() };
  const map: Record<string, string> = {
    theme: "view.theme",
    look: "view.look",
    pane: "view.readingPane",
    arrange: "view.arrange",
    ribbon: "ribbon.mode",
    density: "view.density",
    todo: "view.todoBar",
    conv: "view.conversations",
    unified: "view.unifiedInbox",
    collapsed: "folderPane.collapsed",
  };
  for (const [q, key] of Object.entries(map)) {
    const v = p.get(q);
    if (v == null) continue;
    s[key] = v === "1" ? "true" : v === "0" ? "false" : v;
  }
  return { settings: s, extra: p };
}

class AppState {
  ready = $state(false);
  settings = $state<Record<string, string>>({});
  accounts = $state.raw<Account[]>([]);
  folders = $state.raw<Folder[]>([]);
  section = $state<Section>("mail");
  calView = $state<CalView>("workweek");

  folderSel = $state<FolderSel | null>(null);
  messages = $state.raw<MessageSummary[]>([]);
  hasMore = $state(false);
  loadingList = $state(false);
  loadingMore = $state(false);
  filter = $state<"all" | "unread">("all");
  /** Whole-list sender counts for Arrange by From's group headers (lower-case email ->
   *  counts) in a folder or All Inboxes, all or unread; null unless arranged by From. */
  senderCounts = $state.raw<Map<string, SenderCount> | null>(null);

  searchText = $state("");
  searchScope = $state<SearchScope>("mailbox");
  searchResults = $state.raw<MessageSummary[] | null>(null);
  searching = $state(false);

  selection = $state.raw<Set<number>>(new Set());
  focusId = $state<number | null>(null);
  anchorId: number | null = null;
  collapsedGroups = $state.raw<Set<string>>(new Set());
  expandedThreads = $state.raw<Set<string>>(new Set());

  detail = $state.raw<MessageDetail | null>(null);
  detailLoading = $state(false);
  /** Message ids whose remote images the user allowed this session. */
  imagesAllowed = $state.raw<Set<number>>(new Set());

  /** Snoozed messages and ones lately back from snooze, by local message id. */
  snoozes = $state.raw<Map<number, Snooze>>(new Map());
  /** Scheduled messages (Send Later), soonest first. */
  outbox = $state.raw<OutboxItem[]>([]);
  /** The account whose Outbox is open (null: every account's). */
  outboxAccount = $state<number | null>(null);
  /** The Outbox row selected. */
  outboxSel = $state<number | null>(null);

  sync = $state.raw<Record<number, SyncState>>({});
  notices = $state<Notice[]>([]);
  dialog = $state<DialogState | null>(null);
  menu = $state<MenuState | null>(null);
  backstage = $state(false);
  /** The File page to open on, when something sends the user to one. */
  backstagePage = $state<"info" | "add" | "account" | "plus" | null>(null);
  /** Bumped to ask the search box to take focus (Ctrl+E). */
  searchFocusTick = $state(0);
  /** Bumped to ask the message list to scroll the focused row into view. */
  scrollTick = $state(0);
  /** Systems theme, tracked for "system" choice. */
  systemDark = $state(false);

  // ---- Settings-derived view state -------------------------------------------------

  theme = $derived((this.settings["view.theme"] ?? "system") as ThemeChoice);
  /** The window's look; a stored "none" (the retired original styling) or nothing means the default. */
  look = $derived(normaliseLook(this.settings["view.look"]));
  resolvedTheme = $derived(this.theme === "system" ? (this.systemDark ? "dark" : "light") : this.theme);
  readingPane = $derived((this.settings["view.readingPane"] ?? "right") as PaneMode);
  density = $derived((this.settings["view.density"] ?? "comfortable") as Density);
  conversations = $derived(this.settings["view.conversations"] === "true");
  todoBar = $derived(this.settings["view.todoBar"] === "true");
  unifiedInbox = $derived(this.settings["view.unifiedInbox"] === "true");
  ribbonMode = $derived((this.settings["ribbon.mode"] ?? "full") as "full" | "slim");
  ribbonHidden = $derived(parseJson<string[]>(this.settings["ribbon.hidden"], []));
  /** Pinned folders; until the user changes them, every account's Inbox. */
  favourites = $derived(
    parseJson<number[]>(
      this.settings["favourites"],
      this.folders.filter((f) => f.role === "inbox").map((f) => f.id),
    ),
  );
  folderPaneCollapsed = $derived(this.settings["folderPane.collapsed"] === "true");
  closedNodes = $derived(new Set(parseJson<string[]>(this.settings["folderPane.closedNodes"], [])));
  arrange = $derived((this.settings["view.arrange"] ?? "date") as Arrange);
  reverse = $derived(this.settings["view.reverse"] === "true");
  markReadDelay = $derived(Number(this.settings["markReadDelay"] ?? "0") || 0);
  /** "never" turns off marking as read from the reading pane (Outlook's option). */
  markReadOnView = $derived(this.settings["markReadDelay"] !== "never");
  trustedSenders = $derived(new Set(parseJson<string[]>(this.settings["images.trustedSenders"], [])));
  folderPaneWidth = $derived(Number(this.settings["layout.folderPaneWidth"] ?? "232") || 232);
  listWidth = $derived(Number(this.settings["layout.listWidth"] ?? "400") || 400);
  listHeight = $derived(Number(this.settings["layout.listHeight"] ?? "300") || 300);

  sort = $derived<SortOrder>(
    this.arrange === "from" ? "sender" : this.arrange === "size" ? "sizeDesc" : this.reverse ? "dateAsc" : "dateDesc",
  );

  // ---- Derived mail state ---------------------------------------------------------

  folderById = $derived(new Map(this.folders.map((f) => [f.id, f])));
  accountById = $derived(new Map(this.accounts.map((a) => [a.id, a])));
  currentFolder = $derived(typeof this.folderSel === "number" ? (this.folderById.get(this.folderSel) ?? null) : null);
  currentAccountId = $derived(this.currentFolder?.accountId ?? this.accounts[0]?.id ?? null);
  shown = $derived(this.searchResults ?? this.messages);

  rows = $derived<Row[]>(
    buildRows(this.shown, {
      arrange: this.searchResults ? "date" : this.arrange,
      conversations: this.conversations && !this.searchResults,
      collapsedGroups: this.collapsedGroups,
      expandedThreads: this.expandedThreads,
      now: new Date(),
      senderCounts: this.searchResults ? null : this.senderCounts,
    }),
  );
  msgRows = $derived(this.rows.filter((r): r is MsgRow => r.kind === "msg"));
  orderIds = $derived(this.msgRows.map((r) => r.m.id));
  focused = $derived(this.focusId == null ? null : (this.shown.find((m) => m.id === this.focusId) ?? null));

  folderLabel = $derived.by(() => {
    if (this.folderSel === "unified") return "All Inboxes";
    if (this.folderSel === "outbox") return "Outbox";
    const f = this.currentFolder;
    if (!f) return "";
    return f.role === "inbox" ? "Inbox" : f.name;
  });

  counts = $derived.by(() => {
    if (this.searchResults) {
      return { items: this.searchResults.length, unread: this.searchResults.filter((m) => !m.isRead).length };
    }
    if (this.folderSel === "outbox") return { items: this.outboxShown.length, unread: 0 };
    if (this.folderSel === "unified") {
      const inboxes = this.folders.filter((f) => f.role === "inbox");
      return { items: inboxes.reduce((n, f) => n + f.total, 0), unread: inboxes.reduce((n, f) => n + f.unread, 0) };
    }
    const f = this.currentFolder;
    return { items: f?.total ?? 0, unread: f?.unread ?? 0 };
  });

  /** The Outbox rows on show: the open account's, or all. */
  outboxShown = $derived(
    this.outboxAccount == null ? this.outbox : this.outbox.filter((o) => o.accountId === this.outboxAccount),
  );

  syncText = $derived.by(() => {
    const entries = Object.entries(this.sync);
    if (this.accounts.length === 0) return "";
    for (const [id, st] of entries) {
      if (st.state === "syncing") {
        const acc = this.accountById.get(Number(id));
        const who = this.accounts.length > 1 && acc ? `${acc.name}: ` : "";
        return `${who}Updating ${st.folder}… ${st.done}/${st.total}`;
      }
    }
    if (entries.some(([, st]) => st.state === "offline")) return "Disconnected";
    const err = entries.find(([, st]) => st.state === "error");
    if (err) return "Send/Receive error";
    return "All folders are up to date.";
  });
  syncKind = $derived.by((): "ok" | "busy" | "offline" | "error" => {
    const v = Object.values(this.sync);
    if (v.some((s) => s.state === "syncing")) return "busy";
    if (v.some((s) => s.state === "offline")) return "offline";
    if (v.some((s) => s.state === "error")) return "error";
    return "ok";
  });

  // ---- Start-up --------------------------------------------------------------------

  private unlisten: (() => void) | null = null;
  /** The mock's URL overrides (?theme=dark...), kept over reloads until the setting changes. */
  private overrides: Record<string, string> = {};
  /** The settings as last read from the back end, to tell which a reload finds changed. */
  private stored: Record<string, string> = {};
  /** Settings changed here whose save hasn't finished: a reload keeps these over what it reads. */
  private unsaved = new Map<string, string>();
  /** Goes up each time settings sync pulls changes, so open views can reload theirs. */
  settingsPulled = $state(0);

  async init() {
    const mq = window.matchMedia("(prefers-color-scheme: dark)");
    this.systemDark = mq.matches;
    mq.addEventListener("change", (e) => {
      this.systemDark = e.matches;
      this.applyTheme();
    });

    const { settings: overrides, extra } = mockOverrides();
    this.overrides = { ...overrides };
    try {
      const [settings, accounts, folders] = await Promise.all([
        api.getSettings(),
        api.listAccounts(),
        api.listFolders(),
      ]);
      this.settings = { ...settings, ...overrides };
      this.stored = settings;
      this.accounts = accounts;
      this.folders = folders;
      await Promise.all([this.refreshSnoozes(), this.refreshOutbox()]);
    } catch (e) {
      this.settings = { ...overrides };
      this.notify(`Couldn't load your mail: ${errText(e)}`);
    }
    this.applyTheme();

    try {
      this.unlisten = await api.onEngineEvent((e) => this.onEvent(e));
    } catch (e) {
      this.notify(`Live updates are unavailable: ${errText(e)}`);
    }


    let start: FolderSel | null = null;
    const wanted = extra.get("folder");
    if (wanted === "outbox") start = "outbox";
    else if (wanted) start = this.folders.find((f) => f.name.toLowerCase() === wanted.toLowerCase())?.id ?? null;
    if (start == null) {
      const last = Number(this.settings["mail.lastFolder"]);
      if (this.settings["mail.lastFolder"] === "unified" && this.unifiedInbox) start = "unified";
      else if (last && this.folderById.has(last)) start = last;
    }
    if (start == null) start = this.unifiedInbox ? "unified" : (this.folders.find((f) => f.role === "inbox")?.id ?? null);
    if (start != null) await this.openFolder(start, { persist: false }).catch((e) => this.notify(errText(e)));

    const sel = Number(extra.get("select") ?? "");
    if (sel && this.orderIds[sel - 1] != null) this.selectOnly(this.orderIds[sel - 1]);
    const pick = extra.get("pick")?.toLowerCase();
    if (pick) {
      const m = this.shown.find((x) => x.subject.toLowerCase().includes(pick));
      if (m) {
        this.selectOnly(m.id, { markRead: false });
        this.scrollTick++;
      }
    }

    const section = extra.get("section");
    if (section === "calendar" || section === "people" || section === "tasks") this.section = section;

    this.ready = true;
    if (this.accounts.length === 0) this.dialog = { kind: "account", firstRun: true };
    const d = extra.get("dialog");
    if (d === "account") this.dialog = { kind: "account" };
    else if (d === "nextcloud") this.dialog = { kind: "nextcloud" };
    else if (d === "options" || d === "signatures" || d === "templates" || d === "rules" || d === "accounts")
      this.dialog = { kind: "options", tab: d === "options" ? "general" : d };
    else if (d === "signinapps") this.dialog = { kind: "options", tab: "accounts", focus: "signInApps" };
    else if (d === "customise") this.dialog = { kind: "customise" };
    else if (d === "about") this.dialog = { kind: "about" };
    else if (d === "syncsetup") this.dialog = { kind: "syncSetup" };
    else if (d === "syncsignin") this.dialog = { kind: "syncSetup", mode: "signIn" };
    else if (d === "syncchoose") this.dialog = { kind: "syncSetup", mode: "choose" };
    else if (d === "syncdevices") this.dialog = { kind: "syncManage", what: "devices" };
    else if (d === "syncsettings") this.dialog = { kind: "syncSettings" };
    else if (d === "newfolder") this.newFolder();
    else if (d === "move" && this.focusId != null) this.dialog = { kind: "move", ids: [this.focusId] };
    else if (d === "sender") {
      const m = this.focused;
      if (m && typeof this.folderSel === "number")
        this.dialog = { kind: "deleteSender", folderId: this.folderSel, email: m.fromEmail, name: m.fromName, count: this.shown.filter((x) => x.fromEmail === m.fromEmail).length };
    } else if (d === "message" && this.focusId != null) this.dialog = { kind: "message", id: this.focusId };
    else if (d === "snooze" && this.focusId != null) this.dialog = { kind: "snoozeUntil", ids: [this.focusId] };
    if (extra.get("backstage") === "1") {
      this.backstage = true;
      const page = extra.get("page");
      if (page === "plus" || page === "add" || page === "account") this.backstagePage = page;
    }
    if (extra.get("search")) this.setSearch(extra.get("search")!);
  }

  applyTheme() {
    const root = document.documentElement;
    root.dataset.theme = this.resolvedTheme;
    root.dataset.density = this.density;
    try {
      localStorage.setItem("otherlook.theme", this.resolvedTheme);
    } catch {
      /* ignore */
    }
    void applyLook(this.look);
  }

  // ---- Settings --------------------------------------------------------------------

  setSetting(key: string, value: string) {
    this.settings = { ...this.settings, [key]: value };
    // A message window's settings are a copy: the main window saves the change, so its own
    // copy stays current.
    if (inMessageWindow) {
      toMain({ kind: "setting", key, value }).catch((e) => this.notify(`Couldn't save the setting: ${errText(e)}`));
      return;
    }
    delete this.overrides[key];
    this.unsaved.set(key, value);
    if (key === "view.theme" || key === "view.density" || key === "view.look") this.applyTheme();
    api
      .setSetting(key, value)
      .catch((e) => this.notify(`Couldn't save the setting: ${errText(e)}`))
      .finally(() => {
        if (this.unsaved.get(key) === value) this.unsaved.delete(key);
      });
  }

  /** Settings sync pulled changes from another computer: reads the settings again (so the
   *  next whole-value write, favourites say, starts from what's saved now rather than a stale
   *  copy), re-applies the theme and look, and reloads the accounts. Views holding their own
   *  lists (signatures, templates, rules) follow `settingsPulled`. */
  async reloadAfterPull() {
    try {
      const fresh = await api.getSettings();
      // A mock override gives way once the setting itself has changed (pulled, say).
      for (const key of Object.keys(this.overrides)) {
        if (fresh[key] !== this.stored[key]) delete this.overrides[key];
      }
      this.stored = fresh;
      this.settings = { ...fresh, ...this.overrides, ...Object.fromEntries(this.unsaved) };
      this.applyTheme();
    } catch (e) {
      console.warn("couldn't reload the settings after a sync:", e);
    }
    this.settingsPulled++;
    await this.refreshAccounts();
  }

  toggleSetting(key: string) {
    this.setSetting(key, this.settings[key] === "true" ? "false" : "true");
  }

  setArrange(arrange: Arrange) {
    this.setSetting("view.arrange", arrange);
    this.collapsedGroups = new Set();
    void this.loadList();
  }

  setReverse(rev: boolean) {
    this.setSetting("view.reverse", String(rev));
    void this.loadList();
  }

  setConversations(on: boolean) {
    this.setSetting("view.conversations", String(on));
    this.expandedThreads = new Set();
  }

  setUnified(on: boolean) {
    this.setSetting("view.unifiedInbox", String(on));
    if (on) void this.openFolder("unified");
    else if (this.folderSel === "unified") {
      const inbox = this.folders.find((f) => f.role === "inbox");
      if (inbox) void this.openFolder(inbox.id);
    }
  }

  toggleFavourite(folderId: number) {
    const favs = this.favourites.includes(folderId)
      ? this.favourites.filter((x) => x !== folderId)
      : [...this.favourites, folderId];
    this.setSetting("favourites", JSON.stringify(favs));
  }

  /** Move `id` to sit before `beforeId` (null: at the end); both are in `list`. */
  private static moved(list: number[], id: number, beforeId: number | null): number[] {
    const rest = list.filter((x) => x !== id);
    const at = beforeId === null ? rest.length : rest.indexOf(beforeId);
    rest.splice(at < 0 ? rest.length : at, 0, id);
    return rest;
  }

  /** Reorder accounts: update the pane at once, then save; reload them if saving fails. */
  async moveAccount(id: number, beforeId: number | null) {
    const ids = AppState.moved(this.accounts.map((a) => a.id), id, beforeId);
    if (ids.every((x, i) => x === this.accounts[i].id)) return;
    this.accounts = ids.map((x) => this.accountById.get(x)!);
    try {
      await api.reorderAccounts(ids);
    } catch (e) {
      this.notify(`Couldn't save the account order: ${errText(e)}`);
      await this.refreshAccounts();
    }
  }

  /** Reorder Favourites (shown folders only; ones that no longer exist keep their place). */
  moveFavourite(id: number, beforeId: number | null) {
    this.setSetting("favourites", JSON.stringify(AppState.moved(this.favourites, id, beforeId)));
  }

  toggleNode(key: string) {
    const s = new Set(this.closedNodes);
    if (s.has(key)) s.delete(key);
    else s.add(key);
    this.setSetting("folderPane.closedNodes", JSON.stringify([...s]));
  }

  // ---- Data ------------------------------------------------------------------------
  // Three things fill `messages`: loadList (a new list: folder, sort or filter changed),
  // refreshList (reload what's loaded after a change) and loadMore (the next page). Each
  // result is dropped if the list it was asked for has gone (`listGen`), and loadMore and
  // refreshList also if `messages` changed underneath them (`listVersion`): an appended
  // page or a local delete would otherwise be lost or doubled.

  private listGen = 0;
  private listVersion = 0;
  private refreshToken = 0;

  private query(offset: number, limit: number): ListQuery {
    return {
      folderId: typeof this.folderSel === "number" ? this.folderSel : null,
      unifiedInbox: this.folderSel === "unified",
      sort: this.sort,
      unreadOnly: this.filter === "unread",
      flaggedOnly: false,
      offset,
      limit,
    };
  }

  /** The list as the engine's bulk queries see it (a folder or All Inboxes, all or only
   *  the unread), so counts and actions cover every message, not just the loaded pages;
   *  null while searching or in the Outbox. `key` tells two lists apart. */
  private wholeList(): BulkList | null {
    if (this.searchResults || this.folderSel == null || this.folderSel === "outbox") return null;
    const unified = this.folderSel === "unified";
    const scope: BulkScope = { unifiedInbox: unified, unreadOnly: this.filter === "unread" };
    const folderId = unified ? null : (this.folderSel as number);
    return { folderId, scope, key: `${this.folderSel}:${this.filter}` };
  }

  private async fetchSenderCounts(): Promise<Map<string, SenderCount> | null> {
    const whole = this.wholeList();
    if (this.arrange !== "from" || whole == null) return null;
    try {
      const rows = await api.senderCounts(whole.folderId, whole.scope);
      return new Map(rows.map((r) => [r.email, r]));
    } catch {
      return null; // the headers fall back to counting the loaded rows
    }
  }

  async openFolder(sel: FolderSel, opts: { persist?: boolean } = {}) {
    this.section = "mail";
    if (this.searchResults || this.searchText) this.clearSearch();
    this.folderSel = sel;
    if (sel === "outbox") {
      this.messages = [];
      this.selection = new Set();
      this.focusId = null;
      this.detail = null;
      this.outboxSel = null;
      await this.refreshOutbox();
      this.outboxSel = this.outboxShown[0]?.id ?? null;
      return;
    }
    this.selection = new Set();
    this.focusId = null;
    this.anchorId = null;
    this.detail = null;
    this.collapsedGroups = new Set();
    this.expandedThreads = new Set();
    if (opts.persist !== false) this.setSetting("mail.lastFolder", String(sel));
    const shown = await this.loadList();
    // Select only from this folder's own results: another may have opened meanwhile.
    if (!shown || this.folderSel !== sel || this.searchResults || this.focusId != null) return;
    const first = this.orderIds[0];
    if (first != null) this.selectOnly(first, { markRead: false });
  }

  /** Loads the first page of the current list. Resolves to true if its result is shown. */
  async loadList(): Promise<boolean> {
    if (this.folderSel == null || this.folderSel === "outbox") return false;
    const gen = ++this.listGen;
    this.loadingList = true;
    this.loadingMore = false;
    try {
      const [res, counts] = await Promise.all([api.listMessages(this.query(0, PAGE)), this.fetchSenderCounts()]);
      if (gen !== this.listGen) return false;
      this.messages = res;
      this.senderCounts = counts;
      this.listVersion++;
      this.hasMore = res.length === PAGE;
      return true;
    } catch (e) {
      if (gen === this.listGen) this.notify(`Couldn't load messages: ${errText(e)}`);
      return false;
    } finally {
      if (gen === this.listGen) this.loadingList = false;
    }
  }

  /** Reload what's loaded so far (at least a page) without losing scroll position or
   *  selection. */
  async refreshList(): Promise<void> {
    if (this.folderSel == null || this.folderSel === "outbox") return;
    const gen = this.listGen;
    const token = ++this.refreshToken;
    const version = this.listVersion;
    const limit = Math.max(PAGE, this.messages.length);
    try {
      const [res, counts] = await Promise.all([api.listMessages(this.query(0, limit)), this.fetchSenderCounts()]);
      if (gen !== this.listGen || token !== this.refreshToken) return;
      // A page was appended or messages removed meanwhile: ask again at the new size.
      if (version !== this.listVersion) return this.refreshList();
      const before = new Set(this.messages.map((m) => m.id));
      this.messages = res;
      this.senderCounts = counts;
      this.listVersion++;
      this.hasMore = res.length === limit;
      await this.refreshBulkSelection();
      this.pruneSelection(before);
    } catch (e) {
      if (gen === this.listGen) this.notify(`Couldn't refresh messages: ${errText(e)}`);
    }
  }

  async loadMore() {
    if (!this.hasMore || this.loadingMore || this.loadingList || this.searchResults || this.folderSel == null || this.folderSel === "outbox") return;
    const gen = this.listGen;
    const version = this.listVersion;
    this.loadingMore = true;
    try {
      const res = await api.listMessages(this.query(this.messages.length, PAGE));
      // The list changed while this page was on its way; scrolling asks again.
      if (gen !== this.listGen || version !== this.listVersion) return;
      const have = new Set(this.messages.map((m) => m.id));
      this.messages = [...this.messages, ...res.filter((m) => !have.has(m.id))];
      this.listVersion++;
      this.hasMore = res.length === PAGE;
    } catch (e) {
      if (gen === this.listGen) this.notify(`Couldn't load more messages: ${errText(e)}`);
    } finally {
      if (gen === this.listGen) this.loadingMore = false;
    }
  }

  async refreshFolders() {
    try {
      this.folders = await api.listFolders();
    } catch (e) {
      this.notify(`Couldn't refresh folders: ${errText(e)}`);
    }
  }

  async refreshAccounts() {
    try {
      const [accounts, folders] = await Promise.all([api.listAccounts(), api.listFolders()]);
      this.accounts = accounts;
      this.folders = folders;
      if (typeof this.folderSel === "number" && !this.folderById.has(this.folderSel)) {
        const inbox = folders.find((f) => f.role === "inbox");
        if (inbox) await this.openFolder(inbox.id);
        else {
          this.folderSel = null;
          this.messages = [];
          this.detail = null;
        }
      } else if (this.folderSel == null) {
        const inbox = folders.find((f) => f.role === "inbox");
        if (inbox) await this.openFolder(inbox.id);
      }
    } catch (e) {
      this.notify(`Couldn't load accounts: ${errText(e)}`);
    }
  }

  setFilter(f: "all" | "unread") {
    if (this.filter === f) return;
    this.filter = f;
    void this.loadList();
  }

  /** Drops selected messages that have gone. Given `before` (the ids loaded before a
   *  refresh) and with pages still to load, ids that were never loaded are kept: they come
   *  from a whole-folder or sender selection and may just be further down. */
  private pruneSelection(before: Set<number> | null = null) {
    const present = new Set(this.shown.map((m) => m.id));
    const partial = !this.searchResults && this.hasMore && before != null;
    const sel = [...this.selection].filter((id) => present.has(id) || (partial && !before!.has(id)));
    if (sel.length !== this.selection.size) this.selection = new Set(sel);
    if (this.focusId != null && !present.has(this.focusId)) {
      this.focusId = sel[0] ?? null;
      this.loadDetail();
    }
  }

  // ---- Events ----------------------------------------------------------------------
  // Engine events are coalesced, since a first sync sends hundreds: changes collect for
  // about 1 s while any account is syncing (150 ms otherwise), then one refresh runs.
  // Refreshes never overlap: one that comes due while another runs marks it dirty, and it
  // runs once more when it finishes.

  private pendingFolders = new Set<number>();
  private pendingAccounts = false;
  private pendingList = false;
  private refreshTimer: ReturnType<typeof setTimeout> | null = null;
  private refreshing = false;
  private refreshDirty = false;

  private scheduleRefresh() {
    if (this.refreshTimer) return;
    const syncing = Object.values(this.sync).some((s) => s.state === "syncing");
    this.refreshTimer = setTimeout(
      () => {
        this.refreshTimer = null;
        void this.flushRefresh();
      },
      syncing ? 1000 : 150,
    );
  }

  private async flushRefresh() {
    if (this.refreshing) {
      this.refreshDirty = true;
      return;
    }
    this.refreshing = true;
    try {
      do {
        this.refreshDirty = false;
        const ids = this.pendingFolders;
        const accounts = this.pendingAccounts;
        const list = this.pendingList;
        this.pendingFolders = new Set();
        this.pendingAccounts = false;
        this.pendingList = false;
        if (accounts) await this.refreshAccounts(); // reloads the folders too
        else await this.refreshFolders();
        await this.refreshSnoozes();
        const affects =
          list ||
          (this.folderSel === "unified"
            ? [...ids].some((id) => this.folderById.get(id)?.role === "inbox")
            : typeof this.folderSel === "number" && ids.has(this.folderSel));
        if (this.searchResults) await this.runSearch();
        else if (affects) await this.refreshList();
        await this.refreshRepliedAt();
      } while (this.refreshDirty);
    } finally {
      this.refreshing = false;
    }
  }

  private onEvent(e: EngineEvent) {
    switch (e.type) {
      case "messagesChanged":
        e.folderIds.forEach((id) => this.pendingFolders.add(id));
        this.scheduleRefresh();
        break;
      case "foldersChanged":
        this.pendingAccounts = true;
        this.scheduleRefresh();
        break;
      case "syncStatus": {
        const before = this.sync[e.accountId];
        this.sync = { ...this.sync, [e.accountId]: e.status };
        // An account that must be signed in again (OAuth2) stops until then: say so once.
        if (
          e.status.state === "error" &&
          e.status.message.includes("Sign in again") &&
          !(before?.state === "error" && before.message === e.status.message)
        )
          this.notify(e.status.message);
        break;
      }
      case "actionFailed":
        this.notify(e.message);
        this.pendingList = true;
        this.scheduleRefresh();
        break;
      case "newMail":
        break;
      case "outboxChanged":
        void this.refreshOutbox();
        break;
      case "notice":
        this.notify(e.message, "info");
        break;
    }
  }

  // ---- Selection -------------------------------------------------------------------

  selectOnly(id: number, opts: { markRead?: boolean } = {}) {
    this.selection = new Set([id]);
    this.anchorId = id;
    this.setFocus(id, opts.markRead !== false);
  }

  toggleSelect(id: number) {
    const s = new Set(this.selection);
    if (s.has(id)) s.delete(id);
    else s.add(id);
    this.selection = s;
    this.anchorId = id;
    this.setFocus(s.has(id) ? id : ([...s][0] ?? null), true);
  }

  extendTo(id: number) {
    const order = this.orderIds;
    const a = this.anchorId != null ? order.indexOf(this.anchorId) : -1;
    const b = order.indexOf(id);
    if (a < 0 || b < 0) return this.selectOnly(id);
    const [lo, hi] = a < b ? [a, b] : [b, a];
    this.selection = new Set(order.slice(lo, hi + 1));
    this.setFocus(id, false);
  }

  selectIds(ids: number[], focus?: number) {
    this.selection = new Set(ids);
    this.anchorId = ids[0] ?? null;
    this.setFocus(focus ?? ids[0] ?? null, false);
  }

  /** Set while the selection is a whole list or sender fetched from the engine (and is
   *  still that very Set), so a refresh fetches it again instead of pruning it. */
  private bulkSel: { list: BulkList; fromEmail: string | null; set: Set<number> } | null = null;

  /** Every message in the open list (a folder or All Inboxes, all or only the unread), or
   *  every one from a sender: all of them from the engine when it can answer for the whole
   *  list, otherwise the loaded ones. */
  async bulkIds(fromEmail: string | null = null): Promise<number[]> {
    const want = fromEmail?.trim().toLowerCase() ?? null;
    const loaded = () =>
      this.shown.filter((m) => want == null || m.fromEmail.trim().toLowerCase() === want).map((m) => m.id);
    const whole = this.wholeList();
    if (whole == null) return loaded();
    try {
      return await api.folderMessageIds(whole.folderId, want, whole.scope);
    } catch (e) {
      this.notify(`Couldn't list every message here, so only the loaded ones are included: ${errText(e)}`);
      return loaded();
    }
  }

  /** Selects the loaded messages at once, then every one in the list (or from the sender)
   *  when the engine answers, unless the user has picked something else by then. */
  private selectBulk(fromEmail: string | null, focus?: number) {
    const want = fromEmail?.trim().toLowerCase() ?? null;
    const loaded = this.shown.filter((m) => want == null || m.fromEmail.trim().toLowerCase() === want).map((m) => m.id);
    if (want == null) this.selection = new Set(loaded);
    else this.selectIds(loaded, focus);
    const mine = this.selection;
    const whole = this.wholeList();
    this.bulkSel = null;
    if (whole == null) return;
    api
      .folderMessageIds(whole.folderId, want, whole.scope)
      .then((ids) => {
        if (this.selection !== mine || this.wholeList()?.key !== whole.key) return;
        const set = new Set(ids);
        this.selection = set;
        this.bulkSel = { list: whole, fromEmail: want, set };
      })
      .catch(() => {
        /* the loaded rows stay selected */
      });
  }

  /** After a refresh, a whole-folder or sender selection is fetched again (messages may
   *  have come or gone) rather than cut down to the loaded rows. */
  private async refreshBulkSelection() {
    const b = this.bulkSel;
    if (!b || this.selection !== b.set || this.wholeList()?.key !== b.list.key) {
      this.bulkSel = null;
      return;
    }
    try {
      const ids = await api.folderMessageIds(b.list.folderId, b.fromEmail, b.list.scope);
      if (this.selection !== b.set) return;
      const set = new Set(ids);
      this.selection = set;
      this.bulkSel = { ...b, set };
    } catch {
      /* pruneSelection keeps what it can */
    }
  }

  /** Ctrl+A: every message in the list (folder or All Inboxes, all or unread), not just
   *  the loaded pages. */
  selectAll() {
    this.selectBulk(null);
  }

  /** Every message from a sender in this list (an Arrange by From group). */
  selectSender(email: string, focus?: number) {
    this.selectBulk(email, focus);
  }

  /** Move focus up/down the list (keyboard). */
  step(delta: number, extend = false) {
    const order = this.orderIds;
    if (order.length === 0) return;
    let i = this.focusId != null ? order.indexOf(this.focusId) : -1;
    i = Math.max(0, Math.min(order.length - 1, i < 0 ? 0 : i + delta));
    if (extend) this.extendTo(order[i]);
    else this.selectOnly(order[i]);
    this.scrollTick++;
    if (i >= order.length - 40) void this.loadMore();
  }

  stepTo(end: "first" | "last", extend = false) {
    const order = this.orderIds;
    if (order.length === 0) return;
    const id = end === "first" ? order[0] : order[order.length - 1];
    if (extend) this.extendTo(id);
    else this.selectOnly(id);
    this.scrollTick++;
  }

  toggleGroup(key: string) {
    const s = new Set(this.collapsedGroups);
    if (s.has(key)) s.delete(key);
    else s.add(key);
    this.collapsedGroups = s;
  }

  toggleThread(threadId: string) {
    const s = new Set(this.expandedThreads);
    if (s.has(threadId)) s.delete(threadId);
    else s.add(threadId);
    this.expandedThreads = s;
  }

  /** Selected ids, widened to whole conversations where a folded conversation is selected. */
  effectiveIds(): number[] {
    const out = new Set(this.selection);
    if (this.conversations && !this.searchResults) {
      for (const r of this.msgRows) {
        if (r.thread && !r.thread.expanded && out.has(r.m.id)) r.thread.ids.forEach((id) => out.add(id));
      }
    }
    return [...out];
  }

  // ---- Reading pane ----------------------------------------------------------------

  private detailCache = new Map<number, MessageDetail>();
  private readTimer: ReturnType<typeof setTimeout> | null = null;
  private detailToken = 0;

  private setFocus(id: number | null, markRead: boolean) {
    const changed = id !== this.focusId;
    this.focusId = id;
    if (changed) this.loadDetail();
    if (this.readTimer) clearTimeout(this.readTimer);
    this.readTimer = null;
    if (!markRead || !this.markReadOnView || id == null || this.readingPane === "off" || this.selection.size > 1) return;
    const m = this.focused;
    if (!m || m.isRead) return;
    const delay = this.markReadDelay;
    if (delay <= 0) this.markRead([id], true, false);
    else
      this.readTimer = setTimeout(() => {
        if (this.focusId === id) this.markRead([id], true, false);
      }, delay * 1000);
  }

  async loadDetail() {
    const id = this.focusId;
    const token = ++this.detailToken;
    if (id == null) {
      this.detail = null;
      return;
    }
    const cached = this.detailCache.get(id);
    if (cached) {
      this.detail = cached;
      return;
    }
    this.detailLoading = true;
    try {
      const d = await this.getDetail(id);
      if (token === this.detailToken) this.detail = d;
    } catch (e) {
      if (token === this.detailToken) {
        this.detail = null;
        this.notify(errText(e));
      }
    } finally {
      if (token === this.detailToken) this.detailLoading = false;
    }
  }

  async getDetail(id: number): Promise<MessageDetail> {
    const cached = this.detailCache.get(id);
    if (cached) return cached;
    const d = await api.getMessage(id);
    this.detailCache.set(id, d);
    if (this.detailCache.size > 60) this.detailCache.delete(this.detailCache.keys().next().value!);
    return d;
  }

  /** The shown message is marked replied but its detail has no reply date: it was loaded
   *  before the reply went, or before the reply (from another mail app) came down into Sent.
   *  Looks again, and shows the date once there is one. */
  private async refreshRepliedAt() {
    const id = this.focusId;
    const d = this.detail;
    if (id == null || !d || d.summary.id !== id || d.repliedAt || !this.focused?.isAnswered) return;
    try {
      const fresh = await api.getMessage(id);
      this.detailCache.set(id, fresh);
      if (fresh.repliedAt && this.focusId === id && this.detail === d) this.detail = { ...d, repliedAt: fresh.repliedAt };
    } catch {
      // Gone meanwhile: the list refresh deals with that.
    }
  }

  /** Fetches the rest of a partly downloaded message (its text was cut short) and shows it. */
  async downloadRest(id: number) {
    try {
      const d = await api.downloadMessage(id);
      this.detailCache.set(id, d);
      if (this.focusId === id) this.detail = d;
    } catch (e) {
      this.notify(`Couldn't download the rest of the message: ${errText(e)}`);
    }
  }

  allowImages(id: number) {
    this.imagesAllowed = new Set([...this.imagesAllowed, id]);
  }

  trustSender(email: string) {
    const s = new Set(this.trustedSenders);
    s.add(email.toLowerCase());
    if (inMessageWindow) {
      // The main window adds it to its own list, which may have changed since this one opened.
      this.settings = { ...this.settings, "images.trustedSenders": JSON.stringify([...s]) };
      toMain({ kind: "trustSender", email }).catch((e) => this.notify(`Couldn't save the setting: ${errText(e)}`));
      return;
    }
    this.setSetting("images.trustedSenders", JSON.stringify([...s]));
  }

  // ---- Actions (optimistic) --------------------------------------------------------

  private patchLocal(ids: number[], patch: Partial<MessageSummary>) {
    const set = new Set(ids);
    const deltas = new Map<number, number>();
    const apply = (list: MessageSummary[]) =>
      list.map((m) => {
        if (!set.has(m.id)) return m;
        if (patch.isRead !== undefined && patch.isRead !== m.isRead) {
          deltas.set(m.folderId, (deltas.get(m.folderId) ?? 0) + (patch.isRead ? -1 : 1));
        }
        return { ...m, ...patch };
      });
    this.messages = apply(this.messages);
    if (this.searchResults) this.searchResults = apply(this.searchResults);
    if (deltas.size) {
      this.folders = this.folders.map((f) =>
        deltas.has(f.id) ? { ...f, unread: Math.max(0, f.unread + deltas.get(f.id)!) } : f,
      );
    }
  }

  /** Remove messages from the list and move focus to the next one, Outlook-style. */
  private removeLocal(ids: number[]) {
    const gone = new Set(ids);
    const order = this.orderIds;
    let next: number | null = null;
    const idx = order.findIndex((id) => gone.has(id));
    if (idx >= 0) {
      next = order.slice(idx).find((id) => !gone.has(id)) ?? [...order.slice(0, idx)].reverse().find((id) => !gone.has(id)) ?? null;
    }
    const removed = this.shown.filter((m) => gone.has(m.id));
    const totals = new Map<number, { total: number; unread: number }>();
    for (const m of removed) {
      const t = totals.get(m.folderId) ?? { total: 0, unread: 0 };
      t.total++;
      if (!m.isRead) t.unread++;
      totals.set(m.folderId, t);
    }
    this.messages = this.messages.filter((m) => !gone.has(m.id));
    this.listVersion++; // a load already on its way would bring them back
    if (this.searchResults) this.searchResults = this.searchResults.filter((m) => !gone.has(m.id));
    this.folders = this.folders.map((f) => {
      const t = totals.get(f.id);
      return t ? { ...f, total: Math.max(0, f.total - t.total), unread: Math.max(0, f.unread - t.unread) } : f;
    });
    if (next != null) this.selectOnly(next, { markRead: false });
    else {
      this.selection = new Set();
      this.focusId = null;
      this.detail = null;
    }
    this.scrollTick++;
  }

  /** Waits for `p`; on failure says so and reloads. True when it went through. */
  private async run(what: string, p: Promise<unknown>): Promise<boolean> {
    try {
      await p;
      return true;
    } catch (e) {
      this.notify(`${what}: ${errText(e)}`);
      void this.refreshList();
      void this.refreshFolders();
      return false;
    }
  }

  /** `record` false for automatic changes (marked read on opening), which get no undo. */
  markRead(ids: number[], read: boolean, record = true) {
    if (!ids.length) return;
    const change = record ? this.flagChange(ids, "isRead", read) : null;
    this.patchLocal(ids, { isRead: read });
    const done = this.run(read ? "Couldn't mark as read" : "Couldn't mark as unread", api.markRead(ids, read));
    if (change?.n) this.recordUndo({ kind: "read", label: `Marked ${countLabel(change.n)} as ${read ? "read" : "unread"}.`, items: change.items }, done);
  }

  /** What a read or flag change does to `ids`: the messages it changes with their state
   *  before, and how many to name in the notice. With any message not loaded its state
   *  before is unknown, so there are no items (no undo) and the notice names them all. */
  private flagChange(ids: number[], field: "isRead" | "isFlagged", value: boolean) {
    const { items, complete } = flagItems(ids, new Map(this.shown.map((m) => [m.id, m[field]])), value);
    return complete ? { items, n: items.length } : { items: [], n: ids.length };
  }

  markSelectionRead(read: boolean) {
    this.markRead(this.effectiveIds(), read);
  }

  toggleReadSelection() {
    const ids = this.effectiveIds();
    const set = new Set(ids);
    const anyUnread = this.shown.some((m) => set.has(m.id) && !m.isRead);
    this.markRead(ids, anyUnread);
  }

  /** `record` false for automatic changes (flagged when made into a task), which get no undo. */
  setFlag(ids: number[], flagged: boolean, record = true) {
    if (!ids.length) return;
    const change = record ? this.flagChange(ids, "isFlagged", flagged) : null;
    this.patchLocal(ids, { isFlagged: flagged });
    const done = this.run("Couldn't change the flag", api.setFlagged(ids, flagged));
    if (change?.n) {
      const n = countLabel(change.n);
      this.recordUndo({ kind: "flag", label: flagged ? `Flagged ${n}.` : `Cleared the flag on ${n}.`, items: change.items }, done);
    }
  }

  toggleFlagSelection() {
    const ids = [...this.selection];
    const anyUnflagged = this.shown.some((m) => this.selection.has(m.id) && !m.isFlagged);
    this.setFlag(ids, anyUnflagged);
  }

  // ---- Undo ---------------------------------------------------------------------------

  private history = new UndoHistory();

  /** Where each of `ids` is now, for an undo entry; read before the list drops them. */
  private sourceItems(ids: number[]): MoveItem[] {
    return sourceFolders(ids, new Map(this.shown.map((m) => [m.id, m.folderId])), this.currentFolder?.id ?? null);
  }

  /** Each entry's action, still on its way to the engine: undo waits for it, so the two
   *  can't land in the wrong order, and an action that failed has nothing to undo. */
  private undoDone = new WeakMap<UndoEntry, Promise<boolean>>();
  private undoQueue = serial();

  /** Keeps `e` for undo and shows its notice with an Undo button; `done` is its action. An
   *  entry with no items shows the notice without one. */
  recordUndo(e: NewEntry, done?: Promise<boolean>) {
    // A message window closes once its message has gone: the main window keeps the undo.
    if (inMessageWindow) {
      // Sent straight away: the window closes as soon as its message leaves the list.
      if (e.items.length)
        void toMain({ kind: "undo", entry: e }).catch((err) => console.warn(`couldn't hand the undo to the main window: ${errText(err)}`));
      return;
    }
    const entry = this.history.push(e);
    if (!entry) {
      // Can't be undone: keep a stop, so Ctrl+Z says so rather than undoing the one before.
      this.history.push({ kind: "none", label: e.label, items: [] });
      return this.notify(e.label, "info");
    }
    if (done) this.undoDone.set(entry, done);
    this.notify(e.label, "info", { label: "Undo", run: () => void this.undo(entry.id) }, false, {
      undoId: entry.id,
      timeoutMs: UNDO_NOTICE_MS,
    });
  }

  /** Undoes entry `id` (a notice's Undo button), or the newest (Ctrl+Z). */
  undo(id?: number): Promise<void> {
    // Taken now, so repeated Ctrl+Z takes successive entries; undone one at a time.
    const entry = id == null ? this.history.pop() : this.history.take(id);
    if (!entry) {
      if (id == null) this.notify("Nothing to undo.", "info");
      return Promise.resolve();
    }
    this.notices = this.notices.filter((n) => n.undoId !== entry.id);
    if (entry.kind === "none") {
      this.notify(`That can't be undone: ${entry.label}`, "info");
      return Promise.resolve();
    }
    return this.undoQueue(() => this.undoEntry(entry));
  }

  private async undoEntry(entry: UndoEntry): Promise<void> {
    const done = this.undoDone.get(entry);
    if (done && !(await done)) {
      this.notify(`Nothing to undo: "${entry.label}" didn't go through.`, "info");
      return;
    }
    try {
      if (entry.kind === "move") {
        for (const [folderId, ids] of groupByFolder(entry.items)) await api.moveMessages(ids, folderId);
      } else if (entry.kind !== "none") {
        const { toTrue, toFalse } = groupByPrevious(entry.items);
        const read = entry.kind === "read";
        for (const [ids, value] of [[toTrue, true], [toFalse, false]] as const) {
          if (!ids.length) continue;
          this.patchLocal(ids, read ? { isRead: value } : { isFlagged: value });
          await (read ? api.markRead(ids, value) : api.setFlagged(ids, value));
        }
      }
      this.notify(`Undone: ${entry.label}`, "info");
    } catch (e) {
      this.notify(`Couldn't undo: ${errText(e)}`);
    }
    void this.refreshList();
    void this.refreshFolders();
    // Search results aren't the folder list: run the search again to show what came back.
    if (this.searchResults) void this.runSearch();
  }

  /** Deletes to Trash with undo; messages already in Trash are deleted for good, after asking. */
  deleteIds(ids: number[]) {
    if (!ids.length) return;
    const items = this.sourceItems(ids);
    const { permanent, toTrash } = splitTrash(items, (fid) => this.folderById.get(fid)?.role === "trash");
    // Ids with no known folder (not loaded, no open folder) go to the engine as before,
    // which bins them by where they are; they just get no undo.
    const forGood = new Set(permanent);
    const rest = ids.filter((id) => !forGood.has(id));
    if (rest.length) {
      this.removeLocal(rest);
      const done = this.run("Couldn't delete", api.deleteMessages(rest));
      const binned = new Set(toTrash);
      const undoable = completeItems(items.filter((i) => binned.has(i.id)), rest.length);
      this.recordUndo({ kind: "move", label: `Deleted ${countLabel(rest.length)}.`, items: undoable }, done);
    }
    if (!permanent.length) return;
    const n = permanent.length;
    this.dialog = {
      kind: "confirm",
      title: "Delete Permanently",
      message: `Permanently delete ${countLabel(n)}? This can't be undone.`,
      confirmLabel: "Delete",
      danger: true,
      onConfirm: () => {
        this.removeLocal(permanent);
        this.history.forget(permanent);
        this.recordUndo({ kind: "move", label: `Deleted ${countLabel(n)} for good.`, items: [] });
        void this.run("Couldn't delete", api.deleteMessages(permanent));
      },
    };
  }

  archiveIds(ids: number[]) {
    if (!ids.length) return;
    if (this.currentFolder?.role === "archive") return this.notify("These items are already in Archive.", "info");
    const items = completeItems(this.sourceItems(ids), ids.length);
    this.removeLocal(ids);
    const done = this.run("Couldn't archive", api.archiveMessages(ids));
    this.recordUndo({ kind: "move", label: `Archived ${countLabel(ids.length)}.`, items }, done);
  }

  moveIds(ids: number[], folderId: number) {
    if (!ids.length) return;
    if (this.folderSel === folderId) return;
    const f = this.folderById.get(folderId);
    // To another account the engine uploads a copy and deletes the original once it has
    // landed, with a new id there, so a move with any of those can't be undone.
    const sameAccount = this.sourceItems(ids).filter((i) => this.folderById.get(i.fromFolderId)?.accountId === f?.accountId);
    const items = completeItems(sameAccount, ids.length);
    this.removeLocal(ids);
    this.rememberMoveTarget(folderId);
    const done = this.run(`Couldn't move to ${f?.name ?? "that folder"}`, api.moveMessages(ids, folderId));
    this.recordUndo({ kind: "move", label: `Moved ${countLabel(ids.length)} to ${f ? folderName(f) : "another folder"}.`, items }, done);
  }

  /** Junk (or Not Junk when already in Junk Email). */
  junkSelection() {
    const ids = this.effectiveIds();
    if (!ids.length) return;
    const byAccount = new Map<number, number[]>();
    // Ids that aren't loaded (a whole-folder selection) are in the open folder's account.
    const accountOf = new Map(this.shown.map((m) => [m.id, m.accountId]));
    for (const id of ids) {
      const acc = accountOf.get(id) ?? this.currentFolder?.accountId;
      if (acc == null) continue;
      const list = byAccount.get(acc);
      if (list) list.push(id);
      else byAccount.set(acc, [id]);
    }
    const notJunk = this.currentFolder?.role === "junk";
    const items = this.sourceItems(ids);
    this.removeLocal(ids);
    const moved = new Set<number>();
    const calls: Promise<boolean>[] = [];
    for (const [acc, list] of byAccount) {
      const target = this.folders.find((f) => f.accountId === acc && f.role === (notJunk ? "inbox" : "junk"));
      if (!target) continue;
      list.forEach((id) => moved.add(id));
      calls.push(this.run("Couldn't move", api.moveMessages(list, target.id)));
    }
    if (!moved.size) return;
    const where = notJunk ? "the Inbox" : "Junk Email";
    const done = Promise.all(calls).then((oks) => oks.every(Boolean));
    this.recordUndo(
      { kind: "move", label: `Moved ${countLabel(moved.size)} to ${where}.`, items: completeItems(items.filter((i) => moved.has(i.id)), moved.size) },
      done,
    );
  }

  async deleteFromSender(folderId: number, email: string, name: string, alsoFuture: boolean) {
    const ids = this.shown.filter((m) => m.folderId === folderId && m.fromEmail.toLowerCase() === email.toLowerCase()).map((m) => m.id);
    const items = this.sourceItems(ids);
    this.removeLocal(ids);
    try {
      const n = await api.deleteFromSender(folderId, email, alsoFuture);
      const future = alsoFuture ? " Future mail from them will go straight to Deleted Items." : "";
      const text = `Deleted ${countLabel(n)} from ${name}.${future}`;
      // Undo only when every message it deleted was in the list; otherwise it would bring
      // back some and not others. In Trash they're deleted for good, so no undo there. The
      // rule for future mail stays either way.
      const inTrash = this.folderById.get(folderId)?.role === "trash";
      if (inTrash) this.history.forget(ids);
      this.recordUndo({ kind: "move", label: text, items: !inTrash && n === items.length ? items : [] });
    } catch (e) {
      this.notify(`Couldn't delete mail from ${name}: ${errText(e)}`);
      void this.refreshList();
    }
  }

  markFolderRead(folderId: number) {
    if (this.folderSel === folderId) this.patchLocal(this.messages.map((m) => m.id), { isRead: true });
    else this.folders = this.folders.map((f) => (f.id === folderId ? { ...f, unread: 0 } : f));
    void this.run("Couldn't mark the folder as read", api.markFolderRead(folderId));
  }

  syncNow(accountId: number | null) {
    void this.run("Send/Receive failed", api.syncNow(accountId));
  }

  // ---- Folder management -------------------------------------------------------------
  // These go to the server straight away (not local-first); failures show in the infobar.

  /** The folder being renamed inline in the folder pane, and in which copy of its row. */
  renaming = $state<{ id: number; inFavourites: boolean } | null>(null);

  /** New Folder (Ctrl+Shift+E). `parent` defaults to the selected folder; null with an
   *  `accountId` makes a top-level folder in that account. */
  newFolder(parent: Folder | null = this.currentFolder, accountId?: number) {
    const acc = parent?.accountId ?? accountId ?? this.currentAccountId;
    if (acc == null) {
      this.notify("Add an account before creating folders.", "info");
      return;
    }
    this.dialog = { kind: "newFolder", accountId: acc, parentId: parent?.accountId === acc ? parent.id : null };
  }

  /** Resolves to the new folder, or null if the server refused (the reason is shown). */
  async createFolder(accountId: number, parentId: number | null, name: string): Promise<Folder | null> {
    try {
      const f = await api.createFolder(accountId, parentId, name);
      const parent = parentId == null ? null : this.folderById.get(parentId);
      this.folders = [...this.folders.filter((x) => x.id !== f.id), f];
      this.reveal(parent ? [parent.id] : [], accountId);
      return f;
    } catch (e) {
      this.notify(`Couldn't create the folder: ${errText(e)}`);
      return null;
    }
  }

  /** Inline rename in the folder pane (F2 in Outlook; here from the menu or ribbon). */
  startRename(f: Folder, inFavourites = false) {
    if (!folderEditable(f)) return;
    if (this.folderPaneCollapsed) this.setSetting("folderPane.collapsed", "false");
    if (!inFavourites) this.reveal(folderAncestors(this.folders, f).map((p) => p.id), f.accountId);
    this.renaming = { id: f.id, inFavourites };
  }

  /** Shows the new name at once and puts the old one back if the server refuses. */
  async renameFolder(f: Folder, name: string) {
    this.renaming = null;
    const trimmed = name.trim();
    if (!trimmed || trimmed === f.name) return;
    this.folders = this.folders.map((x) => (x.id === f.id ? { ...x, name: trimmed } : x));
    try {
      await api.renameFolder(f.id, trimmed);
    } catch (e) {
      this.notify(`Couldn't rename "${f.name}": ${errText(e)}`);
      void this.refreshFolders();
    }
  }

  confirmDeleteFolder(f: Folder) {
    if (!folderEditable(f)) return;
    this.dialog = {
      kind: "confirm",
      title: "Delete Folder",
      message: `Delete "${f.name}" and everything in it? This can't be undone.`,
      confirmLabel: "Delete",
      danger: true,
      onConfirm: () => this.deleteFolder(f),
    };
  }

  async deleteFolder(f: Folder) {
    const wasOpen = this.folderSel === f.id;
    try {
      await api.deleteFolder(f.id);
    } catch (e) {
      this.notify(`Couldn't delete "${f.name}": ${errText(e)}`);
      return;
    }
    this.folders = this.folders.filter((x) => x.id !== f.id);
    if (this.favourites.includes(f.id)) this.toggleFavourite(f.id);
    if (wasOpen) {
      const inbox = this.folders.find((x) => x.accountId === f.accountId && x.role === "inbox");
      if (inbox) await this.openFolder(inbox.id);
    }
  }

  /** "Download this folder" / "Stop downloading this folder" (Gmail's All Mail and other
   *  folders that repeat the rest aren't downloaded by default). */
  async setFolderDownload(f: Folder, download: boolean) {
    this.folders = this.folders.map((x) =>
      x.id === f.id ? { ...x, notDownloaded: !download, ...(download ? {} : { unread: 0, total: 0 }) } : x,
    );
    if (!download && this.folderSel === f.id) {
      this.messages = [];
      this.listVersion++;
      this.selection = new Set();
      this.focusId = null;
      this.detail = null;
    }
    try {
      await api.setFolderDownload(f.id, download);
      if (download) this.notify(`${folderName(f)} will be downloaded with your other folders.`, "info");
    } catch (e) {
      this.notify(`Couldn't change whether ${folderName(f)} is downloaded: ${errText(e)}`);
      void this.refreshFolders();
    }
  }

  /** Expands the account and these folders in the folder pane. */
  private reveal(folderIds: number[], accountId: number) {
    const keys = [`a:${accountId}`, ...folderIds.map((id) => `f:${id}`)];
    if (!keys.some((k) => this.closedNodes.has(k))) return;
    const s = new Set(this.closedNodes);
    keys.forEach((k) => s.delete(k));
    this.setSetting("folderPane.closedNodes", JSON.stringify([...s]));
  }

  recentMoves = $derived(parseJson<number[]>(this.settings["move.recent"], []));
  private rememberMoveTarget(id: number) {
    const list = [id, ...this.recentMoves.filter((x) => x !== id)].slice(0, 6);
    this.setSetting("move.recent", JSON.stringify(list));
  }

  // ---- Compose ---------------------------------------------------------------------

  newMail() {
    void this.run("Couldn't open a new message", api.openComposer({ kind: "new", accountId: this.currentAccountId, to: [] }));
  }

  reply(all: boolean) {
    const id = this.focusId;
    if (id == null) return;
    void this.run("Couldn't open the reply", api.openComposer({ kind: "reply", messageId: id, all }));
  }

  forward() {
    const id = this.focusId;
    if (id == null) return;
    void this.run("Couldn't open the forward", api.openComposer({ kind: "forward", messageId: id }));
  }

  /** Enter / double-click: drafts open in the composer, others in a message window. */
  open(id: number) {
    const m = this.shown.find((x) => x.id === id);
    if (!m) return;
    const inDrafts = this.folderById.get(m.folderId)?.role === "drafts";
    if (m.isDraft || inDrafts) {
      void this.run("Couldn't open the draft", api.openComposer({ kind: "editDraft", messageId: id }));
      return;
    }
    if (!m.isRead) this.markRead([id], true, false);
    this.showMessage(id);
  }

  /** A message in a window of its own (desktop), or in a dialog over this window. */
  showMessage(id: number) {
    if (messageWindows) void this.run("Couldn't open the message", api.openMessageWindow(id));
    else this.dialog = { kind: "message", id };
  }

  // ---- Snooze ----------------------------------------------------------------------

  async refreshSnoozes() {
    try {
      const list = await api.listSnoozes();
      this.snoozes = new Map(list.map((s) => [s.messageId, s]));
    } catch {
      /* keeps the last known; the next change tries again */
    }
  }

  /** When a message waiting in Snoozed comes back (Unix seconds), or null. */
  snoozedUntil(id: number): number | null {
    const s = this.snoozes.get(id);
    return s && s.wokenAt == null ? s.wakeAt : null;
  }

  /** True for a message lately back in the Inbox from snooze. */
  backFromSnooze(id: number): boolean {
    return this.snoozes.get(id)?.wokenAt != null;
  }

  /** Snooze ▾ and the right-click Snooze: the quick picks, then Choose a date and time. */
  snoozeMenuItems(ids: number[]): MenuItem[] {
    const items: MenuItem[] = snoozePicks().map((p) => ({
      label: p.label,
      shortcut: pickHint(p.at),
      icon: "clock",
      action: () => this.snoozeIds(ids, p.at),
    }));
    items.push(
      { separator: true },
      { label: "Choose a date and time…", icon: "calendar", action: () => (this.dialog = { kind: "snoozeUntil", ids }) },
    );
    return items;
  }

  /** Snoozes messages until `until` (Unix seconds): out of the list at once, back unread then. */
  snoozeIds(ids: number[], until: number) {
    if (!ids.length) return;
    if (this.currentFolder?.role === "snoozed") {
      // Already there: only the time changes.
      const m = new Map(this.snoozes);
      for (const id of ids) {
        const s = m.get(id);
        if (s) m.set(id, { ...s, wakeAt: until, wokenAt: null });
      }
      this.snoozes = m;
    } else this.removeLocal(ids);
    const n = ids.length;
    const what = n === 1 ? "" : `${n} messages `;
    void this.run(
      "Couldn't snooze",
      api.snoozeMessages(ids, until).then(() => {
        this.notify(`Snoozed ${what}until ${whenShort(until)}. ${n === 1 ? "It" : "They"}'ll come back to the Inbox then.`, "info");
        return this.refreshSnoozes();
      }),
    );
  }

  /** Back to the Inbox now. */
  unsnoozeIds(ids: number[]) {
    if (!ids.length) return;
    if (this.currentFolder?.role === "snoozed") this.removeLocal(ids);
    void this.run("Couldn't unsnooze", api.unsnoozeMessages(ids).then(() => this.refreshSnoozes()));
  }

  // ---- Outbox (Send Later) ----------------------------------------------------------

  private outboxToken = 0;

  async refreshOutbox() {
    const token = ++this.outboxToken;
    try {
      const list = await api.listOutbox();
      if (token !== this.outboxToken) return;
      this.outbox = list;
      if (this.outboxSel != null && !this.outboxShown.some((o) => o.id === this.outboxSel)) {
        this.outboxSel = this.outboxShown[0]?.id ?? null;
      }
    } catch (e) {
      this.notify(`Couldn't load the Outbox: ${errText(e)}`);
    }
  }

  /** Opens one account's Outbox (or every account's). */
  openOutbox(accountId: number | null) {
    this.outboxAccount = accountId;
    void this.openFolder("outbox");
  }

  sendScheduledNow(id: number) {
    void this.run("Couldn't send it now", api.sendScheduledNow(id).then(() => this.refreshOutbox()));
  }

  /** Back to Drafts and into a composer window; it won't go by itself any more. */
  editScheduled(id: number) {
    void this.run("Couldn't open it", api.editScheduled(id).then(() => this.refreshOutbox()));
  }

  confirmCancelScheduled(item: OutboxItem) {
    const subject = item.subject.trim() || "(no subject)";
    this.dialog = {
      kind: "confirm",
      title: "Don't Send",
      message: `Take “${subject}” out of the Outbox without sending it? It's deleted, not kept as a draft.`,
      confirmLabel: "Don't Send",
      danger: true,
      onConfirm: async () => {
        try {
          await api.cancelScheduled(item.id);
        } catch (e) {
          this.notify(`Couldn't take it out of the Outbox: ${errText(e)}`);
        }
        await this.refreshOutbox();
      },
    };
  }

  // ---- Search ----------------------------------------------------------------------

  private searchTimer: ReturnType<typeof setTimeout> | null = null;
  private searchToken = 0;

  setSearch(text: string) {
    this.searchText = text;
    if (this.searchTimer) clearTimeout(this.searchTimer);
    if (!text.trim()) {
      this.clearSearch();
      return;
    }
    this.searchTimer = setTimeout(() => void this.runSearch(), 150);
  }

  setSearchScope(scope: SearchScope) {
    this.searchScope = scope;
    if (this.searchText.trim()) void this.runSearch();
  }

  async runSearch() {
    const text = this.searchText.trim();
    if (!text) return;
    const token = ++this.searchToken;
    this.searching = true;
    const scope = this.searchScope;
    try {
      const res = await api.search({
        text,
        accountId: scope === "all" || this.folderSel === "unified" ? null : this.currentAccountId,
        folderId: scope === "folder" && typeof this.folderSel === "number" ? this.folderSel : null,
        from: null,
        since: null,
        until: null,
        limit: 1000,
      });
      if (token !== this.searchToken) return;
      const first = this.searchResults === null;
      this.searchResults = res;
      if (first) {
        this.selection = new Set();
        this.focusId = null;
        this.detail = null;
        if (res[0]) this.selectOnly(res[0].id, { markRead: false });
      } else this.pruneSelection();
    } catch (e) {
      this.notify(`Search failed: ${errText(e)}`);
    } finally {
      if (token === this.searchToken) this.searching = false;
    }
  }

  clearSearch() {
    if (this.searchTimer) clearTimeout(this.searchTimer);
    this.searchToken++;
    this.searchText = "";
    this.searching = false;
    if (this.searchResults) {
      this.searchResults = null;
      this.selection = new Set();
      this.focusId = null;
      this.detail = null;
      const first = this.orderIds[0];
      if (first != null) this.selectOnly(first, { markRead: false });
    }
  }

  // ---- Notices, menus ----------------------------------------------------------------

  private noticeId = 0;
  /** An info notice without an action goes by itself after a few seconds, unless `sticky`.
   *  `timeoutMs` makes any notice go after that long, action or not (the Undo notices). */
  notify(
    text: string,
    kind: Notice["kind"] = "warning",
    action?: Notice["action"],
    sticky = false,
    more: Pick<Notice, "secondary" | "onClose" | "undoId"> & { timeoutMs?: number } = {},
  ) {
    const id = ++this.noticeId;
    const { timeoutMs, ...rest } = more;
    const keep = (n: Notice) => n.text !== text && !(rest.undoId != null && n.undoId != null);
    this.notices = trimNotices([...this.notices.filter(keep), { id, text, kind, action, ...rest }], 3);
    if (timeoutMs != null) setTimeout(() => this.dismiss(id), timeoutMs);
    else if (kind === "info" && !action && !sticky) setTimeout(() => this.dismiss(id), 7000);
  }

  dismiss(id: number) {
    this.notices = this.notices.filter((n) => n.id !== id);
  }

  openMenu(x: number, y: number, items: MenuItem[], minWidth?: number) {
    this.menu = { x, y, items, minWidth };
  }

  /** Open a menu under an element (ribbon drop-downs). */
  openMenuAt(el: Element, items: MenuItem[], minWidth?: number) {
    const r = el.getBoundingClientRect();
    this.menu = { x: r.left, y: r.bottom + 2, items, minWidth: minWidth ?? Math.max(r.width, 180) };
  }

  /** Folder picker items (for Move ▾). */
  folderMenuItems(onPick: (f: Folder) => void, accountId: number | null): MenuItem[] {
    const items: MenuItem[] = [];
    const recent = this.recentMoves.map((id) => this.folderById.get(id)).filter((f): f is Folder => !!f && f.accountId === accountId);
    for (const f of recent) items.push({ label: f.name, icon: folderIcon(f), action: () => onPick(f) });
    if (recent.length) items.push({ separator: true });
    return items;
  }

  destroy() {
    this.unlisten?.();
  }
}

export function folderIcon(f: Folder): string {
  switch (f.role) {
    case "inbox":
      return "inbox";
    case "drafts":
      return "drafts";
    case "sent":
      return "sent";
    case "trash":
      return "delete";
    case "junk":
      return "junk";
    case "archive":
      return "archive";
    case "snoozed":
      return "snooze";
    default:
      return "folder";
  }
}

/** Display name for a folder as Outlook shows it. */
export function folderName(f: Folder) {
  return f.role === "inbox" ? "Inbox" : f.name;
}

export const app = new AppState();
