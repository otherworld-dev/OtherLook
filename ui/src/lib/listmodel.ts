// Turns a flat, sorted page of messages into the rows the list shows: group headers
// (date, sender or size) and message rows, with conversations folded by thread.

import type { MessageSummary } from "./types";
import { dateGroup, sizeGroup } from "./format";

export type Arrange = "date" | "from" | "size";

export interface GroupRow {
  kind: "group";
  key: string;
  label: string;
  /** For sender groups with whole-folder counts, the whole folder's; otherwise the
   *  loaded rows'. */
  count: number;
  unread: number;
  /** The loaded messages in the group (bulk actions on a sender ask the engine). */
  ids: number[];
  collapsed: boolean;
  /** Sender groups only. */
  email?: string;
}

export interface ThreadInfo {
  count: number;
  unread: number;
  expanded: boolean;
  ids: number[];
  hasAttachments: boolean;
  flagged: boolean;
}

export interface MsgRow {
  kind: "msg";
  key: string;
  m: MessageSummary;
  group: string;
  /** 1 for messages shown under an expanded conversation. */
  depth: 0 | 1;
  thread: ThreadInfo | null;
}

export type Row = GroupRow | MsgRow;

export interface RowOptions {
  arrange: Arrange;
  conversations: boolean;
  collapsedGroups: Set<string>;
  expandedThreads: Set<string>;
  now: Date;
  /** Whole-folder counts per lower-case sender address (Arrange by From). */
  senderCounts?: Map<string, { count: number; unread: number }> | null;
}

export function buildRows(list: MessageSummary[], o: RowOptions): Row[] {
  const threads = new Map<string, MessageSummary[]>();
  if (o.conversations) {
    for (const m of list) {
      const t = threads.get(m.threadId);
      if (t) t.push(m);
      else threads.set(m.threadId, [m]);
    }
  }

  const groupOf =
    o.arrange === "from"
      ? (m: MessageSummary) => ({ key: "s:" + m.fromEmail.trim().toLowerCase(), label: m.fromName || m.fromEmail })
      : o.arrange === "size"
        ? (m: MessageSummary) => sizeGroup(m.size)
        : (m: MessageSummary) => dateGroup(m.date, o.now);

  const groups = new Map<string, { row: GroupRow; items: MsgRow[] }>();

  for (const m of list) {
    let thread: ThreadInfo | null = null;
    let members: MessageSummary[] | null = null;
    if (o.conversations) {
      members = threads.get(m.threadId)!;
      if (members[0] !== m) continue; // folded under its newest message
      if (members.length > 1) {
        thread = {
          count: members.length,
          unread: members.reduce((n, x) => n + (x.isRead ? 0 : 1), 0),
          expanded: o.expandedThreads.has(m.threadId),
          ids: members.map((x) => x.id),
          hasAttachments: members.some((x) => x.hasAttachments),
          flagged: members.some((x) => x.isFlagged),
        };
      }
    }
    const g = groupOf(m);
    let entry = groups.get(g.key);
    if (!entry) {
      entry = {
        row: {
          kind: "group",
          key: g.key,
          label: g.label,
          count: 0,
          unread: 0,
          ids: [],
          collapsed: o.collapsedGroups.has(g.key),
          email: o.arrange === "from" ? m.fromEmail : undefined,
        },
        items: [],
      };
      groups.set(g.key, entry);
    }
    const all = members ?? [m];
    for (const x of all) {
      entry.row.ids.push(x.id);
      entry.row.count++;
      if (!x.isRead) entry.row.unread++;
    }
    entry.items.push({ kind: "msg", key: "m:" + m.id, m, group: g.key, depth: 0, thread });
    if (thread?.expanded && members) {
      for (const x of members.slice(1)) {
        entry.items.push({ kind: "msg", key: "m:" + x.id, m: x, group: g.key, depth: 1, thread: null });
      }
    }
  }

  const rows: Row[] = [];
  for (const { row, items } of groups.values()) {
    const whole = o.arrange === "from" ? o.senderCounts?.get(row.key.slice(2)) : undefined;
    if (whole && whole.count >= row.count) {
      row.count = whole.count;
      row.unread = whole.unread;
    }
    rows.push(row);
    if (!row.collapsed) rows.push(...items);
  }
  return rows;
}
