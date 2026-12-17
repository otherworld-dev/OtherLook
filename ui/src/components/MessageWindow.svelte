<script lang="ts">
  // A message opened on its own. On the desktop it fills a window of its own (`windowed`,
  // App.svelte shows it for `#message=<id>`), as Outlook opens one on a double-click; on
  // Android and in the browser mock it's a dialog over the main window.
  import { onMount } from "svelte";
  import * as api from "../lib/api";
  import { app } from "../lib/stores.svelte";
  import type { MessageDetail } from "../lib/types";
  import { errText } from "../lib/format";
  import { LOOK_KEY } from "../lib/look";
  import { snoozePicks, tomorrowAt8 } from "../lib/schedule";
  import ConfirmDialog from "./ConfirmDialog.svelte";
  import ContextMenu from "./ContextMenu.svelte";
  import DateTimeDialog from "./DateTimeDialog.svelte";
  import Dialog from "./Dialog.svelte";
  import Infobar from "./Infobar.svelte";
  import MoveDialog from "./MoveDialog.svelte";
  import ReadingPane from "./ReadingPane.svelte";

  let { id, windowed = false }: { id: number; windowed?: boolean } = $props();

  let detail = $state<MessageDetail | null>(null);
  let loading = $state(true);
  let failed = $state<string | null>(null);

  const summary = $derived(app.shown.find((m) => m.id === id) ?? detail?.summary ?? null);

  let closing = false;
  function close() {
    if (!windowed) {
      app.dialog = null;
      return;
    }
    if (closing) return;
    closing = true;
    void import("@tauri-apps/api/window").then(({ getCurrentWindow }) => getCurrentWindow().close());
  }

  // ---- Dialog over the main window ------------------------------------------------------

  $effect(() => {
    if (windowed) return;
    const want = id;
    loading = true;
    app
      .getDetail(want)
      .then((d) => want === id && (detail = d))
      .catch((e) => {
        app.notify(errText(e));
        app.dialog = null;
      })
      .finally(() => (loading = false));
  });

  // ---- Window of its own ----------------------------------------------------------------

  /** Set once the message is in this window's list, which it then leaves when it's deleted,
   *  archived, moved or snoozed from here: the window closes then, as Outlook's does. */
  let listed = $state(false);

  async function load() {
    try {
      const d = await api.getMessage(id);
      detail = d;
      // The window's one-message "list": the store's actions then work on it as they do on the
      // main window's list (flags change at once, Move offers its account's folders).
      app.messages = [d.summary];
      listed = true;
      failed = null;
    } catch (e) {
      if (!detail) failed = errText(e);
    } finally {
      loading = false;
    }
  }

  $effect(() => {
    if (windowed && listed && !app.messages.some((m) => m.id === id)) close();
  });

  onMount(() => {
    if (!windowed) return;
    let unlisten: (() => void) | null = null;
    let gone = false;
    const mq = window.matchMedia("(prefers-color-scheme: dark)");
    app.systemDark = mq.matches;
    const onScheme = (e: MediaQueryListEvent) => {
      app.systemDark = e.matches;
      app.applyTheme();
    };
    mq.addEventListener("change", onScheme);
    // Follows the main window's look and theme as they change (it caches both in
    // localStorage, which every window of the app shares).
    const onStorage = (e: StorageEvent) => {
      if (!e.newValue) return;
      if (e.key === LOOK_KEY) app.settings = { ...app.settings, "view.look": e.newValue };
      else if (e.key === "otherlook.theme") app.settings = { ...app.settings, "view.theme": e.newValue };
      else return;
      app.applyTheme();
    };
    window.addEventListener("storage", onStorage);

    void (async () => {
      try {
        const [settings, accounts, folders] = await Promise.all([api.getSettings(), api.listAccounts(), api.listFolders()]);
        app.settings = settings;
        app.accounts = accounts;
        app.folders = folders;
      } catch {
        /* defaults are fine */
      }
      app.applyTheme();
      await Promise.all([load(), app.refreshSnoozes()]);
      try {
        const u = await api.onEngineEvent((e) => {
          if (e.type === "messagesChanged") {
            // Read, flagged or snoozed elsewhere (the main window, Claude, the server).
            if (detail && e.folderIds.includes(detail.summary.folderId)) void load();
            void app.refreshSnoozes();
          } else if (e.type === "foldersChanged") void app.refreshFolders();
          else if (e.type === "actionFailed") app.notify(e.message);
        });
        if (gone) u();
        else unlisten = u;
      } catch {
        /* the window shows the message as it was opened */
      }
    })();

    return () => {
      gone = true;
      mq.removeEventListener("change", onScheme);
      window.removeEventListener("storage", onStorage);
      unlisten?.();
    };
  });

  /** Outlook's keys in a message window: Esc closes it, Ctrl+R / Ctrl+Shift+R / Ctrl+F
   *  reply, reply all and forward, Delete deletes it. */
  function onKey(e: KeyboardEvent) {
    if (app.dialog || app.menu || !summary) return;
    if ((e.target as Element | null)?.closest?.("input, textarea, select, [contenteditable]")) return;
    const ctrl = e.ctrlKey || e.metaKey;
    const key = e.key.toLowerCase();
    const msg = summary.id;
    let done = true;
    if (e.key === "Escape") close();
    else if (ctrl && key === "r") respond(api.openComposer({ kind: "reply", messageId: msg, all: e.shiftKey }));
    else if (ctrl && !e.shiftKey && key === "f") respond(api.openComposer({ kind: "forward", messageId: msg }));
    else if (e.key === "Delete" && !ctrl) app.deleteIds([msg]);
    else done = false;
    if (done) e.preventDefault();
  }

  function respond(p: Promise<void>) {
    p.catch((e) => app.notify(errText(e)));
  }
</script>

<svelte:window onkeydown={(e) => windowed && onKey(e)} />

{#if windowed}
  <div class="win">
    <Infobar />
    {#if failed}
      <div class="failed">
        <p>This message couldn't be opened. It may have been moved or deleted.</p>
        <p class="muted">{failed}</p>
        <button class="btn" onclick={close}>Close</button>
      </div>
    {:else}
      <div class="pane"><ReadingPane {detail} {summary} {loading} standalone onclose={close} /></div>
    {/if}
  </div>
  {#if app.dialog?.kind === "move"}
    <MoveDialog ids={app.dialog.ids} />
  {:else if app.dialog?.kind === "confirm"}
    {@const d = app.dialog}
    <ConfirmDialog title={d.title} message={d.message} confirmLabel={d.confirmLabel} onConfirm={d.onConfirm} />
  {:else if app.dialog?.kind === "snoozeUntil"}
    {@const ids = app.dialog.ids}
    <DateTimeDialog
      title="Snooze"
      intro="Choose when this message comes back to the Inbox. Until then it waits in Snoozed."
      confirmLabel="Snooze"
      initial={tomorrowAt8()}
      picks={snoozePicks()}
      onpick={(at) => {
        app.dialog = null;
        app.snoozeIds(ids, at);
      }}
      onclose={() => (app.dialog = null)}
    />
  {/if}
  <ContextMenu />
{:else}
  <Dialog title={summary?.subject || "Message"} width="min(1100px, 92vw)" height="88vh" flush onclose={close}>
    <ReadingPane {detail} {summary} {loading} standalone onclose={close} />
  </Dialog>
{/if}

<style>
  .win {
    height: 100%;
    display: flex;
    flex-direction: column;
    background: var(--bg);
  }
  .pane {
    flex: 1;
    min-height: 0;
  }
  .failed {
    flex: 1;
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    gap: 6px;
    color: var(--fg);
  }
  .muted {
    color: var(--fg-3);
    font-size: 12px;
  }
</style>
