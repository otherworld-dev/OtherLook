<script lang="ts">
  // The phone calendar's Agenda: the coming days as one scrolling list, each day with its
  // events in time order. Tapping an event opens it, as in the desktop views.
  import { onMount } from "svelte";
  import "../calendar/events.css";
  import { cal } from "../calendar/cal.svelte";
  import { addDays, fmtLongDay, fmtTime, sameDay, startOfDay, unix } from "../calendar/dates";
  import type { EventOccurrence } from "../../lib/types-dav";
  import DavEmptyState from "../DavEmptyState.svelte";
  import EventEditor from "../EventEditor.svelte";
  import OccurrencePrompt from "../calendar/OccurrencePrompt.svelte";

  const PAGE = 14;
  let span = $state(PAGE);

  onMount(() => {
    void cal.init();
  });

  const from = $derived(startOfDay(cal.anchor));
  const to = $derived(addDays(from, span));

  $effect(() => {
    cal.watch("agenda", from, to);
  });

  const days = $derived.by(() => {
    const out: { day: Date; items: EventOccurrence[] }[] = [];
    for (let i = 0; i < span; i++) {
      const day = addDays(from, i);
      const next = addDays(day, 1);
      const items = cal.occurrencesIn(day, next);
      if (items.length || i === 0) out.push({ day, items });
    }
    return out;
  });

  const empty = $derived(cal.loaded && cal.eventCollections.length === 0);
  const today = $derived(startOfDay(cal.now));

  function when(o: EventOccurrence, day: Date) {
    if (o.allDay) return "All day";
    const s = o.start < unix(day) ? "…" : fmtTime(o.start);
    const e = o.end > unix(addDays(day, 1)) ? "…" : fmtTime(o.end);
    return `${s} – ${e}`;
  }
</script>

<section class="agenda">
  {#if empty}
    <DavEmptyState what="calendars" icon="calendar" />
  {:else}
    <div class="scroll">
      {#each days as d (d.day.getTime())}
        <h3 class:today={sameDay(d.day, today)}>{sameDay(d.day, today) ? "Today · " : ""}{fmtLongDay(d.day)}</h3>
        {#each d.items as o (`${o.eventId}:${o.recurrenceId ?? ""}:${o.start}`)}
          <button class="ev" onclick={() => void cal.open(o)}>
            <span class="bar" style="background:{cal.colorOf(o)}"></span>
            <span class="t">{when(o, d.day)}</span>
            <span class="body">
              <span class="title">{o.title || "(No title)"}</span>
              {#if o.location}<span class="loc">{o.location}</span>{/if}
            </span>
          </button>
        {:else}
          <p class="none">Nothing planned.</p>
        {/each}
      {/each}
      <button class="more" onclick={() => (span += PAGE)}>Show more days</button>
    </div>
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

<style>
  .agenda {
    display: flex;
    flex-direction: column;
    min-height: 0;
    background: var(--bg);
  }
  .scroll {
    flex: 1;
    overflow: auto;
    padding-bottom: 16px;
  }
  h3 {
    position: sticky;
    top: 0;
    margin: 0;
    padding: 12px 16px 8px;
    font-size: var(--touch-text-2);
    font-weight: 600;
    color: var(--fg-3);
    background: var(--bg-pane);
    border-bottom: 1px solid var(--divider);
  }
  h3.today {
    color: var(--accent-text);
  }
  .ev {
    width: 100%;
    display: flex;
    align-items: stretch;
    gap: 12px;
    min-height: 64px;
    padding: 10px 16px;
    border: 0;
    border-bottom: 1px solid var(--divider);
    background: none;
    color: var(--fg);
    text-align: left;
  }
  .ev:active {
    background: var(--hover);
  }
  .bar {
    flex: none;
    width: 4px;
    border-radius: 2px;
  }
  .t {
    flex: none;
    width: 104px;
    color: var(--fg-2);
    font-size: var(--touch-text-2);
    padding-top: 2px;
  }
  .body {
    min-width: 0;
    display: flex;
    flex-direction: column;
    gap: 2px;
  }
  .title {
    font-size: var(--touch-text);
    font-weight: 600;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .loc {
    color: var(--fg-3);
    font-size: var(--touch-text-2);
  }
  .none {
    margin: 0;
    padding: 12px 16px;
    color: var(--fg-4);
  }
  .more {
    display: block;
    margin: 16px auto 0;
    height: var(--touch-target);
    padding: 0 24px;
    border: 1px solid var(--border-strong);
    border-radius: 24px;
    font-size: 15px;
    background: var(--bg);
    color: var(--accent-text);
    font-weight: 600;
  }
</style>