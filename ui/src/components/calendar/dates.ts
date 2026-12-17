// Date helpers for the calendar. Timed events are Unix seconds shown in local time; all-day
// events are midnight UTC of their dates (end exclusive), shown on those calendar dates.

import type { EventOccurrence } from "../../lib/types-dav";

export const DAY_MS = 86400_000;

export const startOfDay = (d: Date) => new Date(d.getFullYear(), d.getMonth(), d.getDate());
export const addDays = (d: Date, n: number) => new Date(d.getFullYear(), d.getMonth(), d.getDate() + n);
export const sameDay = (a: Date, b: Date) =>
  a.getFullYear() === b.getFullYear() && a.getMonth() === b.getMonth() && a.getDate() === b.getDate();
/** Monday of the week containing `d`. */
export const mondayOf = (d: Date) => addDays(startOfDay(d), -((d.getDay() + 6) % 7));
export const isWeekend = (d: Date) => d.getDay() === 0 || d.getDay() === 6;
export const unix = (d: Date) => Math.round(d.getTime() / 1000);
export const ymd = (d: Date) =>
  `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, "0")}-${String(d.getDate()).padStart(2, "0")}`;
export function parseYmd(s: string): Date | null {
  const m = /^(\d{4})-(\d{2})-(\d{2})$/.exec(s);
  return m ? new Date(Number(m[1]), Number(m[2]) - 1, Number(m[3])) : null;
}
/** Whole local days from a to b. */
export const dayDiff = (a: Date, b: Date) => Math.round((startOfDay(b).getTime() - startOfDay(a).getTime()) / DAY_MS);

/** Local date of an all-day value (midnight UTC). */
export const allDayDate = (t: number) => {
  const d = new Date(t * 1000);
  return new Date(d.getUTCFullYear(), d.getUTCMonth(), d.getUTCDate());
};
/** Midnight UTC of a local date, for all-day values. */
export const allDayValue = (d: Date) => Date.UTC(d.getFullYear(), d.getMonth(), d.getDate()) / 1000;

/** Local Date at a number of minutes past midnight on `day` (wall clock, DST-safe). */
export const atMinutes = (day: Date, minutes: number) =>
  new Date(day.getFullYear(), day.getMonth(), day.getDate(), 0, minutes);
/** Minutes past local midnight. */
export const minutesOf = (d: Date) => d.getHours() * 60 + d.getMinutes();

/** First and last (inclusive) local day an occurrence covers. */
export function occDays(o: Pick<EventOccurrence, "start" | "end" | "allDay">): [Date, Date] {
  if (o.allDay) {
    const a = allDayDate(o.start);
    const b = allDayDate(Math.max(o.end, o.start + 86400));
    return [a, addDays(b, -1)];
  }
  const a = startOfDay(new Date(o.start * 1000));
  // An event ending exactly at midnight doesn't cover the next day.
  const endD = new Date(Math.max(o.end, o.start + 60) * 1000 - 1);
  return [a, startOfDay(endD)];
}

/** Shown in the all-day strip: all-day events, and timed ones of 24 hours or more. */
export const inAllDayStrip = (o: Pick<EventOccurrence, "start" | "end" | "allDay">) => o.allDay || o.end - o.start >= 86400;

const hm = new Intl.DateTimeFormat("en-GB", { hour: "2-digit", minute: "2-digit" });
export const fmtTime = (t: number | Date) => hm.format(typeof t === "number" ? t * 1000 : t);
export const fmtMinutes = (m: number) => `${String(Math.floor(m / 60) % 24).padStart(2, "0")}:${String(m % 60).padStart(2, "0")}`;
export function parseHm(s: string | undefined, fallback: number) {
  const m = /^(\d{1,2}):(\d{2})$/.exec(s ?? "");
  if (!m) return fallback;
  const v = Number(m[1]) * 60 + Number(m[2]);
  return v >= 0 && v <= 24 * 60 ? v : fallback;
}

const longDay = new Intl.DateTimeFormat("en-GB", { weekday: "long", day: "numeric", month: "long", year: "numeric" });
const shortDate = new Intl.DateTimeFormat("en-GB", { weekday: "short", day: "2-digit", month: "2-digit", year: "numeric" });
export const fmtLongDay = (d: Date) => longDay.format(d);
/** "Wed 04/11/2026", like Outlook's date fields. */
export const fmtShortDate = (d: Date) => shortDate.format(d).replace(",", "");
const monthYear = new Intl.DateTimeFormat("en-GB", { month: "long", year: "numeric" });
export const fmtMonthYear = (d: Date) => monthYear.format(d);
const monthName = (d: Date) => d.toLocaleDateString("en-GB", { month: "long" });

/** "2 – 6 November 2026", "30 November – 4 December 2026", "28 December 2026 – 3 January 2027". */
export function fmtRange(a: Date, b: Date) {
  if (sameDay(a, b)) return fmtLongDay(a);
  if (a.getFullYear() !== b.getFullYear())
    return `${a.getDate()} ${monthName(a)} ${a.getFullYear()} – ${b.getDate()} ${monthName(b)} ${b.getFullYear()}`;
  if (a.getMonth() !== b.getMonth()) return `${a.getDate()} ${monthName(a)} – ${b.getDate()} ${monthName(b)} ${b.getFullYear()}`;
  return `${a.getDate()} – ${b.getDate()} ${monthName(b)} ${b.getFullYear()}`;
}

/** Time text for an occurrence: "10:30 – 12:00", "All day", or with dates when it spans days. */
export function fmtWhen(o: Pick<EventOccurrence, "start" | "end" | "allDay">) {
  const [a, b] = occDays(o);
  if (o.allDay) return sameDay(a, b) ? `${fmtShortDate(a)}, all day` : `${fmtShortDate(a)} – ${fmtShortDate(b)}`;
  const s = new Date(o.start * 1000);
  const e = new Date(o.end * 1000);
  if (sameDay(a, b)) return `${fmtShortDate(s)} ${fmtTime(s)} – ${fmtTime(e)}`;
  return `${fmtShortDate(s)} ${fmtTime(s)} – ${fmtShortDate(e)} ${fmtTime(e)}`;
}

/** The local zone, e.g. "Europe/London", and its short name now ("GMT", "BST"). */
export const LOCAL_TZ = Intl.DateTimeFormat().resolvedOptions().timeZone || "UTC";
export function tzAbbrev(at: Date, zone = LOCAL_TZ) {
  try {
    const parts = new Intl.DateTimeFormat("en-GB", { timeZone: zone, timeZoneName: "short" }).formatToParts(at);
    return parts.find((p) => p.type === "timeZoneName")?.value ?? "";
  } catch {
    return "";
  }
}

export const DAY_CODES = ["MO", "TU", "WE", "TH", "FR", "SA", "SU"] as const;
export const DAY_NAMES = ["Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday", "Sunday"];
