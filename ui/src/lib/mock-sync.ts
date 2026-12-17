// In-browser mock of the settings-sync commands (api.ts). Fictional data only. The URL picks
// the starting state: ?sync=on (default off), ?sync=lapsed, ?sync=paused, ?sync=offline, ?sync=signin.
// ?syncpull=1 makes each "Sync now" pull a change from "another computer" (the theme flips),
// and window.mockSyncPull({ key: value }) pulls any settings; both send a report with
// pulled > 0, as a real pass would. ?synccreate=unsaved makes a new space that this computer
// couldn't keep the sign-in for.

import type { Account, SyncAccount, SyncDevice, SyncEvent, SyncReport, SyncStatusView } from "./types";
import type { DavAccount } from "./types-dav";

const params = typeof location !== "undefined" ? new URLSearchParams(location.search) : new URLSearchParams();
const mode = params.get("sync") ?? "off";
const on = mode !== "off";
const now = () => Date.now();

const ago = (mins: number) => new Date(now() - mins * 60_000).toISOString();

const st: SyncStatusView = {
  enabled: on && mode !== "signin",
  signedIn: on,
  needsSignIn: mode === "signin",
  email: on ? "alex@example.com" : null,
  deviceLabel: on ? "Laptop" : null,
  state: on ? (mode === "lapsed" ? "lapsed" : mode === "paused" ? "paused" : "active") : null,
  deleteAt: mode === "lapsed" ? new Date(now() + 12 * 86_400_000).toISOString() : null,
  lastRun: on ? now() - 4 * 60_000 : null,
  lastError: null,
  licence: on && mode !== "lapsed" ? { linked: true, keyHint: "ABCD" } : { linked: false, keyHint: null },
  bytesUsed: 48_200,
  limits: { maxBytes: 5_000_000, maxBlobBytes: 1_000_000, maxItemsPerApp: 500, maxSessions: 10 },
  status: mode === "offline" ? { state: "offline", message: "No connection" } : mode === "signin" ? { state: "signInAgain" } : on ? { state: "synced", at: now() - 4 * 60_000 } : { state: "off" },
};
if (!on) st.licence = null;

let devices: SyncDevice[] = [
  { id: "d1", deviceLabel: "Laptop", createdAt: ago(60 * 24 * 40), lastSeenAt: ago(1), current: true },
  { id: "d2", deviceLabel: "Desktop", createdAt: ago(60 * 24 * 12), lastSeenAt: ago(95), current: false },
];
let exclusions = [{ itemId: "mail:3", label: "robin@example.org" }];
const synced = new Set<string>();
let seeded = !on;
const listeners = new Set<(e: SyncEvent) => void>();

const emit = (report: SyncReport | null = null) => {
  const e: SyncEvent = { status: { ...st }, report };
  for (const l of listeners) l(e);
};
const wait = (ms: number) => new Promise((r) => setTimeout(r, ms));
const RECOVERY = "OTLK-7K3Q-M9XD-4WPA-2HTF-8RBN-6CJE-YV5G";

/** Writes `changes` into the mock's settings as if pulled from another computer, then sends
 *  the event a pass that pulled them would. */
export async function mockSyncPull(changes: Record<string, string>): Promise<void> {
  const { mockInvoke } = await import("./mock");
  for (const [key, value] of Object.entries(changes)) await mockInvoke("set_setting", { key, value });
  st.lastRun = now();
  st.status = { state: "synced", at: now() };
  const n = Object.keys(changes).length;
  emit({ pulled: n, pushed: 0, conflicts: 0, removedAccounts: [], keptAccounts: [], needsSignIn: [], status: st.status });
}
if (typeof window !== "undefined") (window as unknown as { mockSyncPull: typeof mockSyncPull }).mockSyncPull = mockSyncPull;

export function mockSyncListen(h: (e: SyncEvent) => void): () => void {
  listeners.add(h);
  return () => listeners.delete(h);
}

function becomeSignedIn(email: string, label: string) {
  st.email = email;
  st.deviceLabel = label;
  st.enabled = st.signedIn = true;
  st.needsSignIn = false;
  st.state = "active";
  st.lastRun = now();
  st.status = { state: "synced", at: now() };
}

/** Returns undefined for commands that aren't sync's. */
export async function mockSyncInvoke(cmd: string, args: Record<string, any>): Promise<unknown> {
  switch (cmd) {
    case "sync_status":
      return { ...st };
    case "sync_create":
      await wait(500);
      becomeSignedIn(args.email, args.deviceLabel);
      st.licence = { linked: !!args.licenceKey, keyHint: String(args.licenceKey).slice(-4) || null };
      setTimeout(() => emit(), 50);
      if (params.get("synccreate") === "unsaved") {
        Object.assign(st, { enabled: false, signedIn: false, email: null, deviceLabel: null, status: { state: "off" } });
        return { recoveryText: RECOVERY, signInError: "the keychain is locked" };
      }
      return { recoveryText: RECOVERY, signInError: null };
    case "sync_sign_in":
    case "sync_recover": {
      await wait(500);
      if (args.passphrase === "wrong") throw "That email or passphrase isn't right.";
      becomeSignedIn(args.email, args.deviceLabel);
      setTimeout(
        () => emit({ pulled: 3, pushed: 0, conflicts: 0, removedAccounts: [], keptAccounts: [], needsSignIn: [], status: st.status }),
        600,
      );
      return null;
    }
    case "sync_change_passphrase":
      if (args.current === "wrong") throw "That isn't your current passphrase.";
      return null;
    case "sync_new_recovery_key":
      if (args.passphrase === "wrong") throw "That isn't your passphrase.";
      return RECOVERY;
    case "sync_link_licence":
      st.licence = { linked: true, keyHint: String(args.licenceKey).trim().slice(-4) };
      st.state = "active";
      st.deleteAt = null;
      emit();
      return null;
    case "sync_devices":
      return devices.map((d) => ({ ...d }));
    case "sync_revoke_device":
      devices = devices.filter((d) => d.id !== args.id);
      return null;
    case "sync_set_enabled":
      st.enabled = !!args.enabled;
      emit();
      return null;
    case "sync_settings_now": {
      await wait(700);
      if (params.get("syncpull") === "1") {
        const { mockInvoke } = await import("./mock");
        const settings = await mockInvoke<Record<string, string>>("get_settings", {});
        await mockSyncPull({ "view.theme": settings["view.theme"] === "dark" ? "light" : "dark" });
        return { pulled: 1, pushed: 0, conflicts: 0, removedAccounts: [], keptAccounts: [], needsSignIn: [], status: st.status };
      }
      st.lastRun = now();
      if (st.status.state !== "signInAgain") st.status = { state: "synced", at: now() };
      const report: SyncReport = { pulled: 0, pushed: 1, conflicts: 0, removedAccounts: [], keptAccounts: [], needsSignIn: [], status: st.status };
      emit(report);
      return report;
    }
    case "sync_sign_out":
      Object.assign(st, { enabled: false, signedIn: false, needsSignIn: false, email: null, deviceLabel: null, state: null, licence: null, lastRun: null, status: { state: "off" } });
      synced.clear();
      emit();
      return null;
    case "sync_delete_space":
      Object.assign(st, { enabled: false, signedIn: false, needsSignIn: false, email: null, deviceLabel: null, state: null, licence: null, lastRun: null, status: { state: "off" } });
      synced.clear();
      emit();
      return null;
    case "sync_set_account_synced": {
      const k = `${args.kind}:${args.id}`;
      if (args.synced) synced.add(k);
      else synced.delete(k);
      return null;
    }
    case "sync_accounts": {
      const { mockInvoke } = await import("./mock");
      const { mockDavInvoke } = await import("./mock-dav");
      const mail = await mockInvoke<Account[]>("list_accounts", {});
      const dav = await mockDavInvoke<DavAccount[]>("list_dav_accounts", {});
      if (!seeded) {
        seeded = true;
        // Start with all but the last mail account ticked, and the Nextcloud one.
        for (const a of mail.slice(0, -1)) synced.add(`mail:${a.id}`);
        for (const a of dav) synced.add(`dav:${a.id}`);
      }
      return [
        ...mail.map((a) => ({ kind: "mail" as const, id: a.id, synced: synced.has(`mail:${a.id}`) })),
        ...dav.map((a) => ({ kind: "dav" as const, id: a.id, synced: synced.has(`dav:${a.id}`) })),
      ] satisfies SyncAccount[];
    }
    case "sync_exclusions":
      return exclusions.map((x) => ({ ...x }));
    case "sync_clear_exclusion":
      exclusions = exclusions.filter((x) => x.itemId !== args.itemId);
      return null;
    default:
      return undefined;
  }
}
