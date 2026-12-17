<script lang="ts">
  import { thisDevice } from "../lib/mobile.svelte";
  import * as api from "../lib/api";
  import { app } from "../lib/stores.svelte";
  import { errText } from "../lib/format";
  import { accountProvider, PRESETS } from "../lib/oauth";
  import { signedInHere, sync } from "../lib/sync.svelte";
  import Icon from "./Icon.svelte";

  // Accounts that came across with a Microsoft or Google sign-in: their sign-in can't be
  // synced, so each needs signing in once on this computer (the usual "sign in again" flow).
  const todo = $derived(app.accounts.filter((a) => sync.signIn.includes(a.id)));

  let busy = $state<number | null>(null);
  let error = $state("");

  async function signIn(id: number) {
    busy = id;
    error = "";
    try {
      await api.reauthorizeAccount(id);
      signedInHere(id);
    } catch (e) {
      const text = errText(e);
      if (text !== "Sign-in cancelled.") error = text;
    } finally {
      busy = null;
    }
  }
</script>

{#if todo.length}
  <div class="box">
    <p>These accounts came across, but you need to sign in to each one on {thisDevice}.</p>
    <ul>
      {#each todo as a (a.id)}
        {@const p = accountProvider(a)}
        <li>
          <span class="who">{a.email}{#if p}<span class="muted"> · {PRESETS[p].name}</span>{/if}</span>
          {#if busy === a.id}
            <button class="btn small" type="button" onclick={() => void api.cancelSignIn()}><span class="spinner"></span> Cancel sign-in</button>
          {:else}
            <button class="btn small primary" type="button" disabled={busy != null} onclick={() => void signIn(a.id)}>Sign in</button>
          {/if}
        </li>
      {/each}
    </ul>
    {#if error}<div class="err"><Icon name="warning" size={14} /> {error}</div>{/if}
  </div>
{/if}

<style>
  .box {
    margin-top: 12px;
    padding: 10px 14px;
    border: 1px solid var(--border);
    border-radius: var(--r-lg);
    background: var(--bg-pane);
  }
  p {
    margin: 0 0 6px;
    color: var(--fg-2);
    line-height: 1.5;
  }
  ul {
    list-style: none;
    margin: 0;
    padding: 0;
  }
  li {
    display: flex;
    align-items: center;
    gap: 10px;
    padding: 5px 0;
  }
  .who {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .err {
    display: flex;
    align-items: center;
    gap: 6px;
    margin-top: 6px;
    color: var(--danger);
  }
</style>
