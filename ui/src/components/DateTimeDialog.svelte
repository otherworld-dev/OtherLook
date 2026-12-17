<script lang="ts">
  // "Choose a date and time" for Snooze and Send Later: a date, a time, and the quick picks
  // again as one-click shortcuts.
  import { fromInputs, pickHint, toInputs, whenLong, type QuickPick } from "../lib/schedule";
  import Dialog from "./Dialog.svelte";
  import Icon from "./Icon.svelte";

  let {
    title,
    intro,
    confirmLabel,
    initial,
    picks = [],
    onpick,
    onclose,
  }: {
    title: string;
    intro: string;
    confirmLabel: string;
    /** Unix seconds to start from. */
    initial: number;
    picks?: QuickPick[];
    onpick: (at: number) => void;
    onclose: () => void;
  } = $props();

  // svelte-ignore state_referenced_locally
  const start = toInputs(initial);
  let date = $state(start.date);
  let time = $state(start.time);

  const chosen = $derived(fromInputs(date, time));
  const past = $derived(chosen != null && chosen <= Date.now() / 1000);
  const problem = $derived(chosen == null ? "Enter a date and a time." : past ? "Choose a time in the future." : "");

  function go() {
    if (chosen != null && !past) onpick(chosen);
  }
</script>

<Dialog {title} width={400} {onclose}>
  <p class="intro">{intro}</p>
  {#if picks.length}
    <div class="picks">
      {#each picks as p (p.key)}
        <button class="pick" onclick={() => onpick(p.at)}>
          <Icon name="clock" size={14} />
          <span class="pl">{p.label}</span>
          <span class="ph">{pickHint(p.at)}</span>
        </button>
      {/each}
    </div>
  {/if}
  <div class="row">
    <label>
      <span>Date</span>
      <input type="date" bind:value={date} />
    </label>
    <label>
      <span>Time</span>
      <input type="time" bind:value={time} step="300" onkeydown={(e) => e.key === "Enter" && go()} />
    </label>
  </div>
  <p class="when" class:bad={!!problem}>{problem || whenLong(chosen!)}</p>
  {#snippet footer()}
    <button class="btn" onclick={onclose}>Cancel</button>
    <button class="btn primary" disabled={!!problem} onclick={go}>{confirmLabel}</button>
  {/snippet}
</Dialog>

<style>
  .intro {
    margin: 0 0 12px;
    color: var(--fg-2);
    line-height: 1.5;
  }
  .picks {
    display: grid;
    grid-template-columns: 1fr 1fr;
    gap: 6px;
    margin-bottom: 14px;
  }
  .pick {
    display: flex;
    align-items: center;
    gap: 8px;
    height: 32px;
    padding: 0 10px;
    border: 1px solid var(--border);
    border-radius: var(--r);
    background: var(--bg);
    color: var(--fg);
    text-align: left;
  }
  .pick:hover {
    background: var(--hover);
    border-color: var(--border-strong, var(--border));
  }
  .pick :global(.icon) {
    color: var(--accent-text);
  }
  .pl {
    flex: 1;
  }
  .ph {
    color: var(--fg-3);
    font-size: 12px;
    font-variant-numeric: tabular-nums;
  }
  .row {
    display: flex;
    gap: 12px;
  }
  label {
    flex: 1;
    display: flex;
    flex-direction: column;
    gap: 4px;
    color: var(--fg-2);
    font-size: 12px;
  }
  input {
    height: 30px;
    padding: 0 8px;
    border: 1px solid var(--border);
    border-radius: var(--r-sm);
    background: var(--bg);
    color: var(--fg);
    font: inherit;
    color-scheme: light dark;
  }
  input:focus {
    outline: none;
    border-color: var(--accent);
    box-shadow: 0 0 0 1px var(--accent);
  }
  .when {
    margin: 12px 0 0;
    color: var(--fg-2);
    font-variant-numeric: tabular-nums;
  }
  .when.bad {
    color: var(--danger, #c4314b);
  }
  /* Touch (styles/touch.css): 48px choices and fields, 16px text in the fields. */
  :global(:root.touch) .picks {
    gap: 8px;
  }
  :global(:root.touch) .pick {
    height: var(--touch-target);
    gap: 10px;
    padding: 0 12px;
  }
  :global(:root.touch) .ph,
  :global(:root.touch) label {
    font-size: var(--touch-text-2);
  }
  :global(:root.touch) label {
    gap: 6px;
  }
  :global(:root.touch) input {
    height: var(--touch-target);
    padding: 0 12px;
    font-size: var(--touch-text);
  }
  :global(:root.phone) .picks {
    grid-template-columns: minmax(0, 1fr);
  }
</style>
