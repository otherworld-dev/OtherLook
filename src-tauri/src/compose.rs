//! Turns a [`ComposeContext`] (new, reply, reply all, forward, edit draft) into the
//! prefilled draft a composer window starts from.

use chrono::{DateTime, TimeZone};
use otherlook_engine::{
    mime, Account, Address, ComposeContext, ComposeInit, Draft, Error, FolderRole, MessageDetail, Result, Store,
};

/// Resolves a compose context against the store. Dates in the quoted header use `tz`
/// (the machine's local zone in the app; fixed in tests).
pub fn resolve<Tz: TimeZone>(store: &Store, context: &ComposeContext, tz: &Tz) -> Result<ComposeInit>
where
    Tz::Offset: std::fmt::Display,
{
    let accounts = store.list_accounts()?;
    if accounts.is_empty() {
        return Err(Error::Invalid("Add an email account before writing a message.".into()));
    }
    let (draft, is_reply) = match context {
        ComposeContext::New { account_id, to } => {
            let account_id = account_id
                .filter(|id| accounts.iter().any(|a| a.id == *id))
                .unwrap_or(accounts[0].id);
            (Draft { account_id, to: to.clone(), ..Draft::default() }, false)
        }
        ComposeContext::NewWithBcc { account_id, to, bcc } => {
            let account_id = account_id
                .filter(|id| accounts.iter().any(|a| a.id == *id))
                .unwrap_or(accounts[0].id);
            (Draft { account_id, to: to.clone(), bcc: bcc.clone(), ..Draft::default() }, false)
        }
        ComposeContext::Reply { message_id, all } => {
            let m = store.get_message(*message_id)?;
            let account = account_of(&accounts, &m)?;
            let sent_by_me = store
                .get_folder(m.summary.folder_id)
                .map(|f| f.role == Some(FolderRole::Sent))
                .unwrap_or(false)
                || same_email(&m.from.email, &account.email);
            (reply_draft(&m, account, *all, sent_by_me, tz), true)
        }
        ComposeContext::Forward { message_id } => {
            let m = store.get_message(*message_id)?;
            let account = account_of(&accounts, &m)?;
            (forward_draft(&m, account, tz), true)
        }
        ComposeContext::EditDraft { message_id } => {
            let m = store.get_message(*message_id)?;
            // Bcc isn't in the summary; drafts keep it in their raw bytes.
            let bcc = store.get_raw(*message_id).map(|raw| mime::bcc_of(&raw)).unwrap_or_default();
            (edit_draft(&m, bcc), false)
        }
    };
    Ok(ComposeInit { draft, accounts, is_reply })
}

fn account_of<'a>(accounts: &'a [Account], m: &MessageDetail) -> Result<&'a Account> {
    accounts
        .iter()
        .find(|a| a.id == m.summary.account_id)
        .ok_or_else(|| Error::NotFound(format!("account {}", m.summary.account_id)))
}

fn same_email(a: &str, b: &str) -> bool {
    a.trim().eq_ignore_ascii_case(b.trim())
}

/// Appends `add` to `list`, skipping empty addresses, `own` and anything already present.
fn push_unique(list: &mut Vec<Address>, add: &[Address], own: &str) {
    for a in add {
        let email = a.email.trim();
        if email.is_empty() || same_email(email, own) || list.iter().any(|x| same_email(&x.email, email)) {
            continue;
        }
        list.push(a.clone());
    }
}

fn reply_draft<Tz: TimeZone>(m: &MessageDetail, account: &Account, all: bool, sent_by_me: bool, tz: &Tz) -> Draft
where
    Tz::Offset: std::fmt::Display,
{
    let own = account.email.as_str();
    let mut to: Vec<Address> = Vec::new();
    let mut cc: Vec<Address> = Vec::new();
    if sent_by_me {
        // Replying to something I sent: it goes back to the people I sent it to.
        push_unique(&mut to, &m.to, own);
        if all {
            push_unique(&mut cc, &m.cc, own);
        }
    } else {
        let primary = if m.reply_to.is_empty() { std::slice::from_ref(&m.from) } else { &m.reply_to[..] };
        // The sender stays even if it is (an alias of) me; only the extra people drop me.
        for a in primary {
            if !a.email.trim().is_empty() && !to.iter().any(|x| same_email(&x.email, &a.email)) {
                to.push(a.clone());
            }
        }
        if all {
            let mut others = m.to.clone();
            others.extend(m.cc.iter().cloned());
            let mut seen = to.clone();
            for a in &others {
                let email = a.email.trim();
                if email.is_empty() || same_email(email, own) || seen.iter().any(|x| same_email(&x.email, email)) {
                    continue;
                }
                seen.push(a.clone());
                cc.push(a.clone());
            }
        }
    }
    if to.is_empty() {
        // e.g. a note to myself: reply to the sender rather than nobody.
        to.push(m.from.clone());
    }
    let mut references = m.references.clone();
    if let Some(id) = &m.message_id {
        if !references.contains(id) {
            references.push(id.clone());
        }
    }
    Draft {
        account_id: account.id,
        to,
        cc,
        subject: prefixed("RE: ", &m.summary.subject, &["re:", "aw:", "sv:"]),
        body_html: quoted_body(m, tz),
        in_reply_to: m.message_id.clone(),
        references,
        ..Draft::default()
    }
}

fn forward_draft<Tz: TimeZone>(m: &MessageDetail, account: &Account, tz: &Tz) -> Draft
where
    Tz::Offset: std::fmt::Display,
{
    Draft {
        account_id: account.id,
        subject: prefixed("FW: ", &m.summary.subject, &["fw:", "fwd:"]),
        body_html: quoted_body(m, tz),
        forwarded_attachments: m
            .attachments
            .iter()
            .filter(|a| !a.inline)
            .map(|a| (m.summary.id, a.index))
            .collect(),
        ..Draft::default()
    }
}

fn edit_draft(m: &MessageDetail, bcc: Vec<Address>) -> Draft {
    let body_html = match &m.body_html {
        Some(h) => h.clone(),
        None if m.body_text.is_empty() => String::new(),
        None => text_div(&m.body_text),
    };
    Draft {
        account_id: m.summary.account_id,
        to: m.to.clone(),
        cc: m.cc.clone(),
        bcc,
        subject: m.summary.subject.clone(),
        body_html,
        body_text: m.body_text.clone(),
        in_reply_to: m.in_reply_to.clone(),
        references: m.references.clone(),
        attachments: Vec::new(),
        // The draft's own attachments come along so saving or sending keeps them.
        forwarded_attachments: m
            .attachments
            .iter()
            .filter(|a| !a.inline)
            .map(|a| (m.summary.id, a.index))
            .collect(),
        draft_message_id: Some(m.summary.id),
    }
}

/// `prefix` + subject, with one existing reply/forward prefix (any of `strip`,
/// case-insensitive) removed so it doesn't double up.
pub fn prefixed(prefix: &str, subject: &str, strip: &[&str]) -> String {
    let s = subject.trim();
    let lower = s.to_lowercase();
    let rest = strip
        .iter()
        .find(|p| lower.starts_with(*p))
        .map(|p| s[p.len()..].trim_start())
        .unwrap_or(s);
    format!("{prefix}{rest}")
}

pub fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

/// "Name <email>" or just the email, escaped.
fn addr_html(a: &Address) -> String {
    match a.name.as_deref().map(str::trim).filter(|n| !n.is_empty()) {
        Some(n) => format!("{} &lt;{}&gt;", escape(n), escape(a.email.trim())),
        None => escape(a.email.trim()),
    }
}

fn addr_list_html(list: &[Address]) -> String {
    list.iter().map(addr_html).collect::<Vec<_>>().join("; ")
}

/// Outlook's long date: "Monday, 2 November 2026 01:37".
pub fn long_date<Tz: TimeZone>(unix: i64, tz: &Tz) -> String
where
    Tz::Offset: std::fmt::Display,
{
    match DateTime::from_timestamp(unix, 0) {
        Some(utc) => utc.with_timezone(tz).format("%A, %-d %B %Y %H:%M").to_string(),
        None => String::new(),
    }
}

fn text_div(text: &str) -> String {
    format!("<div style=\"white-space:pre-wrap\">{}</div>", escape(text))
}

/// The Outlook-style header block, then the original body. The composer puts the blank
/// lines and the signature above it.
fn quoted_body<Tz: TimeZone>(m: &MessageDetail, tz: &Tz) -> String
where
    Tz::Offset: std::fmt::Display,
{
    let mut header = format!(
        "<p><b>From:</b> {}<br><b>Sent:</b> {}<br><b>To:</b> {}",
        addr_html(&m.from),
        escape(&long_date(m.summary.date, tz)),
        addr_list_html(&m.to)
    );
    if !m.cc.is_empty() {
        header.push_str(&format!("<br><b>Cc:</b> {}", addr_list_html(&m.cc)));
    }
    header.push_str(&format!("<br><b>Subject:</b> {}</p>", escape(&m.summary.subject)));
    let mut original = match &m.body_html {
        Some(h) => h.clone(),
        None => text_div(&m.body_text),
    };
    // Sync cut the text short and the rest couldn't be fetched (offline): say so rather
    // than pass the cut text off as the whole message.
    if m.truncated {
        original.push_str(&format!("<p>{}</p>", escape(NOT_ALL_DOWNLOADED)));
    }
    format!(
        "<div style=\"border:none;border-top:solid #E1E1E1 1.0pt;padding:3.0pt 0cm 0cm 0cm\">{header}</div>{original}"
    )
}

/// The line that ends a quote of a message whose text was cut short when it was synced.
pub const NOT_ALL_DOWNLOADED: &str = "[The rest of this message hadn't been downloaded]";

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use otherlook_engine::{AccountInput, NewMessage, Security};

    fn input(email: &str) -> AccountInput {
        AccountInput {
            name: "Work".into(),
            email: email.into(),
            display_name: "Quinn Sample".into(),
            username: email.into(),
            imap_host: "imap.example.com".into(),
            imap_port: 993,
            imap_security: Security::Tls,
            smtp_host: "smtp.example.com".into(),
            smtp_port: 465,
            smtp_security: Security::Tls,
            smtp_auth: otherlook_engine::SmtpAuth::SameAsIncoming,
            smtp_username: String::new(),
            accept_invalid_certs: false,
            color: None,
        }
    }

    struct Fx {
        store: Store,
        account: i64,
        inbox: i64,
        sent: i64,
        drafts: i64,
    }

    fn fx() -> Fx {
        let store = Store::open_in_memory().unwrap();
        let account = store.insert_account(&input("quinn@example.com")).unwrap().id;
        let inbox = store.upsert_folder(account, "INBOX", "Inbox", Some("/"), Some(FolderRole::Inbox)).unwrap();
        let sent = store.upsert_folder(account, "Sent", "Sent", Some("/"), Some(FolderRole::Sent)).unwrap();
        let drafts = store.upsert_folder(account, "Drafts", "Drafts", Some("/"), Some(FolderRole::Drafts)).unwrap();
        Fx { store, account, inbox, sent, drafts }
    }

    fn add(f: &Fx, folder: i64, uid: u32, raw: &str) -> i64 {
        let raw = raw.replace('\n', "\r\n").into_bytes();
        f.store
            .upsert_message(&NewMessage {
                account_id: f.account,
                folder_id: folder,
                uid: Some(uid),
                is_read: true,
                is_flagged: false,
                is_draft: folder == f.drafts,
                is_answered: false,
                size: raw.len() as u32,
                internal_date: 0,
                parsed: mime::parse(&raw),
                raw,
            })
            .unwrap()
    }

    /// A reply or forward to a message whose text sync cut short (and couldn't fetch the
    /// rest of) quotes what's there and says the rest is missing; a whole one doesn't.
    #[test]
    fn quote_of_cut_text_says_so() {
        let f = fx();
        let id = add(&f, f.inbox, 1, INCOMING);
        let mut m = f.store.get_message(id).unwrap();
        assert!(!quoted_body(&m, &Utc).contains("hadn&#39;t been downloaded"));
        m.truncated = true;
        let quote = quoted_body(&m, &Utc);
        assert!(quote.contains("Numbers attached &amp; checked."), "{quote}");
        assert!(quote.ends_with("<p>[The rest of this message hadn&#39;t been downloaded]</p>"), "{quote}");
        m.body_html = Some("<p>The start of a long message</p>".into());
        assert!(quoted_body(&m, &Utc).ends_with("<p>The start of a long message</p><p>[The rest of this message hadn&#39;t been downloaded]</p>"));
    }

    const INCOMING: &str = "From: Bob Smith <bob@example.org>
To: Quinn Sample <QUINN@example.com>, Carol <carol@example.org>
Cc: dave@example.org, bob@example.org
Subject: Re: Budget <draft>
Date: Mon, 02 Nov 2026 01:37:00 +0000
Message-ID: <orig@example.org>
References: <first@example.org>
Content-Type: text/plain; charset=utf-8

Numbers attached & checked.
";

    fn resolve_utc(f: &Fx, c: ComposeContext) -> ComposeInit {
        resolve(&f.store, &c, &Utc).unwrap()
    }

    fn emails(l: &[Address]) -> Vec<String> {
        l.iter().map(|a| a.email.to_lowercase()).collect()
    }

    #[test]
    fn compose_new_uses_given_or_first_account() {
        let f = fx();
        let to = vec![Address { name: None, email: "x@y.example".into() }];
        let init = resolve_utc(&f, ComposeContext::New { account_id: None, to: to.clone() });
        assert_eq!(init.draft.account_id, f.account);
        assert_eq!(emails(&init.draft.to), vec!["x@y.example"]);
        assert!(!init.is_reply);
        assert_eq!(init.accounts.len(), 1);
        let init = resolve_utc(&f, ComposeContext::New { account_id: Some(999), to });
        assert_eq!(init.draft.account_id, f.account, "unknown account falls back to the first");
    }

    #[test]
    fn compose_reply_to_inline_picture_sends_it_as_a_cid_part() {
        use base64::Engine as _;
        let f = fx();
        // A message with a picture shown inline (multipart/related, Content-ID).
        let picture: Vec<u8> = b"\x89PNG\r\n\x1a\n".iter().copied().chain((0..400u32).map(|i| (i * 31) as u8)).collect();
        let original = Draft {
            to: vec![Address { name: None, email: "quinn@example.com".into() }],
            subject: "Sample picture".into(),
            body_html: format!(
                "<p>Sample picture:</p><img src=\"data:image/png;base64,{}\">",
                base64::engine::general_purpose::STANDARD.encode(&picture)
            ),
            ..Draft::default()
        };
        let sam = Address { name: Some("Sam Sample".into()), email: "sam@example.org".into() };
        let raw = mime::build(&original, &sam, &[]).unwrap();
        let id = add(&f, f.inbox, 7, &String::from_utf8(raw).unwrap().replace("\r\n", "\n"));

        // The reply quotes it (the picture as a data: URI, as the reading pane shows it) ...
        let init = resolve_utc(&f, ComposeContext::Reply { message_id: id, all: false });
        assert!(init.draft.body_html.contains("data:image/png;base64,"), "{}", init.draft.body_html);
        // ... and goes out with it as an inline part: multipart/related, a Content-ID, cid:.
        let me = Address { name: None, email: "quinn@example.com".into() };
        let out = mime::build_with_originals(&init.draft, &me, &[], &[], false).unwrap();
        let text = String::from_utf8_lossy(&out).to_string();
        assert!(text.to_ascii_lowercase().contains("multipart/related"), "{text}");
        let back = mime::parse(&out);
        let html = back.body_html.clone().unwrap();
        assert!(!html.contains("data:"), "{html}");
        let inline: Vec<_> = back.attachments.iter().filter(|a| a.inline).collect();
        assert_eq!(inline.len(), 1, "{:?}", back.attachments);
        let cid = inline[0].content_id.clone().unwrap();
        assert!(html.contains(&format!("cid:{cid}")), "{html}");
        assert_eq!(mime::attachment(&out, inline[0].index).unwrap().1, picture);
    }

    #[test]
    fn compose_new_with_bcc_fills_both() {
        let f = fx();
        let to = vec![Address { name: None, email: "me@y.example".into() }];
        let bcc = vec![Address { name: Some("A".into()), email: "a@y.example".into() }, Address { name: None, email: "b@y.example".into() }];
        let init = resolve_utc(&f, ComposeContext::NewWithBcc { account_id: None, to, bcc });
        assert_eq!(init.draft.account_id, f.account);
        assert_eq!(emails(&init.draft.to), vec!["me@y.example"]);
        assert_eq!(emails(&init.draft.bcc), vec!["a@y.example", "b@y.example"]);
        assert!(!init.is_reply);
    }

    #[test]
    fn compose_without_accounts_is_refused() {
        let s = Store::open_in_memory().unwrap();
        let err = resolve(&s, &ComposeContext::New { account_id: None, to: vec![] }, &Utc).unwrap_err();
        assert!(err.to_string().contains("Add an email account"));
    }

    #[test]
    fn compose_reply_goes_to_sender_with_threading_and_quote() {
        let f = fx();
        let id = add(&f, f.inbox, 1, INCOMING);
        let init = resolve_utc(&f, ComposeContext::Reply { message_id: id, all: false });
        let d = &init.draft;
        assert!(init.is_reply);
        assert_eq!(d.account_id, f.account);
        assert_eq!(emails(&d.to), vec!["bob@example.org"]);
        assert!(d.cc.is_empty());
        assert_eq!(d.subject, "RE: Budget <draft>");
        assert_eq!(d.in_reply_to.as_deref(), Some("orig@example.org"));
        assert_eq!(d.references, vec!["first@example.org", "orig@example.org"]);
        assert!(d.body_html.starts_with("<div style=\"border:none;border-top:solid #E1E1E1 1.0pt;padding:3.0pt 0cm 0cm 0cm\">"));
        assert!(d.body_html.contains("<b>From:</b> Bob Smith &lt;bob@example.org&gt;"), "{}", d.body_html);
        assert!(d.body_html.contains("<b>Sent:</b> Monday, 2 November 2026 01:37"), "{}", d.body_html);
        assert!(d.body_html.contains("<b>To:</b> Quinn Sample &lt;QUINN@example.com&gt;; Carol &lt;carol@example.org&gt;"));
        assert!(d.body_html.contains("<b>Cc:</b> dave@example.org; bob@example.org"));
        assert!(d.body_html.contains("<b>Subject:</b> Re: Budget &lt;draft&gt;</p></div>"));
        assert!(d.body_html.contains("white-space:pre-wrap\">Numbers attached &amp; checked."), "{}", d.body_html);
    }

    #[test]
    fn compose_reply_all_adds_others_but_not_me_or_duplicates() {
        let f = fx();
        let id = add(&f, f.inbox, 1, INCOMING);
        let d = resolve_utc(&f, ComposeContext::Reply { message_id: id, all: true }).draft;
        assert_eq!(emails(&d.to), vec!["bob@example.org"]);
        assert_eq!(emails(&d.cc), vec!["carol@example.org", "dave@example.org"]);
    }

    #[test]
    fn compose_reply_prefers_reply_to() {
        let f = fx();
        let raw = INCOMING.replace("Subject:", "Reply-To: List <list@example.org>\nSubject:");
        let id = add(&f, f.inbox, 1, &raw);
        let d = resolve_utc(&f, ComposeContext::Reply { message_id: id, all: false }).draft;
        assert_eq!(emails(&d.to), vec!["list@example.org"]);
    }

    #[test]
    fn compose_reply_to_my_own_sent_mail_goes_to_original_recipients() {
        let f = fx();
        let raw = "From: Quinn Sample <quinn@example.com>
To: Bob <bob@example.org>
Cc: carol@example.org, quinn@example.com
Subject: RE: Plans
Date: Mon, 02 Nov 2026 01:37:00 +0000
Message-ID: <mine@example.com>
Content-Type: text/html; charset=utf-8

<p>Hello</p>
";
        let id = add(&f, f.sent, 1, raw);
        let d = resolve_utc(&f, ComposeContext::Reply { message_id: id, all: false }).draft;
        assert_eq!(emails(&d.to), vec!["bob@example.org"]);
        assert!(d.cc.is_empty());
        assert_eq!(d.subject, "RE: Plans", "existing RE: isn't doubled");
        let d = resolve_utc(&f, ComposeContext::Reply { message_id: id, all: true }).draft;
        assert_eq!(emails(&d.to), vec!["bob@example.org"]);
        assert_eq!(emails(&d.cc), vec!["carol@example.org"]);
        assert!(d.body_html.ends_with("<p>Hello</p>") || d.body_html.contains("<p>Hello</p>"));
    }

    #[test]
    fn compose_forward_carries_attachments_and_no_recipients() {
        let f = fx();
        let raw = "From: Bob <bob@example.org>
To: quinn@example.com
Subject: Fwd: Report
Date: Mon, 02 Nov 2026 01:37:00 +0000
Message-ID: <rep@example.org>
MIME-Version: 1.0
Content-Type: multipart/mixed; boundary=\"b1\"

--b1
Content-Type: text/plain; charset=utf-8

See attached.
--b1
Content-Type: application/pdf; name=\"report.pdf\"
Content-Disposition: attachment; filename=\"report.pdf\"
Content-Transfer-Encoding: base64

JVBERi0xLjQK
--b1--
";
        let id = add(&f, f.inbox, 1, raw);
        let init = resolve_utc(&f, ComposeContext::Forward { message_id: id });
        assert!(init.is_reply);
        let d = init.draft;
        assert!(d.to.is_empty() && d.cc.is_empty());
        assert_eq!(d.subject, "FW: Report");
        assert_eq!(d.forwarded_attachments, vec![(id, 0)]);
        assert!(d.in_reply_to.is_none());
        assert!(d.body_html.contains("<b>Subject:</b> Fwd: Report"));
    }

    #[test]
    fn compose_edit_draft_loads_fields() {
        let f = fx();
        let raw = "From: Quinn Sample <quinn@example.com>
To: Bob <bob@example.org>
Cc: carol@example.org
Subject: Half written
Date: Mon, 02 Nov 2026 01:37:00 +0000
Message-ID: <d1@example.com>
In-Reply-To: <orig@example.org>
References: <orig@example.org>
Content-Type: text/html; charset=utf-8

<p>Draft body</p>
";
        let id = add(&f, f.drafts, 1, raw);
        let init = resolve_utc(&f, ComposeContext::EditDraft { message_id: id });
        assert!(!init.is_reply);
        let d = init.draft;
        assert_eq!(d.draft_message_id, Some(id));
        assert_eq!(emails(&d.to), vec!["bob@example.org"]);
        assert_eq!(emails(&d.cc), vec!["carol@example.org"]);
        assert_eq!(d.subject, "Half written");
        assert!(d.body_html.contains("Draft body"));
        assert_eq!(d.in_reply_to.as_deref(), Some("orig@example.org"));
        assert_eq!(d.references, vec!["orig@example.org"]);
    }

    #[test]
    fn compose_edit_draft_keeps_bcc() {
        let f = fx();
        let d = Draft {
            account_id: f.account,
            to: vec![Address { name: None, email: "bob@example.org".into() }],
            bcc: vec![Address { name: Some("Quiet".into()), email: "quiet@example.org".into() }],
            subject: "With Bcc".into(),
            body_html: "<p>x</p>".into(),
            ..Draft::default()
        };
        let from = Address { name: None, email: "quinn@example.com".into() };
        let raw = String::from_utf8(mime::build_draft(&d, &from, &[]).unwrap()).unwrap();
        let id = add(&f, f.drafts, 1, &raw.replace("\r\n", "\n"));
        let d = resolve_utc(&f, ComposeContext::EditDraft { message_id: id }).draft;
        assert_eq!(emails(&d.bcc), vec!["quiet@example.org"]);
        assert_eq!(d.bcc[0].name.as_deref(), Some("Quiet"));
        assert_eq!(emails(&d.to), vec!["bob@example.org"]);

        // A draft saved before Bcc was kept (or by another client) just has none.
        let id = add(&f, f.drafts, 2, "From: quinn@example.com
To: bob@example.org
Subject: Old

body
");
        assert!(resolve_utc(&f, ComposeContext::EditDraft { message_id: id }).draft.bcc.is_empty());
    }

    #[test]
    fn compose_missing_message_is_an_error() {
        let f = fx();
        assert!(resolve(&f.store, &ComposeContext::Reply { message_id: 42, all: false }, &Utc).is_err());
    }

    #[test]
    fn compose_subject_prefixes() {
        assert_eq!(prefixed("RE: ", "Hello", &["re:", "aw:", "sv:"]), "RE: Hello");
        assert_eq!(prefixed("RE: ", "re: Hello", &["re:", "aw:", "sv:"]), "RE: Hello");
        assert_eq!(prefixed("RE: ", "AW: Hallo", &["re:", "aw:", "sv:"]), "RE: Hallo");
        assert_eq!(prefixed("RE: ", "SV:Hej", &["re:", "aw:", "sv:"]), "RE: Hej");
        assert_eq!(prefixed("RE: ", "Re: Re: x", &["re:", "aw:", "sv:"]), "RE: Re: x");
        assert_eq!(prefixed("RE: ", "Regarding", &["re:", "aw:", "sv:"]), "RE: Regarding");
        assert_eq!(prefixed("FW: ", "Fwd: Report", &["fw:", "fwd:"]), "FW: Report");
        assert_eq!(prefixed("FW: ", "FW: Report", &["fw:", "fwd:"]), "FW: Report");
        assert_eq!(prefixed("FW: ", "", &["fw:", "fwd:"]), "FW: ");
    }

    #[test]
    fn compose_long_date_in_given_zone() {
        let bst = chrono::FixedOffset::east_opt(3600).unwrap();
        // 2026-07-06 12:05 UTC is a Monday.
        assert_eq!(long_date(1_783_339_500, &Utc), "Monday, 6 July 2026 12:05");
        assert_eq!(long_date(1_783_339_500, &bst), "Monday, 6 July 2026 13:05");
    }

    #[test]
    fn compose_escapes_html() {
        assert_eq!(escape("<a href=\"x\">&'"), "&lt;a href=&quot;x&quot;&gt;&amp;&#39;");
    }
}
