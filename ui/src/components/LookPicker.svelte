<script lang="ts">
  // Options > General > Appearance: the three looks as small drawings of the window (tab
  // strip, ribbon, folder pane, list, reading pane), with the light/dark theme beside them.
  // Each drawing keeps its own look's colours whatever is current, and follows the theme.
  import { app } from "../lib/stores.svelte";
  import { LOOKS, type Look } from "../lib/look";

  const THEMES = [
    ["light", "Light"],
    ["dark", "Dark"],
    ["system", "Use system setting"],
  ] as const;

  function pick(id: Look) {
    if (app.look !== id) app.setSetting("view.look", id);
  }

  function pickTheme(id: string) {
    if (app.theme !== id) app.setSetting("view.theme", id);
  }

  // Arrow keys move the choice, as in any radio group.
  function onKey(e: KeyboardEvent, i: number, n: number, choose: (j: number) => void) {
    const k = e.key;
    const step = k === "ArrowRight" || k === "ArrowDown" ? 1 : k === "ArrowLeft" || k === "ArrowUp" ? -1 : 0;
    if (!step) return;
    e.preventDefault();
    const j = (i + step + n) % n;
    choose(j);
    const group = (e.currentTarget as HTMLElement).parentElement;
    (group?.children[j] as HTMLElement | undefined)?.focus();
  }
</script>

<div class="looks" role="radiogroup" aria-label="Look">
  {#each LOOKS as l, i (l.id)}
    {@const on = app.look === l.id}
    <button
      type="button"
      class="card"
      class:on
      role="radio"
      aria-checked={on}
      tabindex={on ? 0 : -1}
      onclick={() => pick(l.id)}
      onkeydown={(e) => onKey(e, i, LOOKS.length, (j) => pick(LOOKS[j].id))}
    >
      <span class="mini {l.id}" aria-hidden="true">
        <span class="tabs"><i class="file"></i><i class="tab on"></i><i class="tab"></i><i class="tab"></i></span>
        <span class="rib"><i class="big"></i><i class="big"></i><i class="sm"></i><i class="sep"></i><i class="big"></i><i class="sm"></i></span>
        <span class="body">
          <span class="fp">
            <i class="f"></i><i class="f sel"></i><i class="f"></i><i class="f"></i><i class="f short"></i>
          </span>
          <span class="list">
            <i class="row unread"><b></b><em></em></i>
            <i class="row sel"><b></b><em></em></i>
            <i class="row"><b></b><em></em></i>
            <i class="row"><b></b><em></em></i>
          </span>
          <span class="rp">
            <span class="subj">Aa</span>
            <i class="ln"></i><i class="ln"></i><i class="ln short"></i>
          </span>
        </span>
        <span class="stat"></span>
      </span>
      <span class="name">{l.name}</span>
      <span class="desc">{l.description}</span>
    </button>
  {/each}
</div>

<div class="theme">
  <span class="tlabel" id="theme-label">Theme</span>
  <div class="seg" role="radiogroup" aria-labelledby="theme-label">
    {#each THEMES as [id, label], i (id)}
      {@const on = app.theme === id}
      <button
        type="button"
        role="radio"
        aria-checked={on}
        class:on
        tabindex={on ? 0 : -1}
        onclick={() => pickTheme(id)}
        onkeydown={(e) => onKey(e, i, THEMES.length, (j) => pickTheme(THEMES[j][0]))}>{label}</button
      >
    {/each}
  </div>
</div>

<style>
  .looks {
    display: grid;
    grid-template-columns: repeat(3, minmax(0, 1fr));
    gap: 14px;
  }
  .card {
    display: flex;
    flex-direction: column;
    align-items: stretch;
    gap: 2px;
    height: auto;
    padding: 8px 8px 10px;
    border: 1px solid var(--border);
    border-radius: 6px;
    background: var(--bg);
    color: var(--fg);
    text-align: left;
    font: inherit;
  }
  .card:hover {
    border-color: var(--border-strong);
  }
  .card.on {
    border-color: var(--accent);
    box-shadow: inset 0 0 0 1px var(--accent);
    background: var(--accent-tint);
  }
  .card:focus-visible {
    outline: 2px solid var(--focus-ring);
    outline-offset: 2px;
  }
  .name {
    margin-top: 8px;
    font-weight: 600;
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 6px;
  }
  .card.on .name::after {
    content: "";
    flex: none;
    width: 16px;
    height: 16px;
    border-radius: 8px;
    background-color: var(--accent);
    /* A white tick. */
    background-image: url("data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 16 16'%3E%3Cpath d='M4.6 8.2l2.3 2.3 4.5-5' fill='none' stroke='white' stroke-width='1.7' stroke-linecap='round' stroke-linejoin='round'/%3E%3C/svg%3E");
    background-size: 16px;
  }
  .desc {
    color: var(--fg-3);
    font-size: 12px;
    line-height: 1.35;
  }

  .theme {
    display: flex;
    align-items: center;
    gap: 14px;
    margin-top: 16px;
  }
  .tlabel {
    color: var(--fg-2);
  }
  .seg {
    display: inline-flex;
    padding: 2px;
    gap: 2px;
    border: 1px solid var(--input-border);
    border-radius: 6px;
    background: var(--bg-input);
  }
  .seg button {
    height: 26px;
    padding: 0 12px;
    border: 0;
    border-radius: 4px;
    background: none;
    color: var(--fg-2);
    font: inherit;
  }
  .seg button:hover:not(.on) {
    background: var(--hover);
    color: var(--fg);
  }
  .seg button.on {
    background: var(--accent);
    color: var(--accent-fg);
    font-weight: 600;
  }
  .seg button:focus-visible {
    outline: 2px solid var(--focus-ring);
    outline-offset: 1px;
  }

  /* ---- The drawings ------------------------------------------------------------------
     One small window per look in that look's own colours, light and then dark. */
  .mini {
    --r: 1px;
    display: flex;
    flex-direction: column;
    aspect-ratio: 16 / 10;
    overflow: hidden;
    border-radius: 3px;
    background: var(--m-pane);
    box-shadow: 0 0 0 1px var(--m-edge);
    pointer-events: none;
  }
  .mini i,
  .mini b,
  .mini em {
    display: block;
    font-style: normal;
  }
  .mini .tabs {
    display: flex;
    align-items: flex-end;
    gap: 4%;
    height: 13%;
    padding: 0 6px;
    background: var(--m-strip);
  }
  .mini .tab,
  .mini .file {
    width: 12%;
    height: 30%;
    margin-bottom: 4%;
    align-self: center;
    border-radius: 1px;
    background: var(--m-strip-fg);
    opacity: 0.55;
  }
  .mini .file {
    width: 8%;
    opacity: 0.95;
  }
  .mini .tab.on {
    align-self: flex-end;
    height: 75%;
    margin-bottom: 0;
    border-radius: 2px 2px 0 0;
    background: var(--m-ribbon);
    opacity: 1;
  }
  .mini .rib {
    display: flex;
    align-items: center;
    gap: 5%;
    height: 17%;
    padding: 0 7px;
    background: var(--m-ribbon);
    border-bottom: 1px solid var(--m-edge);
  }
  .mini .rib .big {
    width: 7%;
    height: 52%;
    border-radius: var(--r);
    background: var(--m-icon);
    opacity: 0.85;
  }
  .mini .rib .sm {
    width: 10%;
    height: 12%;
    border-radius: 1px;
    background: var(--m-line);
  }
  .mini .rib .sep {
    width: 1px;
    height: 60%;
    background: var(--m-edge);
  }
  .mini .body {
    flex: 1;
    min-height: 0;
    display: grid;
    grid-template-columns: 24% 34% 1fr;
  }
  .mini .fp {
    display: flex;
    flex-direction: column;
    gap: 3px;
    padding: 6px 0;
    background: var(--m-pane);
    border-right: 1px solid var(--m-edge);
  }
  .mini .f {
    position: relative;
    height: 10px;
    margin: 0 3px;
    border-radius: var(--r);
  }
  .mini .f::after {
    content: "";
    position: absolute;
    left: 7px;
    right: 28%;
    top: 4px;
    height: 3px;
    border-radius: 1px;
    background: var(--m-line);
  }
  .mini .f.short::after {
    right: 50%;
  }
  .mini .f.sel {
    background: var(--m-sel);
  }
  .mini .f.sel::after {
    background: var(--m-ink);
    opacity: 0.55;
  }
  .mini .f.sel::before {
    content: "";
    position: absolute;
    left: 0;
    top: 0;
    bottom: 0;
    width: 2px;
    background: var(--m-accent);
  }
  .mini .list {
    display: flex;
    flex-direction: column;
    background: var(--m-bg);
    border-right: 1px solid var(--m-edge);
  }
  .mini .row {
    position: relative;
    flex: none;
    height: 22%;
    padding: 5px 6px 0 8px;
    border-bottom: 1px solid var(--m-divider);
  }
  .mini .row b,
  .mini .row em {
    height: 3px;
    border-radius: 1px;
    background: var(--m-line);
  }
  .mini .row b {
    width: 55%;
    margin-bottom: 4px;
    background: var(--m-ink);
    opacity: 0.45;
  }
  .mini .row em {
    width: 80%;
  }
  .mini .row.unread b {
    opacity: 0.9;
  }
  .mini .row.unread::before {
    content: "";
    position: absolute;
    left: 0;
    top: 0;
    bottom: 0;
    width: 2px;
    background: var(--m-accent);
  }
  .mini .row.sel {
    background: var(--m-sel);
  }
  .mini .rp {
    display: flex;
    flex-direction: column;
    gap: 5px;
    padding: 6px 8px;
    background: var(--m-bg);
  }
  .mini .subj {
    font: 600 13px/1 var(--m-head);
    color: var(--m-ink);
    letter-spacing: -0.01em;
    margin-bottom: 2px;
  }
  .mini .ln {
    height: 3px;
    border-radius: 1px;
    background: var(--m-line);
  }
  .mini .ln.short {
    width: 60%;
  }
  .mini .stat {
    flex: none;
    height: 5%;
    background: var(--m-status);
    border-top: 1px solid var(--m-edge);
  }

  /* Classic: the Office blue strip, square edges, full-height selection bars. */
  .mini.classic {
    --m-strip: #0f6cbd;
    --m-strip-fg: #ffffff;
    --m-ribbon: #f5f5f5;
    --m-pane: #fafafa;
    --m-bg: #ffffff;
    --m-sel: #cce4f7;
    --m-accent: #0f6cbd;
    --m-icon: #0f6cbd;
    --m-ink: #1f1f1f;
    --m-line: #d2d2d2;
    --m-edge: #dadada;
    --m-divider: #ececec;
    --m-status: #f2f2f2;
    --m-head: "Segoe UI Variable Display", "Segoe UI", system-ui, sans-serif;
  }
  .mini.classic .subj {
    font-weight: 300;
    letter-spacing: 0;
  }
  :global(:root[data-theme="dark"]) .mini.classic {
    --m-strip: #1b1b1b;
    --m-strip-fg: #f2f2f2;
    --m-ribbon: #2b2b2b;
    --m-pane: #252525;
    --m-bg: #1f1f1f;
    --m-sel: #23415f;
    --m-accent: #6cb4f7;
    --m-icon: #6cb4f7;
    --m-ink: #f0f0f0;
    --m-line: #4d4d4d;
    --m-edge: #3a3a3a;
    --m-divider: #303030;
    --m-status: #252525;
  }

  /* Fluent: one tinted backdrop; the ribbon and panes are rounded cards with gutters. */
  .mini.fluent {
    --r: 3px;
    --m-strip: #eceff4;
    --m-strip-fg: #3a3a3a;
    --m-ribbon: #ffffff;
    --m-pane: #eceff4;
    --m-bg: #ffffff;
    --m-sel: #d7e6f8;
    --m-accent: #0f6cbd;
    --m-icon: #0f6cbd;
    --m-ink: #1a1a1a;
    --m-line: #d3d8de;
    --m-edge: #e1e4e9;
    --m-divider: #edeff2;
    --m-card: 0 0 1px rgba(0, 0, 0, 0.22), 0 1px 2px rgba(0, 0, 0, 0.08);
    --m-head: "Segoe UI Variable Display", "Segoe UI", system-ui, sans-serif;
    gap: 3px;
    padding-bottom: 4px;
  }
  :global(:root[data-theme="dark"]) .mini.fluent {
    --m-strip: #1c1f24;
    --m-strip-fg: #c9ccd1;
    --m-ribbon: #272a30;
    --m-pane: #1c1f24;
    --m-bg: #272a30;
    --m-sel: #1f3a57;
    --m-accent: #6cb2f7;
    --m-icon: #6cb2f7;
    --m-ink: #f3f3f3;
    --m-line: #4c5159;
    --m-edge: #363a41;
    --m-divider: #31353b;
    --m-card: 0 0 1px rgba(0, 0, 0, 0.7), 0 1px 2px rgba(0, 0, 0, 0.4);
  }
  .mini.fluent .tabs {
    height: 11%;
    align-items: center;
  }
  .mini.fluent :is(.tab, .file) {
    align-self: center;
    margin: 0;
    opacity: 0.35;
  }
  .mini.fluent .file {
    background: var(--m-accent);
    opacity: 0.9;
  }
  .mini.fluent .tab.on {
    height: 30%;
    border-radius: 1px;
    background: var(--m-strip-fg);
    opacity: 0.85;
    box-shadow: 0 3px 0 -0.5px var(--m-accent);
  }
  .mini.fluent .rib {
    margin: 0 4px;
    border: 0;
    border-radius: 4px;
    box-shadow: var(--m-card);
  }
  .mini.fluent .body {
    gap: 3px;
    padding-right: 4px;
  }
  .mini.fluent .fp {
    border: 0;
    padding-top: 3px;
  }
  .mini.fluent .f.sel::before {
    top: 25%;
    bottom: 25%;
    border-radius: 1px;
  }
  .mini.fluent :is(.list, .rp) {
    border: 0;
    border-radius: 4px;
    box-shadow: var(--m-card);
  }
  .mini.fluent .list {
    padding: 2px;
  }
  .mini.fluent .row {
    border-radius: 3px;
    border-bottom-color: transparent;
  }
  .mini.fluent .row.unread::before {
    top: 30%;
    bottom: 30%;
    border-radius: 1px;
  }
  .mini.fluent .stat {
    display: none;
  }

  /* Otherworld: a slate frame top and bottom, slate blue accents, warm chalk panes. */
  .mini.otherworld {
    --r: 1.5px;
    --m-strip: #23262b;
    --m-strip-fg: #c9c3b8;
    --m-ribbon: #f7f4ee;
    --m-pane: #ece6db;
    --m-bg: #faf8f3;
    --m-sel: #dce6f0;
    --m-accent: #34597f;
    --m-icon: #34597f;
    --m-ink: #23262b;
    --m-line: #c2baab;
    --m-edge: #ddd6c9;
    --m-divider: #e6e0d4;
    --m-status: #23262b;
    /* The brand face (declared for every look, fetched on first use), else a system sans. */
    --m-head: "OL Inter Tight", "Segoe UI Variable Display", "Segoe UI", system-ui, sans-serif;
  }
  :global(:root[data-theme="dark"]) .mini.otherworld {
    --m-strip: #1e2124;
    --m-strip-fg: #a8a39a;
    --m-ribbon: #272a30;
    --m-pane: #202327;
    --m-bg: #23262b;
    --m-sel: #29343f;
    --m-accent: #6a92bc;
    --m-icon: #6a92bc;
    --m-ink: #f4f0e8;
    --m-line: #464a51;
    --m-edge: #33363c;
    --m-divider: #2c2f34;
    --m-status: #1e2124;
  }
  .mini.otherworld .tab.on {
    box-shadow: inset 0 1.5px 0 var(--m-accent);
  }
  .mini.otherworld .stat {
    height: 7%;
    border: 0;
  }
  /* Touch (styles/touch.css): 48px theme buttons. */
  :global(:root.touch) .theme {
    flex-wrap: wrap;
    gap: 8px 14px;
  }
  :global(:root.touch) .seg button {
    height: var(--touch-target);
    padding: 0 16px;
    border-radius: 5px;
  }
</style>
