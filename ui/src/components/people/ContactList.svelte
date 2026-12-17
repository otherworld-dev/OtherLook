<script lang="ts">
  import Gwyn from "../Gwyn.svelte";
  import { app } from "../../lib/stores.svelte";
  import { letterOf, people } from "../../lib/people.svelte";
  import type { ContactSummary } from "../../lib/types-dav";
  import Icon from "../Icon.svelte";
  import ContactAvatar from "./ContactAvatar.svelte";
  import { isAndroid, mobile } from "../../lib/mobile.svelte";

  type Row = { kind: "letter"; letter: string; top: number; h: number } | { kind: "c"; c: ContactSummary; top: number; h: number };

  const LETTERS = ["#", ..."ABCDEFGHIJKLMNOPQRSTUVWXYZ"];
  const list = $derived(people.view === "list");
  // The phone's rows are taller, for its bigger text and a finger.
  const H_LETTER = $derived(list ? 26 : mobile.active ? 36 : 30);
  const H_ROW = $derived(list ? 30 : mobile.active ? 64 : 54);
  const OVERSCAN = 8;

  let viewport = $state<HTMLDivElement | null>(null);
  let scrollTop = $state(0);
  let height = $state(600);
  let search = $state<HTMLInputElement | null>(null);

  const rows = $derived.by(() => {
    const out: Row[] = [];
    let top = 0;
    let last = "";
    for (const c of people.shown) {
      const l = letterOf(c);
      if (l !== last) {
        out.push({ kind: "letter", letter: l, top, h: H_LETTER });
        top += H_LETTER;
        last = l;
      }
      out.push({ kind: "c", c, top, h: H_ROW });
      top += H_ROW;
    }
    return { rows: out, total: top };
  });
  const present = $derived(new Set(rows.rows.filter((r) => r.kind === "letter").map((r) => (r as { letter: string }).letter)));

  /** First row whose bottom is below y (binary search; rows are sorted by top). */
  function rowAt(y: number) {
    const r = rows.rows;
    let lo = 0;
    let hi = r.length - 1;
    while (lo < hi) {
      const mid = (lo + hi) >> 1;
      if (r[mid].top + r[mid].h <= y) lo = mid + 1;
      else hi = mid;
    }
    return lo;
  }

  const slice = $derived.by(() => {
    const r = rows.rows;
    if (!r.length) return [];
    const a = Math.max(0, rowAt(scrollTop) - OVERSCAN);
    let b = rowAt(scrollTop + height);
    b = Math.min(r.length, b + OVERSCAN + 1);
    return r.slice(a, b);
  });

  /** The letter of the topmost visible row, highlighted in the index strip. */
  const atLetter = $derived.by(() => {
    const r = rows.rows;
    for (let i = rowAt(scrollTop); i >= 0; i--) {
      const x = r[i];
      if (x?.kind === "letter") return x.letter;
      if (x?.kind === "c") return letterOf(x.c);
    }
    return "";
  });

  function jump(letter: string) {
    const r = rows.rows;
    const i = LETTERS.indexOf(letter);
    const hit = r.find((x) => x.kind === "letter" && LETTERS.indexOf(x.letter) >= i);
    if (!viewport) return;
    viewport.scrollTop = hit ? hit.top : rows.total;
    const first = hit && r[r.indexOf(hit) + 1];
    if (first?.kind === "c") people.selectedId = first.c.id;
  }

  // A to Z by touch on a phone or Android: slide a finger along the strip, as letters too
  // small to tap one by one jump as it passes them. A mouse still clicks them.
  let scrubbing = false;
  function scrubAt(e: PointerEvent) {
    const b = document.elementFromPoint(e.clientX, e.clientY)?.closest<HTMLElement>(".az button");
    if (b?.dataset.l) jump(b.dataset.l);
  }
  function scrubStart(e: PointerEvent) {
    if (e.pointerType === "mouse" || !(mobile.active || isAndroid)) return;
    scrubbing = true;
    (e.currentTarget as Element).setPointerCapture(e.pointerId);
    scrubAt(e);
  }

  let centred = false;
  function ensureVisible(id: number | null) {
    if (id == null || !viewport) return;
    const row = rows.rows.find((x) => x.kind === "c" && x.c.id === id);
    if (!row) return;
    // The first time a selection is shown (opening People), put it a third of the way down.
    if (!centred) {
      centred = true;
      if (row.top > height - row.h) viewport.scrollTop = Math.max(0, row.top - height / 3);
      return;
    }
    const vt = viewport.scrollTop;
    if (row.top < vt + H_LETTER) viewport.scrollTop = Math.max(0, row.top - H_LETTER);
    else if (row.top + row.h > vt + height) viewport.scrollTop = row.top + row.h - height;
  }

  function onKey(e: KeyboardEvent) {
    const page = Math.max(1, Math.floor(height / H_ROW) - 1);
    const go = (d: number) => {
      e.preventDefault();
      people.step(d);
      ensureVisible(people.selectedId);
    };
    switch (e.key) {
      case "ArrowDown":
        return go(1);
      case "ArrowUp":
        return go(-1);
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
    // Typing a letter jumps there, like Outlook's lists.
    if (e.key.length === 1 && /[a-z]/i.test(e.key) && !e.ctrlKey && !e.metaKey && !e.altKey) {
      e.preventDefault();
      jump(e.key.toUpperCase());
    }
  }

  function onSearchKey(e: KeyboardEvent) {
    if (e.key === "Escape" && people.query) {
      e.preventDefault();
      e.stopPropagation();
      people.setQuery("");
    } else if (e.key === "ArrowDown" || e.key === "Enter") {
      e.preventDefault();
      if (people.current == null) people.step(0);
      viewport?.focus();
    }
  }

  function menu(e: MouseEvent, c: ContactSummary) {
    e.preventDefault();
    people.selectedId = c.id;
    const ro = people.isReadOnly(c.collectionId);
    app.openMenu(e.clientX, e.clientY, [
      { label: "Email", icon: "mailNew", disabled: !c.email, action: () => c.email && people.email([{ name: c.displayName, email: c.email }]) },
      { label: ro ? "Open (read-only)" : "Edit Contact", icon: "drafts", shortcut: "Enter", disabled: ro, action: () => void people.edit(c.id) },
      ...(people.group
        ? [{ label: `Remove from ${people.group}`, icon: "people", disabled: ro, action: () => people.group && void people.removeFromGroup([c.id], people.group) }]
        : []),
      {
        label: "Copy Email Address",
        icon: "link",
        disabled: !c.email,
        action: () => c.email && void navigator.clipboard?.writeText(c.email).catch(() => {}),
      },
      { separator: true },
      { label: "Delete", icon: "delete", shortcut: "Delete", disabled: ro, danger: true, action: () => people.confirmDelete(c.id) },
    ]);
  }

  // Keep the selection in view when it changes from outside (search, delete, a new contact).
  $effect(() => {
    const id = people.selectedId;
    queueMicrotask(() => ensureVisible(id));
  });
</script>

<div class="clist" class:list>
  <div class="bar">
    <label class="search">
      <Icon name="search" size={14} />
      <input
        bind:this={search}
        value={people.query}
        oninput={(e) => people.setQuery(e.currentTarget.value)}
        onkeydown={onSearchKey}
        placeholder="Search Contacts"
        aria-label="Search contacts"
        spellcheck="false"
      />
      {#if people.query}
        <button class="clear" title="Clear search (Esc)" onclick={() => (people.setQuery(""), search?.focus())}><Icon name="close" size={12} /></button>
      {/if}
    </label>
  </div>

  {#if list}
    <div class="th" role="row">
      <span></span>
      <span>Full Name</span>
      <span>Job Title</span>
      <span>Company</span>
      <span>Email</span>
      <span>Phone</span>
    </div>
  {/if}

  <div class="body">
    <div
      class="vp"
      bind:this={viewport}
      bind:clientHeight={height}
      onscroll={(e) => (scrollTop = e.currentTarget.scrollTop)}
      onkeydown={onKey}
      role="listbox"
      tabindex="0"
      aria-label="Contacts"
      aria-activedescendant={people.selectedId != null ? `contact-${people.selectedId}` : undefined}
    >
      <div class="spacer" style="height:{rows.total}px">
        {#each slice as r (r.kind === "letter" ? `L${r.letter}` : r.c.id)}
          {#if r.kind === "letter"}
            <div class="letter" style="top:{r.top}px;height:{r.h}px">{r.letter}</div>
          {:else}
            {@const c = r.c}
            <!-- svelte-ignore a11y_click_events_have_key_events -->
            <div
              id="contact-{c.id}"
              class="row"
              class:sel={people.selectedId === c.id}
              style="top:{r.top}px;height:{r.h}px"
              role="option"
              tabindex="-1"
              aria-selected={people.selectedId === c.id}
              draggable="true"
              ondragstart={(e) => people.dragStart(e, c)}
              onclick={() => (people.selectedId = c.id)}
              ondblclick={() => !people.isReadOnly(c.collectionId) && void people.edit(c.id)}
              oncontextmenu={(e) => menu(e, c)}
            >
              {#if list}
                <span class="ic"><ContactAvatar id={c.id} name={c.displayName} email={c.email} hasPhoto={c.hasPhoto} size={22} /></span>
                <span class="cell strong">{c.displayName}</span>
                <span class="cell">{c.title ?? ""}</span>
                <span class="cell">{c.organization ?? ""}</span>
                <span class="cell">{c.email ?? ""}</span>
                <span class="cell num">{c.phone ?? ""}</span>
              {:else}
                <ContactAvatar id={c.id} name={c.displayName} email={c.email} hasPhoto={c.hasPhoto} size={mobile.active ? 40 : 36} />
                <span class="pi">
                  <span class="pn">{c.displayName}</span>
                  <span class="po">{c.title && c.organization ? `${c.title}, ${c.organization}` : (c.organization ?? c.title ?? c.email ?? "")}</span>
                </span>
              {/if}
            </div>
          {/if}
        {/each}
      </div>
      {#if !rows.rows.length && !people.loading}
        <div class="none">
          <Gwyn size={48} />
          <span>{#if people.query}No contacts match “{people.query}”.{:else if people.group}No one in {people.group} yet.{:else}No contacts to show. Tick an address book on the left, or add a contact.{/if}</span>
        </div>
      {/if}
    </div>

    <div
      class="az"
      role="navigation"
      aria-label="Jump to letter"
      onpointerdown={scrubStart}
      onpointermove={(e) => scrubbing && scrubAt(e)}
      onpointerup={() => (scrubbing = false)}
      onpointercancel={() => (scrubbing = false)}
    >
      {#each LETTERS as l}
        <button class:has={present.has(l)} class:at={atLetter === l} tabindex="-1" data-l={l} onclick={() => jump(l)}>{l === "#" ? "123" : l.toLowerCase()}</button>
      {/each}
    </div>
  </div>
</div>

<style>
  .clist {
    height: 100%;
    display: flex;
    flex-direction: column;
    min-width: 0;
  }
  .bar {
    flex: none;
    padding: 8px 10px 6px;
  }
  .search {
    display: flex;
    align-items: center;
    gap: 8px;
    height: 30px;
    padding: 0 4px 0 10px;
    border: 1px solid var(--input-border);
    border-radius: var(--r);
    color: var(--fg-3);
    background: var(--bg-input);
  }
  .search:focus-within {
    border-color: var(--accent);
  }
  .search input {
    flex: 1;
    min-width: 0;
    border: 0;
    outline: none;
    background: none;
    color: var(--fg);
  }
  .search input::placeholder {
    color: var(--fg-4);
  }
  .clear {
    width: 22px;
    height: 22px;
    border: 0;
    border-radius: var(--r-sm);
    background: none;
    color: var(--fg-3);
    display: flex;
    align-items: center;
    justify-content: center;
  }
  .clear:hover {
    background: var(--hover);
  }

  .body {
    flex: 1;
    min-height: 0;
    display: flex;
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
  .letter,
  .row {
    position: absolute;
    left: 0;
    right: 0;
  }
  .letter {
    display: flex;
    align-items: flex-end;
    padding: 0 14px 4px;
    color: var(--accent-text);
    font-weight: 600;
    font-size: 13px;
    border-bottom: 1px solid var(--divider);
  }
  .list .letter {
    font-size: 12px;
    padding-bottom: 3px;
    background: var(--bg-pane);
  }
  .row {
    display: flex;
    align-items: center;
    gap: 10px;
    padding: 0 12px 0 14px;
    color: var(--fg);
  }
  .row:hover {
    background: var(--hover);
  }
  .row.sel {
    background: var(--sel);
  }
  .vp:focus-visible .row.sel {
    box-shadow: inset 0 0 0 1px var(--focus-ring);
  }
  .pi {
    display: flex;
    flex-direction: column;
    min-width: 0;
  }
  .pn {
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .po {
    font-size: 12px;
    color: var(--fg-3);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  /* List view: a table with fixed columns. */
  .th,
  .list .row {
    display: grid;
    grid-template-columns: 26px minmax(130px, 1.2fr) minmax(90px, 1fr) minmax(90px, 1fr) minmax(140px, 1.4fr) 112px;
    column-gap: 10px;
    align-items: center;
  }
  .th {
    flex: none;
    height: 28px;
    padding: 0 34px 0 14px;
    border-top: 1px solid var(--divider);
    border-bottom: 1px solid var(--border);
    color: var(--fg-3);
    font-size: 12px;
  }
  .list .row {
    border-bottom: 1px solid var(--divider);
  }
  .ic {
    display: flex;
  }
  .cell {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    color: var(--fg-2);
    font-size: 12.5px;
  }
  .cell.strong {
    color: var(--fg);
    font-size: 13px;
  }
  .num {
    font-variant-numeric: tabular-nums;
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
    line-height: 1.5;
  }

  .az {
    flex: none;
    width: 30px;
    display: flex;
    flex-direction: column;
    align-items: stretch;
    padding: 4px 3px;
    gap: 0;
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
    letter-spacing: -0.02em;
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

  /* Phone layout (styles/touch.css): a full-height search bar, phone-sized rows and text, and
     an A to Z strip a finger slides along (see scrubStart). */
  :global(:root.phone) .bar {
    padding: 8px 12px 4px;
  }
  :global(:root.phone) .search {
    height: calc(var(--touch-target) + 2px);
    gap: 10px;
    padding: 0 0 0 14px;
    border-radius: 24px;
  }
  :global(:root.phone) .search > :global(.icon) {
    width: 20px;
    height: 20px;
  }
  :global(:root.phone) .search input {
    align-self: stretch;
    font-size: var(--touch-text);
  }
  :global(:root.phone) .clear {
    width: var(--touch-target);
    height: var(--touch-target);
    border-radius: 24px;
  }
  :global(:root.phone) .letter {
    padding: 0 16px 6px;
    font-size: var(--touch-text-2);
  }
  :global(:root.phone) .row {
    gap: 14px;
    padding: 0 12px 0 16px;
  }
  :global(:root.phone) .pi {
    gap: 2px;
  }
  :global(:root.phone) .pn {
    font-size: var(--touch-text);
  }
  :global(:root.phone) .po {
    font-size: var(--touch-text-2);
  }
  :global(:root.phone) .az {
    width: calc(var(--touch-target) + 1px);
    padding: 4px 0;
    touch-action: none;
  }
  :global(:root.phone) .az button {
    max-height: 28px;
    font-size: 13px;
  }
  :global(:root.phone) .az button:first-child {
    font-size: var(--touch-text-3);
  }
</style>
