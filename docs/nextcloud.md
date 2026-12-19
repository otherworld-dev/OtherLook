# OtherLook and Nextcloud

[Back to the README](../README.md)

OtherLook keeps your calendars, contacts and tasks in Nextcloud, in the same place the Nextcloud
Calendar, Contacts and Tasks apps keep them. Anything you change in OtherLook shows up in the
Nextcloud web interface and on your phone, and the other way round. Mail stays with your mail
server, so OtherLook does not need the Nextcloud Mail app.

## Adding a Nextcloud account

In the Nextcloud account dialog you type the address you use to open Nextcloud in a browser.
OtherLook then signs in with Nextcloud's Login Flow v2: your browser opens on your own
Nextcloud's sign-in page, and once you have signed in and granted access, Nextcloud gives
OtherLook an app password of its own. It appears in your Nextcloud security settings as
"OtherLook/<version>", so you can see it and revoke it there at any time, and your real
password never reaches OtherLook. If you would rather not use the browser, "Use an app
password instead" takes an app password you have made yourself.

The app password is kept in the system keychain with the mail passwords (on Android it is
encrypted with a key held in the Android Keystore). Every request carries it, so OtherLook only
ever sends it to your Nextcloud's own address and never follows a link in the server's replies
to another host. For a server with a self-signed certificate there is an "Accept invalid
certificates" box under the advanced settings.

Once signed in, OtherLook finds your calendars, task lists and address books by itself
(through `/.well-known/caldav` and `/.well-known/carddav`, or Nextcloud's `/remote.php/dav/`),
including read-only ones such as the birthdays calendar and Recently contacted. These are shown
with a lock and cannot be edited from OtherLook.

## What syncs

- **Calendars.** Events, repeating events and reminders. Repeats are worked out in the event's
  own time zone, so a weekly 09:00 meeting stays at 09:00 when the clocks change.
- **Meetings with attendees.** OtherLook sends the invitations, updates and cancellations
  itself, by email from your own mail account (iMIP, RFC 6047), as classic Outlook does with a
  server that is not Exchange, and keeps track of the answers. The calendar copy is saved with
  `Schedule-Reply: F` so Nextcloud does not mail anyone a second time. Invitations you receive
  can be accepted, declined or answered tentatively.
- **Contacts.** vCard 3.0 and 4.0, with contact groups, photos and birthdays.
- **Tasks.** Due dates, priority, progress, tags and subtasks. Flagging an email for follow-up
  makes a task in your default task list, linked to that email, so you can open the message
  from the task.

## How sync works

Sync runs when OtherLook starts, every 5 minutes, when you ask for it, and about 2 seconds
after you change something. It uses sync tokens (RFC 6578), so only what has changed since the
last pass is downloaded, and falls back to comparing ETags if the server cannot use them.

OtherLook keeps a full offline copy, so calendars, contacts and tasks still work without a
connection, and anything you change is sent when the connection comes back. Every write is
conditional (`If-Match` or `If-None-Match`), so if someone changed the same item in Nextcloud
first, OtherLook does not overwrite it: it keeps the server's copy and tells you your change
could not be saved.

Edits are lossless. OtherLook only rewrites the fields you changed, and everything else in the
card or event (photos, X- properties, alarms it does not show, time zones, attendees) is written
back exactly as it was read, so editing a contact or event in OtherLook does not strip out
anything another app put there.

## With Claude

The MCP server (`otherlook-mcp`) can search and read your contacts, list events, find free
time, add and change events, and add, update and complete tasks. Its changes are saved to
OtherLook's local copy and synced to Nextcloud by OtherLook. It never adds attendees, and it
does not change or delete an event that already has attendees, as that would mean emailing
them; for a meeting with other people Claude drafts an invitation email for you to send. See [the MCP server README](../crates/mcp/README.md) for the full list of tools.

## Settings sync

With OtherLook Plus, settings sync can carry your Nextcloud accounts to another machine along
with your mail accounts, so a new install does not need you to sign in to Nextcloud again. See
[OtherLook Plus and settings sync](plus-and-sync.md).

## Tested with

The integration tests run against a real Nextcloud 34 (the official `nextcloud:34.0.5-apache`
Docker image) with the Contacts, Calendar and Tasks apps enabled, over CalDAV and CardDAV. The
header of `crates/engine/tests/nextcloud.rs` has the commands to start the container and run
them.
