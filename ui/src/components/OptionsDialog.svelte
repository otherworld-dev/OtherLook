<script lang="ts">
  import { untrack } from "svelte";
  import * as api from "../lib/api";
  import { app } from "../lib/stores.svelte";
  import type { RemoveScope, Rule, Signature, Template } from "../lib/types";
  import { errText } from "../lib/format";
  import { OAUTH_SETTINGS, PRESETS, accountProvider } from "../lib/oauth";
  import Dialog from "./Dialog.svelte";
  import Icon from "./Icon.svelte";
  import LookPicker from "./LookPicker.svelte";
  import NextcloudAccounts from "./NextcloudAccounts.svelte";
  import RichEditor from "./RichEditor.svelte";
  import SignatureDesigner from "./SignatureDesigner.svelte";
  import { blankDesign, buildSignatureHtml, parseDesign, type SignatureDesign } from "../lib/signatureDesign";
  import SyncAccountTick from "./SyncAccountTick.svelte";
  import { askScope } from "../lib/sync.svelte";
  import { isAndroid, thisDevice } from "../lib/mobile.svelte";
  import { requestNotifications } from "../lib/android";

  type Tab = "general" | "signatures" | "templates" | "rules" | "accounts";
  let { tab: initial = "general", focus = undefined }: { tab?: Tab; focus?: "signInApps" } = $props();
  /** Android: whether notifications may be shown ("granted", "ask" or "off"). */
  let notifications = $state<string>("granted");
  if (isAndroid) void api.notificationPermission().then((s) => (notifications = s), () => {});
  // svelte-ignore state_referenced_locally
  let tab = $state<Tab>(initial);

  const TABS: [Tab, string, string][] = [
    ["general", "General", "settings"],
    ["signatures", "Signatures", "signature"],
    ["templates", "Templates", "template"],
    ["rules", "Rules", "rules"],
    ["accounts", "Accounts", "account"],
  ];

  let error = $state("");
  let saved = $state("");
  function flash(text: string) {
    saved = text;
    setTimeout(() => saved === text && (saved = ""), 2500);
  }

  // ---- General -------------------------------------------------------------------

  const markOnView = $derived(app.settings["markReadDelay"] !== "never");
  const delay = $derived(app.settings["markReadDelay"] === "never" ? 0 : app.markReadDelay);

  // ---- Signatures ------------------------------------------------------------------

  let signatures = $state<Signature[]>([]);
  let sigSel = $state<number | null>(null);
  let sig = $state<Signature | null>(null);
  let sigKey = $state(0);
  /** The open signature's design; null for a custom one. */
  let design = $state<SignatureDesign | null>(null);
  let sigTab = $state<"design" | "custom">("design");
  let sigAsk = $state<"toCustom" | "toDesign" | null>(null);
  let sigEditor = $state<RichEditor | null>(null);

  async function loadSignatures(select?: number | null) {
    try {
      signatures = await api.listSignatures();
      const id = select ?? sigSel ?? signatures[0]?.id ?? null;
      pickSig(signatures.find((s) => s.id === id) ?? signatures[0] ?? null);
    } catch (e) {
      error = errText(e);
    }
  }

  function pickSig(s: Signature | null) {
    // Whatever is in the source view belongs to the signature being left, never the next.
    sigEditor?.flushSource();
    sigSel = s?.id ?? null;
    sig = s ? { ...s } : null;
    design = parseDesign(s?.designJson ?? null);
    sigTab = design ? "design" : "custom";
    sigAsk = null;
    sigKey++;
  }

  function setDesign(d: SignatureDesign) {
    design = d;
    if (!sig) return;
    sig.designJson = JSON.stringify(d);
    sig.bodyHtml = buildSignatureHtml(d);
  }

  function newSig() {
    sigEditor?.flushSource();
    const account = app.accounts.find((a) => a.id === app.currentAccountId);
    const d = blankDesign(account?.displayName ?? "", account?.email ?? "");
    sigSel = null;
    sig = { id: null, name: "New signature", bodyHtml: "", accountId: app.currentAccountId, defaultNew: false, defaultReply: false, designJson: null };
    setDesign(d);
    sigTab = "design";
    sigAsk = null;
    sigKey++;
  }

  /** Design to custom: the HTML stays, the design goes (custom HTML can't be read back). */
  function toCustom() {
    if (!sig) return;
    design = null;
    sig.designJson = null;
    sigAsk = null;
    sigTab = "custom";
    sigKey++;
  }

  /** Custom to design: a fresh design replaces the HTML. */
  function toDesign() {
    if (!sig) return;
    const account = app.accounts.find((a) => a.id === (sig?.accountId ?? app.currentAccountId));
    setDesign(blankDesign(account?.displayName ?? "", account?.email ?? ""));
    sigAsk = null;
    sigTab = "design";
  }

  const imported = $derived(!!sig && !design && sig.name.endsWith("(Thunderbird)"));

  async function saveSig() {
    if (!sig) return;
    sigEditor?.flushSource();
    error = "";
    try {
      const id = await api.saveSignature($state.snapshot(sig));
      await loadSignatures(id);
      flash("Signature saved.");
    } catch (e) {
      error = errText(e);
    }
  }

  async function deleteSig() {
    if (!sig?.id) {
      pickSig(signatures[0] ?? null);
      return;
    }
    try {
      await api.deleteSignature(sig.id);
      sigSel = null;
      await loadSignatures();
    } catch (e) {
      error = errText(e);
    }
  }

  // ---- Templates -------------------------------------------------------------------

  let templates = $state<Template[]>([]);
  let tplSel = $state<number | null>(null);
  let tpl = $state<Template | null>(null);
  let tplKey = $state(0);
  let tplEditor = $state<RichEditor | null>(null);

  async function loadTemplates(select?: number | null) {
    try {
      templates = await api.listTemplates();
      const id = select ?? tplSel ?? templates[0]?.id ?? null;
      pickTpl(templates.find((t) => t.id === id) ?? templates[0] ?? null);
    } catch (e) {
      error = errText(e);
    }
  }

  function pickTpl(t: Template | null) {
    tplEditor?.flushSource();
    tplSel = t?.id ?? null;
    tpl = t ? { ...t } : null;
    tplKey++;
  }

  function newTpl() {
    tplEditor?.flushSource();
    tplSel = null;
    tpl = { id: null, name: "New template", subject: "", bodyHtml: "<p></p>" };
    tplKey++;
  }

  async function saveTpl() {
    if (!tpl) return;
    tplEditor?.flushSource();
    error = "";
    try {
      const id = await api.saveTemplate($state.snapshot(tpl));
      await loadTemplates(id);
      flash("Template saved.");
    } catch (e) {
      error = errText(e);
    }
  }

  async function deleteTpl() {
    if (!tpl?.id) {
      pickTpl(templates[0] ?? null);
      return;
    }
    try {
      await api.deleteTemplate(tpl.id);
      tplSel = null;
      await loadTemplates();
    } catch (e) {
      error = errText(e);
    }
  }

  // ---- Rules -----------------------------------------------------------------------

  let rules = $state<Rule[] | null>(null);
  let removingRule = $state<number | null>(null);

  async function loadRules() {
    try {
      rules = await api.listRules();
    } catch (e) {
      rules = [];
      error = errText(e);
    }
  }

  async function removeRule(r: Rule) {
    if (r.id == null) return;
    removingRule = r.id;
    error = "";
    try {
      await api.deleteRule(r.id);
      rules = (rules ?? []).filter((x) => x.id !== r.id);
    } catch (e) {
      error = errText(e);
    } finally {
      removingRule = null;
    }
  }

  // ---- Accounts --------------------------------------------------------------------

  let confirmRemove = $state<number | null>(null);
  let removing = $state(false);

  async function removeAccount(id: number, scope?: RemoveScope) {
    removing = true;
    error = "";
    try {
      await api.removeAccount(id, scope);
      confirmRemove = null;
      await app.refreshAccounts();
    } catch (e) {
      error = errText(e);
    } finally {
      removing = false;
    }
  }

  let reauthorizing = $state<number | null>(null);

  async function reauthorize(id: number) {
    reauthorizing = id;
    error = "";
    try {
      await api.reauthorizeAccount(id);
      flash("Signed in again. The account is syncing.");
    } catch (e) {
      const text = errText(e);
      if (text !== "Sign-in cancelled.") error = text;
    } finally {
      reauthorizing = null;
    }
  }

  // ---- Sign-in apps ------------------------------------------------------------------

  let signInApps = $state<HTMLElement | null>(null);
  $effect(() => {
    if (focus === "signInApps" && tab === "accounts" && signInApps) signInApps.scrollIntoView({ block: "start" });
  });

  function saveSetting(key: string, value: string) {
    app.setSetting(key, value.trim());
    flash("Saved.");
  }

  const secLabel = (s: string) => (s === "tls" ? "SSL/TLS" : s === "startTls" ? "STARTTLS" : "no encryption");

  let loaded = { signatures: false, templates: false, rules: false };

  // Settings sync pulled changes: reload the lists already shown. An editor with unsaved
  // changes keeps them; only the list beside it moves.
  const same = (a: unknown, b: unknown) => JSON.stringify(a) === JSON.stringify(b);
  async function reloadPulled() {
    try {
      if (loaded.signatures) {
        const fresh = await api.listSignatures();
        const saved = signatures.find((s) => s.id === sigSel);
        const dirty = !!sig && (sig.id == null || !saved || !same($state.snapshot(sig), $state.snapshot(saved)));
        signatures = fresh;
        if (!dirty) pickSig(fresh.find((s) => s.id === sigSel) ?? fresh[0] ?? null);
      }
      if (loaded.templates) {
        const fresh = await api.listTemplates();
        const saved = templates.find((t) => t.id === tplSel);
        const dirty = !!tpl && (tpl.id == null || !saved || !same($state.snapshot(tpl), $state.snapshot(saved)));
        templates = fresh;
        if (!dirty) pickTpl(fresh.find((t) => t.id === tplSel) ?? fresh[0] ?? null);
      }
      if (loaded.rules) rules = await api.listRules();
    } catch (e) {
      error = errText(e);
    }
  }
  let seenPull = untrack(() => app.settingsPulled);
  $effect(() => {
    const n = app.settingsPulled;
    if (n === seenPull) return;
    seenPull = n;
    untrack(() => void reloadPulled());
  });
  $effect(() => {
    const t = tab;
    untrack(() => {
      error = "";
      if (t === "signatures" && !loaded.signatures) {
        loaded.signatures = true;
        void loadSignatures();
      }
      if (t === "rules" && !loaded.rules) {
        loaded.rules = true;
        void loadRules();
      }
      if (t === "templates" && !loaded.templates) {
        loaded.templates = true;
        void loadTemplates();
      }
    });
  });
</script>

<Dialog title="Options" width={tab === "signatures" ? 1080 : 820} height={tab === "signatures" ? 720 : 580} flush onclose={() => (app.dialog = null)}>
  <div class="wrap">
    <nav class="side">
      {#each TABS as [id, label, icon]}
        <button class:on={tab === id} onclick={() => (tab = id)}><Icon name={icon} size={16} /> {label}</button>
      {/each}
    </nav>

    <div class="main">
      {#if tab === "general"}
        <h3>Appearance</h3>
        <LookPicker />

        <h3>Reading</h3>
        <label class="check">
          <input
            type="checkbox"
            checked={markOnView}
            onchange={(e) => app.setSetting("markReadDelay", e.currentTarget.checked ? String(delay) : "never")}
          />
          Mark items as read when viewed in the Reading Pane
        </label>
        <label class="inline" class:off={!markOnView}>
          Wait
          <input
            class="input num"
            type="number"
            min="0"
            max="60"
            value={delay}
            disabled={!markOnView}
            onchange={(e) => app.setSetting("markReadDelay", String(Math.max(0, Math.min(60, Number(e.currentTarget.value) || 0))))}
          />
          seconds before marking an item as read
        </label>

        <h3>Meetings</h3>
        <label class="check">
          <input
            type="checkbox"
            checked={app.settings["calendar.autoTrackReplies"] !== "false"}
            onchange={(e) => app.setSetting("calendar.autoTrackReplies", e.currentTarget.checked ? "true" : "false")}
          />
          Update tracking when responses to meetings I organise arrive
        </label>

        <h3>Layout</h3>
        <div class="pair">
          <label class="field">
            <span>Density</span>
            <select class="select" value={app.density} onchange={(e) => app.setSetting("view.density", e.currentTarget.value)}>
              <option value="comfortable">Comfortable</option>
              <option value="compact">Compact</option>
            </select>
          </label>
          <label class="field">
            <span>Reading pane</span>
            <select class="select" value={app.readingPane} onchange={(e) => app.setSetting("view.readingPane", e.currentTarget.value)}>
              <option value="right">Right</option>
              <option value="bottom">Bottom</option>
              <option value="off">Off</option>
            </select>
          </label>
          <label class="field">
            <span>Ribbon</span>
            <select class="select" value={app.ribbonMode} onchange={(e) => app.setSetting("ribbon.mode", e.currentTarget.value)}>
              <option value="full">Full</option>
              <option value="slim">Slim</option>
            </select>
          </label>
        </div>

        {#if isAndroid}
          <h3>Notifications</h3>
          <label class="check">
            <input
              type="checkbox"
              checked={app.settings["android.backgroundCheck"] !== "false"}
              onchange={(e) => app.setSetting("android.backgroundCheck", e.currentTarget.checked ? "true" : "false")}
            />
            Check for new mail in the background
          </label>
          <p class="muted">
            While OtherLook is open it hears about new mail straight away. With this on, Android also lets it check each
            Inbox about every 15 minutes when it's closed, if there's a network, and tells you what's new. Each check wakes
            the phone briefly and uses a little data, so turn it off to save battery. Android checks less often in battery
            saver or when the phone hasn't been used for a while.
          </p>
          {#if notifications !== "granted"}
            <p class="muted">
              {notifications === "off" ? "Notifications are turned off for OtherLook in Android's settings." : "OtherLook isn't allowed to show notifications yet."}
              {#if notifications === "ask"}
                <button class="link-btn" onclick={async () => (notifications = await requestNotifications())}>Allow notifications</button>
              {/if}
            </p>
          {/if}
        {/if}

        <h3>Download</h3>
        <label class="field wide">
          <span>Download full messages for offline use</span>
          <select
            class="select"
            value={app.settings["sync.downloadFull"] ?? "auto"}
            onchange={(e) => app.setSetting("sync.downloadFull", e.currentTarget.value)}
          >
            <option value="auto">Small messages only (recommended)</option>
            <option value="always">All messages, attachments included</option>
            <option value="headersOnly">None: headers and message text only</option>
          </select>
        </label>
        <p class="muted">
          {#if (app.settings["sync.downloadFull"] ?? "auto") === "always"}
            Every message is downloaded whole, so attachments open without a connection. Large mailboxes take longer to download and use more {isAndroid ? "storage" : "disk space"}.
          {:else if app.settings["sync.downloadFull"] === "headersOnly"}
            Only headers and message text are downloaded. Attachments are downloaded when you open them, which needs a connection.
          {:else}
            Messages under 200 KB are downloaded whole. For larger ones only the text is downloaded, and attachments when you open them.
          {/if}
          This applies to mail downloaded from now on; search covers the text either way.
        </p>

        <h3>Pictures</h3>
        {#if app.trustedSenders.size}
          <p class="muted">Pictures always download for these senders:</p>
          <ul class="trusted">
            {#each [...app.trustedSenders] as email}
              <li>
                <span>{email}</span>
                <button
                  class="link-btn"
                  onclick={() => app.setSetting("images.trustedSenders", JSON.stringify([...app.trustedSenders].filter((x) => x !== email)))}
                  >Remove</button
                >
              </li>
            {/each}
          </ul>
        {:else}
          <p class="muted">Pictures from the internet are blocked until you allow them for a message or a sender.</p>
        {/if}
      {:else if tab === "signatures"}
        <div class="split">
          <div class="listcol">
            <div class="listhead">
              <span>Signatures</span>
              <button class="btn small" onclick={newSig}><Icon name="plus" size={13} /> New</button>
            </div>
            <ul class="items">
              {#each signatures as s (s.id)}
                <li><button class="two" class:on={sigSel === s.id} onclick={() => pickSig(s)}>{s.name}<small>{s.designJson ? "Designed" : "Custom HTML"}</small></button></li>
              {/each}
              {#if sig && sig.id == null}<li><button class="two on">{sig.name}<small>{design ? "Designed" : "Custom HTML"}</small></button></li>{/if}
            </ul>
          </div>
          {#if sig}
            <div class="editcol sigcol">
              <label class="field"><span>Signature name</span><input class="input" bind:value={sig.name} /></label>
              <div class="sigtabs" role="tablist">
                <button role="tab" aria-selected={sigTab === "design"} class:on={sigTab === "design"} onclick={() => { sigEditor?.flushSource(); sigTab = "design"; sigAsk = null; }}>Design</button>
                <button role="tab" aria-selected={sigTab === "custom"} class:on={sigTab === "custom"} onclick={() => { sigTab = "custom"; sigAsk = null; }}>Custom</button>
              </div>
              {#if sigTab === "design"}
                {#if design}
                  <SignatureDesigner {design} onchange={setDesign} onnotice={flash} />
                {:else if sigAsk === "toDesign"}
                  <div class="confirm">
                    <span>This replaces the signature's current content with a new design.</span>
                    <button class="btn small" onclick={() => (sigAsk = null)}>Cancel</button>
                    <button class="btn small primary" onclick={toDesign}>Start a design</button>
                  </div>
                {:else}
                  <div class="signote">
                    <p>This signature is custom HTML, so it's edited on the Custom tab. A design can't be made from it, but you can start a new one.</p>
                    <button class="btn" onclick={() => (sigAsk = "toDesign")}>Start a design…</button>
                  </div>
                {/if}
              {:else if design}
                {#if sigAsk === "toCustom"}
                  <div class="confirm">
                    <span>You won't be able to use the Design tab on this signature again.</span>
                    <button class="btn small" onclick={() => (sigAsk = null)}>Cancel</button>
                    <button class="btn small primary" onclick={toCustom}>Edit as custom</button>
                  </div>
                {:else}
                  <div class="signote">
                    <p>This signature is made on the Design tab. To change its HTML freely, turn it into a custom signature.</p>
                    <button class="btn" onclick={() => (sigAsk = "toCustom")}>Edit as custom…</button>
                  </div>
                {/if}
              {:else}
                {#if imported}
                  <div class="signote small">Imported from Thunderbird. Edit it freely here; the Design tab starts a fresh one.</div>
                {/if}
                {#key sigKey}
                  <RichEditor bind:this={sigEditor} html={sig.bodyHtml} extended stripRemote onnotice={flash} onchange={(h) => sig && (sig.bodyHtml = h)} />
                {/key}
              {/if}
              <div class="pair">
                <label class="field">
                  <span>Account</span>
                  <select
                    class="select"
                    value={sig.accountId == null ? "" : String(sig.accountId)}
                    onchange={(e) => sig && (sig.accountId = e.currentTarget.value ? Number(e.currentTarget.value) : null)}
                  >
                    <option value="">All accounts</option>
                    {#each app.accounts as a (a.id)}<option value={String(a.id)}>{a.email}</option>{/each}
                  </select>
                </label>
                <div class="checks">
                  <label class="check"><input type="checkbox" bind:checked={sig.defaultNew} /> Default for new messages</label>
                  <label class="check"><input type="checkbox" bind:checked={sig.defaultReply} /> Default for replies and forwards</label>
                </div>
              </div>
              <div class="actions">
                <button class="btn danger" onclick={deleteSig}>Delete</button>
                <span class="saved">{saved}</span>
                <button class="btn primary" onclick={saveSig} disabled={!sig.name.trim()}>Save</button>
              </div>
            </div>
          {:else}
            <div class="editcol empty">Create a signature to have it added to new messages automatically.</div>
          {/if}
        </div>
      {:else if tab === "templates"}
        <div class="split">
          <div class="listcol">
            <div class="listhead">
              <span>Templates</span>
              <button class="btn small" onclick={newTpl}><Icon name="plus" size={13} /> New</button>
            </div>
            <ul class="items">
              {#each templates as t (t.id)}
                <li><button class:on={tplSel === t.id} onclick={() => pickTpl(t)}>{t.name}</button></li>
              {/each}
              {#if tpl && tpl.id == null}<li><button class="on">{tpl.name}</button></li>{/if}
            </ul>
          </div>
          {#if tpl}
            <div class="editcol">
              <label class="field"><span>Name</span><input class="input" bind:value={tpl.name} /></label>
              <label class="field"><span>Subject</span><input class="input" bind:value={tpl.subject} placeholder="Leave empty to keep the message's own subject" /></label>
              {#key tplKey}
                <RichEditor bind:this={tplEditor} html={tpl.bodyHtml} minHeight={180} extended onnotice={flash} onchange={(h) => tpl && (tpl.bodyHtml = h)} />
              {/key}
              <div class="actions">
                <button class="btn danger" onclick={deleteTpl}>Delete</button>
                <span class="saved">{saved}</span>
                <button class="btn primary" onclick={saveTpl} disabled={!tpl.name.trim()}>Save</button>
              </div>
            </div>
          {:else}
            <div class="editcol empty">Templates are saved replies you can insert from the composer.</div>
          {/if}
        </div>
      {:else if tab === "rules"}
        <h3>Rules</h3>
        <p class="muted">Mail from these senders is deleted as it arrives. Rules are made by "Delete all from sender" with "also delete future mail" ticked.</p>
        {#if rules === null}
          <div class="muted"><span class="spinner"></span></div>
        {:else}
          <ul class="accts rules">
            {#each rules as r (r.id)}
              {@const acc = app.accountById.get(r.accountId)}
              <li>
                <span class="ricon"><Icon name="delete" size={16} /></span>
                <div class="ainfo">
                  <div class="aname">Delete mail from {r.fromEmail}</div>
                  <div class="muted small">{acc ? `${acc.name} (${acc.email})` : "Account removed"}</div>
                </div>
                <button class="btn small" disabled={removingRule === r.id} onclick={() => void removeRule(r)}>Remove</button>
              </li>
            {:else}
              <li class="muted">No rules yet.</li>
            {/each}
          </ul>
        {/if}
      {:else}
        <div class="accthead">
          <h3>Email accounts</h3>
          <div class="accbtns">
            <button class="btn small" data-autofocus onclick={() => (app.dialog = { kind: "account" })}><Icon name="plus" size={13} /> Add Account…</button>
            {#if !isAndroid}
              <button class="btn small" onclick={() => (app.dialog = { kind: "thunderbirdImport" })}><Icon name="download" size={13} /> Import from Thunderbird…</button>
            {/if}
          </div>
        </div>
        <ul class="accts">
          {#each app.accounts as a (a.id)}
            {@const p = accountProvider(a)}
            {@const st = app.sync[a.id]}
            <li>
              <span class="dot" style="background:{a.color ?? 'var(--accent)'}"></span>
              <div class="ainfo">
                <div class="aname">{a.name} <span class="muted">{a.email}</span></div>
                <div class="muted small">
                  {#if p}Signs in with {PRESETS[p].name}{" · "}{/if}IMAP {a.imapHost}:{a.imapPort} ({secLabel(a.imapSecurity)}) · SMTP {a.smtpHost}:{a.smtpPort} ({secLabel(a.smtpSecurity)}){#if !p && a.smtpAuth === "separate"}, signs in as {a.smtpUsername}{:else if !p && a.smtpAuth === "none"}, no sign-in{/if}
                </div>
                {#if st?.state === "error"}
                  <div class="aerr"><Icon name="warning" size={13} /> {st.message}</div>
                {/if}
                <SyncAccountTick kind="mail" id={a.id} />
                {#if confirmRemove === a.id}
                  <div class="confirm">
                    <span class:wide={askScope("mail", a.id)}>Remove {a.email}? Its mail is deleted from {thisDevice}. Nothing changes on the mail server.{#if askScope("mail", a.id)}{" "}It is also synced to your other devices: remove it from here only, or from all of them?{/if}</span>
                    <button class="btn small" onclick={() => (confirmRemove = null)}>Cancel</button>
                    {#if askScope("mail", a.id)}
                      <button class="btn small primary" disabled={removing} onclick={() => void removeAccount(a.id, "thisComputer")}>Remove from this computer</button>
                      <button class="btn small danger" disabled={removing} onclick={() => void removeAccount(a.id, "everywhere")}>Remove from all my devices</button>
                    {:else}
                      <button class="btn small primary" disabled={removing} onclick={() => void removeAccount(a.id)}>Remove</button>
                    {/if}
                  </div>
                {/if}
              </div>
              {#if confirmRemove !== a.id}
                {#if p}
                  {#if reauthorizing === a.id}
                    <button class="btn small" onclick={() => void api.cancelSignIn()}><span class="spinner"></span> Cancel sign-in</button>
                  {:else}
                    <button class="btn small" disabled={reauthorizing != null} onclick={() => void reauthorize(a.id)}>Sign in again</button>
                  {/if}
                {/if}
                {#if !p}
                  <button
                    class="btn small"
                    title="Change the outgoing (SMTP) server and how it signs in"
                    onclick={() => (app.dialog = { kind: "account", edit: { ...a }, onback: () => (app.dialog = { kind: "options", tab: "accounts" }) })}
                  >Outgoing server…</button>
                {/if}
                <button class="btn small danger" onclick={() => (confirmRemove = a.id)}>Remove…</button>
              {/if}
            </li>
          {:else}
            <li class="muted">No accounts yet.</li>
          {/each}
        </ul>

        <section class="signin-apps" bind:this={signInApps}>
          <h3>Sign-in apps</h3>
          <p class="muted">
            Microsoft 365 (including Outlook.com and most university accounts) and Gmail only let mail apps in through a
            sign-in app. Register your own once with each, then paste its details here. Nothing is shared with anyone else.
          </p>
          <div class="appbox">
            <div class="apph">Microsoft</div>
            <div class="pair">
              <label class="field">
                <span>Application (client) ID</span>
                <input class="input mono" placeholder="00000000-0000-0000-0000-000000000000" value={app.settings[OAUTH_SETTINGS.microsoftClientId] ?? ""} onchange={(e) => saveSetting(OAUTH_SETTINGS.microsoftClientId, e.currentTarget.value)} />
              </label>
              <label class="field">
                <span>Tenant (optional)</span>
                <input class="input" placeholder="common" value={app.settings[OAUTH_SETTINGS.microsoftTenant] ?? ""} onchange={(e) => saveSetting(OAUTH_SETTINGS.microsoftTenant, e.currentTarget.value)} />
              </label>
            </div>
            <details>
              <summary>How to register one</summary>
              <ol>
                <li>Sign in to the Microsoft Entra admin center (entra.microsoft.com) and open <b>App registrations</b>, then <b>New registration</b>.</li>
                <li>Name it (say, OtherLook). For <b>Supported account types</b> choose <i>Accounts in any organizational directory and personal Microsoft accounts</i>.</li>
                <li>Under <b>Redirect URI</b> pick <i>Public client/native (mobile &amp; desktop)</i> and enter <code>http://localhost</code>.</li>
                <li>In <b>API permissions</b>, <b>Add a permission</b>, <i>APIs my organization uses</i>, <i>Office 365 Exchange Online</i>, <i>Delegated</i>: tick <code>IMAP.AccessAsUser.All</code> and <code>SMTP.Send</code>. Also add <code>offline_access</code> from Microsoft Graph.</li>
                <li>Copy the <b>Application (client) ID</b> from the Overview page into the box above.</li>
              </ol>
              <p class="muted">Leave the tenant empty unless the app is registered for one organisation only. Some universities and companies must approve a new app before you can use it; if sign-in says it needs an administrator's approval, ask their IT service.</p>
            </details>
          </div>
          <div class="appbox">
            <div class="apph">Google</div>
            <div class="pair">
              <label class="field">
                <span>Client ID</span>
                <input class="input mono" placeholder="….apps.googleusercontent.com" value={app.settings[OAUTH_SETTINGS.googleClientId] ?? ""} onchange={(e) => saveSetting(OAUTH_SETTINGS.googleClientId, e.currentTarget.value)} />
              </label>
              <label class="field">
                <span>Client secret</span>
                <input class="input mono" type="password" value={app.settings[OAUTH_SETTINGS.googleClientSecret] ?? ""} onchange={(e) => saveSetting(OAUTH_SETTINGS.googleClientSecret, e.currentTarget.value)} />
              </label>
            </div>
            <details>
              <summary>How to register one</summary>
              <ol>
                <li>In the Google Cloud console, create a project, then open <b>APIs &amp; Services</b> and set up the <b>OAuth consent screen</b>: add the scope <code>https://mail.google.com/</code> and yourself as a test user.</li>
                <li>Open <b>Credentials</b>, <b>Create credentials</b>, <b>OAuth client ID</b>, with application type <i>Desktop app</i>.</li>
                <li>Copy the client ID and client secret here. (Google says a desktop app's secret isn't confidential.)</li>
              </ol>
            </details>
          </div>
          {#if saved}<p class="saved">{saved}</p>{/if}
        </section>
        <NextcloudAccounts />
      {/if}

      {#if error}
        <div class="err"><Icon name="warning" size={15} /> {error}</div>
      {/if}
    </div>
  </div>
</Dialog>

<style>
  .wrap {
    flex: 1;
    min-height: 0;
    display: flex;
    border-top: 1px solid var(--divider);
  }
  .side {
    width: 180px;
    flex: none;
    padding: 10px 8px;
    border-right: 1px solid var(--divider);
    background: var(--bg-pane);
    display: flex;
    flex-direction: column;
    gap: 2px;
    border-bottom-left-radius: 8px;
  }
  .side button {
    position: relative;
    display: flex;
    align-items: center;
    gap: 10px;
    height: 34px;
    padding: 0 10px;
    border: 0;
    border-radius: var(--r);
    background: none;
    text-align: left;
    color: var(--fg-2);
  }
  .side button:hover {
    background: var(--hover);
  }
  .side button.on {
    background: var(--sel);
    color: var(--fg);
    font-weight: 600;
  }
  .main {
    flex: 1;
    min-width: 0;
    overflow: auto;
    padding: 6px 24px 20px;
    display: flex;
    flex-direction: column;
  }
  h3 {
    margin: 16px 0 10px;
    font-size: 14px;
    font-weight: 600;
  }
  .inline {
    display: flex;
    align-items: center;
    gap: 8px;
    margin: 10px 0 0 23px;
    color: var(--fg-2);
  }
  .inline.off {
    color: var(--fg-disabled);
  }
  .num {
    width: 64px;
  }
  .field.wide {
    max-width: 360px;
    margin-bottom: 6px;
  }
  .pair {
    display: grid;
    grid-template-columns: 1fr 1fr;
    gap: 12px 16px;
  }
  .trusted {
    list-style: none;
    margin: 0;
    padding: 0;
  }
  .trusted li {
    display: flex;
    justify-content: space-between;
    padding: 4px 0;
    border-bottom: 1px solid var(--divider);
  }
  p {
    margin: 0 0 8px;
  }

  .split {
    flex: 1;
    min-height: 0;
    display: flex;
    gap: 18px;
    padding-top: 14px;
  }
  .listcol {
    width: 190px;
    flex: none;
    display: flex;
    flex-direction: column;
    border: 1px solid var(--border);
    border-radius: var(--r-lg);
    overflow: hidden;
  }
  .listhead {
    display: flex;
    align-items: center;
    justify-content: space-between;
    padding: 6px 6px 6px 10px;
    border-bottom: 1px solid var(--divider);
    font-weight: 600;
    background: var(--bg-pane);
  }
  .items {
    list-style: none;
    margin: 0;
    padding: 4px;
    overflow: auto;
    flex: 1;
  }
  .items button {
    width: 100%;
    height: 30px;
    padding: 0 8px;
    border: 0;
    border-radius: var(--r);
    background: none;
    text-align: left;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .items button:hover {
    background: var(--hover);
  }
  .items button.on {
    background: var(--sel);
  }
  .editcol {
    flex: 1;
    min-width: 0;
    display: flex;
    flex-direction: column;
    gap: 12px;
  }
  .items button.two {
    height: auto;
    padding: 5px 8px;
    line-height: 1.3;
  }
  .items button.two small {
    display: block;
    color: var(--fg-4);
    font-size: 11px;
  }
  .sigcol {
    gap: 10px;
  }
  .sigtabs {
    display: flex;
    gap: 2px;
    border-bottom: 1px solid var(--divider);
    margin-bottom: 2px;
  }
  .sigtabs button {
    padding: 5px 14px;
    border: 0;
    border-bottom: 2px solid transparent;
    background: none;
    color: var(--fg-3);
    font: inherit;
  }
  .sigtabs button.on {
    color: var(--accent-text);
    border-bottom-color: var(--accent);
    font-weight: 600;
  }
  .signote {
    padding: 14px;
    border: 1px dashed var(--border-strong);
    border-radius: var(--r);
    color: var(--fg-2);
  }
  .signote.small {
    padding: 6px 10px;
    border-style: solid;
    font-size: 12.5px;
    background: var(--bg-sunken);
  }
  .editcol.empty {
    align-items: center;
    justify-content: center;
    color: var(--fg-3);
    text-align: center;
  }
  .checks {
    display: flex;
    flex-direction: column;
    gap: 8px;
    justify-content: flex-end;
    padding-bottom: 2px;
  }
  .actions {
    display: flex;
    align-items: center;
    gap: 8px;
    margin-top: auto;
  }
  .saved {
    flex: 1;
    text-align: right;
    color: var(--success);
    font-size: 12.5px;
  }

  .accthead {
    display: flex;
    align-items: center;
    justify-content: space-between;
  }
  .accbtns {
    display: flex;
    gap: 6px;
  }
  .accts {
    list-style: none;
    margin: 0;
    padding: 0;
    border: 1px solid var(--border);
    border-radius: var(--r-lg);
  }
  .accts li {
    display: flex;
    align-items: flex-start;
    gap: 12px;
    padding: 12px 14px;
  }
  .accts li + li {
    border-top: 1px solid var(--divider);
  }
  .rules li {
    align-items: center;
  }
  .ricon {
    width: 28px;
    height: 28px;
    flex: none;
    border-radius: var(--r);
    background: var(--bg-sunken);
    display: flex;
    align-items: center;
    justify-content: center;
    color: var(--fg-2);
  }
  .dot {
    width: 10px;
    height: 10px;
    border-radius: 50%;
    margin-top: 5px;
    flex: none;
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
  .confirm {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 8px;
    margin-top: 10px;
    padding: 8px 10px;
    border-radius: var(--r);
    background: var(--danger-bg);
  }
  .confirm span {
    flex: 1 1 240px;
    color: var(--fg);
  }
  .confirm span.wide {
    flex-basis: 100%;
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
  .aerr {
    display: flex;
    align-items: flex-start;
    gap: 5px;
    margin-top: 4px;
    color: var(--danger);
    font-size: 12px;
    line-height: 1.4;
    user-select: text;
  }
  .aerr :global(.icon) {
    flex: none;
    margin-top: 2px;
  }
  .signin-apps {
    margin-top: 22px;
    scroll-margin-top: 8px;
  }
  .signin-apps > p {
    margin: 0 0 10px;
    line-height: 1.5;
  }
  .appbox {
    padding: 10px 12px 8px;
    border: 1px solid var(--border);
    border-radius: var(--r-lg);
    margin-bottom: 10px;
  }
  .apph {
    font-weight: 600;
    margin-bottom: 6px;
  }
  .appbox .mono {
    font-family: var(--font-mono, ui-monospace, monospace);
    font-size: 12px;
  }
  .appbox details {
    margin-top: 8px;
  }
  .appbox summary {
    cursor: pointer;
    color: var(--accent-text);
    font-weight: 600;
    width: max-content;
  }
  .appbox ol {
    margin: 6px 0;
    padding-left: 20px;
    line-height: 1.5;
  }
  .appbox details p {
    margin: 4px 0;
    line-height: 1.5;
  }
  .appbox code {
    font-size: 12px;
    padding: 0 3px;
    border-radius: var(--r-sm);
    background: var(--bg-pane);
  }
  /* Phones: the sections become a row of tabs over the page. */
  @media (max-width: 700px) {
    .wrap {
      flex-direction: column;
    }
    .side {
      width: auto;
      flex-direction: row;
      overflow-x: auto;
      border-right: 0;
      border-bottom: 1px solid var(--divider);
      border-radius: 0;
    }
    .side button {
      flex: none;
    }
    .main {
      padding: 6px 16px 20px;
    }
    .split {
      flex-direction: column;
    }
    .listcol {
      width: auto;
      max-height: 180px;
    }
  }
  /* Touch (styles/touch.css): 48px section buttons and list items, room round the ticks. */
  :global(:root.touch) .side button {
    height: var(--touch-target);
    gap: 12px;
    padding: 0 14px;
  }
  :global(:root.touch) .side button :global(.icon) {
    width: 18px;
    height: 18px;
  }
  :global(:root.touch) .items button {
    height: var(--touch-target);
    padding: 0 12px;
  }
  :global(:root.touch) .listhead {
    padding: 0 0 0 12px;
  }
  :global(:root.touch) .inline {
    gap: 10px;
    margin-left: 34px;
  }
  :global(:root.touch) .num {
    width: 84px;
  }
  :global(:root.touch) .checks {
    gap: 0;
  }
  :global(:root.touch) .actions,
  :global(:root.touch) .accbtns {
    gap: 12px;
  }
  :global(:root.touch) .saved {
    font-size: var(--touch-text-2);
  }
  :global(:root.touch) .trusted li {
    align-items: center;
    padding: 0;
  }
  :global(:root.phone) h3 {
    margin: 20px 0 8px;
    font-size: var(--touch-text);
  }
  /* All five sections on screen at once, rather than a strip that scrolls the last ones away. */
  :global(:root.phone) .side {
    display: grid;
    grid-template-columns: repeat(3, minmax(0, 1fr));
    overflow-x: visible;
    padding: 4px 8px;
    gap: 4px;
  }
  :global(:root.phone) .side button {
    justify-content: center;
    min-width: 0;
  }
  :global(:root.phone) .listcol {
    max-height: 210px;
  }
  /* An account's buttons on a line of their own under it, rather than over its name. */
  :global(:root.phone) .accts li:has(> .dot) {
    flex-wrap: wrap;
    row-gap: 10px;
  }
  :global(:root.phone) .dot + .ainfo {
    flex-basis: calc(100% - 34px);
  }
  :global(:root.phone) .ainfo + :global(.btn) {
    margin-left: 22px;
  }
  /* A signature's account over its two ticks, and a sign-in app's ID over its secret, which
     need the width. */
  :global(:root.phone) .appbox .pair,
  :global(:root.phone) .pair:has(.checks) {
    grid-template-columns: minmax(0, 1fr);
    gap: 4px;
  }
  :global(:root.touch) .appbox summary {
    line-height: var(--touch-target);
  }
  :global(:root.touch) .appbox .mono {
    font-size: var(--touch-text);
  }
</style>
