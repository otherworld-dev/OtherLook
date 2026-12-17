// The window's look: three skins layered over the theme tokens, each in light and dark.
// The choice is the `view.look` setting; the last one applied is cached in localStorage so
// main.ts can paint it before the settings load, and so a composer window can follow it.
// The mock also takes ?look=classic|fluent|otherworld (or a|b|c) for screenshots.

export type Look = "classic" | "fluent" | "otherworld";

export const DEFAULT_LOOK: Look = "fluent";

export const LOOKS: { id: Look; name: string; description: string }[] = [
  { id: "classic", name: "Classic", description: "Crisp and familiar, closest to Office 2019." },
  { id: "fluent", name: "Fluent", description: "Soft cards on a tinted backdrop, with rounded selection." },
  { id: "otherworld", name: "Otherworld", description: "The studio's own: a slate frame, slate blue accents and warm chalk panes." },
];

/** The localStorage key holding the last look applied. */
export const LOOK_KEY = "otherlook.look";

const ALIASES: Record<string, Look> = {
  a: "classic",
  b: "fluent",
  c: "otherworld",
  classic: "classic",
  fluent: "fluent",
  otherworld: "otherworld",
};

/** Any stored value, including the retired "none" (the original styling) or nothing at all,
 *  as one of the three looks. */
export function normaliseLook(v: string | null | undefined): Look {
  return (v && ALIASES[v.toLowerCase()]) || DEFAULT_LOOK;
}

/** The mock's ?look= override, if any (never inside Tauri). */
export function urlLook(): Look | null {
  if ("__TAURI_INTERNALS__" in window) return null;
  const v = new URLSearchParams(location.search).get("look")?.toLowerCase();
  return (v && ALIASES[v]) || null;
}

/** The look to paint first: the URL override, else the cached one, else the default. */
export function cachedLook(): Look {
  try {
    return urlLook() ?? normaliseLook(localStorage.getItem(LOOK_KEY));
  } catch {
    return DEFAULT_LOOK;
  }
}

// Otherworld's faces are bundled but only fetched once it's chosen: the @font-face rules
// arrive with a dynamic import, and the switch waits for the files so the window repaints
// once in the new face rather than flashing the fallback first. The promise is kept, so
// the CSS is injected and the files fetched once per window however often the look changes.
let fonts: Promise<void> | null = null;

export function loadOtherworldFonts(): Promise<void> {
  fonts ??= import("../styles/looks/fonts.css")
    .then(() =>
      Promise.all([
        document.fonts.load('400 13px "OL Instrument Sans"'),
        document.fonts.load('600 13px "OL Instrument Sans"'),
        document.fonts.load('600 20px "OL Inter Tight"'),
      ]),
    )
    .then(() => undefined)
    .catch(() => undefined);
  // Never hold the switch for long: past this, the faces swap in when they arrive.
  return Promise.race([fonts, new Promise<void>((r) => setTimeout(r, 600))]);
}

let ticket = 0;

/** Paint a look on this window's root and remember it. Resolves once it's showing. */
export async function applyLook(v: Look): Promise<void> {
  const root = document.documentElement;
  const mine = ++ticket;
  if (v === "otherworld" && root.dataset.look !== v) await loadOtherworldFonts();
  if (mine !== ticket) return; // a later choice won
  root.dataset.look = v;
  try {
    if (localStorage.getItem(LOOK_KEY) !== v) localStorage.setItem(LOOK_KEY, v);
  } catch {
    /* storage unavailable */
  }
}
