<script lang="ts">
  import Icon from "../Icon.svelte";
</script>

<div class="banner">
  <Icon name="cloud" size={15} />
  <span>Syncs with your Nextcloud in a coming update. This is sample content.</span>
</div>

<style>
  .banner {
    flex: none;
    display: flex;
    align-items: center;
    gap: 8px;
    height: 30px;
    padding: 0 14px;
    background: var(--accent-tint);
    border-bottom: 1px solid var(--divider);
    color: var(--fg-2);
    font-size: 12.5px;
  }
  .banner :global(.icon) {
    color: var(--accent-text);
  }
</style>
