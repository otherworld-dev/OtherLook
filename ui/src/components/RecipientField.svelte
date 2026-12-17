<script lang="ts">
  // One To / Cc / Bcc line: resolved recipients as chips plus a text input with
  // autocomplete from suggest_addresses. Enter, Tab, ; and , commit what's typed;
  // pasting a list splits it into chips; Backspace on an empty input removes the last
  // chip; double-click a chip to edit it.
  import * as api from "../lib/api";
  import type { Address } from "../lib/types";
  import { formatAddress, hasSeparator, isValidEmail, looksComplete, parseAddress, parseAddressList, splitAddressText } from "../lib/compose";
  import { initials, personaColor } from "../lib/format";

  let {
    list = $bindable([]),
    label,
    disabled = false,
    onchange,
  }: {
    list: Address[];
    label: string;
    disabled?: boolean;
    onchange?: () => void;
  } = $props();

  let input = $state<HTMLInputElement | null>(null);
  let text = $state("");
  let suggestions = $state<Address[]>([]);
  let active = $state(-1);
  let open = $state(false);
  /** Where an edited chip goes back when committed. */
  let editAt: number | null = null;
  let timer: ReturnType<typeof setTimeout> | null = null;
  let token = 0;

  const listId = `ac-${Math.random().toString(36).slice(2, 8)}`;

  function closeDrop() {
    open = false;
    active = -1;
    suggestions = [];
    token++;
    if (timer) clearTimeout(timer);
  }

  function add(addrs: Address[]) {
    if (!addrs.length) return;
    const next = [...list];
    let at = editAt ?? next.length;
    for (const a of addrs) {
      const email = a.email.trim();
      if (!email) continue;
      if (next.some((x) => x.email.toLowerCase() === email.toLowerCase())) continue;
      next.splice(at++, 0, { name: a.name?.trim() || null, email });
    }
    editAt = null;
    list = next;
    onchange?.();
  }

  /** Commit whatever is typed (also called by the composer before send/save). */
  export function commit() {
    const t = text.trim();
    closeDrop();
    text = "";
    if (t) add(parseAddressList(t));
    else editAt = null;
  }

  export function focus() {
    input?.focus();
  }

  export function pending() {
    return text.trim().length > 0;
  }

  /** Mock/screenshot helper: type into the field as if the user had. */
  export function typeText(t: string) {
    input?.focus();
    text = t;
    onInput();
  }

  function choose(a: Address) {
    closeDrop();
    text = "";
    add([a]);
    input?.focus();
  }

  function onInput() {
    if (timer) clearTimeout(timer);
    const q = text.trim();
    if (!q || hasSeparator(text)) {
      if (hasSeparator(text)) {
        // Typed or dropped a separator mid-text: commit all but the trailing fragment.
        const parts = splitAddressText(text);
        const endsWithSep = /[;,\n]\s*$/.test(text);
        const keep = endsWithSep ? "" : (parts.pop() ?? "");
        add(parts.map(parseAddress));
        text = keep;
      }
      closeDrop();
      return;
    }
    const mine = ++token;
    timer = setTimeout(async () => {
      try {
        const res = await api.suggestAddresses(q);
        if (mine !== token) return;
        const have = new Set(list.map((x) => x.email.toLowerCase()));
        suggestions = res.filter((x) => !have.has(x.email.toLowerCase())).slice(0, 8);
        open = suggestions.length > 0;
        active = open && !looksComplete(q) ? 0 : -1;
      } catch {
        if (mine === token) closeDrop();
      }
    }, 120);
  }

  function inQuotesOrAngle(t: string) {
    const quotes = (t.match(/"/g) ?? []).length % 2 === 1;
    const angle = t.lastIndexOf("<") > t.lastIndexOf(">");
    return quotes || angle;
  }

  function onKey(e: KeyboardEvent) {
    if (open && suggestions.length) {
      if (e.key === "ArrowDown") {
        e.preventDefault();
        active = (active + 1) % suggestions.length;
        return;
      }
      if (e.key === "ArrowUp") {
        e.preventDefault();
        active = active <= 0 ? suggestions.length - 1 : active - 1;
        return;
      }
      if (e.key === "Escape") {
        e.preventDefault();
        e.stopPropagation();
        closeDrop();
        return;
      }
    }
    const pick = open && active >= 0 ? suggestions[active] : null;
    if (e.key === "Enter") {
      e.preventDefault();
      if (pick) choose(pick);
      else commit();
      return;
    }
    if (e.key === "Tab" && text.trim()) {
      // Resolve, then let focus move on to the next field as Outlook does.
      if (pick) {
        closeDrop();
        text = "";
        add([pick]);
      } else commit();
      return;
    }
    if ((e.key === ";" || e.key === ",") && text.trim() && !inQuotesOrAngle(text)) {
      e.preventDefault();
      if (pick) choose(pick);
      else commit();
      return;
    }
    if (e.key === "Backspace" && !text && list.length && input?.selectionStart === 0) {
      e.preventDefault();
      list = list.slice(0, -1);
      onchange?.();
    }
  }

  function onPaste(e: ClipboardEvent) {
    const t = e.clipboardData?.getData("text") ?? "";
    if (!t.trim()) return;
    const single = parseAddress(t);
    if (hasSeparator(t) || (!text && isValidEmail(single.email) && t.includes("@"))) {
      e.preventDefault();
      const before = text;
      text = "";
      closeDrop();
      add(parseAddressList(before + t));
    }
  }

  function onBlur() {
    // A click in the dropdown keeps focus (mousedown is prevented), so this is a real leave.
    if (text.trim()) commit();
    else closeDrop();
  }

  function remove(i: number) {
    list = list.filter((_, j) => j !== i);
    onchange?.();
    input?.focus();
  }

  function edit(i: number) {
    if (disabled) return;
    if (text.trim()) commit();
    const a = list[i];
    list = list.filter((_, j) => j !== i);
    editAt = i;
    text = formatAddress(a);
    onchange?.();
    queueMicrotask(() => {
      input?.focus();
      input?.select();
    });
  }

  function onFieldDown(e: MouseEvent) {
    if (e.target === e.currentTarget) {
      e.preventDefault();
      input?.focus();
    }
  }

  /** Split text around the typed prefix, preferring a word start ("s" bolds Sample, not the s in Casey). */
  function hit(text: string, q: string): [string, string, string] | null {
    if (!q) return null;
    const lower = text.toLowerCase();
    const ql = q.toLowerCase();
    let i = -1;
    for (let at = lower.indexOf(ql); at >= 0; at = lower.indexOf(ql, at + 1)) {
      if (at === 0 || " .@_-".includes(lower[at - 1])) {
        i = at;
        break;
      }
    }
    if (i < 0) return null;
    return [text.slice(0, i), text.slice(i, i + q.length), text.slice(i + q.length)];
  }
</script>

<div class="rf" class:disabled role="presentation" onmousedown={onFieldDown}>
  {#each list as a, i (a.email + i)}
    {@const ok = isValidEmail(a.email)}
    <span
      class="chip"
      class:bad={!ok}
      title={ok ? formatAddress(a) : `${a.email} isn't a valid email address. Double-click to edit it.`}
      role="button"
      tabindex="-1"
      ondblclick={() => edit(i)}
    >
      <span class="cname">{ok ? a.name || a.email : a.email}</span>
      {#if !disabled}
        <button class="cx" tabindex="-1" title="Remove {a.name || a.email}" aria-label="Remove {a.name || a.email}" onmousedown={(e) => e.preventDefault()} onclick={() => remove(i)}>
          <svg viewBox="0 0 10 10" width="8" height="8" aria-hidden="true"><path d="M1.5 1.5l7 7M8.5 1.5l-7 7" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" /></svg>
        </button>
      {/if}
    </span>
  {/each}
  <input
    bind:this={input}
    bind:value={text}
    {disabled}
    aria-label={label}
    role="combobox"
    aria-expanded={open}
    aria-controls={listId}
    aria-autocomplete="list"
    aria-activedescendant={open && active >= 0 ? `${listId}-${active}` : undefined}
    autocomplete="off"
    spellcheck="false"
    oninput={onInput}
    onkeydown={onKey}
    onpaste={onPaste}
    onblur={onBlur}
  />

  {#if open && suggestions.length}
    <ul class="drop" id={listId} role="listbox" data-popup>
      {#each suggestions as s, i (s.email)}
        {@const q = text.trim()}
        {@const nameHit = s.name ? hit(s.name, q) : null}
        {@const mailHit = nameHit ? null : hit(s.email, q)}
        <!-- Keyboard choice happens in the combobox input (Up/Down/Enter/Tab). -->
        <!-- svelte-ignore a11y_click_events_have_key_events -->
        <li
          id="{listId}-{i}"
          role="option"
          aria-selected={i === active}
          class:on={i === active}
          onmousedown={(e) => e.preventDefault()}
          onmouseenter={() => (active = i)}
          onclick={() => choose(s)}
        >
          <span class="avatar" style="width:28px;height:28px;font-size:11px;background:{personaColor(s.email)}">{initials(s.name, s.email)}</span>
          <span class="st">
            {#if s.name}
              <span class="sn">{#if nameHit}{nameHit[0]}<b>{nameHit[1]}</b>{nameHit[2]}{:else}{s.name}{/if}</span>
              <span class="se">{#if mailHit}{mailHit[0]}<b>{mailHit[1]}</b>{mailHit[2]}{:else}{s.email}{/if}</span>
            {:else}
              <span class="sn">{#if mailHit}{mailHit[0]}<b>{mailHit[1]}</b>{mailHit[2]}{:else}{s.email}{/if}</span>
            {/if}
          </span>
        </li>
      {/each}
    </ul>
  {/if}
</div>

<style>
  .rf {
    position: relative;
    flex: 1;
    min-width: 0;
    min-height: 28px;
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 3px 4px;
    padding: 2px 4px;
    border-bottom: 1px solid var(--border);
    cursor: text;
  }
  .rf:focus-within {
    border-bottom-color: var(--accent);
    box-shadow: 0 1px 0 var(--accent);
  }
  .rf.disabled {
    cursor: default;
  }
  input {
    flex: 1;
    min-width: 80px;
    height: 23px;
    border: 0;
    outline: none;
    background: none;
    padding: 0 2px;
    font-size: 13px;
  }
  .chip {
    display: inline-flex;
    align-items: center;
    gap: 2px;
    max-width: 100%;
    height: 22px;
    padding: 0 3px 0 8px;
    border-radius: 11px;
    background: var(--bg-sunken);
    border: 1px solid var(--border);
    font-size: 12.5px;
    color: var(--fg);
    cursor: default;
  }
  .chip:hover {
    background: var(--hover);
    border-color: var(--border-strong);
  }
  .cname {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .chip.bad {
    background: none;
    border-color: transparent;
    padding-left: 2px;
    color: var(--danger);
  }
  .chip.bad .cname {
    text-decoration: underline wavy var(--danger);
    text-decoration-skip-ink: none;
    text-underline-offset: 3px;
  }
  .cx {
    width: 16px;
    height: 16px;
    border: 0;
    border-radius: 50%;
    background: none;
    color: var(--fg-3);
    display: inline-flex;
    align-items: center;
    justify-content: center;
    padding: 0;
    opacity: 0;
  }
  .chip:hover .cx {
    opacity: 1;
  }
  .cx:hover {
    background: var(--press);
    color: var(--fg);
  }

  .drop {
    position: absolute;
    z-index: 50;
    top: calc(100% + 2px);
    left: 0;
    min-width: 340px;
    max-width: 480px;
    margin: 0;
    padding: 4px;
    list-style: none;
    background: var(--menu-bg);
    border: 1px solid var(--border);
    border-radius: var(--r-lg);
    box-shadow: var(--shadow-menu);
    animation: pop 0.1s ease-out;
  }
  @keyframes pop {
    from {
      opacity: 0;
      transform: translateY(-3px);
    }
  }
  .drop li {
    display: flex;
    align-items: center;
    gap: 10px;
    padding: 5px 10px 5px 6px;
    border-radius: var(--r);
  }
  .drop li.on {
    background: var(--sel);
  }
  .st {
    display: flex;
    flex-direction: column;
    min-width: 0;
    line-height: 1.25;
  }
  .sn,
  .se {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .sn b,
  .se b {
    font-weight: 700;
  }
  .se b {
    color: var(--fg-2);
  }
  .se {
    font-size: 12px;
    color: var(--fg-3);
  }

  /* Phone layout (styles/touch.css): a 48px row, and chips whose transparent border makes
     them 48px targets round a 36px pill, with the remove button always showing. */
  :global(:root.phone) .rf {
    min-height: 49px;
    gap: 0 2px;
    padding: 0 2px;
  }
  :global(:root.phone) input {
    height: var(--touch-target);
    font-size: var(--touch-text);
  }
  :global(:root.phone) .chip {
    height: var(--touch-target);
    padding: 0 0 0 10px;
    border: 6px solid transparent;
    border-radius: 24px;
    background-clip: padding-box;
    box-shadow: inset 0 0 0 1px var(--border);
    font-size: var(--touch-text-2);
  }
  :global(:root.phone) .chip.bad {
    box-shadow: none;
  }
  :global(:root.phone) .cx {
    width: var(--touch-target);
    height: var(--touch-target);
    margin: -6px -12px -6px -6px;
    opacity: 1;
  }
  :global(:root.phone) .cx svg {
    width: 10px;
    height: 10px;
  }
  :global(:root.phone) .drop {
    min-width: 0;
    right: 0;
  }
  :global(:root.phone) .drop li {
    min-height: 56px;
    gap: 12px;
    padding: 6px 12px 6px 8px;
  }
  :global(:root.phone) .se {
    font-size: var(--touch-text-2);
  }
</style>
