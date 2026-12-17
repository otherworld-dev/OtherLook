<script lang="ts">
  import Icon from "./Icon.svelte";
  import { cleanHtml, stripRemoteImages } from "../lib/compose";
  import { FONTS } from "../lib/signatureDesign";
  import { MAX_PICTURE_BYTES, pickPictureFile, scalePicture } from "../lib/picture";

  // Rich-text box. Small with its own toolbar for signatures and templates; the composer
  // uses it bare (`fill`, no toolbar) and drives it from its ribbon through the exported
  // functions. The parent re-keys it or changes `html` to load different content; edits
  // flow out through onchange.
  let {
    html,
    onchange,
    minHeight = 140,
    toolbar = true,
    fill = false,
    disabled = false,
    label = "Message body",
    extended = false,
    stripRemote = false,
    onnotice,
  }: {
    html: string;
    onchange: (html: string) => void;
    minHeight?: number;
    toolbar?: boolean;
    /** Fill the parent with no border (the composer body). */
    fill?: boolean;
    disabled?: boolean;
    label?: string;
    /** The fuller toolbar for signatures and templates: font, size, colour, alignment,
     *  picture, line, table and an HTML source view. Loaded and pasted HTML is cleaned. */
    extended?: boolean;
    /** Remove pictures from the internet (signatures), telling the user through onnotice. */
    stripRemote?: boolean;
    onnotice?: (message: string) => void;
  } = $props();

  let el = $state<HTMLDivElement | null>(null);
  /** Last caret or selection inside the editor, so ribbon actions apply where the user was. */
  let lastRange: Range | null = null;

  $effect(() => {
    if (!el || el.innerHTML === html) return;
    if (!extended) {
      el.innerHTML = html;
      return;
    }
    const clean = tidy(html);
    el.innerHTML = clean;
    if (clean !== html) onchange(clean);
  });

  const REMOTE_NOTICE = "Pictures from the internet aren't used in signatures; add it with the Picture button.";

  /** HTML from outside (loaded, pasted, typed in the source view) made safe to edit. */
  function tidy(raw: string): string {
    const clean = cleanHtml(raw);
    if (!stripRemote) return clean;
    const { html: kept, removed } = stripRemoteImages(clean);
    if (removed) onnotice?.(REMOTE_NOTICE);
    return kept;
  }

  // ---- Source view (extended only) ----
  let source = $state(false);
  let sourceText = $state("");

  function toggleSource() {
    if (!el) return;
    if (source) applySource();
    else {
      sourceText = el.innerHTML.replace(/></g, ">\n<");
      source = true;
    }
  }

  function applySource() {
    source = false;
    if (!el) return;
    const clean = tidy(sourceText);
    el.innerHTML = clean;
    onchange(clean);
  }

  /** Puts what is in the source view back into the editor; the parent calls this before it
   *  saves or moves to another item, so edits there are kept and land on the right one. */
  export function flushSource() {
    if (source) applySource();
  }

  function onPaste(e: ClipboardEvent) {
    if (!extended) return;
    const pasted = e.clipboardData?.getData("text/html");
    if (!pasted) return;
    e.preventDefault();
    cmd("insertHTML", tidy(pasted));
  }

  // ---- Extended toolbar ----
  const SIZES: [string, string][] = [["2", "Small"], ["3", "Normal"], ["4", "Large"], ["5", "Huge"]];
  const TEXT_COLOURS = ["#000000", "#595959", "#8a8a8a", "#44546a", "#0f6cbd", "#22D3C4", "#548235", "#bf9000", "#c55a11", "#c00000", "#7030a0", "#ffffff"];
  const HIGHLIGHTS = ["#ffff00", "#92d050", "#00b0f0", "#ffc000", "#ff99cc", "transparent"];
  let swatches = $state<"text" | "highlight" | null>(null);

  function colourPick(c: string) {
    const which = swatches;
    swatches = null;
    cmd(which === "highlight" ? "hiliteColor" : "foreColor", c);
  }

  async function picture() {
    if (disabled) return;
    rememberRange();
    const file = await pickPictureFile();
    if (!file) return;
    try {
      const uri = await scalePicture(file, 400, MAX_PICTURE_BYTES);
      cmd("insertHTML", `<img src="${uri}" alt="" style="border:0;">`);
    } catch (e) {
      onnotice?.(e instanceof Error ? e.message : String(e));
    }
  }

  function twoColumns() {
    cmd(
      "insertHTML",
      '<table cellpadding="0" cellspacing="0" border="0"><tr><td style="vertical-align:top;padding-right:14px;">&nbsp;</td><td style="vertical-align:top;">&nbsp;</td></tr></table><p><br></p>',
    );
  }

  function rememberRange() {
    const sel = window.getSelection();
    if (el && sel && sel.rangeCount && el.contains(sel.anchorNode)) lastRange = sel.getRangeAt(0).cloneRange();
  }

  /** Focus the editor, putting the caret back where it last was. */
  export function focus() {
    if (!el) return;
    const sel = window.getSelection();
    const inside = !!sel && sel.rangeCount > 0 && el.contains(sel.anchorNode);
    el.focus();
    if (!inside && lastRange && sel) {
      sel.removeAllRanges();
      sel.addRange(lastRange);
    }
  }

  /** The editable element, for callers that rework the DOM (signature swap). */
  export function element() {
    return el;
  }

  /** Tell the parent the content changed after a direct DOM edit. */
  export function sync() {
    if (el) onchange(el.innerHTML);
  }

  export function cmd(name: string, value?: string) {
    if (disabled) return;
    focus();
    document.execCommand(name, false, value);
    rememberRange();
    if (el) onchange(el.innerHTML);
  }

  export function insertHtml(fragment: string) {
    cmd("insertHTML", fragment);
  }

  let linking = $state(false);
  let url = $state("https://");
  let saved: Range | null = null;

  export function link() {
    if (disabled) return;
    rememberRange();
    const sel = window.getSelection();
    saved = sel && sel.rangeCount && el?.contains(sel.anchorNode) ? sel.getRangeAt(0).cloneRange() : lastRange;
    url = "https://";
    linking = true;
  }

  function applyLink(e?: Event) {
    e?.preventDefault();
    linking = false;
    if (!/^(https?:|mailto:)/i.test(url.trim()) || url.trim() === "https://") return;
    el?.focus();
    const sel = window.getSelection();
    if (saved && sel) {
      sel.removeAllRanges();
      sel.addRange(saved);
    }
    const href = url.trim();
    if (!sel || sel.isCollapsed) {
      const safe = href.replace(/[&<>"]/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;" })[c]!);
      cmd("insertHTML", `<a href="${safe}">${safe}</a>`);
    } else cmd("createLink", href);
  }

  function onKey(e: KeyboardEvent) {
    e.stopPropagation();
    if (!(e.ctrlKey || e.metaKey)) return;
    const k = e.key.toLowerCase();
    if (k === "b" || k === "i" || k === "u") {
      e.preventDefault();
      cmd(k === "b" ? "bold" : k === "i" ? "italic" : "underline");
    } else if (k === "k") {
      e.preventDefault();
      link();
    }
  }
</script>

<svelte:document onselectionchange={rememberRange} />

<div class="ed" class:fill>
  {#if toolbar}
  <div class="tools" role="toolbar">
    {#if extended}
      <select class="tsel" title="Font" aria-label="Font" disabled={source} onchange={(e) => { cmd("fontName", e.currentTarget.value); e.currentTarget.selectedIndex = 0; }}>
        <option value="" disabled selected>Font</option>
        {#each FONTS as f (f)}<option value={f} style="font-family:{f}">{f}</option>{/each}
      </select>
      <select class="tsel" title="Size" aria-label="Size" disabled={source} onchange={(e) => { cmd("fontSize", e.currentTarget.value); e.currentTarget.selectedIndex = 0; }}>
        <option value="" disabled selected>Size</option>
        {#each SIZES as [v, l] (v)}<option value={v}>{l}</option>{/each}
      </select>
      <span class="sep"></span>
    {/if}
    <button type="button" title="Bold (Ctrl+B)" onmousedown={(e) => e.preventDefault()} onclick={() => cmd("bold")}><Icon name="bold" size={15} /></button>
    <button type="button" title="Italic (Ctrl+I)" onmousedown={(e) => e.preventDefault()} onclick={() => cmd("italic")}><Icon name="italic" size={15} /></button>
    <button type="button" title="Underline (Ctrl+U)" onmousedown={(e) => e.preventDefault()} onclick={() => cmd("underline")}><Icon name="underline" size={15} /></button>
    {#if extended}
      <button type="button" title="Text colour" onmousedown={(e) => e.preventDefault()} onclick={() => (swatches = swatches === "text" ? null : "text")} disabled={source}><Icon name="fontColor" size={15} /></button>
      <button type="button" title="Highlight" onmousedown={(e) => e.preventDefault()} onclick={() => (swatches = swatches === "highlight" ? null : "highlight")} disabled={source}><Icon name="highlight" size={15} /></button>
      <span class="sep"></span>
      <button type="button" title="Align left" onmousedown={(e) => e.preventDefault()} onclick={() => cmd("justifyLeft")} disabled={source}><Icon name="alignLeft" size={15} /></button>
      <button type="button" title="Centre" onmousedown={(e) => e.preventDefault()} onclick={() => cmd("justifyCenter")} disabled={source}><Icon name="alignCenter" size={15} /></button>
      <button type="button" title="Align right" onmousedown={(e) => e.preventDefault()} onclick={() => cmd("justifyRight")} disabled={source}><Icon name="alignRight" size={15} /></button>
      <button type="button" title="Bulleted list" onmousedown={(e) => e.preventDefault()} onclick={() => cmd("insertUnorderedList")} disabled={source}><Icon name="bullets" size={15} /></button>
    {/if}
    <span class="sep"></span>
    <button type="button" title="Insert link (Ctrl+K)" onmousedown={(e) => e.preventDefault()} onclick={link}><Icon name="link" size={15} /></button>
    {#if extended}
      <button type="button" title="Insert picture" onmousedown={(e) => e.preventDefault()} onclick={picture} disabled={source}><Icon name="image" size={15} /></button>
      <button type="button" title="Horizontal line" onmousedown={(e) => e.preventDefault()} onclick={() => cmd("insertHorizontalRule")} disabled={source}><Icon name="line" size={15} /></button>
      <button type="button" title="Two-column table" onmousedown={(e) => e.preventDefault()} onclick={twoColumns} disabled={source}><Icon name="table" size={15} /></button>
      <button type="button" title="Clear formatting" onmousedown={(e) => e.preventDefault()} onclick={() => cmd("removeFormat")} disabled={source}><Icon name="clearFormat" size={15} /></button>
      <span class="sep"></span>
      <button type="button" class="src" class:on={source} title="Edit the HTML source" aria-pressed={source} onclick={toggleSource}><Icon name="code" size={15} /> Source</button>
    {/if}
  </div>
  {/if}
  {#if swatches}
    <div class="swatches" data-popup role="dialog" aria-label={swatches === "highlight" ? "Highlight colour" : "Text colour"}>
      {#each swatches === "highlight" ? HIGHLIGHTS : TEXT_COLOURS as c (c)}
        <button
          type="button"
          class="sw"
          class:none={c === "transparent"}
          style="background:{c}"
          title={c === "transparent" ? "No highlight" : c}
          aria-label={c === "transparent" ? "No highlight" : c}
          onmousedown={(e) => e.preventDefault()}
          onclick={() => colourPick(c)}
        ></button>
      {/each}
    </div>
  {/if}
  {#if linking}
    <form class="linkrow" data-popup onsubmit={applyLink}>
      <!-- svelte-ignore a11y_autofocus -->
      <input class="input" bind:value={url} autofocus aria-label="Link address" onkeydown={(e) => { e.stopPropagation(); if (e.key === "Escape") linking = false; }} />
      <button class="btn small" type="submit">Insert link</button>
      <button class="btn small" type="button" onclick={() => (linking = false)}>Cancel</button>
    </form>
  {/if}
  <div
    class="area"
    bind:this={el}
    contenteditable={disabled ? "false" : "true"}
    role="textbox"
    aria-multiline="true"
    aria-label={label}
    aria-disabled={disabled}
    tabindex="0"
    style="min-height:{minHeight}px"
    class:hidden={source}
    oninput={() => el && onchange(el.innerHTML)}
    onkeydown={onKey}
    onpaste={onPaste}
  ></div>
  {#if source}
    <textarea
      class="area srcview"
      bind:value={sourceText}
      spellcheck="false"
      aria-label="HTML source"
      style="min-height:{minHeight}px"
      onkeydown={(e) => e.stopPropagation()}
    ></textarea>
  {/if}
</div>

<style>
  .ed {
    border: 1px solid var(--input-border);
    border-radius: var(--r);
    background: var(--bg-input);
    display: flex;
    flex-direction: column;
    min-height: 0;
  }
  .ed:focus-within {
    border-color: var(--accent);
  }
  .ed.fill {
    flex: 1;
    border: 0;
    border-radius: 0;
    background: var(--paper);
  }
  .ed.fill .area {
    padding: 14px 22px 28px;
    color: #242424;
    font-size: 14px;
  }
  .ed.fill .area :global(a) {
    color: #0f6cbd;
  }
  .ed.fill .linkrow {
    background: var(--bg-ribbon);
    border-bottom-color: var(--border);
  }
  .tools {
    display: flex;
    align-items: center;
    gap: 2px;
    padding: 3px;
    border-bottom: 1px solid var(--divider);
  }
  .tools button {
    width: 28px;
    height: 26px;
    border: 0;
    border-radius: var(--r-sm);
    background: none;
    color: var(--fg-2);
    display: flex;
    align-items: center;
    justify-content: center;
  }
  .tools button:hover {
    background: var(--hover);
  }
  .sep {
    width: 1px;
    height: 16px;
    background: var(--divider);
    margin: 0 3px;
  }
  .tools {
    flex-wrap: wrap;
    position: relative;
  }
  .tools button:disabled {
    opacity: 0.4;
  }
  .tools button.src {
    width: auto;
    gap: 4px;
    padding: 0 8px;
    font: inherit;
    font-size: 12px;
  }
  .tools button.on {
    background: var(--accent-soft);
    color: var(--accent-text);
  }
  .tsel {
    height: 24px;
    max-width: 92px;
    border: 1px solid var(--input-border);
    border-radius: var(--r-sm);
    background: var(--bg-input);
    color: var(--fg-2);
    font: inherit;
    font-size: 12px;
    margin-right: 2px;
  }
  .swatches {
    display: flex;
    flex-wrap: wrap;
    gap: 4px;
    padding: 6px;
    border-bottom: 1px solid var(--divider);
  }
  .sw {
    width: 20px;
    height: 20px;
    border-radius: 50%;
    border: 1px solid var(--border-strong);
    cursor: pointer;
    padding: 0;
  }
  .sw.none {
    background: linear-gradient(135deg, transparent 45%, #c50f1f 45%, #c50f1f 55%, transparent 55%) !important;
  }
  .area.hidden {
    display: none;
  }
  .srcview {
    resize: none;
    border: 0;
    background: transparent;
    color: var(--fg);
    font: 12px/1.5 Consolas, "Cascadia Mono", monospace;
    white-space: pre-wrap;
  }
  .linkrow {
    display: flex;
    gap: 6px;
    padding: 6px;
    border-bottom: 1px solid var(--divider);
  }
  .linkrow .input {
    flex: 1;
    height: 26px;
  }
  .area {
    flex: 1;
    padding: 10px 12px;
    outline: none;
    overflow: auto;
    /* Keeps any pasted or quoted content painted inside the editor box. */
    contain: layout paint;
    isolation: isolate;
    font-size: 13.5px;
    line-height: 1.5;
    cursor: text;
  }
  .area :global(p) {
    margin: 0 0 0.6em;
  }

  /* Touch (styles/touch.css): 48px formatting buttons and 16px text to write in. */
  :global(:root.touch) .tools {
    gap: 0;
    padding: 0 2px;
  }
  :global(:root.touch) .tools button {
    width: var(--touch-target);
    height: var(--touch-target);
  }
  :global(:root.touch) .tools button :global(.icon) {
    width: 18px;
    height: 18px;
  }
  :global(:root.touch) .linkrow {
    gap: 8px;
  }
  :global(:root.touch) .linkrow .input {
    height: var(--touch-target);
  }
  :global(:root.touch) .area,
  :global(:root.touch) .ed.fill .area {
    font-size: var(--touch-text);
  }
  :global(:root.phone) .ed.fill .area {
    padding: 14px 16px 28px;
  }
</style>
