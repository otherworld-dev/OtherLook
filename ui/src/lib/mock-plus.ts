// Mock OtherLook Plus for the browser preview. `?plus=active|none|paused|ended` picks the
// starting state (default: none). In the preview any key ending "PLUS" unlocks, "LAPSED"
// has ended, "NOPE" isn't recognised, and "OFFLINE" can't be checked.

import type { PlusStatus, PlusView } from "./types";

const params = typeof location !== "undefined" ? new URLSearchParams(location.search) : new URLSearchParams();
const listeners = new Set<(v: PlusView) => void>();

const inMonth = () => new Date(Date.now() + 30 * 86_400_000).toISOString();

const start = (params.get("plus") ?? "none") as PlusStatus;
let status: PlusStatus = start;
let keyHint: string | null = start === "none" ? null : "PLUS";
let validUntil: string | null = start === "active" ? inMonth() : null;
let checkedAt: string | null = start === "none" ? null : new Date().toISOString();

export function mockPlusView(): PlusView {
  return {
    status,
    keyHint,
    validUntil,
    checkedAt,
    isPlus: status === "active",
    freeMailAccounts: 3,
    checkoutMonthly: "https://api.otherworld.test/billing/checkout?price=otherlook_plus_monthly",
    checkoutYearly: "https://api.otherworld.test/billing/checkout?price=otherlook_plus_yearly",
  };
}

function emit() {
  const v = mockPlusView();
  for (const h of listeners) h(v);
}

export function mockPlusListen(h: (v: PlusView) => void): () => void {
  listeners.add(h);
  return () => listeners.delete(h);
}

/** Returns undefined for commands that aren't Plus's. */
export async function mockPlusInvoke(cmd: string, args: Record<string, any>): Promise<unknown> {
  switch (cmd) {
    case "plus_status":
      return mockPlusView();
    case "plus_unlock": {
      await new Promise((r) => setTimeout(r, 500));
      const key = String(args.key ?? "").trim().toUpperCase();
      if (!key) throw "Paste your OtherLook Plus key first";
      if (key.endsWith("OFFLINE")) throw "Can't reach Otherworld Web Services to check the key. Check your connection and try again.";
      if (key.endsWith("NOPE")) throw "That key isn't recognised. Check it was pasted in full.";
      if (key.endsWith("LAPSED")) throw "That key's subscription has ended.";
      status = "active";
      keyHint = key.slice(-4);
      validUntil = inMonth();
      checkedAt = new Date().toISOString();
      emit();
      return mockPlusView();
    }
    case "plus_refresh":
      if (keyHint) checkedAt = new Date().toISOString();
      emit();
      return mockPlusView();
    case "plus_remove":
      status = "none";
      keyHint = validUntil = checkedAt = null;
      emit();
      return mockPlusView();
  }
  return undefined;
}
