<script lang="ts">
  import { app, folderIcon, folderName } from "../lib/stores.svelte";
  import { folderTree, type FolderNode } from "../lib/foldertree";
  import Dialog from "./Dialog.svelte";
  import Icon from "./Icon.svelte";

  let { accountId, parentId }: { accountId: number; parentId: number | null } = $props();

  let name = $state("");
  // svelte-ignore state_referenced_locally
  let parent = $state<number | null>(parentId);
  let busy = $state(false);
  let tree = $state<HTMLDivElement | null>(null);

  // Start with the default parent in view (it may be far down a long tree).
  $effect(() => {
    tree?.querySelector(".f.on")?.scrollIntoView({ block: "nearest" });
  });

  const account = $derived(app.accountById.get(accountId));
  const rows = $derived.by(() => {
    const out: FolderNode[] = [];
    const walk = (list: FolderNode[]) => list.forEach((n) => (out.push(n), walk(n.children)));
    walk(folderTree(app.folders, accountId));
    return out;
  });
  const ok = $derived(!!name.trim() && !busy && !!account);

  async function create() {
    if (!ok) return;
    busy = true;
    // On failure the infobar says why and the dialog stays open to fix the name.
    const made = await app.createFolder(accountId, parent, name);
    busy = false;
    if (made) app.dialog = null;
  }
</script>

<Dialog title="Create New Folder" width={400} onclose={() => (app.dialog = null)}>
  <form id="new-folder" onsubmit={(e) => (e.preventDefault(), void create())}>
    <label class="lbl" for="nf-name">Name:</label>
    <input id="nf-name" class="input name" bind:value={name} autocomplete="off" spellcheck="false" data-autofocus />
    <div class="lbl">Select where to place the folder:</div>
    <div class="tree" role="tree" bind:this={tree} aria-label="Select where to place the folder">
      {#if account}
        <button
          type="button"
          class="f"
          class:on={parent === null}
          role="treeitem"
          aria-selected={parent === null}
          onclick={() => (parent = null)}
          ondblclick={() => ((parent = null), void create())}
          title="Top level of {account.email}"
        >
          <Icon name="account" size={16} />
          <span class="nm">{account.email}</span>
        </button>
      {/if}
      {#each rows as n (n.f.id)}
        <button
          type="button"
          class="f"
          class:on={parent === n.f.id}
          style="padding-left:{10 + (n.depth + 1) * 16}px"
          role="treeitem"
          aria-selected={parent === n.f.id}
          onclick={() => (parent = n.f.id)}
          ondblclick={() => ((parent = n.f.id), void create())}
        >
          <Icon name={folderIcon(n.f)} size={16} />
          <span class="nm">{folderName(n.f)}</span>
        </button>
      {/each}
    </div>
  </form>
  {#snippet footer()}
    <button class="btn" onclick={() => (app.dialog = null)}>Cancel</button>
    <button class="btn primary" type="submit" form="new-folder" disabled={!ok}>{busy ? "Creating…" : "OK"}</button>
  {/snippet}
</Dialog>

<style>
  .lbl {
    display: block;
    margin: 0 0 6px;
    color: var(--fg-2);
  }
  .name {
    width: 100%;
    margin-bottom: 14px;
  }
  .tree {
    border: 1px solid var(--border);
    border-radius: var(--r);
    height: 260px;
    overflow: auto;
    padding: 4px 0;
  }
  .f {
    display: flex;
    align-items: center;
    gap: 8px;
    width: 100%;
    height: 28px;
    padding: 0 10px;
    border: 0;
    background: none;
    text-align: left;
    color: var(--fg-2);
  }
  .f :global(.icon) {
    flex: none;
    color: var(--fg-3);
  }
  .nm {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .f:hover {
    background: var(--hover);
  }
  .f.on {
    background: var(--sel);
    color: var(--fg);
  }
  .f.on :global(.icon) {
    color: var(--accent-text);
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

  :global(:root.touch) .f {
    padding: 0 14px;
  }
</style>
