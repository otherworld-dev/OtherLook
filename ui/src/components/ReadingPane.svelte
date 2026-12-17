<script lang="ts">
  import Gwyn from "./Gwyn.svelte";
  import * as api from "../lib/api";
  import { app, type MenuItem } from "../lib/stores.svelte";
  import type { Address, AttachmentInfo, MessageDetail, MessageSummary } from "../lib/types";
  import { errText, formatSize, fullDate, initials, linkify, personaColor } from "../lib/format";
  import { openLink } from "../lib/external";
  import * as dav from "../lib/api-dav";
  import { davState } from "../lib/dav.svelte";
  import { people } from "../lib/people.svelte";
  import { linkedTaskFor, openFollowUpMenu, openTaskItem } from "../lib/followup";
  import { whenLong } from "../lib/schedule";
  import type { ContactSummary } from "../lib/types-dav";
  import InvitationBar from "./calendar/InvitationBar.svelte";
  import ReplyBar from "./calendar/ReplyBar.svelte";
  import Icon from "./Icon.svelte";
  import { isAndroid } from "../lib/mobile.svelte";
  import { inMessageWindow, toMain } from "../lib/windows";

  let {
    detail,
    summary,
    loading = false,
    standalone = false,
    onclose,
  }: {
    detail: MessageDetail | null;
    /** Live list entry (flags change without refetching the body). */
    summary: MessageSummary | null;
    loading?: boolean;
    standalone?: boolean;
    /** Closes the message's dialog or window (`standalone`). */
    onclose?: () => void;
  } = $props();

  const s = $derived(summary ?? detail?.summary ?? null);
  const folder = $derived(s ? app.folderById.get(s.folderId) : undefined);
  const isDraft = $derived(!!s && (s.isDraft || folder?.role === "drafts"));
  const allowed = $derived(
    !!detail && (app.imagesAllowed.has(detail.summary.id) || app.trustedSenders.has(detail.from.email.toLowerCase())),
  );
  const blocked = $derived(!!detail?.hasRemoteImages && !allowed);
  /** True while the invitation bar shows this message's invitation: its .ics file is then
   *  left out of the attachments, as the bar stands for it. */
  let invitationShown = $state(false);
  /** Likewise for a response to a meeting the user organises. */
  let replyShown = $state(false);
  const isIcs = (a: AttachmentInfo) => /^(text\/calendar|application\/ics)/i.test(a.mimeType) || /\.ics$/i.test(a.filename);
  const files = $derived(detail?.attachments.filter((a) => !a.inline && !((invitationShown || replyShown) && !isDraft && isIcs(a))) ?? []);

  const BASE_CSS = `html{color-scheme:light}body{margin:0;padding:18px 22px 28px;font:14px/1.5 "Segoe UI Variable Text","Segoe UI","Noto Sans",system-ui,sans-serif;color:#242424;background:#fff;overflow-wrap:break-word}img{max-width:100%;height:auto}table{max-width:100%}a{color:#0f6cbd}pre{white-space:pre-wrap}blockquote{margin:0 0 0 6px;padding-left:12px;border-left:2px solid #d1d1d1;color:#555}p{margin:0 0 .8em}`;

  // Links in mail open a new window, which the desktop hands to the browser (guard_links in
  // src-tauri). Android's WebView has no new windows, and the sandbox won't let the frame
  // replace the app's page either, so a tap did nothing. There they target the app's page
  // instead, allowed only on a tap, and the same guard turns that navigation into the browser
  // (or the composer, for mailto:) without leaving the app.
  const LINK_TARGET = isAndroid ? "_top" : "_blank";
  const SANDBOX = isAndroid
    ? "allow-popups allow-popups-to-escape-sandbox allow-top-navigation-by-user-activation"
    : "allow-popups allow-popups-to-escape-sandbox";

  function srcdoc(html: string, remote: boolean) {
    let body = remote ? html.replace(/\sdata-remote-src=/gi, " src=").replace(/\sdata-remote-background=/gi, " background=") : html;
    if (LINK_TARGET !== "_blank") body = body.replace(/\starget="_blank"/gi, ` target="${LINK_TARGET}"`);
    const img = remote ? "data: cid: https: http:" : "data: cid:";
    const csp = `default-src 'none'; img-src ${img}; style-src 'unsafe-inline'; font-src data:; media-src 'none'; form-action 'none'`;
    return `<!doctype html><html><head><meta charset="utf-8"><meta http-equiv="Content-Security-Policy" content="${csp}"><base target="${LINK_TARGET}"><style>${BASE_CSS}</style></head><body>${body}</body></html>`;
  }

  const doc = $derived(detail?.bodyHtml ? srcdoc(detail.bodyHtml, allowed) : null);
  const textHtml = $derived(detail && !detail.bodyHtml ? linkify(detail.bodyText || "") : "");

  // The message body is a sandboxed frame without scripts: while it has focus the list's
  // keys (arrows, Delete...) can't be seen. Clicking anywhere else in the pane (the header,
  // its buttons, the margins) hands the keyboard back to the message list. Clicks inside the
  // frame never reach this document.
  let pane = $state<HTMLElement | null>(null);
  $effect(() => {
    const el = pane;
    if (!el || standalone) return;
    const back = (e: MouseEvent) => {
      if (e.button !== 0 || (e.target as Element).closest?.("input, textarea, select, [contenteditable]")) return;
      document.querySelector<HTMLElement>("[data-msglist] [role=listbox]")?.focus({ preventScroll: true });
    };
    el.addEventListener("mouseup", back);
    return () => el.removeEventListener("mouseup", back);
  });

  // The sender's contact card, if they're in an address book (undefined while looking).
  let contact = $state.raw<ContactSummary | null | undefined>(undefined);
  $effect(() => {
    const email = detail?.from.email.trim().toLowerCase() ?? "";
    void davState.rev;
    contact = undefined;
    if (!email) return;
    davState.ensure();
    let stale = false;
    dav
      .contactsForEmail(email)
      .then((list) => {
        if (!stale) contact = list[0] ?? null;
      })
      .catch(() => {
        if (!stale) contact = null;
      });
    return () => (stale = true);
  });
  const photo = $derived(contact?.hasPhoto ? people.photos.get(contact.id) ?? null : null);
  $effect(() => {
    if (contact?.hasPhoto) people.requestPhoto(contact.id);
  });

  /** The sender's name or picture: their contact card, or "Add to Contacts". */
  function senderClick(e: MouseEvent) {
    if (!detail) return;
    const from = detail.from;
    if (contact) {
      const id = contact.id;
      // A message window stays open, as Outlook's does; the card shows in the main window.
      if (inMessageWindow) void toMain({ kind: "contact", id }, true).catch((err) => app.notify(errText(err)));
      else {
        if (standalone) onclose?.();
        people.show(id);
      }
      return;
    }
    app.openMenuAt(e.currentTarget as Element, [
      {
        label: "Add to Contacts",
        icon: "people",
        action: () => {
          if (inMessageWindow) {
            void toMain({ kind: "addContact", name: from.name, email: from.email }, true).catch((err) => app.notify(errText(err)));
            return;
          }
          if (standalone) onclose?.();
          people.addFromMail(from.name, from.email);
        },
      },
      { label: `Find messages from ${from.name || from.email}`, icon: "search", disabled: standalone, action: () => app.setSearch(from.email) },
    ], 220);
  }

  function addrList(list: Address[]) {
    return list.map((a) => a.name || a.email).join("; ");
  }

  function onTextClick(e: MouseEvent) {
    const a = (e.target as HTMLElement).closest("a");
    if (!a) return;
    e.preventDefault();
    void openLink(a.getAttribute("href") ?? "");
  }

  /** Attachments being opened or saved: a large message's are downloaded first, which
   *  can take a moment. Keyed by message id and index. */
  let fetching = $state.raw<Set<string>>(new Set());
  const busy = (a: AttachmentInfo) => !!s && fetching.has(`${s.id}:${a.index}`);

  async function withFetching(a: AttachmentInfo, work: () => Promise<void>) {
    if (!s) return;
    const key = `${s.id}:${a.index}`;
    fetching = new Set([...fetching, key]);
    try {
      await work();
    } finally {
      const next = new Set(fetching);
      next.delete(key);
      fetching = next;
    }
  }

  async function openAtt(a: AttachmentInfo) {
    if (!s) return;
    const id = s.id;
    await withFetching(a, async () => {
      try {
        await api.openAttachment(id, a.index);
      } catch (e) {
        app.notify(`Couldn't open ${a.filename}: ${errText(e)}`);
      }
    });
  }

  async function saveAtt(a: AttachmentInfo) {
    if (!s) return;
    const id = s.id;
    await withFetching(a, async () => {
      try {
        const path = await api.saveAttachment(id, a.index);
        if (path) app.notify(isAndroid ? `Saved ${path}.` : `Saved ${a.filename} to ${path}`, "info");
      } catch (e) {
        app.notify(`Couldn't save ${a.filename}: ${errText(e)}`);
      }
    });
  }

  let downloading = $state(false);
  async function downloadRest() {
    if (!s || downloading) return;
    downloading = true;
    try {
      await app.downloadRest(s.id);
    } finally {
      downloading = false;
    }
  }

  function attMenu(e: MouseEvent, a: AttachmentInfo) {
    e.preventDefault();
    const items: MenuItem[] = [
      { label: "Open", icon: "external", action: () => void openAtt(a) },
      { label: "Save As…", icon: "download", action: () => void saveAtt(a) },
    ];
    if (e.type === "contextmenu") app.openMenu(e.clientX, e.clientY, items, 160);
    else app.openMenuAt(e.currentTarget as Element, items, 160);
  }

  function attIcon(a: AttachmentInfo) {
    if (a.mimeType.startsWith("image/")) return "image";
    return "attach";
  }

  function attKind(a: AttachmentInfo) {
    const ext = a.filename.split(".").pop()?.toLowerCase() ?? "";
    if (ext === "pdf") return "pdf";
    if (["doc", "docx", "odt", "rtf"].includes(ext)) return "doc";
    if (["xls", "xlsx", "csv", "ods"].includes(ext)) return "xls";
    if (a.mimeType.startsWith("image/")) return "img";
    return "file";
  }

  async function moreMenu(e: MouseEvent) {
    if (!s) return;
    const id = s.id;
    const anchor = e.currentTarget as Element;
    const linked = await linkedTaskFor([id], detail);
    if (s?.id !== id) return;
    app.openMenuAt(anchor, [
      s.isRead
        ? { label: "Mark as Unread", icon: "unread", action: () => app.markRead([id], false) }
        : { label: "Mark as Read", icon: "read", action: () => app.markRead([id], true) },
      { label: s.isFlagged ? "Clear Flag" : "Flag", icon: "flag", action: () => app.setFlag([id], !s.isFlagged) },
      linked ? openTaskItem(linked) : { label: "Add as Task…", icon: "tasks", action: () => openFollowUpMenu(anchor, [id]) },
      { separator: true },
      { label: "Move to Folder…", icon: "move", action: () => (app.dialog = { kind: "move", ids: [id] }) },
      { label: "Archive", icon: "archive", action: () => close(() => app.archiveIds([id])) },
      { label: "Delete", icon: "delete", action: () => close(() => app.deleteIds([id])) },
    ], 190);
  }

  /** Runs `fn`, then closes a standalone message, unless `fn` asked something first (deleting
   *  from Deleted Items confirms). */
  function close(fn: () => void) {
    fn();
    if (standalone && app.dialog?.kind !== "confirm") onclose?.();
  }

  function editDraft() {
    if (!s) return;
    void api.openComposer({ kind: "editDraft", messageId: s.id }).catch((e) => app.notify(errText(e)));
  }

  function respond(kind: "reply" | "replyAll" | "forward") {
    if (!s) return;
    const id = s.id;
    // A dialog makes way for the composer; a window stays open behind it, as Outlook's does.
    if (standalone && !inMessageWindow) onclose?.();
    const p =
      kind === "forward"
        ? api.openComposer({ kind: "forward", messageId: id })
        : api.openComposer({ kind: "reply", messageId: id, all: kind === "replyAll" });
    p.catch((e) => app.notify(errText(e)));
  }
</script>

<article class="rp" class:standalone bind:this={pane}>
  {#if !s || !detail}
    <div class="empty">
      {#if app.selection.size > 1 && !standalone}
        <div class="count">{app.selection.size} items selected</div>
        <div class="bulk">
          <button class="btn small" onclick={() => app.deleteIds(app.effectiveIds())}><Icon name="delete" size={14} /> Delete</button>
          <button class="btn small" onclick={() => app.archiveIds(app.effectiveIds())}><Icon name="archive" size={14} /> Archive</button>
          <button class="btn small" onclick={() => app.markSelectionRead(true)}><Icon name="read" size={14} /> Mark as read</button>
        </div>
      {:else if loading}
        <span class="spinner"></span>
      {:else}
        <Gwyn size={56} />
        <div>Select an item to read</div>
      {/if}
    </div>
  {:else}
    <header>
      <div class="acts">
        {#if isDraft}
          <button class="act primary" onclick={editDraft}><Icon name="drafts" size={16} /> Edit draft</button>
        {:else}
          <button class="act" title="Reply (Ctrl+R)" onclick={() => respond("reply")}><Icon name="reply" size={16} /> Reply</button>
          <button class="act" title="Reply All (Ctrl+Shift+R)" onclick={() => respond("replyAll")}><Icon name="replyAll" size={16} /> Reply All</button>
          <button class="act" title="Forward (Ctrl+F)" onclick={() => respond("forward")}><Icon name="forward" size={16} /> Forward</button>
        {/if}
        <button class="act icon" title="More actions" onclick={moreMenu}><Icon name="more" size={16} /></button>
      </div>

      <div class="who">
        <button
          class="avatar sender-pic"
          style="width:44px;height:44px;font-size:16px;background:{personaColor(detail.from.email)}"
          title={contact ? `Open ${contact.displayName}'s contact card` : "Add to Contacts"}
          onclick={senderClick}
        >
          {#if photo}<img src={photo} alt="" />{:else}{initials(detail.from.name, detail.from.email)}{/if}
        </button>
        <div class="meta">
          <div class="fromline">
            <button
              class="name sender"
              title={contact ? `Open ${contact.displayName}'s contact card` : "Add to Contacts"}
              onclick={senderClick}>{detail.from.name || detail.from.email}</button>
            {#if detail.from.name}<span class="email">&lt;{detail.from.email}&gt;</span>{/if}
            <span class="date">{fullDate(s.date)}</span>
          </div>
          <h1 class="subject">
            {s.subject || "(no subject)"}
            {#if s.isFlagged}<span class="flag" title="Flagged for follow up"><Icon name="flagFilled" size={14} /></span>{/if}
          </h1>
          {#if detail.to.length}<div class="rcpt"><span class="k">To</span><span class="v">{addrList(detail.to)}</span></div>{/if}
          {#if detail.cc.length}<div class="rcpt"><span class="k">Cc</span><span class="v">{addrList(detail.cc)}</span></div>{/if}
        </div>
      </div>

      {#if isDraft}
        <div class="bar">
          <Icon name="info" size={15} />
          <span>This message hasn't been sent.</span>
        </div>
      {:else if s.isAnswered}
        <div class="bar">
          <Icon name="reply" size={15} />
          <span>You replied to this message{detail.repliedAt ? ` on ${fullDate(detail.repliedAt)}` : ""}.</span>
        </div>
      {/if}
      {#if app.snoozedUntil(s.id) != null}
        {@const until = app.snoozedUntil(s.id)!}
        <div class="bar snoozed">
          <Icon name="clock" size={15} />
          <span>Snoozed until {whenLong(until)}. It comes back to the Inbox, unread, then.</span>
          <button class="always" onclick={(e) => app.openMenuAt(e.currentTarget, app.snoozeMenuItems([s.id]), 240)}>Change</button>
          <button class="always" onclick={() => app.unsnoozeIds([s.id])}>Unsnooze</button>
        </div>
      {:else if app.backFromSnooze(s.id)}
        {@const back = app.snoozes.get(s.id)!}
        <div class="bar snoozed">
          <Icon name="clock" size={15} />
          <span>Snoozed. It came back to the Inbox at {whenLong(back.wokenAt!)}.</span>
        </div>
      {/if}
      {#if blocked}
        <div class="bar pics">
          <Icon name="image" size={15} />
          <button class="linkish" onclick={() => app.allowImages(detail.summary.id)}>
            To help protect your privacy, some pictures in this message were not downloaded. Click here to download pictures.
          </button>
          <button class="always" onclick={() => app.trustSender(detail.from.email)} title="Always download pictures from {detail.from.email}">Always for this sender</button>
        </div>
      {/if}

      {#if detail.truncated}
        <div class="bar">
          <Icon name="download" size={15} />
          <span>Only the start of this long message has been downloaded.</span>
          <button class="linkish" disabled={downloading} onclick={() => void downloadRest()}>
            {downloading ? "Downloading…" : "Download the rest of the message"}
          </button>
        </div>
      {/if}

      {#if !isDraft}
        <div class="invite"><InvitationBar messageId={s.id} bind:shown={invitationShown} /><ReplyBar messageId={s.id} bind:shown={replyShown} /></div>
      {/if}

      {#if files.length}
        <div class="atts">
          {#each files as a (a.index)}
            <div class="att" role="group" title={detail.downloaded === false ? `${a.filename} (downloaded when you open it)` : a.filename}>
              <button class="att-main" onclick={() => void openAtt(a)} oncontextmenu={(e) => attMenu(e, a)}>
                <span class="kind {attKind(a)}"><Icon name={attIcon(a)} size={16} /></span>
                <span class="att-text">
                  <span class="fname">{a.filename}</span>
                  <span class="fsize">{busy(a) ? "Downloading…" : formatSize(a.size)}</span>
                </span>
              </button>
              <button class="att-more" title="Open or save" onclick={(e) => attMenu(e, a)}><Icon name="chevronDown" size={12} /></button>
            </div>
          {/each}
        </div>
      {/if}
    </header>

    <div class="body" class:html={!!doc}>
      {#if doc}
        <iframe
          title="Message body"
          sandbox={SANDBOX}
          referrerpolicy="no-referrer"
          srcdoc={doc}
        ></iframe>
      {:else}
        <!-- svelte-ignore a11y_click_events_have_key_events -->
        <!-- svelte-ignore a11y_no_static_element_interactions -->
        <div class="text" onclick={onTextClick}>{@html textHtml}</div>
      {/if}
    </div>
  {/if}
</article>

<style>
  .rp {
    height: 100%;
    display: flex;
    flex-direction: column;
    min-width: 0;
    min-height: 0;
    background: var(--bg);
  }
  .empty {
    flex: 1;
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    gap: 10px;
    color: var(--fg-4);
  }
  .empty :global(.icon) {
    color: var(--border-strong);
  }
  .count {
    font-size: 16px;
    color: var(--fg-2);
  }
  .bulk {
    display: flex;
    gap: 6px;
  }
  .bulk :global(.icon) {
    color: inherit;
  }

  header {
    flex: none;
    padding: 10px 20px 0;
  }
  .acts {
    display: flex;
    justify-content: flex-end;
    gap: 4px;
    margin-right: -8px;
  }
  .act {
    display: flex;
    align-items: center;
    gap: 6px;
    height: 30px;
    padding: 0 10px;
    border: 1px solid var(--border);
    border-radius: var(--r);
    background: var(--bg);
    color: var(--fg);
  }
  .act:hover {
    background: var(--hover);
  }
  .act.primary {
    border-color: var(--accent);
    color: var(--accent-text);
    font-weight: 600;
  }
  .act.icon {
    width: 30px;
    padding: 0;
    justify-content: center;
    border-color: transparent;
  }
  .who {
    display: flex;
    gap: 14px;
    padding: 8px 0 12px;
  }
  .meta {
    flex: 1;
    min-width: 0;
  }
  .fromline {
    display: flex;
    align-items: baseline;
    gap: 6px;
    min-width: 0;
  }
  .name {
    font-size: 15px;
    font-weight: 600;
    white-space: nowrap;
    user-select: text;
  }
  .sender {
    border: 0;
    padding: 0;
    background: none;
    color: inherit;
    font-family: inherit;
    cursor: pointer;
  }
  .sender:hover {
    color: var(--accent-text);
    text-decoration: underline;
  }
  .sender-pic {
    flex: none;
    border: 0;
    padding: 0;
    overflow: hidden;
    cursor: pointer;
  }
  .sender-pic img {
    width: 100%;
    height: 100%;
    object-fit: cover;
  }
  .invite:not(:empty) {
    margin: 0 0 10px;
  }
  .email {
    color: var(--fg-3);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    user-select: text;
  }
  .date {
    margin-left: auto;
    padding-left: 12px;
    flex: none;
    color: var(--fg-3);
    font-size: 12px;
    font-variant-numeric: tabular-nums;
  }
  .subject {
    margin: 3px 0 6px;
    font-size: 18px;
    line-height: 1.3;
    font-weight: 600;
    letter-spacing: -0.005em;
    color: var(--fg);
    user-select: text;
    overflow-wrap: anywhere;
  }
  .flag {
    display: inline-flex;
    vertical-align: middle;
    margin-left: 4px;
  }
  .rcpt {
    display: flex;
    gap: 10px;
    font-size: 12.5px;
    line-height: 19px;
    color: var(--fg-2);
  }
  .rcpt .k {
    width: 18px;
    flex: none;
    color: var(--fg-4);
  }
  .rcpt .v {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    user-select: text;
  }

  .bar {
    display: flex;
    align-items: center;
    gap: 8px;
    margin: 0 -20px;
    padding: 6px 20px;
    border-top: 1px solid var(--divider);
    background: var(--bg-sunken);
    color: var(--fg-2);
    font-size: 12.5px;
  }
  .bar.pics {
    background: var(--info-bg);
    color: var(--info-fg);
    border-top-color: var(--info-border);
  }
  .bar.snoozed {
    background: var(--accent-soft);
    color: var(--fg);
    --icon-accent: var(--accent-text);
  }
  .bar.snoozed > span {
    flex: 1;
    min-width: 0;
  }
  .bar.snoozed :global(.icon) {
    color: var(--accent-text);
  }
  .linkish {
    flex: 1;
    min-width: 0;
    border: 0;
    padding: 0;
    background: none;
    text-align: left;
    color: inherit;
    font-size: inherit;
    cursor: pointer;
  }
  .linkish:hover {
    text-decoration: underline;
  }
  .always {
    flex: none;
    border: 0;
    background: none;
    color: inherit;
    font-size: 12px;
    opacity: 0.8;
    text-decoration: underline;
    cursor: pointer;
  }

  .atts {
    display: flex;
    flex-wrap: wrap;
    gap: 8px;
    padding: 10px 0 12px;
    border-top: 1px solid var(--divider);
    margin: 0 -20px;
    padding-left: 20px;
    padding-right: 20px;
  }
  .att {
    display: flex;
    align-items: stretch;
    height: 42px;
    max-width: 340px;
    border: 1px solid var(--border);
    border-radius: var(--r);
    background: var(--bg);
  }
  .att:hover {
    border-color: var(--border-strong);
  }
  .att-main {
    display: flex;
    align-items: center;
    gap: 9px;
    min-width: 0;
    padding: 0 6px 0 8px;
    border: 0;
    background: none;
    text-align: left;
    border-radius: var(--r-sm) 0 0 var(--r-sm);
  }
  .att-main:hover,
  .att-more:hover {
    background: var(--hover);
  }
  .kind {
    width: 26px;
    height: 26px;
    border-radius: var(--r-sm);
    display: flex;
    align-items: center;
    justify-content: center;
    flex: none;
    color: #fff;
    background: #6b6b6b;
    --icon-accent: #fff;
  }
  .kind.pdf {
    background: #c43e1c;
  }
  .kind.doc {
    background: #185abd;
  }
  .kind.xls {
    background: #107c41;
  }
  .kind.img {
    background: #8764b8;
  }
  .att-text {
    display: flex;
    flex-direction: column;
    min-width: 0;
  }
  .fname {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-size: 12.5px;
  }
  .fsize {
    color: var(--fg-3);
    font-size: 11.5px;
  }
  .att-more {
    width: 22px;
    border: 0;
    border-left: 1px solid var(--divider);
    background: none;
    color: var(--fg-3);
    border-radius: 0 3px 3px 0;
    display: flex;
    align-items: center;
    justify-content: center;
  }

  .body {
    flex: 1;
    min-height: 0;
    border-top: 1px solid var(--divider);
    display: flex;
    flex-direction: column;
  }
  .body.html {
    background: var(--paper);
  }
  :global([data-theme="dark"]) .body.html {
    background: var(--bg);
    padding: 10px 12px 12px;
  }
  :global([data-theme="dark"]) .body.html iframe {
    border-radius: var(--r-lg);
  }
  iframe {
    flex: 1;
    width: 100%;
    border: 0;
    background: #fff;
    display: block;
  }
  .text {
    flex: 1;
    overflow: auto;
    padding: 18px 22px 28px;
    white-space: pre-wrap;
    overflow-wrap: anywhere;
    font-size: 14px;
    line-height: 1.55;
    color: var(--fg);
    user-select: text;
    cursor: text;
    max-width: 860px;
  }
  .standalone header {
    padding-top: 4px;
  }

  /* Phone layout (styles/touch.css): 48px actions and phone-sized text. */
  :global(:root.phone) header {
    padding: 8px 16px 0;
  }
  :global(:root.phone) .acts {
    margin: 0 -8px;
    gap: 6px;
  }
  :global(:root.phone) .act {
    flex: 1;
    justify-content: center;
    height: var(--touch-target);
    padding: 0 8px;
    font-size: 15px;
  }
  :global(:root.phone) .act.icon {
    flex: none;
    width: var(--touch-target);
  }
  :global(:root.phone) .act :global(.icon) {
    width: 20px;
    height: 20px;
  }
  :global(:root.phone) .who {
    gap: 12px;
  }
  :global(:root.phone) .sender-pic {
    width: var(--touch-target) !important;
    height: var(--touch-target) !important;
  }
  :global(:root.phone) .name {
    font-size: var(--touch-text);
  }
  /* The name is a full-height target without moving the line it sits on. */
  :global(:root.phone) .sender {
    padding: 14px 0;
    margin: -14px 0;
  }
  :global(:root.phone) .email,
  :global(:root.phone) .rcpt {
    font-size: var(--touch-text-2);
    line-height: 21px;
  }
  :global(:root.phone) .date {
    font-size: 13px;
  }
  :global(:root.phone) .subject {
    font-size: 20px;
  }
  :global(:root.phone) .rcpt .k {
    width: 22px;
  }
  :global(:root.phone) .bar {
    min-height: var(--touch-target);
    margin: 0 -16px;
    padding: 0 8px 0 16px;
    font-size: var(--touch-text-2);
  }
  :global(:root.phone) .linkish {
    align-self: stretch;
    min-height: var(--touch-target);
  }
  :global(:root.phone) .always {
    height: var(--touch-target);
    padding: 0 8px;
    font-size: var(--touch-text-2);
  }
  :global(:root.phone) .atts {
    margin: 0 -16px;
    padding: 10px 16px 12px;
  }
  :global(:root.phone) .att {
    height: 56px;
    max-width: 100%;
  }
  :global(:root.phone) .att-main {
    gap: 12px;
    padding: 0 10px 0 12px;
  }
  :global(:root.phone) .kind {
    width: 32px;
    height: 32px;
  }
  :global(:root.phone) .fname {
    font-size: var(--touch-text-2);
  }
  :global(:root.phone) .fsize {
    font-size: var(--touch-text-3);
  }
  :global(:root.phone) .att-more {
    width: var(--touch-target);
  }
  :global(:root.phone) .text {
    padding: 16px 16px 28px;
    font-size: var(--touch-text);
  }
  /* Links in the text: a taller tap area that doesn't move the lines. */
  :global(:root.phone) .text :global(a) {
    padding: 11px 0;
  }
  :global(:root.phone) .count {
    font-size: 18px;
  }
</style>
