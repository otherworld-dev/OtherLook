<script lang="ts">
  import { untrack } from "svelte";
  import { app } from "../../lib/stores.svelte";
  import { davState } from "../../lib/dav.svelte";
  import { tasks } from "../../lib/tasks.svelte";
  import { inTauri } from "../../lib/api";
  import Icon from "../Icon.svelte";
  import DavEmptyState from "../DavEmptyState.svelte";
  import TaskTable from "../tasks/TaskTable.svelte";
  import TaskDetail from "../tasks/TaskDetail.svelte";
  import TaskEditor from "../tasks/TaskEditor.svelte";
  import FollowUpDialog from "../tasks/FollowUpDialog.svelte";

  let { part }: { part: "side" | "main" } = $props();

  let closed = $state<Record<string, boolean>>({});

  davState.ensure();

  $effect(() => {
    if (part !== "main") return;
    void davState.rev;
    void davState.accounts.length;
    untrack(() => void tasks.load());
  });

  // Mock-only URL params for screenshots: ?task=edit | new, ?tpick=<subject text>
  let applied = false;
  $effect(() => {
    if (part !== "main" || applied || inTauri || !tasks.all.length) return;
    applied = true;
    const p = new URLSearchParams(location.search);
    const pick = p.get("tpick")?.toLowerCase();
    if (pick) {
      const hit = tasks.all.find((t) => t.title.toLowerCase().includes(pick));
      if (hit) tasks.selectedId = hit.id;
    }
    const ed = p.get("task");
    if (ed === "edit") untrack(() => tasks.open());
    else if (ed === "new") untrack(() => tasks.newTask());
  });

  const multi = $derived(davState.accounts.length > 1);
</script>

{#if part === "side"}
  <div class="side">
    <button class="h" onclick={() => (closed.mine = !closed.mine)} aria-expanded={!closed.mine}>
      <Icon name={closed.mine ? "chevronRight" : "chevronDown"} size={12} /> My Tasks
    </button>
    {#if !closed.mine}
      <button class="row" class:on={tasks.listSel === "all"} onclick={() => (tasks.listSel = "all")}>
        <Icon name="tasks" size={15} /> <span class="nm">To-Do List</span>
        {#if tasks.openCount("all")}<span class="n">{tasks.openCount("all")}</span>{/if}
      </button>
      <button class="row" class:on={tasks.listSel === "flagged"} onclick={() => (tasks.listSel = "flagged")}>
        <Icon name="flag" size={15} /> <span class="nm">Flagged Emails</span>
        {#if tasks.openCount("flagged")}<span class="n">{tasks.openCount("flagged")}</span>{/if}
      </button>
    {/if}

    {#if davState.accounts.length}
      <button class="h" onclick={() => (closed.lists = !closed.lists)} aria-expanded={!closed.lists}>
        <Icon name={closed.lists ? "chevronRight" : "chevronDown"} size={12} /> Task Lists
      </button>
      {#if !closed.lists}
        {#each davState.accounts as acc (acc.id)}
          {#if multi}<div class="acct">{acc.name}</div>{/if}
          {#each davState.taskLists.filter((l) => l.davAccountId === acc.id) as l (l.id)}
            <div class="row lrow" class:on={tasks.listSel === l.id}>
              <input
                type="checkbox"
                checked={davState.tasksShown(l)}
                title="Show in the To-Do List and To-Do Bar"
                aria-label="Show {l.name} in the To-Do List"
                style="accent-color:{l.color ?? 'var(--accent)'}"
                onchange={(e) => void davState.setTasksVisible(l.id, e.currentTarget.checked)}
              />
              <button class="pick" onclick={() => (tasks.listSel = l.id)}>
                <span class="nm">{l.name}</span>
                {#if l.readOnly}<span class="lock" title="Read-only"><Icon name="lock" size={12} /></span>{/if}
                {#if tasks.openCount(l.id)}<span class="n">{tasks.openCount(l.id)}</span>{/if}
              </button>
            </div>
          {/each}
        {/each}
      {/if}
    {:else if davState.loaded}
      <button class="row add" onclick={() => (app.dialog = { kind: "nextcloud" })}><Icon name="plus" size={14} /> Add a Nextcloud account…</button>
    {/if}
  </div>
{:else}
  <section class="tasks">
    {#if !davState.loaded}
      <div class="blank"></div>
    {:else if !davState.accounts.length}
      <DavEmptyState what="tasks" icon="tasks" />
    {:else}
      <TaskTable />
      {#if tasks.current}
        <TaskDetail task={tasks.current} />
      {/if}
    {/if}
  </section>
  {#if tasks.editor}
    {#key tasks.editor}
      <TaskEditor initial={tasks.editor.task} />
    {/key}
  {/if}
  {#if tasks.customFor}
    <FollowUpDialog ids={tasks.customFor} />
  {/if}
{/if}

<style>
  .side {
    flex: 1;
    overflow: auto;
    padding: 8px 0;
  }
  .h {
    display: flex;
    align-items: center;
    gap: 6px;
    width: 100%;
    height: 30px;
    padding: 0 10px;
    margin-top: 4px;
    border: 0;
    background: none;
    color: var(--fg);
    font-weight: 600;
    text-align: left;
  }
  .h:hover {
    background: var(--hover);
  }
  .h :global(.icon) {
    color: var(--fg-3);
  }
  .acct {
    padding: 6px 12px 2px 26px;
    font-size: 11.5px;
    color: var(--fg-4);
  }
  .row {
    display: flex;
    align-items: center;
    gap: 8px;
    width: 100%;
    height: 30px;
    padding: 0 12px 0 26px;
    border: 0;
    background: none;
    color: var(--fg-2);
    text-align: left;
  }
  .row:hover {
    background: var(--hover);
  }
  .row.on {
    background: var(--sel);
    color: var(--fg);
  }
  .row :global(.icon) {
    color: var(--fg-3);
    flex: none;
  }
  .row.add {
    color: var(--accent-text);
  }
  .row.add :global(.icon) {
    color: var(--accent-text);
  }
  .lrow {
    padding-right: 0;
  }
  .lrow input {
    width: 15px;
    height: 15px;
    margin: 0;
    flex: none;
  }
  .pick {
    flex: 1;
    min-width: 0;
    height: 100%;
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 0 12px 0 0;
    border: 0;
    background: none;
    color: inherit;
    text-align: left;
  }
  .nm {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .lock {
    display: flex;
    color: var(--fg-4);
  }
  .n {
    margin-left: auto;
    padding-left: 8px;
    color: var(--accent-text);
    font-weight: 600;
    font-size: 12.5px;
    font-variant-numeric: tabular-nums;
  }

  .tasks {
    flex: 1;
    height: 100%;
    display: flex;
    background: var(--bg);
    min-width: 0;
  }
  .blank {
    flex: 1;
  }
</style>
