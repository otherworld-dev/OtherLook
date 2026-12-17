// Tasks section state: the To-Do List, the selection, quick actions and the task window.
// The Ribbon, the To-Do Bar, the section and the shortcuts all act through `tasks`.

import * as dav from "./api-dav";
import { app } from "./stores.svelte";
import { allDayUnix, davState, localDay } from "./dav.svelte";
import { sectionNew } from "./shortcuts";
import { people } from "./people.svelte";
import type { Task } from "./types-dav";
import { errText } from "./format";
import { thisDevice } from "./mobile.svelte";

export type ListSel = number | "all" | "flagged";
export type Bucket = "overdue" | "today" | "tomorrow" | "thisWeek" | "nextWeek" | "later" | "none" | "completed";
export type FollowUp = "today" | "tomorrow" | "thisWeek" | "nextWeek" | "none";

export const BUCKETS: [Bucket, string][] = [
  ["overdue", "Overdue"],
  ["today", "Today"],
  ["tomorrow", "Tomorrow"],
  ["thisWeek", "This Week"],
  ["nextWeek", "Next Week"],
  ["later", "Later"],
  ["none", "No Date"],
  ["completed", "Completed"],
];

const DAY = 86400_000;

function today0(now = new Date()) {
  return new Date(now.getFullYear(), now.getMonth(), now.getDate());
}
function addDays(d: Date, n: number) {
  return new Date(d.getFullYear(), d.getMonth(), d.getDate() + n);
}
/** Sunday ending the week that contains `d` (weeks run Monday to Sunday). */
function weekEnd(d: Date) {
  return addDays(d, 6 - ((d.getDay() + 6) % 7));
}

/** Days from today to the task's due day (negative when overdue), or null. */
export function dueDays(t: Task, now = new Date()): number | null {
  if (t.due == null) return null;
  return Math.round((localDay(t.due, t.allDay).getTime() - today0(now).getTime()) / DAY);
}

export function bucketOf(t: Task, now = new Date()): Bucket {
  if (t.completed) return "completed";
  const n = dueDays(t, now);
  if (n == null) return "none";
  if (n < 0) return "overdue";
  if (n === 0) return "today";
  if (n === 1) return "tomorrow";
  const t0 = today0(now);
  const day = addDays(t0, n);
  if (day <= weekEnd(t0)) return "thisWeek";
  if (day <= addDays(weekEnd(t0), 7)) return "nextWeek";
  return "later";
}

/** The due date Outlook's Follow Up flags set (all-day, in local days). */
export function followUpDue(f: FollowUp, now = new Date()): number | null {
  const t0 = today0(now);
  switch (f) {
    case "today":
      return allDayUnix(t0);
    case "tomorrow":
      return allDayUnix(addDays(t0, 1));
    case "thisWeek": {
      // Outlook: the last working day of this week (or tomorrow if that's already past).
      const fri = addDays(t0, 4 - ((t0.getDay() + 6) % 7));
      return allDayUnix(fri > t0 ? fri : addDays(t0, 1));
    }
    case "nextWeek":
      return allDayUnix(addDays(t0, 7 - ((t0.getDay() + 6) % 7)));
    case "none":
      return null;
  }
}

const dueFmt = new Intl.DateTimeFormat("en-GB", { weekday: "short", day: "2-digit", month: "2-digit", year: "numeric" });
const timeFmt = new Intl.DateTimeFormat("en-GB", { hour: "2-digit", minute: "2-digit" });

/** Outlook's due column: "Mon 02/11/2026", with the time for timed tasks. */
export function dueText(t: Pick<Task, "due" | "allDay">): string {
  if (t.due == null) return "None";
  const d = localDay(t.due, t.allDay);
  const s = dueFmt.format(d).replace(",", "");
  return t.allDay ? s : `${s} ${timeFmt.format(t.due * 1000)}`;
}

export function priorityName(p: number) {
  return p >= 1 && p <= 4 ? "high" : p >= 6 ? "low" : "normal";
}

export type Status = "notStarted" | "inProgress" | "completed" | "waiting" | "deferred";
export const STATUS: [Status, string][] = [
  ["notStarted", "Not Started"],
  ["inProgress", "In Progress"],
  ["completed", "Completed"],
  ["waiting", "Waiting on someone else"],
  ["deferred", "Deferred"],
];
/** Waiting and Deferred have no VTODO status of their own, so they're kept as tags. */
export const STATUS_TAGS: Record<string, Status> = { Waiting: "waiting", Deferred: "deferred" };

export function statusOf(t: Task): Status {
  if (t.completed) return "completed";
  for (const tag of t.tags) if (STATUS_TAGS[tag]) return STATUS_TAGS[tag];
  return t.percent > 0 ? "inProgress" : "notStarted";
}

export function blankTask(collectionId: number): Task {
  return {
    id: null, collectionId, uid: "", title: "", description: "", start: null, due: null, allDay: true, completed: false,
    completedAt: null, priority: 0, percent: 0, parentUid: null, tags: [], linkedMessageId: null, isRecurring: false,
  };
}

/** Tasks in these lists, one query per list: a query across all lists leaves out calendars
 *  hidden in the Calendar, and those calendars' tasks still belong in the To-Do List. */
export async function listTasksIn(ids: number[], q: { includeCompleted: boolean; dueBefore: number | null }): Promise<Task[]> {
  const lists = await Promise.all(ids.map((collectionId) => dav.listTasks({ collectionId, search: null, ...q })));
  return lists.flat();
}

/** Message-IDs compare without their angle brackets and case. */
const msgKey = (id: string) => id.trim().replace(/^<|>$/g, "").toLowerCase();

export interface TaskRow {
  t: Task;
  depth: number;
  hasChildren: boolean;
  bucket: Bucket;
}

class TasksState {
  all = $state.raw<Task[]>([]);
  listSel = $state<ListSel>("all");
  selectedId = $state<number | null>(null);
  query = $state("");
  loading = $state(false);
  /** Parent uids whose subtasks are folded away. */
  folded = $state.raw<Set<string>>(new Set());
  editor = $state<{ task: Task } | null>(null);
  /** Ids waiting on the Custom… follow-up dialog. */
  customFor = $state<number[] | null>(null);
  /** A second "today" so the groups roll over at midnight. */
  now = $state(new Date());

  showCompleted = $derived(app.settings["tasks.showCompleted"] === "true");

  /** Task lists (calendars with VTODO) whose tick box in Tasks is on. The Calendar's own
   *  tick (`visible`) is about events and doesn't hide tasks. */
  private shownLists = $derived(new Set(davState.taskLists.filter((l) => davState.tasksShown(l)).map((l) => l.id)));

  /** Tasks in the selected list, before grouping. */
  private inList = $derived.by(() => {
    const q = this.query.trim().toLowerCase();
    const sel = this.listSel;
    return this.all.filter((t) => {
      if (sel === "all" ? !this.shownLists.has(t.collectionId) : sel === "flagged" ? !t.linkedMessageId : t.collectionId !== sel)
        return false;
      if (!this.showCompleted && t.completed) return false;
      if (q && !`${t.title} ${t.description} ${t.tags.join(" ")}`.toLowerCase().includes(q)) return false;
      return true;
    });
  });

  /** Grouped rows: [bucket, label, rows][]. Subtasks follow their parent, indented. */
  groups = $derived.by(() => {
    const now = this.now;
    const list = this.inList;
    const uids = new Set(list.map((t) => t.uid));
    const kids = new Map<string, Task[]>();
    for (const t of list) {
      if (t.parentUid && uids.has(t.parentUid)) kids.set(t.parentUid, [...(kids.get(t.parentUid) ?? []), t]);
    }
    const order = (a: Task, b: Task) =>
      (a.completed ? 1 : 0) - (b.completed ? 1 : 0) ||
      (a.due ?? Infinity) - (b.due ?? Infinity) ||
      (a.priority || 5) - (b.priority || 5) ||
      a.title.localeCompare(b.title);
    const byBucket = new Map<Bucket, TaskRow[]>();
    const walk = (t: Task, depth: number, bucket: Bucket, out: TaskRow[]) => {
      const children = (kids.get(t.uid) ?? []).sort(order);
      out.push({ t, depth, hasChildren: children.length > 0, bucket });
      if (this.folded.has(t.uid)) return;
      for (const c of children) walk(c, depth + 1, bucket, out);
    };
    const roots = list.filter((t) => !t.parentUid || !uids.has(t.parentUid)).sort(order);
    for (const t of roots) {
      const b = bucketOf(t, now);
      const rows = byBucket.get(b) ?? [];
      walk(t, 0, b, rows);
      byBucket.set(b, rows);
    }
    return BUCKETS.filter(([b]) => byBucket.has(b)).map(([b, label]) => ({ bucket: b, label, rows: byBucket.get(b)! }));
  });

  rows = $derived(this.groups.flatMap((g) => g.rows));
  current = $derived(this.all.find((t) => t.id === this.selectedId) ?? null);
  writableLists = $derived(davState.taskLists.filter((l) => !l.readOnly));

  openCount(sel: ListSel) {
    return this.all.filter(
      (t) =>
        !t.completed &&
        (sel === "all" ? this.shownLists.has(t.collectionId) : sel === "flagged" ? !!t.linkedMessageId : t.collectionId === sel),
    ).length;
  }

  private loadGen = 0;

  async load() {
    const gen = ++this.loadGen;
    this.loading = true;
    this.now = new Date();
    try {
      const list = await listTasksIn(davState.taskLists.map((l) => l.id), { includeCompleted: true, dueBefore: null });
      if (gen !== this.loadGen) return;
      this.all = list;
      if (this.selectedId != null && !list.some((t) => t.id === this.selectedId)) this.selectedId = null;
      if (this.selectedId == null) this.selectedId = this.rows[0]?.t.id ?? null;
    } catch (e) {
      if (gen === this.loadGen) app.notify(`Couldn't load your tasks: ${errText(e)}`);
    } finally {
      if (gen === this.loadGen) this.loading = false;
    }
  }

  setShowCompleted(on: boolean) {
    app.setSetting("tasks.showCompleted", String(on));
  }

  listName(id: number) {
    return davState.byId.get(id)?.name ?? "Tasks";
  }
  listColor(id: number) {
    return davState.byId.get(id)?.color ?? "var(--accent)";
  }
  isReadOnly(id: number) {
    return davState.byId.get(id)?.readOnly ?? false;
  }

  /** Where a new task goes: the selected list if it's writable, else Personal / the first. */
  defaultList(): number | null {
    const sel = this.listSel;
    const w = this.writableLists;
    if (typeof sel === "number" && w.some((l) => l.id === sel)) return sel;
    const shown = (l: (typeof w)[number]) => davState.tasksShown(l);
    return (w.find((l) => shown(l) && l.name === "Personal") ?? w.find(shown) ?? w[0])?.id ?? null;
  }

  /** Local-first: patch the list now, then save; on failure restore and say why. */
  private async patch(ids: number[], change: (t: Task) => Task, what: string) {
    const before = this.all;
    const targets = before.filter((t) => ids.includes(t.id!) && !this.isReadOnly(t.collectionId));
    if (!targets.length) {
      if (ids.length) app.notify("That task is in a read-only list, so it can't be changed here.", "info");
      return;
    }
    const next = new Map(targets.map((t) => [t.id, change({ ...t, tags: [...t.tags] })]));
    this.all = before.map((t) => next.get(t.id) ?? t);
    try {
      for (const t of next.values()) await dav.saveTask(t);
      davState.touched();
    } catch (e) {
      this.all = before;
      app.notify(`${what}: ${errText(e)}`);
    }
  }

  async setCompleted(id: number, completed: boolean) {
    const t = this.all.find((x) => x.id === id);
    if (!t) return;
    if (this.isReadOnly(t.collectionId)) return app.notify(`${this.listName(t.collectionId)} is read-only.`, "info");
    const before = this.all;
    // A repeating task moves on to its next date rather than completing; the reload shows it.
    if (!t.isRecurring || !completed)
      this.all = before.map((x) =>
        x.id === id ? { ...x, completed, percent: completed ? 100 : x.percent === 100 ? 0 : x.percent, completedAt: completed ? Math.floor(Date.now() / 1000) : null } : x,
      );
    try {
      await dav.setTaskCompleted(id, completed);
      davState.touched();
      if (t.isRecurring && completed) app.notify(`“${t.title}” moves on to its next date.`, "info");
    } catch (e) {
      this.all = before;
      app.notify(`Couldn't update the task: ${errText(e)}`);
    }
  }

  toggleCompleted(id: number | null = this.selectedId) {
    const t = this.all.find((x) => x.id === id);
    if (t) void this.setCompleted(t.id!, !t.completed);
  }

  markComplete(id: number | null = this.selectedId) {
    const t = this.all.find((x) => x.id === id);
    if (t && !t.completed) void this.setCompleted(t.id!, true);
  }

  followUp(f: FollowUp, id: number | null = this.selectedId) {
    if (id == null) return;
    const due = followUpDue(f);
    void this.patch([id], (t) => ({ ...t, due, allDay: true, start: t.start != null && due != null && t.start > due ? due : t.start }), "Couldn't set the due date");
  }

  setDates(id: number, start: number | null, due: number | null) {
    void this.patch([id], (t) => ({ ...t, start, due, allDay: true }), "Couldn't set the dates");
  }

  remove(id: number | null = this.selectedId) {
    const t = this.all.find((x) => x.id === id);
    if (!t) return;
    if (this.isReadOnly(t.collectionId)) return app.notify(`${this.listName(t.collectionId)} is read-only.`, "info");
    const n = this.descendants(t.uid).length;
    if (n) {
      app.dialog = {
        kind: "confirm",
        title: "Delete Task",
        message: `Delete “${t.title}” and its ${n === 1 ? "subtask" : `${n} subtasks`}? They're removed from ${this.listName(t.collectionId)} on your Nextcloud too.`,
        confirmLabel: "Delete",
        danger: true,
        onConfirm: () => this.doRemove(t),
      };
    } else void this.doRemove(t);
  }

  private descendants(uid: string): Task[] {
    const out: Task[] = [];
    for (const t of this.all) if (t.parentUid === uid) out.push(t, ...this.descendants(t.uid));
    return out;
  }

  private async doRemove(t: Task) {
    const gone = new Set([t.id, ...this.descendants(t.uid).map((x) => x.id)]);
    const rows = this.rows;
    const i = rows.findIndex((r) => r.t.id === t.id);
    const next = rows.slice(i + 1).find((r) => !gone.has(r.t.id)) ?? rows.slice(0, i).reverse().find((r) => !gone.has(r.t.id));
    const before = this.all;
    this.all = before.filter((x) => !gone.has(x.id));
    if (gone.has(this.selectedId)) this.selectedId = next?.t.id ?? null;
    if (this.editor && gone.has(this.editor.task.id)) this.editor = null;
    try {
      await dav.deleteTask(t.id!);
      davState.touched();
    } catch (e) {
      this.all = before;
      app.notify(`Couldn't delete the task: ${errText(e)}`);
    }
  }

  async quickAdd(title: string): Promise<boolean> {
    const list = this.defaultList();
    if (list == null) {
      if (!davState.accounts.length) app.dialog = { kind: "nextcloud" };
      else app.notify("All your task lists are read-only, so there's nowhere to add a task.", "info");
      return false;
    }
    // In the To-Do List, like Outlook, a typed task is flagged for today.
    const due = this.listSel === "all" || this.listSel === "flagged" ? followUpDue("today") : null;
    try {
      const id = await dav.saveTask({ ...blankTask(list), title: title.trim(), due });
      await this.load();
      this.selectedId = id;
      davState.touched();
      return true;
    } catch (e) {
      app.notify(`Couldn't add the task: ${errText(e)}`);
      return false;
    }
  }

  newTask(prefill: Partial<Task> = {}) {
    if (!davState.accounts.length) {
      app.section = "tasks";
      app.dialog = { kind: "nextcloud" };
      return;
    }
    const list = this.defaultList();
    if (list == null) return app.notify("All your task lists are read-only, so there's nowhere to add a task.", "info");
    app.section = "tasks";
    this.editor = { task: { ...blankTask(list), ...prefill } };
  }

  open(id: number | null = this.selectedId) {
    const t = this.all.find((x) => x.id === id);
    if (t) this.editor = { task: structuredClone($state.snapshot(t)) as Task };
  }

  async save(t: Task): Promise<number> {
    const id = await dav.saveTask(t);
    await this.load();
    this.selectedId = id;
    davState.touched();
    return id;
  }

  toggleFold(uid: string) {
    const s = new Set(this.folded);
    if (s.has(uid)) s.delete(uid);
    else s.add(uid);
    this.folded = s;
  }

  step(delta: number) {
    const rows = this.rows;
    if (!rows.length) return;
    const i = rows.findIndex((r) => r.t.id === this.selectedId);
    const j = Math.max(0, Math.min(rows.length - 1, (i < 0 ? 0 : i) + delta));
    this.selectedId = rows[j].t.id;
  }

  /** "Open the email" for a task made from a flagged message. */
  async openLinkedMessage(t: Task) {
    if (!t.linkedMessageId) return;
    try {
      const m = await dav.messageByMessageId(t.linkedMessageId);
      if (!m) return app.notify(`That email isn't on ${thisDevice} any more. It may have been deleted or moved to a folder that isn't synced.`, "info");
      this.editor = null;
      await people.openMessage(m);
    } catch (e) {
      app.notify(`Couldn't open the email: ${errText(e)}`);
    }
  }

  /** Opens a task's window in the Tasks section (from the To-Do Bar). */
  openTask(t: Task) {
    if (t.id == null) return;
    this.reveal(t.id);
    this.editor = { task: structuredClone($state.snapshot(t)) as Task };
  }

  /** The open task made from the email with this Message-ID header, if there is one. */
  async linkedOpenTask(messageId: string | null | undefined): Promise<Task | null> {
    if (!messageId?.trim()) return null;
    const key = msgKey(messageId);
    try {
      const list = await listTasksIn(davState.taskLists.map((l) => l.id), { includeCompleted: false, dueBefore: null });
      return list.find((t) => t.linkedMessageId && msgKey(t.linkedMessageId) === key) ?? null;
    } catch {
      return null;
    }
  }

  /** "Follow Up" on emails: flags them and makes a task for each, linked to the email and
   *  due as the flag says, in the default task list. */
  async fromMessages(ids: number[], f: FollowUp) {
    if (!ids.length) return;
    davState.ensure();
    if (davState.loaded && !davState.accounts.length) {
      app.dialog = { kind: "nextcloud" };
      return;
    }
    const due = followUpDue(f);
    let made = 0;
    try {
      for (const id of ids) {
        await dav.taskFromMessage(id, null, due);
        made++;
      }
    } catch (e) {
      app.notify(`Couldn't add the task: ${errText(e)}`);
    }
    if (!made) return;
    app.setFlag(ids.slice(0, made), true, false);
    davState.touched();
    app.notify(made === 1 ? "Added to your tasks." : `Added ${made} tasks.`, "info");
  }

  /** Show a task in the Tasks section (from the To-Do Bar). */
  reveal(id: number) {
    app.section = "tasks";
    const t = this.all.find((x) => x.id === id);
    if (t && this.listSel !== "all" && this.listSel !== t.collectionId) this.listSel = "all";
    this.selectedId = id;
  }
}

export const tasks = new TasksState();
sectionNew.tasks = () => tasks.newTask();
