// Phone layout. At 700px wide and below the app shows one pane at a time (folders, then a
// folder's messages, then one message) with a bottom tab bar, and the composer opens full
// screen in the same page: Android has one window, so the composer can't be a window of its
// own there. Navigation goes through the browser history, so Android's Back button (which
// the WebView maps to history.back) steps back through the panes.

import { closeComposer, inTauri } from "./api";
import { app, type Section } from "./stores.svelte";

export type MailView = "folders" | "list" | "message";
/** People and Tasks: the list, or one item full screen. */
export type SubView = "list" | "detail";

export const PHONE_QUERY = "(max-width: 700px)";
export const isAndroid = typeof navigator !== "undefined" && /Android/i.test(navigator.userAgent);
/** What the app runs on, for sentences like "Its mail is deleted from this computer". */
export const thisDevice = isAndroid ? "this device" : "this computer";
export const ThisDevice = isAndroid ? "This device" : "This computer";
/** Where saved passwords go, for the account dialogs ("Stored ..."). */
export const passwordHome = isAndroid
  ? "encrypted, with a key kept in Android's Keystore"
  : "in your system's keychain, never in OtherLook's files";

/** Touch sizing (styles/touch.css) hangs off two classes on the root, kept here in one place:
 *  `touch` on Android at any size and in the phone layout, for controls, dialogs and menus a
 *  finger can hit; `phone` in the phone layout only, for the panes it reuses from the desktop.
 *  The desktop at desktop sizes never gets either. Runs before the first paint (main.ts). */
export function watchTouch() {
  const root = document.documentElement;
  const mq = window.matchMedia(PHONE_QUERY);
  const apply = () => {
    root.classList.toggle("phone", mq.matches);
    root.classList.toggle("touch", isAndroid || mq.matches);
  };
  apply();
  mq.addEventListener("change", apply);
}

interface Entry {
  ol: true;
  section: Section;
  mail: MailView;
  sub: SubView;
  compose: string | null;
}

class MobileState {
  /** The phone layout is on (narrow screen). */
  active = $state(false);
  mail = $state<MailView>("list");
  sub = $state<SubView>("list");
  /** Key of the composer open full screen, if any. */
  compose = $state<string | null>(null);
  calMode = $state<"day" | "agenda">("agenda");
  /** The open full-screen composer's close request (Back while writing asks to save). */
  composeBack: (() => void) | null = null;

  private started = false;
  private seeded = false;
  private skipPop = false;

  /** Composers open in the page, not in windows: on Android always, elsewhere on phones. */
  get inlineCompose() {
    return this.active || isAndroid;
  }

  start() {
    if (this.started) return;
    this.started = true;
    const mq = window.matchMedia(PHONE_QUERY);
    const apply = (on: boolean) => {
      this.active = on;
      if (on) this.seed();
    };
    apply(mq.matches);
    mq.addEventListener("change", (e) => apply(e.matches));
    window.addEventListener("popstate", (e) => this.onPop(e.state as Entry | null));
    // On Android the app asks the main window to show composers (see open_composer_window).
    if (inTauri)
      void import("@tauri-apps/api/event").then(({ listen }) =>
        listen<string>("compose-open", (e) => this.openCompose(e.payload)),
      );
  }

  /** First time on a phone: the folder list underneath the Inbox, so Back shows folders. */
  private seed() {
    if (this.seeded) return;
    this.seeded = true;
    const section = app.section;
    history.replaceState(this.entry({ section: "mail", mail: "folders", sub: "list" }), "");
    history.pushState(this.entry({ section: "mail", mail: "list" }), "");
    this.mail = "list";
    if (section !== "mail") history.pushState(this.entry({ section }), "");
  }

  private entry(over: Partial<Entry> = {}): Entry {
    return { ol: true, section: app.section, mail: this.mail, sub: this.sub, compose: this.compose, ...over };
  }

  private push(over: Partial<Entry>) {
    const e = this.entry(over);
    history.pushState(e, "");
    this.apply(e);
  }

  private apply(e: Entry) {
    app.section = e.section;
    this.mail = e.mail;
    this.sub = e.sub;
  }

  private onPop(e: Entry | null) {
    if (this.skipPop) {
      this.skipPop = false;
      if (e?.ol) this.apply(e);
      return;
    }
    if (this.compose) {
      // Back while writing: stay on the message and let the composer decide (it asks
      // whether to save if there are changes, and closes itself otherwise).
      history.pushState(this.entry(), "");
      this.composeBack?.();
      return;
    }
    if (e?.ol) this.apply(e);
  }

  back() {
    history.back();
  }

  /** Mail: a folder was chosen in the folder list. */
  showList() {
    if (this.mail === "folders") this.push({ section: "mail", mail: "list", sub: "list" });
  }

  /** Mail: back to the folder list from a folder's messages. */
  showFolders() {
    if (this.mail === "list") history.back();
    else this.apply(this.entry({ mail: "folders" }));
  }

  showMessage() {
    if (this.mail !== "message") this.push({ section: "mail", mail: "message" });
  }

  /** Mail: from a message back to its folder's list without a history step (see
   *  android.ts: a message a notification opened has none to go back over). */
  leaveMessage() {
    if (this.mail !== "message") return;
    const e = this.entry({ mail: "list" });
    history.replaceState(e, "");
    this.apply(e);
  }

  /** People / Tasks: one item full screen. */
  showDetail() {
    if (this.sub !== "detail") this.push({ sub: "detail" });
  }

  /** Bottom tabs. Leaving Mail adds one history step, so Back returns to Mail. */
  showSection(s: Section) {
    if (s === app.section) {
      if (this.sub === "detail") this.back();
      return;
    }
    const fromMail = app.section === "mail";
    if (s === "mail") {
      history.back();
      return;
    }
    const e = this.entry({ section: s, sub: "list" });
    if (fromMail) history.pushState(e, "");
    else history.replaceState(e, "");
    this.apply(e);
  }

  openCompose(key: string) {
    if (this.compose) {
      app.notify("Finish or close the message you're writing first.");
      return;
    }
    this.compose = key;
    history.pushState(this.entry(), "");
  }

  /** The composer finished (sent, saved or discarded): drop its history step. */
  closeCompose() {
    if (!this.compose) return;
    // The backend keeps what each composer was opened for until it closes.
    void closeComposer(this.compose).catch(() => {});
    this.compose = null;
    this.composeBack = null;
    this.skipPop = true;
    history.back();
  }
}

export const mobile = new MobileState();
