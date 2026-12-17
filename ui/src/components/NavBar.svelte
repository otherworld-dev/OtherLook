<script lang="ts">
  import { app, type Section } from "../lib/stores.svelte";
  import Icon from "./Icon.svelte";

  let { vertical = false }: { vertical?: boolean } = $props();

  const items: [Section, string, string, string][] = [
    ["mail", "mail", "Mail", "Ctrl+1"],
    ["calendar", "calendar", "Calendar", "Ctrl+2"],
    ["people", "people", "People", "Ctrl+3"],
    ["tasks", "tasks", "Tasks", "Ctrl+4"],
  ];
</script>

<div class="nav" class:vertical role="tablist" aria-label="Sections">
  {#each items as [id, icon, label, key]}
    <button
      class:on={app.section === id}
      role="tab"
      aria-selected={app.section === id}
      title="{label} ({key})"
      onclick={() => (app.section = id)}
    >
      <Icon name={icon} size={20} />
    </button>
  {/each}
</div>

<style>
  .nav {
    flex: none;
    display: flex;
    align-items: center;
    gap: 2px;
    height: 44px;
    padding: 0 8px;
    border-top: 1px solid var(--border);
  }
  .nav.vertical {
    flex-direction: column;
    height: auto;
    padding: 6px 0;
  }
  button {
    position: relative;
    width: 40px;
    height: 34px;
    border: 0;
    border-radius: var(--r);
    background: none;
    color: var(--fg-3);
    display: flex;
    align-items: center;
    justify-content: center;
    --icon-accent: currentColor;
  }
  button:hover {
    background: var(--hover);
    color: var(--fg);
  }
  button.on {
    color: var(--accent-text);
    --icon-accent: var(--accent-text);
  }
  button.on::after {
    content: "";
    position: absolute;
    left: 10px;
    right: 10px;
    bottom: 1px;
    height: 2px;
    border-radius: 2px;
    background: var(--accent);
  }
  .vertical button.on::after {
    left: 1px;
    right: auto;
    top: 8px;
    bottom: 8px;
    width: 2px;
    height: auto;
  }
</style>
