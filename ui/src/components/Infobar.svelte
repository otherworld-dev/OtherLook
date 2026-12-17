<script lang="ts">
  import { app } from "../lib/stores.svelte";
  import Icon from "./Icon.svelte";
</script>

{#if app.notices.length}
  <div class="bars" role="status" aria-live="polite">
    {#each app.notices as n (n.id)}
      <div class="bar {n.kind}">
        <Icon name={n.kind === "info" ? "info" : "warning"} size={16} />
        <span class="text">{n.text}</span>
        {#if n.action}
          {@const action = n.action}
          <button class="act" onclick={() => { app.dismiss(n.id); action.run(); }}>{action.label}</button>
        {/if}
        {#if n.secondary}
          {@const secondary = n.secondary}
          <button class="act secondary" onclick={() => { app.dismiss(n.id); secondary.run(); }}>{secondary.label}</button>
        {/if}
        <button class="x" title="Dismiss" onclick={() => { app.dismiss(n.id); n.onClose?.(); }}><Icon name="close" size={14} /></button>
      </div>
    {/each}
  </div>
{/if}

<style>
  .bars {
    flex: none;
    display: flex;
    flex-direction: column;
  }
  .bar {
    display: flex;
    align-items: center;
    gap: 10px;
    min-height: 32px;
    padding: 4px 6px 4px 14px;
    border-bottom: 1px solid var(--info-border);
    background: var(--info-bg);
    color: var(--info-fg);
    animation: drop 0.14s ease-out;
  }
  .bar.info {
    background: var(--accent-soft);
    border-bottom-color: var(--border);
    color: var(--fg);
    --icon-accent: var(--accent-text);
  }
  .bar.info :global(.icon) {
    color: var(--accent-text);
  }
  @keyframes drop {
    from {
      opacity: 0;
      transform: translateY(-4px);
    }
  }
  .text {
    flex: 1;
    user-select: text;
  }
  .act {
    height: 24px;
    padding: 0 12px;
    border: 1px solid var(--border);
    border-radius: var(--r);
    background: var(--bg);
    color: var(--fg);
    font-weight: 600;
  }
  .act:hover {
    background: var(--hover);
  }
  .act.secondary {
    font-weight: normal;
  }
  .x {
    width: 26px;
    height: 26px;
    border: 0;
    border-radius: var(--r);
    background: none;
    color: inherit;
    display: flex;
    align-items: center;
    justify-content: center;
  }
  .x:hover {
    background: rgba(0, 0, 0, 0.07);
  }

  /* Phone layout (styles/touch.css): the text and close button on one line, the actions under
     it on the right. Each action's transparent border makes it a 48px target round a 40px
     button. */
  :global(:root.phone) .bar {
    flex-wrap: wrap;
    gap: 0 10px;
    min-height: var(--touch-target);
    padding: 0 4px 0 16px;
    font-size: var(--touch-text-2);
  }
  :global(:root.phone) .text {
    flex: 1 1 calc(100% - 90px);
    padding: 12px 0;
  }
  :global(:root.phone) .x {
    width: var(--touch-target);
    height: var(--touch-target);
    align-self: flex-start;
  }
  :global(:root.phone) .act {
    order: 1;
    height: var(--touch-target);
    margin: -4px 0 2px;
    padding: 0 18px;
    border: 4px solid transparent;
    background-clip: padding-box;
    box-shadow: inset 0 0 0 1px var(--border);
    border-radius: calc(var(--r) + 4px);
    font-size: 15px;
  }
  :global(:root.phone) .act:first-of-type {
    margin-left: auto;
  }
</style>
