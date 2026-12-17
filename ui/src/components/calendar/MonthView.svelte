<script lang="ts">
  // Month: six weeks from the Monday on or before the 1st. Multi-day and all-day events run
  // as bars across the week; timed ones are "time title" lines; what doesn't fit is "+N more",
  // which opens the day in a popover. Double-click a day for an all-day event; drag an item
  // to another day to move it.
  import { app } from "../../lib/stores.svelte";
  import type { EventOccurrence } from "../../lib/types-dav";
  import Icon from "../Icon.svelte";
  import { cal, isMeeting } from "./cal.svelte";
  import { addDays, DAY_NAMES, fmtTime, occDays, sameDay, startOfDay, unix } from "./dates";
  import EventTooltip from "./EventTooltip.svelte";
  import NoMoveTip from "./NoMoveTip.svelte";
  import { allDayBars, occKey, timedOn } from "./layout";

  const days = $derived(cal.days);
  const weeks = $derived(Array.from({ length: 6 }, (_, w) => days.slice(w * 7, w * 7 + 7)));
  const occs = $derived(cal.occurrencesIn(cal.rangeFrom, cal.rangeTo));
  const byKey = $derived(new Map(occs.map((o) => [occKey(o), o])));
  const month = $derived(cal.monthBase.getMonth());
  const today = $derived(startOfDay(cal.now));

  const LINE = 20;
  const HEAD = 26;
  let gridEl = $state<HTMLDivElement | null>(null);
  let rowH = $state(120);
  $effect(() => {
    if (!gridEl) return;
    const el = gridEl;
    const ro = new ResizeObserver(() => {
      const r = el.querySelector<HTMLElement>(".week");
      if (r) rowH = r.clientHeight;
    });
    ro.observe(el);
    return () => ro.disconnect();
  });
  const capacity = $derived(Math.max(1, Math.floor((rowH - HEAD - 4) / LINE)));

  const rows = $derived(
    weeks.map((wd) => {
      const { bars, lanes } = allDayBars(occs, wd);
      const shownLanes = lanes > capacity ? capacity - 1 : lanes;
      const cells = wd.map((d, i) => {
        const here = bars.filter((b) => b.first <= i && b.last >= i);
        const hiddenBars = here.filter((b) => b.lane >= shownLanes).length;
        // Lines start under the lowest bar crossing this day, not the whole week's.
        const used = Math.min(shownLanes, here.reduce((m, b) => Math.max(m, b.lane + 1), 0));
        const timed = timedOn(occs, d);
        const slots = capacity - used;
        let shown = timed;
        let more = hiddenBars;
        if (timed.length + hiddenBars > slots) {
          shown = timed.slice(0, Math.max(0, slots - 1));
          more = timed.length - shown.length + hiddenBars;
        }
        return { d, shown, more, top: HEAD + used * LINE };
      });
      return { days: wd, bars: bars.filter((b) => b.lane < shownLanes), cells };
    }),
  );

  // ---- Dragging between days -----------------------------------------------------------

  /** Pointer position while a meeting is being dragged (it doesn't move; a tip says why). */
  let blocked = $state<{ x: number; y: number } | null>(null);
  let drag = $state<{ occ: EventOccurrence; key: string; from: Date; to: Date | null; x0: number; y0: number; moved: boolean } | null>(null);

  function dayAt(x: number, y: number): Date | null {
    const el = document.elementFromPoint(x, y)?.closest<HTMLElement>("[data-day]");
    return el ? days[Number(el.dataset.day)] : null;
  }

  function onDown(e: PointerEvent) {
    if (e.button !== 0) return;
    const t = e.target as HTMLElement;
    if (t.closest(".more, .dnum")) return;
    gridEl?.focus({ preventScroll: true });
    const evEl = t.closest<HTMLElement>("[data-key]");
    const d = dayAt(e.clientX, e.clientY);
    if (!evEl) {
      if (d) {
        cal.select(null);
        cal.selectDay(d);
      }
      return;
    }
    e.preventDefault();
    const o = byKey.get(evEl.dataset.key!);
    if (!o || !d) return;
    cal.select(o);
    drag = { occ: o, key: occKey(o), from: d, to: null, x0: e.clientX, y0: e.clientY, moved: false };
    window.addEventListener("pointermove", onMove);
    window.addEventListener("pointerup", onUp);
  }

  function onMove(e: PointerEvent) {
    if (!drag) return;
    if (!drag.moved && Math.hypot(e.clientX - drag.x0, e.clientY - drag.y0) < 5) return;
    if (!drag.moved && cal.isReadOnly(drag.occ.collectionId)) {
      cal.readOnlyNotice(drag.occ.collectionId, "moved");
      stop();
      return;
    }
    if (isMeeting(drag.occ)) {
      tip = null;
      blocked = { x: e.clientX, y: e.clientY };
      return;
    }
    drag.moved = true;
    tip = null;
    drag.to = dayAt(e.clientX, e.clientY);
  }

  function stop() {
    window.removeEventListener("pointermove", onMove);
    window.removeEventListener("pointerup", onUp);
    drag = null;
    blocked = null;
  }

  function onUp() {
    const d = drag;
    stop();
    if (!d?.moved || !d.to) return;
    const dd = Math.round((d.to.getTime() - d.from.getTime()) / 86400_000);
    if (!dd) return;
    const o = d.occ;
    if (o.allDay) return void cal.reschedule(o, o.start + dd * 86400, o.end + dd * 86400);
    const s = new Date(o.start * 1000);
    s.setDate(s.getDate() + dd);
    const start = unix(s);
    void cal.reschedule(o, start, start + (o.end - o.start));
  }

  function onDbl(e: MouseEvent) {
    const t = e.target as HTMLElement;
    if (t.closest(".more, .dnum")) return;
    const evEl = t.closest<HTMLElement>("[data-key]");
    if (evEl) {
      const o = byKey.get(evEl.dataset.key!);
      if (o) void cal.open(o);
      return;
    }
    const d = dayAt(e.clientX, e.clientY);
    if (d) cal.newEvent(d, addDays(d, 1), true);
  }

  function onContext(e: MouseEvent) {
    e.preventDefault();
    const evEl = (e.target as HTMLElement).closest<HTMLElement>("[data-key]");
    const o = evEl ? byKey.get(evEl.dataset.key!) : null;
    if (o) {
      cal.select(o);
      app.openMenu(e.clientX, e.clientY, [
        { label: "Open", icon: "calendar", shortcut: "Enter", action: () => cal.open(o) },
        { separator: true },
        { label: "Delete", icon: "delete", shortcut: "Delete", disabled: cal.isReadOnly(o.collectionId), action: () => cal.deleteOcc(o) },
      ]);
      return;
    }
    const d = dayAt(e.clientX, e.clientY);
    if (!d) return;
    cal.selectDay(d);
    app.openMenu(e.clientX, e.clientY, [
      {
        label: "New Appointment",
        icon: "calendar",
        shortcut: "Ctrl+N",
        action: () => cal.newEvent(new Date(d.getFullYear(), d.getMonth(), d.getDate(), 0, cal.workStart), new Date(d.getFullYear(), d.getMonth(), d.getDate(), 0, cal.workStart + 30), false),
      },
      { label: "New All Day Event", icon: "today", action: () => cal.newEvent(d, addDays(d, 1), true) },
      { separator: true },
      { label: "Go to This Day", icon: "day", action: () => cal.goTo(d, "day") },
    ]);
  }

  // ---- "+N more" popover ---------------------------------------------------------------

  let pop = $state<{ left: number; top: number; width: number } | null>(null);
  function openMore(e: MouseEvent, d: Date) {
    const cell = (e.currentTarget as HTMLElement).closest<HTMLElement>("[data-day]");
    if (!cell) return;
    const r = cell.getBoundingClientRect();
    const width = Math.max(240, r.width + 24);
    pop = { left: Math.min(window.innerWidth - width - 8, Math.max(8, r.left - 12)), top: Math.max(8, r.top - 6), width };
    cal.popoverDay = d;
  }
  $effect(() => {
    if (!cal.popoverDay) pop = null;
  });
  const popItems = $derived.by(() => {
    const d = cal.popoverDay;
    if (!d) return [];
    const f = unix(d);
    const t = unix(addDays(d, 1));
    return occs.filter((o) => {
      const [a, b] = occDays(o);
      return o.allDay ? a <= d && b >= d : o.start < t && Math.max(o.end, o.start + 1) > f;
    });
  });
  let popEl = $state<HTMLDivElement | null>(null);
  $effect(() => {
    if (!popEl || !pop) return;
    const r = popEl.getBoundingClientRect();
    if (r.bottom > window.innerHeight - 8) pop.top = Math.max(8, window.innerHeight - 8 - r.height);
    popEl.focus();
  });
  function onWindowDown(e: MouseEvent) {
    if (pop && popEl && !popEl.contains(e.target as Node) && !(e.target as HTMLElement).closest?.(".more")) cal.popoverDay = null;
  }

  // ---- Tooltip ----------------------------------------------------------------------

  let tip = $state<{ occ: EventOccurrence; x: number; y: number } | null>(null);
  let tipTimer: ReturnType<typeof setTimeout> | null = null;
  function hoverIn(e: PointerEvent, o: EventOccurrence) {
    if (drag) return;
    if (tipTimer) clearTimeout(tipTimer);
    const x = e.clientX;
    const y = e.clientY;
    tipTimer = setTimeout(() => (tip = { occ: o, x, y }), 550);
  }
  function hideTip() {
    if (tipTimer) clearTimeout(tipTimer);
    tip = null;
  }

  function evClass(o: EventOccurrence) {
    const c = [o.showAs === "free" ? "free" : o.showAs === "tentative" ? "tentative" : o.showAs === "oof" ? "oof" : ""];
    if (o.myStatus === "needsAction") c.push("needs");
    else if (o.myStatus === "declined") c.push("declined");
    else if (o.myStatus === "tentative") c.push("tentative");
    return c.join(" ");
  }
  const label = (d: Date) => (d.getDate() === 1 ? d.toLocaleDateString("en-GB", { day: "numeric", month: "short" }) : String(d.getDate()));
</script>

<svelte:window onmousedown={onWindowDown} />

<div class="month" bind:this={gridEl} tabindex="-1" data-calview role="application" aria-label="Month">
  <div class="mh">
    {#each DAY_NAMES as n}<div>{n}</div>{/each}
  </div>
  {#each rows as row, w (w)}
    <div
      class="week"
      role="presentation"
      onpointerdown={onDown}
      ondblclick={onDbl}
      oncontextmenu={onContext}
    >
      {#each row.cells as c, i (i)}
        {@const out = c.d.getMonth() !== month}
        <div
          class="cell"
          class:out
          class:today={sameDay(c.d, today)}
          class:sel={sameDay(c.d, cal.anchor)}
          class:target={drag?.moved && drag.to && sameDay(drag.to, c.d)}
          data-day={w * 7 + i}
        >
          <button class="dnum" title="Go to this day" onclick={() => cal.goTo(c.d, "day")}>{label(c.d)}</button>
          <div class="items" style="top:{c.top}px">
            {#each c.shown as o (occKey(o))}
              {@const k = occKey(o)}
              <div
                class="ce item {evClass(o)}"
                class:sel={cal.selectedKey === k}
                class:lifted={drag?.moved && drag.key === k}
                style="--c:{cal.colorOf(o)}"
                data-key={k}
                role="button"
                tabindex="-1"
                onpointerenter={(e) => hoverIn(e, o)}
                onpointerleave={hideTip}
              >
                <span class="tm">{o.start < unix(c.d) ? "…" : fmtTime(o.start)}</span>
                <span class="ce-t">{o.title || "(No title)"}</span>
                {#if o.isRecurring}<span class="ce-icons"><Icon name="sync" size={11} /></span>{/if}
              </div>
            {/each}
            {#if c.more > 0}
              <button class="more" onclick={(e) => openMore(e, c.d)}>+{c.more} more</button>
            {/if}
          </div>
        </div>
      {/each}
      {#each row.bars as b (b.key)}
        <div
          class="ce bar {evClass(b.occ)}"
          class:sel={cal.selectedKey === b.key}
          class:lifted={drag?.moved && drag.key === b.key}
          style="--c:{cal.colorOf(b.occ)}; left:calc({(b.first / 7) * 100}% + 3px); width:calc({((b.last - b.first + 1) / 7) * 100}% - 6px); top:{HEAD + b.lane * LINE}px"
          data-key={b.key}
          role="button"
          tabindex="-1"
          onpointerenter={(e) => hoverIn(e, b.occ)}
          onpointerleave={hideTip}
        >
          {#if b.fromBefore}<Icon name="chevronLeft" size={11} />{/if}
          {#if !b.occ.allDay}<span class="tm">{fmtTime(b.occ.start)}</span>{/if}
          <span class="ce-t">{b.occ.title || "(No title)"}</span>
          <span class="grow"></span>
          {#if b.toAfter}<Icon name="chevronRight" size={11} />{/if}
        </div>
      {/each}
    </div>
  {/each}
</div>

{#if pop && cal.popoverDay}
  {@const d = cal.popoverDay}
  <div
    class="pop"
    bind:this={popEl}
    role="dialog"
    aria-label={d.toLocaleDateString("en-GB", { weekday: "long", day: "numeric", month: "long" })}
    tabindex="-1"
    style="left:{pop.left}px; top:{pop.top}px; width:{pop.width}px"
    onkeydown={(e) => {
      if (e.key === "Escape") {
        e.stopPropagation();
        cal.popoverDay = null;
      }
    }}
  >
    <div class="ph">
      <button class="pd" onclick={() => cal.goTo(d, "day")}>
        <span class="pn">{d.getDate()}</span>
        <span>{d.toLocaleDateString("en-GB", { weekday: "long", month: "long" })}</span>
      </button>
      <button class="x" title="Close" onclick={() => (cal.popoverDay = null)}><Icon name="close" size={14} /></button>
    </div>
    <div class="plist">
      {#each popItems as o (occKey(o))}
        {@const k = occKey(o)}
        <button
          class="ce pitem {evClass(o)}"
          class:sel={cal.selectedKey === k}
          style="--c:{cal.colorOf(o)}"
          onclick={() => cal.select(o)}
          ondblclick={() => cal.open(o)}
        >
          <span class="tm">{o.allDay ? "All day" : fmtTime(o.start)}</span>
          <span class="ce-t">{o.title || "(No title)"}</span>
          {#if o.location}<span class="ce-l">{o.location}</span>{/if}
        </button>
      {/each}
    </div>
  </div>
{/if}

{#if tip && !drag}
  <EventTooltip occ={tip.occ} x={tip.x} y={tip.y} />
{/if}
{#if blocked}
  <NoMoveTip x={blocked.x} y={blocked.y} />
{/if}

<style>
  .month {
    flex: 1;
    min-height: 0;
    display: grid;
    grid-template-rows: auto repeat(6, minmax(0, 1fr));
    outline: none;
  }
  .mh {
    display: grid;
    grid-template-columns: repeat(7, minmax(0, 1fr));
    border-bottom: 1px solid var(--border-strong);
  }
  .mh div {
    padding: 7px 10px 6px;
    font-size: 12px;
    color: var(--fg-3);
    border-left: 1px solid var(--divider);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .week {
    position: relative;
    display: grid;
    grid-template-columns: repeat(7, minmax(0, 1fr));
    min-height: 0;
    border-bottom: 1px solid var(--border);
  }
  .cell {
    position: relative;
    min-width: 0;
    min-height: 0;
    border-left: 1px solid var(--border);
    overflow: hidden;
  }
  .cell.out {
    background: var(--bg-sunken);
  }
  .cell.sel {
    background: var(--accent-soft);
  }
  .cell.today {
    background: var(--accent-tint);
  }
  .cell.today.sel {
    background: color-mix(in srgb, var(--accent-soft) 60%, var(--sel));
  }
  .cell.target {
    box-shadow: inset 0 0 0 2px var(--accent);
  }
  .dnum {
    position: absolute;
    left: 5px;
    top: 4px;
    height: 20px;
    min-width: 20px;
    padding: 0 6px;
    border: 0;
    border-radius: 10px;
    background: none;
    font-size: 12px;
    color: var(--fg-2);
    font-variant-numeric: tabular-nums;
  }
  .dnum:hover {
    background: var(--hover);
    text-decoration: underline;
  }
  .cell.out .dnum {
    color: var(--fg-4);
  }
  .cell.today .dnum {
    background: var(--accent);
    color: var(--accent-fg);
    font-weight: 700;
  }
  .items {
    position: absolute;
    left: 3px;
    right: 3px;
    bottom: 0;
  }
  .item {
    height: 18px;
    margin-bottom: 2px;
    display: flex;
    align-items: center;
    gap: 5px;
    padding-right: 4px;
    font-size: 12px;
  }
  .item .ce-t {
    font-weight: 400;
    flex: 1;
    min-width: 0;
  }
  .cell.out .item {
    opacity: 0.75;
  }
  .tm {
    flex: none;
    color: var(--fg-3);
    font-variant-numeric: tabular-nums;
    font-size: 11.5px;
  }
  .more {
    border: 0;
    background: none;
    padding: 0 6px;
    height: 18px;
    font-size: 12px;
    font-weight: 600;
    color: var(--accent-text);
    border-radius: var(--r-sm);
  }
  .more:hover {
    background: var(--hover);
    text-decoration: underline;
  }
  .bar {
    position: absolute;
    height: 18px;
    display: flex;
    align-items: center;
    gap: 5px;
    padding-right: 5px;
    font-size: 12px;
    z-index: 2;
  }
  .grow {
    flex: 1;
  }

  .pop {
    position: fixed;
    z-index: 920;
    max-height: 360px;
    display: flex;
    flex-direction: column;
    background: var(--menu-bg);
    border: 1px solid var(--border);
    border-radius: var(--r-xl);
    box-shadow: var(--shadow-dialog);
    outline: none;
    animation: pop 0.12s ease-out;
  }
  @keyframes pop {
    from {
      opacity: 0;
      transform: scale(0.97);
    }
  }
  .ph {
    display: flex;
    align-items: center;
    padding: 8px 6px 4px 10px;
  }
  .pd {
    flex: 1;
    display: flex;
    align-items: baseline;
    gap: 8px;
    border: 0;
    background: none;
    text-align: left;
    color: var(--fg-2);
    padding: 2px 4px;
    border-radius: var(--r);
  }
  .pd:hover {
    background: var(--hover);
  }
  .pn {
    font-size: 22px;
    font-weight: 300;
    color: var(--fg);
  }
  .x {
    width: 26px;
    height: 26px;
    border: 0;
    border-radius: var(--r);
    background: none;
    color: var(--fg-3);
    display: flex;
    align-items: center;
    justify-content: center;
  }
  .x:hover {
    background: var(--hover);
  }
  .plist {
    overflow: auto;
    padding: 4px 10px 10px;
    display: flex;
    flex-direction: column;
    gap: 3px;
  }
  .pitem {
    display: flex;
    align-items: baseline;
    gap: 7px;
    min-height: 24px;
    padding: 3px 6px 3px 10px;
    text-align: left;
    font-size: 12.5px;
  }
  .pitem .ce-l {
    color: var(--fg-3);
    font-size: 12px;
  }
</style>
