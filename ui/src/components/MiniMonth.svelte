<script lang="ts">
  import Icon from "./Icon.svelte";

  let {
    selected = new Date(),
    highlight = [],
    onpick,
  }: {
    selected?: Date;
    /** Dates (yyyy-mm-dd) to mark as having events. */
    highlight?: string[];
    onpick?: (d: Date) => void;
  } = $props();

  const today = new Date();
  let offset = $state(0);

  const view = $derived(new Date(today.getFullYear(), today.getMonth() + offset, 1));
  const title = $derived(view.toLocaleDateString("en-GB", { month: "long", year: "numeric" }));
  const key = (d: Date) => `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, "0")}-${String(d.getDate()).padStart(2, "0")}`;
  const marks = $derived(new Set(highlight));

  const days = $derived.by(() => {
    const first = new Date(view);
    const lead = (first.getDay() + 6) % 7;
    const start = new Date(first.getFullYear(), first.getMonth(), 1 - lead);
    return Array.from({ length: 42 }, (_, i) => new Date(start.getFullYear(), start.getMonth(), start.getDate() + i));
  });
  const same = (a: Date, b: Date) => key(a) === key(b);
</script>

<div class="mini">
  <div class="top">
    <button aria-label="Previous month" onclick={() => offset--}><Icon name="chevronLeft" size={12} /></button>
    <span class="title">{title}</span>
    <button aria-label="Next month" onclick={() => offset++}><Icon name="chevronRight" size={12} /></button>
  </div>
  <div class="grid">
    {#each ["M", "T", "W", "T", "F", "S", "S"] as h}<span class="h">{h}</span>{/each}
    {#each days as d}
      <button
        class="d"
        class:out={d.getMonth() !== view.getMonth()}
        class:today={same(d, today)}
        class:sel={same(d, selected) && !same(d, today)}
        class:mark={marks.has(key(d))}
        onclick={() => onpick?.(d)}
      >
        {d.getDate()}
      </button>
    {/each}
  </div>
</div>

<style>
  .mini {
    padding: 4px 8px 6px;
  }
  .top {
    display: flex;
    align-items: center;
    height: 28px;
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
  }
  .grid {
    display: grid;
    grid-template-columns: repeat(7, 1fr);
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
    height: 26px;
    border: 0;
    border-radius: 50%;
    aspect-ratio: 1;
    margin: 0 auto;
    background: none;
    font-size: 12px;
    color: var(--fg-2);
    font-variant-numeric: tabular-nums;
    padding: 0;
  }
  .d:hover {
    background: var(--hover);
  }
  .d.out {
    color: var(--fg-4);
  }
  .d.today {
    background: var(--accent);
    color: var(--accent-fg);
    font-weight: 600;
  }
  .d.sel {
    background: var(--sel);
    color: var(--fg);
  }
  .d.mark::after {
    content: "";
    position: absolute;
    left: 50%;
    bottom: 2px;
    width: 3px;
    height: 3px;
    margin-left: -1.5px;
    border-radius: 50%;
    background: currentColor;
    opacity: 0.6;
  }
</style>
