// Moving a whole series by dragging one of its occurrences. The change is worked out as
// whole local days plus wall-clock minutes, not as a number of seconds: a 09:00 occurrence
// after the October clock change dragged to 10:00 moves a series that started in summer from
// 09:00 to 10:00 too, where adding the seconds would land it at 11:00.

import type { CalEvent, EventOccurrence } from "../../lib/types-dav";
import { addDays, atMinutes, DAY_CODES, dayDiff, minutesOf, startOfDay, unix } from "./dates";

type Times = Pick<EventOccurrence, "start" | "end" | "allDay">;

/** Moves local time `t` by the day and wall-clock change from `from` to `to`. */
function moveLike(t: number, from: number, to: number): number {
  const a = new Date(from * 1000);
  const b = new Date(to * 1000);
  const days = dayDiff(a, b);
  const mins = minutesOf(b) - minutesOf(a);
  const d = new Date(t * 1000);
  return unix(atMinutes(addDays(startOfDay(d), days), minutesOf(d) + mins));
}

/** Weekday codes moved on by `days` (TH + 1 = FR); ordinals like "2MO" keep their number. */
export function shiftByDay(byDay: string[], days: number): string[] {
  const n = ((days % 7) + 7) % 7;
  if (!n) return byDay;
  return byDay.map((code) => {
    const m = /^([+-]?\d*)([A-Z]{2})$/.exec(code.trim().toUpperCase());
    const i = m ? DAY_CODES.indexOf(m[2] as (typeof DAY_CODES)[number]) : -1;
    return m && i >= 0 ? `${m[1]}${DAY_CODES[(i + n) % 7]}` : code;
  });
}

/** Whole days an occurrence moved, in its own terms (calendar dates for all-day ones). */
export function daysMoved(o: Times, start: number): number {
  return o.allDay ? Math.round((start - o.start) / 86400) : dayDiff(new Date(o.start * 1000), new Date(start * 1000));
}

/** The series master after one of its occurrences, `o`, was dragged to start..end. Returns
 *  an error message when the series can't follow (a custom rule naming weekdays). */
export function shiftSeries(master: CalEvent, o: Times, start: number, end: number): CalEvent | string {
  const m: CalEvent = { ...master, repeat: master.repeat ? { ...master.repeat, byDay: [...master.repeat.byDay] } : null };
  if (o.allDay) {
    // All-day values are midnight UTC: whole days in seconds, with no clock change.
    m.start += start - o.start;
    m.end += end - o.end;
  } else {
    m.start = moveLike(m.start, o.start, start);
    m.end = moveLike(m.end, o.end, end);
  }
  const days = daysMoved(o, start);
  const r = m.repeat;
  if (r && days % 7 !== 0) {
    if (r.rawRule && /BYDAY=/i.test(r.rawRule))
      return "This series repeats on a custom pattern of weekdays, so it can't be moved to another day by dragging. Open the series to change it.";
    if (r.byDay.length) r.byDay = shiftByDay(r.byDay, days);
  }
  return m;
}
