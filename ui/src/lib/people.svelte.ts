// People section state: the contact list, the selection, the view and the contact window.
// The Ribbon, the section and the shortcuts all act through `people`.

import * as api from "./api";
import * as dav from "./api-dav";
import { app } from "./stores.svelte";
import { davState } from "./dav.svelte";
import { sectionNew } from "./shortcuts";
import type { MessageSummary } from "./types";
import type { Contact, ContactSummary } from "./types-dav";
import { errText } from "./format";

export type PeopleView = "people" | "list" | "card";

/** Drag-and-drop type for contacts dragged onto a group (their ids as JSON). */
export const CONTACTS_MIME = "application/x-otherlook-contacts";

const sameGroup = (a: string, b: string) => a.trim().toLowerCase() === b.trim().toLowerCase();

export function blankContact(collectionId: number): Contact {
  return {
    id: null, collectionId, uid: "", displayName: "", prefix: "", givenName: "", middleName: "", familyName: "", suffix: "",
    nickname: "", organization: "", title: "", emails: [], phones: [], addresses: [], urls: [], birthday: null, notes: "",
    groups: [], photo: null,
  };
}

/** The A–Z bucket for a contact: its sort key's first letter, or "#". */
export function letterOf(c: ContactSummary) {
  const ch = (c.sortKey || c.displayName).normalize("NFD")[0]?.toUpperCase() ?? "#";
  return ch >= "A" && ch <= "Z" ? ch : "#";
}

class PeopleState {
  all = $state.raw<ContactSummary[]>([]);
  /** Ids matching the search box, or null when there's no search. */
  matches = $state.raw<Set<number> | null>(null);
  query = $state("");
  group = $state<string | null>(null);
  selectedId = $state<number | null>(null);
  loading = $state(false);
  /** Photo data URLs by contact id (null: has none). Filled lazily for rows on screen. */
  photos = $state.raw<Map<number, string | null>>(new Map());
  editor = $state<{ contact: Contact } | null>(null);
  /** Bumped to make the open card reload the full contact. */
  cardRev = $state(0);
  /** The New Contact Group / Rename Group window. */
  groupDialog = $state<{ mode: "new" } | { mode: "rename"; name: string } | null>(null);
  /** The group a drag is over in the left pane. */
  dropGroup = $state<string | null>(null);

  view = $derived<PeopleView>(
    app.settings["people.view"] === "list" ? "list" : app.settings["people.view"] === "card" ? "card" : "people",
  );

  /** Address books whose tick box is on. */
  private shownBooks = $derived(new Set(davState.addressBooks.filter((b) => b.visible).map((b) => b.id)));

  shown = $derived(
    this.all.filter(
      (c) =>
        this.shownBooks.has(c.collectionId) &&
        (!this.group || (c.groups ?? []).includes(this.group)) &&
        (!this.matches || this.matches.has(c.id)),
    ),
  );

  groups = $derived.by(() => {
    const counts = new Map<string, number>();
    for (const c of this.all) {
      if (!this.shownBooks.has(c.collectionId)) continue;
      for (const g of c.groups ?? []) counts.set(g, (counts.get(g) ?? 0) + 1);
    }
    return [...counts].sort((a, b) => a[0].localeCompare(b[0]));
  });

  current = $derived(this.shown.find((c) => c.id === this.selectedId) ?? null);

  writableBooks = $derived(davState.addressBooks.filter((b) => !b.readOnly));

  private loadGen = 0;
  private searchTimer: ReturnType<typeof setTimeout> | null = null;

  setView(v: PeopleView) {
    app.setSetting("people.view", v);
  }

  async load() {
    const gen = ++this.loadGen;
    this.loading = true;
    try {
      const list = await dav.listContacts(null, null);
      if (gen !== this.loadGen) return;
      this.all = list;
      // Photos may have changed; keep the ones still flagged, refetch lazily.
      const keep = new Map<number, string | null>();
      const byId = new Map(list.map((c) => [c.id, c]));
      for (const [id, p] of this.photos) if (byId.get(id)?.hasPhoto && p) keep.set(id, p);
      this.photos = keep;
      if (this.query.trim()) void this.runSearch();
      if (this.selectedId == null || !this.shown.some((c) => c.id === this.selectedId)) this.selectedId = this.shown[0]?.id ?? null;
    } catch (e) {
      if (gen === this.loadGen) app.notify(`Couldn't load your contacts: ${errText(e)}`);
    } finally {
      if (gen === this.loadGen) this.loading = false;
    }
  }

  setQuery(q: string) {
    this.query = q;
    if (this.searchTimer) clearTimeout(this.searchTimer);
    if (!q.trim()) {
      this.matches = null;
      return;
    }
    this.searchTimer = setTimeout(() => void this.runSearch(), 120);
  }

  private searchGen = 0;
  private async runSearch() {
    const q = this.query.trim();
    const gen = ++this.searchGen;
    try {
      const res = await dav.listContacts(null, q);
      if (gen !== this.searchGen || this.query.trim() !== q) return;
      this.matches = new Set(res.map((c) => c.id));
      if (!this.shown.some((c) => c.id === this.selectedId)) this.selectedId = this.shown[0]?.id ?? null;
    } catch (e) {
      app.notify(`Search failed: ${errText(e)}`);
    }
  }

  private pendingPhotos = new Set<number>();
  private photoBatch: [number, string | null][] = [];
  private photoFlush: ReturnType<typeof setTimeout> | null = null;

  /** Fetches a contact's photo once; rows call this as they come on screen. */
  requestPhoto(id: number) {
    if (this.photos.has(id) || this.pendingPhotos.has(id)) return;
    this.pendingPhotos.add(id);
    dav
      .contactPhoto(id)
      .catch(() => null)
      .then((p) => {
        this.pendingPhotos.delete(id);
        this.photoBatch.push([id, p]);
        // One map update per burst of rows, not one per photo.
        this.photoFlush ??= setTimeout(() => {
          const m = new Map(this.photos);
          for (const [k, v] of this.photoBatch) m.set(k, v);
          this.photoBatch = [];
          this.photoFlush = null;
          this.photos = m;
        }, 16);
      });
  }

  isReadOnly(collectionId: number) {
    return davState.byId.get(collectionId)?.readOnly ?? false;
  }

  bookName(collectionId: number) {
    return davState.byId.get(collectionId)?.name ?? "Contacts";
  }

  newContact(prefill: Partial<Contact> = {}) {
    if (!davState.accounts.length) {
      app.section = "people";
      app.dialog = { kind: "nextcloud" };
      return;
    }
    const book = this.writableBooks.find((b) => b.visible) ?? this.writableBooks[0];
    if (!book) {
      app.notify("All your address books are read-only, so there's nowhere to add a contact.", "info");
      return;
    }
    app.section = "people";
    this.editor = { contact: { ...blankContact(book.id), groups: this.group ? [this.group] : [], ...prefill } };
  }

  async edit(id: number | null = this.selectedId) {
    if (id == null) return;
    try {
      const c = await dav.getContact(id);
      this.editor = { contact: c };
    } catch (e) {
      app.notify(`Couldn't open the contact: ${errText(e)}`);
    }
  }

  /** Saves the contact window. Returns the id, or throws the engine's sentence. */
  async save(c: Contact): Promise<number> {
    const id = await dav.saveContact(c);
    this.selectedId = id;
    this.photos = new Map([...this.photos].filter(([k]) => k !== id));
    await this.load();
    this.cardRev++;
    davState.touched();
    return id;
  }

  confirmDelete(id: number | null = this.selectedId) {
    const c = this.all.find((x) => x.id === id);
    if (!c) return;
    if (this.isReadOnly(c.collectionId)) {
      app.notify(`${this.bookName(c.collectionId)} is read-only, so ${c.displayName} can't be deleted here.`, "info");
      return;
    }
    app.dialog = {
      kind: "confirm",
      title: "Delete Contact",
      message: `Delete ${c.displayName}? It's removed from ${this.bookName(c.collectionId)} on your Nextcloud too.`,
      confirmLabel: "Delete",
      danger: true,
      onConfirm: () => this.remove(c.id),
    };
  }

  async remove(id: number) {
    const i = this.shown.findIndex((c) => c.id === id);
    const next = this.shown[i + 1] ?? this.shown[i - 1] ?? null;
    const before = this.all;
    this.all = this.all.filter((c) => c.id !== id);
    if (this.selectedId === id) this.selectedId = next?.id ?? null;
    if (this.editor?.contact.id === id) this.editor = null;
    try {
      await dav.deleteContact(id);
      davState.touched();
    } catch (e) {
      this.all = before;
      app.notify(`Couldn't delete the contact: ${errText(e)}`);
    }
  }

  email(to: { name: string | null; email: string }[]) {
    void api
      .openComposer({ kind: "new", accountId: app.currentAccountId, to })
      .catch((e) => app.notify(`Couldn't open a new message: ${errText(e)}`));
  }

  emailSelected() {
    const c = this.current;
    if (c?.email) this.email([{ name: c.displayName, email: c.email }]);
    else if (c) app.notify(`${c.displayName} has no email address.`, "info");
    else app.newMail();
  }

  /** Shows a contact's card in People (a sender's name clicked in Mail). */
  show(id: number) {
    app.section = "people";
    this.group = null;
    this.setQuery("");
    this.selectedId = id;
    this.cardRev++;
    if (!this.all.some((c) => c.id === id)) void this.load();
  }

  /** The contact window for someone who emailed: their name and address filled in. */
  addFromMail(name: string | null, email: string) {
    const display = (name ?? "").trim();
    // "Smith, Ann" is family-first; otherwise the last word is the family name.
    const comma = display.indexOf(",");
    let given = "";
    let family = "";
    if (comma > 0) {
      family = display.slice(0, comma).trim();
      given = display.slice(comma + 1).trim();
    } else if (display.includes(" ")) {
      const i = display.lastIndexOf(" ");
      given = display.slice(0, i).trim();
      family = display.slice(i + 1).trim();
    } else given = display;
    this.newContact({
      displayName: display && display !== email ? display : "",
      givenName: given && given !== email ? given : "",
      familyName: family,
      emails: [{ label: "work", value: email.trim() }],
    });
  }

  /** Shows a message in Mail: its folder, selected; or in its own window if it isn't loaded. */
  async openMessage(m: MessageSummary) {
    app.section = "mail";
    try {
      if (app.folderSel !== m.folderId) await app.openFolder(m.folderId);
      if (app.shown.some((x) => x.id === m.id)) {
        app.selectOnly(m.id);
        app.scrollTick++;
      } else app.showMessage(m.id);
    } catch (e) {
      app.notify(`Couldn't open the message: ${errText(e)}`);
    }
  }

  // ---- Contact groups (vCard CATEGORIES, d1032) ------------------------------------------

  /** Contacts in a group, in the address books shown. */
  members(name: string): ContactSummary[] {
    return this.all.filter((c) => this.shownBooks.has(c.collectionId) && (c.groups ?? []).some((g) => sameGroup(g, name)));
  }

  /** The group as it's spelled in the list, if it exists. */
  existingGroup(name: string): string | null {
    return this.groups.find(([g]) => sameGroup(g, name))?.[0] ?? null;
  }

  newGroup() {
    if (!davState.accounts.length) {
      app.section = "people";
      app.dialog = { kind: "nextcloud" };
      return;
    }
    if (!this.writableBooks.length) {
      app.notify("All your address books are read-only, so there's nowhere to make a group.", "info");
      return;
    }
    app.section = "people";
    this.groupDialog = { mode: "new" };
  }

  private async afterGroupChange(select: string | null | undefined) {
    await this.load();
    if (select !== undefined) this.group = select;
    this.cardRev++;
    davState.touched();
  }

  /** Adds contacts to a group (making it if it's new). Returns how many were added. */
  async addToGroup(ids: number[], name: string, select = false): Promise<number> {
    const n = await dav.addToContactGroup(ids, name);
    await this.afterGroupChange(select ? (this.existingGroup(name) ?? name.trim()) : undefined);
    return n;
  }

  /** A drop of contacts on a group in the left pane. */
  async dropOnGroup(ids: number[], name: string) {
    this.dropGroup = null;
    const already = ids.filter((id) => this.all.find((c) => c.id === id)?.groups?.some((g) => sameGroup(g, name))).length;
    try {
      const n = await this.addToGroup(ids, name);
      const who = (k: number) => `${k} contact${k === 1 ? "" : "s"}`;
      const skipped = ids.length - n - already;
      let text = n ? `Added ${who(n)} to ${name}.` : already ? `Already in ${name}.` : `No one was added to ${name}.`;
      if (skipped > 0) text += ` ${who(skipped)} in read-only address books ${skipped === 1 ? "wasn't" : "weren't"} changed.`;
      app.notify(text, "info");
    } catch (e) {
      app.notify(`Couldn't add to ${name}: ${errText(e)}`);
    }
  }

  async renameGroup(oldName: string, newName: string): Promise<void> {
    const to = newName.trim();
    if (!to) throw "Enter a name for the group.";
    if (to === oldName) return;
    await dav.renameContactGroup(oldName, to);
    await this.afterGroupChange(this.group && sameGroup(this.group, oldName) ? (this.existingGroup(to) ?? to) : undefined);
  }

  confirmDeleteGroup(name: string) {
    const n = this.members(name).length;
    app.dialog = {
      kind: "confirm",
      title: "Delete Group",
      message: `Delete the group ${name}? ${n === 1 ? "Its contact stays" : `Its ${n} contacts stay`} in your address book; only the group goes, on your Nextcloud too.`,
      confirmLabel: "Delete Group",
      danger: true,
      onConfirm: async () => {
        try {
          await dav.deleteContactGroup(name);
          await this.afterGroupChange(this.group && sameGroup(this.group, name) ? null : undefined);
        } catch (e) {
          app.notify(`Couldn't delete the group: ${errText(e)}`);
        }
      },
    };
  }

  async removeFromGroup(ids: number[], name: string) {
    try {
      await dav.removeFromContactGroup(ids, name);
      await this.afterGroupChange(undefined);
    } catch (e) {
      app.notify(`Couldn't take them out of ${name}: ${errText(e)}`);
    }
  }

  /** A new message to everyone in the group: their first email in To, or in Bcc (with the
   *  user's own address in To) so members don't see each other's. */
  emailGroup(name: string, bcc = app.settings["people.groupEmailBcc"] === "true") {
    const all = this.members(name);
    const seen = new Set<string>();
    const to = all
      .filter((c) => c.email && !seen.has(c.email.toLowerCase()) && seen.add(c.email.toLowerCase()))
      .map((c) => ({ name: c.displayName, email: c.email! }));
    const missing = all.length - all.filter((c) => c.email).length;
    if (!to.length) return app.notify(`No one in ${name} has an email address.`, "info");
    const own = app.accountById.get(app.currentAccountId ?? -1);
    const context = bcc
      ? { kind: "newWithBcc" as const, accountId: app.currentAccountId, to: own ? [{ name: own.name, email: own.email }] : [], bcc: to }
      : { kind: "new" as const, accountId: app.currentAccountId, to };
    void api.openComposer(context).catch((e) => app.notify(`Couldn't open a new message: ${errText(e)}`));
    if (missing) app.notify(`${missing} ${missing === 1 ? "member has" : "members have"} no email address, so ${missing === 1 ? "isn't" : "aren't"} included.`, "info");
  }

  setGroupEmailBcc(on: boolean) {
    app.setSetting("people.groupEmailBcc", on ? "true" : "false");
  }

  /** Starts dragging a contact (onto a group in the left pane). */
  dragStart(e: DragEvent, c: ContactSummary) {
    if (!e.dataTransfer) return;
    this.selectedId = c.id;
    e.dataTransfer.setData(CONTACTS_MIME, JSON.stringify([c.id]));
    e.dataTransfer.setData("text/plain", c.email ? `${c.displayName} <${c.email}>` : c.displayName);
    e.dataTransfer.effectAllowed = "copy";
  }

  /** Arrow keys in the list. */
  step(delta: number) {
    const list = this.shown;
    if (!list.length) return;
    const i = list.findIndex((c) => c.id === this.selectedId);
    const j = Math.max(0, Math.min(list.length - 1, (i < 0 ? 0 : i) + delta));
    this.selectedId = list[j].id;
  }
}

export const people = new PeopleState();
sectionNew.people = () => people.newContact();

/** Display names for vCard TYPE labels, Outlook's words. Unknown labels show as typed. */
export const EMAIL_LABELS: [string, string][] = [["work", "Work"], ["home", "Home"], ["other", "Other"]];
export const PHONE_LABELS: [string, string][] = [
  ["cell", "Mobile"], ["work", "Business"], ["home", "Home"], ["fax", "Business Fax"], ["other", "Other"],
];
export const ADDRESS_LABELS: [string, string][] = [["work", "Business"], ["home", "Home"], ["other", "Other"]];
export const URL_LABELS: [string, string][] = [["work", "Website"], ["home", "Personal site"], ["other", "Other site"]];

export function labelText(options: [string, string][], label: string) {
  const l = label.toLowerCase();
  const hit = options.find(([v]) => v === l || (v === "cell" && l === "mobile"));
  if (hit) return hit[1];
  return label ? label[0].toUpperCase() + label.slice(1) : "Other";
}

const MONTHS = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];

/** "14 March 1994 (in 3 days)" from "1994-03-14" or "--03-14". */
export function birthdayText(b: string, now = new Date()): string {
  const m = /^(?:(\d{4})|--)-?(\d{2})-(\d{2})$/.exec(b);
  if (!m) return b;
  const year = m[1] ? Number(m[1]) : null;
  const month = Number(m[2]) - 1;
  const day = Number(m[3]);
  let text = `${day} ${MONTHS[month] ?? ""}${year ? ` ${year}` : ""}`;
  const today = new Date(now.getFullYear(), now.getMonth(), now.getDate());
  let next = new Date(now.getFullYear(), month, day);
  if (next < today) next = new Date(now.getFullYear() + 1, month, day);
  const days = Math.round((next.getTime() - today.getTime()) / 86400_000);
  if (days === 0) text += " (today)";
  else if (days === 1) text += " (tomorrow)";
  else if (days <= 30) text += ` (in ${days} days)`;
  return text;
}
