<script lang="ts">
  import Gwyn from "./Gwyn.svelte";
  import { app, folderName, type MenuItem } from "../lib/stores.svelte";
  import { isAndroid, mobile } from "../lib/mobile.svelte";
  import type { GroupRow, MsgRow, Row } from "../lib/listmodel";
  import { formatSize, listDate, receivedDate } from "../lib/format";
  import { whenLong, whenShort } from "../lib/schedule";
  import { linkedTaskFor, openFollowUpMenu, openTaskItem } from "../lib/followup";
  import Icon from "./Icon.svelte";
  import SearchBox from "./SearchBox.svelte";

  // ---- Geometry (fixed heights per density and layout keep virtualisation cheap) ----

  // Phones always get the two-line card rows.
  const card = $derived(mobile.active || app.readingPane === "right");
  const compact = $derived(app.density === "compact");
  // The phone's rows are taller for its bigger text, and its group rows a full touch target.
  const MH = $derived(mobile.active ? (compact ? 76 : 88) : card ? (compact ? 58 : 74) : compact ? 26 : 32);
  const GH = $derived(mobile.active ? 48 : compact ? 28 : 32);
  const BUFFER = 8;

  let viewport = $state<HTMLDivElement | null>(null);
  let scrollTop = $state(0);
  let viewH = $state(600);

  const tops = $derived.by(() => {
    const rows = app.rows;
    const t = new Float64Array(rows.length + 1);
    for (let i = 0; i < rows.length; i++) t[i + 1] = t[i] + (rows[i].kind === "group" ? GH : MH);
    return t;
  });
  const total = $derived(tops[tops.length - 1] ?? 0);

  function indexAt(y: number) {
    let lo = 0;
    let hi = tops.length - 2;
    while (lo < hi) {
      const mid = (lo + hi + 1) >> 1;
      if (tops[mid] <= y) lo = mid;
      else hi = mid - 1;
    }
    return Math.max(0, lo);
  }

  const range = $derived.by(() => {
    if (!app.rows.length) return [0, 0] as const;
    const start = Math.max(0, indexAt(scrollTop) - BUFFER);
    const end = Math.min(app.rows.length, indexAt(scrollTop + viewH) + BUFFER + 1);
    return [start, end] as const;
  });
  const visible = $derived(app.rows.slice(range[0], range[1]).map((row, i) => ({ row, top: tops[range[0] + i] })));

  $effect(() => {
    if (!viewport) return;
    const ro = new ResizeObserver(() => (viewH = viewport!.clientHeight));
    ro.observe(viewport);
    viewH = viewport.clientHeight;
    return () => ro.disconnect();
  });

  // Back to the top when the list itself changes.
  $effect(() => {
    void app.folderSel;
    void app.arrange;
    void app.filter;
    void (app.searchResults === null);
    if (viewport) viewport.scrollTop = 0;
    scrollTop = 0;
  });

  // Keep the focused row in view after keyboard moves and deletes.
  $effect(() => {
    void app.scrollTick;
    const id = app.focusId;
    if (!viewport || id == null) return;
    const i = app.rows.findIndex((r) => r.kind === "msg" && r.m.id === id);
    if (i < 0) return;
    const top = tops[i];
    const h = MH;
    const st = viewport.scrollTop;
    const header = i > 0 && app.rows[i - 1].kind === "group" ? GH : 0;
    if (top - header < st) viewport.scrollTop = top - header;
    else if (top + h > st + viewport.clientHeight) viewport.scrollTop = top + h - viewport.clientHeight;
  });

  function onScroll() {
    if (!viewport) return;
    scrollTop = viewport.scrollTop;
    if (scrollTop + viewH > total - MH * 30) void app.loadMore();
  }

  // ---- Mouse --------------------------------------------------------------------

  /** Selected on mouse-down but not yet marked read: that waits for the click, which a
   *  drag never makes (dragging a message away isn't reading it). */
  let readOnClick: number | null = null;

  function onRowDown(e: MouseEvent, r: MsgRow) {
    if (e.button !== 0) return;
    const id = r.m.id;
    readOnClick = null;
    if (e.ctrlKey || e.metaKey) app.toggleSelect(id);
    else if (e.shiftKey) app.extendTo(id);
    else if (!app.selection.has(id)) {
      app.selectOnly(id, { markRead: false });
      readOnClick = id;
    }
  }

  function onRowClick(e: MouseEvent, r: MsgRow) {
    if (e.ctrlKey || e.metaKey || e.shiftKey) return;
    const pending = readOnClick === r.m.id;
    readOnClick = null;
    if (pending || app.selection.size > 1 || app.focusId !== r.m.id) app.selectOnly(r.m.id);
  }

  function onDragStart(e: DragEvent, r: MsgRow) {
    readOnClick = null;
    if (!app.selection.has(r.m.id)) app.selectOnly(r.m.id, { markRead: false });
    const ids = app.effectiveIds();
    e.dataTransfer?.setData("application/x-otherlook-ids", JSON.stringify(ids));
    e.dataTransfer?.setData("text/plain", `${ids.length} item${ids.length === 1 ? "" : "s"}`);
    if (e.dataTransfer) e.dataTransfer.effectAllowed = "move";
  }

  async function rowMenu(e: MouseEvent, r: MsgRow) {
    e.preventDefault();
    if (!app.selection.has(r.m.id)) app.selectOnly(r.m.id);
    const ids = app.effectiveIds();
    const idSet = new Set(ids);
    const sel = app.shown.filter((m) => idSet.has(m.id));
    const anyUnread = sel.some((m) => !m.isRead);
    const anyUnflagged = sel.some((m) => !m.isFlagged);
    const single = ids.length === 1;
    const m = r.m;
    const allSnoozed = ids.every((id) => app.snoozedUntil(id) != null);
    const linked = await linkedTaskFor(ids);
    const items: MenuItem[] = [
      ...(single
        ? [
            { label: "Open", icon: "external", shortcut: "Enter", action: () => app.open(m.id) },
            { separator: true },
            { label: "Reply", icon: "reply", shortcut: "Ctrl+R", action: () => app.reply(false) },
            { label: "Reply All", icon: "replyAll", shortcut: "Ctrl+Shift+R", action: () => app.reply(true) },
            { label: "Forward", icon: "forward", shortcut: "Ctrl+F", action: () => app.forward() },
            { separator: true },
          ]
        : []),
      anyUnread
        ? { label: "Mark as Read", icon: "read", shortcut: "Ctrl+Q", action: () => app.markRead(ids, true) }
        : { label: "Mark as Unread", icon: "unread", shortcut: "Ctrl+U", action: () => app.markRead(ids, false) },
      anyUnflagged
        ? { label: "Flag", icon: "flag", shortcut: "Insert", action: () => app.setFlag(ids, true) }
        : { label: "Clear Flag", icon: "flag", action: () => app.setFlag(ids, false) },
      linked
        ? openTaskItem(linked)
        : { label: "Add as Task…", icon: "tasks", action: () => openFollowUpMenu({ x: e.clientX, y: e.clientY }, ids) },
      { separator: true },
      {
        label: allSnoozed ? "Snooze Again…" : "Snooze…",
        icon: "snooze",
        action: () => app.openMenu(e.clientX, e.clientY, app.snoozeMenuItems(ids), 240),
      },
      ...(allSnoozed ? [{ label: "Unsnooze", icon: "inbox", action: () => app.unsnoozeIds(ids) }] : []),
      { label: "Move to Folder…", icon: "move", shortcut: "Ctrl+Shift+V", action: () => (app.dialog = { kind: "move", ids }) },
      { label: "Archive", icon: "archive", shortcut: "Backspace", action: () => app.archiveIds(ids) },
      { label: "Delete", icon: "delete", shortcut: "Del", action: () => app.deleteIds(ids) },
      { separator: true },
      { label: `Find messages from ${m.fromName}`, icon: "search", action: () => app.setSearch(m.fromEmail) },
      {
        label: `Delete all from ${m.fromName}…`,
        icon: "junk",
        disabled: typeof app.folderSel !== "number",
        action: () => senderDialog(m.fromEmail, m.fromName),
      },
    ];
    app.openMenu(e.clientX, e.clientY, items, 240);
  }

  function senderDialog(email: string, name: string) {
    if (typeof app.folderSel !== "number") return;
    const key = email.trim().toLowerCase();
    const count =
      app.senderCounts?.get(key)?.count ?? app.shown.filter((m) => m.fromEmail.trim().toLowerCase() === key).length;
    app.dialog = { kind: "deleteSender", folderId: app.folderSel, email, name, count };
  }

  /** Every message in a group: for a sender, all of theirs in the folder (from the engine,
   *  not just the loaded pages); for a date or size group, its loaded rows. */
  function withGroup(g: GroupRow, fn: (ids: number[]) => void) {
    if (!g.email) return fn(g.ids);
    void app.bulkIds(g.email).then((ids) => {
      if (ids.length) fn(ids);
    });
  }

  function selectGroup(g: GroupRow) {
    if (g.email) app.selectSender(g.email, g.ids[0]);
    else app.selectIds(g.ids, g.ids[0]);
  }

  function onGroupClick(e: MouseEvent, g: GroupRow) {
    if (e.ctrlKey || e.metaKey) {
      const s = new Set(app.selection);
      g.ids.forEach((id) => s.add(id));
      app.selectIds([...s], g.ids[0]);
    } else selectGroup(g);
  }

  function groupMenu(e: MouseEvent, g: GroupRow) {
    e.preventDefault();
    selectGroup(g);
    const n = g.count;
    const items: MenuItem[] = [
      { label: `Select all ${n}`, icon: "check", action: () => selectGroup(g) },
      { label: "Mark all as Read", icon: "read", disabled: g.unread === 0, action: () => withGroup(g, (ids) => app.markRead(ids, true)) },
      { separator: true },
      { label: `Archive all ${n}`, icon: "archive", action: () => withGroup(g, (ids) => app.archiveIds(ids)) },
      { label: `Delete all ${n}`, icon: "delete", danger: true, action: () => withGroup(g, (ids) => app.deleteIds(ids)) },
    ];
    if (g.email && typeof app.folderSel === "number") {
      items.push({ separator: true }, { label: `Delete all from ${g.label}…`, icon: "junk", action: () => senderDialog(g.email!, g.label) });
    }
    items.push(
      { separator: true },
      { label: "Collapse All Groups", action: () => (app.collapsedGroups = new Set(app.rows.filter((r) => r.kind === "group").map((r) => r.key))) },
      { label: "Expand All Groups", action: () => (app.collapsedGroups = new Set()) },
    );
    app.openMenu(e.clientX, e.clientY, items, 220);
  }

  // ---- Header -------------------------------------------------------------------

  const arrangeLabel = $derived(app.arrange === "from" ? "By From" : app.arrange === "size" ? "By Size" : "By Date");

  function arrangeMenu(e: MouseEvent) {
    app.openMenuAt(e.currentTarget as Element, [
      { label: "Date", checked: app.arrange === "date", action: () => app.setArrange("date") },
      { label: "From", checked: app.arrange === "from", action: () => app.setArrange("from") },
      { label: "Size", checked: app.arrange === "size", action: () => app.setArrange("size") },
      { separator: true },
      { label: "Newest on top", checked: app.arrange === "date" && !app.reverse, disabled: app.arrange !== "date", action: () => app.setReverse(false) },
      { label: "Oldest on top", checked: app.arrange === "date" && app.reverse, disabled: app.arrange !== "date", action: () => app.setReverse(true) },
      { separator: true },
      { label: "Show as Conversations", checked: app.conversations, action: () => app.setConversations(!app.conversations) },
    ], 200);
  }

  function sortBy(a: "date" | "from" | "size") {
    if (a === "date" && app.arrange === "date") app.setReverse(!app.reverse);
    else app.setArrange(a);
  }

  const searchTitle = $derived(app.searchResults ? `${app.searchResults.length === 1000 ? "1000+" : app.searchResults.length} results` : "");
  const emptyText = $derived(
    app.searchResults
      ? `Nothing matches “${app.searchText.trim()}”. Try fewer words, or search All Mailboxes.`
      : app.currentFolder?.notDownloaded
        ? `This folder isn't downloaded, because it would duplicate your other folders. To download it, ${isAndroid ? "touch and hold" : "right-click"} it and choose Download this folder.`
        : app.filter === "unread"
        ? "No unread messages here."
        : "This folder is empty.",
  );

  function where(id: number) {
    const f = app.folderById.get(id);
    return f ? folderName(f) : "";
  }

  const dateOf = (t: number) => (card ? listDate(t) : receivedDate(t));
</script>

{#snippet when(m: MsgRow["m"])}
  {@const until = app.snoozedUntil(m.id)}
  {#if until != null}
    <span class="snz" title="Snoozed until {whenLong(until)}"><Icon name="clock" size={12} />{whenShort(until)}</span>
  {:else}
    {dateOf(m.date)}
  {/if}
{/snippet}

{#snippet backTag(m: MsgRow["m"])}
  {#if app.backFromSnooze(m.id)}
    <span class="back" title="Back from snooze"><Icon name="clock" size={11} />Snoozed</span>
  {/if}
{/snippet}

{#snippet quick(m: MsgRow["m"])}
  <span class="quick">
    <button
      class="qa flag"
      class:on={m.isFlagged}
      title={m.isFlagged ? "Clear flag" : "Flag this message"}
      onmousedown={(e) => {
        e.stopPropagation();
        e.preventDefault(); // keep focus in the list so its keys still work
      }}
      onclick={(e) => {
        e.stopPropagation();
        app.setFlag([m.id], !m.isFlagged);
      }}
    >
      <Icon name={m.isFlagged ? "flagFilled" : "flag"} size={14} />
    </button>
    <button
      class="qa del"
      title="Delete"
      onmousedown={(e) => {
        e.stopPropagation();
        e.preventDefault(); // keep focus in the list so its keys still work
      }}
      onclick={(e) => {
        e.stopPropagation();
        app.deleteIds(app.selection.has(m.id) ? app.effectiveIds() : [m.id]);
      }}
    >
      <Icon name="delete" size={14} />
    </button>
  </span>
{/snippet}

{#snippet replied(m: MsgRow["m"])}
  {#if m.isAnswered}<span class="repliedmark" title="You replied to this message"><Icon name="reply" size={13} /></span>{/if}
{/snippet}

{#snippet chevron(r: MsgRow)}
  {#if r.thread}
    <button
      class="tw"
      aria-label={r.thread.expanded ? "Collapse conversation" : "Expand conversation"}
      onmousedown={(e) => {
        e.stopPropagation();
        e.preventDefault(); // keep focus in the list so its keys still work
      }}
      onclick={(e) => {
        e.stopPropagation();
        app.toggleThread(r.m.threadId);
      }}
    >
      <Icon name={r.thread.expanded ? "chevronDown" : "chevronRight"} size={12} />
    </button>
  {/if}
{/snippet}

{#snippet msgRow(r: MsgRow, top: number)}
  {@const m = r.m}
  {@const unread = r.thread ? r.thread.unread > 0 : !m.isRead}
  <!-- Keyboard navigation for the list is handled globally (lib/shortcuts.ts). -->
  <!-- svelte-ignore a11y_click_events_have_key_events -->
  <div
    class="row msg"
    class:card
    class:unread
    class:sel={app.selection.has(m.id)}
    class:focus={app.focusId === m.id}
    class:child={r.depth === 1}
    class:flagged={m.isFlagged}
    style="transform:translateY({top}px); height:{MH}px"
    role="option"
    aria-selected={app.selection.has(m.id)}
    tabindex="-1"
    draggable="true"
    onmousedown={(e) => onRowDown(e, r)}
    onclick={(e) => onRowClick(e, r)}
    ondblclick={() => app.open(m.id)}
    oncontextmenu={(e) => rowMenu(e, r)}
    ondragstart={(e) => onDragStart(e, r)}
  >
    {#if card}
      <div class="l1">
        {@render chevron(r)}
        {#if m.isDraft}<span class="draftmark">[Draft]</span>{/if}<span class="from">{app.currentFolder?.role === "sent" || m.isDraft ? m.toDisplay || "(no recipient)" : m.fromName}</span>
        {#if r.thread}<span class="tcount">{r.thread.count}</span>{/if}
        {@render quick(m)}
      </div>
      <div class="l2">
        <span class="subj">{@render replied(m)}{m.subject || "(no subject)"}</span>
        {#if r.thread ? r.thread.hasAttachments : m.hasAttachments}<Icon name="attach" size={13} />{/if}
        <span class="date">{@render when(m)}</span>
      </div>
      <div class="l3">
        {#if app.searchResults}<span class="where">{where(m.folderId)}</span>{/if}
        {@render backTag(m)}
        <span class="snip">{m.snippet}</span>
        {#if m.isFlagged}<span class="flagmark"><Icon name="flagFilled" size={13} /></span>{/if}
      </div>
    {:else}
      <span class="c-att">{#if m.hasAttachments}<Icon name="attach" size={13} />{/if}</span>
      <span class="c-from">{@render chevron(r)}<span class="from">{app.currentFolder?.role === "sent" || m.isDraft ? m.toDisplay : m.fromName}</span>{#if r.thread}<span class="tcount">{r.thread.count}</span>{/if}</span>
      <span class="c-subj">{@render backTag(m)}<span class="subj">{@render replied(m)}{m.subject || "(no subject)"}</span><span class="snip">{m.snippet}</span></span>
      {#if app.searchResults}<span class="c-where">{where(m.folderId)}</span>{/if}
      <span class="c-date">{@render when(m)}</span>
      <span class="c-size">{formatSize(m.size)}</span>
      <span class="c-flag">{@render quick(m)}{#if m.isFlagged}<span class="flagmark"><Icon name="flagFilled" size={13} /></span>{/if}</span>
    {/if}
  </div>
{/snippet}

{#snippet groupRow(g: GroupRow, top: number)}
  <div
    class="row group"
    style="transform:translateY({top}px); height:{GH}px"
    role="button"
    tabindex="-1"
    onclick={(e) => onGroupClick(e, g)}
    oncontextmenu={(e) => groupMenu(e, g)}
    onkeydown={() => {}}
  >
    <button
      class="tw"
      aria-label={g.collapsed ? "Expand group" : "Collapse group"}
      onclick={(e) => {
        e.stopPropagation();
        app.toggleGroup(g.key);
      }}
    >
      <Icon name={g.collapsed ? "chevronRight" : "chevronDown"} size={12} />
    </button>
    <span class="glabel">{g.label}</span>
    {#if app.arrange !== "date" || app.searchResults}<span class="gcount">{g.count}</span>{/if}
    {#if g.email}
      <span class="gacts">
        <button
          class="ga"
          title="Archive all {g.count}"
          onmousedown={(e) => e.preventDefault()}
          onclick={(e) => {
            e.stopPropagation();
            withGroup(g, (ids) => app.archiveIds(ids));
          }}><Icon name="archive" size={14} /></button
        >
        <button
          class="ga"
          title="Delete all {g.count}"
          onmousedown={(e) => e.preventDefault()}
          onclick={(e) => {
            e.stopPropagation();
            withGroup(g, (ids) => app.deleteIds(ids));
          }}><Icon name="delete" size={14} /></button
        >
        <button
          class="ga"
          title="More"
          onclick={(e) => {
            e.stopPropagation();
            groupMenu(e, g);
          }}><Icon name="more" size={14} /></button
        >
      </span>
    {/if}
  </div>
{/snippet}

<section class="list" aria-label="Messages" data-msglist>
  <SearchBox />

  <div class="head">
    {#if app.searchResults}
      <span class="results">{searchTitle}</span>
    {:else}
      <div class="filters" role="tablist">
        <button class:on={app.filter === "all"} role="tab" aria-selected={app.filter === "all"} onclick={() => app.setFilter("all")}>All</button>
        <button class:on={app.filter === "unread"} role="tab" aria-selected={app.filter === "unread"} onclick={() => app.setFilter("unread")}>Unread</button>
      </div>
    {/if}
    <span class="grow"></span>
    {#if !app.searchResults}
      <button class="arr" onclick={arrangeMenu}>{arrangeLabel} <Icon name="chevronDown" size={11} /></button>
      {#if app.arrange === "date"}
        <button class="arr" title={app.reverse ? "Oldest on top" : "Newest on top"} onclick={() => app.setReverse(!app.reverse)}>
          {app.reverse ? "Oldest" : "Newest"}
          <Icon name={app.reverse ? "sortUp" : "sortDown"} size={12} />
        </button>
      {/if}
    {/if}
  </div>

  {#if !card}
    <div class="cols" class:searching={!!app.searchResults}>
      <span class="c-att" title="Attachment"><Icon name="attach" size={12} /></span>
      <button class="c-from" onclick={() => sortBy("from")}>{app.currentFolder?.role === "sent" ? "To" : "From"}</button>
      <span class="c-subj">Subject</span>
      {#if app.searchResults}<span class="c-where">In Folder</span>{/if}
      <button class="c-date" onclick={() => sortBy("date")}>
        {app.currentFolder?.role === "snoozed" ? "Snoozed until" : "Received"} {#if app.arrange === "date"}<Icon name={app.reverse ? "sortUp" : "sortDown"} size={11} />{/if}
      </button>
      <button class="c-size" onclick={() => sortBy("size")}>Size</button>
      <span class="c-flag" title="Flag status"><Icon name="flag" size={12} /></span>
    </div>
  {/if}

  <div class="viewport" class:table={!card} class:searching={!!app.searchResults} bind:this={viewport} onscroll={onScroll} role="listbox" aria-multiselectable="true" tabindex="-1">
    {#if app.rows.length === 0 && !app.loadingList && !app.searching}
      <div class="empty"><Gwyn size={52} /><span>{app.accounts.length === 0 ? "Add an account to see your mail here." : app.folderSel == null && !app.searchResults ? "Pick a folder to see its mail." : emptyText}</span></div>
    {/if}
    <div class="spacer" style="height:{total}px">
      {#each visible as { row, top } (row.key)}
        {#if row.kind === "group"}
          {@render groupRow(row, top)}
        {:else}
          {@render msgRow(row, top)}
        {/if}
      {/each}
    </div>
    {#if app.loadingMore}
      <div class="more"><span class="spinner"></span> Loading more…</div>
    {/if}
  </div>
</section>

<style>
  .list {
    height: 100%;
    display: flex;
    flex-direction: column;
    min-width: 0;
    min-height: 0;
    background: var(--bg);
  }
  .head {
    flex: none;
    display: flex;
    align-items: center;
    gap: 2px;
    height: 34px;
    padding: 0 8px 0 10px;
    border-bottom: 1px solid var(--divider);
  }
  .filters {
    display: flex;
    gap: 2px;
  }
  .filters button {
    position: relative;
    height: 28px;
    padding: 0 8px;
    border: 0;
    background: none;
    color: var(--fg-3);
    border-radius: var(--r);
  }
  .filters button:hover {
    color: var(--fg);
    background: var(--hover);
  }
  .filters button.on {
    color: var(--accent-text);
    font-weight: 600;
  }
  .filters button.on::after {
    content: "";
    position: absolute;
    left: 8px;
    right: 8px;
    bottom: 1px;
    height: 2px;
    border-radius: 2px;
    background: var(--accent);
  }
  .results {
    font-weight: 600;
    padding-left: 2px;
  }
  .grow {
    flex: 1;
  }
  .arr {
    display: flex;
    align-items: center;
    gap: 4px;
    height: 26px;
    padding: 0 7px;
    border: 0;
    border-radius: var(--r);
    background: none;
    color: var(--fg-2);
    font-size: 12.5px;
  }
  .arr:hover {
    background: var(--hover);
  }

  .viewport {
    position: relative;
    flex: 1;
    min-height: 0;
    overflow-y: auto;
    overflow-x: hidden;
    outline: none;
    contain: strict;
  }
  .spacer {
    position: relative;
    width: 100%;
  }
  .row {
    position: absolute;
    left: 0;
    right: 0;
    top: 0;
    contain: layout paint;
  }

  /* group headers */
  .group {
    display: flex;
    align-items: center;
    gap: 6px;
    padding: 0 10px 0 6px;
    color: var(--fg-2);
    font-weight: 600;
    font-size: 12.5px;
    background: var(--bg);
    border-bottom: 1px solid var(--divider);
  }
  .group:hover {
    background: var(--hover);
  }
  .glabel {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    min-width: 0;
  }
  .gcount {
    color: var(--fg-4);
    font-weight: 400;
    font-variant-numeric: tabular-nums;
  }
  .gacts {
    margin-left: auto;
    display: none;
    gap: 2px;
  }
  .group:hover .gacts {
    display: flex;
  }
  .ga {
    width: 26px;
    height: 24px;
    border: 0;
    border-radius: var(--r);
    background: none;
    color: var(--fg-3);
    display: flex;
    align-items: center;
    justify-content: center;
  }
  .ga:hover {
    background: var(--press);
    color: var(--fg);
  }

  .tw {
    width: 18px;
    height: 20px;
    padding: 0;
    border: 0;
    border-radius: var(--r-sm);
    background: none;
    color: var(--fg-3);
    display: inline-flex;
    align-items: center;
    justify-content: center;
    flex: none;
  }
  .tw:hover {
    background: var(--press);
  }

  /* message rows */
  .msg {
    color: var(--fg-2);
    border-bottom: 1px solid var(--divider);
    outline: none;
  }
  .msg::before {
    content: "";
    position: absolute;
    left: 0;
    top: 0;
    bottom: 0;
    width: 3px;
  }
  .msg.unread::before {
    background: var(--unread-bar);
  }
  .msg:hover {
    background: var(--hover);
  }
  .msg.sel {
    background: var(--sel);
  }
  .msg.sel:hover {
    background: var(--sel-hover);
  }
  .msg.focus.sel {
    box-shadow: inset 0 0 0 1px color-mix(in srgb, var(--accent) 45%, transparent);
  }
  .from {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    min-width: 0;
    color: var(--fg);
  }
  .unread .from {
    font-weight: 700;
  }
  .subj {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    min-width: 0;
  }
  .unread .subj {
    color: var(--accent-text);
    font-weight: 600;
  }
  /* Replied to: Outlook's reply arrow, before the subject, in the accent colour. */
  .repliedmark {
    display: inline-flex;
    vertical-align: -2px;
    margin-right: 5px;
    color: var(--accent-text);
  }
  .repliedmark :global(.icon),
  .card .l2 .repliedmark :global(.icon) {
    color: inherit;
  }
  .snip {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    min-width: 0;
    color: var(--fg-3);
  }
  .draftmark {
    flex: none;
    color: var(--danger);
  }
  .msg:is(:hover, .sel) .draftmark {
    color: var(--danger-sel);
  }
  .tcount {
    flex: none;
    color: var(--fg-3);
    font-size: 11.5px;
    padding: 0 5px;
    border-radius: var(--r-xl);
    background: var(--bg-sunken);
    line-height: 16px;
  }
  .date {
    flex: none;
    margin-left: auto;
    color: var(--fg-3);
    font-size: 12px;
    font-variant-numeric: tabular-nums;
  }
  .unread .date {
    color: var(--accent-text);
    font-weight: 600;
  }

  /* card layout (reading pane on the right) */
  .card {
    display: flex;
    flex-direction: column;
    justify-content: center;
    gap: 1px;
    padding: 0 10px 0 20px;
  }
  .card.child {
    padding-left: 38px;
  }
  .card > div {
    display: flex;
    align-items: center;
    gap: 6px;
    min-width: 0;
    height: 19px;
  }
  .card .l1 .from {
    font-size: 13.5px;
  }
  .card .l1 .tw {
    margin-left: -17px;
    margin-right: -5px;
    width: 16px;
  }
  .card .l2 :global(.icon) {
    color: var(--fg-3);
    flex: none;
  }
  .card .l3 {
    font-size: 12.5px;
  }
  :global([data-density="compact"]) .card {
    gap: 0;
  }
  :global([data-density="compact"]) .card .l3 {
    height: 17px;
  }
  .where {
    flex: none;
    font-size: 11px;
    color: var(--fg-2);
    background: var(--bg-sunken);
    border-radius: var(--r-sm);
    padding: 0 5px;
    line-height: 16px;
  }
  .flagmark {
    margin-left: auto;
    flex: none;
    display: flex;
  }
  /* Snooze: the wake time in place of the date, and "Snoozed" on mail that came back. */
  .snz {
    display: inline-flex;
    align-items: center;
    gap: 3px;
    color: var(--accent-text);
    font-weight: 600;
  }
  .snz :global(.icon) {
    color: var(--accent-text);
  }
  .back {
    flex: none;
    display: inline-flex;
    align-items: center;
    gap: 3px;
    margin-right: 6px;
    padding: 0 5px;
    border-radius: var(--r-sm);
    background: var(--accent-soft);
    color: var(--accent-text);
    font-size: 11px;
    font-weight: 600;
    line-height: 16px;
  }

  .quick {
    margin-left: auto;
    display: none;
    gap: 1px;
    flex: none;
  }
  .msg:hover .quick {
    display: flex;
  }
  .msg:hover .flagmark {
    display: none;
  }
  .qa {
    width: 24px;
    height: 20px;
    padding: 0;
    border: 0;
    border-radius: var(--r-sm);
    background: none;
    color: var(--fg-3);
    display: flex;
    align-items: center;
    justify-content: center;
    --icon-red: var(--fg-3);
  }
  .qa:hover {
    background: var(--press);
    color: var(--fg);
    --icon-red: var(--flag);
  }
  .qa.flag.on {
    --icon-red: var(--flag);
  }

  /* table layout (reading pane bottom or off) */
  .cols,
  .table .msg {
    display: grid;
    grid-template-columns: 22px minmax(140px, 220px) minmax(0, 1fr) 150px 70px 54px;
    align-items: center;
    column-gap: 8px;
    padding: 0 8px 0 8px;
  }
  .cols.searching,
  .table.searching .msg {
    grid-template-columns: 22px minmax(140px, 220px) minmax(0, 1fr) 120px 150px 70px 54px;
  }
  .cols {
    flex: none;
    height: 26px;
    border-bottom: 1px solid var(--border);
    color: var(--fg-3);
    font-size: 12px;
  }
  .cols button {
    display: flex;
    align-items: center;
    gap: 4px;
    height: 24px;
    padding: 0 4px;
    margin-left: -4px;
    border: 0;
    background: none;
    color: inherit;
    font-size: inherit;
    text-align: left;
    border-radius: var(--r-sm);
  }
  .cols button:hover {
    background: var(--hover);
    color: var(--fg);
  }
  .cols .c-size,
  .table .c-size {
    justify-content: flex-end;
    text-align: right;
  }
  .table .msg.child .c-from {
    padding-left: 18px;
  }
  .c-att {
    display: flex;
    justify-content: center;
    color: var(--fg-3);
  }
  .c-from {
    display: flex;
    align-items: center;
    gap: 4px;
    min-width: 0;
  }
  .table .c-from .tw {
    margin-left: -4px;
  }
  .c-subj {
    display: flex;
    gap: 10px;
    min-width: 0;
    overflow: hidden;
  }
  .c-subj .subj {
    flex: none;
    max-width: 70%;
  }
  .c-date,
  .c-size,
  .c-where {
    color: var(--fg-3);
    font-size: 12px;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
    font-variant-numeric: tabular-nums;
  }
  .unread .c-date {
    color: var(--accent-text);
    font-weight: 600;
  }
  .c-flag {
    display: flex;
    justify-content: flex-end;
  }
  .table .quick {
    margin-left: 0;
  }

  .empty {
    position: absolute;
    inset: 40px 24px auto;
    display: flex;
    flex-direction: column;
    align-items: center;
    gap: 10px;
    text-align: center;
    color: var(--fg-3);
  }
  .more {
    position: sticky;
    bottom: 0;
    display: flex;
    align-items: center;
    justify-content: center;
    gap: 8px;
    height: 30px;
    color: var(--fg-3);
    background: var(--bg);
  }
  .more .spinner {
    width: 12px;
    height: 12px;
  }

  /* Phone layout (styles/touch.css): text at phone sizes and 48px targets. Row heights are
     MH and GH above. */
  :global(:root.phone) .head {
    height: var(--touch-target);
    padding: 0 4px 0 8px;
    gap: 0;
  }
  :global(:root.phone) .filters {
    gap: 0;
  }
  :global(:root.phone) .filters button {
    height: var(--touch-target);
    min-width: var(--touch-target);
    padding: 0 12px;
    font-size: 15px;
  }
  :global(:root.phone) .filters button.on::after {
    left: 12px;
    right: 12px;
    bottom: 6px;
    height: 3px;
  }
  :global(:root.phone) .results {
    padding-left: 8px;
    font-size: 15px;
  }
  :global(:root.phone) .arr {
    height: var(--touch-target);
    padding: 0 10px;
    gap: 6px;
    font-size: var(--touch-text-2);
  }
  :global(:root.phone) .group {
    padding: 0 16px 0 0;
    gap: 2px;
    font-size: var(--touch-text-2);
  }
  :global(:root.phone) .group > .tw {
    width: var(--touch-target);
    height: var(--touch-target);
  }
  :global(:root.phone) .ga {
    width: var(--touch-target);
    height: var(--touch-target);
  }
  :global(:root.phone) .card {
    gap: 3px;
    padding: 0 16px 0 20px;
  }
  :global(:root.phone) .card > div {
    height: 22px;
  }
  :global(:root.phone [data-msglist]) .card .l1 .from {
    font-size: var(--touch-text);
  }
  :global(:root.phone) .card .l2 {
    font-size: 15px;
  }
  :global(:root.phone) .card .l3 {
    font-size: var(--touch-text-2);
  }
  :global(:root.phone [data-density="compact"]) .card .l3 {
    height: 20px;
  }
  :global(:root.phone) .card .date {
    font-size: 13px;
  }
  /* A conversation's arrow: a full target from the row's left edge. */
  :global(:root.phone) .card .l1 .tw {
    width: var(--touch-target);
    height: var(--touch-target);
    margin: -13px -22px -13px -20px;
  }
  :global(:root.phone) :is(.tcount, .where, .back) {
    font-size: var(--touch-text-3);
    line-height: 18px;
  }
  /* Hover-only quick actions don't exist on a touch screen; the flag mark stays. */
  :global(:root.phone) .msg:hover .quick {
    display: none;
  }
  :global(:root.phone) .msg:hover .flagmark {
    display: flex;
  }
  :global(:root.phone) .more {
    height: var(--touch-target);
    font-size: 15px;
  }
</style>
