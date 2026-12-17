<script lang="ts">
  import Icon from "./Icon.svelte";
  import {
    ACCENTS,
    FONTS,
    LAYOUTS,
    TEXT_COLOURS,
    buildSignatureHtml,
    type Layout,
    type SignatureDesign,
  } from "../lib/signatureDesign";
  import { MAX_PICTURE_BYTES, pickPictureFile, scalePicture } from "../lib/picture";

  // The Design tab: a signature made from fields, a layout and a few style choices, with a
  // preview of the HTML it makes. Every change goes out through onchange as a new design.
  let {
    design,
    onchange,
    onnotice,
  }: {
    design: SignatureDesign;
    onchange: (d: SignatureDesign) => void;
    onnotice?: (message: string) => void;
  } = $props();

  let dark = $state(false);
  const html = $derived(buildSignatureHtml(design));

  function set<K extends keyof SignatureDesign>(key: K, value: SignatureDesign[K]) {
    onchange({ ...design, [key]: value });
  }

  const TEXT_FIELDS: [keyof SignatureDesign, string, string][] = [
    ["signOff", "Sign-off", "Kind regards,"],
    ["name", "Name", ""],
    ["jobTitle", "Job title", ""],
    ["company", "Company", ""],
    ["phone", "Phone", ""],
    ["email", "Email", ""],
    ["website", "Website", "example.com"],
    ["address", "Address", ""],
  ];

  /** Logos are kept at twice the largest size shown, so any size choice stays sharp. */
  async function chooseLogo() {
    const file = await pickPictureFile();
    if (!file) return;
    try {
      const dataUri = await scalePicture(file, 176, MAX_PICTURE_BYTES);
      set("logo", { dataUri, width: design.logo?.width ?? 64 });
    } catch (e) {
      onnotice?.(e instanceof Error ? e.message : String(e));
    }
  }

  function setLink(i: number, key: "label" | "url", value: string) {
    set("links", design.links.map((l, j) => (j === i ? { ...l, [key]: value } : l)));
  }

  /** Small drawings of each layout for the picker, in the chosen accent. */
  function thumb(layout: Layout, accent: string): string {
    const text = (x: number) =>
      `<rect x="${x}" y="5" width="40" height="5" rx="1" fill="currentColor" opacity=".75"/><rect x="${x}" y="14" width="56" height="3" fill="currentColor" opacity=".35"/><rect x="${x}" y="21" width="46" height="3" fill="currentColor" opacity=".35"/>`;
    switch (layout) {
      case "stacked":
        return `<rect x="4" y="3" width="14" height="6" rx="1" fill="${accent}"/><rect x="4" y="13" width="40" height="4" rx="1" fill="currentColor" opacity=".75"/><rect x="4" y="21" width="56" height="3" fill="currentColor" opacity=".35"/><rect x="4" y="27" width="46" height="3" fill="currentColor" opacity=".35"/>`;
      case "logoLeft":
        return `<rect x="4" y="4" width="22" height="24" rx="3" fill="${accent}"/>${text(32)}`;
      case "minimal":
        return `<rect x="4" y="14" width="28" height="5" rx="1" fill="currentColor" opacity=".75"/><rect x="36" y="15" width="70" height="3" fill="currentColor" opacity=".35"/>`;
      default:
        return `<rect x="4" y="3" width="3" height="26" fill="${accent}"/>${text(13)}<rect x="88" y="6" width="20" height="20" rx="3" fill="${accent}" opacity=".5"/>`;
    }
  }
</script>

<div class="designer">
  <div class="form">
    <div class="sec">Layout</div>
    <div class="layouts" role="radiogroup" aria-label="Layout">
      {#each LAYOUTS as l (l.value)}
        <button
          type="button"
          class="lay"
          class:on={design.layout === l.value}
          role="radio"
          aria-checked={design.layout === l.value}
          onclick={() => set("layout", l.value)}
        >
          <svg viewBox="0 0 120 32" aria-hidden="true">{@html thumb(l.value, design.accent)}</svg>
          <span>{l.label}</span>
        </button>
      {/each}
    </div>

    <div class="sec">Details</div>
    {#each TEXT_FIELDS as [key, label, placeholder] (key)}
      <label class="f">
        <span>{label}</span>
        <input class="input" value={design[key] as string} {placeholder} oninput={(e) => set(key, e.currentTarget.value as never)} />
      </label>
    {/each}
    <div class="f">
      <span>Logo</span>
      <div class="logo">
        <div class="ph">
          {#if design.logo}<img src={design.logo.dataUri} alt="Logo" />{:else}<Icon name="image" size={16} />{/if}
        </div>
        <button type="button" class="btn small" onclick={() => void chooseLogo()}>{design.logo ? "Change…" : "Choose…"}</button>
        {#if design.logo}
          <button type="button" class="btn small" onclick={() => set("logo", null)}>Remove</button>
          <select
            class="select small"
            aria-label="Logo size"
            value={String(design.logo.width)}
            onchange={(e) => design.logo && set("logo", { ...design.logo, width: Number(e.currentTarget.value) as 48 | 64 | 88 })}
          >
            <option value="48">Small</option>
            <option value="64">Medium</option>
            <option value="88">Large</option>
          </select>
        {/if}
      </div>
    </div>
    <div class="f top">
      <span>Links</span>
      <div class="links">
        {#each design.links as l, i (i)}
          <div class="linkrow">
            <input class="input" placeholder="LinkedIn" aria-label="Link name" value={l.label} oninput={(e) => setLink(i, "label", e.currentTarget.value)} />
            <input class="input" placeholder="https://…" aria-label="Link address" value={l.url} oninput={(e) => setLink(i, "url", e.currentTarget.value)} />
            <button type="button" class="icon" title="Remove link" aria-label="Remove link" onclick={() => set("links", design.links.filter((_, j) => j !== i))}><Icon name="close" size={12} /></button>
          </div>
        {/each}
        <button type="button" class="btn small" onclick={() => set("links", [...design.links, { label: "", url: "" }])}><Icon name="plus" size={12} /> Add link</button>
      </div>
    </div>
    <label class="f">
      <span>Small print</span>
      <input class="input" value={design.disclaimer} placeholder="Company number, disclaimer…" oninput={(e) => set("disclaimer", e.currentTarget.value)} />
    </label>

    <div class="sec">Style</div>
    <div class="f">
      <span>Accent</span>
      <div class="swatches" role="radiogroup" aria-label="Accent colour">
        {#each ACCENTS as c (c)}
          <button type="button" class="sw" class:on={design.accent === c} style="background:{c}" role="radio" aria-checked={design.accent === c} aria-label={c} title={c} onclick={() => set("accent", c)}></button>
        {/each}
      </div>
    </div>
    <div class="f">
      <span>Font</span>
      <div class="row">
        <select class="select" value={design.font} onchange={(e) => set("font", e.currentTarget.value as SignatureDesign["font"])}>
          {#each FONTS as f (f)}<option value={f}>{f}</option>{/each}
        </select>
        <select class="select" aria-label="Font size" value={String(design.fontSize)} onchange={(e) => set("fontSize", Number(e.currentTarget.value) as SignatureDesign["fontSize"])}>
          {#each [12, 13, 14, 15] as n (n)}<option value={String(n)}>{n} px</option>{/each}
        </select>
      </div>
    </div>
    <label class="f">
      <span>Text colour</span>
      <select class="select" value={design.textColour} onchange={(e) => set("textColour", e.currentTarget.value)}>
        {#each TEXT_COLOURS as c (c.value)}<option value={c.value}>{c.label}</option>{/each}
      </select>
    </label>
    <label class="f">
      <span>Spacing</span>
      <select class="select" value={design.spacing} onchange={(e) => set("spacing", e.currentTarget.value as SignatureDesign["spacing"])}>
        <option value="compact">Compact</option>
        <option value="normal">Normal</option>
        <option value="roomy">Roomy</option>
      </select>
    </label>
    <label class="f">
      <span>Name</span>
      <select class="select" value={design.nameStyle} onchange={(e) => set("nameStyle", e.currentTarget.value as SignatureDesign["nameStyle"])}>
        <option value="bold">Bold</option>
        <option value="boldAccent">Bold, accent colour</option>
        <option value="large">Large</option>
      </select>
    </label>
    <label class="f">
      <span>Between details</span>
      <select class="select" value={design.separator} onchange={(e) => set("separator", e.currentTarget.value as SignatureDesign["separator"])}>
        <option value="dot">Dots ( · )</option>
        <option value="bar">Bars ( | )</option>
        <option value="lines">New lines</option>
      </select>
    </label>
  </div>

  <div class="prev">
    <div class="prevhead">
      <span>Preview</span>
      <label class="check"><input type="checkbox" bind:checked={dark} /> Dark mode reader</label>
    </div>
    <div class="paper" class:dark>
      <div class="mail">Thanks for the update, I'll take a look this afternoon.</div>
      <!-- Our own HTML: every field is escaped and pictures are embedded ones only. -->
      {@html html}
    </div>
    <p class="hint">Built as a table so it keeps its shape in Outlook, Gmail and Apple Mail.</p>
  </div>
</div>

<style>
  .designer {
    flex: 1;
    min-height: 0;
    display: flex;
    gap: 16px;
  }
  .form {
    width: 310px;
    flex: none;
    display: flex;
    flex-direction: column;
    gap: 7px;
    overflow: auto;
    padding-right: 6px;
  }
  .sec {
    margin-top: 6px;
    font-size: 11px;
    font-weight: 600;
    letter-spacing: 0.04em;
    text-transform: uppercase;
    color: var(--fg-4);
  }
  .f {
    display: grid;
    grid-template-columns: 86px minmax(0, 1fr);
    gap: 8px;
    align-items: center;
  }
  .f.top {
    align-items: start;
  }
  .f.top > span {
    padding-top: 5px;
  }
  .f > span {
    color: var(--fg-3);
  }
  .f .input,
  .f .select {
    min-width: 0;
  }
  .row {
    display: flex;
    gap: 6px;
  }
  .row .select:first-child {
    flex: 1;
  }
  .layouts {
    display: grid;
    grid-template-columns: 1fr 1fr;
    gap: 6px;
  }
  .lay {
    display: flex;
    flex-direction: column;
    gap: 2px;
    padding: 6px;
    border: 1px solid var(--input-border);
    border-radius: var(--r);
    background: var(--bg-input);
    color: var(--fg-2);
    font: inherit;
    font-size: 12px;
    text-align: left;
  }
  .lay svg {
    width: 100%;
    height: 30px;
    color: var(--fg-3);
  }
  .lay.on {
    border-color: var(--accent);
    box-shadow: 0 0 0 1px var(--accent);
    background: var(--accent-tint);
    color: var(--accent-text);
  }
  .logo {
    display: flex;
    align-items: center;
    gap: 6px;
    flex-wrap: wrap;
  }
  .ph {
    width: 36px;
    height: 36px;
    display: grid;
    place-items: center;
    overflow: hidden;
    border: 1px dashed var(--input-border);
    border-radius: var(--r);
    color: var(--fg-4);
  }
  .ph img {
    max-width: 100%;
    max-height: 100%;
  }
  .select.small {
    height: 26px;
  }
  .links {
    display: flex;
    flex-direction: column;
    gap: 5px;
    align-items: flex-start;
  }
  .linkrow {
    display: grid;
    grid-template-columns: 80px minmax(0, 1fr) 24px;
    gap: 4px;
    width: 100%;
  }
  .icon {
    border: 0;
    background: none;
    color: var(--fg-3);
    border-radius: var(--r-sm);
    display: grid;
    place-items: center;
  }
  .icon:hover {
    background: var(--hover);
  }
  .swatches {
    display: flex;
    flex-wrap: wrap;
    gap: 6px;
  }
  .sw {
    width: 20px;
    height: 20px;
    padding: 0;
    border-radius: 50%;
    border: 2px solid var(--bg);
    box-shadow: 0 0 0 1px var(--border-strong);
  }
  .sw.on {
    box-shadow: 0 0 0 2px var(--fg);
  }
  .prev {
    flex: 1;
    min-width: 0;
    display: flex;
    flex-direction: column;
    gap: 6px;
  }
  .prevhead {
    display: flex;
    justify-content: space-between;
    align-items: center;
    color: var(--fg-3);
  }
  .check {
    display: flex;
    align-items: center;
    gap: 6px;
  }
  /* Mail is read on white whatever the app's theme. */
  .paper {
    flex: 1;
    min-height: 160px;
    overflow: auto;
    padding: 16px 18px;
    border: 1px solid var(--border);
    border-radius: var(--r);
    background: #ffffff;
    color: #242424;
    contain: layout paint;
  }
  /* What Outlook and Gmail do in dark mode: lightness flipped, hue kept, pictures left alone. */
  .paper.dark {
    filter: invert(1) hue-rotate(180deg);
  }
  .paper.dark :global(img) {
    filter: invert(1) hue-rotate(180deg);
  }
  .mail {
    margin-bottom: 14px;
    color: #8a8a8a;
    font: 12px Arial, Helvetica, sans-serif;
  }
  .hint {
    margin: 0;
    color: var(--fg-4);
    font-size: 12px;
  }

  :global(:root.phone) .designer {
    flex-direction: column;
    overflow: auto;
  }
  :global(:root.phone) .form {
    width: auto;
    overflow: visible;
    padding-right: 0;
  }
</style>
