<script lang="ts">
  // The message window: classic Outlook's compose form in its own window. The draft
  // arrives resolved from compose_init (recipients, RE:/FW: subject, quoted original);
  // this adds the signature, edits, sends or saves to Drafts, and asks before losing
  // changes.
  import { onMount, tick } from "svelte";
  import * as api from "../lib/api";
  import { inTauri } from "../lib/api";
  import { app, type MenuItem } from "../lib/stores.svelte";
  import { mobile } from "../lib/mobile.svelte";
  import type { Account, Address, AttachmentInfo, Draft, Signature, Template } from "../lib/types";
  import { cleanHtml, clock, defaultSignature, htmlToText, isValidEmail, signaturesFor, textToHtml } from "../lib/compose";
  import { errText, formatSize } from "../lib/format";
  import { isReloadKey } from "../lib/shortcuts";
  import { LOOK_KEY, urlLook } from "../lib/look";
  import ContextMenu from "./ContextMenu.svelte";
  import Dialog from "./Dialog.svelte";
  import Icon from "./Icon.svelte";
  import Infobar from "./Infobar.svelte";
  import DateTimeDialog from "./DateTimeDialog.svelte";
  import { pickDate, sendLaterPicks, tomorrowAt8, whenLong } from "../lib/schedule";
  import RecipientField from "./RecipientField.svelte";
  import RichEditor from "./RichEditor.svelte";

  let {
    key,
    onclose,
  }: {
    key: string;
    /** Set when the composer is shown in the main window (phones, Android) rather than in
     *  a window of its own: called instead of closing the window. */
    onclose?: () => void;
  } = $props();

  type Tab = "message" | "insert" | "options";
  interface Btn {
    icon: string;
    label: string;
    title?: string;
    menu?: boolean;
    pressed?: boolean;
    disabled?: boolean;
    action: (el: HTMLElement) => void;
  }

  const AUTOSAVE_MS = 3 * 60 * 1000;
  const THEME_COLOURS: [string, string][] = [
    ["#000000", "Black"],
    ["#595959", "Dark Grey"],
    ["#8a8a8a", "Grey"],
    ["#44546a", "Blue-Grey"],
    ["#0f6cbd", "Blue"],
    ["#2e75b6", "Light Blue"],
    ["#548235", "Green"],
    ["#bf9000", "Gold"],
    ["#c55a11", "Orange"],
    ["#7030a0", "Purple"],
  ];
  const STANDARD_COLOURS: [string, string][] = [
    ["#c00000", "Dark Red"],
    ["#ff0000", "Red"],
    ["#ffc000", "Orange"],
    ["#ffff00", "Yellow"],
    ["#92d050", "Light Green"],
    ["#00b050", "Green"],
    ["#00b0f0", "Light Blue"],
    ["#0070c0", "Blue"],
    ["#002060", "Dark Blue"],
    ["#7030a0", "Purple"],
  ];

  let tab = $state<Tab>("message");

  // ---- Loaded state ------------------------------------------------------------------

  let ready = $state(false);
  let loadError = $state("");
  let accounts = $state.raw<Account[]>([]);
  let signatures = $state.raw<Signature[]>([]);
  let templates = $state.raw<Template[]>([]);
  let isReply = false;

  // ---- The draft ----------------------------------------------------------------------

  let accountId = $state(0);
  let to = $state<Address[]>([]);
  let cc = $state<Address[]>([]);
  let bcc = $state<Address[]>([]);
  let subject = $state("");
  let body = $state("");
  let attachments = $state<string[]>([]);
  let forwarded = $state<[number, number][]>([]);
  let fwdInfo = $state.raw<Record<string, AttachmentInfo>>({});
  let inReplyTo: string | null = null;
  let references: string[] = [];
  let draftMessageId: number | null = null;
  /** The draft this window was opened on; its own attachments arrive as forwarded ones. */
  let openedDraftId = $state<number | null>(null);
  let sigId = $state<number | null>(null);

  // ---- Window state -------------------------------------------------------------------

  let showBcc = $state(false);
  let sending = $state(false);
  let saving = $state(false);
  let savedAt = $state<string | null>(null);
  let baseline = $state("");
  let prompt = $state<null | "save" | "subject" | "later">(null);
  /** Send Later's time, while the no-subject question is asked. */
  let laterAt = $state<number | null>(null);
  let closedNote = $state<string | null>(null);
  let allowClose = false;
  /** The save under way, so sending (or closing) waits for it and uses the draft id it
   *  returns: otherwise the old draft is removed and the new one left behind. */
  let saveInFlight: Promise<boolean> | null = null;
  /** A save failed: AutoSave stops (rather than queueing a failing save every few
   *  minutes) until the user saves successfully. */
  let autosaveOff = false;
  /** The user chose Don't Save: nothing more is saved from this window. */
  let discarded = false;

  let editor = $state<RichEditor | null>(null);
  let toField = $state<RecipientField | null>(null);
  let ccField = $state<RecipientField | null>(null);
  let bccField = $state<RecipientField | null>(null);
  let fmt = $state({ bold: false, italic: false, underline: false, ul: false, ol: false });
  let colour = $state("#c00000");
  let palette = $state<{ x: number; y: number } | null>(null);

  const account = $derived(accounts.find((a) => a.id === accountId) ?? null);
  const snapshot = () => JSON.stringify([accountId, to, cc, bcc, subject, body, attachments, forwarded]);
  const dirty = $derived(ready && snapshot() !== baseline);
  const bccVisible = $derived(showBcc || bcc.length > 0);
  const headRows = $derived(bccVisible ? 4 : 3);

  // ---- Start-up ------------------------------------------------------------------------

  onMount(() => {
    let unlistenClose: (() => void) | null = null;
    let gone = false;
    const timer = setInterval(() => {
      if (dirty && !sending && !saving && !prompt && !autosaveOff && !discarded) void save(true);
    }, AUTOSAVE_MS);
    if (onclose) mobile.composeBack = requestClose;
    const beforeUnload = (e: BeforeUnloadEvent) => {
      if (!inTauri && !onclose && dirty && !allowClose) {
        e.preventDefault();
        e.returnValue = "";
      }
    };
    window.addEventListener("beforeunload", beforeUnload);
    // A window of its own follows the main window's look and theme as they change: the main
    // window caches both in localStorage, which every window of the app shares.
    const onStorage = (e: StorageEvent) => {
      if (onclose || !e.newValue) return;
      if (e.key === LOOK_KEY) app.settings = { ...app.settings, "view.look": e.newValue };
      else if (e.key === "otherlook.theme") app.settings = { ...app.settings, "view.theme": e.newValue };
      else return;
      app.applyTheme();
    };
    window.addEventListener("storage", onStorage);

    void (async () => {
      await load();
      if (inTauri && !onclose && !gone) {
        try {
          const { getCurrentWindow } = await import("@tauri-apps/api/window");
          unlistenClose = await getCurrentWindow().onCloseRequested((e) => {
            if (allowClose) return;
            e.preventDefault();
            requestClose();
          });
          if (gone) unlistenClose();
        } catch (e) {
          app.notify(`Closing this window won't ask to save: ${errText(e)}`);
        }
      }
    })();

    return () => {
      gone = true;
      clearInterval(timer);
      window.removeEventListener("beforeunload", beforeUnload);
      window.removeEventListener("storage", onStorage);
      unlistenClose?.();
    };
  });

  async function load() {
    const mq = window.matchMedia("(prefers-color-scheme: dark)");
    app.systemDark = mq.matches;
    try {
      const s = await api.getSettings();
      const theme = new URLSearchParams(location.search).get("theme");
      const look = urlLook();
      app.settings = { ...s, ...(!inTauri && theme ? { "view.theme": theme } : {}), ...(look ? { "view.look": look } : {}) };
      showBcc = s["compose.showBcc"] === "true";
    } catch {
      /* defaults are fine */
    }
    app.applyTheme();

    try {
      const [init, sigs, tpls] = await Promise.all([
        api.composeInit(key),
        api.listSignatures().catch(() => [] as Signature[]),
        api.listTemplates().catch(() => [] as Template[]),
      ]);
      const d = init.draft;
      accounts = init.accounts;
      signatures = sigs;
      templates = tpls;
      isReply = init.isReply;
      accountId = d.accountId || init.accounts[0]?.id || 0;
      to = d.to;
      cc = d.cc;
      bcc = d.bcc;
      subject = d.subject;
      attachments = d.attachments;
      forwarded = d.forwardedAttachments;
      inReplyTo = d.inReplyTo;
      references = d.references;
      draftMessageId = d.draftMessageId;
      openedDraftId = d.draftMessageId;

      const original = d.bodyHtml ? cleanHtml(d.bodyHtml) : textToHtml(d.bodyText);
      if (d.draftMessageId != null) {
        // Reopened draft: it already carries its signature.
        body = original || "<div><br></div>";
      } else {
        const sig = defaultSignature(sigs, accountId, isReply);
        sigId = sig?.id ?? null;
        body =
          `<div><br></div><div><br></div><div data-signature>${sig ? cleanHtml(sig.bodyHtml) : ""}</div>` +
          (original ? `<div><br></div>${original}` : "");
      }
    } catch (e) {
      loadError = errText(e);
      return;
    }

    ready = true;
    await tick();
    const el = editor?.element();
    if (el) body = el.innerHTML; // the browser's normalised form, so "unchanged" compares equal
    baseline = snapshot();
    void loadForwarded();

    if (!to.length && !cc.length) toField?.focus();
    else caretToStart();

    if (!inTauri) {
      const ac = new URLSearchParams(location.search).get("ac");
      if (ac) toField?.typeText(ac);
    }
  }

  async function loadForwarded() {
    const info: Record<string, AttachmentInfo> = {};
    for (const id of new Set(forwarded.map(([m]) => m))) {
      try {
        const d = await api.getMessage(id);
        for (const a of d.attachments) info[`${id}:${a.index}`] = a;
      } catch {
        /* shown without a size */
      }
    }
    fwdInfo = info;
  }

  function caretToStart() {
    const el = editor?.element();
    if (!el) return;
    el.focus();
    const r = document.createRange();
    const first = el.firstChild;
    if (first) r.setStart(first, 0);
    else r.setStart(el, 0);
    r.collapse(true);
    const sel = window.getSelection();
    sel?.removeAllRanges();
    sel?.addRange(r);
    el.scrollTop = 0;
  }

  // ---- Title -----------------------------------------------------------------------------

  $effect(() => {
    const title = `${subject.trim() || "Untitled"} - Message (HTML)`;
    if (onclose) return;
    document.title = title;
    if (inTauri)
      void import("@tauri-apps/api/window")
        .then(({ getCurrentWindow }) => getCurrentWindow().setTitle(title))
        .catch(() => {});
  });

  // ---- Signature and templates ----------------------------------------------------------

  function applySignature(sig: Signature | null) {
    const root = editor?.element();
    if (!root) return;
    let block = root.querySelector<HTMLElement>("[data-signature]");
    if (!block) {
      block = document.createElement("div");
      block.setAttribute("data-signature", "");
      // Above the quoted original if there is one (its header has the separator line).
      const quote = [...root.children].find((c) => /border-top/i.test(c.getAttribute("style") ?? ""));
      if (quote) {
        const gap = document.createElement("div");
        gap.innerHTML = "<br>";
        root.insertBefore(block, quote);
        root.insertBefore(gap, quote);
      } else root.appendChild(block);
    }
    block.innerHTML = sig ? cleanHtml(sig.bodyHtml) : "";
    sigId = sig?.id ?? null;
    editor?.sync();
  }

  function setFrom(id: number) {
    if (id === accountId) return;
    accountId = id;
    applySignature(defaultSignature(signatures, id, isReply));
  }

  function insertTemplate(t: Template) {
    editor?.insertHtml(cleanHtml(t.bodyHtml));
    if (!subject.trim() && t.subject) subject = t.subject;
  }

  // ---- Menus ------------------------------------------------------------------------------

  function fromMenu(el: HTMLElement) {
    app.openMenuAt(
      el,
      accounts.map((a) => ({
        label: `${a.displayName} <${a.email}>`,
        checked: a.id === accountId,
        action: () => setFrom(a.id),
      })),
      320,
    );
  }

  function signatureMenu(el: HTMLElement) {
    const list = signaturesFor(signatures, accountId);
    const items: MenuItem[] = list.map((s) => ({
      label: s.name,
      icon: "signature",
      checked: s.id === sigId,
      action: () => applySignature(s),
    }));
    if (!list.length) items.push({ label: "No signatures for this account", disabled: true });
    items.push(
      { separator: true },
      { label: "No signature", checked: sigId == null && list.length > 0, action: () => applySignature(null) },
      { separator: true },
      {
        label: "Signatures…",
        icon: "settings",
        action: () => app.notify("Signatures are set up in File > Options > Signatures in the main window.", "info"),
      },
    );
    app.openMenuAt(el, items, 230);
  }

  function templateMenu(el: HTMLElement) {
    const items: MenuItem[] = templates.map((t) => ({ label: t.name, icon: "template", action: () => insertTemplate(t) }));
    if (!templates.length) items.push({ label: "No templates yet", disabled: true });
    items.push(
      { separator: true },
      {
        label: "Templates…",
        icon: "settings",
        action: () => app.notify("Templates are set up in File > Options > Templates in the main window.", "info"),
      },
    );
    app.openMenuAt(el, items, 230);
  }

  function openPalette(el: HTMLElement) {
    const r = el.getBoundingClientRect();
    palette = palette ? null : { x: r.left, y: r.bottom + 2 };
  }

  function pickColour(hex: string) {
    colour = hex;
    palette = null;
    editor?.cmd("foreColor", hex);
  }

  // ---- Attachments ------------------------------------------------------------------------

  async function attach() {
    try {
      const files = await api.pickFiles();
      for (const f of files) names[f.path] = f.name;
      const fresh = files.map((f) => f.path).filter((p) => !attachments.includes(p));
      if (fresh.length) attachments = [...attachments, ...fresh];
    } catch (e) {
      app.notify(`Couldn't attach the file. ${errText(e)}`);
    }
  }

  /** Names of picked files: on Android `attachments` holds document URIs, not paths. */
  let names: Record<string, string> = {};
  const isDocument = (p: string) => p.startsWith("content://");
  const baseName = (p: string) => names[p] ?? (isDocument(p) ? "Attachment" : p.split(/[\\/]/).pop() || p);
  const folderOf = (p: string) => (isDocument(p) ? "" : p.slice(0, Math.max(0, p.length - baseName(p).length - 1)));

  function kindOf(name: string, mime = "") {
    const ext = name.split(".").pop()?.toLowerCase() ?? "";
    if (ext === "pdf") return "pdf";
    if (["doc", "docx", "odt", "rtf"].includes(ext)) return "doc";
    if (["xls", "xlsx", "csv", "ods"].includes(ext)) return "xls";
    if (mime.startsWith("image/") || ["png", "jpg", "jpeg", "gif", "webp", "bmp", "svg"].includes(ext)) return "img";
    return "file";
  }

  // ---- Send, save, close ------------------------------------------------------------------

  const valid = (a: Address) => isValidEmail(a.email);
  const NO_RECIPIENTS = "There must be at least one name or contact group in the To, Cc, or Bcc box.";
  const BAD_RECIPIENTS = "OtherLook doesn't recognise one or more names. Check the addresses underlined in red.";

  /** Recipients changed: drop the warnings about them. */
  function recipientsChanged() {
    if (app.notices.some((n) => n.text === NO_RECIPIENTS || n.text === BAD_RECIPIENTS))
      app.notices = app.notices.filter((n) => n.text !== NO_RECIPIENTS && n.text !== BAD_RECIPIENTS);
  }

  function commitAll() {
    toField?.commit();
    ccField?.commit();
    bccField?.commit();
  }

  function buildDraft(): Draft {
    const html = editor?.element()?.innerHTML ?? body;
    return $state.snapshot({
      accountId,
      to,
      cc,
      bcc,
      subject,
      bodyHtml: html,
      bodyText: htmlToText(html),
      inReplyTo,
      references,
      attachments,
      forwardedAttachments: forwarded,
      draftMessageId,
    }) as Draft;
  }

  /** Send now, or with `at` (Unix seconds) Send Later. */
  function trySend(at: number | null = null) {
    if (!ready || sending || (prompt && prompt !== "later")) return;
    prompt = null;
    commitAll();
    const all = [...to, ...cc, ...bcc];
    if (all.some((a) => !valid(a))) {
      app.notify(BAD_RECIPIENTS);
      return;
    }
    if (!all.length) {
      app.notify(NO_RECIPIENTS);
      toField?.focus();
      return;
    }
    laterAt = at;
    if (!subject.trim()) {
      prompt = "subject";
      return;
    }
    void (at == null ? doSend() : doSendLater(at));
  }

  function sendMenu(el: HTMLElement) {
    if (!ready || sending || prompt) return;
    const items: MenuItem[] = [
      { label: "Send Later", disabled: true },
      ...sendLaterPicks().map((p) => ({
        label: `${p.label} 08:00`,
        shortcut: pickDate(p.at),
        icon: "sendLater",
        indent: 1,
        action: () => trySend(p.at),
      })),
      { label: "Choose a time…", icon: "calendar", indent: 1, action: () => (prompt = "later") },
    ];
    app.openMenuAt(el, items, 250);
  }

  /** Send Later: built now as Send would, then kept in the Outbox until `at`. */
  async function doSendLater(at: number) {
    prompt = null;
    sending = true; // no new saves from here on
    app.notices = [];
    try {
      if (saveInFlight) await saveInFlight;
      await api.scheduleSend(buildDraft(), at);
      baseline = snapshot();
      await closeWindow(`Your message is in the Outbox and will be sent on ${whenLong(at)}.`);
    } catch (e) {
      sending = false;
      app.notify(`This message wasn't scheduled. ${errText(e)}`);
    }
  }

  async function doSend() {
    prompt = null;
    sending = true; // no new saves from here on
    app.notices = [];
    try {
      // An AutoSave still under way replaces the draft; send against the id it returns so
      // the draft it leaves behind is the one removed.
      if (saveInFlight) await saveInFlight;
      await api.sendMessage(buildDraft());
      baseline = snapshot();
      await closeWindow("Your message has been sent.");
    } catch (e) {
      sending = false;
      app.notify(`This message wasn't sent. ${errText(e)}`);
    }
  }

  async function save(auto = false): Promise<boolean> {
    if (!ready || sending || discarded) return false;
    if (saveInFlight) {
      // One save at a time: two at once would both replace the same draft and leave two.
      if (auto) return false;
      await saveInFlight;
      if (sending || discarded) return false;
    }
    if (!auto) commitAll();
    saving = true;
    const snap = snapshot();
    const run = (async () => {
      try {
        const id = await api.saveDraft(buildDraft());
        if (typeof id === "number") draftMessageId = id;
        baseline = snap;
        savedAt = clock();
        autosaveOff = false;
        return true;
      } catch (e) {
        autosaveOff = true;
        app.notify(
          auto
            ? `Couldn't save this message to Drafts, so AutoSave has stopped until it saves (Ctrl+S). ${errText(e)}`
            : `Couldn't save this message to Drafts. ${errText(e)}`,
        );
        return false;
      }
    })();
    saveInFlight = run;
    try {
      return await run;
    } finally {
      if (saveInFlight === run) saveInFlight = null;
      saving = false;
    }
  }

  function requestClose() {
    if (sending || prompt) return;
    if (dirty) prompt = "save";
    else void closeWindow();
  }

  async function closeWindow(note = "This message window can be closed.") {
    allowClose = true;
    if (onclose) {
      onclose();
      return;
    }
    if (inTauri) {
      try {
        const { getCurrentWindow } = await import("@tauri-apps/api/window");
        await getCurrentWindow().destroy();
        return;
      } catch (e) {
        allowClose = false;
        sending = false;
        discarded = false; // still open, so still the user's message
        app.notify(`Couldn't close the window: ${errText(e)}`);
        return;
      }
    }
    window.close();
    // Browsers only let a script close windows it opened; otherwise say so.
    setTimeout(() => (closedNote = note), 150);
  }

  async function saveAndClose() {
    prompt = null;
    if (await save()) await closeWindow();
  }

  /** Don't Save. AutoSave stops at once. Like Outlook, what AutoSave already put in Drafts
   *  stays there: on a reopened draft that copy has replaced the original (and holds the
   *  user's text), so it is kept rather than deleted, and the original isn't brought back.
   *  An AutoSave still under way is waited for, so there is only ever one draft: the
   *  original if nothing was saved, otherwise the latest save. */
  async function discardAndClose() {
    prompt = null;
    discarded = true;
    if (saveInFlight) await saveInFlight;
    await closeWindow();
  }

  // ---- Keys and formatting state ---------------------------------------------------------

  // Window-level capture so the shortcuts work wherever focus is (even on <body> after a
  // dialog closes). Dialogs and menus own their keys while open.
  function onKeyCapture(e: KeyboardEvent) {
    // Reloading would lose the message, so the reload keys do nothing here, whatever else
    // is open (Ctrl+R is Reply only in the main window).
    if (isReloadKey(e)) {
      e.preventDefault();
      e.stopPropagation();
      return;
    }
    if (prompt || app.menu || closedNote) return;
    const ctrl = e.ctrlKey || e.metaKey;
    const k = e.key.length === 1 ? e.key.toLowerCase() : e.key;
    if ((ctrl && k === "Enter") || (e.altKey && !ctrl && k === "s")) {
      e.preventDefault();
      e.stopPropagation();
      trySend();
    } else if (ctrl && !e.altKey && !e.shiftKey && k === "s") {
      e.preventDefault();
      e.stopPropagation();
      void save();
    } else if (k === "Escape") {
      if (palette) {
        e.preventDefault();
        palette = null;
        return;
      }
      // Autocomplete and the link row close themselves first.
      if (document.querySelector("[data-popup]")) return;
      e.preventDefault();
      requestClose();
    }
  }

  function onSelectionChange() {
    const root = editor?.element();
    const sel = window.getSelection();
    if (!root || !sel?.rangeCount || !root.contains(sel.anchorNode)) return;
    fmt = {
      bold: document.queryCommandState("bold"),
      italic: document.queryCommandState("italic"),
      underline: document.queryCommandState("underline"),
      ul: document.queryCommandState("insertUnorderedList"),
      ol: document.queryCommandState("insertOrderedList"),
    };
  }

  function onWindowDown(e: MouseEvent) {
    if (palette && !(e.target as Element).closest?.(".palette, .fc-more")) palette = null;
  }

  const exec = (name: string, value?: string) => () => {
    editor?.cmd(name, value);
    onSelectionChange();
  };

  // ---- Ribbon content ------------------------------------------------------------------

  const attachBtn: Btn = { icon: "attach", label: "Attach File", title: "Attach a file", action: () => void attach() };
  const sigBtn: Btn = { icon: "signature", label: "Signature", menu: true, title: "Add or change the signature", action: signatureMenu };
  const tplBtn: Btn = { icon: "template", label: "Template", menu: true, title: "Insert a saved template", action: templateMenu };
  const linkBtn: Btn = { icon: "link", label: "Link", title: "Insert a link (Ctrl+K)", action: () => editor?.link() };
</script>

<svelte:document onselectionchange={onSelectionChange} />
<svelte:window onmousedown={onWindowDown} onkeydowncapture={onKeyCapture} />

{#snippet big(b: Btn)}
  <button
    class="rb big"
    class:pressed={b.pressed}
    disabled={b.disabled || sending}
    title={b.title ?? b.label}
    aria-pressed={b.pressed ?? undefined}
    onclick={(e) => b.action(e.currentTarget)}
  >
    <Icon name={b.icon} size={28} />
    <span class="lbl">{b.label}{#if b.menu}<span class="caret"><Icon name="chevronDown" size={10} /></span>{/if}</span>
  </button>
{/snippet}

{#snippet tool(icon: string, title: string, run: () => void, on = false)}
  <button class="rb tool" class:pressed={on} {title} aria-label={title} aria-pressed={on} disabled={sending} onclick={run}>
    <Icon name={icon} size={16} />
  </button>
{/snippet}

{#if closedNote}
  <div class="closed">
    <Icon name="check" size={28} />
    <p>{closedNote}</p>
  </div>
{:else}
  <div class="composer" class:busy={sending}>
    {#if onclose}
      <!-- In the main window (phones, Android) there's no window frame: Close and Send up top. -->
      <div class="phonebar">
        <button class="pb" aria-label="Close" title="Close" disabled={sending} onclick={requestClose}><Icon name="close" size={24} /></button>
        <span class="pt">{subject.trim() || "New message"}</span>
        <button class="pb" aria-label="Attach File" title="Attach File" disabled={!ready || sending} onclick={() => void attach()}><Icon name="attach" size={24} /></button>
        <button class="pb" aria-label="Send Later" title="Send Later" disabled={!ready || sending} onclick={(e) => sendMenu(e.currentTarget)}><Icon name="sendLater" size={24} /></button>
        <button class="pb" aria-label="Send" title="Send" disabled={!ready || sending} onclick={() => trySend()}><Icon name="send" size={24} /></button>
      </div>
    {/if}
    <div class="ribbon">
      <div class="tabs" role="tablist">
        <button class="qat" title="Save (Ctrl+S)" aria-label="Save" disabled={!ready || sending} onclick={() => void save()}>
          <Icon name="save" size={15} />
        </button>
        <span class="qsep"></span>
        {#each [["message", "Message"], ["insert", "Insert"], ["options", "Options"]] as [id, label]}
          <button class="tab" class:on={tab === id} role="tab" aria-selected={tab === id} onclick={() => (tab = id as Tab)}>{label}</button>
        {/each}
      </div>
      <!-- Mouse-down is cancelled so the body keeps its selection while formatting. -->
      <div class="body" role="toolbar" tabindex="-1" onmousedown={(e) => e.preventDefault()}>
        {#if tab === "message"}
          <div class="group">
            <div class="items text">
              <div class="row">
                {@render tool("bullets", "Bullets", exec("insertUnorderedList"), fmt.ul)}
                {@render tool("numbering", "Numbering", exec("insertOrderedList"), fmt.ol)}
                <span class="tsep"></span>
                {@render tool("indentLess", "Decrease Indent", exec("outdent"))}
                {@render tool("indentMore", "Increase Indent", exec("indent"))}
              </div>
              <div class="row">
                {@render tool("bold", "Bold (Ctrl+B)", exec("bold"), fmt.bold)}
                {@render tool("italic", "Italic (Ctrl+I)", exec("italic"), fmt.italic)}
                {@render tool("underline", "Underline (Ctrl+U)", exec("underline"), fmt.underline)}
                <span class="tsep"></span>
                <span class="split">
                  <button class="rb tool fc" title="Font Colour" aria-label="Font Colour" disabled={sending} onclick={() => pickColour(colour)}>
                    <Icon name="fontColor" size={16} />
                    <span class="bar" style="background:{colour}"></span>
                  </button>
                  <button class="rb fc-more" title="Font Colour" aria-label="Choose font colour" disabled={sending} onclick={(e) => openPalette(e.currentTarget)}>
                    <Icon name="chevronDown" size={10} />
                  </button>
                </span>
                {@render tool("clearFormat", "Clear All Formatting", exec("removeFormat"))}
              </div>
            </div>
            <div class="gname">Basic Text</div>
          </div>
          <div class="group">
            <div class="items">
              {@render big(attachBtn)}
              {@render big(sigBtn)}
              {@render big(tplBtn)}
            </div>
            <div class="gname">Include</div>
          </div>
        {:else if tab === "insert"}
          <div class="group">
            <div class="items">
              {@render big(attachBtn)}
              {@render big(sigBtn)}
              {@render big(tplBtn)}
            </div>
            <div class="gname">Include</div>
          </div>
          <div class="group">
            <div class="items">{@render big(linkBtn)}</div>
            <div class="gname">Links</div>
          </div>
        {:else}
          <div class="group">
            <div class="items">
              {@render big({
                icon: "bcc",
                label: "Bcc",
                title: "Show the Bcc box",
                pressed: bccVisible,
                action: () => {
                  showBcc = !bccVisible;
                  if (!showBcc && bcc.length) bcc = [];
                  app.setSetting("compose.showBcc", String(showBcc));
                },
              })}
            </div>
            <div class="gname">Show Fields</div>
          </div>
        {/if}
      </div>
    </div>

    <Infobar />

    {#if loadError}
      <div class="failed">
        <Icon name="warning" size={28} />
        <p>Couldn't open this message. {loadError}</p>
        <button class="btn" onclick={() => void closeWindow()}>Close</button>
      </div>
    {:else if !ready}
      <div class="failed"><span class="spinner"></span></div>
    {:else}
      <fieldset class="head" disabled={sending}>
        {#if sending || savedAt}
          <div class="infoline" role="status">
            {#if sending}
              <span class="spinner"></span> Sending…
            {:else}
              <Icon name="info" size={14} /> Saved to Drafts at {savedAt}.
            {/if}
          </div>
        {/if}
        <div class="grid">
          <div class="sendbox" style="grid-row: 1 / span {headRows}">
            <button class="send" title="Send (Ctrl+Enter)" onclick={() => trySend()}>
              <Icon name="send" size={28} />
              <span>Send</span>
            </button>
            <button class="send-more" title="Send Later" aria-label="Send Later" onclick={(e) => sendMenu(e.currentTarget)}>
              <Icon name="chevronDown" size={11} />
            </button>
          </div>

          <button class="lab" title="Choose the account to send from" onclick={(e) => fromMenu(e.currentTarget)}>
            From <Icon name="chevronDown" size={10} />
          </button>
          <div class="fromval" title={account ? `${account.displayName} <${account.email}>` : ""}>
            {#if account}
              <span class="dot" style="background:{account.color ?? 'var(--accent)'}"></span>
              <span class="fname">{account.displayName}</span>
              <span class="femail">&lt;{account.email}&gt;</span>
            {/if}
          </div>

          <button class="lab" tabindex="-1" title="Add To recipients" onclick={() => toField?.focus()}>To…</button>
          <RecipientField bind:this={toField} bind:list={to} label="To" disabled={sending} onchange={recipientsChanged} />

          <button class="lab" tabindex="-1" title="Add Cc recipients" onclick={() => ccField?.focus()}>Cc…</button>
          <RecipientField bind:this={ccField} bind:list={cc} label="Cc" disabled={sending} onchange={recipientsChanged} />

          {#if bccVisible}
            <button class="lab" tabindex="-1" title="Add Bcc recipients" onclick={() => bccField?.focus()}>Bcc…</button>
            <RecipientField bind:this={bccField} bind:list={bcc} label="Bcc" disabled={sending} onchange={recipientsChanged} />
          {/if}

          <label class="lab plain" for="compose-subject">Subject</label>
          <input id="compose-subject" class="subject" bind:value={subject} autocomplete="off" spellcheck="true" />

          {#if attachments.length || forwarded.length}
            <span class="lab plain top">Attached</span>
            <div class="atts">
              {#each forwarded as [mid, idx], i (`f${mid}:${idx}`)}
                {@const info = fwdInfo[`${mid}:${idx}`]}
                {@const name = info?.filename ?? "Attachment"}
                {@const own = mid === openedDraftId}
                <div class="att" title={own ? name : `${name}, attached from the original message`}>
                  <span class="kind {kindOf(name, info?.mimeType)}"><Icon name={kindOf(name, info?.mimeType) === "img" ? "image" : "attach"} size={16} /></span>
                  <span class="att-text">
                    <span class="aname">{name}</span>
                    <span class="asize">{own ? (info ? formatSize(info.size) : "") : `${info ? `${formatSize(info.size)} · ` : ""}attached from original`}</span>
                  </span>
                  <button class="ax" title="Remove {name}" aria-label="Remove {name}" onclick={() => (forwarded = forwarded.filter((_, j) => j !== i))}>
                    <Icon name="close" size={12} />
                  </button>
                </div>
              {/each}
              {#each attachments as path (path)}
                {@const name = baseName(path)}
                <div class="att" title={isDocument(path) ? name : path}>
                  <span class="kind {kindOf(name)}"><Icon name={kindOf(name) === "img" ? "image" : "attach"} size={16} /></span>
                  <span class="att-text">
                    <span class="aname">{name}</span>
                    <span class="asize">{folderOf(path)}</span>
                  </span>
                  <button class="ax" title="Remove {name}" aria-label="Remove {name}" onclick={() => (attachments = attachments.filter((x) => x !== path))}>
                    <Icon name="close" size={12} />
                  </button>
                </div>
              {/each}
            </div>
          {/if}
        </div>
      </fieldset>

      <div class="page">
        <RichEditor
          bind:this={editor}
          html={body}
          onchange={(h) => (body = h)}
          toolbar={false}
          fill
          minHeight={0}
          disabled={sending}
        />
      </div>
    {/if}
  </div>

  {#if palette}
    <div class="palette" data-popup role="dialog" aria-label="Font Colour" style="left:{palette.x}px; top:{palette.y}px">
      <div class="ptitle">Theme Colours</div>
      <div class="swatches">
        {#each THEME_COLOURS as [hex, name]}
          <button class="sw" style="background:{hex}" title={name} aria-label={name} onmousedown={(e) => e.preventDefault()} onclick={() => pickColour(hex)}></button>
        {/each}
      </div>
      <div class="ptitle">Standard Colours</div>
      <div class="swatches">
        {#each STANDARD_COLOURS as [hex, name]}
          <button class="sw" style="background:{hex}" title={name} aria-label={name} onmousedown={(e) => e.preventDefault()} onclick={() => pickColour(hex)}></button>
        {/each}
      </div>
      <button class="auto" onmousedown={(e) => e.preventDefault()} onclick={() => pickColour("#000000")}>
        <span class="sw" style="background:#000"></span> Automatic
      </button>
    </div>
  {/if}

  {#if prompt === "save"}
    <Dialog title="Save changes" width={440} onclose={() => (prompt = null)}>
      <p class="q">Want to save your changes to this message?</p>
      {#snippet footer()}
        <button class="btn primary" data-autofocus onclick={() => void saveAndClose()}>Save</button>
        <button
          class="btn"
          onclick={() => void discardAndClose()}>Don't Save</button
        >
        <button class="btn" onclick={() => (prompt = null)}>Cancel</button>
      {/snippet}
    </Dialog>
  {:else if prompt === "subject"}
    <Dialog title="No subject" width={440} onclose={() => (prompt = null)}>
      <p class="q">Do you want to send this message without a subject?</p>
      {#snippet footer()}
        <button class="btn primary" data-autofocus onclick={() => void (laterAt == null ? doSend() : doSendLater(laterAt))}>{laterAt == null ? "Send Anyway" : "Send Later Anyway"}</button>
        <button class="btn" onclick={() => (prompt = null)}>Don't Send</button>
      {/snippet}
    </Dialog>
  {:else if prompt === "later"}
    <DateTimeDialog
      title="Send Later"
      intro="Choose when to send it. It waits in the Outbox until then; if OtherLook is closed at that time, it goes as soon as OtherLook next opens."
      confirmLabel="Send Later"
      initial={tomorrowAt8()}
      picks={sendLaterPicks()}
      onpick={(at) => trySend(at)}
      onclose={() => (prompt = null)}
    />
  {/if}

  <ContextMenu />
{/if}

<style>
  .composer {
    height: 100%;
    display: flex;
    flex-direction: column;
    background: var(--bg);
  }

  /* ---- Ribbon (same family as the main window's, a little more compact) ---- */
  .ribbon {
    flex: none;
    background: var(--bg-ribbon);
    border-bottom: 1px solid var(--border);
  }
  .tabs {
    display: flex;
    align-items: flex-end;
    height: 34px;
    padding: 0 8px;
    background: var(--strip);
    gap: 1px;
  }
  .qat {
    align-self: center;
    width: 26px;
    height: 24px;
    border: 0;
    border-radius: var(--r);
    background: none;
    color: var(--strip-fg);
    display: flex;
    align-items: center;
    justify-content: center;
    --icon-accent: var(--strip-fg);
  }
  .qat:hover:not(:disabled) {
    background: var(--strip-hover);
  }
  .qat:disabled {
    opacity: 0.5;
  }
  .qsep {
    align-self: center;
    width: 1px;
    height: 16px;
    margin: 0 8px 0 6px;
    background: var(--strip-hover);
  }
  .tab {
    height: 28px;
    padding: 0 14px;
    border: 0;
    border-radius: var(--r) var(--r) 0 0;
    background: none;
    color: var(--strip-fg-dim);
    font-size: 13px;
    white-space: nowrap;
  }
  .tab:hover {
    background: var(--strip-hover);
    color: var(--strip-fg);
  }
  .tab.on {
    background: var(--bg-ribbon);
    color: var(--accent-text);
    font-weight: 600;
  }
  .body {
    display: flex;
    align-items: stretch;
    height: 86px;
    padding: 4px 6px 0;
    outline: none;
  }
  .group {
    display: flex;
    flex-direction: column;
    padding: 0 6px;
    position: relative;
  }
  .group + .group::before {
    content: "";
    position: absolute;
    left: 0;
    top: 6px;
    bottom: 8px;
    width: 1px;
    background: var(--divider);
  }
  .items {
    flex: 1;
    display: flex;
    align-items: flex-start;
    gap: 1px;
  }
  .items.text {
    flex-direction: column;
    gap: 3px;
    padding-top: 6px;
  }
  .row {
    display: flex;
    align-items: center;
    gap: 1px;
  }
  .gname {
    height: 18px;
    text-align: center;
    font-size: 11px;
    color: var(--fg-4);
    white-space: nowrap;
  }
  .tsep {
    width: 1px;
    height: 16px;
    margin: 0 4px;
    background: var(--divider);
  }
  .rb {
    border: 1px solid transparent;
    border-radius: var(--r);
    background: none;
    color: var(--fg);
    display: flex;
    align-items: center;
  }
  .rb:hover:not(:disabled) {
    background: var(--hover);
  }
  .rb:active:not(:disabled) {
    background: var(--press);
  }
  .rb:disabled {
    color: var(--fg-disabled);
  }
  .rb:disabled :global(.icon) {
    opacity: 0.45;
  }
  .rb.pressed {
    background: var(--accent-soft);
    border-color: color-mix(in srgb, var(--accent) 35%, transparent);
  }
  .rb.big {
    flex-direction: column;
    justify-content: flex-start;
    gap: 3px;
    min-width: 52px;
    max-width: 84px;
    height: 62px;
    padding: 5px 5px 0;
  }
  .rb.big .lbl {
    font-size: 12px;
    line-height: 14px;
    text-align: center;
    white-space: nowrap;
  }
  .caret {
    display: inline-flex;
    vertical-align: middle;
    margin-left: 2px;
  }
  .rb.tool {
    width: 28px;
    height: 26px;
    justify-content: center;
    position: relative;
  }
  .split {
    display: flex;
    border-radius: var(--r);
  }
  .split:hover {
    box-shadow: inset 0 0 0 1px var(--border);
  }
  .rb.fc {
    border-top-right-radius: 0;
    border-bottom-right-radius: 0;
    flex-direction: column;
    gap: 0;
    padding-top: 1px;
  }
  .rb.fc .bar {
    width: 16px;
    height: 3px;
    margin-top: -2px;
    border-radius: 1px;
  }
  .rb.fc-more {
    width: 14px;
    height: 26px;
    justify-content: center;
    border-top-left-radius: 0;
    border-bottom-left-radius: 0;
    color: var(--fg-3);
  }

  /* ---- Header (From / To / Cc / Subject) ---- */
  .head {
    flex: none;
    margin: 0;
    padding: 0 14px 8px 10px;
    border: 0;
    min-width: 0;
    background: var(--bg);
  }
  .infoline {
    display: flex;
    align-items: center;
    gap: 8px;
    height: 28px;
    margin: 0 -14px 0 -10px;
    padding: 0 14px;
    color: var(--fg-3);
    font-size: 12px;
    border-bottom: 1px solid var(--divider);
    background: var(--bg-pane);
  }
  .grid {
    display: grid;
    grid-template-columns: 70px 74px minmax(0, 1fr);
    column-gap: 8px;
    row-gap: 5px;
    align-items: center;
    padding-top: 9px;
  }
  /* Send, with Send Later (▾) underneath as one split button. */
  .sendbox {
    grid-column: 1;
    align-self: stretch;
    display: flex;
    flex-direction: column;
  }
  .send {
    flex: 1;
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    gap: 5px;
    border: 1px solid var(--input-border);
    border-radius: var(--r) var(--r) 0 0;
    background: var(--bg);
    color: var(--fg);
    font-size: 13px;
    --icon-accent: var(--accent-text);
  }
  .send-more {
    flex: none;
    height: 18px;
    display: flex;
    align-items: center;
    justify-content: center;
    margin-top: -1px;
    border: 1px solid var(--input-border);
    border-radius: 0 0 4px 4px;
    background: var(--bg);
    color: var(--fg-3);
  }
  .send-more:hover:not(:disabled) {
    background: var(--accent-soft);
    color: var(--fg);
  }
  .send :global(.icon) {
    color: var(--accent-text);
  }
  .send:hover:not(:disabled) {
    background: var(--accent-soft);
    border-color: color-mix(in srgb, var(--accent) 45%, transparent);
  }
  .send:active:not(:disabled) {
    background: var(--sel);
  }
  .lab {
    grid-column: 2;
    height: 26px;
    display: flex;
    align-items: center;
    justify-content: center;
    gap: 4px;
    padding: 0 6px;
    border: 1px solid var(--input-border);
    border-radius: var(--r);
    background: var(--bg);
    font-size: 13px;
  }
  .lab:hover:not(:disabled) {
    background: var(--hover);
    border-color: var(--border-strong);
  }
  .lab.plain {
    border-color: transparent;
    background: none;
    justify-content: flex-start;
    padding-left: 7px;
    color: var(--fg-2);
  }
  .lab.top {
    align-self: start;
    margin-top: 8px;
  }
  .fromval {
    grid-column: 3;
    display: flex;
    align-items: center;
    gap: 7px;
    min-width: 0;
    height: 28px;
    padding: 0 6px;
    white-space: nowrap;
  }
  .fromval .dot {
    width: 8px;
    height: 8px;
    border-radius: 50%;
    flex: none;
  }
  .fname {
    font-weight: 600;
  }
  .femail {
    color: var(--fg-3);
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .grid > :global(.rf) {
    grid-column: 3;
  }
  .subject {
    grid-column: 3;
    height: 28px;
    padding: 0 6px;
    border: 0;
    border-bottom: 1px solid var(--border);
    outline: none;
    background: none;
    font-size: 13px;
    min-width: 0;
  }
  .subject:focus {
    border-bottom-color: var(--accent);
    box-shadow: 0 1px 0 var(--accent);
  }

  /* ---- Attachments ---- */
  .atts {
    grid-column: 3;
    display: flex;
    flex-wrap: wrap;
    gap: 6px;
    padding: 4px 0 2px;
    max-height: 104px;
    overflow: auto;
  }
  .att {
    display: flex;
    align-items: center;
    gap: 8px;
    height: 40px;
    max-width: 300px;
    padding: 0 2px 0 7px;
    border: 1px solid var(--border);
    border-radius: var(--r);
    background: var(--bg);
  }
  .att:hover {
    border-color: var(--border-strong);
  }
  .kind {
    width: 24px;
    height: 24px;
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
    line-height: 1.25;
  }
  .aname,
  .asize {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .aname {
    font-size: 12.5px;
  }
  .asize {
    color: var(--fg-3);
    font-size: 11.5px;
  }
  .ax {
    width: 24px;
    height: 24px;
    flex: none;
    border: 0;
    border-radius: var(--r-sm);
    background: none;
    color: var(--fg-3);
    display: flex;
    align-items: center;
    justify-content: center;
  }
  .ax:hover:not(:disabled) {
    background: var(--hover);
    color: var(--fg);
  }

  /* ---- Body ---- */
  .page {
    flex: 1;
    min-height: 0;
    display: flex;
    flex-direction: column;
    border-top: 1px solid var(--border);
  }
  .busy .page {
    opacity: 0.75;
  }

  .failed,
  .closed {
    flex: 1;
    height: 100%;
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    gap: 12px;
    color: var(--fg-3);
    text-align: center;
    padding: 24px;
  }
  .closed :global(.icon) {
    color: var(--success);
  }
  .failed :global(.icon) {
    color: var(--danger);
  }
  .failed p,
  .closed p {
    margin: 0;
    max-width: 420px;
  }

  /* ---- Font colour palette ---- */
  .palette {
    position: fixed;
    z-index: 1000;
    width: 228px;
    padding: 8px;
    background: var(--menu-bg);
    border: 1px solid var(--border);
    border-radius: var(--r-lg);
    box-shadow: var(--shadow-menu);
    animation: pop 0.09s ease-out;
  }
  @keyframes pop {
    from {
      opacity: 0;
      transform: translateY(-3px);
    }
  }
  .ptitle {
    font-size: 11.5px;
    font-weight: 600;
    color: var(--fg-3);
    margin: 2px 2px 5px;
  }
  .swatches {
    display: grid;
    grid-template-columns: repeat(10, 1fr);
    gap: 3px;
    margin-bottom: 8px;
  }
  .sw {
    display: inline-block;
    width: 18px;
    height: 18px;
    padding: 0;
    border: 1px solid rgba(0, 0, 0, 0.18);
    border-radius: 2px;
  }
  button.sw:hover {
    outline: 2px solid var(--accent);
    outline-offset: 1px;
  }
  .auto {
    display: flex;
    align-items: center;
    gap: 8px;
    width: 100%;
    height: 28px;
    padding: 0 6px;
    border: 0;
    border-radius: var(--r);
    background: none;
    text-align: left;
  }
  .auto:hover {
    background: var(--hover);
  }
  .auto .sw {
    width: 14px;
    height: 14px;
  }

  .q {
    margin: 0;
    line-height: 1.5;
    color: var(--fg-2);
  }

  /* ---- In the main window (phones, Android) ---- */
  .phonebar {
    flex: none;
    display: flex;
    align-items: center;
    gap: 2px;
    height: 52px;
    padding: 0 4px;
    background: var(--strip);
    color: var(--strip-fg);
  }
  .pt {
    flex: 1;
    min-width: 0;
    margin-left: 4px;
    font-size: 17px;
    font-weight: 600;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .pb {
    width: 44px;
    height: 44px;
    border: 0;
    border-radius: 22px;
    background: none;
    color: inherit;
    display: flex;
    align-items: center;
    justify-content: center;
  }
  .pb:disabled {
    opacity: 0.5;
  }
  /* Touch (styles/touch.css): the bar over a composer in the main window. */
  :global(:root.touch) .phonebar {
    height: 56px;
  }
  :global(:root.touch) .pt {
    font-size: 18px;
  }
  :global(:root.touch) .pb {
    width: var(--touch-target);
    height: var(--touch-target);
    border-radius: 24px;
  }
  /* Phone layout: each header line a 48px row, with phone-sized text. */
  :global(:root.phone) .head {
    padding: 0 12px 4px 4px;
  }
  :global(:root.phone) .infoline {
    height: 40px;
    margin: 0 -12px 0 -4px;
    padding: 0 16px;
    font-size: var(--touch-text-2);
  }
  :global(:root.phone) .grid {
    grid-template-columns: 0 64px minmax(0, 1fr);
    row-gap: 0;
    padding-top: 0;
  }
  :global(:root.phone) .lab {
    height: var(--touch-target);
    justify-content: flex-start;
    padding: 0 0 0 12px;
    border-color: transparent;
    background: none;
    color: var(--fg-2);
    font-size: 15px;
  }
  :global(:root.phone) .lab.top {
    margin-top: 4px;
  }
  :global(:root.phone) .fromval {
    height: var(--touch-target);
    gap: 8px;
    padding: 0 4px;
    font-size: 15px;
    border-bottom: 1px solid var(--border);
  }
  :global(:root.phone) .subject {
    height: var(--touch-target);
    padding: 0 4px;
    font-size: var(--touch-text);
  }
  :global(:root.phone) .atts {
    gap: 8px;
    padding: 6px 0;
    max-height: 136px;
  }
  :global(:root.phone) .att {
    height: 56px;
    max-width: 100%;
    gap: 10px;
    padding: 0 0 0 10px;
  }
  :global(:root.phone) .kind {
    width: 32px;
    height: 32px;
  }
  :global(:root.phone) .aname {
    font-size: var(--touch-text-2);
  }
  :global(:root.phone) .asize {
    font-size: var(--touch-text-3);
  }
  :global(:root.phone) .ax {
    width: var(--touch-target);
    height: var(--touch-target);
  }
  :global(:root.phone) .ax :global(.icon) {
    width: 16px;
    height: 16px;
  }
  @media (max-width: 700px) {
    .ribbon,
    .sendbox {
      display: none;
    }
    .head {
      padding: 0 10px 8px 4px;
    }
    .grid {
      grid-template-columns: 0 60px minmax(0, 1fr);
      column-gap: 6px;
    }
  }
</style>
