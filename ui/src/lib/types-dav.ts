// Mirror of crates/engine/src/dav_model.rs. Keep in step with it; don't rename fields.
// Times are Unix seconds (UTC); all-day items use midnight UTC of the date.

import type { SyncState } from "./types";

export interface DavAccountInput {
  name: string;
  serverUrl: string;
  username: string;
  acceptInvalidCerts: boolean;
}

export interface DavAccount {
  id: number;
  name: string;
  serverUrl: string;
  username: string;
  acceptInvalidCerts: boolean;
  carddavHome: string | null;
  caldavHome: string | null;
}

export interface LoginFlow {
  loginUrl: string;
  pollToken: string;
  pollEndpoint: string;
  /** Polls accept a self-signed certificate (the dialog's tick box). Added in d1029. */
  acceptInvalidCerts?: boolean;
}

export interface LoginFlowResult {
  serverUrl: string;
  username: string;
  appPassword: string;
}

export type CollectionKind = "addressBook" | "calendar";

export interface Collection {
  id: number;
  davAccountId: number;
  kind: CollectionKind;
  url: string;
  name: string;
  color: string | null;
  readOnly: boolean;
  supportsEvents: boolean;
  supportsTasks: boolean;
  visible: boolean;
  /** Whether the list's tasks show in the To-Do List and To-Do Bar, apart from whether its
   *  events show in the Calendar. Optional until the engine sends it; see davState.tasksShown. */
  tasksVisible?: boolean;
  count: number;
}

export interface LabeledValue {
  label: string;
  value: string;
}

export interface PostalAddress {
  label: string;
  street: string;
  locality: string;
  region: string;
  postcode: string;
  country: string;
}

export interface ContactSummary {
  id: number;
  collectionId: number;
  displayName: string;
  email: string | null;
  organization: string | null;
  sortKey: string;
  hasPhoto: boolean;
  /** Added in B1: job title, first phone and groups, for the card and list views and the
   *  group filter without fetching every contact. */
  title: string | null;
  phone: string | null;
  groups: string[];
}

export interface Contact {
  id: number | null;
  collectionId: number;
  uid: string;
  displayName: string;
  prefix: string;
  givenName: string;
  middleName: string;
  familyName: string;
  suffix: string;
  nickname: string;
  organization: string;
  title: string;
  emails: LabeledValue[];
  phones: LabeledValue[];
  addresses: PostalAddress[];
  urls: LabeledValue[];
  /** "YYYY-MM-DD" or "--MM-DD". */
  birthday: string | null;
  notes: string;
  groups: string[];
  /** data: URL; "" removes the photo; null leaves it unchanged. */
  photo: string | null;
}

export type AttendeeStatus = "needsAction" | "accepted" | "declined" | "tentative" | "delegated";

export interface Attendee {
  name: string | null;
  email: string;
  status: AttendeeStatus;
  role: string;
}

export interface EventOccurrence {
  eventId: number;
  collectionId: number;
  recurrenceId: number | null;
  title: string;
  location: string;
  start: number;
  end: number;
  allDay: boolean;
  isRecurring: boolean;
  hasAttendees: boolean;
  myStatus: AttendeeStatus | null;
  showAs: string;
  color: string | null;
}

export type RepeatFreq = "daily" | "weekly" | "monthly" | "yearly";

export interface Repeat {
  freq: RepeatFreq;
  interval: number;
  byDay: string[];
  until: number | null;
  count: number | null;
  rawRule: string | null;
  /** Added in d1031: a series made only of set dates (RDATE, no rule): every occurrence's
   *  start. Shown read-only as "Custom dates"; freq and the rest mean nothing then. */
  customDates?: number[];
}

export interface CalEvent {
  id: number | null;
  collectionId: number;
  uid: string;
  recurrenceId: number | null;
  title: string;
  location: string;
  description: string;
  start: number;
  end: number;
  allDay: boolean;
  timezone: string | null;
  repeat: Repeat | null;
  reminders: number[];
  /** Added in d1031: reminders at a set time and e-mail ones (sent by the server, shown and
   *  kept). null/absent leaves the stored ones untouched. */
  extraReminders?: Reminder[] | null;
  showAs: string;
  /** Read-only in milestone 2. */
  attendees: Attendee[];
  organizer: Attendee | null;
}

/** A reminder other than "a notification some minutes before the start". Added in d1031. */
export interface Reminder {
  /** "display" or "email" (e-mail reminders can't be added here). */
  kind: string;
  minutesBefore: number | null;
  /** Unix seconds. */
  at: number | null;
}

/** "thisAndFollowing" (d1031) splits the series at the occurrence. */
export type EditScope = "thisOccurrence" | "series" | "thisAndFollowing";

export interface Task {
  id: number | null;
  collectionId: number;
  uid: string;
  title: string;
  description: string;
  start: number | null;
  due: number | null;
  allDay: boolean;
  completed: boolean;
  completedAt: number | null;
  /** 0 none, 1-4 high, 5 medium, 6-9 low. */
  priority: number;
  percent: number;
  parentUid: string | null;
  tags: string[];
  linkedMessageId: string | null;
  isRecurring: boolean;
}

export interface TaskQuery {
  collectionId: number | null;
  includeCompleted: boolean;
  dueBefore: number | null;
  search: string | null;
}

export interface Invitation {
  method: string;
  event: CalEvent;
  existingEventId: number | null;
  myStatus: AttendeeStatus | null;
  /** False when there's no one to answer (a published event, or no organiser). Optional
   *  until the engine sends it: absent means true unless the method is PUBLISH. */
  canReply?: boolean;
}

export type DavEvent =
  | { type: "collectionsChanged"; davAccountId: number; collectionIds: number[] }
  | { type: "collectionListChanged"; davAccountId: number }
  | { type: "syncStatus"; davAccountId: number; status: SyncState }
  | { type: "changeFailed"; davAccountId: number; message: string }
  | { type: "reminder"; title: string; at: number; eventId: number | null; taskId: number | null };

// ---- Meetings the user organises (send_meeting, cancel_meeting, get/track_meeting_reply) ----

/** Who hears about a change to a meeting the user organises ("Send update to attendees?"):
 *  everyone, only attendees added or taken off, or nobody. OtherLook mails them itself. */
export type MeetingNotify = "all" | "addedOrRemoved" | "none";

export interface MeetingSent {
  eventId: number;
  /** Addresses sent the invitation or update. */
  invited: string[];
  /** Addresses sent a cancellation (taken off the list). */
  cancelled: string[];
  /** The meeting was saved but some of its mail couldn't be sent (or may not have gone):
   *  what to tell the user. Sending it again with nothing else changed sends only what
   *  didn't go. */
  error?: string | null;
  /** Addresses whose message may or may not have gone; never sent again by itself. */
  unconfirmed?: string[];
}

/** An attendee's response (METHOD:REPLY) in an email, for the organiser's tracking bar. */
export interface MeetingReply {
  /** The meeting in the calendar it answers, if there is one. */
  eventId: number | null;
  /** The occurrence answered; null for the whole meeting. */
  recurrenceId: number | null;
  title: string;
  /** Who answered, their answer in `status`. */
  attendee: Attendee;
  comment: string | null;
  /** The meeting's tracking already shows this answer. */
  tracked: boolean;
  /** Why the tracking can't take it (e.g. not sent from that attendee's address). */
  problem: string | null;
}
