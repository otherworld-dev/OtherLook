// Calendar state (Svelte 5 runes): the visible range, the calendars, a per-week cache of
// occurrences, selection, and the editor / prompt flows. One instance, imported as `cal`;
// the ribbon drives it too.
//
// Events are fetched for the visible range plus a week either side and cached per week.
// The engine's collectionsChanged event refreshes the watched ranges (debounced). Moves and
// resizes are optimistic: an overlay shows the new time at once and is dropped when the save
// lands, or reverted with an infobar if it fails.

import * as dav from "../../lib/api-dav";
import { inTauri } from "../../lib/api";
import { errText } from "../../lib/format";
import { davState } from "../../lib/dav.svelte";
import { app } from "../../lib/stores.svelte";
import type { CalEvent, Collection, EditScope, EventOccurrence, MeetingNotify, MeetingSent } from "../../lib/types-dav";
import {
  addDays, allDayDate, allDayValue, atMinutes, fmtLongDay, fmtMonthYear, fmtRange, LOCAL_TZ, mondayOf, parseHm,
  parseYmd, sameDay, startOfDay, unix,
} from "./dates";
import { occKey } from "./layout";
import { shiftSeries } from "./shift";

export type CalView = "day" | "workweek" | "week" | "month";
export type EditorMode = "new" | "single" | "series" | "occurrence";

/** Settings key prefix of one mail account's own aliases (the engine's
 *  `ACCOUNT_ALIASES_PREFIX`): `identity.accountAliases.<account id>`. */
const ACCOUNT_ALIASES = "identity.accountAliases.";

/** The addresses in an alias setting, lower case, without `mailto:`. */
function aliasList(value: string | undefined): string[] {
  return (value ?? "")
    .split(/[,;\n]/)
    .map((x) => x.trim().toLowerCase().replace(/^mailto:/, ""))
    .filter((x) => x.includes("@"));
}

/** The engine's refusal of a "this and following" change that would drop changed
 *  occurrences (`ical::CHANGED_OCCURRENCES_LOST`). */
const CHANGES_LOST = "Changes to some occurrences will be lost.";

export interface EditorState {
  event: CalEvent;
  mode: EditorMode;
  readOnly: boolean;
  /** Open the recurrence dialog straight away (mock screenshots). */
  openRecurrence?: boolean;
  /** A new meeting (attendee fields, From and Send), not a new appointment. */
  meeting?: boolean;
  /** Open on this tab (mock screenshots). */
  tab?: "main" | "tracking";
  /** Shown when the window opens: the meeting was saved but not all its mail went. */
  error?: string;
  /** Some of the meeting's mail is still to go: sending with nothing changed sends just
   *  that, without asking whom to tell. */
  retry?: boolean;
}

export interface PromptOption {
  value: string;
  label: string;
  /** Shown under the choices while this one is picked (e.g. why it isn't recommended). */
  hint?: string;
}

export interface PromptState {
  title: string;
  message: string;
  options: PromptOption[];
  value: string;
  okLabel: string;
  resolve: (v: string | null) => void;
}

export interface SlotSel {
  day: Date;
  /** Minutes past midnight; end exclusive. */
  start: number;
  end: number;
}

const DEFAULT_COLOR = "#0f6cbd";

/** Shown when a meeting is dragged: its time changes in the meeting window, where the
 *  organiser is asked whether to send the attendees an update. */
export const MEETING_NO_MOVE = "Meetings can't be dragged. Open one you organise to change its time and send an update";

/** Why "Save without sending" isn't recommended. */
const NO_SEND_HINT = "Not recommended: the attendees' calendars will still show the old details.";

/** A meeting with other people (attendees or an organiser), not a plain appointment. */
export const isMeeting = (o: Pick<EventOccurrence, "hasAttendees"> | Pick<CalEvent, "attendees" | "organizer">) =>
  "hasAttendees" in o ? o.hasAttendees : o.attendees.length > 0 || o.organizer != null;
const WEEK = 7;

/** Does an occurrence touch [from, to)? All-day ones by their calendar dates. */
export function occOverlaps(o: EventOccurrence, from: number, to: number) {
  if (o.allDay) {
    const a = unix(allDayDate(o.start));
    const b = unix(allDayDate(Math.max(o.end, o.start + 86400)));
    return a < to && b > from;
  }
  return o.start < to && Math.max(o.end, o.start + 1) > from;
}

const byStart = (a: EventOccurrence, b: EventOccurrence) =>
  Number(b.allDay) - Number(a.allDay) || a.start - b.start || b.end - a.end || a.title.localeCompare(b.title);

class CalState {
  /** The selected day; the views show the range around it. */
  anchor = $state(startOfDay(new Date()));
  /** "Next 7 Days": a week view starting on this day instead of Monday. */
  floatStart = $state<Date | null>(null);
  /** Month view: the month on screen when the selected day is a greyed day of the next or
   *  previous month (selecting one doesn't change the page). */
  private pinnedMonth = $state<Date | null>(null);
  /** Accounts and calendars come from the shared Nextcloud state. */
  accounts = $derived(davState.accounts);
  collections = $derived(davState.collections);
  loaded = $derived(davState.loaded);
  selectedKey = $state<string | null>(null);
  slot = $state<SlotSel | null>(null);
  editor = $state<EditorState | null>(null);
  prompt = $state<PromptState | null>(null);
  /** Day whose "+N more" popover is open (month view). */
  popoverDay = $state<Date | null>(null);
  now = $state(new Date());
  /** Bumped whenever the cache changes. */
  rev = $state(0);
  /** Optimistic changes: key → moved occurrence, or null when deleted. */
  overlay = $state.raw<Map<string, EventOccurrence | null>>(new Map());
  hiddenEvents = $state.raw<Set<number>>(new Set());
  /** Bumped to ask the time grid to scroll to the start of working hours. */
  scrollTick = $state(0);

  view = $derived(app.calView as CalView);
  workStart = $derived(parseHm(app.settings["calendar.workStart"], 8 * 60));
  workEnd = $derived(parseHm(app.settings["calendar.workEnd"], 17 * 60 + 30));
  scale = $derived.by(() => {
    const n = Number(app.settings["calendar.timeScale"] ?? 30);
    return n === 60 || n === 15 ? n : 30;
  });

  days = $derived.by<Date[]>(() => {
    const a = this.anchor;
    switch (this.view) {
      case "day":
        return [a];
      case "workweek": {
        const m = mondayOf(a);
        return Array.from({ length: 5 }, (_, i) => addDays(m, i));
      }
      case "week": {
        const s = this.floatStart ?? mondayOf(a);
        return Array.from({ length: WEEK }, (_, i) => addDays(s, i));
      }
      default: {
        const s = mondayOf(this.monthBase);
        return Array.from({ length: 42 }, (_, i) => addDays(s, i));
      }
    }
  });
  /** First of the month the month view shows. */
  monthBase = $derived(this.pinnedMonth ?? new Date(this.anchor.getFullYear(), this.anchor.getMonth(), 1));
  rangeFrom = $derived(this.days[0]);
  rangeTo = $derived(addDays(this.days[this.days.length - 1], 1));
  title = $derived(
    this.view === "month"
      ? fmtMonthYear(this.monthBase)
      : this.view === "day"
        ? fmtLongDay(this.anchor)
        : fmtRange(this.days[0], this.days[this.days.length - 1]),
  );

  colById = $derived(new Map(this.collections.map((c) => [c.id, c])));
  /** The user's own addresses (mail accounts and the aliases in Settings, as the engine
   *  counts them), to find "me" among attendees and tell meetings the user organises. */
  myEmails = $derived(
    new Set([
      ...app.accounts.map((a) => a.email.trim().toLowerCase()),
      ...aliasList(app.settings["identity.aliases"]),
      ...Object.entries(app.settings)
        .filter(([k]) => k.startsWith(ACCOUNT_ALIASES))
        .flatMap(([, v]) => aliasList(v)),
    ]),
  );
  eventCollections = $derived(this.collections.filter((c) => c.kind === "calendar" && c.supportsEvents));
  writableCollections = $derived(this.eventCollections.filter((c) => !c.readOnly));

  // ---- Start-up ----------------------------------------------------------------------

  private started = false;
  private unlisten: (() => void) | null = null;
  private timer: ReturnType<typeof setInterval> | null = null;

  async init() {
    if (this.started) return;
    this.started = true;
    davState.ensure();
    this.applyUrl();
    this.timer = setInterval(() => (this.now = new Date()), 30_000);
    try {
      // davState reloads the calendar list (and reports failures); this refreshes the events.
      this.unlisten = await dav.onDavEvent((e) => {
        if (e.type === "collectionsChanged" || e.type === "collectionListChanged" || e.type === "changeFailed") this.scheduleRefresh();
      });
    } catch {
      /* davState has said live updates are unavailable */
    }
    void this.afterLoad();
  }

  destroy() {
    this.unlisten?.();
    if (this.timer) clearInterval(this.timer);
  }

  /** Mock-only URL parameters for screenshots: calview, caldate, calsel, calopen (+calmode,
   *  caltab=tracking), calnew, calrec, calmeeting (New Meeting with two sample attendees). */
  private urlParams = new URLSearchParams();
  private applyUrl() {
    if (inTauri) return;
    const p = (this.urlParams = new URLSearchParams(location.search));
    const v = p.get("calview");
    if (v === "day" || v === "workweek" || v === "week" || v === "month") app.calView = v;
    if (v === "next7") this.next7Days();
    const d = parseYmd(p.get("caldate") ?? "");
    if (d) {
      this.anchor = d;
      if (this.floatStart) this.floatStart = d;
    }
  }

  private async afterLoad() {
    const p = this.urlParams;
    if (![...p.keys()].some((k) => k.startsWith("cal"))) return;
    if (!davState.loaded) await davState.refresh();
    const want = (p.get("calopen") ?? p.get("calsel") ?? "").toLowerCase();
    if (want) {
      const list = await dav.listEvents(unix(this.rangeFrom), unix(this.rangeTo)).catch(() => []);
      const o = list.find((x) => x.title.toLowerCase().includes(want));
      if (o) {
        this.selectedKey = occKey(o);
        if (p.has("calopen")) {
          const mode = p.get("calmode");
          const tab = p.get("caltab") === "tracking" ? "tracking" : undefined;
          if (mode === "series" || mode === "occurrence") await this.openAs(o, mode, p.get("calrec") === "1", tab);
          else if (!o.isRecurring) await this.openAs(o, "single", false, tab);
          else await this.open(o);
        }
      }
    } else if (p.get("calmeeting") === "1") {
      this.newMeeting([
        { name: "Alex Example", email: "alex@example.com" },
        { name: "Sam Sample", email: "sam@example.com" },
      ]);
    } else if (p.get("calnew") === "1") {
      this.newAppointment();
      if (this.editor && p.get("calrec") === "1") this.editor.openRecurrence = true;
    }
  }

  // ---- Settings ----------------------------------------------------------------------

  setScale(n: 60 | 30 | 15) {
    app.setSetting("calendar.timeScale", String(n));
    this.scrollTick++;
  }

  setWorkHours(start: string | null, end: string | null) {
    if (start) app.setSetting("calendar.workStart", start);
    if (end) app.setSetting("calendar.workEnd", end);
    this.scrollTick++;
  }

  // ---- Navigation --------------------------------------------------------------------

  setView(v: CalView) {
    app.calView = v;
    this.floatStart = null;
    this.pinnedMonth = null;
    this.popoverDay = null;
    this.scrollTick++;
  }

  goTo(d: Date, view?: CalView) {
    this.pinnedMonth = null;
    this.slot = null;
    this.anchor = startOfDay(d);
    if (view) this.setView(view);
    else if (this.floatStart && !this.days.some((x) => sameDay(x, this.anchor))) this.floatStart = this.anchor;
    this.popoverDay = null;
  }

  goToday() {
    const t = startOfDay(new Date());
    if (this.floatStart) this.floatStart = t;
    this.goTo(t);
    this.scrollTick++;
  }

  next7Days() {
    const t = startOfDay(new Date());
    this.pinnedMonth = null;
    app.calView = "week";
    this.floatStart = t;
    this.anchor = t;
    this.popoverDay = null;
    this.scrollTick++;
  }

  /** Previous / next page of the current view. */
  shift(dir: -1 | 1) {
    const a = this.view === "month" && this.pinnedMonth ? this.pinnedMonth : this.anchor;
    this.pinnedMonth = null;
    this.popoverDay = null;
    this.slot = null;
    if (this.view === "day") this.anchor = addDays(a, dir);
    else if (this.view === "month") {
      const last = new Date(a.getFullYear(), a.getMonth() + dir + 1, 0).getDate();
      this.anchor = new Date(a.getFullYear(), a.getMonth() + dir, Math.min(a.getDate(), last));
    } else {
      this.anchor = addDays(a, dir * 7);
      if (this.floatStart) this.floatStart = addDays(this.floatStart, dir * 7);
    }
  }

  /** Arrow keys: move the selected day, paging the view when it leaves the range. */
  moveDay(n: number) {
    this.selectedKey = null;
    this.slot = null;
    const next = addDays(this.anchor, n);
    if (this.view === "month") {
      // Stay on this page while the day is on it; follow the day off the page.
      const onPage = this.days.some((x) => sameDay(x, next));
      this.pinnedMonth = onPage ? this.monthBase : null;
    }
    if (this.floatStart && !this.days.some((x) => sameDay(x, next))) this.floatStart = addDays(this.floatStart, n > 0 ? 7 : -7);
    this.anchor = next;
  }

  // ---- Calendars ---------------------------------------------------------------------

  colorOf(o: { collectionId: number; color?: string | null }) {
    return o.color || this.colById.get(o.collectionId)?.color || DEFAULT_COLOR;
  }

  isReadOnly(collectionId: number) {
    return this.colById.get(collectionId)?.readOnly ?? false;
  }

  async toggleVisible(c: Collection) {
    // Hiding is instant (filtered here); showing needs the hidden calendar's events fetched.
    await davState.setVisible(c.id, !c.visible);
    this.scheduleRefresh(0);
  }

  get defaultCollectionId(): number | null {
    const w = this.writableCollections;
    const last = Number(app.settings["calendar.lastCollection"]);
    return (w.find((c) => c.id === last) ?? w.find((c) => /^personal/i.test(c.name)) ?? w[0])?.id ?? null;
  }

  // ---- Cache -------------------------------------------------------------------------

  private weeks = new Map<number, EventOccurrence[]>();
  private inflight = new Set<number>();
  private watched = new Map<string, [Date, Date]>();
  private gen = 0;
  private refreshSeq = 0;
  private settled: { key: string; after: number }[] = [];
  private settledEvents: { id: number; after: number }[] = [];
  private refreshTimer: ReturnType<typeof setTimeout> | null = null;

  private weekStarts(from: Date, to: Date): Date[] {
    const out: Date[] = [];
    for (let w = mondayOf(from); w < to; w = addDays(w, WEEK)) out.push(w);
    return out;
  }

  /** Keep [from, to) loaded; `id` names the watcher (main view, mini month). */
  watch(id: string, from: Date, to: Date) {
    this.watched.set(id, [from, to]);
    void this.fetchMissing(from, to);
  }

  private bucket(list: EventOccurrence[], weeks: Date[], into: Map<number, EventOccurrence[]>) {
    for (const w of weeks) {
      const f = unix(w);
      const t = unix(addDays(w, WEEK));
      into.set(f, list.filter((o) => occOverlaps(o, f, t)));
    }
  }

  private async fetchMissing(from: Date, to: Date) {
    const all = this.weekStarts(addDays(from, -WEEK), addDays(to, WEEK));
    const missing = all.filter((w) => !this.weeks.has(unix(w)) && !this.inflight.has(unix(w)));
    if (!missing.length) return;
    const span = this.weekStarts(missing[0], addDays(missing[missing.length - 1], WEEK));
    const gen = this.gen;
    for (const w of missing) this.inflight.add(unix(w));
    try {
      // A day's slack each side for all-day events (midnight UTC) in zones off UTC.
      const list = await dav.listEvents(unix(addDays(span[0], -1)), unix(addDays(span[span.length - 1], WEEK + 1)));
      if (gen !== this.gen) return;
      this.bucket(list, span, this.weeks);
      this.rev++;
    } catch (e) {
      app.notify(`Couldn't load the calendar: ${errText(e)}`);
    } finally {
      for (const w of missing) this.inflight.delete(unix(w));
    }
  }

  scheduleRefresh(ms = 120) {
    if (this.refreshTimer) clearTimeout(this.refreshTimer);
    this.refreshTimer = setTimeout(() => {
      this.refreshTimer = null;
      void this.refresh();
    }, ms);
  }

  /** Refetch every watched range and swap the cache in one go (no flicker). */
  async refresh() {
    const seq = ++this.refreshSeq;
    const gen = ++this.gen;
    const ranges = [...this.watched.values()];
    if (!ranges.length) return;
    const from = new Date(Math.min(...ranges.map(([f]) => f.getTime())));
    const to = new Date(Math.max(...ranges.map(([, t]) => t.getTime())));
    const weeks = this.weekStarts(addDays(from, -WEEK), addDays(to, WEEK));
    try {
      const list = await dav.listEvents(unix(addDays(weeks[0], -1)), unix(addDays(weeks[weeks.length - 1], WEEK + 1)));
      if (gen !== this.gen) return;
      const next = new Map<number, EventOccurrence[]>();
      this.bucket(list, weeks, next);
      this.weeks = next;
      this.inflight.clear();
      // Optimistic changes whose save finished before this refresh started are now real.
      const done = this.settled.filter((s) => s.after < seq);
      if (done.length) {
        this.settled = this.settled.filter((s) => s.after >= seq);
        const ov = new Map(this.overlay);
        for (const s of done) ov.delete(s.key);
        this.overlay = ov;
      }
      const doneEv = this.settledEvents.filter((s) => s.after < seq);
      if (doneEv.length) {
        this.settledEvents = this.settledEvents.filter((s) => s.after >= seq);
        const h = new Set(this.hiddenEvents);
        for (const s of doneEv) h.delete(s.id);
        this.hiddenEvents = h;
      }
      this.rev++;
    } catch (e) {
      app.notify(`Couldn't refresh the calendar: ${errText(e)}`);
    }
  }

  /** Visible occurrences touching [from, to), with optimistic changes applied. */
  occurrencesIn(from: Date, to: Date): EventOccurrence[] {
    void this.rev;
    const f = unix(from);
    const t = unix(to);
    const seen = new Map<string, EventOccurrence>();
    for (const w of this.weekStarts(from, to)) {
      const list = this.weeks.get(unix(w));
      if (!list) continue;
      for (const o of list) if (occOverlaps(o, f, t)) seen.set(occKey(o), o);
    }
    for (const [k, v] of this.overlay) {
      if (v && occOverlaps(v, f, t)) seen.set(k, v);
      else seen.delete(k);
    }
    const hidden = this.hiddenEvents;
    const cols = this.colById;
    return [...seen.values()]
      .filter((o) => !hidden.has(o.eventId) && cols.get(o.collectionId)?.visible !== false)
      .sort(byStart);
  }

  private setOverlay(key: string, v: EventOccurrence | null) {
    const ov = new Map(this.overlay);
    ov.set(key, v);
    this.overlay = ov;
  }

  private dropOverlay(key: string) {
    if (!this.overlay.has(key)) return;
    const ov = new Map(this.overlay);
    ov.delete(key);
    this.overlay = ov;
  }

  private settle(key: string) {
    this.settled.push({ key, after: this.refreshSeq });
    this.scheduleRefresh(0);
  }

  // ---- Selection ---------------------------------------------------------------------

  /** Select a day without paging (month view keeps its month for greyed days). */
  selectDay(d: Date) {
    if (this.view === "month") this.pinnedMonth = this.monthBase;
    this.anchor = startOfDay(d);
  }

  select(o: EventOccurrence | null) {
    this.selectedKey = o ? occKey(o) : null;
    if (o) this.slot = null;
  }

  /** The selected occurrence, if it's on screen. */
  get selected(): EventOccurrence | null {
    const k = this.selectedKey;
    if (!k) return null;
    return this.occurrencesIn(this.rangeFrom, this.rangeTo).find((o) => occKey(o) === k) ?? null;
  }

  // ---- Prompts -----------------------------------------------------------------------

  ask(p: Omit<PromptState, "resolve" | "okLabel"> & { okLabel?: string }): Promise<string | null> {
    this.prompt?.resolve(null);
    return new Promise((resolve) => {
      this.prompt = {
        okLabel: "OK",
        ...p,
        resolve: (v) => {
          this.prompt = null;
          resolve(v);
        },
      };
    });
  }

  readOnlyNotice(collectionId: number, what: string) {
    const name = this.colById.get(collectionId)?.name ?? "This calendar";
    app.notify(`"${name}" is read-only, so its events can't be ${what}.`, "info");
  }

  // ---- Opening and creating ----------------------------------------------------------

  /** Open an occurrence; a recurring one asks "this occurrence or the series" first. */
  async open(o: EventOccurrence) {
    this.select(o);
    if (!o.isRecurring) return this.openAs(o, "single");
    const ans = await this.ask({
      title: "Open Recurring Item",
      message: `"${o.title || "(No title)"}" is a recurring appointment. Do you want to open only this occurrence or the series?`,
      options: [
        { value: "occurrence", label: "Open this occurrence" },
        { value: "series", label: "Open the series" },
      ],
      value: "occurrence",
    });
    if (ans === "occurrence" || ans === "series") await this.openAs(o, ans);
  }

  async openAs(o: EventOccurrence, mode: "single" | "series" | "occurrence", openRecurrence = false, tab?: "main" | "tracking") {
    try {
      const ev = await dav.getEvent(o.eventId, mode === "occurrence" ? o.recurrenceId : null);
      this.editor = { event: ev, mode, readOnly: this.isReadOnly(ev.collectionId), openRecurrence, tab };
    } catch (e) {
      app.notify(`Couldn't open "${o.title}": ${errText(e)}`);
    }
  }

  newEvent(start: Date, end: Date, allDay: boolean, collectionId: number | null = null) {
    const col = collectionId ?? this.defaultCollectionId;
    if (col == null) {
      app.notify("Add a Nextcloud account with a calendar to create appointments.", "info");
      return;
    }
    const ev: CalEvent = {
      id: null,
      collectionId: col,
      uid: "",
      recurrenceId: null,
      title: "",
      location: "",
      description: "",
      start: allDay ? allDayValue(start) : unix(start),
      end: allDay ? allDayValue(end) : unix(end),
      allDay,
      timezone: allDay ? null : LOCAL_TZ,
      repeat: null,
      reminders: allDay ? [] : [15],
      showAs: allDay ? "free" : "busy",
      attendees: [],
      organizer: null,
    };
    this.editor = { event: ev, mode: "new", readOnly: false };
  }

  /** Ribbon "New Appointment" / Ctrl+N: the selected slot, else the next half hour today, else
   *  the start of working hours on the selected day. */
  newAppointment() {
    if (app.section !== "calendar") app.section = "calendar";
    const s = this.slot;
    if (s) return this.newEvent(atMinutes(s.day, s.start), atMinutes(s.day, s.end), false);
    const day = this.anchor;
    let start: number;
    if (sameDay(day, new Date())) {
      const n = new Date();
      start = Math.ceil((n.getHours() * 60 + n.getMinutes() + 1) / 30) * 30;
      if (start >= 24 * 60 - 30) start = this.workStart;
    } else start = this.workStart;
    this.newEvent(atMinutes(day, start), atMinutes(day, start + 30), false);
  }

  /** Ribbon "New Meeting": a new appointment with attendee fields and Send, inviting
   *  `people` (from a contact, say) to start with. */
  newMeeting(people: { name: string | null; email: string }[] = []) {
    this.newAppointment();
    const ed = this.editor;
    if (!ed) return;
    ed.meeting = true;
    ed.event.attendees = people.map((p) => ({ name: p.name, email: p.email, status: "needsAction", role: "REQ-PARTICIPANT" }));
  }

  /** True when the user organises this meeting (its organiser is one of their addresses). */
  isOrganiser(ev: Pick<CalEvent, "organizer">) {
    return !!ev.organizer && this.myEmails.has(ev.organizer.email.trim().toLowerCase());
  }

  /** The mail account a meeting's messages go from: the organiser's own, else null. */
  accountForOrganiser(email: string | null | undefined): number | null {
    const e = email?.trim().toLowerCase();
    if (!e) return null;
    const own = app.accounts.find((a) => a.email.trim().toLowerCase() === e);
    if (own) return own.id;
    // One of an account's own aliases: the engine sends a meeting organised as one from it.
    return app.accounts.find((a) => aliasList(app.settings[ACCOUNT_ALIASES + a.id]).includes(e))?.id ?? null;
  }

  /** The From account for a new meeting in this calendar: the mail account matching the
   *  Nextcloud account's user name (the whole address, else the same name at the server's
   *  domain, else the same name), else the first account. */
  defaultAccountFor(collectionId: number | null): number | null {
    const accts = app.accounts;
    if (!accts.length) return null;
    const col = collectionId != null ? this.colById.get(collectionId) : undefined;
    const dav = col ? this.accounts.find((a) => a.id === col.davAccountId) : undefined;
    if (dav) {
      const user = dav.username.trim().toLowerCase();
      let host = "";
      try {
        host = new URL(dav.serverUrl).hostname.toLowerCase();
      } catch {
        /* no host to match */
      }
      const exact = accts.find((a) => a.email.trim().toLowerCase() === user);
      if (exact) return exact.id;
      const named = accts.filter((a) => a.email.trim().toLowerCase().split("@")[0] === user);
      const local = named.find((a) => {
        const d = a.email.trim().toLowerCase().split("@")[1] ?? "";
        return !!d && (host === d || host.endsWith("." + d));
      });
      const pick = local ?? named[0];
      if (pick) return pick.id;
    }
    return accts[0].id;
  }

  /** "Send update to attendees?", as Outlook asks when the organiser saves a change. With
   *  only the attendee list changed it also offers to tell just those added or removed. */
  askSendUpdate(peopleOnly: boolean): Promise<MeetingNotify | null> {
    const dont = { value: "none", label: "Save without sending", hint: NO_SEND_HINT };
    const options = peopleOnly
      ? [
          { value: "addedOrRemoved", label: "Send updates only to added or removed attendees" },
          { value: "all", label: "Send updates to all attendees" },
          dont,
        ]
      : [{ value: "all", label: "Save and send update" }, dont];
    return this.ask({
      title: "Send Update to Attendees",
      message: "Send update to attendees?",
      options,
      value: options[0].value,
    }).then((v) => (v === "all" || v === "addedOrRemoved" || v === "none" ? v : null));
  }

  /** Sends a meeting from the editor (see `dav.sendMeeting`). Returns an error message, or
   *  null when saved (and sent as asked). */
  async sendMeeting(ev: CalEvent, accountId: number, scope: EditScope, notify: MeetingNotify): Promise<string | null> {
    try {
      const r = await dav.sendMeeting(ev, accountId, scope, notify);
      if (ev.id == null) app.setSetting("calendar.lastCollection", String(ev.collectionId));
      this.selectedKey = occKey({ eventId: r.eventId, recurrenceId: ev.recurrenceId });
      this.scheduleRefresh(0);
      if (r.error) {
        // Saved, but not all of its mail went. The window stays open on the saved meeting,
        // so sending again finishes the job instead of making a second meeting.
        const mode = this.editor?.mode ?? "new";
        let saved: CalEvent;
        try {
          saved = await dav.getEvent(r.eventId, mode === "occurrence" ? ev.recurrenceId : null);
        } catch {
          saved = { ...ev, id: r.eventId };
        }
        this.editor = {
          event: saved,
          mode: mode === "new" ? (saved.repeat ? "series" : "single") : mode,
          readOnly: false,
          meeting: true,
          error: r.error,
          // Only mail that certainly didn't go is sent again without asking; something
          // that may have gone is the user's call.
          retry: !r.unconfirmed?.length,
        };
        return null;
      }
      this.editor = null;
      app.notify(sentText(r, ev.id == null, notify), "info");
      return null;
    } catch (e) {
      return errText(e);
    }
  }

  /** Saves an event. A "this and following" change that would lose changed occurrences
   *  asks Outlook's question first and only then goes ahead. Returns the event's id, or
   *  null when the user chose not to. */
  private async saveEventAsking(ev: CalEvent, scope: EditScope): Promise<number | null> {
    try {
      return await dav.saveEvent(ev, scope);
    } catch (e) {
      if (scope !== "thisAndFollowing" || !errText(e).startsWith(CHANGES_LOST)) throw e;
      const ans = await this.ask({
        title: "Change Recurring Item",
        message: "Changes to some occurrences will be lost. Continue?",
        options: [],
        value: "continue",
        okLabel: "Continue",
      });
      if (ans !== "continue") return null;
      return await dav.saveEvent(ev, scope, true);
    }
  }

  /** Save from the editor. Returns an error message, or null when saved. An occurrence whose
   *  time or title changed asks whether the change is for it alone or for it and the
   *  occurrences after it (which splits the series, as Outlook and Google do). */
  async saveEditor(ev: CalEvent, scope: EditScope): Promise<string | null> {
    const before = this.editor?.event;
    if (scope === "thisOccurrence" && before && !isMeeting(before) && ev.recurrenceId != null) {
      const changed = ev.title !== before.title || ev.start !== before.start || ev.end !== before.end || ev.allDay !== before.allDay;
      if (changed) {
        const ans = await this.ask({
          title: "Change Recurring Item",
          message: `"${ev.title || "(No title)"}" is part of a series. Do you want to change just this occurrence or this and all the following ones?`,
          options: [
            { value: "thisOccurrence", label: "Just this one" },
            { value: "thisAndFollowing", label: "This and all following" },
          ],
          value: "thisOccurrence",
        });
        if (ans !== "thisOccurrence" && ans !== "thisAndFollowing") return "";
        scope = ans;
      }
    }
    try {
      const id = await this.saveEventAsking(ev, scope);
      if (id == null) return "";
      if (ev.id == null) app.setSetting("calendar.lastCollection", String(ev.collectionId));
      this.editor = null;
      // A split's new series starts at this occurrence, now known by its new start.
      this.selectedKey = occKey({ eventId: id, recurrenceId: scope === "thisAndFollowing" ? ev.start : ev.recurrenceId });
      this.scheduleRefresh(0);
      return null;
    } catch (e) {
      return errText(e);
    }
  }

  /** Delete an occurrence from the views; a recurring one asks "this one or the series". A
   *  meeting the user organises is cancelled instead (see `cancelMeeting`). */
  async deleteOcc(o: EventOccurrence) {
    if (this.isReadOnly(o.collectionId)) return this.readOnlyNotice(o.collectionId, "deleted");
    let scope: EditScope = "series";
    if (isMeeting(o)) {
      const series = await dav.getEvent(o.eventId, null).catch(() => null);
      if (series && this.isOrganiser(series)) return this.cancelMeeting(o.eventId, o.recurrenceId, o.isRecurring, o.title);
    }
    if (isMeeting(o)) {
      const ans = await this.askRemoveMeeting(o.isRecurring);
      if (!ans) return;
      scope = ans;
    } else if (o.isRecurring) {
      const ans = await this.ask({
        title: "Delete Recurring Item",
        message: `"${o.title || "(No title)"}" is a recurring appointment. Do you want to delete only this occurrence, this one and the ones after it, or the series?`,
        options: [
          { value: "thisOccurrence", label: "Delete this occurrence" },
          { value: "thisAndFollowing", label: "Delete this and all following" },
          { value: "series", label: "Delete the series" },
        ],
        value: "thisOccurrence",
        okLabel: "Delete",
      });
      if (ans !== "thisOccurrence" && ans !== "series" && ans !== "thisAndFollowing") return;
      scope = ans;
    }
    await this.remove(o.eventId, o.recurrenceId, scope, o.title, occKey(o));
  }

  /** A meeting is only taken off this calendar: the engine deletes it without Nextcloud
   *  telling the organiser (or, for a recurring one, removes just the occurrence asked). */
  private async askRemoveMeeting(recurring: boolean, fixed?: EditScope): Promise<EditScope | null> {
    const ans = await this.ask({
      title: "Remove Meeting",
      message: "Remove this meeting from your calendar? The organiser won't be told.",
      options:
        recurring && !fixed
          ? [
              { value: "thisOccurrence", label: "Remove this occurrence" },
              { value: "series", label: "Remove the series" },
            ]
          : [],
      value: fixed ?? (recurring ? "thisOccurrence" : "series"),
      okLabel: "Remove",
    });
    return ans === "thisOccurrence" || ans === "series" ? ans : null;
  }

  /** Delete from the editor, in the scope it was opened with. */
  async deleteFromEditor(ev: CalEvent, mode: EditorMode) {
    if (ev.id == null) {
      this.editor = null;
      return;
    }
    const scope: EditScope = mode === "occurrence" ? "thisOccurrence" : "series";
    if (isMeeting(ev) && this.isOrganiser(ev)) return this.cancelMeeting(ev.id, ev.recurrenceId, false, ev.title, scope);
    if (isMeeting(ev) && !(await this.askRemoveMeeting(mode === "occurrence" || !!ev.repeat, scope))) return;
    this.editor = null;
    await this.remove(ev.id, ev.recurrenceId, scope, ev.title, occKey({ eventId: ev.id, recurrenceId: ev.recurrenceId }));
  }

  /** Cancels a meeting the user organises, as Outlook does on Delete: a recurring one asks
   *  "this occurrence or the series" (unless `fixed`), then "Send cancellation to
   *  attendees?". Sending mails everyone a cancellation before the meeting is removed. */
  async cancelMeeting(id: number, rid: number | null, recurring: boolean, title: string, fixed?: EditScope) {
    const name = title || "(No title)";
    let scope: EditScope = fixed ?? "series";
    if (recurring && !fixed) {
      const pick = await this.ask({
        title: "Cancel Recurring Meeting",
        message: "\"" + name + "\" is a recurring meeting. Do you want to cancel only this occurrence or the series?",
        options: [
          { value: "thisOccurrence", label: "Cancel this occurrence" },
          { value: "series", label: "Cancel the series" },
        ],
        value: "thisOccurrence",
      });
      if (pick !== "thisOccurrence" && pick !== "series") return;
      scope = pick;
    }
    const one = scope === "thisOccurrence" && rid != null;
    const ans = await this.ask({
      title: "Cancel Meeting",
      message: "Send a cancellation to the attendees of " + (one ? "this occurrence of " : "") + "\"" + name + "\"?",
      options: [
        { value: "send", label: "Send the cancellation and delete the meeting" },
        { value: "quiet", label: "Delete without sending a cancellation", hint: "Not recommended: the attendees will still have it in their calendars." },
      ],
      value: "send",
    });
    if (ans !== "send" && ans !== "quiet") return;
    this.editor = null;
    const send = ans === "send";
    const key = occKey({ eventId: id, recurrenceId: one ? rid : null });
    await this.remove(id, rid, scope, title, key, async (i, r, sc) => {
      await dav.cancelMeeting(i, r, sc, send);
      app.notify(send ? "Cancellation sent for \"" + name + "\"." : "\"" + name + "\" was deleted. The attendees weren't told.", "info");
    });
  }

  private async remove(
    id: number,
    rid: number | null,
    scope: EditScope,
    title: string,
    key: string,
    op: (id: number, rid: number | null, scope: EditScope) => Promise<void> = dav.deleteEvent,
  ) {
    if (scope === "thisAndFollowing") {
      // Ends the series before this occurrence; the views catch up on the refresh.
      if (this.selectedKey === key) this.selectedKey = null;
      try {
        await op(id, rid, scope);
        this.scheduleRefresh(0);
      } catch (e) {
        app.notify(`Couldn't delete "${title || "(No title)"}": ${errText(e)}`);
      }
      return;
    }
    if (this.selectedKey === key || scope === "series") this.selectedKey = null;
    const series = scope === "series";
    if (series) this.hiddenEvents = new Set([...this.hiddenEvents, id]);
    else this.setOverlay(key, null);
    try {
      await op(id, series ? null : rid, scope);
      if (series) {
        this.settledEvents.push({ id, after: this.refreshSeq });
        this.scheduleRefresh(0);
      } else this.settle(key);
    } catch (e) {
      if (series) {
        const h = new Set(this.hiddenEvents);
        h.delete(id);
        this.hiddenEvents = h;
      } else this.dropOverlay(key);
      app.notify(`Couldn't delete "${title || "(No title)"}": ${errText(e)}`);
    }
  }

  /** Drag to move / resize. Recurring events ask "just this one or the entire series". */
  async reschedule(o: EventOccurrence, start: number, end: number) {
    if (start === o.start && end === o.end) return;
    if (this.isReadOnly(o.collectionId)) return this.readOnlyNotice(o.collectionId, "moved");
    if (isMeeting(o)) return app.notify(`${MEETING_NO_MOVE}.`, "info");
    const key = occKey(o);
    // Show it at the new time while we ask and save.
    this.setOverlay(key, { ...o, start, end });
    this.selectedKey = key;
    let scope: EditScope = "series";
    if (o.isRecurring) {
      const ans = await this.ask({
        title: "Change Recurring Item",
        message: `"${o.title || "(No title)"}" is part of a series. Do you want to change just this one, this one and the ones after it, or the entire series?`,
        options: [
          { value: "thisOccurrence", label: "Just this one" },
          { value: "thisAndFollowing", label: "This and all following" },
          { value: "series", label: "The entire series" },
        ],
        value: "thisOccurrence",
      });
      if (ans !== "thisOccurrence" && ans !== "series" && ans !== "thisAndFollowing") return this.dropOverlay(key);
      scope = ans;
    }
    try {
      if (o.isRecurring && scope === "series") {
        // In local days and wall-clock minutes, so the clock change doesn't add an hour.
        const m = shiftSeries(await dav.getEvent(o.eventId, null), o, start, end);
        if (typeof m === "string") {
          this.dropOverlay(key);
          return app.notify(m, "info");
        }
        await dav.saveEvent(m, "series");
      } else {
        const ev = await dav.getEvent(o.eventId, o.isRecurring ? o.recurrenceId : null);
        ev.start = start;
        ev.end = end;
        if ((await this.saveEventAsking(ev, scope)) == null) return this.dropOverlay(key);
      }
      this.settle(key);
    } catch (e) {
      this.dropOverlay(key);
      app.notify(`Couldn't move "${o.title || "(No title)"}": ${errText(e)} It's back where it was.`);
    }
  }

  // ---- Keyboard ----------------------------------------------------------------------

  /** Calendar keys (window capture, so Ctrl+N etc. don't reach the mail shortcuts). */
  onKey(e: KeyboardEvent) {
    const t = e.target as HTMLElement | null;
    if (this.editor || this.prompt) {
      // The event window and prompts are modal: keys outside them (focus lost to the page)
      // mustn't reach the app's shortcuts, which could switch section and drop the edit.
      if (!t?.closest?.(".win, .dialog, .menu")) {
        e.preventDefault();
        e.stopPropagation();
      }
      return;
    }
    if (app.section !== "calendar" || app.dialog || app.menu || app.backstage) return;
    const ctrl = e.ctrlKey || e.metaKey;
    const key = e.key.length === 1 ? e.key.toLowerCase() : e.key;
    const take = () => {
      e.preventDefault();
      e.stopPropagation();
    };
    if (ctrl && !e.altKey && !e.shiftKey && key === "n") {
      take();
      this.newAppointment();
      return;
    }
    if (t?.closest?.("input, textarea, select, [contenteditable='true'], [contenteditable='']")) return;
    if (ctrl && e.altKey && ["1", "2", "3", "4"].includes(key)) {
      take();
      this.setView((["day", "workweek", "week", "month"] as CalView[])[Number(key) - 1]);
      return;
    }
    if (ctrl || e.altKey) return;
    // Buttons keep Enter and the arrows to themselves.
    if (t?.closest?.("button, a[href]") && !t.closest("[data-calview]")) return;
    const month = this.view === "month";
    switch (key) {
      case "ArrowLeft":
        take();
        this.moveDay(-1);
        break;
      case "ArrowRight":
        take();
        this.moveDay(1);
        break;
      case "ArrowUp":
        take();
        if (month || this.view === "week" || this.view === "workweek") this.moveDay(-7);
        else this.moveDay(-1);
        break;
      case "ArrowDown":
        take();
        if (month || this.view === "week" || this.view === "workweek") this.moveDay(7);
        else this.moveDay(1);
        break;
      case "PageUp":
        take();
        this.shift(-1);
        break;
      case "PageDown":
        take();
        this.shift(1);
        break;
      case "t":
        take();
        this.goToday();
        break;
      case "Delete": {
        const o = this.selected;
        if (o) {
          take();
          void this.deleteOcc(o);
        }
        break;
      }
      case "Enter": {
        const o = this.selected;
        take();
        if (o) void this.open(o);
        else this.newAppointment();
        break;
      }
      case "Escape":
        if (this.popoverDay || this.selectedKey || this.slot) {
          take();
          this.popoverDay = null;
          this.selectedKey = null;
          this.slot = null;
        }
        break;
    }
  }
}

/** What was sent, for the notice after Send / Send Update. */
function sentText(r: MeetingSent, isNew: boolean, notify: MeetingNotify) {
  const n = (k: number) => (k === 1 ? "1 attendee" : k + " attendees");
  if (notify === "none") return "Saved. The attendees weren't told.";
  const parts: string[] = [];
  if (r.invited.length) parts.push((isNew ? "Invitation" : "Update") + " sent to " + n(r.invited.length));
  if (r.cancelled.length) parts.push("cancellation sent to " + n(r.cancelled.length));
  if (!parts.length) return "Saved. Nobody needed an update.";
  const text = parts.join("; ") + ".";
  return text[0].toUpperCase() + text.slice(1);
}

export const cal = new CalState();
