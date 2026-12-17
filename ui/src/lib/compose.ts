// Pure helpers for the composer: address parsing, HTML to text, signature choice and a
// defensive clean of HTML that goes into the editable body.

import type { Address, Signature } from "./types";

// Just something@something: local and intranet servers (user@localhost) have no dot.
const EMAIL = /^[^\s@<>()",;:\\[\]]+@[^\s@<>()",;:\\[\]]+$/;
const EMAIL_IN = /[^\s@<>()",;:\\[\]]+@[^\s@<>()",;:\\[\]]+/;
/** A finished-looking internet address (dotted domain): autocomplete's guess at whether
 *  the user is still typing. */
const FULL_EMAIL = /^[^\s@<>()",;:\\[\]]+@[^\s@<>()",;:\\[\]]+\.[^\s@<>()",;:\\[\]]{2,}$/;

export const isValidEmail = (s: string) => EMAIL.test(s.trim());
export const looksComplete = (s: string) => FULL_EMAIL.test(s.trim());

/** "Name <email>" or just the email. */
export function formatAddress(a: Address) {
  return a.name ? `${a.name} <${a.email}>` : a.email;
}

/** Split typed or pasted text on ; , and newlines, ignoring separators inside quotes or <>. */
export function splitAddressText(text: string): string[] {
  const out: string[] = [];
  let cur = "";
  let quoted = false;
  let angle = false;
  for (const ch of text) {
    if (ch === '"') quoted = !quoted;
    else if (ch === "<" && !quoted) angle = true;
    else if (ch === ">" && !quoted) angle = false;
    if (!quoted && !angle && (ch === ";" || ch === "," || ch === "\n" || ch === "\r")) {
      if (cur.trim()) out.push(cur.trim());
      cur = "";
      continue;
    }
    cur += ch;
  }
  if (cur.trim()) out.push(cur.trim());
  return out;
}

/** One token to an address. Anything without a recognisable email comes back as-is
 *  (as the email) so the UI can show it as unresolved. */
export function parseAddress(token: string): Address {
  const t = token.trim();
  const angle = t.match(/^(.*?)<([^<>]*)>\s*$/);
  if (angle) {
    const name = angle[1].trim().replace(/^"(.*)"$/, "$1").trim();
    return { name: name || null, email: angle[2].trim() };
  }
  if (isValidEmail(t)) return { name: null, email: t };
  const found = t.match(EMAIL_IN);
  if (found) {
    const name = t
      .replace(found[0], "")
      .replace(/[()"]/g, "")
      .trim();
    return { name: name || null, email: found[0] };
  }
  return { name: null, email: t };
}

export function parseAddressList(text: string): Address[] {
  return splitAddressText(text).map(parseAddress);
}

/** True when the text holds a separator outside quotes/brackets (paste splitting). */
export function hasSeparator(text: string) {
  return splitAddressText(text + " x").length > 1 || /[\n\r]/.test(text.trim());
}

/**
 * The signature inserted automatically: the account's own default beats a global one.
 * Replies and forwards use defaultReply, new mail defaultNew.
 */
export function defaultSignature(all: Signature[], accountId: number, isReply: boolean): Signature | null {
  const wanted = all.filter((s) => (isReply ? s.defaultReply : s.defaultNew));
  return wanted.find((s) => s.accountId === accountId) ?? wanted.find((s) => s.accountId == null) ?? null;
}

/** Signatures offered for an account in the Signature menu. */
export function signaturesFor(all: Signature[], accountId: number) {
  return all.filter((s) => s.accountId == null || s.accountId === accountId);
}

const DROP = "script,style,iframe,frame,frameset,object,embed,link,meta,base,form,input,button,select,textarea,title,head";

/** Defensive clean of HTML loaded into the editable body. The engine already sanitises
 *  quoted mail; this makes sure nothing active or page-styling slips into our document. */
export function cleanHtml(html: string): string {
  const doc = new DOMParser().parseFromString(`<body>${html}</body>`, "text/html");
  doc.body.querySelectorAll(DROP).forEach((n) => n.remove());
  for (const el of doc.body.querySelectorAll("*")) {
    for (const attr of [...el.attributes]) {
      const n = attr.name.toLowerCase();
      const v = attr.value.trim().toLowerCase();
      if (n.startsWith("on") || n === "contenteditable" || n === "srcset" || n === "id" || n === "class")
        el.removeAttribute(attr.name);
      else if ((n === "href" || n === "src" || n === "xlink:href") && /^(javascript|vbscript|data:text)/.test(v.replace(/\s/g, "")))
        el.removeAttribute(attr.name);
    }
  }
  // Quoted mail lives in the app's own document, so it mustn't be able to float over
  // or restyle the composer: drop positioning and stacking from inline styles.
  for (const el of doc.body.querySelectorAll<HTMLElement>("[style]")) {
    for (const prop of [...el.style]) {
      if (UNSAFE_STYLE.test(prop)) el.style.removeProperty(prop);
    }
    if (!el.getAttribute("style")?.trim()) el.removeAttribute("style");
  }
  return doc.body.innerHTML;
}

/** Removes pictures loaded from the internet (http, https or protocol-relative `src`), for
 *  signatures: they would be fetched whenever the signature is shown. */
export function stripRemoteImages(html: string): { html: string; removed: boolean } {
  const doc = new DOMParser().parseFromString(`<body>${html}</body>`, "text/html");
  let removed = false;
  for (const img of doc.body.querySelectorAll("img")) {
    const src = (img.getAttribute("src") ?? "").replace(/\s/g, "").toLowerCase();
    if (/^(https?:|\/\/)/.test(src)) {
      img.remove();
      removed = true;
    }
  }
  return { html: removed ? doc.body.innerHTML : html, removed };
}

const UNSAFE_STYLE = /^(position|z-index|inset|top|left|right|bottom|transform|translate|rotate|scale|zoom|clip-path|mask|filter|backdrop-filter|pointer-events|content-visibility)/;

const escMap: Record<string, string> = { "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;" };
export const esc = (s: string) => s.replace(/[&<>"]/g, (c) => escMap[c]);

/** Plain text to editor HTML, one div per line. */
export function textToHtml(text: string) {
  if (!text) return "";
  return text
    .replace(/\r\n?/g, "\n")
    .split("\n")
    .map((l) => (l ? `<div>${esc(l)}</div>` : "<div><br></div>"))
    .join("");
}

const BLOCK = new Set([
  "address", "article", "aside", "blockquote", "div", "dl", "dt", "dd", "fieldset", "figure", "footer", "h1", "h2",
  "h3", "h4", "h5", "h6", "header", "hr", "li", "main", "nav", "ol", "p", "pre", "section", "table", "tr", "ul",
]);
const SKIP = new Set(["script", "style", "head", "title", "template"]);

/** HTML body to a readable text/plain alternative. */
export function htmlToText(html: string): string {
  const doc = new DOMParser().parseFromString(`<body>${html}</body>`, "text/html");
  let out = "";
  const newline = (n = 1) => {
    if (!out) return;
    const have = out.length - out.replace(/\n+$/, "").length;
    if (have < n) out += "\n".repeat(n - have);
  };
  const walk = (node: Node, pre: boolean, quote: number) => {
    if (node.nodeType === Node.TEXT_NODE) {
      let t = node.textContent ?? "";
      if (!pre) {
        t = t.replace(/\s+/g, " ");
        if (out === "" || out.endsWith("\n") || out.endsWith(" ")) t = t.replace(/^ /, "");
      }
      if (quote && t) t = t.replace(/\n/g, "\n" + "> ".repeat(quote));
      out += t;
      return;
    }
    if (node.nodeType !== Node.ELEMENT_NODE) return;
    const el = node as HTMLElement;
    const tag = el.tagName.toLowerCase();
    if (SKIP.has(tag)) return;
    if (tag === "br") {
      out = out.replace(/ +$/, "") + "\n" + (quote ? "> ".repeat(quote) : "");
      return;
    }
    if (tag === "hr") {
      newline();
      out += "________________________________\n";
      return;
    }
    if (tag === "img") {
      const alt = el.getAttribute("alt");
      if (alt) out += `[${alt}]`;
      return;
    }
    const block = BLOCK.has(tag);
    if (block) newline();
    if (tag === "li") {
      const parent = el.parentElement;
      if (parent?.tagName.toLowerCase() === "ol") out += `${[...parent.children].indexOf(el) + 1}. `;
      else out += "• ";
    }
    if (tag === "td" || tag === "th") {
      if (el.previousElementSibling) out += "\t";
    }
    const q = tag === "blockquote" ? quote + 1 : quote;
    if (tag === "blockquote") out += "> ".repeat(q);
    for (const child of el.childNodes) walk(child, pre || tag === "pre", q);
    if (tag === "a") {
      const href = el.getAttribute("href") ?? "";
      const text = (el.textContent ?? "").trim();
      if (/^https?:/i.test(href) && href !== text && href.replace(/\/$/, "") !== text.replace(/\/$/, "")) out += ` <${href}>`;
    }
    if (block) newline(tag === "p" ? 2 : 1);
  };
  walk(doc.body, false, 0);
  return out
    .split("\n")
    .map((l) => l.replace(/[ \t]+$/, ""))
    .join("\n")
    .replace(/\n{3,}/g, "\n\n")
    .trim();
}

/** "14:02" for the Saved to Drafts line. */
export function clock(d = new Date()) {
  return d.toLocaleTimeString("en-GB", { hour: "2-digit", minute: "2-digit" });
}
