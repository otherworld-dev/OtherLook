<script lang="ts">
  import { ICONS } from "../lib/icons";

  let { name, size = 16 }: { name: string; size?: number } = $props();

  const TONES: Record<string, string> = { a: "tone-a", r: "tone-r", w: "tone-w", g: "tone-g" };

  let paths = $derived(
    (ICONS[name] ?? []).map((raw) => {
      let d = raw;
      let tone = "";
      if (/^[arwg]:/.test(d)) {
        tone = TONES[d[0]];
        d = d.slice(2);
      }
      const fill = d.endsWith("!");
      if (fill) d = d.slice(0, -1);
      return { d, cls: `${tone}${fill ? " fill" : ""}` };
    }),
  );
  // Keep the drawn line near 1.1 px at small sizes and under 2 px when large.
  let stroke = $derived(size >= 28 ? 1.12 : size >= 20 ? 1.3 : 1.4);
</script>

<svg
  class="icon"
  class:lg={size >= 28}
  style="--sw:{stroke}"
  viewBox="0 0 20 20"
  width={size}
  height={size}
  fill="none"
  stroke="currentColor"
  stroke-linecap="round"
  stroke-linejoin="round"
  aria-hidden="true"
>
  {#each paths as p}
    <path d={p.d} class={p.cls} />
  {/each}
</svg>

<style>
  .icon {
    flex: none;
    display: block;
    overflow: visible;
    /* A look can lighten or thicken the line: --icon-weight for small icons, -lg for large. */
    stroke-width: calc(var(--sw) * var(--icon-weight, 1));
  }
  .icon.lg {
    stroke-width: calc(var(--sw) * var(--icon-weight-lg, 1));
  }
  .tone-a {
    stroke: var(--icon-accent, var(--accent-text));
  }
  .tone-r {
    stroke: var(--icon-red, var(--flag));
  }
  .tone-w {
    stroke: #e3a21a;
  }
  .tone-g {
    stroke: var(--success);
  }
  .fill {
    fill: currentColor;
    stroke: none;
  }
  .tone-a.fill {
    fill: var(--icon-accent, var(--accent-text));
  }
  .tone-r.fill {
    fill: var(--icon-red, var(--flag));
  }
  .tone-w.fill {
    fill: #e3a21a;
    stroke: #c98a0b;
    stroke-width: 0.8;
  }
  .tone-g.fill {
    fill: var(--success);
  }
</style>
