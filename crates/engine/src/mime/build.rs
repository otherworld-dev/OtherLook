//! Composing outgoing mail with lettre.

use std::collections::HashMap;
use std::path::Path;
use std::str::FromStr;

use base64::Engine as _;

use lettre::address::Envelope;
use lettre::message::header::ContentType;
use lettre::message::{Attachment, Mailbox, MultiPart, SinglePart};
use lettre::Message;

use crate::model::{Address, Draft};
use crate::{Error, Result};

use super::text::html_to_text;

/// Extension -> MIME type. The first entry for a type is its preferred extension.
const MIME_TABLE: &[(&str, &str)] = &[
    ("pdf", "application/pdf"),
    ("png", "image/png"),
    ("jpg", "image/jpeg"),
    ("jpeg", "image/jpeg"),
    ("jpe", "image/jpeg"),
    ("gif", "image/gif"),
    ("webp", "image/webp"),
    ("bmp", "image/bmp"),
    ("svg", "image/svg+xml"),
    ("ico", "image/x-icon"),
    ("tif", "image/tiff"),
    ("tiff", "image/tiff"),
    ("heic", "image/heic"),
    ("avif", "image/avif"),
    ("txt", "text/plain"),
    ("log", "text/plain"),
    ("csv", "text/csv"),
    ("html", "text/html"),
    ("htm", "text/html"),
    ("css", "text/css"),
    ("md", "text/markdown"),
    ("ics", "text/calendar"),
    ("vcf", "text/vcard"),
    ("xml", "application/xml"),
    ("json", "application/json"),
    ("rtf", "application/rtf"),
    ("doc", "application/msword"),
    ("docx", "application/vnd.openxmlformats-officedocument.wordprocessingml.document"),
    ("xls", "application/vnd.ms-excel"),
    ("xlsx", "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"),
    ("ppt", "application/vnd.ms-powerpoint"),
    ("pptx", "application/vnd.openxmlformats-officedocument.presentationml.presentation"),
    ("odt", "application/vnd.oasis.opendocument.text"),
    ("ods", "application/vnd.oasis.opendocument.spreadsheet"),
    ("odp", "application/vnd.oasis.opendocument.presentation"),
    ("zip", "application/zip"),
    ("gz", "application/gzip"),
    ("tgz", "application/gzip"),
    ("7z", "application/x-7z-compressed"),
    ("rar", "application/vnd.rar"),
    ("tar", "application/x-tar"),
    ("eml", "message/rfc822"),
    ("msg", "application/vnd.ms-outlook"),
    ("mp3", "audio/mpeg"),
    ("wav", "audio/wav"),
    ("ogg", "audio/ogg"),
    ("m4a", "audio/mp4"),
    ("mp4", "video/mp4"),
    ("mov", "video/quicktime"),
    ("avi", "video/x-msvideo"),
    ("webm", "video/webm"),
    ("mkv", "video/x-matroska"),
];

/// Guesses a MIME type from a file name's extension.
pub(crate) fn mime_for_filename(name: &str) -> &'static str {
    let ext = Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default();
    MIME_TABLE
        .iter()
        .find(|(e, _)| *e == ext)
        .map(|&(_, m)| m)
        .unwrap_or("application/octet-stream")
}

/// The preferred extension (with the dot) for a MIME type, or "" if unknown.
pub(crate) fn extension_for_mime(mime: &str) -> String {
    let mime = mime.to_ascii_lowercase();
    MIME_TABLE
        .iter()
        .find(|(_, m)| *m == mime)
        .map(|(e, _)| format!(".{e}"))
        .unwrap_or_default()
}

fn parse_email(email: &str) -> Result<lettre::Address> {
    lettre::Address::from_str(email.trim())
        .map_err(|_| Error::Invalid(format!("invalid email address: {}", email.trim())))
}

fn mailbox(a: &Address) -> Result<Mailbox> {
    let name = a.name.as_deref().map(str::trim).filter(|n| !n.is_empty()).map(String::from);
    Ok(Mailbox::new(name, parse_email(&a.email)?))
}

fn bare_id(id: &str) -> Option<String> {
    let t = id.trim().trim_start_matches('<').trim_end_matches('>').trim();
    // Message ids never contain whitespace or brackets; refuse anything that
    // would let a value inject extra header content.
    if t.is_empty() || t.chars().any(|c| c.is_whitespace() || c.is_control() || c == '<' || c == '>') {
        None
    } else {
        Some(t.to_string())
    }
}

fn message_id_domain(email: &str) -> String {
    email
        .rsplit_once('@')
        .map(|(_, d)| d.trim().to_ascii_lowercase())
        .filter(|d| {
            !d.is_empty()
                && d.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'.' || c == b'-')
        })
        .unwrap_or_else(|| "otherlook.local".to_string())
}

/// Every address the message must be delivered to (To, Cc and Bcc), trimmed
/// and de-duplicated case-insensitively, in order. Use this for the SMTP
/// envelope: Bcc recipients are not in the bytes [`build`] returns.
pub fn envelope_recipients(draft: &Draft) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    draft
        .to
        .iter()
        .chain(&draft.cc)
        .chain(&draft.bcc)
        .map(|a| a.email.trim().to_string())
        .filter(|e| !e.is_empty() && seen.insert(e.to_ascii_lowercase()))
        .collect()
}

/// Builds the raw RFC 822 bytes of an outgoing message: From/To/Cc, Subject,
/// Date, a fresh `Message-ID: <uuid@sender-domain>`, In-Reply-To/References,
/// and a text + HTML alternative body, wrapped in multipart/mixed with the
/// draft's files and `extra_attachments` (filename, MIME type, bytes).
///
/// Bcc recipients are deliberately absent from the bytes (they would leak to
/// everyone via the copy appended to Sent); send to [`envelope_recipients`].
/// Use [`build_draft`] for a copy saved to Drafts, which keeps them.
///
/// Remote images the reading pane blocked (`data-remote-src`,
/// `data-remote-background`, as in a quoted original) are put back, so the
/// recipient gets the images the original had.
///
/// Pictures embedded in the HTML as `data:image/...;base64,` URIs (pasted, or
/// quoted from a message whose pictures the reading pane inlined) go out as
/// inline parts of a `multipart/related` body, each with a Content-ID the HTML
/// refers to as `cid:`: many mail programs block `data:` images. Use
/// [`build_with_originals`] to carry over `cid:` references copied from another
/// message as well.
pub fn build(
    draft: &Draft,
    from: &Address,
    extra_attachments: &[(String, String, Vec<u8>)],
) -> Result<Vec<u8>> {
    build_inner(draft, from, extra_attachments, &[], false)
}

/// [`build`] (or with `keep_bcc`, [`build_draft`]) for a reply, forward or reopened draft:
/// `originals` are the raw messages its HTML may have been copied from (the message being
/// answered or forwarded, the draft itself), so a `cid:` picture reference left in the
/// quoted HTML takes the picture along. Pictures embedded as `data:` URIs become inline
/// parts either way; see [`build`].
pub fn build_with_originals(
    draft: &Draft,
    from: &Address,
    extra_attachments: &[(String, String, Vec<u8>)],
    originals: &[&[u8]],
    keep_bcc: bool,
) -> Result<Vec<u8>> {
    build_inner(draft, from, extra_attachments, originals, keep_bcc)
}

/// Like [`build`], but for the copy saved to Drafts: the Bcc header stays in
/// the bytes (as Outlook does) so reopening the draft keeps its Bcc
/// recipients. Never send these bytes or append them to Sent.
pub fn build_draft(
    draft: &Draft,
    from: &Address,
    extra_attachments: &[(String, String, Vec<u8>)],
) -> Result<Vec<u8>> {
    build_inner(draft, from, extra_attachments, &[], true)
}

/// An iMIP reply to a meeting invitation (RFC 6047): `text` as a plain-text part and `ics`
/// (a METHOD:REPLY object) as `text/calendar; method=REPLY`, together as
/// multipart/alternative, so calendar programs act on it and people can read it. Threads it
/// under the invitation (`in_reply_to`, a bare Message-ID).
pub fn build_calendar_reply(
    from: &Address,
    to: &Address,
    subject: &str,
    text: &str,
    ics: &str,
    in_reply_to: Option<&str>,
) -> Result<Vec<u8>> {
    let mut builder = Message::builder()
        .from(mailbox(from)?)
        .to(mailbox(to)?)
        .subject(subject.trim())
        .date_now()
        .message_id(Some(format!("<{}@{}>", uuid::Uuid::new_v4(), message_id_domain(&from.email))));
    if let Some(id) = in_reply_to.and_then(bare_id) {
        builder = builder.in_reply_to(format!("<{id}>")).references(format!("<{id}>"));
    }
    let calendar = ContentType::parse("text/calendar; method=REPLY; charset=utf-8")
        .map_err(|e| Error::Invalid(format!("calendar content type: {e}")))?;
    let body = MultiPart::alternative()
        .singlepart(SinglePart::plain(text.to_string()))
        .singlepart(SinglePart::builder().header(calendar).body(ics.to_string()));
    let message = builder.multipart(body).map_err(|e| Error::Invalid(format!("couldn't build the reply: {e}")))?;
    Ok(message.formatted())
}

/// A meeting message from its organiser (iMIP, RFC 6047): `text` and `html` for people,
/// and the iTIP object `ics` as `text/calendar; method=<METHOD>`, the three together as
/// multipart/alternative so calendar programs act on it; the same .ics is attached as
/// invite.ics (`application/ics`) for programs that only look at attachments. Required
/// attendees go in To, optional ones in Cc. `method` is REQUEST, CANCEL and the like.
#[allow(clippy::too_many_arguments)]
pub fn build_meeting_mail(
    from: &Address,
    to: &[Address],
    cc: &[Address],
    subject: &str,
    text: &str,
    html: &str,
    method: &str,
    ics: &str,
) -> Result<Vec<u8>> {
    if method.is_empty() || !method.bytes().all(|b| b.is_ascii_alphabetic() || b == b'-') {
        return Err(Error::Invalid(format!("not an iTIP method: {method}")));
    }
    if to.is_empty() && cc.is_empty() {
        return Err(Error::Invalid("the meeting message has no recipients".into()));
    }
    let mut builder = Message::builder()
        .from(mailbox(from)?)
        .subject(clean_subject(subject))
        .date_now()
        .message_id(Some(format!("<{}@{}>", uuid::Uuid::new_v4(), message_id_domain(&from.email))))
        .user_agent(format!("OtherLook {}", env!("CARGO_PKG_VERSION")));
    for a in to {
        builder = builder.to(mailbox(a)?);
    }
    for a in cc {
        builder = builder.cc(mailbox(a)?);
    }
    let method = method.to_ascii_uppercase();
    let calendar = ContentType::parse(&format!("text/calendar; charset=utf-8; method={method}"))
        .map_err(|e| Error::Invalid(format!("calendar content type: {e}")))?;
    let ics_type = ContentType::parse("application/ics").map_err(|e| Error::Invalid(format!("ics content type: {e}")))?;
    let body = MultiPart::mixed()
        .multipart(
            MultiPart::alternative()
                .singlepart(SinglePart::plain(text.to_string()))
                .singlepart(SinglePart::html(html.to_string()))
                .singlepart(SinglePart::builder().header(calendar).body(ics.to_string())),
        )
        .singlepart(Attachment::new("invite.ics".to_string()).body(ics.to_string(), ics_type));
    let message = builder.multipart(body).map_err(|e| Error::Invalid(format!("couldn't build the meeting message: {e}")))?;
    Ok(message.formatted())
}

/// The Bcc recipients of a raw message: only drafts made by [`build_draft`]
/// carry them. Empty if there are none or the message can't be parsed.
pub fn bcc_of(raw: &[u8]) -> Vec<Address> {
    std::panic::catch_unwind(|| {
        mail_parser::MessageParser::default()
            .parse(raw)
            .map(|m| super::address_list(m.bcc()))
            .unwrap_or_default()
    })
    .unwrap_or_default()
}

/// Turns the reading pane's blocked-image markers back into real attributes.
fn restore_remote_images(html: &str) -> String {
    html.replace(" data-remote-src=\"", " src=\"").replace(" data-remote-background=\"", " background=\"")
}

/// A picture sent as an inline part of a `multipart/related` body.
struct InlinePart {
    /// Without angle brackets.
    cid: String,
    mime: String,
    data: Vec<u8>,
}

/// The next `src` or `background` attribute value in `html` at or after byte `from`
/// (`lower` is `html` in ASCII lower case): the byte range of the value, inside its quotes.
fn next_image_attr(html: &str, lower: &str, from: usize) -> Option<(usize, usize)> {
    let mut i = from;
    loop {
        let (at, len) = ["src", "background"]
            .iter()
            .filter_map(|name| lower[i..].find(name).map(|p| (i + p, name.len())))
            .min()?;
        i = at + len;
        if at == 0 || !lower[..at].ends_with(|c: char| c.is_ascii_whitespace() || c == '/') {
            continue; // part of a longer name (data-remote-src) or of the text
        }
        let Some(rest) = lower[i..].trim_start().strip_prefix('=') else { continue };
        let rest = rest.trim_start();
        let quote = match rest.chars().next() {
            Some(q @ ('"' | '\'')) => q,
            _ => continue,
        };
        let start = lower.len() - rest.len() + 1;
        let end = start + html[start..].find(quote)?;
        return Some((start, end));
    }
}

/// A `data:` URI's picture: (MIME type, bytes). Only base64 images.
fn data_image(uri: &str) -> Option<(String, Vec<u8>)> {
    let rest = uri.get(..5).filter(|p| p.eq_ignore_ascii_case("data:")).map(|_| &uri[5..])?;
    let (meta, payload) = rest.split_once(',')?;
    let mut fields = meta.split(';').map(str::trim);
    let mime = fields.next()?.to_ascii_lowercase();
    if !mime.starts_with("image/") || !super::is_token_mime(&mime) {
        return None;
    }
    if !fields.any(|f| f.eq_ignore_ascii_case("base64")) {
        return None;
    }
    let clean: String = payload.chars().filter(|c| !c.is_ascii_whitespace()).collect();
    let data = base64::engine::general_purpose::STANDARD
        .decode(clean.as_bytes())
        .or_else(|_| base64::engine::general_purpose::STANDARD_NO_PAD.decode(clean.trim_end_matches('=').as_bytes()))
        .ok()?;
    (!data.is_empty()).then_some((mime, data))
}

/// Pictures in `originals` by Content-ID (lower case, no angle brackets): (MIME type, bytes).
fn original_pictures(originals: &[&[u8]]) -> HashMap<String, (String, Vec<u8>)> {
    use mail_parser::MimeHeaders;
    let mut out = HashMap::new();
    for raw in originals {
        let found = std::panic::catch_unwind(|| {
            let mut found = Vec::new();
            if let Some(msg) = mail_parser::MessageParser::default().parse(*raw) {
                for part in &msg.parts {
                    let Some(cid) = part.content_id().and_then(super::clean_id) else { continue };
                    let mut mime = super::part_mime(part);
                    if !mime.starts_with("image/") {
                        match part.attachment_name().map(mime_for_filename) {
                            Some(m) if m.starts_with("image/") => mime = m.to_string(),
                            _ => continue,
                        }
                    }
                    if !part.contents().is_empty() {
                        found.push((cid.to_ascii_lowercase(), (mime, part.contents().to_vec())));
                    }
                }
            }
            found
        });
        for (cid, picture) in found.unwrap_or_default() {
            out.entry(cid).or_insert(picture);
        }
    }
    out
}

/// The Content-IDs (lower case) of the parts of `raw` that are there but empty: what a
/// skeleton ([`crate::partial`]) left out.
fn left_out_parts(raw: &[u8]) -> Vec<String> {
    use mail_parser::MimeHeaders;
    std::panic::catch_unwind(|| {
        let mut out = Vec::new();
        if let Some(msg) = mail_parser::MessageParser::default().parse(raw) {
            for part in &msg.parts {
                if let Some(cid) = part.content_id().and_then(super::clean_id) {
                    if part.contents().is_empty() {
                        out.push(cid.to_ascii_lowercase());
                    }
                }
            }
        }
        out
    })
    .unwrap_or_default()
}

/// The `cid:` pictures `html` refers to that none of `originals` has with its bytes,
/// although one of `partial` (stored copies whose rest couldn't be fetched) lists it, left
/// out. Building the message now would lose them. Lower case, no angle brackets.
pub fn missing_pictures(html: &str, originals: &[&[u8]], partial: &[&[u8]]) -> Vec<String> {
    let lower = html.to_ascii_lowercase();
    if !lower.contains("cid:") || partial.is_empty() {
        return Vec::new();
    }
    let left_out: Vec<String> = partial.iter().flat_map(|raw| left_out_parts(raw)).collect();
    if left_out.is_empty() {
        return Vec::new();
    }
    let have = original_pictures(originals);
    let mut missing: Vec<String> = Vec::new();
    let mut search = 0;
    while let Some((start, end)) = next_image_attr(html, &lower, search) {
        search = end + 1;
        let value = &html[start..end];
        if value.len() <= 4 || !value[..4].eq_ignore_ascii_case("cid:") {
            continue;
        }
        let key = super::percent_decode(&value[4..].replace("&amp;", "&")).trim().to_ascii_lowercase();
        if left_out.contains(&key) && !have.contains_key(&key) && !missing.contains(&key) {
            missing.push(key);
        }
    }
    missing
}

/// Moves the pictures of `html` into inline parts: every `data:image/...;base64,` `src` or
/// `background` becomes `cid:` with a new Content-ID at `domain` (the same picture twice
/// gets one part), and a `cid:` reference matching a picture in `originals` keeps its
/// Content-ID and takes the picture along. Anything else is left as it was. Returns the
/// new HTML and the parts, in the order they're first used.
fn inline_images(html: &str, originals: &[&[u8]], domain: &str) -> (String, Vec<InlinePart>) {
    let lower = html.to_ascii_lowercase();
    if !lower.contains("data:image/") && !lower.contains("cid:") {
        return (html.to_string(), Vec::new());
    }
    let pictures = if lower.contains("cid:") && !originals.is_empty() { original_pictures(originals) } else { HashMap::new() };
    let mut parts: Vec<InlinePart> = Vec::new();
    let mut out = String::with_capacity(html.len());
    let mut copied = 0;
    let mut search = 0;
    while let Some((start, end)) = next_image_attr(html, &lower, search) {
        search = end + 1;
        let value = &html[start..end];
        let cid = if let Some((mime, data)) = data_image(value) {
            match parts.iter().find(|p| p.mime == mime && p.data == data) {
                Some(p) => p.cid.clone(),
                None => {
                    let cid = format!("{}@{domain}", uuid::Uuid::new_v4().simple());
                    parts.push(InlinePart { cid: cid.clone(), mime, data });
                    cid
                }
            }
        } else if value.len() > 4 && value[..4].eq_ignore_ascii_case("cid:") {
            let key = super::percent_decode(&value[4..].replace("&amp;", "&")).trim().to_string();
            if !parts.iter().any(|p| p.cid.eq_ignore_ascii_case(&key)) {
                match pictures.get(&key.to_ascii_lowercase()) {
                    Some((mime, data)) if super::clean_id(&key).as_deref() == Some(key.as_str()) => {
                        parts.push(InlinePart { cid: key.clone(), mime: mime.clone(), data: data.clone() })
                    }
                    _ => {}
                }
            }
            continue; // the reference itself stays as it is
        } else {
            continue;
        };
        out.push_str(&html[copied..start]);
        out.push_str("cid:");
        out.push_str(&cid);
        copied = end;
    }
    out.push_str(&html[copied..]);
    (out, parts)
}

fn build_inner(
    draft: &Draft,
    from: &Address,
    extra_attachments: &[(String, String, Vec<u8>)],
    originals: &[&[u8]],
    keep_bcc: bool,
) -> Result<Vec<u8>> {
    let from_mailbox = mailbox(from)?;
    let mut builder = Message::builder().from(from_mailbox.clone());
    for a in &draft.to {
        builder = builder.to(mailbox(a)?);
    }
    for a in &draft.cc {
        builder = builder.cc(mailbox(a)?);
    }
    if keep_bcc {
        for a in &draft.bcc {
            builder = builder.bcc(mailbox(a)?);
        }
        builder = builder.keep_bcc();
    }
    let mut envelope_to = vec![];
    for a in draft.to.iter().chain(&draft.cc).chain(&draft.bcc) {
        envelope_to.push(parse_email(&a.email)?);
    }
    if envelope_to.is_empty() {
        // Drafts may have no recipients yet; lettre insists on an envelope
        // recipient, which never makes it into the bytes anyway.
        envelope_to.push(from_mailbox.email.clone());
    }
    let envelope = Envelope::new(Some(from_mailbox.email.clone()), envelope_to)
        .map_err(|e| Error::Invalid(e.to_string()))?;

    builder = builder
        .envelope(envelope)
        .subject(clean_subject(&draft.subject))
        .date_now()
        .message_id(Some(format!("<{}@{}>", uuid::Uuid::new_v4(), message_id_domain(&from.email))))
        .user_agent(format!("OtherLook {}", env!("CARGO_PKG_VERSION")));

    let in_reply_to = draft.in_reply_to.as_deref().and_then(bare_id);
    let mut references: Vec<String> = draft.references.iter().filter_map(|r| bare_id(r)).collect();
    if let Some(irt) = &in_reply_to {
        builder = builder.in_reply_to(format!("<{irt}>"));
        if !references.contains(irt) {
            references.push(irt.clone());
        }
    }
    if !references.is_empty() {
        let joined: Vec<String> = references.iter().map(|r| format!("<{r}>")).collect();
        builder = builder.references(joined.join(" "));
    }

    // Body.
    let body_html = restore_remote_images(&draft.body_html);
    let html = body_html.trim();
    let text = if draft.body_text.trim().is_empty() && !html.is_empty() {
        html_to_text(&body_html)
    } else {
        draft.body_text.clone()
    };
    enum Body {
        Single(SinglePart),
        Multi(MultiPart),
    }
    let body = if html.is_empty() {
        Body::Single(SinglePart::plain(text))
    } else {
        let (body_html, pictures) = inline_images(&body_html, originals, &message_id_domain(&from.email));
        if pictures.is_empty() {
            Body::Multi(MultiPart::alternative_plain_html(text, body_html))
        } else {
            let mut related = MultiPart::related().singlepart(SinglePart::html(body_html));
            for (n, p) in pictures.into_iter().enumerate() {
                let name = format!("image{:03}{}", n + 1, extension_for_mime(&p.mime));
                let content_type = ContentType::parse(&p.mime)
                    .unwrap_or_else(|_| ContentType::parse("application/octet-stream").expect("valid mime"));
                related = related.singlepart(Attachment::new_inline_with_name(p.cid, name).body(p.data, content_type));
            }
            Body::Multi(MultiPart::alternative().singlepart(SinglePart::plain(text)).multipart(related))
        }
    };

    let mut attachments: Vec<SinglePart> = Vec::new();
    for path in &draft.attachments {
        let p = Path::new(path);
        let content = std::fs::read(p).map_err(|e| {
            Error::Io(std::io::Error::new(e.kind(), format!("attachment {path}: {e}")))
        })?;
        let filename = p
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "attachment".to_string());
        let mime = mime_for_filename(&filename);
        attachments.push(attachment_part(&filename, mime, content));
    }
    for (filename, mime, content) in extra_attachments {
        attachments.push(attachment_part(filename, mime, content.clone()));
    }

    let message = if attachments.is_empty() {
        match body {
            Body::Single(p) => builder.singlepart(p),
            Body::Multi(m) => builder.multipart(m),
        }
    } else {
        let mut mixed = match body {
            Body::Single(p) => MultiPart::mixed().singlepart(p),
            Body::Multi(m) => MultiPart::mixed().multipart(m),
        };
        for a in attachments {
            mixed = mixed.singlepart(a);
        }
        builder.multipart(mixed)
    }
    .map_err(|e| Error::Invalid(e.to_string()))?;

    let raw = message.formatted();
    Ok(if keep_bcc { raw } else { strip_header(raw, "bcc") })
}

fn clean_subject(s: &str) -> String {
    s.chars().map(|c| if c.is_control() { ' ' } else { c }).collect::<String>().trim().to_string()
}

fn attachment_part(filename: &str, mime: &str, content: Vec<u8>) -> SinglePart {
    let filename = super::sanitise_filename(filename);
    let filename = if filename.is_empty() { "attachment".to_string() } else { filename };
    let content_type = ContentType::parse(mime)
        .unwrap_or_else(|_| ContentType::parse("application/octet-stream").expect("valid mime"));
    Attachment::new(filename).body(content, content_type)
}

/// Removes every occurrence of a header (including folded continuation lines)
/// from the header block of a raw message. Belt and braces: lettre already
/// drops Bcc, but the bytes go into the Sent folder so it must never be there.
fn strip_header(raw: Vec<u8>, name: &str) -> Vec<u8> {
    let header_end = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|p| p + 2)
        .unwrap_or(raw.len());
    let prefix = format!("{name}:");
    let mut out = Vec::with_capacity(raw.len());
    let mut skipping = false;
    let mut start = 0;
    while start < header_end {
        let end = raw[start..header_end]
            .windows(2)
            .position(|w| w == b"\r\n")
            .map(|p| start + p + 2)
            .unwrap_or(header_end);
        let line = &raw[start..end];
        let continuation = line.first().is_some_and(|c| *c == b' ' || *c == b'\t');
        if !continuation {
            skipping = line.len() >= prefix.len() && line[..prefix.len()].eq_ignore_ascii_case(prefix.as_bytes());
        }
        if !skipping {
            out.extend_from_slice(line);
        }
        start = end;
    }
    out.extend_from_slice(&raw[header_end..]);
    out
}

/// `raw` with its top-level Date header set to `unix` (in the machine's zone): a message
/// built when it was scheduled says when it actually went. Added if it has none.
pub fn redate(raw: &[u8], unix: i64) -> Vec<u8> {
    let Some(when) = chrono::DateTime::from_timestamp(unix, 0) else { return raw.to_vec() };
    let date = format!("Date: {}\r\n", when.with_timezone(&chrono::Local).to_rfc2822());
    let head_end = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|p| p + 2)
        .or_else(|| raw.windows(2).position(|w| w == b"\n\n").map(|p| p + 1))
        .unwrap_or(raw.len());
    let line_end = |from: usize| raw[from..head_end].iter().position(|&b| b == b'\n').map_or(head_end, |p| from + p + 1);
    // Each header field in turn, with its folded lines.
    let mut start = 0;
    while start < head_end {
        let mut end = line_end(start);
        while end < head_end && matches!(raw[end], b' ' | b'\t') {
            end = line_end(end);
        }
        if end - start > 5 && raw[start..start + 5].eq_ignore_ascii_case(b"date:") {
            let mut out = Vec::with_capacity(raw.len() + 8);
            out.extend_from_slice(&raw[..start]);
            out.extend_from_slice(date.as_bytes());
            out.extend_from_slice(&raw[end..]);
            return out;
        }
        start = end;
    }
    let mut out = date.into_bytes();
    out.extend_from_slice(raw);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mime::parse;

    fn addr(name: Option<&str>, email: &str) -> Address {
        Address { name: name.map(String::from), email: email.to_string() }
    }

    fn draft() -> Draft {
        Draft {
            account_id: 1,
            to: vec![addr(Some("Bob Example"), "bob@example.com")],
            bcc: vec![addr(Some("Secret Person"), "hidden@example.com"), addr(None, "also@example.org")],
            subject: "Plans".to_string(),
            body_html: "<p>Hi</p>".to_string(),
            body_text: "Hi".to_string(),
            ..Draft::default()
        }
    }

    fn from() -> Address {
        addr(Some("Alice"), "alice@owner.example")
    }

    #[test]
    fn outgoing_mail_gets_its_remote_images_back() {
        let mut d = draft();
        d.body_html = concat!(
            "<p>Reply</p><img data-remote-src=\"https://example.com/a.png\" alt=\"a\">",
            "<table data-remote-background=\"https://example.com/bg.jpg\"><tr><td>x</td></tr></table>",
            "<img src=\"cid:logo@x\">"
        )
        .to_string();
        for raw in [build(&d, &from(), &[]).unwrap(), build_draft(&d, &from(), &[]).unwrap()] {
            let html = parse(&raw).body_html.unwrap_or_default();
            let raw_text = String::from_utf8_lossy(&raw).to_string();
            assert!(!raw_text.contains("data-remote-"), "{raw_text}");
            assert!(html.contains("https://example.com/a.png"), "{html}");
            assert!(html.contains("https://example.com/bg.jpg"), "{html}");
        }
        assert_eq!(
            restore_remote_images(&d.body_html),
            concat!(
                "<p>Reply</p><img src=\"https://example.com/a.png\" alt=\"a\">",
                "<table background=\"https://example.com/bg.jpg\"><tr><td>x</td></tr></table>",
                "<img src=\"cid:logo@x\">"
            )
        );
        // Text that merely mentions the attribute is left alone.
        assert_eq!(restore_remote_images("data-remote-src=\"x\""), "data-remote-src=\"x\"");
    }

    fn picture(seed: u32) -> Vec<u8> {
        let mut v = b"\x89PNG\r\n\x1a\n".to_vec();
        v.extend((0..600u32).map(|i| (i.wrapping_mul(seed) >> 3) as u8));
        v
    }

    fn data_uri(bytes: &[u8]) -> String {
        format!("data:image/png;base64,{}", base64::engine::general_purpose::STANDARD.encode(bytes))
    }

    /// The HTML part and the inline parts (Content-ID, bytes) of a built message.
    fn html_and_inline(raw: &[u8]) -> (String, Vec<(String, Vec<u8>)>) {
        use mail_parser::MimeHeaders;
        let msg = mail_parser::MessageParser::default().parse(raw).unwrap();
        let html = msg.body_html(0).unwrap().to_string();
        let inline = msg
            .attachments()
            .filter_map(|p| p.content_id().map(|c| (c.trim_matches(['<', '>']).to_string(), p.contents().to_vec())))
            .collect();
        (html, inline)
    }

    #[test]
    fn data_uri_pictures_go_out_as_inline_parts() {
        let (a, b) = (picture(7), picture(13));
        let mut d = draft();
        d.body_text = String::new();
        d.body_html = format!(
            r#"<p>Look:</p><img src="{0}" alt="a"><IMG SRC='{0}'><img src="{1}"><table background="{0}"><tr><td>x</td></tr></table>"#,
            data_uri(&a),
            data_uri(&b)
        );
        for raw in [build(&d, &from(), &[]).unwrap(), build_draft(&d, &from(), &[]).unwrap()] {
            let text = String::from_utf8_lossy(&raw).to_string();
            let lower = text.to_ascii_lowercase();
            assert!(lower.contains("multipart/related") && lower.contains("multipart/alternative"), "{text}");
            assert!(lower.contains("content-id: <"), "{text}");
            let (html, inline) = html_and_inline(&raw);
            assert!(!html.contains("data:"), "{html}");
            // One part per picture, however often it's used.
            assert_eq!(inline.len(), 2, "{inline:?}");
            let (cid_a, data_a) = &inline[0];
            assert_eq!(data_a, &a);
            assert_eq!(inline[1].1, b);
            assert!(cid_a.ends_with("@owner.example"), "{cid_a}");
            assert_eq!(html.matches(&format!("cid:{cid_a}")).count(), 3, "{html}");
            assert!(html.contains(&format!("src=\"cid:{}\"", inline[1].0)), "{html}");
            // The text alternative is still there.
            let p = parse(&raw);
            assert!(p.body_text.contains("Look:"), "{}", p.body_text);
        }
        // No pictures: the plain text + HTML alternative as before.
        let plain = build(&draft(), &from(), &[]).unwrap();
        assert!(!String::from_utf8_lossy(&plain).to_ascii_lowercase().contains("multipart/related"));
    }

    #[test]
    fn data_uris_that_are_not_pictures_are_left_alone() {
        let mut d = draft();
        d.body_html = r#"<a href="data:image/png;base64,AAAA">x</a><img src="data:text/html;base64,PGI+"><img data-x src="data:image/png,notbase64"><p>src="data:image/png;base64,AAAA" in text</p>"#.to_string();
        let raw = build(&d, &from(), &[]).unwrap();
        assert!(!String::from_utf8_lossy(&raw).to_ascii_lowercase().contains("multipart/related"));
    }

    #[test]
    fn cid_references_take_the_original_picture_along() {
        let pic = picture(5);
        let original = format!(
            "From: a@example.com\r\nMessage-ID: <o@x>\r\nMIME-Version: 1.0\r\n\
             Content-Type: multipart/related; boundary=\"b\"\r\n\r\n--b\r\nContent-Type: text/html\r\n\r\n\
             <img src=\"cid:logo@x\">\r\n--b\r\nContent-Type: image/png\r\nContent-ID: <logo@x>\r\n\
             Content-Transfer-Encoding: base64\r\n\r\n{}\r\n--b--\r\n",
            base64::engine::general_purpose::STANDARD.encode(&pic)
        );
        let mut d = draft();
        d.body_html = r#"<p>Reply</p><img src="cid:logo@x"><img src="cid:LOGO@x"><img src="cid:missing@x">"#.into();
        let raw = build_with_originals(&d, &from(), &[], &[original.as_bytes()], false).unwrap();
        let (html, inline) = html_and_inline(&raw);
        assert_eq!(inline, vec![("logo@x".to_string(), pic)]);
        assert!(html.contains("cid:logo@x") && html.contains("cid:missing@x"), "{html}");
        // Without the original there's nothing to carry over.
        let alone = build(&d, &from(), &[]).unwrap();
        assert!(!String::from_utf8_lossy(&alone).to_ascii_lowercase().contains("multipart/related"));
    }

    #[test]
    fn reply_to_a_message_with_an_inline_picture() {
        use crate::model::{FolderRole, NewMessage};
        use crate::Store;
        // The original: a picture shown inline, as another program sends it.
        let pic = picture(11);
        let mut original = draft();
        original.body_html = format!(r#"<p>Sample picture:</p><img src="{}" alt="sample">"#, data_uri(&pic));
        let original_raw = build(&original, &addr(Some("Sam Sample"), "sam@example.com"), &[]).unwrap();

        // Stored and opened: the reading pane gets the picture as a data: URI.
        let s = Store::open_in_memory().unwrap();
        let a = s.insert_account(&crate::store::tests::account_input("alice@owner.example")).unwrap().id;
        let inbox = s.upsert_folder(a, "INBOX", "Inbox", Some("/"), Some(FolderRole::Inbox)).unwrap();
        let id = s
            .upsert_message(&NewMessage {
                account_id: a,
                folder_id: inbox,
                uid: Some(1),
                is_read: false,
                is_flagged: false,
                is_draft: false,
                is_answered: false,
                size: original_raw.len() as u32,
                internal_date: 0,
                parsed: parse(&original_raw),
                raw: original_raw.clone(),
            })
            .unwrap();
        let shown = s.get_message(id).unwrap().body_html.unwrap();
        assert!(shown.contains("data:image/png;base64,"), "{shown}");

        // The reply quotes it, as the composer does, and goes out with the picture inline.
        let mut reply = draft();
        reply.body_html = format!("<p>Sample reply.</p><div>{shown}</div>");
        let raw = build_with_originals(&reply, &from(), &[], &[&original_raw], false).unwrap();
        let text = String::from_utf8_lossy(&raw).to_ascii_lowercase();
        assert!(text.contains("multipart/related"), "{text}");
        let (html, inline) = html_and_inline(&raw);
        assert!(!html.contains("data:"), "{html}");
        assert_eq!(inline.len(), 1);
        assert_eq!(inline[0].1, pic);
        assert!(html.contains(&format!("src=\"cid:{}\"", inline[0].0)), "{html}");
        // And it reads back with the picture inline.
        let back = parse(&raw);
        assert!(back.attachments.iter().any(|x| x.inline && x.content_id.as_deref() == Some(inline[0].0.as_str())));
        assert!(!back.attachments.iter().any(|x| !x.inline), "no stray attachments");
    }

    #[test]
    fn drafts_keep_bcc_but_sent_mail_does_not() {
        let d = draft();
        let sent = build(&d, &from(), &[]).unwrap();
        assert!(!String::from_utf8_lossy(&sent).to_ascii_lowercase().contains("hidden@example.com"));
        assert!(bcc_of(&sent).is_empty());

        let saved = build_draft(&d, &from(), &[]).unwrap();
        let headers = String::from_utf8_lossy(&saved).split("\r\n\r\n").next().unwrap().to_string();
        assert!(headers.contains("Bcc: "), "{headers}");
        let bcc = bcc_of(&saved);
        assert_eq!(bcc.len(), 2, "{bcc:?}");
        assert_eq!(bcc[0].email, "hidden@example.com");
        assert_eq!(bcc[0].name.as_deref(), Some("Secret Person"));
        assert_eq!(bcc[1].email, "also@example.org");
        // Everything else matches the outgoing build.
        let p = parse(&saved);
        assert_eq!(p.to[0].email, "bob@example.com");
        assert_eq!(p.subject, "Plans");

        let mut d = draft();
        d.bcc.clear();
        let saved = build_draft(&d, &from(), &[]).unwrap();
        assert!(!String::from_utf8_lossy(&saved).to_ascii_lowercase().contains("bcc:"));
        assert!(bcc_of(&saved).is_empty());
        assert!(bcc_of(b"not a message at all").is_empty());
    }

    #[test]
    fn mime_redate_replaces_only_the_top_level_date() {
        let raw = b"From: a@x.example\r\nDate: Mon, 02 Nov 2026\r\n 10:00:00 +0000\r\nSubject: Date: not this\r\n\r\nDate: nor this\r\n";
        let out = String::from_utf8(redate(raw, 1_800_000_000)).unwrap();
        assert_eq!(out.matches("Date:").count(), 3, "{out}");
        assert!(!out.contains("02 Nov 2026"), "{out}");
        assert!(out.starts_with("From: a@x.example\r\nDate: "), "{out}");
        assert!(out.contains("2027") && out.contains("\r\nSubject: Date: not this\r\n\r\nDate: nor this"), "{out}");
        let none = String::from_utf8(redate(b"Subject: x\r\n\r\nbody", 1_800_000_000)).unwrap();
        assert!(none.starts_with("Date: ") && none.ends_with("Subject: x\r\n\r\nbody"), "{none}");
    }
}
