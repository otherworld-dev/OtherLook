<script lang="ts">
  import { thisDevice, ThisDevice } from "../lib/mobile.svelte";
  import * as api from "../lib/api";
  import { app } from "../lib/stores.svelte";
  import { errText } from "../lib/format";
  import { lastLine, refreshStatus, stateLine, startSyncState, sync, syncNow } from "../lib/sync.svelte";
  import type { SyncExclusion } from "../lib/types";
  import Icon from "./Icon.svelte";
  import SyncSignInList from "./SyncSignInList.svelte";

  // File > Office Account > Settings sync: turn it on, see how it is doing, manage it.
  startSyncState();

  const s = $derived(sync.status);
  const signedIn = $derived(!!s?.signedIn);
  const line = $derived(s && signedIn ? stateLine(s) : null);
  const signedOut = $derived(!!s && (s.needsSignIn || s.status.state === "signInAgain"));

  let exclusions = $state<SyncExclusion[]>([]);
  $effect(() => {
    // Re-read after each pass: a pull can add or clear exclusions.
    void s?.lastRun;
    if (!signedIn) {
      exclusions = [];
      return;
    }
    api.syncExclusions().then((x) => (exclusions = x), () => {});
  });

  async function run<T>(what: string, p: Promise<T>) {
    try {
      return await p;
    } catch (e) {
      app.notify(`${what}: ${errText(e)}`);
    }
  }

  const open = (kind: "create" | "signIn" | "choose") => (app.dialog = { kind: "syncSetup", mode: kind, email: s?.email ?? "" });
  const manage = (what: "devices" | "passphrase" | "recoveryKey" | "licence") => (app.dialog = { kind: "syncManage", what });

  async function again(x: SyncExclusion) {
    await run("Couldn't turn sync back on for it", api.syncClearExclusion(x.itemId));
    exclusions = exclusions.filter((e) => e.itemId !== x.itemId);
  }

  function signOut() {
    void run("Couldn't sign out", api.syncSignOut()).then(refreshStatus);
  }

  function deleteData() {
    app.dialog = {
      kind: "confirm",
      title: "Delete Synced Data",
      message:
        "This deletes your synced settings from the sync server and turns sync off on every device. The accounts and settings already on your devices stay as they are. This can't be undone.",
      confirmLabel: "Delete synced data",
      danger: true,
      onConfirm: async () => {
        await run("Couldn't delete the synced data", api.syncDeleteSpace());
        await refreshStatus();
      },
    };
  }

  async function setEnabled(enabled: boolean) {
    await run("Couldn't change settings sync", api.syncSetEnabled(enabled));
    await refreshStatus();
  }
</script>

<div class="row">
  {#if signedIn && s}
    <button class="tile" disabled={sync.running || signedOut || !s.enabled} onclick={() => void run("Couldn't sync", syncNow())}>
      <Icon name="sync" size={32} />
      <span>{sync.running ? "Syncing..." : "Sync now"}</span>
    </button>
    <div class="desc">
      <h2>Settings sync</h2>
      <p class="who">{s.email}{#if s.deviceLabel}<span class="muted">{" · "}{thisDevice} is "{s.deviceLabel}"</span>{/if}</p>
      {#if line}
        <p class="state {line.tone}">
          <Icon name={line.tone === "warn" ? "warning" : "check"} size={14} />
          <b>{line.label}</b>
        </p>
        {#if line.detail}<p class="detail">{line.detail}</p>{/if}
      {/if}
      <p class="last">{lastLine(s)}</p>

      <div class="btns">
        {#if signedOut}
          <button class="btn small primary" onclick={() => open("signIn")}>Sign in</button>
        {:else if s.enabled}
          <button class="btn small" onclick={() => void setEnabled(false)}>Pause here</button>
        {:else}
          <button class="btn small primary" onclick={() => void setEnabled(true)}>Resume</button>
        {/if}
        {#if !signedOut}<button class="btn small" onclick={() => open("choose")}>Choose accounts</button>{/if}
        <button class="btn small" onclick={() => manage("devices")}>Devices</button>
        <button class="btn small" onclick={() => manage("passphrase")}>Change passphrase</button>
        <button class="btn small" onclick={() => manage("recoveryKey")}>New recovery key</button>
        <button class="btn small" onclick={() => manage("licence")}>Licence{s.licence?.linked && s.licence.keyHint ? ` …${s.licence.keyHint}` : ""}</button>
        <button class="btn small" onclick={signOut}>Sign out</button>
        <button class="btn small danger" onclick={deleteData}>Delete synced data</button>
      </div>

      {#if exclusions.length}
        <h3>Not syncing</h3>
        <ul class="ex">
          {#each exclusions as x (x.itemId)}
            <li>
              <span class="xl">{x.label}</span>
              <button class="link-btn" onclick={() => void again(x)}>Sync again</button>
            </li>
          {/each}
        </ul>
      {/if}
      <SyncSignInList />
    </div>
  {:else}
    <button class="tile" onclick={() => open("create")}>
      <Icon name="lock" size={32} />
      <span>Turn on settings sync</span>
    </button>
    <div class="desc">
      <h2>Settings sync</h2>
      <p>Your accounts, passwords and settings, end-to-end encrypted, on all your devices.</p>
      <p class="again">Already use it on another device? <button class="link-btn" onclick={() => open("signIn")}>Sign in</button></p>
    </div>
  {/if}
</div>

<style>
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
    padding: 0 6px;
    text-align: center;
  }
  .tile:hover:not(:disabled) {
    background: var(--hover);
  }
  .tile:disabled {
    opacity: 0.6;
  }
  .desc {
    flex: 1;
    min-width: 0;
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
  .desc h3 {
    margin: 14px 0 4px;
    font-size: 12px;
    font-weight: 600;
    text-transform: uppercase;
    letter-spacing: 0.04em;
    color: var(--fg-3);
  }
  .who {
    color: var(--fg-2) !important;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .state {
    display: flex;
    align-items: center;
    gap: 6px;
    margin-top: 6px !important;
  }
  .state.ok {
    color: var(--success) !important;
  }
  .state.warn {
    color: var(--danger) !important;
  }
  .detail {
    margin-top: 2px !important;
  }
  .last {
    margin-top: 6px !important;
    font-size: 12.5px;
  }
  .btns {
    display: flex;
    flex-wrap: wrap;
    gap: 6px;
    margin-top: 12px;
  }
  .ex {
    list-style: none;
    margin: 0;
    padding: 0;
  }
  .ex li {
    display: flex;
    align-items: center;
    gap: 10px;
    padding: 3px 0;
  }
  .xl {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .again {
    margin-top: 8px !important;
  }
</style>