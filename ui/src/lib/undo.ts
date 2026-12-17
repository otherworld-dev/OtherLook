// Undo for mail actions: what each action changed, so it can be put back. Kept free of
// Svelte and the store so Node's test runner can load it (ui/tests/undo.test.ts).

/** A message an action took out of `fromFolderId` (delete, archive, move, junk). */
export type MoveItem = { id: number; fromFolderId: number };
/** A message whose read state or flag was `previous` before the action. */
export type FlagItem = { id: number; previous: boolean };

export type UndoEntry =
  | { id: number; kind: "move"; label: string; items: MoveItem[] }
  | { id: number; kind: "read" | "flag"; label: string; items: FlagItem[] }
  /** A stop: an action that can't be undone, so Ctrl+Z says so rather than quietly undoing
   *  the one before it. */
  | { id: number; kind: "none"; label: string; items: [] };

type WithoutId<T> = T extends unknown ? Omit<T, "id"> : never;
/** An entry before the history gives it an id. */
export type NewEntry = WithoutId<UndoEntry>;

/** The most recent actions, newest last, for this session only. */
export class UndoHistory {
  private entries: UndoEntry[] = [];
  private nextId = 1;
  private cap: number;

  constructor(cap = 20) {
    this.cap = cap;
  }

  /** Adds an entry, dropping the oldest past the cap. A move, read or flag entry with no
   *  items has nothing to undo and is ignored (null); a stop has none by nature. */
  push(e: NewEntry): UndoEntry | null {
    if (e.kind !== "none" && !e.items.length) return null;
    const entry = { ...e, id: this.nextId++ } as UndoEntry;
    this.entries.push(entry);
    if (this.entries.length > this.cap) this.entries.splice(0, this.entries.length - this.cap);
    return entry;
  }

  /** Removes and returns the newest entry. */
  pop(): UndoEntry | undefined {
    return this.entries.pop();
  }

  /** Removes and returns entry `id`, or undefined if it has gone (undone already, or dropped). */
  take(id: number): UndoEntry | undefined {
    const i = this.entries.findIndex((e) => e.id === id);
    return i < 0 ? undefined : this.entries.splice(i, 1)[0];
  }

  /** Drops messages that are gone for good (deleted from Trash) from every entry, and
   *  entries left with nothing, so undo never claims to bring back what it can't. */
  forget(ids: number[]) {
    const gone = new Set(ids);
    for (const e of this.entries) {
      if (e.kind === "move") e.items = e.items.filter((i) => !gone.has(i.id));
      else if (e.kind !== "none") e.items = e.items.filter((i) => !gone.has(i.id));
    }
    this.entries = this.entries.filter((e) => e.kind === "none" || e.items.length > 0);
  }

  get size(): number {
    return this.entries.length;
  }
}

/** For a read or flag change to `value`: the messages it changes, with their state before
 *  (`now`: id -> state, for the loaded ones). `complete` is false when any message isn't
 *  loaded: its state before is unknown, so the change can't be undone exactly. */
export function flagItems(ids: number[], now: Map<number, boolean>, value: boolean): { items: FlagItem[]; complete: boolean } {
  const items: FlagItem[] = [];
  let complete = true;
  for (const id of ids) {
    const previous = now.get(id);
    if (previous === undefined) complete = false;
    else if (previous !== value) items.push({ id, previous });
  }
  return { items, complete };
}

/** `items` when every one of the `expected` messages could be placed, otherwise nothing:
 *  an undo that brought back only some of them would mislead. */
export function completeItems(items: MoveItem[], expected: number): MoveItem[] {
  return items.length === expected ? items : [];
}

/** Runs jobs one at a time, in the order given; a failed job doesn't stop the next. */
export function serial(): <T>(job: () => Promise<T>) => Promise<T> {
  let tail: Promise<unknown> = Promise.resolve();
  return <T>(job: () => Promise<T>) => {
    const next = tail.then(job, job);
    tail = next.catch(() => undefined);
    return next;
  };
}

/** Ids grouped by the folder they came from, in first-seen order. */
export function groupByFolder(items: MoveItem[]): Map<number, number[]> {
  const out = new Map<number, number[]>();
  for (const { id, fromFolderId } of items) {
    const list = out.get(fromFolderId);
    if (list) list.push(id);
    else out.set(fromFolderId, [id]);
  }
  return out;
}

/** Ids to set back to true and to false. */
export function groupByPrevious(items: FlagItem[]): { toTrue: number[]; toFalse: number[] } {
  const toTrue: number[] = [];
  const toFalse: number[] = [];
  for (const { id, previous } of items) (previous ? toTrue : toFalse).push(id);
  return { toTrue, toFalse };
}

/** Where each message is now: from the loaded list (`loaded`: id -> folder), otherwise the
 *  open folder (a whole-folder selection includes ids not loaded). Ids with neither are left
 *  out, so undo never guesses. */
export function sourceFolders(ids: number[], loaded: Map<number, number>, openFolderId: number | null): MoveItem[] {
  const out: MoveItem[] = [];
  for (const id of ids) {
    const fromFolderId = loaded.get(id) ?? openFolderId;
    if (fromFolderId != null) out.push({ id, fromFolderId });
  }
  return out;
}

/** Messages already in Trash (deleting them is permanent) and the rest (they go to Trash). */
export function splitTrash(items: MoveItem[], isTrash: (folderId: number) => boolean): { permanent: number[]; toTrash: number[] } {
  const permanent: number[] = [];
  const toTrash: number[] = [];
  for (const { id, fromFolderId } of items) (isTrash(fromFolderId) ? permanent : toTrash).push(id);
  return { permanent, toTrash };
}

export function countLabel(n: number): string {
  return `${n} ${n === 1 ? "message" : "messages"}`;
}

const MAX_ITEMS = 1000;
const isInt = (x: unknown) => Number.isSafeInteger(x);

/** Shape check for an entry a message window sends to the main window. */
export function isUndoEntry(x: unknown): x is NewEntry {
  if (typeof x !== "object" || x === null) return false;
  const e = x as Record<string, unknown>;
  if (typeof e.label !== "string" || e.label.length > 200) return false;
  if (!Array.isArray(e.items) || e.items.length < 1 || e.items.length > MAX_ITEMS) return false;
  const items = e.items as Record<string, unknown>[];
  const objects = items.every((i) => typeof i === "object" && i !== null && isInt(i.id));
  if (!objects) return false;
  if (e.kind === "move") return items.every((i) => isInt(i.fromFolderId));
  if (e.kind === "read" || e.kind === "flag") return items.every((i) => typeof i.previous === "boolean");
  return false;
}
