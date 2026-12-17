// Typed wrappers for the Nextcloud (CardDAV / CalDAV) commands. Same rules as api.ts:
// snake_case command names, camelCase arguments; outside Tauri calls go to the mock.

import type { MessageSummary, RemoveScope } from "./types";
import type {
  CalEvent, Collection, Contact, ContactSummary, DavAccount, DavAccountInput, DavEvent, EditScope,
  EventOccurrence, Invitation, LoginFlow, LoginFlowResult, Task, TaskQuery,
} from "./types-dav";
import type { MeetingNotify, MeetingReply, MeetingSent } from "./types-dav";

const inTauri = typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;

async function call<T>(cmd: string, args: Record<string, unknown> = {}): Promise<T> {
  if (inTauri) {
    const { invoke } = await import("@tauri-apps/api/core");
    return invoke<T>(cmd, args);
  }
  const { mockDavInvoke } = await import("./mock-dav");
  return mockDavInvoke<T>(cmd, args);
}

// Accounts
export const listDavAccounts = () => call<DavAccount[]>("list_dav_accounts");
/** Starts Nextcloud Login Flow v2 and opens the sign-in page in the browser. With
 *  acceptInvalidCerts (d1029) the start and the polls accept a self-signed certificate. */
export const startLoginFlow = (serverUrl: string, acceptInvalidCerts = false) =>
  call<LoginFlow>("start_login_flow", { serverUrl, acceptInvalidCerts });
/** null until the user has finished signing in. */
export const pollLoginFlow = (flow: LoginFlow) => call<LoginFlowResult | null>("poll_login_flow", { flow });
export const testDavAccount = (input: DavAccountInput, password: string) =>
  call<void>("test_dav_account", { input, password });
export const addDavAccount = (input: DavAccountInput, password: string) =>
  call<DavAccount>("add_dav_account", { input, password });
/** `scope`: see api.removeAccount. */
export const removeDavAccount = (id: number, scope?: RemoveScope) => call<void>("remove_dav_account", { id, scope });
export const syncDavNow = (davAccountId: number | null) => call<void>("sync_dav_now", { davAccountId });

// Collections
export const listCollections = () => call<Collection[]>("list_collections");
export const setCollectionVisible = (id: number, visible: boolean) =>
  call<void>("set_collection_visible", { id, visible });
/** Shows or hides a list's tasks in the To-Do List and To-Do Bar, apart from its events. */
export const setCollectionTasksVisible = (id: number, visible: boolean) =>
  call<void>("set_collection_tasks_visible", { id, visible });

// Contacts
export const listContacts = (collectionId: number | null, search: string | null) =>
  call<ContactSummary[]>("list_contacts", { collectionId, search });
export const getContact = (id: number) => call<Contact>("get_contact", { id });
/** Returns the contact id. */
export const saveContact = (contact: Contact) => call<number>("save_contact", { contact });
export const deleteContact = (id: number) => call<void>("delete_contact", { id });
export const contactGroups = () => call<string[]>("contact_groups");
// Contact groups (vCard CATEGORIES), added in d1032. Each changes only CATEGORIES on the
// cards involved, in every writable address book, and returns how many cards changed.
export const renameContactGroup = (oldName: string, newName: string) =>
  call<number>("rename_contact_group", { oldName, newName });
export const deleteContactGroup = (name: string) => call<number>("delete_contact_group", { name });
export const addToContactGroup = (ids: number[], name: string) => call<number>("add_to_group", { ids, name });
export const removeFromContactGroup = (ids: number[], name: string) =>
  call<number>("remove_from_group", { ids, name });
/** Added in B1: the contact's photo as a data: URL (null if none), fetched lazily for the
 *  rows on screen so list_contacts stays small. */
export const contactPhoto = (id: number) => call<string | null>("contact_photo", { id });
export const contactsForEmail = (email: string) => call<ContactSummary[]>("contacts_for_email", { email });
/** Most recent mail from or to this address, newest first. */
export const recentMailWith = (email: string, limit: number) =>
  call<MessageSummary[]>("recent_mail_with", { email, limit });

// Calendar
export const listEvents = (from: number, to: number) => call<EventOccurrence[]>("list_events", { from, to });
export const getEvent = (id: number, recurrenceId: number | null) =>
  call<CalEvent>("get_event", { id, recurrenceId });
/** Returns the event id. */
/** `dropChangedOccurrences`: the user agreed that a "this and following" change may lose
 *  changed occurrences it leaves out (refused otherwise: "Changes to some occurrences will
 *  be lost."). */
export const saveEvent = (event: CalEvent, scope: EditScope, dropChangedOccurrences = false) =>
  call<number>("save_event", { event, scope, dropChangedOccurrences });
export const deleteEvent = (id: number, recurrenceId: number | null, scope: EditScope) =>
  call<void>("delete_event", { id, recurrenceId, scope });

// Tasks
export const listTasks = (query: TaskQuery) => call<Task[]>("list_tasks", { query });
/** Returns the task id. */
export const saveTask = (task: Task) => call<number>("save_task", { task });
export const setTaskCompleted = (id: number, completed: boolean) =>
  call<void>("set_task_completed", { id, completed });
export const deleteTask = (id: number) => call<void>("delete_task", { id });
/** "Flag for follow up": makes a task linked to the email. Returns the task id. */
export const taskFromMessage = (messageId: number, collectionId: number | null, due: number | null) =>
  call<number>("task_from_message", { messageId, collectionId, due });
/** Added in B1: the stored message with this Message-ID header (a task's linkedMessageId),
 *  or null if it isn't on this computer. */
export const messageByMessageId = (messageId: string) =>
  call<MessageSummary | null>("message_by_message_id", { messageId });

// Invitations
export const getInvitation = (messageId: number) => call<Invitation | null>("get_invitation", { messageId });
export const respondInvitation = (
  messageId: number,
  response: "accepted" | "tentative" | "declined",
  collectionId: number | null,
  sendReply: boolean,
) => call<void>("respond_invitation", { messageId, response, collectionId, sendReply });

// Meetings the user organises: saved to the calendar, then mailed to the attendees by
// OtherLook (never by Nextcloud).
/** Saves a meeting and sends the invitation / update / cancellations `notify` asks for,
 *  from `accountId` for a new meeting (an existing one goes from its organiser's account). */
export const sendMeeting = (event: CalEvent, accountId: number, scope: EditScope, notify: MeetingNotify) =>
  call<MeetingSent>("send_meeting", { event, accountId, scope, notify });
/** Cancels a meeting the user organises (or one occurrence): with `notify`, the attendees are
 *  mailed a cancellation first, then it's removed from the calendar. */
export const cancelMeeting = (id: number, recurrenceId: number | null, scope: EditScope, notify: boolean) =>
  call<void>("cancel_meeting", { id, recurrenceId, scope, notify });
/** An attendee's response in an email (null if the email has none). */
export const getMeetingReply = (messageId: number) => call<MeetingReply | null>("get_meeting_reply", { messageId });
/** "Update tracking": records the response in the meeting. */
export const trackMeetingReply = (messageId: number) => call<MeetingReply>("track_meeting_reply", { messageId });

// Events
export async function onDavEvent(handler: (e: DavEvent) => void): Promise<() => void> {
  if (inTauri) {
    const { listen } = await import("@tauri-apps/api/event");
    return listen<DavEvent>("dav-event", (ev) => handler(ev.payload));
  }
  const { mockDavListen } = await import("./mock-dav");
  return mockDavListen(handler);
}
