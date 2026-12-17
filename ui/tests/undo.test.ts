// Run with `npm run test:ui` (Node's own test runner; Node strips the types).
import { test } from "node:test";
import assert from "node:assert/strict";
import {
  UndoHistory,
  completeItems,
  countLabel,
  flagItems,
  serial,
  groupByFolder,
  groupByPrevious,
  isUndoEntry,
  sourceFolders,
  splitTrash,
  type NewEntry,
} from "../src/lib/undo.ts";

const move = (label: string): NewEntry => ({ kind: "move", label, items: [{ id: 1, fromFolderId: 10 }] });

test("push caps the history at 20, dropping the oldest", () => {
  const h = new UndoHistory();
  for (let i = 1; i <= 25; i++) h.push(move(`m${i}`));
  assert.equal(h.size, 20);
  assert.equal(h.pop()?.label, "m25");
  for (let i = 0; i < 18; i++) h.pop();
  assert.equal(h.pop()?.label, "m6");
  assert.equal(h.pop(), undefined);
});

test("push ignores an entry with no items", () => {
  const h = new UndoHistory();
  assert.equal(h.push({ kind: "move", label: "x", items: [] }), null);
  assert.equal(h.size, 0);
});

test("take removes an entry once", () => {
  const h = new UndoHistory();
  const e = h.push(move("a"))!;
  assert.equal(h.take(e.id)?.label, "a");
  assert.equal(h.take(e.id), undefined);
  assert.equal(h.pop(), undefined);
});

test("take leaves the other entries in order", () => {
  const h = new UndoHistory();
  h.push(move("a"));
  const b = h.push(move("b"))!;
  h.push(move("c"));
  h.take(b.id);
  assert.equal(h.pop()?.label, "c");
  assert.equal(h.pop()?.label, "a");
});

test("groupByFolder groups ids by the folder they came from", () => {
  const g = groupByFolder([
    { id: 1, fromFolderId: 10 },
    { id: 2, fromFolderId: 11 },
    { id: 3, fromFolderId: 10 },
  ]);
  assert.deepEqual([...g], [
    [10, [1, 3]],
    [11, [2]],
  ]);
});

test("groupByPrevious splits by the earlier state", () => {
  assert.deepEqual(
    groupByPrevious([
      { id: 1, previous: false },
      { id: 2, previous: false },
      { id: 3, previous: true },
    ]),
    { toTrue: [3], toFalse: [1, 2] },
  );
});

test("sourceFolders falls back to the open folder for ids not loaded", () => {
  const loaded = new Map([[1, 10]]);
  assert.deepEqual(sourceFolders([1, 2, 3], loaded, 20), [
    { id: 1, fromFolderId: 10 },
    { id: 2, fromFolderId: 20 },
    { id: 3, fromFolderId: 20 },
  ]);
  assert.deepEqual(sourceFolders([1, 2, 3], loaded, null), [{ id: 1, fromFolderId: 10 }]);
});

test("splitTrash separates messages already in Trash", () => {
  assert.deepEqual(
    splitTrash(
      [
        { id: 1, fromFolderId: 10 },
        { id: 2, fromFolderId: 99 },
      ],
      (f) => f === 99,
    ),
    { permanent: [2], toTrash: [1] },
  );
});

test("countLabel", () => {
  assert.equal(countLabel(1), "1 message");
  assert.equal(countLabel(2), "2 messages");
});

test("isUndoEntry accepts well-formed entries", () => {
  assert.ok(isUndoEntry(move("Deleted 1 message.")));
  assert.ok(isUndoEntry({ kind: "read", label: "Marked 1 message as read.", items: [{ id: 4, previous: false }] }));
});

test("isUndoEntry rejects malformed entries", () => {
  assert.ok(!isUndoEntry({ kind: "move", label: "x", items: [{ id: "1", fromFolderId: 2 }] }));
  assert.ok(!isUndoEntry({ kind: "wipe", label: "x", items: [{ id: 1, fromFolderId: 2 }] }));
  assert.ok(!isUndoEntry({ kind: "flag", label: "x", items: [{ id: 1, fromFolderId: 2 }] }));
  assert.ok(!isUndoEntry({ kind: "move", label: "x", items: [] }));
  const many = Array.from({ length: 1001 }, (_, i) => ({ id: i, fromFolderId: 1 }));
  assert.ok(!isUndoEntry({ kind: "move", label: "x", items: many }));
  assert.ok(!isUndoEntry(null));
});

test("flagItems keeps only messages that change, with their state before", () => {
  const now = new Map([
    [1, false],
    [2, true],
    [3, false],
  ]);
  assert.deepEqual(flagItems([1, 2, 3], now, true), {
    items: [
      { id: 1, previous: false },
      { id: 3, previous: false },
    ],
    complete: true,
  });
});

test("flagItems is incomplete when a message isn't loaded, rather than guessing", () => {
  const r = flagItems([1, 2], new Map([[1, false]]), true);
  assert.equal(r.complete, false);
});

test("completeItems gives nothing when some messages couldn't be placed", () => {
  const items = [{ id: 1, fromFolderId: 10 }];
  assert.deepEqual(completeItems(items, 1), items);
  assert.deepEqual(completeItems(items, 3), []);
});

test("forget drops deleted-for-good messages and entries left empty", () => {
  const h = new UndoHistory();
  h.push({ kind: "move", label: "a", items: [{ id: 1, fromFolderId: 10 }, { id: 2, fromFolderId: 10 }] });
  h.push({ kind: "move", label: "b", items: [{ id: 3, fromFolderId: 10 }] });
  h.forget([2, 3]);
  assert.equal(h.size, 1);
  assert.deepEqual(h.pop()?.items, [{ id: 1, fromFolderId: 10 }]);
});

test("serial runs jobs one after another, in the order given", async () => {
  const run = serial();
  const log: string[] = [];
  const slow = run(async () => {
    await new Promise((r) => setTimeout(r, 30));
    log.push("first");
  });
  const fast = run(async () => {
    log.push("second");
  });
  await Promise.all([slow, fast]);
  assert.deepEqual(log, ["first", "second"]);
});

test("serial keeps going after a job fails", async () => {
  const run = serial();
  const failed = run(async () => {
    throw new Error("x");
  });
  await assert.rejects(failed);
  let ran = false;
  await run(async () => {
    ran = true;
  });
  assert.ok(ran);
});

test("an action that can't be undone stays in the history as a stop", () => {
  const h = new UndoHistory();
  h.push(move("Deleted 1 message."));
  const stop = h.push({ kind: "none", label: "Deleted 2 messages for good.", items: [] });
  assert.equal(stop?.kind, "none");
  assert.equal(h.size, 2);
  assert.equal(h.pop()?.kind, "none");
  assert.equal(h.pop()?.label, "Deleted 1 message.");
});

test("forget keeps the stops", () => {
  const h = new UndoHistory();
  h.push({ kind: "none", label: "x", items: [] });
  h.forget([1]);
  assert.equal(h.size, 1);
});

test("isUndoEntry rejects a stop sent from a message window", () => {
  assert.ok(!isUndoEntry({ kind: "none", label: "x", items: [] }));
});
