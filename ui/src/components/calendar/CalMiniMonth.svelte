<script lang="ts">
  // The calendar's date navigator: the visible range is banded, the selected day is marked,
  // and days with events are bold. Clicking a day goes to it in the current view.
  import Icon from "../Icon.svelte";
  import { cal } from "./cal.svelte";
  import { addDays, mondayOf, occDays, sameDay, ymd } from "./dates";

  let offset = $state(0);
  /** The month the main view is on. */
  const ref = $derived(cal.view === "month" ? cal.monthBase : cal.anchor);
  // Follow the main view when it moves to another month.
  let lastMonth = "";
  $effect(() => {
    const m = `${ref.getFullYear()}-${ref.getMonth()}`;
    if (m !== lastMonth) {
      lastMonth = m;
      offset = 0;
    }
  });

  const view = $derived(new Date(ref.getFullYear(), ref.getMonth() + offset, 1));
  const title = $derived(view.toLocaleDateString("en-GB", { month: "long", year: "numeric" }));
  const days = $derived.by(() => {
    const s = mondayOf(view);
    return Array.from({ length: 42 }, (_, i) => addDays(s, i));
  });
  const gridFrom = $derived(days[0]);
  const gridTo = $derived(addDays(days[41], 1));

  $effect(() => cal.watch("mini", gridFrom, gridTo));

  const busy = $derived.by(() => {
    const s = new Set<string>();
    for (const o of cal.occurrencesIn(gridFrom, gridTo)) {
      const [a, b] = occDays(o);
      for (let d = a, n = 0; d <= b && n < 42; d = addDays(d, 1), n++) s.add(ymd(d));
    }
    return s;
  });

  const inRange = $derived.by(() => {
    if (cal.view === "month") {
      const b = cal.monthBase;
      return (d: Date) => d.getMonth() === b.getMonth() && d.getFullYear() === b.getFullYear();
    }
    const f = cal.rangeFrom.getTime();
    const t = cal.rangeTo.getTime();
    return (d: Date) => d.getTime() >= f && d.getTime() < t;
  });

  const today = $derived(cal.now);
</script>

<div class="mini" aria-label="Date navigator">
  <div class="top">
    <button aria-label="Previous month" title="Previous month" onclick={() => offset--}><Icon name="chevronLeft" size={12} /></button>
    <span class="title">{title}</span>
    <button aria-label="Next month" title="Next month" onclick={() => offset++}><Icon name="chevronRight" size={12} /></button>
  </div>
  <div class="grid" role="grid">
    {#each ["M", "T", "W", "T", "F", "S", "S"] as h}<span class="h">{h}</span>{/each}
    {#each days as d, i (i)}
      {@const r = inRange(d)}
      {@const rPrev = i % 7 > 0 && inRange(days[i - 1])}
      {@const rNext = i % 7 < 6 && inRange(days[i + 1])}
      <button
        class="d"
        class:out={d.getMonth() !== view.getMonth()}
        class:range={r}
        class:rs={r && !rPrev}
        class:re={r && !rNext}
        class:sel={sameDay(d, cal.anchor)}
        class:today={sameDay(d, today)}
        class:busy={busy.has(ymd(d))}
        title={d.toLocaleDateString("en-GB", { weekday: "long", day: "numeric", month: "long" })}
        onclick={() => cal.goTo(d)}
        ondblclick={() => cal.goTo(d, "day")}
      >
        <span>{d.getDate()}</span>
      </button>
    {/each}
  </div>
</div>

<style>
  .mini {
    padding: 4px 10px 8px;
  }
  .top {
    display: flex;
    align-items: center;
    height: 30px;
  }
  .title {
    flex: 1;
    text-align: center;
    font-weight: 600;
  }
  .top button {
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
  .top button:hover {
    background: var(--hover);
    color: var(--fg);
  }
  .grid {
    display: grid;
    grid-template-columns: repeat(7, 1fr);
    row-gap: 2px;
    text-align: center;
  }
  .h {
    font-size: 11px;
    color: var(--fg-4);
    height: 22px;
    line-height: 22px;
  }
  .d {
    position: relative;
    height: 24px;
    border: 0;
    background: none;
    padding: 0;
    font-size: 12px;
    color: var(--fg-2);
    font-variant-numeric: tabular-nums;
    display: flex;
    align-items: center;
    justify-content: center;
  }
  .d span {
    position: relative;
    width: 24px;
    height: 24px;
    line-height: 24px;
    border-radius: 50%;
  }
  .d:hover span {
    background: var(--hover);
  }
  .d.out {
    color: var(--fg-4);
  }
  .d.busy {
    font-weight: 700;
    color: var(--fg);
  }
  .d.out.busy {
    color: var(--fg-3);
  }
  .d.range {
    background: var(--accent-soft);
  }
  .d.range:hover span {
    background: var(--sel);
  }
  .d.rs {
    border-top-left-radius: 12px;
    border-bottom-left-radius: 12px;
  }
  .d.re {
    border-top-right-radius: 12px;
    border-bottom-right-radius: 12px;
  }
  .d.sel span {
    background: var(--sel);
    color: var(--fg);
  }
  .d.today span {
    background: var(--accent);
    color: var(--accent-fg);
    font-weight: 700;
  }
  .d.today.sel span {
    box-shadow: 0 0 0 2px var(--bg-pane), 0 0 0 3px var(--accent);
  }
</style>
