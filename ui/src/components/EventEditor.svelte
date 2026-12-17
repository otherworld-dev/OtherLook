<script lang="ts">
  // The appointment and meeting window, after Outlook's: a title bar, a small ribbon (Save &
  // Close or Send, Delete or Cancel Meeting, Show As, Reminder, Recurrence, calendar), then
  // for a meeting the user organises From, To and Optional, then subject, location, start /
  // end with All day and the notes. A meeting the user organises also has a Tracking tab
  // with everyone's response. A meeting someone else organises stays theirs: only the
  // reminder and Show As can change.
  import { onMount } from "svelte";
  import { isValidEmail } from "../lib/compose";
  import { app } from "../lib/stores.svelte";
  import type { Address } from "../lib/types";
  import type { Attendee, AttendeeStatus, CalEvent, EditScope, MeetingNotify, Reminder, Repeat } from "../lib/types-dav";
  import Dialog from "./Dialog.svelte";
  import Icon from "./Icon.svelte";
  import RecipientField from "./RecipientField.svelte";
  import { cal, isMeeting as meetingOf, type EditorState } from "./calendar/cal.svelte";
  import {
    addDays, allDayDate, allDayValue, atMinutes, DAY_CODES, DAY_NAMES, fmtMinutes, LOCAL_TZ, minutesOf, parseHm,
    parseYmd, tzAbbrev, unix, ymd,
  } from "./calendar/dates";
  import RecurrenceDialog from "./calendar/RecurrenceDialog.svelte";
  import ExtraReminders from "./calendar/ExtraReminders.svelte";

  let { editor }: { editor: EditorState } = $props();

  // svelte-ignore state_referenced_locally
  const ev0: CalEvent = $state.snapshot(editor.event) as CalEvent;
  // svelte-ignore state_referenced_locally
  const mode = editor.mode;
  // svelte-ignore state_referenced_locally
  const readOnly = editor.readOnly;
  // svelte-ignore state_referenced_locally
  const startTab = editor.tab ?? "main";
  // svelte-ignore state_referenced_locally
  const askedForMeeting = !!editor.meeting;
  const isNew = mode === "new";
  const isMeeting = meetingOf(ev0);
  /** The user organises it (or is making it): everything can change, and saving asks
   *  whether to send the attendees an update. OtherLook mails them itself. */
  const organising = !readOnly && (askedForMeeting || (isMeeting && cal.isOrganiser(ev0)));
  /** Shown as a meeting (attendees), not an appointment. */
  const meeting = isMeeting || organising;
  /** A meeting someone else organises: its time, title, place and notes are theirs (changing
   *  them would send updates to everyone), so only the reminder and Show As can change. */
  const locked = readOnly || (isMeeting && !organising);

  const s0 = ev0.allDay ? allDayDate(ev0.start) : new Date(ev0.start * 1000);
  const e0 = ev0.allDay ? addDays(allDayDate(ev0.end), -1) : new Date(ev0.end * 1000);

  let title = $state(ev0.title);
  let location = $state(ev0.location);
  let description = $state(ev0.description);
  let allDay = $state(ev0.allDay);
  let sDate = $state(ymd(s0));
  let eDate = $state(ymd(e0 < s0 ? s0 : e0));
  let sTime = $state(ev0.allDay ? fmtMinutes(cal.workStart) : fmtMinutes(minutesOf(s0)));
  let eTime = $state(ev0.allDay ? fmtMinutes(cal.workStart + 30) : fmtMinutes(minutesOf(new Date(ev0.end * 1000))));
  let showAs = $state(ev0.showAs || "busy");
  const reminder0 = ev0.reminders.length ? ev0.reminders[0] : -1;
  let reminder = $state(reminder0);
  let collectionId = $state(ev0.collectionId);
  let repeat = $state<Repeat | null>(ev0.repeat ? { ...ev0.repeat, byDay: [...ev0.repeat.byDay] } : null);
  // d1031: reminders at a set time and e-mail ones; custom dates (RDATE) are read-only.
  let extra = $state<Reminder[]>((ev0.extraReminders ?? []).map((r) => ({ ...r })));
  const customDates = !!ev0.repeat?.customDates?.length;
  // svelte-ignore state_referenced_locally
  let recurrenceOpen = $state(!!editor.openRecurrence && mode !== "occurrence" && !locked);
  let askSave = $state(false);
  // svelte-ignore state_referenced_locally
  let error = $state<string | null>(editor.error ?? null);
  // svelte-ignore state_referenced_locally
  const retrying = !!editor.retry;
  let saving = $state(false);
  let titleEl = $state<HTMLInputElement | null>(null);
  let win = $state<HTMLDivElement | null>(null);
  let tab = $state<"main" | "tracking">(startTab);

  // ---- People (meetings the user organises) ----------------------------------------

  const orgEmail = (ev0.organizer?.email ?? "").trim().toLowerCase();
  const people0 = ev0.attendees.filter((a) => a.email.trim().toLowerCase() !== orgEmail);
  const isOptional = (a: Attendee) => a.role.toUpperCase() === "OPT-PARTICIPANT";
  const addr = (a: Attendee): Address => ({ name: a.name, email: a.email });
  let required = $state<Address[]>(people0.filter((a) => !isOptional(a)).map(addr));
  let optional = $state<Address[]>(people0.filter(isOptional).map(addr));
  let toField = $state<RecipientField | null>(null);
  let optField = $state<RecipientField | null>(null);
  /** The From account: the organiser's own for an existing meeting, else the one matching
   *  the calendar's Nextcloud account, else the first. */
  let accountId = $state<number | null>(cal.accountForOrganiser(ev0.organizer?.email) ?? cal.defaultAccountFor(ev0.collectionId));
  /** An existing meeting goes out from its organiser's account; only a new one can choose. */
  const fromFixed = !isNew && cal.accountForOrganiser(ev0.organizer?.email) != null;
  const fromAccount = $derived(app.accounts.find((a) => a.id === accountId) ?? null);
  const statusOf = new Map(ev0.attendees.map((a) => [a.email.trim().toLowerCase(), a.status]));

  /** The attendees as the To and Optional lines have them, answers kept. */
  function attendeeList(): Attendee[] {
    const one = (a: Address, role: string): Attendee => ({
      name: a.name,
      email: a.email.trim(),
      status: statusOf.get(a.email.trim().toLowerCase()) ?? "needsAction",
      role,
    });
    return [...required.map((a) => one(a, "REQ-PARTICIPANT")), ...optional.map((a) => one(a, "OPT-PARTICIPANT"))];
  }

  const REMINDERS: [number, string][] = [
    [-1, "None"],
    [0, "0 minutes"],
    [5, "5 minutes"],
    [15, "15 minutes"],
    [30, "30 minutes"],
    [60, "1 hour"],
    [1440, "1 day"],
    [10080, "1 week"],
    [-2, "At a specific time…"],
  ];
  const SHOW_AS: [string, string][] = [
    ["free", "Free"],
    ["tentative", "Tentative"],
    ["busy", "Busy"],
    ["oof", "Out of Office"],
  ];
  const reminderOptions = $derived(REMINDERS.some(([v]) => v === reminder) ? REMINDERS : [...REMINDERS, [reminder, `${reminder} minutes`] as [number, string]]);

  const collection = $derived(cal.colById.get(collectionId));
  const pickable = $derived.by(() => {
    const w = cal.writableCollections;
    return w.some((c) => c.id === collectionId) ? w : collection ? [collection, ...w] : w;
  });

  /** The dropdown shows only the first reminder; the others are kept. Choosing "None"
   *  removes the first one, and only that one. */
  function reminderList(): number[] {
    if (reminder === reminder0) return [...ev0.reminders];
    const rest = ev0.reminders.slice(1);
    return reminder < 0 ? rest : [reminder, ...rest.filter((r) => r !== reminder)];
  }

  /** "At a specific time…": a reminder at a set time (15 minutes before the start to begin
   *  with); the Reminder box keeps what it had. */
  function pickReminder(e: Event & { currentTarget: HTMLSelectElement }) {
    const v = Number(e.currentTarget.value);
    if (v !== -2) return void (reminder = v);
    e.currentTarget.value = String(reminder);
    const b = build();
    const start = typeof b === "string" ? ev0.start : b.start;
    extra = [...extra, { kind: "display", minutesBefore: null, at: start - 15 * 60 }];
  }

  /** The extra reminders to send: untouched (absent) when the engine didn't send any. */
  function extraList(): Reminder[] | null | undefined {
    return ev0.extraReminders === undefined && !extra.length ? ev0.extraReminders : ($state.snapshot(extra) as Reminder[]);
  }

  /** The event as the form describes it, or an error message. */
  function build(): CalEvent | string {
    // Exactly as it came for someone else's meeting, apart from what's only the user's own.
    if (locked && isMeeting) return { ...ev0, reminders: reminderList(), extraReminders: extraList(), showAs };
    const sd = parseYmd(sDate);
    const ed = parseYmd(eDate);
    if (!sd || !ed) return "Enter a start and an end date.";
    let start: number;
    let end: number;
    if (allDay) {
      start = allDayValue(sd);
      end = allDayValue(addDays(ed, 1));
      if (end <= start) return "The end date you entered occurs before the start date.";
    } else {
      start = unix(atMinutes(sd, parseHm(sTime, 0)));
      end = unix(atMinutes(ed, parseHm(eTime, 0)));
      if (end < start) return "The end time you entered occurs before the start time.";
    }
    const from = fromAccount;
    return {
      ...ev0,
      title: title.trim(),
      location: location.trim(),
      description,
      start,
      end,
      allDay,
      timezone: allDay ? null : (ev0.timezone ?? LOCAL_TZ),
      repeat: mode === "occurrence" ? null : ($state.snapshot(repeat) as Repeat | null),
      reminders: reminderList(),
      extraReminders: extraList(),
      showAs,
      collectionId,
      ...(organising
        ? {
            attendees: attendeeList(),
            organizer:
              ev0.organizer ??
              (from ? { name: from.displayName || from.name || null, email: from.email, status: "accepted" as AttendeeStatus, role: "CHAIR" } : null),
          }
        : {}),
    };
  }

  const initial = JSON.stringify(build());
  const built = $derived.by(() => build());
  const invalid = $derived(typeof built === "string" ? built : null);
  const dirty = $derived(JSON.stringify(built) !== initial);

  // Moving the start keeps the duration, like Outlook.
  function startChanged(nextDate: string, nextTime: string) {
    const before = parseYmd(sDate);
    const after = parseYmd(nextDate);
    if (before && after) {
      const b = allDay ? before : atMinutes(before, parseHm(sTime, 0));
      const a = allDay ? after : atMinutes(after, parseHm(nextTime, 0));
      const delta = a.getTime() - b.getTime();
      const ed = parseYmd(eDate);
      if (ed && delta) {
        const end = allDay ? ed : atMinutes(ed, parseHm(eTime, 0));
        const moved = new Date(end.getTime() + delta);
        eDate = ymd(moved);
        if (!allDay) eTime = fmtMinutes(minutesOf(moved));
      }
    }
    sDate = nextDate;
    sTime = nextTime;
  }

  function toggleAllDay(on: boolean) {
    allDay = on;
    if (on) {
      if (showAs === "busy" && isNew) showAs = "free";
      if (reminder === 15 && isNew) reminder = -1;
    } else {
      if (showAs === "free" && isNew) showAs = "busy";
      if (eDate !== sDate && parseYmd(eDate)! > parseYmd(sDate)!) return;
      eDate = sDate;
      if (parseHm(eTime, 0) <= parseHm(sTime, 0)) eTime = fmtMinutes(Math.min(1439, parseHm(sTime, 0) + 30));
    }
  }

  async function save() {
    if (readOnly) return close();
    toField?.commit();
    optField?.commit();
    const b = build();
    if (typeof b === "string") {
      error = b;
      return;
    }
    const scope: EditScope = mode === "occurrence" ? "thisOccurrence" : "series";
    if (organising) return send(b, scope);
    saving = true;
    error = await cal.saveEditor(b, scope);
    saving = false;
  }

  /** The attendees by address and role, to tell whether the list changed. */
  const peopleKey = (e: CalEvent) =>
    JSON.stringify(
      e.attendees
        .filter((a) => a.email.trim().toLowerCase() !== orgEmail)
        .map((a) => [a.email.trim().toLowerCase(), isOptional(a)])
        .sort(),
    );
  /** Everything attendees see (not the reminder, Show As or calendar, which are the user's). */
  const sharedKey = (e: CalEvent) =>
    JSON.stringify([e.title, e.location, e.description, e.start, e.end, e.allDay, e.timezone, e.repeat]);

  /** Send (a new meeting) or Send Update: asks, as Outlook does, whether to tell the attendees. */
  async function send(b: CalEvent, scope: EditScope) {
    const others = b.attendees.filter((a) => a.email.trim().toLowerCase() !== orgEmail);
    if (isNew && !others.length) {
      error = "Add at least one attendee to send the invitation, or use New Appointment for an event just for you.";
      return;
    }
    const bad = others.find((a) => !isValidEmail(a.email));
    if (bad) {
      error = `"${bad.email}" isn't a valid email address. Double-click it to correct it.`;
      return;
    }
    if (accountId == null) {
      error = "Add a mail account to send the invitation from.";
      return;
    }
    if (retrying && !dirty) {
      // Sending again what didn't go last time: nothing has changed, so there's no one new
      // to ask about. The engine sends only the mail still waiting (and, should that have
      // gone meanwhile, "added or removed" with nobody added or removed sends nothing).
      saving = true;
      error = await cal.sendMeeting(b, accountId, scope, "addedOrRemoved");
      saving = false;
      return;
    }
    let notify: MeetingNotify = "all";
    if (!isNew) {
      const base = JSON.parse(initial) as CalEvent;
      const peopleChanged = peopleKey(b) !== peopleKey(base);
      const sharedChanged = sharedKey(b) !== sharedKey(base);
      if (dirty && !peopleChanged && !sharedChanged) {
        // Only the user's own reminder, Show As or calendar: nothing for the attendees.
        saving = true;
        error = await cal.saveEditor(b, scope);
        saving = false;
        return;
      }
      const ans = await cal.askSendUpdate(peopleChanged && !sharedChanged);
      if (!ans) return;
      notify = ans;
    }
    saving = true;
    error = await cal.sendMeeting(b, accountId, scope, notify);
    saving = false;
  }

  function close() {
    cal.editor = null;
  }

  function cancel() {
    if (dirty && !readOnly) askSave = true;
    else close();
  }

  async function del() {
    if (readOnly) return;
    await cal.deleteFromEditor(ev0, mode);
  }

  function onKey(e: KeyboardEvent) {
    e.stopPropagation();
    if (recurrenceOpen || askSave || cal.prompt) return;
    if (e.key === "Tab" && win) {
      const items = [...win.querySelectorAll<HTMLElement>("button:not(:disabled), input:not(:disabled), select:not(:disabled), textarea:not(:disabled)")];
      if (items.length) {
        const first = items[0];
        const last = items[items.length - 1];
        if (e.shiftKey && document.activeElement === first) {
          e.preventDefault();
          last.focus();
        } else if (!e.shiftKey && document.activeElement === last) {
          e.preventDefault();
          first.focus();
        }
      }
      return;
    }
    const ctrl = e.ctrlKey || e.metaKey;
    if (ctrl && e.key.toLowerCase() === "s") {
      e.preventDefault();
      void save();
    } else if (e.key === "Escape") {
      e.preventDefault();
      cancel();
    }
  }

  onMount(() => {
    if (organising && isNew) toField?.focus();
    else if (!locked && !recurrenceOpen) titleEl?.focus();
    else win?.focus();
  });

  // ---- Text -------------------------------------------------------------------------

  function joinNames(names: string[]) {
    return names.length <= 1 ? (names[0] ?? "") : `${names.slice(0, -1).join(", ")} and ${names[names.length - 1]}`;
  }

  function describe(r: Repeat): string {
    if (r.customDates?.length) {
      const day = (t: number) =>
        (allDay ? allDayDate(t) : new Date(t * 1000)).toLocaleDateString("en-GB", { day: "numeric", month: "short", year: "numeric" });
      const shown = r.customDates.slice(0, 8).map(day);
      const more = r.customDates.length > 8 ? ` and ${r.customDates.length - 8} more` : "";
      return `Occurs on custom dates: ${shown.join(", ")}${more}. They were set in another app, so they can only be changed there.`;
    }
    if (r.rawRule) return `Repeats on a custom pattern (${r.rawRule}).`;
    const sd = parseYmd(sDate) ?? s0;
    const n = r.interval || 1;
    let what: string;
    switch (r.freq) {
      case "daily":
        what = n === 1 ? "every day" : `every ${n} days`;
        break;
      case "weekly": {
        const days = joinNames(r.byDay.map((c) => DAY_NAMES[DAY_CODES.indexOf(c.slice(-2) as never)]).filter(Boolean));
        what = n === 1 ? `every ${days}` : `every ${n} weeks on ${days}`;
        break;
      }
      case "monthly":
        what = n === 1 ? `day ${sd.getDate()} of every month` : `day ${sd.getDate()} of every ${n} months`;
        break;
      default:
        what = `every ${sd.toLocaleDateString("en-GB", { day: "numeric", month: "long" })}`;
    }
    const eff = ` effective ${sd.toLocaleDateString("en-GB")}`;
    const until = r.until
      ? ` until ${(allDay ? allDayDate(r.until) : new Date(r.until * 1000)).toLocaleDateString("en-GB")}`
      : r.count
        ? `, ${r.count} times`
        : "";
    const time = allDay ? "" : ` from ${sTime} to ${eTime}`;
    return `Occurs ${what}${eff}${until}${time}.`;
  }

  const kindLabel = $derived(`${meeting ? "Meeting" : "Appointment"}${mode !== "occurrence" && repeat ? " Series" : ""}`);
  const winTitle = $derived(`${title.trim() || "Untitled"} - ${kindLabel}`);
  // The times on the form are local, so that's the zone named; an event made in another
  // zone says so.
  const zoneText = $derived.by(() => {
    const d = parseYmd(sDate) ?? s0;
    const ab = tzAbbrev(atMinutes(d, parseHm(sTime, 0)));
    const z = ev0.timezone;
    const other = z && z !== LOCAL_TZ && !/^(Etc\/)?(UTC|GMT|Z)$/i.test(z) ? ` (event created in ${z.replace(/_/g, " ")})` : "";
    return `${LOCAL_TZ.replace(/_/g, " ")}${ab ? ` (${ab})` : ""}${other}`;
  });
  const me = $derived(ev0.attendees.find((a) => cal.myEmails.has(a.email.toLowerCase())) ?? null);

  const STATUS: Record<AttendeeStatus, { label: string; cls: string }> = {
    accepted: { label: "Accepted", cls: "ok" },
    declined: { label: "Declined", cls: "no" },
    tentative: { label: "Tentative", cls: "maybe" },
    needsAction: { label: "None", cls: "none" },
    delegated: { label: "Delegated", cls: "deleg" },
  };

  /** The Tracking tab: the organiser, then the attendees as stored, each with their answer. */
  const tracking = $derived.by(() => {
    const rows: { name: string; email: string; attendance: string; status: AttendeeStatus; organiser: boolean }[] = [];
    if (ev0.organizer) {
      rows.push({ name: ev0.organizer.name ?? ev0.organizer.email, email: ev0.organizer.email, attendance: "Meeting Organiser", status: "accepted", organiser: true });
    }
    for (const a of people0) {
      rows.push({ name: a.name ?? a.email, email: a.email, attendance: isOptional(a) ? "Optional Attendee" : "Required Attendee", status: a.status, organiser: false });
    }
    return rows;
  });
  const counts = $derived.by(() => {
    const c = { accepted: 0, tentative: 0, declined: 0, none: 0 };
    for (const a of people0) {
      if (a.status === "accepted") c.accepted++;
      else if (a.status === "tentative") c.tentative++;
      else if (a.status === "declined") c.declined++;
      else c.none++;
    }
    return c;
  });
  const plural = (n: number, one: string, many: string) => `${n} ${n === 1 ? one : many}`;
  const responsesText = $derived(
    `The following responses to this meeting have been received: ${plural(counts.accepted, "attendee accepted", "attendees accepted")}, ${counts.tentative} tentatively accepted, ${counts.declined} declined.`,
  );
  const canTrack = organising && !isNew && people0.length > 0;
  const primaryLabel = readOnly ? "Close" : organising ? (isNew ? "Send" : "Send Update") : "Save & Close";
</script>

<div class="scrim" role="presentation" onmousedown={(e) => e.target === e.currentTarget && (e.preventDefault(), win?.focus())}>
  <div
    class="win"
    bind:this={win}
    role="dialog"
    aria-modal="true"
    aria-label={winTitle}
    tabindex="-1"
    onkeydown={onKey}
  >
    <header class="tbar">
      <Icon name={meeting ? "meeting" : "calendar"} size={16} />
      <span class="wt">{winTitle}</span>
      <button class="x" title="Close (Esc)" onclick={cancel}><Icon name="close" size={16} /></button>
    </header>

    <div class="tabs" role="tablist">
      <button class="tab" class:on={tab === "main"} role="tab" aria-selected={tab === "main"} onclick={() => (tab = "main")}>{meeting ? "Meeting" : "Appointment"}</button>
      {#if canTrack}
        <button class="tab" class:on={tab === "tracking"} role="tab" aria-selected={tab === "tracking"} onclick={() => (tab = "tracking")}>Tracking</button>
      {/if}
    </div>
    <div class="rib">
      <div class="grp">
        <div class="items">
          <button class="rb big" title={organising ? `${primaryLabel} (Ctrl+S)` : "Save & Close (Ctrl+S)"} disabled={saving || (!!invalid && !readOnly)} onclick={save}>
            <Icon name={organising ? "send" : "save"} size={28} /><span>{primaryLabel}</span>
          </button>
          <button
            class="rb big"
            title={isNew ? "Discard" : organising ? "Cancel the meeting and tell the attendees" : mode === "occurrence" ? "Delete this occurrence" : "Delete"}
            disabled={readOnly}
            onclick={del}
          >
            <Icon name="delete" size={28} /><span>{organising && !isNew ? "Cancel Meeting" : "Delete"}</span>
          </button>
        </div>
        <div class="gname">Actions</div>
      </div>
      <div class="grp">
        <div class="row2">
        <div class="items opts">
          <label class="opt">
            <span class="ol">Show As:</span>
            <span class="sa {showAs}" style="--c:{collection?.color ?? 'var(--accent)'}"></span>
            <select class="select sm" bind:value={showAs} disabled={readOnly}>
              {#each SHOW_AS as [v, l]}<option value={v}>{l}</option>{/each}
            </select>
          </label>
          <label class="opt">
            <span class="ol">Reminder:</span>
            <svg class="bell" viewBox="0 0 16 16" aria-hidden="true"><path d="M4 11.5V7.2a4 4 0 0 1 8 0v4.3l1.2 1.2H2.8zM6.6 14a1.5 1.5 0 0 0 2.8 0" /></svg>
            <select class="select sm" value={reminder} onchange={pickReminder} disabled={readOnly}>
              {#each reminderOptions as [v, l]}<option value={v}>{l}</option>{/each}
            </select>
          </label>
        </div>
        <div class="items">
          <button
            class="rb big"
            class:pressed={!!repeat}
            disabled={locked || mode === "occurrence" || customDates}
            title={isMeeting && locked && !readOnly ? "A meeting's recurrence is set by its organiser." : mode === "occurrence" ? "This is one occurrence. Open the series to change how it repeats." : customDates ? "This series is a list of dates set in another app; change them there." : "Recurrence…"}
            onclick={() => (recurrenceOpen = true)}
          >
            <Icon name="sync" size={28} /><span>Recurrence</span>
          </button>
        </div>
        </div>
        <div class="gname">Options</div>
      </div>
      <div class="grp">
        <div class="items opts">
          <label class="opt">
            <span class="ol">Calendar:</span>
            <span class="cbox" style="background:{collection?.color ?? 'var(--accent)'}"></span>
            <select class="select sm wide" bind:value={collectionId} disabled={locked || mode === "occurrence"} title={isMeeting && locked && !readOnly ? "A meeting someone else organises stays in its calendar" : mode === "occurrence" ? "An occurrence stays in its series' calendar" : ""}>
              {#each pickable as c (c.id)}<option value={c.id}>{c.name}</option>{/each}
            </select>
          </label>
        </div>
        <div class="gname">Calendar</div>
      </div>
    </div>

    {#if readOnly}
      <div class="info"><Icon name="info" size={14} />This event is in "{collection?.name ?? "a read-only calendar"}", which is read-only.</div>
    {/if}
    {#if mode === "occurrence"}
      <div class="info"><Icon name="sync" size={14} />This is one occurrence of a recurring {meeting ? "meeting" : "appointment"}.{readOnly ? "" : " Changes here affect only this occurrence."}</div>
    {:else if repeat}
      <div class="info"><Icon name="sync" size={14} />{describe(repeat)}</div>
    {/if}
    <ExtraReminders bind:value={extra} disabled={readOnly} />
    {#if organising && isNew}
      <div class="info"><Icon name="mailNew" size={14} />Invitations go out by email from {fromAccount?.email ?? "your mail account"} when you choose Send.</div>
    {:else if organising && people0.length}
      <div class="info"><Icon name="people" size={14} />{responsesText}</div>
    {:else if isMeeting && !readOnly}
      <div class="info"><Icon name="people" size={14} />This meeting is organised by {ev0.organizer?.name ?? ev0.organizer?.email ?? "someone else"}. Its time, title, location and notes are theirs to change; your reminder and Show As are yours.</div>
    {/if}
    {#if !organising && me?.status === "needsAction"}
      <div class="info warn"><Icon name="warning" size={14} />You haven't responded to this meeting yet. Respond from the invitation email.</div>
    {/if}
    {#if error}
      <div class="info err"><Icon name="warning" size={14} />{error}</div>
    {/if}

    {#if tab === "tracking" && canTrack}
      <div class="form track">
        <table class="tt" aria-label="Attendee responses">
          <thead><tr><th>Name</th><th>Attendance</th><th>Response</th></tr></thead>
          <tbody>
            {#each tracking as r (r.email)}
              {@const st = STATUS[r.status] ?? STATUS.needsAction}
              <tr>
                <td><span class="who" title={r.email}>{r.name}</span>{#if r.name !== r.email}<span class="em">{r.email}</span>{/if}</td>
                <td>{r.attendance}</td>
                <td>
                  <span class="resp"><span class="st {st.cls}" aria-hidden="true">
                    {#if st.cls === "ok"}<svg viewBox="0 0 12 12"><path d="M3 6.2l2 2 4-4.4" /></svg>
                    {:else if st.cls === "no"}<svg viewBox="0 0 12 12"><path d="M3.8 3.8l4.4 4.4M8.2 3.8L3.8 8.2" /></svg>
                    {:else if st.cls === "maybe"}<svg viewBox="0 0 12 12"><path d="M4.4 4.6a1.7 1.7 0 1 1 2.4 1.5c-.5.3-.8.6-.8 1.1v.3M6 9.1v.1" /></svg>
                    {:else}<svg viewBox="0 0 12 12"><path d="M3.5 6h5" /></svg>{/if}
                  </span>{r.organiser ? "Organiser" : st.label}</span>
                </td>
              </tr>
            {/each}
          </tbody>
        </table>
        <div class="note">Responses are recorded as they arrive by email. To add or remove people, change the To and Optional lines on the Meeting tab and send an update.</div>
      </div>
    {:else}
    <div class="form">
      {#if organising}
        <div class="row">
          <span class="lab">From</span>
          {#if fromFixed}
            <span class="fixed" title="An update goes out from the organiser's account">{fromAccount ? `${fromAccount.displayName || fromAccount.name} <${fromAccount.email}>` : ev0.organizer?.email}</span>
          {:else}
            <select class="select from" bind:value={accountId} aria-label="From">
              {#each app.accounts as a (a.id)}<option value={a.id}>{a.displayName || a.name} &lt;{a.email}&gt;</option>{/each}
            </select>
          {/if}
        </div>
        <div class="row">
          <span class="lab">To</span>
          <div class="rcp"><RecipientField bind:this={toField} bind:list={required} label="To" /></div>
        </div>
        <div class="row">
          <span class="lab">Optional</span>
          <div class="rcp"><RecipientField bind:this={optField} bind:list={optional} label="Optional" /></div>
        </div>
      {/if}
      <label class="row">
        <span class="lab">Title</span>
        <input class="input" bind:this={titleEl} bind:value={title} disabled={locked} placeholder={locked ? "" : "Add a title"} />
      </label>
      <label class="row">
        <span class="lab">Location</span>
        <input class="input" bind:value={location} disabled={locked} placeholder={locked ? "" : "Add a location"} />
      </label>
      <div class="row">
        <span class="lab">Start time</span>
        <div class="dt">
          <input
            class="input date"
            type="date"
            value={sDate}
            disabled={locked}
            aria-label="Start date"
            onchange={(e) => startChanged(e.currentTarget.value, sTime)}
          />
          {#if !allDay}
            <input
              class="input time"
              type="time"
              step="300"
              value={sTime}
              disabled={locked}
              aria-label="Start time"
              onchange={(e) => startChanged(sDate, e.currentTarget.value)}
            />
          {/if}
          <label class="check allday">
            <input type="checkbox" checked={allDay} disabled={locked} onchange={(e) => toggleAllDay(e.currentTarget.checked)} />All day event
          </label>
        </div>
      </div>
      <div class="row">
        <span class="lab">End time</span>
        <div class="dt">
          <input class="input date" type="date" bind:value={eDate} disabled={locked} aria-label="End date" />
          {#if !allDay}
            <input class="input time" type="time" step="300" bind:value={eTime} disabled={locked} aria-label="End time" />
            <span class="tz" title="Times are in this time zone">{zoneText}</span>
          {/if}
        </div>
      </div>
      {#if invalid && !locked}<div class="row"><span class="lab"></span><span class="bad">{invalid}</span></div>{/if}

      {#if isMeeting && !organising}
        <div class="row att">
          <span class="lab">Attendees</span>
          <div class="people">
            {#if ev0.organizer}
              <div class="org">Organiser: <strong>{ev0.organizer.name ?? ev0.organizer.email}</strong></div>
            {/if}
            <div class="chips">
              {#each ev0.attendees as a (a.email)}
                {@const st = STATUS[a.status] ?? STATUS.needsAction}
                <span class="chip" title="{a.name ?? a.email} <{a.email}>: {st.label === 'None' ? 'No response' : st.label}{a.role === 'CHAIR' ? ' (organiser)' : a.role === 'OPT-PARTICIPANT' ? ' (optional)' : ''}">
                  <span class="st {st.cls}" aria-label={st.label}>
                    {#if st.cls === "ok"}<svg viewBox="0 0 12 12"><path d="M3 6.2l2 2 4-4.4" /></svg>
                    {:else if st.cls === "no"}<svg viewBox="0 0 12 12"><path d="M3.8 3.8l4.4 4.4M8.2 3.8L3.8 8.2" /></svg>
                    {:else if st.cls === "maybe"}<svg viewBox="0 0 12 12"><path d="M4.4 4.6a1.7 1.7 0 1 1 2.4 1.5c-.5.3-.8.6-.8 1.1v.3M6 9.1v.1" /></svg>
                    {:else}<svg viewBox="0 0 12 12"><path d="M3.5 6h5" /></svg>{/if}
                  </span>
                  {a.name ?? a.email}
                </span>
              {/each}
            </div>
          </div>
        </div>
      {/if}

      <textarea class="input notes" bind:value={description} disabled={locked} placeholder={locked ? "" : "Notes"} aria-label="Notes"></textarea>
    </div>
    {/if}

    <footer>
      <span class="hint">{readOnly ? "" : organising ? `Ctrl+S ${isNew ? "sends" : "saves and asks about an update"}` : "Ctrl+S saves and closes"}</span>
      <span class="grow"></span>
      {#if !readOnly}
        <button class="btn primary" disabled={saving || !!invalid} onclick={save}>{saving ? (organising ? "Sending…" : "Saving…") : primaryLabel}</button>
      {/if}
      <button class="btn" onclick={cancel}>{readOnly ? "Close" : "Cancel"}</button>
    </footer>
  </div>
</div>

{#if recurrenceOpen}
  {@const b = build()}
  <RecurrenceDialog
    {repeat}
    start={typeof b === "string" ? ev0.start : b.start}
    end={typeof b === "string" ? ev0.end : b.end}
    {allDay}
    onclose={() => (recurrenceOpen = false)}
    onsave={(r) => {
      repeat = r;
      recurrenceOpen = false;
    }}
  />
{/if}

{#if askSave}
  <Dialog title="OtherLook" width={400} onclose={() => (askSave = false)}>
    <p class="ask">Do you want to {organising ? "send" : "save"} the changes to "{title.trim() || "Untitled"}"?</p>
    {#snippet footer()}
      <button
        class="btn primary"
        data-autofocus
        disabled={!!invalid}
        onclick={() => {
          askSave = false;
          void save();
        }}>Yes</button
      >
      <button class="btn" onclick={close}>No</button>
      <button class="btn" onclick={() => (askSave = false)}>Cancel</button>
    {/snippet}
  </Dialog>
{/if}

<style>
  .scrim {
    position: fixed;
    inset: 0;
    z-index: 880;
    background: var(--scrim);
    display: flex;
    align-items: center;
    justify-content: center;
    animation: fade 0.12s ease-out;
  }
  @keyframes fade {
    from {
      opacity: 0;
    }
  }
  .win {
    width: 880px;
    height: 640px;
    max-width: calc(100vw - 32px);
    max-height: calc(100vh - 32px);
    display: flex;
    flex-direction: column;
    background: var(--bg);
    border: 1px solid var(--border);
    border-radius: var(--r-xl);
    overflow: hidden;
    box-shadow: var(--shadow-dialog);
    outline: none;
    animation: rise 0.16s cubic-bezier(0.2, 0.8, 0.3, 1);
  }
  @keyframes rise {
    from {
      transform: translateY(8px) scale(0.99);
      opacity: 0;
    }
  }
  .tbar {
    flex: none;
    display: flex;
    align-items: center;
    gap: 9px;
    height: 36px;
    padding: 0 4px 0 14px;
    background: var(--strip);
    color: var(--strip-fg);
  }
  .tbar :global(.icon) {
    --icon-accent: var(--strip-fg);
  }
  .wt {
    flex: 1;
    min-width: 0;
    text-align: center;
    font-size: 12.5px;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .x {
    width: 40px;
    height: 30px;
    border: 0;
    border-radius: var(--r);
    background: none;
    color: inherit;
    display: flex;
    align-items: center;
    justify-content: center;
  }
  .x:hover {
    background: var(--strip-hover);
  }
  .tabs {
    flex: none;
    display: flex;
    height: 30px;
    align-items: flex-end;
    padding: 0 10px;
    background: var(--strip);
  }
  .tab {
    height: 26px;
    line-height: 26px;
    padding: 0 14px;
    border-radius: var(--r) var(--r) 0 0;
    font-size: 13px;
    color: var(--strip-fg-dim);
  }
  .tab.on {
    background: var(--bg-ribbon);
    color: var(--accent-text);
    font-weight: 600;
  }
  .rib {
    flex: none;
    display: flex;
    align-items: stretch;
    height: 92px;
    padding: 4px 6px 0;
    background: var(--bg-ribbon);
    border-bottom: 1px solid var(--border);
  }
  .grp {
    position: relative;
    display: flex;
    flex-direction: column;
    padding: 0 8px;
  }
  .grp + .grp::before {
    content: "";
    position: absolute;
    left: 0;
    top: 6px;
    bottom: 8px;
    width: 1px;
    background: var(--divider);
  }
  .items {
    flex: 1;
    display: flex;
    align-items: flex-start;
    gap: 2px;
  }
  .items.opts {
    flex-direction: column;
    gap: 6px;
    padding-top: 8px;
  }
  .gname {
    height: 18px;
    text-align: center;
    font-size: 11px;
    color: var(--fg-4);
  }
  .rb {
    border: 1px solid transparent;
    border-radius: var(--r);
    background: none;
    color: var(--fg);
  }
  .rb.big {
    display: flex;
    flex-direction: column;
    align-items: center;
    gap: 4px;
    min-width: 58px;
    height: 68px;
    padding: 6px 6px 0;
    font-size: 12px;
    line-height: 14px;
  }
  .rb:hover:not(:disabled) {
    background: var(--hover);
  }
  .rb.pressed {
    background: var(--accent-soft);
    border-color: color-mix(in srgb, var(--accent) 35%, transparent);
  }
  .rb:disabled {
    color: var(--fg-disabled);
  }
  .rb:disabled :global(.icon) {
    opacity: 0.45;
  }
  .row2 {
    flex: 1;
    display: flex;
    gap: 10px;
  }
  .bell {
    width: 14px;
    height: 14px;
    fill: none;
    stroke: var(--fg-3);
    stroke-width: 1.2;
    stroke-linejoin: round;
  }
  .opt {
    display: flex;
    align-items: center;
    gap: 7px;
    font-size: 12.5px;
  }
  .opt :global(.icon) {
    color: var(--fg-3);
  }
  .ol {
    width: 68px;
    color: var(--fg-2);
  }
  .select.sm {
    height: 26px;
    padding: 0 6px;
    width: 130px;
  }
  .select.sm.wide {
    width: 170px;
  }
  .sa {
    width: 6px;
    height: 16px;
    border-radius: 1px;
    background: var(--c);
  }
  .sa.free {
    background: var(--bg);
    box-shadow: inset 0 0 0 1px var(--border-strong);
  }
  .sa.tentative {
    background: repeating-linear-gradient(-45deg, var(--c) 0 2px, var(--bg) 2px 4px);
  }
  .sa.oof {
    background: #6b3fa0;
  }
  .cbox {
    width: 12px;
    height: 12px;
    border-radius: 2px;
    margin: 0 1px;
  }

  .info {
    flex: none;
    display: flex;
    align-items: center;
    gap: 8px;
    min-height: 30px;
    padding: 5px 16px;
    background: var(--accent-tint);
    border-bottom: 1px solid var(--divider);
    color: var(--fg-2);
    font-size: 12.5px;
  }
  .info :global(.icon) {
    color: var(--accent-text);
    flex: none;
  }
  .info.warn {
    background: var(--info-bg);
    color: var(--info-fg);
    border-bottom-color: var(--info-border);
  }
  .info.warn :global(.icon),
  .info.err :global(.icon) {
    color: inherit;
  }
  .info.err {
    background: var(--danger-bg);
    color: var(--danger);
  }

  .form {
    flex: 1;
    min-height: 0;
    display: flex;
    flex-direction: column;
    gap: 8px;
    padding: 14px 18px 10px;
    overflow: auto;
  }
  .row {
    display: flex;
    align-items: center;
    gap: 12px;
  }
  .row > .input {
    flex: 1;
  }
  .lab {
    flex: none;
    width: 80px;
    color: var(--fg-2);
  }
  .dt {
    display: flex;
    align-items: center;
    gap: 8px;
    flex-wrap: wrap;
  }
  .date {
    width: 150px;
  }
  .time {
    width: 104px;
  }
  .allday {
    margin-left: 10px;
  }
  .tz {
    margin-left: 8px;
    font-size: 11.5px;
    color: var(--fg-4);
  }
  .bad {
    color: var(--danger);
    font-size: 12.5px;
  }
  .att {
    align-items: flex-start;
  }
  .att .lab {
    padding-top: 4px;
  }
  .people {
    flex: 1;
    min-width: 0;
  }
  .org {
    color: var(--fg-2);
    margin: 3px 0 6px;
  }
  .org strong {
    font-weight: 600;
    color: var(--fg);
  }
  .chips {
    display: flex;
    flex-wrap: wrap;
    gap: 5px;
  }
  .chip {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    height: 24px;
    padding: 0 10px 0 4px;
    border-radius: 12px;
    background: var(--bg-sunken);
    border: 1px solid var(--border);
    font-size: 12.5px;
  }
  .st {
    width: 16px;
    height: 16px;
    border-radius: 50%;
    display: flex;
    align-items: center;
    justify-content: center;
    flex: none;
  }
  .st svg {
    width: 12px;
    height: 12px;
    fill: none;
    stroke: #fff;
    stroke-width: 1.6;
    stroke-linecap: round;
    stroke-linejoin: round;
  }
  .st.ok {
    background: var(--success);
  }
  .st.no {
    background: var(--danger);
  }
  .st.maybe {
    background: #c98a0b;
  }
  .st.none,
  .st.deleg {
    background: var(--fg-4);
  }
  .note {
    margin-top: 6px;
    font-size: 12px;
    color: var(--fg-3);
  }
  .notes {
    flex: 1;
    min-height: 120px;
    margin-top: 6px;
    resize: none;
    line-height: 1.5;
  }
  footer {
    flex: none;
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 10px 18px 14px;
    border-top: 1px solid var(--divider);
  }
  .hint {
    font-size: 12px;
    color: var(--fg-4);
  }
  .grow {
    flex: 1;
  }
  .ask {
    margin: 0;
    line-height: 1.5;
    color: var(--fg-2);
  }
  button.tab {
    border: 0;
    font: inherit;
    font-size: 13px;
    background: none;
    cursor: default;
  }
  button.tab:not(.on):hover {
    color: var(--strip-fg);
  }
  .rcp {
    flex: 1;
    min-width: 0;
    border: 1px solid var(--border);
    border-radius: var(--r);
    background: var(--bg);
    padding: 0 4px;
  }
  .rcp:focus-within {
    border-color: var(--accent);
  }
  .fixed {
    color: var(--fg-2);
  }
  .select.from {
    height: 28px;
    min-width: 320px;
    max-width: 100%;
  }
  .track {
    gap: 10px;
  }
  .tt {
    width: 100%;
    border-collapse: collapse;
    font-size: 13px;
  }
  .tt th {
    text-align: left;
    font-weight: 600;
    color: var(--fg-2);
    padding: 6px 10px;
    border-bottom: 1px solid var(--border);
    background: var(--bg-sunken);
  }
  .tt td {
    padding: 7px 10px;
    border-bottom: 1px solid var(--divider);
    vertical-align: middle;
  }
  .tt .who {
    font-weight: 500;
  }
  .tt .em {
    margin-left: 8px;
    color: var(--fg-4);
    font-size: 12px;
  }
  .resp {
    display: inline-flex;
    align-items: center;
    gap: 7px;
  }
  /* Touch (styles/touch.css): a 48px close button, tabs and selects, a ribbon that wraps
     to fit them, and no keyboard shortcut in the footer. */
  :global(:root.touch) .tbar {
    height: var(--touch-target);
    padding-right: 0;
  }
  :global(:root.touch) .wt {
    font-size: var(--touch-text-2);
  }
  :global(:root.touch) .x {
    width: var(--touch-target);
    height: var(--touch-target);
  }
  :global(:root.touch) .x :global(.icon) {
    width: 20px;
    height: 20px;
  }
  :global(:root.touch) .tabs {
    height: 52px;
  }
  :global(:root.touch) .tab,
  :global(:root.touch) button.tab {
    height: var(--touch-target);
    line-height: var(--touch-target);
    padding: 0 18px;
    font-size: 15px;
  }
  :global(:root.touch) .rib {
    height: auto;
    flex-wrap: wrap;
    row-gap: 4px;
    padding: 6px 6px 2px;
  }
  :global(:root.touch) .items.opts {
    gap: 4px;
    padding-top: 2px;
  }
  :global(:root.touch) .opt {
    gap: 8px;
    font-size: var(--touch-text-2);
  }
  :global(:root.touch) .ol {
    width: 76px;
  }
  :global(:root.touch) .select.sm {
    height: var(--touch-target);
    width: 150px;
    padding: 0 8px;
  }
  :global(:root.touch) .select.sm.wide {
    width: 190px;
  }
  :global(:root.touch) .gname {
    height: 20px;
    font-size: var(--touch-text-3);
  }
  :global(:root.touch) .rb.big {
    min-width: 64px;
    height: 72px;
    font-size: 13px;
  }
  :global(:root.touch) .info {
    min-height: 40px;
    font-size: var(--touch-text-2);
  }
  :global(:root.touch) .select.from {
    height: var(--touch-target);
    min-width: 0;
  }
  :global(:root.touch) footer .hint {
    display: none;
  }
  :global(:root.touch) footer {
    gap: 12px;
  }
  /* Phone layout: no ribbon group names, and labels over their fields, which then have the
     whole width. */
  :global(:root.phone) .gname {
    display: none;
  }
  :global(:root.phone) .form {
    gap: 4px;
    padding: 8px 16px 12px;
  }
  :global(:root.phone) .row {
    flex-wrap: wrap;
    gap: 2px 12px;
  }
  :global(:root.phone) .lab {
    width: 100%;
    padding-top: 6px;
    font-size: var(--touch-text-2);
  }
  :global(:root.phone) .att .lab {
    padding-top: 6px;
  }
  :global(:root.phone) .dt {
    gap: 8px 12px;
  }
  :global(:root.phone) .date {
    width: 170px;
  }
  :global(:root.phone) .time {
    width: 120px;
  }
  :global(:root.phone) .allday {
    margin-left: 0;
  }
  :global(:root.phone) .tz,
  :global(:root.phone) .bad,
  :global(:root.phone) .note,
  :global(:root.phone) .tt .em {
    font-size: var(--touch-text-2);
  }
  :global(:root.phone) .chip {
    height: 32px;
    padding: 0 12px 0 6px;
    border-radius: 16px;
    font-size: var(--touch-text-2);
  }
  :global(:root.phone) .notes {
    margin-top: 8px;
  }
  :global(:root.phone) .tt {
    font-size: var(--touch-text-2);
  }
  :global(:root.phone) footer {
    padding: 12px 16px 16px;
  }
  /* Phones: full screen. */
  @media (max-width: 700px) {
    .win {
      width: 100vw;
      height: 100%;
      max-width: none;
      max-height: none;
      border: 0;
      border-radius: 0;
    }
  }
</style>
