<script lang="ts">
  // Outlook's recurring-item question ("Open this occurrence / Open the series", and the same
  // for delete and drag), as a small modal with radio choices.
  import Dialog from "../Dialog.svelte";
  import type { PromptState } from "./cal.svelte";

  let { prompt }: { prompt: PromptState } = $props();

  // svelte-ignore state_referenced_locally
  let value = $state(prompt.value);
  const name = `occ-${Math.random().toString(36).slice(2)}`;
  const hint = $derived(prompt.options.find((o) => o.value === value)?.hint ?? null);
</script>

<Dialog title={prompt.title} width={430} onclose={() => prompt.resolve(null)}>
  <p>{prompt.message}</p>
  <div
    class="opts"
    role="radiogroup"
    tabindex="-1"
    aria-label={prompt.title}
    onkeydown={(e) => {
      if (e.key === "Enter") {
        e.preventDefault();
        prompt.resolve(value);
      }
    }}
  >
    {#each prompt.options as o (o.value)}
      <label class="opt" class:on={value === o.value}>
        <input type="radio" {name} value={o.value} bind:group={value} data-autofocus={value === o.value ? "" : undefined} />
        <span>{o.label}</span>
      </label>
    {/each}
  </div>
  {#if hint}<p class="hint" role="note">{hint}</p>{/if}
  {#snippet footer()}
    <button class="btn primary" onclick={() => prompt.resolve(value)}>{prompt.okLabel}</button>
    <button class="btn" onclick={() => prompt.resolve(null)}>Cancel</button>
  {/snippet}
</Dialog>

<style>
  p {
    margin: 0 0 12px;
    line-height: 1.5;
    color: var(--fg-2);
  }
  .opts {
    display: flex;
    flex-direction: column;
    gap: 2px;
  }
  .opt {
    display: flex;
    align-items: center;
    gap: 10px;
    height: 32px;
    padding: 0 10px;
    border-radius: var(--r);
  }
  .opt:hover {
    background: var(--hover);
  }
  .opt.on {
    background: var(--accent-soft);
  }
  .hint {
    margin: 10px 2px 0;
    padding: 7px 10px;
    border-radius: var(--r);
    background: var(--info-bg);
    color: var(--info-fg);
    border: 1px solid var(--info-border);
    font-size: 12.5px;
  }
  .opt input {
    margin: 0;
    width: 16px;
    height: 16px;
    accent-color: var(--accent);
  }
</style>
