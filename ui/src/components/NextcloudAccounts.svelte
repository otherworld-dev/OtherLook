<script lang="ts">
  import { app } from "../lib/stores.svelte";
  import { davState } from "../lib/dav.svelte";
  import { errText } from "../lib/format";
  import Icon from "./Icon.svelte";
  import { thisDevice } from "../lib/mobile.svelte";
  import { askScope, startSyncState, setSynced, isSynced, syncOn } from "../lib/sync.svelte";
  import type { RemoveScope } from "../lib/types";

  startSyncState();

  davState.ensure();

  let confirmRemove = $state<number | null>(null);
  let removing = $state(false);
  let error = $state("");

  async function remove(id: number, scope?: RemoveScope) {
    removing = true;
    error = "";
    try {
      await davState.removeAccount(id, scope);
      confirmRemove = null;
    } catch (e) {
      error = errText(e);
    } finally {
      removing = false;
    }
  }

  function kindText(c: (typeof davState.collections)[number]) {
    if (c.kind === "addressBook") return "Address book";
    if (c.supportsEvents && c.supportsTasks) return "Calendar and tasks";
    return c.supportsTasks ? "Tasks" : "Calendar";
  }
</script>

<div class="head">
  <h3>Nextcloud accounts</h3>
  <button class="btn small" onclick={() => (app.dialog = { kind: "nextcloud" })}><Icon name="plus" size={13} /> Add Nextcloud…</button>
</div>
<ul class="accts">
  {#each davState.accounts as a (a.id)}
    {@const cols = davState.collections.filter((c) => c.davAccountId === a.id)}
    <li>
      <div class="arow">
        <span class="ic"><Icon name="cloud" size={16} /></span>
        <div class="ainfo">
          <div class="aname">{a.name} <span class="muted">{a.username}</span></div>
          <div class="muted small">{a.serverUrl}{a.acceptInvalidCerts ? " · accepts invalid certificates" : ""}</div>
        </div>
        {#if confirmRemove !== a.id}
          <button class="btn small" onclick={() => void davState.syncNow(a.id)} title="Sync this account now"><Icon name="sync" size={13} /> Sync</button>
          <button class="btn small danger" onclick={() => (confirmRemove = a.id)}>Remove…</button>
        {/if}
      </div>
      {#if confirmRemove === a.id}
        <div class="confirm">
          <span class:wide={askScope("dav", a.id)}>Remove {a.name}? Its contacts, calendars and tasks are deleted from {thisDevice}. Nothing changes on the server.{#if askScope("dav", a.id)}{" "}It is also synced to your other devices: remove it from here only, or from all of them?{/if}</span>
          <button class="btn small" onclick={() => (confirmRemove = null)}>Cancel</button>
          {#if askScope("dav", a.id)}
            <button class="btn small primary" disabled={removing} onclick={() => void remove(a.id, "thisComputer")}>Remove from this computer</button>
            <button class="btn small danger" disabled={removing} onclick={() => void remove(a.id, "everywhere")}>Remove from all my devices</button>
          {:else}
            <button class="btn small primary" disabled={removing} onclick={() => void remove(a.id)}>Remove</button>
          {/if}
        </div>
      {/if}
      {#if syncOn()}
        <label class="check tick">
          <input type="checkbox" checked={isSynced("dav", a.id)} onchange={(e) => void setSynced("dav", a.id, e.currentTarget.checked).catch((err) => (error = errText(err)))} />
          Sync this account to my other devices
        </label>
      {/if}
      <div class="cols" role="group" aria-label="What to show from {a.name}">
        {#each cols as c (c.id)}
          <label class="col">
            <input
              type="checkbox"
              checked={c.visible}
              style="accent-color:{c.color ?? 'var(--accent)'}"
              onchange={(e) => void davState.setVisible(c.id, e.currentTarget.checked)}
            />
            <span class="sw" style="background:{c.color ?? 'var(--fg-4)'}"></span>
            <span class="cn">{c.name}</span>
            <span class="muted kind">{kindText(c)}{c.readOnly ? " · read-only" : ""}</span>
            <span class="muted cnt">{c.count}</span>
          </label>
        {/each}
      </div>
    </li>
  {:else}
    <li class="muted none">No Nextcloud account yet. Add one to sync contacts, calendars and tasks.</li>
  {/each}
</ul>
{#if error}
  <div class="err"><Icon name="warning" size={15} /> {error}</div>
{/if}

<style>
  .head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    margin-top: 10px;
  }
  h3 {
    margin: 16px 0 10px;
    font-size: 14px;
    font-weight: 600;
  }
  .accts {
    list-style: none;
    margin: 0;
    padding: 0;
    border: 1px solid var(--border);
    border-radius: var(--r-lg);
  }
  .accts > li {
    padding: 12px 14px;
  }
  .accts > li + li {
    border-top: 1px solid var(--divider);
  }
  .none {
    padding: 12px 14px;
  }
  .arow {
    display: flex;
    align-items: flex-start;
    gap: 10px;
  }
  .ic {
    width: 26px;
    height: 26px;
    flex: none;
    border-radius: 50%;
    background: var(--accent-soft);
    color: var(--accent-text);
    display: flex;
    align-items: center;
    justify-content: center;
  }
  .ainfo {
    flex: 1;
    min-width: 0;
  }
  .aname {
    font-weight: 600;
  }
  .aname .muted {
    font-weight: 400;
    margin-left: 6px;
  }
  .small {
    font-size: 12px;
    margin-top: 2px;
  }
  .tick {
    margin: 8px 0 0 36px;
    font-size: 12.5px;
    color: var(--fg-2);
  }
  .confirm {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 8px;
    margin: 10px 0 0 36px;
    padding: 8px 10px;
    border-radius: var(--r);
    background: var(--danger-bg);
  }
  .confirm span {
    flex: 1 1 240px;
  }
  .confirm span.wide {
    flex-basis: 100%;
  }
  .cols {
    margin: 8px 0 0 36px;
    display: flex;
    flex-direction: column;
  }
  .col {
    display: grid;
    grid-template-columns: 16px 10px minmax(0, 1fr) auto 40px;
    gap: 8px;
    align-items: center;
    height: 28px;
    padding: 0 6px;
    border-radius: var(--r);
  }
  .col:hover {
    background: var(--hover);
  }
  .col input {
    width: 15px;
    height: 15px;
    margin: 0;
  }
  .sw {
    width: 10px;
    height: 10px;
    border-radius: 2px;
  }
  .cn {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .kind {
    font-size: 12px;
  }
  .cnt {
    text-align: right;
    font-size: 12px;
    font-variant-numeric: tabular-nums;
  }
  .err {
    display: flex;
    align-items: center;
    gap: 8px;
    margin-top: 12px;
    padding: 8px 10px;
    border-radius: var(--r);
    background: var(--danger-bg);
    color: var(--danger);
  }
  /* Touch (styles/touch.css): each calendar or address book a 48px row. */
  :global(:root.touch) .col {
    grid-template-columns: 20px 10px minmax(0, 1fr) auto 40px;
    gap: 12px;
    height: var(--touch-target);
  }
  :global(:root.touch) .col input {
    width: 20px;
    height: 20px;
  }
  :global(:root.touch) .small,
  :global(:root.touch) .tick {
    font-size: var(--touch-text-2);
  }
  :global(:root.touch) .tick {
    margin-top: 4px;
  }
  /* Phone: the account's buttons on a line of their own under it, and its calendars and
     address books the full width. */
  :global(:root.phone) .arow {
    flex-wrap: wrap;
    row-gap: 10px;
  }
  :global(:root.phone) .ainfo {
    flex-basis: calc(100% - 36px);
  }
  :global(:root.phone) .ainfo + :global(.btn) {
    margin-left: 36px;
  }
  :global(:root.phone) .cols,
  :global(:root.phone) .tick,
  :global(:root.phone) .confirm {
    margin-left: 0;
  }
</style>
