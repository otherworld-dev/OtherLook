<script lang="ts">
  import { app } from "../lib/stores.svelte";
  import { openUrl } from "../lib/api";
  import { errText } from "../lib/format";
  import { loadVersion, thirdPartyNotices, updates } from "../lib/updates.svelte";
  import logo from "../../../assets/icon.svg";
  import studioLight from "../assets/brand/otherworld-wordmark-on-light.svg";
  import studioDark from "../assets/brand/otherworld-wordmark-on-dark.svg";
  import Dialog from "./Dialog.svelte";
  import Gwyn from "./Gwyn.svelte";
  import Wordmark from "./Wordmark.svelte";

  const WEBSITE = "https://otherworld.dev";
  const year = new Date().getFullYear();

  let notices = $state<string | null>(null);
  let showNotices = $state(false);

  void loadVersion();

  async function toggleNotices() {
    showNotices = !showNotices;
    if (showNotices && notices == null) {
      try {
        notices = await thirdPartyNotices();
      } catch (e) {
        notices = `Couldn't load the notices: ${errText(e)}`;
      }
    }
  }

  function website() {
    openUrl(WEBSITE).catch((e) => app.notify(`Couldn't open the website: ${errText(e)}`));
  }
</script>

<Dialog title="About OtherLook" width={showNotices ? 720 : 460} onclose={() => (app.dialog = null)}>
  <div class="head">
    <img class="logo" src={logo} alt="" width="64" height="64" />
    <div class="title">
      <h3 class="name"><Wordmark size={28} /></h3>
      <div class="muted">Version {updates.version || "..."}</div>
    </div>
    <Gwyn pose="wave" size={60} />
  </div>
  <p>Mail, calendar, contacts and tasks for your own mail server and Nextcloud.</p>
  <div class="studio">
    <span>from</span>
    <img class="ow light" src={studioLight} alt="Otherworld" height="15" />
    <img class="ow dark" src={studioDark} alt="Otherworld" height="15" />
  </div>
  <p class="muted">Copyright © {year} Otherworld Dev Ltd. Free software under the GNU AGPL v3 or later.</p>
  <p>
    <button class="link" onclick={website}>otherworld.dev</button>
  </p>
  <p class="muted small">
    OtherLook is built with open-source software, including Tauri, Rust crates and Svelte, used under their own
    licences.
    <button class="link" onclick={toggleNotices} aria-expanded={showNotices}>
      {showNotices ? "Hide" : "Show"} third-party notices
    </button>
  </p>
  {#if showNotices}
    <!-- svelte-ignore a11y_no_noninteractive_tabindex (a scroll box keyboard users can reach) -->
    <pre class="notices" tabindex="0">{notices ?? "Loading..."}</pre>
  {/if}
  {#snippet footer()}
    <button class="btn primary" onclick={() => (app.dialog = null)} data-autofocus>OK</button>
  {/snippet}
</Dialog>

<style>
  .head {
    display: flex;
    align-items: center;
    gap: 14px;
    margin-bottom: 14px;
  }
  .logo {
    flex: none;
  }
  .title {
    flex: 1;
    min-width: 0;
  }
  .name {
    margin: 0 0 2px;
    font: inherit;
  }
  .studio {
    display: flex;
    align-items: center;
    gap: 6px;
    margin: 14px 0 6px;
    color: var(--fg-3);
    font-size: 12px;
  }
  .ow {
    display: block;
    width: auto;
  }
  .ow.dark,
  :global(:root[data-theme="dark"]) .ow.light {
    display: none;
  }
  :global(:root[data-theme="dark"]) .ow.dark {
    display: block;
  }
  p {
    margin: 0 0 10px;
    line-height: 1.5;
    color: var(--fg-2);
  }
  .small {
    font-size: 12px;
  }
  .link {
    padding: 0;
    border: 0;
    background: none;
    color: var(--accent-text);
    text-decoration: underline;
    font: inherit;
    cursor: pointer;
  }
  .notices {
    max-height: 320px;
    overflow: auto;
    margin: 0;
    padding: 10px;
    border: 1px solid var(--border);
    border-radius: var(--r);
    background: var(--hover);
    font-size: 11px;
    white-space: pre-wrap;
    user-select: text;
  }
  /* Touch (styles/touch.css): the links' tap areas grow round them without moving the text. */
  :global(:root.touch) .link {
    padding: 14px 4px;
    margin: -14px -4px;
  }
  :global(:root.touch) .small {
    font-size: var(--touch-text-2);
  }
</style>
