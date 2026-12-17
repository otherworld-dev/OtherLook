//! Parsing incoming mail, sanitising HTML and building outgoing mail.
//!
//! - [`parse`] turns raw RFC 822 bytes into a [`ParsedMessage`]; it never panics.
//! - [`sanitise_html`] makes HTML safe to show and blocks remote images.
//! - [`inline_cid_images`] swaps `cid:` image references for `data:` URIs.
//! - [`build`] composes an outgoing message from a [`Draft`]; [`build_draft`] the copy
//!   saved to Drafts (which keeps Bcc).

mod build;
mod sanitise;
mod text;
#[cfg(test)]
mod tests;

use std::collections::HashMap;

use base64::Engine as _;
use mail_parser::{MessageParser, MessagePart, MimeHeaders, PartType};

use crate::model::{Address, AttachmentInfo, ParsedMessage};
use crate::{Error, Result};

pub use build::{
    bcc_of, build, build_calendar_reply, build_draft, build_meeting_mail, build_with_originals, envelope_recipients,
    missing_pictures, redate,
};
pub use sanitise::{sanitise_html, sanitise_signature};
pub use text::{html_to_text, snippet};

/// Subject given to a message that could not be parsed at all.
pub const UNREADABLE_SUBJECT: &str = "(unreadable message)";

/// Parses a raw message. Never panics: anything mail-parser can't make sense
/// of yields a message with what could be salvaged (the raw text as the body).
/// Missing Date gives `date == 0`, missing From gives `from == None`.
pub fn parse(raw: &[u8]) -> ParsedMessage {
    match std::panic::catch_unwind(|| parse_inner(raw, false)) {
        Ok(Some(parsed)) => parsed,
        _ => unreadable(raw),
    }
}

/// Parses the skeleton of a partly downloaded message ([`crate::partial`]): like [`parse`],
/// but a part left out of it reports the size it has on the server, not 0.
pub fn parse_skeleton(raw: &[u8]) -> ParsedMessage {
    match std::panic::catch_unwind(|| parse_inner(raw, true)) {
        Ok(Some(parsed)) => parsed,
        _ => unreadable(raw),
    }
}

/// One attachment of a skeleton ([`crate::partial`]), if the skeleton has all of it (a small
/// inline picture or an invitation does); `None` if it was left out or cut short, or isn't
/// there.
pub fn skeleton_attachment(raw: &[u8], index: u32) -> Option<(AttachmentInfo, Vec<u8>)> {
    std::panic::catch_unwind(|| {
        let msg = MessageParser::default().parse(raw)?;
        let &id = msg.attachments.get(index as usize)?;
        let part = msg.parts.get(id as usize)?;
        if marker(part, raw, crate::partial::OMITTED_HEADER).is_some()
            || marker(part, raw, crate::partial::CUT_HEADER).is_some()
        {
            return None;
        }
        Some((attachment_info(part, index, Some(raw)), part.contents().to_vec()))
    })
    .ok()
    .flatten()
}

/// The value of one of a part's headers, read straight from the raw bytes (for the
/// skeleton markers, which mail-parser doesn't know).
fn marker(part: &MessagePart, raw: &[u8], name: &str) -> Option<String> {
    let h = part.headers().iter().rev().find(|h| h.name.as_str().eq_ignore_ascii_case(name))?;
    let value = raw.get(h.offset_start as usize..h.offset_end as usize)?;
    Some(String::from_utf8_lossy(value).trim().to_string())
}

fn unreadable(raw: &[u8]) -> ParsedMessage {
    const MAX_BODY: usize = 256 * 1024;
    let lossy = String::from_utf8_lossy(&raw[..raw.len().min(MAX_BODY)]);
    let body_text: String = lossy
        .chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
        .collect();
    ParsedMessage {
        subject: UNREADABLE_SUBJECT.to_string(),
        snippet: snippet(&body_text),
        body_text,
        thread_id: thread_id(None, None, &[]),
        ..ParsedMessage::default()
    }
}

/// `skeleton`: sizes of left-out parts come from their markers (see [`parse_skeleton`]).
fn parse_inner(raw: &[u8], skeleton: bool) -> Option<ParsedMessage> {
    let msg = MessageParser::default().parse(raw)?;

    let subject = msg.subject().map(clean_header_text).unwrap_or_default();
    let from = msg.from().and_then(|a| a.iter().find_map(convert_addr));
    let to = address_list(msg.to());
    let cc = address_list(msg.cc());
    let reply_to = address_list(msg.reply_to());
    let date = msg
        .date()
        .filter(|d| d.is_valid())
        .map(|d| d.to_timestamp())
        .filter(|&t| t > 0)
        .unwrap_or(0);
    let message_id = msg.message_id().and_then(clean_id);
    let in_reply_to = id_list(msg.in_reply_to()).into_iter().next();
    let references = id_list(msg.references());

    // HTML body: only real text/html parts count; plain parts that ended up in
    // the HTML list (mixed text + html) are converted so nothing is lost.
    let html_parts: Vec<&MessagePart> =
        msg.html_body.iter().filter_map(|&id| msg.parts.get(id as usize)).collect();
    let has_html = html_parts.iter().any(|p| matches!(p.body, PartType::Html(_)));
    let raw_html = if has_html {
        let mut joined = String::new();
        for part in &html_parts {
            match &part.body {
                PartType::Html(h) => joined.push_str(h),
                PartType::Text(t) => joined.push_str(&text::text_to_html(t)),
                _ => {}
            }
        }
        Some(joined)
    } else {
        None
    };

    let mut text_segments: Vec<String> = Vec::new();
    for &id in &msg.text_body {
        match msg.parts.get(id as usize).map(|p| &p.body) {
            Some(PartType::Text(t)) => text_segments.push(t.to_string()),
            Some(PartType::Html(h)) => text_segments.push(html_to_text(h)),
            _ => {}
        }
    }
    let mut body_text = text_segments.join("\n").replace("\r\n", "\n");
    if body_text.trim().is_empty() {
        if let Some(html) = &raw_html {
            body_text = html_to_text(html);
        }
    }

    let (body_html, has_remote_images) = match &raw_html {
        Some(html) => {
            let (clean, remote) = sanitise_html(html);
            (Some(clean), remote)
        }
        None => (None, false),
    };

    let attachments = msg
        .attachments
        .iter()
        .enumerate()
        .filter_map(|(index, &id)| {
            msg.parts.get(id as usize).map(|part| attachment_info(part, index as u32, skeleton.then_some(raw)))
        })
        .collect();

    let thread_id = thread_id(message_id.as_deref(), in_reply_to.as_deref(), &references);
    Some(ParsedMessage {
        subject,
        from,
        to,
        cc,
        reply_to,
        date,
        message_id,
        in_reply_to,
        references,
        snippet: snippet(&body_text),
        body_text,
        body_html,
        has_remote_images,
        attachments,
        thread_id,
    })
}

fn clean_header_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut space = false;
    for c in s.chars() {
        if c.is_whitespace() || c.is_control() {
            space = true;
        } else {
            if space && !out.is_empty() {
                out.push(' ');
            }
            space = false;
            out.push(c);
        }
    }
    out
}

fn convert_addr(a: &mail_parser::Addr) -> Option<Address> {
    let name = a.name().map(clean_header_text).filter(|n| !n.is_empty());
    let email = a.address().map(|e| e.trim().to_string()).unwrap_or_default();
    if name.is_none() && email.is_empty() {
        return None;
    }
    Some(Address { name, email })
}

fn address_list(a: Option<&mail_parser::Address>) -> Vec<Address> {
    a.map(|a| a.iter().filter_map(convert_addr).collect()).unwrap_or_default()
}

fn clean_id(id: &str) -> Option<String> {
    let t = id.trim().trim_start_matches('<').trim_end_matches('>').trim();
    if t.is_empty() {
        None
    } else {
        Some(t.to_string())
    }
}

fn id_list(v: &mail_parser::HeaderValue) -> Vec<String> {
    if let Some(list) = v.as_text_list() {
        list.iter().filter_map(|s| clean_id(s)).collect()
    } else if let Some(text) = v.as_text() {
        text.split_whitespace().filter_map(clean_id).collect()
    } else {
        Vec::new()
    }
}

/// Thread key: the first References id, else In-Reply-To, else the message's
/// own Message-ID, else a fresh random id.
pub fn thread_id(message_id: Option<&str>, in_reply_to: Option<&str>, references: &[String]) -> String {
    references
        .iter()
        .find_map(|r| clean_id(r))
        .or_else(|| in_reply_to.and_then(clean_id))
        .or_else(|| message_id.and_then(clean_id))
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string())
}

fn part_mime(part: &MessagePart) -> String {
    if let Some(ct) = part.content_type() {
        if let Some(sub) = ct.subtype() {
            let mime = format!("{}/{}", ct.ctype().trim(), sub.trim()).to_ascii_lowercase();
            if is_token_mime(&mime) {
                return mime;
            }
        }
    }
    match part.body {
        PartType::Text(_) => "text/plain".into(),
        PartType::Html(_) => "text/html".into(),
        PartType::Message(_) => "message/rfc822".into(),
        _ => "application/octet-stream".into(),
    }
}

fn is_token_mime(m: &str) -> bool {
    let mut parts = m.splitn(2, '/');
    let ok = |s: Option<&str>| {
        s.is_some_and(|s| {
            !s.is_empty()
                && s.bytes().all(|c| c.is_ascii_alphanumeric() || b"!#$&^_.+-".contains(&c))
        })
    };
    ok(parts.next()) && ok(parts.next())
}

/// Makes a filename safe to save: no path separators, no characters Windows
/// rejects, no control characters, no leading dots, bounded length.
pub(crate) fn sanitise_filename(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let mut out: String = base
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, ':' | '*' | '?' | '"' | '<' | '>' | '|') {
                '_'
            } else {
                c
            }
        })
        .collect();
    out = out.trim().trim_start_matches('.').trim_end_matches(['.', ' ']).to_string();
    if out.chars().count() > 200 {
        out = out.chars().take(200).collect();
    }
    out
}

/// `skeleton`: the raw skeleton the part is from, whose omitted parts carry their size.
fn attachment_info(part: &MessagePart, index: u32, skeleton: Option<&[u8]>) -> AttachmentInfo {
    let mime_type = part_mime(part);
    let named = part.attachment_name().map(sanitise_filename).filter(|n| !n.is_empty());
    let filename = named
        .or_else(|| {
            // A forwarded message without a filename: use its subject.
            part.message()
                .and_then(|m| m.subject())
                .map(|s| sanitise_filename(&clean_header_text(s)))
                .filter(|s| !s.is_empty())
                .map(|s| format!("{s}.eml"))
        })
        .unwrap_or_else(|| format!("attachment-{}{}", index + 1, build::extension_for_mime(&mime_type)));
    let content_id = part.content_id().and_then(clean_id);
    let disposition = part.content_disposition();
    let inline = match disposition {
        Some(d) if d.is_attachment() => false,
        Some(d) if d.is_inline() => true,
        _ => content_id.is_some() || matches!(part.body, PartType::InlineBinary(_)),
    };
    let omitted = skeleton
        .and_then(|raw| marker(part, raw, crate::partial::OMITTED_HEADER))
        .and_then(|v| v.parse::<u32>().ok());
    AttachmentInfo {
        index,
        filename,
        mime_type,
        size: omitted.unwrap_or_else(|| u32::try_from(part.contents().len()).unwrap_or(u32::MAX)),
        content_id,
        inline,
    }
}

/// Largest calendar part [`calendar_part`] reads (a meeting invitation is a few KB).
const MAX_CALENDAR_PART: usize = 1024 * 1024;

/// The iCalendar text of a meeting invitation in a message: a `text/calendar` part (the
/// one carrying a `method` parameter first, as Outlook and Nextcloud send it) or an `.ics`
/// attachment. `None` if there's none (or it's over 1 MB).
pub fn calendar_part(raw: &[u8]) -> Option<String> {
    std::panic::catch_unwind(|| {
        let msg = MessageParser::default().parse(raw)?;
        let mut best: Option<(u8, String)> = None;
        for part in &msg.parts {
            if matches!(part.body, PartType::Multipart(_) | PartType::Message(_)) {
                continue;
            }
            let ct = part.content_type();
            let is_calendar = ct.is_some_and(|c| {
                let full = format!("{}/{}", c.ctype(), c.subtype().unwrap_or("")).to_ascii_lowercase();
                full == "text/calendar" || full == "application/ics"
            });
            let ics_name = part.attachment_name().is_some_and(|n| n.trim().to_ascii_lowercase().ends_with(".ics"));
            if !is_calendar && !ics_name {
                continue;
            }
            let rank = if ct.and_then(|c| c.attribute("method")).is_some() { 2 } else { 1 };
            let bytes = part.contents();
            if bytes.len() > MAX_CALENDAR_PART {
                continue;
            }
            let text = String::from_utf8_lossy(bytes).into_owned();
            if !text.to_ascii_uppercase().contains("BEGIN:VCALENDAR") {
                continue;
            }
            if best.as_ref().is_none_or(|(r, _)| rank > *r) {
                best = Some((rank, text));
            }
        }
        best.map(|(_, t)| t)
    })
    .ok()
    .flatten()
}

/// Returns one attachment's metadata and decoded content. `index` is the
/// position in [`ParsedMessage::attachments`].
pub fn attachment(raw: &[u8], index: u32) -> Result<(AttachmentInfo, Vec<u8>)> {
    let found = std::panic::catch_unwind(|| {
        let msg = MessageParser::default().parse(raw)?;
        let &id = msg.attachments.get(index as usize)?;
        let part = msg.parts.get(id as usize)?;
        Some((attachment_info(part, index, None), part.contents().to_vec()))
    });
    match found {
        Ok(Some(found)) => Ok(found),
        _ => Err(Error::NotFound(format!("attachment {index}"))),
    }
}

/// Replaces `src="cid:..."` (and `background="cid:..."`) in sanitised HTML
/// with `data:` URIs built from the matching image parts of `raw`. References
/// with no matching image part are left alone.
pub fn inline_cid_images(html: &str, raw: &[u8]) -> String {
    if !html.contains("\"cid:") {
        return html.to_string();
    }
    let result = std::panic::catch_unwind(|| inline_cid_images_inner(html, raw));
    result.unwrap_or_else(|_| html.to_string())
}

fn inline_cid_images_inner(html: &str, raw: &[u8]) -> String {
    let Some(msg) = MessageParser::default().parse(raw) else {
        return html.to_string();
    };
    // content id -> part index, for parts that are images.
    let mut by_cid: HashMap<String, usize> = HashMap::new();
    for (i, part) in msg.parts.iter().enumerate() {
        if let Some(cid) = part.content_id().and_then(clean_id) {
            by_cid.entry(cid.clone()).or_insert(i);
            by_cid.entry(cid.to_ascii_lowercase()).or_insert(i);
        }
    }
    if by_cid.is_empty() {
        return html.to_string();
    }
    let image_mime = |part: &MessagePart| -> Option<String> {
        let mime = part_mime(part);
        if mime.starts_with("image/") {
            return Some(mime);
        }
        let guessed = part.attachment_name().map(build::mime_for_filename)?;
        guessed.starts_with("image/").then(|| guessed.to_string())
    };

    let mut cache: HashMap<usize, Option<String>> = HashMap::new();
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(pos) = rest.find("=\"cid:") {
        let attr_ok = rest[..pos].ends_with(" src") || rest[..pos].ends_with(" background");
        let value_start = pos + 2; // after `="`
        let Some(value_len) = rest[value_start..].find('"') else { break };
        let value = &rest[value_start..value_start + value_len];
        let key = percent_decode(&value[4..].replace("&amp;", "&"));
        let part_idx = by_cid
            .get(key.trim())
            .or_else(|| by_cid.get(&key.trim().to_ascii_lowercase()))
            .copied();
        let data_uri = if attr_ok {
            part_idx.and_then(|idx| {
                cache
                    .entry(idx)
                    .or_insert_with(|| {
                        let part = &msg.parts[idx];
                        let mime = image_mime(part)?;
                        let b64 = base64::engine::general_purpose::STANDARD.encode(part.contents());
                        Some(format!("data:{mime};base64,{b64}"))
                    })
                    .clone()
            })
        } else {
            None
        };
        out.push_str(&rest[..value_start]);
        match data_uri {
            Some(uri) => out.push_str(&uri),
            None => out.push_str(value),
        }
        rest = &rest[value_start + value_len..];
    }
    out.push_str(rest);
    out
}

fn percent_decode(s: &str) -> String {
    if !s.contains('%') {
        return s.to_string();
    }
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let (Some(h), Some(l)) = (hex_val(b[i + 1]), hex_val(b[i + 2])) {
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

fn hex_val(c: u8) -> Option<u8> {
    (c as char).to_digit(16).map(|d| d as u8)
}
