// Nextcloud (DAV) state shared by People, Tasks, the To-Do Bar and Options: accounts,
// collections and a revision counter that views watch to reload their items. Engine
// events are coalesced, so a burst of changes reloads once.

import * as dav from "./api-dav";
import type { Collection, DavAccount, DavEvent } from "./types-dav";
import type { RemoveScope, SyncState } from "./types";
import { app } from "./stores.svelte";
import { errText } from "./format";

class DavState {
  accounts = $state.raw<DavAccount[]>([]);
  collections = $state.raw<Collection[]>([]);
  /** True once the first load has finished (so empty states don't flash). */
  loaded = $state(false);
  /** Bumped (debounced) whenever items in any collection change. */
  rev = $state(0);
  sync = $state.raw<Record<number, SyncState>>({});

  addressBooks = $derived(this.collections.filter((c) => c.kind === "addressBook"));
  taskLists = $derived(this.collections.filter((c) => c.kind === "calendar" && c.supportsTasks));
  calendars = $derived(this.collections.filter((c) => c.kind === "calendar" && c.supportsEvents));
  byId = $derived(new Map(this.collections.map((c) => [c.id, c])));
  syncing = $derived(Object.values(this.sync).some((s) => s.state === "syncing"));

  private started = false;
  private unlisten: (() => void) | null = null;
  private timer: ReturnType<typeof setTimeout> | null = null;

  /** Loads accounts and collections and subscribes to engine events; safe to call often. */
  ensure() {
    if (this.started) return;
    this.started = true;
    void this.refresh();
    dav
      .onDavEvent((e) => this.onEvent(e))
      .then((u) => (this.unlisten = u))
      .catch((e) => app.notify(`Live Nextcloud updates are unavailable: ${errText(e)}`));
  }

  async refresh() {
    try {
      const [accounts, collections] = await Promise.all([dav.listDavAccounts(), dav.listCollections()]);
      this.accounts = accounts;
      this.collections = collections;
    } catch (e) {
      app.notify(`Couldn't load your Nextcloud accounts: ${errText(e)}`);
    } finally {
      this.loaded = true;
    }
  }

  private onEvent(e: DavEvent) {
    switch (e.type) {
      case "collectionsChanged":
      case "collectionListChanged":
        this.schedule();
        break;
      case "syncStatus":
        this.sync = { ...this.sync, [e.davAccountId]: e.status };
        if (e.status.state === "error") app.notify(`Nextcloud: ${e.status.message}`);
        break;
      case "changeFailed":
        app.notify(e.message);
        this.schedule();
        break;
      case "reminder":
        app.notify(`Reminder: ${e.title}`, "info");
        break;
    }
  }

  /** Coalesces events: one reload (and one rev bump) per 250 ms burst. */
  private schedule() {
    if (this.timer) clearTimeout(this.timer);
    this.timer = setTimeout(async () => {
      this.timer = null;
      // Counts change with items too, so the collections are always reloaded.
      await this.refresh();
      this.rev++;
    }, 250);
  }

  /** Apply a local change at once and reload soon after (for the UI's own writes). */
  touched() {
    this.schedule();
  }

  async setVisible(id: number, visible: boolean) {
    this.collections = this.collections.map((c) => (c.id === id ? { ...c, visible } : c));
    try {
      await dav.setCollectionVisible(id, visible);
    } catch (e) {
      app.notify(`Couldn't change what's shown: ${errText(e)}`);
      void this.refresh();
    }
  }

  /** Task lists whose tasks are hidden, kept on this computer when the engine has no
   *  per-list task visibility of its own (older engines send no `tasksVisible`). */
  private hiddenTaskLists = $derived(
    new Set((app.settings["tasks.hiddenLists"] ?? "").split(",").filter(Boolean).map(Number)),
  );

  /** Whether a list's tasks show in the To-Do List and To-Do Bar. This is separate from the
   *  calendar's tick in Calendar, so hiding a calendar's events doesn't hide its tasks. */
  tasksShown(c: Collection): boolean {
    return c.tasksVisible ?? !this.hiddenTaskLists.has(c.id);
  }

  async setTasksVisible(id: number, visible: boolean) {
    const hidden = new Set(this.hiddenTaskLists);
    if (visible) hidden.delete(id);
    else hidden.add(id);
    app.setSetting("tasks.hiddenLists", [...hidden].join(","));
    this.collections = this.collections.map((c) => (c.id === id && c.tasksVisible !== undefined ? { ...c, tasksVisible: visible } : c));
    try {
      await dav.setCollectionTasksVisible(id, visible);
    } catch (e) {
      // An engine without the command: the setting above is what counts.
      if (/unknown command|not found/i.test(errText(e))) return;
      app.notify(`Couldn't change what's shown: ${errText(e)}`);
      void this.refresh();
    }
  }

  async syncNow(davAccountId: number | null = null) {
    try {
      await dav.syncDavNow(davAccountId);
    } catch (e) {
      app.notify(`Couldn't sync with Nextcloud: ${errText(e)}`);
    }
  }

  async removeAccount(id: number, scope?: RemoveScope) {
    await dav.removeDavAccount(id, scope);
    await this.refresh();
    this.rev++;
  }

  accountName(davAccountId: number) {
    return this.accounts.find((a) => a.id === davAccountId)?.name ?? "Nextcloud";
  }

  destroy() {
    this.unlisten?.();
  }
}

export const davState = new DavState();

/** Unix seconds for an all-day date: midnight UTC of the local calendar day. */
export function allDayUnix(d: Date) {
  return Date.UTC(d.getFullYear(), d.getMonth(), d.getDate()) / 1000;
}

/** The local calendar day of a task or event time (all-day values are UTC midnights). */
export function localDay(unix: number, allDay: boolean): Date {
  const d = new Date(unix * 1000);
  return allDay ? new Date(d.getUTCFullYear(), d.getUTCMonth(), d.getUTCDate()) : new Date(d.getFullYear(), d.getMonth(), d.getDate());
}

/** yyyy-mm-dd for <input type=date>. */
export function isoDay(d: Date) {
  return `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, "0")}-${String(d.getDate()).padStart(2, "0")}`;
}

export function parseIsoDay(s: string): Date | null {
  const m = /^(\d{4})-(\d{2})-(\d{2})$/.exec(s);
  return m ? new Date(Number(m[1]), Number(m[2]) - 1, Number(m[3])) : null;
}

/** Normalises what the user typed as a Nextcloud address: adds https://, drops
 *  /index.php and anything after it (or after /apps, /remote.php, /login...), and the
 *  trailing slash. Keeps a sub-path install such as https://example.org/nextcloud. */
export function normaliseServerUrl(raw: string): string {
  let s = raw.trim();
  if (!s) return "";
  if (!/^[a-z][a-z0-9+.-]*:\/\//i.test(s)) s = `https://${s}`;
  try {
    const u = new URL(s);
    let path = u.pathname;
    const cut = path.search(/\/(index\.php|remote\.php|status\.php|apps|login|ocs|settings|s)(\/|$)/i);
    if (cut >= 0) path = path.slice(0, cut);
    path = path.replace(/\/+$/, "");
    return `${u.protocol}//${u.host}${path}`;
  } catch {
    return s;
  }
}
