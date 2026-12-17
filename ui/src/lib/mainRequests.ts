// The main window's side of message windows (windows.ts): it does what they ask, as the
// message would have done in this window's reading pane.

import * as dav from "./api-dav";
import { errText } from "./format";
import { people } from "./people.svelte";
import { app } from "./stores.svelte";
import { tasks } from "./tasks.svelte";
import { isUndoEntry } from "./undo";
import { MAIN_REQUEST_EVENT, messageWindows, type MainRequest } from "./windows";
import { cal } from "../components/calendar/cal.svelte";
import { allDayDate } from "../components/calendar/dates";

/** The settings a message window may have saved: only what its own actions remember (Move's
 *  recent folders). A message window shows mail from anyone, so it mustn't reach the rest
 *  (sign-in apps, aliases, update channel...); the backend refuses it set_setting likewise. */
const MESSAGE_WINDOW_SETTINGS = new Set(["move.recent"]);

export function startMainRequests() {
  if (!messageWindows) return;
  void import("@tauri-apps/api/event").then(({ listen }) => listen<MainRequest>(MAIN_REQUEST_EVENT, (e) => void handle(e.payload)));
}

/** Opens a meeting on its Tracking tab (a response to it was opened). */
export async function showMeeting(eventId: number) {
  try {
    const ev = await dav.getEvent(eventId, null);
    app.section = "calendar";
    cal.goTo(ev.allDay ? allDayDate(ev.start) : new Date(ev.start * 1000));
    cal.editor = { event: ev, mode: ev.repeat ? "series" : "single", readOnly: cal.isReadOnly(ev.collectionId), tab: "tracking" };
  } catch (e) {
    app.notify(`Couldn't open the meeting: ${errText(e)}`);
  }
}

async function handle(req: MainRequest) {
  switch (req.kind) {
    case "contact":
      app.dialog = null;
      people.show(req.id);
      break;
    case "addContact":
      app.dialog = null;
      people.addFromMail(req.name, req.email);
      break;
    case "task":
      tasks.openTask(req.task);
      break;
    case "calendarDay":
      app.section = "calendar";
      cal.goTo(new Date(req.at), "day");
      break;
    case "meeting":
      await showMeeting(req.eventId);
      break;
    case "setting":
      if (MESSAGE_WINDOW_SETTINGS.has(req.key) && typeof req.value === "string") app.setSetting(req.key, req.value);
      else console.warn(`a message window asked to change the setting ${req.key}; refused`);
      break;
    case "undo":
      if (isUndoEntry(req.entry)) app.recordUndo(req.entry);
      else console.warn("a message window sent a malformed undo entry; ignored");
      break;
    case "trustSender":
      if (typeof req.email === "string" && req.email.length < 320 && /^[^\s@]+@[^\s@]+$/.test(req.email.trim()))
        app.trustSender(req.email.trim());
      break;
  }
}
