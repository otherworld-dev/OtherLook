<script lang="ts">
  // Outlook's Business Card view: the contacts as a grid of cards. Virtualised: only the
  // rows of cards in view (and a few either side) are in the page, so thousands of contacts
  // scroll smoothly; photos load as their cards come on screen.
  import Gwyn from "../Gwyn.svelte";
  import { app } from "../../lib/stores.svelte";
  import { letterOf, people } from "../../lib/people.svelte";
  import { personaColor } from "../../lib/format";
  import type { ContactSummary } from "../../lib/types-dav";
  import Icon from "../Icon.svelte";
  import ContactAvatar from "./ContactAvatar.svelte";

  const MIN_W = 264;
  const MAX_W = 340;
  const CARD_H = 142;
  const GAP = 12;
  const PAD = 14;
  const OVERSCAN = 2;
  const LETTERS = ["#", ..."ABCDEFGHIJKLMNOPQRSTUVWXYZ"];

  let viewport = $state<HTMLDivElement | null>(null);
  let width = $state(900);
  let height = $state(600);
  let scrollTop = $state(0);

  const list = $derived(people.shown);
  const cols = $derived(Math.max(1, Math.floor((width - 2 * PAD + GAP) / (MIN_W + GAP))));
  /** Cards stretch to fill the row, up to a business card's proportions. */
  const CARD_W = $derived(Math.max(MIN_W, Math.min(MAX_W, Math.floor((width - 2 * PAD - (cols - 1) * GAP) / cols))));
  const rowsCount = $derived(Math.ceil(list.length / cols));
  const rowH = CARD_H + GAP;
  const total = $derived(rowsCount ? PAD * 2 + rowsCount * rowH - GAP : 0);
  const firstRow = $derived(Math.max(0, Math.floor((scrollTop - PAD) / rowH) - OVERSCAN));
  const lastRow = $derived(Math.min(rowsCount, Math.ceil((scrollTop + height) / rowH) + OVERSCAN));
  const visible = $derived(list.slice(firstRow * cols, lastRow * cols).map((c, i) => ({ c, i: firstRow * cols + i })));
  const present = $derived(new Set(list.map(letterOf)));
  /** The letter of the first card in view, highlighted in the index strip. */
  const atLetter = $derived.by(() => {
    const c = list[Math.min(list.length - 1, Math.max(0, Math.floor((scrollTop - PAD) / rowH)) * cols)];
    return c ? letterOf(c) : "";
  });

  const pos = (i: number) => ({ x: PAD + (i % cols) * (CARD_W + GAP), y: PAD + Math.floor(i / cols) * rowH });

  function ensureVisible(id: number | null) {
    if (id == null || !viewport) return;
    const i = list.findIndex((c) => c.id === id);
    if (i < 0) return;
    const { y } = pos(i);
    const vt = viewport.scrollTop;
    if (y < vt) viewport.scrollTop = Math.max(0, y - PAD);
    else if (y + CARD_H > vt + height) viewport.scrollTop = y + CARD_H - height + PAD;
  }

  function step(d: number) {
    if (!list.length) return;
    const i = list.findIndex((c) => c.id === people.selectedId);
    const j = Math.max(0, Math.min(list.length - 1, (i < 0 ? 0 : i) + d));
    people.selectedId = list[j].id;
    ensureVisible(people.selectedId);
  }

  function jump(letter: string) {
    const k = LETTERS.indexOf(letter);
    const i = list.findIndex((c) => LETTERS.indexOf(letterOf(c)) >= k);
    if (!viewport) return;
    if (i < 0) return void (viewport.scrollTop = total);
    viewport.scrollTop = pos(i).y - PAD;
    people.selectedId = list[i].id;
  }

  function onKey(e: KeyboardEvent) {
    const page = Math.max(1, Math.floor(height / rowH)) * cols;
    const go = (d: number) => {
      e.preventDefault();
      step(d);
    };
    switch (e.key) {
      case "ArrowRight":
        return go(1);
      case "ArrowLeft":
        return go(-1);
      case "ArrowDown":
        return go(cols);
      case "ArrowUp":
        return go(-cols);
      case "PageDown":
        return go(page);
      case "PageUp":
        return go(-page);
      case "Home":
        return go(-1e9);
      case "End":
        return go(1e9);
      case "Enter":
        e.preventDefault();
        if (people.current && !people.isReadOnly(people.current.collectionId)) void people.edit();
        return;
      case "Delete":
        e.preventDefault();
        people.confirmDelete();
        return;
    }
    if (e.key.length === 1 && /[a-z]/i.test(e.key) && !e.ctrlKey && !e.metaKey && !e.altKey) {
      e.preventDefault();
      jump(e.key.toUpperCase());
    }
  }

  function menu(e: MouseEvent, c: ContactSummary) {
    e.preventDefault();
    people.selectedId = c.id;
    const ro = people.isReadOnly(c.collectionId);
    const g = people.group;
    app.openMenu(e.clientX, e.clientY, [
      { label: "Email", icon: "mailNew", disabled: !c.email, action: () => c.email && people.email([{ name: c.displayName, email: c.email }]) },
      { label: ro ? "Open (read-only)" : "Edit Contact", icon: "drafts", shortcut: "Enter", disabled: ro, action: () => void people.edit(c.id) },
      ...(g ? [{ label: `Remove from ${g}`, icon: "people", disabled: ro, action: () => void people.removeFromGroup([c.id], g) }] : []),
      { separator: true },
      { label: "Delete", icon: "delete", shortcut: "Delete", disabled: ro, danger: true, action: () => people.confirmDelete(c.id) },
    ]);
  }

  $effect(() => {
    const id = people.selectedId;
    queueMicrotask(() => ensureVisible(id));
  });
</script>

<div class="bcv">
  <div
    class="vp"
    bind:this={viewport}
    bind:clientWidth={width}
    bind:clientHeight={height}
    onscroll={(e) => (scrollTop = e.currentTarget.scrollTop)}
    onkeydown={onKey}
    role="listbox"
    tabindex="0"
    aria-label="Business cards"
    aria-activedescendant={people.selectedId != null ? `bcard-${people.selectedId}` : undefined}
  >
    <div class="spacer" style="height:{total}px">
      {#each visible as { c, i } (c.id)}
        {@const p = pos(i)}
        {@const ro = people.isReadOnly(c.collectionId)}
        <!-- svelte-ignore a11y_click_events_have_key_events -->
        <div
          id="bcard-{c.id}"
          class="card"
          class:sel={people.selectedId === c.id}
          style="left:{p.x}px;top:{p.y}px;width:{CARD_W}px;height:{CARD_H}px;--band:{personaColor(c.email || c.displayName)}"
          role="option"
          tabindex="-1"
          aria-selected={people.selectedId === c.id}
          draggable="true"
          ondragstart={(e) => people.dragStart(e, c)}
          onclick={() => (people.selectedId = c.id)}
          ondblclick={() => !ro && void people.edit(c.id)}
          oncontextmenu={(e) => menu(e, c)}
        >
          <div class="band"></div>
          <div class="txt">
            <div class="nm">{c.displayName}</div>
            {#if c.organization}<div class="co">{c.organization}</div>{/if}
            {#if c.title}<div class="ti">{c.title}</div>{/if}
            <div class="lines">
              {#if c.phone}<div class="ln"><Icon name="phone" size={12} /><span>{c.phone}</span></div>{/if}
              {#if c.email}<div class="ln"><Icon name="mail" size={12} /><span>{c.email}</span></div>{/if}
            </div>
          </div>
          <div class="ph"><ContactAvatar id={c.id} name={c.displayName} email={c.email} hasPhoto={c.hasPhoto} size={54} square /></div>
        </div>
      {/each}
    </div>
    {#if !list.length && !people.loading}
      <div class="none">
        <Gwyn size={48} />
        <span>{#if people.query}No contacts match “{people.query}”.{:else if people.group}No one in {people.group} yet.{:else}No contacts to show. Tick an address book on the left, or add a contact.{/if}</span>
      </div>
    {/if}
  </div>
  <div class="az" role="navigation" aria-label="Jump to letter">
    {#each LETTERS as l}
      <button class:has={present.has(l)} class:at={atLetter === l} tabindex="-1" onclick={() => jump(l)}>{l === "#" ? "123" : l.toLowerCase()}</button>
    {/each}
  </div>
</div>

<style>
  .bcv {
    flex: 1;
    min-width: 0;
    min-height: 0;
    display: flex;
    background: var(--bg-pane);
  }
  .vp {
    flex: 1;
    min-width: 0;
    overflow-y: auto;
    position: relative;
    outline: none;
  }
  .spacer {
    position: relative;
  }
  .card {
    position: absolute;
    display: flex;
    gap: 10px;
    padding: 10px 10px 10px 0;
    background: var(--bg);
    border: 1px solid var(--border);
    border-radius: var(--r-sm);
    box-shadow: 0 1px 2px rgb(0 0 0 / 0.06);
    overflow: hidden;
    cursor: default;
  }
  .card:hover {
    border-color: var(--fg-4);
  }
  .card.sel {
    border-color: var(--accent);
    box-shadow: 0 0 0 1px var(--accent);
    background: var(--sel);
  }
  .vp:focus-visible .card.sel {
    outline: 1px dotted var(--focus-ring);
    outline-offset: 2px;
  }
  .band {
    flex: none;
    width: 6px;
    margin: -10px 0 -10px 0;
    background: var(--band);
  }
  .txt {
    flex: 1;
    min-width: 0;
    display: flex;
    flex-direction: column;
    gap: 1px;
  }
  .nm {
    font-weight: 700;
    font-size: 14px;
    color: var(--accent-text);
  }
  .co {
    font-weight: 600;
    font-size: 12.5px;
    color: var(--fg);
  }
  .ti {
    font-size: 12px;
    color: var(--fg-3);
  }
  .nm,
  .co,
  .ti,
  .ln span {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .lines {
    margin-top: auto;
    display: flex;
    flex-direction: column;
    gap: 2px;
  }
  .ln {
    display: flex;
    align-items: center;
    gap: 6px;
    min-width: 0;
    font-size: 12px;
    color: var(--fg-2);
  }
  .ln :global(.icon) {
    flex: none;
    color: var(--fg-4);
  }
  .ph {
    flex: none;
    align-self: flex-start;
  }
  .none {
    position: absolute;
    inset: 0 0 auto;
    display: flex;
    flex-direction: column;
    align-items: center;
    gap: 10px;
    padding: 28px 16px;
    text-align: center;
    color: var(--fg-3);
  }
  .az {
    flex: none;
    width: 30px;
    display: flex;
    flex-direction: column;
    padding: 4px 3px;
    overflow: hidden;
    border-left: 1px solid var(--divider);
    background: var(--bg-pane);
  }
  .az button {
    flex: 1 1 0;
    min-height: 14px;
    max-height: 24px;
    border: 0;
    border-radius: var(--r-sm);
    background: none;
    padding: 0;
    font-size: 11px;
    line-height: 1;
    color: var(--fg-4);
  }
  .az button:first-child {
    font-size: 9.5px;
  }
  .az button.has {
    color: var(--fg);
    font-weight: 600;
  }
  .az button.at {
    color: var(--accent-text);
    font-weight: 700;
  }
  .az button:hover {
    background: var(--hover);
    color: var(--fg);
  }
</style>
