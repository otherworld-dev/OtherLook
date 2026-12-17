<script lang="ts">
  import { thisDevice } from "../lib/mobile.svelte";
  import { app } from "../lib/stores.svelte";
  import { davState } from "../lib/dav.svelte";
  import { isSynced } from "../lib/sync.svelte";

  // Asks which of this computer's accounts to sync. Nothing is ticked to start with: each
  // account goes to the other computers only if the user picks it. `picked` holds keys like
  // "mail:3" or "dav:1"; the dialog applies them.
  let { picked = $bindable([]) }: { picked?: string[] } = $props();

  davState.ensure();

  const rows = $derived([
    ...app.accounts
      .filter((a) => !isSynced("mail", a.id))
      .map((a) => ({ key: `mail:${a.id}`, name: a.name, detail: a.email })),
    ...davState.accounts
      .filter((a) => !isSynced("dav", a.id))
      .map((a) => ({ key: `dav:${a.id}`, name: a.name, detail: `Nextcloud · ${a.username}` })),
  ]);

  function toggle(key: string, on: boolean) {
    picked = on ? [...picked, key] : picked.filter((k) => k !== key);
  }
</script>

{#if rows.length}
  <p class="lead">Choose which accounts on {thisDevice} to sync, with their passwords. You can change this later in Options &gt; Accounts.</p>
  <ul>
    {#each rows as r (r.key)}
      <li>
        <label class="check">
          <input type="checkbox" checked={picked.includes(r.key)} onchange={(e) => toggle(r.key, e.currentTarget.checked)} />
          <span class="name">{r.name}</span>
          <span class="muted">{r.detail}</span>
        </label>
      </li>
    {/each}
  </ul>
{:else}
  <p class="lead">Every account on {thisDevice} is already syncing.</p>
{/if}

<style>
  .lead {
    margin: 0 0 10px;
    color: var(--fg-2);
    line-height: 1.5;
  }
  ul {
    list-style: none;
    margin: 0;
    padding: 0;
    display: flex;
    flex-direction: column;
    gap: 6px;
  }
  .name {
    font-weight: 600;
  }
  .muted {
    color: var(--fg-3);
    margin-left: 6px;
  }
</style>
