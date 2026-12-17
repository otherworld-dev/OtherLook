<script lang="ts">
  import { app } from "../lib/stores.svelte";
  import Dialog from "./Dialog.svelte";
  import SyncSettings from "./SyncSettings.svelte";

  // The phone has no File > Office Account, so its menu opens the same panel in a dialog.
</script>

<Dialog title="Settings Sync" width={560} onclose={() => (app.dialog = null)}>
  <SyncSettings />
</Dialog>
