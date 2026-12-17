// OAuth2 sign-in presets (mirror of crates/engine/src/oauth: preset, by_domain) and the
// settings keys of the sign-in apps.

import type { Account, OAuthProvider, Security } from "./types";

export interface OAuthPreset {
  name: string;
  imapHost: string;
  imapPort: number;
  imapSecurity: Security;
  smtpHost: string;
  smtpPort: number;
  smtpSecurity: Security;
}

export const PRESETS: Record<OAuthProvider, OAuthPreset> = {
  microsoft: {
    name: "Microsoft",
    imapHost: "outlook.office365.com",
    imapPort: 993,
    imapSecurity: "tls",
    smtpHost: "smtp.office365.com",
    smtpPort: 587,
    smtpSecurity: "startTls",
  },
  google: {
    name: "Google",
    imapHost: "imap.gmail.com",
    imapPort: 993,
    imapSecurity: "tls",
    smtpHost: "smtp.gmail.com",
    smtpPort: 465,
    smtpSecurity: "tls",
  },
};

/** Settings keys (Options > Accounts > Sign-in apps). */
export const OAUTH_SETTINGS = {
  microsoftClientId: "oauth.microsoft.clientId",
  microsoftTenant: "oauth.microsoft.tenant",
  googleClientId: "oauth.google.clientId",
  googleClientSecret: "oauth.google.clientSecret",
} as const;

export const clientIdKey = (p: OAuthProvider) =>
  p === "microsoft" ? OAUTH_SETTINGS.microsoftClientId : OAUTH_SETTINGS.googleClientId;

/** True when a sign-in app is set up for the provider. */
export function hasSignInApp(settings: Record<string, string>, p: OAuthProvider): boolean {
  return !!settings[clientIdKey(p)]?.trim();
}

/** The provider of a well-known consumer domain (the backend also checks MX records). */
export function providerByDomain(domain: string): OAuthProvider | null {
  const d = domain.trim().replace(/\.$/, "").toLowerCase();
  const labels = d.split(".");
  if (d.endsWith(".onmicrosoft.com") || d === "msn.com" || d === "passport.com") return "microsoft";
  if (["outlook", "hotmail", "live", "windowslive"].includes(labels[0]) && labels.length >= 2 && labels.length <= 3)
    return "microsoft";
  if (d === "gmail.com" || d === "googlemail.com") return "google";
  return null;
}

/** The provider an account signs in with, or null for a password account. */
export function accountProvider(a: Account): OAuthProvider | null {
  return a.auth?.kind === "oauth2" ? a.auth.provider : null;
}
