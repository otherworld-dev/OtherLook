<script lang="ts">
  import { app, type MenuItem } from "../lib/stores.svelte";
  import Icon from "./Icon.svelte";

  let el = $state<HTMLDivElement | null>(null);
  let pos = $state({ x: 0, y: 0 });
  let active = $state(-1);

  const menu = $derived(app.menu);

  $effect(() => {
    if (!menu || !el) return;
    active = -1;
    const r = el.getBoundingClientRect();
    const x = Math.min(menu.x, window.innerWidth - r.width - 6);
    const y = menu.y + r.height > window.innerHeight - 6 ? Math.max(6, menu.y - r.height) : menu.y;
    pos = { x: Math.max(6, x), y };
    el.focus();
  });

  function close() {
    app.menu = null;
  }

  function choose(item: MenuItem) {
    if (item.disabled || item.separator) return;
    close();
    item.action?.();
  }

  function onKey(e: KeyboardEvent) {
    if (!menu) return;
    const items = menu.items;
    const usable = items.map((it, i) => (!it.separator && !it.disabled ? i : -1)).filter((i) => i >= 0);
    if (e.key === "Escape") {
      e.preventDefault();
      close();
    } else if (e.key === "ArrowDown" || e.key === "ArrowUp") {
      e.preventDefault();
      if (!usable.length) return;
      const at = usable.indexOf(active);
      const next = e.key === "ArrowDown" ? (at + 1) % usable.length : (at - 1 + usable.length) % usable.length;
      active = usable[at < 0 && e.key === "ArrowUp" ? usable.length - 1 : next];
    } else if (e.key === "Enter" && active >= 0) {
      e.preventDefault();
      choose(items[active]);
    }
  }

  function onDown(e: MouseEvent) {
    if (menu && el && !el.contains(e.target as Node)) close();
  }
</script>

<svelte:window onmousedown={onDown} onresize={close} onblur={close} />

{#if menu}
  <div
    class="menu"
    bind:this={el}
    role="menu"
    tabindex="-1"
    style="left:{pos.x}px; top:{pos.y}px; min-width:{menu.minWidth ?? 200}px"
    onkeydown={onKey}
    oncontextmenu={(e) => e.preventDefault()}
  >
    {#each menu.items as item, i}
      {#if item.separator}
        <div class="sep" role="separator"></div>
      {:else}
        <button
          class="item"
          class:active={i === active}
          class:danger={item.danger}
          role="menuitem"
          disabled={item.disabled}
          style={item.indent ? `padding-left:${10 + item.indent * 14}px` : ""}
          onmouseenter={() => (active = i)}
          onclick={() => choose(item)}
        >
          <span class="ic">
            {#if item.checked}
              <Icon name="check" size={16} />
            {:else if item.icon}
              <Icon name={item.icon} size={16} />
            {/if}
          </span>
          <span class="label">{item.label}</span>
          {#if item.shortcut}<span class="sc">{item.shortcut}</span>{/if}
        </button>
      {/if}
    {/each}
  </div>
{/if}

<style>
  .menu {
    position: fixed;
    z-index: 1000;
    background: var(--menu-bg);
    border: 1px solid var(--border);
    border-radius: var(--r-lg);
    box-shadow: var(--shadow-menu);
    padding: 4px;
    max-height: calc(100vh - 12px);
    overflow-y: auto;
    outline: none;
    animation: pop 0.09s ease-out;
  }
  @keyframes pop {
    from {
      opacity: 0;
      transform: translateY(-3px);
    }
  }
  .item {
    display: flex;
    align-items: center;
    gap: 8px;
    width: 100%;
    height: 30px;
    padding: 0 10px 0 8px;
    border: 0;
    border-radius: var(--r);
    background: none;
    text-align: left;
    white-space: nowrap;
  }
  .item.active:not(:disabled) {
    background: var(--hover);
  }
  .item:disabled {
    color: var(--fg-disabled);
  }
  .item.danger {
    color: var(--danger);
  }
  .item.danger.active:not(:disabled) {
    color: var(--danger-sel);
  }
  .ic {
    width: 18px;
    display: flex;
    justify-content: center;
    color: var(--fg-2);
  }
  .label {
    flex: 1;
  }
  .sc {
    color: var(--fg-4);
    font-size: 12px;
    margin-left: 24px;
  }
  .sep {
    height: 1px;
    background: var(--divider);
    margin: 4px 2px;
  }
  /* Touch screens (and the phone layout): rows a finger can hit, 48px as Android asks, and no
     keyboard shortcuts, which a phone has no keys for. */
  @media (pointer: coarse), (max-width: 700px) {
    .menu {
      padding: 6px;
    }
    .item {
      height: 48px;
      gap: 14px;
      padding: 0 16px 0 12px;
      font-size: 16px;
    }
    .ic {
      width: 22px;
    }
    .ic :global(svg) {
      width: 20px;
      height: 20px;
    }
    .sc {
      display: none;
    }
    .sep {
      margin: 6px 4px;
    }
  }
</style>
