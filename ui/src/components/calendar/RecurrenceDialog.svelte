<script lang="ts">
  // Outlook's "Appointment Recurrence" dialog: pattern (daily / weekly / monthly / yearly,
  // interval, weekdays) and range (no end, after N occurrences, or by a date). A rule the
  // form can't represent (rawRule) is shown as text, kept unless the user replaces it.
  import type { Repeat, RepeatFreq } from "../../lib/types-dav";
  import Dialog from "../Dialog.svelte";
  import { allDayDate, allDayValue, DAY_CODES, DAY_NAMES, fmtShortDate, fmtTime, parseYmd, ymd } from "./dates";

  let {
    repeat,
    start,
    end,
    allDay,
    onsave,
    onclose,
  }: {
    repeat: Repeat | null;
    start: number;
    end: number;
    allDay: boolean;
    /** null = remove the recurrence. */
    onsave: (r: Repeat | null) => void;
    onclose: () => void;
  } = $props();

  const startDate = $derived(allDay ? allDayDate(start) : new Date(start * 1000));
  const startCode = $derived(DAY_CODES[(startDate.getDay() + 6) % 7]);

  // svelte-ignore state_referenced_locally
  const initial = repeat;
  let raw = $state(initial?.rawRule ?? null);
  let freq = $state<RepeatFreq>(initial?.freq ?? "weekly");
  let interval = $state(initial?.interval || 1);
  // svelte-ignore state_referenced_locally
  let byDay = $state<string[]>(initial?.byDay?.length ? [...initial.byDay] : [startCode]);
  let endKind = $state<"never" | "count" | "until">(initial?.count ? "count" : initial?.until ? "until" : "never");
  let count = $state(initial?.count ?? 10);
  // svelte-ignore state_referenced_locally
  let untilStr = $state(initial?.until ? ymd(allDay ? allDayDate(initial.until) : new Date(initial.until * 1000)) : defaultUntil());

  function defaultUntil() {
    const d = allDay ? allDayDate(start) : new Date(start * 1000);
    return ymd(new Date(d.getFullYear(), d.getMonth() + 3, d.getDate()));
  }

  const durMin = $derived(Math.round((end - start) / 60));
  const durText = $derived.by(() => {
    if (allDay) {
      const days = Math.max(1, Math.round((end - start) / 86400));
      return `${days} day${days > 1 ? "s" : ""}`;
    }
    const h = Math.floor(durMin / 60);
    const m = durMin % 60;
    return [h ? `${h} hour${h > 1 ? "s" : ""}` : "", m ? `${m} minutes` : ""].filter(Boolean).join(" ") || "0 minutes";
  });

  const unit = $derived(freq === "daily" ? "day(s)" : freq === "weekly" ? "week(s)" : freq === "monthly" ? "month(s)" : "year(s)");
  const untilDate = $derived(parseYmd(untilStr));
  const invalid = $derived(
    !raw &&
      (interval < 1 ||
        !Number.isFinite(interval) ||
        (freq === "weekly" && byDay.length === 0) ||
        (endKind === "count" && (!count || count < 1)) ||
        (endKind === "until" && (!untilDate || untilDate < new Date(startDate.getFullYear(), startDate.getMonth(), startDate.getDate())))),
  );

  function toggleDay(code: string) {
    byDay = byDay.includes(code) ? byDay.filter((c) => c !== code) : [...byDay, code].sort((a, b) => DAY_CODES.indexOf(a as never) - DAY_CODES.indexOf(b as never));
  }

  function save() {
    if (raw && initial) return onsave({ ...initial });
    if (invalid) return;
    let until: number | null = null;
    if (endKind === "until" && untilDate) {
      until = allDay
        ? allDayValue(untilDate)
        : Math.floor(new Date(untilDate.getFullYear(), untilDate.getMonth(), untilDate.getDate(), 23, 59, 59).getTime() / 1000);
    }
    onsave({
      freq,
      interval: Math.max(1, Math.floor(interval)),
      byDay: freq === "weekly" ? byDay : [],
      until,
      count: endKind === "count" ? Math.max(1, Math.floor(count)) : null,
      rawRule: null,
    });
  }

  function replace() {
    raw = null;
    freq = "weekly";
    interval = 1;
    byDay = [startCode];
    endKind = "never";
  }
</script>

<Dialog title="Appointment Recurrence" width={540} {onclose}>
  <fieldset>
    <legend>Appointment time</legend>
    <div class="times">
      <span><span class="k">Start:</span> {allDay ? "All day" : fmtTime(start)}</span>
      <span><span class="k">End:</span> {allDay ? "" : fmtTime(end)}</span>
      <span><span class="k">Duration:</span> {durText}</span>
    </div>
  </fieldset>

  {#if raw}
    <fieldset>
      <legend>Recurrence pattern</legend>
      <p class="rawnote">This appointment repeats with a rule OtherLook can't edit. It's kept exactly as it is unless you replace it.</p>
      <code class="raw">RRULE:{raw}</code>
      <div class="rawact"><button class="btn small" onclick={replace}>Replace…</button></div>
    </fieldset>
  {:else}
    <fieldset>
      <legend>Recurrence pattern</legend>
      <div class="pattern">
        <div class="kinds" role="radiogroup" aria-label="Pattern">
          {#each [["daily", "Daily"], ["weekly", "Weekly"], ["monthly", "Monthly"], ["yearly", "Yearly"]] as [v, l]}
            <label class="radio"><input type="radio" name="freq" value={v} bind:group={freq} />{l}</label>
          {/each}
        </div>
        <div class="detail">
          <div class="line">
            <span>{freq === "weekly" ? "Recur every" : "Every"}</span>
            <input class="input num" type="number" min="1" max="99" bind:value={interval} aria-label="Interval" />
            <span>{unit}{freq === "weekly" ? " on:" : ""}</span>
          </div>
          {#if freq === "weekly"}
            <div class="wd">
              {#each DAY_CODES as code, i}
                <label class="check"><input type="checkbox" checked={byDay.includes(code)} onchange={() => toggleDay(code)} />{DAY_NAMES[i]}</label>
              {/each}
            </div>
          {:else if freq === "monthly"}
            <p class="hint">On day {startDate.getDate()} of the month.</p>
          {:else if freq === "yearly"}
            <p class="hint">On {startDate.toLocaleDateString("en-GB", { day: "numeric", month: "long" })}.</p>
          {/if}
        </div>
      </div>
    </fieldset>

    <fieldset>
      <legend>Range of recurrence</legend>
      <div class="range">
        <div class="k start">Start: <span class="v">{fmtShortDate(startDate)}</span></div>
        <div class="ends" role="radiogroup" aria-label="End">
          <label class="radio"><input type="radio" name="end" value="never" bind:group={endKind} />No end date</label>
          <label class="radio">
            <input type="radio" name="end" value="count" bind:group={endKind} />End after:
            <input class="input num" type="number" min="1" max="999" bind:value={count} aria-label="Occurrences" onfocus={() => (endKind = "count")} />
            occurrences
          </label>
          <label class="radio">
            <input type="radio" name="end" value="until" bind:group={endKind} />End by:
            <input class="input date" type="date" bind:value={untilStr} aria-label="End by" onfocus={() => (endKind = "until")} />
          </label>
        </div>
      </div>
    </fieldset>
    {#if invalid}<p class="err">{freq === "weekly" && !byDay.length ? "Pick at least one day of the week." : endKind === "until" ? "The end date is before the start." : "Check the numbers."}</p>{/if}
  {/if}

  {#snippet footer()}
    {#if initial}<button class="btn left" onclick={() => onsave(null)}>Remove Recurrence</button>{/if}
    <span class="grow"></span>
    <button class="btn primary" disabled={invalid} onclick={save}>OK</button>
    <button class="btn" onclick={onclose}>Cancel</button>
  {/snippet}
</Dialog>

<style>
  fieldset {
    margin: 0 0 12px;
    padding: 8px 14px 12px;
    border: 1px solid var(--border);
    border-radius: var(--r-lg);
  }
  legend {
    padding: 0 6px;
    margin-left: -6px;
    font-weight: 600;
    font-size: 12px;
    color: var(--fg-2);
  }
  .times {
    display: flex;
    gap: 22px;
    color: var(--fg-2);
    font-variant-numeric: tabular-nums;
  }
  .k {
    color: var(--fg-3);
  }
  .v {
    color: var(--fg);
    margin-left: 4px;
  }
  .pattern {
    display: flex;
    gap: 16px;
  }
  .kinds {
    display: flex;
    flex-direction: column;
    gap: 6px;
    padding-right: 16px;
    border-right: 1px solid var(--divider);
    min-width: 96px;
  }
  .detail {
    flex: 1;
    min-width: 0;
  }
  .line {
    display: flex;
    align-items: center;
    gap: 8px;
  }
  .radio {
    display: flex;
    align-items: center;
    gap: 8px;
    min-height: 26px;
  }
  .radio input[type="radio"] {
    margin: 0;
    accent-color: var(--accent);
  }
  .num {
    width: 62px;
  }
  .date {
    width: 150px;
  }
  .wd {
    display: grid;
    grid-template-columns: repeat(4, auto);
    gap: 8px 14px;
    margin-top: 10px;
    justify-content: start;
  }
  .hint {
    margin: 10px 0 0;
    color: var(--fg-3);
  }
  .range {
    display: flex;
    gap: 22px;
  }
  .start {
    padding-top: 4px;
    white-space: nowrap;
  }
  .ends {
    display: flex;
    flex-direction: column;
    gap: 4px;
  }
  .rawnote {
    margin: 0 0 8px;
    color: var(--fg-2);
    line-height: 1.5;
  }
  .raw {
    display: block;
    padding: 8px 10px;
    border-radius: var(--r);
    background: var(--bg-sunken);
    font-family: "Cascadia Mono", Consolas, monospace;
    font-size: 12px;
    overflow-wrap: anywhere;
    user-select: text;
  }
  .rawact {
    margin-top: 10px;
  }
  .err {
    margin: 0;
    color: var(--danger);
  }
  .grow {
    flex: 1;
  }
  /* Touch (styles/touch.css): 48px choices. On a phone the parts stack, so nothing runs off
     the side. */
  :global(:root.touch) .radio {
    min-height: var(--touch-target);
    gap: 12px;
  }
  :global(:root.touch) .radio input[type="radio"] {
    width: 20px;
    height: 20px;
  }
  :global(:root.touch) .kinds,
  :global(:root.touch) .ends {
    gap: 0;
  }
  :global(:root.touch) .num {
    width: 76px;
  }
  :global(:root.touch) legend {
    font-size: var(--touch-text-2);
  }
  :global(:root.touch) .wd {
    gap: 0 14px;
  }
  :global(:root.phone) .times {
    flex-wrap: wrap;
    gap: 4px 18px;
  }
  :global(:root.phone) .pattern,
  :global(:root.phone) .range {
    flex-direction: column;
    gap: 8px;
  }
  :global(:root.phone) .kinds {
    flex-direction: row;
    flex-wrap: wrap;
    gap: 0 16px;
    padding: 0 0 8px;
    border-right: 0;
    border-bottom: 1px solid var(--divider);
  }
  :global(:root.phone) .wd {
    grid-template-columns: repeat(2, auto);
  }
  :global(:root.phone) .ends .radio {
    flex-wrap: wrap;
  }
</style>
