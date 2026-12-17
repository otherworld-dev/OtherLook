// The notice bar keeps a few notices at once. Kept free of Svelte so Node's test runner can
// load it (ui/tests/notices.test.ts).

type Trimmable = { kind: "warning" | "info"; action?: unknown; undoId?: number };

/** Keeps at most `max` notices. Transient ones (Undo notices, and info notices without a
 *  button, which go by themselves) are dropped first, oldest first, so a warning or a notice
 *  waiting on a button (such as Restart to update) isn't pushed out by everyday mail actions. */
export function trimNotices<T extends Trimmable>(list: T[], max: number): T[] {
  const out = [...list];
  while (out.length > max) {
    const i = out.findIndex((n) => n.undoId != null || (n.kind === "info" && !n.action));
    out.splice(i < 0 ? 0 : i, 1);
  }
  return out;
}
