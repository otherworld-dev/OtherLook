import type { Account, OutgoingInput } from "./types";

type Current = Pick<Account, "imapHost" | "imapSecurity" | "smtpHost" | "smtpSecurity" | "smtpAuth">;
type Target = Pick<OutgoingInput, "smtpHost" | "smtpSecurity">;

// As the engine decides it (`incoming_password_reusable`, `smtp_password_reusable`): a saved
// password only goes, untyped, to a server it already goes to. Hosts compare trimmed and
// ignoring case; the port may change; turning encryption off counts as a new server unless the
// matched one is already plain.

const sameHost = (a: string, b: string) => a.trim().toLowerCase() === b.trim().toLowerCase();
const notDowngraded = (security: Target["smtpSecurity"], now: Target["smtpSecurity"]) => security !== "none" || now === "none";

/** The account's own password may go to `out` without being confirmed. */
export function incomingPasswordReusable(account: Current, out: Target): boolean {
  const incoming = sameHost(out.smtpHost, account.imapHost) && notDowngraded(out.smtpSecurity, account.imapSecurity);
  const outgoing =
    (account.smtpAuth ?? "sameAsIncoming") === "sameAsIncoming" &&
    sameHost(out.smtpHost, account.smtpHost) &&
    notDowngraded(out.smtpSecurity, account.smtpSecurity);
  return incoming || outgoing;
}

/** The saved outgoing password may go to `out` without being typed again. */
export function smtpPasswordReusable(account: Current, out: Target): boolean {
  return account.smtpAuth === "separate" && sameHost(out.smtpHost, account.smtpHost) && notDowngraded(out.smtpSecurity, account.smtpSecurity);
}
