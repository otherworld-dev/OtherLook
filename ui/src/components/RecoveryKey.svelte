<script lang="ts">
  import Icon from "./Icon.svelte";

  // The recovery key, shown once. `saved` must be ticked before the caller lets the user go on.
  let { text, saved = $bindable(false) }: { text: string; saved?: boolean } = $props();

  let copied = $state(false);

  async function copy() {
    try {
      await navigator.clipboard.writeText(text);
      copied = true;
      setTimeout(() => (copied = false), 2500);
    } catch {
      // Clipboard blocked: the key is selectable, so it can still be copied by hand.
    }
  }
</script>

<p class="lead">This is your recovery key. It is the only way back in if you forget your passphrase, and it won't be shown again.</p>
<div class="key">
  <code>{text}</code>
  <button class="btn small" type="button" onclick={copy}>
    <Icon name={copied ? "check" : "save"} size={13} /> {copied ? "Copied" : "Copy"}
  </button>
</div>
<p class="warn">
  If you lose both your passphrase and this recovery key, your synced settings can't be recovered. Your mail is safe on your mail servers either way.
</p>
<label class="check">
  <input type="checkbox" bind:checked={saved} />
  I've saved it
</label>

<style>
  .lead {
    margin: 0 0 12px;
    color: var(--fg-2);
    line-height: 1.5;
  }
  .key {
    display: flex;
    align-items: center;
    gap: 12px;
    padding: 12px 14px;
    border: 1px solid var(--border);
    border-radius: var(--r-lg);
    background: var(--bg-pane);
  }
  code {
    flex: 1;
    min-width: 0;
    font-family: var(--mono, ui-monospace, Consolas, monospace);
    font-size: 14px;
    letter-spacing: 0.04em;
    line-height: 1.6;
    overflow-wrap: anywhere;
    user-select: all;
  }
  .warn {
    margin: 12px 0 14px;
    color: var(--fg-3);
    line-height: 1.5;
  }
</style>
