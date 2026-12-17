<script lang="ts">
  import { onMount, type Snippet } from "svelte";
  import { modal } from "../lib/modal.svelte";
  import Icon from "./Icon.svelte";

  let {
    title,
    width = 480,
    height,
    onclose,
    children,
    footer,
    flush = false,
    closable = true,
  }: {
    title: string;
    width?: number | string;
    height?: number | string;
    onclose: () => void;
    children: Snippet;
    footer?: Snippet;
    /** Body without padding (for dialogs that lay out their own panes). */
    flush?: boolean;
    closable?: boolean;
  } = $props();

  // Counted while open, so an update never installs by itself under a dialog.
  onMount(() => {
    modal.open++;
    return () => {
      modal.open--;
    };
  });

  let box = $state<HTMLDivElement | null>(null);
  const w = $derived(typeof width === "number" ? `${width}px` : width);
  const h = $derived(height == null ? "auto" : typeof height === "number" ? `${height}px` : height);

  $effect(() => {
    if (!box) return;
    const first = box.querySelector<HTMLElement>("[data-autofocus], input:not([type=checkbox]):not([disabled]), textarea, select");
    (first ?? box).focus();
  });

  function onKey(e: KeyboardEvent) {
    e.stopPropagation();
    if (e.key === "Escape" && closable) {
      e.preventDefault();
      onclose();
    }
    if (e.key === "Tab" && box) {
      const items = [
        ...box.querySelectorAll<HTMLElement>(
          "button:not(:disabled), input:not(:disabled), select, textarea, a[href], iframe, [contenteditable=true], [tabindex='0']",
        ),
      ];
      if (!items.length) return;
      const first = items[0];
      const last = items[items.length - 1];
      if (e.shiftKey && document.activeElement === first) {
        e.preventDefault();
        last.focus();
      } else if (!e.shiftKey && document.activeElement === last) {
        e.preventDefault();
        first.focus();
      }
    }
  }
</script>

<div class="scrim" role="presentation">
  <div
    class="dialog"
    class:tall={height != null}
    bind:this={box}
    role="dialog"
    aria-modal="true"
    aria-label={title}
    tabindex="-1"
    style="width:{w}; height:{h}"
    onkeydown={onKey}
  >
    <header>
      <h2>{title}</h2>
      {#if closable}
        <button class="x" title="Close" onclick={onclose}><Icon name="close" size={16} /></button>
      {/if}
    </header>
    <div class="body" class:flush>
      {@render children()}
    </div>
    {#if footer}
      <footer>{@render footer()}</footer>
    {/if}
  </div>
</div>

<style>
  .scrim {
    position: fixed;
    inset: 0;
    z-index: 900;
    background: var(--scrim);
    display: flex;
    align-items: center;
    justify-content: center;
    animation: fade 0.12s ease-out;
  }
  @keyframes fade {
    from {
      opacity: 0;
    }
  }
  .dialog {
    max-width: calc(100vw - 32px);
    max-height: calc(100vh - 32px);
    display: flex;
    flex-direction: column;
    background: var(--bg);
    border: 1px solid var(--border);
    border-radius: var(--r-xl);
    box-shadow: var(--shadow-dialog);
    outline: none;
    animation: rise 0.16s cubic-bezier(0.2, 0.8, 0.3, 1);
  }
  @keyframes rise {
    from {
      transform: translateY(8px) scale(0.99);
      opacity: 0;
    }
  }
  header {
    display: flex;
    align-items: center;
    padding: 16px 12px 6px 24px;
    flex: none;
  }
  h2 {
    flex: 1;
    margin: 0;
    font-size: 18px;
    font-weight: 600;
    letter-spacing: -0.005em;
  }
  .x {
    width: 32px;
    height: 32px;
    border: 0;
    border-radius: var(--r);
    background: none;
    display: flex;
    align-items: center;
    justify-content: center;
    color: var(--fg-2);
  }
  .x:hover {
    background: var(--hover);
  }
  .body {
    flex: 1;
    min-height: 0;
    overflow: auto;
    padding: 10px 24px 8px;
  }
  .body.flush {
    padding: 0;
    overflow: hidden;
    display: flex;
    flex-direction: column;
  }
  footer {
    flex: none;
    display: flex;
    justify-content: flex-end;
    align-items: center;
    gap: 8px;
    padding: 16px 24px 20px;
  }
  /* Touch (styles/touch.css): a close button a finger can hit, and room round the buttons. */
  :global(:root.touch) header {
    padding-top: 12px;
    padding-right: 8px;
  }
  :global(:root.touch) .x {
    width: var(--touch-target);
    height: var(--touch-target);
    border-radius: 24px;
  }
  :global(:root.touch) .x :global(svg) {
    width: 20px;
    height: 20px;
  }
  :global(:root.touch) footer {
    gap: 12px;
  }
  /* Phones: dialogs fill the width; ones with a set height fill the screen. */
  @media (max-width: 700px) {
    .dialog {
      width: calc(100vw - 16px) !important;
      max-width: none;
      max-height: calc(100% - 16px);
    }
    .dialog.tall {
      width: 100vw !important;
      height: 100% !important;
      max-height: none;
      border: 0;
      border-radius: 0;
    }
    header {
      padding-left: 16px;
    }
    .body:not(.flush) {
      padding: 10px 16px 8px;
    }
    footer {
      flex-wrap: wrap;
      padding: 12px 16px 16px;
    }
  }
</style>
