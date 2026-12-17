//! vCard 3.0 / 4.0 parsing and lossless editing.
//!
//! `apply` re-reads the stored card, compares it field by field with the edited
//! `Contact`, and rewrites only the properties whose modelled value changed. Everything
//! else (PHOTO, X- properties, grouped Apple labels, parameters, line folding) is written
//! back exactly as it was read.

use super::ical::lines::{self, escape, split_unescaped, unescape, Component, Node, Param, Prop};
use crate::dav_model::{Contact, LabeledValue, PostalAddress};
use crate::{Error, Result};

pub const PRODID: &str = "-//Otherworld Dev//OtherLook//EN";

/// Parse the first vCard in `raw`. `id` and `collection_id` are left at their defaults.
pub fn parse(raw: &str) -> Result<Contact> {
    let root = lines::parse(raw)?;
    let card = root.comp("VCARD").ok_or_else(|| Error::Invalid("not a vCard".into()))?;
    Ok(read_card(card))
}

/// Write `c` into the stored card `raw` (or a new vCard 3.0 when `raw` is None), changing
/// only the properties OtherLook models.
pub fn apply(raw: Option<&str>, c: &Contact) -> Result<String> {
    let mut root = match raw {
        Some(r) => lines::parse(r)?,
        None => new_card(c),
    };
    let idx = root
        .nodes
        .iter()
        .position(|n| matches!(n, Node::Comp(cc) if cc.is("VCARD")))
        .ok_or_else(|| Error::Invalid("not a vCard".into()))?;
    let Node::Comp(card) = &mut root.nodes[idx] else { unreachable!() };
    let changed = write_card(card, c, raw.is_none());
    if changed {
        let rev = chrono::Utc::now().format("%Y%m%dT%H%M%SZ").to_string();
        card.set("REV", &rev);
    }
    Ok(root.serialize())
}

/// Lower-cased text the People search matches against.
pub fn search_text(c: &Contact) -> String {
    let mut parts: Vec<String> = vec![
        c.display_name.clone(),
        c.prefix.clone(),
        c.given_name.clone(),
        c.middle_name.clone(),
        c.family_name.clone(),
        c.suffix.clone(),
        c.nickname.clone(),
        c.organization.clone(),
        c.title.clone(),
    ];
    for e in &c.emails {
        parts.push(e.value.clone());
    }
    for p in &c.phones {
        parts.push(p.value.clone());
        let digits: String = p.value.chars().filter(|ch| ch.is_ascii_digit()).collect();
        if !digits.is_empty() && digits != p.value {
            parts.push(digits);
        }
    }
    for a in &c.addresses {
        parts.extend([a.street.clone(), a.locality.clone(), a.region.clone(), a.postcode.clone(), a.country.clone()]);
    }
    parts.extend(c.groups.iter().cloned());
    parts.push(c.notes.clone());
    let joined: Vec<String> = parts.into_iter().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
    joined.join(" ").to_lowercase()
}

/// Lower-cased "family given" (or the display name) for A–Z grouping.
pub fn sort_key(c: &Contact) -> String {
    let fam = c.family_name.trim();
    let given = c.given_name.trim();
    let key = if !fam.is_empty() || !given.is_empty() {
        format!("{fam} {given}").trim().to_string()
    } else if !c.display_name.trim().is_empty() {
        c.display_name.trim().to_string()
    } else if !c.organization.trim().is_empty() {
        c.organization.trim().to_string()
    } else {
        c.emails.first().map(|e| e.value.trim().to_string()).unwrap_or_default()
    };
    key.to_lowercase()
}

// ---------------------------------------------------------------------------------------
// Reading

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Email,
    Tel,
    Url,
    Adr,
}

fn is_v4(card: &Component) -> bool {
    card.value("VERSION").map(|v| v.trim().starts_with('4')).unwrap_or(false)
}

/// Decoded, unescaped text of a property (handles 2.1 quoted-printable).
fn text_of(p: &Prop) -> String {
    unescape(&raw_text(p)).replace("\r\n", "\n")
}

/// The value with any quoted-printable encoding removed, but still escaped.
fn raw_text(p: &Prop) -> String {
    if p.param("ENCODING").map(|e| e.eq_ignore_ascii_case("QUOTED-PRINTABLE")).unwrap_or(false) {
        lines::decode_qp(p.value())
    } else {
        p.value().to_string()
    }
}

fn components(p: &Prop) -> Vec<String> {
    let raw = raw_text(p);
    split_unescaped(&raw, ';').into_iter().map(unescape).collect()
}

fn read_card(card: &Component) -> Contact {
    let mut c = Contact { uid: card.text("UID").unwrap_or_default().trim().to_string(), ..Default::default() };
    if let Some(n) = card.prop("N") {
        let parts = components(n);
        let get = |i: usize| parts.get(i).map(|s| s.trim().to_string()).unwrap_or_default();
        c.family_name = get(0);
        c.given_name = get(1);
        c.middle_name = get(2);
        c.prefix = get(3);
        c.suffix = get(4);
    }
    c.nickname = card.prop("NICKNAME").map(text_of).unwrap_or_default();
    c.organization = card.prop("ORG").map(|p| components(p).into_iter().next().unwrap_or_default()).unwrap_or_default();
    c.title = card.prop("TITLE").map(text_of).unwrap_or_default();
    c.notes = card.prop("NOTE").map(text_of).unwrap_or_default();
    c.display_name = card.prop("FN").map(text_of).map(|s| s.trim().to_string()).unwrap_or_default();
    if c.display_name.is_empty() {
        c.display_name = derived_name(&c);
    }
    c.emails = read_list(card, "EMAIL", Kind::Email).into_iter().map(|(_, v)| v).collect();
    c.phones = read_list(card, "TEL", Kind::Tel).into_iter().map(|(_, v)| v).collect();
    c.urls = read_list(card, "URL", Kind::Url).into_iter().map(|(_, v)| v).collect();
    c.addresses = read_addresses(card).into_iter().map(|(_, a)| a).collect();
    c.birthday = card.prop("BDAY").and_then(read_bday);
    c.groups = read_groups(card);
    c.photo = card.prop("PHOTO").and_then(read_photo);
    if c.display_name.is_empty() {
        c.display_name = c.emails.first().map(|e| e.value.clone()).unwrap_or_default();
    }
    c
}

fn derived_name(c: &Contact) -> String {
    let name = [&c.prefix, &c.given_name, &c.middle_name, &c.family_name, &c.suffix]
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if !name.is_empty() {
        return name;
    }
    c.organization.trim().to_string()
}

fn read_value(p: &Prop, kind: Kind) -> String {
    let v = text_of(p).trim().to_string();
    match kind {
        Kind::Tel => v.strip_prefix("tel:").map(|s| s.to_string()).unwrap_or(v),
        Kind::Email => v.strip_prefix("mailto:").map(|s| s.to_string()).unwrap_or(v),
        _ => v,
    }
}

/// (node index, entry) for each property of this name, in order.
fn read_list(card: &Component, name: &str, kind: Kind) -> Vec<(usize, LabeledValue)> {
    card.nodes
        .iter()
        .enumerate()
        .filter_map(|(i, n)| match n {
            Node::Prop(p) if p.is(name) => {
                let value = read_value(p, kind);
                if value.is_empty() {
                    return None;
                }
                Some((i, LabeledValue { label: label_of(card, p, kind), value }))
            }
            _ => None,
        })
        .collect()
}

fn read_addresses(card: &Component) -> Vec<(usize, PostalAddress)> {
    card.nodes
        .iter()
        .enumerate()
        .filter_map(|(i, n)| match n {
            Node::Prop(p) if p.is("ADR") => {
                let parts = components(p);
                let get = |i: usize| parts.get(i).map(|s| s.trim().to_string()).unwrap_or_default();
                let a = PostalAddress {
                    label: label_of(card, p, Kind::Adr),
                    street: get(2),
                    locality: get(3),
                    region: get(4),
                    postcode: get(5),
                    country: get(6),
                };
                if a.street.is_empty() && a.locality.is_empty() && a.region.is_empty() && a.postcode.is_empty() && a.country.is_empty() {
                    return None;
                }
                Some((i, a))
            }
            _ => None,
        })
        .collect()
}

const LABEL_TYPES: &[&str] = &["home", "work", "cell", "mobile", "iphone", "other", "fax"];
const IGNORED_TYPES: &[&str] = &["pref", "internet", "voice", "x400", "x-internet", "text", "msg", ""];

fn ablabel<'a>(card: &'a Component, p: &Prop) -> Option<&'a Prop> {
    let g = p.group.as_deref()?;
    card.props().find(|q| q.is("X-ABLABEL") && q.group.as_deref().map(|qg| qg.eq_ignore_ascii_case(g)).unwrap_or(false))
}

fn label_of(card: &Component, p: &Prop, kind: Kind) -> String {
    if let Some(l) = ablabel(card, p) {
        let text = text_of(l);
        let inner = text.trim().strip_prefix("_$!<").and_then(|s| s.strip_suffix(">!$_")).unwrap_or(text.trim());
        return match inner.to_ascii_lowercase().as_str() {
            "home" => "home".into(),
            "work" => "work".into(),
            "mobile" | "cell" | "iphone" if kind == Kind::Tel => "cell".into(),
            "other" => "other".into(),
            _ => inner.to_string(),
        };
    }
    let types: Vec<String> = p
        .param_values("TYPE")
        .iter()
        .flat_map(|v| v.split(','))
        .map(|t| t.trim().to_ascii_lowercase())
        .collect();
    let has = |t: &str| types.iter().any(|x| x == t);
    if kind == Kind::Tel && (has("cell") || has("mobile") || has("iphone")) {
        return "cell".into();
    }
    if kind == Kind::Tel && has("fax") {
        return "fax".into();
    }
    for l in ["home", "work", "other"] {
        if has(l) {
            return l.into();
        }
    }
    types
        .iter()
        .find(|t| !IGNORED_TYPES.contains(&t.as_str()))
        .cloned()
        .unwrap_or_else(|| "other".into())
}

fn read_bday(p: &Prop) -> Option<String> {
    if p.param("VALUE").map(|v| v.eq_ignore_ascii_case("text")).unwrap_or(false) {
        return None;
    }
    let v = p.value().trim();
    let date = v.split('T').next().unwrap_or("");
    let (year, m, d) = split_date(date)?;
    match year {
        Some(_) if p.has_param("X-APPLE-OMIT-YEAR") => Some(format!("--{m:02}-{d:02}")),
        Some(y) => Some(format!("{y}-{m:02}-{d:02}")),
        None => Some(format!("--{m:02}-{d:02}")),
    }
}

/// "YYYYMMDD", "YYYY-MM-DD", "--MMDD" or "--MM-DD" into (year, month, day). Never panics
/// on odd input: anything that isn't exactly those digits is None.
fn split_date(s: &str) -> Option<(Option<String>, u32, u32)> {
    let (year, md) = match s.strip_prefix("--") {
        Some(rest) => (None, rest.replace('-', "")),
        None => {
            let digits = s.replace('-', "");
            if digits.len() != 8 || !digits.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            (Some(digits.get(..4)?.to_string()), digits.get(4..)?.to_string())
        }
    };
    if md.len() != 4 || !md.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let m: u32 = md.get(..2)?.parse().ok()?;
    let d: u32 = md.get(2..)?.parse().ok()?;
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    Some((year, m, d))
}

fn read_groups(card: &Component) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for p in card.all("CATEGORIES") {
        let raw = raw_text(p);
        for part in split_unescaped(&raw, ',') {
            let g = unescape(part).trim().to_string();
            if !g.is_empty() && !out.contains(&g) {
                out.push(g);
            }
        }
    }
    out
}

fn read_photo(p: &Prop) -> Option<String> {
    let v = p.value().trim();
    if v.get(..5).is_some_and(|s| s.eq_ignore_ascii_case("data:")) {
        return Some(v.replace("\\,", ",").replace("\\;", ";"));
    }
    let enc = p.param("ENCODING").unwrap_or("").to_ascii_lowercase();
    if enc == "b" || enc == "base64" {
        let ty = p
            .param_values("TYPE")
            .first()
            .map(|t| t.to_ascii_lowercase())
            .unwrap_or_default();
        let mime = if ty.contains('/') {
            ty
        } else if ty.is_empty() {
            sniff_mime(v).to_string()
        } else {
            format!("image/{}", if ty == "jpg" { "jpeg" } else { &ty })
        };
        let b64: String = v.chars().filter(|c| !c.is_whitespace()).collect();
        return Some(format!("data:{mime};base64,{b64}"));
    }
    None
}

fn sniff_mime(b64: &str) -> &'static str {
    if b64.starts_with("iVBOR") {
        "image/png"
    } else if b64.starts_with("R0lGOD") {
        "image/gif"
    } else {
        "image/jpeg"
    }
}

// ---------------------------------------------------------------------------------------
// Writing

fn new_card(c: &Contact) -> Component {
    let mut root = Component::new("");
    let mut card = Component::new("VCARD");
    card.insert_prop(Prop::new("VERSION", "3.0"));
    card.insert_prop(Prop::new("PRODID", PRODID));
    let uid = if c.uid.trim().is_empty() { uuid::Uuid::new_v4().to_string() } else { c.uid.trim().to_string() };
    card.insert_prop(Prop::new("UID", &escape(&uid)));
    root.push_comp(card);
    root
}

/// Returns whether anything changed.
fn write_card(card: &mut Component, c: &Contact, is_new: bool) -> bool {
    let old = read_card(card);
    let v4 = is_v4(card);
    let before = card.serialize();

    if card.prop("UID").is_none() && (is_new || !c.uid.trim().is_empty()) {
        let uid = if c.uid.trim().is_empty() { uuid::Uuid::new_v4().to_string() } else { c.uid.trim().to_string() };
        card.insert_prop(Prop::new("UID", &escape(&uid)));
    }

    // FN is mandatory; fall back to a name built from the other fields.
    let mut fname = c.display_name.trim().to_string();
    if fname.is_empty() {
        fname = derived_name(c);
    }
    if fname.is_empty() {
        fname = c.emails.first().map(|e| e.value.trim().to_string()).unwrap_or_default();
    }
    if is_new || fname != old.display_name || card.prop("FN").is_none() {
        set_text(card, "FN", &escape(&fname));
    }

    let n_new = [&c.family_name, &c.given_name, &c.middle_name, &c.prefix, &c.suffix];
    let n_old = [&old.family_name, &old.given_name, &old.middle_name, &old.prefix, &old.suffix];
    if is_new || n_new.iter().zip(n_old.iter()).any(|(a, b)| a.trim() != b.trim()) || (!v4 && card.prop("N").is_none()) {
        let mut parts: Vec<String> = n_new.iter().map(|s| escape(s.trim())).collect();
        if let Some(p) = card.prop("N") {
            // Keep any components beyond the five we model.
            let raw = raw_text(p);
            parts.extend(split_unescaped(&raw, ';').into_iter().skip(5).map(|s| s.to_string()));
        }
        set_text(card, "N", &parts.join(";"));
    }

    set_simple(card, "NICKNAME", &old.nickname, &c.nickname, false);
    if old.organization.trim() != c.organization.trim() {
        if c.organization.trim().is_empty() && card.all("ORG").all(|p| components(p).iter().skip(1).all(|s| s.trim().is_empty())) {
            card.remove_all("ORG");
        } else {
            let mut parts = vec![escape(c.organization.trim())];
            if let Some(p) = card.prop("ORG") {
                let raw = raw_text(p);
                parts.extend(split_unescaped(&raw, ';').into_iter().skip(1).map(|s| s.to_string()));
            }
            set_text(card, "ORG", &parts.join(";"));
        }
    }
    set_simple(card, "TITLE", &old.title, &c.title, false);
    set_simple(card, "NOTE", &old.notes, &c.notes, true);

    sync_labeled(card, "EMAIL", Kind::Email, &c.emails, v4);
    sync_labeled(card, "TEL", Kind::Tel, &c.phones, v4);
    sync_labeled(card, "URL", Kind::Url, &c.urls, v4);
    sync_addresses(card, &c.addresses, v4);

    if old.birthday != c.birthday {
        write_bday(card, c.birthday.as_deref(), v4);
    }

    let new_groups: Vec<String> = c.groups.iter().map(|g| g.trim().to_string()).filter(|g| !g.is_empty()).collect();
    if old.groups != new_groups {
        if new_groups.is_empty() {
            card.remove_all("CATEGORIES");
        } else {
            let value = new_groups.iter().map(|g| escape(g)).collect::<Vec<_>>().join(",");
            let params = card.prop("CATEGORIES").map(|p| p.params().to_vec()).unwrap_or_default();
            card.set_with_params("CATEGORIES", strip_qp(params), &value);
        }
    }

    match c.photo.as_deref() {
        None => {}
        Some("") => {
            card.remove_all("PHOTO");
        }
        Some(url) if Some(url) != old.photo.as_deref() => write_photo(card, url, v4),
        Some(_) => {}
    }

    card.serialize() != before
}

fn strip_qp(params: Vec<Param>) -> Vec<Param> {
    let qp = params
        .iter()
        .any(|p| p.name == "ENCODING" && p.values.iter().any(|v| v.eq_ignore_ascii_case("QUOTED-PRINTABLE")));
    if !qp {
        return params;
    }
    params.into_iter().filter(|p| p.name != "ENCODING" && p.name != "CHARSET").collect()
}

/// Set the first property's (already escaped) value, keeping its parameters; dropping a
/// quoted-printable encoding since the new value is plain.
fn set_text(card: &mut Component, name: &str, value: &str) {
    match card.prop_mut(name) {
        Some(p) => {
            let params = strip_qp(p.params().to_vec());
            p.set_params(params);
            p.set_value(value);
        }
        None => card.insert_prop(Prop::new(name, value)),
    }
}

fn set_simple(card: &mut Component, name: &str, old: &str, new: &str, multiline: bool) {
    let (o, n) = if multiline { (old.trim_end(), new.trim_end()) } else { (old.trim(), new.trim()) };
    if o == n {
        return;
    }
    if n.is_empty() {
        card.remove_all(name);
    } else {
        set_text(card, name, &escape(n));
    }
}

fn label_types(label: &str, kind: Kind, v4: bool) -> Option<Vec<String>> {
    let t = match (label.trim().to_ascii_lowercase().as_str(), kind) {
        ("home", _) => "HOME",
        ("work", _) => "WORK",
        ("cell" | "mobile", Kind::Tel) => "CELL",
        ("fax", Kind::Tel) => "FAX",
        ("other", _) => "OTHER",
        ("", _) => return Some(Vec::new()),
        _ => return None,
    };
    Some(vec![if v4 { t.to_ascii_lowercase() } else { t.to_string() }])
}

fn next_item_number(card: &Component) -> u32 {
    let mut n = 1;
    for p in card.props() {
        if let Some(g) = &p.group {
            if let Some(num) = g.to_ascii_lowercase().strip_prefix("item").and_then(|s| s.parse::<u32>().ok()) {
                n = n.max(num + 1);
            }
        }
    }
    n
}

fn same_group(p: &Prop, g: &str) -> bool {
    p.group.as_deref().map(|pg| pg.eq_ignore_ascii_case(g)).unwrap_or(false)
}

/// Pair new entries with existing lines: exact matches first, then same value (label
/// changed), then same label in order (value changed). Returns, for each new entry, the
/// index into `old` it reuses.
fn match_entries<T: Entry>(old: &[T], new: &[T]) -> Vec<Option<usize>> {
    let mut used = vec![false; old.len()];
    let mut out: Vec<Option<usize>> = vec![None; new.len()];
    for pass in 0..3 {
        for (j, n) in new.iter().enumerate() {
            if out[j].is_some() {
                continue;
            }
            let hit = (0..old.len()).find(|&i| {
                !used[i]
                    && match pass {
                        0 => old[i] == *n,
                        1 => old[i].same_value(n),
                        _ => old[i].label().eq_ignore_ascii_case(n.label()),
                    }
            });
            if let Some(i) = hit {
                used[i] = true;
                out[j] = Some(i);
            }
        }
    }
    out
}

/// A labelled list entry (email, phone, URL or address) as the sync sees it.
trait Entry: PartialEq + Clone {
    fn label(&self) -> &str;
    fn same_value(&self, other: &Self) -> bool;
    /// The raw property value to write, given the line being replaced (if any).
    fn encode(&self, kind: Kind, old: Option<&Prop>) -> String;
    fn is_blank(&self) -> bool;
    fn normalised(&self) -> Self;
}

impl Entry for LabeledValue {
    fn label(&self) -> &str {
        &self.label
    }
    fn same_value(&self, other: &Self) -> bool {
        self.value == other.value
    }
    fn encode(&self, kind: Kind, old: Option<&Prop>) -> String {
        let v = self.value.trim();
        let old_raw = old.map(|p| p.value().trim_start().to_ascii_lowercase()).unwrap_or_default();
        match kind {
            Kind::Tel if old_raw.starts_with("tel:") => format!("tel:{}", v.replace(' ', "-")),
            Kind::Email if old_raw.starts_with("mailto:") => format!("mailto:{v}"),
            Kind::Url => v.replace('\\', "\\\\").replace(',', "\\,").replace(';', "\\;"),
            _ => escape(v),
        }
    }
    fn is_blank(&self) -> bool {
        self.value.is_empty()
    }
    fn normalised(&self) -> Self {
        LabeledValue { label: self.label.trim().to_string(), value: self.value.trim().to_string() }
    }
}

impl Entry for PostalAddress {
    fn label(&self) -> &str {
        &self.label
    }
    fn same_value(&self, b: &Self) -> bool {
        self.street == b.street && self.locality == b.locality && self.region == b.region && self.postcode == b.postcode && self.country == b.country
    }
    fn encode(&self, _kind: Kind, old: Option<&Prop>) -> String {
        let mut parts: Vec<String> = vec![String::new(); 7];
        if let Some(p) = old {
            let raw = raw_text(p);
            for (i, s) in split_unescaped(&raw, ';').into_iter().enumerate() {
                if i < 2 {
                    parts[i] = s.to_string();
                } else if i >= 7 {
                    parts.push(s.to_string());
                }
            }
        }
        parts[2] = escape(self.street.trim());
        parts[3] = escape(self.locality.trim());
        parts[4] = escape(self.region.trim());
        parts[5] = escape(self.postcode.trim());
        parts[6] = escape(self.country.trim());
        parts.join(";")
    }
    fn is_blank(&self) -> bool {
        self.street.is_empty() && self.locality.is_empty() && self.region.is_empty() && self.postcode.is_empty() && self.country.is_empty()
    }
    fn normalised(&self) -> Self {
        PostalAddress {
            label: self.label.trim().to_string(),
            street: self.street.trim().to_string(),
            locality: self.locality.trim().to_string(),
            region: self.region.trim().to_string(),
            postcode: self.postcode.trim().to_string(),
            country: self.country.trim().to_string(),
        }
    }
}

/// The property's parameters with the label-ish TYPE values replaced by `known`.
fn retyped(p: &Prop, known: &Option<Vec<String>>) -> Vec<Param> {
    let mut params: Vec<Param> = p.params().iter().filter(|x| x.name != "TYPE").cloned().collect();
    let mut keep: Vec<String> = p
        .param_values("TYPE")
        .iter()
        .flat_map(|v| v.split(','))
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty() && !LABEL_TYPES.contains(&t.to_ascii_lowercase().as_str()))
        .collect();
    if let Some(k) = known {
        keep.extend(k.iter().cloned());
    }
    if !keep.is_empty() {
        params.push(Param { name: "TYPE".into(), values: keep });
    }
    params
}

/// Make the `name` properties match `new`: matched lines are edited in place (keeping
/// their other parameters and group), unmatched ones are deleted with any X-ABLabel
/// nothing else uses, and new entries are appended after the last such line.
fn sync_entries<T: Entry>(card: &mut Component, name: &str, kind: Kind, existing: Vec<(usize, T)>, new: &[T], v4: bool) {
    use std::collections::{HashMap, HashSet};
    let new: Vec<T> = new.iter().map(|e| e.normalised()).filter(|e| !e.is_blank()).collect();
    let old: Vec<T> = existing.iter().map(|(_, v)| v.clone()).collect();
    if old == new {
        return;
    }
    let matches = match_entries(&old, &new);
    let mut next_item = next_item_number(card);
    let mut replace: HashMap<usize, Vec<Prop>> = HashMap::new();
    let mut delete: HashSet<usize> = HashSet::new();
    let label_line = |card: &Component, g: &str| {
        card.nodes.iter().position(|n| matches!(n, Node::Prop(q) if q.is("X-ABLABEL") && same_group(q, g)))
    };

    for (j, m) in matches.iter().enumerate() {
        let Some(i) = *m else { continue };
        if old[i] == new[j] {
            continue;
        }
        let idx = existing[i].0;
        let Node::Prop(orig) = &card.nodes[idx] else { continue };
        let mut p = orig.clone();
        if !old[i].same_value(&new[j]) {
            let mut params = strip_qp(p.params().to_vec());
            if kind == Kind::Adr {
                params.retain(|x| x.name != "LABEL");
            }
            p.set_params(params);
            p.set_value(&new[j].encode(kind, Some(orig)));
        }
        let mut extra = None;
        if old[i].label() != new[j].label() {
            let known = label_types(new[j].label(), kind, v4);
            let params = retyped(&p, &known);
            p.set_params(params);
            let li = p.group.clone().and_then(|g| label_line(card, &g));
            match (&known, li) {
                (Some(_), Some(li)) => {
                    delete.insert(li);
                }
                (None, Some(li)) => {
                    if let Node::Prop(l) = &card.nodes[li] {
                        let mut l = l.clone();
                        l.set_value(&escape(new[j].label().trim()));
                        replace.insert(li, vec![l]);
                    }
                }
                (None, None) => {
                    let g = format!("item{next_item}");
                    next_item += 1;
                    p.set_group(Some(g.clone()));
                    extra = Some(Prop::new("X-ABLABEL", &escape(new[j].label().trim())).with_group(Some(g)));
                }
                (Some(_), None) => {}
            }
        }
        let mut props = vec![p];
        props.extend(extra);
        replace.insert(idx, props);
    }
    // Unmatched existing lines go, along with an X-ABLabel nothing else uses.
    let doomed: Vec<usize> = (0..existing.len()).filter(|i| !matches.contains(&Some(*i))).map(|i| existing[i].0).collect();
    delete.extend(doomed.iter().copied());
    for idx in doomed {
        let Node::Prop(p) = &card.nodes[idx] else { continue };
        let Some(g) = &p.group else { continue };
        // Apple keeps per-entry extras (X-ABLabel, X-ABADR ...) in the entry's group.
        let is_extra = |q: &Prop| q.name.starts_with("X-AB");
        let others = card.nodes.iter().enumerate().any(|(k, n)| {
            !delete.contains(&k) && matches!(n, Node::Prop(q) if !is_extra(q) && same_group(q, g))
        });
        if !others {
            for (k, n) in card.nodes.iter().enumerate() {
                if matches!(n, Node::Prop(q) if is_extra(q) && same_group(q, g)) {
                    delete.insert(k);
                }
            }
        }
    }
    let old_nodes = std::mem::take(&mut card.nodes);
    for (k, n) in old_nodes.into_iter().enumerate() {
        if delete.contains(&k) {
            continue;
        }
        match replace.remove(&k) {
            Some(props) => card.nodes.extend(props.into_iter().map(Node::Prop)),
            None => card.nodes.push(n),
        }
    }
    for (j, m) in matches.iter().enumerate() {
        if m.is_some() {
            continue;
        }
        let value = new[j].encode(kind, None);
        let props = match label_types(new[j].label(), kind, v4) {
            Some(types) => {
                let params = if types.is_empty() { Vec::new() } else { vec![Param { name: "TYPE".into(), values: types }] };
                vec![Prop::new(name, &value).with_params(params)]
            }
            None => {
                let g = format!("item{next_item}");
                next_item += 1;
                vec![
                    Prop::new(name, &value).with_group(Some(g.clone())),
                    Prop::new("X-ABLABEL", &escape(new[j].label().trim())).with_group(Some(g)),
                ]
            }
        };
        let at = insert_point(card, name);
        for (k, p) in props.into_iter().enumerate() {
            card.nodes.insert(at + k, Node::Prop(p));
        }
    }
}

fn sync_labeled(card: &mut Component, name: &str, kind: Kind, new: &[LabeledValue], v4: bool) {
    let existing = read_list(card, name, kind);
    sync_entries(card, name, kind, existing, new, v4);
}

fn sync_addresses(card: &mut Component, new: &[PostalAddress], v4: bool) {
    let existing = read_addresses(card);
    sync_entries(card, "ADR", Kind::Adr, existing, new, v4);
}

/// After the last property with this name (and its grouped X-ABLabel), else after the
/// last property.
fn insert_point(card: &Component, name: &str) -> usize {
    match card.nodes.iter().rposition(|n| matches!(n, Node::Prop(q) if q.is(name))) {
        Some(i) => {
            let mut at = i + 1;
            if let Node::Prop(q) = &card.nodes[i] {
                if let Some(g) = q.group.clone() {
                    while at < card.nodes.len() && matches!(&card.nodes[at], Node::Prop(r) if same_group(r, &g)) {
                        at += 1;
                    }
                }
            }
            at
        }
        None => card.nodes.iter().rposition(|n| matches!(n, Node::Prop(_))).map(|i| i + 1).unwrap_or(0),
    }
}

fn write_bday(card: &mut Component, bday: Option<&str>, v4: bool) {
    let Some(b) = bday.map(str::trim).filter(|b| !b.is_empty()) else {
        card.remove_all("BDAY");
        return;
    };
    let Some((year, m, d)) = split_date(b) else { return };
    let (m, d) = (format!("{m:02}"), format!("{d:02}"));
    let mut params: Vec<Param> = card
        .prop("BDAY")
        .map(|p| p.params().iter().filter(|x| x.name != "X-APPLE-OMIT-YEAR").cloned().collect())
        .unwrap_or_default();
    let value = match (year, v4) {
        (Some(y), true) => format!("{y}{m}{d}"),
        (Some(y), false) => format!("{y}-{m}-{d}"),
        (None, true) => format!("--{m}{d}"),
        (None, false) => {
            params.push(Param { name: "X-APPLE-OMIT-YEAR".into(), values: vec!["1604".into()] });
            format!("1604-{m}-{d}")
        }
    };
    card.set_with_params("BDAY", params, &value);
}

fn write_photo(card: &mut Component, data_url: &str, v4: bool) {
    let rest = data_url.strip_prefix("data:").unwrap_or(data_url);
    let (meta, data) = rest.split_once(',').unwrap_or(("", rest));
    let is_b64 = meta.to_ascii_lowercase().ends_with(";base64");
    let mime = meta.split(';').next().unwrap_or("image/jpeg").to_ascii_lowercase();
    card.remove_all("PHOTO");
    let prop = if v4 || !is_b64 {
        let params = if !data_url.starts_with("data:") || v4 { Vec::new() } else { vec![Param { name: "VALUE".into(), values: vec!["uri".into()] }] };
        Prop::new("PHOTO", data_url).with_params(params)
    } else {
        let ty = mime.strip_prefix("image/").unwrap_or("jpeg").to_ascii_uppercase();
        Prop::new("PHOTO", data).with_params(vec![
            Param { name: "ENCODING".into(), values: vec!["b".into()] },
            Param { name: "TYPE".into(), values: vec![ty] },
        ])
    };
    card.insert_prop(prop);
}

#[cfg(test)]
pub(crate) mod tests;
