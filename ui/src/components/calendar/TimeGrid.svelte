<script lang="ts">
  // Day / Work Week / Week: day headers, the all-day strip with multi-day bars, and the time
  // grid. Double-click or drag across empty slots to make an event; drag an event to move it,
  // drag its top or bottom edge to resize; everything snaps to the time scale.
  import { tick } from "svelte";
  import { app } from "../../lib/stores.svelte";
  import { mobile } from "../../lib/mobile.svelte";
  import type { EventOccurrence } from "../../lib/types-dav";
  import Icon from "../Icon.svelte";
  import { cal, isMeeting } from "./cal.svelte";
  import { addDays, atMinutes, fmtMinutes, isWeekend, minutesOf, sameDay, startOfDay, tzAbbrev, unix } from "./dates";
  import EventTooltip from "./EventTooltip.svelte";
  import NoMoveTip from "./NoMoveTip.svelte";
  import { allDayBars, daySegments, occKey } from "./layout";

  const days = $derived(cal.days);
  const n = $derived(days.length);
  // The phone's day is taller, so an hour-long event is a comfortable target and its text fits.
  const slotPx = $derived((cal.scale === 60 ? 40 : cal.scale === 30 ? 22 : 20) * (mobile.active ? 1.5 : 1));
  /** Pixels per minute. */
  const ppm = $derived(slotPx / cal.scale);
  const height = $derived(Math.round(1440 * ppm));
  const minMinutes = $derived(Math.ceil((mobile.active ? 30 : 19) / ppm));
  const slots = $derived(Array.from({ length: 1440 / cal.scale }, (_, i) => i * cal.scale));

  const occs = $derived(cal.occurrencesIn(cal.rangeFrom, cal.rangeTo));
  const byKey = $derived(new Map(occs.map((o) => [occKey(o), o])));
  const segsByDay = $derived(days.map((d) => daySegments(occs, d, minMinutes)));
  const strip = $derived(allDayBars(occs, days));
  /** All-day lanes; on the phone each bar is a 48px target. */
  const LANE = $derived(mobile.active ? 51 : 23);
  const stripH = $derived(Math.max(1, strip.lanes) * LANE + 7);

  // ---- Dragging ----------------------------------------------------------------------

  type Drag = {
    kind: "create" | "move" | "resize" | "allday";
    edge: "start" | "end";
    occ: EventOccurrence | null;
    key: string;
    idx0: number;
    min0: number;
    idx: number;
    min: number;
    x0: number;
    y0: number;
    moved: boolean;
  };
  let drag = $state<Drag | null>(null);
  /** Pointer position while a meeting is being dragged (it doesn't move; a tip says why). */
  let blocked = $state<{ x: number; y: number } | null>(null);
  let colsEl = $state<HTMLDivElement | null>(null);
  let stripEl = $state<HTMLDivElement | null>(null);
  let scroller = $state<HTMLDivElement | null>(null);
  let rootEl = $state<HTMLDivElement | null>(null);
  let last = { clientX: 0, clientY: 0 };

  function pt(e: { clientX: number; clientY: number }, el: HTMLElement | null = colsEl) {
    const r = el!.getBoundingClientRect();
    const idx = Math.min(n - 1, Math.max(0, Math.floor(((e.clientX - r.left) / r.width) * n)));
    const min = Math.min(1440, Math.max(0, (e.clientY - r.top) / ppm));
    return { idx, min };
  }

  const snap = (m: number) => Math.round(m / cal.scale) * cal.scale;
  const floorSnap = (m: number) => Math.min(1440 - cal.scale, Math.floor(m / cal.scale) * cal.scale);

  /** Where the dragged event would land. */
  function previewOf(d: Drag): EventOccurrence | null {
    const o = d.occ;
    if (!o || !d.moved) return null;
    if (d.kind === "allday") {
      const dd = d.idx - d.idx0;
      if (o.allDay) return { ...o, start: o.start + dd * 86400, end: o.end + dd * 86400 };
      const s = new Date(o.start * 1000);
      s.setDate(s.getDate() + dd);
      const start = unix(s);
      return { ...o, start, end: start + (o.end - o.start) };
    }
    if (d.kind === "move") {
      const s0 = new Date(o.start * 1000);
      const startMin = snap(minutesOf(s0) + (d.min - d.min0));
      const start = unix(atMinutes(addDays(startOfDay(s0), d.idx - d.idx0), startMin));
      return { ...o, start, end: start + (o.end - o.start) };
    }
    const t = unix(atMinutes(days[d.idx], snap(d.min)));
    const step = cal.scale * 60;
    if (d.edge === "end") return { ...o, end: Math.max(t, o.start + step) };
    return { ...o, start: Math.min(t, o.end - step) };
  }
  const preview = $derived(drag ? previewOf(drag) : null);
  const ghostSegs = $derived(preview && drag?.kind !== "allday" ? days.map((d) => daySegments([preview], d, minMinutes)) : null);
  const ghostBar = $derived(preview && drag?.kind === "allday" ? allDayBars([preview], days).bars[0] ?? null : null);

  function begin(e: PointerEvent, d: Drag) {
    drag = d;
    last = { clientX: e.clientX, clientY: e.clientY };
    hideTip();
    window.addEventListener("pointermove", onMove);
    window.addEventListener("pointerup", onUp);
    window.addEventListener("pointercancel", onUp);
  }

  function onGridDown(e: PointerEvent) {
    if (e.button !== 0 || !colsEl) return;
    rootEl?.focus({ preventScroll: true });
    e.preventDefault();
    const t = e.target as HTMLElement;
    const evEl = t.closest<HTMLElement>("[data-key]");
    const { idx, min } = pt(e);
    const base = { idx0: idx, min0: min, idx, min, x0: e.clientX, y0: e.clientY, moved: false };
    if (evEl) {
      const o = byKey.get(evEl.dataset.key!);
      if (!o) return;
      cal.select(o);
      const edge = t.closest<HTMLElement>("[data-handle]")?.dataset.handle as "start" | "end" | undefined;
      begin(e, { ...base, kind: edge ? "resize" : "move", edge: edge ?? "end", occ: o, key: occKey(o) });
    } else {
      const s = floorSnap(min);
      cal.select(null);
      cal.anchor = days[idx];
      cal.slot = { day: days[idx], start: s, end: s + cal.scale };
      begin(e, { ...base, kind: "create", edge: "end", occ: null, key: "", min0: s });
    }
  }

  function onStripDown(e: PointerEvent) {
    if (e.button !== 0 || !stripEl) return;
    rootEl?.focus({ preventScroll: true });
    const evEl = (e.target as HTMLElement).closest<HTMLElement>("[data-key]");
    const { idx } = pt(e, stripEl);
    if (!evEl) {
      cal.select(null);
      cal.slot = null;
      cal.anchor = days[idx];
      return;
    }
    e.preventDefault();
    const o = byKey.get(evEl.dataset.key!);
    if (!o) return;
    cal.select(o);
    begin(e, { kind: "allday", edge: "end", occ: o, key: occKey(o), idx0: idx, min0: 0, idx, min: 0, x0: e.clientX, y0: e.clientY, moved: false });
  }

  function onMove(e: PointerEvent) {
    const d = drag;
    if (!d) return;
    last = { clientX: e.clientX, clientY: e.clientY };
    if (!d.moved && Math.hypot(e.clientX - d.x0, e.clientY - d.y0) < 4) return;
    if (!d.moved && d.occ && cal.isReadOnly(d.occ.collectionId)) {
      cal.readOnlyNotice(d.occ.collectionId, "moved");
      end();
      return;
    }
    if (d.occ && isMeeting(d.occ)) {
      blocked = { x: e.clientX, y: e.clientY };
      return;
    }
    d.moved = true;
    track();
    edgeScroll(e);
  }

  function track() {
    const d = drag;
    if (!d) return;
    const p = pt(last, d.kind === "allday" ? stripEl : colsEl);
    d.idx = p.idx;
    d.min = p.min;
    if (d.kind === "create") {
      const cur = floorSnap(p.min);
      cal.slot = { day: days[d.idx0], start: Math.min(d.min0, cur), end: Math.max(d.min0, cur) + cal.scale };
    }
  }

  function end() {
    window.removeEventListener("pointermove", onMove);
    window.removeEventListener("pointerup", onUp);
    window.removeEventListener("pointercancel", onUp);
    vel = 0;
    drag = null;
    blocked = null;
  }

  function onUp(e: PointerEvent) {
    const d = drag;
    const p = d ? previewOf(d) : null;
    end();
    if (!d || !d.moved || e.type === "pointercancel") return;
    if (d.kind === "create") {
      const s = cal.slot;
      if (s && s.end - s.start > cal.scale) cal.newEvent(atMinutes(s.day, s.start), atMinutes(s.day, s.end), false);
      return;
    }
    if (d.occ && p) void cal.reschedule(d.occ, p.start, p.end);
  }

  // Scroll while dragging near the top or bottom edge.
  let vel = 0;
  let raf = 0;
  function edgeScroll(e: PointerEvent) {
    if (!scroller || drag?.kind === "allday") return;
    const r = scroller.getBoundingClientRect();
    vel = e.clientY < r.top + 30 ? -12 : e.clientY > r.bottom - 30 ? 12 : 0;
    if (vel && !raf) raf = requestAnimationFrame(step);
  }
  function step() {
    raf = 0;
    if (!drag || !vel || !scroller) return;
    scroller.scrollTop += vel;
    track();
    raf = requestAnimationFrame(step);
  }

  function onGridDbl(e: MouseEvent) {
    const evEl = (e.target as HTMLElement).closest<HTMLElement>("[data-key]");
    if (evEl) {
      const o = byKey.get(evEl.dataset.key!);
      if (o) void cal.open(o);
      return;
    }
    const { idx, min } = pt(e);
    const s = floorSnap(min);
    cal.newEvent(atMinutes(days[idx], s), atMinutes(days[idx], s + Math.max(30, cal.scale)), false);
  }

  function onStripDbl(e: MouseEvent) {
    const evEl = (e.target as HTMLElement).closest<HTMLElement>("[data-key]");
    if (evEl) {
      const o = byKey.get(evEl.dataset.key!);
      if (o) void cal.open(o);
      return;
    }
    const { idx } = pt(e, stripEl);
    cal.newEvent(days[idx], addDays(days[idx], 1), true);
  }

  function onContext(e: MouseEvent, inStrip: boolean) {
    e.preventDefault();
    const evEl = (e.target as HTMLElement).closest<HTMLElement>("[data-key]");
    const o = evEl ? byKey.get(evEl.dataset.key!) : null;
    if (o) {
      cal.select(o);
      const ro = cal.isReadOnly(o.collectionId);
      app.openMenu(e.clientX, e.clientY, [
        { label: "Open", icon: "calendar", shortcut: "Enter", action: () => cal.open(o) },
        { separator: true },
        { label: "Delete", icon: "delete", shortcut: "Delete", disabled: ro, action: () => cal.deleteOcc(o) },
      ]);
      return;
    }
    const { idx, min } = pt(e, inStrip ? stripEl : colsEl);
    const day = days[idx];
    const s = floorSnap(min);
    app.openMenu(e.clientX, e.clientY, [
      {
        label: "New Appointment",
        icon: "calendar",
        shortcut: "Ctrl+N",
        action: () =>
          inStrip
            ? cal.newEvent(atMinutes(day, cal.workStart), atMinutes(day, cal.workStart + 30), false)
            : cal.newEvent(atMinutes(day, s), atMinutes(day, s + Math.max(30, cal.scale)), false),
      },
      { label: "New All Day Event", icon: "today", action: () => cal.newEvent(day, addDays(day, 1), true) },
      { separator: true },
      { label: "Go to This Day", icon: "day", action: () => cal.goTo(day, "day") },
    ]);
  }

  // ---- Tooltip -----------------------------------------------------------------------

  let tip = $state<{ occ: EventOccurrence; x: number; y: number } | null>(null);
  let tipTimer: ReturnType<typeof setTimeout> | null = null;
  function hoverIn(e: PointerEvent, o: EventOccurrence) {
    if (drag || e.pointerType === "touch") return;
    if (tipTimer) clearTimeout(tipTimer);
    const x = e.clientX;
    const y = e.clientY;
    tipTimer = setTimeout(() => (tip = { occ: o, x, y }), 550);
  }
  function hideTip() {
    if (tipTimer) clearTimeout(tipTimer);
    tipTimer = null;
    tip = null;
  }

  // ---- Scrolling and sizing ----------------------------------------------------------

  // Start of working hours, on first show and whenever the view or scale changes.
  $effect(() => {
    void cal.scrollTick;
    void cal.view;
    const y = cal.workStart * ppm;
    void tick().then(() => {
      if (scroller) scroller.scrollTop = Math.max(0, y - 8);
    });
  });

  let sbw = $state(0);
  $effect(() => {
    if (!scroller) return;
    const el = scroller;
    const ro = new ResizeObserver(() => (sbw = el.offsetWidth - el.clientWidth));
    ro.observe(el);
    return () => ro.disconnect();
  });

  const nowMin = $derived(minutesOf(cal.now));
  const today = $derived(startOfDay(cal.now));
  const zone = $derived(tzAbbrev(days[0] ?? new Date()));

  function evClass(o: EventOccurrence) {
    const c = [o.showAs === "free" ? "free" : o.showAs === "tentative" ? "tentative" : o.showAs === "oof" ? "oof" : ""];
    if (o.myStatus === "needsAction") c.push("needs");
    else if (o.myStatus === "declined") c.push("declined");
    else if (o.myStatus === "tentative") c.push("tentative");
    return c.join(" ");
  }
  const timeText = (o: EventOccurrence) =>
    `${fmtMinutes(minutesOf(new Date(o.start * 1000)))} – ${fmtMinutes(minutesOf(new Date(o.end * 1000)))}`;
</script>

<div class="tg" bind:this={rootEl} tabindex="-1" data-calview role="application" aria-label="Calendar" style="--n:{n}">
  <div class="head" style="padding-right:{sbw}px">
    <div class="corner"><span class="tz" title="Times are in {zone}">{zone}</span></div>
    {#each days as d, i (i)}
      <button
        class="dh"
        class:today={sameDay(d, today)}
        class:sel={sameDay(d, cal.anchor) && n > 1}
        title="Go to {d.toLocaleDateString('en-GB', { weekday: 'long', day: 'numeric', month: 'long' })}"
        onclick={() => cal.goTo(d, "day")}
      >
        <span class="dn">{d.getDate()}</span>
        <span class="dw">{d.toLocaleDateString("en-GB", { weekday: n > 5 ? "short" : "long" })}</span>
      </button>
    {/each}

    <div class="corner adl"></div>
    <div
      class="strip"
      bind:this={stripEl}
      style="height:{stripH}px"
      role="presentation"
      onpointerdown={onStripDown}
      ondblclick={onStripDbl}
      oncontextmenu={(e) => onContext(e, true)}
    >
      {#each days as d, i (i)}
        <div class="sc" class:today={sameDay(d, today)} style="left:{(i / n) * 100}%; width:{100 / n}%"></div>
      {/each}
      {#each strip.bars as b (b.key)}
        {@const o = b.occ}
        <div
          class="ce bar {evClass(o)}"
          class:sel={cal.selectedKey === b.key}
          class:lifted={drag?.moved && drag.key === b.key}
          class:fb={b.fromBefore}
          class:ta={b.toAfter}
          data-key={b.key}
          style="--c:{cal.colorOf(o)}; left:calc({(b.first / n) * 100}% + 3px); width:calc({((b.last - b.first + 1) / n) * 100}% - 6px); top:{b.lane * LANE + 3}px"
          role="button"
          tabindex="-1"
          aria-label={o.title}
          onpointerenter={(e) => hoverIn(e, o)}
          onpointerleave={hideTip}
        >
          {#if b.fromBefore}<Icon name="chevronLeft" size={11} />{/if}
          <span class="ce-t">{o.title || "(No title)"}</span>
          {#if o.location}<span class="ce-l">{o.location}</span>{/if}
          <span class="grow"></span>
          {#if o.isRecurring}<span class="ce-icons"><Icon name="sync" size={11} /></span>{/if}
          {#if b.toAfter}<Icon name="chevronRight" size={11} />{/if}
        </div>
      {/each}
      {#if ghostBar}
        <div
          class="ce bar ghost {evClass(ghostBar.occ)}"
          style="--c:{cal.colorOf(ghostBar.occ)}; left:calc({(ghostBar.first / n) * 100}% + 3px); width:calc({((ghostBar.last - ghostBar.first + 1) / n) * 100}% - 6px); top:{(drag?.occ ? (strip.bars.find((x) => x.key === drag?.key)?.lane ?? 0) : 0) * LANE + 3}px"
        >
          <span class="ce-t">{ghostBar.occ.title || "(No title)"}</span>
        </div>
      {/if}
    </div>
  </div>

  <div class="scroller" bind:this={scroller} onscroll={hideTip}>
    <div class="canvas" style="height:{height}px">
      <div class="times" aria-hidden="true">
        {#each Array.from({ length: 24 }, (_, h) => h) as h}
          <div class="tl" class:work={h * 60 >= cal.workStart && h * 60 < cal.workEnd} style="top:{h * 60 * ppm}px">
            {#if h > 0}{String(h).padStart(2, "0")}:00{/if}
          </div>
        {/each}
      </div>
      <div
        class="cols"
        bind:this={colsEl}
        role="presentation"
        onpointerdown={onGridDown}
        ondblclick={onGridDbl}
        oncontextmenu={(e) => onContext(e, false)}
      >
        <div class="lines" aria-hidden="true">
          {#each slots as m (m)}
            {#if m > 0}<div class="ln" class:hour={m % 60 === 0} style="top:{m * ppm}px"></div>{/if}
          {/each}
        </div>
        {#each days as d, i (i)}
          {@const weekend = isWeekend(d)}
          {@const isToday = sameDay(d, today)}
          <div class="col" class:weekend class:today={isToday}>
            {#if !weekend}
              <div class="work" style="top:{cal.workStart * ppm}px; height:{(cal.workEnd - cal.workStart) * ppm}px"></div>
            {/if}
            {#if cal.slot && sameDay(cal.slot.day, d)}
              <div class="slotsel" style="top:{cal.slot.start * ppm}px; height:{(cal.slot.end - cal.slot.start) * ppm}px"></div>
            {/if}
            {#each segsByDay[i] as s (s.key)}
              {@const o = s.occ}
              {@const h = Math.max(minMinutes, s.bottom - s.top) * ppm}
              {@const ro = cal.isReadOnly(o.collectionId)}
              {@const fixed = ro || isMeeting(o)}
              <div
                class="ce ev {evClass(o)}"
                class:sel={cal.selectedKey === s.key}
                class:lifted={drag?.moved && drag.key === s.key}
                class:short={h < (mobile.active ? 44 : 36)}
                class:ro={fixed}
                data-key={s.key}
                style="--c:{cal.colorOf(o)}; top:{s.top * ppm + 1}px; height:{h - 2}px; left:calc({s.col} * (100% - 10px) / {s.cols} + 1px); width:calc({s.span} * (100% - 10px) / {s.cols} - 2px)"
                role="button"
                tabindex="-1"
                aria-label="{o.title}, {timeText(o)}"
                onpointerenter={(e) => hoverIn(e, o)}
                onpointerleave={hideTip}
              >
                {#if !fixed && !s.fromBefore}<div class="hd top" data-handle="start"></div>{/if}
                <div class="body">
                  <div class="trow">
                    <span class="ce-t">{o.title || "(No title)"}</span>
                    {#if h < 36 && o.location}<span class="ce-l">{o.location}</span>{/if}
                    {#if o.isRecurring || o.hasAttendees}
                      <span class="ce-icons ic">
                        {#if o.hasAttendees}<Icon name="people" size={12} />{/if}
                        {#if o.isRecurring}<Icon name="sync" size={12} />{/if}
                      </span>
                    {/if}
                  </div>
                  {#if h >= 36 && o.location}<span class="ce-l">{o.location}</span>{/if}
                </div>
                {#if !fixed && !s.toAfter}<div class="hd bottom" data-handle="end"></div>{/if}
              </div>
            {/each}
            {#if ghostSegs}
              {#each ghostSegs[i] as s (s.key)}
                <div
                  class="ce ev ghost {evClass(s.occ)}"
                  style="--c:{cal.colorOf(s.occ)}; top:{s.top * ppm + 1}px; height:{Math.max(minMinutes, s.bottom - s.top) * ppm - 2}px; left:1px; width:calc(100% - 12px)"
                >
                  <div class="body">
                    <span class="ce-t">{s.occ.title || "(No title)"}</span>
                    <span class="ce-l">{timeText(s.occ)}</span>
                  </div>
                </div>
              {/each}
            {/if}
            {#if isToday}
              <div class="now" style="top:{nowMin * ppm}px"></div>
            {/if}
          </div>
        {/each}
      </div>
    </div>
  </div>
</div>

{#if tip && !drag}
  <EventTooltip occ={tip.occ} x={tip.x} y={tip.y} />
{/if}
{#if blocked}
  <NoMoveTip x={blocked.x} y={blocked.y} />
{/if}

<style>
  .tg {
    flex: 1;
    min-height: 0;
    display: flex;
    flex-direction: column;
    outline: none;
  }
  .head {
    flex: none;
    display: grid;
    grid-template-columns: 56px repeat(var(--n), minmax(0, 1fr));
    border-bottom: 1px solid var(--border-strong);
    background: var(--bg);
  }
  .corner {
    display: flex;
    align-items: flex-end;
    justify-content: flex-end;
    padding: 0 8px 4px 0;
  }
  .tz {
    font-size: 10.5px;
    color: var(--fg-4);
    letter-spacing: 0.02em;
  }
  .adl {
    border-top: 1px solid var(--divider);
  }
  .dh {
    display: flex;
    align-items: baseline;
    gap: 7px;
    min-width: 0;
    height: 44px;
    padding: 10px 10px 4px;
    border: 0;
    border-left: 1px solid var(--divider);
    background: none;
    color: var(--fg-2);
    text-align: left;
  }
  .dh:hover {
    background: var(--hover);
  }
  .dh.sel {
    background: var(--accent-tint);
  }
  .dn {
    font-size: 21px;
    font-weight: 300;
    line-height: 1;
    font-variant-numeric: tabular-nums;
  }
  .dw {
    font-size: 12.5px;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .dh.today {
    color: var(--accent-text);
    box-shadow: inset 0 3px 0 var(--accent);
  }
  .dh.today .dn {
    font-weight: 600;
  }

  .strip {
    grid-column: 2 / -1;
    position: relative;
    border-top: 1px solid var(--divider);
  }
  .sc {
    position: absolute;
    top: 0;
    bottom: 0;
    border-left: 1px solid var(--divider);
  }
  .sc.today {
    background: var(--accent-tint);
  }
  .bar {
    position: absolute;
    height: 20px;
    display: flex;
    align-items: center;
    gap: 6px;
    padding-right: 6px;
    font-size: 12px;
    z-index: 1;
  }
  .bar.fb {
    padding-left: 6px;
  }
  .bar .ce-l {
    color: var(--fg-3);
  }
  .grow {
    flex: 1;
  }

  .scroller {
    flex: 1;
    min-height: 0;
    overflow-y: auto;
    overflow-x: hidden;
    position: relative;
  }
  .canvas {
    position: relative;
    display: grid;
    grid-template-columns: 56px minmax(0, 1fr);
  }
  .times {
    position: relative;
  }
  .tl {
    position: absolute;
    right: 8px;
    transform: translateY(-7px);
    font-size: 11px;
    color: var(--fg-4);
    font-variant-numeric: tabular-nums;
  }
  .tl.work {
    color: var(--fg-3);
  }
  .cols {
    position: relative;
    display: grid;
    grid-template-columns: repeat(var(--n), minmax(0, 1fr));
    isolation: isolate;
    background: var(--bg-sunken);
  }
  .lines {
    position: absolute;
    inset: 0;
    z-index: 1;
    pointer-events: none;
  }
  .ln {
    position: absolute;
    left: 0;
    right: 0;
    border-top: 1px dashed var(--divider);
  }
  .ln.hour {
    border-top: 1px solid var(--border);
  }
  :global(:root[data-theme="dark"]) .ln.hour {
    border-top-color: var(--divider);
  }
  :global(:root[data-theme="dark"]) .ln {
    border-top-color: #2a2b30;
  }
  .col {
    position: relative;
    border-left: 1px solid var(--border);
    min-width: 0;
  }
  .work {
    position: absolute;
    left: 0;
    right: 0;
    background: var(--bg);
  }
  .col.today .work {
    background: var(--accent-tint);
  }
  .slotsel {
    position: absolute;
    left: 0;
    right: 0;
    z-index: 1;
    background: color-mix(in srgb, var(--accent) 22%, transparent);
    border-top: 1px solid var(--accent);
    border-bottom: 1px solid var(--accent);
  }

  .ev {
    position: absolute;
    z-index: 2;
    display: flex;
    font-size: 12px;
    line-height: 1.3;
    padding: 2px 4px 2px 9px;
  }
  .ev .body {
    flex: 1;
    min-width: 0;
    display: flex;
    flex-direction: column;
  }
  .trow {
    display: flex;
    align-items: baseline;
    gap: 6px;
    min-width: 0;
  }
  .trow .ce-t {
    flex: 0 1 auto;
    min-width: 0;
  }
  .trow .ce-l {
    flex: 1 1 0;
    min-width: 0;
  }
  .ev.short {
    padding-top: 1px;
    padding-bottom: 0;
  }
  .ev:not(.short) .body > .ce-l {
    font-size: 11.5px;
  }
  .ic {
    margin-left: auto;
    flex: none;
    align-self: center;
  }
  .ev.ro {
    cursor: default;
  }
  .hd {
    position: absolute;
    left: 0;
    right: 0;
    height: 6px;
    z-index: 1;
    cursor: ns-resize;
  }
  .hd.top {
    top: -1px;
  }
  .hd.bottom {
    bottom: -1px;
  }
  .ev.sel .hd::after {
    content: "";
    position: absolute;
    left: 50%;
    width: 16px;
    margin-left: -8px;
    height: 3px;
    border-radius: 2px;
    background: var(--ce-strong);
    opacity: 0.7;
  }
  .ev.sel .hd.top::after {
    top: 2px;
  }
  .ev.sel .hd.bottom::after {
    bottom: 2px;
  }
  .ev.ghost {
    z-index: 6;
  }

  .now {
    position: absolute;
    left: -1px;
    right: 0;
    height: 2px;
    margin-top: -1px;
    background: #d13438;
    z-index: 5;
    pointer-events: none;
  }
  .now::before {
    content: "";
    position: absolute;
    left: -5px;
    top: -4px;
    width: 10px;
    height: 10px;
    border-radius: 50%;
    background: #d13438;
  }

  /* Phone layout (styles/touch.css): text at phone sizes and 48px all-day bars (LANE above). */
  :global(:root.phone) .tz {
    font-size: var(--touch-text-3);
  }
  :global(:root.phone) .dh {
    height: var(--touch-target);
    gap: 8px;
    padding: 12px 12px 6px;
  }
  :global(:root.phone) .dn {
    font-size: 24px;
  }
  :global(:root.phone) .dw {
    font-size: var(--touch-text-2);
  }
  :global(:root.phone) .bar {
    height: var(--touch-target);
    gap: 8px;
    padding-right: 10px;
    font-size: var(--touch-text-2);
  }
  :global(:root.phone) .tl {
    transform: translateY(-9px);
    font-size: 13px;
  }
  :global(:root.phone) .ev {
    font-size: var(--touch-text-2);
    padding: 3px 6px 3px 10px;
  }
  :global(:root.phone) .ev:not(.short) .body > .ce-l {
    font-size: 13px;
  }
</style>
