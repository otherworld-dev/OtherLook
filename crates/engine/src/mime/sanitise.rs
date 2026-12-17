//! HTML sanitising for display. Everything goes through ammonia with an
//! allow-list wide enough for real-world mail layouts (tables, fonts, inline
//! styles, `<style>` blocks) and nothing that runs code, submits forms, embeds
//! frames or loads remote content without the user asking.
//!
//! Remote images: ammonia's `attribute_filter` can change an attribute's value
//! but not its name, so a remote `src` is rewritten to a private marker scheme
//! and the marker is turned into `data-remote-src` on the serialised output.
//! Attribute values are always double-quoted with `"` escaped, so the marker
//! can't be forged from inside another attribute.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use super::text::{find_ci, skip_tag};

const REMOTE_SRC_MARK: &str = "x-otherlook-remote-src:";
const REMOTE_BG_MARK: &str = "x-otherlook-remote-bg:";

const TAGS: &[&str] = &[
    "a", "abbr", "acronym", "address", "area", "article", "aside", "b", "bdi", "bdo", "big",
    "blockquote", "br", "caption", "center", "cite", "code", "col", "colgroup", "data", "dd",
    "del", "details", "dfn", "div", "dl", "dt", "em", "figcaption", "figure", "font", "footer",
    "h1", "h2", "h3", "h4", "h5", "h6", "header", "hgroup", "hr", "i", "img", "ins", "kbd", "li",
    "main", "map", "mark", "nav", "ol", "p", "pre", "q", "rp", "rt", "rtc", "ruby", "s", "samp",
    "section", "small", "span", "strike", "strong", "style", "sub", "summary", "sup", "table",
    "tbody", "td", "tfoot", "th", "thead", "time", "tr", "tt", "u", "ul", "var", "wbr",
];

/// Removed together with everything inside them.
const CLEAN_CONTENT_TAGS: &[&str] = &[
    "script", "title", "noscript", "iframe", "frame", "frameset", "object", "embed", "applet",
    "noembed", "noframes", "template", "xml", "select", "audio", "video", "canvas", "svg", "math",
];

const GENERIC_ATTRIBUTES: &[&str] = &[
    "align", "background", "bgcolor", "border", "class", "dir", "height", "id", "lang", "style",
    "title", "valign", "width",
];

const URL_SCHEMES: &[&str] = &["http", "https", "mailto", "tel", "sms", "cid", "data", "webcal"];

fn tag_attributes() -> HashMap<&'static str, HashSet<&'static str>> {
    let table: &[(&str, &[&str])] = &[
        ("a", &["href", "hreflang", "name"]),
        ("area", &["href", "alt", "shape", "coords"]),
        ("map", &["name"]),
        ("img", &["src", "alt", "hspace", "vspace", "usemap"]),
        ("table", &["cellpadding", "cellspacing", "frame", "rules", "summary", "char", "charoff"]),
        ("td", &["colspan", "rowspan", "nowrap", "abbr", "scope", "headers", "char", "charoff"]),
        ("th", &["colspan", "rowspan", "nowrap", "abbr", "scope", "headers", "char", "charoff"]),
        ("tr", &["char", "charoff"]),
        ("tbody", &["char", "charoff"]),
        ("thead", &["char", "charoff"]),
        ("tfoot", &["char", "charoff"]),
        ("col", &["span", "char", "charoff"]),
        ("colgroup", &["span", "char", "charoff"]),
        ("font", &["face", "size", "color"]),
        ("hr", &["size", "noshade", "color"]),
        ("ol", &["start", "type", "reversed"]),
        ("ul", &["type"]),
        ("li", &["value", "type"]),
        ("blockquote", &["type"]),
        ("time", &["datetime"]),
        ("del", &["datetime"]),
        ("ins", &["datetime"]),
        ("data", &["value"]),
        ("bdo", &["dir"]),
        ("style", &["type", "media"]),
    ];
    table.iter().map(|(t, attrs)| (*t, attrs.iter().copied().collect())).collect()
}

#[derive(Debug, PartialEq)]
enum UrlKind {
    Cid,
    DataImage,
    Remote,
    Other,
}

/// Classifies a URL the way a browser would read it: tabs/newlines removed,
/// surrounding whitespace trimmed, backslashes treated as slashes.
fn classify_url(value: &str) -> UrlKind {
    let n: String = value
        .chars()
        .filter(|c| !matches!(c, '\t' | '\n' | '\r'))
        .collect::<String>()
        .trim_matches(|c: char| c <= ' ')
        .replace('\\', "/")
        .to_ascii_lowercase();
    if n.starts_with("cid:") {
        UrlKind::Cid
    } else if n.starts_with("data:image/") {
        UrlKind::DataImage
    } else if n.starts_with("http:") || n.starts_with("https:") || n.starts_with("//") {
        UrlKind::Remote
    } else {
        UrlKind::Other
    }
}

fn filter_attribute<'u>(
    element: &str,
    attribute: &str,
    value: &'u str,
    remote: &AtomicBool,
) -> Option<Cow<'u, str>> {
    match attribute {
        "src" | "background" => match classify_url(value) {
            UrlKind::Cid | UrlKind::DataImage => Some(Cow::Borrowed(value)),
            UrlKind::Remote => {
                remote.store(true, Ordering::Relaxed);
                let mark = if attribute == "src" { REMOTE_SRC_MARK } else { REMOTE_BG_MARK };
                Some(Cow::Owned(format!("{mark}{}", value.trim())))
            }
            UrlKind::Other => None,
        },
        "href" if matches!(element, "a" | "area") => {
            let trimmed = value.trim();
            let lower = trimmed.to_ascii_lowercase();
            // ammonia has already refused schemes outside URL_SCHEMES, so a
            // value is either one of those or relative.
            let has_scheme = lower
                .find(':')
                .is_some_and(|colon| !lower[..colon].contains(['/', '?', '#']));
            if lower.starts_with("data:") || lower.starts_with("cid:") {
                None
            } else if has_scheme || trimmed.starts_with('#') {
                Some(Cow::Borrowed(value))
            } else {
                // Protocol-relative links would resolve against the app's own origin, so
                // they get https; other relative links mean nothing outside the sender's
                // site and are dropped.
                trimmed.strip_prefix("//").map(|rest| Cow::Owned(format!("https://{rest}")))
            }
        }
        "style" => {
            let css = sanitise_css(value, remote);
            if css.trim().is_empty() {
                None
            } else {
                Some(Cow::Owned(css))
            }
        }
        _ => Some(Cow::Borrowed(value)),
    }
}

/// Sanitises HTML for display. Returns the clean HTML and whether any remote
/// content (images, backgrounds, CSS `url()`s) was found and neutralised.
/// Remote `<img src>` becomes `data-remote-src`, remote `background` becomes
/// `data-remote-background`; `cid:` and `data:image/*` sources are kept.
pub fn sanitise_html(html: &str) -> (String, bool) {
    let remote = Arc::new(AtomicBool::new(false));
    let flag = remote.clone();

    let mut builder = ammonia::Builder::default();
    builder
        .tags(TAGS.iter().copied().collect())
        .clean_content_tags(CLEAN_CONTENT_TAGS.iter().copied().collect())
        .generic_attributes(GENERIC_ATTRIBUTES.iter().copied().collect())
        .tag_attributes(tag_attributes())
        .url_schemes(URL_SCHEMES.iter().copied().collect())
        .url_relative(ammonia::UrlRelative::PassThrough)
        .link_rel(Some("noopener noreferrer"))
        .set_tag_attribute_value("a", "target", "_blank")
        .set_tag_attribute_value("area", "target", "_blank")
        .strip_comments(true)
        .attribute_filter(move |element, attribute, value| {
            filter_attribute(element, attribute, value, &flag)
        });
    let cleaned = builder.clean(&limit_nesting(html)).to_string();

    let cleaned = cleaned
        .replace(&format!(" src=\"{REMOTE_SRC_MARK}"), " data-remote-src=\"")
        .replace(&format!(" background=\"{REMOTE_BG_MARK}"), " data-remote-background=\"");
    let cleaned = sanitise_style_elements(cleaned, &remote);
    let found = remote.load(Ordering::Relaxed);
    (cleaned, found)
}

/// Sanitises a signature (an imported one, say) for keeping and sending. Inline styles and
/// table attributes survive, since signatures are laid out with them; `<style>` blocks,
/// `class`, `id` and `background` don't, as they would restyle whatever the signature is
/// shown in. Remote pictures are removed rather than marked, because the send path turns
/// marked ones back into real addresses. Returns the HTML and whether a remote picture (or
/// a remote CSS `url()`) was left out.
pub fn sanitise_signature(html: &str) -> (String, bool) {
    let remote = Arc::new(AtomicBool::new(false));
    let flag = remote.clone();
    let tags: HashSet<&str> = TAGS.iter().copied().filter(|t| *t != "style").collect();
    let mut clean_content: HashSet<&str> = CLEAN_CONTENT_TAGS.iter().copied().collect();
    clean_content.insert("style");
    let generic: HashSet<&str> = GENERIC_ATTRIBUTES
        .iter()
        .copied()
        .filter(|a| !matches!(*a, "class" | "id" | "background"))
        .collect();
    let mut builder = ammonia::Builder::default();
    builder
        .tags(tags)
        .clean_content_tags(clean_content)
        .generic_attributes(generic)
        .tag_attributes({
            let mut attrs = tag_attributes();
            attrs.remove("style");
            attrs
        })
        .url_schemes(URL_SCHEMES.iter().copied().collect())
        .url_relative(ammonia::UrlRelative::Deny)
        .link_rel(None)
        .strip_comments(true)
        .attribute_filter(move |element, attribute, value| match attribute {
            "src" => match classify_url(value) {
                UrlKind::DataImage => Some(Cow::Borrowed(value)),
                UrlKind::Remote => {
                    flag.store(true, Ordering::Relaxed);
                    None
                }
                UrlKind::Cid | UrlKind::Other => None,
            },
            _ => filter_attribute(element, attribute, value, &flag),
        });
    let cleaned = drop_img_without_src(&builder.clean(&limit_nesting(html)).to_string());
    (cleaned, remote.load(Ordering::Relaxed))
}

/// Removes `<img>` tags left with no `src`. Works on ammonia's output: lower-case names,
/// double-quoted attributes (which may hold a `>`), and a `<` in text always escaped.
fn drop_img_without_src(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(start) = rest.find("<img") {
        out.push_str(&rest[..start]);
        let mut quoted = false;
        let end = rest[start..]
            .char_indices()
            .find(|&(_, c)| {
                if c == '"' {
                    quoted = !quoted;
                }
                c == '>' && !quoted
            })
            .map_or(rest.len(), |(e, _)| start + e + 1);
        let tag = &rest[start..end];
        if tag.contains(" src=\"") {
            out.push_str(tag);
        }
        rest = &rest[end..];
    }
    out.push_str(rest);
    out
}

/// Runs the CSS sanitiser over the content of every `<style>` element in
/// ammonia's serialised output. In that output `<` never appears in text or
/// raw-text content, and attribute values are double-quoted, so a simple scan
/// finds the real elements.
fn sanitise_style_elements(html: String, remote: &AtomicBool) -> String {
    if !html.contains("<style") {
        return html;
    }
    let b = html.as_bytes();
    let mut out = String::with_capacity(html.len());
    let mut last = 0;
    let mut i = 0;
    while i < b.len() {
        if b[i] != b'<' {
            i += 1;
            continue;
        }
        i += 1;
        let closing = b.get(i) == Some(&b'/');
        if closing {
            i += 1;
        }
        let name_start = i;
        while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'-' || b[i] == b':') {
            i += 1;
        }
        let is_style = !closing && html[name_start..i].eq_ignore_ascii_case("style");
        let mut in_quote = false;
        while i < b.len() {
            match b[i] {
                b'"' => in_quote = !in_quote,
                b'>' if !in_quote => {
                    i += 1;
                    break;
                }
                _ => {}
            }
            i += 1;
        }
        if is_style {
            let end = find_ci(b, i, b"</style").unwrap_or(b.len());
            out.push_str(&html[last..i]);
            out.push_str(&sanitise_css(&html[i..end], remote));
            last = end;
            i = end;
        }
    }
    out.push_str(&html[last..]);
    out
}

/// Deepest element nesting passed on to the HTML parser. html5ever does work
/// proportional to the depth of the open-element stack for many start tags,
/// so hostile input with tens of thousands of nested elements would take
/// quadratic time. Real mail stays far below this, even long reply chains.
const MAX_NESTING: usize = 400;

/// Elements that never take an end tag or are closed implicitly by their
/// siblings; they don't count towards nesting depth.
fn is_uncounted(name: &str) -> bool {
    matches!(
        name,
        "area" | "base" | "br" | "col" | "embed" | "hr" | "img" | "input" | "link" | "meta"
            | "param" | "source" | "track" | "wbr" | "p" | "li" | "dt" | "dd" | "option"
            | "optgroup" | "tr" | "td" | "th" | "thead" | "tbody" | "tfoot" | "colgroup"
            | "caption" | "rb" | "rt" | "rtc" | "rp" | "html" | "head" | "body"
    )
}

fn is_raw_text(name: &str) -> bool {
    matches!(
        name,
        "script" | "style" | "textarea" | "title" | "xmp" | "iframe" | "noembed" | "noframes"
            | "noscript" | "plaintext"
    )
}

/// Drops start tags (and their matching end tags) nested deeper than
/// [`MAX_NESTING`]. Depth is estimated with a light scan; the result still
/// goes through ammonia, so this only has to bound the work, not be exact.
fn limit_nesting(html: &str) -> Cow<'_, str> {
    if html.len() < MAX_NESTING * 3 {
        return Cow::Borrowed(html);
    }
    let b = html.as_bytes();
    let mut out: Option<String> = None;
    let mut depth = 0usize;
    let mut dropped = 0usize;
    let mut last = 0;
    let mut i = 0;
    while i < b.len() {
        if b[i] != b'<' {
            i += 1;
            continue;
        }
        let tag_start = i;
        if b[i..].starts_with(b"<!--") {
            i = find_ci(b, i + 4, b"-->").map(|p| p + 3).unwrap_or(b.len());
            continue;
        }
        let closing = b.get(i + 1) == Some(&b'/');
        let name_start = i + 1 + closing as usize;
        if !b.get(name_start).is_some_and(|c| c.is_ascii_alphabetic()) {
            i += 1;
            continue;
        }
        let mut name_end = name_start;
        while name_end < b.len() && (b[name_end].is_ascii_alphanumeric() || b[name_end] == b'-' || b[name_end] == b':') {
            name_end += 1;
        }
        let name = html[name_start..name_end].to_ascii_lowercase();
        i = skip_tag(b, name_end);
        let self_closing = i >= 2 && b[i - 2] == b'/';

        if !closing && is_raw_text(&name) {
            let close = format!("</{name}");
            i = match find_ci(b, i, close.as_bytes()) {
                Some(p) => skip_tag(b, p + close.len()),
                None => b.len(),
            };
            continue;
        }
        if is_uncounted(&name) || (self_closing && !closing) {
            continue;
        }
        let drop_tag = if closing {
            if dropped > 0 {
                dropped -= 1;
                true
            } else {
                depth = depth.saturating_sub(1);
                false
            }
        } else if depth >= MAX_NESTING {
            dropped += 1;
            true
        } else {
            depth += 1;
            false
        };
        if drop_tag {
            let o = out.get_or_insert_with(|| String::with_capacity(html.len()));
            o.push_str(&html[last..tag_start]);
            last = i;
        }
    }
    match out {
        None => Cow::Borrowed(html),
        Some(mut o) => {
            o.push_str(&html[last..]);
            Cow::Owned(o)
        }
    }
}

/// Neutralises the dangerous and the remote parts of a CSS fragment (a style
/// attribute or a `<style>` block):
/// - escapes are decoded first, so `u\72l(` can't hide a `url(`;
/// - comments are removed;
/// - `url(...)` pointing anywhere but `cid:`/`data:image/` becomes `none`;
/// - `image-set()`, `image()`, `cross-fade()`, `element()`, `src()` and
///   `expression()` become `none`;
/// - `@import` rules are removed, `-moz-binding`/`behavior` renamed so they are ignored;
/// - `<` is removed so a `<style>` block can never close early.
///
/// Sets `remote` if anything remote was referenced.
pub(crate) fn sanitise_css(css: &str, remote: &AtomicBool) -> String {
    let decoded = decode_css_escapes(css);
    let no_comments = strip_css_comments(&decoded);
    let s: Cow<str> = if no_comments.contains('<') {
        // `<!--`/`-->` wrappers (Outlook puts them in every <style>) are no-op
        // tokens in CSS; drop them whole so the first rule survives, then any
        // other `<`.
        Cow::Owned(no_comments.replace("<!--", " ").replace("-->", " ").replace('<', ""))
    } else {
        no_comments
    };
    if !s.contains('(') && !s.contains('@') && !s.contains("binding") && !s.contains("behavior")
    {
        return s.into_owned();
    }

    let lower = s.to_ascii_lowercase();
    let b = s.as_bytes();
    let lb = lower.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut last = 0;
    let mut i = 0;

    const BLOCKED_FUNCTIONS: &[&str] = &[
        "-webkit-image-set(",
        "image-set(",
        "-webkit-cross-fade(",
        "cross-fade(",
        "-moz-element(",
        "element(",
        "expression(",
        "image(",
        "src(",
    ];

    while i < b.len() {
        let rest = &lb[i..];
        let at_ident_start = i == 0 || !is_ident_byte(lb[i - 1]);
        if at_ident_start && rest.starts_with(b"url(") {
            let (end, arg) = function_end(&s, i + 4);
            out.push_str(&s[last..i]);
            match classify_url(strip_quotes(arg)) {
                UrlKind::Cid | UrlKind::DataImage => out.push_str(&s[i..end]),
                UrlKind::Remote => {
                    remote.store(true, Ordering::Relaxed);
                    out.push_str("none");
                }
                UrlKind::Other => out.push_str("none"),
            }
            last = end;
            i = end;
            continue;
        }
        if at_ident_start {
            if let Some(f) = BLOCKED_FUNCTIONS.iter().find(|f| rest.starts_with(f.as_bytes())) {
                let (end, arg) = function_end(&s, i + f.len());
                if looks_remote(arg) {
                    remote.store(true, Ordering::Relaxed);
                }
                out.push_str(&s[last..i]);
                out.push_str("none");
                last = end;
                i = end;
                continue;
            }
        }
        if rest.starts_with(b"@import") {
            let stmt_end = lower[i..].find(';').map(|p| i + p).unwrap_or(b.len());
            if looks_remote(&s[i..stmt_end]) {
                remote.store(true, Ordering::Relaxed);
            }
            // Drop the whole rule.
            out.push_str(&s[last..i]);
            last = (stmt_end + 1).min(b.len());
            i = last;
            continue;
        }
        if rest.starts_with(b"-moz-binding") || rest.starts_with(b"behavior") {
            out.push_str(&s[last..i]);
            out.push_str("x-blocked-");
            last = i;
            // Step past the word so it isn't matched again.
            i += if rest.starts_with(b"behavior") { "behavior".len() } else { "-moz-binding".len() };
            continue;
        }
        i += 1;
    }
    out.push_str(&s[last..]);
    out
}

fn is_ident_byte(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'-' || c == b'_' || c >= 0x80
}

fn looks_remote(s: &str) -> bool {
    let l = s.to_ascii_lowercase();
    l.contains("http:") || l.contains("https:") || l.contains("//")
}

fn strip_quotes(arg: &str) -> &str {
    let t = arg.trim();
    let t = t.strip_prefix(['"', '\'']).unwrap_or(t);
    t.strip_suffix(['"', '\'']).unwrap_or(t).trim()
}

/// Finds the end of a CSS function whose argument starts at `start`. Returns
/// the index just past the closing `)` (or the end of input) and the argument.
fn function_end(s: &str, start: usize) -> (usize, &str) {
    let b = s.as_bytes();
    let mut i = start;
    let mut depth = 0usize;
    let mut quote: Option<u8> = None;
    while i < b.len() {
        let c = b[i];
        match quote {
            Some(q) => {
                if c == b'\\' {
                    i += 1;
                } else if c == q {
                    quote = None;
                }
            }
            None => match c {
                b'"' | b'\'' => quote = Some(c),
                b'(' => depth += 1,
                b')' => {
                    if depth == 0 {
                        return (i + 1, &s[start..i]);
                    }
                    depth -= 1;
                }
                _ => {}
            },
        }
        i += 1;
    }
    (b.len(), &s[start.min(b.len())..])
}

fn strip_css_comments(s: &str) -> Cow<'_, str> {
    if !s.contains("/*") {
        return Cow::Borrowed(s);
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(p) = rest.find("/*") {
        out.push_str(&rest[..p]);
        out.push(' ');
        rest = match rest[p + 2..].find("*/") {
            Some(e) => &rest[p + 2 + e + 2..],
            None => "",
        };
    }
    out.push_str(rest);
    Cow::Owned(out)
}

/// Decodes CSS escapes (`\75`, `\u`) so later checks see what the browser
/// sees. Escapes that would produce a quote, a backslash, `<`, or a control
/// character are kept as written so strings and the HTML context stay intact.
fn decode_css_escapes(s: &str) -> Cow<'_, str> {
    if !s.contains('\\') {
        return Cow::Borrowed(s);
    }
    let mut out = String::with_capacity(s.len());
    let mut chars = s.char_indices().peekable();
    while let Some((start, c)) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        let Some(&(_, next)) = chars.peek() else {
            out.push('\\');
            break;
        };
        if next.is_ascii_hexdigit() {
            let mut value: u32 = 0;
            let mut digits = 0;
            let mut end = start + 1;
            while let Some(&(idx, h)) = chars.peek() {
                if digits < 6 && h.is_ascii_hexdigit() {
                    value = value * 16 + h.to_digit(16).unwrap_or(0);
                    digits += 1;
                    end = idx + h.len_utf8();
                    chars.next();
                } else {
                    break;
                }
            }
            if let Some(&(idx, w)) = chars.peek() {
                if w == ' ' || w == '\t' || w == '\n' {
                    end = idx + 1;
                    chars.next();
                }
            }
            let decoded = match value {
                0 => '\u{FFFD}',
                _ => char::from_u32(value).unwrap_or('\u{FFFD}'),
            };
            if keep_escaped(decoded) {
                out.push_str(&s[start..end]);
            } else {
                out.push(decoded);
            }
        } else if keep_escaped(next) || next == '\n' || next == '\r' {
            out.push('\\');
            out.push(next);
            chars.next();
        } else {
            out.push(next);
            chars.next();
        }
    }
    Cow::Owned(out)
}

fn keep_escaped(c: char) -> bool {
    matches!(c, '"' | '\'' | '\\' | '<') || c.is_control()
}
