<script lang="ts">
  import { app } from "../lib/stores.svelte";
  import { initials, personaColor } from "../lib/format";
  import Dialog from "./Dialog.svelte";

  let { folderId, email, name, count }: { folderId: number; email: string; name: string; count: number } = $props();

  let future = $state(false);
  const folder = $derived(app.folderById.get(folderId));
  /** In Deleted Items there's nowhere to move them: they're deleted for good. */
  const forGood = $derived(folder?.role === "trash");

  function go() {
    // Props read through app.dialog, so take copies before closing it.
    const args = [folderId, email, name, future] as const;
    app.dialog = null;
    void app.deleteFromSender(...args);
  }
</script>

<Dialog title="Delete all from sender" width={460} onclose={() => (app.dialog = null)}>
  <div class="who">
    <span class="avatar" style="width:40px;height:40px;font-size:15px;background:{personaColor(email)}">{initials(name, email)}</span>
    <div>
      <div class="name">{name}</div>
      <div class="muted">{email}</div>
    </div>
  </div>
  <p>
    {#if forGood}
      Permanently delete {count === 1 ? "the 1 message" : `all ${count} messages`} from this sender in
      <b>{folder?.name ?? "Deleted Items"}</b>. This can't be undone.
    {:else}
      Move {count === 1 ? "the 1 message" : `all ${count} messages`} from this sender in
      <b>{folder?.role === "inbox" ? "Inbox" : (folder?.name ?? "this folder")}</b> to Deleted Items.
    {/if}
  </p>
  <label class="check">
    <input type="checkbox" bind:checked={future} />
    Also delete future mail from {name}
  </label>
  {#if future}
    <p class="note">New mail from {email} will go straight to Deleted Items.</p>
  {/if}
  {#snippet footer()}
    <button class="btn" onclick={() => (app.dialog = null)}>Cancel</button>
    <button class="btn primary" onclick={go} data-autofocus>Delete {count === 1 ? "message" : `${count} messages`}</button>
  {/snippet}
</Dialog>

<style>
  .who {
    display: flex;
    align-items: center;
    gap: 12px;
    margin-bottom: 14px;
  }
  .name {
    font-weight: 600;
    font-size: 14px;
  }
  p {
    margin: 0 0 14px;
    line-height: 1.5;
    color: var(--fg-2);
  }
  .note {
    margin: 10px 0 0 23px;
    font-size: 12.5px;
    color: var(--fg-3);
  }
</style>
