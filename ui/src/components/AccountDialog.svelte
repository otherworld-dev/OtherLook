<script lang="ts">
  import { onDestroy, onMount, untrack } from "svelte";
  import * as api from "../lib/api";
  import { app } from "../lib/stores.svelte";
  import { isAndroid, passwordHome, thisDevice } from "../lib/mobile.svelte";
  import type { Account, AccountInput, OAuthProvider, Security, SmtpAuth } from "../lib/types";
  import { errText } from "../lib/format";
  import { needsPlus } from "../lib/plus.svelte";
  import { PRESETS, hasSignInApp, providerByDomain } from "../lib/oauth";
  import { incomingPasswordReusable, smtpPasswordReusable } from "../lib/outgoing";
  import Dialog from "./Dialog.svelte";
  import Icon from "./Icon.svelte";
  import SyncAccountTick from "./SyncAccountTick.svelte";
  import { setSynced, syncOn } from "../lib/sync.svelte";

  let {
    firstRun = false,
    prefill,
    edit,
    onadded,
    onback,
  }: {
    firstRun?: boolean;
    /** Fills the fields (from an import, say) and keeps the guesses from overwriting them. */
    prefill?: AccountInput;
    /** Changes this account's outgoing server settings (only those) instead of adding one. */
    edit?: Account;
    /** Called with the new account instead of opening its Inbox. */
    onadded?: (a: Account) => void | Promise<void>;
    /** Where Cancel goes back to when this was opened from another dialog. */
    onback?: () => void;
  } = $props();

  let email = $state("");
  let displayName = $state("");
  let password = $state("");
  let advanced = $state(false);

  let name = $state("");
  let username = $state("");
  let imapHost = $state("");
  let imapPort = $state(993);
  let imapSecurity = $state<Security>("tls");
  let smtpHost = $state("");
  let smtpPort = $state(465);
  let smtpSecurity = $state<Security>("tls");
  let acceptInvalidCerts = $state(false);
  // How sending signs in. The outgoing password is only ever typed here, never shown: an
  // account being edited just says one is saved.
  let smtpAuth = $state<SmtpAuth>("sameAsIncoming");
  let smtpUsername = $state("");
  let smtpPassword = $state("");
  let smtpPasswordSaved = $state(false);
  let changingSmtpPassword = $state(false);
  // Editing, with sending through a new server on the incoming sign-in: the account's own
  // password, typed to confirm it may go there. The engine checks it by signing in to the
  // account's incoming server; it's never saved.
  let confirmPassword = $state("");

  // Fields the user has typed in stop following the guesses.
  let touched = $state<Record<string, boolean>>({});

  let testing = $state(false);
  let adding = $state(false);
  let signingIn = $state(false);
  let result = $state<{ ok: boolean; text: string } | null>(null);

  let color: string | null = null;
  // Seeded once; the fields are the user's from here on.
  const seed = untrack(() => edit ?? prefill);
  const editing = untrack(() => edit);
  if (seed) {
    email = seed.email;
    displayName = seed.displayName;
    name = seed.name;
    username = seed.username;
    imapHost = seed.imapHost;
    imapPort = seed.imapPort;
    imapSecurity = seed.imapSecurity;
    smtpHost = seed.smtpHost;
    smtpPort = seed.smtpPort;
    smtpSecurity = seed.smtpSecurity;
    acceptInvalidCerts = seed.acceptInvalidCerts;
    color = seed.color;
    smtpAuth = seed.smtpAuth ?? "sameAsIncoming";
    smtpUsername = seed.smtpUsername ?? "";
    // Saved only if the account as it is now has its own outgoing password (the fields may
    // carry new settings, from a Thunderbird import say).
    smtpPasswordSaved = !!editing && app.accounts.find((a) => a.id === editing.id)?.smtpAuth === "separate";
    advanced = true;
    touched = { name: true, username: true, imapHost: true, smtpHost: true, imapPort: true, smtpPort: true, imapSecurity: true, smtpSecurity: true };
  }

  // Thunderbird profiles on this machine, offered on the welcome screen.
  let tbFound = $state(false);
  onMount(() => {
    if (firstRun && !isAndroid) api.findThunderbirdProfiles().then((p) => (tbFound = p.length > 0)).catch(() => {});
  });

  const domain = $derived(email.includes("@") ? email.split("@")[1].trim().toLowerCase() : "");
  // Just something@something: local and intranet servers (user@localhost) have no dot.
  const emailOk = $derived(/^[^\s@]+@[^\s@]+$/.test(email.trim()));

  // Microsoft 365 / Gmail: known domains at once, others after a DNS look (MX, autodiscover).
  let detected = $state<{ domain: string; provider: OAuthProvider | null }>({ domain: "", provider: null });
  // An account being edited signs in with a password (OAuth accounts aren't edited here).
  let usePassword = $state(untrack(() => !!edit));
  let detectSeq = 0;
  $effect(() => {
    const d = domain;
    const known = providerByDomain(d);
    if (known || !d.includes(".")) {
      detected = { domain: d, provider: known };
      return;
    }
    const seq = ++detectSeq;
    const addr = email.trim();
    const timer = setTimeout(async () => {
      const provider = await api.detectOAuthProvider(addr).catch(() => null);
      if (seq === detectSeq) detected = { domain: d, provider };
    }, 450);
    return () => clearTimeout(timer);
  });
  const provider = $derived(detected.domain === domain ? detected.provider : null);
  const oauthMode = $derived(!!provider && !usePassword);
  const preset = $derived(provider ? PRESETS[provider] : null);
  const appReady = $derived(!!provider && hasSignInApp(app.settings, provider));

  $effect(() => {
    const d = domain;
    const p = oauthMode ? preset : null;
    if (!touched.imapHost) imapHost = p ? p.imapHost : d ? `imap.${d}` : "";
    if (!touched.smtpHost) smtpHost = p ? p.smtpHost : d ? `smtp.${d}` : "";
    if (!touched.imapPort) imapPort = p ? p.imapPort : IMAP_PORT[imapSecurity];
    if (!touched.smtpPort) smtpPort = p ? p.smtpPort : SMTP_PORT[smtpSecurity];
    if (p && !touched.imapSecurity) imapSecurity = p.imapSecurity;
    if (p && !touched.smtpSecurity) smtpSecurity = p.smtpSecurity;
    if (!touched.username) username = email.trim();
    if (!touched.name) name = email.trim();
  });

  const IMAP_PORT: Record<Security, number> = { tls: 993, startTls: 143, none: 143 };
  const SMTP_PORT: Record<Security, number> = { tls: 465, startTls: 587, none: 25 };

  function setImapSecurity(v: Security) {
    imapSecurity = v;
    touched.imapSecurity = true;
    if (!touched.imapPort) imapPort = IMAP_PORT[v];
  }
  function setSmtpSecurity(v: Security) {
    smtpSecurity = v;
    touched.smtpSecurity = true;
    if (!touched.smtpPort) smtpPort = SMTP_PORT[v];
  }

  // Editing: saved passwords only go, untyped, to a server they already go to (as the account
  // is saved now, encryption not turned off). Anywhere else they're typed again.
  const current = $derived(editing ? (app.accounts.find((a) => a.id === editing.id) ?? editing) : null);
  const smtpReusable = $derived(!!current && smtpPasswordReusable(current, { smtpHost, smtpSecurity }));
  const useSavedSmtpPassword = $derived(smtpPasswordSaved && !changingSmtpPassword && smtpReusable);
  const confirmNeeded = $derived(
    !!current && smtpAuth === "sameAsIncoming" && !incomingPasswordReusable(current, { smtpHost, smtpSecurity }),
  );

  // What the outgoing sign-in needs before anything can be tested or saved.
  const smtpPasswordGiven = $derived(!!smtpPassword || useSavedSmtpPassword);
  const smtpSignInReady = $derived(
    oauthMode ||
      (smtpAuth === "sameAsIncoming" && (!confirmNeeded || !!confirmPassword)) ||
      smtpAuth === "none" ||
      (smtpAuth === "separate" && !!smtpUsername.trim() && smtpPasswordGiven),
  );
  // A separate sign-in's password when typed (none keeps the saved one); when editing onto a
  // new server with the incoming sign-in, the account's password to confirm it.
  const smtpSecret = () =>
    smtpAuth === "separate" && smtpPassword ? smtpPassword : confirmNeeded && confirmPassword ? confirmPassword : null;

  function input(): AccountInput {
    return {
      name: name.trim() || email.trim(),
      email: email.trim(),
      displayName: displayName.trim(),
      username: username.trim() || email.trim(),
      imapHost: imapHost.trim(),
      imapPort: Number(imapPort),
      imapSecurity,
      smtpHost: smtpHost.trim(),
      smtpPort: Number(smtpPort),
      smtpSecurity,
      smtpAuth: oauthMode ? "sameAsIncoming" : smtpAuth,
      smtpUsername: smtpAuth === "separate" && !oauthMode ? smtpUsername.trim() : "",
      acceptInvalidCerts,
      color,
    };
  }

  const ready = $derived(emailOk && !!password && !!imapHost.trim() && !!smtpHost.trim() && smtpSignInReady);
  const saveReady = $derived(!!smtpHost.trim() && Number(smtpPort) > 0 && smtpSignInReady);
  const signInReady = $derived(emailOk && appReady && !!imapHost.trim() && !!smtpHost.trim());

  async function test() {
    testing = true;
    result = null;
    try {
      await api.testAccount(input(), password, smtpSecret());
      result = {
        ok: true,
        text:
          smtpAuth === "none"
            ? "Signed in to the incoming (IMAP) server and reached the outgoing (SMTP) server."
            : "Signed in to both the incoming (IMAP) and outgoing (SMTP) servers.",
      };
    } catch (e) {
      result = { ok: false, text: errText(e) };
      if (!advanced) advanced = true;
    } finally {
      testing = false;
    }
  }

  /** "Sync this account to my other computers", for the account being added. */
  let syncIt = $state(true);

  async function added(acc: Account) {
    await app.refreshAccounts();
    if (syncOn() && syncIt) {
      // Quietly: the account is added either way; the tick can be set again in Options.
      await setSynced("mail", acc.id, true).catch((e) => console.warn("couldn't sync the new account:", e));
    }
    if (onadded) {
      await onadded(acc);
      return;
    }
    const inbox = app.folders.find((f) => f.accountId === acc.id && f.role === "inbox");
    app.dialog = null;
    if (inbox) await app.openFolder(inbox.id);
    app.notify(`${acc.email} was added. Mail will appear as it syncs.`, "info");
  }

  async function add() {
    adding = true;
    result = null;
    try {
      const acc = await api.addAccount(input(), password, smtpSecret());
      await added(acc);
    } catch (e) {
      result = { ok: false, text: errText(e) };
    } finally {
      adding = false;
    }
  }

  // Editing: tests the new outgoing settings, then saves them (and nothing else).
  async function save() {
    if (!editing) return;
    adding = true;
    result = null;
    try {
      const acc = await api.updateOutgoing(
        editing.id,
        {
          smtpHost: smtpHost.trim(),
          smtpPort: Number(smtpPort),
          smtpSecurity,
          smtpAuth,
          smtpUsername: smtpAuth === "separate" ? smtpUsername.trim() : "",
        },
        smtpSecret(),
      );
      smtpPassword = "";
      confirmPassword = "";
      await app.refreshAccounts();
      app.notify(`Outgoing server settings saved for ${acc.email}.`, "info");
      close();
    } catch (e) {
      result = { ok: false, text: errText(e) };
    } finally {
      adding = false;
    }
  }

  async function signIn() {
    if (!provider) return;
    signingIn = true;
    result = null;
    try {
      const acc = await api.addOAuthAccount(input(), provider);
      await added(acc);
    } catch (e) {
      const text = errText(e);
      if (text !== "Sign-in cancelled.") result = { ok: false, text };
    } finally {
      signingIn = false;
    }
  }

  function close() {
    if (signingIn) void api.cancelSignIn();
    if (onback) onback();
    else app.dialog = null;
  }
  onDestroy(() => {
    if (signingIn) void api.cancelSignIn();
  });

  function openSignInApps() {
    if (signingIn) void api.cancelSignIn();
    app.dialog = { kind: "options", tab: "accounts", focus: "signInApps" };
  }

  function onSubmit(e: SubmitEvent) {
    e.preventDefault();
    if (editing) {
      if (saveReady && !adding) void save();
    } else if (oauthMode) {
      if (signInReady && !signingIn) void signIn();
    } else if (ready && !adding) void add();
  }
</script>

{#snippet outgoing()}
  <div class="srv">
    <div class="srv-h">Outgoing mail (SMTP)</div>
    <div class="row3">
      <label class="field host"><span>Server</span><input class="input" bind:value={smtpHost} oninput={() => (touched.smtpHost = true)} /></label>
      <label class="field port"><span>Port</span><input class="input" type="number" bind:value={smtpPort} oninput={() => (touched.smtpPort = true)} /></label>
      <label class="field sec">
        <span>Encryption</span>
        <select class="select" value={smtpSecurity} onchange={(e) => setSmtpSecurity(e.currentTarget.value as Security)}>
          <option value="tls">SSL/TLS</option>
          <option value="startTls">STARTTLS</option>
          <option value="none">None</option>
        </select>
      </label>
    </div>
    {#if !oauthMode}
      <div class="signin">
        <label class="field">
          <span>Outgoing server sign-in</span>
          <select class="select" bind:value={smtpAuth} data-testid="smtp-auth">
            <option value="sameAsIncoming">Same as incoming</option>
            <option value="separate">Use a different username and password</option>
            <option value="none">None</option>
          </select>
        </label>
        {#if smtpAuth === "separate"}
          <div class="row2">
            <label class="field">
              <span>Outgoing user name</span>
              <input class="input" bind:value={smtpUsername} autocomplete="off" data-testid="smtp-username" />
            </label>
            {#if useSavedSmtpPassword}
              <div class="field">
                <span>Outgoing password</span>
                <div class="saved" data-testid="smtp-password-saved">
                  <Icon name="check" size={13} /> Saved
                  <button type="button" class="link-btn" onclick={() => (changingSmtpPassword = true)}>Change…</button>
                </div>
              </div>
            {:else}
              <label class="field">
                <span>Outgoing password</span>
                <input class="input" type="password" bind:value={smtpPassword} autocomplete="new-password" data-testid="smtp-password" />
              </label>
            {/if}
          </div>
          <small class="muted">For a sending service with its own login, such as a fixed user name with an API key as the password. Stored {passwordHome}.</small>
          {#if smtpPasswordSaved && !changingSmtpPassword && !smtpReusable}
            <small class="muted" data-testid="smtp-password-again">The outgoing server changed, so enter its password again.</small>
          {/if}
        {:else if smtpAuth === "none"}
          <small class="muted">Only for servers that take mail without signing in, such as a relay on your own network.</small>
        {:else if confirmNeeded && editing}
          <label class="field">
            <span>Password for {editing.email}</span>
            <input class="input" type="password" bind:value={confirmPassword} autocomplete="current-password" data-testid="confirm-password" />
          </label>
          <small class="muted">
            Mail will be sent through {smtpHost.trim()} with this account's password, so enter it to confirm. It isn't
            changed or saved again.
          </small>
        {/if}
      </div>
    {/if}
  </div>
{/snippet}

<Dialog title={editing ? "Outgoing Server" : firstRun ? "Welcome to OtherLook" : "Add Account"} width={520} onclose={close}>
  <form id="acct" onsubmit={onSubmit}>
    {#if editing}
      <p class="lead">
        How mail from <strong>{editing.email}</strong> is sent. The incoming server, its password and your mail stay as
        they are. The new settings are tested before they're saved.
      </p>
      <div class="adv">{@render outgoing()}</div>
    {:else}
    {#if firstRun}
      <p class="lead">Add your first email account. OtherLook keeps a full copy of your mail on {thisDevice}, so it works offline and searches instantly.</p>
      <p class="lead">
        Already use OtherLook settings sync?
        <button type="button" class="link-btn" onclick={() => (app.dialog = { kind: "syncSetup", mode: "signIn" })}>Sign in to bring your accounts across…</button>
      </p>
      {#if tbFound}
        <p class="lead">
          Already use Thunderbird?
          <button type="button" class="link-btn" onclick={() => (app.dialog = { kind: "thunderbirdImport", firstRun: true })}>Import from Thunderbird…</button>
        </p>
      {/if}
    {/if}
    <div class="grid">
      <label class="field">
        <span>Email address</span>
        <input class="input" type="email" bind:value={email} placeholder="you@example.com" autocomplete="email" data-autofocus disabled={signingIn} />
      </label>
      <label class="field">
        <span>Your name</span>
        <input class="input" bind:value={displayName} placeholder="As people will see it" autocomplete="name" disabled={signingIn} />
      </label>
      {#if oauthMode && preset}
        <div class="oauth" data-testid="oauth-panel">
          <div class="oauth-h">
            <Icon name="account" size={16} />
            {provider === "microsoft" ? "This is a Microsoft 365 or Outlook.com account" : "This is a Google account"}
          </div>
          <p>
            {preset.name} doesn't let mail apps sign in with a password any more. Sign in with {preset.name} in your
            browser instead: OtherLook keeps a sign-in token (stored {passwordHome}), never your password.
          </p>
          {#if !appReady}
            <div class="needs-app" role="note">
              <Icon name="info" size={15} />
              <div>
                <p>
                  First, OtherLook needs a sign-in app that you register with {preset.name} yourself. It's free, takes
                  about ten minutes, and is only done once.
                </p>
                <button type="button" class="link-btn" onclick={openSignInApps}>Set up sign-in apps…</button>
              </div>
            </div>
          {/if}
          {#if signingIn}
            <div class="waiting" role="status"><span class="spinner"></span> Finish signing in in your browser, then come back here.</div>
          {/if}
          <button type="button" class="link-btn small" onclick={() => (usePassword = true)} disabled={signingIn}>Use a password instead</button>
        </div>
      {:else}
        <label class="field">
          <span>Password</span>
          <input class="input" type="password" bind:value={password} autocomplete="current-password" />
          <small class="muted">Stored {passwordHome}.</small>
        </label>
        {#if provider && preset}
          <small class="muted">
            {preset.name} usually refuses passwords from mail apps.
            <button type="button" class="link-btn" onclick={() => (usePassword = false)}>Sign in with {preset.name} instead</button>
          </small>
        {/if}
      {/if}
    </div>

    <button type="button" class="adv-toggle" onclick={() => (advanced = !advanced)} aria-expanded={advanced} disabled={signingIn}>
      <Icon name={advanced ? "chevronDown" : "chevronRight"} size={12} />
      Advanced settings
      {#if !advanced && domain}<span class="muted">{imapHost}, {smtpHost}</span>{/if}
    </button>

    {#if advanced}
      <div class="adv">
        <label class="field wide">
          <span>Account name</span>
          <input class="input" bind:value={name} oninput={() => (touched.name = true)} />
        </label>
        <label class="field wide">
          <span>User name</span>
          <input class="input" bind:value={username} oninput={() => (touched.username = true)} />
        </label>

        <div class="srv">
          <div class="srv-h">Incoming mail (IMAP)</div>
          <div class="row3">
            <label class="field host"><span>Server</span><input class="input" bind:value={imapHost} oninput={() => (touched.imapHost = true)} /></label>
            <label class="field port"><span>Port</span><input class="input" type="number" bind:value={imapPort} oninput={() => (touched.imapPort = true)} /></label>
            <label class="field sec">
              <span>Encryption</span>
              <select class="select" value={imapSecurity} onchange={(e) => setImapSecurity(e.currentTarget.value as Security)}>
                <option value="tls">SSL/TLS</option>
                <option value="startTls">STARTTLS</option>
                <option value="none">None</option>
              </select>
            </label>
          </div>
        </div>
        {@render outgoing()}
        <label class="check wide">
          <input type="checkbox" bind:checked={acceptInvalidCerts} />
          Accept invalid certificates (only for servers you run yourself)
        </label>
      </div>
    {/if}
    {/if}

    {#if !editing}
      <SyncAccountTick kind="mail" bind:checked={syncIt} />
    {/if}

    {#if result}
      <div class="result" class:ok={result.ok} role="status">
        <Icon name={result.ok ? "check" : "warning"} size={16} />
        <span>{result.text}</span>
        {#if !result.ok && needsPlus(result.text)}
          <button class="btn small" type="button" onclick={() => { app.dialog = null; app.backstagePage = "plus"; app.backstage = true; }}>Get OtherLook Plus</button>
        {/if}
      </div>
    {/if}
  </form>

  {#snippet footer()}
    {#if editing}
      <span style="flex:1"></span>
      <button class="btn" type="button" onclick={close} disabled={adding}>Cancel</button>
      <button class="btn primary" type="submit" form="acct" disabled={!saveReady || adding}>
        {#if adding}<span class="spinner"></span> Testing…{:else}Test and save{/if}
      </button>
    {:else if oauthMode}
      {#if signingIn}
        <span class="muted small">Waiting for {preset?.name}…</span>
        <span style="flex:1"></span>
        <button class="btn" type="button" onclick={() => void api.cancelSignIn()}>Cancel sign-in</button>
      {:else}
        <span style="flex:1"></span>
        <button class="btn" type="button" onclick={close}>{firstRun ? "Not now" : "Cancel"}</button>
      {/if}
      <button class="btn primary" type="submit" form="acct" disabled={!signInReady || signingIn}>
        {#if signingIn}<span class="spinner"></span> Signing in…{:else}<Icon name="external" size={14} /> Sign in with {preset?.name}{/if}
      </button>
    {:else}
      <button class="btn" type="button" disabled={!ready || testing || adding} onclick={test}>
        {#if testing}<span class="spinner"></span> Testing…{:else}Test{/if}
      </button>
      <span style="flex:1"></span>
      <button class="btn" type="button" onclick={close}>{firstRun ? "Not now" : "Cancel"}</button>
      <button class="btn primary" type="submit" form="acct" disabled={!ready || adding || testing}>
        {#if adding}<span class="spinner"></span> Adding…{:else}Add{/if}
      </button>
    {/if}
  {/snippet}
</Dialog>

<style>
  .lead {
    margin: 0 0 16px;
    color: var(--fg-2);
    line-height: 1.5;
  }
  .grid {
    display: flex;
    flex-direction: column;
    gap: 14px;
  }
  small {
    font-size: 11.5px;
  }
  .adv-toggle {
    display: flex;
    align-items: center;
    gap: 6px;
    margin: 18px 0 4px -4px;
    padding: 4px;
    border: 0;
    border-radius: var(--r);
    background: none;
    color: var(--accent-text);
    font-weight: 600;
  }
  .adv-toggle .muted {
    font-weight: 400;
    font-size: 12px;
  }
  .adv-toggle:hover {
    background: var(--hover);
  }
  .adv {
    display: flex;
    flex-direction: column;
    gap: 12px;
    padding: 12px 14px 14px;
    border: 1px solid var(--border);
    border-radius: var(--r-lg);
    background: var(--bg-pane);
    margin-top: 6px;
  }
  .srv-h {
    font-weight: 600;
    margin-bottom: 6px;
    color: var(--fg);
  }
  .row3 {
    display: grid;
    grid-template-columns: 1fr 76px 112px;
    gap: 8px;
  }
  /* Phones: narrower port and encryption columns so the row fits. */
  @media (max-width: 700px) {
    .row3 {
      grid-template-columns: minmax(0, 1fr) 64px 92px;
    }
    .row3 :global(.input),
    .row3 :global(.select) {
      min-width: 0;
      width: 100%;
    }
  }
  .signin {
    display: flex;
    flex-direction: column;
    gap: 8px;
    margin-top: 10px;
  }
  .row2 {
    display: grid;
    grid-template-columns: 1fr 1fr;
    gap: 8px;
  }
  @media (max-width: 700px) {
    .row2 {
      grid-template-columns: minmax(0, 1fr);
    }
  }
  .saved {
    display: flex;
    align-items: center;
    gap: 6px;
    min-height: 30px;
    color: var(--fg-2);
  }
  .result {
    display: flex;
    align-items: flex-start;
    gap: 8px;
    margin-top: 16px;
    padding: 9px 12px;
    border-radius: var(--r);
    background: var(--danger-bg);
    color: var(--danger);
    line-height: 1.45;
    user-select: text;
  }
  .result :global(.icon) {
    margin-top: 1px;
  }
  .result.ok {
    background: color-mix(in srgb, var(--success) 12%, var(--bg));
    color: var(--success);
  }
  .oauth {
    display: flex;
    flex-direction: column;
    align-items: flex-start;
    gap: 8px;
    padding: 12px 14px;
    border: 1px solid var(--border);
    border-left: 3px solid var(--accent);
    border-radius: var(--r-lg);
    background: var(--bg-pane);
    line-height: 1.5;
  }
  .oauth p {
    margin: 0;
    color: var(--fg-2);
  }
  .oauth-h {
    display: flex;
    align-items: center;
    gap: 6px;
    font-weight: 600;
  }
  .needs-app {
    display: flex;
    gap: 8px;
    align-items: flex-start;
    padding: 8px 10px;
    border-radius: var(--r);
    background: color-mix(in srgb, var(--accent) 10%, var(--bg));
  }
  .needs-app :global(.icon) {
    margin-top: 3px;
    flex: none;
    color: var(--accent-text);
  }
  .needs-app p {
    margin-bottom: 4px;
  }
  .waiting {
    display: flex;
    align-items: center;
    gap: 8px;
    color: var(--fg);
  }
  .link-btn.small {
    font-size: 12px;
  }
  .small {
    font-size: 12px;
  }
  /* Touch (styles/touch.css): a 48px target for Advanced. */
  :global(:root.touch) .adv-toggle {
    min-height: var(--touch-target);
    gap: 8px;
    padding: 0 8px;
    margin-left: -8px;
  }
  :global(:root.touch) .adv-toggle .muted {
    font-size: var(--touch-text-2);
  }
  /* Phone: the server on a line of its own, port and encryption under it, so 16px text fits. */
  :global(:root.phone) .row3 {
    grid-template-columns: minmax(0, 1fr) minmax(0, 1fr);
    gap: 10px 8px;
  }
  :global(:root.phone) .row3 .host {
    grid-column: 1 / -1;
  }
</style>
