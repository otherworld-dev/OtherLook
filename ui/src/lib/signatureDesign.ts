// A signature built on the Design tab: the settings it is made from, and the HTML made from
// them. The HTML is tables and inline styles only, so it keeps its shape in Outlook, Gmail and
// Apple Mail. Pure (no DOM), so Node can test it: `npm run test:ui`.

export type Font = "Arial" | "Calibri" | "Georgia" | "Segoe UI" | "Tahoma" | "Verdana";
export type Layout = "stacked" | "logoLeft" | "accentBar" | "minimal";

export interface SignatureDesign {
  v: 1;
  layout: Layout;
  signOff: string;
  name: string;
  jobTitle: string;
  company: string;
  phone: string;
  email: string;
  website: string;
  address: string;
  links: { label: string; url: string }[];
  disclaimer: string;
  logo: { dataUri: string; width: 48 | 64 | 88 } | null;
  accent: string;
  font: Font;
  fontSize: 12 | 13 | 14 | 15;
  textColour: string;
  spacing: "compact" | "normal" | "roomy";
  nameStyle: "bold" | "boldAccent" | "large";
  separator: "dot" | "bar" | "lines";
}

export const FONTS: readonly Font[] = ["Arial", "Calibri", "Georgia", "Segoe UI", "Tahoma", "Verdana"];
export const ACCENTS: readonly string[] = ["#22D3C4", "#0f6cbd", "#6b4fbb", "#c43e1c", "#107c10", "#c19c00", "#333333"];
export const TEXT_COLOURS: readonly { label: string; value: string }[] = [
  { label: "Near black", value: "#242424" },
  { label: "Dark grey", value: "#555555" },
  { label: "Navy", value: "#1f3b57" },
];
export const LAYOUTS: readonly { value: Layout; label: string }[] = [
  { value: "stacked", label: "Stacked" },
  { value: "logoLeft", label: "Logo left" },
  { value: "accentBar", label: "Accent bar" },
  { value: "minimal", label: "Minimal" },
];

const LINE_HEIGHT = { compact: "1.3", normal: "1.5", roomy: "1.8" } as const;
const SEPARATOR = { dot: " · ", bar: " | " } as const;
const GREY = "#aaaaaa";

export function blankDesign(name = "", email = ""): SignatureDesign {
  return {
    v: 1,
    layout: "accentBar",
    signOff: "",
    name,
    jobTitle: "",
    company: "",
    phone: "",
    email,
    website: "",
    address: "",
    links: [],
    disclaimer: "",
    logo: null,
    accent: ACCENTS[0],
    font: "Arial",
    fontSize: 13,
    textColour: TEXT_COLOURS[0].value,
    spacing: "normal",
    nameStyle: "bold",
    separator: "dot",
  };
}

/** A saved design, with fields an older save lacks filled from the defaults; null when it
 *  isn't one (bad JSON, another version). */
export function parseDesign(json: string | null): SignatureDesign | null {
  if (!json) return null;
  let raw: Record<string, unknown>;
  try {
    raw = JSON.parse(json);
  } catch {
    return null;
  }
  if (!raw || typeof raw !== "object" || raw.v !== 1) return null;
  // It comes from the database and other devices: take only values of the right shape.
  const d = blankDesign();
  const str = (k: keyof SignatureDesign) => (typeof raw[k] === "string" ? (raw[k] as string) : (d[k] as string));
  const oneOf = <T>(k: keyof SignatureDesign, allowed: readonly T[]) => (allowed.includes(raw[k] as T) ? (raw[k] as T) : (d[k] as T));
  const logo = raw.logo as { dataUri?: unknown; width?: unknown } | null;
  return {
    v: 1,
    layout: oneOf("layout", LAYOUTS.map((l) => l.value)),
    signOff: str("signOff"),
    name: str("name"),
    jobTitle: str("jobTitle"),
    company: str("company"),
    phone: str("phone"),
    email: str("email"),
    website: str("website"),
    address: str("address"),
    links: Array.isArray(raw.links)
      ? raw.links
          .filter((l): l is { label: string; url: string } => !!l && typeof l.label === "string" && typeof l.url === "string")
          .map((l) => ({ label: l.label, url: l.url }))
      : [],
    disclaimer: str("disclaimer"),
    logo: logo && typeof logo.dataUri === "string" ? { dataUri: logo.dataUri, width: logoWidth(logo.width) } : null,
    accent: colour(str("accent"), d.accent),
    font: oneOf("font", FONTS),
    fontSize: oneOf("fontSize", [12, 13, 14, 15] as const),
    textColour: colour(str("textColour"), d.textColour),
    spacing: oneOf("spacing", ["compact", "normal", "roomy"] as const),
    nameStyle: oneOf("nameStyle", ["bold", "boldAccent", "large"] as const),
    separator: oneOf("separator", ["dot", "bar", "lines"] as const),
  };
}

function logoWidth(w: unknown): 48 | 64 | 88 {
  return w === 48 || w === 88 ? w : 64;
}

/** A link address that is safe to put in a signature: http, https, mailto or tel. A bare
 *  host ("example.com", "www.example.com/about") gets https://. Anything else is null. */
export function safeUrl(raw: string): string | null {
  const url = raw.trim();
  if (!url) return null;
  if (/^(https?:\/\/|mailto:|tel:)\S+$/i.test(url)) return url;
  if (/^[a-z]+:/i.test(url)) return null;
  if (/^[\w-]+(\.[\w-]+)+(\/\S*)?$/i.test(url)) return `https://${url}`;
  return null;
}

function esc(s: string): string {
  return s.replace(/[&<>"]/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;" })[c]!);
}

/** Only a colour like #22D3C4 goes into a style attribute. */
function colour(c: string, fallback: string): string {
  return /^#[0-9a-f]{3}([0-9a-f]{3})?$/i.test(c) ? c : fallback;
}

export function buildSignatureHtml(d: SignatureDesign): string {
  const accent = colour(d.accent, ACCENTS[0]);
  const font = FONTS.includes(d.font) ? d.font : "Arial";
  const size = [12, 13, 14, 15].includes(d.fontSize) ? d.fontSize : 13;
  const base = `font-family:${font},Helvetica,sans-serif;font-size:${size}px;line-height:${LINE_HEIGHT[d.spacing] ?? "1.5"};color:${colour(d.textColour, TEXT_COLOURS[0].value)};`;
  const nameCss =
    "font-weight:bold;" + (d.nameStyle === "boldAccent" ? `color:${accent};` : "") + (d.nameStyle === "large" ? `font-size:${size + 4}px;` : "");
  const sep = (s: string) => `<span style="color:${GREY}">${s}</span>`;
  const link = (href: string | null, text: string) =>
    href ? `<a href="${esc(href)}" style="color:${accent};text-decoration:none;">${esc(text)}</a>` : esc(text);

  const name = d.name.trim();
  const role = [d.jobTitle, d.company].map((s) => s.trim()).filter(Boolean).map(esc).join(", ");
  const contact = [
    d.phone.trim() && link(`tel:${d.phone.replace(/[^\d+]/g, "")}`, d.phone.trim()),
    d.email.trim() && link(safeUrl(`mailto:${d.email.trim()}`), d.email.trim()),
    d.website.trim() && link(safeUrl(d.website), d.website.trim()),
  ].filter(Boolean) as string[];
  const links = d.links
    .filter((l) => l.label.trim())
    .map((l) => link(safeUrl(l.url), l.label.trim()));
  const address = d.address.trim();

  const nameHtml = (tag: "div" | "span") => (name ? `<${tag} style="${nameCss}">${esc(name)}</${tag}>` : "");
  const contactHtml = d.separator === "lines" ? contact.join("<br>") : contact.join(sep(SEPARATOR[d.separator] ?? SEPARATOR.dot));
  const lines = [
    nameHtml("div"),
    role && `<div>${role}</div>`,
    contactHtml && `<div>${contactHtml}</div>`,
    address && `<div>${esc(address)}</div>`,
    links.length ? `<div>${links.join(sep(SEPARATOR.dot))}</div>` : "",
  ].join("");

  const logo = d.logo && /^data:image\/(png|jpeg|gif);base64,/i.test(d.logo.dataUri) ? d.logo : null;
  const img = (extra: string) =>
    logo ? `<img src="${esc(logo.dataUri)}" width="${logoWidth(logo.width)}" alt="${esc(d.company.trim() || name)}" style="display:block;border:0;${extra}">` : "";

  const table = (row: string) => `<table cellpadding="0" cellspacing="0" border="0" style="${base}"><tr>${row}</tr></table>`;
  let body: string;
  switch (d.layout) {
    case "stacked":
      body = table(`<td>${img("margin-bottom:8px;")}${lines}</td>`);
      break;
    case "logoLeft":
      body = table(`${logo ? `<td style="vertical-align:top;padding-right:14px;">${img("")}</td>` : ""}<td style="vertical-align:top;">${lines}</td>`);
      break;
    case "minimal": {
      const parts = [nameHtml("span"), role, contact.join(sep(SEPARATOR.dot))].filter(Boolean);
      body = table(`<td>${parts.join(sep(SEPARATOR.bar))}</td>`);
      break;
    }
    default:
      body = table(
        `<td style="border-left:3px solid ${accent};padding-left:12px;vertical-align:top;">${lines}</td>` +
          (logo ? `<td style="vertical-align:middle;padding-left:18px;">${img("")}</td>` : ""),
      );
  }

  const signOff = d.signOff.trim() ? `<p style="${base}margin:0 0 12px 0;">${esc(d.signOff.trim())}</p>` : "";
  const disclaimer = d.disclaimer.trim()
    ? `<p style="${base.replace(/font-size:\d+px;/, `font-size:${size - 2}px;`).replace(/color:[^;]+;/, "color:#8a8a8a;")}margin:12px 0 0 0;">${esc(d.disclaimer.trim())}</p>`
    : "";
  return signOff + body + disclaimer;
}
