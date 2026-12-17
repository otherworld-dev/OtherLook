import type { TbAccount, TbProfile, TbScan } from "./types";

/** One row of the Thunderbird import list. */
export interface TbRow {
  checked: boolean;
  /** Typed for this account only; never leaves memory except to the import command. */
  password: string;
  /** The outgoing server's password, typed when Thunderbird has none saved for it. */
  smtpPassword: string;
  /** "updating"/"updated": an account already in OtherLook getting Thunderbird's outgoing settings. */
  state: "idle" | "adding" | "added" | "updating" | "updated" | "failed";
  error: string;
}

/**
 * State of the Thunderbird import dialog. It lives here, not in the component, so the dialog can
 * give way to the Add Account dialog (Edit…) and come back to the same list. Passwords stay in
 * memory only and `reset()` clears everything when the dialog really closes.
 */
export const tbSession = $state({
  firstRun: false,
  loaded: false,
  profiles: [] as TbProfile[],
  profilePath: "",
  primary: "",
  scan: null as TbScan | null,
  skipped: false,
  rows: {} as Record<string, TbRow>,
});

/** Bumped by every reset; async work started earlier compares it and drops its results. */
let generation = 0;
export const tbGeneration = () => generation;

export function resetTbSession() {
  generation++;
  tbSession.firstRun = false;
  tbSession.loaded = false;
  tbSession.profiles = [];
  tbSession.profilePath = "";
  tbSession.primary = "";
  tbSession.scan = null;
  tbSession.skipped = false;
  tbSession.rows = {};
}

export const tbTickable = (a: TbAccount) => a.status === "ready" || a.status === "needsPassword";

/** An account already in OtherLook whose outgoing server settings can be brought across. */
export const tbRepairable = (a: TbAccount) => a.status === "alreadyAdded" && a.outgoingDiffers && a.existingAccountId != null;
