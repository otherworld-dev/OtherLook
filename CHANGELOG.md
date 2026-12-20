# Changelog

All notable changes to OtherLook are recorded here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## [Unreleased]

## [0.4.0] - 2026-12-13

### Added
- Undo for mail. Deleting, archiving, moving, marking junk, marking read or unread and
  flagging each show a notice with an Undo button for a few seconds, and Ctrl+Z undoes your
  last 20 changes one at a time (not while you're typing). Moves to another account can't be
  undone.
- Mail you've replied to shows a blue reply arrow before its subject in the message list, and
  "You replied to this message on ..." above it in the reading pane. Sending a reply (or a
  Send Later reply when it goes) marks the original as replied on the server too, dated when
  it went. Replies made in another mail app show up the same way, dated by the reply in Sent
  Items once that has synced. The Claude integration sees it as `replied` and `replied_at`.

### Changed
- Deleting mail that is already in Deleted Items asks first, as it's deleted for good.

### Fixed
- A Send Later message that went just before OtherLook closed, and whose Sent copy was only
  saved on the next start, now has the date it was sent with in Sent Items, not the one it was
  scheduled with.
- Accounts already brought in from Thunderbird have an "Import signature" button in Import
  from Thunderbird, so a signature that came in as raw HTML tags before 0.3.0 can be imported
  again. It replaces the earlier imported signature and keeps its default settings.

## [0.3.0] - 2026-12-10

### Added
- OtherLook Plus (File > OtherLook Plus), £2.50 a month or £24 a year: one licence key that
  covers settings sync, the Claude integration and more than three mail accounts. OtherLook
  itself stays free, and nothing you already have is taken away.
- Mail can be moved between accounts: drag it onto another account's folder, or pick one in
  Move to Folder. The message is uploaded to the new account first and only deleted from the
  old one once it's there; if the upload fails, it stays where it was.
- The Claude integration can create mail folders (`create_folder`), at the top level or below
  another folder, and can move mail to a folder in another account.
- Signatures have a Design tab: fill in your name, job title, contact details, logo and links,
  pick one of four layouts, an accent colour, font and spacing, and the preview shows what it
  will look like, including in a dark mode reader. The HTML it makes is a table with inline
  styles, so it keeps its shape in Outlook, Gmail and Apple Mail.

### Changed
- The Claude integration (`otherlook-mcp`) needs OtherLook Plus.
- Signature and template editors have a fuller toolbar (font, size, colour, highlight,
  alignment, bullets, picture, line, two-column table, clear formatting) and a Source button
  for editing the HTML directly. Pictures are shrunk to under 20 KB so settings sync can carry
  them, and pictures from the internet are left out of signatures.
- Adding a fourth mail account needs OtherLook Plus; accounts you already have keep working.
- Settings sync accepts the Plus key, so setting it up no longer asks for a separate licence.
- Settings sync and updates now refer to Otherworld Web Services, the new name for
  Otherworld Services.

### Fixed
- Dragging mail onto a folder works on Windows; before, the cursor showed a stop sign.
- Thunderbird signatures written in HTML without "Use HTML" ticked showed as raw tags after
  importing them, they now come in as HTML with their styling kept. Delete and import again
  to fix one that already came in wrong.
- A signature or template too big for settings sync can't be saved, rather than stopping sync for
  everything else.
- Dragging a message no longer marks it as read; clicking it still does.
- A message without a Message-ID that was only just moved to another account can't be moved
  on again until it has settled, so it can no longer be left behind as a duplicate.
- Moving a partly downloaded message to another account, or opening its attachments, no
  longer fails with "This message has changed on the server" for mail with a DKIM signature.

## [0.2.0] - 2026-11-17

### Added
- Settings sync, a paid Otherworld Services option for keeping your mail and Nextcloud
  accounts (with their passwords), signatures, templates, rules and settings the same on every
  machine, phone included. It is end-to-end encrypted with a sync passphrase and a recovery
  key, and you choose which accounts to sync. Mail, contacts, calendars and tasks are not
  synced, and Gmail and Microsoft accounts ask for one sign-in on the new machine.
- Outgoing server sign-in for each account: the same as incoming, a different user name
  and password (such as a sending service with a fixed user name and an API key), or none.
  Set it when adding an account or later with Outgoing server... in Options > Accounts.
- Open a message in its own window.
- Drag accounts and favourite folders into your own order.

### Changed
- OtherLook joins the Other family's new look: a new icon (an envelope in a slate blue ring),
  a bolder version of it for the taskbar, title bar and other small places, and the
  Otherworld look recoloured in slate blue on warm slate, chalk and stone, in light and dark.
  Gwyn and the Otherworld wordmark take the studio's new colours. Fluent and Classic are
  unchanged, and Fluent is still the default look.
- Saved passwords are only ever sent to their own servers, and the Thunderbird import only
  reads the profiles it finds or you choose.
- On Android: 48 px touch targets and phone-sized text throughout, bigger menu items, a way
  back out of the folder list, and no update controls (the Play Store updates the app).

### Fixed
- Installing or updating while Claude Code, Claude Desktop or another app is using OtherLook's
  mail tools no longer stops with "Error opening file for writing: otherlook-mcp.exe". The
  copy in use carries on, the new one takes its place, and the old one is tidied away when
  OtherLook next starts. Uninstalling works in the same situation too.
- After an update, the Start menu, desktop and taskbar show the new icon straight away rather
  than the old one Windows had cached.
- Accounts imported from Thunderbird whose outgoing server has its own login now bring that
  login and its saved password across, instead of signing in to it with the incoming login
  (which such servers refuse with "Invalid username"). Importing again offers accounts
  added before an update of just their outgoing server settings.
- Wrong Thunderbird primary passwords now have to wait before the next try, one wait across
  all profiles, and the right one no longer resets it.
- Yearly events with a day of the month but no month in their rule (as Samsung Calendar
  writes them) repeat once a year rather than every month.
- Changes made just as OtherLook starts are no longer missed.
- Links in formatted mail open on Android, the Outbox and the New Email button fit a phone
  screen, and Android builds are 16 KB aligned for Google Play.
- Red and amber text on hovered and selected rows keeps AA contrast, and task tags stay
  inside the subject column.

## [0.1.1] - 2026-11-06

The first public release.

### Added
- Mail with a full offline copy: IMAP and SMTP, Microsoft 365 and Gmail sign-in, rules,
  snooze, send later, bodies and attachments fetched on demand for large mailboxes.
- Calendar, contacts and tasks synced with Nextcloud, including meetings with attendees
  (OtherLook sends the invitations itself), invitation replies and reminders.
- Three looks (Classic, Fluent and Otherworld), each in light and dark.
- The Other family icon, wordmark and Gwyn in the About box, empty states and loading screen.
- `otherlook-mcp`, a local MCP server so Claude can search, sort and draft mail; it never sends.
- Automatic updates from Otherworld Services: checked every 4 hours, verified, and installed
  quietly when you close OtherLook, lock the computer or leave it idle, never while you are
  writing or something is sending. Stable and Beta channels.
- Linux (.deb and AppImage) and Android builds.
