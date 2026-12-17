<script lang="ts">
  import { app } from "../lib/stores.svelte";
  import Dialog from "./Dialog.svelte";
  import Icon from "./Icon.svelte";

  const BUTTONS: [string, string, string, string][] = [
    ["newEmail", "mailNew", "New Email", "New"],
    ["newItems", "newItems", "New Items", "New"],
    ["delete", "delete", "Delete", "Delete"],
    ["archive", "archive", "Archive", "Delete"],
    ["junk", "junk", "Junk", "Delete"],
    ["reply", "reply", "Reply", "Respond"],
    ["replyAll", "replyAll", "Reply All", "Respond"],
    ["forward", "forward", "Forward", "Respond"],
    ["move", "move", "Move", "Move"],
    ["snooze", "snooze", "Snooze", "Snooze"],
    ["unread", "unread", "Unread/Read", "Tags"],
    ["flag", "flag", "Follow Up", "Tags"],
    ["findPeople", "search", "Search People", "Find"],
    ["sendReceive", "sendReceive", "Send/Receive All Folders", "Send/Receive"],
  ];

  // svelte-ignore state_referenced_locally
  let hidden = $state(new Set(app.ribbonHidden));

  function toggle(id: string) {
    const s = new Set(hidden);
    if (s.has(id)) s.delete(id);
    else s.add(id);
    hidden = s;
  }

  function save() {
    app.setSetting("ribbon.hidden", JSON.stringify([...hidden]));
    app.dialog = null;
  }
</script>

<Dialog title="Customise the Ribbon" width={440} onclose={() => (app.dialog = null)}>
  <p class="lead">Choose which buttons appear on the Home tab.</p>
  <div class="list">
    {#each BUTTONS as [id, icon, label, group], i}
      {#if i === 0 || BUTTONS[i - 1][3] !== group}<div class="g">{group}</div>{/if}
      <label class="row">
        <input type="checkbox" checked={!hidden.has(id)} onchange={() => toggle(id)} />
        <Icon name={icon} size={16} />
        <span>{label}</span>
      </label>
    {/each}
  </div>
  {#snippet footer()}
    <button class="btn" onclick={() => (hidden = new Set())}>Reset</button>
    <span style="flex:1"></span>
    <button class="btn" onclick={() => (app.dialog = null)}>Cancel</button>
    <button class="btn primary" onclick={save}>OK</button>
  {/snippet}
</Dialog>

<style>
  .lead {
    margin: 0 0 10px;
    color: var(--fg-2);
  }
  .list {
    border: 1px solid var(--border);
    border-radius: var(--r-lg);
    max-height: 380px;
    overflow: auto;
    padding: 4px 0 6px;
  }
  .g {
    padding: 8px 12px 2px;
    font-size: 12px;
    font-weight: 600;
    color: var(--fg-3);
  }
  .row {
    display: flex;
    align-items: center;
    gap: 10px;
    height: 30px;
    padding: 0 12px;
  }
  .row:hover {
    background: var(--hover);
  }
  .row input {
    accent-color: var(--accent);
    width: 15px;
    height: 15px;
    margin: 0;
  }
  .row :global(.icon) {
    color: var(--fg-2);
  }
</style>
