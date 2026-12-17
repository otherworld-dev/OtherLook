// Layout for the calendar views: overlapping timed events packed into side-by-side columns,
// and all-day / multi-day bars stacked into lanes.

import type { EventOccurrence } from "../../lib/types-dav";
import { addDays, dayDiff, inAllDayStrip, minutesOf, occDays, unix } from "./dates";

export const occKey = (o: Pick<EventOccurrence, "eventId" | "recurrenceId">) => `${o.eventId}:${o.recurrenceId ?? ""}`;

export interface Seg {
  occ: EventOccurrence;
  key: string;
  /** Minutes past midnight, clipped to the day. */
  top: number;
  bottom: number;
  /** The event started on an earlier day / carries on into the next. */
  fromBefore: boolean;
  toAfter: boolean;
  col: number;
  span: number;
  cols: number;
}

/** The timed events on one day, packed: each overlapping cluster is split into columns, and
 *  an event widens into columns to its right that nothing overlapping it uses. */
export function daySegments(occs: EventOccurrence[], day: Date, minMinutes: number): Seg[] {
  const from = unix(day);
  const to = unix(addDays(day, 1));
  const segs: Seg[] = [];
  for (const o of occs) {
    if (inAllDayStrip(o) || o.start >= to || Math.max(o.end, o.start + 1) <= from) continue;
    const s = Math.max(o.start, from);
    const e = Math.min(o.end, to);
    const top = s === from ? 0 : minutesOf(new Date(s * 1000));
    const bottom = e >= to ? 1440 : Math.max(top, minutesOf(new Date(e * 1000)));
    segs.push({ occ: o, key: occKey(o), top, bottom, fromBefore: o.start < from, toAfter: o.end > to, col: 0, span: 1, cols: 1 });
  }
  segs.sort((a, b) => a.top - b.top || b.bottom - a.bottom || a.occ.eventId - b.occ.eventId);
  const vb = (s: Seg) => Math.max(s.bottom, s.top + minMinutes);

  let cluster: Seg[] = [];
  let columns: number[] = [];
  let clusterEnd = -1;
  const close = () => {
    const n = columns.length;
    for (const s of cluster) {
      s.cols = n;
      let span = 1;
      for (let c = s.col + 1; c < n; c++) {
        if (cluster.some((x) => x.col === c && x.top < vb(s) && vb(x) > s.top)) break;
        span++;
      }
      s.span = span;
    }
    cluster = [];
    columns = [];
  };
  for (const s of segs) {
    if (cluster.length && s.top >= clusterEnd) {
      close();
      clusterEnd = -1;
    }
    let c = columns.findIndex((end) => end <= s.top);
    if (c < 0) {
      c = columns.length;
      columns.push(0);
    }
    columns[c] = vb(s);
    s.col = c;
    cluster.push(s);
    clusterEnd = Math.max(clusterEnd, vb(s));
  }
  if (cluster.length) close();
  return segs;
}

export interface Bar {
  occ: EventOccurrence;
  key: string;
  /** Day indexes in the row, inclusive. */
  first: number;
  last: number;
  lane: number;
  fromBefore: boolean;
  toAfter: boolean;
}

/** All-day and multi-day events across a row of consecutive days, stacked into lanes. */
export function allDayBars(occs: EventOccurrence[], days: Date[]): { bars: Bar[]; lanes: number } {
  if (!days.length) return { bars: [], lanes: 0 };
  const n = days.length;
  const bars: Bar[] = [];
  for (const o of occs) {
    if (!inAllDayStrip(o)) continue;
    const [a, b] = occDays(o);
    const si = dayDiff(days[0], a);
    const ei = dayDiff(days[0], b);
    if (ei < 0 || si >= n) continue;
    bars.push({ occ: o, key: occKey(o), first: Math.max(0, si), last: Math.min(n - 1, ei), lane: 0, fromBefore: si < 0, toAfter: ei >= n });
  }
  bars.sort((x, y) => x.first - y.first || y.last - y.first - (x.last - x.first) || x.occ.start - y.occ.start);
  const laneEnd: number[] = [];
  for (const bar of bars) {
    let lane = laneEnd.findIndex((end) => end < bar.first);
    if (lane < 0) {
      lane = laneEnd.length;
      laneEnd.push(0);
    }
    laneEnd[lane] = bar.last;
    bar.lane = lane;
  }
  return { bars, lanes: laneEnd.length };
}

/** Timed events (not in the all-day strip) touching a day, by start time. */
export function timedOn(occs: EventOccurrence[], day: Date): EventOccurrence[] {
  const from = unix(day);
  const to = unix(addDays(day, 1));
  return occs.filter((o) => !inAllDayStrip(o) && o.start < to && Math.max(o.end, o.start + 1) > from);
}
