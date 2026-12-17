//! HTML to plain text, entity decoding and snippets. Hand-rolled single-pass
//! scanners so they stay linear on hostile or huge input.

use std::borrow::Cow;

/// Latin-1 named entities, code points 160..=255 in order.
const LATIN1_ENTITIES: [&str; 96] = [
    "nbsp", "iexcl", "cent", "pound", "curren", "yen", "brvbar", "sect", "uml", "copy", "ordf",
    "laquo", "not", "shy", "reg", "macr", "deg", "plusmn", "sup2", "sup3", "acute", "micro",
    "para", "middot", "cedil", "sup1", "ordm", "raquo", "frac14", "frac12", "frac34", "iquest",
    "Agrave", "Aacute", "Acirc", "Atilde", "Auml", "Aring", "AElig", "Ccedil", "Egrave", "Eacute",
    "Ecirc", "Euml", "Igrave", "Iacute", "Icirc", "Iuml", "ETH", "Ntilde", "Ograve", "Oacute",
    "Ocirc", "Otilde", "Ouml", "times", "Oslash", "Ugrave", "Uacute", "Ucirc", "Uuml", "Yacute",
    "THORN", "szlig", "agrave", "aacute", "acirc", "atilde", "auml", "aring", "aelig", "ccedil",
    "egrave", "eacute", "ecirc", "euml", "igrave", "iacute", "icirc", "iuml", "eth", "ntilde",
    "ograve", "oacute", "ocirc", "otilde", "ouml", "divide", "oslash", "ugrave", "uacute", "ucirc",
    "uuml", "yacute", "thorn", "yuml",
];

const OTHER_ENTITIES: &[(&str, char)] = &[
    ("amp", '&'),
    ("lt", '<'),
    ("gt", '>'),
    ("quot", '"'),
    ("apos", '\''),
    ("ensp", '\u{2002}'),
    ("emsp", '\u{2003}'),
    ("thinsp", '\u{2009}'),
    ("zwnj", '\u{200C}'),
    ("zwj", '\u{200D}'),
    ("lrm", '\u{200E}'),
    ("rlm", '\u{200F}'),
    ("ndash", '\u{2013}'),
    ("mdash", '\u{2014}'),
    ("lsquo", '\u{2018}'),
    ("rsquo", '\u{2019}'),
    ("sbquo", '\u{201A}'),
    ("ldquo", '\u{201C}'),
    ("rdquo", '\u{201D}'),
    ("bdquo", '\u{201E}'),
    ("dagger", '\u{2020}'),
    ("Dagger", '\u{2021}'),
    ("bull", '\u{2022}'),
    ("hellip", '\u{2026}'),
    ("permil", '\u{2030}'),
    ("prime", '\u{2032}'),
    ("lsaquo", '\u{2039}'),
    ("rsaquo", '\u{203A}'),
    ("euro", '\u{20AC}'),
    ("trade", '\u{2122}'),
    ("larr", '\u{2190}'),
    ("uarr", '\u{2191}'),
    ("rarr", '\u{2192}'),
    ("darr", '\u{2193}'),
    ("harr", '\u{2194}'),
    ("minus", '\u{2212}'),
    ("le", '\u{2264}'),
    ("ge", '\u{2265}'),
    ("ne", '\u{2260}'),
    ("infin", '\u{221E}'),
    ("check", '\u{2713}'),
    ("OElig", '\u{0152}'),
    ("oelig", '\u{0153}'),
    ("Scaron", '\u{0160}'),
    ("scaron", '\u{0161}'),
    ("Yuml", '\u{0178}'),
    ("fnof", '\u{0192}'),
    ("circ", '\u{02C6}'),
    ("tilde", '\u{02DC}'),
];

fn named_entity(name: &str) -> Option<char> {
    if let Some(pos) = LATIN1_ENTITIES.iter().position(|&n| n == name) {
        return char::from_u32(160 + pos as u32);
    }
    OTHER_ENTITIES.iter().find(|(n, _)| *n == name).map(|&(_, c)| c)
}

/// Decodes HTML character references (`&amp;`, `&#233;`, `&#x2014;`, the common
/// named ones). Unknown references are left as they are.
pub(crate) fn decode_entities(s: &str) -> Cow<'_, str> {
    if !s.contains('&') {
        return Cow::Borrowed(s);
    }
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut last = 0;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'&' {
            i += 1;
            continue;
        }
        if let Some((c, consumed)) = entity_at(&s[i + 1..]) {
            out.push_str(&s[last..i]);
            out.push(c);
            i += 1 + consumed;
            last = i;
        } else {
            i += 1;
        }
    }
    out.push_str(&s[last..]);
    Cow::Owned(out)
}

/// Parses a character reference following an `&`. Returns the character and
/// how many bytes (after the `&`) it used.
fn entity_at(rest: &str) -> Option<(char, usize)> {
    let b = rest.as_bytes();
    if b.first() == Some(&b'#') {
        let (hex, start) = match b.get(1) {
            Some(b'x') | Some(b'X') => (true, 2),
            _ => (false, 1),
        };
        let mut end = start;
        while end < b.len()
            && end - start < 8
            && (if hex { b[end].is_ascii_hexdigit() } else { b[end].is_ascii_digit() })
        {
            end += 1;
        }
        if end == start {
            return None;
        }
        let n = u32::from_str_radix(&rest[start..end], if hex { 16 } else { 10 }).ok()?;
        let c = match n {
            0 => '\u{FFFD}',
            // Windows-1252 code points that HTML maps for numeric references.
            0x80..=0x9F => cp1252(n).unwrap_or('\u{FFFD}'),
            _ => char::from_u32(n).unwrap_or('\u{FFFD}'),
        };
        let used = if b.get(end) == Some(&b';') { end + 1 } else { end };
        return Some((c, used));
    }
    let mut end = 0;
    while end < b.len() && end < 10 && b[end].is_ascii_alphanumeric() {
        end += 1;
    }
    if end == 0 {
        return None;
    }
    let name = &rest[..end];
    let c = named_entity(name)?;
    if b.get(end) == Some(&b';') {
        Some((c, end + 1))
    } else if matches!(name, "amp" | "lt" | "gt" | "quot" | "nbsp" | "copy" | "reg") {
        // Legacy references that browsers accept without the semicolon.
        Some((c, end))
    } else {
        None
    }
}

fn cp1252(n: u32) -> Option<char> {
    let c = match n {
        0x80 => '\u{20AC}',
        0x82 => '\u{201A}',
        0x83 => '\u{0192}',
        0x84 => '\u{201E}',
        0x85 => '\u{2026}',
        0x86 => '\u{2020}',
        0x87 => '\u{2021}',
        0x88 => '\u{02C6}',
        0x89 => '\u{2030}',
        0x8A => '\u{0160}',
        0x8B => '\u{2039}',
        0x8C => '\u{0152}',
        0x8E => '\u{017D}',
        0x91 => '\u{2018}',
        0x92 => '\u{2019}',
        0x93 => '\u{201C}',
        0x94 => '\u{201D}',
        0x95 => '\u{2022}',
        0x96 => '\u{2013}',
        0x97 => '\u{2014}',
        0x98 => '\u{02DC}',
        0x99 => '\u{2122}',
        0x9A => '\u{0161}',
        0x9B => '\u{203A}',
        0x9C => '\u{0153}',
        0x9E => '\u{017E}',
        0x9F => '\u{0178}',
        _ => return None,
    };
    Some(c)
}

/// Escapes text for inclusion in HTML.
pub(crate) fn escape_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + s.len() / 8);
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

/// Plain text rendered as HTML that keeps its line breaks.
pub(crate) fn text_to_html(text: &str) -> String {
    format!(
        "<div style=\"white-space:pre-wrap\">{}</div>",
        escape_html(text)
    )
}

/// Accumulates text with HTML whitespace semantics: runs of whitespace collapse
/// to one space, block boundaries become line breaks.
struct TextOut {
    out: String,
    pending_space: bool,
    pending_newlines: usize,
}

impl TextOut {
    fn new(cap: usize) -> Self {
        TextOut { out: String::with_capacity(cap), pending_space: false, pending_newlines: 0 }
    }

    fn flush_breaks(&mut self) {
        if self.pending_newlines > 0 {
            if !self.out.is_empty() {
                while self.out.ends_with(' ') {
                    self.out.pop();
                }
                for _ in 0..self.pending_newlines {
                    self.out.push('\n');
                }
            }
            self.pending_newlines = 0;
            self.pending_space = false;
        } else if self.pending_space {
            if !self.out.is_empty() && !self.out.ends_with('\n') && !self.out.ends_with(' ') {
                self.out.push(' ');
            }
            self.pending_space = false;
        }
    }

    fn text(&mut self, s: &str) {
        for c in s.chars() {
            if c.is_whitespace() || c == '\u{A0}' {
                self.pending_space = true;
            } else if c == '\u{AD}' || c == '\u{200B}' || c == '\u{FEFF}' {
                // soft hyphen, zero-width space, BOM: invisible
            } else {
                self.flush_breaks();
                self.out.push(c);
            }
        }
    }

    fn pre_text(&mut self, s: &str) {
        if s.is_empty() {
            return;
        }
        self.flush_breaks();
        for c in s.chars() {
            match c {
                '\r' => {}
                '\u{A0}' => self.out.push(' '),
                _ => self.out.push(c),
            }
        }
    }

    /// Requests at least `n` line breaks before the next text.
    fn block(&mut self, n: usize) {
        if !self.out.is_empty() {
            self.pending_newlines = self.pending_newlines.max(n);
        }
    }

    fn line_break(&mut self) {
        if !self.out.is_empty() {
            self.pending_newlines = (self.pending_newlines + 1).min(2);
        }
    }

    fn literal(&mut self, s: &str) {
        self.flush_breaks();
        self.out.push_str(s);
    }

    fn finish(self) -> String {
        // Trim each line's trailing spaces and cap blank-line runs at one.
        let mut result = String::with_capacity(self.out.len());
        let mut blank_run = 0;
        for line in self.out.split('\n') {
            let line = line.trim_end();
            if line.is_empty() {
                blank_run += 1;
                if blank_run > 1 {
                    continue;
                }
            } else {
                blank_run = 0;
            }
            result.push_str(line);
            result.push('\n');
        }
        result.trim().to_string()
    }
}

pub(crate) fn find_ci(haystack: &[u8], from: usize, needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    let first = needle[0].to_ascii_lowercase();
    let mut i = from;
    while i + needle.len() <= haystack.len() {
        if haystack[i].to_ascii_lowercase() == first
            && haystack[i..i + needle.len()].eq_ignore_ascii_case(needle)
        {
            return Some(i);
        }
        i += 1;
    }
    None
}

/// Skips past the end of a tag starting at `i` (just after the tag name),
/// honouring quoted attribute values. Returns the index after `>`.
pub(crate) fn skip_tag(b: &[u8], mut i: usize) -> usize {
    let mut after_eq = false;
    while i < b.len() {
        let c = b[i];
        match c {
            b'>' => return i + 1,
            b'=' => after_eq = true,
            b'"' | b'\'' if after_eq => {
                i += 1;
                while i < b.len() && b[i] != c {
                    i += 1;
                }
                after_eq = false;
            }
            c if c.is_ascii_whitespace() => {}
            _ => after_eq = false,
        }
        i += 1;
    }
    b.len()
}

/// Converts HTML to readable plain text: tags stripped, entities decoded,
/// whitespace collapsed, paragraph and line breaks kept, script/style dropped.
pub fn html_to_text(html: &str) -> String {
    let b = html.as_bytes();
    let mut out = TextOut::new(html.len() / 2);
    let mut pre = 0usize;
    let mut i = 0;
    let mut text_start = 0;
    let mut unclosed: Vec<String> = Vec::new();

    let emit = |out: &mut TextOut, seg: &str, pre: usize| {
        if seg.is_empty() {
            return;
        }
        let decoded = decode_entities(seg);
        if pre > 0 {
            out.pre_text(&decoded);
        } else {
            out.text(&decoded);
        }
    };

    while i < b.len() {
        if b[i] != b'<' {
            i += 1;
            continue;
        }
        // Comments and declarations.
        if b[i..].starts_with(b"<!--") {
            emit(&mut out, &html[text_start..i], pre);
            i = match find_ci(b, i + 4, b"-->") {
                Some(p) => p + 3,
                None => b.len(),
            };
            text_start = i;
            continue;
        }
        if matches!(b.get(i + 1), Some(b'!') | Some(b'?')) {
            emit(&mut out, &html[text_start..i], pre);
            i = skip_tag(b, i + 2);
            text_start = i;
            continue;
        }
        let closing = b.get(i + 1) == Some(&b'/');
        let name_start = i + 1 + closing as usize;
        if !b.get(name_start).is_some_and(|c| c.is_ascii_alphabetic()) {
            // A literal '<' in text.
            i += 1;
            continue;
        }
        emit(&mut out, &html[text_start..i], pre);
        let mut name_end = name_start;
        while name_end < b.len()
            && (b[name_end].is_ascii_alphanumeric() || b[name_end] == b':' || b[name_end] == b'-')
        {
            name_end += 1;
        }
        let name = html[name_start..name_end].to_ascii_lowercase();
        i = skip_tag(b, name_end);

        if !closing && matches!(name.as_str(), "script" | "style" | "title" | "head" | "xml") {
            // Drop the element's content entirely.
            let close = format!("</{name}");
            // Once a closing tag is known to be absent, later searches would fail
            // too; remembering that keeps hostile input (thousands of unclosed
            // <title>s) linear.
            let found = if unclosed.contains(&name) {
                None
            } else {
                let found = find_ci(b, i, close.as_bytes());
                if found.is_none() {
                    unclosed.push(name.clone());
                }
                found
            };
            i = match found {
                Some(p) => skip_tag(b, p + close.len()),
                // An unclosed <head> or <title> is more likely sloppy markup than
                // a container for the whole message: keep going from here.
                None if matches!(name.as_str(), "head" | "title") => i,
                None => b.len(),
            };
            text_start = i;
            continue;
        }

        match name.as_str() {
            "br" => out.line_break(),
            "p" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "table" | "ul" | "ol" | "dl"
            | "blockquote" => out.block(2),
            "pre" => {
                out.block(2);
                if closing {
                    pre = pre.saturating_sub(1);
                } else {
                    pre += 1;
                }
            }
            "li" => {
                out.block(1);
                if !closing {
                    out.literal("- ");
                }
            }
            "div" | "tr" | "dt" | "dd" | "hr" | "caption" | "center" | "address" | "section"
            | "article" | "header" | "footer" | "nav" | "aside" | "main" | "figure"
            | "figcaption" | "form" | "fieldset" | "legend" | "details" | "summary" => {
                out.block(1)
            }
            "td" | "th" => out.pending_space = true,
            _ => {}
        }
        text_start = i;
    }
    if text_start < b.len() {
        emit(&mut out, &html[text_start..], pre);
    }
    out.finish()
}

/// The first 200 characters of `text` with whitespace collapsed, skipping
/// quoted reply lines (those starting with `>`).
pub fn snippet(text: &str) -> String {
    const MAX: usize = 200;
    let mut out = String::new();
    let mut count = 0;
    'lines: for line in text.lines() {
        if line.trim_start().starts_with('>') {
            continue;
        }
        for word in line.split_whitespace() {
            if count > 0 {
                if count >= MAX {
                    break 'lines;
                }
                out.push(' ');
                count += 1;
            }
            for c in word.chars() {
                if count >= MAX {
                    break 'lines;
                }
                out.push(c);
                count += 1;
            }
        }
    }
    out.trim_end().to_string()
}
