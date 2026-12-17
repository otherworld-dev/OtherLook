# otherlook-mcp

A small MCP server (stdio) that lets Claude Code and Claude Desktop work with the mail in
OtherLook: search it, read it, sort it out, and write drafts. It can't send anything. Drafts go
into the account's Drafts folder and you send them yourself from OtherLook.

If a Nextcloud account is set up in OtherLook it also works with the contacts, calendar and
tasks OtherLook keeps from it: search and edit contacts, read the calendar, find free time, add
and change events, and list, add and complete tasks. It never adds attendees to an event, and it
won't change or delete an event that already has attendees (Nextcloud would email them); that's
done in OtherLook. For a meeting with other people Claude drafts an invitation email instead.

It reads OtherLook's own SQLite database. Changes (read/unread, flags, moves, archive, delete,
drafts) are made to OtherLook's local copy straight away and added to the same action queue the
app uses, so the app syncs them to the mail server. If OtherLook is closed they wait until it
next opens. The app and the server can have the database open at the same time.

Contacts, events and tasks are changed the same way: written to OtherLook's local copy at once
and marked for the app to push to Nextcloud, which it does within a few seconds while it's
running, or when it next starts.

There is no send tool and no route to SMTP in this crate. A test checks that.

The tools need OtherLook Plus. The server doesn't contact anything to check: it reads the answer
the app last got for the Plus key (cached in the machine-local `plus.state` setting). Without
Plus every tool call returns an error saying how to add a key, and nothing is read or changed.

## Build

```
cargo build --release -p otherlook-mcp
```

The binary ends up at `target\release\otherlook-mcp.exe` (Windows) or
`target/release/otherlook-mcp` (Linux).

## Tools

### Mail

| Tool | Arguments | Returns |
|---|---|---|
| `list_accounts` | none | id, name, email |
| `list_folders` | `account_id?` | id, account_id, path, role, unread, total |
| `list_messages` | `folder_id?`, `account_id?`, `role?` (inbox, sent, drafts, trash, junk, archive, snoozed), `unread_only?`, `flagged_only?`, `sort?` (newest, oldest, sender, largest), `limit?` (50, max 200), `offset?` | message summaries plus `has_more`. With no folder_id or account_id it lists the unified inbox of every account |
| `search_mail` | `query`, `account_id?`, `folder_id?`, `from?`, `since?`, `until?` (ISO date or datetime), `limit?` (25, max 200) | message summaries, newest first |
| `get_message` | `id`, `format?` (text or html) | headers, folder, account, flags, attachment list, body (text is cut at 50,000 characters). Doesn't mark it read |
| `get_thread` | `id` | the conversation oldest first, each with a short excerpt of its new text |
| `top_senders` | `folder_id?`, `account_id?`, `role?`, `limit?` (20, max 100) | email, name, count, unread, newest date per sender |
| `mark_read` | `ids`, `read?` (true) | confirmation |
| `flag` | `ids`, `flagged?` (true) | confirmation |
| `move_messages` | `ids`, `folder_id` | confirmation. To another account: uploaded there, the original deleted once it lands; partly downloaded messages are refused (download them in OtherLook first) |
| `create_folder` | `account_id`, `name`, `parent_folder_id?` | the new folder's id and path. Usable by `move_messages` straight away; OtherLook creates it on the mail server at its next sync |
| `archive` | `ids` | confirmation (an Archive folder is created if the account has none) |
| `delete` | `ids` | confirmation. Moves to Deleted Items / Trash; anything already in Trash is deleted for good |
| `snooze` | `ids`, `until` (ISO datetime, in the future) | confirmation. Moves them to the account's Snoozed folder (created if needed); OtherLook brings them back to the Inbox, unread, at that time (or on its next start) |
| `unsnooze` | `ids` | confirmation. Back to the Inbox now |
| `save_draft` | `account_id`, `to`, `cc?`, `bcc?`, `subject`, `body`, `reply_to_id?`, `reply_all?` | confirmation |

A message summary has id, date, from, subject, snippet, unread, flagged, replied, has_attachments and
folder_id (plus the folder path in search results and multi-account lists, and `to` for Sent and
Drafts). Dates are ISO 8601 in local time. Ids are OtherLook's local ids.

`save_draft` takes addresses as `name@example.com` or `Name <name@example.com>`. The body can be
plain text (blank lines make paragraphs) or HTML. With `reply_to_id` it sets In-Reply-To and
References, defaults `to` to the sender (or to the original recipients when replying to your own
sent mail), defaults the subject to `RE: <original>` without doubling the prefix, and quotes the
original underneath the way Outlook does. `account_id`, `to` and `subject` are only optional for a
reply.

### Contacts, calendar and tasks (Nextcloud)

| Tool | Arguments | Returns |
|---|---|---|
| `list_calendars` | none | calendars and task lists (id, name, account, colour, read_only, events, tasks, visible), address books, and the default calendar, task list and address book ids |
| `list_events` | `from?`, `to?` (default today to 7 days on, at most 366 days), `calendar_id?` | one entry per occurrence: event_id, recurrence_id, title, start, end, all_day, location, calendar, recurring, attendees (count), my_status |
| `get_event` | `event_id`, `recurrence_id?` | the event in full: times, timezone, location, description, repeat, reminders, show_as, organizer and attendees (read-only) |
| `find_free_time` | `from`, `to`, `duration_minutes`, `working_hours_only?` (true: 09:00-17:30 Monday to Friday, local time), `calendar_ids?` | free slots (start, end, minutes). Busy, tentative and out-of-office events count as busy; free ones and declined meetings don't |
| `add_event` | `calendar_id?`, `title`, `start`, `end?` or `duration_minutes?` (60), `all_day?`, `location?`, `description?`, `reminder_minutes?`, `show_as?`, `repeat?` (`freq`, `interval`, `by_day`, `until` or `count`) | confirmation with the event_id. No attendees, ever |
| `update_event` | `event_id`, `scope` (occurrence or series), `recurrence_id?`, `title?`, `start?`, `end?`, `location?`, `description?` | confirmation. Refused for events with attendees and read-only calendars |
| `delete_event` | `event_id`, `scope`, `recurrence_id?` | confirmation. Refused for events with attendees and read-only calendars |
| `search_contacts` | `query`, `limit?` (20, max 100) | id, name, emails, phones, organisation, title |
| `get_contact` | `id` | the contact in full, without the photo |
| `add_contact` | `address_book_id?`, `display_name`, `emails?`, `phones?`, `organisation?`, `title?`, `notes?` | confirmation with the id |
| `update_contact` | `id`, then any of the `add_contact` fields | confirmation. Only the fields given change |
| `list_tasks` | `list_id?`, `include_completed?`, `due_before?` | id, title, due, priority, completed, list, parent, notes, linked_email (Message-ID and local message id) |
| `add_task` | `list_id?`, `title`, `due?`, `notes?`, `priority?` (high, medium, low), `parent_id?`, `from_message_id?` | confirmation with the task id |
| `complete_task` | `id`, `completed?` (true) | confirmation. A repeating task moves on to its next occurrence |
| `update_task` | `id`, `title?`, `due?`, `notes?`, `priority?` (`none` clears due or priority) | confirmation |

Without a Nextcloud account in OtherLook these tools say so ("No Nextcloud account is set up in
OtherLook yet. Add one under File → Add Account → Nextcloud.").

Times go in as ISO dates (`2026-11-05`) or datetimes (`2026-11-05T14:30`, local time unless an
offset is given) and come back in local time with the offset. All-day events and date-only due
dates come back as dates; an all-day event's `end` is its last day, and that's how `end` is read
for one too. A bare date in `from` / `to` covers the whole day. New timed events are written in
the computer's timezone, so a repeating one stays at the same local time across a DST change.

For a repeating event, `list_events` gives each occurrence a `recurrence_id`. Pass it with
`scope: "occurrence"` to change or delete just that one. With `scope: "series"` the whole series
changes; giving a `recurrence_id` as well makes a new `start` / `end` move every occurrence by the
same amount as that one.

New items go to the first writable calendar that holds events, the first writable address book,
and for tasks the list OtherLook uses for Add as task (else the first writable list). Calendars
hidden in OtherLook are left out of `list_events` and `find_free_time`.

`add_task` with `from_message_id` links the task to that email the way Flag → Add as task does in
OtherLook (by Message-ID), with the sender as the notes unless you give some. If the email already
has an open task nothing new is added. `list_tasks` turns a task's Message-ID back into the local
message id when the email is in OtherLook, so Claude can open it with `get_message`.

`emails` and `phones` are lists of strings, each with an optional label first: `"work:
jane@example.com"`, `"cell: +44 7700 900123"`. Given to `update_contact` they replace the whole
list; values that stay keep their labels.

Tool errors (an unknown id, a bad argument, no database) come back as a normal result with
`isError: true` and a sentence saying what went wrong.

## Protocol

JSON-RPC 2.0, one message per line on stdin/stdout. Handles `initialize` (protocol versions
2025-06-18, 2025-03-26 and 2024-11-05; anything else gets 2025-06-18), `ping`, `tools/list`,
`tools/call`, and ignores notifications. Batches are accepted. Only protocol messages go to
stdout; diagnostics go to stderr.

## Database location

By default it uses the same database as the OtherLook app:

- Windows: `%APPDATA%\OtherLook\otherlook.db`
- Linux: `~/.local/share/OtherLook/otherlook.db`

Set the `OTHERLOOK_DB` environment variable, or pass `--db <path>`, to use another file (`--db`
wins). If the database doesn't exist yet the tools say so ("open OtherLook and add an account
first") rather than creating an empty one.

## Registering it

Claude Code (all projects):

```
claude mcp add otherlook --scope user -- "E:\Git\OtherLook\target\release\otherlook-mcp.exe"
```

Claude Desktop: add this to `claude_desktop_config.json` (`%APPDATA%\Claude\claude_desktop_config.json`
on Windows) and restart the app:

```json
{
  "mcpServers": {
    "otherlook": {
      "command": "E:\\Git\\OtherLook\\target\\release\\otherlook-mcp.exe",
      "args": []
    }
  }
}
```

To point either one at a different database add `"--db", "<path>"` to the args (or `-- --db
<path>` after the exe for `claude mcp add`).

## Tests

```
cargo test -p otherlook-mcp
```

The integration tests build a temporary database, start the real binary and talk to it over
pipes: the handshake and version negotiation, the tool list (and that nothing in it sends),
listing, search, reading, threads, top senders, every change tool and the actions it queues,
drafts (headers, `RE:` handling, quoting), errors for unknown ids and a missing database, and a
second writer hammering the database while calls are made.

`tests/dav.rs` adds a Nextcloud account, calendars, contacts, events and tasks to that database
(the account and collections directly, the rest through `dav::ops`) and covers every Nextcloud
tool: a repeating Europe/London event and free time around it across the October DST change,
working hours, occurrence and series edits, the refusals for meetings with attendees and for
read-only calendars, tasks linked to emails, and the message when there's no Nextcloud account.
