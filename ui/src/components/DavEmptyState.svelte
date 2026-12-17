<script lang="ts">
  import { app } from "../lib/stores.svelte";
  import Icon from "./Icon.svelte";

  let { what, icon }: { what: string; icon: string } = $props();
</script>

<div class="empty">
  <div class="art" aria-hidden="true">
    <span class="big"><Icon name={icon} size={40} /></span>
    <span class="badge"><Icon name="cloud" size={18} /></span>
  </div>
  <h2>Connect your Nextcloud</h2>
  <p>Your {what} sync with Nextcloud both ways: change them here or on your phone and they stay the same everywhere.</p>
  <button class="btn primary" onclick={() => (app.dialog = { kind: "nextcloud" })}>
    <Icon name="cloud" size={15} /> Add a Nextcloud account
  </button>
  <p class="small muted">Works with any Nextcloud server. You sign in through your browser; OtherLook never sees your password.</p>
</div>

<style>
  .empty {
    flex: 1;
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    gap: 10px;
    padding: 40px;
    text-align: center;
    background: var(--bg);
  }
  .art {
    position: relative;
    margin-bottom: 8px;
  }
  .big {
    width: 84px;
    height: 84px;
    border-radius: 50%;
    background: var(--accent-soft);
    color: var(--fg-2);
    display: flex;
    align-items: center;
    justify-content: center;
  }
  .badge {
    position: absolute;
    right: -4px;
    bottom: -2px;
    width: 34px;
    height: 34px;
    border-radius: 50%;
    border: 3px solid var(--bg);
    background: var(--accent);
    color: var(--accent-fg);
    display: flex;
    align-items: center;
    justify-content: center;
  }
  h2 {
    margin: 0;
    font-size: 20px;
    font-weight: 600;
  }
  p {
    margin: 0 0 8px;
    max-width: 420px;
    color: var(--fg-3);
    line-height: 1.5;
  }
  .small {
    margin-top: 10px;
    font-size: 12px;
    color: var(--fg-4);
  }
</style>
