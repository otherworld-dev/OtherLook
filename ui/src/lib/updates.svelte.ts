// Updates and About. The Rust side (src-tauri/src/updates.rs) checks the update feed,
// downloads a newer release, verifies its signature and installs it. A silent check runs soon
// after start and then every 4 hours, unless updates are set to "Don't check". "updates.channel"
// ("stable" or "beta") picks which releases are offered; the Rust side reads it on every check.
//
// "updates.mode" says what happens once an update is downloaded:
// - "auto" (the default): on Windows it installs by itself, quietly, when OtherLook is closed,
//   has been left idle, or the session has been locked a couple of minutes (the Rust side
//   decides when). No infobar: File > Office Account shows a status line and "Restart now".
//   Only if an update has waited 3 days without installing does one infobar offer "Restart
//   now" or "Later" (which puts it off 3 more days); the Rust side decides when (update_nudge).
//   After an unlock or a wake from sleep, the Rust side asks for a check ("update-check-due")
//   if the last one was more than 4 hours ago.
// - "ask": the infobar offers "Restart to update".
// - "off": no automatic checks.
// Settings from before "updates.mode" only have "updates.auto" ("false" turned checks off);
// updateMode() reads them as UpdateMode::from_settings does in Rust.
//
// For the idle install, the main window reports what the Rust side can't see for itself:
// whether an editor or dialog is open, when the user last touched it, and where they are, so
// OtherLook comes back to the same module and folder after the restart. After an update has
// installed, the next start shows a one-off "OtherLook was updated" infobar.
//
// Outside Tauri (the browser preview) nothing is checked.

import { inTauri } from "./api";
import { app, type CalView, type FolderSel, type Section } from "./stores.svelte";
import { errText } from "./format";
import { modal } from "./modal.svelte";
import { people } from "./people.svelte";
import { tasks } from "./tasks.svelte";
import { cal } from "../components/calendar/cal.svelte";

export interface UpdateInfo {
  version: string;
  currentVersion: string;
  notes: string | null;
  date: string | null;
}

export type UpdateMode = "auto" | "ask" | "off";

/** Where the user is, kept across an update's restart. */
interface View {
  section: Section;
  folder: FolderSel | null;
  calView: CalView;
}

interface LaunchInfo {
  updated: { version: string; notes: string | null } | null;
  restore: Partial<View> | null;
  autoInstall: boolean;
}

async function invoke<T>(cmd: string, args?: Record<string, unknown>): Promise<T> {
  const { invoke } = await import("@tauri-apps/api/core");
  return invoke<T>(cmd, args);
}

export const updates = $state({
  version: "",
  checking: false,
  /** A downloaded, verified update waiting to install. */
  ready: null as UpdateInfo | null,
  /** What the last check found, for the backstage page. */
  status: "",
  /** Whether "auto" installs by itself in this build (Windows); elsewhere it asks. */
  autoInstall: false,
  /** "Restart now" has been clicked. */
  installing: false,
});

const FIRST_CHECK_MS = 20_000;
const RECHECK_MS = 4 * 60 * 60 * 1000;
/** How often to ask whether the "update is ready" infobar is due. */
const NUDGE_POLL_MS = 30 * 60 * 1000;

/** The update setting, reading settings from before "updates.mode" as the Rust side does. */
export function updateMode(): UpdateMode {
  const mode = app.settings["updates.mode"]?.trim().toLowerCase();
  if (mode === "auto" || mode === "ask" || mode === "off") return mode;
  return app.settings["updates.auto"]?.trim().toLowerCase() === "false" ? "off" : "auto";
}

export function setUpdateMode(mode: UpdateMode) {
  app.setSetting("updates.mode", mode);
  // Older builds only read this one; keep "Don't check" meaning the same to them.
  app.setSetting("updates.auto", mode === "off" ? "false" : "true");
  if (updates.ready) offer(updates.ready, false);
}

/** Updates install by themselves: automatic mode, where the installer can do that quietly. */
export const installsItself = () => updateMode() === "auto" && updates.autoInstall;

/** The update channel: only "beta" opts in, anything else is the stable channel. */
export const updateChannel = (): "stable" | "beta" =>
  app.settings["updates.channel"]?.trim().toLowerCase() === "beta" ? "beta" : "stable";

export async function loadVersion(): Promise<string> {
  if (updates.version) return updates.version;
  if (!inTauri) return (updates.version = "preview");
  const { getVersion } = await import("@tauri-apps/api/app");
  return (updates.version = await getVersion());
}

/** A downloaded update: in automatic mode a quiet status line (and, if the user asked, a
 *  passing note); otherwise the infobar with "Restart to update". */
function offer(info: UpdateInfo, manual: boolean) {
  updates.ready = info;
  if (installsItself()) {
    updates.status = `OtherLook ${info.version} will install when you close OtherLook, or while you're away from the computer.`;
    if (manual) app.notify(updates.status, "info");
    void nudge();
    return;
  }
  updates.status = `OtherLook ${info.version} has been downloaded and is ready to install.`;
  app.notify(`OtherLook ${info.version} is ready to install.`, "info", {
    label: "Restart to update",
    run: () => void restartToUpdate(),
  });
}

/** Checks for an update. A manual check reports every outcome; the silent one only an update. */
export async function checkForUpdates(manual: boolean) {
  if (!inTauri) {
    if (manual) app.notify("Updates are checked by the installed app, not the browser preview.", "info");
    return;
  }
  if (updates.checking) return;
  if (updates.ready) {
    if (manual) offer(updates.ready, true);
    return;
  }
  updates.checking = true;
  updates.status = "Checking for updates...";
  try {
    const info = await invoke<UpdateInfo | null>("check_for_update");
    if (info) {
      offer(info, manual);
    } else {
      const version = await loadVersion();
      updates.status = `You're up to date: OtherLook ${version} is the latest version.`;
      if (manual) app.notify(updates.status, "info");
    }
  } catch (e) {
    updates.status = errText(e);
    if (manual) app.notify(updates.status);
    else console.warn("update check failed:", e);
  } finally {
    updates.checking = false;
  }
}

/** "Restart now" / "Restart to update": installs and comes back where the user is. The Rust
 *  side refuses while a message is being written or sent, and says why. */
export async function restartToUpdate() {
  if (updates.installing) return;
  updates.installing = true;
  try {
    await invoke<void>("install_update", { ui: report() });
  } catch (e) {
    // On the File page too, which covers the infobar.
    updates.status = errText(e);
    app.notify(`Couldn't install the update: ${errText(e)}`);
  } finally {
    updates.installing = false;
  }
}

/** The one gentle infobar for an update that has waited days to install, if the Rust side
 *  says it's due. "Later" and the close button put it off for another 3 days. */
async function nudge() {
  if (!installsItself()) return;
  try {
    const info = await invoke<UpdateInfo | null>("update_nudge");
    if (!info) return;
    const later = () => invoke<void>("snooze_update_nudge").catch((e) => console.warn("couldn't put off the update:", e));
    app.notify(
      "An OtherLook update is ready. Restart now to finish installing it.",
      "info",
      { label: "Restart now", run: () => void restartToUpdate() },
      true,
      { secondary: { label: "Later", run: () => void later() }, onClose: () => void later() },
    );
  } catch (e) {
    console.warn("couldn't read the update state:", e);
  }
}

// ---- What the main window reports for an idle install -----------------------------

let lastInput = Date.now();

function view(): View {
  return { section: app.section, folder: app.folderSel, calView: app.calView };
}

function report() {
  return {
    view: view(),
    editorOpen: !!(cal.editor || people.editor || tasks.editor),
    // Dialogs can hold unsaved input, so they hold an update back. The File page and menus
    // can't (settings there save at once), and the restart reopens the normal view anyway.
    modalOpen: modal.open > 0 || !!app.dialog || !!cal.prompt || !!people.groupDialog || !!tasks.customFor,
    idleMs: Math.max(0, Date.now() - lastInput),
  };
}

let reportTimer: ReturnType<typeof setTimeout> | null = null;

function send() {
  reportTimer = null;
  invoke<void>("report_ui_state", { ui: report() }).catch((e) => console.warn("couldn't report the window state:", e));
}

/** Reports soon: after `ms`, unless a report is already on its way. */
function reportSoon(ms: number) {
  if (reportTimer == null) reportTimer = setTimeout(send, ms);
}

let reporting = false;

/** Reports whenever what's open or where the user is changes, and within half a minute of
 *  any input, so the Rust side always knows when OtherLook was last used. */
function startReporting() {
  if (reporting) return;
  reporting = true;
  const onInput = () => {
    lastInput = Date.now();
    reportSoon(30_000);
  };
  for (const type of ["keydown", "pointerdown", "pointermove", "wheel"]) {
    window.addEventListener(type, onInput, { capture: true, passive: true });
  }
  $effect.root(() => {
    $effect(() => {
      // Read everything the report holds except the clock, so a change reports it.
      const r = report();
      void JSON.stringify([r.view, r.editorOpen, r.modalOpen]);
      reportSoon(500);
    });
  });
}

// ---- At start -----------------------------------------------------------------------

const SECTIONS: Section[] = ["mail", "calendar", "people", "tasks"];
const CAL_VIEWS: CalView[] = ["day", "workweek", "week", "month"];

/** Back to where the user was before an update restarted OtherLook. */
async function restore(v: Partial<View>) {
  const f = v.folder;
  const known = f === "outbox" || (f === "unified" && app.unifiedInbox) || (typeof f === "number" && app.folderById.has(f));
  if (known && f !== app.folderSel) await app.openFolder(f, { persist: false }).catch(() => {});
  if (v.calView && CAL_VIEWS.includes(v.calView)) cal.setView(v.calView);
  if (v.section && SECTIONS.includes(v.section)) app.section = v.section;
}

function announce(updated: { version: string; notes: string | null }) {
  const notes = updated.notes?.trim();
  app.notify(
    `OtherLook was updated to ${updated.version}.`,
    "info",
    notes
      ? {
          label: "Release notes",
          run: () => (app.dialog = { kind: "notes", title: `What's new in OtherLook ${updated.version}`, text: notes }),
        }
      : undefined,
    true,
  );
}

async function launch() {
  try {
    const info = await invoke<LaunchInfo>("update_launch_info");
    updates.autoInstall = info.autoInstall;
    if (info.restore) await restore(info.restore);
    if (info.updated) announce(info.updated);
    if (info.autoInstall) {
      startReporting();
      setInterval(() => void nudge(), NUDGE_POLL_MS);
      // After an unlock or a wake from sleep, when the last check was a while ago.
      const { listen } = await import("@tauri-apps/api/event");
      await listen("update-check-due", () => {
        if (updateMode() !== "off") void checkForUpdates(false);
      });
    }
  } catch (e) {
    console.warn("couldn't read the update state:", e);
  }
}

let started = false;

/** After the app has loaded: the after-update work, then the silent checks, once shortly
 *  after start and then every 4 hours while OtherLook stays open. */
export function startUpdateChecks() {
  if (started || !inTauri) return;
  started = true;
  void launch();
  const tick = () => {
    if (updateMode() !== "off") void checkForUpdates(false);
  };
  setTimeout(tick, FIRST_CHECK_MS);
  setInterval(tick, RECHECK_MS);
}

export async function thirdPartyNotices(): Promise<string> {
  if (!inTauri) return "The third-party notices are shipped with the installed app (THIRD-PARTY-NOTICES.txt).";
  return invoke<string>("third_party_notices");
}
