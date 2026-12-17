// Opening links from plain-text message bodies. mailto: goes to our own composer; web
// links go to the system browser through the engine's open_url command (the mock opens
// a new tab).

import { openComposer, openUrl } from "./api";
import { app } from "./stores.svelte";
import { errText } from "./format";

/** Percent-decodes, leaving text with a broken escape as it was instead of throwing. */
function decode(s: string): string {
  try {
    return decodeURIComponent(s);
  } catch {
    return s;
  }
}

/** Recipients of a mailto: link ("mailto:a@example.com,b@example.org?to=c@example.net"), the way
 *  src-tauri's links::mailto_recipients reads them: the address part and every to= field,
 *  split on , and ;, decoded, de-duplicated (case-insensitively), anything without an @
 *  dropped. cc=, subject= and body= are skipped: a new message starts with just To. */
export function mailtoRecipients(href: string): string[] {
  if (!/^mailto:/i.test(href)) return [];
  const rest = href.slice(7);
  const q = rest.indexOf("?");
  const out: string[] = [];
  const add = (s: string) => {
    for (const part of decode(s).split(/[,;]/)) {
      const e = part.trim();
      if (e.includes("@") && !out.some((x) => x.toLowerCase() === e.toLowerCase())) out.push(e);
    }
  };
  add(q < 0 ? rest : rest.slice(0, q));
  if (q >= 0) {
    for (const pair of rest.slice(q + 1).split("&")) {
      const eq = pair.indexOf("=");
      if (eq > 0 && decode(pair.slice(0, eq)).trim().toLowerCase() === "to") add(pair.slice(eq + 1));
    }
  }
  return out;
}

export async function openLink(href: string) {
  if (href.toLowerCase().startsWith("mailto:")) {
    const to = mailtoRecipients(href).map((email) => ({ name: null, email }));
    try {
      await openComposer({ kind: "new", accountId: app.currentAccountId, to });
    } catch (e) {
      app.notify(`Couldn't open a new message: ${errText(e)}`);
    }
    return;
  }
  if (!/^https?:\/\//i.test(href)) return;
  try {
    await openUrl(href);
  } catch (e) {
    app.notify(`Couldn't open the link: ${errText(e)}`);
  }
}
