<script lang="ts">
  // Calendar section. The left part is the date navigator and calendar list; the main part
  // is the header (arrows and range) over the Day / Work Week / Week grid or the Month view.
  // State lives in components/calendar/cal.svelte.ts so the ribbon can drive it.
  import { onMount } from "svelte";
  import { inTauri } from "../../lib/api";
  import "../calendar/events.css";
  import { cal } from "../calendar/cal.svelte";
  import CalSide from "../calendar/CalSide.svelte";
  import InvitationHarness from "../calendar/InvitationHarness.svelte";
  import MonthView from "../calendar/MonthView.svelte";
  import OccurrencePrompt from "../calendar/OccurrencePrompt.svelte";
  import TimeGrid from "../calendar/TimeGrid.svelte";
  import DavEmptyState from "../DavEmptyState.svelte";
  import EventEditor from "../EventEditor.svelte";
  import Icon from "../Icon.svelte";

  let { part }: { part: "side" | "main" } = $props();

  onMount(() => {
    void cal.init();
  });

  const harness = !inTauri && new URLSearchParams(location.search).get("harness") === "invitation";

  $effect(() => {
    if (part === "main") cal.watch("main", cal.rangeFrom, cal.rangeTo);
  });

  const empty = $derived(cal.loaded && cal.eventCollections.length === 0);
</script>

<svelte:window onkeydowncapture={(e) => part === "main" && cal.onKey(e)} />

{#if part === "side"}
  <CalSide />
{:else}
  <section class="cal-main">
    {#if harness}
      <InvitationHarness />
    {:else}
      <div class="bar">
        <div class="nav">
          <button title="Back ({cal.view === 'month' ? 'previous month' : cal.view === 'day' ? 'previous day' : 'previous week'})" aria-label="Back" onclick={() => cal.shift(-1)}>
            <Icon name="chevronLeft" size={16} />
          </button>
          <button title="Forward ({cal.view === 'month' ? 'next month' : cal.view === 'day' ? 'next day' : 'next week'})" aria-label="Forward" onclick={() => cal.shift(1)}>
            <Icon name="chevronRight" size={16} />
          </button>
        </div>
        <h2 aria-live="polite">{cal.title}</h2>
      </div>
      {#if empty}
        <DavEmptyState what="calendars" icon="calendar" />
      {:else if cal.view === "month"}
        <MonthView />
      {:else}
        <TimeGrid />
      {/if}
    {/if}
  </section>

  {#if cal.editor}
    {#key cal.editor}
      <EventEditor editor={cal.editor} />
    {/key}
  {/if}
  {#if cal.prompt}
    {#key cal.prompt}
      <OccurrencePrompt prompt={cal.prompt} />
    {/key}
  {/if}
{/if}

<style>
  .cal-main {
    flex: 1;
    height: 100%;
    display: flex;
    flex-direction: column;
    min-width: 0;
    background: var(--bg);
  }
  .bar {
    flex: none;
    display: flex;
    align-items: center;
    gap: 8px;
    height: 46px;
    padding: 0 14px 0 10px;
    border-bottom: 1px solid var(--border);
  }
  .nav {
    display: flex;
    gap: 2px;
  }
  .nav button {
    width: 28px;
    height: 28px;
    border: 0;
    border-radius: var(--r);
    background: none;
    color: var(--fg-2);
    display: flex;
    align-items: center;
    justify-content: center;
  }
  .nav button:hover {
    background: var(--hover);
    color: var(--fg);
  }
  h2 {
    margin: 0 0 0 4px;
    font-size: 18px;
    font-weight: 600;
    letter-spacing: -0.005em;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }

  /* Phone layout (styles/touch.css). */
  :global(:root.phone) .bar {
    height: 56px;
    gap: 4px;
    padding: 0 12px 0 4px;
  }
  :global(:root.phone) .nav {
    gap: 0;
  }
  :global(:root.phone) .nav button {
    width: var(--touch-target);
    height: var(--touch-target);
    border-radius: 24px;
  }
  :global(:root.phone) .nav button :global(.icon) {
    width: 20px;
    height: 20px;
  }
  :global(:root.phone) h2 {
    font-size: 20px;
  }
</style>
