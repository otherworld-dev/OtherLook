//! Formatting and parsing helpers for tool input and output: dates, addresses, HTML
//! escaping, body excerpts and Outlook-style reply quoting. No database access here.

use chrono::{DateTime, Local, NaiveDate, NaiveDateTime, NaiveTime, TimeZone};
use otherlook_engine::Address;

/// Unix seconds as ISO 8601 in the machine's local zone (`2026-11-02T09:15:00+00:00`).
/// `None` for 0 (no date known).
pub fn iso(ts: i64) -> Option<String> {
    if ts == 0 {
        return None;
    }
    Local
        .timestamp_opt(ts, 0)
        .single()
        .map(|d| d.to_rfc3339_opts(chrono::SecondsFormat::Secs, false))
}

/// Long local date for the "Sent:" line of a quoted reply: "Monday, 2 November 2026 09:15".
pub fn long_date(ts: i64) -> String {
    if ts == 0 {
        return String::new();
    }
    match Local.timestamp_opt(ts, 0).single() {
        Some(d) => d.format("%A, %-d %B %Y %H:%M").to_string(),
        None => String::new(),
    }
}

/// A local wall-clock time as Unix seconds. A time skipped by a DST change is read an hour
/// later; an ambiguous one (clocks going back) as the earlier instant.
pub fn local_to_ts(ndt: NaiveDateTime) -> Option<i64> {
    Local
        .from_local_datetime(&ndt)
        .earliest()
        .or_else(|| Local.from_local_datetime(&(ndt + chrono::Duration::hours(1))).earliest())
        .map(|d| d.timestamp())
}

/// Parses a `since`/`until` bound into unix seconds. Accepts an RFC 3339 datetime, a naive
/// datetime (local time), or a date. A bare date means the start of that day for `since`
/// and the end of it for `until` (`end_of_day`).
pub fn parse_when(s: &str, end_of_day: bool) -> Option<i64> {
    let s = s.trim();
    if let Ok(d) = DateTime::parse_from_rfc3339(s) {
        return Some(d.timestamp());
    }
    for fmt in ["%Y-%m-%dT%H:%M:%S", "%Y-%m-%dT%H:%M", "%Y-%m-%d %H:%M:%S", "%Y-%m-%d %H:%M"] {
        if let Ok(ndt) = NaiveDateTime::parse_from_str(s, fmt) {
            return local_to_ts(ndt);
        }
    }
    let date = NaiveDate::parse_from_str(s, "%Y-%m-%d").ok()?;
    if end_of_day {
        let next = date.succ_opt()?.and_time(NaiveTime::MIN);
        local_to_ts(next).map(|t| t - 1)
    } else {
        local_to_ts(date.and_time(NaiveTime::MIN))
    }
}

/// "Name <email>", or just the email when there is no name.
pub fn addr_display(a: &Address) -> String {
    match a.name.as_deref().map(str::trim).filter(|n| !n.is_empty()) {
        Some(n) => format!("{n} <{}>", a.email),
        None => a.email.clone(),
    }
}

pub fn from_display(name: &str, email: &str) -> String {
    let name = name.trim();
    if name.is_empty() || name.eq_ignore_ascii_case(email) {
        email.to_string()
    } else {
        format!("{name} <{email}>")
    }
}

fn valid_email(e: &str) -> bool {
    let Some((local, domain)) = e.rsplit_once('@') else { return false };
    !local.is_empty()
        && !domain.is_empty()
        && domain.contains('.')
        && !domain.starts_with('.')
        && !domain.ends_with('.')
        && !e.chars().any(|c| c.is_whitespace() || c.is_control() || matches!(c, '<' | '>' | ',' | ';' | '"'))
}

/// Parses one address: `email`, `<email>`, `Name <email>` or `"Name" <email>`.
pub fn parse_address(s: &str) -> Result<Address, String> {
    let s = s.trim();
    let (name, email) = match (s.rfind('<'), s.ends_with('>')) {
        (Some(open), true) => {
            let email = s[open + 1..s.len() - 1].trim();
            let name = s[..open].trim().trim_matches('"').trim();
            (if name.is_empty() { None } else { Some(name.to_string()) }, email)
        }
        _ => (None, s.trim_matches(|c| c == '<' || c == '>')),
    };
    if !valid_email(email) {
        return Err(format!("'{s}' is not a valid email address (use \"name@example.com\" or \"Name <name@example.com>\")"));
    }
    Ok(Address { name, email: email.to_string() })
}

/// Parses a list of address strings. Each item may itself hold several addresses separated
/// by commas or semicolons; a piece without an "@" (like "Smith" in "Smith, John <j@x.example>")
/// is joined to the next piece.
pub fn parse_address_list(items: &[String]) -> Result<Vec<Address>, String> {
    let mut out = Vec::new();
    for item in items {
        let mut pieces: Vec<String> = Vec::new();
        let (mut cur, mut quoted, mut angle) = (String::new(), false, false);
        for c in item.chars() {
            match c {
                '"' => quoted = !quoted,
                '<' => angle = true,
                '>' => angle = false,
                ',' | ';' if !quoted && !angle => {
                    pieces.push(std::mem::take(&mut cur));
                    continue;
                }
                _ => {}
            }
            cur.push(c);
        }
        pieces.push(cur);
        let mut pending = String::new();
        for p in pieces {
            if p.trim().is_empty() {
                continue;
            }
            if !pending.is_empty() {
                pending.push(',');
            }
            pending.push_str(&p);
            if pending.contains('@') {
                out.push(parse_address(&pending)?);
                pending.clear();
            }
        }
        if !pending.trim().is_empty() {
            return Err(format!("'{}' is not a valid email address", pending.trim()));
        }
    }
    Ok(out)
}

pub fn escape_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

const HTML_TAGS: &[&str] = &[
    "a", "b", "blockquote", "body", "br", "code", "div", "em", "font", "h1", "h2", "h3", "h4", "h5",
    "h6", "head", "hr", "html", "i", "img", "li", "ol", "p", "pre", "s", "span", "strong", "table",
    "tbody", "td", "th", "thead", "tr", "u", "ul",
];

/// True when the text contains at least one recognisable HTML tag (`<p>`, `</div>`, `<br/>`...).
pub fn looks_like_html(s: &str) -> bool {
    let bytes = s.as_bytes();
    let mut i = 0;
    while let Some(off) = s[i..].find('<') {
        let mut j = i + off + 1;
        if j < bytes.len() && bytes[j] == b'/' {
            j += 1;
        }
        let start = j;
        while j < bytes.len() && bytes[j].is_ascii_alphanumeric() {
            j += 1;
        }
        if j > start {
            let name = s[start..j].to_ascii_lowercase();
            let next = bytes.get(j).copied();
            if HTML_TAGS.contains(&name.as_str())
                && matches!(next, Some(b'>') | Some(b'/') | Some(b' ') | Some(b'\t') | Some(b'\n') | Some(b'\r'))
            {
                return true;
            }
        }
        i = start.max(i + off + 1);
        if i >= s.len() {
            break;
        }
    }
    false
}

/// Plain text to simple HTML: blank-line separated paragraphs in `<p>`, single line breaks
/// as `<br>`, everything escaped.
pub fn text_to_html(s: &str) -> String {
    let s = s.replace("\r\n", "\n");
    let mut paras: Vec<String> = Vec::new();
    let mut cur: Vec<&str> = Vec::new();
    for line in s.split('\n') {
        if line.trim().is_empty() {
            if !cur.is_empty() {
                paras.push(cur.iter().map(|l| escape_html(l)).collect::<Vec<_>>().join("<br>\n"));
                cur.clear();
            }
        } else {
            cur.push(line);
        }
    }
    if !cur.is_empty() {
        paras.push(cur.iter().map(|l| escape_html(l)).collect::<Vec<_>>().join("<br>\n"));
    }
    paras.iter().map(|p| format!("<p>{p}</p>")).collect::<Vec<_>>().join("\n")
}

/// Cuts `s` to at most `max` characters. Returns the text and whether it was cut.
pub fn truncate_chars(s: &str, max: usize) -> (String, bool) {
    match s.char_indices().nth(max) {
        Some((i, _)) => (s[..i].to_string(), true),
        None => (s.to_string(), false),
    }
}

/// Replaces inline `data:` URIs inside quoted attributes (embedded images) with a short
/// placeholder, so an HTML body doesn't spend thousands of tokens on base64.
pub fn strip_data_uris(html: &str) -> String {
    let mut out = String::with_capacity(html.len().min(1 << 20));
    let mut rest = html;
    loop {
        let pos = ["\"data:", "'data:"].iter().filter_map(|p| rest.find(p)).min();
        let Some(pos) = pos else {
            out.push_str(rest);
            break;
        };
        let quote = &rest[pos..pos + 1];
        out.push_str(&rest[..pos + 1]);
        let after = &rest[pos + 1..];
        match after.find(quote) {
            Some(end) => {
                out.push_str("data:,(embedded image omitted)");
                rest = &after[end..];
            }
            None => {
                out.push_str(after);
                break;
            }
        }
    }
    out
}

/// The new text of a message without the quoted history: drops `>` lines and stops at an
/// Outlook separator ("-----Original Message-----", a line of underscores, "From: ... Sent:")
/// or a "On ... wrote:" line. Collapses runs of blank lines. At most `max` characters.
pub fn excerpt(body: &str, max: usize) -> String {
    let body = body.replace("\r\n", "\n");
    let lines: Vec<&str> = body.split('\n').collect();
    let mut kept: Vec<&str> = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        let t = line.trim();
        if t.starts_with('>') {
            continue;
        }
        let lower = t.to_ascii_lowercase();
        let separator = lower.contains("-----original message-----")
            || (t.len() >= 10 && t.chars().all(|c| c == '_'))
            || (lower.starts_with("on ") && lower.ends_with("wrote:"))
            || (lower.starts_with("from:")
                && lines.iter().skip(i + 1).take(3).any(|l| {
                    let l = l.trim().to_ascii_lowercase();
                    l.starts_with("sent:") || l.starts_with("date:")
                }));
        if separator {
            break;
        }
        if t.is_empty() && kept.last().is_some_and(|l| l.trim().is_empty()) {
            continue;
        }
        kept.push(line.trim_end());
    }
    let joined = kept.join("\n");
    let (cut, more) = truncate_chars(joined.trim(), max);
    if more {
        format!("{}...", cut.trim_end())
    } else {
        cut
    }
}

/// "RE: <subject>" without stacking prefixes ("Re: x" -> "RE: x", "RE: RE: x" -> "RE: x").
pub fn reply_subject(original: &str) -> String {
    let mut s = original.trim();
    loop {
        let lower = s.to_ascii_lowercase();
        let cut = ["re:", "aw:", "sv:", "re :"].iter().find(|p| lower.starts_with(**p)).map(|p| p.len());
        match cut {
            Some(n) => s = s[n..].trim_start(),
            None => break,
        }
    }
    format!("RE: {s}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses() {
        let a = parse_address("Alice Smith <alice@x.example>").unwrap();
        assert_eq!((a.name.as_deref(), a.email.as_str()), (Some("Alice Smith"), "alice@x.example"));
        let a = parse_address("\"Smith, Alice\" <alice@x.example>").unwrap();
        assert_eq!(a.name.as_deref(), Some("Smith, Alice"));
        assert!(parse_address("bob@x.example").unwrap().name.is_none());
        assert!(parse_address("not an email").is_err());
        assert!(parse_address("bob@localhost").is_err());
        let l = parse_address_list(&["a@x.example, Smith, John <j@x.example>; c@y.example.org".into()]).unwrap();
        let emails: Vec<_> = l.iter().map(|a| a.email.as_str()).collect();
        assert_eq!(emails, ["a@x.example", "j@x.example", "c@y.example.org"]);
        assert_eq!(l[1].name.as_deref(), Some("Smith, John"));
        assert!(parse_address_list(&["a@x.example, nobody".into()]).is_err());
    }

    #[test]
    fn html_detection_and_conversion() {
        assert!(looks_like_html("<p>Hi</p>"));
        assert!(looks_like_html("Line<br/>two"));
        assert!(looks_like_html("x <b class=\"y\">bold</b>"));
        assert!(!looks_like_html("a < b and c > d"));
        assert!(!looks_like_html("email me at <bob@x.example>"));
        assert!(!looks_like_html("1 <2"));
        assert_eq!(text_to_html("Hi Bob,\n\nA & B <ok>\nline 2\n"), "<p>Hi Bob,</p>\n<p>A &amp; B &lt;ok&gt;<br>\nline 2</p>");
    }

    #[test]
    fn subjects() {
        assert_eq!(reply_subject("Lunch"), "RE: Lunch");
        assert_eq!(reply_subject("Re: Lunch"), "RE: Lunch");
        assert_eq!(reply_subject("RE: re: Lunch"), "RE: Lunch");
        assert_eq!(reply_subject("Regarding lunch"), "RE: Regarding lunch");
    }

    #[test]
    fn excerpts() {
        let body = "Sounds good.\n\n\n\nSee you then.\n\nOn Mon, 2 Nov 2026 Bob wrote:\n> earlier";
        assert_eq!(excerpt(body, 1500), "Sounds good.\n\nSee you then.");
        let outlook = "Yes.\n________________________________\nFrom: Bob\nSent: Monday\nOld text";
        assert_eq!(excerpt(outlook, 1500), "Yes.");
        let outlook2 = "Fine.\r\nFrom: Bob <b@x.example>\r\nSent: Monday\r\nOld";
        assert_eq!(excerpt(outlook2, 1500), "Fine.");
        assert_eq!(excerpt("abcdef", 3), "abc...");
    }

    #[test]
    fn data_uris_and_truncation() {
        let h = "<img src=\"data:image/png;base64,AAAA\"><img src='data:x'>tail";
        assert_eq!(
            strip_data_uris(h),
            "<img src=\"data:,(embedded image omitted)\"><img src='data:,(embedded image omitted)'>tail"
        );
        assert_eq!(truncate_chars("héllo", 2), ("hé".to_string(), true));
        assert_eq!(truncate_chars("hi", 2), ("hi".to_string(), false));
    }

    #[test]
    fn dates() {
        assert_eq!(iso(0), None);
        let s = iso(1_700_000_000).unwrap();
        assert_eq!(DateTime::parse_from_rfc3339(&s).unwrap().timestamp(), 1_700_000_000);
        assert_eq!(parse_when("2023-11-14T22:13:20Z", false), Some(1_700_000_000));
        let start = parse_when("2026-10-01", false).unwrap();
        let end = parse_when("2026-10-01", true).unwrap();
        assert!(end - start >= 23 * 3600 && end - start <= 25 * 3600);
        assert!(parse_when("2026-10-01T09:30", false).is_some());
        assert!(parse_when("yesterday", false).is_none());
    }
}
