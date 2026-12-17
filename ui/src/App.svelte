<script lang="ts">
  import { onMount } from "svelte";
  import { app } from "./lib/stores.svelte";
  import { blockReload, handleKey } from "./lib/shortcuts";
  import AccountDialog from "./components/AccountDialog.svelte";
  import { tbSession, resetTbSession } from "./lib/tbImport.svelte";
  import ThunderbirdImportDialog from "./components/ThunderbirdImportDialog.svelte";
  import Backstage from "./components/Backstage.svelte";
  import Composer from "./components/Composer.svelte";
  import ConfirmDialog from "./components/ConfirmDialog.svelte";
  import ContextMenu from "./components/ContextMenu.svelte";
  import CustomiseRibbonDialog from "./components/CustomiseRibbonDialog.svelte";
  import DeleteSenderDialog from "./components/DeleteSenderDialog.svelte";
  import FolderPane from "./components/FolderPane.svelte";
  import Icon from "./components/Icon.svelte";
  import Infobar from "./components/Infobar.svelte";
  import MessageList from "./components/MessageList.svelte";
  import MessageWindow from "./components/MessageWindow.svelte";
  import MoveDialog from "./components/MoveDialog.svelte";
  import NextcloudAccountDialog from "./components/NextcloudAccountDialog.svelte";
  import NavBar from "./components/NavBar.svelte";
  import NewFolderDialog from "./components/NewFolderDialog.svelte";
  import OutboxView from "./components/OutboxView.svelte";
  import DateTimeDialog from "./components/DateTimeDialog.svelte";
  import AboutDialog from "./components/AboutDialog.svelte";
  import SyncSettingsDialog from "./components/SyncSettingsDialog.svelte";
  import SyncSetupDialog from "./components/SyncSetupDialog.svelte";
  import SyncManageDialog from "./components/SyncManageDialog.svelte";
  import ReleaseNotesDialog from "./components/ReleaseNotesDialog.svelte";
  import Splash from "./components/Splash.svelte";
  import { startUpdateChecks } from "./lib/updates.svelte";
  import { startSyncState } from "./lib/sync.svelte";
  import { snoozePicks, tomorrowAt8 } from "./lib/schedule";
  import OptionsDialog from "./components/OptionsDialog.svelte";
  import ReadingPane from "./components/ReadingPane.svelte";
  import Ribbon from "./components/Ribbon.svelte";
  import Splitter from "./components/Splitter.svelte";
  import StatusBar from "./components/StatusBar.svelte";
  import ToDoBar from "./components/ToDoBar.svelte";
  import Calendar from "./components/sections/Calendar.svelte";
  import People from "./components/sections/People.svelte";
  import Tasks from "./components/sections/Tasks.svelte";
  import MobileShell from "./components/mobile/MobileShell.svelte";
  import { mobile } from "./lib/mobile.svelte";
  import { startAndroid } from "./lib/android";
  import { startTaps } from "./lib/tapped";
  import { startMainRequests } from "./lib/mainRequests";
  import { messageWindowId } from "./lib/windows";

  const composeKey = () => (location.hash.startsWith("#compose=") ? decodeURIComponent(location.hash.slice(9)) : null);
  let compose = $state(composeKey());
  // The mock's ?splash=1 keeps the loading screen up, for screenshots (never inside Tauri).
  const holdSplash = !("__TAURI_INTERNALS__" in window) && new URLSearchParams(location.search).has("splash");

  onMount(() => {
    const onHash = () => (compose = composeKey());
    window.addEventListener("hashchange", onHash);
    if (!compose && messageWindowId == null) {
      mobile.start();
      void app.init().then(() => {
        startUpdateChecks();
        // Follows settings sync from the start, so what it pulls shows without a restart.
        startSyncState();
      });
      startAndroid();
      startTaps();
      startMainRequests();
    }
    return () => {
      window.removeEventListener("hashchange", onHash);
      app.destroy();
    };
  });

  // Live sizes while dragging a splitter; persisted on release.
  let dragFolder = $state<number | null>(null);
  let dragList = $state<number | null>(null);
  let dragListH = $state<number | null>(null);
  const folderW = $derived(dragFolder ?? app.folderPaneWidth);
  const listW = $derived(dragList ?? app.listWidth);
  const listH = $derived(dragListH ?? app.listHeight);

  const sectionLabel = $derived(
    app.section === "mail" ? app.folderLabel : app.section === "calendar" ? "Calendar" : app.section === "people" ? "People" : "Tasks",
  );
  const stripCount = $derived(app.section === "mail" ? app.counts.unread : 0);

  // One owner for the Thunderbird import session: it lives only while that dialog, or the Add
  // Account dialog it opened with Edit, is showing.
  $effect(() => {
    const d = app.dialog;
    const keep = d?.kind === "thunderbirdImport" || (d?.kind === "account" && !!d.onback);
    if (!keep && tbSession.loaded) resetTbSession();
  });
</script>

<!-- Composer and message windows handle their own keys; no window ever reloads. -->
<svelte:window onkeydowncapture={blockReload} onkeydown={(e) => !compose && messageWindowId == null && !mobile.compose && handleKey(e)} />

{#if compose}
  <Composer key={compose} />
{:else if messageWindowId != null}
  <MessageWindow id={messageWindowId} windowed />
{:else}
  {#if !app.ready || holdSplash}
    <Splash />
  {/if}
  {#if mobile.active}
    <MobileShell />
  {:else}
  <div class="app" class:loading={!app.ready}>
    <Ribbon />
    <Infobar />

    <div class="main">
      {#if app.folderPaneCollapsed}
        <aside class="strip">
          <button class="expand" title="Expand the Folder Pane" onclick={() => app.setSetting("folderPane.collapsed", "false")}>
            <Icon name="chevronRight" size={14} />
          </button>
          <button class="vlabel" onclick={() => app.setSetting("folderPane.collapsed", "false")}>
            <span>{sectionLabel}</span>
            {#if stripCount}<span class="vn">{stripCount}</span>{/if}
          </button>
          <NavBar vertical />
        </aside>
      {:else}
        <aside class="left" style="width:{folderW}px">
          {#if app.section === "mail"}
            <FolderPane />
          {:else if app.section === "calendar"}
            <Calendar part="side" />
          {:else if app.section === "people"}
            <People part="side" />
          {:else}
            <Tasks part="side" />
          {/if}
          <NavBar />
        </aside>
        <Splitter
          dir="x"
          size={folderW}
          min={180}
          max={420}
          onresize={(n) => (dragFolder = n)}
          oncommit={(n) => {
            app.setSetting("layout.folderPaneWidth", String(n));
            dragFolder = null;
          }}
        />
      {/if}

      <div class="content">
        {#if app.section === "mail" && app.folderSel === "outbox"}
          <OutboxView />
          {#if app.todoBar}
            <aside class="todo"><ToDoBar /></aside>
          {/if}
        {:else if app.section === "mail"}
          <div class="mail {app.readingPane}">
            {#if app.readingPane === "right"}
              <div class="listwrap" style="width:{listW}px"><MessageList /></div>
              <Splitter
                dir="x"
                size={listW}
                min={300}
                max={760}
                onresize={(n) => (dragList = n)}
                oncommit={(n) => {
                  app.setSetting("layout.listWidth", String(n));
                  dragList = null;
                }}
              />
              <div class="rpwrap"><ReadingPane detail={app.selection.size > 1 ? null : app.detail} summary={app.selection.size > 1 ? null : app.focused} loading={app.detailLoading} /></div>
            {:else if app.readingPane === "bottom"}
              <div class="listwrap" style="height:{listH}px"><MessageList /></div>
              <Splitter
                dir="y"
                size={listH}
                min={140}
                max={760}
                onresize={(n) => (dragListH = n)}
                oncommit={(n) => {
                  app.setSetting("layout.listHeight", String(n));
                  dragListH = null;
                }}
              />
              <div class="rpwrap"><ReadingPane detail={app.selection.size > 1 ? null : app.detail} summary={app.selection.size > 1 ? null : app.focused} loading={app.detailLoading} /></div>
            {:else}
              <div class="listwrap full"><MessageList /></div>
            {/if}
          </div>
          {#if app.todoBar}
            <aside class="todo"><ToDoBar /></aside>
          {/if}
        {:else if app.section === "calendar"}
          <Calendar part="main" />
        {:else if app.section === "people"}
          <People part="main" />
        {:else}
          <Tasks part="main" />
        {/if}
      </div>
    </div>

    <StatusBar />
  </div>
  {/if}

  {#if app.dialog}
    {@const d = app.dialog}
    {#if d.kind === "account"}
      <AccountDialog firstRun={d.firstRun} prefill={d.prefill} edit={d.edit} onadded={d.onadded} onback={d.onback} />
    {:else if d.kind === "thunderbirdImport"}
      <ThunderbirdImportDialog firstRun={d.firstRun} />
    {:else if d.kind === "nextcloud"}
      <NextcloudAccountDialog />
    {:else if d.kind === "options"}
      <OptionsDialog tab={d.tab} focus={d.focus} />
    {:else if d.kind === "move"}
      <MoveDialog ids={d.ids} />
    {:else if d.kind === "newFolder"}
      <NewFolderDialog accountId={d.accountId} parentId={d.parentId} />
    {:else if d.kind === "customise"}
      <CustomiseRibbonDialog />
    {:else if d.kind === "deleteSender"}
      <DeleteSenderDialog folderId={d.folderId} email={d.email} name={d.name} count={d.count} />
    {:else if d.kind === "message"}
      <MessageWindow id={d.id} />
    {:else if d.kind === "snoozeUntil"}
      <DateTimeDialog
        title="Snooze"
        intro={d.ids.length === 1
          ? "Choose when this message comes back to the Inbox. Until then it waits in Snoozed."
          : `Choose when these ${d.ids.length} messages come back to the Inbox. Until then they wait in Snoozed.`}
        confirmLabel="Snooze"
        initial={tomorrowAt8()}
        picks={snoozePicks()}
        onpick={(at) => {
          app.dialog = null;
          app.snoozeIds(d.ids, at);
        }}
        onclose={() => (app.dialog = null)}
      />
    {:else if d.kind === "about"}
      <AboutDialog />
    {:else if d.kind === "syncSetup"}
      <SyncSetupDialog mode={d.mode} email={d.email} />
    {:else if d.kind === "syncSettings"}
      <SyncSettingsDialog />
    {:else if d.kind === "syncManage"}
      <SyncManageDialog what={d.what} />
    {:else if d.kind === "notes"}
      <ReleaseNotesDialog title={d.title} text={d.text} />
    {:else if d.kind === "confirm"}
      <ConfirmDialog title={d.title} message={d.message} confirmLabel={d.confirmLabel} onConfirm={d.onConfirm} />
    {/if}
  {/if}

  {#if app.backstage}
    <Backstage />
  {/if}
  <ContextMenu />
  {#if mobile.compose}
    <!-- Phones and Android: the composer full screen in this page, not a window. -->
    <div class="inline-compose">
      {#key mobile.compose}
        <Composer key={mobile.compose} onclose={() => mobile.closeCompose()} />
      {/key}
    </div>
  {/if}
{/if}

<style>
  .inline-compose {
    position: fixed;
    inset: 0;
    z-index: 50;
    display: flex;
    flex-direction: column;
    background: var(--bg);
  }
  .app {
    height: 100%;
    display: flex;
    flex-direction: column;
    background: var(--bg);
  }
  .app.loading {
    visibility: hidden;
  }
  .main {
    flex: 1;
    min-height: 0;
    display: flex;
  }
  .left {
    flex: none;
    display: flex;
    flex-direction: column;
    min-height: 0;
    background: var(--bg-pane);
  }
  .strip {
    flex: none;
    width: 44px;
    display: flex;
    flex-direction: column;
    align-items: center;
    background: var(--bg-pane);
    border-right: 1px solid var(--border);
  }
  .expand {
    width: 28px;
    height: 28px;
    margin-top: 4px;
    border: 0;
    border-radius: 4px;
    background: none;
    color: var(--fg-3);
    display: flex;
    align-items: center;
    justify-content: center;
  }
  .expand:hover,
  .vlabel:hover {
    background: var(--hover);
  }
  .vlabel {
    flex: 1;
    width: 36px;
    margin: 6px 0;
    border: 0;
    border-radius: 4px;
    background: none;
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: flex-start;
    gap: 8px;
    padding-top: 10px;
    color: var(--fg);
    font-weight: 600;
  }
  .vlabel span:first-child {
    writing-mode: vertical-rl;
    white-space: nowrap;
  }
  .vn {
    color: var(--accent-text);
    font-size: 12px;
  }
  .content {
    flex: 1;
    min-width: 0;
    display: flex;
  }
  .mail {
    flex: 1;
    min-width: 0;
    display: flex;
  }
  .mail.bottom {
    flex-direction: column;
  }
  .listwrap {
    flex: none;
    min-width: 0;
    min-height: 0;
  }
  .listwrap.full {
    flex: 1;
  }
  .rpwrap {
    flex: 1;
    min-width: 0;
    min-height: 0;
  }
  .todo {
    width: 252px;
    flex: none;
    border-left: 1px solid var(--border);
  }
</style>
