use super::*;
use crate::model::Draft;
use std::time::Instant;

fn crlf(s: &str) -> Vec<u8> {
    s.replace("\r\n", "\n").replace('\n', "\r\n").into_bytes()
}

// ---------------------------------------------------------------- parse

const PLAIN: &str = "From: Alice Example <alice@example.com>
To: Bob <bob@example.com>, carol@example.com
Cc: Dave <dave@example.com>
Reply-To: replies@example.com
Subject: Lunch on Friday?
Date: Mon, 02 Nov 2026 10:30:00 +0000
Message-ID: <abc123@example.com>
Content-Type: text/plain; charset=utf-8

Hi Bob,

Are you free for lunch on Friday?

> On Sunday you wrote:
> something quoted

Alice
";

#[test]
fn parses_plain_text_mail() {
    let p = parse(&crlf(PLAIN));
    assert_eq!(p.subject, "Lunch on Friday?");
    let from = p.from.expect("from");
    assert_eq!(from.name.as_deref(), Some("Alice Example"));
    assert_eq!(from.email, "alice@example.com");
    assert_eq!(p.to.len(), 2);
    assert_eq!(p.to[0].email, "bob@example.com");
    assert_eq!(p.to[0].name.as_deref(), Some("Bob"));
    assert_eq!(p.to[1].email, "carol@example.com");
    assert_eq!(p.to[1].name, None);
    assert_eq!(p.cc.len(), 1);
    assert_eq!(p.reply_to[0].email, "replies@example.com");
    assert_eq!(p.date, 1793615400); // 2026-11-02T10:30:00Z
    assert_eq!(p.message_id.as_deref(), Some("abc123@example.com"));
    assert_eq!(p.thread_id, "abc123@example.com");
    assert!(p.body_text.contains("Are you free for lunch on Friday?"));
    assert!(!p.body_text.contains('\r'));
    assert!(p.body_html.is_none());
    assert!(!p.has_remote_images);
    assert!(p.attachments.is_empty());
    assert!(p.snippet.starts_with("Hi Bob, Are you free for lunch on Friday?"));
    assert!(!p.snippet.contains("quoted"), "quoted lines skipped: {}", p.snippet);
}

#[test]
fn missing_date_and_from() {
    let raw = crlf("To: bob@example.com\nSubject: no date\n\nbody\n");
    let p = parse(&raw);
    assert_eq!(p.date, 0);
    assert!(p.from.is_none());
    assert_eq!(p.subject, "no date");
    assert_eq!(p.body_text.trim(), "body");
    // No ids at all: a random thread id.
    assert!(!p.thread_id.is_empty());
}

#[test]
fn reply_threading_headers() {
    let raw = crlf(
        "From: a@example.com
Subject: Re: x
Message-ID: <reply@example.com>
In-Reply-To: <parent@example.com>
References: <root@example.com> <parent@example.com>

hi
",
    );
    let p = parse(&raw);
    assert_eq!(p.in_reply_to.as_deref(), Some("parent@example.com"));
    assert_eq!(p.references, vec!["root@example.com", "parent@example.com"]);
    assert_eq!(p.thread_id, "root@example.com");
}

const ALTERNATIVE: &str = "From: news@example.com
To: bob@example.com
Subject: Newsletter
Date: Tue, 03 Nov 2026 08:00:00 +0100
MIME-Version: 1.0
Content-Type: multipart/alternative; boundary=\"b1\"

--b1
Content-Type: text/plain; charset=utf-8

Plain version of the news.
--b1
Content-Type: text/html; charset=utf-8

<html><head><title>T</title><script>alert(1)</script></head><body>
<p>HTML <b>version</b> of the news.</p>
<img src=\"https://tracker.example.com/pixel.gif\" width=\"1\" height=\"1\">
<a href=\"javascript:alert(1)\">bad</a> <a href=\"https://example.com/\">good</a>
</body></html>
--b1--
";

#[test]
fn parses_html_and_text_alternative() {
    let p = parse(&crlf(ALTERNATIVE));
    assert_eq!(p.subject, "Newsletter");
    assert_eq!(p.date, 1793689200); // 2026-11-03T07:00:00Z
    assert_eq!(p.body_text.trim(), "Plain version of the news.");
    let html = p.body_html.expect("html body");
    assert!(html.contains("<b>version</b>"), "{html}");
    assert!(!html.contains("script"), "{html}");
    assert!(!html.contains("alert"), "{html}");
    assert!(!html.contains("javascript"), "{html}");
    assert!(html.contains("data-remote-src=\"https://tracker.example.com/pixel.gif\""), "{html}");
    assert!(p.has_remote_images);
    assert!(p.attachments.is_empty());
}

#[test]
fn html_only_mail_gets_derived_text() {
    let raw = crlf(
        "From: a@example.com
Subject: html only
Content-Type: text/html; charset=utf-8

<html><body><p>Hello&nbsp;there,</p><p>Fish &amp; chips<br>tonight?</p><ul><li>one</li><li>two</li></ul></body></html>
",
    );
    let p = parse(&raw);
    assert_eq!(p.body_text, "Hello there,\n\nFish & chips\ntonight?\n\n- one\n- two");
    assert!(p.body_html.is_some());
    assert_eq!(p.snippet, "Hello there, Fish & chips tonight? - one - two");
}

const WITH_ATTACHMENT: &str = "From: a@example.com
To: b@example.com
Subject: Report
Content-Type: multipart/mixed; boundary=\"mix\"

--mix
Content-Type: text/plain; charset=utf-8

See attached.
--mix
Content-Type: application/pdf; name=\"report.pdf\"
Content-Disposition: attachment; filename=\"report.pdf\"
Content-Transfer-Encoding: base64

JVBERi0xLjQKJcOkw7zDtsOfCjIgMCBvYmoKPDwvTGVuZ3RoIDMgMCBSPj4Kc3RyZWFtCg==
--mix
Content-Type: image/png
Content-Transfer-Encoding: base64

iVBORw0KGgo=
--mix
Content-Type: application/octet-stream; name=\"../../evil.exe\"
Content-Disposition: attachment; filename=\"../../evil.exe\"
Content-Transfer-Encoding: base64

TVo=
--mix--
";

#[test]
fn lists_attachments() {
    let raw = crlf(WITH_ATTACHMENT);
    let p = parse(&raw);
    assert_eq!(p.body_text.trim(), "See attached.");
    assert_eq!(p.attachments.len(), 3, "{:?}", p.attachments);

    let pdf = &p.attachments[0];
    assert_eq!(pdf.index, 0);
    assert_eq!(pdf.filename, "report.pdf");
    assert_eq!(pdf.mime_type, "application/pdf");
    let expected = base64::engine::general_purpose::STANDARD
        .decode("JVBERi0xLjQKJcOkw7zDtsOfCjIgMCBvYmoKPDwvTGVuZ3RoIDMgMCBSPj4Kc3RyZWFtCg==")
        .unwrap();
    assert_eq!(pdf.size as usize, expected.len());
    assert!(!pdf.inline);

    let png = &p.attachments[1];
    assert_eq!(png.index, 1);
    assert_eq!(png.filename, "attachment-2.png");
    assert_eq!(png.mime_type, "image/png");

    let exe = &p.attachments[2];
    assert_eq!(exe.filename, "evil.exe", "path components stripped");

    let (info, bytes) = attachment(&raw, 0).expect("attachment 0");
    assert_eq!(info.filename, "report.pdf");
    assert_eq!(bytes, expected);
    let (_, png_bytes) = attachment(&raw, 1).unwrap();
    assert_eq!(png_bytes, base64::engine::general_purpose::STANDARD.decode("iVBORw0KGgo=").unwrap());
    assert!(matches!(attachment(&raw, 3), Err(Error::NotFound(_))));
    assert!(matches!(attachment(b"", 0), Err(Error::NotFound(_))));
}

const RELATED: &str = "From: a@example.com
To: b@example.com
Subject: Inline image
Content-Type: multipart/related; boundary=\"rel\"

--rel
Content-Type: text/html; charset=utf-8

<p>Logo: <img src=\"cid:logo@example.com\" alt=\"logo\"> and <img src=\"cid:missing@x\"></p>
--rel
Content-Type: image/png; name=\"logo.png\"
Content-ID: <logo@example.com>
Content-Disposition: inline; filename=\"logo.png\"
Content-Transfer-Encoding: base64

iVBORw0KGgoAAAANSUhEUg==
--rel--
";

#[test]
fn related_cid_image_is_listed_and_inlined() {
    let raw = crlf(RELATED);
    let p = parse(&raw);
    assert_eq!(p.attachments.len(), 1);
    let a = &p.attachments[0];
    assert_eq!(a.content_id.as_deref(), Some("logo@example.com"));
    assert!(a.inline);
    assert_eq!(a.filename, "logo.png");
    assert_eq!(a.mime_type, "image/png");

    let html = p.body_html.expect("html");
    assert!(html.contains("src=\"cid:logo@example.com\""), "{html}");
    assert!(!p.has_remote_images);
    assert_eq!(p.body_text, "Logo: and");

    let inlined = inline_cid_images(&html, &raw);
    assert!(
        inlined.contains("src=\"data:image/png;base64,iVBORw0KGgoAAAANSUhEUg==\""),
        "{inlined}"
    );
    assert!(inlined.contains("src=\"cid:missing@x\""), "unknown cid left alone: {inlined}");
    // Nothing to do without cid references.
    assert_eq!(inline_cid_images("<p>hi</p>", &raw), "<p>hi</p>");
}

#[test]
fn decodes_iso_8859_1_encoded_word_subject_and_body() {
    let mut raw = crlf(
        "From: =?ISO-8859-1?Q?Fran=E7ois?= <f@example.org>
Subject: =?ISO-8859-1?Q?Caf=E9_au_lait?=
Content-Type: text/plain; charset=ISO-8859-1
Content-Transfer-Encoding: 8bit

",
    );
    raw.extend_from_slice(b"Un caf\xe9 cr\xe8me.\r\n");
    let p = parse(&raw);
    assert_eq!(p.subject, "Café au lait");
    assert_eq!(p.from.unwrap().name.as_deref(), Some("François"));
    assert_eq!(p.body_text.trim(), "Un café crème.");
}

#[test]
fn group_addresses_are_flattened() {
    let raw = crlf("From: a@example.com\nTo: Team: x@example.com, y@example.com;\nSubject: s\n\nb\n");
    let p = parse(&raw);
    let emails: Vec<_> = p.to.iter().map(|a| a.email.as_str()).collect();
    assert_eq!(emails, vec!["x@example.com", "y@example.com"]);
}

#[test]
fn garbage_and_empty_input_do_not_panic() {
    let p = parse(b"");
    assert!(!p.thread_id.is_empty());
    let _ = parse(b"\0\0\0\0");
    let _ = parse(b"\r\n\r\n");
    let _ = parse(b"Content-Type: multipart/mixed; boundary=\r\n\r\n--\r\n--\r\n");
    let _ = parse(b"Content-Type: multipart/mixed; boundary=x\r\n\r\n--x\r\nContent-Type: message/rfc822\r\n\r\n--x--");
    let _ = parse(b"Subject: =?utf-8?B?????\r\nDate: Mon, 99 Foo 99999 99:99:99 +9999\r\nFrom: <<<>>>@@@\r\n\r\n");
    let _ = parse(b"Content-Type: text/html; charset=x-unknown-charset\r\n\r\n<p>\xff\xfe\xfd</p>");

    // Deeply nested multiparts.
    let mut nested = String::new();
    for i in 0..300 {
        nested.push_str(&format!("Content-Type: multipart/mixed; boundary=\"b{i}\"\r\n\r\n--b{i}\r\n"));
    }
    nested.push_str("Content-Type: text/plain\r\n\r\ndeep\r\n");
    let _ = parse(nested.as_bytes());

    // Pseudo-random bytes, including runs that look like headers.
    let mut seed: u64 = 0x9E3779B97F4A7C15;
    let mut next = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let fragments: [&[u8]; 8] = [
        b"\r\n",
        b"Content-Type: multipart/alternative; boundary=zz\r\n",
        b"--zz\r\n",
        b"Content-Transfer-Encoding: base64\r\n",
        b"=?utf-8?Q?=E2=98?=",
        b"<img src=x onerror=alert(1)>",
        b"Subject: ",
        b"\r\n\r\n",
    ];
    for round in 0..300 {
        let len = (next() % 2048) as usize;
        let mut buf = Vec::with_capacity(len);
        while buf.len() < len {
            let r = next();
            if r % 5 == 0 {
                buf.extend_from_slice(fragments[(r >> 8) as usize % fragments.len()]);
            } else {
                buf.push((r >> 16) as u8);
            }
        }
        let p = parse(&buf);
        assert!(!p.thread_id.is_empty(), "round {round}");
        let _ = attachment(&buf, 0);
        let _ = inline_cid_images("<img src=\"cid:x\">", &buf);
    }
}

// ---------------------------------------------------------------- sanitise

#[test]
fn sanitiser_removes_scripts_and_handlers() {
    let (html, remote) = sanitise_html(
        "<p onclick=\"steal()\">Hi</p><script>alert(1)</script>\
         <img src=\"cid:a\" onerror=\"alert(2)\" onload=x>\
         <div onmouseover=\"x()\" style=\"color:red\">styled</div>",
    );
    assert!(!html.contains("script"), "{html}");
    assert!(!html.contains("alert"), "{html}");
    assert!(!html.contains("onclick"), "{html}");
    assert!(!html.contains("onerror"), "{html}");
    assert!(!html.contains("onload"), "{html}");
    assert!(!html.contains("onmouseover"), "{html}");
    assert!(html.contains("style=\"color:red\""), "{html}");
    assert!(html.contains("<p>Hi</p>"), "{html}");
    assert!(!remote);
}

#[test]
fn sanitiser_drops_dangerous_urls() {
    let (html, _) = sanitise_html(
        "<a href=\"javascript:alert(1)\">a</a>\
         <a href=\"  JaVaScRiPt:alert(1)\">b</a>\
         <a href=\"java&#x09;script:alert(1)\">c</a>\
         <a href=\"vbscript:msgbox(1)\">d</a>\
         <a href=\"data:text/html,<script>alert(1)</script>\">e</a>\
         <img src=\"javascript:alert(1)\">\
         <img src=\"data:text/html;base64,PHNjcmlwdD4=\">",
    );
    let lower = html.to_ascii_lowercase();
    assert!(!lower.contains("javascript"), "{html}");
    assert!(!lower.contains("vbscript"), "{html}");
    assert!(!lower.contains("data:text"), "{html}");
    assert!(!lower.contains("script"), "{html}");
}

#[test]
fn sanitiser_removes_iframes_forms_and_embeds() {
    let (html, _) = sanitise_html(
        "<iframe src=\"https://evil.example.com\">fallback</iframe>\
         <form action=\"https://evil.example.com/login\"><input name=\"pw\" type=\"password\"><button>Go</button></form>\
         <object data=\"x.swf\"></object><embed src=\"x.swf\"><base href=\"https://evil.example.com/\">\
         <meta http-equiv=\"refresh\" content=\"0;url=https://evil.example.com\">\
         <link rel=\"stylesheet\" href=\"https://evil.example.com/a.css\">\
         <svg><script>alert(1)</script></svg><p>kept</p>",
    );
    let lower = html.to_ascii_lowercase();
    for bad in ["<iframe", "<form", "<input", "<object", "<embed", "<base", "<meta", "<link", "<svg", "evil.example.com", "fallback"] {
        assert!(!lower.contains(bad), "{bad} in {html}");
    }
    assert!(html.contains("<p>kept</p>"), "{html}");
}

#[test]
fn sanitiser_blocks_remote_images() {
    let (html, remote) = sanitise_html("<img src=\"https://example.com/a.png\" alt=\"a\">");
    assert!(remote);
    assert!(html.contains("data-remote-src=\"https://example.com/a.png\""), "{html}");
    assert!(!html.contains(" src="), "{html}");

    let (html, remote) = sanitise_html("<img src=\"//cdn.example.com/b.png\">");
    assert!(remote, "protocol-relative is remote");
    assert!(html.contains("data-remote-src=\"//cdn.example.com/b.png\""), "{html}");
    assert!(!html.contains(" src="), "{html}");

    let (html, remote) = sanitise_html("<img src=\"/\\cdn.example.com/c.png\">");
    assert!(!html.contains(" src="), "backslash trick neutralised: {html}");
    let _ = remote;

    let (html, remote) = sanitise_html("<img src=\"http://example.com/a.png?x=1&amp;y=2\">");
    assert!(remote);
    assert!(html.contains("data-remote-src=\"http://example.com/a.png?x=1&amp;y=2\""), "{html}");

    let (html, remote) = sanitise_html(
        "<table background=\"https://example.com/bg.jpg\"><tr><td bgcolor=\"#fff\">x</td></tr></table>",
    );
    assert!(remote);
    assert!(html.contains("data-remote-background=\"https://example.com/bg.jpg\""), "{html}");
    assert!(html.contains("bgcolor=\"#fff\""), "{html}");
}

#[test]
fn sanitiser_keeps_cid_and_data_images() {
    let (html, remote) = sanitise_html(
        "<img src=\"cid:part1@example.com\"><img src=\"data:image/png;base64,iVBORw0KGgo=\">",
    );
    assert!(!remote);
    assert!(html.contains("src=\"cid:part1@example.com\""), "{html}");
    assert!(html.contains("src=\"data:image/png;base64,iVBORw0KGgo=\""), "{html}");
}

#[test]
fn sanitiser_neutralises_remote_css() {
    let (html, remote) = sanitise_html(
        "<div style=\"color: blue; background: #fff url('https://t.example.com/x.gif') no-repeat\">a</div>",
    );
    assert!(remote);
    assert!(!html.contains("t.example.com"), "{html}");
    assert!(html.contains("color: blue"), "{html}");

    let (html, remote) = sanitise_html("<div style=\"background-image: u\\72l(https://t.example.com/y.gif)\">b</div>");
    assert!(remote, "escaped url( still caught");
    assert!(!html.contains("t.example.com"), "{html}");

    let (html, remote) = sanitise_html(
        "<style>@import url(https://t.example.com/a.css); @import 'https://t.example.com/b.css';\
         p { color: red; background: url(\"https://t.example.com/z.png\"); }\
         .x { background-image: image-set(\"https://t.example.com/s.png\" 1x); }</style><p>c</p>",
    );
    assert!(remote);
    assert!(!html.contains("t.example.com"), "{html}");
    assert!(html.contains("color: red"), "style block kept: {html}");
    assert!(!html.contains("@import"), "{html}");

    let (_, remote) = sanitise_html("<p style=\"color:red;font-weight:bold\">x</p><style>p{color:blue}</style>");
    assert!(!remote);
}

#[test]
fn outlook_style_blocks_survive() {
    let (html, remote) = sanitise_html(
        "<html><head><style><!--
/* Font Definitions */
p.MsoNormal {margin:0cm; font-family:\"Calibri\",sans-serif;}
         @media (max-width:600px) { .col { width:100% !important; } }
--></style></head>         <body><p class=\"MsoNormal\">Hi</p></body></html>",
    );
    assert!(!remote);
    assert!(html.contains("<style>"), "{html}");
    let css = html.split("<style>").nth(1).unwrap().split("</style>").next().unwrap();
    assert!(css.trim_start().starts_with("p.MsoNormal"), "{css}");
    assert!(css.contains("@media (max-width:600px)"), "{css}");
    assert!(!css.contains("!--"), "{css}");
    assert!(html.contains("<p class=\"MsoNormal\">Hi</p>"), "{html}");
}

#[test]
fn style_block_cannot_break_out() {
    let (html, _) = sanitise_html(
        "<style>p { color: red } </sturl(x)yle><img src=x onerror=alert(1)></style><p>after</p>",
    );
    assert!(!html.contains("<img"), "{html}");
    assert!(html.ends_with("</style><p>after</p>"), "{html}");
    let (html, _) = sanitise_html("<style>a{} \\3c /style\\3e <img src=x onerror=alert(1)></style>");
    assert!(!html.contains("<img"), "{html}");
}

#[test]
fn links_open_in_new_window() {
    let (html, _) = sanitise_html("<a href=\"https://example.com/\">x</a><a href=\"mailto:a@b.c\" target=\"_self\">m</a>");
    assert!(
        html.contains("<a href=\"https://example.com/\" target=\"_blank\" rel=\"noopener noreferrer\">x</a>")
            || (html.contains("target=\"_blank\"") && html.contains("rel=\"noopener noreferrer\"")),
        "{html}"
    );
    assert!(!html.contains("_self"), "{html}");
    assert_eq!(html.matches("target=\"_blank\"").count(), 2, "{html}");

    let (html, _) = sanitise_html(
        "<a href=\"/relative/path\">r</a><a href=\"#top\">t</a><a href=\"//example.com/x\">p</a><a href=\"tel:+441234\">tel</a>",
    );
    assert!(!html.contains("/relative/path"), "{html}");
    assert!(html.contains("href=\"#top\""), "{html}");
    assert!(html.contains("href=\"https://example.com/x\""), "{html}");
    assert!(html.contains("href=\"tel:+441234\""), "{html}");
}

#[test]
fn keeps_email_layout_attributes() {
    let (html, _) = sanitise_html(
        "<table width=\"600\" cellpadding=\"0\" cellspacing=\"0\" border=\"0\" align=\"center\" bgcolor=\"#eeeeee\">\
         <tr><td valign=\"top\" colspan=\"2\" style=\"padding:8px\"><font face=\"Arial\" color=\"#333\" size=\"2\">Hi</font></td></tr></table>\
         <center class=\"x\">c</center>",
    );
    for want in ["width=\"600\"", "cellpadding=\"0\"", "cellspacing=\"0\"", "border=\"0\"", "align=\"center\"",
        "bgcolor=\"#eeeeee\"", "valign=\"top\"", "colspan=\"2\"", "style=\"padding:8px\"", "face=\"Arial\"",
        "color=\"#333\"", "<center class=\"x\">"] {
        assert!(html.contains(want), "{want} missing from {html}");
    }
}

#[test]
fn huge_html_sanitises() {
    let row = "<tr><td style=\"color:#333;background:url(https://t.example.com/bg.png)\"><a href=\"https://example.com/item?id=1&amp;x=2\">Item</a> <img src=\"https://img.example.com/p.png\" width=\"10\"> some text &amp; more</td></tr>\n";
    let mut html = String::from("<html><body><table>");
    while html.len() < 1_000_000 {
        html.push_str(row);
    }
    html.push_str("</table></body></html>");
    let start = Instant::now();
    let (clean, remote) = sanitise_html(&html);
    let elapsed = start.elapsed();
    assert!(remote);
    assert!(clean.len() > 500_000);
    assert!(!clean.contains("t.example.com"));
    eprintln!("sanitised {} bytes in {:?}", html.len(), elapsed);

    let start = Instant::now();
    let text = html_to_text(&html);
    eprintln!("html_to_text {} bytes in {:?}", html.len(), start.elapsed());
    assert!(text.starts_with("Item some text & more"));
}

#[test]
fn deeply_nested_html_does_not_overflow() {
    let html = "<div>".repeat(20_000) + "x" + &"</div>".repeat(20_000);
    let t = Instant::now();
    let (clean, _) = sanitise_html(&html);
    eprintln!("nested sanitise {:?}", t.elapsed());
    assert!(clean.contains('x'));
    let t = Instant::now();
    assert_eq!(html_to_text(&html), "x");
    eprintln!("nested text {:?}", t.elapsed());
    let unclosed = "<title>".repeat(50_000) + "x";
    let _ = html_to_text(&unclosed);
}

#[test]
fn pathological_tag_soup_stays_fast() {
    for pattern in [
        "<b>", "<a href=\"#\">", "<table>", "<p>", "<li>", "<td>", "<font color=red>", "<span>",
        "<div><p>", "<table><tr><td>", "<blockquote>", "<i><b><u>", "<x-custom>", "<ul><li>",
    ] {
        let html = pattern.repeat(40_000 / pattern.len().max(1) * 4) + "end";
        let t = Instant::now();
        let (clean, _) = sanitise_html(&html);
        let elapsed = t.elapsed();
        eprintln!("{pattern:>20} x{}: {elapsed:?}", html.len() / pattern.len());
        assert!(clean.contains("end"), "{pattern}");
        assert!(elapsed.as_secs() < 20, "{pattern} took {elapsed:?}");
    }
}

#[test]
fn moderate_nesting_is_untouched() {
    let html = "<div>".repeat(300) + "<b>deep</b>" + &"</div>".repeat(300);
    let (clean, _) = sanitise_html(&html);
    assert_eq!(clean.matches("<div>").count(), 300);
    assert!(clean.contains("<b>deep</b>"));
}

// ---------------------------------------------------------------- text helpers

#[test]
fn html_to_text_cases() {
    assert_eq!(html_to_text("<p>One</p><p>Two</p>"), "One\n\nTwo");
    assert_eq!(html_to_text("a<br>b<br/><br />c"), "a\nb\n\nc");
    assert_eq!(html_to_text("<div>  lots   of\n\n   space </div>"), "lots of space");
    assert_eq!(html_to_text("<style>p{color:red}</style><script>x()</script>Hi"), "Hi");
    assert_eq!(html_to_text("&lt;tag&gt; &amp;amp; &#233;&#x2014;&eacute; &bogus; AT&T"), "<tag> &amp; é—é &bogus; AT&T");
    assert_eq!(html_to_text("<pre>  keep\n    this</pre>after"), "keep\n    this\n\nafter");
    assert_eq!(html_to_text("<table><tr><td>a</td><td>b</td></tr><tr><td>c</td></tr></table>"), "a b\nc");
    assert_eq!(html_to_text("1 < 2 and 3 > 2"), "1 < 2 and 3 > 2");
    assert_eq!(html_to_text("<!-- hidden --><!DOCTYPE html>shown"), "shown");
    assert_eq!(html_to_text("<a href=\"x\" title='a > b'>link</a>"), "link");
    assert_eq!(html_to_text(""), "");
}

#[test]
fn snippet_rules() {
    assert_eq!(snippet("  Hello\n\n   world  \n> quoted\n  > also quoted\nend"), "Hello world end");
    let long = "é".repeat(500);
    let s = snippet(&long);
    assert_eq!(s.chars().count(), 200);
    let words = "word ".repeat(100);
    assert!(snippet(&words).chars().count() <= 200);
    assert_eq!(snippet(""), "");
}

#[test]
fn thread_id_rules() {
    let refs = vec!["<root@x>".to_string(), "mid@x".to_string()];
    assert_eq!(thread_id(Some("me@x"), Some("parent@x"), &refs), "root@x");
    assert_eq!(thread_id(Some("me@x"), Some("<parent@x>"), &[]), "parent@x");
    assert_eq!(thread_id(Some("<me@x>"), None, &[]), "me@x");
    let a = thread_id(None, None, &[]);
    let b = thread_id(None, None, &[]);
    assert!(!a.is_empty() && a != b);
}

// ---------------------------------------------------------------- build

fn addr(name: Option<&str>, email: &str) -> Address {
    Address { name: name.map(String::from), email: email.to_string() }
}

fn draft() -> Draft {
    Draft {
        account_id: 1,
        to: vec![addr(Some("Bob Example"), "bob@example.com")],
        cc: vec![addr(None, "carol@example.com")],
        bcc: vec![addr(Some("Secret"), "hidden@example.com")],
        subject: "Café ☕ plans".to_string(),
        body_html: "<p>Hello <b>Bob</b></p>".to_string(),
        body_text: "Hello Bob".to_string(),
        in_reply_to: Some("<parent@example.com>".to_string()),
        references: vec!["root@example.com".to_string(), "<parent@example.com>".to_string()],
        ..Draft::default()
    }
}

fn header_block(raw: &[u8]) -> String {
    let s = String::from_utf8_lossy(raw);
    s.split("\r\n\r\n").next().unwrap().to_string()
}

#[test]
fn build_round_trips() {
    let from = addr(Some("Alice Example"), "alice@owner.example");
    let raw = build(&draft(), &from, &[]).expect("build");
    let p = parse(&raw);
    assert_eq!(p.subject, "Café ☕ plans");
    assert_eq!(p.from.as_ref().unwrap().email, "alice@owner.example");
    assert_eq!(p.from.as_ref().unwrap().name.as_deref(), Some("Alice Example"));
    assert_eq!(p.to.len(), 1);
    assert_eq!(p.to[0].email, "bob@example.com");
    assert_eq!(p.to[0].name.as_deref(), Some("Bob Example"));
    assert_eq!(p.cc[0].email, "carol@example.com");
    assert!(p.body_html.as_deref().unwrap().contains("Hello <b>Bob</b>"));
    assert_eq!(p.body_text.trim(), "Hello Bob");
    assert!(p.date > 1_700_000_000);
    let mid = p.message_id.expect("message id");
    assert!(mid.ends_with("@owner.example"), "{mid}");
    assert!(!mid.contains('<'));
    assert_eq!(p.in_reply_to.as_deref(), Some("parent@example.com"));
    assert_eq!(p.references, vec!["root@example.com", "parent@example.com"]);
    assert_eq!(p.thread_id, "root@example.com");

    let headers = header_block(&raw);
    assert!(headers.contains("In-Reply-To: <parent@example.com>"), "{headers}");
    assert!(headers.contains("References: <root@example.com> <parent@example.com>"), "{headers}");
    assert!(headers.contains("multipart/alternative"), "{headers}");
}

#[test]
fn bcc_is_not_in_the_bytes_but_is_in_the_envelope() {
    let from = addr(None, "alice@owner.example");
    let raw = build(&draft(), &from, &[]).unwrap();
    let text = String::from_utf8_lossy(&raw).to_ascii_lowercase();
    // No Bcc header (a bare "bcc" can turn up in the random boundary or base64).
    assert!(!text.starts_with("bcc:") && !text.contains("
bcc:"), "{text}");
    assert!(!text.contains("hidden@example.com"), "{text}");
    assert_eq!(
        envelope_recipients(&draft()),
        vec!["bob@example.com", "carol@example.com", "hidden@example.com"]
    );
    let mut d = draft();
    d.cc.push(addr(None, "BOB@example.com"));
    assert_eq!(envelope_recipients(&d).len(), 3, "deduplicated");
}

#[test]
fn build_with_attachments() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("notes.txt");
    std::fs::write(&path, b"file contents\n").unwrap();
    let mut d = draft();
    d.attachments = vec![path.to_string_lossy().into_owned()];
    let extra = vec![("photo.png".to_string(), "image/png".to_string(), vec![0x89, b'P', b'N', b'G', 0, 1, 2, 255])];
    let raw = build(&d, &addr(None, "alice@owner.example"), &extra).unwrap();
    assert!(header_block(&raw).contains("multipart/mixed"));
    let p = parse(&raw);
    assert_eq!(p.attachments.len(), 2, "{:?}", p.attachments);
    assert_eq!(p.attachments[0].filename, "notes.txt");
    assert_eq!(p.attachments[0].mime_type, "text/plain");
    assert_eq!(p.attachments[1].filename, "photo.png");
    assert_eq!(p.attachments[1].mime_type, "image/png");
    let (_, bytes) = attachment(&raw, 1).unwrap();
    assert_eq!(bytes, extra[0].2);
    let (_, txt) = attachment(&raw, 0).unwrap();
    assert_eq!(String::from_utf8_lossy(&txt).trim(), "file contents");
    assert!(p.body_html.unwrap().contains("<b>Bob</b>"));
    assert_eq!(p.body_text.trim(), "Hello Bob");

    d.attachments = vec![dir.path().join("missing.bin").to_string_lossy().into_owned()];
    assert!(matches!(build(&d, &addr(None, "alice@owner.example"), &[]), Err(Error::Io(_))));
}

#[test]
fn build_html_only_derives_text_and_plain_only_works() {
    let mut d = draft();
    d.body_text = String::new();
    d.body_html = "<p>First</p><p>Second &amp; third</p>".to_string();
    let p = parse(&build(&d, &addr(None, "a@example.com"), &[]).unwrap());
    assert_eq!(p.body_text.trim(), "First\n\nSecond & third");
    assert!(p.body_html.is_some());

    let mut d = draft();
    d.body_html = String::new();
    d.body_text = "Just text\nline two".to_string();
    let raw = build(&d, &addr(None, "a@example.com"), &[]).unwrap();
    assert!(!header_block(&raw).contains("multipart"));
    let p = parse(&raw);
    assert_eq!(p.body_text.trim(), "Just text\nline two");
    assert!(p.body_html.is_none());
}

#[test]
fn build_draft_without_recipients_and_bad_addresses() {
    let mut d = draft();
    d.to.clear();
    d.cc.clear();
    d.bcc.clear();
    d.in_reply_to = None;
    d.references.clear();
    let raw = build(&d, &addr(None, "a@example.com"), &[]).expect("draft with no recipients");
    let headers = header_block(&raw);
    assert!(!headers.contains("In-Reply-To"));
    assert!(!headers.contains("References"));

    let mut d = draft();
    d.to.push(addr(None, "not an address"));
    assert!(matches!(build(&d, &addr(None, "a@example.com"), &[]), Err(Error::Invalid(_))));
    assert!(matches!(build(&draft(), &addr(None, "nope"), &[]), Err(Error::Invalid(_))));

    // Header injection through ids is refused.
    let mut d = draft();
    d.in_reply_to = Some("x@y>\r\nBcc: victim@example.com".to_string());
    d.references = vec!["a b@c".to_string()];
    let raw = build(&d, &addr(None, "a@example.com"), &[]).unwrap();
    assert!(!String::from_utf8_lossy(&raw).contains("victim"));
}

#[test]
fn long_references_survive_folding() {
    let mut d = draft();
    d.references = (0..40).map(|i| format!("message-{i}-abcdefghijklmnop@mail.example.com")).collect();
    d.in_reply_to = Some("message-39-abcdefghijklmnop@mail.example.com".to_string());
    let p = parse(&build(&d, &addr(None, "a@example.com"), &[]).unwrap());
    assert_eq!(p.references.len(), 40);
    assert_eq!(p.references[0], "message-0-abcdefghijklmnop@mail.example.com");
    assert_eq!(p.thread_id, "message-0-abcdefghijklmnop@mail.example.com");
}

#[test]
fn mime_guessing() {
    assert_eq!(build::mime_for_filename("A.PDF"), "application/pdf");
    assert_eq!(build::mime_for_filename("x.jpeg"), "image/jpeg");
    assert_eq!(build::mime_for_filename("noext"), "application/octet-stream");
    assert_eq!(build::extension_for_mime("image/jpeg"), ".jpg");
    assert_eq!(build::extension_for_mime("application/x-unknown"), "");
}

#[test]
fn mime_calendar_part_prefers_the_method_part() {
    let ics = "BEGIN:VCALENDAR\r\nMETHOD:REQUEST\r\nBEGIN:VEVENT\r\nUID:x\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
    let raw = format!(
        "From: a@x\r\nSubject: s\r\nMIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=\"m\"\r\n\r\n\
--m\r\nContent-Type: multipart/alternative; boundary=\"a\"\r\n\r\n--a\r\nContent-Type: text/plain\r\n\r\nhi\r\n\
--a\r\nContent-Type: text/calendar; charset=utf-8; method=REQUEST\r\nContent-Transfer-Encoding: base64\r\n\r\n{}\r\n--a--\r\n\
--m\r\nContent-Type: application/octet-stream; name=\"invite.ics\"\r\nContent-Disposition: attachment; filename=\"invite.ics\"\r\n\r\n\
BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:attached\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n\r\n--m--\r\n",
        base64::engine::general_purpose::STANDARD.encode(ics)
    );
    assert_eq!(calendar_part(raw.as_bytes()).as_deref(), Some(ics));
    // Only an .ics attachment: that one.
    let only = raw.replace("method=REQUEST", "").replace("text/calendar", "text/x-other");
    assert!(calendar_part(only.as_bytes()).unwrap().contains("UID:attached"));
    assert!(calendar_part(b"From: a@x\r\nSubject: s\r\n\r\nplain\r\n").is_none());
}

#[test]
fn mime_calendar_reply_is_imip() {
    let from = Address { name: Some("Quinn Sample".into()), email: "quinn@owner.example".into() };
    let to = Address { name: Some("Boss".into()), email: "boss@example.com".into() };
    let ics = "BEGIN:VCALENDAR\r\nMETHOD:REPLY\r\nBEGIN:VEVENT\r\nUID:x\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
    let raw = build_calendar_reply(&from, &to, "Accepted: Planning", "Quinn Sample has accepted.\r\n", ics, Some("<inv@x>")).unwrap();
    let text = String::from_utf8(raw.clone()).unwrap();
    assert!(text.contains("multipart/alternative"), "{text}");
    assert!(text.contains("text/calendar; method=REPLY; charset=utf-8") || text.contains("text/calendar; method=\"REPLY\""), "{text}");
    assert!(text.contains("In-Reply-To: <inv@x>"), "{text}");
    let parsed = parse(&raw);
    assert_eq!(parsed.subject, "Accepted: Planning");
    assert_eq!(parsed.to[0].email, "boss@example.com");
    assert!(parsed.body_text.contains("Quinn Sample has accepted."));
    assert_eq!(calendar_part(&raw).unwrap().replace("\r\n", "\n"), ics.replace("\r\n", "\n"));
}
