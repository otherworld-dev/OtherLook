// An account's folders as a tree, in Outlook's order: Inbox, Drafts, Sent, Deleted, Archive,
// then the user's folders A to Z, then Junk. Used by the folder pane and New Folder.

import type { Folder } from "./types";

export interface FolderNode {
  f: Folder;
  depth: number;
  children: FolderNode[];
}

const ROLE_ORDER: Record<string, number> = { inbox: 0, drafts: 1, sent: 2, trash: 3, archive: 4 };
const rank = (f: Folder) => (f.role === "junk" ? 90 : f.role ? ROLE_ORDER[f.role] : 50);

export function folderTree(folders: Folder[], accountId: number): FolderNode[] {
  const list = folders.filter((f) => f.accountId === accountId);
  const byPath = new Map<string, FolderNode>();
  const roots: FolderNode[] = [];
  const sorted = [...list].sort((a, b) => a.path.split(a.delimiter ?? "/").length - b.path.split(b.delimiter ?? "/").length);
  for (const f of sorted) {
    const node: FolderNode = { f, depth: 0, children: [] };
    byPath.set(f.path, node);
    const d = f.delimiter;
    const cut = d ? f.path.lastIndexOf(d) : -1;
    const parent = cut > 0 ? byPath.get(f.path.slice(0, cut)) : undefined;
    if (parent) {
      node.depth = parent.depth + 1;
      parent.children.push(node);
    } else roots.push(node);
  }
  const order = (nodes: FolderNode[]) => {
    nodes.sort((a, b) => rank(a.f) - rank(b.f) || a.f.name.localeCompare(b.f.name));
    nodes.forEach((n) => order(n.children));
  };
  order(roots);
  return roots;
}

/** The folder's ancestors in the same account, nearest first. */
export function folderAncestors(folders: Folder[], f: Folder): Folder[] {
  const d = f.delimiter;
  if (!d) return [];
  const out: Folder[] = [];
  let path = f.path;
  for (let cut = path.lastIndexOf(d); cut > 0; cut = path.lastIndexOf(d)) {
    path = path.slice(0, cut);
    const p = folders.find((x) => x.accountId === f.accountId && x.path === path);
    if (p) out.push(p);
  }
  return out;
}

/** INBOX and the special folders (Sent, Drafts, Deleted Items, Junk, Archive) can't be
 *  renamed or deleted; the engine refuses too. */
export function folderEditable(f: Folder): boolean {
  return f.role === null && f.path.toUpperCase() !== "INBOX";
}
