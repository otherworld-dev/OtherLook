<script lang="ts">
  // The reminders the event window's Reminder box can't show (d1031): ones at a set time,
  // which can be added, changed and removed, and e-mail reminders, which Nextcloud sends
  // (OtherLook only shows them and lets them be removed).
  import Icon from "../Icon.svelte";
  import type { Reminder } from "../../lib/types-dav";

  let { value = $bindable(), disabled = false }: { value: Reminder[]; disabled?: boolean } = $props();

  const pad = (n: number) => String(n).padStart(2, "0");
  /** Unix seconds as a datetime-local value (local time). */
  function local(t: number) {
    const d = new Date(t * 1000);
    return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}T${pad(d.getHours())}:${pad(d.getMinutes())}`;
  }
  function parseLocal(s: string): number | null {
    const m = /^(\d{4})-(\d{2})-(\d{2})T(\d{2}):(\d{2})$/.exec(s);
    if (!m) return null;
    return new Date(+m[1], +m[2] - 1, +m[3], +m[4], +m[5]).getTime() / 1000;
  }
  function before(min: number) {
    if (min === 0) return "at the start";
    const after = min < 0;
    const m = Math.abs(min);
    const n = m % 10080 === 0 ? [m / 10080, "week"] : m % 1440 === 0 ? [m / 1440, "day"] : m % 60 === 0 ? [m / 60, "hour"] : [m, "minute"];
    return `${n[0]} ${n[1]}${n[0] === 1 ? "" : "s"} ${after ? "after the start" : "before"}`;
  }
  function when(t: number) {
    return new Date(t * 1000).toLocaleString("en-GB", { weekday: "short", day: "numeric", month: "short", year: "numeric", hour: "2-digit", minute: "2-digit" });
  }

  function setAt(i: number, s: string) {
    const t = parseLocal(s);
    if (t == null) return;
    value = value.map((r, k) => (k === i ? { ...r, at: t } : r));
  }
  function remove(i: number) {
    value = value.filter((_, k) => k !== i);
  }
</script>

{#each value as r, i (i)}
  <div class="xr" class:email={r.kind === "email"}>
    {#if r.kind === "email"}
      <Icon name="mail" size={14} />
      <span>
        E-mail reminder {r.at != null ? `at ${when(r.at)}` : before(r.minutesBefore ?? 0)}.
        <span class="muted">Your Nextcloud sends it; OtherLook only shows it.</span>
      </span>
    {:else}
      <svg class="bell" viewBox="0 0 16 16" aria-hidden="true"><path d="M4 11.5V7.2a4 4 0 0 1 8 0v4.3l1.2 1.2H2.8zM6.6 14a1.5 1.5 0 0 0 2.8 0" /></svg>
      <label>
        Reminder at
        <input class="input sm" type="datetime-local" value={r.at != null ? local(r.at) : ""} {disabled} onchange={(e) => setAt(i, e.currentTarget.value)} aria-label="Reminder time" />
      </label>
    {/if}
    {#if !disabled}
      <button class="x" type="button" title="Remove this reminder" aria-label="Remove this reminder" onclick={() => remove(i)}><Icon name="close" size={12} /></button>
    {/if}
  </div>
{/each}

<style>
  .xr {
    flex: none;
    display: flex;
    align-items: center;
    gap: 8px;
    min-height: 30px;
    padding: 3px 16px;
    background: var(--accent-tint);
    border-bottom: 1px solid var(--divider);
    color: var(--fg-2);
    font-size: 12.5px;
  }
  .xr :global(.icon),
  .bell {
    color: var(--accent-text);
    flex: none;
  }
  .bell {
    width: 14px;
    height: 14px;
    fill: none;
    stroke: currentColor;
    stroke-width: 1.3;
  }
  label {
    display: flex;
    align-items: center;
    gap: 8px;
  }
  .input.sm {
    height: 24px;
    padding: 0 6px;
    font-size: 12.5px;
  }
  .muted {
    color: var(--fg-4);
    margin-left: 4px;
  }
  .x {
    margin-left: auto;
    display: grid;
    place-items: center;
    width: 22px;
    height: 22px;
    border: 0;
    border-radius: var(--r-sm);
    background: none;
    color: var(--fg-3);
  }
  .x:hover {
    background: var(--hover);
    color: var(--fg);
  }
</style>
