//! Finding the user's address books and calendars (RFC 6764 / 5397 / 4791 / 6352):
//! `/.well-known/caldav` (or carddav, or Nextcloud's `/remote.php/dav/`) →
//! `current-user-principal` → `calendar-home-set` / `addressbook-home-set` → a Depth 1
//! PROPFIND of each home for its collections.

use reqwest::Url;

use super::client::*;
use crate::dav_model::CollectionKind;
use crate::imap::{NetError, NetResult};

/// Redirects followed per request.
const MAX_REDIRECTS: usize = 5;

/// Where the user's collections live. Paths are normalised hrefs ([`norm_href`]).
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Homes {
    pub principal: String,
    pub carddav_home: Option<String>,
    pub caldav_home: Option<String>,
}

/// A collection as the server lists it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct RemoteCollection {
    /// Normalised path, ending in "/".
    pub href: String,
    pub kind: CollectionKind,
    pub name: String,
    pub color: Option<String>,
    pub read_only: bool,
    pub supports_events: bool,
    pub supports_tasks: bool,
    pub ctag: Option<String>,
    pub sync_token: Option<String>,
}

/// PROPFIND that follows redirects itself, staying on the account's host. A redirect to
/// plain http on the same host (Nextcloud behind a TLS proxy that doesn't say so) keeps the
/// original scheme and port.
async fn propfind_follow(
    http: &Http,
    start: Url,
    depth: u8,
    body: &str,
) -> NetResult<(Url, Resp, Option<Multistatus>)> {
    let mut url = start;
    for _ in 0..=MAX_REDIRECTS {
        let (resp, ms) = http.propfind(&url, depth, body).await?;
        if matches!(resp.status, 301 | 302 | 303 | 307 | 308) {
            let Some(loc) = resp.location.as_deref() else {
                return Ok((url, resp, ms));
            };
            let mut next = url
                .join(loc)
                .map_err(|_| NetError::Refused(format!("the server redirected to an invalid address ({loc})")))?;
            if next.host_str() == http.origin().host_str() && origin_of(&next) != origin_of(http.origin()) {
                // Same host, other scheme/port: keep ours.
                let _ = next.set_scheme(http.origin().scheme());
                let _ = next.set_port(http.origin().port());
            }
            if origin_of(&next) != origin_of(http.origin()) {
                return Err(NetError::Refused(format!(
                    "{} sends its calendars and contacts to {}; enter that address instead",
                    http.host(),
                    next.host_str().unwrap_or("another server")
                )));
            }
            url = next;
            continue;
        }
        return Ok((url, resp, ms));
    }
    Err(NetError::Refused(format!("{} redirected too many times", http.host())))
}

/// Finds the principal and its home sets. `base` is the normalised server URL.
pub(crate) async fn find_homes(http: &Http, base: &Url) -> NetResult<Homes> {
    let origin = http.origin().clone();
    let mut base_dir = base.clone();
    if !base_dir.path().ends_with('/') {
        let p = format!("{}/", base_dir.path());
        base_dir.set_path(&p);
    }
    let mut candidates: Vec<Url> = Vec::new();
    for c in [
        origin.join("/.well-known/caldav"),
        origin.join("/.well-known/carddav"),
        base_dir.join("remote.php/dav/"),
        Ok(base_dir.clone()),
    ]
    .into_iter()
    .flatten()
    {
        if !candidates.contains(&c) {
            candidates.push(c);
        }
    }

    let mut principal = None;
    for c in candidates {
        let (url, resp, ms) = propfind_follow(http, c.clone(), 0, PROPFIND_PRINCIPAL).await?;
        let found = ms.as_ref().and_then(|ms| {
            ms.responses
                .iter()
                .find_map(|r| r.prop(DAV, "current-user-principal").and_then(|p| p.child_text(DAV, "href")))
        });
        match found {
            Some(p) => {
                let path = url.join(&p).map(|u| u.path().to_string()).unwrap_or(p);
                principal = Some(norm_href(&path));
                break;
            }
            None => log::debug!("dav: no principal at {c} (HTTP {})", resp.status),
        }
    }
    let principal = principal.ok_or_else(|| {
        NetError::Refused(format!(
            "{} doesn't look like a Nextcloud (or CardDAV/CalDAV) server. Check the address.",
            http.host()
        ))
    })?;

    let (_, resp, ms) = propfind_follow(http, http.url(&principal)?, 0, PROPFIND_HOMES).await?;
    let ms = ms.ok_or_else(|| {
        NetError::Refused(format!("{} didn't describe the account (HTTP {})", http.host(), resp.status))
    })?;
    Ok(homes_from(&ms, principal))
}

/// The home sets in the principal's PROPFIND response.
pub(crate) fn homes_from(ms: &Multistatus, principal: String) -> Homes {
    let mut homes = Homes { principal, ..Default::default() };
    for r in &ms.responses {
        if let Some(h) = r.prop(CARDDAV, "addressbook-home-set").and_then(|p| p.child_text(DAV, "href")) {
            homes.carddav_home = Some(dir_href(&h));
        }
        if let Some(h) = r.prop(CALDAV, "calendar-home-set").and_then(|p| p.child_text(DAV, "href")) {
            homes.caldav_home = Some(dir_href(&h));
        }
    }
    homes
}

/// Normalised href ending in "/".
pub(crate) fn dir_href(h: &str) -> String {
    let n = norm_href(h);
    if n.ends_with('/') {
        n
    } else {
        format!("{n}/")
    }
}

/// Lists the collections in both homes.
pub(crate) async fn list_collections(http: &Http, homes: &Homes) -> NetResult<Vec<RemoteCollection>> {
    if homes.carddav_home.is_none() && homes.caldav_home.is_none() {
        return Err(NetError::Refused(format!(
            "{} has no address books or calendars for this account",
            http.host()
        )));
    }
    let mut out = Vec::new();
    for (home, kind) in [
        (&homes.carddav_home, CollectionKind::AddressBook),
        (&homes.caldav_home, CollectionKind::Calendar),
    ] {
        let Some(home) = home else { continue };
        let (_, resp, ms) = propfind_follow(http, http.url(home)?, 1, PROPFIND_COLLECTIONS).await?;
        let ms = ms.ok_or_else(|| {
            NetError::Refused(format!(
                "{} didn't list the collections in {home} (HTTP {})",
                http.host(),
                resp.status
            ))
        })?;
        out.extend(collections_from(&ms, home, kind));
    }
    Ok(out)
}

/// The usable collections in a home's Depth 1 listing: address books in the address-book
/// home; calendars holding events or tasks in the calendar home, leaving out Nextcloud's
/// trashed calendars (still listed, marked `deleted-calendar`), subscriptions (their data
/// isn't served over CalDAV), the scheduling inbox/outbox and the trash bin.
pub(crate) fn collections_from(ms: &Multistatus, home: &str, kind: CollectionKind) -> Vec<RemoteCollection> {
    let mut out = Vec::new();
    for r in &ms.responses {
        let href = dir_href(&r.href);
        if href == home || !href.starts_with(home) {
            continue;
        }
        let Some(rtype) = r.prop(DAV, "resourcetype") else { continue };
        let has = |ns: &str, name: &str| rtype.children.iter().any(|c| c.is(ns, name));
        let deleted = rtype
            .children
            .iter()
            .any(|c| c.name == "deleted-calendar" && NEXTCLOUD.contains(&c.ns.as_str()));
        let (supports_events, supports_tasks) = match kind {
            CollectionKind::AddressBook => {
                if !has(CARDDAV, "addressbook") {
                    continue;
                }
                (false, false)
            }
            CollectionKind::Calendar => {
                if !has(CALDAV, "calendar") || deleted || has(CS, "subscribed") {
                    continue;
                }
                match r.prop(CALDAV, "supported-calendar-component-set") {
                    // Absent: every component type is allowed (RFC 4791 5.2.3).
                    None => (true, true),
                    Some(set) => {
                        let names: Vec<String> =
                            set.children.iter().filter(|c| c.name == "comp").filter_map(comp_name).collect();
                        (names.iter().any(|n| n == "VEVENT"), names.iter().any(|n| n == "VTODO"))
                    }
                }
            }
        };
        if kind == CollectionKind::Calendar && !supports_events && !supports_tasks {
            continue;
        }
        let read_only = match r.prop(DAV, "current-user-privilege-set") {
            None => false,
            Some(set) => !set
                .children_named(DAV, "privilege")
                .flat_map(|p| p.children.iter())
                .any(|p| p.ns == DAV && matches!(p.name.as_str(), "all" | "write" | "write-content")),
        };
        let slug = pct_decode(href.trim_end_matches('/').rsplit('/').next().unwrap_or(""));
        out.push(RemoteCollection {
            name: r.prop_text(DAV, "displayname").unwrap_or(slug),
            color: r.prop_text(APPLE, "calendar-color").and_then(|c| normalize_color(&c)),
            read_only,
            supports_events,
            supports_tasks,
            ctag: r.prop_text(CS, "getctag"),
            sync_token: r.prop_text(DAV, "sync-token"),
            href,
            kind,
        });
    }
    out
}

/// `<comp name="VEVENT"/>` gives "VEVENT".
fn comp_name(c: &Node) -> Option<String> {
    c.attr("name").map(|n| n.trim().to_uppercase()).filter(|n| !n.is_empty())
}

/// "#RRGGBB" from "#RRGGBBAA", "#RGB", "RRGGBB"...
pub(crate) fn normalize_color(c: &str) -> Option<String> {
    let h = c.trim().trim_start_matches('#');
    if h.is_empty() || !h.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let six = match h.len() {
        3 | 4 => h.chars().take(3).flat_map(|ch| [ch, ch]).collect::<String>(),
        6 | 8 => h[..6].to_string(),
        _ => return None,
    };
    Some(format!("#{}", six.to_uppercase()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> String {
        let path = format!("{}/tests/fixtures/dav/{name}", env!("CARGO_MANIFEST_DIR"));
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"))
    }

    #[test]
    fn dav_principal_homes_from_nextcloud() {
        let ms = parse_multistatus(&fixture("ms-principal.xml")).unwrap();
        let homes = homes_from(&ms, "/remote.php/dav/principals/users/probe2/".into());
        assert_eq!(homes.caldav_home.as_deref(), Some("/remote.php/dav/calendars/probe2/"));
        assert_eq!(homes.carddav_home.as_deref(), Some("/remote.php/dav/addressbooks/users/probe2/"));
    }

    /// Nextcloud's calendar home: Personal, the birthday calendar (read-only), a tasks-only
    /// list, a trashed calendar, a calendar shared read-only, the scheduling inbox/outbox and
    /// the trash bin.
    #[test]
    fn dav_calendar_home_collections() {
        let ms = parse_multistatus(&fixture("ms-calendar-home.xml")).unwrap();
        let home = "/remote.php/dav/calendars/probe2/";
        let cols = collections_from(&ms, home, CollectionKind::Calendar);
        let names: Vec<&str> = cols.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, vec!["Personal", "Contact birthdays", "Errands & Jobs", "Team (probe1)"]);

        let personal = &cols[0];
        assert_eq!(personal.href, "/remote.php/dav/calendars/probe2/personal/");
        assert!(!personal.read_only);
        // Nextcloud 34 makes Personal for events only.
        assert!(personal.supports_events && !personal.supports_tasks);
        assert!(personal.color.as_deref().is_some_and(|c| c.len() == 7 && c.starts_with('#')));
        assert!(personal.sync_token.as_deref().is_some_and(|t| t.starts_with("http://sabre.io/ns/sync/")));
        assert!(personal.ctag.is_some());

        let birthdays = &cols[1];
        assert!(birthdays.read_only);
        assert!(birthdays.supports_events && !birthdays.supports_tasks);

        let todo = &cols[2];
        assert!(!todo.supports_events && todo.supports_tasks);
        assert_eq!(todo.color.as_deref(), Some("#E9322D"));

        let shared = &cols[3];
        assert!(shared.read_only, "shared without write access is read-only");
        assert!(shared.supports_events && shared.supports_tasks);
        assert_eq!(shared.color, None);
    }

    #[test]
    fn dav_addressbook_home_collections() {
        let ms = parse_multistatus(&fixture("ms-addressbook-home.xml")).unwrap();
        let home = "/remote.php/dav/addressbooks/users/probe2/";
        let cols = collections_from(&ms, home, CollectionKind::AddressBook);
        let names: Vec<&str> = cols.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, vec!["Contacts", "Accounts", "Recently contacted"]);
        assert!(!cols[0].read_only);
        assert!(cols[1].read_only, "the system address book is read-only");
        assert!(cols.iter().all(|c| !c.supports_events && !c.supports_tasks && c.href.ends_with('/')));
        // Calendars aren't picked up as address books and vice versa.
        assert!(collections_from(&ms, home, CollectionKind::Calendar).is_empty());
    }

    #[test]
    fn dav_sync_collection_responses() {
        let initial = parse_multistatus(&fixture("ms-sync-initial.xml")).unwrap();
        assert_eq!(initial.sync_token.as_deref(), Some("http://sabre.io/ns/sync/4"));
        assert_eq!(initial.responses.len(), 3);
        let r = &initial.responses[1];
        assert_eq!(norm_href(&r.href), "/remote.php/dav/addressbooks/users/probe2/contacts/fix%202.vcf");
        assert_eq!(r.prop_text(DAV, "getetag").as_deref(), Some("\"348ffdba0b88db782394a5bf63968138\""));
        assert_eq!(r.status, None);

        let delta = parse_multistatus(&fixture("ms-sync-delta.xml")).unwrap();
        assert_eq!(delta.sync_token.as_deref(), Some("http://sabre.io/ns/sync/5"));
        assert_eq!(delta.responses.len(), 1);
        assert_eq!(delta.responses[0].status, Some(404));
        assert!(delta.responses[0].props.is_empty());

        let err = fixture("ms-sync-invalid-token.xml");
        assert!(parse_multistatus(&err).is_err());
        assert_eq!(dav_error_condition(&err).as_deref(), Some("valid-sync-token"));
    }

    #[test]
    fn dav_multiget_keeps_line_ends_and_escapes() {
        let ms = parse_multistatus(&fixture("ms-addressbook-multiget.xml")).unwrap();
        assert_eq!(ms.responses.len(), 1, "Nextcloud leaves out hrefs it doesn't have");
        let data = ms.responses[0].prop_data(CARDDAV, "address-data").unwrap();
        assert!(data.starts_with("BEGIN:VCARD\r\nVERSION:3.0\r\n"));
        assert!(data.contains("FN:Ann & Bob <Smith>\r\n"));
        assert!(data.ends_with("END:VCARD\r\n"));
    }

    #[test]
    fn dav_colors() {
        assert_eq!(normalize_color("#0082c9ff").as_deref(), Some("#0082C9"));
        assert_eq!(normalize_color("0082c9").as_deref(), Some("#0082C9"));
        assert_eq!(normalize_color("#abc").as_deref(), Some("#AABBCC"));
        assert_eq!(normalize_color("blue"), None);
        assert_eq!(normalize_color(""), None);
    }
}
