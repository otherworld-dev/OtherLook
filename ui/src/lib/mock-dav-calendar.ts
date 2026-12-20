// Mock for the calendar commands (list_events, get_event, save_event, delete_event,
// get_invitation, respond_invitation); see mock-dav.ts.
//
// A lived-in sample schedule (fictional people and places only) built around the current
// week: studio sessions, a weekly mentoring session with a
// moved occurrence and a cancelled one, evening choir practice, meetings with attendees,
// overlapping meetings, a multi-day all-day event, yearly birthdays on a read-only calendar
// and events either side of the late-October clock change. Recurrences are expanded in
// local wall-clock time, so a 09:00 series stays at 09:00 across the DST change.
//
// Mock-only URL parameters: calstress=N adds N extra events this week; calfail=1 makes
// every save and delete fail (to see the optimistic update revert).
//
// The calendars come from mock-dav-people.ts (`mockCollections()`); the events are seeded the
// first time a calendar command runs with calendars present (none with ?nodav=1 until an
// account is added).

import { NULL, registerDavMock } from "./mock-dav";
import { emitCollectionsChanged, mockCollections, registerCollectionCounter } from "./mock-dav-people";
import type { Attendee, AttendeeStatus, CalEvent, Collection, EditScope, EventOccurrence, Invitation, Repeat } from "./types-dav";
import type { MeetingNotify, MeetingReply, MeetingSent } from "./types-dav";

/** Deep copy (JSON, like the Tauri bridge: also unwraps Svelte state proxies). */
const clone = <T>(x: T): T => JSON.parse(JSON.stringify(x)) as T;
const params = typeof location !== "undefined" ? new URLSearchParams(location.search) : new URLSearchParams();
const TZ = Intl.DateTimeFormat().resolvedOptions().timeZone || "Europe/London";
const DAY = 86400;
const MY_EMAILS = ["alex@example.com", "alex@example.net", "help@sample.example.org"];
const ME: Attendee = { name: "Alex Example", email: "alex@example.com", status: "accepted", role: "REQ-PARTICIPANT" };

// ---- Calendars ----------------------------------------------------------------------------

/** The calendars: the people mock's live collection list. */
const collections = (): Collection[] => mockCollections().filter((c) => c.kind === "calendar");

// ---- Event store ---------------------------------------------------------------------------

interface Stored {
  ev: CalEvent;
  /** RECURRENCE-ID → the moved or edited occurrence. */
  overrides: Map<number, CalEvent>;
  exdates: Set<number>;
}

const store = new Map<number, Stored>();
let nextId = 1;

/** Invitation mail ids (mock only: the mock mailbox has no .ics mail), see get_invitation. */
export const MOCK_INVITATION_IDS = { designReview: 900001, steeringGroup: 900002, cancelled: 900003, published: 900004 } as const;
/** Mock responses to the sample meeting the user organises (see get_meeting_reply): one from
 *  the attendee, one sent by someone else in their name. */
export const MOCK_REPLY_IDS = { accepted: 900005, spoofed: 900006 } as const;
const invitationUids: Record<number, string> = {};
const invitationStatus = new Map<number, AttendeeStatus>();

function mulberry32(seed: number) {
  return () => {
    seed |= 0;
    seed = (seed + 0x6d2b79f5) | 0;
    let t = Math.imul(seed ^ (seed >>> 15), 1 | seed);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

const person = (name: string, email: string, status: AttendeeStatus = "accepted", role = "REQ-PARTICIPANT"): Attendee => ({
  name,
  email,
  status,
  role,
});
const ROBIN = person("Robin Example", "robin@example.com");
const JORDAN = person("Jordan Placeholder", "jordan@placeholder.example.com");
const CASEY = person("Casey Demo", "casey@demo.example.com");
const TAYLOR = person("Taylor Specimen", "taylor@specimen.example.com");
const RILEY = person("Riley Mockup", "riley@mockup.example.com");
const QUINN = person("Quinn Fixture", "quinn@fixture.example.com");
const JAMIE = person("Jamie Prototype", "jamie@prototype.example.com");

function weekly(byDay: string[], extra: Partial<Repeat> = {}): Repeat {
  return { freq: "weekly", interval: 1, byDay, until: null, count: null, rawRule: null, ...extra };
}

function lastSundayOfOctober(year: number) {
  const d = new Date(year, 9, 31);
  d.setDate(d.getDate() - d.getDay());
  return d;
}

function seed(cols: Collection[]) {
  const byName = (re: RegExp) => cols.find((c) => c.kind === "calendar" && re.test(c.name));
  const writable = cols.filter((c) => c.kind === "calendar" && c.supportsEvents && !c.readOnly);
  const fallback = writable[0] ?? cols[0];
  const P = (byName(/^personal/i) ?? fallback).id;
  const W = (byName(/^work/i) ?? fallback).id;
  const O = (byName(/example studio/i) ?? byName(/^work/i) ?? fallback).id;
  const B = (byName(/birthday/i) ?? fallback).id;

  const now = new Date();
  const M = new Date(now.getFullYear(), now.getMonth(), now.getDate());
  M.setDate(M.getDate() - ((M.getDay() + 6) % 7));
  const at = (day: number, h: number, m = 0) => new Date(M.getFullYear(), M.getMonth(), M.getDate() + day, h, m).getTime() / 1000;
  const date = (day: number) => Date.UTC(M.getFullYear(), M.getMonth(), M.getDate() + day) / 1000;

  const add = (o: Partial<CalEvent> & { collectionId: number; title: string; start: number; end: number }, edit?: (s: Stored) => void) => {
    const id = nextId++;
    const ev: CalEvent = {
      id,
      uid: `${id.toString(16).padStart(6, "0")}-mock@otherlook`,
      recurrenceId: null,
      location: "",
      description: "",
      allDay: false,
      timezone: o.allDay ? null : TZ,
      repeat: null,
      reminders: o.allDay ? [] : [15],
      showAs: o.allDay ? "free" : "busy",
      attendees: [],
      organizer: null,
      ...o,
    };
    const s: Stored = { ev, overrides: new Map(), exdates: new Set() };
    edit?.(s);
    store.set(id, s);
    return s;
  };

  // Series. They start ten weeks back, so they cross the late-October clock change.
  add({
    collectionId: P,
    title: "Choir practice (sample)",
    location: "Example Community Hall",
    start: at(-70, 19),
    end: at(-70, 20, 30),
    repeat: weekly(["MO", "WE"]),
    reminders: [],
  });
  add({
    collectionId: W,
    title: "Studio session (sample)",
    location: "Example Studio, Unit 4",
    description: "Sample description: bring the example laptop.",
    start: at(-69, 9),
    end: at(-69, 13),
    repeat: weekly(["TU", "TH"]),
  });
  const supervision = add({
    collectionId: W,
    title: "Mentoring session (sample)",
    location: "Room 1, Example Building",
    description: "Sample agenda in the shared notes.",
    start: at(-68, 14),
    end: at(-68, 15),
    repeat: weekly(["WE"]),
    organizer: ROBIN,
    attendees: [{ ...ROBIN, role: "CHAIR" }, { ...ME }],
  });
  // This week's mentoring session moves to Thursday afternoon; next week's is cancelled.
  {
    const rid = at(2, 14);
    supervision.overrides.set(rid, {
      ...clone(supervision.ev),
      recurrenceId: rid,
      repeat: null,
      start: at(3, 15, 30),
      end: at(3, 16, 30),
      description: "Moved to Thursday (sample data).",
    });
    supervision.exdates.add(at(9, 14));
  }
  add({
    collectionId: O,
    title: "Weekly planning (sample)",
    location: "Online",
    start: at(-63, 9, 30),
    end: at(-63, 10),
    repeat: weekly(["MO"]),
  });
  add({
    collectionId: O,
    title: "Support hour (sample)",
    start: at(-63, 16),
    end: at(-63, 17),
    repeat: weekly(["MO"]),
    reminders: [5],
  });
  add({
    collectionId: P,
    title: "Sample run",
    location: "Example Park",
    start: at(-61, 9),
    end: at(-61, 10),
    repeat: weekly(["SA"]),
    reminders: [60],
  });
  // A rule the editor can't represent: shown read-only with a Replace option.
  add({
    collectionId: O,
    title: "Monthly admin (sample)",
    description: "Sample series with a rule the editor can't show.",
    start: at(-3, 10),
    end: at(-3, 11),
    repeat: { freq: "monthly", interval: 1, byDay: [], until: null, count: null, rawRule: "FREQ=MONTHLY;BYDAY=MO,TU,WE,TH,FR;BYSETPOS=-1" },
  });

  // This week.
  add({ collectionId: O, title: "Quarterly planning", location: "Example Office", start: at(0, 10), end: at(0, 11, 30) });
  add({ collectionId: W, title: "Focus time (flexible)", start: at(0, 13, 30), end: at(0, 15, 30), showAs: "free", reminders: [] });
  add({
    collectionId: O,
    title: "Demo meeting: example review",
    location: "Online",
    description: "Sample agenda: item one, item two, item three.",
    start: at(1, 14),
    end: at(1, 15),
    organizer: JORDAN,
    attendees: [{ ...JORDAN, role: "CHAIR" }, { ...ME }, TAYLOR, { ...CASEY, status: "tentative" }, { ...JAMIE, status: "declined" }],
  });
  add({ collectionId: P, title: "Dentist", location: "Example Dental", start: at(1, 17), end: at(1, 17, 45), reminders: [60] });
  add({ collectionId: O, title: "Budget check-in", location: "Online", start: at(2, 10), end: at(2, 11) });
  add({
    collectionId: O,
    title: "Supplier call: Sample Supplies Ltd",
    location: "Phone",
    start: at(2, 10, 30),
    end: at(2, 12),
    organizer: QUINN,
    attendees: [{ ...QUINN, role: "CHAIR" }, { ...ME }],
  });
  add({ collectionId: P, title: "Coffee with Taylor", location: "Example Cafe", start: at(2, 11), end: at(2, 11, 30) });
  add({
    collectionId: P,
    title: "Riley away (sample)",
    start: date(2),
    end: date(7),
    allDay: true,
    showAs: "free",
  });
  const design = add({
    collectionId: O,
    title: "Design review: sample calendar",
    location: "Example Room 2",
    description: "Sample agenda: walk through the example views, then questions.",
    start: at(3, 14),
    end: at(3, 15),
    organizer: CASEY,
    attendees: [{ ...CASEY, role: "CHAIR" }, { ...ME, status: "needsAction" }, RILEY, { ...TAYLOR, status: "needsAction" }],
  });
  invitationUids[MOCK_INVITATION_IDS.designReview] = design.ev.uid;
  add({ collectionId: O, title: "Onboarding prep", start: at(4, 13), end: at(4, 16) });
  add({
    collectionId: O,
    title: "Customer demo: Example Co",
    location: "Online",
    start: at(4, 14),
    end: at(4, 15),
    organizer: { ...ME },
    attendees: [{ ...ME, role: "CHAIR" }, RILEY, { ...QUINN, status: "tentative" }],
  });
  add({ collectionId: W, title: "Drinks (sample)", location: "The Example Arms", start: at(4, 17), end: at(4, 19), showAs: "tentative" });
  add({ collectionId: P, title: "Dinner with friends (sample)", start: at(5, 19), end: at(5, 22, 30), reminders: [120] });
  add({ collectionId: P, title: "Long walk (sample)", location: "Example Coast", start: at(6, 10), end: at(6, 14) });
  // d1031: a series of set dates (RDATE only, from another app), and reminders OtherLook
  // can show but not make (e-mail) or at a set time.
  add({
    collectionId: P,
    title: "Piano lesson (sample)",
    location: "Example Music School",
    start: at(1, 8),
    end: at(1, 8, 45),
    repeat: {
      freq: "daily", interval: 1, byDay: [], until: null, count: null, rawRule: null,
      customDates: [at(1, 8), at(3, 8), at(10, 8), at(24, 8)],
    },
  });
  add({
    collectionId: W,
    title: "Sample report due",
    start: at(2, 14),
    end: at(2, 15),
    reminders: [60],
    extraReminders: [
      { kind: "email", minutesBefore: 1440, at: null },
      { kind: "display", minutesBefore: null, at: at(1, 17) },
    ],
  });

  // Next weeks.
  add({
    collectionId: W,
    title: "Example Conference",
    location: "Exampleton",
    start: date(14),
    end: date(17),
    allDay: true,
    showAs: "oof",
  });
  add({ collectionId: W, title: "Travel to Exampleton", start: at(13, 15), end: at(13, 18, 30), location: "Sampletown → Exampleton" });
  add({
    collectionId: O,
    title: "Steering group (sample)",
    location: "Online",
    start: at(8, 10),
    end: at(8, 11),
    organizer: JORDAN,
    attendees: [{ ...JORDAN, role: "CHAIR" }, { ...ME }, TAYLOR, RILEY],
  });

  // Birthdays (yearly, read-only calendar).
  const bday = (name: string, month: number, day: number, born: number) =>
    add({
      collectionId: B,
      title: `${name}'s birthday`,
      start: Date.UTC(born, month - 1, day) / 1000,
      end: Date.UTC(born, month - 1, day + 1) / 1000,
      allDay: true,
      repeat: { freq: "yearly", interval: 1, byDay: [], until: null, count: null, rawRule: null },
      showAs: "free",
      reminders: [],
    });
  const fri = new Date(M.getFullYear(), M.getMonth(), M.getDate() + 4);
  bday("Taylor Specimen", fri.getMonth() + 1, fri.getDate(), 1990);
  bday("Quinn Fixture", 10, 29, 1987);
  bday("Riley Mockup", 11, 19, 1992);
  bday("Pat Example", 12, 3, 1995);
  bday("Casey Demo", 1, 14, 1984);
  bday("Jamie Prototype", 3, 30, 1991);

  // The late-October clock change.
  const dst = lastSundayOfOctober(now.getMonth() >= 9 ? now.getFullYear() : now.getFullYear() - 1);
  const dstDate = Date.UTC(dst.getFullYear(), dst.getMonth(), dst.getDate()) / 1000;
  add({ collectionId: P, title: "Clocks go back", start: dstDate, end: dstDate + DAY, allDay: true, showAs: "free" });
  add({
    collectionId: O,
    title: "Server maintenance window (sample)",
    location: "server.example.org",
    description: "Sample event across the clock change: 23:00 to 03:00 local is five hours, not four.",
    start: new Date(dst.getFullYear(), dst.getMonth(), dst.getDate() - 1, 23).getTime() / 1000,
    end: new Date(dst.getFullYear(), dst.getMonth(), dst.getDate(), 3).getTime() / 1000,
  });

  // A few one-offs in the surrounding weeks so paging around looks lived-in.
  const rnd = mulberry32(20261102);
  const POOL: [string, number, number, string][] = [
    ["Call with Jamie Prototype", O, 30, "Online"],
    ["Writing time (sample)", W, 120, ""],
    ["Reading group", W, 60, "Room 101"],
    ["Customer onboarding: Example Co", O, 60, "Online"],
    ["Admin hour (sample)", O, 30, ""],
    ["Piano lesson (sample)", P, 45, "Example Music School"],
    ["Release planning", O, 60, ""],
    ["Seminar: sample topic", W, 90, "Lecture theatre B"],
    ["Haircut", P, 30, "Example Street"],
    ["1:1 with Riley", O, 30, "Online"],
    ["Sample form due", W, 30, ""],
    ["Car service", P, 60, "Example Garage"],
  ];
  for (let w = -9; w <= 9; w++) {
    if (w === 0) continue;
    const n = 3 + Math.floor(rnd() * 4);
    for (let i = 0; i < n; i++) {
      const [title, c, mins, location] = POOL[Math.floor(rnd() * POOL.length)];
      const d = w * 7 + Math.floor(rnd() * 5);
      const h = 9 + Math.floor(rnd() * 8);
      const m = rnd() < 0.5 ? 0 : 30;
      if (w === 2 && d % 7 <= 2) continue; // conference
      add({ collectionId: c, title, location, start: at(d, h, m), end: at(d, h, m + mins) });
    }
  }

  // Stress test: lots of events this week.
  const stress = Number(params.get("calstress") ?? 0);
  if (stress > 0) {
    const r = mulberry32(7);
    const ids = writable.map((c) => c.id);
    for (let i = 0; i < stress; i++) {
      const d = Math.floor(r() * 7);
      const h = 7 + Math.floor(r() * 12);
      const m = Math.floor(r() * 4) * 15;
      const len = 15 * (1 + Math.floor(r() * 8));
      add({ collectionId: ids[i % ids.length], title: `Stress event ${i + 1}`, start: at(d, h, m), end: at(d, h, m + len) });
    }
  }

  // Invitations that aren't in the calendar yet.
  invitationUids[MOCK_INVITATION_IDS.steeringGroup] = "steering-sample@example.com";
  invitationUids[MOCK_INVITATION_IDS.published] = "seminar-published@example.com";

  // A meeting the user organises, with every kind of answer (fictional people only).
  const sample = add({
    collectionId: P,
    title: "Sample project meeting",
    location: "Example Room 1",
    description: "Sample agenda: item one, item two.",
    start: at(2, 15),
    end: at(2, 16),
    organizer: { ...ME, role: "CHAIR" },
    attendees: [{ ...ME, role: "CHAIR" }, ...SAMPLE_PEOPLE],
  });
  sampleMeetingId = sample.ev.id;
}

let seeded = false;
function ensureSeeded() {
  if (seeded) return;
  const cols = collections().filter((c) => c.supportsEvents);
  if (!cols.length) return;
  seeded = true;
  seed(cols);
}

registerCollectionCounter((id) => {
  let n = 0;
  for (const s of store.values()) if (s.ev.collectionId === id) n++;
  return n;
});

// ---- Recurrence expansion -----------------------------------------------------------------

const DAY_CODES = ["MO", "TU", "WE", "TH", "FR", "SA", "SU"];

function weekday(t: number, allDay: boolean) {
  const d = new Date(t * 1000);
  return ((allDay ? d.getUTCDay() : d.getDay()) + 6) % 7;
}

/** Adds days in wall-clock time (local for timed events, UTC dates for all-day ones). */
function addDays(t: number, days: number, allDay: boolean) {
  if (allDay) return t + days * DAY;
  const d = new Date(t * 1000);
  d.setDate(d.getDate() + days);
  return d.getTime() / 1000;
}

/** Adds months, or null when the day doesn't exist in that month (31st, 29 February). */
function addMonths(t: number, months: number, allDay: boolean): number | null {
  const d = new Date(t * 1000);
  if (allDay) {
    const r = new Date(Date.UTC(d.getUTCFullYear(), d.getUTCMonth() + months, d.getUTCDate()));
    return r.getUTCDate() === d.getUTCDate() ? r.getTime() / 1000 : null;
  }
  const r = new Date(d.getFullYear(), d.getMonth() + months, d.getDate(), d.getHours(), d.getMinutes(), d.getSeconds());
  return r.getDate() === d.getDate() ? r.getTime() / 1000 : null;
}

/** Every occurrence start of a series before `to`, honouring COUNT and UNTIL. */
function seriesStarts(ev: CalEvent, to: number): number[] {
  const r = ev.repeat!;
  if (r.customDates?.length) return r.customDates.filter((t) => t >= ev.start && t < to);
  const iv = Math.max(1, r.interval || 1);
  const until = r.until ?? Infinity;
  const count = r.count ?? Infinity;
  const out: number[] = [];
  let n = 0;
  let guard = 0;
  /** false = stop. */
  const push = (t: number) => {
    if (++guard > 20000) return false;
    if (t < ev.start) return true;
    if (t >= to || t > until || n >= count) return false;
    out.push(t);
    n++;
    return true;
  };
  switch (r.freq) {
    case "daily":
      for (let k = 0; push(addDays(ev.start, k, ev.allDay)); k += iv);
      break;
    case "weekly": {
      const days = (r.byDay.length ? r.byDay.map((c) => DAY_CODES.indexOf(c.slice(-2))).filter((i) => i >= 0) : [weekday(ev.start, ev.allDay)]).sort();
      const weekStart = addDays(ev.start, -weekday(ev.start, ev.allDay), ev.allDay);
      outer: for (let w = 0; ; w += iv) {
        for (const d of days) if (!push(addDays(weekStart, w * 7 + d, ev.allDay))) break outer;
      }
      break;
    }
    case "monthly":
    case "yearly": {
      const step = r.freq === "monthly" ? iv : iv * 12;
      for (let k = 0; k < 12000; k += step) {
        const t = addMonths(ev.start, k, ev.allDay);
        if (t != null && !push(t)) break;
      }
      break;
    }
  }
  return out;
}

function myStatus(e: CalEvent): AttendeeStatus | null {
  const me = e.attendees.find((a) => MY_EMAILS.includes(a.email.toLowerCase()));
  return me ? me.status : null;
}

function toOcc(s: Stored, e: CalEvent, rid: number | null): EventOccurrence {
  return {
    eventId: s.ev.id!,
    collectionId: s.ev.collectionId,
    recurrenceId: rid,
    title: e.title,
    location: e.location,
    start: e.start,
    end: e.end,
    allDay: e.allDay,
    isRecurring: !!s.ev.repeat,
    hasAttendees: e.attendees.length > 0,
    myStatus: myStatus(e),
    showAs: e.showAs,
    color: null,
  };
}

const overlaps = (start: number, end: number, from: number, to: number) => start < to && Math.max(end, start + 1) > from;

function expand(s: Stored, from: number, to: number): EventOccurrence[] {
  const ev = s.ev;
  if (!ev.repeat) return overlaps(ev.start, ev.end, from, to) ? [toOcc(s, ev, null)] : [];
  const out: EventOccurrence[] = [];
  const dur = ev.end - ev.start;
  for (const t of seriesStarts(ev, to)) {
    if (s.exdates.has(t) || s.overrides.has(t)) continue;
    if (t + dur > from || (dur === 0 && t >= from)) out.push(toOcc(s, { ...ev, start: t, end: t + dur }, t));
  }
  for (const [rid, o] of s.overrides) {
    if (!s.exdates.has(rid) && overlaps(o.start, o.end, from, to)) out.push(toOcc(s, o, rid));
  }
  return out;
}

// ---- Commands -------------------------------------------------------------------------------

const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));

/** collectionsChanged after the command returns, like the engine after a local write. */
function changed(...collectionIds: number[]) {
  emitCollectionsChanged([...new Set(collectionIds)]);
}

function writableCollection(id: number): Collection {
  const c = collections().find((x) => x.id === id);
  if (!c) throw "That calendar no longer exists.";
  if (c.readOnly) throw `"${c.name}" is read-only.`;
  if (!c.supportsEvents) throw `"${c.name}" doesn't hold events.`;
  return c;
}

function failIfAsked() {
  if (params.get("calfail") === "1") throw "The server didn't accept the change (HTTP 412). It was changed elsewhere.";
}

async function listEvents(from: number, to: number): Promise<EventOccurrence[]> {
  const visible = new Set(collections().filter((c) => c.visible).map((c) => c.id));
  const out: EventOccurrence[] = [];
  for (const s of store.values()) if (visible.has(s.ev.collectionId)) out.push(...expand(s, from, to));
  return out.sort((a, b) => a.start - b.start || b.end - a.end);
}

function getEvent(id: number, recurrenceId: number | null): CalEvent {
  const s = store.get(id);
  if (!s) throw "That event no longer exists.";
  if (recurrenceId == null || !s.ev.repeat) return clone(s.ev);
  const o = s.overrides.get(recurrenceId);
  if (o) return { ...clone(o), id, uid: s.ev.uid, recurrenceId, repeat: null };
  const dur = s.ev.end - s.ev.start;
  return { ...clone(s.ev), recurrenceId, start: recurrenceId, end: recurrenceId + dur, repeat: null };
}

async function saveEvent(event: CalEvent, scope: EditScope): Promise<number> {
  failIfAsked();
  if (event.end < event.start) throw "The end time is before the start time.";
  writableCollection(event.collectionId);
  const e = clone(event);
  if (e.id == null) {
    const id = nextId++;
    const uid = e.uid || `${crypto.randomUUID()}@otherlook`;
    store.set(id, { ev: { ...e, id, uid, recurrenceId: null }, overrides: new Map(), exdates: new Set() });
    changed(e.collectionId);
    return id;
  }
  const s = store.get(e.id);
  if (!s) throw "That event no longer exists.";
  writableCollection(s.ev.collectionId);
  const before = s.ev.collectionId;
  if (scope === "thisOccurrence" && s.ev.repeat && e.recurrenceId != null) {
    s.overrides.set(e.recurrenceId, { ...e, uid: s.ev.uid, collectionId: s.ev.collectionId, repeat: null });
    changed(before);
    return e.id;
  }
  if (scope === "thisAndFollowing" && s.ev.repeat && e.recurrenceId != null && e.recurrenceId > s.ev.start) {
    // Split: the original ends before the occurrence, a new series starts there.
    const rid = e.recurrenceId;
    const r = s.ev.repeat;
    const left = seriesStarts(s.ev, rid).length;
    const delta = e.start - rid;
    const id = nextId++;
    const rest: CalEvent = {
      ...e, id, uid: `${crypto.randomUUID()}@otherlook`, recurrenceId: null, collectionId: e.collectionId,
      repeat: {
        ...r,
        count: r.count != null ? Math.max(1, r.count - left) : null,
        until: r.until != null ? r.until + delta : null,
        customDates: r.customDates?.filter((t) => t >= rid).map((t) => t + delta),
      },
    };
    const later = <T,>(m: Map<number, T>) => new Map([...m].filter(([k]) => k > rid).map(([k, v]) => [k + delta, v] as [number, T]));
    store.set(id, {
      ev: rest,
      overrides: new Map([...later(s.overrides)].map(([k, v]) => [k, { ...v, id, recurrenceId: k }])),
      exdates: new Set([...s.exdates].filter((k) => k > rid).map((k) => k + delta)),
    });
    s.ev = { ...s.ev, repeat: { ...r, count: r.count != null ? left : null, until: r.count != null ? null : rid - 1, customDates: r.customDates?.filter((t) => t < rid) } };
    for (const k of [...s.overrides.keys()]) if (k >= rid) s.overrides.delete(k);
    for (const k of [...s.exdates]) if (k >= rid) s.exdates.delete(k);
    changed(before, e.collectionId);
    return id;
  }
  if (scope === "thisAndFollowing") {
    // From the first occurrence it's the whole series, still repeating.
    e.repeat = e.repeat ?? s.ev.repeat;
    if (e.recurrenceId != null) s.overrides.delete(e.recurrenceId);
  }
  const next: CalEvent = { ...e, uid: s.ev.uid, recurrenceId: null };
  const delta = next.start - s.ev.start;
  if (!next.repeat) {
    s.overrides.clear();
    s.exdates.clear();
  } else if (delta) {
    // Moving the series moves its exceptions' RECURRENCE-IDs with it.
    s.overrides = new Map([...s.overrides].map(([k, v]) => [k + delta, { ...v, recurrenceId: k + delta }]));
    s.exdates = new Set([...s.exdates].map((k) => k + delta));
  }
  s.ev = next;
  changed(before, next.collectionId);
  return e.id;
}

async function deleteEvent(id: number, recurrenceId: number | null, scope: EditScope) {
  failIfAsked();
  const s = store.get(id);
  if (!s) return;
  writableCollection(s.ev.collectionId);
  if (scope === "thisOccurrence" && recurrenceId != null && s.ev.repeat) {
    s.exdates.add(recurrenceId);
    s.overrides.delete(recurrenceId);
  } else if (scope === "thisAndFollowing" && recurrenceId != null && s.ev.repeat && recurrenceId > s.ev.start) {
    const r = s.ev.repeat;
    const left = seriesStarts(s.ev, recurrenceId).length;
    s.ev = { ...s.ev, repeat: { ...r, count: r.count != null ? left : null, until: r.count != null ? null : recurrenceId - 1, customDates: r.customDates?.filter((t) => t < recurrenceId) } };
    for (const k of [...s.overrides.keys()]) if (k >= recurrenceId) s.overrides.delete(k);
    for (const k of [...s.exdates]) if (k >= recurrenceId) s.exdates.delete(k);
  } else {
    store.delete(id);
  }
  changed(s.ev.collectionId);
}

function findByUid(uid: string) {
  for (const s of store.values()) if (s.ev.uid === uid) return s;
  return null;
}

async function getInvitation(messageId: number): Promise<Invitation | null> {
  const uid = invitationUids[messageId];
  if (!uid) return null;
  const existing = findByUid(uid);
  if (messageId === MOCK_INVITATION_IDS.steeringGroup || (!existing && messageId === MOCK_INVITATION_IDS.designReview)) {
    const now = new Date();
    const M = new Date(now.getFullYear(), now.getMonth(), now.getDate());
    M.setDate(M.getDate() - ((M.getDay() + 6) % 7));
    const t = (day: number, h: number) => new Date(M.getFullYear(), M.getMonth(), M.getDate() + day, h).getTime() / 1000;
    const status = invitationStatus.get(messageId) ?? "needsAction";
    const event: CalEvent = existing
      ? clone(existing.ev)
      : {
          id: null,
          collectionId: 0,
          uid,
          recurrenceId: null,
          title: "Steering group: sample agenda",
          location: "Online",
          description: "Sample session: item one, item two.",
          start: t(3, 10),
          end: t(3, 11),
          allDay: false,
          timezone: TZ,
          repeat: null,
          reminders: [15],
          showAs: "busy",
          organizer: JORDAN,
          attendees: [{ ...JORDAN, role: "CHAIR" }, { ...ME, status }, TAYLOR, RILEY],
        };
    return { method: "REQUEST", event, existingEventId: existing?.ev.id ?? null, myStatus: existing ? myStatus(existing.ev) : status };
  }
  if (messageId === MOCK_INVITATION_IDS.published) {
    // A published event (METHOD:PUBLISH, no attendees): there's no one to answer.
    const now = new Date();
    const M = new Date(now.getFullYear(), now.getMonth(), now.getDate());
    M.setDate(M.getDate() - ((M.getDay() + 6) % 7));
    const t = (day: number, h: number) => new Date(M.getFullYear(), M.getMonth(), M.getDate() + day, h).getTime() / 1000;
    const event: CalEvent = existing
      ? clone(existing.ev)
      : {
          id: null, collectionId: 0, uid, recurrenceId: null, title: "Department seminar: sample topic", location: "Lecture theatre B",
          description: "", start: t(2, 16), end: t(2, 17), allDay: false, timezone: TZ, repeat: null, reminders: [15], showAs: "busy",
          organizer: null, attendees: [],
        };
    return { method: "PUBLISH", event, existingEventId: existing?.ev.id ?? null, myStatus: null, canReply: false };
  }
  if (!existing) return null;
  const ev = clone(existing.ev);
  if (messageId === MOCK_INVITATION_IDS.cancelled) return { method: "CANCEL", event: ev, existingEventId: ev.id, myStatus: myStatus(ev) };
  return { method: "REQUEST", event: ev, existingEventId: ev.id, myStatus: myStatus(ev) };
}

async function respondInvitation(messageId: number, response: "accepted" | "tentative" | "declined", collectionId: number | null) {
  const inv = await getInvitation(messageId);
  if (!inv) throw "There's no invitation in that message.";
  invitationStatus.set(messageId, response);
  const setMine = (e: CalEvent) => {
    e.attendees = e.attendees.map((a) => (MY_EMAILS.includes(a.email.toLowerCase()) ? { ...a, status: response } : a));
  };
  const s = inv.existingEventId != null ? store.get(inv.existingEventId) : null;
  if (s) {
    if (response === "declined") {
      store.delete(s.ev.id!);
    } else {
      setMine(s.ev);
      s.ev.showAs = response === "tentative" ? "tentative" : "busy";
    }
    changed(s.ev.collectionId);
    return;
  }
  if (response === "declined") return;
  const cols = collections();
  const target =
    cols.find((c) => c.id === collectionId && !c.readOnly && c.supportsEvents) ??
    cols.find((c) => c.kind === "calendar" && c.supportsEvents && !c.readOnly);
  if (!target) throw "There's no calendar to add the meeting to.";
  const ev = { ...clone(inv.event), collectionId: target.id, showAs: response === "tentative" ? "tentative" : "busy" };
  setMine(ev);
  const id = nextId++;
  store.set(id, { ev: { ...ev, id }, overrides: new Map(), exdates: new Set() });
  changed(target.id);
}

// ---- Meetings the user organises -----------------------------------------------------------

/** Fictional attendees for the sample meeting (screenshots and tests). */
const SAMPLE_PEOPLE: Attendee[] = [
  person("Alex Example", "alex@example.com"),
  person("Sam Sample", "sam@example.com", "tentative"),
  person("Casey Sample", "casey@example.org", "declined"),
  person("Drew Example", "drew@example.org", "needsAction", "OPT-PARTICIPANT"),
];
let sampleMeetingId: number | null = null;
const NOT_YOUR_MEETING =
  "Only a meeting's organiser can change who's invited or send updates, and this meeting is organised by someone else.";
const isMine = (email: string) => MY_EMAILS.includes(email.trim().toLowerCase());
const BAD_CHARS = [" ", "<", ">", ",", ";", '"'];
const looksLikeEmail = (e: string) => {
  const at = e.lastIndexOf("@");
  return at > 0 && at < e.length - 1 && !BAD_CHARS.some((c) => e.includes(c));
};

/** Like the engine's send_meeting: the meeting saved with its organiser (the stored one, else
 *  the one the event window chose) and attendees, kept attendees keeping their answers. */
async function sendMeeting(event: CalEvent, scope: EditScope, notify: MeetingNotify): Promise<MeetingSent> {
  failIfAsked();
  const prev = event.id != null ? store.get(event.id) : null;
  const before = prev ? (scope === "thisOccurrence" && event.recurrenceId != null ? (prev.overrides.get(event.recurrenceId) ?? prev.ev) : prev.ev) : null;
  if (before?.organizer && !isMine(before.organizer.email)) throw NOT_YOUR_MEETING;
  const organizer: Attendee = { ...(before?.organizer ?? event.organizer ?? ME), status: "accepted", role: "CHAIR" };
  const org = organizer.email.toLowerCase();
  const others = event.attendees.filter((a) => a.email.trim() && a.email.trim().toLowerCase() !== org);
  for (const a of others) if (!looksLikeEmail(a.email.trim())) throw `"${a.email.trim()}" isn't an email address. Check the attendees.`;
  const old = new Map((before?.attendees ?? []).map((a) => [a.email.toLowerCase(), a]));
  if (!others.length && !old.size) throw "Add at least one attendee to send a meeting invitation.";
  const attendees: Attendee[] = others.length
    ? [
        organizer,
        ...others.map((a) => {
          const o = old.get(a.email.trim().toLowerCase());
          const role = a.role === "OPT-PARTICIPANT" ? a.role : "REQ-PARTICIPANT";
          return { name: a.name ?? o?.name ?? null, email: a.email.trim(), status: o?.status ?? "needsAction", role } as Attendee;
        }),
      ]
    : [];
  const id = await saveEvent({ ...event, organizer: others.length ? organizer : null, attendees }, scope);
  const was = new Set([...old.keys()].filter((e) => e !== org));
  const now = new Set(others.map((a) => a.email.trim().toLowerCase()));
  const added = others.filter((a) => !was.has(a.email.trim().toLowerCase())).map((a) => a.email.trim());
  const removed = [...was].filter((e) => !now.has(e));
  return {
    eventId: id,
    invited: notify === "all" ? others.map((a) => a.email.trim()) : notify === "addedOrRemoved" ? added : [],
    cancelled: notify === "none" ? [] : removed,
  };
}

async function cancelMeeting(id: number, recurrenceId: number | null, scope: EditScope) {
  const s = store.get(id);
  if (!s) throw "That event no longer exists.";
  if (!s.ev.organizer || !isMine(s.ev.organizer.email)) throw NOT_YOUR_MEETING;
  await deleteEvent(id, recurrenceId, scope);
}

/** The mock responses: Drew accepting the sample meeting, and Sam "declining" in an email
 *  someone else sent. */
function meetingReply(messageId: number): MeetingReply | null {
  const s = sampleMeetingId != null ? store.get(sampleMeetingId) : null;
  const who = messageId === MOCK_REPLY_IDS.accepted ? "drew@example.org" : messageId === MOCK_REPLY_IDS.spoofed ? "sam@example.com" : null;
  if (!who) return null;
  const answer: AttendeeStatus = messageId === MOCK_REPLY_IDS.accepted ? "accepted" : "declined";
  const current = s?.ev.attendees.find((a) => a.email === who);
  const attendee: Attendee = { ...(current ?? person(who, who)), status: answer };
  return {
    eventId: s?.ev.id ?? null,
    recurrenceId: null,
    title: s?.ev.title ?? "Sample project meeting",
    attendee,
    comment: messageId === MOCK_REPLY_IDS.accepted ? "Sample comment: see you there." : null,
    tracked: current?.status === answer,
    problem: !s
      ? "This meeting isn't in your calendar, so there's no tracking to update."
      : messageId === MOCK_REPLY_IDS.spoofed
        ? "This response wasn't sent from the address of the attendee it answers for, so the tracking wasn't updated."
        : null,
  };
}

function trackMeetingReply(messageId: number): MeetingReply {
  const r = meetingReply(messageId);
  if (!r) throw "This message isn't a meeting response";
  if (r.problem) throw r.problem;
  const s = store.get(r.eventId!)!;
  s.ev.attendees = s.ev.attendees.map((a) => (a.email === r.attendee.email ? { ...a, status: r.attendee.status } : a));
  changed(s.ev.collectionId);
  return { ...r, tracked: true };
}

/** Extra invitation used by the harness: the cancelled "Budget check-in". */
function linkCancelled() {
  if (invitationUids[MOCK_INVITATION_IDS.cancelled]) return;
  for (const s of store.values()) {
    if (s.ev.title === "Budget check-in") {
      s.ev.organizer = QUINN;
      s.ev.attendees = [{ ...QUINN, role: "CHAIR" }, { ...ME }];
      invitationUids[MOCK_INVITATION_IDS.cancelled] = s.ev.uid;
      break;
    }
  }
}

registerDavMock(async (cmd, a) => {
  switch (cmd) {
    case "list_events":
      ensureSeeded();
      return listEvents(Number(a.from), Number(a.to));
    case "get_event":
      ensureSeeded();
      return getEvent(Number(a.id), a.recurrenceId == null ? null : Number(a.recurrenceId));
    case "save_event":
      ensureSeeded();
      await sleep(0);
      return saveEvent(a.event as CalEvent, a.scope as EditScope);
    case "delete_event":
      ensureSeeded();
      await sleep(0);
      await deleteEvent(Number(a.id), a.recurrenceId == null ? null : Number(a.recurrenceId), a.scope as EditScope);
      return NULL;
    case "get_invitation":
      ensureSeeded();
      linkCancelled();
      return (await getInvitation(Number(a.messageId))) ?? NULL;
    case "respond_invitation":
      ensureSeeded();
      linkCancelled();
      await respondInvitation(Number(a.messageId), a.response, a.collectionId == null ? null : Number(a.collectionId));
      return NULL;
    case "send_meeting":
      ensureSeeded();
      await sleep(250);
      return sendMeeting(a.event as CalEvent, a.scope as EditScope, a.notify as MeetingNotify);
    case "cancel_meeting": {
      ensureSeeded();
      await sleep(250);
      const rid = a.recurrenceId == null ? null : Number(a.recurrenceId);
      if (a.notify) await cancelMeeting(Number(a.id), rid, a.scope as EditScope);
      else await deleteEvent(Number(a.id), rid, a.scope as EditScope);
      return NULL;
    }
    case "get_meeting_reply":
      ensureSeeded();
      return meetingReply(Number(a.messageId)) ?? NULL;
    case "track_meeting_reply":
      ensureSeeded();
      return trackMeetingReply(Number(a.messageId));
  }
  return undefined;
});
