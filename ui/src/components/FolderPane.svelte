<script lang="ts">
  import { app, folderIcon, folderName, type FolderSel, type MenuItem } from "../lib/stores.svelte";
  import { folderEditable, folderTree, type FolderNode } from "../lib/foldertree";
  import type { Account, Folder } from "../lib/types";
  import Icon from "./Icon.svelte";

  const trees = $derived(app.accounts.map((acc) => ({ acc, nodes: folderTree(app.folders, acc.id) })));
  const favFolders = $derived(app.favourites.map((id) => app.folderById.get(id)).filter((f): f is Folder => !!f));
  const inboxUnread = $derived(app.folders.filter((f) => f.role === "inbox").reduce((n, f) => n + f.unread, 0));

  let dropTarget = $state<number | null>(null);

  // Reordering accounts and Favourites. Mail drags carry "application/x-otherlook-ids"; these
  // carry their own types, so neither kind of drag is ever mistaken for the other.
  const ACCOUNT_MIME = "application/x-otherlook-account";
  const FAVOURITE_MIME = "application/x-otherlook-favourite";
  type Kind = "account" | "favourite";
  const MIME: Record<Kind, string> = { account: ACCOUNT_MIME, favourite: FAVOURITE_MIME };
  let dragging = $state<{ kind: Kind; id: number } | null>(null);
  /** Where the dragged item would land: before `before` (null: at the end of its list). */
  let slot = $state<{ kind: Kind; before: number | null } | null>(null);

  const accountIds = $derived(app.accounts.map((a) => a.id));
  const favIds = $derived(favFolders.map((f) => f.id));
  const orderOf = (kind: Kind) => (kind === "account" ? accountIds : favIds);

  function reorderStart(e: DragEvent, kind: Kind, id: number) {
    if (!e.dataTransfer) return;
    e.dataTransfer.setData(MIME[kind], String(id));
    e.dataTransfer.effectAllowed = "move";
    dragging = { kind, id };
  }

  function reorderEnd() {
    dragging = null;
    slot = null;
  }

  /** Dropping on the upper half of a row lands before it, the lower half before the next one. */
  function reorderOver(e: DragEvent, kind: Kind, id: number) {
    if (!dragging || dragging.kind !== kind || !e.dataTransfer?.types.includes(MIME[kind])) return;
    e.preventDefault();
    e.stopPropagation();
    e.dataTransfer.dropEffect = "move";
    const r = (e.currentTarget as HTMLElement).getBoundingClientRect();
    const order = orderOf(kind);
    const before = e.clientY < r.top + r.height / 2 ? id : (order[order.indexOf(id) + 1] ?? null);
    const same = before === dragging.id || before === (order[order.indexOf(dragging.id) + 1] ?? null);
    slot = same ? null : { kind, before };
  }

  /** An account's whole block takes an account drag: upper half of its header lands before it, anywhere else after it. */
  function accountOver(e: DragEvent, id: number) {
    if (dragging?.kind !== "account" || !e.dataTransfer?.types.includes(ACCOUNT_MIME)) return;
    e.preventDefault();
    e.stopPropagation();
    e.dataTransfer.dropEffect = "move";
    const head = (e.currentTarget as HTMLElement).querySelector(".head.acct")!.getBoundingClientRect();
    const order = accountIds;
    const before = e.clientY < head.top + head.height / 2 ? id : (order[order.indexOf(id) + 1] ?? null);
    const same = before === dragging.id || before === (order[order.indexOf(dragging.id) + 1] ?? null);
    slot = same ? null : { kind: "account", before };
  }

  function reorderDrop(e: DragEvent, kind: Kind) {
    if (!dragging || dragging.kind !== kind || !e.dataTransfer?.types.includes(MIME[kind])) return;
    e.preventDefault();
    e.stopPropagation();
    const { id } = dragging;
    const target = slot;
    reorderEnd();
    if (!target) return;
    if (kind === "account") void app.moveAccount(id, target.before);
    else app.moveFavourite(id, target.before);
  }

  /** Move Up / Move Down for the right-click menus (also the way to reorder by touch). */
  function moveItems(kind: Kind, id: number): MenuItem[] {
    const order = orderOf(kind);
    const i = order.indexOf(id);
    const move = (before: number | null) => (kind === "account" ? void app.moveAccount(id, before) : app.moveFavourite(id, before));
    return [
      { separator: true },
      { label: "Move Up", icon: "chevronUp", disabled: i <= 0, action: () => move(order[i - 1]) },
      { label: "Move Down", icon: "chevronDown", disabled: i < 0 || i >= order.length - 1, action: () => move(order[i + 2] ?? null) },
    ];
  }

  function folderMenu(e: MouseEvent, f: Folder, inFavourites: boolean) {
    e.preventDefault();
    const fav = app.favourites.includes(f.id);
    // A server's All Mail can't be renamed or deleted, only downloaded or not.
    const editable = folderEditable(f) && !f.aggregate;
    const items: MenuItem[] = [
      { label: "Open", icon: "folderOpen", action: () => void app.openFolder(f.id) },
      { separator: true },
      { label: "New Folder…", icon: "folderNew", shortcut: "Ctrl+Shift+E", action: () => app.newFolder(f) },
      { label: "Rename Folder", icon: "folderRename", disabled: !editable, action: () => app.startRename(f, inFavourites) },
      { label: "Delete Folder", icon: "folderDelete", disabled: !editable, action: () => app.confirmDeleteFolder(f) },
      { separator: true },
      { label: "Mark All as Read", icon: "markAllRead", disabled: f.unread === 0, action: () => app.markFolderRead(f.id) },
      { label: "Update Folder", icon: "sync", disabled: !!f.notDownloaded, action: () => app.syncNow(f.accountId) },
      ...(f.notDownloaded
        ? [{ label: "Download this folder", icon: "download", action: () => app.setFolderDownload(f, true) }]
        : f.aggregate
          ? [{ label: "Stop downloading this folder", icon: "download", action: () => app.setFolderDownload(f, false) }]
          : []),
      { separator: true },
      {
        label: fav ? "Remove from Favourites" : "Add to Favourites",
        icon: fav ? "starFilled" : "star",
        action: () => app.toggleFavourite(f.id),
      },
      ...(inFavourites ? moveItems("favourite", f.id) : []),
    ];
    app.openMenu(e.clientX, e.clientY, items);
  }

  function accountMenu(e: MouseEvent, acc: Account) {
    e.preventDefault();
    app.openMenu(e.clientX, e.clientY, [
      { label: "New Folder…", icon: "folderNew", action: () => app.newFolder(null, acc.id) },
      { separator: true },
      { label: "Update Account", icon: "sync", action: () => app.syncNow(acc.id) },
      { label: "Account Settings…", icon: "settings", action: () => (app.dialog = { kind: "options", tab: "accounts" }) },
      ...moveItems("account", acc.id),
    ]);
  }

  function onDragOver(e: DragEvent, f: Folder) {
    if (!e.dataTransfer?.types.includes("application/x-otherlook-ids")) return;
    e.preventDefault();
    e.dataTransfer.dropEffect = "move";
    dropTarget = f.id;
  }

  function onDrop(e: DragEvent, f: Folder) {
    e.preventDefault();
    dropTarget = null;
    const raw = e.dataTransfer?.getData("application/x-otherlook-ids");
    if (!raw) return;
    const ids: number[] = JSON.parse(raw);
    if (f.role === "trash") app.deleteIds(ids);
    else app.moveIds(ids, f.id);
  }

  // A Favourites row takes mail (as any folder) and, separately, another favourite being reordered.
  function favOver(e: DragEvent, f: Folder) {
    if (e.dataTransfer?.types.includes(FAVOURITE_MIME)) reorderOver(e, "favourite", f.id);
    else onDragOver(e, f);
  }

  function favDrop(e: DragEvent, f: Folder) {
    if (e.dataTransfer?.types.includes(FAVOURITE_MIME)) reorderDrop(e, "favourite");
    else onDrop(e, f);
  }

  /** Inline rename: Enter (or clicking away) commits, Esc cancels. */
  function renameKey(e: KeyboardEvent, f: Folder) {
    e.stopPropagation();
    if (e.key === "Enter") {
      e.preventDefault();
      void app.renameFolder(f, (e.currentTarget as HTMLInputElement).value);
    } else if (e.key === "Escape") {
      e.preventDefault();
      app.renaming = null;
    }
  }

  function renameBlur(e: FocusEvent, f: Folder) {
    // Enter and Esc have already cleared `renaming` by the time the input goes away.
    if (app.renaming?.id === f.id) void app.renameFolder(f, (e.currentTarget as HTMLInputElement).value);
  }

  function focusSelect(el: HTMLInputElement) {
    el.focus();
    el.select();
  }

  function isSel(sel: FolderSel) {
    return app.folderSel === sel && app.section === "mail";
  }
</script>

{#snippet count(f: Folder)}
  {#if f.role === "drafts"}
    {#if f.total > 0}<span class="n total">[{f.total}]</span>{/if}
  {:else if f.unread > 0}
    <span class="n">{f.unread}</span>
  {/if}
{/snippet}

{#snippet row(f: Folder, depth: number, hasKids: boolean, nodeKey: string, suffix?: string)}
  <div
    class="folder"
    class:sel={isSel(f.id)}
    class:unread={f.unread > 0 && f.role !== "drafts"}
    class:drop={dropTarget === f.id}
    class:off={f.notDownloaded}
    class:slot-before={!nodeKey && slot?.kind === "favourite" && slot.before === f.id}
    draggable={!nodeKey && app.renaming?.id !== f.id}
    ondragstart={(e) => !nodeKey && reorderStart(e, "favourite", f.id)}
    ondragend={reorderEnd}
    title={f.notDownloaded ? "Not downloaded (would duplicate your other folders)" : undefined}
    style="padding-left:{18 + depth * 16}px"
    role="treeitem"
    aria-selected={isSel(f.id)}
    tabindex="0"
    onclick={() => void app.openFolder(f.id)}
    onkeydown={(e) => e.key === "Enter" && void app.openFolder(f.id)}
    oncontextmenu={(e) => folderMenu(e, f, !nodeKey)}
    ondragover={(e) => (nodeKey ? onDragOver(e, f) : favOver(e, f))}
    ondragleave={() => dropTarget === f.id && (dropTarget = null)}
    ondrop={(e) => (nodeKey ? onDrop(e, f) : favDrop(e, f))}
  >
    {#if hasKids}
      <button
        class="tw"
        aria-label={app.closedNodes.has(nodeKey) ? "Expand" : "Collapse"}
        onclick={(e) => {
          e.stopPropagation();
          app.toggleNode(nodeKey);
        }}
      >
        <Icon name={app.closedNodes.has(nodeKey) ? "chevronRight" : "chevronDown"} size={12} />
      </button>
    {/if}
    <Icon name={folderIcon(f)} size={16} />
    {#if app.renaming?.id === f.id && app.renaming.inFavourites === !nodeKey}
      <input
        class="rename"
        value={f.name}
        aria-label="Folder name"
        spellcheck="false"
        use:focusSelect
        onkeydown={(e) => renameKey(e, f)}
        onblur={(e) => renameBlur(e, f)}
        onclick={(e) => e.stopPropagation()}
        ondblclick={(e) => e.stopPropagation()}
        oncontextmenu={(e) => e.stopPropagation()}
      />
    {:else}
      <span class="name">{folderName(f)}{#if suffix}<span class="suffix">{suffix}</span>{/if}</span>
      {@render count(f)}
    {/if}
  </div>
{/snippet}

{#snippet nodes(list: FolderNode[])}
  {#each list as n (n.f.id)}
    {@render row(n.f, n.depth, n.children.length > 0, `f:${n.f.id}`)}
    {#if n.children.length && !app.closedNodes.has(`f:${n.f.id}`)}
      {@render nodes(n.children)}
    {/if}
  {/each}
{/snippet}

<nav class="pane" aria-label="Folders">
  <div class="top">
    <button
      class="collapse"
      title="Minimise the Folder Pane"
      onclick={() => app.setSetting("folderPane.collapsed", "true")}
    >
      <Icon name="chevronLeft" size={14} />
    </button>
  </div>

  <div class="scroll" role="tree">
    {#if app.accounts.length}
    <button class="head" onclick={() => app.toggleNode("fav")}>
      <Icon name={app.closedNodes.has("fav") ? "chevronRight" : "chevronDown"} size={12} />
      <span>Favourites</span>
    </button>
    {#if !app.closedNodes.has("fav")}
      {#if app.unifiedInbox}
        <div
          class="folder"
          class:sel={isSel("unified")}
          class:unread={inboxUnread > 0}
          style="padding-left:18px"
          role="treeitem"
          aria-selected={isSel("unified")}
          tabindex="0"
          onclick={() => void app.openFolder("unified")}
          onkeydown={(e) => e.key === "Enter" && void app.openFolder("unified")}
        >
          <Icon name="unified" size={16} />
          <span class="name">All Inboxes</span>
          {#if inboxUnread > 0}<span class="n">{inboxUnread}</span>{/if}
        </div>
      {/if}
      {#each favFolders as f (f.id)}
        {@render row(f, 0, false, "", app.accounts.length > 1 ? (app.accountById.get(f.accountId)?.name ?? "") : "")}
      {/each}
      {#if slot?.kind === "favourite" && slot.before === null}<div class="tail"></div>{/if}
      {#if !app.unifiedInbox && favFolders.length === 0}
        <div class="hint">Right-click a folder and choose Add to Favourites.</div>
      {/if}
    {/if}
    {/if}

    {#each trees as { acc, nodes: list } (acc.id)}
      <div class="block" role="group" ondragover={(e) => accountOver(e, acc.id)} ondrop={(e) => reorderDrop(e, "account")}>
      <button
        class="head acct"
        class:slot-before={slot?.kind === "account" && slot.before === acc.id}
        class:moving={dragging?.kind === "account" && dragging.id === acc.id}
        draggable="true"
        ondragstart={(e) => reorderStart(e, "account", acc.id)}
        ondragend={reorderEnd}
        onclick={() => app.toggleNode(`a:${acc.id}`)}
        oncontextmenu={(e) => accountMenu(e, acc)}
        title={acc.name}
      >
        <Icon name={app.closedNodes.has(`a:${acc.id}`) ? "chevronRight" : "chevronDown"} size={12} />
        <span class="email">{acc.email}</span>
      </button>
      {#if !app.closedNodes.has(`a:${acc.id}`)}
        {@render nodes(list)}
        {@const queued = app.outbox.filter((o) => o.accountId === acc.id)}
        {#if queued.length}
          {@const sel = app.folderSel === "outbox" && (app.outboxAccount ?? acc.id) === acc.id && app.section === "mail"}
          <div
            class="folder outbox"
            class:sel
            class:unread={queued.some((o) => o.status === "failed" || o.status === "unconfirmed" || o.status === "heldOverdue")}
            style="padding-left:18px"
            role="treeitem"
            aria-selected={sel}
            tabindex="0"
            title="Messages waiting to be sent with Send Later"
            onclick={() => app.openOutbox(acc.id)}
            onkeydown={(e) => e.key === "Enter" && app.openOutbox(acc.id)}
          >
            <Icon name="outbox" size={16} />
            <span class="name">Outbox</span>
            <span class="n total">[{queued.length}]</span>
          </div>
        {/if}
      {/if}
      </div>
    {/each}

    {#if slot?.kind === "account" && slot.before === null}<div class="tail"></div>{/if}

    {#if app.accounts.length === 0}
      <div class="empty">
        <p>No accounts yet.</p>
        <button class="btn primary small" onclick={() => (app.dialog = { kind: "account" })}>Add Account</button>
      </div>
    {/if}
  </div>
</nav>

<style>
  .pane {
    flex: 1;
    min-height: 0;
    display: flex;
    flex-direction: column;
  }
  .top {
    flex: none;
    display: flex;
    justify-content: flex-end;
    padding: 4px 6px 0;
    height: 28px;
  }
  .collapse {
    width: 24px;
    height: 24px;
    border: 0;
    border-radius: var(--r);
    background: none;
    color: var(--fg-3);
    display: flex;
    align-items: center;
    justify-content: center;
  }
  .collapse:hover {
    background: var(--hover);
    color: var(--fg);
  }
  .scroll {
    flex: 1;
    min-height: 0;
    overflow-y: auto;
    overflow-x: hidden;
    padding: 0 0 12px;
  }
  .head {
    display: flex;
    align-items: center;
    gap: 6px;
    width: 100%;
    height: 30px;
    padding: 0 10px 0 6px;
    margin-top: 2px;
    border: 0;
    background: none;
    color: var(--fg);
    font-weight: 600;
    text-align: left;
  }
  .head.acct {
    margin-top: 10px;
  }
  .head :global(.icon) {
    color: var(--fg-3);
  }
  .head:hover {
    background: var(--hover);
  }
  .email {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .folder {
    position: relative;
    display: flex;
    align-items: center;
    gap: 8px;
    height: 30px;
    padding-right: 12px;
    color: var(--fg-2);
    outline-offset: -2px;
  }
  :global([data-density="compact"]) .folder {
    height: 26px;
  }
  .folder:hover {
    background: var(--hover);
  }
  .folder.sel {
    background: var(--sel);
    color: var(--fg);
  }
  .folder.sel::before {
    content: "";
    position: absolute;
    left: 0;
    top: 6px;
    bottom: 6px;
    width: 3px;
    border-radius: 0 2px 2px 0;
    background: var(--accent);
  }
  .slot-before {
    box-shadow: inset 0 2px 0 var(--accent);
  }
  .head.moving {
    opacity: 0.5;
  }
  .tail {
    height: 2px;
    margin-top: -2px;
    background: var(--accent);
  }
  .folder.drop {
    background: var(--accent-soft);
    box-shadow: inset 0 0 0 1px var(--accent);
  }
  .folder :global(.icon) {
    color: var(--fg-3);
  }
  .folder.off:not(.sel) {
    color: var(--fg-3);
    opacity: 0.6;
  }
  .folder.sel :global(.icon) {
    color: var(--accent-text);
  }
  .tw {
    position: absolute;
    margin-left: -17px;
    width: 16px;
    height: 20px;
    border: 0;
    padding: 0;
    background: none;
    color: var(--fg-3);
    display: flex;
    align-items: center;
    justify-content: center;
  }
  .name {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .unread .name {
    font-weight: 600;
    color: var(--fg);
  }
  .rename {
    flex: 1;
    min-width: 0;
    height: 24px;
    padding: 0 6px;
    margin-left: -7px;
    border: 1px solid var(--accent);
    border-radius: var(--r-sm);
    background: var(--bg);
    color: var(--fg);
    font: inherit;
    outline: none;
  }
  .suffix {
    margin-left: 6px;
    color: var(--fg-4);
    font-weight: 400;
    font-size: 12px;
  }
  .n {
    color: var(--accent-text);
    font-weight: 600;
    font-variant-numeric: tabular-nums;
  }
  .n.total {
    color: var(--fg-3);
    font-weight: 400;
  }
  .hint {
    padding: 4px 12px 6px 26px;
    color: var(--fg-4);
    font-size: 12px;
  }
  .empty {
    padding: 24px 16px;
    color: var(--fg-3);
  }

  /* Phone layout (styles/touch.css): 48px rows, and the expand arrow a full target at the end
     of the row, where there's room for it. */
  :global(:root.phone) .head {
    height: var(--touch-target);
    gap: 10px;
    padding: 0 16px 0 14px;
    font-size: 15px;
  }
  :global(:root.phone) .head.acct {
    margin-top: 8px;
  }
  :global(:root.phone) .folder {
    height: var(--touch-target);
    gap: 14px;
    padding-right: 16px;
    font-size: var(--touch-text);
  }
  :global(:root.phone) .folder:has(.tw) {
    padding-right: 48px;
  }
  :global(:root.phone) .folder :global(.icon) {
    width: 20px;
    height: 20px;
  }
  :global(:root.phone) .tw {
    right: 0;
    top: 0;
    margin: 0;
    width: var(--touch-target);
    height: var(--touch-target);
  }
  :global(:root.phone) .folder .tw :global(.icon) {
    width: 16px;
    height: 16px;
  }
  :global(:root.phone) .suffix,
  :global(:root.phone) .hint {
    font-size: var(--touch-text-2);
  }
</style>
