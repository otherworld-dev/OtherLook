<script lang="ts">
  import { app, folderIcon, folderName } from "../lib/stores.svelte";
  import type { Folder } from "../lib/types";
  import Dialog from "./Dialog.svelte";
  import Icon from "./Icon.svelte";

  let { ids }: { ids: number[] } = $props();

  let filter = $state("");
  let picked = $state<number | null>(null);

  const ORDER: Record<string, number> = { inbox: 0, drafts: 1, sent: 2, trash: 3, archive: 4 };
  const rank = (f: Folder) => (f.role === "junk" ? 90 : f.role ? ORDER[f.role] : 50);
  const depth = (f: Folder) => (f.delimiter ? f.path.split(f.delimiter).length - 1 : 0);

  // Every account's folders, the selected messages' own account(s) first.
  const accountIds = $derived(new Set(app.shown.filter((m) => ids.includes(m.id)).map((m) => m.accountId)));

  const groups = $derived(
    [...app.accounts]
      .sort((x, y) => Number(accountIds.has(y.id)) - Number(accountIds.has(x.id)))
      .map((a) => {
        const list = app.folders.filter((f) => f.accountId === a.id);
        const sorted = [...list].sort((x, y) => {
          const px = x.path.split(x.delimiter ?? "/");
          const py = y.path.split(y.delimiter ?? "/");
          const rx = rank(list.find((f) => f.path === px[0]) ?? x);
          const ry = rank(list.find((f) => f.path === py[0]) ?? y);
          return rx - ry || x.path.localeCompare(y.path);
        });
        const q = filter.trim().toLowerCase();
        return { a, folders: q ? sorted.filter((f) => folderName(f).toLowerCase().includes(q)) : sorted };
      }),
  );

  function move() {
    if (picked == null) return;
    const list = [...ids];
    const target = picked;
    app.dialog = null;
    app.moveIds(list, target);
  }
</script>

<Dialog title="Move Items" width={420} height={520} onclose={() => (app.dialog = null)}>
  <p class="lead">Move {ids.length} {ids.length === 1 ? "item" : "items"} to the selected folder:</p>
  <input class="input filter" placeholder="Find a folder" bind:value={filter} data-autofocus />
  <div class="tree" role="listbox">
    {#each groups as { a, folders } (a.id)}
      <div class="acct">{a.email}</div>
      {#each folders as f (f.id)}
        <button
          class="f"
          class:on={picked === f.id}
          disabled={f.id === app.folderSel}
          style="padding-left:{14 + (filter ? 0 : depth(f)) * 16}px"
          role="option"
          aria-selected={picked === f.id}
          onclick={() => (picked = f.id)}
          ondblclick={() => {
            picked = f.id;
            move();
          }}
        >
          <Icon name={folderIcon(f)} size={16} />
          {folderName(f)}
        </button>
      {/each}
    {/each}
  </div>
  {#snippet footer()}
    <button class="btn" onclick={() => (app.dialog = null)}>Cancel</button>
    <button class="btn primary" disabled={picked == null} onclick={move}>Move</button>
  {/snippet}
</Dialog>

<style>
  .lead {
    margin: 0 0 10px;
    color: var(--fg-2);
  }
  .filter {
    width: 100%;
    margin-bottom: 8px;
  }
  .tree {
    border: 1px solid var(--border);
    border-radius: var(--r);
    height: 300px;
    overflow: auto;
    padding: 4px 0;
  }
  .acct {
    padding: 8px 10px 4px;
    font-weight: 600;
  }
  .f {
    display: flex;
    align-items: center;
    gap: 8px;
    width: 100%;
    height: 28px;
    border: 0;
    background: none;
    text-align: left;
    color: var(--fg-2);
  }
  .f :global(.icon) {
    color: var(--fg-3);
  }
  .f:hover:not(:disabled) {
    background: var(--hover);
  }
  .f.on {
    background: var(--sel);
    color: var(--fg);
  }
  .f:disabled {
    color: var(--fg-disabled);
  }
  /* Touch (styles/touch.css): 48px folder rows; on a phone the list runs its full length and
     the dialog scrolls. */
  :global(:root.touch) .f {
    height: var(--touch-target);
    gap: 12px;
  }
  :global(:root.touch) .f :global(.icon) {
    width: 20px;
    height: 20px;
  }
  :global(:root.phone) .tree {
    height: auto;
    overflow: visible;
  }

  :global(:root.touch) .acct {
    padding: 12px 14px 6px;
  }
</style>
