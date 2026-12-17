<script lang="ts">
  // The phone layout (700px wide and below): a compact top bar, one pane at a time and a
  // bottom tab bar. It reuses the desktop panes; only the chrome around them is its own.
  import { app, type MenuItem, type Section } from "../../lib/stores.svelte";
  import { mobile } from "../../lib/mobile.svelte";
  import { cal } from "../calendar/cal.svelte";
  import { people } from "../../lib/people.svelte";
  import { tasks } from "../../lib/tasks.svelte";
  import FolderPane from "../FolderPane.svelte";
  import Icon from "../Icon.svelte";
  import Infobar from "../Infobar.svelte";
  import MessageList from "../MessageList.svelte";
  import OutboxView from "../OutboxView.svelte";
  import ReadingPane from "../ReadingPane.svelte";
  import Calendar from "../sections/Calendar.svelte";
  import MobileAgenda from "./MobileAgenda.svelte";
  import MobilePeople from "./MobilePeople.svelte";
  import MobileTasks from "./MobileTasks.svelte";

  const tabs: [Section, string, string][] = [
    ["mail", "mail", "Mail"],
    ["calendar", "calendar", "Calendar"],
    ["people", "people", "People"],
    ["tasks", "tasks", "Tasks"],
  ];

  const inMessage = $derived(app.section === "mail" && mobile.mail === "message");
  const inDetail = $derived((app.section === "people" || app.section === "tasks") && mobile.sub === "detail");

  const title = $derived.by(() => {
    if (app.section === "calendar") return "Calendar";
    if (app.section === "people") return "People";
    if (app.section === "tasks") return "Tasks";
    if (mobile.mail === "folders") return "Folders";
    if (mobile.mail === "message") return "";
    return app.searchResults ? "Search results" : app.folderLabel || "Mail";
  });

  // Day is the calendar's one-day grid; Agenda is a list of the coming days.
  $effect(() => {
    if (app.section === "calendar" && mobile.calMode === "day" && cal.view !== "day") cal.setView("day");
  });

  /** A folder was tapped: show its messages. */
  function onFolderTap(e: MouseEvent) {
    if ((e.target as Element).closest(".folder")) mobile.showList();
  }

  /** A message was tapped: drafts open in the composer, anything else full screen. */
  function onMessageTap(e: MouseEvent) {
    const row = (e.target as Element).closest(".row.msg");
    if (!row || e.defaultPrevented) return;
    const id = app.focusId;
    if (id == null || app.selection.size > 1) return;
    const m = app.shown.find((x) => x.id === id);
    if (m && (m.isDraft || app.folderById.get(m.folderId)?.role === "drafts")) app.open(id);
    else mobile.showMessage();
  }

  /** Archive or delete the open message, then back to the list. */
  function act(fn: (ids: number[]) => void) {
    const id = app.focusId;
    if (id == null) return;
    fn([id]);
    mobile.back();
  }

  function messageMenu(e: MouseEvent) {
    const id = app.focusId;
    const m = app.focused;
    if (id == null || !m) return;
    const items: MenuItem[] = [
      { label: "Reply All", icon: "replyAll", action: () => app.reply(true) },
      { label: "Forward", icon: "forward", action: () => app.forward() },
      { separator: true },
      { label: m.isRead ? "Mark as Unread" : "Mark as Read", icon: m.isRead ? "unread" : "read", action: () => app.markRead([id], !m.isRead) },
      { label: m.isFlagged ? "Clear Flag" : "Flag", icon: "flag", action: () => app.setFlag([id], !m.isFlagged) },
      { label: "Snooze…", icon: "snooze", action: () => (app.dialog = { kind: "snoozeUntil", ids: [id] }) },
      { label: "Move to Folder…", icon: "move", action: () => (app.dialog = { kind: "move", ids: [id] }) },
    ];
    app.openMenuAt(e.currentTarget as Element, items, 220);
  }

  function moreMenu(e: MouseEvent) {
    app.openMenuAt(
      e.currentTarget as Element,
      [
        { label: "Send / Receive", icon: "sendReceive", action: () => app.syncNow(null) },
        { label: "Add Account…", icon: "account", action: () => (app.dialog = { kind: "account" }) },
        { label: "Add a Nextcloud Account…", icon: "cloud", action: () => (app.dialog = { kind: "nextcloud" }) },
        { label: "Settings Sync…", icon: "sync", action: () => (app.dialog = { kind: "syncSettings" }) },
        { label: "Options", icon: "settings", action: () => (app.dialog = { kind: "options" }) },
      ],
      220,
    );
  }

  function search() {
    app.searchFocusTick++;
  }
</script>

<div class="m-app" class:loading={!app.ready}>
  <header class="m-bar">
    {#if inMessage || inDetail}
      <button class="ib" aria-label="Back" title="Back" onclick={() => mobile.back()}><Icon name="back" size={24} /></button>
    {:else if app.section === "mail" && mobile.mail === "folders"}
      <!-- Back to the messages of the folder already open, without choosing another. -->
      <button class="ib" aria-label="Back to messages" title="Back to messages" onclick={() => mobile.showList()}><Icon name="back" size={24} /></button>
    {:else if app.section === "mail" && mobile.mail === "list"}
      <button class="ib" aria-label="Folders" title="Folders" onclick={() => mobile.showFolders()}><Icon name="folderPane" size={24} /></button>
    {:else}
      <span class="logo"><Icon name={tabs.find((t) => t[0] === app.section)?.[1] ?? "mail"} size={24} /></span>
    {/if}
    <h1>{title}</h1>

    <div class="acts">
      {#if app.section === "mail"}
        {#if inMessage}
          <button class="ib" aria-label="Archive" title="Archive" onclick={() => act((ids) => app.archiveIds(ids))}><Icon name="archive" size={24} /></button>
          <button class="ib" aria-label="Delete" title="Delete" onclick={() => act((ids) => app.deleteIds(ids))}><Icon name="delete" size={24} /></button>
          <button class="ib" aria-label="More actions" title="More" onclick={messageMenu}><Icon name="more" size={24} /></button>
        {:else}
          {#if mobile.mail === "list" && app.folderSel !== "outbox"}
            <button class="ib" aria-label="Search" title="Search" onclick={search}><Icon name="search" size={24} /></button>
          {/if}
          <button class="ib" aria-label="More" title="More" onclick={moreMenu}><Icon name="more" size={24} /></button>
        {/if}
      {:else if app.section === "calendar"}
        <button class="ib" aria-label="Today" title="Today" onclick={() => cal.goToday()}><Icon name="today" size={24} /></button>
        <button class="ib" aria-label="New event" title="New event" onclick={() => cal.newAppointment()}><Icon name="plus" size={24} /></button>
      {:else if app.section === "people" && !inDetail}
        <button class="ib" aria-label="New contact" title="New contact" onclick={() => people.newContact()}><Icon name="personAdd" size={24} /></button>
      {:else if app.section === "tasks" && !inDetail}
        <button class="ib" aria-label="New task" title="New task" onclick={() => tasks.newTask()}><Icon name="plus" size={24} /></button>
      {/if}
    </div>
  </header>

  <Infobar />

  <main class="m-body">
    {#if app.section === "mail"}
      {#if mobile.mail === "folders"}
        <!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_static_element_interactions -->
        <div class="pane folders fab-room" onclick={onFolderTap}><FolderPane /></div>
      {:else if mobile.mail === "list"}
        {#if app.folderSel === "outbox"}
          <div class="pane fab-room"><OutboxView /></div>
        {:else}
          <!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_static_element_interactions -->
          <div class="pane fab-room" onclick={onMessageTap}><MessageList /></div>
        {/if}
      {:else}
        <div class="pane"><ReadingPane detail={app.detail} summary={app.focused} loading={app.detailLoading} /></div>
      {/if}
    {:else if app.section === "calendar"}
      <div class="seg" role="tablist" aria-label="Calendar view">
        <button role="tab" aria-selected={mobile.calMode === "agenda"} class:on={mobile.calMode === "agenda"} onclick={() => (mobile.calMode = "agenda")}>Agenda</button>
        <button role="tab" aria-selected={mobile.calMode === "day"} class:on={mobile.calMode === "day"} onclick={() => (mobile.calMode = "day")}>Day</button>
      </div>
      <div class="pane">
        {#if mobile.calMode === "day"}<Calendar part="main" />{:else}<MobileAgenda />{/if}
      </div>
    {:else if app.section === "people"}
      <div class="pane"><MobilePeople /></div>
    {:else}
      <div class="pane"><MobileTasks /></div>
    {/if}
  </main>

  {#if app.section === "mail" && mobile.mail !== "message"}
    <button class="fab" aria-label="New Email" title="New Email" onclick={() => app.newMail()}><Icon name="mailNew" size={24} /></button>
  {/if}

  {#if !inMessage && !inDetail}
    <div class="m-tabs" role="tablist" aria-label="Sections">
      {#each tabs as [id, icon, label] (id)}
        <button role="tab" aria-selected={app.section === id} class:on={app.section === id} onclick={() => mobile.showSection(id)}>
          <Icon name={icon} size={24} />
          <span>{label}</span>
        </button>
      {/each}
    </div>
  {/if}
</div>

<style>
  .m-app {
    position: relative;
    height: 100%;
    display: flex;
    flex-direction: column;
    background: var(--bg);
  }
  .m-app.loading {
    visibility: hidden;
  }
  .m-bar {
    flex: none;
    display: flex;
    align-items: center;
    gap: 4px;
    height: 56px;
    padding: 0 4px;
    background: var(--strip);
    color: var(--strip-fg);
  }
  .m-bar h1 {
    flex: 1;
    min-width: 0;
    margin: 0 0 0 4px;
    font-size: 20px;
    font-weight: 600;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .logo {
    width: 48px;
    display: flex;
    justify-content: center;
  }
  .acts {
    display: flex;
  }
  .ib {
    width: var(--touch-target);
    height: var(--touch-target);
    border: 0;
    border-radius: 24px;
    background: none;
    color: inherit;
    display: flex;
    align-items: center;
    justify-content: center;
  }
  .ib:active {
    background: var(--strip-hover);
  }
  .m-body {
    flex: 1;
    min-height: 0;
    display: flex;
    flex-direction: column;
  }
  .pane {
    flex: 1;
    min-height: 0;
    display: flex;
    flex-direction: column;
  }
  .pane > :global(*) {
    flex: 1;
    min-height: 0;
  }
  .folders {
    overflow: auto;
    background: var(--bg-pane);
  }
  /* No minimising the folder list on a phone. */
  .folders :global(.top) {
    display: none;
  }
  /* The lists the New Email button floats over scroll on past their last row, so it can be
     brought up clear of the button: the button's 56px, the 16px it sits above the tab bar
     and 16px to spare. */
  .fab-room > :global(.list > .viewport),
  .fab-room > :global(.outbox > .rows),
  .fab-room > :global(nav > .scroll) {
    padding-bottom: 88px;
  }
  /* Each half is a full 48px target; the pill drawn inside it is 40px, as Android's are. */
  .seg {
    flex: none;
    display: flex;
    gap: 8px;
    padding: 4px 16px;
    border-bottom: 1px solid var(--border);
  }
  .seg button {
    position: relative;
    isolation: isolate;
    flex: 1;
    height: var(--touch-target);
    border: 0;
    background: none;
    color: var(--fg-2);
    font-size: 15px;
    font-weight: 600;
  }
  .seg button::before {
    content: "";
    position: absolute;
    inset: 4px 0;
    z-index: -1;
    border: 1px solid var(--border-strong);
    border-radius: 20px;
    background: var(--bg);
  }
  .seg button.on {
    color: var(--accent-fg);
  }
  .seg button.on::before {
    background: var(--accent);
    border-color: var(--accent);
  }
  .fab {
    position: absolute;
    right: 16px;
    bottom: 80px;
    width: 56px;
    height: 56px;
    border: 0;
    border-radius: 16px;
    background: var(--accent);
    color: var(--accent-fg);
    box-shadow: var(--shadow-menu);
    display: flex;
    align-items: center;
    justify-content: center;
    z-index: 5;
  }
  .m-tabs {
    flex: none;
    display: flex;
    height: 64px;
    border-top: 1px solid var(--border);
    background: var(--bg-pane);
  }
  .m-tabs button {
    flex: 1;
    border: 0;
    background: none;
    color: var(--fg-3);
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    gap: 4px;
    font-size: 13px;
  }
  .m-tabs button.on {
    color: var(--accent-text);
    font-weight: 600;
  }
</style>