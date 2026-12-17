// Outlook's Follow Up flags on emails: each one flags the messages and adds them to the
// To-Do List as tasks linked to the email, due as the flag says.

import { app, type MenuItem } from "./stores.svelte";
import { tasks, type FollowUp } from "./tasks.svelte";
import type { MessageDetail } from "./types";
import type { Task } from "./types-dav";
import { errText } from "./format";
import { inMessageWindow, toMain } from "./windows";

const FLAGS: [FollowUp, string][] = [
  ["today", "Today"],
  ["tomorrow", "Tomorrow"],
  ["thisWeek", "This Week"],
  ["nextWeek", "Next Week"],
  ["none", "No Date"],
];

/** "Add as Task" items: Today, Tomorrow, This Week, Next Week, No Date. */
export function followUpItems(ids: number[]): MenuItem[] {
  return FLAGS.map(([f, label]) => ({ label, icon: "flag", action: () => void tasks.fromMessages(ids, f) }));
}

/** Opens the "Add as Task" menu after the current menu has closed (menu actions run as it
 *  closes, so it's opened on the next tick). */
export function openFollowUpMenu(at: Element | { x: number; y: number }, ids: number[]) {
  setTimeout(() => {
    if (at instanceof Element) app.openMenuAt(at, followUpItems(ids), 180);
    else app.openMenu(at.x, at.y, followUpItems(ids), 180);
  });
}

/** The open task already made from the email, when there's one email and its details are
 *  loaded (`detail`, else the one in the reading pane): Follow Up then offers "Open Task"
 *  rather than adding it twice. */
export async function linkedTaskFor(ids: number[], detail: MessageDetail | null = app.detail): Promise<Task | null> {
  if (ids.length !== 1 || !detail || detail.summary.id !== ids[0]) return null;
  return tasks.linkedOpenTask(detail.messageId);
}

export function openTaskItem(t: Task): MenuItem {
  const open = inMessageWindow
    ? () => void toMain({ kind: "task", task: t }, true).catch((e) => app.notify(`Couldn't open the task: ${errText(e)}`))
    : () => tasks.openTask(t);
  return { label: "Open Task", icon: "tasks", action: open };
}
