<script lang="ts">
  // Outlook's meeting-invitation bar for the reading pane.
  //
  // Props:
  //   messageId   The mail message's id. The bar calls getInvitation(messageId) and renders
  //               nothing when the message carries no invitation (or while loading).
  //   oncalendar  Optional. "Calendar…" was clicked; gets the invitation. Default: switch to
  //               the Calendar's Day view on the meeting's date.
  //   onrespond   Optional. Called after a response is stored, with the response and whether
  //               a reply was sent.
  //   shown       Bindable. True while the bar is showing an invitation (the reading pane then
  //               leaves out the .ics attachment it came in).
  //
  // Shows Accept / Tentative / Decline, each with "Send the response now" or "Don't send a
  // response"; the meeting's time and place; and conflicts or adjacent appointments from
  // listEvents. Once answered it says so, with "Change response" rather than the three
  // buttons. A cancelled meeting (METHOD:CANCEL) offers "Remove from Calendar" instead, and
  // one there's no one to answer (a published event) just "Add to Calendar" or "Remove".
  import { getInvitation, listEvents, respondInvitation } from "../../lib/api-dav";
  import { errText } from "../../lib/format";
  import { app } from "../../lib/stores.svelte";
  import type { EventOccurrence, Invitation } from "../../lib/types-dav";
  import Icon from "../Icon.svelte";
  import { cal } from "./cal.svelte";
  import { allDayDate, fmtTime, fmtWhen, LOCAL_TZ, tzAbbrev } from "./dates";
  import { inMessageWindow, toMain } from "../../lib/windows";

  type Response = "accepted" | "tentative" | "declined";

  let {
    messageId,
    oncalendar,
    onrespond,
    shown = $bindable(false),
  }: {
    messageId: number;
    oncalendar?: (inv: Invitation) => void;
    onrespond?: (response: Response, sent: boolean) => void;
    shown?: boolean;
  } = $props();

  let inv = $state.raw<Invitation | null>(null);
  let conflicts = $state.raw<EventOccurrence[]>([]);
  let adjacent = $state.raw<EventOccurrence[]>([]);
  let busy = $state(false);
  let removed = $state(false);

  $effect(() => {
    shown = !!inv;
  });

  /** The message the bar is showing. Kept here rather than read from the prop after an
   *  await: by then the message may have gone from the reading pane (sync, a snooze waking,
   *  an archive) and the prop's getter with it. */
  let current: number | null = null;

  async function load(id: number) {
    try {
      const i = await getInvitation(id);
      if (id !== current) return;
      inv = i;
      removed = false;
      if (!i) return;
      const { start, end, allDay } = i.event;
      const list = await listEvents(start - 1, end + 1);
      if (id !== current) return;
      const others = list.filter(
        (o) => o.eventId !== i.existingEventId && o.showAs !== "free" && o.myStatus !== "declined" && (!o.allDay || allDay),
      );
      conflicts = others.filter((o) => o.start < end && o.end > start);
      adjacent = others.filter((o) => !conflicts.includes(o) && (o.end === start || o.start === end));
    } catch (e) {
      if (id === current) {
        inv = null;
        app.notify(`Couldn't read the invitation: ${errText(e)}`);
      }
    }
  }

  $effect(() => {
    const id = messageId;
    current = id;
    inv = null;
    conflicts = [];
    adjacent = [];
    void load(id);
    return () => {
      if (current === id) current = null;
    };
  });

  const LABEL: Record<Response, string> = { accepted: "Accepted", tentative: "Tentatively accepted", declined: "Declined" };
  const VERB: Record<Response, string> = { accepted: "Accept", tentative: "Tentative", declined: "Decline" };
  const organiser = $derived(inv?.event.organizer ? (inv.event.organizer.name ?? inv.event.organizer.email) : "the organiser");

  async function respond(response: Response, send: boolean) {
    const id = current;
    if (!inv || busy || id == null) return;
    busy = true;
    try {
      await respondInvitation(id, response, cal.defaultCollectionId, send);
      app.notify(
        `${LABEL[response]}. ${send ? `Your response was sent to ${organiser}.` : "No response was sent."}`,
        "info",
      );
      onrespond?.(response, send);
      await load(id);
    } catch (e) {
      app.notify(`Couldn't respond to the invitation: ${errText(e)}`);
    } finally {
      busy = false;
    }
  }

  function menu(el: HTMLElement, response: Response) {
    app.openMenuAt(el, [
      { label: "Send the response now", icon: "send", action: () => respond(response, true) },
      { label: "Don't send a response", icon: "close", action: () => respond(response, false) },
    ], 220);
  }

  /** "Change response": the other two answers (the current one is ticked and can't be sent
   *  again), each then asking whether to send it. */
  function changeMenu(el: HTMLElement) {
    const items = (["accepted", "tentative", "declined"] as Response[]).map((r) => ({
      label: VERB[r],
      checked: status === r,
      disabled: status === r,
      action: () => setTimeout(() => menu(el, r)),
    }));
    app.openMenuAt(el, items, 180);
  }

  /** A published event: added without a reply, as there's no one to send one to. */
  async function addToCalendar() {
    const id = current;
    if (!inv || busy || id == null) return;
    const title = inv.event.title;
    busy = true;
    try {
      await respondInvitation(id, "accepted", cal.defaultCollectionId, false);
      app.notify(`Added "${title}" to your calendar.`, "info");
      await load(id);
    } catch (e) {
      app.notify(`Couldn't add it to your calendar: ${errText(e)}`);
    } finally {
      busy = false;
    }
  }

  function openCalendar() {
    if (!inv) return;
    if (oncalendar) return oncalendar(inv);
    const e = inv.event;
    const at = e.allDay ? allDayDate(e.start) : new Date(e.start * 1000);
    if (inMessageWindow) {
      toMain({ kind: "calendarDay", at: at.getTime() }, true).catch((err) => app.notify(`Couldn't open the calendar: ${errText(err)}`));
      return;
    }
    app.section = "calendar";
    cal.goTo(at, "day");
  }

  async function removeFromCalendar() {
    const id = current;
    if (!inv?.existingEventId || id == null) return;
    const title = inv.event.title;
    const wasCancelled = cancelled;
    busy = true;
    try {
      // Answering a cancellation removes the meeting without Nextcloud telling anyone.
      await respondInvitation(id, "declined", null, false);
      app.notify(`Removed "${title}" from your calendar.`, "info");
      if (id !== current) return;
      if (wasCancelled) removed = true;
      else await load(id);
    } catch (e) {
      app.notify(`Couldn't remove the meeting: ${errText(e)}`);
    } finally {
      busy = false;
    }
  }

  const when = $derived.by(() => {
    if (!inv) return "";
    const e = inv.event;
    const text = fmtWhen(e);
    if (e.allDay) return text;
    const z = e.timezone ?? LOCAL_TZ;
    return `${text} (${tzAbbrev(new Date(e.start * 1000), z) || z})`;
  });
  const cancelled = $derived(inv?.method.toUpperCase() === "CANCEL");
  const canReply = $derived(inv ? (inv.canReply ?? inv.method.toUpperCase() !== "PUBLISH") : false);
  const status = $derived(inv?.myStatus ?? null);
  const answered = $derived(status === "accepted" || status === "tentative" || status === "declined");
</script>

{#if inv}
  <div class="inv" class:cancelled aria-label="Meeting invitation">
    {#if cancelled}
      <div class="acts">
        <button class="ab" disabled={busy || removed || !inv.existingEventId} onclick={removeFromCalendar}>
          <Icon name="delete" size={16} /><span>Remove from Calendar</span>
        </button>
        <span class="sep"></span>
        <button class="ab" onclick={openCalendar}><Icon name="calendar" size={16} /><span>Calendar…</span></button>
      </div>
      <div class="msg warn">
        <Icon name="warning" size={15} />
        <span>{removed || !inv.existingEventId ? "This meeting was cancelled. It isn't in your calendar." : "This meeting has been cancelled. Remove it from your calendar."}</span>
      </div>
    {:else if !canReply}
      <div class="acts">
        {#if inv.existingEventId}
          <button class="ab" disabled={busy} onclick={removeFromCalendar}><Icon name="delete" size={16} /><span>Remove</span></button>
        {:else}
          <button class="ab" disabled={busy} onclick={addToCalendar}><Icon name="calendar" size={16} /><span>Add to Calendar</span></button>
        {/if}
        <span class="sep"></span>
        <button class="ab" onclick={openCalendar}><Icon name="calendar" size={16} /><span>Calendar…</span></button>
        {#if busy}<span class="spinner"></span>{/if}
      </div>
      <div class="msg" class:warn={conflicts.length > 0}>
        <Icon name={conflicts.length ? "warning" : "info"} size={15} />
        <span>
          {inv.existingEventId ? "This event is in your calendar." : "This event was shared with you; there's no one to reply to."}
          {#if conflicts.length}
            Conflicts with {conflicts.length === 1 ? "another appointment" : `${conflicts.length} appointments`} on your Calendar.
          {:else if adjacent.length}
            Adjacent to another appointment on your Calendar.
          {:else}
            No conflicts.
          {/if}
        </span>
      </div>
    {:else if answered}
      <div class="acts" role="toolbar" aria-label="Respond">
        <button class="ab" disabled={busy} aria-haspopup="menu" onclick={(e) => changeMenu(e.currentTarget)}>
          <Icon name="meeting" size={16} /><span>Change response</span><Icon name="chevronDown" size={11} />
        </button>
        <span class="sep"></span>
        <button class="ab" onclick={openCalendar}><Icon name="calendar" size={16} /><span>Calendar…</span></button>
        {#if busy}<span class="spinner"></span>{/if}
      </div>
      <div class="msg" class:warn={conflicts.length > 0}>
        <span class="ico {status === 'accepted' ? 'ok' : status === 'tentative' ? 'maybe' : 'no'}" aria-hidden="true">
          {#if status === "accepted"}<svg viewBox="0 0 16 16"><path d="M3.5 8.4l3 3 6-6.6" /></svg>
          {:else if status === "tentative"}<svg viewBox="0 0 16 16"><path d="M5.6 6.1a2.4 2.4 0 1 1 3.4 2.2c-.7.4-1 .8-1 1.5v.4M8 12.3v.1" /></svg>
          {:else}<svg viewBox="0 0 16 16"><path d="M4.5 4.5l7 7M11.5 4.5l-7 7" /></svg>{/if}
        </span>
        <span>
          {status === "accepted" ? "You accepted this meeting." : status === "tentative" ? "You tentatively accepted this meeting." : "You declined this meeting."}
          {#if status !== "declined"}
            {#if conflicts.length}
              Conflicts with {conflicts.length === 1 ? "another appointment" : `${conflicts.length} appointments`} on your Calendar.
            {:else if adjacent.length}
              Adjacent to another appointment on your Calendar.
            {/if}
          {/if}
        </span>
      </div>
    {:else}
      <div class="acts" role="toolbar" aria-label="Respond">
        <button class="ab" class:chosen={status === "accepted"} disabled={busy} aria-haspopup="menu" onclick={(e) => menu(e.currentTarget, "accepted")}>
          <span class="ico ok"><svg viewBox="0 0 16 16"><path d="M3.5 8.4l3 3 6-6.6" /></svg></span>
          <span>Accept</span><Icon name="chevronDown" size={11} />
        </button>
        <button class="ab" class:chosen={status === "tentative"} disabled={busy} aria-haspopup="menu" onclick={(e) => menu(e.currentTarget, "tentative")}>
          <span class="ico maybe"><svg viewBox="0 0 16 16"><path d="M5.6 6.1a2.4 2.4 0 1 1 3.4 2.2c-.7.4-1 .8-1 1.5v.4M8 12.3v.1" /></svg></span>
          <span>Tentative</span><Icon name="chevronDown" size={11} />
        </button>
        <button class="ab" class:chosen={status === "declined"} disabled={busy} aria-haspopup="menu" onclick={(e) => menu(e.currentTarget, "declined")}>
          <span class="ico no"><svg viewBox="0 0 16 16"><path d="M4.5 4.5l7 7M11.5 4.5l-7 7" /></svg></span>
          <span>Decline</span><Icon name="chevronDown" size={11} />
        </button>
        <span class="sep"></span>
        <button class="ab" onclick={openCalendar}><Icon name="calendar" size={16} /><span>Calendar…</span></button>
        {#if busy}<span class="spinner"></span>{/if}
      </div>
      <div class="msg" class:warn={conflicts.length > 0}>
        <Icon name={conflicts.length ? "warning" : "info"} size={15} />
        <span>
          Please respond.
          {#if conflicts.length}
            Conflicts with {conflicts.length === 1 ? "another appointment" : `${conflicts.length} appointments`} on your Calendar.
          {:else if adjacent.length}
            Adjacent to another appointment on your Calendar.
          {:else}
            No conflicts.
          {/if}
        </span>
      </div>
    {/if}
    <dl class="facts">
      <dt>When</dt>
      <dd>{when}</dd>
      {#if inv.event.location}
        <dt>Where</dt>
        <dd>{inv.event.location}</dd>
      {/if}
      {#if inv.event.organizer}
        <dt>Organiser</dt>
        <dd>{organiser}</dd>
      {/if}
      {#if !cancelled && status !== "declined" && (conflicts.length || adjacent.length)}
        <dt>{conflicts.length ? "Conflicts" : "Adjacent"}</dt>
        <dd class="clist">
          {#each conflicts.length ? conflicts : adjacent as o (`${o.eventId}:${o.recurrenceId}`)}
            <span class="cf" style="--c:{cal.colorOf(o)}">
              <span class="sw"></span>{o.title || "(No title)"}
              <span class="ct">{o.allDay ? "all day" : `${fmtTime(o.start)} – ${fmtTime(o.end)}`}</span>
            </span>
          {/each}
        </dd>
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
  .spinner {
    margin-left: 6px;
    color: var(--fg-3);
  }
</style>
