<script lang="ts">
  import { app } from "../lib/stores.svelte";
  import Dialog from "./Dialog.svelte";

  let {
    title,
    message,
    confirmLabel,
    onConfirm,
  }: { title: string; message: string; confirmLabel: string; onConfirm: () => void | Promise<void> } = $props();

  let busy = $state(false);

  async function go() {
    busy = true;
    try {
      await onConfirm();
    } finally {
      busy = false;
      app.dialog = null;
    }
  }
</script>

<Dialog {title} width={420} onclose={() => (app.dialog = null)}>
  <p>{message}</p>
  {#snippet footer()}
    <button class="btn" onclick={() => (app.dialog = null)}>Cancel</button>
    <button class="btn primary" disabled={busy} onclick={go} data-autofocus>{confirmLabel}</button>
  {/snippet}
</Dialog>

<style>
  p {
    margin: 0;
    line-height: 1.5;
    color: var(--fg-2);
  }
</style>
