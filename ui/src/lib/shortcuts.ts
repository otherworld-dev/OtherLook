// Outlook's keyboard shortcuts. Typing in a field never triggers list actions, and the
// list's own keys (arrows, Delete, Enter...) only act when the list has focus.

import { app, type Section } from "./stores.svelte";

const SECTIONS: Record<string, Section> = { "1": "mail", "2": "calendar", "3": "people", "4": "tasks" };

/** What Ctrl+N makes in each section (sections register their own); mail by default. */
export const sectionNew: Partial<Record<Section, () => void>> = {};
const PAGE = 12;

/** The browser's reload keys: F5, Ctrl+F5, Ctrl+Shift+F5, Ctrl+R and Ctrl+Shift+R. */
export function isReloadKey(e: KeyboardEvent): boolean {
  const ctrl = e.ctrlKey || e.metaKey;
  return e.key === "F5" || (ctrl && !e.altKey && (e.key.toLowerCase() === "r" || e.code === "KeyR"));
}

/** Window-level capture, ahead of every other handler (dialogs stop propagation): a reload
 *  would throw away an open composer or dialog, so the browser never gets these keys. In the
 *  main window Ctrl+R and Ctrl+Shift+R still reach handleKey as Reply and Reply All. */
export function blockReload(e: KeyboardEvent) {
  if (isReloadKey(e)) e.preventDefault();
}

/** Keys that act on the message list; elsewhere they belong to whatever has focus. */
const LIST_KEYS = new Set([
  "Delete", "Backspace", "Enter", "Insert", "ArrowDown", "ArrowUp", "ArrowLeft", "ArrowRight",
  "Home", "End", "PageUp", "PageDown",
]);

/** True when list keys should drive the message list: focus is on a row or the list itself,
 *  or on nothing in particular (the page body, e.g. after clicking the reading pane header).
 *  Buttons, links and fields (even inside the list), the folder pane, dialogs and every
 *  other focusable element keep their own keys. */
export function listOwnsKeys(target: EventTarget | null): boolean {
  if (!(target instanceof Element) || target === document.body || target === document.documentElement) return true;
  if (!target.closest("[data-msglist]")) return false;
  return !target.closest("button, a[href], input, textarea, select, iframe, [contenteditable]:not([contenteditable='false'])");
}

export function handleKey(e: KeyboardEvent) {
  const target = e.target as HTMLElement | null;
  const typing = !!target?.closest?.("input, textarea, select, [contenteditable='true'], [contenteditable='']");
  const ctrl = e.ctrlKey || e.metaKey;
  const key = e.key.length === 1 ? e.key.toLowerCase() : e.key;
  if (key === "F5") {
    e.preventDefault(); // never reload (blockReload has already stopped the browser)
    return;
  }

  // Work everywhere, even while typing.
  if (key === "F9") {
    e.preventDefault();
    app.syncNow(null);
    return;
  }
  if (app.dialog || app.menu) return; // dialogs and menus handle their own keys
  if (app.backstage) {
    if (key === "Escape") {
      e.preventDefault();
      app.backstage = false;
    }
    return;
  }
  if (ctrl && !e.shiftKey && !e.altKey && SECTIONS[key]) {
    e.preventDefault();
    app.section = SECTIONS[key];
    return;
  }
  if (ctrl && e.shiftKey && key === "e") {
    e.preventDefault();
    app.section = "mail";
    app.newFolder();
    return;
  }
  if (ctrl && key === "e") {
    e.preventDefault();
    app.section = "mail";
    app.searchFocusTick++;
    return;
  }
  if (ctrl && !e.shiftKey && !e.altKey && key === "n") {
    e.preventDefault();
    const make = sectionNew[app.section];
    if (make) make();
    else app.newMail();
    return;
  }
  if (typing) return;
  if (app.section !== "mail") return;
  // Ctrl+A selects messages only from the list, like the other list keys.
  if ((LIST_KEYS.has(key) || (ctrl && key === "a")) && !listOwnsKeys(e.target)) return;

  const extend = e.shiftKey;
  switch (true) {
    case ctrl && !e.shiftKey && !e.altKey && key === "z":
      e.preventDefault();
      void app.undo();
      break;
    case ctrl && e.shiftKey && key === "r":
      e.preventDefault();
      app.reply(true);
      break;
    case ctrl && key === "r":
      e.preventDefault();
      app.reply(false);
      break;
    case ctrl && key === "f":
      e.preventDefault();
      app.forward();
      break;
    case ctrl && key === "q":
      e.preventDefault();
      app.markSelectionRead(true);
      break;
    case ctrl && key === "u":
      e.preventDefault();
      app.markSelectionRead(false);
      break;
    case ctrl && key === "a":
      e.preventDefault();
      app.selectAll();
      break;
    case ctrl && e.shiftKey && key === "v":
      e.preventDefault();
      if (app.selection.size) app.dialog = { kind: "move", ids: app.effectiveIds() };
      break;
    case key === "Insert":
      e.preventDefault();
      app.toggleFlagSelection();
      break;
    case key === "Delete":
      e.preventDefault();
      app.deleteIds(app.effectiveIds());
      break;
    case key === "Backspace":
      e.preventDefault();
      app.archiveIds(app.effectiveIds());
      break;
    case key === "Enter":
      if (app.focusId != null) {
        e.preventDefault();
        app.open(app.focusId);
      }
      break;
    case key === "ArrowDown":
      e.preventDefault();
      app.step(1, extend);
      break;
    case key === "ArrowUp":
      e.preventDefault();
      app.step(-1, extend);
      break;
    case key === "PageDown":
      e.preventDefault();
      app.step(PAGE, extend);
      break;
    case key === "PageUp":
      e.preventDefault();
      app.step(-PAGE, extend);
      break;
    case key === "Home":
      e.preventDefault();
      app.stepTo("first", extend);
      break;
    case key === "End":
      e.preventDefault();
      app.stepTo("last", extend);
      break;
    case key === "ArrowRight":
    case key === "ArrowLeft": {
      const r = app.msgRows.find((x) => x.m.id === app.focusId);
      if (r?.thread && r.thread.expanded === (key === "ArrowLeft")) {
        e.preventDefault();
        app.toggleThread(r.m.threadId);
      }
      break;
    }
    case key === "Escape":
      if (app.searchResults || app.searchText) {
        e.preventDefault();
        app.clearSearch();
      }
      break;
  }
}
