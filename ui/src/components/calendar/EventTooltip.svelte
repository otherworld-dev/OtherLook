<script lang="ts">
  // Hover card for an event: what, when, where, which calendar, and its status.
  import type { EventOccurrence } from "../../lib/types-dav";
  import Icon from "../Icon.svelte";
  import { cal } from "./cal.svelte";
  import { fmtWhen } from "./dates";

  let { occ, x, y }: { occ: EventOccurrence; x: number; y: number } = $props();

  let el = $state<HTMLDivElement | null>(null);
  let pos = $state({ left: 0, top: 0 });
  $effect(() => {
    if (!el) return;
    const r = el.getBoundingClientRect();
    let left = x + 14;
    let top = y + 18;
    if (left + r.width > window.innerWidth - 8) left = Math.max(8, x - r.width - 10);
    if (top + r.height > window.innerHeight - 8) top = Math.max(8, y - r.height - 10);
    pos = { left, top };
  });

  const col = $derived(cal.colById.get(occ.collectionId));
  const SHOW: Record<string, string> = { free: "Free", tentative: "Tentative", busy: "Busy", oof: "Out of Office" };
  const status = $derived(
    occ.myStatus === "needsAction"
      ? "Not yet responded"
      : occ.myStatus === "tentative"
        ? "Tentatively accepted"
        : occ.myStatus === "accepted" && occ.hasAttendees
          ? "Accepted"
          : occ.myStatus === "declined"
            ? "Declined"
            : null,
  );
</script>

<div class="tip" bind:this={el} role="tooltip" style="left:{pos.left}px; top:{pos.top}px; --c:{cal.colorOf(occ)}">
  <div class="t">{occ.title || "(No title)"}</div>
  <div class="row"><Icon name="today" size={14} /><span>{fmtWhen(occ)}</span></div>
  {#if occ.location}<div class="row"><Icon name="location" size={14} /><span>{occ.location}</span></div>{/if}
  <div class="row cal"><span class="sw"></span><span>{col?.name ?? "Calendar"}{col?.readOnly ? " (read-only)" : ""}</span></div>
  <div class="meta">
    {#if occ.isRecurring}<span><Icon name="sync" size={12} />Recurring</span>{/if}
    {#if status}<span>{status}</span>{/if}
    <span>{SHOW[occ.showAs] ?? occ.showAs}</span>
  </div>
</div>

<style>
  .tip {
    position: fixed;
    z-index: 950;
    max-width: 320px;
    min-width: 200px;
    padding: 10px 12px 9px;
    background: var(--menu-bg);
    border: 1px solid var(--border);
    border-top: 3px solid var(--c);
    border-radius: var(--r-lg);
    box-shadow: var(--shadow-menu);
    pointer-events: none;
    font-size: 12.5px;
    animation: in 0.12s ease-out;
  }
  @keyframes in {
    from {
      opacity: 0;
      transform: translateY(3px);
    }
  }
  .t {
    font-weight: 600;
    font-size: 13.5px;
    margin-bottom: 6px;
    overflow-wrap: anywhere;
  }
  .row {
    display: flex;
    align-items: flex-start;
    gap: 7px;
    color: var(--fg-2);
    margin-top: 3px;
  }
  .row :global(.icon) {
    color: var(--fg-3);
    margin-top: 1px;
  }
  .sw {
    width: 10px;
    height: 10px;
    margin: 3px 2px 0;
    border-radius: 2px;
    background: var(--c);
    flex: none;
  }
  .meta {
    display: flex;
    flex-wrap: wrap;
    gap: 4px 12px;
    margin-top: 8px;
    padding-top: 7px;
    border-top: 1px solid var(--divider);
    color: var(--fg-3);
    font-size: 12px;
  }
  .meta span {
    display: inline-flex;
    align-items: center;
    gap: 4px;
  }
</style>
