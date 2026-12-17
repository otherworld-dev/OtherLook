<script lang="ts">
  import { app } from "../lib/stores.svelte";
  import Dialog from "./Dialog.svelte";

  let { title, text }: { title: string; text: string } = $props();
</script>

<Dialog {title} width={520} onclose={() => (app.dialog = null)}>
  <p>{text}</p>
  {#snippet footer()}
    <button class="btn primary" onclick={() => (app.dialog = null)} data-autofocus>OK</button>
  {/snippet}
</Dialog>

<style>
  p {
    margin: 0;
    max-height: 50vh;
    overflow: auto;
    line-height: 1.5;
    white-space: pre-wrap;
    color: var(--fg-2);
  }
</style>
