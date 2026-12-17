<script lang="ts">
  import * as api from "../../lib/api";
  import { inTauri } from "../../lib/api";
  import { ADDRESS_LABELS, EMAIL_LABELS, PHONE_LABELS, URL_LABELS, blankContact, people } from "../../lib/people.svelte";
  import { davState } from "../../lib/dav.svelte";
  import type { Contact } from "../../lib/types-dav";
  import { errText } from "../../lib/format";
  import Dialog from "../Dialog.svelte";
  import Icon from "../Icon.svelte";
  import ContactAvatar from "./ContactAvatar.svelte";

  let { initial }: { initial: Contact } = $props();

  // svelte-ignore state_referenced_locally
  const original = $state.snapshot(initial) as Contact;
  let c = $state<Contact>(structuredClone(original));
  let error = $state("");
  let saving = $state(false);
  let moreName = $state(!!(original.prefix || original.middleName || original.suffix || original.nickname));
  let askSave = $state(false);
  let groupText = $state("");

  const composed = (x: Contact) =>
    [x.prefix, x.givenName, x.middleName, x.familyName, x.suffix].map((s) => s.trim()).filter(Boolean).join(" ");
  // Display name follows the name fields until the user types their own.
  let nameTouched = $state(!!original.displayName && original.displayName !== composed(original));
  $effect(() => {
    const n = composed(c);
    if (!nameTouched) c.displayName = n;
  });

  const isNew = $derived(c.id == null);
  const readOnly = $derived(people.isReadOnly(original.collectionId));
  const shownName = $derived(c.displayName.trim() || composed(c) || c.organization.trim() || "Untitled");
  const dirty = $derived(JSON.stringify($state.snapshot(c)) !== JSON.stringify(original));
  const books = $derived(davState.addressBooks.filter((b) => !b.readOnly || b.id === original.collectionId));
  const knownGroups = $derived(people.groups.map(([g]) => g).filter((g) => !c.groups.includes(g)));

  // ---- Birthday: day / month / optional year (vCard allows "--MM-DD") -----------------
  const MONTHS = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
  function parseBday(b: string | null) {
    const m = b ? /^(?:(\d{4})|--)-?(\d{2})-(\d{2})$/.exec(b) : null;
    return m ? { y: m[1] ?? "", m: String(Number(m[2])), d: String(Number(m[3])) } : { y: "", m: "", d: "" };
  }
  // svelte-ignore state_referenced_locally
  const b0 = parseBday(original.birthday);
  let bDay = $state(b0.d);
  let bMonth = $state(b0.m);
  let bYear = $state(b0.y);
  const bdayUnparsed = !!original.birthday && !b0.m;
  $effect(() => {
    if (bdayUnparsed && !bDay && !bMonth) return; // leave an odd value alone unless edited
    if (!bDay || !bMonth) {
      c.birthday = null;
      return;
    }
    const mm = bMonth.padStart(2, "0");
    const dd = bDay.padStart(2, "0");
    c.birthday = /^\d{4}$/.test(bYear) ? `${bYear}-${mm}-${dd}` : `--${mm}-${dd}`;
  });

  // ---- Rows ---------------------------------------------------------------------------

  function opts(list: [string, string][], current: string): [string, string][] {
    const l = current.toLowerCase();
    return list.some(([v]) => v === l) || !current ? list : [...list, [current, current[0].toUpperCase() + current.slice(1)]];
  }
  function addEmail() {
    c.emails.push({ label: c.emails.length ? "home" : "work", value: "" });
    focusLast("email");
  }
  function addPhone() {
    const used = new Set(c.phones.map((p) => p.label));
    c.phones.push({ label: ["cell", "work", "home", "fax", "other"].find((l) => !used.has(l)) ?? "other", value: "" });
    focusLast("phone");
  }
  function addUrl() {
    c.urls.push({ label: "work", value: "" });
    focusLast("url");
  }
  function addAddress() {
    c.addresses.push({ label: c.addresses.some((a) => a.label === "work") ? "home" : "work", street: "", locality: "", region: "", postcode: "", country: "" });
    focusLast("street");
  }
  function focusLast(kind: string) {
    queueMicrotask(() => {
      const els = document.querySelectorAll<HTMLElement>(`.ced [data-kind="${kind}"]`);
      els[els.length - 1]?.focus();
    });
  }

  function addGroup(name = groupText) {
    const g = name.trim().replace(/,+$/, "");
    if (g && !c.groups.includes(g)) c.groups.push(g);
    groupText = "";
  }
  function groupKey(e: KeyboardEvent) {
    if (e.key === "Enter" || e.key === ",") {
      e.preventDefault();
      addGroup();
    } else if (e.key === "Backspace" && !groupText && c.groups.length) c.groups.pop();
  }

  // ---- Picture ------------------------------------------------------------------------

  function dataUrlBlob(url: string): Blob {
    const [head, b64] = url.split(",", 2);
    const type = /^data:([^;,]+)/.exec(head)?.[1] ?? "application/octet-stream";
    const bin = atob(b64 ?? "");
    const bytes = new Uint8Array(bin.length);
    for (let i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i);
    return new Blob([bytes], { type });
  }

  async function shrink(blob: Blob): Promise<string> {
    const img = await createImageBitmap(blob);
    const s = Math.min(img.width, img.height);
    const canvas = document.createElement("canvas");
    canvas.width = canvas.height = Math.min(256, s);
    const ctx = canvas.getContext("2d")!;
    ctx.drawImage(img, (img.width - s) / 2, (img.height - s) / 2, s, s, 0, 0, canvas.width, canvas.height);
    return canvas.toDataURL("image/jpeg", 0.86);
  }

  async function pickPhoto() {
    error = "";
    try {
      if (!inTauri) {
        // The preview has no files to read: use a generated portrait.
        const { mockPortrait } = await import("../../lib/mock-dav-people");
        c.photo = mockPortrait(`${shownName}-${Math.random()}`);
        return;
      }
      const [picked] = await api.pickFiles();
      if (!picked) return;
      const path = picked.path;
      // The engine checks it was picked, is a picture and isn't too big; it's shrunk here.
      c.photo = await shrink(dataUrlBlob(await api.readPickedImage(path)));
    } catch (e) {
      error = `Couldn't use that picture: ${errText(e)}`;
    }
  }

  // ---- Save / close -------------------------------------------------------------------

  function payload(): Contact {
    const out = $state.snapshot(c) as Contact;
    if (groupText.trim()) out.groups = [...out.groups, groupText.trim()];
    // An untouched photo is sent as null so the server copy is left exactly as it was.
    if (out.photo === original.photo) out.photo = null;
    else if (!out.photo) out.photo = original.photo ? "" : null;
    return out;
  }

  async function save(then: "close" | "new") {
    if (saving || readOnly) return;
    error = "";
    if (!c.displayName.trim() && !composed(c) && !c.organization.trim() && !c.emails.some((e) => e.value.trim())) {
      error = "Give the contact a name, a company or an email address.";
      return;
    }
    const bad = c.emails.find((e) => e.value.trim() && !/^[^\s@]+@[^\s@]+$/.test(e.value.trim()));
    if (bad) {
      error = `“${bad.value}” doesn't look like an email address.`;
      return;
    }
    saving = true;
    try {
      await people.save(payload());
      if (then === "close") people.editor = null;
      else people.editor = { contact: blankContact(c.collectionId) };
    } catch (e) {
      error = errText(e);
      askSave = false;
    } finally {
      saving = false;
    }
  }

  function close() {
    if (dirty && !readOnly && !askSave) {
      askSave = true;
      return;
    }
    people.editor = null;
  }

  function onKey(e: KeyboardEvent) {
    const ctrl = e.ctrlKey || e.metaKey;
    if ((ctrl && e.key.toLowerCase() === "s") || (e.altKey && e.key.toLowerCase() === "s")) {
      e.preventDefault();
      void save("close");
    }
  }

  function emailNow() {
    const to = c.emails.filter((e) => e.value.trim()).map((e) => ({ name: shownName, email: e.value.trim() }));
    if (to.length) people.email(to.slice(0, 1));
  }

  const bizEmail = $derived(c.emails.find((e) => e.value.trim())?.value ?? "");
  const bizPhone = $derived(c.phones.find((p) => p.value.trim()));
</script>

<Dialog title="{shownName} – Contact" width={940} height={680} flush onclose={close}>
  <!-- svelte-ignore a11y_no_static_element_interactions -->
  <div class="ced" onkeydown={onKey}>
    <div class="tools" role="toolbar" aria-label="Contact">
      <button class="tb" disabled={readOnly || saving} onclick={() => void save("close")} title="Save & Close (Ctrl+S)">
        <Icon name="save" size={20} /><span>Save &amp; Close</span>
      </button>
      <button class="tb" disabled={readOnly || saving} onclick={() => void save("new")}>
        <Icon name="personAdd" size={20} /><span>Save &amp; New</span>
      </button>
      <button
        class="tb"
        disabled={readOnly || isNew}
        onclick={() => {
          if (c.id != null) {
            people.editor = null;
            people.confirmDelete(c.id);
          }
        }}
      >
        <Icon name="delete" size={20} /><span>Delete</span>
      </button>
      <span class="sep"></span>
      <button class="tb" disabled={!bizEmail} onclick={emailNow}><Icon name="mailNew" size={20} /><span>Email</span></button>
      <span class="grow"></span>
      <label class="book">
        <span>Address book</span>
        <select class="select" bind:value={c.collectionId} disabled={readOnly}>
          {#each books as b (b.id)}<option value={b.id}>{b.name}{davState.accounts.length > 1 ? ` (${davState.accountName(b.davAccountId)})` : ""}</option>{/each}
        </select>
      </label>
    </div>

    {#if askSave}
      <div class="bar ask" role="alert">
        <Icon name="info" size={16} />
        <span>Save the changes to {shownName}?</span>
        <button class="btn small primary" onclick={() => void save("close")}>Save</button>
        <button class="btn small" onclick={() => (people.editor = null)}>Don't Save</button>
        <button class="btn small" onclick={() => (askSave = false)}>Cancel</button>
      </div>
    {:else if error}
      <div class="bar" role="alert"><Icon name="warning" size={16} /><span>{error}</span></div>
    {:else if readOnly}
      <div class="bar info"><Icon name="info" size={16} /><span>{people.bookName(original.collectionId)} is read-only on your Nextcloud.</span></div>
    {/if}

    <div class="cols">
      <fieldset class="form" disabled={readOnly}>
        <div class="grid">
          <span class="lab">Full name</span>
          <div class="names">
            {#if moreName}
              <input class="input s" bind:value={c.prefix} placeholder="Title" aria-label="Title" />
            {/if}
            <input class="input" bind:value={c.givenName} placeholder="First name" aria-label="First name" data-autofocus />
            {#if moreName}
              <input class="input" bind:value={c.middleName} placeholder="Middle" aria-label="Middle name" />
            {/if}
            <input class="input" bind:value={c.familyName} placeholder="Last name" aria-label="Last name" />
            {#if moreName}
              <input class="input s" bind:value={c.suffix} placeholder="Suffix" aria-label="Suffix" />
            {/if}
            <button type="button" class="more" title={moreName ? "Fewer name fields" : "Title, middle name, suffix and nickname"} onclick={() => (moreName = !moreName)}>
              <Icon name={moreName ? "chevronUp" : "more"} size={14} />
            </button>
          </div>
          {#if moreName}
            <span class="lab">Nickname</span>
            <input class="input" bind:value={c.nickname} />
          {/if}
          <span class="lab">Company</span>
          <input class="input" bind:value={c.organization} />
          <span class="lab">Job title</span>
          <input class="input" bind:value={c.title} />
          <span class="lab">Display as</span>
          <input class="input" bind:value={c.displayName} oninput={() => (nameTouched = true)} />
        </div>

        <h4><Icon name="mail" size={14} /> Internet</h4>
        <div class="rows">
          {#each c.emails as e, i (i)}
            <div class="lrow">
              <select class="select lsel" bind:value={e.label} aria-label="Email type">
                {#each opts(EMAIL_LABELS, e.label) as [v, t]}<option value={v}>{t}</option>{/each}
              </select>
              <input class="input" type="email" bind:value={e.value} placeholder="name@example.com" data-kind="email" spellcheck="false" />
              <button type="button" class="rm" title="Remove" onclick={() => c.emails.splice(i, 1)}><Icon name="close" size={13} /></button>
            </div>
          {/each}
          {#each c.urls as u, i (i)}
            <div class="lrow">
              <select class="select lsel" bind:value={u.label} aria-label="Web page type">
                {#each opts(URL_LABELS, u.label) as [v, t]}<option value={v}>{t}</option>{/each}
              </select>
              <input class="input" bind:value={u.value} placeholder="https://" data-kind="url" spellcheck="false" />
              <button type="button" class="rm" title="Remove" onclick={() => c.urls.splice(i, 1)}><Icon name="close" size={13} /></button>
            </div>
          {/each}
          <div class="adds">
            <button type="button" class="link-btn" onclick={addEmail}><Icon name="plus" size={12} /> Email address</button>
            <button type="button" class="link-btn" onclick={addUrl}><Icon name="plus" size={12} /> Web page</button>
          </div>
        </div>

        <h4><Icon name="phone" size={14} /> Phone numbers</h4>
        <div class="rows">
          {#each c.phones as p, i (i)}
            <div class="lrow">
              <select class="select lsel" bind:value={p.label} aria-label="Phone type">
                {#each opts(PHONE_LABELS, p.label) as [v, t]}<option value={v}>{t}</option>{/each}
              </select>
              <input class="input" type="tel" bind:value={p.value} data-kind="phone" />
              <button type="button" class="rm" title="Remove" onclick={() => c.phones.splice(i, 1)}><Icon name="close" size={13} /></button>
            </div>
          {/each}
          <div class="adds"><button type="button" class="link-btn" onclick={addPhone}><Icon name="plus" size={12} /> Phone number</button></div>
        </div>

        <h4><Icon name="location" size={14} /> Addresses</h4>
        <div class="rows">
          {#each c.addresses as a, i (i)}
            <div class="arow">
              <div class="lrow">
                <select class="select lsel" bind:value={a.label} aria-label="Address type">
                  {#each opts(ADDRESS_LABELS, a.label) as [v, t]}<option value={v}>{t}</option>{/each}
                </select>
                <textarea class="input" rows="2" bind:value={a.street} placeholder="Street" data-kind="street"></textarea>
                <button type="button" class="rm" title="Remove" onclick={() => c.addresses.splice(i, 1)}><Icon name="close" size={13} /></button>
              </div>
              <div class="agrid">
                <input class="input" bind:value={a.locality} placeholder="Town or city" aria-label="Town or city" />
                <input class="input" bind:value={a.region} placeholder="County" aria-label="County or region" />
                <input class="input" bind:value={a.postcode} placeholder="Postcode" aria-label="Postcode" />
                <input class="input" bind:value={a.country} placeholder="Country" aria-label="Country" />
              </div>
            </div>
          {/each}
          <div class="adds"><button type="button" class="link-btn" onclick={addAddress}><Icon name="plus" size={12} /> Address</button></div>
        </div>

        <h4><Icon name="people" size={14} /> Details</h4>
        <div class="grid">
          <span class="lab">Birthday</span>
          <div class="bday">
            <select class="select" bind:value={bDay} aria-label="Day">
              <option value="">Day</option>
              {#each Array.from({ length: 31 }, (_, i) => String(i + 1)) as d}<option value={d}>{d}</option>{/each}
            </select>
            <select class="select" bind:value={bMonth} aria-label="Month">
              <option value="">Month</option>
              {#each MONTHS as m, i}<option value={String(i + 1)}>{m}</option>{/each}
            </select>
            <input class="input yr" bind:value={bYear} placeholder="Year" aria-label="Year (optional)" inputmode="numeric" maxlength="4" />
            {#if bDay || bMonth || bYear}
              <button type="button" class="rm" title="Clear the birthday" onclick={() => ((bDay = ""), (bMonth = ""), (bYear = ""))}><Icon name="close" size={13} /></button>
            {/if}
          </div>
          <span class="lab">Groups</span>
          <div class="groups">
            {#each c.groups as g, i (g)}
              <span class="chip">{g}<button type="button" title="Remove from {g}" onclick={() => c.groups.splice(i, 1)}><Icon name="close" size={11} /></button></span>
            {/each}
            <input
              class="ginput"
              bind:value={groupText}
              onkeydown={groupKey}
              onblur={() => groupText.trim() && addGroup()}
              placeholder={c.groups.length ? "Add…" : "Add to a group…"}
              list="ced-groups"
              aria-label="Add to a group"
            />
            <datalist id="ced-groups">{#each knownGroups as g}<option value={g}></option>{/each}</datalist>
          </div>
        </div>
      </fieldset>

      <aside class="side">
        <div class="bcard" aria-label="Business card preview">
          <div class="bphoto">
            <ContactAvatar name={shownName} email={bizEmail} photo={c.photo || null} size={84} square />
          </div>
          <div class="btext">
            <div class="bname">{shownName}</div>
            {#if c.organization}<div>{c.organization}</div>{/if}
            {#if c.title}<div class="muted">{c.title}</div>{/if}
            {#if bizPhone}<div class="bsmall">{bizPhone.value}</div>{/if}
            {#if bizEmail}<div class="bsmall link">{bizEmail}</div>{/if}
          </div>
        </div>
        <div class="pics">
          <button type="button" class="btn small" disabled={readOnly} onclick={() => void pickPhoto()}><Icon name="image" size={14} /> {c.photo ? "Change Picture…" : "Add Picture…"}</button>
          {#if c.photo}
            <button type="button" class="btn small" disabled={readOnly} onclick={() => (c.photo = "")}>Remove</button>
          {/if}
        </div>
        <label class="notes">
          <span>Notes</span>
          <textarea class="input" bind:value={c.notes} disabled={readOnly}></textarea>
        </label>
      </aside>
    </div>
  </div>
</Dialog>

<style>
  .ced {
    flex: 1;
    min-height: 0;
    display: flex;
    flex-direction: column;
  }
  .tools {
    flex: none;
    display: flex;
    align-items: center;
    gap: 2px;
    padding: 4px 16px 6px;
    border-bottom: 1px solid var(--border);
    background: var(--bg-ribbon);
  }
  .tb {
    display: flex;
    flex-direction: column;
    align-items: center;
    gap: 2px;
    min-width: 58px;
    height: 50px;
    padding: 5px 6px 0;
    border: 1px solid transparent;
    border-radius: var(--r);
    background: none;
    font-size: 11.5px;
    color: var(--fg);
  }
  .tb:hover:not(:disabled) {
    background: var(--hover);
  }
  .tb:disabled {
    color: var(--fg-disabled);
  }
  .tb:disabled :global(.icon) {
    opacity: 0.45;
  }
  .sep {
    width: 1px;
    height: 36px;
    margin: 0 6px;
    background: var(--divider);
  }
  .grow {
    flex: 1;
  }
  .book {
    display: flex;
    align-items: center;
    gap: 8px;
    color: var(--fg-3);
    font-size: 12px;
  }
  .book .select {
    height: 28px;
    min-width: 160px;
    color: var(--fg);
    font-size: 13px;
  }
  .bar {
    flex: none;
    display: flex;
    align-items: center;
    gap: 10px;
    min-height: 34px;
    padding: 4px 16px;
    background: var(--info-bg);
    border-bottom: 1px solid var(--info-border);
    color: var(--info-fg);
  }
  .bar span {
    flex: 1;
  }
  .bar.info,
  .bar.ask {
    background: var(--accent-soft);
    border-bottom-color: var(--border);
    color: var(--fg);
  }
  .bar.info :global(.icon),
  .bar.ask :global(.icon) {
    color: var(--accent-text);
  }
  .cols {
    flex: 1;
    min-height: 0;
    display: flex;
  }
  .form {
    flex: 1;
    min-width: 0;
    overflow: auto;
    margin: 0;
    padding: 14px 22px 22px;
    border: 0;
  }
  .grid {
    display: grid;
    grid-template-columns: 96px 1fr;
    gap: 8px 12px;
    align-items: center;
  }
  .lab {
    color: var(--fg-2);
    font-size: 12.5px;
  }
  .names {
    display: flex;
    gap: 6px;
    align-items: center;
  }
  .names .input {
    flex: 1;
    min-width: 0;
  }
  .names .input.s {
    flex: 0 0 64px;
  }
  .more {
    width: 28px;
    height: 28px;
    flex: none;
    border: 1px solid var(--input-border);
    border-radius: var(--r);
    background: var(--bg);
    color: var(--fg-3);
    display: flex;
    align-items: center;
    justify-content: center;
  }
  .more:hover {
    background: var(--hover);
  }
  h4 {
    display: flex;
    align-items: center;
    gap: 7px;
    margin: 20px 0 8px;
    padding-bottom: 5px;
    border-bottom: 1px solid var(--divider);
    font-size: 12.5px;
    font-weight: 600;
    color: var(--fg);
  }
  h4 :global(.icon) {
    color: var(--accent-text);
  }
  .rows {
    display: flex;
    flex-direction: column;
    gap: 6px;
  }
  .lrow {
    display: grid;
    grid-template-columns: 96px 1fr 26px;
    gap: 12px;
    align-items: start;
  }
  .lrow .input {
    min-width: 0;
  }
  .lsel {
    height: 30px;
    padding-right: 4px;
    font-size: 12.5px;
  }
  .rm {
    width: 26px;
    height: 30px;
    border: 0;
    border-radius: var(--r);
    background: none;
    color: var(--fg-4);
    display: flex;
    align-items: center;
    justify-content: center;
  }
  .rm:hover:not(:disabled) {
    background: var(--hover);
    color: var(--danger);
  }
  .arow {
    display: flex;
    flex-direction: column;
    gap: 6px;
    padding-bottom: 6px;
  }
  .agrid {
    display: grid;
    grid-template-columns: 1.3fr 1fr 0.7fr 1fr;
    gap: 6px;
    margin: 0 38px 0 108px;
  }
  .adds {
    display: flex;
    gap: 16px;
    padding-left: 108px;
    margin-top: 2px;
  }
  .adds .link-btn {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    font-size: 12.5px;
  }
  .adds .link-btn:disabled {
    color: var(--fg-disabled);
  }
  .bday {
    display: flex;
    gap: 6px;
    align-items: center;
  }
  .bday .select {
    width: auto;
  }
  .yr {
    width: 70px;
  }
  .groups {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 5px;
    min-height: 30px;
    padding: 3px 6px;
    border: 1px solid var(--input-border);
    border-bottom-color: var(--input-border-bottom);
    border-radius: var(--r);
    background: var(--bg-input);
  }
  .groups:focus-within {
    border-bottom: 2px solid var(--accent);
  }
  .chip {
    display: inline-flex;
    align-items: center;
    gap: 3px;
    height: 22px;
    padding: 0 3px 0 9px;
    border-radius: 11px;
    background: var(--accent-soft);
    color: var(--fg);
    font-size: 12px;
  }
  .chip button {
    width: 18px;
    height: 18px;
    border: 0;
    border-radius: 50%;
    background: none;
    color: var(--fg-3);
    display: flex;
    align-items: center;
    justify-content: center;
  }
  .chip button:hover {
    background: var(--hover);
    color: var(--fg);
  }
  .ginput {
    flex: 1;
    min-width: 100px;
    height: 22px;
    border: 0;
    outline: none;
    background: none;
  }

  .side {
    width: 320px;
    flex: none;
    display: flex;
    flex-direction: column;
    gap: 12px;
    padding: 16px 20px 20px;
    border-left: 1px solid var(--divider);
    background: var(--bg-pane);
    border-bottom-right-radius: 8px;
  }
  .bcard {
    display: flex;
    gap: 12px;
    padding: 12px;
    min-height: 120px;
    border: 1px solid var(--border);
    border-radius: var(--r);
    background: var(--paper);
    color: #242424;
    box-shadow: 0 1px 3px rgba(0, 0, 0, 0.08);
  }
  .bcard .muted {
    color: #616161;
  }
  .btext {
    min-width: 0;
    display: flex;
    flex-direction: column;
    gap: 1px;
    font-size: 12.5px;
    line-height: 1.4;
  }
  .btext > div {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .bname {
    font-size: 15px;
    font-weight: 600;
    color: #0f6cbd;
    margin-bottom: 2px;
  }
  .bsmall {
    font-size: 11.5px;
  }
  .bsmall.link {
    color: #0f6cbd;
  }
  .pics {
    display: flex;
    gap: 6px;
  }
  .notes {
    flex: 1;
    min-height: 0;
    display: flex;
    flex-direction: column;
    gap: 4px;
  }
  .notes span {
    font-weight: 600;
    font-size: 12px;
    color: var(--fg-2);
  }
  .notes textarea {
    flex: 1;
    resize: none;
    line-height: 1.5;
  }
  /* Touch (styles/touch.css): 48px buttons, pickers and chips, and text at phone sizes. */
  :global(:root.touch) .tools {
    flex-wrap: wrap;
    row-gap: 4px;
  }
  :global(:root.touch) .tb {
    min-width: 64px;
    height: 60px;
    padding: 6px 8px 0;
    font-size: 13px;
  }
  :global(:root.touch) .sep {
    height: 48px;
  }
  :global(:root.touch) .book {
    font-size: var(--touch-text-2);
  }
  :global(:root.touch) .book .select,
  :global(:root.touch) .lsel {
    height: var(--touch-target);
    font-size: var(--touch-text);
  }
  :global(:root.touch) .bar {
    min-height: var(--touch-target);
    font-size: var(--touch-text-2);
  }
  :global(:root.touch) .lab,
  :global(:root.touch) .adds .link-btn,
  :global(:root.touch) .btext,
  :global(:root.touch) .notes span {
    font-size: var(--touch-text-2);
  }
  :global(:root.touch) .bsmall {
    font-size: 13px;
  }
  :global(:root.touch) h4 {
    font-size: 15px;
  }
  :global(:root.touch) .more,
  :global(:root.touch) .rm {
    width: var(--touch-target);
    height: var(--touch-target);
  }
  :global(:root.touch) .lrow {
    grid-template-columns: 116px minmax(0, 1fr) 48px;
    gap: 8px;
  }
  :global(:root.touch) .agrid {
    margin: 0 56px 0 124px;
  }
  :global(:root.touch) .adds {
    gap: 24px;
    padding-left: 124px;
    margin-top: 4px;
  }
  :global(:root.touch) .groups {
    min-height: calc(var(--touch-target) + 2px);
    gap: 6px;
    padding: 0 4px 0 8px;
  }
  :global(:root.touch) .chip {
    height: 34px;
    padding: 0 0 0 12px;
    border-radius: 17px;
    font-size: var(--touch-text-2);
  }
  :global(:root.touch) .chip button {
    width: var(--touch-target);
    height: var(--touch-target);
    margin: -7px -7px -7px -10px;
    background: none;
  }
  :global(:root.touch) .ginput {
    height: var(--touch-target);
    font-size: var(--touch-text);
  }
  /* Phone layout: one column, the card and notes under the form, each label over its field. */
  :global(:root.phone) .tools {
    padding: 4px 8px;
  }
  :global(:root.phone) .tools .grow {
    display: none;
  }
  :global(:root.phone) .book {
    flex-basis: 100%;
    padding: 0 6px 4px;
  }
  :global(:root.phone) .cols {
    flex-direction: column;
    overflow: auto;
  }
  :global(:root.phone) .form {
    flex: none;
    overflow: visible;
    padding: 12px 16px 16px;
  }
  :global(:root.phone) .grid {
    grid-template-columns: minmax(0, 1fr);
    gap: 4px;
  }
  :global(:root.phone) .grid > .lab {
    margin-top: 8px;
  }
  :global(:root.phone) .lrow {
    grid-template-columns: 112px minmax(0, 1fr) 48px;
  }
  :global(:root.phone) .agrid {
    grid-template-columns: minmax(0, 1fr) minmax(0, 1fr);
    margin: 0 56px 0 0;
  }
  :global(:root.phone) .adds {
    flex-wrap: wrap;
    padding-left: 0;
  }
  :global(:root.phone) .side {
    flex: none;
    width: auto;
    padding: 16px;
    border-left: 0;
    border-top: 1px solid var(--divider);
    border-radius: 0;
  }
  :global(:root.phone) .notes textarea {
    min-height: 160px;
  }
</style>
