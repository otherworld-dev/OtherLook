// Mock for the Nextcloud accounts, collections and people commands; see mock-dav.ts.
//
// Mock-only query params:
//   ?nodav=1       start with no Nextcloud account (empty states, the add dialog)
//   ?loginhang=1   Login Flow v2 never completes (screenshots of the waiting state)
//   ?contacts=N    pad the address book to N contacts (virtualisation checks)
//
// Other mock parts use mockCollections() / mockDavAccounts() for the shared state,
// registerCollectionCounter() to report their item counts, and emitCollectionsChanged()
// after a mutation.

import { NULL, emitDav, registerDavMock } from "./mock-dav";
import type { MessageSummary } from "./types";
import type {
  Collection, Contact, ContactSummary, DavAccount, DavAccountInput, LoginFlow, LoginFlowResult,
} from "./types-dav";

const params = typeof location !== "undefined" ? new URLSearchParams(location.search) : new URLSearchParams();
const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));

function mulberry32(seed: number) {
  let a = seed;
  return () => {
    a |= 0;
    a = (a + 0x6d2b79f5) | 0;
    let t = Math.imul(a ^ (a >>> 15), 1 | a);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

// ---------------------------------------------------------------------------------------
// Accounts and collections

const accounts: DavAccount[] = [];
const collections: Collection[] = [];
let nextAccountId = 1;
let nextCollectionId = 100;

/** Standard collections for the demo account. Ids are stable so a removed and re-added
 *  account gets its sample data back. */
function standardCollections(acc: DavAccount): Collection[] {
  const base = `${acc.serverUrl}/remote.php/dav`;
  const u = acc.username;
  const c = (
    id: number,
    kind: Collection["kind"],
    slug: string,
    name: string,
    color: string | null,
    o: Partial<Collection> = {},
  ): Collection => ({
    id,
    davAccountId: acc.id,
    kind,
    url: kind === "addressBook" ? `${base}/addressbooks/users/${u}/${slug}/` : `${base}/calendars/${u}/${slug}/`,
    name,
    color,
    readOnly: false,
    supportsEvents: false,
    supportsTasks: false,
    visible: true,
    tasksVisible: true,
    count: 0,
    ...o,
  });
  return [
    c(1, "addressBook", "contacts", "Contacts", null),
    c(2, "addressBook", "z-app-generated--contactsinteraction--recent", "Recently contacted", null, { readOnly: true }),
    c(3, "calendar", "personal", "Personal", "#0082c9", { supportsEvents: true, supportsTasks: true }),
    c(4, "calendar", "work", "Work", "#d1453b", { supportsEvents: true }),
    c(5, "calendar", "example-studio", "Example Studio", "#7b4fbf", { supportsEvents: true, supportsTasks: true }),
    c(6, "calendar", "contact_birthdays", "Birthdays", "#e0a000", { supportsEvents: true, readOnly: true }),
    c(7, "calendar", "study", "Study", "#2e8b57", { supportsTasks: true }),
  ];
}

function addAccountRecord(input: DavAccountInput): DavAccount {
  const acc: DavAccount = {
    id: nextAccountId++,
    name: input.name,
    serverUrl: input.serverUrl.replace(/\/+$/, ""),
    username: input.username,
    acceptInvalidCerts: input.acceptInvalidCerts,
    carddavHome: null,
    caldavHome: null,
  };
  acc.carddavHome = `${acc.serverUrl}/remote.php/dav/addressbooks/users/${acc.username}/`;
  acc.caldavHome = `${acc.serverUrl}/remote.php/dav/calendars/${acc.username}/`;
  accounts.push(acc);
  if (accounts.length === 1) {
    collections.push(...standardCollections(acc));
  } else {
    // Any further account gets an empty address book and calendar of its own.
    const base = `${acc.serverUrl}/remote.php/dav`;
    collections.push(
      {
        id: nextCollectionId++, davAccountId: acc.id, kind: "addressBook", url: `${base}/addressbooks/users/${acc.username}/contacts/`,
        name: "Contacts", color: null, readOnly: false, supportsEvents: false, supportsTasks: false, visible: true, count: 0,
      },
      {
        id: nextCollectionId++, davAccountId: acc.id, kind: "calendar", url: `${base}/calendars/${acc.username}/personal/`,
        name: "Personal", color: "#00897b", readOnly: false, supportsEvents: true, supportsTasks: true, visible: true, count: 0,
      },
    );
  }
  return acc;
}

if (!params.has("nodav")) {
  addAccountRecord({ name: "cloud.example.org", serverUrl: "https://cloud.example.org", username: "alex", acceptInvalidCerts: false });
}

/** The live collection list (shared by every mock part). Read it; change it only through
 *  the commands, which emit the events the UI listens for. */
export function mockCollections(): Collection[] {
  return collections;
}

export function mockDavAccounts(): DavAccount[] {
  return accounts;
}

export function mockCollection(id: number): Collection | undefined {
  return collections.find((c) => c.id === id);
}

const counters: ((collectionId: number) => number)[] = [];
/** Other parts report how many items they hold per collection (for Collection.count). */
export function registerCollectionCounter(fn: (collectionId: number) => number) {
  counters.push(fn);
}

/** Emits collectionsChanged for each account touched, after the call has returned. */
export function emitCollectionsChanged(collectionIds: number[]) {
  const byAccount = new Map<number, number[]>();
  for (const id of collectionIds) {
    const c = mockCollection(id);
    if (!c) continue;
    byAccount.set(c.davAccountId, [...(byAccount.get(c.davAccountId) ?? []), id]);
  }
  setTimeout(() => {
    for (const [davAccountId, ids] of byAccount) emitDav({ type: "collectionsChanged", davAccountId, collectionIds: ids });
  }, 0);
}

function emitListChanged(davAccountId: number) {
  setTimeout(() => emitDav({ type: "collectionListChanged", davAccountId }), 0);
}

/** Throws the engine's sentence when a collection is missing or read-only. */
export function writableCollection(id: number): Collection {
  const c = mockCollection(id);
  if (!c) throw "That address book or calendar no longer exists. It may have been deleted on the server.";
  if (c.readOnly) throw `"${c.name}" is read-only on the server, so it can't be changed here.`;
  return c;
}

// ---- Login Flow v2 ---------------------------------------------------------------------

const flows = new Map<string, { serverUrl: string; polls: number }>();

function checkServer(serverUrl: string): URL {
  let u: URL;
  try {
    u = new URL(serverUrl);
  } catch {
    throw "That doesn't look like a web address. Enter your Nextcloud's address, for example https://cloud.example.org.";
  }
  if (u.protocol !== "https:" && u.protocol !== "http:") throw "The server address must start with https://.";
  if (/(^|\.)(invalid|offline)\b/.test(u.hostname))
    throw `Couldn't reach ${u.hostname}. Check the address and that you're online.`;
  if (u.hostname.includes("notnextcloud"))
    throw `${u.hostname} answered, but it isn't a Nextcloud server (no login flow at /index.php/login/v2).`;
  return u;
}

// ---------------------------------------------------------------------------------------
// Contacts

interface ContactRec extends Contact {
  id: number;
}

const contacts = new Map<number, ContactRec>();
let nextContactId = 1;

const LABEL_WORK = "work";
const LABEL_HOME = "home";
const LABEL_CELL = "cell";

// Sample data only: every contact is an obviously fictional person (see CLAUDE.md).
const GIVEN = [
  "Alex", "Sam", "Jordan", "Casey", "Taylor", "Riley", "Quinn", "Jamie", "Robin", "Avery", "Blake", "Charlie",
  "Dana", "Emery", "Finley", "Gray", "Harper", "Indy", "Jesse", "Kai", "Logan", "Max", "Noor", "Oakley", "Parker",
  "Rowan", "Sage", "Skyler", "Tatum", "Uma", "Val", "Wren", "Yael", "Ash", "Bay", "Cody", "Drew", "Eden",
  "Frankie", "Hayden", "Jules", "Kit", "Lane", "Marlow", "Nico", "Ollie", "Peyton", "Remy", "Shay", "Toby",
];
const FAMILY = [
  "Example", "Sample", "Placeholder", "Demo", "Mockup", "Specimen", "Template", "Prototype", "Fixture", "Testcase",
  "Fictional", "Instance", "Dummy", "Stub", "Lorem", "Ipsum", "Exemplar", "Pattern", "Standin", "Replica",
  "Facsimile", "Scaffold", "Sketch", "Draft", "Mock", "Proxy", "Trial", "Testwell", "Samplewood", "Examplesby",
];

interface Org {
  name: string;
  domain: string;
  group: string | null;
  titles: string[];
  city: [string, string, string];
}
const ORGS: Org[] = [
  { name: "Sample University", domain: "sample-uni.example.org", group: "Universities", titles: ["Senior Lecturer", "Professor of Examples", "Learning Technologist", "Head of Sample Learning", "Research Fellow"], city: ["Sampletown", "Example County", "ZZ1 1EX"] },
  { name: "University of Exampleton", domain: "exampleton.example.org", group: "Universities", titles: ["Sample Dean", "Lecturer in Examples", "Example Manager", "Programme Director"], city: ["Exampleton", "Sampleshire", "ZZ11 3TU"] },
  { name: "Example College", domain: "college.example.org", group: "Universities", titles: ["Head of Digital", "Curriculum Manager", "IT Services Lead"], city: ["Demoford", "Demo Vale", "ZZ9 4ZZ"] },
  { name: "Placeholder Institute", domain: "institute.example.org", group: "Universities", titles: ["Research Associate", "Lab Manager", "Director of Studies"], city: ["Mockham", "Placeholder Downs", "ZZ9 2QX"] },
  { name: "Placeholder Hosting", domain: "hosting.example.com", group: "Suppliers", titles: ["Account Manager", "Support Engineer", "Sales Director"], city: ["Placeholder Bay", "Example County", "ZZ99 1XX"] },
  { name: "Sample Accountants Ltd", domain: "accountants.example.com", group: "Suppliers", titles: ["Partner", "Bookkeeper", "Tax Adviser"], city: ["Sampletown", "Example County", "ZZ99 2AB"] },
  { name: "Example Print Co", domain: "print.example.com", group: "Suppliers", titles: ["Studio Manager", "Print Buyer"], city: ["Specimen Cross", "Sampleshire", "ZZ99 7PQ"] },
  { name: "Specimen Legal LLP", domain: "legal.example.com", group: "Suppliers", titles: ["Solicitor", "Paralegal"], city: ["Testcastle", "Sampleshire", "ZZ99 1LG"] },
  { name: "Mockup Design Studio", domain: "design.example.com", group: "Suppliers", titles: ["Creative Director", "Designer"], city: ["Demoford", "Demo Vale", "ZZ99 8CD"] },
  { name: "Example Media", domain: "media.example.com", group: null, titles: ["Producer", "Head of Content", "Editor"], city: ["Placeholder Bay", "Example County", "ZZ98 3HM"] },
  { name: "Sample Studio", domain: "studio.example.com", group: null, titles: ["Founder", "Sound Engineer"], city: ["Fixture Green", "Placeholder Downs", "ZZ98 7TS"] },
  { name: "Demo Audio Ltd", domain: "audio.example.com", group: null, titles: ["Director", "Operations Lead"], city: ["Templeby", "Demo Vale", "ZZ9 3GA"] },
  { name: "Placeholder Games", domain: "games.example.com", group: null, titles: ["Lead Developer", "Project Manager", "QA Lead"], city: ["Mockham", "Placeholder Downs", "ZZ97 1LF"] },
  { name: "Example Consulting", domain: "consulting.example.com", group: null, titles: ["Consultant", "Managing Director"], city: ["Exampleton", "Sampleshire", "ZZ99 4OK"] },
];
const STREETS = ["Example Street", "Sample Road", "Placeholder Lane", "Mock Avenue", "Fictional Way", "Template Close", "Demo Terrace", "Specimen Row"];

const NOTES = [
  "Sample note: met at an example event.",
  "Sample note: prefers a call before email.",
  "Sample note: use the example accounts address.",
  "Sample note: introduced by Alex Example.",
  "Sample note: quick to reply on email.",
  "Sample note: placeholder text for the notes field.",
];

const SKIN = ["#f2d3bd", "#e8b896", "#d29b77", "#a86f4c", "#7d4a2f", "#f5dcc9"];
const HAIR = ["#2b1d14", "#4a3020", "#7a5230", "#b58a4c", "#d9b46a", "#1d1d1f", "#8c8c8c", "#a3462a"];
const SHIRT = ["#0f6cbd", "#8764b8", "#038387", "#ca5010", "#4f6bed", "#3a7d44", "#5c2e91", "#a4262c", "#605e5c"];
const BACKDROP = [["#dfe9f3", "#b9cde0"], ["#e7e1d8", "#cbbfae"], ["#dcebe4", "#b3d1c3"], ["#ece0ea", "#d2bccd"], ["#e4e4e4", "#c8c8c8"]];

/** A small generated portrait (SVG data URL): obviously not a real photo. */
export function mockPortrait(seed: string): string {
  let h = 0;
  for (let i = 0; i < seed.length; i++) h = (h * 31 + seed.charCodeAt(i)) | 0;
  const r = mulberry32(h);
  const p = <T>(a: T[]) => a[Math.floor(r() * a.length)];
  const [b1, b2] = p(BACKDROP);
  const skin = p(SKIN);
  const hair = p(HAIR);
  const shirt = p(SHIRT);
  const long = r() < 0.45;
  const hairPath = long
    ? `<path d="M30 46c-2-22 10-32 20-32s23 9 20 32l-3 14c-2-10-2-22-17-24-15 2-15 14-17 24z" fill="${hair}"/>`
    : `<path d="M32 40c0-15 9-22 18-22s18 7 18 22c-4-8-10-11-18-11s-14 3-18 11z" fill="${hair}"/>`;
  const svg =
    `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100">` +
    `<defs><linearGradient id="g" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="${b1}"/><stop offset="1" stop-color="${b2}"/></linearGradient></defs>` +
    `<rect width="100" height="100" fill="url(#g)"/>` +
    `<path d="M14 100c2-20 16-30 36-30s34 10 36 30z" fill="${shirt}"/>` +
    `<rect x="43" y="56" width="14" height="16" rx="6" fill="${skin}"/>` +
    `<ellipse cx="50" cy="42" rx="17" ry="20" fill="${skin}"/>` +
    hairPath +
    `</svg>`;
  return `data:image/svg+xml;base64,${btoa(svg)}`;
}

function sortKeyOf(c: Pick<Contact, "familyName" | "givenName" | "displayName" | "organization">) {
  const k = c.familyName ? `${c.familyName} ${c.givenName}` : c.displayName || c.organization;
  return k.toLowerCase();
}

function addContact(c: Omit<Contact, "id" | "uid"> & { uid?: string }): ContactRec {
  const id = nextContactId++;
  const rec: ContactRec = { ...c, id, uid: c.uid ?? `mock-contact-${id}@otherlook` } as ContactRec;
  contacts.set(id, rec);
  return rec;
}

function blank(collectionId: number): Omit<Contact, "id" | "uid"> {
  return {
    collectionId, displayName: "", prefix: "", givenName: "", middleName: "", familyName: "", suffix: "", nickname: "",
    organization: "", title: "", emails: [], phones: [], addresses: [], urls: [], birthday: null, notes: "", groups: [], photo: null,
  };
}

function seedContacts() {
  const r = mulberry32(20261102);
  const pick = <T>(a: readonly T[]): T => a[Math.floor(r() * a.length)];
  const chance = (p: number) => r() < p;
  const num = (lo: number, hi: number) => lo + Math.floor(r() * (hi - lo + 1));
  const used = new Set<string>();
  const today = new Date();

  const person = (given: string, family: string, o: Partial<Contact> = {}) =>
    addContact({ ...blank(1), givenName: given, familyName: family, displayName: `${given} ${family}`, ...o });

  // A sample family group (fictional people).
  const fam: [string, string, string, string][] = [
    ["Pat", "Example", "Sample parent", "--03-14"],
    ["Lee", "Example", "", "--09-02"],
    ["Jo", "Example", "", "1994-11-09"],
    ["Kim", "Example", "", "1991-06-21"],
    ["Nan", "Sample", "", "--12-24"],
  ];
  for (const [g, f, nick, bday] of fam) {
    used.add(`${g} ${f}`);
    person(g, f, {
      nickname: nick,
      emails: [{ label: LABEL_HOME, value: `${g.toLowerCase()}.${f.toLowerCase()}@example.net` }],
      phones: [{ label: LABEL_CELL, value: `07700 900${String(num(100, 999))}` }],
      addresses: [{ label: LABEL_HOME, street: `${num(2, 88)} ${pick(STREETS)}`, locality: "Llanexample", region: "Example County", postcode: "ZZ99 9FM", country: "United Kingdom" }],
      birthday: bday,
      groups: ["Family"],
      photo: chance(0.6) ? mockPortrait(`${g}${f}`) : null,
    });
  }

  // A birthday in the next few days, so the Birthdays calendar and the card show one.
  const soon = new Date(today.getFullYear(), today.getMonth(), today.getDate() + 3);
  const soonKey = `${soon.getFullYear() - 34}-${String(soon.getMonth() + 1).padStart(2, "0")}-${String(soon.getDate()).padStart(2, "0")}`;

  // The owner's own business.
  person("Support", "Example Studio", {
    displayName: "Example Studio Support", givenName: "", familyName: "", organization: "Example Studio",
    emails: [{ label: LABEL_WORK, value: "support@example.com" }],
    urls: [{ label: LABEL_WORK, value: "https://example.com" }],
    notes: "Shared inbox. Anything for customers goes here.",
  });
  person("Sample", "Support", {
    displayName: "Sample Support", givenName: "", familyName: "", organization: "Sample Support",
    emails: [{ label: LABEL_WORK, value: "help@sample.example.org" }],
    urls: [{ label: LABEL_WORK, value: "https://sample.example.org" }],
  });

  // One contact with everything filled in, for screenshots and the contact window.
  used.add("Alex Showcase");
  person("Alex", "Showcase", {
    organization: "Sample University",
    title: "Senior Lecturer in Examples",
    emails: [
      { label: LABEL_WORK, value: "a.showcase@sample-uni.example.org" },
      { label: LABEL_HOME, value: "alex.showcase@example.net" },
    ],
    phones: [
      { label: LABEL_WORK, value: "01632 960418" },
      { label: LABEL_CELL, value: "07700 900274" },
    ],
    addresses: [{ label: LABEL_WORK, street: "School of Examples\n14 Example Street", locality: "Sampletown", region: "Example County", postcode: "ZZ1 1EX", country: "United Kingdom" }],
    urls: [{ label: LABEL_WORK, value: "https://sample-uni.example.org/examples" }],
    birthday: soonKey,
    notes: "Sample contact with every field filled in, for the demo. All of it is placeholder data.",
    groups: ["Universities"],
    photo: mockPortrait("Alex Showcase-2"),
  });

  let n = 0;
  while (contacts.size < 150) {
    const given = pick(GIVEN);
    const family = pick(FAMILY);
    const full = `${given} ${family}`;
    if (used.has(full)) continue;
    used.add(full);
    n++;
    const ascii = (s: string) => s.normalize("NFD").replace(/[̀-ͯ]/g, "").toLowerCase();
    const work = chance(0.78);
    const org = work ? pick(ORGS) : null;
    const emails = [] as Contact["emails"];
    const phones = [] as Contact["phones"];
    const addresses = [] as Contact["addresses"];
    if (org) {
      emails.push({ label: LABEL_WORK, value: `${ascii(given)}.${ascii(family)}@${org.domain}` });
      if (chance(0.25)) emails.push({ label: LABEL_HOME, value: `${ascii(given)}${num(1, 99)}@example.net` });
      if (chance(0.7)) phones.push({ label: LABEL_WORK, value: `01632 960${String(num(100, 999))}` });
      if (chance(0.5)) phones.push({ label: LABEL_CELL, value: `07700 900${String(num(100, 999))}` });
      if (chance(0.45))
        addresses.push({ label: LABEL_WORK, street: `${num(1, 120)} ${pick(STREETS)}`, locality: org.city[0], region: org.city[1], postcode: org.city[2], country: "United Kingdom" });
    } else {
      emails.push({ label: LABEL_HOME, value: `${ascii(given)}.${ascii(family)}@${pick(["example.com", "example.net", "example.org"])}` });
      if (chance(0.6)) phones.push({ label: LABEL_CELL, value: `07700 900${String(num(100, 999))}` });
      if (chance(0.25)) phones.push({ label: LABEL_HOME, value: `020 7946 0${String(num(100, 999))}` });
      if (chance(0.3))
        addresses.push({ label: LABEL_HOME, street: `${num(1, 120)} ${pick(STREETS)}`, locality: pick(["Sampletown", "Exampleton", "Northbridge"]), region: "", postcode: `EX${num(1, 20)} ${num(1, 9)}AB`, country: "United Kingdom" });
    }
    const groups: string[] = [];
    if (org?.group) groups.push(org.group);
    if (!org && chance(0.08)) groups.push("Family");
    let birthday: string | null = null;
    if (chance(0.22)) {
      const m = String(num(1, 12)).padStart(2, "0");
      const d = String(num(1, 28)).padStart(2, "0");
      birthday = chance(0.6) ? `${num(1958, 2001)}-${m}-${d}` : `--${m}-${d}`;
    }
    person(given, family, {
      organization: org?.name ?? "",
      title: org && chance(0.85) ? pick(org.titles) : "",
      emails,
      phones,
      addresses,
      urls: org && chance(0.2) ? [{ label: LABEL_WORK, value: `https://${org.domain}` }] : [],
      birthday,
      notes: chance(0.15) ? pick(NOTES) : "",
      groups,
      photo: chance(0.24) ? mockPortrait(full) : null,
    });
  }

  // Nextcloud's "Recently contacted": just a name and an address each.
  const recent: [string, string][] = [
    ["Jordan Template", "jordan@template.example.com"],
    ["Bailey Sample", "bailey@example.org"],
    ["Casey Demo", "casey@demo.example.com"],
    ["noreply", "noreply@example.com"],
    ["Eli Mockup", "eli@mockup.example.net"],
    ["Frankie Test", "frankie@test.example.com"],
    ["Harper Instance", "h.instance@sample-uni.example.org"],
    ["Indy Specimen", "indy@example.net"],
    ["Kai Prototype", "kai@prototype.example.org"],
    ["Marlow Fictional", "m.fictional@exampleton.example.org"],
    ["Noor Sample", "n.sample@example.com"],
    ["Taylor Demo", "taylor@demo.example.org"],
  ];
  for (const [name, email] of recent) {
    const [g, ...rest] = name.split(" ");
    addContact({ ...blank(2), displayName: name, givenName: rest.length ? g : "", familyName: rest.join(" "), emails: [{ label: "other", value: email }] });
  }

  // Bulk padding for virtualisation checks: ?contacts=5000
  const want = Number(params.get("contacts") ?? "0");
  for (let i = contacts.size; i < want; i++) {
    const g = pick(GIVEN);
    const f = pick(FAMILY);
    const org = chance(0.6) ? pick(ORGS) : null;
    addContact({
      ...blank(1), givenName: g, familyName: f, displayName: `${g} ${f}`, organization: org?.name ?? "",
      emails: [{ label: org ? LABEL_WORK : LABEL_HOME, value: `${g.toLowerCase()}.${f.toLowerCase()}${i}@${org?.domain ?? "example.com"}` }],
      groups: org?.group ? [org.group] : [],
    });
  }
}
seedContacts();

function liveContacts(): ContactRec[] {
  const ids = new Set(collections.filter((c) => c.kind === "addressBook").map((c) => c.id));
  return [...contacts.values()].filter((c) => ids.has(c.collectionId));
}

function summary(c: ContactRec): ContactSummary {
  return {
    id: c.id,
    collectionId: c.collectionId,
    displayName: c.displayName,
    email: c.emails[0]?.value ?? null,
    organization: c.organization || null,
    sortKey: sortKeyOf(c),
    hasPhoto: !!c.photo,
    title: c.title || null,
    phone: c.phones[0]?.value ?? null,
    groups: [...c.groups],
  };
}

function searchText(c: ContactRec) {
  return [
    c.displayName, c.nickname, c.organization, c.title, c.notes, ...c.emails.map((e) => e.value), ...c.phones.map((p) => p.value),
    ...c.groups,
  ]
    .join(" ")
    .toLowerCase();
}

const clone = <T>(x: T): T => JSON.parse(JSON.stringify(x)) as T;

registerCollectionCounter((id) => {
  let n = 0;
  for (const c of contacts.values()) if (c.collectionId === id) n++;
  return n;
});

// ---- Recent mail (generated from the mail mock) ----------------------------------------

const SUBJECTS = [
  "Sample: quick question",
  "Re: Demo meeting on Thursday",
  "Example invoice INV-{n} (sample data)",
  "Re: Example document – draft 2",
  "Demo meeting notes",
  "Re: Sample timetable",
  "Sample order {n} (demo)",
  "Re: Can we move the sample catch-up?",
  "Sample: weekly newsletter #12",
  "Re: Slides for the demo",
];

async function recentMailWith(email: string, limit: number): Promise<MessageSummary[]> {
  const { mockInvoke } = await import("./mock");
  const query = { text: "", accountId: null, folderId: null, from: email, since: null, until: null, limit };
  const real = await mockInvoke<MessageSummary[]>("search", { query });
  if (real.length) return real;
  // Nothing from this (made-up) address in the mail mock: dress some real messages up as
  // mail with them, so the card has something to show and clicking opens a message.
  let h = 0;
  for (let i = 0; i < email.length; i++) h = (h * 31 + email.charCodeAt(i)) | 0;
  const r = mulberry32(h);
  const count = Math.floor(r() * 5); // 0..4
  if (!count) return [];
  const pool = await mockInvoke<MessageSummary[]>("search", { query: { ...query, from: null, limit: 300 } });
  const c = [...contacts.values()].find((x) => x.emails.some((e) => e.value.toLowerCase() === email.toLowerCase()));
  const name = c?.displayName ?? email;
  const out: MessageSummary[] = [];
  let t = Math.floor(Date.now() / 1000) - Math.floor(r() * 5 * 86400);
  for (let i = 0; i < Math.min(count, limit) && pool.length; i++) {
    const base = pool[Math.floor(r() * pool.length)];
    const subject = SUBJECTS[Math.floor(r() * SUBJECTS.length)].replace("{n}", String(1000 + Math.floor(r() * 900)));
    out.push({ ...base, subject, fromName: name, fromEmail: email, date: t, snippet: "" });
    t -= Math.floor(86400 * (2 + r() * 20));
  }
  return out;
}

// ---------------------------------------------------------------------------------------
// Commands

registerDavMock(async (cmd, args) => {
  switch (cmd) {
    // ---- Accounts
    case "list_dav_accounts":
      return clone(accounts);
    case "start_login_flow": {
      await sleep(400);
      const u = checkServer(String(args.serverUrl ?? ""));
      const token = Math.random().toString(36).slice(2, 12);
      flows.set(token, { serverUrl: u.origin + u.pathname.replace(/\/+$/, ""), polls: 0 });
      const flow: LoginFlow = {
        loginUrl: `${u.origin}${u.pathname.replace(/\/+$/, "")}/index.php/login/v2/flow/${token}`,
        pollToken: token,
        pollEndpoint: `${u.origin}${u.pathname.replace(/\/+$/, "")}/index.php/login/v2/poll`,
        acceptInvalidCerts: !!args.acceptInvalidCerts,
      };
      return flow;
    }
    case "poll_login_flow": {
      await sleep(150);
      const flow = args.flow as LoginFlow;
      const f = flows.get(flow.pollToken);
      if (!f) throw "The sign-in has expired. Start again.";
      f.polls++;
      if (params.has("loginhang") || f.polls < 3) return NULL;
      flows.delete(flow.pollToken);
      const res: LoginFlowResult = { serverUrl: f.serverUrl, username: "alex", appPassword: "mock-app-password-xxxxx" };
      return res;
    }
    case "test_dav_account": {
      await sleep(700);
      const input = args.input as DavAccountInput;
      checkServer(input.serverUrl);
      const pw = String(args.password ?? "");
      if (!input.username.trim()) throw "Enter your Nextcloud user name.";
      if (!pw || /wrong|bad/i.test(pw))
        throw "Nextcloud refused the user name or app password. Create a new app password under Settings → Security and try again.";
      return NULL;
    }
    case "add_dav_account": {
      await sleep(900);
      const input = args.input as DavAccountInput;
      checkServer(input.serverUrl);
      const pw = String(args.password ?? "");
      if (!pw || /wrong|bad/i.test(pw))
        throw "Nextcloud refused the user name or app password. Create a new app password under Settings → Security and try again.";
      const url = input.serverUrl.replace(/\/+$/, "").toLowerCase();
      if (accounts.some((a) => a.serverUrl.toLowerCase() === url && a.username === input.username))
        throw `${input.username} on ${new URL(input.serverUrl).hostname} is already added.`;
      const acc = addAccountRecord(input);
      emitListChanged(acc.id);
      emitCollectionsChanged(collections.filter((c) => c.davAccountId === acc.id).map((c) => c.id));
      return clone(acc);
    }
    case "remove_dav_account": {
      const id = Number(args.id);
      const i = accounts.findIndex((a) => a.id === id);
      if (i < 0) throw "That Nextcloud account no longer exists.";
      accounts.splice(i, 1);
      for (let k = collections.length - 1; k >= 0; k--) if (collections[k].davAccountId === id) collections.splice(k, 1);
      emitListChanged(id);
      return NULL;
    }
    case "sync_dav_now": {
      const ids = args.davAccountId == null ? accounts.map((a) => a.id) : [Number(args.davAccountId)];
      for (const id of ids) {
        setTimeout(() => emitDav({ type: "syncStatus", davAccountId: id, status: { state: "syncing", folder: "Contacts", done: 0, total: collections.length } }), 0);
        setTimeout(() => emitDav({ type: "syncStatus", davAccountId: id, status: { state: "idle", lastSync: Math.floor(Date.now() / 1000) } }), 900);
      }
      return NULL;
    }

    // ---- Collections
    case "list_collections":
      return collections.map((c) => ({ ...c, count: counters.reduce((n, f) => n + f(c.id), 0) }));
    case "set_collection_visible": {
      const c = mockCollection(Number(args.id));
      if (!c) throw "That address book or calendar no longer exists.";
      c.visible = !!args.visible;
      emitListChanged(c.davAccountId);
      return NULL;
    }
    case "set_collection_tasks_visible": {
      const c = mockCollection(Number(args.id));
      if (!c) throw "That task list no longer exists.";
      c.tasksVisible = !!args.visible;
      emitListChanged(c.davAccountId);
      return NULL;
    }

    // ---- Contacts
    case "list_contacts": {
      const cid = args.collectionId == null ? null : Number(args.collectionId);
      const terms = String(args.search ?? "").toLowerCase().split(/\s+/).filter(Boolean);
      const out: ContactSummary[] = [];
      for (const c of liveContacts()) {
        if (cid != null && c.collectionId !== cid) continue;
        if (terms.length) {
          const hay = searchText(c);
          if (!terms.every((t) => hay.includes(t))) continue;
        }
        out.push(summary(c));
      }
      return out.sort((a, b) => a.sortKey.localeCompare(b.sortKey));
    }
    case "get_contact": {
      const c = contacts.get(Number(args.id));
      if (!c || !mockCollection(c.collectionId)) throw "That contact no longer exists. It may have been deleted on another device.";
      return clone(c);
    }
    case "contact_photo": {
      const c = contacts.get(Number(args.id));
      return c?.photo ? c.photo : NULL;
    }
    case "save_contact": {
      const input = clone(args.contact as Contact);
      writableCollection(input.collectionId);
      const name =
        input.displayName.trim() ||
        [input.prefix, input.givenName, input.middleName, input.familyName, input.suffix].filter((s) => s.trim()).join(" ") ||
        input.organization.trim() ||
        input.emails[0]?.value;
      if (!name) throw "Give the contact a name, a company or an email address.";
      input.displayName = name;
      input.emails = input.emails.filter((e) => e.value.trim());
      input.phones = input.phones.filter((p) => p.value.trim());
      input.addresses = input.addresses.filter((a) => [a.street, a.locality, a.region, a.postcode, a.country].some((s) => s.trim()));
      input.urls = input.urls.filter((u) => u.value.trim());
      if (input.id == null) {
        const rec = addContact({ ...input, photo: input.photo || null });
        emitCollectionsChanged([rec.collectionId]);
        return rec.id;
      }
      const old = contacts.get(input.id);
      if (!old) throw "That contact no longer exists. It may have been deleted on another device.";
      const photo = input.photo === null ? old.photo : input.photo === "" ? null : input.photo;
      const moved = old.collectionId !== input.collectionId;
      contacts.set(input.id, { ...input, id: input.id, photo });
      emitCollectionsChanged(moved ? [old.collectionId, input.collectionId] : [input.collectionId]);
      return input.id;
    }
    // Contact groups (d1032): CATEGORIES on writable cards, case-insensitive names.
    case "rename_contact_group":
    case "delete_contact_group":
    case "add_to_group":
    case "remove_from_group": {
      await sleep(120);
      const same = (a: string, b: string) => a.trim().toLowerCase() === b.trim().toLowerCase();
      const target = String(args.name ?? args.oldName ?? "").trim();
      const newName = String(args.newName ?? "").trim();
      if ((cmd === "rename_contact_group" && !newName) || (cmd === "add_to_group" && !target)) throw "Enter a name for the group.";
      const writable = (c: ContactRec) => !mockCollection(c.collectionId)?.readOnly;
      const ids = cmd === "add_to_group" || cmd === "remove_from_group" ? new Set(args.ids as number[]) : null;
      // An existing group keeps its spelling when more are added.
      let spelled = target;
      for (const c of contacts.values()) for (const g of c.groups) if (same(g, target)) spelled = g;
      const touched = new Set<number>();
      let n = 0;
      for (const c of contacts.values()) {
        if (!writable(c) || (ids && !ids.has(c.id))) continue;
        const has = c.groups.some((g) => same(g, target));
        let next = c.groups;
        if (cmd === "add_to_group") next = has ? c.groups : [...c.groups, spelled];
        else if (!has) continue;
        else if (cmd === "rename_contact_group")
          next = c.groups.map((g) => (same(g, target) ? newName : g)).filter((g, i, a) => a.findIndex((x) => same(x, g)) === i);
        else next = c.groups.filter((g) => !same(g, target));
        if (next === c.groups) continue;
        c.groups = next;
        touched.add(c.collectionId);
        n++;
      }
      if (touched.size) emitCollectionsChanged([...touched]);
      return n;
    }
    case "delete_contact": {
      const c = contacts.get(Number(args.id));
      if (!c) throw "That contact no longer exists.";
      writableCollection(c.collectionId);
      contacts.delete(c.id);
      emitCollectionsChanged([c.collectionId]);
      return NULL;
    }
    case "contact_groups": {
      const s = new Set<string>();
      for (const c of liveContacts()) for (const g of c.groups) s.add(g);
      return [...s].sort((a, b) => a.localeCompare(b));
    }
    case "contacts_for_email": {
      const e = String(args.email ?? "").toLowerCase();
      return liveContacts()
        .filter((c) => c.emails.some((x) => x.value.toLowerCase() === e))
        .map(summary);
    }
    case "recent_mail_with":
      return recentMailWith(String(args.email ?? ""), Number(args.limit ?? 5));
  }
  return undefined;
});
