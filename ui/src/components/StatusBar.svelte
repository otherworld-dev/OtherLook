<script lang="ts">
  import { inTauri } from "../lib/api";
  import { app } from "../lib/stores.svelte";
  import { davState } from "../lib/dav.svelte";
  import { people } from "../lib/people.svelte";
  import { tasks } from "../lib/tasks.svelte";
  import { cal } from "./calendar/cal.svelte";
  import Icon from "./Icon.svelte";

  const overdue = $derived(tasks.groups.find((g) => g.bucket === "overdue")?.rows.length ?? 0);
</script>

<footer class="status">
  {#if app.section === "mail"}
    <span>Items: {app.counts.items.toLocaleString("en-GB")}</span>
    {#if app.counts.unread > 0}<span>Unread: {app.counts.unread.toLocaleString("en-GB")}</span>{/if}
    {#if app.selection.size > 1}<span class="dim">{app.selection.size} selected</span>{/if}
  {:else if app.section === "people" && davState.accounts.length}
    <span>Items: {people.shown.length.toLocaleString("en-GB")}</span>
    {#if people.query || people.group}<span class="dim">of {people.all.length.toLocaleString("en-GB")}</span>{/if}
  {:else if app.section === "tasks" && davState.accounts.length}
    <span>Items: {tasks.rows.length.toLocaleString("en-GB")}</span>
    {#if overdue}<span class="late">Overdue: {overdue}</span>{/if}
  {:else if app.section === "calendar" && davState.accounts.length}
    <span>Items: {cal.occurrencesIn(cal.rangeFrom, cal.rangeTo).length.toLocaleString("en-GB")}</span>
  {/if}
  <span class="grow"></span>
  {#if !inTauri}
    <span class="sample" title="This is the built-in sample data: every person, organisation and message is made up.">Sample data</span>
  {/if}
  {#if (app.section === "people" || app.section === "tasks" || app.section === "calendar") && davState.accounts.length}
    <span class="sync" class:busy={davState.syncing}>
      {#if davState.syncing}<span class="spinner"></span> Updating from Nextcloud…{:else}<Icon name="cloud" size={14} /> Synced with Nextcloud{/if}
    </span>
  {:else if app.syncText}
    <span class="sync {app.syncKind}">
      {#if app.syncKind === "busy"}
        <span class="spinner"></span>
      {:else if app.syncKind === "offline"}
        <Icon name="cloudOff" size={14} />
      {:else if app.syncKind === "error"}
        <Icon name="warning" size={14} />
      {/if}
      {app.syncText}
    </span>
  {/if}
</footer>

<style>
  .status {
    flex: none;
    display: flex;
    align-items: center;
    gap: 18px;
    height: 24px;
    padding: 0 12px;
    border-top: 1px solid var(--border);
    background: var(--bg-ribbon);
    color: var(--fg-2);
    font-size: 12px;
    font-variant-numeric: tabular-nums;
  }
  .grow {
    flex: 1;
  }
  .dim {
    color: var(--fg-3);
  }
  .late {
    color: var(--danger);
  }
  .sample {
    padding: 0 6px;
    border: 1px solid var(--border);
    border-radius: var(--r-sm);
    color: var(--fg-3);
    font-size: 11px;
    line-height: 16px;
  }
  .sync {
    display: flex;
    align-items: center;
    gap: 6px;
    color: var(--fg-3);
  }
  .sync.busy {
    color: var(--fg-2);
  }
  .sync.offline,
  .sync.error {
    color: var(--danger);
  }
  .spinner {
    width: 11px;
    height: 11px;
    border-width: 1.5px;
    color: var(--accent-text);
  }
</style>
