//! Partial download of large messages.
//!
//! A first sync of a big mailbox shouldn't pull down every attachment. For a message over
//! [`FULL_BELOW`] (or every message, with `sync.downloadFull` = "headersOnly") sync fetches
//! its BODYSTRUCTURE and header, then the content of only the parts the list, search and
//! reading pane need: text/plain and text/html (up to [`TEXT_CAP`] each), meeting
//! invitations and small inline pictures. From those it builds a *skeleton*: the message
//! with the same MIME tree, every part's header made from BODYSTRUCTURE, every other part
//! present but empty and marked with [`OMITTED_HEADER`] (its decoded size, roughly), and a
//! text part cut short marked with [`CUT_HEADER`]. Parsed with
//! [`crate::mime::parse_skeleton`] it gives the same attachment list, in the same order, as
//! the whole message would, so attachment indexes stay valid once the full source is
//! fetched on demand (opening or saving an attachment, forwarding).
//!
//! The parts' headers come from BODYSTRUCTURE rather than `BODY[n.MIME]`, which some servers
//! (GreenMail) get wrong for nested parts.
//!
//! Nothing here touches the network: sync turns BODYSTRUCTURE into a [`Part`] tree, asks for
//! [`fetch_items`], and hands what came back to [`assemble`].

use std::borrow::Cow;

/// Messages smaller than this are fetched whole in "auto" mode: one round trip, and cheaper
/// than fetching their parts one by one.
pub const FULL_BELOW: u32 = 200 * 1024;
/// Most of a text/plain or text/html part kept by a partial download (encoded bytes).
pub const TEXT_CAP: u32 = 256 * 1024;
/// Largest inline picture (one with a Content-ID) kept by a partial download.
pub const INLINE_CAP: u32 = 256 * 1024;
/// Largest meeting invitation (text/calendar) kept by a partial download.
pub const CALENDAR_CAP: u32 = 1024 * 1024;
/// A message with more parts than this is fetched whole: the fetch command would get long,
/// and such messages are rare.
pub const MAX_PARTS: usize = 150;

/// Marks a part left empty in a skeleton; the value is its decoded size, roughly.
pub const OMITTED_HEADER: &str = "X-OtherLook-Omitted";
/// Marks a text part cut short in a skeleton.
pub const CUT_HEADER: &str = "X-OtherLook-Truncated";

/// The `sync.downloadFull` setting.
pub const DOWNLOAD_SETTING: &str = "sync.downloadFull";

/// What sync downloads of a new message (`sync.downloadFull`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DownloadMode {
    /// "auto" (the default): whole messages under [`FULL_BELOW`], the rest partly.
    Auto,
    /// "always": every message whole, for offline use.
    Always,
    /// "headersOnly": every message partly (headers and text), attachments on demand.
    HeadersOnly,
}

impl DownloadMode {
    pub fn from_setting(value: Option<&str>) -> DownloadMode {
        match value.map(str::trim) {
            Some("always") => DownloadMode::Always,
            Some("headersOnly") => DownloadMode::HeadersOnly,
            _ => DownloadMode::Auto,
        }
    }

    /// Whether a message of `size` bytes (RFC822.SIZE; `None` if unknown) is fetched whole.
    pub fn wants_full(self, size: Option<u32>) -> bool {
        match self {
            DownloadMode::Always => true,
            DownloadMode::HeadersOnly => false,
            DownloadMode::Auto => size.is_none_or(|s| s < FULL_BELOW),
        }
    }
}

/// How much of the stored source is there (`message_raw.partial`): all of it.
pub const COMPLETE: u8 = 0;
/// A skeleton: some parts (attachments) were left out.
pub const SKELETON: u8 = 1;
/// A skeleton whose text was cut short too.
pub const SKELETON_CUT: u8 = 2;

/// One part of a message's MIME tree, as BODYSTRUCTURE describes it.
#[derive(Debug, Clone, PartialEq)]
pub enum Part {
    Multipart {
        children: Vec<Part>,
        /// The boundary its `header` declares (for the message itself, the one in the
        /// message header is used, and this is only a fallback).
        boundary: Option<String>,
        /// Its MIME header lines, without the blank line ending them.
        header: Vec<u8>,
    },
    Leaf {
        /// "type/subtype", lower case.
        mime: String,
        /// Content-Disposition: attachment.
        attachment: bool,
        /// Has a Content-ID (an inline picture, usually).
        has_id: bool,
        base64: bool,
        /// Encoded size.
        octets: u32,
        /// Its MIME header lines, without the blank line ending them.
        header: Vec<u8>,
    },
}

impl Part {
    fn count(&self) -> usize {
        match self {
            Part::Multipart { children, .. } => 1 + children.iter().map(Part::count).sum::<usize>(),
            Part::Leaf { .. } => 1,
        }
    }
}

/// How much of a leaf's content a skeleton keeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Keep {
    /// All of it.
    Whole,
    /// The first `cap` bytes of a text part longer than that.
    Prefix(u32),
    Nothing,
}

fn keep(part: &Part) -> Keep {
    let Part::Leaf { mime, attachment, has_id, octets, .. } = part else { return Keep::Nothing };
    let fits = |cap: u32| if *octets <= cap { Keep::Whole } else { Keep::Nothing };
    match mime.as_str() {
        "text/plain" | "text/html" if !attachment => {
            if *octets <= TEXT_CAP {
                Keep::Whole
            } else {
                Keep::Prefix(TEXT_CAP)
            }
        }
        "text/calendar" | "application/ics" => fits(CALENDAR_CAP),
        m if m.starts_with("image/") && *has_id && !attachment => fits(INLINE_CAP),
        _ => Keep::Nothing,
    }
}

/// The content of a part to fetch: `BODY[<path>]`, or `BODY[TEXT]` when the path is empty
/// (a single-part message).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Section(pub Vec<u32>);

impl Section {
    fn text(&self) -> String {
        if self.0.is_empty() {
            "TEXT".to_string()
        } else {
            self.0.iter().map(u32::to_string).collect::<Vec<_>>().join(".")
        }
    }
}

/// Every leaf kept (some or all) by a skeleton, with its section, in document order.
fn kept_leaves(root: &Part) -> Vec<(Section, Keep)> {
    fn walk(children: &[Part], path: &mut Vec<u32>, out: &mut Vec<(Section, Keep)>) {
        for (i, child) in children.iter().enumerate() {
            path.push(i as u32 + 1);
            match child {
                Part::Multipart { children, .. } => walk(children, path, out),
                Part::Leaf { .. } => match keep(child) {
                    Keep::Nothing => {}
                    k => out.push((Section(path.clone()), k)),
                },
            }
            path.pop();
        }
    }
    let mut out = Vec::new();
    match root {
        Part::Leaf { .. } => match keep(root) {
            Keep::Nothing => {}
            k => out.push((Section(Vec::new()), k)),
        },
        Part::Multipart { children, .. } => walk(children, &mut Vec::new(), &mut out),
    }
    out
}

/// The FETCH items (besides BODYSTRUCTURE and the header, fetched first) a skeleton of this
/// message needs, in a stable order, so messages with the same structure share one command.
/// Empty if nothing more is needed; `None` if the message should be fetched whole instead
/// (too many parts). A partial fetch (`<0.n>`) is only asked for where a text is too long:
/// some servers (GreenMail) answer those with a response other clients can't read.
pub fn fetch_items(root: &Part) -> Option<String> {
    if root.count() > MAX_PARTS {
        return None;
    }
    let items: Vec<String> = kept_leaves(root)
        .into_iter()
        .map(|(s, k)| match k {
            Keep::Prefix(cap) => format!("BODY.PEEK[{}]<0.{cap}>", s.text()),
            _ => format!("BODY.PEEK[{}]", s.text()),
        })
        .collect();
    Some(items.join(" "))
}

/// The sections [`fetch_items`] asks for, to read out of the FETCH response.
pub fn sections(root: &Part) -> Vec<Section> {
    kept_leaves(root).into_iter().map(|(s, _)| s).collect()
}

/// Builds the skeleton of a message from its header and the sections [`fetch_items`] asked
/// for (`get` returns what the server sent for one). Returns the bytes and how complete
/// they are ([`SKELETON`] or [`SKELETON_CUT`]), or `None` if something needed is missing
/// (the caller then fetches the message whole).
pub fn assemble(header: &[u8], root: &Part, get: &dyn Fn(&Section) -> Option<Vec<u8>>) -> Option<(Vec<u8>, u8)> {
    let mut level = SKELETON;
    let mut out = Vec::new();
    match root {
        Part::Leaf { .. } => {
            let content = leaf_content(root, &[], get, &mut level)?;
            out.extend_from_slice(&with_markers(header, &content.markers));
            out.extend_from_slice(&content.bytes);
        }
        Part::Multipart { children, boundary, .. } => {
            let header = with_markers(header, &[]);
            let boundary = boundary_of(&header).or_else(|| boundary.clone())?;
            out.extend_from_slice(&header);
            emit_children(&mut out, &boundary, children, &mut Vec::new(), get, &mut level)?;
        }
    }
    Some((out, level))
}

struct Content {
    bytes: Vec<u8>,
    markers: Vec<(&'static str, String)>,
}

fn leaf_content(
    part: &Part,
    path: &[u32],
    get: &dyn Fn(&Section) -> Option<Vec<u8>>,
    level: &mut u8,
) -> Option<Content> {
    let Part::Leaf { base64, octets, .. } = part else { return None };
    match keep(part) {
        Keep::Nothing => Some(Content {
            bytes: Vec::new(),
            markers: vec![(OMITTED_HEADER, decoded_size(*octets, *base64).to_string())],
        }),
        Keep::Whole => Some(Content { bytes: get(&Section(path.to_vec()))?, markers: Vec::new() }),
        Keep::Prefix(cap) => {
            let mut bytes = get(&Section(path.to_vec()))?;
            // Cut at the last line break, so no encoded sequence or character is split.
            bytes.truncate(cap as usize);
            if let Some(end) = bytes.iter().rposition(|b| *b == b'\n') {
                bytes.truncate(end + 1);
            }
            *level = SKELETON_CUT;
            Some(Content { bytes, markers: vec![(CUT_HEADER, "1".to_string())] })
        }
    }
}
fn emit_children(
    out: &mut Vec<u8>,
    boundary: &str,
    children: &[Part],
    path: &mut Vec<u32>,
    get: &dyn Fn(&Section) -> Option<Vec<u8>>,
    level: &mut u8,
) -> Option<()> {
    for (i, child) in children.iter().enumerate() {
        path.push(i as u32 + 1);
        out.extend_from_slice(if i == 0 { b"--" } else { b"\r\n--" });
        out.extend_from_slice(boundary.as_bytes());
        out.extend_from_slice(b"\r\n");
        match child {
            Part::Multipart { children, boundary: inner, header } => {
                let header = with_markers(header, &[]);
                let inner = boundary_of(&header).or_else(|| inner.clone())?;
                out.extend_from_slice(&header);
                emit_children(out, &inner, children, path, get, level)?;
            }
            Part::Leaf { header, .. } => {
                let content = leaf_content(child, path, get, level)?;
                out.extend_from_slice(&with_markers(header, &content.markers));
                out.extend_from_slice(&content.bytes);
            }
        }
        path.pop();
    }
    out.extend_from_slice(b"\r\n--");
    out.extend_from_slice(boundary.as_bytes());
    out.extend_from_slice(b"--\r\n");
    Some(())
}

/// Roughly the decoded size of a part `octets` long on the wire.
fn decoded_size(octets: u32, base64: bool) -> u32 {
    if base64 {
        // Lines of 76 characters and a CRLF (the last without), 3 bytes for every 4.
        let chars = octets as u64 - 2 * (octets as u64 / 78);
        (chars * 3 / 4) as u32
    } else {
        octets
    }
}

/// A header block with any of our own markers removed (a message could carry them to lie
/// about a part), `markers` added, and exactly one blank line at the end.
fn with_markers(header: &[u8], markers: &[(&str, String)]) -> Vec<u8> {
    let mut out = Vec::with_capacity(header.len() + 64);
    let mut skipping = false;
    for line in header.split_inclusive(|c| *c == b'\n') {
        let bare = trim_eol(line);
        if bare.is_empty() {
            break; // the blank line ending the header
        }
        let continuation = bare.first().is_some_and(|c| *c == b' ' || *c == b'\t');
        if !continuation {
            skipping = bare.len() >= 12 && bare[..12].eq_ignore_ascii_case(b"x-otherlook-");
        }
        if !skipping {
            out.extend_from_slice(bare);
            out.extend_from_slice(b"\r\n");
        }
    }
    for (name, value) in markers {
        out.extend_from_slice(format!("{name}: {value}\r\n").as_bytes());
    }
    out.extend_from_slice(b"\r\n");
    out
}

fn trim_eol(line: &[u8]) -> &[u8] {
    let mut end = line.len();
    while end > 0 && (line[end - 1] == b'\n' || line[end - 1] == b'\r') {
        end -= 1;
    }
    &line[..end]
}

/// The multipart boundary in a header block, as mail-parser reads it.
fn boundary_of(header: &[u8]) -> Option<String> {
    use mail_parser::MimeHeaders;
    std::panic::catch_unwind(|| {
        let msg = mail_parser::MessageParser::default().parse_headers(header)?;
        let ct = msg.content_type()?;
        if !ct.ctype().eq_ignore_ascii_case("multipart") {
            return None;
        }
        ct.attribute("boundary").map(str::to_string).filter(|b| !b.is_empty())
    })
    .ok()
    .flatten()
}

type Params<'a> = Option<Vec<(Cow<'a, str>, Cow<'a, str>)>>;

/// A header value with line breaks and other control characters taken out.
fn clean(s: &str) -> String {
    s.chars().map(|c| if c.is_control() { ' ' } else { c }).collect::<String>().trim().to_string()
}

/// True for a MIME token (RFC 2045): no spaces, controls or tspecials.
fn is_token(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_graphic() && !"()<>@,;:\\\"/[]?=".contains(c))
}

/// `; name="value"` for each parameter but `skip` (RFC 2231 `name*` ones unquoted, as
/// they came).
fn param_text(params: &Params<'_>, skip: &str) -> String {
    let mut out = String::new();
    for (k, v) in params.iter().flatten() {
        let k = clean(k);
        if !is_token(k.trim_end_matches('*')) || k.eq_ignore_ascii_case(skip) {
            continue;
        }
        let v = clean(v);
        if k.ends_with('*') && is_token(&v.replace(['\'', '%'], "")) {
            out.push_str(&format!(";\r\n {k}={v}"));
        } else {
            out.push_str(&format!(";\r\n {k}=\"{}\"", v.replace('\\', "\\\\").replace('"', "\\\"")));
        }
    }
    out
}

fn header_line(out: &mut String, name: &str, value: &str) {
    out.push_str(name);
    out.push_str(": ");
    out.push_str(value);
    out.push_str("\r\n");
}

/// A [`Part`] tree from an IMAP BODYSTRUCTURE, each part's header made from what it says.
pub fn from_bodystructure(b: &async_imap::imap_proto::BodyStructure<'_>) -> Part {
    fn walk(b: &async_imap::imap_proto::BodyStructure<'_>) -> Part {
        use async_imap::imap_proto::{BodyStructure as B, ContentEncoding as E};
        match b {
            B::Multipart { common, bodies, .. } => {
                // A boundary of our own: we write the header, and a server may not report one.
                let boundary = format!("=_OtherLook_{}", uuid::Uuid::new_v4().simple());
                let subtype = clean(&common.ty.subtype).to_ascii_lowercase();
                let mut header = String::new();
                let value = format!("multipart/{subtype};\r\n boundary=\"{boundary}\"{}", param_text(&common.ty.params, "boundary"));
                header_line(&mut header, "Content-Type", &value);
                Part::Multipart { children: bodies.iter().map(walk).collect(), boundary: Some(boundary), header: header.into_bytes() }
            }
            B::Basic { common, other, .. } | B::Text { common, other, .. } | B::Message { common, other, .. } => {
                let mime = format!("{}/{}", clean(&common.ty.ty), clean(&common.ty.subtype)).to_ascii_lowercase();
                let mut header = String::new();
                header_line(&mut header, "Content-Type", &format!("{mime}{}", param_text(&common.ty.params, "")));
                let encoding = match &other.transfer_encoding {
                    E::SevenBit => "7bit".to_string(),
                    E::EightBit => "8bit".to_string(),
                    E::Binary => "binary".to_string(),
                    E::Base64 => "base64".to_string(),
                    E::QuotedPrintable => "quoted-printable".to_string(),
                    E::Other(o) => clean(o),
                };
                if !encoding.is_empty() {
                    header_line(&mut header, "Content-Transfer-Encoding", &encoding);
                }
                if let Some(id) = other.id.as_deref().map(clean).filter(|i| !i.is_empty()) {
                    header_line(&mut header, "Content-ID", &id);
                }
                if let Some(d) = other.description.as_deref().map(clean).filter(|d| !d.is_empty()) {
                    header_line(&mut header, "Content-Description", &d);
                }
                if let Some(d) = &common.disposition {
                    let ty = clean(&d.ty).to_ascii_lowercase();
                    if is_token(&ty) {
                        header_line(&mut header, "Content-Disposition", &format!("{ty}{}", param_text(&d.params, "")));
                    }
                }
                Part::Leaf {
                    mime,
                    attachment: common.disposition.as_ref().is_some_and(|d| d.ty.eq_ignore_ascii_case("attachment")),
                    has_id: other.id.as_ref().is_some_and(|id| !id.trim().is_empty()),
                    base64: matches!(other.transfer_encoding, E::Base64),
                    octets: other.octets,
                    header: header.into_bytes(),
                }
            }
        }
    }
    walk(b)
}
#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::mime;
    use crate::model::{Address, Draft};
    use mail_parser::{MessageParser, MimeHeaders, PartType};
    use std::collections::HashMap;

    /// What a server would give for a raw message: its header, structure (each part with its
    /// real header) and every leaf's content, worked out from mail-parser's offsets.
    pub(crate) fn serve(raw: &[u8]) -> (Vec<u8>, Part, HashMap<Section, Vec<u8>>) {
        let msg = MessageParser::default().parse(raw).unwrap();
        let mut sections = HashMap::new();
        let root = &msg.parts[0];
        let header = raw[root.offset_header as usize..root.offset_body as usize].to_vec();
        let tree = build(&msg, 0, raw, &mut Vec::new(), &mut sections);
        if let Part::Leaf { .. } = tree {
            sections.insert(Section(vec![]), raw[root.offset_body as usize..root.offset_end as usize].to_vec());
        }
        (header, tree, sections)
    }

    fn build(
        msg: &mail_parser::Message,
        id: usize,
        raw: &[u8],
        path: &mut Vec<u32>,
        sections: &mut HashMap<Section, Vec<u8>>,
    ) -> Part {
        let part = &msg.parts[id];
        let header = raw[part.offset_header as usize..part.offset_body as usize].to_vec();
        match &part.body {
            PartType::Multipart(ids) => {
                let children = ids
                    .iter()
                    .enumerate()
                    .map(|(i, child)| {
                        path.push(i as u32 + 1);
                        let p = build(msg, *child as usize, raw, path, sections);
                        path.pop();
                        p
                    })
                    .collect();
                Part::Multipart { children, boundary: None, header }
            }
            _ => {
                let mut body = raw[part.offset_body as usize..part.offset_end as usize].to_vec();
                while body.ends_with(b"\n") || body.ends_with(b"\r") {
                    body.pop();
                }
                if !path.is_empty() {
                    sections.insert(Section(path.clone()), body.clone());
                }
                let mime = part
                    .content_type()
                    .map(|c| format!("{}/{}", c.ctype(), c.subtype().unwrap_or("plain")).to_ascii_lowercase())
                    .unwrap_or_else(|| "text/plain".into());
                Part::Leaf {
                    mime,
                    attachment: part.content_disposition().is_some_and(|d| d.is_attachment()),
                    has_id: part.content_id().is_some(),
                    base64: part.content_transfer_encoding().is_some_and(|e| e.eq_ignore_ascii_case("base64")),
                    octets: body.len() as u32,
                    header,
                }
            }
        }
    }

    /// The skeleton a partial download of `raw` gives (content cut at the caps, as the
    /// `<0.cap>` partial fetches ask).
    pub(crate) fn skeleton(raw: &[u8]) -> (Vec<u8>, u8) {
        let (header, tree, sections) = serve(raw);
        assert!(fetch_items(&tree).is_some());
        let get = |s: &Section| -> Option<Vec<u8>> {
            let mut data = sections.get(s)?.clone();
            data.truncate(CALENDAR_CAP.max(TEXT_CAP) as usize);
            Some(data)
        };
        assemble(&header, &tree, &get).expect("skeleton")
    }

    fn noise(n: usize) -> Vec<u8> {
        let mut x: u32 = 0x1234_5678;
        (0..n)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                x as u8
            })
            .collect()
    }

    pub(crate) fn png(n: usize) -> Vec<u8> {
        let mut v = b"\x89PNG\r\n\x1a\n".to_vec();
        v.extend(noise(n));
        v
    }

    pub(crate) fn from() -> Address {
        Address { name: Some("Alex Example".into()), email: "alex@example.com".into() }
    }

    /// A message with text, HTML, an inline picture and two attachments (one `big`).
    pub(crate) fn big_message(big: usize) -> Vec<u8> {
        let draft = Draft {
            to: vec![Address { name: None, email: "sam@example.org".into() }],
            subject: "Sample with attachments".into(),
            body_text: "Sample text with a zebra in it.".into(),
            body_html: format!(
                "<p>Sample text with a <b>zebra</b> in it.</p><img src=\"data:image/png;base64,{}\">",
                base64::Engine::encode(&base64::engine::general_purpose::STANDARD, png(2000))
            ),
            ..Draft::default()
        };
        mime::build(
            &draft,
            &from(),
            &[
                ("report.bin".into(), "application/octet-stream".into(), noise(big)),
                ("notes.txt".into(), "text/plain".into(), b"small text attachment".to_vec()),
            ],
        )
        .unwrap()
    }

    #[test]
    fn partial_download_modes() {
        assert_eq!(DownloadMode::from_setting(None), DownloadMode::Auto);
        assert_eq!(DownloadMode::from_setting(Some("auto")), DownloadMode::Auto);
        assert_eq!(DownloadMode::from_setting(Some("always")), DownloadMode::Always);
        assert_eq!(DownloadMode::from_setting(Some("headersOnly")), DownloadMode::HeadersOnly);
        assert_eq!(DownloadMode::from_setting(Some("nonsense")), DownloadMode::Auto);
        assert!(DownloadMode::Auto.wants_full(Some(FULL_BELOW - 1)));
        assert!(!DownloadMode::Auto.wants_full(Some(FULL_BELOW)));
        assert!(DownloadMode::Auto.wants_full(None));
        assert!(DownloadMode::Always.wants_full(Some(50_000_000)));
        assert!(!DownloadMode::HeadersOnly.wants_full(Some(10)));
    }

    fn same_attachments(skel: &[u8], raw: &[u8]) {
        let full = mime::parse(raw);
        let part = mime::parse_skeleton(skel);
        let key = |a: &crate::model::AttachmentInfo| {
            (a.index, a.filename.clone(), a.mime_type.clone(), a.content_id.clone(), a.inline)
        };
        assert_eq!(
            part.attachments.iter().map(key).collect::<Vec<_>>(),
            full.attachments.iter().map(key).collect::<Vec<_>>()
        );
        for (p, f) in part.attachments.iter().zip(&full.attachments) {
            let diff = (p.size as i64 - f.size as i64).abs();
            assert!(diff <= f.size as i64 / 50 + 64, "{}: {} vs {}", f.filename, p.size, f.size);
        }
    }

    #[test]
    fn partial_skeleton_keeps_text_and_the_attachment_list() {
        let raw = big_message(3_000_000);
        let (skel, level) = skeleton(&raw);
        assert_eq!(level, SKELETON);
        assert!(skel.len() < 40_000, "skeleton is {} bytes", skel.len());

        let full = mime::parse(&raw);
        let part = mime::parse_skeleton(&skel);
        assert_eq!(part.subject, full.subject);
        assert_eq!(part.body_text, full.body_text);
        assert_eq!(part.body_html, full.body_html);
        assert_eq!(part.snippet, full.snippet);
        assert_eq!(part.message_id, full.message_id);
        // Same attachments, same order, so indexes still work once the rest is fetched.
        same_attachments(&skel, &raw);
        let big = full.attachments.iter().find(|a| a.filename == "report.bin").unwrap();
        assert_eq!(big.size, 3_000_000);

        // The inline picture is in the skeleton; the attachments aren't.
        let inline = full.attachments.iter().find(|a| a.inline).unwrap();
        let (_, data) = mime::skeleton_attachment(&skel, inline.index).expect("kept");
        assert_eq!(data, mime::attachment(&raw, inline.index).unwrap().1);
        assert!(mime::skeleton_attachment(&skel, big.index).is_none(), "left out");
        let notes = full.attachments.iter().find(|a| a.filename == "notes.txt").unwrap();
        assert!(mime::skeleton_attachment(&skel, notes.index).is_none(), "attachments are fetched on demand");
    }
    #[test]
    fn partial_headers_from_bodystructure_give_the_same_parse() {
        // A part tree made from what a server's BODYSTRUCTURE says gives part headers that
        // parse like the originals: names (RFC 2231 and encoded words), IDs, dispositions.
        let raw: &[u8] = b"From: a@example.com\r\nSubject: s\r\nMIME-Version: 1.0\r\n\
Content-Type: multipart/mixed; boundary=\"outer\"\r\n\r\n--outer\r\n\
Content-Type: multipart/related; boundary=\"inner\"\r\n\r\n--inner\r\n\
Content-Type: text/html; charset=utf-8\r\n\r\n<p>Hi <img src=\"cid:pic@x\"></p>\r\n--inner\r\n\
Content-Type: image/png\r\nContent-ID: <pic@x>\r\nContent-Transfer-Encoding: base64\r\n\r\niVBORw0KGgo=\r\n--inner--\r\n\
--outer\r\nContent-Type: application/pdf; name=\"=?utf-8?Q?R=C3=A9sum=C3=A9.pdf?=\"\r\n\
Content-Disposition: attachment; filename*=utf-8''R%C3%A9sum%C3%A9.pdf\r\nContent-Transfer-Encoding: base64\r\n\r\nJVBERi0=\r\n\
--outer--\r\n";
        let structure: &[u8] = b"* 1 FETCH (UID 7 BODYSTRUCTURE (((\"text\" \"html\" (\"charset\" \"utf-8\") NIL NIL \"7bit\" 31 1 NIL NIL NIL NIL)\
(\"image\" \"png\" NIL \"<pic@x>\" NIL \"base64\" 12 NIL NIL NIL NIL) \"related\" (\"boundary\" \"inner\") NIL NIL NIL)\
(\"application\" \"pdf\" (\"name\" \"=?utf-8?Q?R=C3=A9sum=C3=A9.pdf?=\") NIL NIL \"base64\" 8 NIL \
(\"attachment\" (\"filename*\" \"utf-8''R%C3%A9sum%C3%A9.pdf\")) NIL NIL) \"mixed\" (\"boundary\" \"outer\") NIL NIL NIL))\r\n";
        let (_, response) = async_imap::imap_proto::Response::parse(structure).expect("parses");
        let async_imap::imap_proto::Response::Fetch(_, attrs) = response else { panic!("not a FETCH") };
        let b = attrs
            .iter()
            .find_map(|a| match a {
                async_imap::imap_proto::AttributeValue::BodyStructure(b) => Some(b),
                _ => None,
            })
            .expect("BODYSTRUCTURE");
        let tree = from_bodystructure(b);
        assert_eq!(fetch_items(&tree).unwrap(), "BODY.PEEK[1.1] BODY.PEEK[1.2]");
        let (_, _, sections) = serve(raw);
        let header_end = raw.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
        let (skel, _) = assemble(&raw[..header_end], &tree, &|s| sections.get(s).cloned()).expect("skeleton");
        same_attachments(&skel, raw);
        let p = mime::parse_skeleton(&skel);
        assert_eq!(p.attachments[1].filename, "Résumé.pdf");
        assert!(p.body_html.unwrap().contains("Hi"));
        assert!(mime::skeleton_attachment(&skel, 0).is_some(), "the inline picture");
    }

    #[test]
    fn partial_skeleton_cuts_long_text_at_a_line() {
        let long: String = (0..30_000).map(|i| format!("line {i} of sample text, aardvark\n")).collect();
        let raw = format!(
            "From: a@example.com\r\nTo: b@example.com\r\nSubject: Sample long text\r\nMessage-ID: <cut@x>\r\n\
             MIME-Version: 1.0\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n{long}"
        )
        .into_bytes();
        let (skel, level) = skeleton(&raw);
        assert_eq!(level, SKELETON_CUT);
        let p = mime::parse_skeleton(&skel);
        assert_eq!(p.message_id.as_deref(), Some("cut@x"));
        assert!(p.body_text.starts_with("line 0 of sample text"));
        assert!(
            p.body_text.len() <= TEXT_CAP as usize && p.body_text.len() > TEXT_CAP as usize - 100,
            "{}",
            p.body_text.len()
        );
        assert!(p.body_text.trim_end().ends_with("aardvark"), "cut at a line break");
    }

    #[test]
    fn partial_skeleton_strips_forged_markers() {
        let raw = b"From: a@example.com\r\nSubject: s\r\nX-OtherLook-Omitted: 5\r\nContent-Type: text/plain\r\n\r\nhello\r\n";
        let (skel, level) = skeleton(raw);
        assert_eq!(level, SKELETON);
        let text = String::from_utf8_lossy(&skel);
        assert!(!text.to_ascii_lowercase().contains("x-otherlook-omitted"), "{text}");
        assert_eq!(mime::parse_skeleton(&skel).body_text.trim(), "hello");
    }

    #[test]
    fn partial_fetch_items_follow_the_structure() {
        let raw = big_message(1000);
        let (_, tree, _) = serve(&raw);
        let items = fetch_items(&tree).unwrap();
        // Only the text parts' and the inline picture's content, whole (none is long enough
        // to cut).
        assert_eq!(sections(&tree).len(), items.split(' ').count(), "one section per item");
        assert_eq!(items.split(' ').count(), 3, "{items}");
        assert!(!items.contains("<0."), "{items}");
        assert!(!items.contains("BODY.PEEK[2]"), "attachments aren't fetched: {items}");
        let leaf = |mime: &str, has_id: bool, octets: u32| Part::Leaf {
            mime: mime.into(),
            attachment: false,
            has_id,
            base64: false,
            octets,
            header: Vec::new(),
        };
        assert_eq!(fetch_items(&leaf("text/plain", false, 10)).unwrap(), "BODY.PEEK[TEXT]");
        assert_eq!(fetch_items(&leaf("text/html", false, TEXT_CAP + 1)).unwrap(), format!("BODY.PEEK[TEXT]<0.{TEXT_CAP}>"));
        assert_eq!(fetch_items(&leaf("image/jpeg", true, INLINE_CAP + 1)).unwrap(), "", "too big to keep");
        let pdf = leaf("application/pdf", false, 10);
        assert_eq!(fetch_items(&pdf).unwrap(), "");
        let many = Part::Multipart { children: vec![pdf; MAX_PARTS + 1], boundary: None, header: Vec::new() };
        assert!(fetch_items(&many).is_none());
    }
}