<script lang="ts">
  import { onDestroy } from "svelte";
  import * as api from "../lib/api";
  import * as dav from "../lib/api-dav";
  import { app } from "../lib/stores.svelte";
  import { passwordHome } from "../lib/mobile.svelte";
  import { davState, normaliseServerUrl } from "../lib/dav.svelte";
  import type { DavAccountInput, LoginFlow } from "../lib/types-dav";
  import { errText } from "../lib/format";
  import Dialog from "./Dialog.svelte";
  import Icon from "./Icon.svelte";
  import SyncAccountTick from "./SyncAccountTick.svelte";
  import { setSynced, syncOn } from "../lib/sync.svelte";

  type Phase = "idle" | "starting" | "waiting" | "testing" | "adding";

  let server = $state("");
  let mode = $state<"signin" | "password">("signin");
  let username = $state("");
  let password = $state("");
  let advanced = $state(false);
  let acceptInvalidCerts = $state(false);
  let syncIt = $state(true);

  let phase = $state<Phase>("idle");
  let error = $state("");
  let tested = $state("");
  let flow = $state<LoginFlow | null>(null);

  const url = $derived(normaliseServerUrl(server));
  const host = $derived.by(() => {
    try {
      return url ? new URL(url).host : "";
    } catch {
      return "";
    }
  });
  const busy = $derived(phase !== "idle");
  const urlOk = $derived(!!host && /^https?:\/\//i.test(url));
  const pwReady = $derived(urlOk && !!username.trim() && !!password);

  // Polling stops when cancelled, finished or the dialog closes.
  let pollGen = 0;
  let pollTimer: ReturnType<typeof setTimeout> | null = null;
  function stopPolling() {
    pollGen++;
    if (pollTimer) clearTimeout(pollTimer);
    pollTimer = null;
  }
  onDestroy(stopPolling);

  function input(user: string, serverUrl = url): DavAccountInput {
    return { name: host, serverUrl, username: user.trim(), acceptInvalidCerts };
  }

  /** The server Login Flow reports, unless it's on another host (or scheme) than the one typed
   *  (a server behind a proxy often reports its internal name): then the typed address is kept. */
  function loginServer(returned: string): string {
    const r = normaliseServerUrl(returned);
    try {
      return r && new URL(r).origin === new URL(url).origin ? r : url;
    } catch {
      return url;
    }
  }

  async function signIn() {
    if (!urlOk || busy) return;
    error = "";
    tested = "";
    phase = "starting";
    try {
      // The tick box covers the sign-in route too: the start and every poll.
      flow = await dav.startLoginFlow(url, acceptInvalidCerts);
      phase = "waiting";
      const gen = ++pollGen;
      const tick = async () => {
        if (gen !== pollGen || !flow) return;
        try {
          const res = await dav.pollLoginFlow(flow);
          if (gen !== pollGen) return;
          if (res) {
            stopPolling();
            await add(input(res.username, loginServer(res.serverUrl)), res.appPassword);
            return;
          }
        } catch (e) {
          if (gen !== pollGen) return;
          stopPolling();
          fail(e);
          phase = "idle";
          return;
        }
        pollTimer = setTimeout(tick, 2000);
      };
      pollTimer = setTimeout(tick, 2000);
    } catch (e) {
      fail(e);
      phase = "idle";
    }
  }

  /** A certificate refusal points at the tick box, so show it. */
  function fail(e: unknown) {
    error = errText(e);
    if (/certificate/i.test(error)) advanced = true;
  }

  function cancelSignIn() {
    stopPolling();
    flow = null;
    phase = "idle";
  }

  async function test() {
    if (!pwReady || busy) return;
    error = "";
    tested = "";
    phase = "testing";
    try {
      await dav.testDavAccount(input(username), password);
      tested = `Signed in to ${host} as ${username.trim()}.`;
    } catch (e) {
      fail(e);
    } finally {
      phase = "idle";
    }
  }

  async function add(inp: DavAccountInput, pw: string) {
    error = "";
    phase = "adding";
    try {
      const acc = await dav.addDavAccount(inp, pw);
      if (syncOn() && syncIt) {
        await setSynced("dav", acc.id, true).catch((e) => console.warn("couldn't sync the new account:", e));
      }
      await davState.refresh();
      davState.touched();
      app.dialog = null;
      app.notify(`${acc.name} is connected. Contacts, calendars and tasks appear as they sync.`, "info");
    } catch (e) {
      error = errText(e);
      phase = "idle";
      flow = null;
    }
  }

  function onSubmit(e: SubmitEvent) {
    e.preventDefault();
    if (mode === "signin") void signIn();
    else if (pwReady && !busy) void add(input(username), password);
  }

  function close() {
    stopPolling();
    app.dialog = null;
  }
</script>

<Dialog title="Add a Nextcloud Account" width={540} onclose={close}>
  <form id="ncacct" onsubmit={onSubmit}>
    {#if error}
      <div class="infobar" role="alert">
        <Icon name="warning" size={16} />
        <span>{error}</span>
        <button type="button" class="x" title="Dismiss" onclick={() => (error = "")}><Icon name="close" size={13} /></button>
      </div>
    {/if}

    <div class="intro">
      <span class="logo" aria-hidden="true"><Icon name="cloud" size={26} /></span>
      <p>Sync your contacts, calendars and tasks with Nextcloud, both ways. Your mail stays with your email accounts.</p>
    </div>

    <label class="field">
      <span>Server address</span>
      <input
        class="input"
        bind:value={server}
        placeholder="cloud.example.org"
        autocomplete="url"
        spellcheck="false"
        disabled={busy}
        data-autofocus
      />
      <small class="muted hint">
        {#if host && url !== server.trim()}Connects to <b>{url}</b>{:else}The address you use to open Nextcloud in a browser.{/if}
      </small>
    </label>

    {#if mode === "signin"}
      {#if phase === "waiting" || phase === "starting" || (phase === "adding" && flow)}
        <div class="waiting" role="status" aria-live="polite">
          <span class="spinner"></span>
          <div class="wt">
            {#if phase === "starting"}
              <b>Contacting {host}…</b>
            {:else if phase === "adding"}
              <b>Signed in. Setting up your account…</b>
            {:else}
              <b>Waiting for you to sign in in your browser…</b>
              <span class="muted">Log in to Nextcloud on the page that opened and choose <i>Grant access</i>.</span>
              {#if flow}
                <button type="button" class="link-btn" onclick={() => flow && void api.openUrl(flow.loginUrl).catch((e) => (error = errText(e)))}>
                  Didn't see it? Open the sign-in page again
                </button>
              {/if}
            {/if}
          </div>
        </div>
      {/if}
      {#if !busy}
        <button type="button" class="link-btn alt" onclick={() => ((mode = "password"), (error = ""))}>Use an app password instead</button>
      {/if}
    {:else}
      <div class="pw">
        <label class="field">
          <span>User name</span>
          <input class="input" bind:value={username} autocomplete="username" spellcheck="false" disabled={busy} />
        </label>
        <label class="field">
          <span>App password</span>
          <input class="input" type="password" bind:value={password} autocomplete="off" disabled={busy} />
        </label>
        <small class="muted wide">
          Create one in Nextcloud under Settings → Security → Devices &amp; sessions. It's stored {passwordHome}.
        </small>
      </div>
      {#if tested}
        <div class="ok" role="status"><Icon name="check" size={15} /> {tested}</div>
      {/if}
      {#if !busy}
        <button type="button" class="link-btn alt" onclick={() => ((mode = "signin"), (error = ""), (tested = ""))}>Sign in with your browser instead</button>
      {/if}
    {/if}

    <button type="button" class="adv-toggle" onclick={() => (advanced = !advanced)} aria-expanded={advanced}>
      <Icon name={advanced ? "chevronDown" : "chevronRight"} size={12} />
      Advanced
    </button>
    {#if advanced}
      <div class="adv">
        <label class="check">
          <input type="checkbox" bind:checked={acceptInvalidCerts} disabled={busy} />
          Accept invalid certificates (only for servers you run yourself)
        </label>
      </div>
    {/if}
    <SyncAccountTick kind="dav" bind:checked={syncIt} />
  </form>

  {#snippet footer()}
    {#if mode === "password"}
      <button class="btn" type="button" disabled={!pwReady || busy} onclick={test}>
        {#if phase === "testing"}<span class="spinner"></span> Testing…{:else}Test{/if}
      </button>
      <span style="flex:1"></span>
      <button class="btn" type="button" onclick={close}>Cancel</button>
      <button class="btn primary" type="submit" form="ncacct" disabled={!pwReady || busy}>
        {#if phase === "adding"}<span class="spinner"></span> Adding…{:else}Add{/if}
      </button>
    {:else if phase === "waiting" || phase === "starting"}
      <button class="btn" type="button" onclick={cancelSignIn} data-autofocus>Cancel</button>
    {:else}
      <button class="btn" type="button" onclick={close}>Cancel</button>
      <button class="btn primary" type="submit" form="ncacct" disabled={!urlOk || busy}>
        {#if phase === "adding"}<span class="spinner"></span> Adding…{:else}<Icon name="cloud" size={15} /> Sign in with Nextcloud{/if}
      </button>
    {/if}
  {/snippet}
</Dialog>

<style>
  form {
    display: flex;
    flex-direction: column;
    gap: 14px;
  }
  .infobar {
    display: flex;
    align-items: flex-start;
    gap: 10px;
    padding: 8px 6px 8px 12px;
    border: 1px solid var(--info-border);
    border-radius: var(--r);
    background: var(--info-bg);
    color: var(--info-fg);
    line-height: 1.45;
    user-select: text;
    animation: drop 0.14s ease-out;
  }
  .infobar span {
    flex: 1;
  }
  .infobar :global(.icon) {
    margin-top: 1px;
  }
  @keyframes drop {
    from {
      opacity: 0;
      transform: translateY(-4px);
    }
  }
  .x {
    width: 22px;
    height: 22px;
    border: 0;
    border-radius: var(--r);
    background: none;
    color: inherit;
    display: flex;
    align-items: center;
    justify-content: center;
  }
  .x:hover {
    background: rgba(0, 0, 0, 0.07);
  }
  .intro {
    display: flex;
    align-items: center;
    gap: 14px;
  }
  .logo {
    width: 44px;
    height: 44px;
    flex: none;
    border-radius: 50%;
    background: var(--accent-soft);
    color: var(--accent-text);
    display: flex;
    align-items: center;
    justify-content: center;
  }
  .intro p {
    margin: 0;
    color: var(--fg-2);
    line-height: 1.5;
  }
  .hint {
    font-size: 11.5px;
  }
  .hint b {
    font-weight: 600;
    color: var(--fg-2);
  }
  .waiting {
    display: flex;
    gap: 12px;
    align-items: flex-start;
    padding: 12px 14px;
    border: 1px solid color-mix(in srgb, var(--accent) 30%, var(--border));
    border-radius: var(--r-lg);
    background: var(--accent-tint);
  }
  .waiting .spinner {
    margin-top: 2px;
    color: var(--accent-text);
  }
  .wt {
    display: flex;
    flex-direction: column;
    align-items: flex-start;
    gap: 4px;
    line-height: 1.45;
  }
  .wt b {
    font-weight: 600;
  }
  .wt .link-btn {
    margin-top: 2px;
  }
  .alt {
    align-self: flex-start;
  }
  .pw {
    display: grid;
    grid-template-columns: 1fr 1fr;
    gap: 12px;
  }
  .pw .wide {
    grid-column: 1 / -1;
    font-size: 11.5px;
    line-height: 1.45;
  }
  .ok {
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 8px 12px;
    border-radius: var(--r);
    background: color-mix(in srgb, var(--success) 12%, var(--bg));
    color: var(--success);
  }
  .adv-toggle {
    display: flex;
    align-items: center;
    gap: 6px;
    margin: 2px 0 -6px -4px;
    padding: 4px;
    align-self: flex-start;
    border: 0;
    border-radius: var(--r);
    background: none;
    color: var(--accent-text);
    font-weight: 600;
  }
  .adv-toggle:hover {
    background: var(--hover);
  }
  .adv {
    padding: 10px 14px;
    border: 1px solid var(--border);
    border-radius: var(--r-lg);
    background: var(--bg-pane);
  }
  /* Touch (styles/touch.css): a 48px target for Advanced. */
  :global(:root.touch) .adv-toggle {
    min-height: var(--touch-target);
    gap: 8px;
    padding: 0 8px;
    margin-left: -8px;
  }
</style>
