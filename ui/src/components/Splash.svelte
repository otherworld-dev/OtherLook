<script lang="ts">
  // The loading screen while the window's first data loads: Gwyn arriving through the
  // portal over the wordmark. It fades in only after a moment, so a quick start never
  // flashes it. The mock's ?splash=1 keeps it up for screenshots.
  import Gwyn from "./Gwyn.svelte";
  import Wordmark from "./Wordmark.svelte";
</script>

<div class="splash" role="status" aria-label="Loading OtherLook">
  <Gwyn pose="peek" size={88} />
  <Wordmark size={28} />
  <span class="spinner" aria-hidden="true"></span>
</div>

<style>
  .splash {
    position: fixed;
    inset: 0;
    z-index: 60;
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    gap: 14px;
    background: var(--bg);
    opacity: 0;
    animation: splash-in 0.3s ease-out 0.35s forwards;
  }
  .spinner {
    margin-top: 6px;
    color: var(--fg-4);
  }
  @keyframes splash-in {
    to {
      opacity: 1;
    }
  }
  @media (prefers-reduced-motion: reduce) {
    .splash {
      animation-duration: 0s;
    }
  }
</style>
