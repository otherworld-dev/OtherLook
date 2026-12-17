// Times for Snooze and Send Later: the quick picks (local time) and how to show them.

const HOUR = 3600_000;

const at = (d: Date, h: number, m = 0) => new Date(d.getFullYear(), d.getMonth(), d.getDate(), h, m, 0, 0);
const addDays = (d: Date, n: number) => new Date(d.getFullYear(), d.getMonth(), d.getDate() + n, d.getHours(), d.getMinutes());
const unix = (d: Date) => Math.floor(d.getTime() / 1000);

export interface QuickPick {
  key: "later" | "tomorrow" | "weekend" | "nextWeek" | "monday";
  label: string;
  /** Unix seconds. */
  at: number;
}

/** Three hours from now, to the nearest hour; null when that's tomorrow already. */
export function laterToday(now = new Date()): number | null {
  const t = new Date(Math.round((now.getTime() + 3 * HOUR) / HOUR) * HOUR);
  return t.getDate() === now.getDate() ? unix(t) : null;
}

export function tomorrowAt8(now = new Date()) {
  return unix(at(addDays(now, 1), 8));
}

/** Saturday 09:00 this week; null at the weekend (it would be today or past). */
export function thisWeekend(now = new Date()): number | null {
  const dow = now.getDay(); // 0 Sunday .. 6 Saturday
  if (dow === 0 || dow === 6) return null;
  return unix(at(addDays(now, 6 - dow), 9));
}

/** The next Monday after today, 08:00. */
export function nextMonday(now = new Date()) {
  const dow = now.getDay();
  const days = dow === 1 ? 7 : (8 - dow) % 7 || 7;
  return unix(at(addDays(now, days), 8));
}

/** Snooze ▾: Later today, Tomorrow, This weekend, Next week. */
export function snoozePicks(now = new Date()): QuickPick[] {
  const out: QuickPick[] = [];
  const later = laterToday(now);
  if (later != null) out.push({ key: "later", label: "Later today", at: later });
  out.push({ key: "tomorrow", label: "Tomorrow", at: tomorrowAt8(now) });
  const weekend = thisWeekend(now);
  if (weekend != null) out.push({ key: "weekend", label: "This weekend", at: weekend });
  out.push({ key: "nextWeek", label: "Next week", at: nextMonday(now) });
  return out;
}

/** Send ▾ → Send Later: Tomorrow 08:00 and Monday 08:00. */
export function sendLaterPicks(now = new Date()): QuickPick[] {
  return [
    { key: "tomorrow", label: "Tomorrow", at: tomorrowAt8(now) },
    { key: "monday", label: "Monday", at: nextMonday(now) },
  ];
}

const timeFmt = new Intl.DateTimeFormat("en-GB", { hour: "2-digit", minute: "2-digit" });
const dayFmt = new Intl.DateTimeFormat("en-GB", { weekday: "short" });
const dateFmt = new Intl.DateTimeFormat("en-GB", { weekday: "short", day: "numeric", month: "short" });
const longFmt = new Intl.DateTimeFormat("en-GB", { weekday: "long", day: "numeric", month: "long", hour: "2-digit", minute: "2-digit" });

function sameDay(a: Date, b: Date) {
  return a.getFullYear() === b.getFullYear() && a.getMonth() === b.getMonth() && a.getDate() === b.getDate();
}

/** "17:00", "Tomorrow 08:00", "Sat 09:00" within a week, else "Mon 9 Nov 08:00". */
export function whenShort(t: number, now = new Date()) {
  const d = new Date(t * 1000);
  const time = timeFmt.format(d);
  if (sameDay(d, now)) return time;
  if (sameDay(d, addDays(now, 1))) return `Tomorrow ${time}`;
  const days = (at(d, 0).getTime() - at(now, 0).getTime()) / (24 * HOUR);
  if (days > 0 && days < 7) return `${dayFmt.format(d)} ${time}`;
  return `${dateFmt.format(d)} ${time}`;
}

/** "Tuesday 3 November, 08:00" (reading pane, dialogs). */
export function whenLong(t: number) {
  return longFmt.format(t * 1000);
}

/** For a quick pick's right-hand hint: "Wed 08:00". */
export function pickHint(t: number, now = new Date()) {
  const d = new Date(t * 1000);
  return sameDay(d, now) ? timeFmt.format(d) : `${dayFmt.format(d)} ${timeFmt.format(d)}`;
}

/** "Wed 4 Nov" (Send Later's quick picks, whose time is in the label). */
export function pickDate(t: number) {
  return dateFmt.format(t * 1000);
}

/** yyyy-mm-dd and hh:mm (local) for date and time inputs. */
export function toInputs(t: number) {
  const d = new Date(t * 1000);
  const p = (n: number) => String(n).padStart(2, "0");
  return { date: `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())}`, time: `${p(d.getHours())}:${p(d.getMinutes())}` };
}

/** Unix seconds from date and time inputs (local), or null if they don't make a time. */
export function fromInputs(date: string, time: string): number | null {
  const m = /^(\d{4})-(\d{2})-(\d{2})$/.exec(date);
  const n = /^(\d{1,2}):(\d{2})$/.exec(time);
  if (!m || !n) return null;
  const d = new Date(+m[1], +m[2] - 1, +m[3], +n[1], +n[2], 0, 0);
  return Number.isNaN(d.getTime()) ? null : unix(d);
}
