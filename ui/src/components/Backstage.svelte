<script lang="ts">
  import { inTauri } from "../lib/api";
  import { app } from "../lib/stores.svelte";
  import { errText, initials, personaColor } from "../lib/format";
  import { davState } from "../lib/dav.svelte";
  import {
    checkForUpdates,
    installsItself,
    loadVersion,
    restartToUpdate,
    setUpdateMode,
    updateChannel,
    updateMode,
    updates,
    type UpdateMode,
  } from "../lib/updates.svelte";
  import { isAndroid } from "../lib/mobile.svelte";
  import Icon from "./Icon.svelte";
  import SyncSettings from "./SyncSettings.svelte";
  import { plus } from "../lib/plus.svelte";
  import { openUrl } from "../lib/api";

  let page = $state<"info" | "add" | "account" | "plus">(app.backstagePage ?? "info");
  app.backstagePage = null;
  plus.ensure();

  // OtherLook Plus page
  let plusKey = $state("");
  let plusBusy = $state(false);
  let plusError = $state("");

  async function unlockPlus() {
    if (!plusKey.trim() || plusBusy) return;
    plusBusy = true;
    plusError = "";
    try {
      await plus.unlock(plusKey);
      plusKey = "";
      app.notify("OtherLook Plus is unlocked. Thank you!", "info");
    } catch (e) {
      plusError = errText(e);
    } finally {
      plusBusy = false;
    }
  }

  async function removePlus() {
    plusBusy = true;
    try {
      await plus.remove();
    } catch (e) {
      plusError = errText(e);
    } finally {
      plusBusy = false;
    }
  }

  async function checkPlus() {
    plusBusy = true;
    plusError = "";
    try {
      await plus.refresh();
    } catch (e) {
      plusError = errText(e);
    } finally {
      plusBusy = false;
    }
  }

  const plusStatusText = $derived.by(() => {
    const v = plus.view;
    if (!v || v.status === "none") return "";
    const key = v.keyHint ? `Key ending ${v.keyHint}` : "Your key";
    switch (v.status) {
      case "active":
        return v.isPlus ? `${key} is active.` : `${key} needs checking again. Connect to the internet and choose Check now.`;
      case "paused":
        return `${key} is on hold while the payment is retried. Plus features are paused until it goes through.`;
      case "ended":
        return `The subscription for ${v.keyHint ? `the key ending ${v.keyHint}` : "your key"} has ended. Renew it, or paste a new key.`;
      case "notEntitled":
        return `${key} doesn't include OtherLook Plus.`;
      case "invalid":
        return `${key} isn't recognised any more.`;
    }
  });
  void loadVersion();
  davState.ensure();

  function close() {
    app.backstage = false;
  }

  function addAccount(kind: "account" | "nextcloud" | "thunderbirdImport") {
    close();
    app.dialog = { kind };
  }

  function options(tab?: "general" | "accounts") {
    close();
    app.dialog = { kind: "options", tab };
  }

  async function exit() {
    if (!inTauri) {
      close();
      app.notify("Close the browser tab to exit the preview.", "info");
      return;
    }
    try {
      const { getCurrentWindow } = await import("@tauri-apps/api/window");
      await getCurrentWindow().close();
    } catch (e) {
      app.notify(`Couldn't close OtherLook: ${errText(e)}`);
    }
  }

  function onKey(e: KeyboardEvent) {
    if (e.key === "Escape") {
      e.preventDefault();
      e.stopPropagation();
      close();
    }
  }

  /** What the updates row says before (or instead of) a check's result. */
  const updateBlurb = $derived(
    installsItself()
      ? "Updates download in the background and install by themselves when you close OtherLook, or while it's idle. It then opens again where you were."
      : updateMode() === "off"
        ? "OtherLook doesn't check for updates by itself. Choose Check for updates to look now."
        : "Updates download in the background. You choose when to restart and install them.",
  );

  const unread = (id: number) => app.folders.filter((f) => f.accountId === id && f.role === "inbox").reduce((n, f) => n + f.unread, 0);
</script>

<!-- svelte-ignore a11y_no_noninteractive_tabindex -->
<div class="stage" role="dialog" aria-modal="true" aria-label="File" tabindex="0" onkeydown={onKey}>
  <nav>
    <button class="back" title="Back (Esc)" onclick={close}><Icon name="back" size={20} /></button>
    <button class="item" class:on={page === "info"} onclick={() => (page = "info")}>Info</button>
    <button class="item" class:on={page === "add"} onclick={() => (page = "add")}>Add Account</button>
    <button class="item" class:on={page === "account"} onclick={() => (page = "account")}>Office Account</button>
    <button class="item" class:on={page === "plus"} onclick={() => (page = "plus")}>OtherLook Plus</button>
    <button class="item" onclick={() => options()}>Options</button>
    <div class="grow"></div>
    <button class="item" onclick={exit}>Exit</button>
  </nav>
  <main>
    {#if page === "account"}
    <h1>Office Account</h1>
    <h2 class="sub">Product Information</h2>
    <p class="product">OtherLook <span class="muted">Version {updates.version}</span></p>
    <p class="muted">Copyright © {new Date().getFullYear()} Otherworld Dev Ltd</p>
    {#if isAndroid}
      <!-- The updater is desktop only; the Android app updates through its app store. -->
      <p class="muted">Updates come through the app store.</p>
    {:else}
    <div class="row">
      {#if updates.ready}
        <button class="tile" disabled={updates.installing} onclick={() => void restartToUpdate()}>
          <Icon name="download" size={32} />
          <span>{installsItself() ? "Restart now" : "Restart to update"}</span>
        </button>
      {:else}
        <button class="tile" disabled={updates.checking} onclick={() => void checkForUpdates(true)}>
          <Icon name="sync" size={32} />
          <span>{updates.checking ? "Checking..." : "Check for updates"}</span>
        </button>
      {/if}
      <div class="desc">
        <h2>OtherLook Updates</h2>
        <p>{updates.status || updateBlurb}</p>
        <label class="check">
          Updates
          <select
            class="select"
            value={updateMode()}
            onchange={(e) => setUpdateMode(e.currentTarget.value as UpdateMode)}
          >
            <option value="auto">Install automatically (recommended)</option>
            <option value="ask">Download and ask me</option>
            <option value="off">Don't check</option>
          </select>
        </label>
        <label class="check">
          Update channel
          <select
            class="select"
            value={updateChannel()}
            onchange={(e) => app.setSetting("updates.channel", e.currentTarget.value)}
          >
            <option value="stable">Stable</option>
            <option value="beta">Beta (early releases, may have rough edges)</option>
          </select>
        </label>
      </div>
    </div>
    {/if}
    <SyncSettings />
    <div class="row">
      <button class="tile" onclick={() => { close(); app.dialog = { kind: "about" }; }}>
        <Icon name="info" size={32} />
        <span>About OtherLook</span>
      </button>
      <div class="desc">
        <h2>About OtherLook</h2>
        <p>Version, copyright and the licences of the open-source software OtherLook uses.</p>
      </div>
    </div>
    {:else if page === "plus"}
    <h1>OtherLook Plus</h1>
    {#if plus.isPlus}
      <p class="lead unlocked"><Icon name="check" size={16} /> Plus is unlocked on this computer.</p>
    {:else}
      <p class="lead">OtherLook is free. Plus adds the extras below for £2.50 a month or £24 a year.</p>
    {/if}
    <ul class="perks">
      <li><b>Settings sync.</b> Your accounts, signatures and settings on every computer you use, end-to-end encrypted.</li>
      <li><b>Claude integration.</b> Let Claude search, sort and draft your mail, calendar and tasks on this computer. OtherLook never sends mail by itself.</li>
      <li><b>More mail accounts.</b> Free covers {plus.view?.freeMailAccounts ?? 3}; Plus has no limit.</li>
      <li><b>Advanced mail rules</b>, coming soon.</li>
    </ul>
    {#if !plus.isPlus && plus.view}
      <div class="row">
        <button class="tile" onclick={() => void openUrl(plus.view!.checkoutYearly)}>
          <Icon name="external" size={32} />
          <span>Buy yearly</span>
        </button>
        <div class="desc">
          <h2>£24 a year</h2>
          <p>Two months free compared with monthly. Your key arrives by email straight away.</p>
          <button class="btn small" onclick={() => void openUrl(plus.view!.checkoutMonthly)}>Or £2.50 a month</button>
        </div>
      </div>
    {/if}
    {#if plusStatusText}<p class="plusstate" class:bad={!plus.isPlus}>{plusStatusText}</p>{/if}
    <form class="keyform" onsubmit={(e) => { e.preventDefault(); void unlockPlus(); }}>
      <label class="field">
        <span>{plus.view?.keyHint ? "Use a different key" : "Already have a key?"}</span>
        <input class="input" bind:value={plusKey} placeholder="Paste your OtherLook Plus key" autocomplete="off" spellcheck="false" disabled={plusBusy} />
      </label>
      <button class="btn primary" type="submit" disabled={plusBusy || !plusKey.trim()}>{plusBusy ? "Checking..." : "Unlock"}</button>
    </form>
    {#if plusError}<p class="plusstate bad" role="alert">{plusError}</p>{/if}
    {#if plus.view?.keyHint}
      <p class="keyactions">
        <button class="btn small" disabled={plusBusy} onclick={() => void checkPlus()}>Check now</button>
        <button class="btn small" disabled={plusBusy} onclick={() => void removePlus()}>Remove key from this computer</button>
      </p>
      <p class="muted small">The same key turns on settings sync. Manage or cancel your subscription from the link in your key email.</p>
    {/if}
    {:else if page === "add"}
    <h1>Add Account</h1>
    <p class="lead">What would you like to add?</p>
    <div class="row">
      <button class="tile" onclick={() => addAccount("account")}>
        <Icon name="mailNew" size={32} />
        <span>Email account</span>
      </button>
      <div class="desc">
        <h2>Email account</h2>
        <p>Any IMAP and SMTP mailbox. OtherLook keeps a full copy of your mail, so it works offline and searches instantly.</p>
      </div>
    </div>
    <div class="row">
      <button class="tile" onclick={() => addAccount("nextcloud")}>
        <Icon name="cloud" size={32} />
        <span>Nextcloud</span>
      </button>
      <div class="desc">
        <h2>Nextcloud (contacts, calendar and tasks)</h2>
        <p>Sync People, Calendar and Tasks with your Nextcloud, both ways. You sign in through your browser.</p>
      </div>
    </div>
    {#if !isAndroid}
    <div class="row">
      <button class="tile" onclick={() => addAccount("thunderbirdImport")}>
        <Icon name="download" size={32} />
        <span>Import from Thunderbird</span>
      </button>
      <div class="desc">
        <h2>Import from Thunderbird</h2>
        <p>Bring your email accounts, servers and signatures across from a Thunderbird profile on this computer.</p>
      </div>
    </div>
    {/if}
    {:else}
    <h1>Account Information</h1>
    {#if app.accounts.length}
      <h2 class="group">Email <span class="count">{app.accounts.length}</span></h2>
      <ul class="list">
        {#each app.accounts as a (a.id)}
          {@const n = unread(a.id)}
          <li>
            <button class="acct" title="Account settings" onclick={() => options("accounts")}>
              <span class="avatar" style="width:30px;height:30px;font-size:12px;background:{a.color ?? personaColor(a.email)}">{initials(a.name, a.email)}</span>
              <span class="ci">
                <span class="cn">{a.name}</span>
                <span class="muted small">{a.name === a.email ? a.imapHost : `${a.email} · ${a.imapHost}`}</span>
              </span>
              {#if n}<span class="un">{n} unread</span>{/if}
            </button>
          </li>
        {/each}
      </ul>
    {/if}
    {#if davState.accounts.length}
      <h2 class="group">Nextcloud</h2>
      <ul class="list">
        {#each davState.accounts as a (a.id)}
          {@const books = davState.addressBooks.filter((c) => c.davAccountId === a.id).length}
          {@const cals = davState.collections.filter((c) => c.davAccountId === a.id && c.kind === "calendar").length}
          <li>
            <button class="acct" title="Account settings" onclick={() => options("accounts")}>
              <span class="avatar nc" style="width:30px;height:30px"><Icon name="cloud" size={16} /></span>
              <span class="ci">
                <span class="cn">{a.name}</span>
                <span class="muted small">{a.username} · {books} {books === 1 ? "address book" : "address books"}, {cals} {cals === 1 ? "calendar" : "calendars"}</span>
              </span>
            </button>
          </li>
        {/each}
      </ul>
    {/if}
    <div class="row">
      <button class="tile" onclick={() => (page = "add")}>
        <Icon name="personAdd" size={32} />
        <span>Add Account</span>
      </button>
      <div class="desc">
        <h2>Add another account</h2>
        <p>Connect an IMAP and SMTP mailbox, or your Nextcloud for contacts, calendars and tasks.</p>
      </div>
    </div>
    <div class="row">
      <button class="tile" onclick={() => options("accounts")}>
        <Icon name="settings" size={32} />
        <span>Account Settings</span>
      </button>
      <div class="desc">
        <h2>Account settings</h2>
        <p>Change servers, remove an account, and manage signatures and templates.</p>
      </div>
    </div>
    {/if}
    <p class="about">OtherLook {updates.version} by Otherworld Dev</p>
  </main>
</div>

<style>
  .stage {
    position: fixed;
    inset: 0;
    z-index: 800;
    display: flex;
    background: var(--bg);
    outline: none;
    animation: slide 0.16s cubic-bezier(0.2, 0.8, 0.3, 1);
  }
  @keyframes slide {
    from {
      opacity: 0;
      transform: translateX(-12px);
    }
  }
  nav {
    width: 200px;
    flex: none;
    display: flex;
    flex-direction: column;
    background: var(--strip);
    color: var(--strip-fg);
    padding: 10px 0 14px;
  }
  .back {
    width: 44px;
    height: 44px;
    margin: 0 0 16px 10px;
    border: 0;
    border-radius: 50%;
    background: none;
    color: inherit;
    display: flex;
    align-items: center;
    justify-content: center;
    --icon-accent: currentColor;
  }
  .back:hover {
    background: var(--strip-hover);
  }
  .item {
    height: 40px;
    padding: 0 24px;
    border: 0;
    background: none;
    color: inherit;
    text-align: left;
    font-size: 14px;
  }
  .item:hover {
    background: var(--strip-hover);
  }
  .item.on {
    background: rgba(255, 255, 255, 0.18);
    font-weight: 600;
  }
  .grow {
    flex: 1;
  }
  main {
    flex: 1;
    overflow: auto;
    padding: 36px 48px;
    max-width: 900px;
  }
  h1 {
    margin: 0 0 22px;
    font-size: 26px;
    font-weight: 400;
    letter-spacing: -0.01em;
  }
  .group {
    margin: 0 0 6px;
    font-size: 12px;
    font-weight: 600;
    text-transform: uppercase;
    letter-spacing: 0.04em;
    color: var(--fg-3);
  }
  .count {
    margin-left: 4px;
    font-weight: 400;
    color: var(--fg-4);
  }
  .list {
    list-style: none;
    margin: 0 0 22px;
    padding: 0;
    max-width: 640px;
    border: 1px solid var(--border);
    border-radius: var(--r-lg);
    overflow: hidden;
  }
  .list li + li {
    border-top: 1px solid var(--divider);
  }
  .acct {
    width: 100%;
    display: flex;
    align-items: center;
    gap: 12px;
    padding: 7px 14px;
    border: 0;
    background: none;
    color: inherit;
    text-align: left;
  }
  .acct:hover {
    background: var(--hover);
  }
  .ci {
    flex: 1;
    min-width: 0;
    display: flex;
    flex-direction: column;
  }
  .ci > span {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .cn {
    font-weight: 600;
  }
  .small {
    font-size: 12px;
  }
  .un {
    color: var(--accent-text);
    font-weight: 600;
    font-size: 12.5px;
  }
  .row {
    display: flex;
    gap: 20px;
    padding: 18px 0;
    border-top: 1px solid var(--divider);
    max-width: 640px;
  }
  .tile {
    width: 96px;
    height: 88px;
    flex: none;
    border: 1px solid var(--border);
    border-radius: var(--r-lg);
    background: var(--bg);
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    gap: 6px;
    font-size: 12px;
  }
  .tile:hover {
    background: var(--hover);
  }
  .desc h2 {
    margin: 4px 0 6px;
    font-size: 15px;
    font-weight: 600;
  }
  .desc p {
    margin: 0;
    color: var(--fg-3);
    line-height: 1.5;
  }
  .sub {
    margin: 0 0 8px;
    font-size: 15px;
    font-weight: 600;
  }
  .product {
    margin: 0 0 4px;
    font-size: 18px;
  }
  .product .muted {
    margin-left: 8px;
    font-size: 13px;
  }
  .check {
    display: flex;
    align-items: center;
    gap: 6px;
    margin-top: 10px;
  }
  .tile:disabled {
    opacity: 0.6;
  }
  .unlocked {
    display: flex;
    align-items: center;
    gap: 6px;
  }
  .perks {
    margin: 0 0 22px;
    padding-left: 20px;
    line-height: 1.6;
    max-width: 640px;
  }
  .plusstate {
    margin: 0 0 14px;
  }
  .plusstate.bad {
    color: var(--danger, #c4314b);
  }
  .keyform {
    display: flex;
    align-items: flex-end;
    gap: 10px;
    margin: 6px 0 10px;
    max-width: 560px;
  }
  .keyform .field {
    flex: 1;
    display: flex;
    flex-direction: column;
    gap: 4px;
  }
  .keyactions {
    display: flex;
    gap: 8px;
    margin: 8px 0;
  }
  .lead {
    margin: -8px 0 10px;
    color: var(--fg-3);
  }
  .nc {
    background: var(--accent-soft);
    color: var(--accent-text);
  }
  .about {
    margin-top: 30px;
    color: var(--fg-4);
    font-size: 12px;
  }
  :global([data-theme="dark"]) nav {
    background: #1a3a5c;
  }
</style>
