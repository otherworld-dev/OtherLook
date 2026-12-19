# OtherLook

Mail, calendar, contacts and tasks for the desktop, in the style of classic Outlook, with a
built-in MCP server so Claude can search, sort and draft your mail. It never sends; that stays
with you. From Otherworld Dev Ltd.

It keeps a full offline copy of your mail from any IMAP and SMTP account, including Microsoft
365 and Gmail, with instant search, signatures, templates and rules for unwanted senders, and
syncs your calendars, contacts and tasks with Nextcloud. It runs on Windows, Linux and Android.

![The mail view, with folders on the left, the message list and the reading pane](docs/screenshots/mail.png)

| | |
| --- | --- |
| ![Calendar, work week view](docs/screenshots/calendar.png) | ![People, a contact card](docs/screenshots/people.png) |
| ![Tasks, grouped by due date](docs/screenshots/tasks.png) | ![The mail view in the dark theme](docs/screenshots/mail-dark.png) |

The screenshots use the built-in sample data, so every person, organisation and message in them is made up.

## Nextcloud

OtherLook is built around Nextcloud for everything that is not mail. You sign in to your
Nextcloud through the browser with Login Flow v2, so OtherLook gets an app password of its own
and never sees your real password. It then finds your calendars, task lists and address books
and keeps a full offline copy of them, synced over CalDAV and CardDAV with the Nextcloud
Calendar, Contacts and Tasks apps. Edits only touch the fields you changed, so nothing another
app put there is lost.

Meetings with attendees are sent by email from your own mail account, and replies are tracked
in the calendar. Flagging an email makes a task linked to it, and Claude can read and update
your calendar, contacts and tasks through the MCP server. How it works, and the Nextcloud
version it is tested against, is in [OtherLook and Nextcloud](docs/nextcloud.md).

## Documentation

| Page | What it covers |
| --- | --- |
| [OtherLook and Nextcloud](docs/nextcloud.md) | Signing in, what syncs, how conflicts and offline changes are handled, and what it is tested against |
| [Building and testing](docs/building.md) | The code layout, building on Windows and Linux (natively or in Docker), and the test suites |
| [Microsoft 365 and Gmail accounts](docs/accounts.md) | How OAuth2 sign-in works, and registering your own sign-in apps with Microsoft and Google |
| [Android](docs/android.md) | Building for Android, what works differently on a phone, and what has been tested |
| [Where OtherLook keeps its data](docs/data.md) | The database, attachments, passwords and what the update check sends |
| [OtherLook Plus and settings sync](docs/plus-and-sync.md) | How the Plus key is checked, and what settings sync stores and who can read it |
| [The MCP server](crates/mcp/README.md) | Setting up `otherlook-mcp` with Claude Desktop, and the full list of tools |

## OtherLook Plus

OtherLook is free. OtherLook Plus (£2.50 a month or £24 a year, bought from File > OtherLook
Plus) adds settings sync, the Claude integration (`otherlook-mcp`) and more than three mail
accounts. How the key is checked, and what happens if it lapses, is in
[OtherLook Plus and settings sync](docs/plus-and-sync.md).

## Using it with Claude

The installer puts `otherlook-mcp.exe` next to `OtherLook.exe`. To register it with Claude Code:

```
claude mcp add otherlook --scope user -- "C:\Users\<you>\AppData\Local\OtherLook\otherlook-mcp.exe"
```

For Claude Desktop, and for the full list of tools, see `crates/mcp/README.md`. Claude's
changes go to OtherLook's local copy straight away, and the app syncs them to the server. If
the app is closed, they wait until it next opens.

## Licence

OtherLook is free software, released under the GNU Affero General Public License, version 3 or
(at your option) any later version. The full text is in `LICENSE`, and the licences of the
libraries it uses are in `THIRD-PARTY-NOTICES.txt`.

The OtherLook Plus key check and settings sync run on Otherworld Web Services, which is a
separate service and not part of this repository. The app only talks to it over the API described in
[OtherLook Plus and settings sync](docs/plus-and-sync.md), and it keeps working as a mail, calendar, contacts and tasks client without it.

## Contributing

Issues and suggestions are welcome on GitHub. If you would like to send a pull request, please
open an issue first so the change can be discussed. Otherworld Dev Ltd also distributes its own
builds of OtherLook, so before a pull request is merged you will be asked to agree that your
change can be included in those builds as well as under the AGPL.
