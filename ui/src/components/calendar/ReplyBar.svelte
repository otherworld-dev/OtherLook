<script lang="ts">
  // The organiser's side of a meeting response (an attendee's METHOD:REPLY) in the reading
  // pane, after Outlook's: "Drew Example accepted", with "Update tracking" when the meeting's
  // Tracking tab doesn't show the answer yet. Answers are normally recorded as they arrive
  // (Options > Calendar > Update tracking when responses arrive); one that can't be, such
  // as an answer sent from another address than the attendee's, says why instead.
  //
  // Props:
  //   messageId  The mail message's id. Renders nothing when it carries no response.
  //   shown      Bindable. True while showing a response (the reading pane then leaves out
  //              the .ics attachment it came in).
  import { getEvent, getMeetingReply, trackMeetingReply } from "../../lib/api-dav";
  import { errText } from "../../lib/format";
  import { app } from "../../lib/stores.svelte";
  import type { MeetingReply } from "../../lib/types-dav";
  import Icon from "../Icon.svelte";
  import { cal } from "./cal.svelte";
  import { allDayDate } from "./dates";
  import { inMessageWindow, toMain } from "../../lib/windows";

  let { messageId, shown = $bindable(false) }: { messageId: number; shown?: boolean } = $props();

  let reply = $state.raw<MeetingReply | null>(null);
  let busy = $state(false);

  $effect(() => {
    shown = !!reply;
  });

  /** The message the bar is showing. Kept here rather than read from the prop after an
   *  await: by then the message may have gone from the reading pane (sync, a snooze waking,
   *  an archive) and the prop's getter with it. */
  let current: number | null = null;

  async function load(id: number) {
    try {
      const r = await getMeetingReply(id);
      if (id === current) reply = r;
    } catch (e) {
      if (id === current) {
        reply = null;
        app.notify(`Couldn't read the meeting response: ${errText(e)}`);
      }
    }
  }

  $effect(() => {
    const id = messageId;
    current = id;
    reply = null;
    void load(id);
    return () => {
      if (current === id) current = null;
    };
  });

  const who = $derived(reply ? (reply.attendee.name ?? reply.attendee.email) : "");
  const verb = $derived(
    reply?.attendee.status === "accepted"
      ? "accepted"
      : reply?.attendee.status === "tentative"
        ? "tentatively accepted"
        : reply?.attendee.status === "declined"
          ? "declined"
          : "replied to",
  );
  const kind = $derived(reply?.attendee.status === "accepted" ? "ok" : reply?.attendee.status === "tentative" ? "maybe" : reply?.attendee.status === "declined" ? "no" : "none");
  const when = $derived(
    reply?.recurrenceId
      ? new Date(reply.recurrenceId * 1000).toLocaleString("en-GB", { weekday: "short", day: "numeric", month: "short", year: "numeric", hour: "2-digit", minute: "2-digit" })
      : "",
  );

  async function track() {
    const id = current;
    if (!reply || busy || id == null) return;
    busy = true;
    try {
      const r = await trackMeetingReply(id);
      if (id !== current) return;
      reply = r;
      app.notify(`Tracking updated: ${who} ${verb}.`, "info");
    } catch (e) {
      app.notify(`Couldn't update the tracking: ${errText(e)}`);
      await load(id);
    } finally {
      busy = false;
    }
  }

  /** Opens the meeting on its Tracking tab. */
  async function openMeeting() {
    if (reply?.eventId == null) return;
    if (inMessageWindow) {
      toMain({ kind: "meeting", eventId: reply.eventId }, true).catch((e) => app.notify(`Couldn't open the meeting: ${errText(e)}`));
      return;
    }
    try {
      const ev = await getEvent(reply.eventId, null);
      app.section = "calendar";
      cal.goTo(ev.allDay ? allDayDate(ev.start) : new Date(ev.start * 1000));
      cal.editor = { event: ev, mode: ev.repeat ? "series" : "single", readOnly: cal.isReadOnly(ev.collectionId), tab: "tracking" };
    } catch (e) {
      app.notify(`Couldn't open the meeting: ${errText(e)}`);
    }
  }
</script>

{#if reply}
  <div class="inv" aria-label="Meeting response">
    <div class="acts" role="toolbar" aria-label="Tracking">
      {#if !reply.tracked && !reply.problem}
        <button class="ab" disabled={busy} onclick={track}><Icon name="sync" size={16} /><span>Update tracking</span></button>
        <span class="sep"></span>
      {/if}
      <button class="ab" disabled={reply.eventId == null} onclick={openMeeting}><Icon name="calendar" size={16} /><span>Open Meeting…</span></button>
      {#if busy}<span class="spinner"></span>{/if}
    </div>
    {#if reply.problem}
      <div class="msg warn"><Icon name="warning" size={15} /><span>{reply.problem}</span></div>
    {:else}
      <div class="msg">
        <span class="ico {kind}" aria-hidden="true">
          {#if kind === "ok"}<svg viewBox="0 0 16 16"><path d="M3.5 8.4l3 3 6-6.6" /></svg>
          {:else if kind === "maybe"}<svg viewBox="0 0 16 16"><path d="M5.6 6.1a2.4 2.4 0 1 1 3.4 2.2c-.7.4-1 .8-1 1.5v.4M8 12.3v.1" /></svg>
          {:else if kind === "no"}<svg viewBox="0 0 16 16"><path d="M4.5 4.5l7 7M11.5 4.5l-7 7" /></svg>
          {:else}<svg viewBox="0 0 16 16"><path d="M4.5 8h7" /></svg>{/if}
        </span>
        <span>
          <strong>{who}</strong> {verb}{reply.recurrenceId ? " this occurrence" : ""}.
          {reply.tracked ? "The meeting's tracking shows this response." : "The meeting's tracking doesn't show this response yet."}
        </span>
      </div>
    {/if}
    <dl class="facts">
      <dt>Meeting</dt>
      <dd>{reply.title || "(No title)"}</dd>
      {#if when}
        <dt>Occurrence</dt>
        <dd>{when}</dd>
      {/if}
      <dt>{reply.problem ? "Answers for" : "Attendee"}</dt>
      <dd>{who}{reply.attendee.name ? ` <${reply.attendee.email}>` : ""}</dd>
      {#if reply.comment}
        <dt>Comment</dt>
        <dd class="cm">{reply.comment}</dd>
      {/if}
    </dl>
  </div>
{/if}

<style>
  .inv {
    border: 1px solid var(--border);
    border-radius: var(--r-lg);
    background: var(--bg);
    overflow: hidden;
  }
  .acts {
    display: flex;
    align-items: center;
    gap: 2px;
    padding: 6px 8px;
    background: var(--bg-ribbon);
    border-bottom: 1px solid var(--divider);
  }
  .ab {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    height: 30px;
    padding: 0 10px 0 8px;
    border: 1px solid transparent;
    border-radius: var(--r);
    background: none;
    color: var(--fg);
    font-size: 13px;
  }
  .ab:hover:not(:disabled) {
    background: var(--hover);
    border-color: var(--border);
  }
  .ab:disabled {
    color: var(--fg-disabled);
  }
  .ab.chosen {
    background: var(--accent-soft);
    border-color: color-mix(in srgb, var(--accent) 35%, transparent);
  }
  .ab :global(.icon) {
    color: var(--fg-3);
  }
  .ico {
    width: 18px;
    height: 18px;
    border-radius: 50%;
    display: flex;
    align-items: center;
    justify-content: center;
  }
  .ico svg {
    width: 14px;
    height: 14px;
    fill: none;
    stroke: #fff;
    stroke-width: 1.8;
    stroke-linecap: round;
    stroke-linejoin: round;
  }
  .ico.ok {
    background: var(--success);
  }
  .ico.maybe {
    background: #4f6bed;
  }
  .ico.no {
    background: var(--danger);
  }
  .sep {
    width: 1px;
    height: 20px;
    margin: 0 6px;
    background: var(--border);
  }
  .msg {
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 7px 12px;
    background: var(--accent-tint);
    border-bottom: 1px solid var(--divider);
    color: var(--fg-2);
    font-size: 12.5px;
  }
  .msg :global(.icon) {
    color: var(--accent-text);
    flex: none;
  }
  .msg.warn {
    background: var(--info-bg);
    color: var(--info-fg);
  }
  .msg.warn :global(.icon) {
    color: inherit;
  }
  .facts {
    display: grid;
    grid-template-columns: 84px minmax(0, 1fr);
    gap: 4px 10px;
    margin: 0;
    padding: 9px 12px 11px;
    font-size: 13px;
  }
  dt {
    color: var(--fg-3);
  }
  dd {
    margin: 0;
    color: var(--fg);
    user-select: text;
  }
  .clist {
    display: flex;
    flex-direction: column;
    gap: 2px;
  }
  .cf {
    display: flex;
    align-items: center;
    gap: 7px;
  }
  .sw {
    width: 9px;
    height: 9px;
    border-radius: 2px;
    background: var(--c);
  }
  .ct {
    color: var(--fg-3);
    font-variant-numeric: tabular-nums;
  }
  .ico.none {
    background: var(--fg-4);
  }
  .cm {
    white-space: pre-wrap;
  }
  .spinner {
    margin-left: 6px;
    color: var(--fg-3);
  }
</style>
