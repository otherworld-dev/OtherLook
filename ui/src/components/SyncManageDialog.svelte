<script lang="ts">
  import { ThisDevice } from "../lib/mobile.svelte";
  import { untrack } from "svelte";
  import * as api from "../lib/api";
  import { app } from "../lib/stores.svelte";
  import { errText } from "../lib/format";
  import { PASSPHRASE_MIN, refreshStatus, sync } from "../lib/sync.svelte";
  import type { SyncDevice } from "../lib/types";
  import Dialog from "./Dialog.svelte";
  import Icon from "./Icon.svelte";
  import RecoveryKey from "./RecoveryKey.svelte";

  // The smaller jobs of File > Office Account > Settings sync, one dialog each.
  let { what }: { what: "devices" | "passphrase" | "recoveryKey" | "licence" } = $props();

  let busy = $state(false);
  let error = $state("");
  let done = $state(false);

  // Devices
  let devices = $state<SyncDevice[] | null>(null);
  if (untrack(() => what) === "devices") {
    api.syncDevices().then((d) => (devices = d), (e) => (error = errText(e)));
  }
  async function revoke(d: SyncDevice) {
    busy = true;
    error = "";
    try {
      await api.syncRevokeDevice(d.id);
      devices = (devices ?? []).filter((x) => x.id !== d.id);
    } catch (e) {
      error = errText(e);
    } finally {
      busy = false;
    }
  }
  const seen = (iso: string) => {
    const t = Date.parse(iso);
    return Number.isNaN(t) ? "" : new Date(t).toLocaleString(undefined, { day: "numeric", month: "short", hour: "2-digit", minute: "2-digit" });
  };

  // Change passphrase, new recovery key
  let current = $state("");
  let next = $state("");
  let again = $state("");
  let newKey = $state("");
  let saved = $state(false);
  const passOk = $derived(!!current && next.length >= PASSPHRASE_MIN && next === again);

  async function changePassphrase(e: SubmitEvent) {
    e.preventDefault();
    if (!passOk || busy) return;
    busy = true;
    error = "";
    try {
      await api.syncChangePassphrase(current, next);
      current = next = again = "";
      done = true;
    } catch (err) {
      error = errText(err);
    } finally {
      busy = false;
    }
  }

  async function makeKey(e: SubmitEvent) {
    e.preventDefault();
    if (!current || busy) return;
    busy = true;
    error = "";
    try {
      newKey = await api.syncNewRecoveryKey(current);
      current = "";
    } catch (err) {
      error = errText(err);
    } finally {
      busy = false;
    }
  }

  // Licence
  let licence = $state("");
  async function link(e: SubmitEvent) {
    e.preventDefault();
    if (!licence.trim() || busy) return;
    busy = true;
    error = "";
    try {
      await api.syncLinkLicence(licence.trim());
      await refreshStatus();
      done = true;
    } catch (err) {
      error = errText(err);
    } finally {
      busy = false;
    }
  }

  const close = () => (app.dialog = null);
  const titles = { devices: "Your Computers", passphrase: "Change Passphrase", recoveryKey: "New Recovery Key", licence: "Licence" };
  const hint = $derived(
    next && next.length < PASSPHRASE_MIN ? `Use at least ${PASSPHRASE_MIN} characters.` : again && next !== again ? "The two passphrases don't match." : "",
  );
</script>

<Dialog title={titles[what]} width={480} onclose={close} closable={!(what === "recoveryKey" && newKey && !saved)}>
  {#if error}
    <div class="infobar" role="alert"><Icon name="warning" size={16} /><span>{error}</span></div>
  {/if}

  {#if what === "devices"}
    {#if devices === null}
      <p class="lead"><span class="spinner"></span> Loading…</p>
    {:else}
      <p class="lead">Computers signed in to your settings sync. Signing one out stops it syncing until it signs in again.</p>
      <ul class="devs">
        {#each devices as d (d.id)}
          <li>
            <span class="dn">{d.deviceLabel}{#if d.current} <span class="tag">{ThisDevice}</span>{/if}</span>
            <span class="muted small">Last seen {seen(d.lastSeenAt)}</span>
            {#if !d.current}
              <button class="btn small danger" disabled={busy} onclick={() => void revoke(d)}>Sign out</button>
            {/if}
          </li>
        {/each}
      </ul>
    {/if}
  {:else if what === "passphrase"}
    {#if done}
      <div class="ok" role="status"><Icon name="check" size={15} /> Passphrase changed. Your other devices will ask for the new one.</div>
    {:else}
      <form id="syncmanage" onsubmit={changePassphrase}>
        <label class="field"><span>Current passphrase</span><input class="input" type="password" bind:value={current} autocomplete="current-password" disabled={busy} data-autofocus /></label>
        <label class="field"><span>New passphrase</span><input class="input" type="password" bind:value={next} autocomplete="new-password" disabled={busy} /></label>
        <label class="field">
          <span>Repeat new passphrase</span>
          <input class="input" type="password" bind:value={again} autocomplete="new-password" disabled={busy} />
          <small class="hint" class:bad={!!hint}>{hint || `At least ${PASSPHRASE_MIN} characters.`}</small>
        </label>
      </form>
    {/if}
  {:else if what === "recoveryKey"}
    {#if newKey}
      <RecoveryKey text={newKey} bind:saved />
    {:else}
      <form id="syncmanage" onsubmit={makeKey}>
        <p class="lead">A new recovery key replaces the old one, which stops working. Enter your passphrase to make one.</p>
        <label class="field"><span>Passphrase</span><input class="input" type="password" bind:value={current} autocomplete="current-password" disabled={busy} data-autofocus /></label>
      </form>
    {/if}
  {:else if done}
    <div class="ok" role="status"><Icon name="check" size={15} /> Licence added.</div>
  {:else}
    <form id="syncmanage" onsubmit={link}>
      <p class="lead">
        {#if sync.status?.licence?.linked}Licence ending {sync.status.licence.keyHint} is linked. Paste a different key to replace it.{:else}Paste your licence key to keep settings sync going.{/if}
      </p>
      <label class="field"><span>Licence key</span><input class="input" bind:value={licence} autocomplete="off" spellcheck="false" disabled={busy} data-autofocus /></label>
    </form>
  {/if}

  {#snippet footer()}
    {#if what === "devices" || done || (what === "recoveryKey" && newKey)}
      <button class="btn primary" disabled={what === "recoveryKey" && !saved} onclick={close}>Done</button>
    {:else}
      <button class="btn" type="button" onclick={close}>Cancel</button>
      <button
        class="btn primary"
        type="submit"
        form="syncmanage"
        disabled={busy || (what === "passphrase" ? !passOk : what === "recoveryKey" ? !current : !licence.trim())}
      >
        {#if busy}<span class="spinner"></span> Working…{:else}{what === "passphrase" ? "Change passphrase" : what === "recoveryKey" ? "Make new key" : "Link licence"}{/if}
      </button>
    {/if}
  {/snippet}
</Dialog>

<style>
  form {
    display: flex;
    flex-direction: column;
    gap: 12px;
  }
  .lead {
    margin: 0 0 12px;
    color: var(--fg-2);
    line-height: 1.5;
  }
  form .lead {
    margin: 0;
  }
  .hint {
    font-size: 11.5px;
    color: var(--fg-3);
  }
  .hint.bad {
    color: var(--danger);
  }
  .devs {
    list-style: none;
    margin: 0;
    padding: 0;
    border: 1px solid var(--border);
    border-radius: var(--r-lg);
  }
  .devs li {
    display: flex;
    align-items: center;
    gap: 12px;
    padding: 9px 14px;
  }
  .devs li + li {
    border-top: 1px solid var(--divider);
  }
  .dn {
    flex: 1;
    min-width: 0;
    font-weight: 600;
  }
  .tag {
    margin-left: 6px;
    font-weight: 400;
    font-size: 12px;
    color: var(--accent-text);
  }
  .small {
    font-size: 12px;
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
</style>