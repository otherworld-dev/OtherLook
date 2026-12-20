// Mock for the tasks commands; see mock-dav.ts. Task lists are the calendars that
// support tasks in mock-dav-people.ts: Personal, Example Studio and Study.

import { NULL, registerDavMock } from "./mock-dav";
import { emitCollectionsChanged, mockCollection, mockCollections, registerCollectionCounter, writableCollection } from "./mock-dav-people";
import type { MessageDetail, MessageSummary } from "./types";
import type { Task, TaskQuery } from "./types-dav";

const DAY = 86400;
const PERSONAL = 3;
const STUDIO = 5;
const STUDY = 7;

interface TaskRec extends Task {
  id: number;
}

const tasks = new Map<number, TaskRec>();
let nextId = 1;
/** Message-ID header -> message summary, for message_by_message_id. */
const linked = new Map<string, MessageSummary>();

/** All-day dates are midnight UTC of the local calendar day, `days` from today. */
function dayAt(days: number) {
  const d = new Date();
  return Date.UTC(d.getFullYear(), d.getMonth(), d.getDate() + days) / 1000;
}
/** A timed due date: local hh:mm, `days` from today. */
function timeAt(days: number, h: number, m = 0) {
  const d = new Date();
  return Math.floor(new Date(d.getFullYear(), d.getMonth(), d.getDate() + days, h, m).getTime() / 1000);
}

interface Seed {
  list: number;
  title: string;
  due?: number | null;
  /** Timed due: [hour, minute]. */
  at?: [number, number];
  start?: number;
  priority?: number;
  percent?: number;
  done?: number; // completed this many days ago
  notes?: string;
  tags?: string[];
  recurring?: boolean;
  link?: string; // subject fragment of a mail-mock message to link
  sub?: Seed[];
}

// Sample tasks only: neutral, obviously made-up chores (see CLAUDE.md).
const SEED: Seed[] = [
  // Personal
  { list: PERSONAL, title: "Compare example insurance quotes", due: -2, priority: 1, notes: "Sample note: compare two example quotes before the 20th." },
  { list: PERSONAL, title: "Return the library books", due: 0 },
  { list: PERSONAL, title: "Dentist check-up", due: 1, at: [9, 30], notes: "Sample note: bring the example form." },
  { list: PERSONAL, title: "Birthday present for Pat (sample)", due: 5, sub: [
    { list: PERSONAL, title: "Order the example book", due: 2 },
    { list: PERSONAL, title: "Wrap it and post it", due: 4 },
  ] },
  { list: PERSONAL, title: "Book the car service", due: 6 },
  { list: PERSONAL, title: "Plant the spring bulbs", due: 9, priority: 9 },
  { list: PERSONAL, title: "Clean the gutters", due: null, priority: 9 },
  { list: PERSONAL, title: "Sort out the loft", due: null, sub: [
    { list: PERSONAL, title: "Take the old monitors to recycling", due: null },
    { list: PERSONAL, title: "Box up the camping kit", due: null, done: 4 },
  ] },
  { list: PERSONAL, title: "Sample bill reminder", due: -3, done: 3, tags: ["Bills"] },
  { list: PERSONAL, title: "Set up a sample direct debit", due: -10, done: 10, tags: ["Bills"] },

  // Example Studio
  { list: STUDIO, title: "Send the example form (sample)", due: 0, priority: 1, percent: 25, link: "Demo thread", tags: ["Admin"],
    notes: "Sample note: the example form goes back to Alex Example. There's nothing real to send." },
  { list: STUDIO, title: "Fix the demo export bug", due: -1, priority: 1, percent: 60 },
  { list: STUDIO, title: "Sample follow-up with Example Media", due: -4, priority: 5, link: "Example invoice", tags: ["Finance", "Waiting"] },
  { list: STUDIO, title: "Review the sample logo drafts", due: 0 },
  { list: STUDIO, title: "Reply to Sam Sample about the example form", due: 1, link: "Example form" },
  { list: STUDIO, title: "Weekly admin (sample)", due: 2, recurring: true, tags: ["Finance"] },
  { list: STUDIO, title: "Prepare sample slides for the demo", due: 3, start: -1, percent: 40 },
  { list: STUDIO, title: "Sample admin deadline (demo)", due: 5, priority: 1, tags: ["Admin"] },
  { list: STUDIO, title: "Update the sample policy page", due: 7 },
  { list: STUDIO, title: "Write sample release notes", due: 10 },
  { list: STUDIO, title: "Sample project milestone", due: 12, priority: 1, percent: 30, sub: [
    { list: STUDIO, title: "Sample step: contacts", due: -2, done: 1 },
    { list: STUDIO, title: "Sample step: tasks", due: 4, percent: 50 },
    { list: STUDIO, title: "Sample step: calendar", due: 8 },
    { list: STUDIO, title: "Sample step: installer", due: 11 },
  ] },
  { list: STUDIO, title: "Renew the example.com domain (sample)", due: 16, priority: 9 },
  { list: STUDIO, title: "Quarterly sample report", due: 20, priority: 1, tags: ["Finance"] },
  { list: STUDIO, title: "Draft a sample blog post", due: null, priority: 9 },
  { list: STUDIO, title: "Set up the sample staging server", due: -2, done: 2 },

  // Study
  { list: STUDY, title: "Book the sample meeting room", due: -1, priority: 5 },
  { list: STUDY, title: "Back up the sample data", due: 0, recurring: true },
  { list: STUDY, title: "Chart the sample data", due: 1, priority: 1, percent: 50,
    notes: "Sample note: use the filtered example data, not the raw sample." },
  { list: STUDY, title: "Submit the sample abstract", due: 2, at: [17, 0], priority: 1 },
  { list: STUDY, title: "Read the sample papers", due: 4, sub: [
    { list: STUDY, title: "Paper 1: example topic", due: 2 },
    { list: STUDY, title: "Paper 2: sample topic", due: 3, done: 1 },
    { list: STUDY, title: "Paper 3: placeholder survey", due: 4 },
  ] },
  { list: STUDY, title: "Draft the sample progress report", due: 9, percent: 10 },
  { list: STUDY, title: "Renew the example licence", due: 13, priority: 9 },
  { list: STUDY, title: "Tidy the sample chapter", due: null },
  { list: STUDY, title: "Sample form amendments", due: -6, done: 6 },
];

const pendingLinks: [TaskRec, string][] = [];

function seed(s: Seed, parentUid: string | null) {
  const id = nextId++;
  const t: TaskRec = {
    id,
    collectionId: s.list,
    uid: `mock-task-${id}@otherlook`,
    title: s.title,
    description: s.notes ?? "",
    start: s.start == null ? null : dayAt(s.start),
    due: s.due == null ? null : s.at ? timeAt(s.due, s.at[0], s.at[1]) : dayAt(s.due),
    allDay: !s.at,
    completed: s.done != null,
    completedAt: s.done != null ? Math.floor(Date.now() / 1000) - s.done * DAY : null,
    priority: s.priority ?? 0,
    percent: s.done != null ? 100 : (s.percent ?? 0),
    parentUid,
    tags: s.tags ?? [],
    linkedMessageId: null,
    isRecurring: !!s.recurring,
  };
  tasks.set(id, t);
  if (s.link) pendingLinks.push([t, s.link]);
  for (const c of s.sub ?? []) seed(c, t.uid);
}
for (const s of SEED) seed(s, null);

// Links to real messages in the mail mock, resolved on first use (the mail mock loads lazily).
let linking: Promise<void> | null = null;
function ensureLinks() {
  linking ??= (async () => {
    const { mockInvoke } = await import("./mock");
    const all = await mockInvoke<MessageSummary[]>("search", {
      query: { text: "", accountId: null, folderId: null, from: null, since: null, until: null, limit: 2000 },
    });
    const used = new Set<number>();
    for (const [t, fragment] of pendingLinks) {
      const m =
        all.find((x) => !used.has(x.id) && x.subject.toLowerCase().includes(fragment.toLowerCase())) ??
        all.find((x) => !used.has(x.id) && x.isFlagged) ??
        all.find((x) => !used.has(x.id));
      if (!m) continue;
      used.add(m.id);
      const d = await mockInvoke<MessageDetail>("get_message", { id: m.id });
      const mid = d.messageId ?? `<mock-${m.id}@otherlook>`;
      t.linkedMessageId = mid;
      linked.set(mid, m);
    }
  })().catch(() => {});
  return linking;
}

function live(): TaskRec[] {
  const ids = new Set(mockCollections().filter((c) => c.kind === "calendar" && c.supportsTasks).map((c) => c.id));
  return [...tasks.values()].filter((t) => ids.has(t.collectionId));
}

registerCollectionCounter((id) => {
  let n = 0;
  for (const t of tasks.values()) if (t.collectionId === id && !t.completed) n++;
  return n;
});

const clone = <T>(x: T): T => JSON.parse(JSON.stringify(x)) as T;

function defaultList(): number {
  const lists = mockCollections().filter((c) => c.kind === "calendar" && c.supportsTasks && !c.readOnly);
  const l = lists.find((c) => c.id === PERSONAL) ?? lists[0];
  if (!l) throw "There's no task list to add to. Add a Nextcloud account first.";
  return l.id;
}

/** Next occurrence of a (weekly, in this mock) repeating task. */
function advance(t: TaskRec) {
  if (t.due != null) t.due += 7 * DAY;
  if (t.start != null) t.start += 7 * DAY;
  t.percent = 0;
  t.completed = false;
  t.completedAt = null;
}

function descendants(uid: string): TaskRec[] {
  const out: TaskRec[] = [];
  for (const t of tasks.values()) {
    if (t.parentUid === uid) out.push(t, ...descendants(t.uid));
  }
  return out;
}

registerDavMock(async (cmd, args) => {
  switch (cmd) {
    case "list_tasks": {
      await ensureLinks();
      const q = args.query as TaskQuery;
      const terms = (q.search ?? "").toLowerCase().split(/\s+/).filter(Boolean);
      return live()
        .filter((t) => q.collectionId == null || t.collectionId === q.collectionId)
        .filter((t) => q.includeCompleted || !t.completed)
        .filter((t) => q.dueBefore == null || (t.due != null && t.due < q.dueBefore))
        .filter((t) => {
          if (!terms.length) return true;
          const hay = `${t.title} ${t.description} ${t.tags.join(" ")}`.toLowerCase();
          return terms.every((w) => hay.includes(w));
        })
        .map(clone);
    }
    case "save_task": {
      const input = clone(args.task as Task);
      writableCollection(input.collectionId);
      if (!mockCollection(input.collectionId)?.supportsTasks) throw "That calendar doesn't hold tasks.";
      input.title = input.title.trim();
      if (!input.title) throw "Give the task a subject.";
      input.percent = Math.max(0, Math.min(100, Math.round(input.percent)));
      if (input.completed) {
        input.percent = 100;
        input.completedAt ??= Math.floor(Date.now() / 1000);
      } else input.completedAt = null;
      if (input.id == null) {
        const id = nextId++;
        const rec: TaskRec = { ...input, id, uid: input.uid || `mock-task-${id}@otherlook` };
        tasks.set(id, rec);
        emitCollectionsChanged([rec.collectionId]);
        return id;
      }
      const old = tasks.get(input.id);
      if (!old) throw "That task no longer exists. It may have been deleted on another device.";
      const rec: TaskRec = { ...input, id: input.id };
      // Completing a repeating task moves it on to its next occurrence.
      if (old.isRecurring && rec.completed && !old.completed) advance(rec);
      tasks.set(rec.id, rec);
      // Subtasks follow their parent into another list.
      if (old.collectionId !== rec.collectionId) for (const d of descendants(rec.uid)) d.collectionId = rec.collectionId;
      emitCollectionsChanged(old.collectionId !== rec.collectionId ? [old.collectionId, rec.collectionId] : [rec.collectionId]);
      return rec.id;
    }
    case "set_task_completed": {
      const t = tasks.get(Number(args.id));
      if (!t) throw "That task no longer exists. It may have been deleted on another device.";
      writableCollection(t.collectionId);
      const done = !!args.completed;
      if (done && t.isRecurring) advance(t);
      else {
        t.completed = done;
        t.completedAt = done ? Math.floor(Date.now() / 1000) : null;
        t.percent = done ? 100 : t.percent === 100 ? 0 : t.percent;
      }
      emitCollectionsChanged([t.collectionId]);
      return NULL;
    }
    case "delete_task": {
      const t = tasks.get(Number(args.id));
      if (!t) throw "That task no longer exists.";
      writableCollection(t.collectionId);
      for (const d of descendants(t.uid)) tasks.delete(d.id);
      tasks.delete(t.id);
      emitCollectionsChanged([t.collectionId]);
      return NULL;
    }
    case "task_from_message": {
      await ensureLinks();
      const { mockInvoke } = await import("./mock");
      const d = await mockInvoke<MessageDetail>("get_message", { id: Number(args.messageId) });
      const collectionId = args.collectionId == null ? defaultList() : Number(args.collectionId);
      writableCollection(collectionId);
      const mid = d.messageId ?? `<mock-${d.summary.id}@otherlook>`;
      linked.set(mid, d.summary);
      const existing = [...tasks.values()].find((t) => t.linkedMessageId === mid && !t.completed);
      if (existing) {
        if (args.due != null) existing.due = Number(args.due);
        emitCollectionsChanged([existing.collectionId]);
        return existing.id;
      }
      const id = nextId++;
      const from = d.from.name ? `${d.from.name} <${d.from.email}>` : d.from.email;
      tasks.set(id, {
        id, collectionId, uid: `mock-task-${id}@otherlook`, title: d.summary.subject || "(no subject)",
        description: `From ${from}`, start: null, due: args.due == null ? dayAt(0) : Number(args.due), allDay: true,
        completed: false, completedAt: null, priority: 0, percent: 0, parentUid: null, tags: [], linkedMessageId: mid, isRecurring: false,
      });
      emitCollectionsChanged([collectionId]);
      return id;
    }
    case "message_by_message_id": {
      await ensureLinks();
      const m = linked.get(String(args.messageId ?? ""));
      return m ? { ...m } : NULL;
    }
  }
  return undefined;
});
