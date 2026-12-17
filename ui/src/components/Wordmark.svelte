<script lang="ts">
  // The OtherLook wordmark: "Other" light, "Look" bold in slate blue (deep slate blue on
  // light backgrounds), set in the brand face. Text, so it scales and screen readers read
  // one word.
  let { size = 26 }: { size?: number } = $props();
</script>

<span class="wm" style="font-size:{size}px">Other<b>Look</b></span>

<style>
  .wm {
    font-family: "OL Inter Tight", "Segoe UI Variable Display", "Segoe UI", system-ui, sans-serif;
    font-weight: 300;
    letter-spacing: -0.01em;
    line-height: 1.1;
    color: var(--fg);
    white-space: nowrap;
  }
  b {
    font-weight: 700;
    color: var(--brand-suffix);
  }
</style>
