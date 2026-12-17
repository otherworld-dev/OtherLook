<script lang="ts">
  // New Contact Group (name it, tick its members) and Rename Group. A Nextcloud contact
  // group is the CATEGORIES on its members' cards, so a new group needs at least one member.
  import Dialog from "../Dialog.svelte";
  import Icon from "../Icon.svelte";
  import ContactAvatar from "./ContactAvatar.svelte";
  import { app } from "../../lib/stores.svelte";
  import { people } from "../../lib/people.svelte";
  import { errText } from "../../lib/format";

  let { dlg }: { dlg: { mode: "new" } | { mode: "rename"; name: string } } = $props();

  // svelte-ignore state_referenced_locally
  let name = $state(dlg.mode === "rename" ? dlg.name : "");
  let query = $state("");
  let picked = $state<Set<number>>(new Set(people.current ? [people.current.id] : []));
  let error = $state("");
  let busy = $state(false);

  const ROW = 34;
  let scrollTop = $state(0);
  let height = $state(300);

  /** Contacts in address books that are shown and writable, matching the search. */
  const candidates = $derived.by(() => {
    const books = new Set(people.writableBooks.filter((b) => b.visible).map((b) => b.id));
    const q = query.trim().toLowerCase();
    const shown = people.all.filter((c) => books.has(c.collectionId));
    if (!q) return shown;
    return shown.filter((c) => [c.displayName, c.email, c.organization].some((x) => x?.toLowerCase().includes(q)));
  });
  const first = $derived(Math.max(0, Math.floor(scrollTop / ROW) - 6));
  const last = $derived(Math.min(candidates.length, Math.ceil((scrollTop + height) / ROW) + 6));
  const existing = $derived(dlg.mode === "new" && name.trim() ? people.existingGroup(name) : null);

  function toggle(id: number) {
    const s = new Set(picked);
    if (s.has(id)) s.delete(id);
    else s.add(id);
    picked = s;
  }

  async function ok() {
    if (busy) return;
    error = "";
    const n = name.trim();
    if (!n) return void (error = "Enter a name for the group.");
    if (dlg.mode === "new" && !picked.size) return void (error = "Tick at least one contact: a Nextcloud group exists through its members.");
    busy = true;
    try {
      if (dlg.mode === "rename") {
        const into = people.existingGroup(n);
        const merging = !!into && into.toLowerCase() !== dlg.name.toLowerCase();
        await people.renameGroup(dlg.name, n);
        if (merging) app.notify(`${dlg.name} was merged into ${into}.`, "info");
      } else {
        const added = await people.addToGroup([...picked], n, true);
        const who = `${added} contact${added === 1 ? "" : "s"}`;
        app.notify(existing ? `Added ${who} to ${existing}.` : `Made the group ${n} with ${who}.`, "info");
      }
      people.groupDialog = null;
    } catch (e) {
      error = errText(e);
    } finally {
      busy = false;
    }
  }
</script>

<Dialog title={dlg.mode === "rename" ? "Rename Group" : "New Contact Group"} width={dlg.mode === "rename" ? 400 : 520} onclose={() => (people.groupDialog = null)}>
  <form
    id="groupdlg"
    onsubmit={(e) => {
      e.preventDefault();
      void ok();
    }}
  >
    {#if error}
      <div class="err" role="alert"><Icon name="warning" size={15} />{error}</div>
    {/if}
    <label class="field">
      <span>Name</span>
      <input class="input" bind:value={name} placeholder="e.g. Choir" spellcheck="false" data-autofocus />
    </label>
    {#if dlg.mode === "rename"}
      <p class="muted">Renames the group on every contact in it, here and on your Nextcloud.</p>
    {:else}
      {#if existing}
        <p class="note"><Icon name="info" size={14} /> {existing} already exists: the contacts you tick are added to it.</p>
      {/if}
      <div class="pick">
        <div class="ph">
          <span>Members</span>
          <span class="count">{picked.size} selected</span>
        </div>
        <label class="search">
          <Icon name="search" size={14} />
          <input bind:value={query} placeholder="Find contacts by name, email or company" aria-label="Find contacts" spellcheck="false" />
        </label>
        <div class="vp" bind:clientHeight={height} onscroll={(e) => (scrollTop = e.currentTarget.scrollTop)} role="listbox" aria-multiselectable="true" aria-label="Contacts" tabindex="-1">
          <div class="spacer" style="height:{candidates.length * ROW}px">
            {#each candidates.slice(first, last) as c, i (c.id)}
              <label class="row" class:on={picked.has(c.id)} style="top:{(first + i) * ROW}px">
                <input type="checkbox" checked={picked.has(c.id)} onchange={() => toggle(c.id)} />
                <ContactAvatar id={c.id} name={c.displayName} email={c.email} hasPhoto={c.hasPhoto} size={24} />
                <span class="nm">{c.displayName}</span>
                <span class="em">{c.email ?? ""}</span>
              </label>
            {/each}
          </div>
          {#if !candidates.length}
            <div class="none">{query ? `No contacts match “${query}”.` : "No contacts in a writable address book."}</div>
          {/if}
        </div>
      </div>
    {/if}
  </form>
  {#snippet footer()}
    <span style="flex:1"></span>
    <button class="btn" type="button" onclick={() => (people.groupDialog = null)}>Cancel</button>
    <button class="btn primary" type="submit" form="groupdlg" disabled={busy || !name.trim()}>
      {dlg.mode === "rename" ? "Rename" : existing ? "Add to Group" : "Create Group"}
    </button>
  {/snippet}
</Dialog>

<style>
  form {
    display: flex;
    flex-direction: column;
    gap: 10px;
  }
  .field {
    display: flex;
    flex-direction: column;
    gap: 4px;
  }
  .field span {
    color: var(--fg-2);
    font-size: 12.5px;
  }
  .muted {
    margin: 0;
    color: var(--fg-3);
    font-size: 12.5px;
  }
  .note,
  .err {
    display: flex;
    align-items: center;
    gap: 8px;
    margin: 0;
    padding: 6px 10px;
    border-radius: var(--r);
    font-size: 12.5px;
  }
  .note {
    background: var(--accent-tint);
    color: var(--fg-2);
  }
  .err {
    background: var(--danger-bg);
    color: var(--danger);
  }
  .pick {
    display: flex;
    flex-direction: column;
    border: 1px solid var(--border);
    border-radius: var(--r);
    overflow: hidden;
  }
  .ph {
    display: flex;
    justify-content: space-between;
    padding: 6px 10px;
    background: var(--bg-pane);
    border-bottom: 1px solid var(--divider);
    font-weight: 600;
    font-size: 12.5px;
  }
  .count {
    font-weight: 400;
    color: var(--fg-3);
  }
  .search {
    display: flex;
    align-items: center;
    gap: 8px;
    height: 30px;
    padding: 0 10px;
    border-bottom: 1px solid var(--divider);
    color: var(--fg-3);
  }
  .search input {
    flex: 1;
    border: 0;
    outline: none;
    background: none;
    color: var(--fg);
  }
  .vp {
    position: relative;
    height: 280px;
    overflow-y: auto;
    outline: none;
  }
  .spacer {
    position: relative;
  }
  .row {
    position: absolute;
    left: 0;
    right: 0;
    height: 34px;
    display: flex;
    align-items: center;
    gap: 10px;
    padding: 0 10px;
  }
  .row:hover {
    background: var(--hover);
  }
  .row.on {
    background: var(--sel);
  }
  .row input {
    margin: 0;
    width: 15px;
    height: 15px;
    accent-color: var(--accent);
  }
  .nm {
    flex: 0 1 auto;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .em {
    margin-left: auto;
    padding-left: 10px;
    color: var(--fg-3);
    font-size: 12px;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .none {
    position: absolute;
    inset: 0 0 auto;
    padding: 14px;
    color: var(--fg-3);
  }
</style>
