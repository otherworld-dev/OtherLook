<script lang="ts">
  import { app, type SearchScope } from "../lib/stores.svelte";
  import Icon from "./Icon.svelte";
  import { isAndroid, mobile } from "../lib/mobile.svelte";

  let input = $state<HTMLInputElement | null>(null);

  const SCOPES: [SearchScope, string][] = [
    ["folder", "Current Folder"],
    ["mailbox", "Current Mailbox"],
    ["all", "All Mailboxes"],
  ];
  // No keyboard shortcut to mention on a phone.
  const hint = $derived(isAndroid || mobile.active ? "" : " (Ctrl+E)");
  const scopeLabel = $derived(SCOPES.find(([s]) => s === app.searchScope)?.[1] ?? "Current Mailbox");

  $effect(() => {
    if (app.searchFocusTick && input) {
      input.focus();
      input.select();
    }
  });

  function onKey(e: KeyboardEvent) {
    if (e.key === "Escape") {
      e.preventDefault();
      app.clearSearch();
      input?.blur();
    } else if (e.key === "Enter") {
      e.preventDefault();
      void app.runSearch();
    } else if (e.key === "ArrowDown") {
      e.preventDefault();
      input?.blur();
      app.step(0);
    }
  }

  function scopeMenu(e: MouseEvent) {
    app.openMenuAt(
      e.currentTarget as Element,
      SCOPES.map(([s, label]) => ({
        label,
        checked: app.searchScope === s,
        disabled: s === "folder" && typeof app.folderSel !== "number",
        action: () => app.setSearchScope(s),
      })),
      170,
    );
  }
</script>

<div class="search" class:active={!!app.searchText}>
  <Icon name="search" size={15} />
  <input
    bind:this={input}
    value={app.searchText}
    oninput={(e) => app.setSearch(e.currentTarget.value)}
    onkeydown={onKey}
    placeholder="Search {scopeLabel}{hint}"
    aria-label="Search mail"
    spellcheck="false"
  />
  {#if app.searching}
    <span class="spinner"></span>
  {/if}
  {#if app.searchText}
    <button class="clear" title="Close search (Esc)" onclick={() => app.clearSearch()}>
      <Icon name="close" size={13} />
    </button>
  {/if}
  <button class="scope" onclick={scopeMenu} title="Where to search">
    {scopeLabel}
    <Icon name="chevronDown" size={11} />
  </button>
</div>

<style>
  .search {
    display: flex;
    align-items: center;
    gap: 8px;
    height: 32px;
    margin: 8px 10px 4px;
    padding: 0 3px 0 10px;
    border: 1px solid var(--input-border);
    border-radius: var(--r);
    background: var(--bg-input);
    color: var(--fg-3);
  }
  .search:focus-within {
    border-color: var(--accent);
    box-shadow: inset 0 -1px 0 var(--accent);
  }
  .search.active {
    border-color: var(--accent);
  }
  input {
    flex: 1;
    min-width: 0;
    border: 0;
    outline: none;
    background: none;
    color: var(--fg);
    font-size: 13px;
  }
  input::placeholder {
    color: var(--fg-4);
  }
  .spinner {
    width: 12px;
    height: 12px;
    color: var(--accent-text);
  }
  .clear {
    width: 22px;
    height: 22px;
    border: 0;
    border-radius: var(--r-sm);
    background: none;
    color: var(--fg-3);
    display: flex;
    align-items: center;
    justify-content: center;
  }
  .clear:hover {
    background: var(--hover);
  }
  .scope {
    display: flex;
    align-items: center;
    gap: 4px;
    height: 24px;
    padding: 0 6px 0 8px;
    border: 0;
    border-left: 1px solid var(--divider);
    border-radius: 0 3px 3px 0;
    background: none;
    color: var(--fg-3);
    font-size: 12px;
    white-space: nowrap;
  }
  .scope:hover {
    background: var(--hover);
    color: var(--fg);
  }

  /* Phone layout (styles/touch.css): a full-height search bar with 16px text. */
  :global(:root.phone) .search {
    height: calc(var(--touch-target) + 2px);
    margin: 8px 12px 4px;
    padding: 0 0 0 14px;
    gap: 10px;
    border-radius: 24px;
  }
  :global(:root.phone) .search > :global(.icon) {
    width: 20px;
    height: 20px;
  }
  :global(:root.phone) input {
    align-self: stretch;
    font-size: var(--touch-text);
  }
  :global(:root.phone) .clear {
    width: var(--touch-target);
    height: var(--touch-target);
    border-radius: 24px;
  }
  :global(:root.phone) .scope {
    height: var(--touch-target);
    padding: 0 14px 0 12px;
    border-radius: 0 24px 24px 0;
    font-size: var(--touch-text-2);
  }
</style>
