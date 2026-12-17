<script lang="ts">
  // Left pane: date navigator, then the calendars grouped by Nextcloud account, each with its
  // colour and a show/hide tick.
  import { app } from "../../lib/stores.svelte";
  import type { Collection } from "../../lib/types-dav";
  import Icon from "../Icon.svelte";
  import { cal } from "./cal.svelte";
  import CalMiniMonth from "./CalMiniMonth.svelte";

  let closed = $state(new Set<number>());

  const groups = $derived.by(() => {
    const by = new Map<number, Collection[]>();
    for (const c of cal.eventCollections) {
      const list = by.get(c.davAccountId) ?? [];
      list.push(c);
      by.set(c.davAccountId, list);
    }
    return [...by].map(([accountId, cols]) => {
      const acc = cal.accounts.find((a) => a.id === accountId);
      let host = "";
      try {
        host = acc ? new URL(acc.serverUrl).host : "";
      } catch {
        host = acc?.serverUrl ?? "";
      }
      const label = by.size > 1 ? (acc?.name ?? `Account ${accountId}`) : "My Calendars";
      return { accountId, label, sub: acc ? `${acc.username}@${host}` : "", cols };
    });
  });

  function toggleGroup(id: number) {
    const s = new Set(closed);
    if (s.has(id)) s.delete(id);
    else s.add(id);
    closed = s;
  }

  function onContext(e: MouseEvent, c: Collection) {
    e.preventDefault();
    app.openMenu(e.clientX, e.clientY, [
      { label: c.visible ? "Hide this calendar" : "Show this calendar", checked: c.visible, action: () => cal.toggleVisible(c) },
      {
        label: "New Appointment in this calendar",
        icon: "calendar",
        disabled: c.readOnly,
        action: () => {
          cal.newAppointment();
          if (cal.editor) cal.editor.event.collectionId = c.id;
        },
      },
    ]);
  }
</script>

<div class="side">
  <CalMiniMonth />
  <div class="cals">
    {#each groups as g (g.accountId)}
      <button class="h" aria-expanded={!closed.has(g.accountId)} title={g.sub} onclick={() => toggleGroup(g.accountId)}>
        <Icon name={closed.has(g.accountId) ? "chevronRight" : "chevronDown"} size={12} />
        <span class="hl">{g.label}</span>
      </button>
      {#if !closed.has(g.accountId)}
        {#each g.cols as c (c.id)}
          <label class="cal" title={c.readOnly ? `${c.name} (read-only)` : c.name} oncontextmenu={(e) => onContext(e, c)}>
            <input type="checkbox" class="sr-only" checked={c.visible} onchange={() => cal.toggleVisible(c)} />
            <span class="box" class:on={c.visible} style="--c:{c.color ?? 'var(--accent)'}" aria-hidden="true">
              {#if c.visible}<svg viewBox="0 0 12 12"><path d="M2.5 6.2l2.3 2.3 4.7-5" /></svg>{/if}
            </span>
            <span class="name">{c.name}</span>
            {#if c.readOnly}<span class="ro" title="Read-only">
                <svg viewBox="0 0 12 12" aria-hidden="true"><rect x="2.5" y="5.5" width="7" height="5" rx="1" /><path d="M4 5.5V4a2 2 0 0 1 4 0v1.5" /></svg>
              </span>{/if}
          </label>
        {/each}
      {/if}
    {:else}
      {#if cal.loaded}
        <p class="empty">No calendars yet. Add a Nextcloud account to see yours here.</p>
      {/if}
    {/each}
  </div>
</div>

<style>
  .side {
    flex: 1;
    min-height: 0;
    overflow: auto;
    padding-top: 6px;
  }
  .cals {
    padding: 6px 0 10px;
    border-top: 1px solid var(--divider);
    margin-top: 2px;
  }
  .h {
    display: flex;
    align-items: center;
    gap: 6px;
    width: 100%;
    height: 30px;
    padding: 0 10px;
    border: 0;
    background: none;
    font-weight: 600;
    text-align: left;
    color: var(--fg);
  }
  .h:hover {
    background: var(--hover);
  }
  .h :global(.icon) {
    color: var(--fg-3);
  }
  .hl {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .cal {
    display: flex;
    align-items: center;
    gap: 9px;
    height: 30px;
    padding: 0 12px 0 28px;
    color: var(--fg-2);
  }
  .cal:hover {
    background: var(--hover);
  }
  .cal:focus-within {
    outline: 2px solid var(--focus-ring);
    outline-offset: -2px;
  }
  .box {
    flex: none;
    width: 15px;
    height: 15px;
    border: 1.5px solid var(--c);
    border-radius: var(--r-sm);
    display: flex;
    align-items: center;
    justify-content: center;
  }
  .box.on {
    background: var(--c);
  }
  .box svg {
    width: 11px;
    height: 11px;
    fill: none;
    stroke: #fff;
    stroke-width: 1.8;
    stroke-linecap: round;
    stroke-linejoin: round;
  }
  .name {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .ro svg {
    display: block;
    width: 12px;
    height: 12px;
    fill: none;
    stroke: var(--fg-4);
    stroke-width: 1.1;
  }
  .empty {
    margin: 8px 14px;
    color: var(--fg-3);
    font-size: 12.5px;
    line-height: 1.5;
  }
</style>
