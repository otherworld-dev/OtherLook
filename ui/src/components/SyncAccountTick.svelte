<script lang="ts">
  import { app } from "../lib/stores.svelte";
  import { errText } from "../lib/format";
  import { isSynced, setSynced, startSyncState, syncOn } from "../lib/sync.svelte";

  // "Sync this account to my other computers", shown only while settings sync is on. With an
  // `id` it reads and writes that account; without one (an account being added) it only
  // edits `checked`, and the dialog applies it once the account exists.
  let { kind, id = null, checked = $bindable(true) }: { kind: "mail" | "dav"; id?: number | null; checked?: boolean } = $props();

  startSyncState();

  async function change(on: boolean) {
    if (id == null) {
      checked = on;
      return;
    }
    try {
      await setSynced(kind, id, on);
    } catch (e) {
      app.notify(`Couldn't change syncing for this account: ${errText(e)}`);
    }
  }
</script>

{#if syncOn()}
  <label class="check tick">
    <input type="checkbox" checked={id == null ? checked : isSynced(kind, id)} onchange={(e) => void change(e.currentTarget.checked)} />
    Sync this account to my other devices
  </label>
{/if}

<style>
  .tick {
    margin-top: 6px;
    font-size: 12.5px;
    color: var(--fg-2);
  }
</style>
