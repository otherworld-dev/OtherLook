// Android only: asking for the notification permission at first run (after saying why).
// Opening what a tapped notification is about lives in tapped.ts, shared with desktop.

import * as api from "./api";
import { errText } from "./format";
import { isAndroid, mobile } from "./mobile.svelte";
import { app } from "./stores.svelte";

/** Settings key: the notification permission was asked for (or the user said Not now). */
const ASKED = "android.notificationsAsked";

export function startAndroid() {
  if (!isAndroid || !api.inTauri) return;
  // Ask once the first-run account set-up (or any other dialog) is out of the way.
  const timer = setInterval(() => {
    if (app.dialog || mobile.compose || !app.accounts.length) return;
    clearInterval(timer);
    void askForNotifications();
  }, 1000);
}

/** First run on Android 13 and later: says why, then shows Android's prompt. */
async function askForNotifications() {
  if (app.settings[ASKED]) return;
  let state: string;
  try {
    state = await api.notificationPermission();
  } catch {
    return;
  }
  if (state !== "ask") return;
  app.dialog = {
    kind: "confirm",
    title: "Notifications",
    message:
      "OtherLook can tell you when new mail arrives and when a reminder is due, even when it's closed. " +
      "Android will ask whether to allow notifications. You can change this later in Android's settings.",
    confirmLabel: "Continue",
    onConfirm: async () => {
      await requestNotifications();
    },
  };
  void app.setSetting(ASKED, "true");
}

/** Shows Android's notification prompt (Options does too, if they were refused). */
export async function requestNotifications(): Promise<string> {
  try {
    const state = await api.requestNotificationPermission();
    if (state === "off")
      app.notify("Notifications are turned off for OtherLook. Turn them on in Android's settings to hear about new mail.", "info");
    return state;
  } catch (e) {
    app.notify(`Couldn't ask for notifications: ${errText(e)}`);
    return "ask";
  }
}
