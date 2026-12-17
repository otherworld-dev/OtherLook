// Opening what a clicked (desktop) or tapped (Android) notification is about: a message, an
// appointment or a task. The backend keeps the target until it's taken, and says when there
// is one with a "launch-target" event.

import * as api from "./api";
import * as dav from "./api-dav";
import { errText } from "./format";
import { isAndroid, mobile } from "./mobile.svelte";
import { people } from "./people.svelte";
import { app } from "./stores.svelte";
import { cal } from "../components/calendar/cal.svelte";

export function startTaps() {
  if (!api.inTauri) return;
  void openTapped();
  void import("@tauri-apps/api/event").then(({ listen }) => listen("launch-target", () => void openTapped()));
  document.addEventListener("visibilitychange", () => {
    if (document.visibilityState === "visible") void openTapped();
  });
}

/** Opens what the last clicked notification is about, if there is one. */
async function openTapped() {
  let target: Awaited<ReturnType<typeof api.takeLaunchTarget>>;
  try {
    target = await api.takeLaunchTarget();
  } catch {
    return;
  }
  if (!target) return;
  // The app may still be starting: wait for the folders.
  for (let i = 0; i < 50 && !app.ready; i++) await new Promise((r) => setTimeout(r, 100));
  try {
    if (mobile.compose) {
      app.notify("Finish or close the message you're writing first.");
      return;
    }
    if (target.kind === "message") {
      const m = await api.getMessage(target.id);
      app.dialog = null;
      await people.openMessage(m.summary);
      if (mobile.active) {
        mobile.showMessage();
        void handleNextBack(() => mobile.leaveMessage(), true);
      }
    } else if (target.kind === "event") {
      const ev = await dav.getEvent(target.id, null);
      app.dialog = null;
      if (mobile.active) mobile.showSection("calendar");
      else app.section = "calendar";
      cal.goTo(new Date(ev.start * 1000));
      cal.editor = { event: ev, mode: ev.repeat ? "series" : "single", readOnly: cal.isReadOnly(ev.collectionId) };
      // The appointment window isn't a history step: Back closes it.
      if (isAndroid) void handleNextBack(() => (cal.editor = null), false);
    } else {
      if (mobile.active) mobile.showSection("tasks");
      else app.section = "tasks";
    }
  } catch (e) {
    app.notify(`Couldn't open it: ${errText(e)}. It may have been moved or deleted.`);
  }
}

/**
 * Android: the next Back after a notification opened something. The page opened it without a
 * tap, and Chromium won't let Back go over history entries a page adds without one, so Back
 * would leave the app instead of returning to the list. Handled here once. With
 * `historyFirst`, if there is history to go back over by then (the user has tapped about
 * since), it's used as usual.
 */
async function handleNextBack(back: () => void, historyFirst: boolean) {
  try {
    const { onBackButtonPress } = await import("@tauri-apps/api/app");
    const listener = await onBackButtonPress(({ canGoBack }) => {
      void listener.unregister();
      if (historyFirst && canGoBack) history.back();
      else back();
    });
  } catch {
    // Without the listener Back just leaves the app, as before.
  }
}
