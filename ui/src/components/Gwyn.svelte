<script lang="ts">
  // Gwyn, the Otherworld Dev mascot, for empty states, the About box and the loading screen
  // (never on product icons). Decorative: the text beside him says what's going on.
  import peek from "../assets/brand/gwyn-peek.svg";
  import wave from "../assets/brand/gwyn-wave.svg";
  import arrive from "../assets/brand/gwyn-arrive.svg";

  let { pose = "peek", size = 56 }: { pose?: "peek" | "wave" | "arrive"; size?: number } = $props();

  const SRC = { peek, wave, arrive };
  // The wave pose is drawn on a wider canvas (330 x 330) than the others (300 x 330).
  const width = $derived(pose === "wave" ? size * 1.1 : size);
</script>

<img class="gwyn" src={SRC[pose]} alt="" aria-hidden="true" width={Math.round(width)} height={Math.round(size * 1.1)} draggable="false" />

<style>
  .gwyn {
    display: block;
    flex: none;
    user-select: none;
    pointer-events: none;
  }
</style>
