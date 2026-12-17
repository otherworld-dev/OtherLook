// Run with `npm run test:ui` (Node's own test runner; Node strips the types).
import { test } from "node:test";
import assert from "node:assert/strict";
import { trimNotices } from "../src/lib/notices.ts";

type N = { id: number; kind: "warning" | "info"; action?: { label: string }; undoId?: number };

test("trimNotices keeps an action notice such as Restart to update", () => {
  const list: N[] = [
    { id: 1, kind: "info", action: { label: "Restart to update" } },
    { id: 2, kind: "info" },
    { id: 3, kind: "info", undoId: 7, action: { label: "Undo" } },
    { id: 4, kind: "info" },
  ];
  assert.deepEqual(trimNotices(list, 3).map((n) => n.id), [1, 3, 4]);
});

test("trimNotices drops an old Undo notice before a warning", () => {
  const list: N[] = [
    { id: 1, kind: "warning" },
    { id: 2, kind: "info", undoId: 7, action: { label: "Undo" } },
    { id: 3, kind: "info" },
    { id: 4, kind: "info" },
  ];
  assert.deepEqual(trimNotices(list, 3).map((n) => n.id), [1, 3, 4]);
});

test("trimNotices falls back to the oldest when nothing is transient", () => {
  const list: N[] = [
    { id: 1, kind: "warning" },
    { id: 2, kind: "warning" },
    { id: 3, kind: "warning" },
    { id: 4, kind: "warning" },
  ];
  assert.deepEqual(trimNotices(list, 3).map((n) => n.id), [2, 3, 4]);
});
