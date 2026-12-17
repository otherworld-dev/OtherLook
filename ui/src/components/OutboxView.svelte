<script lang="ts">
  // The Outbox: messages scheduled with Send Later, waiting for their time. Not an IMAP
  // folder; the engine keeps them and sends them (see crates/engine/src/outbox.rs).
  import { app, type MenuItem } from "../lib/stores.svelte";
  import { whenLong, whenShort } from "../lib/schedule";
  import type { OutboxItem } from "../lib/types";
  import Icon from "./Icon.svelte";
  import { isAndroid, mobile } from "../lib/mobile.svelte";

  const items = $derived(app.outboxShown);
  const selected = $derived(items.find((o) => o.id === app.outboxSel) ?? null);
  const busy = (o: OutboxItem | null) => !o || o.status === "sending";
  const account = $derived(app.outboxAccount == null ? null : app.accountById.get(app.outboxAccount));
  // Phones get stacked rows and an icon-only toolbar, like the message list's cards.
  const card = $derived(mobile.active);

  function status(o: OutboxItem): { text: string; kind: "" | "busy" | "bad" | "warn" } {
    switch (o.status) {
      case "sending":
        return { text: "Sending…", kind: "busy" };
      case "failed":
        return { text: `Not sent: ${o.lastError ?? "it failed"}`, kind: "bad" };
      case "unconfirmed":
        return { text: `May have been sent: ${o.lastError ?? "the server didn't confirm it"}`, kind: "warn" };
      case "heldOverdue":
        return { text: `Held: more than six hours overdue (OtherLook was closed or the ${isAndroid ? "phone" : "computer"} asleep). Send Now, Edit or Don't Send.`, kind: "warn" };
      default:
        if (o.lastError && o.nextAttempt)
          return { text: `Trying again ${whenShort(o.nextAttempt)}: ${o.lastError}`, kind: "warn" };
        return { text: "Scheduled", kind: "" };
    }
  }

  function menuFor(o: OutboxItem): MenuItem[] {
    return [
      { label: "Send Now", icon: "send", disabled: busy(o), action: () => app.sendScheduledNow(o.id) },
      { label: "Edit", icon: "drafts", disabled: busy(o), action: () => app.editScheduled(o.id) },
      { separator: true },
      { label: "Don't Send…", icon: "delete", danger: true, disabled: busy(o), action: () => app.confirmCancelScheduled(o) },
    ];
  }

  function rowMenu(e: MouseEvent, o: OutboxItem) {
    e.preventDefault();
    app.outboxSel = o.id;
    app.openMenu(e.clientX, e.clientY, menuFor(o), 200);
  }

  function onKey(e: KeyboardEvent) {
    const i = items.findIndex((o) => o.id === app.outboxSel);
    if (e.key === "ArrowDown" || e.key === "ArrowUp") {
      e.preventDefault();
      const next = items[Math.max(0, Math.min(items.length - 1, i + (e.key === "ArrowDown" ? 1 : -1)))];
      if (next) app.outboxSel = next.id;
    } else if (e.key === "Enter" && selected && !busy(selected)) {
      app.editScheduled(selected.id);
    } else if (e.key === "Delete" && selected && !busy(selected)) {
      app.confirmCancelScheduled(selected);
    }
  }
</script>

{#snippet ico(o: OutboxItem)}
  <span class="c-ico"><Icon name={o.status === "scheduled" ? "sendLater" : o.status === "sending" ? "send" : "warning"} size={16} /></span>
{/snippet}

{#snippet when(o: OutboxItem)}
  <span class="c-when" title={whenLong(o.sendAt)}>{whenShort(o.sendAt)}</span>
{/snippet}

{#snippet statusOf(o: OutboxItem)}
  {@const st = status(o)}
  <span class="c-status {st.kind}" title={st.text}>{#if st.kind === "busy"}<span class="spinner"></span>{/if}{st.text}</span>
{/snippet}

<section class="outbox" class:card aria-label="Outbox">
  <div class="top">
    <div class="title">
      <Icon name="outbox" size={18} />
      <span class="name">Outbox</span>
      {#if account && app.accounts.length > 1}<span class="acct">{account.email}</span>{/if}
    </div>
    <div class="tools">
      <button class="tb" disabled={busy(selected)} aria-label={card ? "Send Now" : undefined} title={card ? "Send Now" : undefined} onclick={() => selected && app.sendScheduledNow(selected.id)}>
        <Icon name="send" size={card ? 20 : 16} />{#if !card} Send Now{/if}
      </button>
      <button class="tb" disabled={busy(selected)} aria-label={card ? "Edit" : undefined} title={card ? "Edit" : undefined} onclick={() => selected && app.editScheduled(selected.id)}>
        <Icon name="drafts" size={card ? 20 : 16} />{#if !card} Edit{/if}
      </button>
      <button class="tb" disabled={busy(selected)} aria-label={card ? "Don't Send" : undefined} title={card ? "Don't Send" : undefined} onclick={() => selected && app.confirmCancelScheduled(selected)}>
        <Icon name="delete" size={card ? 20 : 16} />{#if !card} Don't Send{/if}
      </button>
    </div>
  </div>

  {#if !card}
    <div class="cols">
      <span class="c-ico"></span>
      <span class="c-to">To</span>
      <span class="c-subj">Subject</span>
      <span class="c-when">Send at</span>
      <span class="c-status">Status</span>
    </div>
  {/if}

  <div class="rows" role="listbox" tabindex="0" aria-label="Scheduled messages" onkeydown={onKey}>
    {#each items as o (o.id)}
      <!-- svelte-ignore a11y_click_events_have_key_events -->
      <div
        class="row"
        class:sel={o.id === app.outboxSel}
        role="option"
        aria-selected={o.id === app.outboxSel}
        tabindex="-1"
        onclick={() => (app.outboxSel = o.id)}
        ondblclick={() => !busy(o) && app.editScheduled(o.id)}
        oncontextmenu={(e) => rowMenu(e, o)}
      >
        {#if card}
          <div class="l1">
            {@render ico(o)}
            <span class="c-to">{o.toDisplay || "(no recipient)"}</span>
            {@render when(o)}
          </div>
          <div class="l2"><span class="c-subj">{o.subject || "(no subject)"}</span></div>
          <div class="l3">{@render statusOf(o)}</div>
        {:else}
          {@render ico(o)}
          <span class="c-to">{o.toDisplay || "(no recipient)"}</span>
          <span class="c-subj">{o.subject || "(no subject)"}</span>
          {@render when(o)}
          {@render statusOf(o)}
        {/if}
      </div>
    {:else}
      <div class="empty">
        <Icon name="outbox" size={32} />
        <p>Nothing is waiting to be sent.</p>
        <p class="hint">In {isAndroid ? "a new message" : "a message window"}, choose Send ▾ and then a time to send it later.</p>
      </div>
    {/each}
  </div>
</section>

<style>
  .outbox {
    flex: 1;
    min-width: 0;
    display: flex;
    flex-direction: column;
    background: var(--bg);
  }
  .top {
    flex: none;
    display: flex;
    align-items: center;
    gap: 12px;
    min-height: 44px;
    padding: 0 12px 0 16px;
    border-bottom: 1px solid var(--divider);
  }
  .title {
    display: flex;
    align-items: center;
    gap: 8px;
    font-size: 15px;
    font-weight: 600;
  }
  .title :global(.icon) {
    color: var(--accent-text);
  }
  .acct {
    color: var(--fg-3);
    font-weight: 400;
    font-size: 12px;
  }
  .tools {
    margin-left: auto;
    display: flex;
    gap: 2px;
  }
  .tb {
    display: flex;
    align-items: center;
    gap: 6px;
    height: 30px;
    padding: 0 10px;
    border: 0;
    border-radius: var(--r);
    background: none;
    color: var(--fg);
  }
  .tb:hover:not(:disabled) {
    background: var(--hover);
  }
  .tb:disabled {
    color: var(--fg-4);
  }
  .tb :global(.icon) {
    color: var(--accent-text);
  }
  .tb:disabled :global(.icon) {
    color: var(--fg-4);
  }
  .cols,
  .row {
    display: grid;
    grid-template-columns: 28px minmax(120px, 1.2fr) minmax(160px, 2fr) 150px minmax(140px, 1.6fr);
    align-items: center;
    gap: 10px;
    padding: 0 16px 0 12px;
  }
  .cols {
    flex: none;
    height: 28px;
    border-bottom: 1px solid var(--divider);
    color: var(--fg-3);
    font-size: 12px;
  }
  .rows {
    flex: 1;
    min-height: 0;
    overflow-y: auto;
    outline: none;
  }
  .row {
    height: 36px;
    border-bottom: 1px solid var(--divider);
    color: var(--fg);
    cursor: default;
  }
  .row:hover {
    background: var(--hover);
  }
  .row.sel {
    background: var(--sel);
  }
  .row > span {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .c-ico {
    display: flex;
    color: var(--accent-text);
  }
  .c-to {
    font-weight: 600;
  }
  .c-when {
    font-variant-numeric: tabular-nums;
    color: var(--accent-text);
  }
  .c-status {
    color: var(--fg-3);
    font-size: 12px;
  }
  .c-status.busy {
    color: var(--accent-text);
    display: flex;
    align-items: center;
    gap: 6px;
  }
  .c-status.bad {
    color: var(--danger, #c4314b);
  }
  .row:is(:hover, .sel) .c-status.bad {
    color: var(--danger-sel);
  }
  .c-status.warn {
    color: var(--warning);
  }
  .row:is(:hover, .sel) .c-status.warn {
    color: var(--warning-sel);
  }
  /* Phone: the top bar already says Outbox, the toolbar is icons only and each item is a
     three-line row (to and send time, subject, status), so nothing runs off the screen. */
  .card .top {
    gap: 8px;
    min-height: 56px;
    padding: 0 4px 0 16px;
  }
  .card .title {
    flex: 1;
    min-width: 0;
  }
  .card .title > :global(.icon),
  .card .name {
    display: none;
  }
  .card .acct {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-size: var(--touch-text-2);
  }
  .card .tools {
    flex: none;
  }
  .card .tb {
    width: var(--touch-target);
    height: var(--touch-target);
    padding: 0;
    justify-content: center;
    border-radius: 24px;
  }
  .card .tb :global(.icon) {
    width: 20px;
    height: 20px;
  }
  .card .row {
    display: flex;
    flex-direction: column;
    align-items: stretch;
    justify-content: center;
    gap: 3px;
    height: auto;
    min-height: 72px;
    padding: 10px 16px 10px 12px;
    font-size: 15px;
  }
  .card .row > div {
    display: flex;
    align-items: center;
    gap: 8px;
    min-width: 0;
  }
  .card .row > div > span {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  /* No tooltips on a touch screen: the selected item shows its whole status. */
  .card .row.sel .l3 > span {
    white-space: normal;
  }
  .card .c-ico {
    flex: none;
  }
  .card .c-to {
    flex: 1;
    font-size: var(--touch-text);
  }
  .card .c-when {
    flex: none;
    font-size: 13px;
  }
  .card .c-status {
    font-size: var(--touch-text-2);
  }
  .card .l2,
  .card .l3 {
    padding-left: 24px;
  }
  .card .empty .hint {
    font-size: var(--touch-text-2);
  }
  .empty {
    display: flex;
    flex-direction: column;
    align-items: center;
    gap: 4px;
    padding: 64px 24px;
    color: var(--fg-3);
    text-align: center;
  }
  .empty p {
    margin: 0;
  }
  .empty .hint {
    font-size: 12px;
    color: var(--fg-4);
  }
</style>
