// Settings sync state for the UI. The Rust side (src-tauri/src/sync_commands.rs) runs the
// passes in the background, end-to-end encrypted; this keeps what File > Office Account and
// the account lists show: the cached status from the last pass (no network), which accounts
// are ticked to sync, and the OAuth accounts a pull added that still need signing in here.
//
// Network trouble is only ever a quiet status line (statusLine), never an error dialog.

import * as api from "./api";
import { app } from "./stores.svelte";
import { davState } from "./dav.svelte";
import { thisDevice, ThisDevice } from "./mobile.svelte";
import type { RemoveScope, SyncAccount, SyncEvent, SyncStatusView } from "./types";

export const sync = $state({
  status: null as SyncStatusView | null,
  /** Every account with whether it is ticked to sync. */
  accounts: [] as SyncAccount[],
  /** Local ids of OAuth accounts a pull added: they need signing in on this computer. */
  signIn: [] as number[],
  /** "Sync now" is running. */
  running: false,
});

/** Used when the UI can't read the computer's name; never sent blank. */
export const DEFAULT_DEVICE = "This computer";
export const deviceLabel = (typed: string) => typed.trim() || DEFAULT_DEVICE;

export const PASSPHRASE_MIN = 10;

/** Sync is on for this computer: signed in and not switched off. */
export const syncOn = () => !!sync.status?.enabled && !!sync.status.signedIn;

function apply(e: SyncEvent) {
  sync.status = e.status;
  if (e.report?.needsSignIn.length) {
    sync.signIn = [...new Set([...sync.signIn, ...e.report.needsSignIn])];
  }
  // What came in from another computer shows now, not after a restart.
  if (e.report && e.report.pulled > 0) {
    void app.reloadAfterPull();
    if (davState.loaded) void davState.refresh();
  }
  void refreshAccounts();
}

export async function refreshStatus() {
  try {
    sync.status = await api.syncStatus();
    await refreshAccounts();
  } catch (e) {
    console.warn("couldn't read the sync status:", e);
  }
}

async function refreshAccounts() {
  try {
    sync.accounts = await api.syncAccounts();
  } catch (e) {
    console.warn("couldn't read the synced accounts:", e);
  }
}

let started = false;

/** Reads the status and follows the `settings-sync` event. The main window calls it at start;
 *  safe to call from every user. */
export function startSyncState() {
  if (started) return;
  started = true;
  void refreshStatus();
  void api.onSettingsSync(apply);
}

/** Whether this account is ticked to sync (unknown accounts are not). */
export const isSynced = (kind: "mail" | "dav", id: number) =>
  sync.accounts.some((a) => a.kind === kind && a.id === id && a.synced);

export async function setSynced(kind: "mail" | "dav", id: number, synced: boolean) {
  await api.syncSetAccountSynced(kind, id, synced);
  await refreshAccounts();
}

/** The user has dealt with an account that needed signing in. */
export function signedInHere(id: number) {
  sync.signIn = sync.signIn.filter((x) => x !== id);
}

/** Runs a pass now. A failure to reach the server comes back as the status, not a throw. */
export async function syncNow() {
  if (sync.running) return;
  sync.running = true;
  try {
    const report = await api.syncSettingsNow();
    await refreshStatus();
    if (report.needsSignIn.length) sync.signIn = [...new Set([...sync.signIn, ...report.needsSignIn])];
  } finally {
    sync.running = false;
  }
}

/** Removing this account asks "this computer or all my computers?" */
export const askScope = (kind: "mail" | "dav", id: number) => syncOn() && isSynced(kind, id);

export type { RemoveScope };

// ---- Wording ----------------------------------------------------------------------

const DATE: Intl.DateTimeFormatOptions = { day: "numeric", month: "long", year: "numeric" };

/** "9 November 2026" from the server's ISO date, or "" if it isn't a date. */
export function longDate(iso: string | null): string {
  const t = iso ? Date.parse(iso) : NaN;
  return Number.isNaN(t) ? "" : new Date(t).toLocaleDateString(undefined, DATE);
}

export type SyncTone = "ok" | "warn" | "quiet";

/** The headline state of the space. Reads the cached state, which stays right between passes. */
export function stateLine(s: SyncStatusView): { label: string; detail: string; tone: SyncTone } {
  if (s.needsSignIn || s.status.state === "signInAgain") {
    return { label: "Signed out", detail: `Enter your passphrase again to carry on syncing on ${thisDevice}.`, tone: "warn" };
  }
  if (s.state === "lapsed") {
    const on = longDate(s.deleteAt);
    return {
      label: "Lapsed",
      detail: `Your synced settings will be deleted${on ? ` on ${on}` : ""} unless you renew. ${ThisDevice} can still read them, but changes aren't saved.`,
      tone: "warn",
    };
  }
  if (s.state === "paused") {
    return { label: "Payment problem", detail: "Syncing is paused until the payment goes through. Nothing has been deleted.", tone: "warn" };
  }
  if (!s.enabled) return { label: `Paused on ${thisDevice}`, detail: "Turn it back on to carry on syncing.", tone: "quiet" };
  return { label: "Active", detail: "", tone: "ok" };
}

/** The quiet line under the state: when it last synced, or why it couldn't. */
export function lastLine(s: SyncStatusView): string {
  const st = s.status;
  if (st.state === "offline") return `Couldn't reach the sync server, will try again. ${when(s.lastRun, "Last synced")}`.trim();
  if (st.state === "error" || s.lastError) return `The last sync didn't finish: ${s.lastError ?? (st.state === "error" ? st.message : "")}`;
  return when(s.lastRun, "Last synced") || "Not synced yet.";
}

function when(ms: number | null, prefix: string): string {
  if (ms == null) return "";
  const mins = Math.floor((Date.now() - ms) / 60_000);
  if (mins < 1) return `${prefix} just now.`;
  if (mins < 60) return `${prefix} ${mins} ${mins === 1 ? "minute" : "minutes"} ago.`;
  return `${prefix} ${new Date(ms).toLocaleString(undefined, { day: "numeric", month: "short", hour: "2-digit", minute: "2-digit" })}.`;
}

