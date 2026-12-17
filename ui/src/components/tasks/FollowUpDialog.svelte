<script lang="ts">
  import { tasks } from "../../lib/tasks.svelte";
  import { allDayUnix, isoDay, localDay, parseIsoDay } from "../../lib/dav.svelte";
  import Dialog from "../Dialog.svelte";

  let { ids }: { ids: number[] } = $props();

  // svelte-ignore state_referenced_locally
  const first = tasks.all.find((t) => t.id === ids[0]);
  let start = $state(first?.start != null ? isoDay(localDay(first.start, first.allDay)) : "");
  let due = $state(first?.due != null ? isoDay(localDay(first.due, first.allDay)) : isoDay(new Date()));
  let error = $state("");

  function ok() {
    const s = parseIsoDay(start);
    const d = parseIsoDay(due);
    if (s && d && s > d) {
      error = "The start date is after the due date.";
      return;
    }
    for (const id of ids) tasks.setDates(id, s ? allDayUnix(s) : null, d ? allDayUnix(d) : null);
    tasks.customFor = null;
  }
</script>

<Dialog title="Custom" width={380} onclose={() => (tasks.customFor = null)}>
  <p class="lead">Set the dates for {first ? `“${first.title}”` : "this task"}.</p>
  <div class="grid">
    <label for="fu-start">Start date</label>
    <input id="fu-start" class="input" type="date" bind:value={start} />
    <label for="fu-due">Due date</label>
    <input id="fu-due" class="input" type="date" bind:value={due} data-autofocus />
  </div>
  {#if error}<p class="err">{error}</p>{/if}
  {#snippet footer()}
    <button class="btn" onclick={() => ((start = ""), (due = ""))}>Clear Dates</button>
    <span style="flex:1"></span>
    <button class="btn" onclick={() => (tasks.customFor = null)}>Cancel</button>
    <button class="btn primary" onclick={ok}>OK</button>
  {/snippet}
</Dialog>

<style>
  .lead {
    margin: 0 0 14px;
    color: var(--fg-2);
  }
  .grid {
    display: grid;
    grid-template-columns: 80px 1fr;
    gap: 10px 12px;
    align-items: center;
  }
  label {
    color: var(--fg-2);
    font-size: 12.5px;
  }
  .err {
    margin: 12px 0 0;
    color: var(--danger);
  }
</style>
