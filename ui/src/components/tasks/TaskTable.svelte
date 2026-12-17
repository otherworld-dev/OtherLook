<script lang="ts">
  import Gwyn from "../Gwyn.svelte";
  import { app, type MenuItem } from "../../lib/stores.svelte";
  import { tasks, dueText, priorityName, type Bucket, type TaskRow } from "../../lib/tasks.svelte";
  import Icon from "../Icon.svelte";
  import { isAndroid, mobile } from "../../lib/mobile.svelte";

  const isTouch = $derived(isAndroid || mobile.active);

  let quick = $state("");
  let adding = $state(false);
  let collapsed = $state<Record<string, boolean>>({});
  let table = $state<HTMLDivElement | null>(null);
  let search = $state<HTMLInputElement | null>(null);

  const listLabel = $derived(
    tasks.listSel === "all" ? "To-Do List" : tasks.listSel === "flagged" ? "Flagged Emails" : tasks.listName(tasks.listSel),
  );

  async function addQuick() {
    const title = quick.trim();
    if (!title || adding) return;
    adding = true;
    if (await tasks.quickAdd(title)) quick = "";
    adding = false;
  }

  function onQuickKey(e: KeyboardEvent) {
    if (e.key === "Enter") {
      e.preventDefault();
      void addQuick();
    } else if (e.key === "Escape") {
      e.preventDefault();
      e.stopPropagation();
      quick = "";
      table?.focus();
    }
  }

  function ensureVisible() {
    queueMicrotask(() => table?.querySelector(".tr.sel")?.scrollIntoView({ block: "nearest" }));
  }

  function onKey(e: KeyboardEvent) {
    const go = (d: number) => {
      e.preventDefault();
      tasks.step(d);
      ensureVisible();
    };
    const t = tasks.current;
    switch (e.key) {
      case "ArrowDown":
        return go(1);
      case "ArrowUp":
        return go(-1);
      case "PageDown":
        return go(12);
      case "PageUp":
        return go(-12);
      case "Home":
        return go(-1e9);
      case "End":
        return go(1e9);
      case "Insert":
        e.preventDefault();
        if (t) tasks.toggleCompleted(t.id);
        return;
      case "Delete":
        e.preventDefault();
        if (t) tasks.remove(t.id);
        return;
      case "Enter":
        e.preventDefault();
        if (t) tasks.open(t.id);
        return;
      case "ArrowRight":
      case "ArrowLeft": {
        const r = tasks.rows.find((x) => x.t.id === tasks.selectedId);
        if (r?.hasChildren && tasks.folded.has(r.t.uid) === (e.key === "ArrowRight")) {
          e.preventDefault();
          tasks.toggleFold(r.t.uid);
        }
        return;
      }
    }
  }

  function flagShade(b: Bucket) {
    return b === "overdue" || b === "today" ? 1 : b === "tomorrow" ? 0.82 : b === "thisWeek" ? 0.66 : b === "nextWeek" ? 0.5 : 0.36;
  }

  function menu(e: MouseEvent, r: TaskRow) {
    e.preventDefault();
    tasks.selectedId = r.t.id;
    const ro = tasks.isReadOnly(r.t.collectionId);
    const id = r.t.id;
    const items: MenuItem[] = [
      { label: "Open", icon: "tasks", shortcut: "Enter", action: () => tasks.open(id) },
      { separator: true },
      { label: r.t.completed ? "Mark as Not Complete" : "Mark Complete", icon: "complete", shortcut: "Insert", disabled: ro, action: () => tasks.toggleCompleted(id) },
      { label: "Today", icon: "flag", disabled: ro, action: () => tasks.followUp("today", id) },
      { label: "Tomorrow", icon: "flag", disabled: ro, action: () => tasks.followUp("tomorrow", id) },
      { label: "This Week", icon: "flag", disabled: ro, action: () => tasks.followUp("thisWeek", id) },
      { label: "Next Week", icon: "flag", disabled: ro, action: () => tasks.followUp("nextWeek", id) },
      { label: "No Date", icon: "flag", disabled: ro, action: () => tasks.followUp("none", id) },
      { label: "Custom…", icon: "calendar", disabled: ro, action: () => id != null && (tasks.customFor = [id]) },
    ];
    if (r.t.linkedMessageId) items.push({ separator: true }, { label: "Open the Email", icon: "mail", action: () => void tasks.openLinkedMessage(r.t) });
    items.push({ separator: true }, { label: "Delete", icon: "delete", shortcut: "Delete", danger: true, disabled: ro, action: () => tasks.remove(id) });
    app.openMenu(e.clientX, e.clientY, items, 200);
  }

  function onSearchKey(e: KeyboardEvent) {
    if (e.key === "Escape" && tasks.query) {
      e.preventDefault();
      e.stopPropagation();
      tasks.query = "";
    } else if (e.key === "ArrowDown") {
      e.preventDefault();
      table?.focus();
    }
  }
</script>

<div class="wrap">
  <div class="top">
    <h2>{listLabel}</h2>
    <label class="search">
      <input bind:this={search} bind:value={tasks.query} onkeydown={onSearchKey} placeholder="Search {listLabel}" aria-label="Search tasks" spellcheck="false" />
      {#if tasks.query}
        <button class="clear" title="Clear search (Esc)" onclick={() => ((tasks.query = ""), search?.focus())}><Icon name="close" size={12} /></button>
      {:else}
        <Icon name="search" size={14} />
      {/if}
    </label>
  </div>

  <div class="th" role="row">
    <span class="c" title="Complete"><Icon name="complete" size={14} /></span>
    <span class="c" title="Importance">!</span>
    <span>Task Subject</span>
    <span>Due Date</span>
    <span>In Folder</span>
    <span class="c" title="Flag Status"><Icon name="flag" size={13} /></span>
  </div>

  <div class="quick">
    <span class="c"><Icon name="plus" size={13} /></span>
    <span></span>
    <input
      bind:value={quick}
      onkeydown={onQuickKey}
      placeholder={isTouch ? "Tap here to add a new task" : "Click here to add a new task"}
      aria-label="Add a new task"
      disabled={adding}
    />
  </div>

  <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
  <div class="scroll" bind:this={table} tabindex="0" role="grid" aria-label="Tasks" onkeydown={onKey}>
    {#each tasks.groups as g (g.bucket)}
      <button class="gh" class:late={g.bucket === "overdue"} onclick={() => (collapsed[g.bucket] = !collapsed[g.bucket])} aria-expanded={!collapsed[g.bucket]} tabindex="-1">
        <Icon name={collapsed[g.bucket] ? "chevronRight" : "chevronDown"} size={11} />
        {g.label}
        <span class="gc">{g.rows.length}</span>
      </button>
      {#if !collapsed[g.bucket]}
        {#each g.rows as r (r.t.id)}
          {@const t = r.t}
          {@const pr = priorityName(t.priority)}
          <!-- svelte-ignore a11y_click_events_have_key_events -->
          <div
            class="tr"
            class:sel={tasks.selectedId === t.id}
            class:done={t.completed}
            role="row"
            tabindex="-1"
            aria-selected={tasks.selectedId === t.id}
            onclick={() => (tasks.selectedId = t.id)}
            ondblclick={() => tasks.open(t.id)}
            oncontextmenu={(e) => menu(e, r)}
          >
            <span class="c">
              <input
                type="checkbox"
                class="touch-tick"
                aria-label={t.completed ? "Mark as not complete" : "Mark complete"}
                checked={t.completed}
                disabled={tasks.isReadOnly(t.collectionId)}
                onclick={(e) => e.stopPropagation()}
                onchange={(e) => void tasks.setCompleted(t.id!, e.currentTarget.checked)}
              />
            </span>
            <span class="c">
              {#if pr === "high"}<span class="hi" title="High importance">!</span>{:else if pr === "low"}<span class="lo" title="Low importance">↓</span>{/if}
            </span>
            <span class="ts" style="padding-left:{2 + r.depth * 20}px">
              {#if r.hasChildren}
                <button class="fold" tabindex="-1" title={tasks.folded.has(t.uid) ? "Show subtasks" : "Hide subtasks"} onclick={(e) => (e.stopPropagation(), tasks.toggleFold(t.uid))}>
                  <Icon name={tasks.folded.has(t.uid) ? "chevronRight" : "chevronDown"} size={11} />
                </button>
              {:else if r.depth}
                <span class="fold sub"><Icon name="subtask" size={12} /></span>
              {/if}
              {#if t.linkedMessageId}<span class="ti" title="Made from an email"><Icon name="mail" size={13} /></span>{/if}
              {#if t.isRecurring}<span class="ti" title="Repeats"><Icon name="repeat" size={13} /></span>{/if}
              <span class="tt">{t.title}</span>
              {#if t.tags.length}<span class="tags" title={t.tags.join(", ")}>{#each t.tags as tag}<span class="tag">{tag}</span>{/each}</span>{/if}
            </span>
            <span class="td" class:late={r.bucket === "overdue"}>{dueText(t)}</span>
            <span class="tl"><span class="sw" style="background:{tasks.listColor(t.collectionId)}"></span><span class="ln">{tasks.listName(t.collectionId)}</span></span>
            <span class="c">
              <button
                class="flag"
                tabindex="-1"
                title={t.completed ? "Completed" : "Mark complete"}
                disabled={tasks.isReadOnly(t.collectionId)}
                onclick={(e) => (e.stopPropagation(), tasks.toggleCompleted(t.id))}
              >
                {#if t.completed}
                  <span class="ok"><Icon name="check" size={14} /></span>
                {:else}
                  <span style="opacity:{flagShade(r.bucket)}"><Icon name="flagFilled" size={13} /></span>
                {/if}
              </button>
            </span>
          </div>
        {/each}
      {/if}
    {:else}
      {#if !tasks.loading}
        <div class="none">
          <Gwyn size={48} />
          {#if tasks.query}
            No tasks match “{tasks.query}”.
          {:else if tasks.listSel === "flagged"}
            No flagged emails. Flag a message in Mail to add it here.
          {:else}
            Nothing to do. Type in the box above to add a task.
          {/if}
        </div>
      {/if}
    {/each}
  </div>
</div>

<style>
  .wrap {
    flex: 1;
    min-width: 0;
    display: flex;
    flex-direction: column;
  }
  .top {
    flex: none;
    display: flex;
    align-items: center;
    gap: 12px;
    padding: 8px 10px 8px 14px;
  }
  h2 {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    white-space: nowrap;
    text-overflow: ellipsis;
    margin: 0;
    font-size: 15px;
    font-weight: 600;
  }
  .search {
    display: flex;
    align-items: center;
    gap: 6px;
    width: 260px;
    height: 28px;
    padding: 0 6px 0 10px;
    border: 1px solid var(--input-border);
    border-radius: var(--r);
    background: var(--bg-input);
    color: var(--fg-3);
  }
  .search:focus-within {
    border-color: var(--accent);
  }
  .search input {
    flex: 1;
    min-width: 0;
    border: 0;
    outline: none;
    background: none;
    color: var(--fg);
    font-size: 12.5px;
  }
  .search input::placeholder {
    color: var(--fg-4);
  }
  .clear {
    width: 20px;
    height: 20px;
    border: 0;
    border-radius: var(--r-sm);
    background: none;
    color: var(--fg-3);
    display: flex;
    align-items: center;
    justify-content: center;
  }
  .clear:hover {
    background: var(--hover);
  }

  .th,
  .tr,
  .quick {
    display: grid;
    /* In a narrow pane Due Date and In Folder give way before the subject drops below 100px. */
    grid-template-columns: 30px 18px minmax(100px, 1fr) minmax(0, 150px) minmax(0, 140px) 30px;
    align-items: center;
    column-gap: 8px;
    padding: 0 10px 0 8px;
  }
  .th {
    flex: none;
    height: 28px;
    border-top: 1px solid var(--divider);
    border-bottom: 1px solid var(--border);
    color: var(--fg-3);
    font-size: 12px;
  }
  .th > span {
    min-width: 0;
    overflow: hidden;
    white-space: nowrap;
    text-overflow: ellipsis;
  }
  .th .c {
    font-weight: 700;
  }
  .c {
    display: flex;
    justify-content: center;
    align-items: center;
  }
  .quick {
    flex: none;
    height: 32px;
    border-bottom: 1px solid var(--border);
    background: var(--bg-pane);
    color: var(--fg-4);
  }
  .quick input {
    grid-column: 3 / -1;
    height: 26px;
    border: 1px solid transparent;
    border-radius: var(--r-sm);
    background: none;
    outline: none;
    padding: 0 6px;
    margin-left: -7px;
    color: var(--fg);
  }
  .quick input::placeholder {
    color: var(--fg-4);
    font-style: italic;
  }
  .quick input:focus {
    border-color: var(--accent);
    background: var(--bg-input);
  }
  .quick input:focus::placeholder {
    color: transparent;
  }
  .scroll {
    flex: 1;
    overflow: auto;
    outline: none;
  }
  .gh {
    display: flex;
    align-items: center;
    gap: 6px;
    width: 100%;
    height: 30px;
    padding: 0 12px;
    border: 0;
    border-bottom: 1px solid var(--divider);
    background: none;
    font-weight: 600;
    font-size: 12.5px;
    color: var(--accent-text);
    text-align: left;
  }
  .gh :global(.icon) {
    color: var(--fg-3);
  }
  .gh:hover {
    background: var(--hover);
  }
  .gh.late {
    color: var(--danger);
  }
  .gc {
    color: var(--fg-4);
    font-weight: 400;
  }
  .tr {
    height: 32px;
    border-bottom: 1px solid var(--divider);
    color: var(--fg);
  }
  .tr:hover {
    background: var(--hover);
  }
  .tr.sel {
    background: var(--sel);
  }
  .scroll:focus-visible .tr.sel {
    box-shadow: inset 0 0 0 1px var(--focus-ring);
  }
  .tr input {
    accent-color: var(--accent);
    width: 15px;
    height: 15px;
    margin: 0;
  }
  /* The subject clips to its column, so nothing in it can run over Due Date. The -2px
     margin (with 2px more padding inline) leaves room for the fold button's own -2px. */
  .ts {
    display: flex;
    align-items: center;
    gap: 5px;
    min-width: 0;
    margin-left: -2px;
    overflow: hidden;
    white-space: nowrap;
  }
  .tt {
    flex: 0 1 auto;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  /* The title comes first: the tags only get the room it leaves. A tag that doesn't fit
     whole wraps onto a second line, which the fixed height hides; the empty ::before holds
     the first line so even the first tag wraps away rather than showing cut off. */
  .tags {
    flex: 1 1 0;
    min-width: 0;
    height: 18px;
    margin-left: -5px;
    display: flex;
    flex-wrap: wrap;
    overflow: hidden;
  }
  .tags::before {
    content: "";
    height: 100%;
  }
  .fold {
    width: 18px;
    height: 18px;
    flex: none;
    margin-left: -2px;
    border: 0;
    border-radius: var(--r-sm);
    background: none;
    color: var(--fg-3);
    display: flex;
    align-items: center;
    justify-content: center;
  }
  .fold:hover {
    background: var(--press);
  }
  .fold.sub {
    color: var(--fg-4);
  }
  .ti {
    display: flex;
    color: var(--fg-3);
    flex: none;
  }
  .tag {
    flex: none;
    max-width: 12em;
    margin-left: 5px;
    overflow: hidden;
    text-overflow: ellipsis;
    padding: 0 7px;
    height: 18px;
    line-height: 18px;
    border-radius: 9px;
    background: var(--bg-sunken);
    color: var(--fg-3);
    font-size: 11px;
  }
  .done .tt {
    text-decoration: line-through;
    color: var(--fg-4);
  }
  .done .tag,
  .done .ti {
    opacity: 0.6;
  }
  .td,
  .tl {
    font-size: 12px;
    color: var(--fg-3);
    white-space: nowrap;
    min-width: 0;
    overflow: hidden;
    font-variant-numeric: tabular-nums;
  }
  .td {
    text-overflow: ellipsis;
  }
  .tl {
    display: flex;
    align-items: center;
    gap: 6px;
  }
  .ln {
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .td.late {
    color: var(--danger);
    font-weight: 600;
  }
  .done .td {
    color: var(--fg-4);
    font-weight: 400;
  }
  .sw {
    width: 10px;
    height: 10px;
    border-radius: 2px;
    flex: none;
  }
  .hi {
    color: var(--danger);
    font-weight: 800;
  }
  .lo {
    color: var(--accent-text);
    font-weight: 700;
  }
  .tr:is(:hover, .sel) :is(.td.late, .hi) {
    color: var(--danger-sel);
  }
  /* :where keeps this under a look that colours the group headers its own way. */
  .gh.late:where(:hover) {
    color: var(--danger-sel);
  }
  .flag {
    width: 24px;
    height: 24px;
    border: 0;
    border-radius: var(--r-sm);
    background: none;
    display: flex;
    align-items: center;
    justify-content: center;
    color: var(--flag);
  }
  .flag:hover:not(:disabled) {
    background: var(--press);
  }
  .ok {
    display: flex;
    color: var(--success);
  }
  .none {
    display: flex;
    flex-direction: column;
    align-items: center;
    gap: 10px;
    padding: 28px 16px;
    text-align: center;
    color: var(--fg-3);
  }

  /* Phone layout (styles/touch.css): 48px targets and phone-sized text. MobileTasks lays the
     rows out in two lines. */
  :global(:root.phone) .top {
    gap: 12px;
    padding: 8px 12px 8px 16px;
  }
  :global(:root.phone) h2 {
    flex: none;
    max-width: 40%;
    font-size: 18px;
  }
  :global(:root.phone) .search {
    flex: 1;
    width: auto;
    height: calc(var(--touch-target) + 2px);
    padding: 0 0 0 14px;
    border-radius: 24px;
  }
  :global(:root.phone) .search input {
    align-self: stretch;
    font-size: var(--touch-text);
  }
  :global(:root.phone) .search > :global(.icon) {
    width: 20px;
    height: 20px;
    margin-right: 14px;
  }
  :global(:root.phone) .clear {
    width: var(--touch-target);
    height: var(--touch-target);
    border-radius: 24px;
  }
  :global(:root.phone) .quick {
    height: 56px;
  }
  :global(:root.phone) .quick input {
    height: var(--touch-target);
    margin-left: -9px;
    padding: 0 8px;
    font-size: var(--touch-text);
  }
  :global(:root.phone) .gh {
    height: var(--touch-target);
    gap: 10px;
    padding: 0 16px;
    font-size: var(--touch-text-2);
  }
  :global(:root.phone) .tt {
    font-size: var(--touch-text);
  }
  :global(:root.phone) .td {
    font-size: var(--touch-text-2);
  }
  :global(:root.phone) .tags {
    height: 22px;
  }
  :global(:root.phone) .tag {
    height: 22px;
    line-height: 22px;
    padding: 0 8px;
    border-radius: 11px;
    font-size: var(--touch-text-3);
  }
  :global(:root.phone) .hi,
  :global(:root.phone) .lo {
    font-size: var(--touch-text);
  }
  :global(:root.phone) .fold {
    width: var(--touch-target);
    height: var(--touch-target);
    margin: -12px -12px -12px -14px;
  }
  :global(:root.phone) .fold.sub {
    width: 24px;
    margin: 0;
  }
  :global(:root.phone) .flag {
    width: var(--touch-target);
    height: var(--touch-target);
    border-radius: 24px;
  }
  :global(:root.phone) .flag :global(.icon) {
    width: 18px;
    height: 18px;
  }
</style>
