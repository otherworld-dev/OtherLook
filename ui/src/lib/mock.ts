// In-memory stand-in for the Rust engine, used when the UI runs in a plain browser
// (npm run dev, screenshots). Implements every command in api.ts. Actions mutate the
// state and emit the same events the engine would.
//
// Query params honoured in mock mode only (see stores.svelte.ts for the view ones):
//   ?empty=1   start with no accounts (first-run Add Account dialog)
//   #compose=demo-new | demo-reply | demo-replyall | demo-forward | demo-draft
//              open the composer directly on a canned context (screenshots); add
//              ?ac=<text> to type into To and show the autocomplete drop-down,
//              ?failsend=1 to make sending fail
//   ?offline=1 folder create / rename / delete fail as they do with no connection
//   ?splash=1  keep the loading screen up over the window (see App.svelte)
//
// Several windows (main + composers) each run their own copy of this mock. Sending and
// saving drafts are broadcast so the main window's Sent Items and Drafts update.

import type {
  Account, AccountInput, Address, AttachmentInfo, ComposeContext, ComposeInit, Draft,
  EngineEvent, Folder, FolderRole, ListQuery, MessageDetail, MessageSummary, Rule, SearchQuery,
  Signature, SyncState, Template,
  OutboxItem, Snooze, OAuthProvider, OutgoingInput, TbAccount, TbScan, TbStatus,
} from "./types";
import { blankDesign, buildSignatureHtml, type SignatureDesign } from "./signatureDesign";
import { PRESETS, clientIdKey, hasSignInApp, providerByDomain } from "./oauth";
import { incomingPasswordReusable, smtpPasswordReusable } from "./outgoing";

// ---------------------------------------------------------------------------------------
// Plumbing

type Listener = (e: EngineEvent) => void;
const listeners = new Set<Listener>();

function emit(e: EngineEvent) {
  setTimeout(() => listeners.forEach((l) => l(e)), 0);
}

const params = typeof location !== "undefined" ? new URLSearchParams(location.search) : new URLSearchParams();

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
const rnd = mulberry32(20261102);
const pick = <T>(a: readonly T[]): T => a[Math.floor(rnd() * a.length)];
const chance = (p: number) => rnd() < p;
const int = (lo: number, hi: number) => lo + Math.floor(rnd() * (hi - lo + 1));
const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));

const NOW = Math.floor(Date.now() / 1000);
const H = 3600;
const D = 86400;

// ---------------------------------------------------------------------------------------
// State

interface Rec {
  s: MessageSummary;
  from: Address;
  to: Address[];
  cc: Address[];
  replyTo: Address[];
  messageId: string;
  inReplyTo: string | null;
  references: string[];
  bodyText: string;
  bodyHtml: string | null;
  hasRemoteImages: boolean;
  attachments: AttachmentInfo[];
  /** Only partly downloaded (attachments fetched when opened). */
  partial?: boolean;
  /** When it was replied to, for a replied one. */
  answeredAt?: number;
}

const accounts: Account[] = [];
const folders: Folder[] = [];
const msgs = new Map<number, Rec>();
let rules: Rule[] = [];
let nextRuleId = 1;
let nextFolderId = 1;
let nextMsgId = 1;
let nextAccountId = 1;

const SETTINGS_KEY = "otherlook.mock.settings";
const ACCOUNT_ORDER_KEY = "otherlook.mock.accountOrder";
const settings: Record<string, string> = (() => {
  try {
    return JSON.parse(localStorage.getItem(SETTINGS_KEY) ?? "{}");
  } catch {
    return {};
  }
})();

const SAMPLE_DESIGN: SignatureDesign = {
  ...blankDesign("Alex Example", "alex@example.com"),
  signOff: "Kind regards,",
  jobTitle: "Director",
  company: "Example Studio Ltd",
  phone: "01632 960000",
  website: "example.com",
  links: [{ label: "Portfolio", url: "https://example.org/alex" }],
};

let signatures: Signature[] = [
  {
    id: 1,
    name: "Example Studio",
    bodyHtml: buildSignatureHtml(SAMPLE_DESIGN),
    accountId: 1,
    defaultNew: true,
    defaultReply: true,
    designJson: JSON.stringify(SAMPLE_DESIGN),
  },
  {
    id: 4,
    name: "help@sample.example.org (Thunderbird)",
    bodyHtml:
      '<p style="font-family: Arial, Helvetica, sans-serif; font-size: 13px; margin: 0 0 14px 0;">Thanks for getting in touch,</p>' +
      '<table cellpadding="0" cellspacing="0" border="0" style="font-family: Arial, Helvetica, sans-serif; font-size: 13px; line-height: 1.5;"><tr>' +
      '<td style="border-left: 3px solid #0f6cbd; padding-left: 12px;"><div style="font-weight: bold;">Sam Sample</div><div>Support, Sample Company Ltd</div>' +
      '<div><a href="https://sample.example.org" style="color: #0f6cbd; text-decoration: none;">sample.example.org</a></div></td></tr></table>',
    accountId: 2,
    defaultNew: false,
    defaultReply: false,
    designJson: null,
  },
  {
    id: 2,
    name: "Sample support",
    bodyHtml: "<p>Thanks,</p><p>Alex<br>Sample Support<br><a href=\"https://sample.example.org\">sample.example.org</a></p>",
    accountId: 2,
    defaultNew: true,
    defaultReply: true,
    designJson: null,
  },
  { id: 3, name: "Short", bodyHtml: "<p>Alex</p>", accountId: null, defaultNew: false, defaultReply: false, designJson: null },
];
let templates: Template[] = [
  {
    id: 1,
    name: "Sample follow-up",
    subject: "Demo meeting notes",
    bodyHtml:
      "<p>Hi,</p><p>Thanks for your time today. Here are the sample notes from the demo meeting.</p>",
  },
  {
    id: 2,
    name: "Sample reply",
    subject: "Your question (sample)",
    bodyHtml:
      "<p>Hi,</p><p>Thanks for your message. This is a sample template reply.</p>",
  },
];
let nextSigId = 5;
let nextTplId = 3;

// ---------------------------------------------------------------------------------------
// Seed helpers

const ME = {
  ow: { name: "Alex Example", email: "alex@example.com" },
  ml: { name: "Sample Support", email: "help@sample.example.org" },
  pe: { name: "Alex Example", email: "alex@example.net" },
};

type AccKey = keyof typeof ME;
const accIds: Record<AccKey, number> = { ow: 0, ml: 0, pe: 0 };

function addAccountRecord(input: AccountInput, extras: string[]): Account {
  const acc: Account = { ...input, id: nextAccountId++, sortOrder: accounts.length };
  accounts.push(acc);
  const std: [string, string, FolderRole][] = [
    ["INBOX", "Inbox", "inbox"],
    ["Drafts", "Drafts", "drafts"],
    ["Sent Items", "Sent Items", "sent"],
    ["Deleted Items", "Deleted Items", "trash"],
    ["Junk Email", "Junk Email", "junk"],
    ["Archive", "Archive", "archive"],
  ];
  for (const [path, name, role] of std) {
    folders.push({ id: nextFolderId++, accountId: acc.id, path, name, delimiter: "/", role, unread: 0, total: 0 });
  }
  for (const path of extras) {
    const name = path.split("/").pop()!;
    folders.push({ id: nextFolderId++, accountId: acc.id, path, name, delimiter: "/", role: null, unread: 0, total: 0 });
  }
  return acc;
}

function folderOf(acc: AccKey | number, pathOrRole: string): Folder {
  const id = typeof acc === "number" ? acc : accIds[acc];
  const f =
    folders.find((x) => x.accountId === id && x.role === pathOrRole) ??
    folders.find((x) => x.accountId === id && x.path === pathOrRole);
  if (!f) throw new Error(`no folder ${pathOrRole}`);
  return f;
}

const a = (name: string, email: string): Address => ({ name, email });

function snippetOf(text: string) {
  return text
    .replace(/^>.*$/gm, "")
    .replace(/\s+/g, " ")
    .trim()
    .slice(0, 160);
}

function htmlToText(html: string) {
  return html
    .replace(/<style[\s\S]*?<\/style>/gi, "")
    .replace(/<br\s*\/?>/gi, "\n")
    .replace(/<\/(p|div|tr|h\d|li)>/gi, "\n")
    .replace(/<[^>]+>/g, "")
    .replace(/&nbsp;/g, " ")
    .replace(/&pound;/g, "£")
    .replace(/&amp;/g, "&")
    .replace(/&middot;/g, "·")
    .replace(/\n{3,}/g, "\n\n")
    .trim();
}

interface AddOpts {
  from: Address;
  to?: Address[];
  cc?: Address[];
  subject: string;
  text?: string;
  html?: string;
  remote?: boolean;
  age: number;
  read?: boolean;
  flagged?: boolean;
  /** Replied to; by default about one in four read Inbox messages. */
  answered?: boolean;
  files?: [string, string, number][];
  thread?: string;
  draft?: boolean;
  /** Fixed id (mail made in another window and broadcast here). */
  id?: number;
}

/** A reply went: marks the message it answers as replied. Returns the folders that changed. */
function markAnswered(inReplyTo: string | null): number[] {
  const bare = (id: string) => id.trim().replace(/^<|>$/g, "");
  if (!inReplyTo || !bare(inReplyTo)) return [];
  const folders: number[] = [];
  for (const r of msgs.values()) {
    if (!r.s.isAnswered && !r.s.isDraft && r.messageId && bare(r.messageId) === bare(inReplyTo)) {
      r.s.isAnswered = true;
      r.answeredAt = Math.floor(Date.now() / 1000);
      folders.push(r.s.folderId);
    }
  }
  return folders;
}

function unreadFor(age: number, folder: Folder, bias = 0) {
  if (folder.role && folder.role !== "inbox" && folder.role !== "junk") return false;
  if (age < 1.5 * D) return chance(0.7 + bias);
  if (age < 7 * D) return chance(0.18 + bias);
  return chance(0.03 + bias);
}

function add(acc: AccKey | number, folderPath: string, o: AddOpts): Rec {
  const folder = folderOf(acc, folderPath);
  const account = accounts.find((x) => x.id === folder.accountId)!;
  const id = o.id ?? nextMsgId++;
  const text = o.text ?? (o.html ? htmlToText(o.html) : "");
  const attachments: AttachmentInfo[] = (o.files ?? []).map(([filename, mimeType, size], index) => ({
    index,
    filename,
    mimeType,
    size,
    contentId: null,
    inline: false,
  }));
  const date = NOW - Math.max(60, Math.round(o.age));
  const to = o.to ?? [{ name: account.displayName, email: account.email }];
  const size =
    1800 + text.length + (o.html?.length ?? 0) + attachments.reduce((n, x) => n + x.size, 0);
  const rec: Rec = {
    s: {
      id,
      accountId: account.id,
      folderId: folder.id,
      subject: o.subject,
      fromName: o.from.name ?? o.from.email,
      fromEmail: o.from.email,
      toDisplay: to.map((t) => t.name ?? t.email).join("; "),
      date,
      snippet: snippetOf(text),
      isRead: o.read ?? !unreadFor(o.age, folder),
      isFlagged: o.flagged ?? chance(0.035),
      isAnswered: false,
      isDraft: o.draft ?? false,
      hasAttachments: attachments.length > 0,
      size,
      threadId: o.thread ?? `t${id}`,
    },
    from: o.from,
    to,
    cc: o.cc ?? [],
    replyTo: [],
    messageId: `<${id}.${date}@mock.example.com>`,
    inReplyTo: null,
    references: [],
    bodyText: text,
    bodyHtml: o.html ?? null,
    hasRemoteImages: o.remote ?? false,
    attachments,
  };
  // Not from chance(): another draw would reshuffle the rest of the sample mailbox.
  rec.s.isAnswered = o.answered ?? (folder.role === "inbox" && rec.s.isRead && id % 4 === 0);
  if (rec.s.isAnswered) rec.answeredAt = Math.min(NOW - 60, date + ((id % 5) + 1) * 47 * 60);
  msgs.set(id, rec);
  return rec;
}

/** Age skewed towards recent mail, within the last `days`. */
function age(days = 60) {
  return Math.max(300, days * D * Math.pow(rnd(), 1.45));
}

function money(lo: number, hi: number) {
  return (lo + rnd() * (hi - lo)).toFixed(2);
}

function longDate(t: number) {
  return new Date(t * 1000).toLocaleDateString("en-GB", { weekday: "long", day: "numeric", month: "long" });
}

function shortDate(t: number) {
  return new Date(t * 1000).toLocaleDateString("en-GB", { day: "numeric", month: "short", year: "numeric" });
}

// ---------------------------------------------------------------------------------------
// HTML mail bodies

function receiptHtml(title: string, lead: string, rows: [string, string][], footer: string) {
  const r = rows
    .map(
      ([k, v]) =>
        `<tr><td style="padding:8px 0;color:#687385;font-size:14px;border-bottom:1px solid #ebeef1">${k}</td><td align="right" style="padding:8px 0;color:#1a1f36;font-size:14px;border-bottom:1px solid #ebeef1">${v}</td></tr>`,
    )
    .join("");
  return `<table width="100%" cellpadding="0" cellspacing="0" style="background:#f6f9fc;padding:32px 0;font-family:-apple-system,'Segoe UI',Arial,sans-serif"><tr><td align="center">
<table width="560" cellpadding="0" cellspacing="0" style="background:#ffffff;border-radius:8px;padding:40px 44px;max-width:560px">
<tr><td style="font-size:20px;font-weight:700;color:#635bff;letter-spacing:-0.5px">Example Payments</td></tr>
<tr><td style="padding-top:28px;font-size:24px;line-height:32px;color:#1a1f36;font-weight:600">${title}</td></tr>
<tr><td style="padding-top:12px;color:#414552;font-size:15px;line-height:24px">${lead}</td></tr>
<tr><td style="padding-top:24px"><table width="100%" cellpadding="0" cellspacing="0">${r}</table></td></tr>
<tr><td style="padding-top:28px;color:#687385;font-size:12px;line-height:18px">${footer}</td></tr>
</table></td></tr></table>`;
}

function newsletterHtml(opts: {
  brand: string;
  color: string;
  heading: string;
  intro: string;
  items: [string, string][];
  image?: string;
  footer: string;
}) {
  const img = opts.image
    ? `<tr><td style="padding:0 0 20px"><img data-remote-src="${opts.image}" alt="${opts.heading}" width="600" style="display:block;width:100%;max-width:600px;height:auto;border-radius:6px;background:#e8eef5;min-height:180px"></td></tr>`
    : "";
  const items = opts.items
    .map(
      ([h, p]) =>
        `<tr><td style="padding:14px 0;border-top:1px solid #e6e8eb"><a href="https://example.org/" style="font-size:17px;font-weight:600;color:${opts.color};text-decoration:none">${h}</a><p style="margin:6px 0 0;font-size:15px;line-height:23px;color:#3c4043">${p}</p></td></tr>`,
    )
    .join("");
  const pixel = opts.image
    ? `<img data-remote-src="https://track.example.org/open.gif?u=8812" width="1" height="1" alt="">`
    : "";
  return `<table width="100%" cellpadding="0" cellspacing="0" style="background:#f1f3f4;padding:24px 0;font-family:Georgia,'Times New Roman',serif"><tr><td align="center">
<table width="640" cellpadding="0" cellspacing="0" style="background:#ffffff;padding:28px 20px;max-width:640px">
<tr><td style="font-family:'Segoe UI',Arial,sans-serif;font-size:13px;font-weight:700;color:${opts.color};padding-bottom:18px">${opts.brand}</td></tr>
${img}
<tr><td style="font-size:28px;line-height:34px;color:#202124;padding-bottom:10px">${opts.heading}</td></tr>
<tr><td style="font-size:16px;line-height:25px;color:#3c4043;padding-bottom:16px">${opts.intro}</td></tr>
${items}
<tr><td style="padding-top:22px;font-family:'Segoe UI',Arial,sans-serif;font-size:12px;color:#80868b">${opts.footer} <a href="https://example.org/unsubscribe" style="color:#80868b">Unsubscribe</a></td></tr>
</table>${pixel}</td></tr></table>`;
}

// ---------------------------------------------------------------------------------------
// Seed data

function seedThread(
  acc: AccKey,
  folder: string,
  subject: string,
  them: Address,
  steps: { me?: boolean; ageH: number; text: string; files?: [string, string, number][]; flagged?: boolean; cc?: Address[] }[],
) {
  const thread = `th-${acc}-${subject.toLowerCase().replace(/[^a-z]+/g, "-")}`;
  steps.forEach((st, i) => {
    const subj = i === 0 ? subject : `RE: ${subject}`;
    if (st.me) {
      add(acc, "sent", {
        from: ME[acc],
        to: [them],
        cc: st.cc,
        subject: subj,
        text: st.text,
        age: st.ageH * H,
        read: true,
        thread,
        files: st.files,
        flagged: false,
      });
    } else {
      add(acc, folder, {
        from: them,
        to: [ME[acc]],
        cc: st.cc,
        subject: subj,
        text: st.text,
        age: st.ageH * H,
        thread,
        files: st.files,
        flagged: st.flagged ?? false,
        read: st.ageH < 30 ? false : undefined,
      });
    }
  });
}

// Everything below is sample data: fictional people and organisations on example.com,
// example.org, example.net and *.test addresses, with neutral sample-like content. Never
// use real people, organisations or services here, and nothing that reads like real news
// (see CLAUDE.md, "Test and sample data").

function seedStudio() {
  const acc: AccKey = "ow";
  const alex = a("Alex Example", "alex@example.org");
  seedThread(acc, "inbox", "Demo thread: example project notes", alex, [
    {
      ageH: 15 * 24,
      text: `Hi Alex,

This is a sample message from the OtherLook demo mailbox. It stands in for an ordinary conversation so the reading pane has something to show.

Could you send over the example document we talked about? Any version is fine.

Best wishes,
Alex

Alex Example
Example University (sample data)`,
    },
    {
      me: true,
      ageH: 14 * 24 + 5,
      text: `Hi Alex,

Thanks. The example document is attached. It's placeholder text, so feel free to change anything.

Kind regards,
Alex`,
      files: [["Sample_document.pdf", "application/pdf", 184_320]],
    },
    {
      ageH: 9 * 24,
      text: `Thanks Alex, that's helpful. One more sample question: could the example document have a second section?

Alex`,
    },
    {
      me: true,
      ageH: 8 * 24 + 20,
      text: `Hi Alex,

Yes, I've added a second section of sample text. Let me know if anything else is needed for the demo.

Alex`,
    },
    {
      ageH: 1.2,
      flagged: true,
      text: `Thanks Alex, that looks fine.

I've attached an example form with a few sample fields. There's nothing to fill in; it's only here so the demo has a Word attachment to show.

Best wishes,
Alex`,
      files: [["Example_form.docx", "application/vnd.openxmlformats-officedocument.wordprocessingml.document", 96_256]],
    },
  ]);

  const sam = a("Sam Sample", "sam@example.org");
  seedThread(acc, "inbox", "Example form: sample paragraph", sam, [
    {
      ageH: 20 * 24,
      text: `Hi Alex,

Would you be able to write a short sample paragraph (about 150 words) for the example form? Any placeholder text will do.

Sam`,
    },
    {
      me: true,
      ageH: 19 * 24,
      text: `Hi Sam,

Of course. Sample paragraph below; edit it as you like.

"Lorem ipsum dolor sit amet, consectetur adipiscing elit..."

Alex`,
    },
    {
      ageH: 4,
      text: `Thanks Alex. The sample paragraph is in the example form now. Could we look at it together in a demo call on Thursday at 2pm?

Sam`,
    },
  ]);

  const jordan = a("Jordan Placeholder", "jordan@placeholder.example.org");
  seedThread(acc, "inbox", "Sample questions about the demo", jordan, [
    {
      ageH: 11 * 24,
      text: `Dear Alex,

A few sample questions for the demo mailbox:

1. Where is the example data kept?
2. How long is the sample data kept for?
3. Can the example data be exported?

Kind regards,
Jordan Placeholder`,
    },
    {
      me: true,
      ageH: 10 * 24,
      text: `Dear Jordan,

1. In the example folder.
2. For as long as the demo runs.
3. Yes, as sample JSON and PDF files.

Best regards,
Alex`,
    },
    {
      ageH: 30,
      text: `Thanks Alex, that answers the sample questions. I've attached an example file for the demo.

Jordan`,
      files: [["Example_attachment.pdf", "application/pdf", 61_440]],
    },
  ]);

  const casey = a("Casey Demo", "casey@demo.example.org");
  seedThread(acc, "Projects", "Example workshop dates", casey, [
    { ageH: 26 * 24, text: "Hi Alex,\n\nCould we pick two sample dates for the example workshop? Tuesdays suit the demo best.\n\nThanks,\nCasey" },
    { me: true, ageH: 25 * 24, text: "Hi Casey,\n\nTuesday 13th and Tuesday 27th both work for the sample. Morning or afternoon?\n\nAlex" },
    { ageH: 6 * 24, text: "Mornings please, 10 till 12. I'll book Example Room 1.\n\nCasey" },
  ]);

  const riley = a("Riley Mockup", "riley@mockup.example.net");
  seedThread(acc, "Projects", "Intro: sample contact", riley, [
    { ageH: 40 * 24, text: "Hi Alex,\n\nAlex Example passed on your details for the demo. This is a sample introduction email.\n\nRiley" },
    { me: true, ageH: 39 * 24, text: "Hi Riley,\n\nThanks for the sample introduction. I'm free most afternoons next week for a demo call.\n\nAlex" },
  ]);

  const taylor = a("Taylor Specimen", "taylor@specimen.example.org");
  seedThread(acc, "inbox", "Sample: event listing for the demo", taylor, [
    {
      ageH: 3 * 24,
      text: "Dear Alex,\n\nThis is a sample event listing for the demo mailbox: Example Showcase, 3 December, Example Hall. There's nothing to reply to.\n\nBest,\nTaylor Specimen\nExample Events (sample data)",
    },
  ]);

  // Sample Code Host
  const host = a("Sample Code Host", "notifications@code-host.example.com");
  const repos = ["example/demo-app", "example/sample-lib", "example/placeholder-cli", "example/test-site"];
  const hostKinds = [
    (repo: string, n: number) => ({
      subject: `[${repo}] Run failed: CI - main (${rnd().toString(16).slice(2, 9)})`,
      text: `Run failed for main (sample data)\n\nCI: Some jobs were not successful\n\ntest (example-runner) failed in 2m 14s\n\nView workflow run: https://code-host.example.com/${repo}/actions/runs/${11800000000 + n}`,
      thread: `host-${repo}-ci-${n % 5}`,
    }),
    (repo: string, n: number) => ({
      subject: `Re: [${repo}] ${pick(["Sample issue: settings not saved", "Example request: keyboard shortcut", "Sample issue: slow sync", "Example issue: table cut off", "Sample request: port option", "Example issue: date picker contrast"])} (Issue #${100 + (n % 40)})`,
      text: `${pick(["update-bot", "sample-user", "demo-dev", "example-pat", "test-account"])} left a comment (${repo}#${100 + (n % 40)})\n\n${pick([
        "Sample comment: I can reproduce this with the example data.",
        "Sample comment: would a pull request for this be welcome?",
        "Sample comment: confirmed on main.",
        "Sample comment: same here. Example logs attached.",
        "Sample comment: any update on this one?",
      ])}\n\n—\nReply to this email directly, or view it on Sample Code Host: https://code-host.example.com/${repo}/issues/${100 + (n % 40)}\nYou are receiving this sample notification because you are subscribed to this thread.`,
      thread: `host-${repo}-issue-${100 + (n % 40)}`,
    }),
    (repo: string, n: number) => ({
      subject: `[${repo}] Bump ${pick(["example-lib", "sample-core", "demo-utils", "placeholder-ui", "test-db", "mock-mail"])} from ${int(1, 7)}.${int(0, 20)}.${int(0, 9)} to ${int(1, 7)}.${int(0, 20)}.${int(0, 9)} (PR #${300 + n})`,
      text: `Bumps the sample dependency to its latest example version.\n\nRelease notes\nSample release notes would go here.\n\nYou can trigger a rebase of this sample pull request by commenting @update-bot rebase.\n\nhttps://code-host.example.com/${repo}/pull/${300 + n}`,
      thread: `host-${repo}-pr-${300 + n}`,
    }),
  ];
  for (let i = 0; i < 58; i++) {
    const repo = pick(repos);
    const k = pick(hostKinds)(repo, i);
    add(acc, "inbox", { from: host, subject: k.subject, text: k.text, age: age(), thread: k.thread });
  }

  // Example Payments (sample invoices and statements; nothing is owed)
  const payments = a("Example Payments", "notifications@payments.example.com");
  for (let i = 0; i < 22; i++) {
    const ag = age();
    const t = NOW - ag;
    const ref = `INV-${String(int(1, 99)).padStart(4, "0")}`;
    if (chance(0.5)) {
      add(acc, "inbox", {
        from: payments,
        subject: `Example invoice ${ref} (sample data)`,
        html: receiptHtml(
          `Example invoice ${ref}`,
          "This is a sample invoice from the OtherLook demo data. Nothing is owed and nothing will be charged.",
          [
            ["Reference", ref],
            ["Amount", `£${money(10, 99)} (sample)`],
            ["Date", shortDate(t)],
          ],
          "Example Payments is a fictional company used for sample data.",
        ),
        age: ag,
      });
    } else {
      const n = int(1, 52);
      add(acc, "inbox", {
        from: payments,
        subject: `Sample statement #${n} (demo data)`,
        html: receiptHtml(
          `Sample statement #${n}`,
          `A sample statement for the week of ${longDate(t)}. It exists only to show an HTML message.`,
          [
            ["Statement", `#${n}`],
            ["Items", String(int(1, 9))],
            ["Date", shortDate(t)],
          ],
          "Example Payments is a fictional company used for sample data.",
        ),
        age: ag,
      });
    }
  }
  for (let i = 0; i < 12; i++) {
    const ag = age(60);
    const amt = money(9, 120);
    const num = `${int(1000, 9999)}-${int(1000, 9999)}`;
    add(acc, "INBOX/Receipts", {
      from: a("Example Payments", "receipts@payments.example.com"),
      subject: `Sample receipt #${num} from ${pick(["Sample Supplies Ltd", "Example Tools Co", "Placeholder Software", "Demo Services Ltd", "Specimen Apps"])}`,
      html: receiptHtml(
        `Sample receipt #${num}`,
        "This is a sample receipt from the demo data.",
        [
          ["Amount", `£${amt} (sample)`],
          ["Date", shortDate(NOW - ag)],
          ["Payment method", "Example card •••• 0000"],
        ],
        "Example Payments is a fictional company used for sample data.",
      ),
      age: ag,
      read: true,
      files: [[`Sample-receipt-${num}.pdf`, "application/pdf", int(30_000, 60_000)]],
    });
  }

  // Placeholder Hosting
  const hosting = a("Placeholder Hosting", "billing@hosting.example.com");
  add(acc, "inbox", {
    from: hosting,
    subject: "Example invoice INV-0042 (sample data)",
    text: "Hi Alex,\n\nThis is a sample invoice from the demo data.\n\nAccount: Example Account\nRegion: EXAMPLE-1\nTotal: £0.00 (sample)\n\nNothing is owed and nothing will be charged.\n\nView invoice: https://hosting.example.com/billing\n\nPlaceholder Hosting (sample data)",
    age: 2 * D + 3 * H,
    files: [["example-invoice-INV-0042.pdf", "application/pdf", 48_112]],
  });
  add(acc, "inbox", {
    from: a("Placeholder Hosting Status", "status@hosting.example.com"),
    subject: "Sample maintenance notice (demo data)",
    text: "This is a sample maintenance notice for a fictional service, EXAMPLE-1 storage, on 9 November between 02:00 and 04:00. No action is needed.\n\nhttps://status.hosting.example.com",
    age: 5 * D,
  });
  add(acc, "INBOX/Receipts", {
    from: hosting,
    subject: "Example invoice INV-0041 (sample data)",
    text: "Hi Alex,\n\nThis is a sample invoice from the demo data.\n\nTotal: £0.00 (sample)\n\nPlaceholder Hosting (sample data)",
    age: 33 * D,
    read: true,
    files: [["example-invoice-INV-0041.pdf", "application/pdf", 47_904]],
  });

  // Sample App Market
  const appStore = a("Sample App Market", "apps@appmarket.example.com");
  const appNames = ["demo_app", "sample_widget", "example_connector"];
  for (let i = 0; i < 8; i++) {
    const app = pick(appNames);
    const v = `1.${int(0, 9)}.${int(0, 9)}`;
    add(acc, "inbox", {
      from: appStore,
      subject: pick([`Sample notice: ${app} ${v}`, `Example rating notice for ${app}`, `${app}: example compatibility check (sample)`]),
      text: `Hello,\n\nThis is a sample automated message about ${app} ${v}.\n\nhttps://appmarket.example.com/apps/${app}\n\nSample App Market (fictional)`,
      age: age(),
    });
  }
  add(acc, "inbox", {
    from: a("Example Newsletter", "newsletter@news.example.org"),
    subject: "Sample: weekly newsletter #12",
    html: newsletterHtml({
      brand: "Example Newsletter",
      color: "#0082c9",
      heading: "Sample: weekly newsletter #12",
      intro: "This is a sample newsletter with a remote header image, so the demo can show blocked pictures and the option to load them.",
      image: "https://news.example.org/images/sample-header.jpg",
      items: [
        ["Sample story one", "Lorem ipsum dolor sit amet, consectetur adipiscing elit. Placeholder text for the first item."],
        ["Sample story two", "Sed do eiusmod tempor incididunt ut labore et dolore magna aliqua. Placeholder text for the second item."],
        ["Sample story three", "Ut enim ad minim veniam, quis nostrud exercitation. Placeholder text for the third item."],
      ],
      footer: "Example Newsletter is fictional and sent only in sample data.",
    }),
    remote: true,
    age: 6 * H,
  });

  // Sample Social (bulk-delete fodder)
  const social = a("Sample Social", "notifications@social.example.com");
  for (let i = 0; i < 31; i++) {
    const person = pick(["Alex Example", "Sam Sample", "Jordan Placeholder", "Casey Demo", "Riley Mockup", "Taylor Specimen", "Quinn Fixture"]);
    add(acc, "inbox", {
      from: social,
      subject: pick([
        `${person} sent a sample message`,
        `Sample digest: ${int(4, 40)} example updates`,
        `${person} commented on a sample post`,
        `Example suggestion: connect with ${person}`,
        "Sample notification (demo data)",
        `${person} viewed an example profile`,
      ]),
      text: `${person}\n\n${pick(["This is a sample social notification.", "Example text for a demo notification.", "Placeholder message from the sample data.", "Sample: thanks for connecting."])}\n\nView on Sample Social: https://social.example.com/messages/\n\nThis sample email was generated for the OtherLook demo mailbox.`,
      age: age(),
      read: chance(0.55),
      flagged: false,
    });
  }

  // Newsletters
  const digest = a("The Sample Digest", "digest@sample-digest.example.org");
  for (let i = 0; i < 7; i++) {
    const n = 12 + i;
    const topic = `Sample: weekly newsletter #${n}`;
    add(acc, "inbox", {
      from: digest,
      subject: topic,
      html: newsletterHtml({
        brand: "The Sample Digest",
        color: "#c94b2b",
        heading: topic,
        intro: "This week: placeholder articles for the demo mailbox, with nothing in them that's real.",
        items: [
          ["Example article", "Lorem ipsum dolor sit amet, consectetur adipiscing elit."],
          ["Another example article", "Duis aute irure dolor in reprehenderit in voluptate velit esse."],
        ],
        footer: "You're on the sample list for The Sample Digest.",
      }),
      age: age(),
      read: chance(0.6),
    });
  }
  const demoWeekly = a("Demo Weekly", "hello@demo-weekly.example.org");
  for (let i = 0; i < 6; i++) {
    add(acc, "inbox", {
      from: demoWeekly,
      subject: pick(["Demo Weekly: sample issue", "Demo Weekly: example tips", "Demo Weekly: placeholder roundup", "Demo Weekly: sample reading list", "Demo Weekly: example notes", "Demo Weekly: lorem ipsum"]),
      text: "Hello,\n\nThis week's sample issue has placeholder text only. Read it on the example site: https://demo-weekly.example.org/newsletter\n\nDemo Weekly (sample data)",
      age: age(),
      read: chance(0.5),
    });
  }

  // Admin
  add(acc, "inbox", {
    from: a("Example Registry", "noreply@registry.example.org"),
    subject: "Sample reminder (demo data)",
    text: "This is a sample reminder from a fictional registry. There's nothing to do.\n\nhttps://registry.example.org\n\nExample Registry (sample data)",
    age: 8 * D,
    flagged: true,
  });
  add(acc, "inbox", {
    from: a("Sample Bank", "hello@bank.example.com"),
    subject: "Sample statement (demo data)",
    text: "Hi Alex,\n\nThis is a sample statement notice from a fictional bank.\n\nSample Bank",
    age: 1 * D + 6 * H,
  });
  add(acc, "inbox", {
    from: a("Example Portal", "portal@portal.example.org"),
    subject: "Demo notice: sample portal message",
    text: "Dear user,\n\nThis is a sample message from a fictional portal.\n\nhttps://portal.example.org",
    age: 12 * D,
  });

  // Drafts
  add(acc, "drafts", {
    from: ME.ow,
    to: [alex],
    subject: "RE: Demo thread: example project notes",
    text: "Hi Alex,\n\nThanks. Here's the sample document again (attached) and",
    age: 40 * 60,
    read: true,
    draft: true,
    thread: "th-ow-demo-thread-example-project-notes",
  });
  add(acc, "drafts", {
    from: ME.ow,
    to: [a("Jamie Prototype", "jamie@prototype.example.com")],
    subject: "Demo draft: landing page notes",
    text: "Hi Jamie,\n\nA few sample thoughts on the example landing page:\n\n- ",
    age: 4 * D,
    read: true,
    draft: true,
  });

  // Sent extras
  for (let i = 0; i < 8; i++) {
    const to = pick([alex, sam, jordan, casey, a("Quinn Fixture", "quinn@fixture.example.net"), a("Placeholder Hosting Support", "support@hosting.example.com")]);
    add(acc, "sent", {
      from: ME.ow,
      to: [to],
      subject: pick(["Sample: quick question", "Demo meeting notes", "Sample: following up", "Slides from the demo", "Re: example timetable"]),
      text: `Hi ${to.name?.split(" ")[0]},\n\n${pick(["Just following up on the sample.", "Sample slides attached.", "Demo notes attached."])}\n\nAlex`,
      age: age(),
      read: true,
    });
  }

  // Archive
  for (let i = 0; i < 24; i++) {
    const from = pick([host, payments, appStore, a("Sample Analytics", "hello@analytics.example.com"), a("Example VPN", "hello@vpn.example.com")]);
    add(acc, "archive", {
      from,
      subject: pick(["Weekly report (sample)", "Welcome aboard (sample)", "Example trial notice", "Sample security notice (demo)", "Monthly summary (demo)"]),
      text: "Archived sample message.\n\nThanks.",
      age: 20 * D + rnd() * 40 * D,
      read: true,
    });
  }

  // Deleted + Junk
  for (let i = 0; i < 8; i++) {
    add(acc, "trash", {
      from: pick([social, demoWeekly, digest]),
      subject: pick(["Sample digest: 12 example updates", "Sample promotion (demo data)", "Sam Sample viewed an example profile"]),
      text: "Deleted sample message.",
      age: age(30),
      read: true,
    });
  }
  for (let i = 0; i < 6; i++) {
    add(acc, "junk", {
      from: pick([a("Parcel Notice", "notice@parcel-junk.example.net"), a("Account Team", "security@phish-junk.example.net"), a("SEO Offers", "rank1@seo-junk.example.net")]),
      subject: pick(["Sample junk: parcel notice", "Sample junk: verify your mailbox", "Sample junk: search ranking offer"]),
      text: "Sample junk mail. Click here to continue.",
      age: age(20),
    });
  }
}

function seedSupport() {
  const acc: AccKey = "ml";
  const customers = [
    a("Avery Example", "avery@example.com"),
    a("Blake Sample", "blake.sample@example.com"),
    a("Charlie Placeholder", "charlie@placeholder.example.com"),
    a("Dana Demo", "dana.demo@example.net"),
    a("Emery Mockup", "emery@mockup.example.com"),
    a("Finley Test", "finley@test.example.com"),
    a("Gray Fixture", "gray.fixture@example.net"),
    a("Harper Stub", "harper@stub.example.com"),
  ];
  const issues: [string, string][] = [
    ["Sample support question: export settings", "Hi,\n\nThis is a sample support question. Where are the example export settings?\n\nThanks"],
    ["Example question: invoice copy (sample data)", "Hello,\n\nSample question: where can I find a copy of an example invoice?\n\nThanks"],
    ["Demo ticket: changing an email address", "Hi there,\n\nSample question: how do I change the email address on an example account?\n\nThanks"],
    ["Sample feature request (demo)", "Sample feature request: example markers in the export would be nice."],
    ["Example question: audio settings", "Hi,\n\nSample question: which example audio setting should I use?\n\nCheers"],
    ["Sample question: team accounts (demo)", "Hello,\n\nSample question: how do example team accounts work?\n\nBest regards"],
    ["Demo ticket: sign-in link", "Hi,\n\nSample question: the example sign-in link is in my spam folder. Is that expected?"],
  ];
  for (let i = 0; i < 34; i++) {
    const c = pick(customers);
    const [subj, body] = pick(issues);
    const ag = age(45);
    const thread = `ml-${c.email}-${subj}`;
    add(acc, "inbox", {
      from: c,
      subject: chance(0.3) ? `Re: ${subj}` : subj,
      text: `${body}\n\n${c.name}`,
      age: ag,
      thread,
      files: chance(0.15) ? [["sample-screenshot.png", "image/png", int(80_000, 420_000)]] : undefined,
    });
    if (chance(0.3)) {
      add(acc, "sent", {
        from: ME.ml,
        to: [c],
        subject: `Re: ${subj}`,
        text: `Hi ${c.name?.split(" ")[0]},\n\nThanks for getting in touch. This is a sample reply: ${pick(["the example setting is under Options", "here's a link to the sample guide", "the example answer is below", "a sample document is attached"])}.\n\nThanks,\nAlex\nSample Support`,
        age: Math.max(120, ag - int(1, 20) * H),
        thread,
        read: true,
      });
    }
  }
  const tracker = a("Sample Error Tracker", "noreply@errors.example.com");
  for (let i = 0; i < 18; i++) {
    const err = pick(["TypeError: sample error in example code", "RangeError: example range error (demo)", "AbortError: sample request stopped", "Error: example tool exited with code 1"]);
    add(acc, "inbox", {
      from: tracker,
      subject: `[demo-web] ${err.split(":")[0]}: ${err.split(": ")[1]?.slice(0, 48) ?? ""}`,
      text: `New sample issue in demo-web (example environment)\n\n${err}\n\nat sampleFunction (src/example.ts:${int(40, 400)})\n\nEvents: ${int(1, 80)}  Users: ${int(1, 20)}\n\nhttps://errors.example.com/issues/${int(4_000_000, 5_000_000)}/`,
      age: age(40),
      thread: `errors-${err.slice(0, 20)}`,
      read: chance(0.5),
    });
  }
  const uptime = a("Sample Uptime", "alert@uptime.example.com");
  for (let i = 0; i < 10; i++) {
    const down = i % 2 === 0;
    add(acc, "inbox", {
      from: uptime,
      subject: `Sample monitor is ${down ? "DOWN" : "UP"}: demo.example.com`,
      text: `Monitor: demo.example.com (https://demo.example.com/health), a fictional sample site\nStatus: ${down ? "Down (sample)" : "Up (sample)"}\n${down ? "" : `It was down for ${int(1, 9)} minutes (sample data).`}`,
      age: age(50),
      read: true,
    });
  }
  const payments = a("Example Payments", "notifications@payments.example.com");
  for (let i = 0; i < 14; i++) {
    const c = pick(customers);
    const n = int(1000, 9999);
    add(acc, "inbox", {
      from: payments,
      subject: `Sample receipt #${n} (demo data)`,
      html: receiptHtml(
        `Sample receipt #${n}`,
        `A sample receipt for ${c.name} (${c.email}), a fictional customer.`,
        [
          ["Customer", c.email],
          ["Amount", "£0.00 (sample)"],
          ["Payment method", "Example card •••• 0000"],
        ],
        "Example Payments is a fictional company used for sample data.",
      ),
      age: age(),
      read: chance(0.7),
    });
  }
  add(acc, "inbox", {
    from: a("Sample Mail Relay", "support@relay.example.com"),
    subject: "Sample notice: example bounce report (demo)",
    text: "This is a sample bounce report from a fictional mail relay.\n\nhttps://relay.example.com",
    age: 3 * D,
  });
  add(acc, "drafts", {
    from: ME.ml,
    to: [customers[0]],
    subject: "Re: Sample support question: export settings",
    text: "Hi Avery,\n\nThe example export settings are under Options > Sample (demo text).",
    age: 7 * H,
    draft: true,
    read: true,
  });
  for (let i = 0; i < 10; i++) {
    add(acc, "Customers", {
      from: pick(customers),
      subject: pick(["Sample thank-you note", "Example testimonial (sample data)", "Demo feedback"]),
      text: "This is sample feedback text for the demo mailbox.",
      age: 20 * D + rnd() * 30 * D,
      read: true,
    });
  }
  for (let i = 0; i < 8; i++) {
    add(acc, "archive", { from: pick(customers), subject: pick(issues)[0], text: "Sample: resolved, thanks!", age: 25 * D + rnd() * 30 * D, read: true });
  }
  for (let i = 0; i < 3; i++) add(acc, "trash", { from: tracker, subject: "[demo-web] AbortError (sample)", text: "Sample: resolved.", age: age(20), read: true });
  for (let i = 0; i < 3; i++) add(acc, "junk", { from: a("Sample Junk", "win@junk.example.net"), subject: "Sample junk: you've been selected", text: "Sample junk mail.", age: age(20) });
}

function seedPersonal() {
  const acc: AccKey = "pe";
  const quinn = a("Quinn Example", "quinn@example.org");
  seedThread(acc, "inbox", "Demo meeting notes", quinn, [
    { ageH: 6 * 24, text: "Hi Alex,\n\nCould you send the sample notes from the demo meeting when you have a moment?\n\nQuinn" },
    { me: true, ageH: 5 * 24, text: "Hi Quinn,\n\nSample notes below:\n\n1. Example item one\n2. Example item two\n\nAlex" },
    { ageH: 26, text: "Thanks. I've attached a sample template for next time.\n\nQuinn", files: [["Sample_template.docx", "application/vnd.openxmlformats-officedocument.wordprocessingml.document", 54_000]] },
  ]);
  add(acc, "Study", {
    from: a("Example Course Office", "office@course.example.org"),
    subject: "Sample notice: example course reminder (demo)",
    text: "Dear Alex,\n\nThis is a sample reminder from a fictional course office. There's nothing to do.\n\nExample Course Office",
    age: 9 * D,
  });
  add(acc, "Study", {
    from: a("Sample Equipment Ltd", "sales@equipment.example.com"),
    subject: "Example quote QT-0001 (sample data)",
    text: "Dear Alex,\n\nPlease find attached a sample quote. It's demo data only.",
    age: 18 * D,
    read: true,
    files: [["Example_Quote_QT-0001.pdf", "application/pdf", 210_000]],
  });

  const shop = a("Example Shop", "orders@shop.example.com");
  for (let i = 0; i < 9; i++) {
    const item = pick(["Example USB hub", "Sample keyboard", "Demo label tape", "Placeholder cable", "Sample seed packet", "Example notebook", "Demo storage drive"]);
    add(acc, "inbox", {
      from: shop,
      subject: pick([`Sample order: "${item}"`, `Sample dispatch notice: "${item}"`, "Sample delivery notice (demo)"]),
      text: `Hello Alex,\n\n${item}\nSample order # ${int(1000000, 9999999)}\n\nArriving ${pick(["tomorrow", "Wednesday", "today by 9pm"])} (sample data).\n\nTrack the sample order: https://shop.example.com/orders`,
      age: age(),
    });
  }
  const energy = a("Sample Energy", "hello@energy.example.com");
  for (let i = 0; i < 3; i++) {
    add(acc, "Receipts", {
      from: energy,
      subject: "Sample energy statement (demo data)",
      text: "Hi Alex,\n\nThis is a sample statement from a fictional energy supplier. Nothing is due.\n\nSample Energy",
      age: (i * 30 + 3) * D,
      read: i > 0,
    });
  }
  const bankApp = a("Example Bank App", "help@bank-app.example.com");
  for (let i = 0; i < 4; i++) {
    add(acc, "inbox", { from: bankApp, subject: pick(["Sample spending summary (demo)", "Example budget notice (sample)", "Demo savings update"]), text: "Sample notice from a fictional bank app.", age: age() });
  }
  const jordan = a("Jordan Placeholder", "jordan@placeholder.example.net");
  seedThread(acc, "inbox", "Sample: weekend walk?", jordan, [
    { ageH: 3 * 24, text: "Fancy a walk up Example Hill on Saturday if the weather holds? Could leave about 8." },
    { me: true, ageH: 3 * 24 - 2, text: "Yes, I'm in. I'll drive." },
    { ageH: 20, text: "Sample forecast looks dry. See you at 8. I'll bring the flask." },
  ]);
  const fitness = a("Sample Fitness", "no-reply@fitness.example.com");
  for (let i = 0; i < 6; i++) {
    add(acc, "inbox", { from: fitness, subject: pick(["Jordan Placeholder gave you kudos (sample)", "Sample: weekly activity summary", "Example segment notice (demo)", "Demo: new follower (sample)"]), text: "Sample notification from a fictional fitness app.", age: age(), read: chance(0.6) });
  }
  const server = a("Sample Server", "server@server.example.org");
  for (let i = 0; i < 6; i++) {
    add(acc, "inbox", {
      from: server,
      subject: pick(["Sample server notice: update available (demo)", "Demo: background jobs notice", "Example disk usage report (sample)", "Sample sign-in notice (demo)"]),
      text: "This is a sample notice from a fictional server, server.example.org. There's nothing to do.",
      age: age(),
    });
  }
  add(acc, "inbox", {
    from: a("Sample Parcels", "no-reply@parcels.example.com"),
    subject: "Sample parcel update (demo)",
    text: "Sample tracking number: EX 0000 0000 0EX\n\nExpected delivery: tomorrow (sample data).",
    age: 9 * H,
  });
  add(acc, "inbox", {
    from: a("Example Grocer", "orders@grocer.example.com"),
    subject: "Sample delivery slot (demo data)",
    text: "Your sample delivery slot is Wednesday 7–8am. This is demo data.",
    age: 22 * H,
  });
  const pat = a("Pat Example", "pat@example.net");
  add(acc, "inbox", {
    from: pat,
    subject: "Sample: Sunday lunch?",
    text: "Hi, are you free for lunch on Sunday? This is a sample personal message for the demo.\n\nPat",
    age: 2 * D,
    flagged: true,
  });
  add(acc, "drafts", {
    from: ME.pe,
    to: [pat],
    subject: "Re: Sample: Sunday lunch?",
    text: "Yes, I'll be there about 1. ",
    age: 2 * D - 3 * H,
    read: true,
    draft: true,
  });
  for (let i = 0; i < 9; i++) {
    add(acc, "archive", { from: pick([shop, energy, bankApp, fitness]), subject: "Old sample message", text: "Archived sample.", age: 25 * D + rnd() * 30 * D, read: true });
  }
  for (let i = 0; i < 4; i++) add(acc, "trash", { from: pick([fitness, shop]), subject: "Sample: weekly activity summary", text: "Deleted sample.", age: age(20), read: true });
  for (let i = 0; i < 4; i++) add(acc, "junk", { from: a("Prize Team", "claim@prize-junk.example.net"), subject: "Sample junk: you have won (not real)", text: "Sample junk mail.", age: age(20) });
}

/** OAuth2 accounts whose sign-in was withdrawn: they don't sync until signed in again. */
const needsSignIn = new Set<number>();

function seedAll() {
  if (params.has("empty")) return;
  accIds.ow = addAccountRecord(
    {
      name: "Example Studio",
      email: "alex@example.com",
      displayName: "Alex Example",
      username: "alex@example.com",
      imapHost: "mail.example.com",
      imapPort: 993,
      imapSecurity: "tls",
      smtpHost: "mail.example.com",
      smtpPort: 465,
      smtpSecurity: "tls",
      acceptInvalidCerts: false,
      color: "#0f6cbd",
    },
    ["INBOX/Receipts", "Projects"],
  ).id;
  accIds.ml = addAccountRecord(
    {
      name: "Sample Support",
      email: "help@sample.example.org",
      displayName: "Sample Support",
      username: "help@sample.example.org",
      imapHost: "mail.sample.example.org",
      imapPort: 993,
      imapSecurity: "tls",
      smtpHost: "mail.sample.example.org",
      smtpPort: 465,
      smtpSecurity: "tls",
      acceptInvalidCerts: false,
      color: "#8764b8",
    },
    ["Customers"],
  ).id;
  accIds.pe = addAccountRecord(
    {
      name: "Personal",
      email: "alex@example.net",
      displayName: "Alex Example",
      username: "alex",
      imapHost: "mail.example.net",
      imapPort: 993,
      imapSecurity: "tls",
      smtpHost: "mail.example.net",
      smtpPort: 587,
      smtpSecurity: "startTls",
      acceptInvalidCerts: false,
      color: "#107c10",
    },
    ["Receipts", "Study", "All Mail"],
  ).id;
  // A server-side "every message" folder, as Gmail's All Mail: not downloaded by default.
  const allMail = folders.find((f) => f.accountId === accIds.pe && f.path === "All Mail");
  if (allMail) Object.assign(allMail, { aggregate: true, notDownloaded: true });
  seedStudio();
  seedSupport();
  seedPersonal();
  rules = [{ id: nextRuleId++, accountId: accIds.pe, fromEmail: "claim@prize-junk.example.net", action: "delete" }];
  // ?oauth=1: a student account signed in with Microsoft (Options > Accounts screenshots).
  if (params.has("oauth")) {
    const acc = addAccountRecord(
      {
        name: "University",
        email: "sam.sample@student.example.ac.uk",
        displayName: "Sam Sample",
        username: "sam.sample@student.example.ac.uk",
        imapHost: PRESETS.microsoft.imapHost,
        imapPort: PRESETS.microsoft.imapPort,
        imapSecurity: PRESETS.microsoft.imapSecurity,
        smtpHost: PRESETS.microsoft.smtpHost,
        smtpPort: PRESETS.microsoft.smtpPort,
        smtpSecurity: PRESETS.microsoft.smtpSecurity,
        acceptInvalidCerts: false,
        color: "#c239b3",
      },
      [],
    );
    acc.auth = { kind: "oauth2", provider: "microsoft", clientId: "00000000-0000-0000-0000-000000000000", tenant: null, scopes: [] };
    // ?oauth=expired: its sign-in was withdrawn, so it has stopped syncing.
    if (params.get("oauth") === "expired") needsSignIn.add(acc.id);
  }

  // ?bulk=50000 fills Example Studio's Archive for scrolling and paging tests.
  const bulk = Math.min(200_000, Number(params.get("bulk") ?? 0) || 0);
  const senders = [a("Sample Code Host", "notifications@code-host.example.com"), a("Example Payments", "notifications@payments.example.com"), a("Sample Social", "notifications@social.example.com"), a("Placeholder Hosting", "billing@hosting.example.com")];
  for (let i = 0; i < bulk; i++) {
    add("ow", "archive", { from: senders[i % senders.length], subject: `Archived sample notification #${i + 1}`, text: "Bulk test message.", age: 3 * D + i * 900, read: true, flagged: false });
  }
}

seedAll();

// ---------------------------------------------------------------------------------------
// Snooze and Send Later (the engine's snooze.rs and outbox.rs)

const snoozes = new Map<number, Snooze>();
let outbox: OutboxItem[] = [];
let nextOutboxId = 1;

/** The account's Snoozed folder, made (like Archive) if it has none. Second value: made now. */
function snoozedFolder(accountId: number): [Folder, boolean] {
  const have = folders.find((x) => x.accountId === accountId && x.role === "snoozed");
  if (have) return [have, false];
  const f: Folder = { id: nextFolderId++, accountId, path: "Snoozed", name: "Snoozed", delimiter: "/", role: "snoozed", unread: 0, total: 0 };
  folders.push(f);
  return [f, true];
}

function at(daysAhead: number, h: number, m = 0) {
  const d = new Date();
  return Math.floor(new Date(d.getFullYear(), d.getMonth(), d.getDate() + daysAhead, h, m).getTime() / 1000);
}

function seedSchedule() {
  if (!accounts.length) return;
  const [sz] = snoozedFolder(accIds.ow);
  const inbox = folderOf("ow", "inbox");
  const snoozeOne = (r: Rec | undefined, wakeAt: number) => {
    if (!r) return;
    r.s.folderId = sz.id;
    snoozes.set(r.s.id, { messageId: r.s.id, accountId: r.s.accountId, wakeAt, wokenAt: null });
  };
  const inInbox = [...msgs.values()].filter((r) => r.s.folderId === inbox.id).sort((x, y) => y.s.date - x.s.date);
  snoozeOne(inInbox[3], at(1, 8));
  snoozeOne(inInbox[6], at(4, 9));
  snoozeOne(inInbox[9], at(6, 8));
  // One that came back from snooze this morning, unread.
  const back = inInbox[1];
  if (back) {
    back.s.isRead = false;
    snoozes.set(back.s.id, { messageId: back.s.id, accountId: back.s.accountId, wakeAt: NOW - 2 * H, wokenAt: NOW - 2 * H });
  }
  const item = (subject: string, toDisplay: string, sendAt: number, extra: Partial<OutboxItem> = {}): OutboxItem => ({
    id: nextOutboxId++,
    accountId: accIds.ow,
    subject,
    toDisplay,
    sendAt,
    createdAt: NOW - H,
    status: "scheduled",
    attempts: 0,
    lastError: null,
    nextAttempt: null,
    ...extra,
  });
  outbox = [
    item("RE: Demo thread: example project notes", "Alex Example", at(1, 8)),
    item("Demo meeting notes", "Sam Sample, Alex Example", at(3, 8, 30)),
  ];
  if (params.get("outboxfail") === "1") {
    outbox.push(
      item("Weekly update (sample)", "Sam Sample", NOW - 20 * 60, {
        status: "failed",
        attempts: 5,
        lastError: "Couldn't reach mail.example.com:465 (timed out)",
      }),
      item("Sample reply about the demo", "Alex Example", NOW - 40 * 60, {
        status: "unconfirmed",
        attempts: 1,
        lastError: "The connection to mail.example.com dropped before it confirmed (sample)",
      }),
      item("Demo reminder (sample)", "Sam Sample", NOW - 8 * H, { status: "heldOverdue" }),
      item("Test message for the demo", "Alex Example", NOW + 10 * 60, {
        attempts: 2,
        lastError: "Couldn't reach mail.example.com:465 (timed out)",
        nextAttempt: NOW + 10 * 60,
      }),
    );
  }
}

seedSchedule();

function listSnoozes(): Snooze[] {
  const since = Math.floor(Date.now() / 1000) - D;
  const out: Snooze[] = [];
  for (const s of snoozes.values()) {
    const r = msgs.get(s.messageId);
    if (!r) continue;
    const role = folders.find((f) => f.id === r.s.folderId)?.role;
    if (s.wokenAt == null ? role === "snoozed" : s.wokenAt >= since && role === "inbox") out.push({ ...s });
  }
  return out;
}

function emitOutbox() {
  emit({ type: "outboxChanged" });
}

/** "Sends" a due Outbox item: a copy into Sent. */
function mockDeliver(o: OutboxItem) {
  o.status = "sending";
  emitOutbox();
  setTimeout(() => {
    outbox = outbox.filter((x) => x.id !== o.id);
    const r = add(o.accountId, "sent", {
      from: ME_FOR(o.accountId),
      to: o.toDisplay.split(", ").map((n) => ({ name: n, email: `${n.toLowerCase().replace(/[^a-z]+/g, ".")}@example.com` })),
      subject: o.subject,
      text: "Sent with Send Later.",
      age: 60,
      read: true,
      flagged: false,
    });
    r.s.date = Math.floor(Date.now() / 1000);
    changed([r.s.folderId]);
    emitOutbox();
  }, 800);
}

/** Wakes due snoozes and sends due Outbox items, as the engine's scheduler does. */
function scheduleTick() {
  const now = Math.floor(Date.now() / 1000);
  const touched = new Set<number>();
  for (const s of snoozes.values()) {
    if (s.wokenAt != null || s.wakeAt > now) continue;
    const r = msgs.get(s.messageId);
    const inbox = folders.find((f) => f.accountId === s.accountId && f.role === "inbox");
    if (!r || !inbox || folders.find((f) => f.id === r.s.folderId)?.role !== "snoozed") {
      snoozes.delete(s.messageId);
      continue;
    }
    touched.add(r.s.folderId);
    r.s.folderId = inbox.id;
    r.s.isRead = false;
    s.wokenAt = now;
    touched.add(inbox.id);
    emit({ type: "newMail", accountId: s.accountId, count: 1, latestSubject: r.s.subject, latestFrom: r.s.fromName, latestId: r.s.id });
  }
  changed([...touched]);
  for (const o of outbox) if (o.status === "scheduled" && o.sendAt <= now) mockDeliver(o);
}

// ---------------------------------------------------------------------------------------
// Queries

function folderCounts(): Folder[] {
  const counts = new Map<number, { unread: number; total: number }>();
  for (const r of msgs.values()) {
    const c = counts.get(r.s.folderId) ?? { unread: 0, total: 0 };
    c.total++;
    if (!r.s.isRead) c.unread++;
    counts.set(r.s.folderId, c);
  }
  return folders.map((f) => ({ ...f, ...(counts.get(f.id) ?? { unread: 0, total: 0 }) }));
}

function sortSummaries(list: MessageSummary[], sort: ListQuery["sort"]) {
  switch (sort) {
    case "dateAsc":
      return list.sort((x, y) => x.date - y.date);
    case "sender":
      return list.sort(
        (x, y) =>
          x.fromName.localeCompare(y.fromName, "en-GB", { sensitivity: "base" }) ||
          x.fromEmail.localeCompare(y.fromEmail) ||
          y.date - x.date,
      );
    case "sizeDesc":
      return list.sort((x, y) => y.size - x.size);
    default:
      return list.sort((x, y) => y.date - x.date);
  }
}

function inboxIds() {
  return new Set(folders.filter((f) => f.role === "inbox").map((f) => f.id));
}

/** The messages a bulk query (sender_counts, folder_message_ids) covers, as list() has them. */
function bulkScope(args: Record<string, unknown>): (s: MessageSummary) => boolean {
  const inboxes = args.unifiedInbox ? inboxIds() : null;
  return (s) =>
    (inboxes ? inboxes.has(s.folderId) : s.folderId === args.folderId) &&
    (!args.unreadOnly || !s.isRead) &&
    (!args.flaggedOnly || s.isFlagged);
}

function list(q: ListQuery): MessageSummary[] {
  const inboxes = q.unifiedInbox ? inboxIds() : null;
  const out: MessageSummary[] = [];
  for (const r of msgs.values()) {
    if (inboxes ? !inboxes.has(r.s.folderId) : r.s.folderId !== q.folderId) continue;
    if (q.unreadOnly && r.s.isRead) continue;
    if (q.flaggedOnly && !r.s.isFlagged) continue;
    out.push({ ...r.s });
  }
  return sortSummaries(out, q.sort).slice(q.offset, q.offset + q.limit);
}

function searchMessages(q: SearchQuery): MessageSummary[] {
  const terms = q.text.toLowerCase().split(/\s+/).filter(Boolean);
  const from = q.from?.toLowerCase() ?? null;
  const out: MessageSummary[] = [];
  for (const r of msgs.values()) {
    const s = r.s;
    if (q.accountId != null && s.accountId !== q.accountId) continue;
    if (q.folderId != null && s.folderId !== q.folderId) continue;
    if (q.since != null && s.date < q.since) continue;
    if (q.until != null && s.date > q.until) continue;
    if (from && !`${s.fromName} ${s.fromEmail}`.toLowerCase().includes(from)) continue;
    const hay = `${s.subject} ${s.fromName} ${s.fromEmail} ${s.toDisplay} ${r.bodyText}`.toLowerCase();
    if (!terms.every((t) => hay.includes(t))) continue;
    out.push({ ...s });
  }
  return out.sort((x, y) => y.date - x.date).slice(0, q.limit);
}

function detail(id: number): MessageDetail {
  const r = msgs.get(id);
  if (!r) throw "That message no longer exists. It may have been moved or deleted on another device.";
  return {
    summary: { ...r.s },
    from: r.from,
    to: r.to,
    cc: r.cc,
    replyTo: r.replyTo,
    messageId: r.messageId,
    inReplyTo: r.inReplyTo,
    references: r.references,
    bodyText: r.bodyText,
    bodyHtml: r.bodyHtml,
    hasRemoteImages: r.hasRemoteImages,
    attachments: r.attachments,
    downloaded: !r.partial,
    truncated: false,
    repliedAt: r.s.isAnswered ? (r.answeredAt ?? null) : null,
  };
}

// ---------------------------------------------------------------------------------------
// Actions

function moveTo(ids: number[], target: (r: Rec) => Folder | null): number[] {
  const touched = new Set<number>();
  for (const id of ids) {
    const r = msgs.get(id);
    if (!r) continue;
    touched.add(r.s.folderId);
    const t = target(r);
    if (t === null) msgs.delete(id);
    else {
      r.s.folderId = t.id;
      r.s.accountId = t.accountId;
      touched.add(t.id);
    }
  }
  return [...touched];
}

function changed(folderIds: number[]) {
  if (folderIds.length) emit({ type: "messagesChanged", folderIds });
}

let syncing = false;
async function runSync(accountId: number | null) {
  if (syncing) return;
  syncing = true;
  const targets = accounts.filter((x) => (accountId == null || x.id === accountId) && !needsSignIn.has(x.id));
  for (const id of needsSignIn) {
    const acc = accounts.find((x) => x.id === id);
    if (!acc || (accountId != null && accountId !== id)) continue;
    const message = `The Microsoft sign-in for ${acc.email} has expired or was withdrawn (invalid_grant: AADSTS50173: The provided grant has expired due to it being revoked). Choose Sign in again in Options > Accounts.`;
    emit({ type: "syncStatus", accountId: id, status: { state: "error", message } });
  }
  for (const acc of targets) {
    const inbox = folderCounts().find((f) => f.accountId === acc.id && f.role === "inbox");
    const total = inbox?.total ?? 0;
    for (let done = 0; done <= total; done += Math.max(40, Math.ceil(total / 4))) {
      emit({ type: "syncStatus", accountId: acc.id, status: { state: "syncing", folder: "Inbox", done, total } });
      await sleep(140);
    }
  }
  for (const acc of targets) {
    emit({ type: "syncStatus", accountId: acc.id, status: { state: "idle", lastSync: Math.floor(Date.now() / 1000) } });
  }
  syncing = false;
}

let arrivals = 0;
function newMailTick() {
  const acc = accounts.find((x) => x.id === accIds.ow);
  if (!acc) return;
  const from = pick([
    a("Sample Code Host", "notifications@code-host.example.com"),
    a("Example Payments", "notifications@payments.example.com"),
    a("Sample Social", "notifications@social.example.com"),
    a("Sam Sample", "sam@example.org"),
  ]);
  if (rules.some((x) => x.accountId === acc.id && x.fromEmail === from.email.toLowerCase())) return;
  arrivals++;
  const r = add(acc.id, "inbox", {
    from,
    subject: pick(["Sample: quick follow-up", "Sample: weekly digest", "Example invoice INV-0043 (sample data)", "[example/demo-app] New comment on PR #48 (sample)"]),
    text: "A new sample message arrived while you were working.",
    age: 60,
    read: false,
    flagged: false,
  });
  r.s.date = Math.floor(Date.now() / 1000);
  emit({ type: "newMail", accountId: acc.id, count: 1, latestSubject: r.s.subject, latestFrom: r.s.fromName, latestId: r.s.id });
  changed([r.s.folderId]);
}

// ---------------------------------------------------------------------------------------
// Folder management rules (the engine's, in folders.rs)

function mockFolderName(raw: unknown): string {
  const name = String(raw ?? "").trim();
  if (!name) throw "Enter a name for the folder";
  if (name.includes("/")) throw 'Folder names can\'t contain "/"';
  return name;
}

function mockOrdinaryFolder(id: unknown, verb: string): Folder {
  const f = folders.find((x) => x.id === id);
  if (!f) throw `Couldn't find folder ${id}. It may have been moved or deleted.`;
  if (f.role === "inbox" || f.path.toUpperCase() === "INBOX") throw `The Inbox can't be ${verb}`;
  if (f.role) throw `"${f.name}" is a special folder and can't be ${verb}`;
  return f;
}

// ---------------------------------------------------------------------------------------
// Command dispatch

let composeCounter = 0;
/** Set by cancel_sign_in; a mock sign-in in progress gives up. */
let mockSignInCancelled = false;
// Import from Thunderbird: one fictional profile.
function addTbSignature(accountId: number, who: string) {
  const name = `${who} (Thunderbird)`;
  const bodyHtml = "<p>Kind regards,<br>" + who + "</p>";
  // Importing again replaces the earlier import, as the engine does.
  const earlier = signatures.find((x) => x.name === name && x.accountId === accountId);
  if (earlier) {
    signatures = signatures.map((x) => (x === earlier ? { ...x, bodyHtml, designJson: null } : x));
    return;
  }
  const id = Math.max(0, ...signatures.map((x) => x.id ?? 0)) + 1;
  signatures = [...signatures, { id, name, bodyHtml, accountId, defaultNew: true, defaultReply: false, designJson: null }];
}
const TB_PROFILE = { name: "default", path: "C:/Sample/Thunderbird/Profiles/sample.default", isDefault: true };
const tbInput = (name: string, email: string, host: string, username = email): AccountInput => ({
  name,
  email,
  displayName: name,
  username,
  imapHost: `imap.${host}`,
  imapPort: 993,
  imapSecurity: "tls",
  smtpHost: `smtp.${host}`,
  smtpPort: 587,
  smtpSecurity: "startTls",
  smtpAuth: "sameAsIncoming",
  smtpUsername: "",
  acceptInvalidCerts: false,
  color: null,
});
/** An outgoing relay with its own fixed user name (an API key as the password, say). */
const tbRelay = (input: AccountInput, smtpUsername: string, smtpHost = "smtp.example.net"): AccountInput => ({
  ...input,
  smtpHost,
  smtpAuth: "separate",
  smtpUsername,
});
/** Sam's first import attempt is refused, so the edit-and-retry path can be tried. */
let tbSamRefused = false;
/** Accounts with a separate outgoing password saved (the mock's keychain entries). */
const smtpSaved = new Set<number>();

/** The engine's refusals when a saved password would go to a new server. The mock's incoming server takes any password but "wrong". */
function mockNewServerCheck(acc: Account, out: OutgoingInput, typed: string | null | undefined) {
  if (out.smtpAuth === "sameAsIncoming" && !incomingPasswordReusable(acc, out)) {
    if (!typed) throw "Enter this account's password to use it with the new outgoing server.";
    if (typed === "wrong")
      throw "The incoming server didn't accept that password. Enter this account's password to use it with the new outgoing server.";
  }
  if (out.smtpAuth === "separate" && !typed && smtpSaved.has(acc.id) && !smtpPasswordReusable(acc, out))
    throw "The outgoing server changed, so enter its password again.";
}

/** Thunderbird sends differently from the OtherLook account `e`. */
function tbOutgoingDiffers(e: Account, i: AccountInput): boolean {
  if (e.auth?.kind === "oauth2") return false;
  const auth = (x: AccountInput) => x.smtpAuth ?? "sameAsIncoming";
  return (
    e.smtpHost.toLowerCase() !== i.smtpHost.toLowerCase() ||
    e.smtpPort !== i.smtpPort ||
    e.smtpSecurity !== i.smtpSecurity ||
    auth(e) !== auth(i) ||
    (auth(i) === "separate" && (e.smtpUsername ?? "") !== (i.smtpUsername ?? ""))
  );
}

/** As the engine: after a wrong primary password the next one isn't tried for 1 s, doubling up to a minute. */
const tbBackoff = { failures: 0, until: 0 };
/** Seconds to wait before `primary` may be tried, or null once it has been (and its result counted). */
function mockTbTry(primary: string | null): number | null {
  if (primary === null) return null;
  const now = Date.now();
  if (now < tbBackoff.until) return Math.ceil((tbBackoff.until - now) / 1000);
  if (primary === "primary") {
    tbBackoff.failures = 0;
    tbBackoff.until = 0;
  } else {
    tbBackoff.failures++;
    tbBackoff.until = now + Math.min(1000 * 2 ** (tbBackoff.failures - 1), 60_000);
  }
  return null;
}
const tbWaitMessage = (secs: number) =>
  `Too many wrong tries of Thunderbird's primary password. Wait ${secs} second${secs === 1 ? "" : "s"} and try again.`;

function mockTbScan(primary: string | null): TbScan {
  const locked = primary !== "primary";
  const row = { smtpPasswordMissing: false, existingAccountId: null, outgoingDiffers: false };
  const accountsList: TbAccount[] = [
    // Already added (the sample data has alex@example.com) with the incoming login for sending;
    // Thunderbird sends through a relay with its own login: offered as an update.
    { ...row, key: "account1", input: tbRelay(tbInput("Alex Example", "alex@example.com", "example.com"), "relay"), oauth: null, status: "ready", note: null, hasSignature: true },
    { ...row, key: "account2", input: tbRelay(tbInput("Sam Sample", "sam@example.org", "example.org"), "sam.smtp@example.org", "smtp.example.org"), oauth: null, status: "ready", note: null, hasSignature: false },
    hasSignInApp(settings, "google")
      ? { ...row, key: "account3", input: tbInput("Robin Test", "robin@mail.test", "mail.test"), oauth: "google", status: "ready", note: null, hasSignature: false }
      : { ...row, key: "account3", input: tbInput("Robin Test", "robin@mail.test", "mail.test"), oauth: "google", status: "needsSignInApp", note: "Set up a sign-in app for Google in Options > Accounts > Sign-in apps first, then import again.", hasSignature: false },
    { ...row, key: "account4", input: tbInput("Pat Placeholder", "pat@example.net", "example.net"), oauth: null, status: "unsupported", note: "POP accounts aren't supported", hasSignature: false },
    // No outgoing password saved in Thunderbird: the row asks for it.
    { ...row, key: "account5", input: tbRelay(tbInput("Casey Sample", "casey@sample.test", "sample.test"), "casey.relay", "relay.sample.test"), oauth: null, status: "ready", note: null, smtpPasswordMissing: true, hasSignature: false },
  ].map((x) => {
    const e = accounts.find((a) => a.email.toLowerCase() === x.input.email.toLowerCase());
    if (!e) return x;
    const differs = !x.oauth && tbOutgoingDiffers(e, x.input as AccountInput);
    const how = x.input.smtpAuth === "separate" ? ` as ${x.input.smtpUsername}` : x.input.smtpAuth === "none" ? " without signing in" : "";
    return {
      ...x,
      status: "alreadyAdded" as TbStatus,
      existingAccountId: e.id,
      outgoingDiffers: differs,
      note: differs
        ? `Already added. Thunderbird sends through ${x.input.smtpHost}${how}; you can update this account's outgoing server settings to match.`
        : "Already added to OtherLook.",
    };
  }) as TbAccount[];
  if (locked)
    return { profile: TB_PROFILE.path, locked: true, wrongPassword: primary !== null && primary !== "", waitSecs: null, accounts: accountsList.map((x) => (x.status === "ready" ? { ...x, status: "needsPassword" as TbStatus } : x)), notes: [] };
  return { profile: TB_PROFILE.path, locked: false, wrongPassword: false, waitSecs: null, accounts: accountsList, notes: [] };
}
const guessHost = (h: string) => /^[a-z0-9.-]+\.[a-z]{2,}$/i.test(h.trim());
/** As the app: the import commands only read profiles that were found or chosen. */
const tbAllowed = new Set<string>();
function mockTbProfile(path: unknown) {
  if (typeof path !== "string" || !tbAllowed.has(path)) throw "That Thunderbird profile wasn't found or chosen in OtherLook.";
}

async function handle(cmd: string, args: Record<string, any>): Promise<unknown> {
  switch (cmd) {
    case "detect_oauth_provider": {
      const email = String(args.email ?? "").trim().toLowerCase();
      const domain = email.includes("@") ? email.split("@").pop()! : "";
      if (!domain.includes(".")) return null;
      await sleep(250);
      // Pretend MX lookups: the sample university's mail is on Microsoft 365.
      if (/(^|\.)example\.ac\.uk$|(^|\.)example\.edu$/.test(domain)) return "microsoft";
      return providerByDomain(domain);
    }
    case "add_oauth_account": {
      await mockCheckCanAdd(accounts.length);
      const input = args.input as AccountInput;
      const provider = args.provider as OAuthProvider;
      const name = PRESETS[provider].name;
      if (!hasSignInApp(settings, provider))
        throw `Signing in with ${name} needs a sign-in app of your own. Add its client ID in Options > Accounts > Sign-in apps.`;
      if (accounts.some((x) => x.email.toLowerCase() === input.email.toLowerCase())) throw `${input.email} has already been added.`;
      mockSignInCancelled = false;
      // The browser round trip.
      for (let i = 0; i < 20; i++) {
        await sleep(100);
        if (mockSignInCancelled) throw "Sign-in cancelled.";
      }
      const acc = addAccountRecord(input, []);
      acc.auth = { kind: "oauth2", provider, clientId: settings[clientIdKey(provider)], tenant: null, scopes: [] };
      add(acc.id, "inbox", {
        from: a("OtherLook", "hello@otherlook.test"),
        subject: "Welcome to OtherLook",
        text: `You signed in with ${name}. Mail for ${input.email} will appear here as it syncs.`,
        age: 60,
        read: false,
      });
      emit({ type: "foldersChanged", accountId: acc.id });
      return { ...acc };
    }
    case "reauthorize_account": {
      const acc = accounts.find((x) => x.id === args.id);
      if (!acc) throw "That account no longer exists.";
      if (acc.auth?.kind !== "oauth2") throw `${acc.email} signs in with a password, not a sign-in app.`;
      mockSignInCancelled = false;
      for (let i = 0; i < 15; i++) {
        await sleep(100);
        if (mockSignInCancelled) throw "Sign-in cancelled.";
      }
      needsSignIn.delete(acc.id);
      emit({ type: "syncStatus", accountId: acc.id, status: { state: "idle", lastSync: Math.floor(Date.now() / 1000) } });
      return null;
    }
    case "cancel_sign_in":
      mockSignInCancelled = true;
      return null;
    case "find_thunderbird_profiles":
      await sleep(200);
      tbAllowed.add(TB_PROFILE.path);
      return [{ ...TB_PROFILE }];
    case "pick_thunderbird_profile":
      await sleep(200);
      tbAllowed.add(TB_PROFILE.path);
      return { ...TB_PROFILE, name: "chosen", isDefault: false };
    case "scan_thunderbird": {
      mockTbProfile(args.path);
      await sleep(400);
      const tbWait = mockTbTry(args.primaryPassword ?? null);
      if (tbWait !== null) return { ...mockTbScan(null), waitSecs: tbWait };
      return mockTbScan(args.primaryPassword ?? null);
    }
    case "import_thunderbird_account": {
      mockTbProfile(args.path);
      const tbWait = mockTbTry((args.primaryPassword as string | null) ?? null);
      if (tbWait !== null) throw tbWaitMessage(tbWait);
      const found = mockTbScan((args.primaryPassword as string | null) ?? null).accounts.find((x) => x.key === args.key);
      if (!found) throw "Couldn't find that account in the Thunderbird profile.";
      if (found.status === "alreadyAdded") throw found.note!;
      if (found.status === "unsupported" || found.status === "needsSignInApp") throw found.note!;
      if (found.status === "needsPassword" && !found.oauth && !args.password) throw `Enter the password for ${found.input.email}.`;
      if (found.smtpPasswordMissing && !found.oauth && !args.smtpPassword)
        throw `Enter the outgoing server password for ${found.input.email} (${found.input.smtpUsername} on ${found.input.smtpHost}).`;
      if (args.smtpPassword === "wrong") throw `Couldn't sign in to ${found.input.smtpHost}: authentication failed`;
      if (found.oauth) {
        // The browser round trip, which Cancel sign-in cuts short.
        mockSignInCancelled = false;
        for (let i = 0; i < 30; i++) {
          await sleep(100);
          if (mockSignInCancelled) throw "Sign-in cancelled.";
        }
      } else await sleep(800);
      if (found.key === "account2" && !tbSamRefused) {
        tbSamRefused = true;
        throw "The outgoing server refused the password.";
      }
      const acc = addAccountRecord(found.oauth ? { ...found.input, smtpAuth: "sameAsIncoming", smtpUsername: "" } : found.input, []);
      if (found.oauth)
        acc.auth = { kind: "oauth2", provider: found.oauth, clientId: settings[clientIdKey(found.oauth)], tenant: null, scopes: [] };
      else if (found.input.smtpAuth === "separate") smtpSaved.add(acc.id);
      add(acc.id, "inbox", {
        from: a("OtherLook", "hello@otherlook.test"),
        subject: "Welcome to OtherLook",
        text: `${found.input.email} was imported from Thunderbird. Mail will appear here as it syncs.`,
        age: 60,
        read: false,
      });
      emit({ type: "foldersChanged", accountId: acc.id });
      if (found.hasSignature) addTbSignature(acc.id, found.input.displayName);
      return { ...acc };
    }
    case "repair_thunderbird_outgoing": {
      mockTbProfile(args.path);
      const tbWait = mockTbTry((args.primaryPassword as string | null) ?? null);
      if (tbWait !== null) throw tbWaitMessage(tbWait);
      const found = mockTbScan((args.primaryPassword as string | null) ?? null).accounts.find((x) => x.key === args.key);
      if (!found) throw "That account isn't in the Thunderbird profile any more.";
      const acc = accounts.find((x) => x.id === found.existingAccountId);
      if (found.status !== "alreadyAdded" || !acc) throw `${found.input.email} isn't in OtherLook yet; import it instead.`;
      if (found.smtpPasswordMissing && !args.smtpPassword && !smtpSaved.has(acc.id)) throw "Enter the outgoing server password";
      // Thunderbird's saved password stands in for a typed one, as in the engine: its outgoing
      // one for a separate login, else its incoming one (readable once the profile is unlocked).
      const tbSaved = found.input.smtpAuth === "separate" ? !found.smtpPasswordMissing : args.primaryPassword === "primary";
      mockNewServerCheck(acc, found.input as OutgoingInput, args.smtpPassword || (tbSaved ? "from-thunderbird" : null));
      await sleep(900);
      if (args.smtpPassword === "wrong") throw `Couldn't sign in to ${found.input.smtpHost}: authentication failed`;
      const { smtpHost, smtpPort, smtpSecurity, smtpAuth, smtpUsername } = found.input;
      Object.assign(acc, { smtpHost, smtpPort, smtpSecurity, smtpAuth, smtpUsername: smtpAuth === "separate" ? smtpUsername : "" });
      if (smtpAuth === "separate") smtpSaved.add(acc.id);
      else smtpSaved.delete(acc.id);
      return { ...acc };
    }
    case "update_outgoing": {
      const acc = accounts.find((x) => x.id === args.id);
      if (!acc) throw "That account no longer exists.";
      if (acc.auth?.kind === "oauth2") throw `${acc.email} sends with its sign-in, so its outgoing server is fixed.`;
      const out = args.outgoing as OutgoingInput;
      if (!out.smtpHost.trim()) throw "Enter the outgoing (SMTP) server";
      if (out.smtpAuth === "separate" && !out.smtpUsername.trim()) throw "Enter the outgoing server user name";
      if (out.smtpAuth === "separate" && !args.smtpPassword && !smtpSaved.has(acc.id)) throw "Enter the outgoing server password";
      mockNewServerCheck(acc, out, args.smtpPassword);
      await sleep(900);
      if (!guessHost(out.smtpHost)) throw `Couldn't reach ${out.smtpHost}:${out.smtpPort} (no such host)`;
      if (out.smtpAuth === "separate" && args.smtpPassword === "wrong") throw `Couldn't sign in to ${out.smtpHost}: authentication failed`;
      Object.assign(acc, { ...out, smtpHost: out.smtpHost.trim(), smtpUsername: out.smtpAuth === "separate" ? out.smtpUsername.trim() : "" });
      if (out.smtpAuth === "separate") smtpSaved.add(acc.id);
      else smtpSaved.delete(acc.id);
      return { ...acc };
    }
    case "import_thunderbird_signature": {
      mockTbProfile(args.path);
      const found = mockTbScan("primary").accounts.find((x) => x.key === args.key);
      if (found?.hasSignature) addTbSignature(args.accountId as number, found.input.displayName);
      return null;
    }
    case "list_accounts": {
      // The browser mock keeps the order you chose across reloads, as the real database does.
      try {
        const saved: string[] = JSON.parse(localStorage.getItem(ACCOUNT_ORDER_KEY) ?? "[]");
        const rank = (x: Account) => (saved.includes(x.email) ? saved.indexOf(x.email) : saved.length);
        accounts.sort((x, y) => rank(x) - rank(y));
        accounts.forEach((x, i) => (x.sortOrder = i));
      } catch {
        /* no saved order */
      }
      return accounts.map((x) => ({ ...x }));
    }
    case "test_account": {
      const input = args.input as AccountInput;
      await sleep(900);
      if (!args.password) throw "Enter the password for this account.";
      if (!guessHost(input.imapHost)) throw `Couldn't find the incoming server "${input.imapHost}". Check the IMAP host name.`;
      if (!guessHost(input.smtpHost)) throw `Couldn't find the outgoing server "${input.smtpHost}". Check the SMTP host name.`;
      if (args.password === "wrong")
        throw `The IMAP server rejected the user name or password for ${input.username} (AUTHENTICATIONFAILED).`;
      if (input.smtpAuth === "separate" && !args.smtpPassword) throw "Enter the outgoing server password";
      if (input.smtpAuth === "separate" && args.smtpPassword === "wrong") throw `Couldn't sign in to ${input.smtpHost}: authentication failed`;
      return null;
    }
    case "add_account": {
      const input = args.input as AccountInput;
      await sleep(600);
      await mockCheckCanAdd(accounts.length);
      if (!args.password) throw "Enter the password for this account.";
      if (accounts.some((x) => x.email.toLowerCase() === input.email.toLowerCase()))
        throw `${input.email} has already been added.`;
      if (input.smtpAuth === "separate" && !args.smtpPassword) throw "Enter the outgoing server password";
      const acc = addAccountRecord(input, []);
      if (input.smtpAuth === "separate") smtpSaved.add(acc.id);
      add(acc.id, "inbox", {
        from: a("OtherLook", "hello@otherlook.test"),
        subject: "Welcome to OtherLook",
        text: `Your account ${input.email} is set up. Mail will appear here as it syncs.`,
        age: 60,
        read: false,
      });
      emit({ type: "foldersChanged", accountId: acc.id });
      void runSync(acc.id);
      return { ...acc };
    }
    case "reorder_accounts": {
      const ids = args.ids as number[];
      const rank = (id: number) => (ids.includes(id) ? ids.indexOf(id) : ids.length);
      accounts.sort((x, y) => rank(x.id) - rank(y.id));
      accounts.forEach((x, i) => (x.sortOrder = i));
      localStorage.setItem(ACCOUNT_ORDER_KEY, JSON.stringify(accounts.map((x) => x.email)));
      return null;
    }
    case "remove_account": {
      const id = args.id as number;
      const idx = accounts.findIndex((x) => x.id === id);
      if (idx < 0) throw "That account no longer exists.";
      accounts.splice(idx, 1);
      smtpSaved.delete(id);
      const fids = new Set(folders.filter((f) => f.accountId === id).map((f) => f.id));
      for (let i = folders.length - 1; i >= 0; i--) if (fids.has(folders[i].id)) folders.splice(i, 1);
      for (const [mid, r] of msgs) if (fids.has(r.s.folderId)) msgs.delete(mid);
      emit({ type: "foldersChanged", accountId: id });
      return null;
    }
    case "list_folders":
      return folderCounts();
    case "list_messages":
      return list(args.query as ListQuery);
    case "get_message":
      return detail(args.id as number);
    case "get_thread": {
      const r = msgs.get(args.id as number);
      if (!r) return [];
      return [...msgs.values()]
        .filter((x) => x.s.threadId === r.s.threadId)
        .map((x) => ({ ...x.s }))
        .sort((x, y) => x.date - y.date);
    }
    case "search":
      await sleep(30);
      return searchMessages(args.query as SearchQuery);
    case "sender_counts": {
      const by = new Map<string, { email: string; name: string; date: number; count: number; unread: number }>();
      const inScope = bulkScope(args);
      for (const r of msgs.values()) {
        if (!inScope(r.s)) continue;
        const email = r.s.fromEmail.trim().toLowerCase();
        const e = by.get(email) ?? { email, name: r.s.fromName, date: r.s.date, count: 0, unread: 0 };
        if (r.s.date > e.date) [e.name, e.date] = [r.s.fromName, r.s.date];
        e.count++;
        if (!r.s.isRead) e.unread++;
        by.set(email, e);
      }
      return [...by.values()].map(({ email, name, count, unread }) => ({ email, name, count, unread }));
    }
    case "set_folder_download": {
      const f = folders.find((x) => x.id === args.folderId);
      if (!f) throw "That folder no longer exists.";
      f.notDownloaded = !args.download;
      emit({ type: "foldersChanged", accountId: f.accountId });
      return null;
    }
    case "download_message": {
      const r = msgs.get(args.id as number);
      if (r) r.partial = false;
      return detail(args.id as number);
    }
    case "folder_message_ids": {
      const want = (args.fromEmail as string | null)?.trim().toLowerCase() ?? null;
      const inScope = bulkScope(args);
      return [...msgs.values()]
        .filter((r) => inScope(r.s) && (want == null || r.s.fromEmail.trim().toLowerCase() === want))
        .sort((x, y) => y.s.date - x.s.date || y.s.id - x.s.id)
        .map((r) => r.s.id);
    }
    case "mark_read": {
      const touched = new Set<number>();
      for (const id of args.ids as number[]) {
        const r = msgs.get(id);
        if (r && r.s.isRead !== args.read) {
          r.s.isRead = args.read;
          touched.add(r.s.folderId);
        }
      }
      changed([...touched]);
      return null;
    }
    case "set_flagged": {
      const touched = new Set<number>();
      for (const id of args.ids as number[]) {
        const r = msgs.get(id);
        if (r) {
          r.s.isFlagged = args.flagged;
          touched.add(r.s.folderId);
        }
      }
      changed([...touched]);
      return null;
    }
    case "move_messages": {
      const target = folders.find((f) => f.id === args.folderId);
      if (!target) throw "That folder no longer exists.";
      changed(moveTo(args.ids, () => target));
      return null;
    }
    case "delete_messages":
      changed(
        moveTo(args.ids, (r) => {
          const f = folders.find((x) => x.id === r.s.folderId);
          return f?.role === "trash" ? null : folderOf(r.s.accountId, "trash");
        }),
      );
      return null;
    case "archive_messages":
      changed(moveTo(args.ids, (r) => folderOf(r.s.accountId, "archive")));
      return null;
    case "delete_from_sender": {
      const email = (args.email as string).toLowerCase();
      const ids = [...msgs.values()]
        .filter((r) => r.s.folderId === args.folderId && r.s.fromEmail.toLowerCase() === email)
        .map((r) => r.s.id);
      changed(moveTo(ids, (r) => folderOf(r.s.accountId, "trash")));
      const ruleAcc = folders.find((f) => f.id === args.folderId)?.accountId;
      if (args.alsoFuture && ruleAcc != null && !rules.some((x) => x.accountId === ruleAcc && x.fromEmail === email))
        rules.push({ id: nextRuleId++, accountId: ruleAcc, fromEmail: email, action: "delete" });
      return ids.length;
    }
    case "mark_folder_read": {
      for (const r of msgs.values()) if (r.s.folderId === args.folderId) r.s.isRead = true;
      changed([args.folderId]);
      return null;
    }
    case "create_folder": {
      await sleep(250);
      if (params.has("offline")) throw "You're offline; try again when connected";
      const acc = accounts.find((x) => x.id === args.accountId);
      if (!acc) throw "Couldn't find account. It may have been moved or deleted.";
      const parent = args.parentFolderId == null ? null : folders.find((f) => f.id === args.parentFolderId);
      if (args.parentFolderId != null && !parent) throw "Couldn't find the parent folder. It may have been moved or deleted.";
      if (parent && parent.accountId !== acc.id) throw "The parent folder belongs to another account";
      const name = mockFolderName(args.name);
      const path = parent ? `${parent.path}/${name}` : name;
      if (folders.some((f) => f.accountId === acc.id && f.path.toLowerCase() === path.toLowerCase()))
        throw `A folder named "${name}" already exists there`;
      const f: Folder = { id: nextFolderId++, accountId: acc.id, path, name, delimiter: "/", role: null, unread: 0, total: 0 };
      folders.push(f);
      emit({ type: "foldersChanged", accountId: acc.id });
      return { ...f };
    }
    case "rename_folder": {
      await sleep(250);
      if (params.has("offline")) throw "You're offline; try again when connected";
      const f = mockOrdinaryFolder(args.folderId, "renamed");
      const name = mockFolderName(args.name);
      const cut = f.path.lastIndexOf("/");
      const path = cut > 0 ? `${f.path.slice(0, cut)}/${name}` : name;
      if (path === f.path) return null;
      if (folders.some((x) => x.accountId === f.accountId && x.id !== f.id && x.path.toLowerCase() === path.toLowerCase()))
        throw `A folder named "${name}" already exists there`;
      const old = f.path;
      for (const x of folders)
        if (x.accountId === f.accountId && x.path.startsWith(`${old}/`)) x.path = path + x.path.slice(old.length);
      f.path = path;
      f.name = name;
      emit({ type: "foldersChanged", accountId: f.accountId });
      return null;
    }
    case "delete_folder": {
      await sleep(250);
      if (params.has("offline")) throw "You're offline; try again when connected";
      const f = mockOrdinaryFolder(args.folderId, "deleted");
      if (folders.some((x) => x.accountId === f.accountId && x.path.startsWith(`${f.path}/`)))
        throw `"${f.name}" has subfolders. Delete or move them first.`;
      folders.splice(folders.indexOf(f), 1);
      for (const [mid, r] of msgs) if (r.s.folderId === f.id) msgs.delete(mid);
      emit({ type: "foldersChanged", accountId: f.accountId });
      return null;
    }
    case "sync_now":
      void runSync(args.accountId ?? null);
      return null;
    case "open_composer": {
      const init = resolveCompose(args.context as ComposeContext);
      const key = `mock-${++composeCounter}-${Date.now().toString(36)}`;
      try {
        localStorage.setItem(`otherlook.mock.compose.${key}`, JSON.stringify(init));
      } catch {
        throw "Couldn't open the message window (browser storage is unavailable).";
      }
      const { mobile } = await import("./mobile.svelte");
      if (mobile.inlineCompose) {
        mobile.openCompose(key);
        return null;
      }
      const w = window.open(`${location.pathname}#compose=${key}`, "_blank", "width=980,height=760");
      if (!w) throw "The browser blocked the message window. Allow pop-ups for this page.";
      return null;
    }
    case "compose_init":
      return composeInit(args.key as string);
    case "send_message": {
      const d = args.draft as Draft;
      if (!args.__remote) {
        await sleep(600);
        if (![...d.to, ...d.cc, ...d.bcc].length) throw "Add at least one recipient before sending.";
        if (params.get("failsend") === "1") throw "The outgoing server refused the connection (mock).";
        args.__id = uniqueId();
        broadcast(cmd, args);
      }
      const r = add(d.accountId, "sent", {
        id: args.__id,
        from: ME_FOR(d.accountId),
        to: d.to,
        cc: d.cc,
        subject: d.subject,
        html: d.bodyHtml,
        text: d.bodyText,
        age: 60,
        read: true,
        flagged: false,
      });
      r.s.date = Math.floor(Date.now() / 1000);
      r.inReplyTo = d.inReplyTo;
      r.references = d.references;
      if (d.draftMessageId != null) {
        const old = msgs.get(d.draftMessageId);
        if (old) {
          msgs.delete(d.draftMessageId);
          changed([old.s.folderId]);
        }
      }
      changed([r.s.folderId, ...markAnswered(d.inReplyTo)]);
      return null;
    }
    case "save_draft": {
      const d = args.draft as Draft;
      if (!args.__remote) {
        args.__id = uniqueId();
        broadcast(cmd, args);
      }
      const touched: number[] = [];
      if (d.draftMessageId != null) {
        const old = msgs.get(d.draftMessageId);
        if (old) touched.push(old.s.folderId);
        msgs.delete(d.draftMessageId);
      }
      const r = add(d.accountId, "drafts", {
        id: args.__id,
        from: ME_FOR(d.accountId),
        to: d.to,
        cc: d.cc,
        subject: d.subject || "(no subject)",
        text: d.bodyText,
        html: d.bodyHtml || undefined,
        age: 60,
        read: true,
        draft: true,
        flagged: false,
      });
      r.s.date = Math.floor(Date.now() / 1000);
      r.inReplyTo = d.inReplyTo;
      r.references = d.references;
      changed([...touched, r.s.folderId]);
      return r.s.id;
    }
    case "suggest_addresses": {
      const p = (args.prefix as string).toLowerCase();
      if (!p) return [];
      const seen = new Map<string, Address>();
      for (const r of msgs.values()) {
        for (const ad of [r.from, ...r.to, ...r.cc]) {
          const k = ad.email.toLowerCase();
          if (seen.has(k)) continue;
          if (k.startsWith(p) || (ad.name ?? "").toLowerCase().split(/\s+/).some((w) => w.startsWith(p)))
            seen.set(k, ad);
        }
        if (seen.size >= 8) break;
      }
      return [...seen.values()];
    }
    case "open_attachment": {
      const r = msgs.get(args.messageId);
      console.info("[mock] open_attachment", r?.attachments[args.index]?.filename);
      return null;
    }
    case "save_attachment": {
      const r = msgs.get(args.messageId);
      const name = r?.attachments[args.index]?.filename;
      await sleep(200);
      return name ? `C:\\Users\\Alex\\Downloads\\${name}` : null;
    }
    case "pick_files": {
      await sleep(150);
      const path = SAMPLE_FILES[pickCount++ % SAMPLE_FILES.length];
      return [{ path, name: path.split(/[\\/]/).pop() || path }];
    }
    case "close_composer":
      return null;
    case "notification_permission":
    case "request_notification_permission":
      return "granted";
    case "take_launch_target":
      return null;
    case "open_url": {
      const url = String(args.url ?? "");
      if (!/^(https?:|mailto:)/i.test(url)) throw "Only web and email links can be opened.";
      window.open(url, "_blank", "noopener,noreferrer");
      return null;
    }
    case "list_rules":
      return rules.map((x) => ({ ...x }));
    case "snooze_messages": {
      const until = args.until as number;
      if (until <= Math.floor(Date.now() / 1000)) throw "Choose a time in the future to snooze until.";
      const touched = new Set<number>();
      for (const id of args.ids as number[]) {
        const r = msgs.get(id);
        if (!r) continue;
        const [f, made] = snoozedFolder(r.s.accountId);
        if (made) emit({ type: "foldersChanged", accountId: r.s.accountId });
        touched.add(r.s.folderId);
        r.s.folderId = f.id;
        touched.add(f.id);
        snoozes.set(id, { messageId: id, accountId: r.s.accountId, wakeAt: until, wokenAt: null });
      }
      changed([...touched]);
      return null;
    }
    case "unsnooze_messages": {
      const touched = new Set<number>();
      for (const id of args.ids as number[]) {
        snoozes.delete(id);
        const r = msgs.get(id);
        if (!r || folders.find((f) => f.id === r.s.folderId)?.role !== "snoozed") continue;
        const inbox = folderOf(r.s.accountId, "inbox");
        touched.add(r.s.folderId);
        r.s.folderId = inbox.id;
        touched.add(inbox.id);
      }
      changed([...touched]);
      return null;
    }
    case "list_snoozes":
      return listSnoozes();
    case "schedule_send": {
      const d = args.draft as Draft;
      if (!args.__remote) {
        await sleep(300);
        if (![...d.to, ...d.cc, ...d.bcc].length) throw "Add at least one recipient";
        args.__id = uniqueId();
        broadcast(cmd, args);
      }
      const item: OutboxItem = {
        id: args.__id ?? nextOutboxId++,
        accountId: d.accountId,
        subject: d.subject.trim(),
        toDisplay: [...d.to, ...d.cc].map((x) => x.name ?? x.email).join(", "),
        sendAt: args.sendAt as number,
        createdAt: Math.floor(Date.now() / 1000),
        status: "scheduled",
        attempts: 0,
        lastError: null,
        nextAttempt: null,
      };
      outbox = [...outbox, item].sort((x, y) => x.sendAt - y.sendAt);
      if (d.draftMessageId != null) {
        const old = msgs.get(d.draftMessageId);
        if (old) {
          msgs.delete(d.draftMessageId);
          changed([old.s.folderId]);
        }
      }
      emitOutbox();
      return { ...item };
    }
    case "list_outbox":
      return outbox.map((o) => ({ ...o })).sort((x, y) => x.sendAt - y.sendAt);
    case "send_scheduled_now": {
      const o = outbox.find((x) => x.id === args.id);
      if (!o) throw "Couldn't find that message in the Outbox. It may have been sent already.";
      if (o.status === "sending") throw `"${o.subject}" is being sent right now, so it can't be changed.`;
      Object.assign(o, { status: "scheduled", sendAt: Math.floor(Date.now() / 1000), lastError: null, attempts: 0, nextAttempt: null });
      mockDeliver(o);
      return null;
    }
    case "cancel_scheduled": {
      const o = outbox.find((x) => x.id === args.id);
      if (o?.status === "sending") throw `"${o.subject}" is being sent right now, so it can't be changed.`;
      outbox = outbox.filter((x) => x.id !== args.id);
      emitOutbox();
      return null;
    }
    case "edit_scheduled": {
      const o = outbox.find((x) => x.id === args.id);
      if (!o) throw "Couldn't find that message in the Outbox. It may have been sent already.";
      if (o.status === "sending") throw `"${o.subject}" is being sent right now, so it can't be changed.`;
      outbox = outbox.filter((x) => x.id !== o.id);
      const r = add(o.accountId, "drafts", {
        from: ME_FOR(o.accountId),
        to: o.toDisplay.split(", ").map((n) => ({ name: n, email: `${n.toLowerCase().replace(/[^a-z]+/g, ".")}@example.com` })),
        subject: o.subject,
        text: "",
        age: 60,
        read: true,
        draft: true,
        flagged: false,
      });
      changed([r.s.folderId]);
      emitOutbox();
      return handle("open_composer", { context: { kind: "editDraft", messageId: r.s.id } });
    }
    case "delete_rule":
      rules = rules.filter((x) => x.id !== args.id);
      return null;
    case "get_settings":
      return { ...settings };
    case "set_setting":
      settings[args.key] = args.value;
      try {
        localStorage.setItem(SETTINGS_KEY, JSON.stringify(settings));
      } catch {
        /* ignore */
      }
      return null;
    case "list_signatures":
      return signatures.map((x) => ({ ...x }));
    case "save_signature": {
      const s = { ...(args.signature as Signature) };
      if (s.id == null) s.id = nextSigId++;
      if (s.defaultNew) signatures.forEach((x) => x.accountId === s.accountId && (x.defaultNew = false));
      if (s.defaultReply) signatures.forEach((x) => x.accountId === s.accountId && (x.defaultReply = false));
      signatures = [...signatures.filter((x) => x.id !== s.id), s].sort((x, y) => x.id! - y.id!);
      return s.id;
    }
    case "delete_signature":
      signatures = signatures.filter((x) => x.id !== args.id);
      return null;
    case "list_templates":
      return templates.map((x) => ({ ...x }));
    case "save_template": {
      const t = { ...(args.template as Template) };
      if (t.id == null) t.id = nextTplId++;
      templates = [...templates.filter((x) => x.id !== t.id), t].sort((x, y) => x.id! - y.id!);
      return t.id;
    }
    case "delete_template":
      templates = templates.filter((x) => x.id !== args.id);
      return null;
    default: {
      const { mockSyncInvoke } = await import("./mock-sync");
      const r = await mockSyncInvoke(cmd, args);
      if (r !== undefined) return r;
      const { mockPlusInvoke } = await import("./mock-plus");
      const p = await mockPlusInvoke(cmd, args);
      if (p !== undefined) return p;
      throw `Unknown command: ${cmd}`;
    }
  }
}

function ME_FOR(accountId: number): Address {
  const acc = accounts.find((x) => x.id === accountId);
  return acc ? { name: acc.displayName, email: acc.email } : ME.ow;
}

const SAMPLE_FILES = [
  "C:\\Users\\Alex\\Documents\\Samples\\sample-document.pdf",
  "C:\\Users\\Alex\\Pictures\\example-image.png",
  "C:\\Users\\Alex\\Documents\\Samples\\example-invoice-INV-0042.docx",
  "C:\\Users\\Alex\\Documents\\Samples\\sample-figures.xlsx",
];
let pickCount = 0;

// ---- Cross-window sync (mock only) -----------------------------------------------------

const channel = typeof BroadcastChannel !== "undefined" ? new BroadcastChannel("otherlook-mock") : null;
channel?.addEventListener("message", (e: MessageEvent<{ cmd: string; args: Record<string, unknown> }>) => {
  void handle(e.data.cmd, { ...e.data.args, __remote: true }).catch(() => {});
});
function broadcast(cmd: string, args: Record<string, unknown>) {
  try {
    channel?.postMessage({ cmd, args: JSON.parse(JSON.stringify(args)) });
  } catch {
    /* the other windows just won't see it */
  }
}
/** Ids for mail made in one window and mirrored in the others (clear of seeded ids). */
const uniqueId = () => 50_000_000 + Math.floor(Math.random() * 900_000_000);

// ---- Compose resolution (what the engine's compose_init does) -------------------------

const escH = (t: string) => t.replace(/[&<>"]/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;" })[c]!);
const who = (x: Address) => (x.name ? `${escH(x.name)} &lt;${escH(x.email)}&gt;` : escH(x.email));

function textHtml(text: string) {
  return text
    .split("\n")
    .map((l) => (l ? `<div>${escH(l)}</div>` : "<div><br></div>"))
    .join("");
}

/** "Monday, 2 November 2026 01:37", as Outlook writes it in the quote header. */
function sentLine(unix: number) {
  const d = new Date(unix * 1000);
  const weekday = d.toLocaleDateString("en-GB", { weekday: "long" });
  const month = d.toLocaleDateString("en-GB", { month: "long" });
  const hm = `${String(d.getHours()).padStart(2, "0")}:${String(d.getMinutes()).padStart(2, "0")}`;
  return `${weekday}, ${d.getDate()} ${month} ${d.getFullYear()} ${hm}`;
}

function quoteBlock(r: Rec) {
  const rows = [
    `<b>From:</b> ${who(r.from)}`,
    `<b>Sent:</b> ${sentLine(r.s.date)}`,
    `<b>To:</b> ${r.to.map(who).join("; ")}`,
    ...(r.cc.length ? [`<b>Cc:</b> ${r.cc.map(who).join("; ")}`] : []),
    `<b>Subject:</b> ${escH(r.s.subject)}`,
  ];
  const original = r.bodyHtml ?? textHtml(r.bodyText);
  return `<div style="border-top:1px solid #E1E1E1;padding-top:3pt">${rows.join("<br>")}</div><div><br></div>${original}`;
}

function prefixed(prefix: "RE" | "FW", subject: string) {
  const re = prefix === "RE" ? /^\s*re\s*:/i : /^\s*(fw|fwd)\s*:/i;
  return re.test(subject) ? subject.trim() : `${prefix}: ${subject.trim()}`;
}

/** Canned contexts for opening the composer straight from a URL (screenshots). */
function demoContext(kind: string): ComposeContext {
  const all = [...msgs.values()];
  const pick =
    all.find((r) => r.s.subject.includes("Demo thread: example project notes") && r.attachments.length && r.from.email === "alex@example.org") ??
    all.find((r) => r.attachments.length) ??
    all[0];
  switch (kind) {
    case "reply":
      return { kind: "reply", messageId: pick.s.id, all: false };
    case "replyall":
      return { kind: "reply", messageId: pick.s.id, all: true };
    case "forward":
      return { kind: "forward", messageId: pick.s.id };
    case "draft": {
      const d = [...msgs.values()].find((r) => r.s.isDraft);
      if (d) return { kind: "editDraft", messageId: d.s.id };
      return { kind: "new", accountId: accIds.ow, to: [] };
    }
    default:
      return { kind: "new", accountId: accIds.ow, to: [] };
  }
}

function composeInit(key: string): ComposeInit {
  let raw: string | null = null;
  try {
    raw = localStorage.getItem(`otherlook.mock.compose.${key}`);
  } catch {
    /* ignore */
  }
  if (raw) return JSON.parse(raw) as ComposeInit;
  if (key.startsWith("demo-")) return resolveCompose(demoContext(key.slice(5)));
  throw "This message window has expired. Close it and open the message again.";
}

/** Resolve a context into a prefilled draft, as Outlook would: RE:/FW: without doubling,
 *  reply to the sender (Reply-To if set), reply all adds To + Cc minus our own address,
 *  forwards carry the attachments, and both quote the original under a header block. */
function resolveCompose(ctx: ComposeContext): ComposeInit {
  const first = accounts[0]?.id ?? 0;
  const draft: Draft = {
    accountId: first,
    to: [],
    cc: [],
    bcc: [],
    subject: "",
    bodyHtml: "",
    bodyText: "",
    inReplyTo: null,
    references: [],
    attachments: [],
    forwardedAttachments: [],
    draftMessageId: null,
  };
  let isReply = false;
  if (ctx.kind === "new") {
    draft.accountId = ctx.accountId ?? first;
    draft.to = ctx.to;
  } else if (ctx.kind === "newWithBcc") {
    draft.accountId = ctx.accountId ?? first;
    draft.to = ctx.to;
    draft.bcc = ctx.bcc;
  } else {
    const r = msgs.get(ctx.messageId);
    if (!r) throw "That message no longer exists. It may have been moved or deleted on another device.";
    draft.accountId = r.s.accountId;
    const me = ME_FOR(r.s.accountId).email.toLowerCase();
    if (ctx.kind === "editDraft") {
      draft.to = r.to;
      draft.cc = r.cc;
      draft.subject = r.s.subject === "(no subject)" ? "" : r.s.subject;
      draft.bodyHtml = r.bodyHtml ?? textHtml(r.bodyText);
      draft.bodyText = r.bodyText;
      draft.inReplyTo = r.inReplyTo;
      draft.references = r.references;
      draft.draftMessageId = r.s.id;
    } else if (ctx.kind === "reply") {
      isReply = true;
      draft.subject = prefixed("RE", r.s.subject);
      const seen = new Set<string>([me]);
      const keep = (list: Address[]) =>
        list.filter((x) => {
          const k = x.email.toLowerCase();
          if (seen.has(k)) return false;
          seen.add(k);
          return true;
        });
      // Replying to your own sent mail goes back to its recipients, as Outlook does.
      const fromMe = r.from.email.toLowerCase() === me;
      draft.to = fromMe ? keep(r.to) : keep(r.replyTo.length ? r.replyTo : [r.from]);
      if (ctx.all) {
        if (!fromMe) draft.to = [...draft.to, ...keep(r.to)];
        draft.cc = keep(r.cc);
      }
      draft.inReplyTo = r.messageId;
      draft.references = [...r.references, r.messageId];
      draft.bodyHtml = quoteBlock(r);
    } else {
      isReply = true;
      draft.subject = prefixed("FW", r.s.subject);
      draft.forwardedAttachments = r.attachments.filter((x) => !x.inline).map((x) => [r.s.id, x.index] as [number, number]);
      draft.bodyHtml = quoteBlock(r);
    }
  }
  return { draft, accounts: accounts.map((x) => ({ ...x })), isReply };
}

// ---------------------------------------------------------------------------------------
// Public API (used by api.ts outside Tauri)

/** The Plus gate on adding a mail account (see plus_commands.rs). */
async function mockCheckCanAdd(count: number) {
  const { mockPlusView } = await import("./mock-plus");
  const v = mockPlusView();
  if (count >= v.freeMailAccounts && !v.isPlus)
    throw `OtherLook Plus is needed for more than ${v.freeMailAccounts} mail accounts. Add your Plus key in File > OtherLook Plus.`;
}

export async function mockInvoke<T>(cmd: string, args: Record<string, unknown> = {}): Promise<T> {
  // A tick of latency so the UI's optimistic paths are exercised like the real thing.
  await Promise.resolve();
  try {
    return (await handle(cmd, args as Record<string, any>)) as T;
  } catch (e) {
    // Tauri rejects with the error string from Rust; mimic that.
    throw typeof e === "string" ? e : e instanceof Error ? e.message : String(e);
  }
}

let started = false;
export function mockListen(handler: (e: EngineEvent) => void): () => void {
  listeners.add(handler);
  if (!started) {
    started = true;
    // Initial state: a short sync after start-up, then the odd new message.
    for (const acc of accounts) {
      const st: SyncState = { state: "idle", lastSync: NOW - 300 };
      emit({ type: "syncStatus", accountId: acc.id, status: st });
    }
    setTimeout(() => void runSync(null), 400);
    if (!params.has("still")) setInterval(newMailTick, 150_000);
    setInterval(scheduleTick, 1000);
  }
  return () => listeners.delete(handler);
}

/** For the dev console: how many messages arrived since load. */
export const mockStats = () => ({ messages: msgs.size, arrivals });
