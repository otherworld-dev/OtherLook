<script lang="ts">
  import { thisDevice, ThisDevice } from "../lib/mobile.svelte";
  import { untrack } from "svelte";
  import * as api from "../lib/api";
  import { app } from "../lib/stores.svelte";
  import { errText } from "../lib/format";
  import { plus } from "../lib/plus.svelte";
  import { deviceLabel, DEFAULT_DEVICE, PASSPHRASE_MIN, refreshStatus, setSynced, sync, syncNow } from "../lib/sync.svelte";
  import Dialog from "./Dialog.svelte";
  import Icon from "./Icon.svelte";
  import RecoveryKey from "./RecoveryKey.svelte";
  import SyncChooseAccounts from "./SyncChooseAccounts.svelte";
  import SyncSignInList from "./SyncSignInList.svelte";

  // "choose" opens straight at picking which accounts to sync (File > Office Account).
  type Mode = "create" | "signIn" | "recover" | "choose";
  let { mode: start = "create", email: startEmail = "" }: { mode?: Mode; email?: string } = $props();

  let mode = $state<Mode>(untrack(() => start));
  let step = $state<"details" | "key" | "choose" | "done">(untrack(() => (start === "choose" ? "choose" : "details")));
  /** Accounts ticked on the choose step, as "mail:3" / "dav:1". */
  let picked = $state<string[]>([]);
  let email = $state(untrack(() => startEmail));
  let passphrase = $state("");
  let again = $state("");
  let device = $state(DEFAULT_DEVICE);
  let licence = $state("");
  plus.ensure();
  let recoveryText = $state("");
  let recoveryKey = $state("");
  /** The space was made but this computer couldn't keep the sign-in: why. */
  let notKept = $state("");
  let saved = $state(false);
  let busy = $state(false);
  let error = $state("");

  const creating = $derived(mode === "create");
  const setting = $derived(mode !== "signIn"); // a new passphrase is being chosen
  const emailOk = $derived(/^\S+@\S+\.\S+$/.test(email.trim()));
  const passOk = $derived(setting ? passphrase.length >= PASSPHRASE_MIN && passphrase === again : !!passphrase);
  const ready = $derived(
    emailOk && passOk && (mode !== "create" || plus.isPlus || !!licence.trim()) && (mode !== "recover" || !!recoveryText.trim()),
  );
  /** Why the button is off, once they've typed enough to be told. */
  const hint = $derived(
    setting && passphrase && passphrase.length < PASSPHRASE_MIN
      ? `Use at least ${PASSPHRASE_MIN} characters.`
      : setting && again && passphrase !== again
        ? "The two passphrases don't match."
        : "",
  );

  function pick(m: Mode) {
    mode = m;
    error = "";
    passphrase = again = "";
  }

  async function submit(e: SubmitEvent) {
    e.preventDefault();
    if (!ready || busy) return;
    busy = true;
    error = "";
    const label = deviceLabel(device);
    try {
      if (mode === "create") {
        const made = await api.syncCreate(email.trim(), passphrase, label, licence.trim());
        recoveryKey = made.recoveryText;
        notKept = made.signInError ?? "";
        step = "key";
      } else if (mode === "recover") {
        await api.syncRecover(email.trim(), recoveryText.trim(), passphrase, label);
        step = "choose";
      } else {
        await api.syncSignIn(email.trim(), passphrase, label);
        step = "choose";
      }
      passphrase = again = "";
      void refreshStatus();
    } catch (e) {
      error = errText(e);
    } finally {
      busy = false;
    }
  }

  /** The key is saved: on to "signed in", or, if this computer couldn't keep the sign-in, to
   *  signing in. */
  function afterKey() {
    if (!notKept) {
      step = "choose";
      return;
    }
    notKept = "";
    pick("signIn");
    step = "details";
  }

  /** Ticks the chosen accounts and syncs them straight away. */
  async function syncChosen() {
    if (busy) return;
    busy = true;
    error = "";
    try {
      for (const key of picked) {
        const [kind, id] = key.split(":");
        await setSynced(kind as "mail" | "dav", Number(id), true);
      }
      if (picked.length) void syncNow();
      afterChoose();
    } catch (e) {
      error = errText(e);
    } finally {
      busy = false;
    }
  }

  const afterChoose = () => (mode === "choose" ? close() : (step = "done"));

  const close = () => (app.dialog = null);
  const title = $derived(
    step === "choose"
      ? "Choose Accounts to Sync"
      : mode === "create"
        ? "Turn On Settings Sync"
        : mode === "recover"
          ? "Recover Settings Sync"
          : "Sign In to Settings Sync",
  );
</script>

<Dialog {title} width={500} onclose={close} closable={step !== "key" || saved}>
  {#if step === "details"}
    <form id="syncsetup" onsubmit={submit}>
      {#if error}
        <div class="infobar" role="alert"><Icon name="warning" size={16} /><span>{error}</span></div>
      {/if}
      <p class="lead">
        {#if mode === "create"}
          Your accounts, passwords and settings, end-to-end encrypted, on all your devices. Only your passphrase can read them, not even Otherworld.
        {:else if mode === "signIn"}
          Sign in with the email and passphrase you chose when you turned on settings sync.
        {:else}
          Enter the recovery key you saved, then choose a new passphrase.
        {/if}
      </p>

      <label class="field">
        <span>Email</span>
        <input class="input" type="email" bind:value={email} autocomplete="email" spellcheck="false" disabled={busy} data-autofocus />
      </label>

      {#if mode === "recover"}
        <label class="field">
          <span>Recovery key</span>
          <textarea class="input" rows="3" bind:value={recoveryText} spellcheck="false" disabled={busy}></textarea>
        </label>
      {/if}

      <label class="field">
        <span>{mode === "recover" ? "New passphrase" : "Passphrase"}</span>
        <input class="input" type="password" bind:value={passphrase} autocomplete={setting ? "new-password" : "current-password"} disabled={busy} />
      </label>
      {#if setting}
        <label class="field">
          <span>Repeat passphrase</span>
          <input class="input" type="password" bind:value={again} autocomplete="new-password" disabled={busy} />
          <small class="hint" class:bad={!!hint}>{hint || `At least ${PASSPHRASE_MIN} characters. A few words in a row is easy to remember and hard to guess.`}</small>
        </label>
      {/if}

      {#if creating && plus.isPlus}
        <p class="hint">Your OtherLook Plus key covers settings sync.</p>
      {:else if creating}
        <label class="field">
          <span>Licence key</span>
          <input class="input" bind:value={licence} autocomplete="off" spellcheck="false" disabled={busy} />
          <small class="hint">Your OtherLook Plus key. Get one in File > OtherLook Plus.</small>
        </label>
      {/if}

      <label class="field">
        <span>Name for {thisDevice}</span>
        <input class="input" bind:value={device} disabled={busy} />
        <small class="hint">Shown in your list of devices.</small>
      </label>

      <div class="alt">
        {#if mode === "create"}
          <button type="button" class="link-btn" onclick={() => pick("signIn")}>I already use settings sync</button>
        {:else}
          <button type="button" class="link-btn" onclick={() => pick("create")}>I am new to settings sync</button>
          {#if mode === "signIn"}
            <button type="button" class="link-btn" onclick={() => pick("recover")}>Forgot your passphrase?</button>
          {:else}
            <button type="button" class="link-btn" onclick={() => pick("signIn")}>I remember my passphrase</button>
          {/if}
        {/if}
      </div>
    </form>
  {:else if step === "key"}
    {#if notKept}
      <div class="infobar" role="alert">
        <Icon name="warning" size={16} />
        <span>Your sync space was made, but {thisDevice} couldn't stay signed in to it ({notKept}). Save the recovery key below, then sign in with your email and passphrase.</span>
      </div>
    {/if}
    <RecoveryKey text={recoveryKey} bind:saved />
  {:else if step === "choose"}
    {#if error}
      <div class="infobar" role="alert"><Icon name="warning" size={16} /><span>{error}</span></div>
    {/if}
    <SyncChooseAccounts bind:picked />
  {:else}
    <div class="ok" role="status"><Icon name="check" size={15} /> Signed in. Your settings are on their way to {thisDevice}.</div>
    {#if sync.status?.deviceLabel}<p class="lead tail">{ThisDevice} is "{sync.status.deviceLabel}".</p>{/if}
    <SyncSignInList />
  {/if}

  {#snippet footer()}
    {#if step === "details"}
      <button class="btn" type="button" onclick={close}>Cancel</button>
      <button class="btn primary" type="submit" form="syncsetup" disabled={!ready || busy}>
        {#if busy}<span class="spinner"></span> {creating ? "Setting up…" : "Signing in…"}{:else}{creating ? "Turn on" : mode === "recover" ? "Recover" : "Sign in"}{/if}
      </button>
    {:else if step === "key"}
      <button class="btn primary" disabled={!saved} onclick={afterKey}>{notKept ? "Sign in" : "Continue"}</button>
    {:else if step === "choose"}
      <button class="btn" type="button" disabled={busy} onclick={afterChoose}>{picked.length ? "Not now" : mode === "choose" ? "Close" : "Skip"}</button>
      <button class="btn primary" disabled={busy || !picked.length} onclick={() => void syncChosen()}>
        {#if busy}<span class="spinner"></span> Saving…{:else}Sync {picked.length === 1 ? "this account" : "these accounts"}{/if}
      </button>
    {:else}
      <button class="btn primary" onclick={close}>Done</button>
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
    margin: 0;
    color: var(--fg-2);
    line-height: 1.5;
  }
  .tail {
    margin-top: 8px;
  }
  .hint {
    font-size: 11.5px;
    color: var(--fg-3);
    line-height: 1.4;
  }
  .hint.bad {
    color: var(--danger);
  }
  .alt {
    display: flex;
    gap: 16px;
    flex-wrap: wrap;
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
