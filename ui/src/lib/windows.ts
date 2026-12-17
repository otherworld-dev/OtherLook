// Message windows: a message opened on its own (desktop), as Outlook opens one on a
// double-click. The window shows the message and files it; anything that belongs to the main
// window (a contact card, a task, the calendar, a setting) is handed to it as a request.

import { inTauri, showMainWindow } from "./api";
import type { Task } from "./types-dav";
import type { NewEntry } from "./undo";

/** The message this window was opened for (`#message=<id>`), or null in any other window. */
export const messageWindowId: number | null = (() => {
  const m = typeof location !== "undefined" ? /^#message=(\d+)$/.exec(location.hash) : null;
  return m ? Number(m[1]) : null;
})();

export const inMessageWindow = messageWindowId != null;

/** Whether messages open in windows of their own: the desktop app. Android has only the one
 *  window, and the browser mock keeps them as dialogs in the page. */
export const messageWindows = inTauri && typeof navigator !== "undefined" && !/Android/i.test(navigator.userAgent);

/** What a message window asks the main window to do. */
export type MainRequest =
  | { kind: "contact"; id: number }
  | { kind: "addContact"; name: string | null; email: string }
  | { kind: "task"; task: Task }
  | { kind: "calendarDay"; at: number }
  | { kind: "meeting"; eventId: number }
  | { kind: "setting"; key: string; value: string }
  | { kind: "trustSender"; email: string }
  | { kind: "undo"; entry: NewEntry };

export const MAIN_REQUEST_EVENT = "main-request";

/** Hands `req` to the main window; with `show`, brings that window to the front first. */
export async function toMain(req: MainRequest, show = false) {
  if (show) await showMainWindow();
  const { emitTo } = await import("@tauri-apps/api/event");
  await emitTo("main", MAIN_REQUEST_EVENT, req);
}
