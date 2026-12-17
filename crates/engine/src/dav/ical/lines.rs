//! A lossless content-line store shared by vCard and iCalendar.
//!
//! Text is unfolded into logical lines and parsed into a tree of components and
//! properties, but every property keeps the exact physical lines it was read from. When the
//! tree is written back, untouched properties are emitted verbatim; only properties whose
//! value or parameters were changed are re-serialised (folded at 75 octets, UTF-8-safe).
//! Output always uses CRLF.

use std::fmt::Write as _;

#[derive(Debug, Clone, PartialEq)]
pub struct Param {
    /// Upper-cased.
    pub name: String,
    /// Unquoted, RFC 6868 caret-decoded.
    pub values: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct Prop {
    /// The physical lines this property was read from (no line endings). Cleared when the
    /// value or parameters change, so the property is re-serialised.
    orig: Option<Vec<String>>,
    /// Everything before the value's colon, as read. Cleared when the name, group or
    /// parameters change.
    head: Option<String>,
    pub group: Option<String>,
    /// Upper-cased. Empty for a line that couldn't be parsed (kept verbatim).
    pub name: String,
    params: Vec<Param>,
    /// Raw value (still escaped).
    value: String,
}

impl Prop {
    pub fn new(name: &str, value: &str) -> Prop {
        Prop {
            orig: None,
            head: None,
            group: None,
            name: name.to_ascii_uppercase(),
            params: Vec::new(),
            value: value.to_string(),
        }
    }

    pub fn with_params(mut self, params: Vec<Param>) -> Prop {
        self.params = params;
        self
    }

    pub fn with_group(mut self, group: Option<String>) -> Prop {
        self.group = group;
        self
    }

    pub fn is(&self, name: &str) -> bool {
        self.name.eq_ignore_ascii_case(name)
    }

    pub fn value(&self) -> &str {
        &self.value
    }

    pub fn params(&self) -> &[Param] {
        &self.params
    }

    pub fn set_group(&mut self, group: Option<String>) {
        if self.group != group {
            self.group = group;
            self.touch_head();
        }
    }

    pub fn set_value(&mut self, value: &str) {
        if self.value != value || self.orig.is_none() {
            self.value = value.to_string();
            self.orig = None;
        }
    }

    pub fn param(&self, name: &str) -> Option<&str> {
        self.params
            .iter()
            .find(|p| p.name.eq_ignore_ascii_case(name))
            .and_then(|p| p.values.first())
            .map(|s| s.as_str())
    }

    /// All values of every parameter with this name (`TYPE=a,b;TYPE=c` gives a, b, c).
    pub fn param_values(&self, name: &str) -> Vec<&str> {
        self.params
            .iter()
            .filter(|p| p.name.eq_ignore_ascii_case(name))
            .flat_map(|p| p.values.iter().map(|v| v.as_str()))
            .collect()
    }

    pub fn has_param(&self, name: &str) -> bool {
        self.params.iter().any(|p| p.name.eq_ignore_ascii_case(name))
    }

    pub fn set_param(&mut self, name: &str, values: &[&str]) {
        let name = name.to_ascii_uppercase();
        let values: Vec<String> = values.iter().map(|s| s.to_string()).collect();
        if let Some(i) = self.params.iter().position(|p| p.name == name) {
            if self.params[i].values == values && self.params.iter().filter(|p| p.name == name).count() == 1 {
                return;
            }
            self.params[i].values = values;
            let mut seen = false;
            self.params.retain(|p| {
                if p.name != name {
                    return true;
                }
                let keep = !seen;
                seen = true;
                keep
            });
        } else {
            self.params.push(Param { name, values });
        }
        self.touch_head();
    }

    pub fn remove_param(&mut self, name: &str) {
        let before = self.params.len();
        self.params.retain(|p| !p.name.eq_ignore_ascii_case(name));
        if self.params.len() != before {
            self.touch_head();
        }
    }

    pub fn set_params(&mut self, params: Vec<Param>) {
        if self.params != params {
            self.params = params;
            self.touch_head();
        }
    }

    fn touch_head(&mut self) {
        self.head = None;
        self.orig = None;
    }

    fn render_head(&self) -> String {
        if let Some(h) = &self.head {
            return h.clone();
        }
        let mut s = String::new();
        if let Some(g) = &self.group {
            s.push_str(g);
            s.push('.');
        }
        s.push_str(&self.name);
        for p in &self.params {
            s.push(';');
            s.push_str(&p.name);
            s.push('=');
            for (i, v) in p.values.iter().enumerate() {
                if i > 0 {
                    s.push(',');
                }
                let enc = caret_encode(v);
                if enc.contains([':', ';', ',']) || enc.contains(' ') && enc.trim() != enc {
                    s.push('"');
                    s.push_str(&enc.replace('"', "'"));
                    s.push('"');
                } else {
                    s.push_str(&enc);
                }
            }
        }
        s
    }

    fn write_to(&self, out: &mut String) {
        if let Some(lines) = &self.orig {
            for l in lines {
                out.push_str(l);
                out.push_str("\r\n");
            }
            return;
        }
        let line = format!("{}:{}", self.render_head(), self.value);
        fold_into(&line, out);
    }

    /// The logical (unfolded) line, for comparisons in tests.
    #[cfg(test)]
    pub fn logical(&self) -> String {
        format!("{}:{}", self.render_head(), self.value)
    }
}

#[derive(Debug, Clone)]
pub enum Node {
    Prop(Prop),
    Comp(Component),
}

#[derive(Debug, Clone)]
pub struct Component {
    /// Upper-cased; empty for the document root.
    pub name: String,
    begin: Option<Vec<String>>,
    end: Option<Vec<String>>,
    pub nodes: Vec<Node>,
}

impl Component {
    pub fn new(name: &str) -> Component {
        Component { name: name.to_ascii_uppercase(), begin: None, end: None, nodes: Vec::new() }
    }

    pub fn is(&self, name: &str) -> bool {
        self.name.eq_ignore_ascii_case(name)
    }

    pub fn props(&self) -> impl Iterator<Item = &Prop> {
        self.nodes.iter().filter_map(|n| match n {
            Node::Prop(p) => Some(p),
            _ => None,
        })
    }

    pub fn props_mut(&mut self) -> impl Iterator<Item = &mut Prop> {
        self.nodes.iter_mut().filter_map(|n| match n {
            Node::Prop(p) => Some(p),
            _ => None,
        })
    }

    pub fn comps(&self) -> impl Iterator<Item = &Component> {
        self.nodes.iter().filter_map(|n| match n {
            Node::Comp(c) => Some(c),
            _ => None,
        })
    }

    pub fn prop(&self, name: &str) -> Option<&Prop> {
        self.props().find(|p| p.is(name))
    }

    pub fn prop_mut(&mut self, name: &str) -> Option<&mut Prop> {
        self.props_mut().find(|p| p.is(name))
    }

    pub fn all<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Prop> + 'a {
        self.props().filter(move |p| p.is(name))
    }

    pub fn value(&self, name: &str) -> Option<&str> {
        self.prop(name).map(|p| p.value())
    }

    /// Unescaped text value of the first property with this name.
    pub fn text(&self, name: &str) -> Option<String> {
        self.prop(name).map(|p| unescape(p.value()))
    }

    pub fn remove_all(&mut self, name: &str) -> usize {
        let before = self.nodes.len();
        self.nodes.retain(|n| !matches!(n, Node::Prop(p) if p.is(name)));
        before - self.nodes.len()
    }

    /// Insert a property after the last property with the same name, else after the last
    /// property (before any sub-component).
    pub fn insert_prop(&mut self, prop: Prop) {
        let same = self.nodes.iter().rposition(|n| matches!(n, Node::Prop(p) if p.name == prop.name));
        let at = match same {
            Some(i) => i + 1,
            None => self.nodes.iter().rposition(|n| matches!(n, Node::Prop(_))).map(|i| i + 1).unwrap_or(0),
        };
        self.nodes.insert(at, Node::Prop(prop));
    }

    /// Replace the value of the first property with this name (keeping its parameters),
    /// or insert one.
    pub fn set(&mut self, name: &str, value: &str) {
        match self.prop_mut(name) {
            Some(p) => p.set_value(value),
            None => self.insert_prop(Prop::new(name, value)),
        }
    }

    /// Set a property to exactly one line with these parameters and this value; drops any
    /// duplicates. Untouched when it already matches.
    pub fn set_with_params(&mut self, name: &str, params: Vec<Param>, value: &str) {
        let mut first = true;
        let mut found = false;
        self.nodes.retain_mut(|n| {
            if let Node::Prop(p) = n {
                if p.is(name) {
                    if first {
                        first = false;
                        found = true;
                        p.set_params(params.clone());
                        p.set_value(value);
                        return true;
                    }
                    return false;
                }
            }
            true
        });
        if !found {
            self.insert_prop(Prop::new(name, value).with_params(params));
        }
    }

    pub fn comp(&self, name: &str) -> Option<&Component> {
        self.comps().find(|c| c.is(name))
    }

    pub fn push_comp(&mut self, c: Component) {
        self.nodes.push(Node::Comp(c));
    }

    pub fn write_to(&self, out: &mut String) {
        if !self.name.is_empty() {
            match &self.begin {
                Some(lines) => lines.iter().for_each(|l| {
                    out.push_str(l);
                    out.push_str("\r\n");
                }),
                None => {
                    let _ = write!(out, "BEGIN:{}\r\n", self.name);
                }
            }
        }
        for n in &self.nodes {
            match n {
                Node::Prop(p) => p.write_to(out),
                Node::Comp(c) => c.write_to(out),
            }
        }
        if !self.name.is_empty() {
            match &self.end {
                Some(lines) => lines.iter().for_each(|l| {
                    out.push_str(l);
                    out.push_str("\r\n");
                }),
                None => {
                    let _ = write!(out, "END:{}\r\n", self.name);
                }
            }
        }
    }

    pub fn serialize(&self) -> String {
        let mut out = String::new();
        self.write_to(&mut out);
        out
    }
}

/// Deepest component nesting accepted. Real data nests three deep (VCALENDAR > VEVENT >
/// VALARM); the cap keeps hostile input from overflowing the stack when the tree is
/// written out or dropped.
pub const MAX_DEPTH: usize = 32;

/// Parse text into a root component (name "") holding the top-level components.
/// Unparseable lines are kept verbatim as nameless properties; the only error is nesting
/// deeper than `MAX_DEPTH`.
pub fn parse(text: &str) -> crate::Result<Component> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut stack: Vec<Component> = vec![Component::new("")];
    for (logical, physical) in unfold(text) {
        let prop = parse_line(&logical, physical);
        if prop.name == "BEGIN" && prop.group.is_none() {
            if stack.len() > MAX_DEPTH {
                return Err(crate::Error::Invalid("calendar data is nested too deeply".into()));
            }
            let mut c = Component::new(prop.value.trim());
            c.begin = prop.orig;
            stack.push(c);
            continue;
        }
        if prop.name == "END" && prop.group.is_none() {
            let target = prop.value.trim().to_ascii_uppercase();
            if let Some(depth) = stack.iter().rposition(|c| c.name == target && !c.name.is_empty()) {
                while stack.len() > depth + 1 {
                    let c = stack.pop().expect("depth checked");
                    stack.last_mut().expect("root").nodes.push(Node::Comp(c));
                }
                let mut c = stack.pop().expect("depth checked");
                c.end = prop.orig;
                stack.last_mut().expect("root").nodes.push(Node::Comp(c));
                continue;
            }
            // An END with no matching BEGIN: keep it as an opaque line.
        }
        stack.last_mut().expect("root").nodes.push(Node::Prop(prop));
    }
    while stack.len() > 1 {
        let c = stack.pop().expect("len > 1");
        stack.last_mut().expect("root").nodes.push(Node::Comp(c));
    }
    Ok(stack.pop().expect("root"))
}

/// Split into logical lines, each with the physical lines it came from.
fn unfold(text: &str) -> Vec<(String, Vec<String>)> {
    let mut out: Vec<(String, Vec<String>)> = Vec::new();
    let mut qp_continue = false;
    for raw in text.split('\n') {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        if let Some(last) = out.last_mut() {
            if qp_continue {
                last.0.pop(); // the soft line break's '='
                last.0.push_str(line);
                last.1.push(line.to_string());
                qp_continue = line.ends_with('=');
                continue;
            }
            if line.starts_with(' ') || line.starts_with('\t') {
                last.0.push_str(&line[1..]);
                last.1.push(line.to_string());
                continue;
            }
        }
        if line.trim().is_empty() {
            continue;
        }
        out.push((line.to_string(), vec![line.to_string()]));
        // vCard 2.1 quoted-printable soft line breaks.
        let l = out.last().expect("pushed");
        if l.0.ends_with('=') {
            let head = l.0.split(':').next().unwrap_or("").to_ascii_uppercase();
            qp_continue = head.contains("QUOTED-PRINTABLE");
        }
    }
    out
}

fn parse_line(line: &str, physical: Vec<String>) -> Prop {
    let opaque = |physical: Vec<String>| Prop {
        orig: Some(physical),
        head: None,
        group: None,
        name: String::new(),
        params: Vec::new(),
        value: String::new(),
    };
    let bytes = line.as_bytes();
    // Name (with optional group) runs to the first ';' or ':'.
    let name_end = match line.find([';', ':']) {
        Some(i) => i,
        None => return opaque(physical),
    };
    let full_name = &line[..name_end];
    if full_name.is_empty() || !full_name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.' || c == '_') {
        return opaque(physical);
    }
    let (group, name) = match full_name.rfind('.') {
        Some(i) => (Some(full_name[..i].to_string()), &full_name[i + 1..]),
        None => (None, full_name),
    };
    let mut params = Vec::new();
    let mut i = name_end;
    let mut value_start = None;
    while i < bytes.len() {
        if bytes[i] == b':' {
            value_start = Some(i + 1);
            break;
        }
        // bytes[i] == b';' : parse one parameter
        i += 1;
        let pstart = i;
        let mut in_quote = false;
        while i < bytes.len() {
            match bytes[i] {
                b'"' => in_quote = !in_quote,
                b';' | b':' if !in_quote => break,
                _ => {}
            }
            i += 1;
        }
        let ptext = &line[pstart..i];
        if !ptext.is_empty() {
            params.push(parse_param(ptext));
        }
    }
    let value_start = match value_start {
        Some(v) => v,
        None => return opaque(physical),
    };
    Prop {
        orig: Some(physical),
        head: Some(line[..value_start - 1].to_string()),
        group,
        name: name.to_ascii_uppercase(),
        params,
        value: line[value_start..].to_string(),
    }
}

fn parse_param(text: &str) -> Param {
    let (name, vals) = match text.find('=') {
        Some(i) => (&text[..i], Some(&text[i + 1..])),
        None => ("TYPE", Some(text)), // vCard 2.1 bare type, e.g. TEL;HOME;VOICE
    };
    let mut values = Vec::new();
    if let Some(v) = vals {
        let mut cur = String::new();
        let mut in_quote = false;
        for c in v.chars() {
            match c {
                '"' => in_quote = !in_quote,
                ',' if !in_quote => values.push(caret_decode(&std::mem::take(&mut cur))),
                _ => cur.push(c),
            }
        }
        values.push(caret_decode(&cur));
    }
    Param { name: name.trim().to_ascii_uppercase(), values }
}

fn caret_decode(s: &str) -> String {
    if !s.contains('^') {
        return s.to_string();
    }
    let mut out = String::new();
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c == '^' {
            match it.peek() {
                Some('n') | Some('N') => {
                    out.push('\n');
                    it.next();
                }
                Some('^') => {
                    out.push('^');
                    it.next();
                }
                Some('\'') => {
                    out.push('"');
                    it.next();
                }
                _ => out.push('^'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn caret_encode(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        match c {
            '^' => out.push_str("^^"),
            '\n' => out.push_str("^n"),
            '"' => out.push_str("^'"),
            '\r' => {}
            _ => out.push(c),
        }
    }
    out
}

/// Fold one logical line into 75-octet physical lines (CRLF + space), never splitting a
/// UTF-8 character.
pub fn fold_into(line: &str, out: &mut String) {
    let mut start = 0;
    let mut limit = 75;
    let bytes = line.len();
    while bytes - start > limit {
        let mut end = start + limit;
        while !line.is_char_boundary(end) {
            end -= 1;
        }
        out.push_str(&line[start..end]);
        out.push_str("\r\n ");
        start = end;
        limit = 74;
    }
    out.push_str(&line[start..]);
    out.push_str("\r\n");
}

/// Unescape a TEXT value: `\\`, `\n`, `\N`, `\,`, `\;` (and a stray `\:`).
pub fn unescape(s: &str) -> String {
    if !s.contains('\\') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c == '\\' {
            match it.next() {
                Some('n') | Some('N') => out.push('\n'),
                Some(c @ ('\\' | ',' | ';' | ':' | '"')) => out.push(c),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Escape a TEXT value for writing.
pub fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    let s = s.replace("\r\n", "\n").replace('\r', "\n");
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            ';' => out.push_str("\\;"),
            ',' => out.push_str("\\,"),
            '\n' => out.push_str("\\n"),
            _ => out.push(c),
        }
    }
    out
}

/// Split a raw value on an unescaped separator, returning the raw (still escaped) parts.
pub fn split_unescaped(s: &str, sep: char) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0;
    let mut escaped = false;
    for (i, c) in s.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if c == '\\' {
            escaped = true;
        } else if c == sep {
            parts.push(&s[start..i]);
            start = i + c.len_utf8();
        }
    }
    parts.push(&s[start..]);
    parts
}

/// Decode a quoted-printable value (vCard 2.1 / Outlook exports).
pub fn decode_qp(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'=' {
            if let (Some(h), Some(l)) = (b.get(i + 1).and_then(|c| hex(*c)), b.get(i + 2).and_then(|c| hex(*c))) {
                out.push(h * 16 + l);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Property-for-property comparison: every logical line of `a` and `b`, in order,
    /// except the named properties.
    pub fn logical_lines(text: &str, ignore: &[&str]) -> Vec<String> {
        fn walk(c: &Component, ignore: &[&str], out: &mut Vec<String>) {
            if !c.name.is_empty() {
                out.push(format!("BEGIN:{}", c.name));
            }
            for n in &c.nodes {
                match n {
                    Node::Prop(p) => {
                        if !ignore.iter().any(|i| p.is(i)) {
                            out.push(p.logical());
                        }
                    }
                    Node::Comp(cc) => walk(cc, ignore, out),
                }
            }
            if !c.name.is_empty() {
                out.push(format!("END:{}", c.name));
            }
        }
        let mut out = Vec::new();
        walk(&parse(text).unwrap(), ignore, &mut out);
        out
    }

    #[test]
    fn dav_lines_round_trip_is_byte_exact() {
        let text = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nX-WR-CALNAME;X-A=\"a:b;c\":Name\r\nBEGIN:VEVENT\r\nSUMMARY:A very long summary that is folded over more than one physical line be\r\n cause it is long\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        let c = parse(text).unwrap();
        assert_eq!(c.serialize(), text);
        let ev = c.comp("VCALENDAR").unwrap().comp("VEVENT").unwrap();
        assert!(ev.text("SUMMARY").unwrap().ends_with("because it is long"));
        let cal = c.comp("VCALENDAR").unwrap();
        let p = cal.prop("X-WR-CALNAME").unwrap();
        assert_eq!(p.param("X-A"), Some("a:b;c"));
        assert_eq!(p.value(), "Name");
    }

    #[test]
    fn dav_lines_fold_is_utf8_safe_and_75_octets() {
        let line = format!("SUMMARY:{}", "é".repeat(100));
        let mut out = String::new();
        fold_into(&line, &mut out);
        for l in out.split("\r\n") {
            assert!(l.len() <= 75, "{} octets", l.len());
        }
        let back = parse(&out).unwrap();
        assert_eq!(back.prop("SUMMARY").unwrap().value(), "é".repeat(100));
    }

    #[test]
    fn dav_lines_escape_round_trip() {
        let s = "a,b;c\\d\nnew";
        assert_eq!(unescape(&escape(s)), s);
        assert_eq!(split_unescaped("a\\;b;c;", ';'), vec!["a\\;b", "c", ""]);
    }

    #[test]
    fn dav_lines_lf_only_and_garbage_survive() {
        let text = "BEGIN:VCARD\nVERSION:3.0\nthis is not a property\nFN:X\nEND:VCARD\n";
        let c = parse(text).unwrap();
        assert_eq!(c.serialize(), text.replace('\n', "\r\n"));
    }

    #[test]
    fn dav_lines_unterminated_and_stray_end() {
        let c = parse("END:VEVENT\r\nBEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nSUMMARY:x\r\n").unwrap();
        let out = c.serialize();
        assert!(out.ends_with("END:VEVENT\r\nEND:VCALENDAR\r\n"));
    }

    #[test]
    fn dav_lines_deep_nesting_is_an_error_not_a_crash() {
        let text = "BEGIN:X\r\n".repeat(10_000);
        let err = parse(&text).unwrap_err();
        assert!(err.to_string().contains("nested too deeply"), "{err}");
        let ok = format!("{}{}", "BEGIN:X\r\n".repeat(MAX_DEPTH), "END:X\r\n".repeat(MAX_DEPTH));
        assert_eq!(parse(&ok).unwrap().serialize(), ok);
    }
}
