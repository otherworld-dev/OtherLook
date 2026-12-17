<script lang="ts">
  // Drag handle between panes. Reports the new size while dragging and once on release
  // (for persisting).
  let {
    dir,
    size,
    min = 160,
    max = 900,
    invert = false,
    onresize,
    oncommit,
  }: {
    /** "x" resizes width (vertical bar), "y" resizes height. */
    dir: "x" | "y";
    size: number;
    min?: number;
    max?: number;
    /** True when the pane being sized sits after the handle. */
    invert?: boolean;
    onresize: (n: number) => void;
    oncommit?: (n: number) => void;
  } = $props();

  let dragging = $state(false);

  function down(e: PointerEvent) {
    if (e.button !== 0) return;
    e.preventDefault();
    const el = e.currentTarget as HTMLElement;
    el.setPointerCapture(e.pointerId);
    dragging = true;
    const start = dir === "x" ? e.clientX : e.clientY;
    const base = size;
    let last = base;
    const move = (ev: PointerEvent) => {
      const delta = (dir === "x" ? ev.clientX : ev.clientY) - start;
      last = Math.round(Math.max(min, Math.min(max, base + (invert ? -delta : delta))));
      onresize(last);
    };
    const up = () => {
      dragging = false;
      el.removeEventListener("pointermove", move);
      el.removeEventListener("pointerup", up);
      el.removeEventListener("pointercancel", up);
      oncommit?.(last);
    };
    el.addEventListener("pointermove", move);
    el.addEventListener("pointerup", up);
    el.addEventListener("pointercancel", up);
  }
</script>

<div
  class="split {dir}"
  class:dragging
  role="separator"
  aria-orientation={dir === "x" ? "vertical" : "horizontal"}
  onpointerdown={down}
></div>

<style>
  .split {
    position: relative;
    flex: none;
    z-index: 5;
    background: var(--border);
  }
  .split.x {
    width: 1px;
    cursor: col-resize;
  }
  .split.y {
    height: 1px;
    cursor: row-resize;
  }
  .split::after {
    content: "";
    position: absolute;
  }
  .split.x::after {
    top: 0;
    bottom: 0;
    left: -3px;
    right: -3px;
  }
  .split.y::after {
    left: 0;
    right: 0;
    top: -3px;
    bottom: -3px;
  }
  .split:hover,
  .split.dragging {
    background: var(--accent);
  }
</style>
