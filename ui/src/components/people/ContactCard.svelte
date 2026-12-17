<script lang="ts">
  import * as api from "../../lib/api";
  import * as dav from "../../lib/api-dav";
  import { app } from "../../lib/stores.svelte";
  import { ADDRESS_LABELS, EMAIL_LABELS, PHONE_LABELS, URL_LABELS, birthdayText, labelText, people } from "../../lib/people.svelte";
  import type { MessageSummary } from "../../lib/types";
  import type { Contact, ContactSummary } from "../../lib/types-dav";
  import { errText, listDate } from "../../lib/format";
  import Icon from "../Icon.svelte";
  import ContactAvatar from "./ContactAvatar.svelte";
  import { thisDevice } from "../../lib/mobile.svelte";

  let { summary }: { summary: ContactSummary } = $props();

  let contact = $state<Contact | null>(null);
  let failed = $state("");
  let recent = $state<MessageSummary[] | null>(null);

  const readOnly = $derived(people.isReadOnly(summary.collectionId));

  $effect(() => {
    const id = summary.id;
    void people.cardRev;
    failed = "";
    let live = true;
    dav
      .getContact(id)
      .then((c) => live && (contact = c))
      .catch((e) => live && ((contact = null), (failed = errText(e))));
    return () => (live = false);
  });

  $effect(() => {
    const emails = contact?.id === summary.id ? contact.emails.map((e) => e.value) : [];
    recent = null;
    if (!emails.length) {
      recent = [];
      return;
    }
    let live = true;
    Promise.all(emails.slice(0, 3).map((e) => dav.recentMailWith(e, 6).catch(() => [] as MessageSummary[])))
      .then((lists) => {
        if (!live) return;
        const seen = new Set<number>();
        recent = lists
          .flat()
          .filter((m) => !seen.has(m.id) && seen.add(m.id))
          .sort((a, b) => b.date - a.date)
          .slice(0, 6);
      });
    return () => (live = false);
  });

  const c = $derived(contact?.id === summary.id ? contact : null);
  const role = $derived(c ? [c.title, c.organization].filter(Boolean).join(", ") : [summary.title, summary.organization].filter(Boolean).join(", "));

  function addressLines(a: Contact["addresses"][number]) {
    return [a.street, [a.locality, a.region].filter(Boolean).join(", "), a.postcode, a.country].filter((s) => s && s.trim());
  }

  function emailTo(email: string) {
    people.email([{ name: summary.displayName, email }]);
  }

  function openUrl(u: string) {
    const url = /^https?:\/\//i.test(u) ? u : `https://${u}`;
    void api.openUrl(url).catch((e) => app.notify(errText(e)));
  }
</script>

<article class="card" aria-label="Contact card">
  <header class="top">
    <ContactAvatar id={summary.id} name={summary.displayName} email={summary.email} hasPhoto={summary.hasPhoto} size={88} />
    <div class="who">
      <h2>{summary.displayName}</h2>
      {#if role}<div class="role">{role}</div>{/if}
      {#if c?.nickname}<div class="nick muted">“{c.nickname}”</div>{/if}
      <div class="acts">
        <button class="btn small" disabled={!summary.email} onclick={() => summary.email && emailTo(summary.email)}><Icon name="mail" size={14} /> Email</button>
        <button class="btn small" onclick={() => app.notify("Meeting invitations arrive with the calendar in a coming update.", "info")}><Icon name="meeting" size={14} /> Meeting</button>
        <button class="btn small" disabled={readOnly} onclick={() => void people.edit(summary.id)}><Icon name="drafts" size={14} /> Edit</button>
        <button class="btn small icon-only" title="Delete" aria-label="Delete" disabled={readOnly} onclick={() => people.confirmDelete(summary.id)}><Icon name="delete" size={14} /></button>
      </div>
    </div>
  </header>

  {#if readOnly}
    <div class="ro"><Icon name="info" size={14} /> {people.bookName(summary.collectionId)} is read-only on your Nextcloud, so this contact can't be edited here.</div>
  {/if}

  {#if failed}
    <div class="ro err"><Icon name="warning" size={14} /> {failed}</div>
  {:else if c}
    <section>
      <h3>Contact information</h3>
      <div class="grid">
        {#each c.emails as e, i (i)}
          <span class="k"><Icon name="mail" size={14} /></span>
          <span class="lbl">{labelText(EMAIL_LABELS, e.label)}</span>
          <span class="v"><button class="link-btn" onclick={() => emailTo(e.value)}>{e.value}</button></span>
        {/each}
        {#each c.phones as p, i (i)}
          <span class="k"><Icon name="phone" size={14} /></span>
          <span class="lbl">{labelText(PHONE_LABELS, p.label)}</span>
          <span class="v num">{p.value}</span>
        {/each}
        {#each c.addresses as a, i (i)}
          <span class="k top"><Icon name="location" size={14} /></span>
          <span class="lbl top">{labelText(ADDRESS_LABELS, a.label)}</span>
          <span class="v addr">{#each addressLines(a) as line}<span>{line}</span>{/each}</span>
        {/each}
        {#each c.urls as u, i (i)}
          <span class="k"><Icon name="globe" size={14} /></span>
          <span class="lbl">{labelText(URL_LABELS, u.label)}</span>
          <span class="v"><button class="link-btn" onclick={() => openUrl(u.value)}>{u.value.replace(/^https?:\/\//, "")}</button></span>
        {/each}
        {#if c.birthday}
          <span class="k"><Icon name="cake" size={14} /></span>
          <span class="lbl">Birthday</span>
          <span class="v">{birthdayText(c.birthday)}</span>
        {/if}
        {#if !c.emails.length && !c.phones.length && !c.addresses.length && !c.urls.length && !c.birthday}
          <span class="k"></span><span class="v muted wide">No contact details yet.</span>
        {/if}
      </div>
    </section>

    {#if c.groups.length}
      <section>
        <h3>Groups</h3>
        <div class="chips">
          {#each c.groups as g}
            <button class="chip" onclick={() => (people.group = g)} title="Show everyone in {g}"><Icon name="people" size={12} /> {g}</button>
          {/each}
        </div>
      </section>
    {/if}

    {#if c.notes.trim()}
      <section>
        <h3>Notes</h3>
        <p class="notes">{c.notes}</p>
      </section>
    {/if}

    <section>
      <h3>Recent mail</h3>
      {#if recent === null}
        <div class="muted pad"><span class="spinner"></span></div>
      {:else}
        {#each recent as m (m.id)}
          <button class="rm" onclick={() => void people.openMessage(m)} title="Open in Mail">
            <Icon name={m.fromEmail.toLowerCase() === (summary.email ?? "").toLowerCase() ? "inbox" : "sent"} size={14} />
            <span class="rs">{m.subject || "(no subject)"}</span>
            <span class="rd">{listDate(m.date)}</span>
          </button>
        {:else}
          <div class="muted pad">No mail with {summary.displayName.split(" ")[0]} on {thisDevice} yet.</div>
        {/each}
      {/if}
    </section>

    <div class="foot muted">In {people.bookName(summary.collectionId)}</div>
  {/if}
</article>

<style>
  .card {
    flex: 1;
    min-width: 0;
    overflow: auto;
    padding: 26px 34px 30px;
  }
  .top {
    display: flex;
    gap: 22px;
    align-items: center;
  }
  .who {
    min-width: 0;
  }
  h2 {
    margin: 0;
    font-size: 24px;
    font-weight: 600;
    letter-spacing: -0.01em;
    line-height: 1.2;
    user-select: text;
  }
  .role {
    color: var(--fg-2);
    margin-top: 3px;
    user-select: text;
  }
  .nick {
    margin-top: 1px;
    font-size: 12.5px;
  }
  .acts {
    display: flex;
    flex-wrap: wrap;
    gap: 6px;
    margin-top: 12px;
  }
  .acts :global(.icon) {
    color: var(--accent-text);
  }
  .acts .btn:disabled :global(.icon) {
    color: var(--fg-disabled);
  }
  .icon-only {
    width: 28px;
    padding: 0;
  }
  .ro {
    display: flex;
    align-items: center;
    gap: 8px;
    max-width: 560px;
    margin-top: 18px;
    padding: 7px 10px;
    border-radius: var(--r);
    background: var(--bg-sunken);
    color: var(--fg-2);
    font-size: 12.5px;
  }
  .ro.err {
    background: var(--danger-bg);
    color: var(--danger);
  }
  section {
    margin-top: 26px;
    max-width: 560px;
  }
  h3 {
    margin: 0 0 10px;
    padding-bottom: 6px;
    border-bottom: 1px solid var(--divider);
    font-size: 13px;
    font-weight: 600;
  }
  .grid {
    display: grid;
    grid-template-columns: 22px 92px 1fr;
    gap: 9px 8px;
    align-items: center;
  }
  .k {
    color: var(--fg-3);
    display: flex;
  }
  .lbl {
    color: var(--fg-3);
    font-size: 12.5px;
  }
  .top.k,
  .lbl.top {
    align-self: start;
    padding-top: 1px;
  }
  .v {
    user-select: text;
    min-width: 0;
    overflow-wrap: anywhere;
  }
  .wide {
    grid-column: 2 / -1;
  }
  .num {
    font-variant-numeric: tabular-nums;
  }
  .addr {
    display: flex;
    flex-direction: column;
    line-height: 1.45;
    white-space: pre-line;
  }
  .chips {
    display: flex;
    flex-wrap: wrap;
    gap: 6px;
  }
  .chip {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    height: 24px;
    padding: 0 10px;
    border: 1px solid var(--border);
    border-radius: 12px;
    background: var(--bg-pane);
    color: var(--fg-2);
    font-size: 12px;
  }
  .chip:hover {
    background: var(--hover);
    border-color: var(--border-strong);
  }
  .chip :global(.icon) {
    color: var(--accent-text);
  }
  .notes {
    margin: 0;
    white-space: pre-wrap;
    line-height: 1.55;
    color: var(--fg-2);
    user-select: text;
  }
  .rm {
    display: flex;
    align-items: center;
    gap: 10px;
    width: 100%;
    padding: 7px 6px;
    border: 0;
    border-bottom: 1px solid var(--divider);
    background: none;
    text-align: left;
    color: var(--fg);
  }
  .rm:hover {
    background: var(--hover);
  }
  .rm :global(.icon) {
    color: var(--fg-3);
  }
  .rs {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .rd {
    color: var(--fg-3);
    font-size: 12px;
    white-space: nowrap;
    font-variant-numeric: tabular-nums;
  }
  .pad {
    padding: 6px 0;
  }
  .foot {
    margin-top: 22px;
    font-size: 12px;
    color: var(--fg-4);
  }
</style>
