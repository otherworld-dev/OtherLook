<script lang="ts">
  import { onMount } from "svelte";
  import * as api from "../lib/api";
  import { app } from "../lib/stores.svelte";
  import { errText } from "../lib/format";
  import { tbSession as s, resetTbSession, tbGeneration, tbRepairable, tbTickable, type TbRow } from "../lib/tbImport.svelte";
  import type { TbAccount } from "../lib/types";
  import Dialog from "./Dialog.svelte";
  import Icon from "./Icon.svelte";

  let { firstRun = false }: { firstRun?: boolean } = $props();

  let loading = $state(false);
  let scanning = $state(false);
  let importing = $state(false);
  let problem = $state("");
  let unlockError = $state("");
  /** Signature imports for accounts already in OtherLook: "busy", "done" or an error. */
  let sigImport = $state<Record<string, string>>({});

  const accounts = $derived(s.scan?.accounts ?? []);
  const locked = $derived(!!s.scan?.locked && !s.skipped);
  const picked = $derived(accounts.filter((a) => tbTickable(a) && s.rows[a.key]?.checked && s.rows[a.key].state !== "added"));
  const addedCount = $derived(Object.values(s.rows).filter((r) => r.state === "added").length);
  const needsPw = (a: TbAccount) => a.status === "needsPassword";

  onMount(() => {
    if (s.loaded) return; // coming back from Edit
    s.firstRun = firstRun;
    void load();
  });

  // The session is wiped by App.svelte whenever the dialog is left for anything but Edit.

  async function load() {
    const gen = tbGeneration();
    loading = true;
    problem = "";
    try {
      const found = await api.findThunderbirdProfiles();
      if (gen !== tbGeneration()) return;
      s.profiles = found;
      s.loaded = true;
      const def = s.profiles.find((p) => p.isDefault) ?? s.profiles[0];
      if (def) await open(def.path);
    } catch (e) {
      if (gen === tbGeneration()) problem = errText(e);
    } finally {
      if (gen === tbGeneration()) loading = false;
    }
  }

  async function open(path: string) {
    s.profilePath = path;
    s.primary = "";
    s.skipped = false;
    s.scan = null;
    s.rows = {};
    unlockError = "";
    await rescan(null);
  }

  async function rescan(primary: string | null) {
    const gen = tbGeneration();
    scanning = true;
    problem = "";
    try {
      const scan = await api.scanThunderbird(s.profilePath, primary);
      if (gen !== tbGeneration()) return;
      s.scan = scan;
      unlockError = scan.waitSecs
        ? `Too many wrong tries. Wait ${scan.waitSecs} second${scan.waitSecs === 1 ? "" : "s"} and try again.`
        : scan.wrongPassword
          ? "That isn't Thunderbird's primary password."
          : "";
      for (const a of scan.accounts) {
        if (!s.rows[a.key]) s.rows[a.key] = { checked: tbTickable(a), password: "", smtpPassword: "", state: "idle", error: "" };
      }
    } catch (e) {
      if (gen !== tbGeneration()) return;
      s.scan = null;
      problem = errText(e);
    } finally {
      if (gen === tbGeneration()) scanning = false;
    }
  }

  async function browse() {
    problem = "";
    try {
      const gen = tbGeneration();
      const p = await api.pickThunderbirdProfile();
      if (!p || gen !== tbGeneration()) return;
      if (!s.profiles.some((x) => x.path === p.path)) s.profiles = [...s.profiles, p];
      await open(p.path);
    } catch (e) {
      problem = errText(e);
    }
  }

  async function unlock() {
    if (s.primary) await rescan(s.primary);
  }

  function skipPasswords() {
    s.skipped = true;
    s.primary = "";
    unlockError = "";
  }

  async function runOne(a: TbAccount) {
    const gen = tbGeneration();
    const r: TbRow = s.rows[a.key];
    if (needsPw(a) && !a.oauth && !r.password) {
      r.state = "failed";
      r.error = `Enter the password for ${a.input.email}.`;
      return;
    }
    if (a.smtpPasswordMissing && !a.oauth && !r.smtpPassword) {
      r.state = "failed";
      r.error = `Enter the outgoing server password for ${a.input.email}.`;
      return;
    }
    r.state = "adding";
    r.error = "";
    try {
      await api.importThunderbirdAccount(s.profilePath, s.primary || null, a.key, r.password || null, r.smtpPassword || null);
      if (gen !== tbGeneration()) return;
      r.state = "added";
      r.password = "";
      r.smtpPassword = "";
    } catch (e) {
      r.state = "failed";
      r.error = errText(e);
    }
  }

  async function run() {
    importing = true;
    try {
      const gen = tbGeneration();
      for (const a of picked) {
        if (gen !== tbGeneration()) break;
        await runOne(a);
      }
    } finally {
      importing = false;
      await app.refreshAccounts();
    }
  }

  // An account added before: brings only Thunderbird's outgoing server settings across to it.
  async function repair(a: TbAccount) {
    const gen = tbGeneration();
    const r: TbRow = s.rows[a.key];
    if (a.smtpPasswordMissing && !r.smtpPassword) {
      r.state = "failed";
      r.error = `Enter the outgoing server password for ${a.input.email}.`;
      return;
    }
    r.state = "updating";
    r.error = "";
    try {
      await api.repairThunderbirdOutgoing(s.profilePath, s.primary || null, a.key, r.smtpPassword || null);
      if (gen !== tbGeneration()) return;
      r.state = "updated";
      r.smtpPassword = "";
      await app.refreshAccounts();
    } catch (e) {
      if (gen !== tbGeneration()) return;
      r.state = "failed";
      r.error = errText(e);
    }
  }

  function back() {
    app.dialog = { kind: "thunderbirdImport", firstRun: s.firstRun };
  }

  // Opens Add Account with the imported settings filled in. The list and its results stay in
  // the session store, so back() returns to the same screen.
  function edit(a: TbAccount) {
    const path = s.profilePath;
    const existing = app.accounts.find((x) => x.id === a.existingAccountId);
    if (a.status === "alreadyAdded" && existing) {
      // Its outgoing server only, with Thunderbird's settings filled in.
      const { smtpHost, smtpPort, smtpSecurity, smtpAuth, smtpUsername } = a.input;
      app.dialog = { kind: "account", edit: { ...existing, smtpHost, smtpPort, smtpSecurity, smtpAuth, smtpUsername }, onback: back };
      return;
    }
    app.dialog = {
      kind: "account",
      prefill: a.input,
      onback: back,
      onadded: async (acc) => {
        const r = s.rows[a.key];
        r.state = "added";
        r.error = "";
        r.password = "";
        if (a.hasSignature) await api.importThunderbirdSignature(path, a.key, acc.id).catch(() => {});
        back();
      },
    };
  }

  /** Brings in the signature of an account added earlier (before an import fix, say). It
   *  replaces the signature an earlier import made for that account. */
  async function importSignature(a: TbAccount) {
    if (a.existingAccountId == null) return;
    sigImport[a.key] = "busy";
    try {
      await api.importThunderbirdSignature(s.profilePath, a.key, a.existingAccountId);
      sigImport[a.key] = "done";
    } catch (e) {
      sigImport[a.key] = errText(e);
    }
  }

  function close() {
    const welcome = s.firstRun && addedCount === 0 && app.accounts.length === 0;
    if (importing) return;
    resetTbSession();
    app.dialog = welcome ? { kind: "account", firstRun: true } : null;
  }
</script>

<Dialog title="Import from Thunderbird" width={640} onclose={close}>
  <div class="body">
    {#if loading}
      <div class="status"><span class="spinner"></span> Looking for Thunderbird…</div>
    {:else}
      <div class="profile">
        {#if s.profiles.length === 0}
          <p class="muted">No Thunderbird profile was found on this computer.</p>
        {:else if s.profiles.length > 1}
          <label class="field">
            <span>Thunderbird profile</span>
            <select class="select" value={s.profilePath} onchange={(e) => void open(e.currentTarget.value)} disabled={scanning || importing}>
              {#each s.profiles as p (p.path)}
                <option value={p.path}>{p.name}{p.isDefault ? " (default)" : ""}</option>
              {/each}
            </select>
          </label>
        {:else}
          <p class="muted">Profile: <strong>{s.profiles[0].name}</strong></p>
        {/if}
        <button class="btn small" type="button" onclick={browse} disabled={scanning || importing}><Icon name="folderOpen" size={13} /> Browse…</button>
      </div>
    {/if}

    {#if problem}
      <div class="result" role="alert"><Icon name="warning" size={16} /><span>{problem}</span></div>
    {/if}
    {#if scanning}
      <div class="status"><span class="spinner"></span> Reading the profile…</div>
    {/if}

    {#if s.scan && locked}
      <form
        class="unlock"
        onsubmit={(e) => {
          e.preventDefault();
          void unlock();
        }}
      >
        <p>This profile has a primary password. Enter it to bring the saved passwords across, or skip them and type each one in.</p>
        <label class="field">
          <span>Thunderbird primary password</span>
          <input class="input" type="password" bind:value={s.primary} autocomplete="off" data-autofocus />
        </label>
        {#if unlockError}<div class="result" role="alert"><Icon name="warning" size={16} /><span>{unlockError}</span></div>{/if}
        <div class="actions">
          <button class="btn primary" type="submit" disabled={!s.primary || scanning}>Unlock</button>
          <button class="btn" type="button" onclick={skipPasswords} disabled={scanning}>Skip passwords</button>
        </div>
      </form>
    {/if}

    {#if s.scan && !locked}
      {#if accounts.length === 0}
        <p class="muted">This profile has no email accounts to import.</p>
      {:else}
        <ul class="list" aria-label="Thunderbird accounts">
          {#each accounts as a (a.key)}
            {@const r = s.rows[a.key]}
            {@const ok = tbTickable(a)}
            {#if r}
              <li class="acct" class:off={!ok}>
                <label class="check head">
                  <input type="checkbox" bind:checked={r.checked} disabled={!ok || importing || r.state === "added" || r.state === "adding"} />
                  <span class="who">
                    <strong>{a.input.displayName || a.input.name}</strong>
                    <span class="muted">{a.input.email} · {a.input.imapHost}</span>
                  </span>
                </label>
                <div class="state">
                  {#if r.state === "adding" && a.oauth}
                    <span class="spinner"></span> Finish signing in in your browser
                    <button class="btn small" type="button" onclick={() => void api.cancelSignIn()}>Cancel</button>
                  {:else if r.state === "adding"}
                    <span class="spinner"></span> Adding…
                  {:else if r.state === "added"}
                    <span class="ok"><Icon name="check" size={14} /> Added</span>
                  {:else if r.state === "updating"}
                    <span class="spinner"></span> Testing the outgoing server…
                  {:else if r.state === "updated"}
                    <span class="ok"><Icon name="check" size={14} /> Outgoing server updated</span>
                  {:else if a.status === "alreadyAdded"}
                    <span class="muted">Already added</span>
                    {#if a.hasSignature && a.existingAccountId != null}
                      {#if sigImport[a.key] === "done"}
                        <span class="ok"><Icon name="check" size={14} /> Signature imported</span>
                      {:else}
                        <button
                          class="btn small"
                          type="button"
                          title="Brings in this account's Thunderbird signature, replacing one imported before"
                          disabled={sigImport[a.key] === "busy"}
                          onclick={() => void importSignature(a)}>{sigImport[a.key] === "busy" ? "Importing…" : "Import signature"}</button
                        >
                      {/if}
                    {/if}
                  {/if}
                </div>
                {#if a.note && r.state !== "updated"}<div class="note muted">{a.note}</div>{/if}
                {#if sigImport[a.key] && sigImport[a.key] !== "busy" && sigImport[a.key] !== "done"}
                  <div class="note err" role="alert">{sigImport[a.key]}</div>
                {/if}
                {#if needsPw(a) && r.state !== "added"}
                  <label class="field pw">
                    <span>Password for {a.input.email}</span>
                    <input class="input" type="password" bind:value={r.password} autocomplete="off" disabled={importing || r.state === "adding"} />
                  </label>
                {/if}
                {#if (ok || tbRepairable(a)) && a.smtpPasswordMissing && !a.oauth && r.state !== "added" && r.state !== "updated"}
                  <div class="note muted">Thunderbird has no saved password for the outgoing server, so type it here.</div>
                  <label class="field pw">
                    <span>Outgoing server password ({a.input.smtpUsername} on {a.input.smtpHost})</span>
                    <input class="input" type="password" bind:value={r.smtpPassword} autocomplete="off" disabled={importing || r.state === "adding" || r.state === "updating"} />
                  </label>
                {/if}
                {#if tbRepairable(a) && r.state !== "updated"}
                  <div class="repair">
                    <button class="btn small" type="button" onclick={() => void repair(a)} disabled={importing || r.state === "updating"} data-testid="tb-repair">
                      <Icon name="send" size={13} /> Already added: update outgoing server settings
                    </button>
                    <span class="muted small">Only how mail is sent changes; incoming mail and its password stay as they are.</span>
                  </div>
                {/if}
                {#if r.state === "failed"}
                  <div class="result" role="alert">
                    <Icon name="warning" size={16} />
                    <span>{r.error}</span>
                    <button class="btn small" type="button" onclick={() => edit(a)} disabled={importing}>Edit…</button>
                  </div>
                {/if}
              </li>
            {/if}
          {/each}
        </ul>
        {#each s.scan.notes as n, i (i)}<p class="muted small">{n}</p>{/each}
      {/if}
    {/if}
  </div>

  {#snippet footer()}
    <span class="muted small">{addedCount > 0 ? `${addedCount} added` : ""}</span>
    <span style="flex:1"></span>
    <button class="btn" type="button" onclick={close} disabled={importing}>{addedCount > 0 ? "Done" : "Close"}</button>
    {#if s.scan && !locked}
      <button class="btn primary" type="button" onclick={run} disabled={importing || picked.length === 0}>
        {#if importing}<span class="spinner"></span> Importing…{:else}Import{picked.length ? ` ${picked.length}` : ""}{/if}
      </button>
    {/if}
  {/snippet}
</Dialog>

<style>
  .body { display: flex; flex-direction: column; gap: 14px; }
  .profile { display: flex; align-items: flex-end; gap: 10px; }
  .profile .field { flex: 1; }
  .profile p { flex: 1; margin: 0; }
  .status { display: flex; align-items: center; gap: 8px; color: var(--fg-2); }
  .unlock {
    display: flex;
    flex-direction: column;
    gap: 10px;
    padding: 12px 14px;
    border: 1px solid var(--border);
    border-left: 3px solid var(--accent);
    border-radius: var(--r-lg);
    background: var(--bg-pane);
  }
  .unlock p { margin: 0; color: var(--fg-2); line-height: 1.5; }
  .actions { display: flex; gap: 8px; }
  .list { list-style: none; margin: 0; padding: 0; display: flex; flex-direction: column; gap: 8px; }
  .acct {
    display: grid;
    grid-template-columns: 1fr auto;
    gap: 6px 10px;
    padding: 10px 12px;
    border: 1px solid var(--border);
    border-radius: var(--r-lg);
    background: var(--bg-pane);
  }
  .acct.off { opacity: 0.8; }
  .head { align-items: flex-start; min-width: 0; }
  .who { display: flex; flex-direction: column; min-width: 0; overflow-wrap: anywhere; }
  .state { display: flex; align-items: center; gap: 6px; font-size: 12px; }
  .ok { display: inline-flex; align-items: center; gap: 4px; color: var(--success); }
  .note, .pw, .repair, .acct .result { grid-column: 1 / -1; }
  .repair { display: flex; flex-wrap: wrap; align-items: center; gap: 4px 10px; padding-left: 23px; }
  .note { font-size: 12px; padding-left: 23px; }
  .note.err { color: var(--danger); }
  .pw { padding-left: 23px; }
  .result {
    display: flex;
    align-items: flex-start;
    gap: 8px;
    padding: 9px 12px;
    border-radius: var(--r);
    background: var(--danger-bg);
    color: var(--danger);
    line-height: 1.45;
    user-select: text;
  }
  .result span { flex: 1; }
  .small { font-size: 12px; }
</style>
