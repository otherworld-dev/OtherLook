<script lang="ts">
  import { untrack } from "svelte";
  import { app } from "../../lib/stores.svelte";
  import { davState } from "../../lib/dav.svelte";
  import { people } from "../../lib/people.svelte";
  import { inTauri } from "../../lib/api";
  import Icon from "../Icon.svelte";
  import DavEmptyState from "../DavEmptyState.svelte";
  import ContactList from "../people/ContactList.svelte";
  import ContactCard from "../people/ContactCard.svelte";
  import ContactEditor from "../people/ContactEditor.svelte";
  import BusinessCards from "../people/BusinessCards.svelte";
  import GroupDialog from "../people/GroupDialog.svelte";
  import { CONTACTS_MIME } from "../../lib/people.svelte";

  let { part }: { part: "side" | "main" } = $props();

  let closed = $state<Record<string, boolean>>({});

  davState.ensure();

  // Load on first show and whenever Nextcloud reports changes (debounced in davState).
  $effect(() => {
    if (part !== "main") return;
    void davState.rev;
    void davState.accounts.length;
    untrack(() => void people.load());
  });

  // Mock-only URL params for screenshots: ?contact=new | edit, ?pview=list
  let applied = false;
  $effect(() => {
    if (part !== "main" || applied || inTauri || !people.all.length || !davState.accounts.length) return;
    applied = true;
    const p = new URLSearchParams(location.search);
    const v = p.get("pview");
    if (v === "list" || v === "people" || v === "card") untrack(() => people.setView(v));
    const g = p.get("pgroup");
    if (g) untrack(() => (people.group = people.existingGroup(g) ?? g));
    const gd = p.get("gdlg");
    if (gd === "new") untrack(() => people.newGroup());
    else if (gd === "rename" && g) untrack(() => (people.groupDialog = { mode: "rename", name: people.existingGroup(g) ?? g }));
    const pick = p.get("cpick")?.toLowerCase();
    if (pick) {
      const hit = people.all.find((c) => c.displayName.toLowerCase().includes(pick));
      if (hit) people.selectedId = hit.id;
    }
    const ed = p.get("contact");
    if (ed === "new") untrack(() => people.newContact());
    else if (ed === "edit") untrack(() => void people.edit());
  });

  const multi = $derived(davState.accounts.length > 1);

  function groupMenu(e: MouseEvent, g: string) {
    e.preventDefault();
    const bcc = app.settings["people.groupEmailBcc"] === "true";
    app.openMenu(e.clientX, e.clientY, [
      { label: "Email Group", icon: "mailNew", action: () => people.emailGroup(g) },
      { label: "Put Members in Bcc", icon: "bcc", checked: bcc, action: () => people.setGroupEmailBcc(!bcc) },
      { separator: true },
      { label: "Rename Group", icon: "folderRename", action: () => (people.groupDialog = { mode: "rename", name: g }) },
      { label: "Delete Group", icon: "delete", danger: true, action: () => people.confirmDeleteGroup(g) },
      { separator: true },
      { label: "New Contact Group", icon: "personAdd", action: () => people.newGroup() },
    ]);
  }

  const dragsContacts = (e: DragEvent) => !!e.dataTransfer?.types.includes(CONTACTS_MIME);
  function onDragOver(e: DragEvent, g: string) {
    if (!dragsContacts(e)) return;
    e.preventDefault();
    if (e.dataTransfer) e.dataTransfer.dropEffect = "copy";
    people.dropGroup = g;
  }
  function onDrop(e: DragEvent, g: string) {
    if (!dragsContacts(e)) return;
    e.preventDefault();
    let ids: number[] = [];
    try {
      ids = JSON.parse(e.dataTransfer?.getData(CONTACTS_MIME) || "[]");
    } catch {
      ids = [];
    }
    if (ids.length) void people.dropOnGroup(ids, g);
    else people.dropGroup = null;
  }
  const total = (id: number) => davState.byId.get(id)?.count ?? 0;
</script>

{#if part === "side"}
  <div class="side">
    <button class="h" onclick={() => (closed.books = !closed.books)} aria-expanded={!closed.books}>
      <Icon name={closed.books ? "chevronRight" : "chevronDown"} size={12} /> My Contacts
    </button>
    {#if !closed.books}
      {#each davState.accounts as acc (acc.id)}
        {#if multi}<div class="acct">{acc.name}</div>{/if}
        {#each davState.addressBooks.filter((b) => b.davAccountId === acc.id) as b (b.id)}
          <label class="row" title={b.readOnly ? `${b.name} (read-only)` : b.name}>
            <input type="checkbox" checked={b.visible} onchange={(e) => void davState.setVisible(b.id, e.currentTarget.checked)} />
            <span class="nm">{b.name}</span>
            {#if b.readOnly}<span class="lock" title="Read-only"><Icon name="lock" size={12} /></span>{/if}
            <span class="n">{total(b.id)}</span>
          </label>
        {/each}
      {:else}
        {#if davState.loaded}
          <button class="row add" onclick={() => (app.dialog = { kind: "nextcloud" })}><Icon name="plus" size={14} /> Add a Nextcloud account…</button>
        {/if}
      {/each}
    {/if}

    {#if davState.accounts.length}
      <button class="h" onclick={() => (closed.groups = !closed.groups)} aria-expanded={!closed.groups}>
        <Icon name={closed.groups ? "chevronRight" : "chevronDown"} size={12} /> Groups
      </button>
      {#if !closed.groups}
        <button class="row g" class:on={people.group === null} onclick={() => (people.group = null)}>
          <Icon name="person" size={15} /> <span class="nm">All contacts</span>
        </button>
        {#each people.groups as [g, n] (g)}
          <button
            class="row g"
            class:on={people.group === g}
            class:drop={people.dropGroup === g}
            onclick={() => (people.group = g)}
            oncontextmenu={(e) => groupMenu(e, g)}
            ondragover={(e) => onDragOver(e, g)}
            ondragleave={() => people.dropGroup === g && (people.dropGroup = null)}
            ondrop={(e) => onDrop(e, g)}
            title="Right-click for Email, Rename and Delete. Drop contacts here to add them."
          >
            <Icon name="people" size={15} /> <span class="nm">{g}</span> <span class="n">{n}</span>
          </button>
        {/each}
        <button class="row add" onclick={() => people.newGroup()}><Icon name="plus" size={14} /> New Contact Group…</button>
      {/if}
    {/if}
  </div>
{:else}
  <section class="people" class:list={people.view === "list"} class:cards={people.view === "card"}>
    {#if !davState.loaded}
      <div class="blank"></div>
    {:else if !davState.accounts.length}
      <DavEmptyState what="contacts" icon="people" />
    {:else}
      {#if people.view === "card"}
        <div class="cardcol">
          <div class="cbar">
            <label class="csearch">
              <Icon name="search" size={14} />
              <input
                value={people.query}
                oninput={(e) => people.setQuery(e.currentTarget.value)}
                onkeydown={(e) => e.key === "Escape" && people.query && (e.stopPropagation(), people.setQuery(""))}
                placeholder="Search Contacts"
                aria-label="Search contacts"
                spellcheck="false"
              />
            </label>
            {#if people.group}<span class="gname"><Icon name="people" size={14} /> {people.group}</span>{/if}
            <span class="ccount">{people.shown.length} {people.shown.length === 1 ? "contact" : "contacts"}</span>
          </div>
          <BusinessCards />
        </div>
      {:else}
        <div class="listcol"><ContactList /></div>
      {/if}
      {#if people.current}
        {#key people.current.id}
          <ContactCard summary={people.current} />
        {/key}
      {:else}
        <div class="nocard">
          <Icon name="person" size={40} />
          <span>{people.shown.length ? "Select a contact to see their details." : ""}</span>
        </div>
      {/if}
    {/if}
  </section>
  {#if people.editor}
    {#key people.editor}
      <ContactEditor initial={people.editor.contact} />
    {/key}
  {/if}
  {#if people.groupDialog}
    {#key people.groupDialog}
      <GroupDialog dlg={people.groupDialog} />
    {/key}
  {/if}
{/if}

<style>
  .side {
    flex: 1;
    overflow: auto;
    padding: 8px 0;
  }
  .h {
    display: flex;
    align-items: center;
    gap: 6px;
    width: 100%;
    height: 30px;
    padding: 0 10px;
    margin-top: 4px;
    border: 0;
    background: none;
    color: var(--fg);
    font-weight: 600;
    text-align: left;
  }
  .h:hover {
    background: var(--hover);
  }
  .h :global(.icon) {
    color: var(--fg-3);
  }
  .acct {
    padding: 6px 12px 2px 26px;
    font-size: 11.5px;
    color: var(--fg-4);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .row {
    display: flex;
    align-items: center;
    gap: 8px;
    width: 100%;
    height: 30px;
    padding: 0 12px 0 26px;
    border: 0;
    background: none;
    color: var(--fg-2);
    text-align: left;
  }
  .row:hover {
    background: var(--hover);
  }
  .row input {
    accent-color: var(--accent);
    width: 15px;
    height: 15px;
    margin: 0;
    flex: none;
  }
  .row.on {
    background: var(--sel);
    color: var(--fg);
  }
  .row :global(.icon) {
    color: var(--fg-3);
    flex: none;
  }
  .row.add {
    color: var(--accent-text);
  }
  .row.drop {
    background: var(--accent-soft);
    box-shadow: inset 0 0 0 1px var(--accent);
    color: var(--fg);
  }
  .row.add :global(.icon) {
    color: var(--accent-text);
  }
  .nm {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .lock {
    display: flex;
    color: var(--fg-4);
  }
  .n {
    margin-left: auto;
    padding-left: 8px;
    color: var(--fg-4);
    font-size: 12px;
    font-variant-numeric: tabular-nums;
  }

  .people {
    flex: 1;
    height: 100%;
    display: flex;
    background: var(--bg);
    min-width: 0;
  }
  .blank {
    flex: 1;
  }
  .listcol {
    width: 330px;
    flex: none;
    min-height: 0;
    border-right: 1px solid var(--border);
  }
  .list .listcol {
    width: auto;
    flex: 1 1 62%;
    min-width: 520px;
  }
  .cardcol {
    flex: 1 1 66%;
    min-width: 300px;
    min-height: 0;
    display: flex;
    flex-direction: column;
    border-right: 1px solid var(--border);
  }
  .cbar {
    flex: none;
    display: flex;
    align-items: center;
    gap: 12px;
    padding: 8px 10px 6px;
    border-bottom: 1px solid var(--divider);
  }
  .csearch {
    display: flex;
    align-items: center;
    gap: 8px;
    width: 300px;
    height: 30px;
    padding: 0 10px;
    border: 1px solid var(--input-border);
    border-radius: var(--r);
    color: var(--fg-3);
    background: var(--bg-input);
  }
  .csearch:focus-within {
    border-color: var(--accent);
  }
  .csearch input {
    flex: 1;
    min-width: 0;
    border: 0;
    outline: none;
    background: none;
    color: var(--fg);
  }
  .gname {
    display: flex;
    align-items: center;
    gap: 6px;
    font-weight: 600;
    color: var(--fg-2);
  }
  .gname :global(.icon) {
    color: var(--fg-3);
  }
  .ccount {
    margin-left: auto;
    color: var(--fg-4);
    font-size: 12px;
  }
  .cards > :global(.card) {
    flex: 0 1 400px;
    min-width: 340px;
    padding: 22px 24px;
  }
  .list :global(.card) {
    flex: 0 1 440px;
    min-width: 360px;
    padding: 22px 24px;
  }
  .list :global(.card .top) {
    gap: 16px;
  }
  .nocard {
    flex: 1;
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    gap: 10px;
    color: var(--fg-4);
  }
</style>
