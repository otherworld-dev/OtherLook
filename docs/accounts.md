# Microsoft 365 and Gmail accounts

[Back to the README](../README.md)

Microsoft has turned off password sign-in for IMAP and SMTP on Exchange Online, which covers
Microsoft 365 work and university accounts as well as Outlook.com, and Gmail only allows it
with app passwords. For these accounts OtherLook signs in through the provider in your browser
(OAuth2, the authorization code flow with PKCE) and then uses the token it is given with
XOAUTH2 for both IMAP and SMTP. Your password never reaches OtherLook. The refresh token is
kept in the system keychain next to the other passwords, and the short-lived access tokens are
only held in memory and renewed a few minutes before they expire.

When you add an account whose address belongs to one of these providers (worked out from the
domain, its MX records, or an `autodiscover` record pointing at Exchange Online), the Add
Account dialog offers "Sign in with Microsoft" or "Sign in with Google" in place of the
password box. The browser opens on the provider's sign-in page and, once you have signed in,
lands on a page saying you can close the tab and return to OtherLook. If the provider later
withdraws the sign-in (a password change, or an administrator revoking it), the account stops
syncing with a message saying so, and Sign in again in Options > Accounts brings it back.

## Registering the sign-in apps

Every sign-in goes through an app registration of your own, as OtherLook does not ship one.
Each is free and only has to be done once. Paste the details into Options > Accounts >
Sign-in apps (the settings `oauth.microsoft.clientId`, `oauth.microsoft.tenant`,
`oauth.google.clientId` and `oauth.google.clientSecret`).

**Microsoft (Entra ID)**

1. Sign in to the Microsoft Entra admin center (entra.microsoft.com) and open App
   registrations, then New registration. A personal Microsoft account or a free developer
   tenant works for this; many universities do not let students register apps in their own
   directory.
2. For Supported account types choose "Accounts in any organizational directory and personal
   Microsoft accounts", so the app can be used with a university or work account that lives in
   another tenant.
3. Under Redirect URI choose the "Public client/native (mobile & desktop)" platform and enter
   `http://localhost`. OtherLook listens on a random port on 127.0.0.1 for the duration of the
   sign-in, and Microsoft accepts any port for a localhost redirect.
4. In API permissions, add the delegated permissions `IMAP.AccessAsUser.All` and `SMTP.Send`
   from Office 365 Exchange Online, and `offline_access` from Microsoft Graph.
5. Copy the Application (client) ID into the Microsoft client ID box. Leave the tenant empty
   (it then uses `common`) unless the app is registered for a single organisation.

Before relying on this for a university account it is worth checking two things with the
university. First, whether users may consent to a third-party app themselves; if not, the
sign-in page asks for an administrator's approval and IT have to approve the app once.
Second, whether IMAP and authenticated SMTP are enabled for student mailboxes, as some
organisations turn them off. In both cases the sign-in itself works but the mail servers
refuse the token, and OtherLook says so.

**Google**

1. In the Google Cloud console create a project, open APIs & Services and set up the OAuth
   consent screen with the scope `https://mail.google.com/`, adding yourself as a test user
   while the app is unverified.
2. Under Credentials, create an OAuth client ID with the application type "Desktop app".
3. Copy the client ID and client secret into the Google boxes. Google treats the secret of a
   desktop app as not confidential, so it is kept in the settings with the client ID.
