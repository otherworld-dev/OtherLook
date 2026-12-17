<script lang="ts">
  // While a meeting with other people is being dragged: a "not allowed" cursor over the whole
  // window and a tip at the pointer saying why it doesn't move.
  import Icon from "../Icon.svelte";
  import { MEETING_NO_MOVE } from "./cal.svelte";

  let { x, y }: { x: number; y: number } = $props();
</script>

<div class="nomove" aria-hidden="true"></div>
<div class="tip" role="tooltip" style="left:min({x + 14}px, calc(100vw - 340px)); top:{y + 18}px">
  <Icon name="people" size={14} /><span>{MEETING_NO_MOVE}</span>
</div>

<style>
  .nomove {
    position: fixed;
    inset: 0;
    z-index: 950;
    cursor: not-allowed;
  }
  .tip {
    position: fixed;
    z-index: 951;
    display: flex;
    align-items: center;
    gap: 7px;
    max-width: 330px;
    padding: 6px 10px;
    border: 1px solid var(--border);
    border-radius: var(--r);
    background: var(--bg);
    box-shadow: var(--shadow-menu);
    color: var(--fg-2);
    font-size: 12.5px;
    pointer-events: none;
  }
  .tip :global(.icon) {
    color: var(--fg-3);
    flex: none;
  }
</style>
