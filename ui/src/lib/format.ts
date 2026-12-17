// Display helpers: Outlook-style dates, sizes, initials and avatar colours.

const DAY = 86400_000;

function startOfDay(d: Date) {
  return new Date(d.getFullYear(), d.getMonth(), d.getDate()).getTime();
}

/** Monday-based start of the week containing `d`. */
export function startOfWeek(d: Date) {
  const s = new Date(startOfDay(d));
  const dow = (s.getDay() + 6) % 7;
  return s.getTime() - dow * DAY;
}

const timeFmt = new Intl.DateTimeFormat("en-GB", { hour: "2-digit", minute: "2-digit" });
const weekdayFmt = new Intl.DateTimeFormat("en-GB", { weekday: "short" });
const weekdayTimeFmt = new Intl.DateTimeFormat("en-GB", { weekday: "short", hour: "2-digit", minute: "2-digit" });
const dateFmt = new Intl.DateTimeFormat("en-GB", { day: "2-digit", month: "2-digit", year: "numeric" });
const fullFmt = new Intl.DateTimeFormat("en-GB", {
  weekday: "short",
  day: "2-digit",
  month: "2-digit",
  year: "numeric",
  hour: "2-digit",
  minute: "2-digit",
});

/** Message list date: 10:42 today, "Wed" this week, 28/10/2026 older. */
export function listDate(unix: number, now = new Date()) {
  const t = unix * 1000;
  const today = startOfDay(now);
  if (t >= today) return timeFmt.format(t);
  if (t >= today - 6 * DAY) return weekdayFmt.format(t) + " " + timeFmt.format(t);
  return dateFmt.format(t);
}

/** Single-line "Received" column, like Outlook's table view. */
export function receivedDate(unix: number, now = new Date()) {
  const t = unix * 1000;
  const today = startOfDay(now);
  if (t >= today) return timeFmt.format(t);
  if (t >= today - 6 * DAY) return weekdayTimeFmt.format(t);
  return dateFmt.format(t) + " " + timeFmt.format(t);
}

export function fullDate(unix: number) {
  return fullFmt.format(unix * 1000);
}

export type DateGroup = { key: string; label: string };

/** Outlook's date buckets for the message list. */
export function dateGroup(unix: number, now = new Date()): DateGroup {
  const t = unix * 1000;
  const today = startOfDay(now);
  const week = startOfWeek(now);
  if (t >= today + DAY) return { key: "future", label: "Later" };
  if (t >= today) return { key: "today", label: "Today" };
  if (t >= today - DAY) return { key: "yesterday", label: "Yesterday" };
  if (t >= week) return { key: "thisweek", label: "Earlier this week" };
  if (t >= week - 7 * DAY) return { key: "lastweek", label: "Last week" };
  const monthStart = new Date(now.getFullYear(), now.getMonth(), 1).getTime();
  if (t >= monthStart) return { key: "thismonth", label: "Earlier this month" };
  const lastMonth = new Date(now.getFullYear(), now.getMonth() - 1, 1).getTime();
  if (t >= lastMonth) return { key: "lastmonth", label: "Last month" };
  return { key: "older", label: "Older" };
}

/** Outlook's size buckets for Arrange by Size. */
export function sizeGroup(bytes: number): DateGroup {
  if (bytes > 5 * 1024 * 1024) return { key: "enormous", label: "Enormous (> 5 MB)" };
  if (bytes > 1024 * 1024) return { key: "huge", label: "Huge (1 – 5 MB)" };
  if (bytes > 500 * 1024) return { key: "verylarge", label: "Very large (500 KB – 1 MB)" };
  if (bytes > 100 * 1024) return { key: "large", label: "Large (100 – 500 KB)" };
  if (bytes > 25 * 1024) return { key: "medium", label: "Medium (25 – 100 KB)" };
  if (bytes > 10 * 1024) return { key: "small", label: "Small (10 – 25 KB)" };
  return { key: "tiny", label: "Tiny (< 10 KB)" };
}

export function formatSize(bytes: number) {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${Math.round(bytes / 1024)} KB`;
  return `${(bytes / 1024 / 1024).toFixed(1)} MB`;
}

export function initials(name: string | null | undefined, email = "") {
  const src = (name || email.split("@")[0] || "?").replace(/[^\p{L}\p{N}\s.'-]/gu, " ").trim();
  const words = src.split(/[\s.]+/).filter((w) => w && !/^(dr|prof|mr|mrs|ms)$/i.test(w));
  if (words.length === 0) return "?";
  if (words.length === 1) return words[0].slice(0, 2).toUpperCase();
  return (words[0][0] + words[words.length - 1][0]).toUpperCase();
}

// Fluent persona colours, chosen to keep white initials readable.
const PERSONA = [
  "#0f6cbd", "#8764b8", "#038387", "#ca5010", "#4f6bed", "#986f0b", "#c239b3",
  "#0b6a0b", "#b4009e", "#5c2e91", "#00666d", "#a4262c", "#3a7d44", "#6b4f9e",
];

export function personaColor(key: string) {
  let h = 0;
  for (let i = 0; i < key.length; i++) h = (h * 31 + key.charCodeAt(i)) | 0;
  return PERSONA[Math.abs(h) % PERSONA.length];
}

export function errText(e: unknown): string {
  if (typeof e === "string") return e;
  if (e instanceof Error) return e.message;
  if (e && typeof e === "object" && "message" in e) return String((e as { message: unknown }).message);
  return String(e);
}

const esc: Record<string, string> = { "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" };
export const escapeHtml = (s: string) => s.replace(/[&<>"']/g, (c) => esc[c]);

/** Plain text to safe HTML with links and addresses made clickable. */
export function linkify(text: string) {
  const re = /(https?:\/\/[^\s<>"')\]]+[^\s<>"')\].,;:!?])|([A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,})/g;
  let out = "";
  let last = 0;
  for (const m of text.matchAll(re)) {
    out += escapeHtml(text.slice(last, m.index));
    const v = m[0];
    const href = m[1] ? v : `mailto:${v}`;
    out += `<a href="${escapeHtml(href)}" data-external>${escapeHtml(v)}</a>`;
    last = m.index! + v.length;
  }
  return out + escapeHtml(text.slice(last));
}
