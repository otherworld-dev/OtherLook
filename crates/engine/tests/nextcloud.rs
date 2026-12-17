//! Integration tests against a real Nextcloud 34 (the official `nextcloud:34.0.5-apache`
//! image) over CardDAV and CalDAV.
//!
//! One container, SQLite, admin `admin` / `admin-pass-123`, on host port 8088:
//!
//! ```text
//! docker run -d --name otherlook-nextcloud -p 8088:80 \
//!   -e SQLITE_DATABASE=nextcloud \
//!   -e NEXTCLOUD_ADMIN_USER=admin -e NEXTCLOUD_ADMIN_PASSWORD=admin-pass-123 \
//!   -e NEXTCLOUD_TRUSTED_DOMAINS="localhost:8088 localhost 127.0.0.1:8088 127.0.0.1" \
//!   nextcloud:34.0.5-apache
//!
//! # Wait for "occ status" to say installed: true, then:
//! occ() { docker exec -u www-data otherlook-nextcloud php occ "$@"; }
//! occ app:enable contacts && occ app:enable calendar && occ app:enable tasks
//! # Wrong-password tests would otherwise get the host throttled for the rest of the run.
//! occ config:system:set auth.bruteforce.protection.enabled --value=false --type=boolean
//! occ config:system:set ratelimit.protection.enabled --value=false --type=boolean
//!
//! OTHERLOOK_TEST_NEXTCLOUD=1 cargo test -p otherlook-engine --test nextcloud -- --include-ignored --test-threads=1 --nocapture
//! ```
//!
//! The self-signed sign-in test also needs a TLS proxy (Caddy's internal CA) on port 8448;
//! `ensure_tls_proxy` starts it as `otherlook-nextcloud-tls` (image `caddy:2-alpine`) the
//! first time and leaves it running.
//!
//! Every test makes its own users with `occ user:add` (OC_PASS from the environment) and
//! app passwords with `occ user:auth-tokens:add`, so the container can stay up between runs.
//! A user's first request with its real password is what makes Nextcloud create its
//! default "Personal" calendar and "Contacts" address book; the tests do that first.
//!
//! The container is shared (several suites, and other test runs, at once) and SQLite takes one
//! writer at a time, so Nextcloud answers 500 "database is locked" now and then even in WAL
//! mode (which the image already uses; nothing to change there). `occ` and user setup run
//! one at a time across test processes, under a lock file in the temp directory
//! (`occ_lock`), and the tests' own requests are retried on 5xx (`send_retrying`).

mod common;

use std::process::Command;
use std::time::{Duration, Instant};

use base64::Engine as _;
use common::*;
use futures::StreamExt;
use otherlook_engine::dav::{ical, meetings, ops};
use otherlook_engine::dav_model::*;
use otherlook_engine::*;
use tokio::sync::broadcast;

const BASE: &str = "http://localhost:8088";
const CONTAINER: &str = "otherlook-nextcloud";
/// How long a local change gets to reach the server: a push that meets a 500 ("database is
/// locked", see the header) waits 5 s and then 20 s for the engine's retries.
const PUSHED: u64 = 60;

fn enabled() -> bool {
    if std::env::var("OTHERLOOK_TEST_NEXTCLOUD").as_deref() == Ok("1") {
        true
    } else {
        eprintln!("skipped: set OTHERLOOK_TEST_NEXTCLOUD=1 with the otherlook-nextcloud container running");
        false
    }
}

/// Holds the lock that serialises `occ` and user setup across test processes (one
/// `cargo test` per suite, maybe several at once): a file in the temp directory, locked
/// exclusively until the returned handle is dropped.
///
/// The container's SQLite is already in WAL mode (Nextcloud's default `sqlite.journal_mode`),
/// with a 60 s busy timeout. That doesn't stop "database is locked": a transaction that read
/// first and then writes, after another connection has written, fails at once (SQLite's
/// BUSY_SNAPSHOT never waits). Each `occ` boots all of Nextcloud and writes too, and a new
/// user's first sign-in writes a great deal (calendar, address book, preferences), so doing
/// one at a time across processes takes away most of the clashes; [`occ_unlocked`] and
/// [`send_retrying`] retry the rest.
fn occ_lock() -> std::fs::File {
    let path = std::env::temp_dir().join("otherlook-nextcloud-occ.lock");
    let file = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(&path).expect("occ lock file");
    file.lock().expect("occ lock");
    file
}

/// Runs `occ` in the container, one at a time across test processes ([`occ_lock`]).
fn occ(args: &[&str], env: &[(&str, &str)]) -> String {
    let _lock = occ_lock();
    occ_unlocked(args, env)
}

/// Runs `occ` in the container, again while it fails with "database is locked" (the container
/// is shared with other clients), for up to two minutes. The caller holds [`occ_lock`].
fn occ_unlocked(args: &[&str], env: &[(&str, &str)]) -> String {
    let deadline = Instant::now() + Duration::from_secs(120);
    for attempt in 1u64.. {
        let mut cmd = Command::new("docker");
        cmd.args(["exec", "-u", "www-data"]);
        for (k, v) in env {
            cmd.args(["-e", &format!("{k}={v}")]);
        }
        cmd.args([CONTAINER, "php", "occ"]).args(args);
        let out = cmd.output().expect("docker");
        let text = String::from_utf8_lossy(&out.stdout).to_string();
        let err = String::from_utf8_lossy(&out.stderr).to_string();
        if out.status.success() {
            return text;
        }
        // A user:add that failed late may have made the user before it did.
        if attempt > 1 && args.first() == Some(&"user:add") && format!("{text}{err}").contains("already exists") {
            return String::new();
        }
        let locked = text.contains("database is locked") || err.contains("database is locked");
        if !locked || Instant::now() > deadline {
            panic!("occ {args:?} failed (attempt {attempt}): {text}{err}");
        }
        std::thread::sleep(Duration::from_millis((250 * attempt).min(3000)));
    }
    unreachable!()
}

/// Sends a request, again while Nextcloud answers 5xx or doesn't answer in time, for up to
/// two minutes: on SQLite it answers 500 "database is locked" when another client writes at
/// the same moment. Returns the response and whether an earlier attempt failed (so a
/// request that isn't idempotent may already have been carried out).
async fn send_retrying(build: impl Fn() -> reqwest::RequestBuilder) -> (reqwest::Response, bool) {
    let deadline = Instant::now() + Duration::from_secs(120);
    let mut last = String::new();
    for attempt in 0u64.. {
        match build().send().await {
            Ok(r) if r.status().as_u16() < 500 => return (r, attempt > 0),
            Ok(r) => last = r.status().to_string(),
            Err(e) => last = e.to_string(),
        }
        if Instant::now() > deadline {
            break;
        }
        tokio::time::sleep(Duration::from_millis(200 * (attempt + 1).min(10))).await;
    }
    panic!("request kept failing: {last}");
}

/// The app password in what `occ user:auth-tokens:add` printed (its last line).
fn app_password(out: &str) -> String {
    let p = out.lines().map(str::trim).rfind(|l| !l.is_empty()).unwrap_or_default().to_string();
    assert!(p.len() >= 40, "app password from occ: {out}");
    p
}

/// A fresh Nextcloud user with an app password, and a raw DAV client acting as "the phone".
struct NcUser {
    name: String,
    app_password: String,
    http: reqwest::Client,
}

impl NcUser {
    async fn new(tag: &str) -> NcUser {
        Self::named(&format!("ol-{tag}-{}", &uuid::Uuid::new_v4().simple().to_string()[..8])).await
    }

    /// A user that outlives the run (for the slow 5,000-contact upload): made the first
    /// time, reused (with a new app password) after that.
    async fn reused(name: &str) -> NcUser {
        let exists = Command::new("docker")
            .args(["exec", "-u", "www-data", CONTAINER, "php", "occ", "user:info", name])
            .output()
            .is_ok_and(|o| o.status.success());
        if !exists {
            return Self::named(name).await;
        }
        let app_password = app_password(&occ(&["user:auth-tokens:add", "-n", name], &[]));
        let http = reqwest::Client::builder().timeout(Duration::from_secs(60)).build().unwrap();
        NcUser { name: name.to_string(), app_password, http }
    }

    /// Hrefs in a collection (Depth 1 listing).
    async fn members(&self, path: &str) -> Vec<String> {
        let (r, _) = send_retrying(|| {
            self.req("PROPFIND", path)
                .header("Depth", "1")
                .body(r#"<d:propfind xmlns:d="DAV:"><d:prop><d:getetag/></d:prop></d:propfind>"#)
        })
        .await;
        let body = r.text().await.unwrap();
        body.split("<d:href>").skip(1).filter_map(|s| s.split("</d:href>").next()).map(str::to_string).collect()
    }

    /// Makes the user, signs in once with the real password (which is what makes Nextcloud
    /// create the Personal calendar and the Contacts address book) and adds an app password,
    /// all under [`occ_lock`] so test processes set up users one at a time.
    async fn named(name: &str) -> NcUser {
        let name = name.to_string();
        let password = format!("Pw-{}", uuid::Uuid::new_v4().simple());
        let http = reqwest::Client::builder().timeout(Duration::from_secs(60)).build().unwrap();
        let lock = tokio::task::spawn_blocking(occ_lock).await.unwrap();
        occ_unlocked(&["user:add", "--password-from-env", &name], &[("OC_PASS", &password)]);
        let (r, _) = send_retrying(|| {
            http.request(reqwest::Method::from_bytes(b"PROPFIND").unwrap(), format!("{BASE}/remote.php/dav/"))
                .basic_auth(&name, Some(&password))
                .header("Depth", "0")
        })
        .await;
        assert_eq!(r.status().as_u16(), 207, "first sign-in");
        let app_password = app_password(&occ_unlocked(&["user:auth-tokens:add", "-n", &name], &[]));
        drop(lock);
        NcUser { name, app_password, http }
    }

    fn input(&self) -> DavAccountInput {
        DavAccountInput {
            name: "Nextcloud".into(),
            server_url: BASE.into(),
            username: self.name.clone(),
            accept_invalid_certs: false,
        }
    }

    fn contacts(&self) -> String {
        format!("/remote.php/dav/addressbooks/users/{}/contacts/", self.name)
    }

    fn calendar(&self, slug: &str) -> String {
        format!("/remote.php/dav/calendars/{}/{slug}/", self.name)
    }

    fn req(&self, method: &str, path: &str) -> reqwest::RequestBuilder {
        self.http
            .request(reqwest::Method::from_bytes(method.as_bytes()).unwrap(), format!("{BASE}{path}"))
            .basic_auth(&self.name, Some(&self.app_password))
    }

    /// PUT (unconditional); returns the status.
    async fn put(&self, path: &str, body: &str) -> u16 {
        let ctype = if path.ends_with(".vcf") { "text/vcard; charset=utf-8" } else { "text/calendar; charset=utf-8" };
        let (r, _) = send_retrying(|| self.req("PUT", path).header("Content-Type", ctype).body(body.to_string())).await;
        r.status().as_u16()
    }

    async fn get(&self, path: &str) -> (u16, String) {
        let (r, _) = send_retrying(|| self.req("GET", path)).await;
        let status = r.status().as_u16();
        (status, r.text().await.unwrap())
    }

    async fn delete(&self, path: &str) -> u16 {
        match send_retrying(|| self.req("DELETE", path)).await {
            // An earlier attempt went through after all.
            (r, true) if r.status().as_u16() == 404 => 204,
            (r, _) => r.status().as_u16(),
        }
    }

    async fn mkcalendar(&self, slug: &str, name: &str, comps: &[&str]) {
        let comps: String = comps.iter().map(|c| format!(r#"<c:comp name="{c}"/>"#)).collect();
        let body = format!(
            r#"<c:mkcalendar xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav"><d:set><d:prop>
<d:displayname>{name}</d:displayname><c:supported-calendar-component-set>{comps}</c:supported-calendar-component-set>
</d:prop></d:set></c:mkcalendar>"#
        );
        let (r, retried) = send_retrying(|| self.req("MKCALENDAR", &self.calendar(slug)).body(body.clone())).await;
        let s = r.status().as_u16();
        assert!(s == 201 || (retried && s == 405), "MKCALENDAR {slug}: {s}");
    }

    /// Shares one of this user's calendars with another user, read-only.
    async fn share_read_only(&self, slug: &str, with: &str) {
        let body = format!(
            r#"<o:share xmlns:d="DAV:" xmlns:o="http://owncloud.org/ns"><o:set><d:href>principal:principals/users/{with}</d:href></o:set></o:share>"#
        );
        let (r, _) = send_retrying(|| {
            self.req("POST", &self.calendar(slug)).header("Content-Type", "application/xml").body(body.clone())
        })
        .await;
        assert!(r.status().is_success(), "share {slug}: {}", r.status());
    }

    /// The (href, text) of the first object in a collection whose text contains `needle`.
    async fn find(&self, collection: &str, needle: &str) -> Option<(String, String)> {
        for href in self.members(collection).await.into_iter().filter(|h| h.ends_with(".ics") || h.ends_with(".vcf")) {
            let (status, body) = self.get(&href).await;
            if status == 200 && body.contains(needle) {
                return Some((href, body));
            }
        }
        None
    }

    async fn mkaddressbook(&self, slug: &str, name: &str) {
        let body = format!(
            r#"<d:mkcol xmlns:d="DAV:" xmlns:card="urn:ietf:params:xml:ns:carddav"><d:set><d:prop>
<d:resourcetype><d:collection/><card:addressbook/></d:resourcetype><d:displayname>{name}</d:displayname>
</d:prop></d:set></d:mkcol>"#
        );
        let path = format!("/remote.php/dav/addressbooks/users/{}/{slug}/", self.name);
        let (r, retried) =
            send_retrying(|| self.req("MKCOL", &path).header("Content-Type", "application/xml").body(body.clone())).await;
        let s = r.status().as_u16();
        assert!(s == 201 || (retried && s == 405), "MKCOL {slug}: {s}");
    }

    fn set_email(&self) -> String {
        let email = format!("{}@otherlook.test", self.name);
        occ(&["user:setting", &self.name, "settings", "email", &email], &[]);
        email
    }

    /// PUTs many objects, a few at a time.
    async fn put_many(&self, items: Vec<(String, String)>) {
        futures::stream::iter(items)
            .map(|(path, body)| async move {
                let s = self.put(&path, &body).await;
                assert!(s == 201 || s == 204, "PUT {path}: {s}");
            })
            .buffer_unordered(4)
            .collect::<Vec<_>>()
            .await;
    }
}

fn vcard(uid: &str, name: &str, email: &str) -> String {
    let (given, family) = name.split_once(' ').unwrap_or((name, ""));
    format!(
        "BEGIN:VCARD\r\nVERSION:3.0\r\nPRODID:-//Test//EN\r\nUID:{uid}\r\nFN:{name}\r\nN:{family};{given};;;\r\n\
EMAIL;TYPE=WORK:{email}\r\nTEL;TYPE=CELL:+44 7700 900{:03}\r\nX-CUSTOM:keep me\r\nEND:VCARD\r\n",
        uid.len()
    )
}

fn vevent(uid: &str, summary: &str, start: &str, end: &str, rrule: Option<&str>) -> String {
    let rrule = rrule.map(|r| format!("RRULE:{r}\r\n")).unwrap_or_default();
    format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Test//EN\r\nBEGIN:VEVENT\r\nUID:{uid}\r\n\
DTSTAMP:20261101T000000Z\r\nDTSTART:{start}\r\nDTEND:{end}\r\n{rrule}SUMMARY:{summary}\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
    )
}

fn vtodo(uid: &str, summary: &str, due: &str) -> String {
    format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Test//EN\r\nBEGIN:VTODO\r\nUID:{uid}\r\n\
DTSTAMP:20261101T000000Z\r\nDUE:{due}\r\nSUMMARY:{summary}\r\nSTATUS:NEEDS-ACTION\r\nEND:VTODO\r\nEND:VCALENDAR\r\n"
    )
}

/// Seconds since the epoch of "YYYYMMDDTHHMMSSZ".
fn ts(s: &str) -> i64 {
    let n = |r: std::ops::Range<usize>| s[r].parse::<i64>().unwrap();
    let (y, mo, d) = (n(0..4), n(4..6), n(6..8));
    let y2 = if mo <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let doy = (153 * ((mo + 9) % 12) + 2) / 5 + d - 1;
    let days = era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468;
    days * 86_400 + n(9..11) * 3600 + n(11..13) * 60 + n(13..15)
}

fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64
}

/// "YYYYMMDDTHHMMSSZ" for a Unix time.
fn ical_time(t: i64) -> String {
    let days = t.div_euclid(86_400);
    let secs = t.rem_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    format!("{y:04}{m:02}{d:02}T{:02}{:02}{:02}Z", secs / 3600, secs % 3600 / 60, secs % 60)
}

/// An engine on a fresh database, started, with the user's account added and first-synced.
struct Dav {
    fx: Fixture,
    events: broadcast::Receiver<DavEvent>,
    account: DavAccount,
}

impl Dav {
    async fn new(user: &NcUser) -> Dav {
        let fx = fixture();
        let mut events = fx.engine.subscribe_dav();
        let account = fx.engine.add_dav_account(user.input(), user.app_password.clone()).await.unwrap();
        fx.engine.start();
        wait_idle(&mut events, account.id, 300).await;
        Dav { fx, events, account }
    }

    fn with<T>(&self, f: impl FnOnce(&Store) -> T) -> T {
        self.fx.with(f)
    }

    fn collection(&self, name: &str) -> Collection {
        self.with(|s| ops::list_collections(s).unwrap())
            .into_iter()
            .find(|c| c.name == name)
            .unwrap_or_else(|| panic!("no collection {name}"))
    }

    async fn sync(&mut self) {
        self.fx.engine.sync_dav_now(Some(self.account.id));
        wait_idle(&mut self.events, self.account.id, 300).await;
    }
}

/// Waits for an event matching `pred`, reporting sync problems on the way.
async fn wait_dav(rx: &mut broadcast::Receiver<DavEvent>, secs: u64, mut pred: impl FnMut(&DavEvent) -> bool) -> DavEvent {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(secs);
    loop {
        match tokio::time::timeout_at(deadline, rx.recv()).await {
            Ok(Ok(e)) => {
                if let DavEvent::SyncStatus { status: SyncState::Error { message } | SyncState::Offline { message }, .. } = &e {
                    eprintln!("sync problem: {message}");
                }
                if pred(&e) {
                    return e;
                }
            }
            Ok(Err(broadcast::error::RecvError::Lagged(_))) => {}
            Ok(Err(e)) => panic!("event channel: {e}"),
            Err(_) => panic!("timed out waiting for a DAV event"),
        }
    }
}

async fn wait_idle(rx: &mut broadcast::Receiver<DavEvent>, account: i64, secs: u64) {
    wait_dav(rx, secs, |e| {
        if let DavEvent::SyncStatus { dav_account_id, status: SyncState::Error { message } } = e {
            if *dav_account_id == account {
                panic!("sync failed: {message}");
            }
        }
        matches!(e, DavEvent::SyncStatus { dav_account_id, status: SyncState::Idle { .. } } if *dav_account_id == account)
    })
    .await;
}

fn new_contact(collection_id: i64, given: &str, family: &str, email: &str) -> Contact {
    Contact {
        collection_id,
        display_name: format!("{given} {family}"),
        given_name: given.into(),
        family_name: family.into(),
        emails: vec![LabeledValue { label: "work".into(), value: email.into() }],
        ..Default::default()
    }
}

// ------------------------------------------------------------------- tests

/// Discovery from the server address alone finds the address books and calendars; a wrong
/// password is refused with nothing saved; removing the account removes it all.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore]
async fn nextcloud_discovery_and_accounts() {
    if !enabled() {
        return;
    }
    let user = NcUser::new("disc").await;
    let fx = fixture();

    let err = fx.engine.test_dav_account(&user.input(), "wrong-password").await.unwrap_err();
    assert!(matches!(&err, Error::Dav(m) if m.contains("refused")), "{err:?}");
    assert!(fx.engine.add_dav_account(user.input(), "wrong-password".into()).await.is_err());
    assert!(fx.with(|s| ops::list_dav_accounts(s).unwrap()).is_empty());
    assert!(fx.secrets.get_dav(1).is_err());
    let err = fx.engine.test_dav_account(&DavAccountInput { server_url: "http://localhost:1".into(), ..user.input() }, "x").await;
    assert!(matches!(&err, Err(Error::Dav(m)) if m.contains("can't reach")), "{err:?}");

    fx.engine.test_dav_account(&user.input(), &user.app_password).await.unwrap();
    // The address as typed, without scheme or with a trailing slash, works too.
    let typed = DavAccountInput { server_url: "http://localhost:8088/".into(), ..user.input() };
    let account = fx.engine.add_dav_account(typed, user.app_password.clone()).await.unwrap();
    assert_eq!(account.server_url, BASE);
    assert_eq!(account.caldav_home.as_deref(), Some(&*format!("/remote.php/dav/calendars/{}/", user.name)));
    assert_eq!(account.carddav_home.as_deref(), Some(&*format!("/remote.php/dav/addressbooks/users/{}/", user.name)));
    assert_eq!(fx.secrets.get_dav(account.id).unwrap(), user.app_password);

    let cols = fx.with(|s| ops::list_collections(s).unwrap());
    let find = |n: &str| cols.iter().find(|c| c.name == n).unwrap_or_else(|| panic!("no {n} in {cols:?}"));
    let contacts = find("Contacts");
    assert_eq!(contacts.kind, CollectionKind::AddressBook);
    assert!(!contacts.read_only && contacts.visible);
    assert_eq!(contacts.url, format!("{BASE}{}", user.contacts()));
    let personal = find("Personal");
    assert_eq!(personal.kind, CollectionKind::Calendar);
    assert!(personal.supports_events && !personal.read_only);
    assert!(personal.color.as_deref().is_some_and(|c| c.starts_with('#') && c.len() == 7));
    assert!(find("Accounts").read_only, "the system address book is read-only");
    assert!(find("Contact birthdays").read_only);
    assert!(!cols.iter().any(|c| c.url.contains("/inbox/") || c.url.contains("/outbox/") || c.url.contains("trashbin")));

    fx.engine.remove_dav_account(account.id).await.unwrap();
    assert!(fx.with(|s| ops::list_collections(s).unwrap()).is_empty());
    assert!(fx.secrets.get_dav(account.id).is_err());
}

/// First sync of 200 contacts, events (one weekly) and tasks; then the queries over them.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore]
async fn nextcloud_initial_sync_contacts_events_tasks() {
    if !enabled() {
        return;
    }
    let user = NcUser::new("init").await;
    user.mkcalendar("tasks", "Tasks", &["VTODO"]).await;
    let mut items = Vec::new();
    for i in 0..200 {
        let uid = format!("c-{i:03}");
        items.push((format!("{}{uid}.vcf", user.contacts()), vcard(&uid, &format!("Person{i:03} Tester"), &format!("person{i:03}@example.com"))));
    }
    let monday = ts("20261102T090000Z");
    items.push((format!("{}e1.ics", user.calendar("personal")), vevent("e1", "Standup", "20261102T090000Z", "20261102T091500Z", Some("FREQ=WEEKLY;COUNT=10"))));
    items.push((format!("{}e2.ics", user.calendar("personal")), vevent("e2", "Dentist", "20261104T140000Z", "20261104T150000Z", None)));
    items.push((format!("{}t1.ics", user.calendar("tasks")), vtodo("t1", "Pay invoice", "20261105T170000Z")));
    items.push((format!("{}t2.ics", user.calendar("tasks")), vtodo("t2", "Book flights", "20261120T170000Z")));
    user.put_many(items).await;

    let started = Instant::now();
    let dav = Dav::new(&user).await;
    eprintln!("first sync of 200 contacts, 2 events, 2 tasks: {:?}", started.elapsed());

    let contacts = dav.collection("Contacts");
    let list = dav.with(|s| ops::list_contacts(s, Some(contacts.id), None).unwrap());
    let ours: Vec<_> = list.iter().filter(|c| c.display_name.starts_with("Person")).collect();
    assert_eq!(ours.len(), 200);
    assert!(ours.windows(2).all(|w| w[0].sort_key <= w[1].sort_key), "A to Z");
    let hit = dav.with(|s| ops::list_contacts(s, None, Some("person042")).unwrap());
    assert_eq!(hit.len(), 1, "{hit:?}");
    assert_eq!(hit[0].email.as_deref(), Some("person042@example.com"));
    assert!(hit[0].phone.is_some());
    let by_mail = dav.with(|s| ops::contacts_for_email(s, "PERSON042@example.com").unwrap());
    assert_eq!(by_mail.len(), 1);
    let auto = dav.with(|s| ops::contact_emails_matching(s, "person04", 5).unwrap());
    assert_eq!(auto.len(), 5);
    assert!(auto.iter().all(|a| a.email.starts_with("person04")), "{auto:?}");
    assert_eq!(dav.collection("Contacts").count as usize, list.len());

    let occ = dav.with(|s| ops::list_events(s, monday - 86_400, monday + 21 * 86_400).unwrap());
    let standups: Vec<_> = occ.iter().filter(|o| o.title == "Standup").collect();
    assert_eq!(standups.len(), 3, "{occ:?}");
    assert!(standups.iter().all(|o| o.is_recurring && o.recurrence_id.is_some()));
    assert_eq!(standups[1].start, monday + 7 * 86_400);
    let dentist = occ.iter().find(|o| o.title == "Dentist").unwrap();
    assert_eq!((dentist.start, dentist.end), (ts("20261104T140000Z"), ts("20261104T150000Z")));
    assert!(!dentist.is_recurring);
    let ev = dav.with(|s| ops::get_event(s, dentist.event_id, None).unwrap());
    assert_eq!(ev.uid, "e2");

    let tasks = dav.with(|s| ops::list_tasks(s, &TaskQuery { collection_id: None, include_completed: false, due_before: None, search: None }).unwrap());
    let titles: Vec<&str> = tasks.iter().map(|t| t.title.as_str()).collect();
    assert_eq!(titles, vec!["Pay invoice", "Book flights"], "by due date");
    let soon = dav.with(|s| ops::list_tasks(s, &TaskQuery { collection_id: None, include_completed: false, due_before: Some(ts("20261110T000000Z")), search: None }).unwrap());
    assert_eq!(soon.len(), 1);
    let found = dav.with(|s| ops::list_tasks(s, &TaskQuery { collection_id: None, include_completed: false, due_before: None, search: Some("flight".into()) }).unwrap());
    assert_eq!(found.len(), 1);
}

/// A contact, an event and a task made, edited and deleted locally reach the server, checked
/// with plain GETs.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore]
async fn nextcloud_local_changes_are_pushed() {
    if !enabled() {
        return;
    }
    let user = NcUser::new("push").await;
    user.mkcalendar("tasks", "Tasks", &["VTODO"]).await;
    let dav = Dav::new(&user).await;
    let contacts = dav.collection("Contacts");

    // Contact.
    let id = dav.with(|s| ops::save_contact(s, &new_contact(contacts.id, "Ada", "Lovelace", "ada@example.com")).unwrap());
    let uid = dav.with(|s| ops::get_contact(s, id).unwrap()).uid;
    let path = format!("{}{uid}.vcf", user.contacts());
    wait_server(PUSHED, "contact created on the server", || async {
        let (s, body) = user.get(&path).await;
        s == 200 && body.contains("FN:Ada Lovelace") && body.contains("ada@example.com")
    })
    .await;
    let mut c = dav.with(|s| ops::get_contact(s, id).unwrap());
    c.display_name = "Ada King".into();
    c.organization = "Analytical Engines".into();
    assert_eq!(dav.with(|s| ops::save_contact(s, &c).unwrap()), id);
    wait_server(PUSHED, "contact edit on the server", || async {
        let (_, body) = user.get(&path).await;
        body.contains("FN:Ada King") && body.contains("Analytical Engines")
    })
    .await;
    dav.with(|s| ops::delete_contact(s, id).unwrap());
    wait_server(PUSHED, "contact deleted on the server", || async { user.get(&path).await.0 == 404 }).await;
    assert!(dav.with(|s| ops::get_contact(s, id)).is_err());

    // Task.
    let tasks = dav.collection("Tasks");
    let task = Task {
        id: None,
        collection_id: tasks.id,
        uid: String::new(),
        title: "Water the plants".into(),
        description: String::new(),
        start: None,
        due: Some(ts("20261110T170000Z")),
        all_day: false,
        completed: false,
        completed_at: None,
        priority: 1,
        percent: 0,
        parent_uid: None,
        tags: vec![],
        linked_message_id: None,
        is_recurring: false,
    };
    let tid = dav.with(|s| ops::save_task(s, &task).unwrap());
    let tuid = dav.with(|s| ops::get_task(s, tid).unwrap()).uid;
    let tpath = format!("{}{tuid}.ics", user.calendar("tasks"));
    wait_server(PUSHED, "task on the server", || async { user.get(&tpath).await.1.contains("SUMMARY:Water the plants") }).await;
    dav.with(|s| ops::set_task_completed(s, tid, true).unwrap());
    wait_server(PUSHED, "task completed on the server", || async { user.get(&tpath).await.1.contains("STATUS:COMPLETED") }).await;
    dav.with(|s| ops::delete_task(s, tid).unwrap());
    wait_server(PUSHED, "task deleted on the server", || async { user.get(&tpath).await.0 == 404 }).await;

    // Event.
    let personal = dav.collection("Personal");
    let start = ts("20261112T100000Z");
    let event = Event {
        id: None,
        collection_id: personal.id,
        uid: String::new(),
        recurrence_id: None,
        title: "Lunch".into(),
        location: "Canteen".into(),
        description: String::new(),
        start,
        end: start + 3600,
        all_day: false,
        timezone: Some("Europe/London".into()),
        repeat: None,
        reminders: vec![15],
        extra_reminders: None,
        show_as: "busy".into(),
        attendees: vec![],
        organizer: None,
    };
    let eid = dav.with(|s| ops::save_event(s, &event, EditScope::Series).unwrap());
    let euid = dav.with(|s| ops::get_event(s, eid, None).unwrap()).uid;
    let epath = format!("{}{euid}.ics", user.calendar("personal"));
    wait_server(PUSHED, "event on the server", || async { user.get(&epath).await.1.contains("SUMMARY:Lunch") }).await;
    let listed = dav.with(|s| ops::list_events(s, start - 3600, start + 7200).unwrap());
    assert!(listed.iter().any(|o| o.event_id == eid && o.start == start));
    let mut e = dav.with(|s| ops::get_event(s, eid, None).unwrap());
    e.title = "Long lunch".into();
    e.end = start + 7200;
    dav.with(|s| ops::save_event(s, &e, EditScope::Series).unwrap());
    wait_server(PUSHED, "event edit on the server", || async { user.get(&epath).await.1.contains("SUMMARY:Long lunch") }).await;
    dav.with(|s| ops::delete_event(s, eid, None, EditScope::Series).unwrap());
    wait_server(PUSHED, "event deleted on the server", || async { user.get(&epath).await.0 == 404 }).await;
}

/// Changes made on the server (by "the phone") are pulled: new, changed and deleted.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore]
async fn nextcloud_server_changes_are_pulled() {
    if !enabled() {
        return;
    }
    let user = NcUser::new("pull").await;
    for (uid, name) in [("keep", "Keep Me"), ("change", "Change Me"), ("drop", "Drop Me")] {
        assert_eq!(user.put(&format!("{}{uid}.vcf", user.contacts()), &vcard(uid, name, &format!("{uid}@example.com"))).await, 201);
    }
    let mut dav = Dav::new(&user).await;
    let names = |dav: &Dav| -> Vec<String> {
        let mut v: Vec<String> = dav.with(|s| ops::list_contacts(s, None, Some("me")).unwrap()).into_iter().map(|c| c.display_name).collect();
        v.sort();
        v
    };
    assert_eq!(names(&dav), vec!["Change Me", "Drop Me", "Keep Me"]);

    user.put(&format!("{}change.vcf", user.contacts()), &vcard("change", "Changed Me", "change@example.com")).await;
    assert_eq!(user.delete(&format!("{}drop.vcf", user.contacts())).await, 204);
    user.put(&format!("{}new.vcf", user.contacts()), &vcard("new", "New Me", "new@example.com")).await;
    dav.sync().await;
    assert_eq!(names(&dav), vec!["Changed Me", "Keep Me", "New Me"]);

    // A collection made and then deleted on the server comes and goes.
    user.mkcalendar("extra", "Extra", &["VEVENT"]).await;
    dav.sync().await;
    let extra = dav.collection("Extra");
    assert!(extra.supports_events && !extra.supports_tasks);
    assert_eq!(user.delete(&user.calendar("extra")).await, 204);
    // Missing from one listing isn't enough to drop local data; from two in a row it is.
    dav.sync().await;
    assert!(dav.with(|s| ops::list_collections(s).unwrap()).iter().any(|c| c.name == "Extra"), "kept after one listing");
    dav.sync().await;
    assert!(!dav.with(|s| ops::list_collections(s).unwrap()).iter().any(|c| c.name == "Extra"), "trashed calendars aren't listed");
}

/// Edited here and on the server at once: the server's copy wins, the user is told, nothing
/// is duplicated. Same for a local delete of something changed on the server.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore]
async fn nextcloud_conflict_server_wins() {
    if !enabled() {
        return;
    }
    let user = NcUser::new("conflict").await;
    let path = format!("{}both.vcf", user.contacts());
    let path2 = format!("{}gone.vcf", user.contacts());
    user.put(&path, &vcard("both", "Original Name", "both@example.com")).await;
    user.put(&path2, &vcard("gone", "Delete Me", "gone@example.com")).await;
    let mut dav = Dav::new(&user).await;
    let id = dav.with(|s| ops::list_contacts(s, None, Some("original")).unwrap())[0].id;
    let id2 = dav.with(|s| ops::list_contacts(s, None, Some("delete")).unwrap())[0].id;

    // Stop syncing so the server edit lands between our edit and its push.
    dav.fx.engine.shutdown();
    let mut c = dav.with(|s| ops::get_contact(s, id).unwrap());
    c.display_name = "Local Edit".into();
    dav.with(|s| ops::save_contact(s, &c).unwrap());
    dav.with(|s| ops::delete_contact(s, id2).unwrap());
    user.put(&path, &vcard("both", "Phone Edit", "both@example.com")).await;
    user.put(&path2, &vcard("gone", "Delete Me Not", "gone@example.com")).await;

    dav.fx.engine.start();
    let mut messages = Vec::new();
    while messages.len() < 2 {
        if let DavEvent::ChangeFailed { message, .. } = wait_dav(&mut dav.events, 30, |e| matches!(e, DavEvent::ChangeFailed { .. })).await {
            messages.push(message);
        }
    }
    messages.sort();
    assert_eq!(
        messages,
        vec![
            "\"Delete Me\" was changed on the server, so it wasn't deleted. The latest version is shown.".to_string(),
            "\"Local Edit\" was changed on the server, so your edit wasn't saved. The latest version is shown.".to_string(),
        ]
    );
    wait_idle(&mut dav.events, dav.account.id, 60).await;
    assert_eq!(dav.with(|s| ops::get_contact(s, id).unwrap()).display_name, "Phone Edit");
    assert_eq!(dav.with(|s| ops::get_contact(s, id2).unwrap()).display_name, "Delete Me Not");
    assert!(user.get(&path).await.1.contains("FN:Phone Edit"));
    assert!(user.get(&path2).await.1.contains("FN:Delete Me Not"));
    dav.sync().await;
    let all = dav.with(|s| ops::list_contacts(s, None, Some("me")).unwrap());
    assert_eq!(all.len(), 1, "no duplicates: {all:?}");
    assert_eq!(dav.with(|s| ops::list_contacts(s, None, Some("phone")).unwrap()).len(), 1);
}

fn set_sync_token(db: &std::path::Path, collection_id: i64, token: &str) {
    let conn = rusqlite::Connection::open(db).unwrap();
    conn.busy_timeout(Duration::from_secs(5)).unwrap();
    conn.execute("UPDATE collections SET sync_token = ?2 WHERE id = ?1", rusqlite::params![collection_id, token]).unwrap();
}

fn sync_token(db: &std::path::Path, collection_id: i64) -> Option<String> {
    let conn = rusqlite::Connection::open(db).unwrap();
    conn.query_row("SELECT sync_token FROM collections WHERE id = ?1", [collection_id], |r| r.get(0)).unwrap()
}

/// A token the server refuses (403 valid-sync-token), or one ahead of the server's own,
/// falls back to a full listing that still picks up every change.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore]
async fn nextcloud_sync_token_invalidation_falls_back() {
    if !enabled() {
        return;
    }
    let user = NcUser::new("token").await;
    user.put(&format!("{}a.vcf", user.contacts()), &vcard("a", "Alpha One", "a@example.com")).await;
    user.put(&format!("{}b.vcf", user.contacts()), &vcard("b", "Beta Two", "b@example.com")).await;
    let mut dav = Dav::new(&user).await;
    let coll = dav.collection("Contacts").id;
    let good = sync_token(&dav.fx.db, coll).expect("a token after the first sync");
    assert!(good.starts_with("http://sabre.io/ns/sync/"), "{good}");

    // Refused token.
    user.delete(&format!("{}a.vcf", user.contacts())).await;
    user.put(&format!("{}c.vcf", user.contacts()), &vcard("c", "Gamma Three", "c@example.com")).await;
    // Sabre checks the prefix (a number it can't read it takes as 0, i.e. "everything").
    set_sync_token(&dav.fx.db, coll, "http://example.com/ns/sync/5");
    let mark = log_mark();
    dav.sync().await;
    assert!(!log_since(mark, "valid-sync-token").is_empty(), "the refusal was seen");
    let names: Vec<String> = dav.with(|s| ops::list_contacts(s, Some(coll), None).unwrap()).into_iter().map(|c| c.display_name).collect();
    assert!(names.contains(&"Gamma Three".to_string()) && !names.contains(&"Alpha One".to_string()), "{names:?}");
    let fresh = sync_token(&dav.fx.db, coll).unwrap();
    assert!(fresh.starts_with("http://sabre.io/ns/sync/") && fresh != good, "{fresh}");

    // A token ahead of the server's (a restored server answers it with "no changes").
    user.put(&format!("{}d.vcf", user.contacts()), &vcard("d", "Delta Four", "d@example.com")).await;
    set_sync_token(&dav.fx.db, coll, "http://sabre.io/ns/sync/99999999");
    let mark = log_mark();
    dav.sync().await;
    assert!(!log_since(mark, "ahead of the server").is_empty());
    assert_eq!(dav.with(|s| ops::list_contacts(s, Some(coll), Some("delta")).unwrap()).len(), 1);
}

/// Login Flow v2 end to end: start, pending, the web sign-in (Nextcloud's "alternative login
/// with an app password" form, as a browser would post it), then the result's app password
/// adds the account.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore]
async fn nextcloud_login_flow_v2() {
    if !enabled() {
        return;
    }
    let user = NcUser::new("flow").await;
    let fx = fixture();
    let flow = fx.engine.start_login_flow("localhost:8088").await.err();
    assert!(flow.is_some(), "https is assumed without a scheme, and this server is plain http");
    let flow = fx.engine.start_login_flow(BASE).await.unwrap();
    assert!(flow.login_url.starts_with(&format!("{BASE}/login/v2/flow/")), "{}", flow.login_url);
    assert_eq!(flow.poll_endpoint, format!("{BASE}/login/v2/poll"));
    assert!(fx.engine.poll_login_flow(&flow).await.unwrap().is_none(), "pending until signed in");

    // The browser side.
    let browser = reqwest::Client::builder().cookie_store(true).user_agent("Mozilla/5.0 test").build().unwrap();
    let page = browser.get(&flow.login_url).send().await.unwrap().text().await.unwrap();
    let request_token = page.split("data-requesttoken=\"").nth(1).and_then(|s| s.split('"').next()).expect("requesttoken").to_string();
    let state = page
        .split("initial-state-core-loginFlowAuth\" value=\"")
        .nth(1)
        .and_then(|s| s.split('"').next())
        .expect("login flow state");
    let state: serde_json::Value = serde_json::from_slice(&base64::engine::general_purpose::STANDARD.decode(state).unwrap()).unwrap();
    let state_token = state["stateToken"].as_str().unwrap();
    let app_token_url = state["appTokenUrl"].as_str().unwrap();
    let resp = browser
        .post(app_token_url)
        .header("requesttoken", &request_token)
        .form(&[("stateToken", state_token), ("user", &user.name), ("password", &user.app_password), ("requesttoken", &request_token)])
        .send()
        .await
        .unwrap();
    assert!(resp.status().is_success(), "app token form: {}", resp.status());

    let result = fx.engine.poll_login_flow(&flow).await.unwrap().expect("signed in");
    assert_eq!(result.server_url, BASE);
    assert_eq!(result.username, user.name);
    assert!(!result.app_password.is_empty());
    let input = DavAccountInput { name: String::new(), server_url: result.server_url, username: result.username, accept_invalid_certs: false };
    let account = fx.engine.add_dav_account(input, result.app_password).await.unwrap();
    assert_eq!(account.name, "localhost");
    // The poll token is single-use.
    assert!(fx.engine.poll_login_flow(&flow).await.unwrap().is_none());
}

/// A refused password stops the account: no retries (and no fail2ban trouble) until the
/// user asks, not even on a nudge.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore]
async fn nextcloud_wrong_password_stops_retries() {
    if !enabled() {
        return;
    }
    let user = NcUser::new("authfail").await;
    let mut dav = Dav::new(&user).await;
    let id = dav.account.id;
    dav.fx.engine.shutdown();
    dav.fx.secrets.set_dav(id, "not-the-password").unwrap();
    let mark = log_mark();
    dav.fx.engine.start();
    let ev = wait_dav(&mut dav.events, 30, |e| matches!(e, DavEvent::SyncStatus { status: SyncState::Error { .. }, .. })).await;
    let DavEvent::SyncStatus { status: SyncState::Error { message }, .. } = ev else { unreachable!() };
    assert!(message.contains("refused the user name or app password"), "{message}");

    // Well past the first backoff (5 s), nothing more is tried, nudged or not.
    dav.fx.engine.nudge_dav_sync(Some(id));
    tokio::time::sleep(Duration::from_secs(12)).await;
    let mut more = Vec::new();
    while let Ok(e) = dav.events.try_recv() {
        if matches!(e, DavEvent::SyncStatus { .. }) {
            more.push(e);
        }
    }
    assert!(more.is_empty(), "no retries: {more:?}");
    assert_eq!(log_since(mark, &format!("dav account {id}: ")).len(), 1, "{:?}", log_since(mark, "dav account"));

    // The user's "try again" with the right password works.
    dav.fx.secrets.set_dav(id, &user.app_password).unwrap();
    dav.fx.engine.sync_dav_now(Some(id));
    wait_idle(&mut dav.events, id, 60).await;
}

/// A calendar shared read-only, the system address book and the wrong kind of collection
/// are refused locally, before anything is queued.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore]
async fn nextcloud_read_only_collections_are_refused() {
    if !enabled() {
        return;
    }
    let owner = NcUser::new("owner").await;
    let user = NcUser::new("reader").await;
    owner.mkcalendar("team", "Team", &["VEVENT", "VTODO"]).await;
    owner.put(&format!("{}t.ics", owner.calendar("team")), &vevent("team-1", "Team day", "20261110T090000Z", "20261110T170000Z", None)).await;
    owner.share_read_only("team", &user.name).await;
    let dav = Dav::new(&user).await;
    let team = dav.with(|s| ops::list_collections(s).unwrap()).into_iter().find(|c| c.name.starts_with("Team")).expect("shared calendar");
    assert!(team.read_only, "{team:?}");

    let start = ts("20261111T090000Z");
    let event = Event {
        id: None,
        collection_id: team.id,
        uid: String::new(),
        recurrence_id: None,
        title: "Not allowed".into(),
        location: String::new(),
        description: String::new(),
        start,
        end: start + 3600,
        all_day: false,
        timezone: None,
        repeat: None,
        reminders: vec![],
        extra_reminders: None,
        show_as: "busy".into(),
        attendees: vec![],
        organizer: None,
    };
    let err = dav.with(|s| ops::save_event(s, &event, EditScope::Series)).unwrap_err();
    assert!(matches!(&err, Error::Invalid(m) if m.contains("read-only")), "{err:?}");
    let shared = dav.with(|s| ops::list_events(s, start - 86_400, start).unwrap());
    let theirs = shared.iter().find(|o| o.title == "Team day").expect("shared event listed");
    let err = dav.with(|s| ops::delete_event(s, theirs.event_id, None, EditScope::Series)).unwrap_err();
    assert!(matches!(&err, Error::Invalid(m) if m.contains("read-only")), "{err:?}");

    let accounts = dav.collection("Accounts");
    let err = dav.with(|s| ops::save_contact(s, &new_contact(accounts.id, "No", "Way", "no@example.com"))).unwrap_err();
    assert!(matches!(&err, Error::Invalid(m) if m.contains("read-only")), "{err:?}");

    let personal = dav.collection("Personal");
    let task = Task {
        id: None,
        collection_id: personal.id,
        uid: String::new(),
        title: "Wrong list".into(),
        description: String::new(),
        start: None,
        due: None,
        all_day: false,
        completed: false,
        completed_at: None,
        priority: 0,
        percent: 0,
        parent_uid: None,
        tags: vec![],
        linked_message_id: None,
        is_recurring: false,
    };
    let err = dav.with(|s| ops::save_task(s, &task)).unwrap_err();
    assert!(matches!(&err, Error::Invalid(m) if m.contains("can't hold tasks")), "{err:?}");
}

/// 5,000 contacts: first sync time, then the People list and search stay under 50 ms.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore]
async fn nextcloud_five_thousand_contacts() {
    if !enabled() {
        return;
    }
    // Uploading 5,000 cards one PUT at a time takes minutes on SQLite, so this user is kept
    // between runs and only what's missing is uploaded.
    let user = NcUser::reused("ol-big-5000").await;
    let started = Instant::now();
    let have = user.members(&user.contacts()).await;
    let items: Vec<(String, String)> = (0..5000)
        .map(|i| {
            let uid = format!("big-{i:05}");
            (format!("{}{uid}.vcf", user.contacts()), vcard(&uid, &format!("Given{i:05} Family{:03}", i % 997), &format!("user{i:05}@example.com")))
        })
        .filter(|(path, _)| !have.contains(path))
        .collect();
    let n = items.len();
    user.put_many(items).await;
    eprintln!("uploaded {n} of 5,000 contacts in {:?}", started.elapsed());

    let started = Instant::now();
    let dav = Dav::new(&user).await;
    let first_sync = started.elapsed();
    eprintln!("first sync of 5,000 contacts: {first_sync:?}");
    let coll = dav.collection("Contacts");
    assert!(coll.count >= 5000);

    let time = |f: &dyn Fn(&Store) -> usize| {
        let mut best = Duration::MAX;
        let mut n = 0;
        for _ in 0..5 {
            let t = Instant::now();
            n = dav.with(|s| f(s));
            best = best.min(t.elapsed());
        }
        (best, n)
    };
    let (list, n) = time(&|s| ops::list_contacts(s, None, None).unwrap().len());
    eprintln!("list_contacts (all {n}): {list:?}");
    assert!(n >= 5000);
    assert!(list < Duration::from_millis(50), "list_contacts took {list:?}");
    let (search, n) = time(&|s| ops::list_contacts(s, None, Some("family042")).unwrap().len());
    eprintln!("list_contacts search ({n} hits): {search:?}");
    assert!(n >= 5);
    assert!(search < Duration::from_millis(50), "search took {search:?}");
    let (auto, n) = time(&|s| ops::contact_emails_matching(s, "user049", 10).unwrap().len());
    eprintln!("contact_emails_matching ({n}): {auto:?}");
    assert_eq!(n, 10);
    assert!(auto < Duration::from_millis(50), "autocomplete took {auto:?}");
    assert!(first_sync < Duration::from_secs(120), "first sync took {first_sync:?}");
}

/// Reminders: a VALARM 15 minutes before an event comes due once.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore]
async fn nextcloud_reminders_come_due() {
    if !enabled() {
        return;
    }
    let user = NcUser::new("remind").await;
    let start = now() + 600;
    let ics = format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Test//EN\r\nBEGIN:VEVENT\r\nUID:r1\r\nDTSTAMP:20261101T000000Z\r\n\
DTSTART:{}\r\nDTEND:{}\r\nSUMMARY:Call Bob\r\nBEGIN:VALARM\r\nACTION:DISPLAY\r\nDESCRIPTION:x\r\nTRIGGER:-PT15M\r\n\
END:VALARM\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n",
        ical_time(start),
        ical_time(start + 1800)
    );
    user.put(&format!("{}r1.ics", user.calendar("personal")), &ics).await;
    let dav = Dav::new(&user).await;
    let due = dav.with(|s| ops::due_reminders(s, now(), now() - 600).unwrap());
    assert_eq!(due.len(), 1, "{due:?}");
    assert!(matches!(&due[0], DavEvent::Reminder { title, at, event_id: Some(_), task_id: None } if title == "Call Bob" && *at == start));
    assert!(dav.with(|s| ops::due_reminders(s, now(), now()).unwrap()).is_empty(), "only once");
}

/// Ten years of weekly meetings (and a few hundred one-off events): first sync and the
/// calendar views stay fast, including a week years ahead (the window grows on demand).
/// A Europe/London series keeps 09:00 local across the clock changes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore]
async fn nextcloud_ten_years_of_weekly_events() {
    if !enabled() {
        return;
    }
    let user = NcUser::new("decade").await;
    let cal = user.calendar("personal");
    let mut items = Vec::new();
    for i in 0..40 {
        let start = ts("20211101T070000Z") + i * 3600 * 2 + (i % 5) * 86_400;
        items.push((
            format!("{cal}w{i}.ics"),
            vevent(&format!("w{i}"), &format!("Weekly {i}"), &ical_time(start), &ical_time(start + 1800), Some("FREQ=WEEKLY;UNTIL=20311101T000000Z")),
        ));
    }
    for i in 0..300 {
        let start = ts("20220103T120000Z") + i * 9 * 86_400;
        items.push((format!("{cal}s{i}.ics"), vevent(&format!("s{i}"), &format!("Single {i}"), &ical_time(start), &ical_time(start + 3600), None)));
    }
    let london = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Test//EN\r\nBEGIN:VEVENT\r\nUID:london\r\n\
DTSTAMP:20261101T000000Z\r\nDTSTART;TZID=Europe/London:20211101T090000\r\nDTEND;TZID=Europe/London:20211101T093000\r\n\
RRULE:FREQ=WEEKLY;BYDAY=MO\r\nSUMMARY:London standup\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
    items.push((format!("{cal}london.ics"), london.to_string()));
    user.put_many(items).await;

    let started = Instant::now();
    let dav = Dav::new(&user).await;
    eprintln!("first sync of 40 weekly series over 10 years + 300 events: {:?}", started.elapsed());

    let time = |from: i64, to: i64| {
        let mut best = Duration::MAX;
        let mut n = 0;
        for _ in 0..5 {
            let t = Instant::now();
            n = dav.with(|s| ops::list_events(s, from, to).unwrap().len());
            best = best.min(t.elapsed());
        }
        (best, n)
    };
    let week = now() - now().rem_euclid(7 * 86_400);
    let (t, n) = time(week, week + 7 * 86_400);
    eprintln!("list_events, this week ({n}): {t:?}");
    assert!(n >= 41, "every weekly series once, plus London: {n}");
    assert!(t < Duration::from_millis(50), "week took {t:?}");
    let (t, n) = time(week, week + 35 * 86_400);
    eprintln!("list_events, five weeks ({n}): {t:?}");
    assert!(t < Duration::from_millis(50), "month took {t:?}");

    // Years ahead: materialised on first use, then fast.
    let far = ts("20310106T000000Z");
    let first = Instant::now();
    let n = dav.with(|s| ops::list_events(s, far, far + 7 * 86_400).unwrap().len());
    eprintln!("list_events in 2031, first time ({n}): {:?}", first.elapsed());
    assert!(n >= 41);
    let (t, _) = time(far, far + 7 * 86_400);
    assert!(t < Duration::from_millis(50), "2031 week again took {t:?}");
    // The series that ended in 2031 isn't there in 2032.
    let n = dav.with(|s| ops::list_events(s, ts("20320105T000000Z"), ts("20320112T000000Z")).unwrap());
    assert_eq!(n.iter().filter(|o| o.title.starts_with("Weekly")).count(), 0);
    assert_eq!(n.iter().filter(|o| o.title == "London standup").count(), 1);

    // 09:00 in London: 09:00Z in winter, 08:00Z in summer.
    let winter = dav.with(|s| ops::list_events(s, ts("20270111T000000Z"), ts("20270112T000000Z")).unwrap());
    let summer = dav.with(|s| ops::list_events(s, ts("20270712T000000Z"), ts("20270713T000000Z")).unwrap());
    let at = |v: &[EventOccurrence]| v.iter().find(|o| o.title == "London standup").map(|o| o.start);
    assert_eq!(at(&winter), Some(ts("20270111T090000Z")));
    assert_eq!(at(&summer), Some(ts("20270712T080000Z")));
}

/// One occurrence of a weekly event moved, another deleted, then the series renamed: the
/// server copy has the override and the EXDATE, and the views agree.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore]
async fn nextcloud_recurring_event_edits() {
    if !enabled() {
        return;
    }
    let user = NcUser::new("recur").await;
    let path = format!("{}weekly.ics", user.calendar("personal"));
    user.put(&path, &vevent("weekly", "Team sync", "20261102T100000Z", "20261102T103000Z", Some("FREQ=WEEKLY;COUNT=6"))).await;
    let dav = Dav::new(&user).await;
    let from = ts("20261101T000000Z");
    let to = ts("20261215T000000Z");
    let occ = dav.with(|s| ops::list_events(s, from, to).unwrap());
    let series: Vec<_> = occ.iter().filter(|o| o.title == "Team sync").collect();
    assert_eq!(series.len(), 6);
    let id = series[0].event_id;
    let second = series[1].recurrence_id.unwrap();
    let third = series[2].recurrence_id.unwrap();

    // Move the second one an hour later.
    let mut e = dav.with(|s| ops::get_event(s, id, Some(second)).unwrap());
    assert_eq!(e.recurrence_id, Some(second));
    e.start += 3600;
    e.end += 3600;
    dav.with(|s| ops::save_event(s, &e, EditScope::ThisOccurrence).unwrap());
    // Delete the third.
    dav.with(|s| ops::delete_event(s, id, Some(third), EditScope::ThisOccurrence).unwrap());
    let occ = dav.with(|s| ops::list_events(s, from, to).unwrap());
    let starts: Vec<i64> = occ.iter().filter(|o| o.event_id == id).map(|o| o.start).collect();
    assert_eq!(starts.len(), 5);
    assert!(starts.contains(&(second + 3600)) && !starts.contains(&second) && !starts.contains(&third));
    wait_server(PUSHED, "override and EXDATE on the server", || async {
        let body = user.get(&path).await.1;
        body.contains("RECURRENCE-ID") && body.contains("EXDATE")
    })
    .await;

    // Rename the series: the moved occurrence keeps its time, the deleted one stays deleted.
    let mut series = dav.with(|s| ops::get_event(s, id, None).unwrap());
    series.title = "Team catch-up".into();
    dav.with(|s| ops::save_event(s, &series, EditScope::Series).unwrap());
    wait_server(PUSHED, "series renamed on the server", || async { user.get(&path).await.1.contains("SUMMARY:Team catch-up") }).await;
    let occ = dav.with(|s| ops::list_events(s, from, to).unwrap());
    let ours: Vec<_> = occ.iter().filter(|o| o.event_id == id).collect();
    assert_eq!(ours.len(), 5);
    assert!(ours.iter().any(|o| o.start == second + 3600));
    assert!(!ours.iter().any(|o| o.start == third));
}

/// An invitation answered in OtherLook is pushed with `Schedule-Reply: F` (RFC 6638), so
/// Nextcloud doesn't deliver a reply of its own to the organiser (here a second user on the
/// same server, whose copy of the meeting would get the attendee's answer). The control
/// meeting, answered with plain PUT / DELETE, shows the server would otherwise reply.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore]
async fn nextcloud_answered_invitation_sends_no_server_reply() {
    if !enabled() {
        return;
    }
    let org = NcUser::new("org").await;
    let att = NcUser::new("att").await;
    let org_email = format!("{}@otherlook.test", org.name);
    let att_email = format!("{}@otherlook.test", att.name);
    occ(&["user:setting", &org.name, "settings", "email", &org_email], &[]);
    occ(&["user:setting", &att.name, "settings", "email", &att_email], &[]);

    let meeting = |uid: &str| {
        format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Test//EN\r\nBEGIN:VEVENT\r\nUID:{uid}\r\n\
DTSTAMP:20261101T000000Z\r\nSEQUENCE:0\r\nDTSTART:20261210T100000Z\r\nDTEND:20261210T110000Z\r\n\
SUMMARY:Review {uid}\r\nORGANIZER;CN=Org:mailto:{org_email}\r\n\
ATTENDEE;CN=Att;PARTSTAT=NEEDS-ACTION;RSVP=TRUE;ROLE=REQ-PARTICIPANT:mailto:{att_email}\r\n\
END:VEVENT\r\nEND:VCALENDAR\r\n"
        )
    };
    let uid = |tag: &str| format!("{tag}-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]);
    let (quiet, control) = (uid("quiet"), uid("control"));
    for u in [&quiet, &control] {
        let s = org.put(&format!("{}{u}.ics", org.calendar("personal")), &meeting(u)).await;
        assert!(s == 201 || s == 204, "organiser PUT: {s}");
    }
    // The organiser's copy as the attendee's PARTSTAT stands on it.
    let partstat = |raw: &str| -> String {
        let unfolded = raw.replace("\r\n ", "").replace("\n ", "");
        let line = unfolded.lines().find(|l| l.starts_with("ATTENDEE") && l.contains(&att_email)).unwrap_or("").to_string();
        line.split(';').find_map(|p| p.strip_prefix("PARTSTAT=")).map(|p| p.split(':').next().unwrap().to_string()).unwrap_or_default()
    };
    let org_copy = |u: String| {
        let org = &org;
        async move { org.get(&format!("{}{u}.ics", org.calendar("personal"))).await }
    };
    // Nextcloud delivered the invitation into the attendee's calendar (same server).
    let att_cal = att.calendar("personal");
    let mut delivered = Vec::new();
    for _ in 0..50 {
        delivered = att.members(&att_cal).await;
        if delivered.len() >= 3 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    assert!(delivered.len() >= 3, "invitations delivered to the attendee: {delivered:?}");

    // OtherLook, as the attendee: a mail account with their address and the invitation email.
    let mut dav = Dav::new(&att).await;
    let msg_id = dav.with(|s| {
        let a = s
            .insert_account(&AccountInput {
                name: "Att".into(),
                email: att_email.clone(),
                display_name: "Att".into(),
                username: att_email.clone(),
                imap_host: "localhost".into(),
                imap_port: 1,
                imap_security: Security::None,
                smtp_host: "localhost".into(),
                smtp_port: 1,
                smtp_security: Security::None,
                smtp_auth: SmtpAuth::SameAsIncoming,
                smtp_username: String::new(),
                accept_invalid_certs: false,
                color: None,
            })
            .unwrap()
            .id;
        let inbox = s.upsert_folder(a, "INBOX", "Inbox", Some("/"), Some(FolderRole::Inbox)).unwrap();
        let ics = meeting(&quiet).replace("VERSION:2.0\r\n", "VERSION:2.0\r\nMETHOD:REQUEST\r\n");
        let raw = format!(
            "From: Org <{org_email}>\r\nTo: {att_email}\r\nSubject: Invitation\r\nMessage-ID: <{quiet}@test>\r\n\
MIME-Version: 1.0\r\nContent-Type: text/calendar; method=REQUEST; charset=utf-8\r\n\r\n{ics}"
        )
        .into_bytes();
        s.upsert_message(&NewMessage {
            account_id: a,
            folder_id: inbox,
            uid: Some(1),
            is_read: false,
            is_flagged: false,
            is_draft: false,
            is_answered: false,
            size: raw.len() as u32,
            internal_date: 0,
            parsed: mime::parse(&raw),
            raw,
        })
        .unwrap()
    });
    let inv = dav.with(|s| ops::invitation_for_message(s, msg_id).unwrap().unwrap());
    let existing = inv.existing_event_id.expect("the delivered copy is found by UID");
    assert_eq!(inv.my_status, Some(AttendeeStatus::NeedsAction));

    // Accept in OtherLook: the attendee's copy has ACCEPTED, the organiser's doesn't.
    let ans = dav.with(|s| ops::answer_invitation(s, msg_id, AttendeeStatus::Accepted, None).unwrap());
    assert_eq!(ans.event_id, Some(existing));
    dav.sync().await;
    let att_copy = dav.with(|s| ops::get_event(s, existing, None).unwrap());
    let me = att_copy.attendees.iter().find(|a| a.email.eq_ignore_ascii_case(&att_email)).unwrap();
    assert_eq!(me.status, AttendeeStatus::Accepted);
    let mut server_copy = String::new();
    for path in att.members(&att_cal).await.iter().filter(|h| h.ends_with(".ics")) {
        let (_, body) = att.get(path).await;
        if body.contains(&quiet) {
            server_copy = body;
        }
    }
    assert_eq!(partstat(&server_copy), "ACCEPTED", "pushed to the attendee's calendar");
    let (_, o) = org_copy(quiet.clone()).await;
    assert_eq!(partstat(&o), "NEEDS-ACTION", "Nextcloud delivered no reply: {o}");

    // Control: the same answer as a plain PUT does reach the organiser.
    let mut control_path = String::new();
    for path in att.members(&att_cal).await.iter().filter(|h| h.ends_with(".ics")) {
        let (_, body) = att.get(path).await;
        if body.contains(&control) {
            control_path = path.clone();
            let accepted = body.replace("PARTSTAT=NEEDS-ACTION", "PARTSTAT=ACCEPTED");
            let s = att.put(path, &accepted).await;
            assert!(s == 201 || s == 204, "control PUT: {s}");
        }
    }
    assert!(!control_path.is_empty());
    let (_, o) = org_copy(control.clone()).await;
    assert_eq!(partstat(&o), "ACCEPTED", "without Schedule-Reply: F Nextcloud replies: {o}");

    // Decline in OtherLook: a quiet DELETE; the organiser still has no answer.
    dav.with(|s| ops::answer_invitation(s, msg_id, AttendeeStatus::Declined, None).unwrap());
    dav.sync().await;
    assert!(dav.with(|s| ops::event_id_for_uid(s, &quiet).unwrap()).is_none());
    for path in att.members(&att_cal).await.iter().filter(|h| h.ends_with(".ics")) {
        assert!(!att.get(path).await.1.contains(&quiet), "deleted from the attendee's calendar");
    }
    let (_, o) = org_copy(quiet.clone()).await;
    assert_eq!(partstat(&o), "NEEDS-ACTION", "a quiet delete sends no DECLINED: {o}");
    // Control: a plain DELETE does tell the organiser.
    assert!(att.delete(&control_path).await < 300);
    let (_, o) = org_copy(control.clone()).await;
    assert_eq!(partstat(&o), "DECLINED", "without the header Nextcloud declines for you: {o}");
}

// ------------------------------------------------- meetings and scheduling

/// Nextcloud's outgoing mail pointed at GreenMail (container `otherlook-greenmail`, SMTP
/// 3025, auth disabled) for one test; the settings go back as they were when it's dropped,
/// even if the test fails.
struct NcMailToGreenMail {
    saved: Vec<(&'static str, Option<String>)>,
}

const MAIL_KEYS: [&str; 7] =
    ["mail_smtpmode", "mail_smtphost", "mail_smtpport", "mail_smtpsecure", "mail_smtpauth", "mail_from_address", "mail_domain"];

fn occ_quiet(args: &[&str]) -> Option<String> {
    let out = Command::new("docker").args(["exec", "-u", "www-data", CONTAINER, "php", "occ"]).args(args).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

impl NcMailToGreenMail {
    fn new() -> NcMailToGreenMail {
        let saved = MAIL_KEYS.iter().map(|k| (*k, occ_quiet(&["config:system:get", k]))).collect();
        let guard = NcMailToGreenMail { saved };
        let ip = Command::new("docker")
            .args(["inspect", "-f", "{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}", "otherlook-greenmail"])
            .output()
            .expect("docker inspect");
        let ip = String::from_utf8_lossy(&ip.stdout).trim().to_string();
        assert!(!ip.is_empty(), "the otherlook-greenmail container must be running");
        let host = format!("--value={ip}");
        for args in [
            ["config:system:set", "mail_smtpmode", "--value=smtp", ""],
            ["config:system:set", "mail_smtphost", host.as_str(), ""],
            ["config:system:set", "mail_smtpport", "--value=3025", "--type=integer"],
            ["config:system:set", "mail_smtpsecure", "--value=", ""],
            ["config:system:set", "mail_smtpauth", "--value=false", "--type=boolean"],
            ["config:system:set", "mail_from_address", "--value=nextcloud", ""],
            ["config:system:set", "mail_domain", "--value=otherlook.test", ""],
        ] {
            let args: Vec<&str> = args.into_iter().filter(|a| !a.is_empty()).collect();
            occ(&args, &[]);
        }
        guard
    }
}

impl Drop for NcMailToGreenMail {
    fn drop(&mut self) {
        for (k, v) in &self.saved {
            let ok = match v {
                Some(v) => occ_quiet(&["config:system:set", k, &format!("--value={v}")]),
                None => occ_quiet(&["config:system:delete", k]),
            };
            if ok.is_none() {
                eprintln!("couldn't restore Nextcloud's {k}");
            }
        }
    }
}

/// GreenMail as a mail client sees it (auth disabled: any password).
const GREENMAIL: ImapServer = ImapServer { port: 3143, tls: false, password: "x" };

/// Subjects of the mail GreenMail holds for an address.
async fn mails_to(addr: &str) -> Vec<String> {
    GREENMAIL.subjects(addr, "INBOX").await.into_iter().map(|(s, _)| s).collect()
}

/// The hour starting `days` from now, as Unix seconds (meetings must be in the future, or
/// Nextcloud sends no mail about them).
fn future_hour(days: i64) -> i64 {
    let t = now() + days * 86_400;
    t - t.rem_euclid(3600)
}

/// A mail account for `email` in the engine's store (made once), so the engine knows the
/// address as the user's; then an invitation email from `from` in its Inbox. Returns the message id.
fn deliver_invitation(dav: &Dav, email: &str, from: &str, uid: u32, ics: &str) -> i64 {
    dav.with(|s| {
        let a = match s.list_accounts().unwrap().into_iter().find(|a| a.email == email) {
            Some(a) => a.id,
            None => {
                s.insert_account(&AccountInput {
                    name: "Me".into(),
                    email: email.into(),
                    display_name: "Me".into(),
                    username: email.into(),
                    imap_host: "localhost".into(),
                    imap_port: 1,
                    imap_security: Security::None,
                    smtp_host: "localhost".into(),
                    smtp_port: 1,
                    smtp_security: Security::None,
                    smtp_auth: SmtpAuth::SameAsIncoming,
                    smtp_username: String::new(),
                    accept_invalid_certs: false,
                    color: None,
                })
                .unwrap()
                .id
            }
        };
        let inbox = s.upsert_folder(a, "INBOX", "Inbox", Some("/"), Some(FolderRole::Inbox)).unwrap();
        let raw = format!(
            "From: Organiser <{from}>\r\nTo: {email}\r\nSubject: Invitation\r\nMessage-ID: <{uid}-{}@test>\r\n\
MIME-Version: 1.0\r\nContent-Type: text/calendar; method=REQUEST; charset=utf-8\r\n\r\n{ics}",
            uuid::Uuid::new_v4().simple()
        )
        .into_bytes();
        s.upsert_message(&NewMessage {
            account_id: a,
            folder_id: inbox,
            uid: Some(uid),
            is_read: false,
            is_flagged: false,
            is_draft: false,
            is_answered: false,
            size: raw.len() as u32,
            internal_date: 0,
            parsed: mime::parse(&raw),
            raw,
        })
        .unwrap()
    })
}

/// A meeting `uid` organised by `org` with these attendees, at `start` for an hour.
fn meeting_ics(uid: &str, org: &str, attendees: &[&str], start: i64, rrule: Option<&str>) -> String {
    let atts: String = attendees
        .iter()
        .map(|a| format!("ATTENDEE;CN={a};PARTSTAT=NEEDS-ACTION;RSVP=TRUE;ROLE=REQ-PARTICIPANT:mailto:{a}\r\n"))
        .collect();
    let rrule = rrule.map(|r| format!("RRULE:{r}\r\n")).unwrap_or_default();
    format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Test//EN\r\nBEGIN:VEVENT\r\nUID:{uid}\r\nDTSTAMP:20261101T000000Z\r\n\
SEQUENCE:0\r\nDTSTART:{}\r\nDTEND:{}\r\n{rrule}SUMMARY:Meeting {uid}\r\nORGANIZER;CN=Org:mailto:{org}\r\n{atts}END:VEVENT\r\nEND:VCALENDAR\r\n",
        ical_time(start),
        ical_time(start + 3600)
    )
}

fn short_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()[..8].to_string()
}

/// OtherLook as a meeting's organiser: moving it and deleting it are pushed with
/// `Schedule-Reply: F`, so Nextcloud neither updates the attendees' copies nor emails anyone.
/// The control meeting, changed with plain PUT / DELETE, shows it otherwise would.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore]
async fn nextcloud_organiser_changes_email_nobody() {
    if !enabled() {
        return;
    }
    let _mail = NcMailToGreenMail::new();
    let org = NcUser::new("morg").await;
    let att = NcUser::new("matt").await;
    let (org_email, att_email) = (org.set_email(), att.set_email());
    let ext = format!("ext-{}@external.test", short_id());
    let tag = short_id();
    let (quiet, control) = (format!("oq-{tag}"), format!("oc-{tag}"));
    let start = future_hour(30);
    let cal = org.calendar("personal");
    for u in [&quiet, &control] {
        let s = org.put(&format!("{cal}{u}.ics"), &meeting_ics(u, &org_email, &[&att_email, &ext], start, None)).await;
        assert_eq!(s, 201);
    }
    // Nextcloud invited both: the local attendee's copy, and mail to the external one.
    wait_server(60, "the invitations mailed", || async { mails_to(&ext).await.len() >= 2 }).await;
    let att_cal = att.calendar("personal");
    assert!(att.find(&att_cal, &quiet).await.is_some() && att.find(&att_cal, &control).await.is_some());

    // Control: a plain change by the organiser (a new SEQUENCE, as an organiser's client
    // writes; Nextcloud mails nothing otherwise) reaches both.
    let mailed = mails_to(&ext).await.len();
    let changed = meeting_ics(&control, &org_email, &[&att_email, &ext], start + 7200, None).replace("SEQUENCE:0", "SEQUENCE:1");
    org.put(&format!("{cal}{control}.ics"), &changed).await;
    wait_server(60, "the control change mailed", || async { mails_to(&ext).await.len() > mailed }).await;
    let moved = format!("DTSTART:{}", ical_time(start + 7200));
    wait_server(30, "the control change delivered", || async {
        att.find(&att_cal, &control).await.is_some_and(|(_, b)| b.contains(&moved))
    })
    .await;

    // OtherLook moves the meeting, then deletes it. It knows the organiser's address as the
    // user's, so the move is a real organiser's update (SEQUENCE up) that Nextcloud would
    // otherwise mail.
    let mailed = mails_to(&ext).await.len();
    let mut dav = Dav::new(&org).await;
    dav.with(|s| s.set_setting(ops::ALIASES_SETTING, &org_email).unwrap());
    let id = dav.with(|s| ops::event_id_for_uid(s, &quiet).unwrap()).expect("synced");
    let mut e = dav.with(|s| ops::get_event(s, id, None).unwrap());
    e.start += 7200;
    e.end += 7200;
    dav.with(|s| ops::save_event(s, &e, EditScope::Series).unwrap());
    dav.sync().await;
    let path = format!("{cal}{quiet}.ics");
    let moved_utc = ical_time(start + 7200);
    wait_server(PUSHED, "the move on the server", || async { org.get(&path).await.1.contains(&moved_utc[..13]) }).await;
    assert!(org.get(&path).await.1.contains("SEQUENCE:1"), "an organiser's update");
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert_eq!(mails_to(&ext).await.len(), mailed, "no mail for the move: {:?}", mails_to(&ext).await);
    let (_, theirs) = att.find(&att_cal, &quiet).await.expect("the attendee's copy");
    assert!(theirs.contains(&format!("DTSTART:{}", ical_time(start))), "the attendee's copy wasn't changed: {theirs}");

    dav.with(|s| ops::delete_event(s, id, None, EditScope::Series).unwrap());
    dav.sync().await;
    wait_server(PUSHED, "the delete on the server", || async { org.get(&path).await.0 == 404 }).await;
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert_eq!(mails_to(&ext).await.len(), mailed, "no cancellation mailed: {:?}", mails_to(&ext).await);
    let (_, theirs) = att.find(&att_cal, &quiet).await.expect("the attendee's copy is still there");
    assert!(!theirs.contains("STATUS:CANCELLED"), "{theirs}");

    // Control: a plain DELETE cancels it for both.
    assert!(org.delete(&format!("{cal}{control}.ics")).await < 300);
    wait_server(60, "the control cancellation mailed", || async { mails_to(&ext).await.len() > mailed }).await;
    let (_, theirs) = att.find(&att_cal, &control).await.expect("cancelled, not removed");
    assert!(theirs.contains("STATUS:CANCELLED"), "{theirs}");
}

/// OtherLook as an attendee: deleting one occurrence, or the whole meeting, sends the
/// organiser no DECLINED (by delivery to a local organiser's copy, or by mail to an external
/// one). Controls with plain PUT / DELETE show Nextcloud otherwise would.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore]
async fn nextcloud_attendee_changes_reply_to_nobody() {
    if !enabled() {
        return;
    }
    let _mail = NcMailToGreenMail::new();
    let org = NcUser::new("aorg").await;
    let att = NcUser::new("aatt").await;
    let (org_email, att_email) = (org.set_email(), att.set_email());
    let ext_org = format!("boss-{}@external.test", short_id());
    let tag = short_id();
    let (quiet, control) = (format!("aq-{tag}"), format!("ac-{tag}"));
    let (ext_quiet, ext_control) = (format!("eq-{tag}"), format!("ec-{tag}"));
    let start = future_hour(30);
    let org_cal = org.calendar("personal");
    let att_cal = att.calendar("personal");
    for u in [&quiet, &control] {
        let ics = meeting_ics(u, &org_email, &[&att_email], start, Some("FREQ=WEEKLY;COUNT=4"));
        assert_eq!(org.put(&format!("{org_cal}{u}.ics"), &ics).await, 201);
    }
    // Meetings an external organiser invited the attendee to (as a phone would store them).
    for u in [&ext_quiet, &ext_control] {
        let ics = meeting_ics(u, &ext_org, &[&att_email], start, None);
        assert_eq!(att.put(&format!("{att_cal}{u}.ics"), &ics).await, 201);
    }
    wait_server(30, "the invitations delivered", || async {
        att.find(&att_cal, &quiet).await.is_some() && att.find(&att_cal, &control).await.is_some()
    })
    .await;
    let declined = |u: &str| {
        let org = &org;
        let path = format!("{org_cal}{u}.ics");
        async move { org.get(&path).await.1.contains("PARTSTAT=DECLINED") }
    };

    // Control: one occurrence removed with a plain PUT declines it to the organiser.
    let second = ical_time(start + 7 * 86_400);
    let (href, body) = att.find(&att_cal, &control).await.unwrap();
    let with_exdate = body.replacen("RRULE:", &format!("EXDATE:{second}\r\nRRULE:"), 1);
    assert!(with_exdate.contains("EXDATE"), "{body}");
    att.put(&href, &with_exdate).await;
    wait_server(30, "the control decline delivered", || declined(&control)).await;

    // OtherLook removes one occurrence, then the whole meeting: no DECLINED either time.
    let mut dav = Dav::new(&att).await;
    let id = dav.with(|s| ops::event_id_for_uid(s, &quiet).unwrap()).expect("synced");
    dav.with(|s| ops::delete_event(s, id, Some(start + 7 * 86_400), EditScope::ThisOccurrence).unwrap());
    dav.sync().await;
    wait_server(PUSHED, "the EXDATE on the server", || async {
        att.find(&att_cal, &quiet).await.is_some_and(|(_, b)| b.contains("EXDATE"))
    })
    .await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(!declined(&quiet).await, "no DECLINED for the occurrence: {}", org.get(&format!("{org_cal}{quiet}.ics")).await.1);
    dav.with(|s| ops::delete_event(s, id, None, EditScope::Series).unwrap());
    dav.sync().await;
    wait_server(PUSHED, "the delete on the server", || async { att.find(&att_cal, &quiet).await.is_none() }).await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(!declined(&quiet).await, "no DECLINED for the meeting");

    // External organiser: OtherLook's delete mails nothing; a plain DELETE mails a decline.
    let ext_id = dav.with(|s| ops::event_id_for_uid(s, &ext_quiet).unwrap()).expect("synced");
    dav.with(|s| ops::delete_event(s, ext_id, None, EditScope::Series).unwrap());
    dav.sync().await;
    wait_server(PUSHED, "the delete on the server", || async { att.find(&att_cal, &ext_quiet).await.is_none() }).await;
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert!(mails_to(&ext_org).await.is_empty(), "no mail to the organiser: {:?}", mails_to(&ext_org).await);
    let (href, _) = att.find(&att_cal, &ext_control).await.unwrap();
    assert!(att.delete(&href).await < 300);
    wait_server(60, "the control decline mailed", || async { !mails_to(&ext_org).await.is_empty() }).await;
}

/// An invitation email about one occurrence of a series already in the calendar: accepting
/// it adds just that occurrence (the series stays), and its cancellation removes just that
/// occurrence; the server copy agrees.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore]
async fn nextcloud_invitation_to_one_occurrence_keeps_the_series() {
    if !enabled() {
        return;
    }
    let user = NcUser::new("occ").await;
    let me = user.set_email();
    let uid = format!("series-{}", short_id());
    let org = "boss@external.test";
    let start = future_hour(30);
    let cal = user.calendar("personal");
    let series = meeting_ics(&uid, org, &[&me], start, Some("FREQ=WEEKLY;COUNT=6"))
        .replace("PARTSTAT=NEEDS-ACTION;RSVP=TRUE", "PARTSTAT=ACCEPTED");
    assert_eq!(user.put(&format!("{cal}{uid}.ics"), &series).await, 201);
    let mut dav = Dav::new(&user).await;
    let id = dav.with(|s| ops::event_id_for_uid(s, &uid).unwrap()).expect("synced");

    // The organiser moves the third occurrence by two hours.
    let rid = start + 14 * 86_400;
    let one = |method: &str, seq: u32| {
        meeting_ics(&uid, org, &[&me], rid + 7200, None)
            .replace("VERSION:2.0\r\n", &format!("VERSION:2.0\r\nMETHOD:{method}\r\n"))
            .replace("SEQUENCE:0", &format!("RECURRENCE-ID:{}\r\nSEQUENCE:{seq}", ical_time(rid)))
    };
    let m = deliver_invitation(&dav, &me, org, 1, &one("REQUEST", 1));
    let ans = dav.with(|s| ops::answer_invitation(s, m, AttendeeStatus::Accepted, None).unwrap());
    assert_eq!(ans.event_id, Some(id));
    dav.sync().await;
    let path = format!("{cal}{uid}.ics");
    let body = user.get(&path).await.1;
    assert!(body.contains("RRULE:FREQ=WEEKLY;COUNT=6") && body.contains(&format!("RECURRENCE-ID:{}", ical_time(rid))), "{body}");
    assert_eq!(body.matches("BEGIN:VEVENT").count(), 2, "{body}");
    let occ = dav.with(|s| ops::list_events(s, start - 3600, start + 42 * 86_400).unwrap());
    let starts: Vec<i64> = occ.iter().filter(|o| o.event_id == id).map(|o| o.start).collect();
    assert_eq!(starts.len(), 6, "{starts:?}");
    assert!(starts.contains(&(rid + 7200)) && !starts.contains(&rid));

    // Then cancels just that one.
    let m2 = deliver_invitation(&dav, &me, org, 2, &one("CANCEL", 2));
    dav.with(|s| ops::answer_invitation(s, m2, AttendeeStatus::Accepted, None).unwrap());
    dav.sync().await;
    let body = user.get(&path).await.1;
    assert!(body.contains("RRULE:FREQ=WEEKLY;COUNT=6") && body.contains(&format!("EXDATE:{}", ical_time(rid))), "{body}");
    assert_eq!(body.matches("BEGIN:VEVENT").count(), 1, "{body}");
    let occ = dav.with(|s| ops::list_events(s, start - 3600, start + 42 * 86_400).unwrap());
    assert_eq!(occ.iter().filter(|o| o.event_id == id).count(), 5);
}

/// Moving a contact to an address book that already has one with the same UID: the server
/// refuses the copy, and the original stays, on the server and here, with the user told.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore]
async fn nextcloud_refused_move_keeps_the_original() {
    if !enabled() {
        return;
    }
    let user = NcUser::new("move").await;
    user.mkaddressbook("work", "Work").await;
    let work_path = format!("/remote.php/dav/addressbooks/users/{}/work/", user.name);
    assert_eq!(user.put(&format!("{}mover.vcf", user.contacts()), &vcard("same-uid", "Mo Mover", "mo@example.com")).await, 201);
    assert_eq!(user.put(&format!("{work_path}other-name.vcf"), &vcard("same-uid", "Work Twin", "twin@example.com")).await, 201);
    let mut dav = Dav::new(&user).await;
    let contacts = dav.collection("Contacts");
    let work = dav.collection("Work");
    let id = dav.with(|s| ops::list_contacts(s, Some(contacts.id), Some("mover")).unwrap())[0].id;

    let mut c = dav.with(|s| ops::get_contact(s, id).unwrap());
    c.collection_id = work.id;
    c.title = "Moved".into();
    let new_id = dav.with(|s| ops::save_contact(s, &c).unwrap());
    assert_ne!(new_id, id);
    let failed = wait_dav(&mut dav.events, 30, |e| matches!(e, DavEvent::ChangeFailed { .. })).await;
    let DavEvent::ChangeFailed { message, .. } = failed else { unreachable!() };
    assert!(message.contains("couldn't be moved to \"Work\"") && message.contains("still in \"Contacts\""), "{message}");
    dav.sync().await;

    // On the server: the original where it was, the other one untouched, no copy.
    let (status, body) = user.get(&format!("{}mover.vcf", user.contacts())).await;
    assert!(status == 200 && body.contains("FN:Mo Mover"), "{status} {body}");
    let in_work = user.members(&work_path).await;
    assert_eq!(in_work.iter().filter(|h| h.ends_with(".vcf")).count(), 1, "{in_work:?}");
    // Here: the original back, as it was; the copy gone.
    let back = dav.with(|s| ops::get_contact(s, id).unwrap());
    assert_eq!((back.display_name.as_str(), back.collection_id), ("Mo Mover", contacts.id));
    assert!(dav.with(|s| ops::get_contact(s, new_id)).is_err());
    assert_eq!(dav.with(|s| ops::list_contacts(s, None, Some("mover")).unwrap()).len(), 1);

    // A move that works (the twin to Contacts after the original went): the copy is
    // created there, then the original deleted.
    dav.with(|s| ops::delete_contact(s, id).unwrap());
    dav.sync().await;
    let twin_id = dav.with(|s| ops::list_contacts(s, Some(work.id), None).unwrap())[0].id;
    let mut twin = dav.with(|s| ops::get_contact(s, twin_id).unwrap());
    twin.collection_id = contacts.id;
    dav.with(|s| ops::save_contact(s, &twin).unwrap());
    dav.sync().await;
    dav.sync().await;
    assert_eq!(user.members(&work_path).await.iter().filter(|h| h.ends_with(".vcf")).count(), 0);
    assert!(user.find(&user.contacts(), "FN:Work Twin").await.is_some());
}

/// A change to an object whose ETag we never learned is written only over the copy it was
/// made from: if the server's copy is another one, it wins as in a 412.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore]
async fn nextcloud_unknown_etag_never_overwrites_blindly() {
    if !enabled() {
        return;
    }
    let user = NcUser::new("etag").await;
    let path = format!("{}e.vcf", user.contacts());
    let path2 = format!("{}f.vcf", user.contacts());
    user.put(&path, &vcard("e", "Eve Original", "e@example.com")).await;
    user.put(&path2, &vcard("f", "Fay Original", "f@example.com")).await;
    let mut dav = Dav::new(&user).await;
    let id = dav.with(|s| ops::list_contacts(s, None, Some("eve")).unwrap())[0].id;
    let id2 = dav.with(|s| ops::list_contacts(s, None, Some("fay")).unwrap())[0].id;
    dav.fx.engine.shutdown();
    {
        let conn = rusqlite::Connection::open(&dav.fx.db).unwrap();
        conn.busy_timeout(Duration::from_secs(5)).unwrap();
        conn.execute("UPDATE dav_objects SET etag = NULL WHERE id IN (?1, ?2)", [id, id2]).unwrap();
    }
    // Changed on the phone meanwhile (Eve only), and here (both).
    user.put(&path, &vcard("e", "Eve Phone", "e@example.com")).await;
    for (i, name) in [(id, "Eve Local"), (id2, "Fay Local")] {
        let mut c = dav.with(|s| ops::get_contact(s, i).unwrap());
        c.display_name = name.into();
        dav.with(|s| ops::save_contact(s, &c).unwrap());
    }
    dav.fx.engine.start();
    let failed = wait_dav(&mut dav.events, 30, |e| matches!(e, DavEvent::ChangeFailed { .. })).await;
    let DavEvent::ChangeFailed { message, .. } = failed else { unreachable!() };
    assert!(message.contains("was changed on the server"), "{message}");
    wait_idle(&mut dav.events, dav.account.id, 60).await;
    dav.sync().await;
    // Eve: the phone's edit stands. Fay (unchanged there): ours went up, conditionally.
    assert!(user.get(&path).await.1.contains("FN:Eve Phone"));
    assert_eq!(dav.with(|s| ops::get_contact(s, id).unwrap()).display_name, "Eve Phone");
    assert!(user.get(&path2).await.1.contains("FN:Fay Local"));
}

// ------------------------------------------------------------- d1029 / d1031 / d1032

/// A TLS reverse proxy with a self-signed certificate (Caddy's internal CA) in front of the
/// Nextcloud container, on host port 8448. Made the first time; left running like the
/// container. It passes `Host: localhost:8088` on, so Nextcloud's trusted domains stay as
/// they are (and its answers name http://localhost:8088, as behind any TLS proxy).
const TLS_BASE: &str = "https://localhost:8448";
const TLS_PROXY: &str = "otherlook-nextcloud-tls";
const CADDYFILE: &str = "{\n  auto_https disable_redirects\n  skip_install_trust\n}\nlocalhost, 127.0.0.1 {\n  tls internal\n  reverse_proxy host.docker.internal:8088 {\n    header_up Host localhost:8088\n  }\n}\n";

async fn ensure_tls_proxy() {
    let running = Command::new("docker")
        .args(["inspect", "-f", "{{.State.Running}}", TLS_PROXY])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default();
    if running == "false" {
        assert!(Command::new("docker").args(["start", TLS_PROXY]).status().unwrap().success(), "docker start {TLS_PROXY}");
    } else if running != "true" {
        let script = format!("printf '%s' '{CADDYFILE}' > /etc/caddy/Caddyfile && caddy run --config /etc/caddy/Caddyfile --adapter caddyfile");
        let ok = Command::new("docker")
            .args(["run", "-d", "--name", TLS_PROXY, "-p", "8448:443", "caddy:2-alpine", "sh", "-c", &script])
            .status()
            .unwrap()
            .success();
        assert!(ok, "docker run {TLS_PROXY}");
    }
    let insecure = reqwest::Client::builder().tls_danger_accept_invalid_certs(true).build().unwrap();
    wait_server(60, "the TLS proxy", || async {
        insecure.get(format!("{TLS_BASE}/status.php")).send().await.is_ok_and(|r| r.status().is_success())
    })
    .await;
}

/// d1029: "Sign in with Nextcloud" against a server with a self-signed certificate. Refused
/// without the tick box; with it, the start, the polls and the account that follows all
/// accept the certificate.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore]
async fn nextcloud_login_flow_self_signed() {
    if !enabled() {
        return;
    }
    ensure_tls_proxy().await;
    let user = NcUser::new("tls").await;
    let fx = fixture();
    let err = fx.engine.start_login_flow(TLS_BASE).await.unwrap_err();
    assert!(err.to_string().contains("certificate"), "{err}");
    let flow = fx.engine.start_login_flow_with(TLS_BASE, true).await.unwrap();
    assert!(flow.accept_invalid_certs);
    assert!(flow.login_url.starts_with(&format!("{TLS_BASE}/login/v2/flow/")), "{}", flow.login_url);
    assert_eq!(flow.poll_endpoint, format!("{TLS_BASE}/login/v2/poll"));
    assert!(fx.engine.poll_login_flow(&flow).await.unwrap().is_none(), "pending until signed in");
    let strict = LoginFlow { accept_invalid_certs: false, ..flow.clone() };
    assert!(fx.engine.poll_login_flow(&strict).await.unwrap_err().to_string().contains("certificate"));

    // The browser side, through the proxy (a user who accepted the browser warning).
    let browser = reqwest::Client::builder()
        .cookie_store(true)
        .tls_danger_accept_invalid_certs(true)
        .user_agent("Mozilla/5.0 test")
        .build()
        .unwrap();
    let page = browser.get(&flow.login_url).send().await.unwrap().text().await.unwrap();
    let request_token = page.split("data-requesttoken=\"").nth(1).and_then(|s| s.split('"').next()).expect("requesttoken").to_string();
    let state = page.split("initial-state-core-loginFlowAuth\" value=\"").nth(1).and_then(|s| s.split('"').next()).expect("state");
    let state: serde_json::Value = serde_json::from_slice(&base64::engine::general_purpose::STANDARD.decode(state).unwrap()).unwrap();
    let state_token = state["stateToken"].as_str().unwrap();
    let app_token_url = state["appTokenUrl"].as_str().unwrap().replace("http://localhost:8088", TLS_BASE);
    let resp = browser
        .post(&app_token_url)
        .header("requesttoken", &request_token)
        .form(&[("stateToken", state_token), ("user", &user.name), ("password", &user.app_password), ("requesttoken", &request_token)])
        .send()
        .await
        .unwrap();
    assert!(resp.status().is_success(), "app token form: {}", resp.status());

    let result = fx.engine.poll_login_flow(&flow).await.unwrap().expect("signed in");
    assert_eq!(result.server_url, TLS_BASE, "kept on the address we signed in at");
    assert_eq!(result.username, user.name);
    let input = DavAccountInput { name: String::new(), server_url: result.server_url, username: result.username, accept_invalid_certs: true };
    let mut events = fx.engine.subscribe_dav();
    let account = fx.engine.add_dav_account(input, result.app_password).await.unwrap();
    assert!(account.accept_invalid_certs);
    fx.engine.start();
    wait_idle(&mut events, account.id, 300).await;
    let names: Vec<String> = fx.with(|s| ops::list_collections(s).unwrap()).into_iter().map(|c| c.name).collect();
    assert!(names.iter().any(|n| n == "Personal") && names.iter().any(|n| n == "Contacts"), "{names:?}");
}

/// d1031: "this and following" splits a series on the server too: the original ends before
/// the occurrence, a new series (new UID) holds the rest, and a fresh sync sees the same.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore]
async fn nextcloud_this_and_following_splits_the_series() {
    if !enabled() {
        return;
    }
    let user = NcUser::new("split").await;
    let cal = user.calendar("personal");
    let path = format!("{cal}weekly.ics");
    user.put(&path, &vevent("weekly-split", "Team sync", "20261102T100000Z", "20261102T103000Z", Some("FREQ=WEEKLY;COUNT=6"))).await;
    let dav = Dav::new(&user).await;
    let from = ts("20261101T000000Z");
    let to = ts("20261215T000000Z");
    let occ = dav.with(|s| ops::list_events(s, from, to).unwrap());
    let ours: Vec<_> = occ.iter().filter(|o| o.title == "Team sync").collect();
    assert_eq!(ours.len(), 6);
    let id = ours[0].event_id;
    let third = ours[2].recurrence_id.unwrap();
    // The fourth is deleted first: the deletion goes with the new series.
    dav.with(|s| ops::delete_event(s, id, ours[3].recurrence_id, EditScope::ThisOccurrence).unwrap());

    let mut e = dav.with(|s| ops::get_event(s, id, Some(third)).unwrap());
    e.title = "Team sync v2".into();
    e.start += 3600;
    e.end += 3600;
    let new_id = dav.with(|s| ops::save_event(s, &e, EditScope::ThisAndFollowing).unwrap());
    assert_ne!(new_id, id);
    wait_server(PUSHED, "both halves on the server", || async {
        let old = user.get(&path).await.1;
        let new = user.find(&cal, "SUMMARY:Team sync v2").await;
        old.contains("COUNT=2") && !old.contains("EXDATE") && new.is_some_and(|(_, t)| t.contains("COUNT=4") && t.contains("EXDATE"))
    })
    .await;

    // A fresh copy, synced from the server, agrees.
    let fresh = Dav::new(&user).await;
    let occ = fresh.with(|s| ops::list_events(s, from, to).unwrap());
    let got: Vec<(i64, String)> = occ.iter().filter(|o| o.title.starts_with("Team sync")).map(|o| (o.start, o.title.clone())).collect();
    let week = 7 * 86_400;
    let first = ts("20261102T100000Z");
    assert_eq!(
        got,
        vec![
            (first, "Team sync".to_string()),
            (first + week, "Team sync".to_string()),
            (first + 2 * week + 3600, "Team sync v2".to_string()),
            (first + 4 * week + 3600, "Team sync v2".to_string()),
            (first + 5 * week + 3600, "Team sync v2".to_string()),
        ]
    );
    let uids: std::collections::HashSet<i64> = occ.iter().filter(|o| o.title.starts_with("Team sync")).map(|o| o.event_id).collect();
    assert_eq!(uids.len(), 2);
}

/// d1032: contact group edits reach the server as CATEGORIES changes and nothing else.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore]
async fn nextcloud_contact_groups_round_trip() {
    if !enabled() {
        return;
    }
    let user = NcUser::new("groups").await;
    let book = user.contacts();
    user.put(&format!("{book}ann.vcf"), &vcard("grp-ann", "Alex Example", "alex.example@example.com")).await;
    user.put(&format!("{book}bob.vcf"), &vcard("grp-bob", "Sam Sample", "sam.sample@example.com")).await;
    let dav = Dav::new(&user).await;
    let all = dav.with(|s| ops::list_contacts(s, None, None).unwrap());
    let ids: Vec<i64> = all.iter().filter(|c| c.display_name == "Alex Example" || c.display_name == "Sam Sample").map(|c| c.id).collect();
    assert_eq!(ids.len(), 2);
    assert_eq!(dav.with(|s| ops::add_to_group(s, &ids, "Choir").unwrap()), 2);
    let on_server = |name: &'static str, needle: &'static str| {
        let user = &user;
        let book = book.clone();
        async move { user.get(&format!("{book}{name}.vcf")).await.1.contains(needle) }
    };
    wait_server(30, "CATEGORIES:Choir on both", || async { on_server("ann", "CATEGORIES:Choir").await && on_server("bob", "CATEGORIES:Choir").await }).await;
    assert_eq!(dav.with(|s| ops::rename_contact_group(s, "choir", "Singers").unwrap()), 2);
    wait_server(30, "renamed", || async { on_server("ann", "CATEGORIES:Singers").await && on_server("bob", "CATEGORIES:Singers").await }).await;
    assert_eq!(dav.with(|s| ops::delete_contact_group(s, "Singers").unwrap()), 2);
    wait_server(30, "group gone", || async { !on_server("ann", "CATEGORIES").await && !on_server("bob", "CATEGORIES").await }).await;
    let body = user.get(&format!("{book}ann.vcf")).await.1;
    assert!(body.contains("X-CUSTOM:keep me") && body.contains("EMAIL;TYPE=WORK:alex.example@example.com"), "{body}");
}

// ------------------------------------------------- meetings OtherLook organises

/// A GreenMail mail account (SMTP 3025, IMAP 3143, no TLS, any password).
fn greenmail_account(email: &str, display_name: &str) -> AccountInput {
    AccountInput {
        name: "GreenMail".into(),
        email: email.into(),
        display_name: display_name.into(),
        username: email.into(),
        imap_host: "localhost".into(),
        imap_port: 3143,
        imap_security: Security::None,
        smtp_host: "localhost".into(),
        smtp_port: 3025,
        smtp_security: Security::None,
        smtp_auth: SmtpAuth::SameAsIncoming,
        smtp_username: String::new(),
        accept_invalid_certs: false,
        color: None,
    }
}

/// Every message in an address's GreenMail Inbox, whole, oldest first.
async fn inbox_of(addr: &str) -> Vec<String> {
    use futures::TryStreamExt;
    let mut s = GREENMAIL.login(addr).await;
    let exists = match s.select("INBOX").await {
        Ok(mb) => mb.exists,
        Err(_) => 0,
    };
    let mut out = Vec::new();
    if exists > 0 {
        let fetches: Vec<_> = s.uid_fetch("1:*", "BODY.PEEK[]").await.unwrap().try_collect().await.unwrap();
        let mut rows: Vec<(u32, String)> =
            fetches.iter().filter_map(|f| Some((f.uid?, String::from_utf8_lossy(f.body()?).to_string()))).collect();
        rows.sort_by_key(|(u, _)| *u);
        out = rows.into_iter().map(|(_, b)| b).collect();
    }
    let _ = s.logout().await;
    out
}

/// The iTIP object in a message, as the attendee's mail program would find it.
fn itip_of(raw: &str) -> String {
    mime::calendar_part(raw.as_bytes()).expect("a calendar part")
}

/// The organiser: a Nextcloud user whose Nextcloud email is the organiser's address (so the
/// server takes them for the organiser: the case where it would mail attendees), OtherLook
/// with that Nextcloud account, and a GreenMail mail account for that address.
struct Organiser {
    user: NcUser,
    dav: Dav,
    email: String,
    account: i64,
}

impl Organiser {
    async fn new(tag: &str) -> Organiser {
        let user = NcUser::new(tag).await;
        let email = user.set_email();
        let dav = Dav::new(&user).await;
        let account = dav.fx.engine.add_account(greenmail_account(&email, "Oli Example"), "x".into()).await.unwrap().id;
        Organiser { user, dav, email, account }
    }

    /// A meeting in the Personal calendar; `people` are (email, optional).
    fn meeting(&self, title: &str, start: i64, people: &[(&str, bool)], rrule: Option<Repeat>) -> Event {
        Event {
            id: None,
            collection_id: self.dav.collection("Personal").id,
            uid: String::new(),
            recurrence_id: None,
            title: title.into(),
            location: "Example Room".into(),
            description: "Sample notes.".into(),
            start,
            end: start + 3600,
            all_day: false,
            timezone: Some("Europe/London".into()),
            repeat: rrule,
            reminders: vec![15],
            extra_reminders: None,
            show_as: "busy".into(),
            attendees: people
                .iter()
                .map(|(e, opt)| Attendee {
                    name: Some(e.split('-').next().unwrap().to_string()),
                    email: e.to_string(),
                    status: AttendeeStatus::NeedsAction,
                    role: if *opt { "OPT-PARTICIPANT" } else { "REQ-PARTICIPANT" }.into(),
                })
                .collect(),
            organizer: None,
        }
    }

    fn event(&self, id: i64, rid: Option<i64>) -> Event {
        self.dav.with(|s| ops::get_event(s, id, rid).unwrap())
    }

    /// The meeting as the server has it (unfolded), if it does.
    async fn server_copy(&self, uid: &str) -> Option<String> {
        self.user.find(&self.user.calendar("personal"), uid).await.map(|(_, b)| b.replace("\r\n ", ""))
    }

    /// Syncs until the server's copy of the meeting passes `ok`, and returns it (a sync
    /// already under way can finish before the latest change is pushed).
    async fn server_copy_when(&mut self, uid: &str, what: &str, ok: impl Fn(Option<&str>) -> bool) -> Option<String> {
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            self.dav.sync().await;
            let copy = self.server_copy(uid).await;
            if ok(copy.as_deref()) {
                return copy;
            }
            assert!(Instant::now() < deadline, "timed out waiting for the server's copy: {what}: {copy:?}");
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }
}

/// Waits until each address has `n` messages, then a few seconds more, and checks it still
/// has exactly `n` (nothing late from Nextcloud) and that every one came from `from`.
async fn exactly(counts: &[(&str, usize)], from: &str) {
    for (addr, n) in counts {
        let (addr, n) = (addr.to_string(), *n);
        wait_server(60, &format!("{n} message(s) for {addr}"), || {
            let addr = addr.clone();
            async move { inbox_of(&addr).await.len() >= n }
        })
        .await;
    }
    tokio::time::sleep(Duration::from_secs(6)).await;
    for (addr, n) in counts {
        let mails = inbox_of(addr).await;
        let subjects: Vec<String> = mails.iter().map(|m| m.lines().find(|l| l.starts_with("Subject:")).unwrap_or("").to_string()).collect();
        assert_eq!(mails.len(), *n, "{addr}: {subjects:?}");
        for m in &mails {
            let from_line = m.lines().find(|l| l.starts_with("From:")).unwrap_or("");
            assert!(from_line.contains(from), "{addr} got mail that didn't come from OtherLook: {from_line}");
        }
    }
}

/// OtherLook as a meeting's organiser: a new meeting, a new time, and an attendee swapped
/// each mail every attendee exactly once, from the organiser's account and never from
/// Nextcloud (whose mail goes to GreenMail too, so anything it sent would show), and the
/// stored meeting says what was sent.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore]
async fn nextcloud_meeting_invitations_come_from_otherlook_only() {
    if !enabled() {
        return;
    }
    let _mail = NcMailToGreenMail::new();
    let mut org = Organiser::new("mto").await;
    let tag = short_id();
    let (alex, sam, casey) = (format!("alex-{tag}@otherlook.test"), format!("sam-{tag}@otherlook.test"), format!("casey-{tag}@otherlook.test"));
    let start = future_hour(30);
    let title = format!("Sample meeting {tag}");

    // New meeting: Alex required, Sam optional.
    let ev = org.meeting(&title, start, &[(&alex, false), (&sam, true)], None);
    let sent = org.dav.fx.engine.send_meeting(ev, org.account, EditScope::Series, MeetingNotify::All).await.unwrap();
    assert_eq!(sent.invited, vec![alex.clone(), sam.clone()]);
    let id = sent.event_id;
    let uid = org.event(id, None).uid;
    exactly(&[(&alex, 1), (&sam, 1)], &org.email).await;
    let first = &inbox_of(&alex).await[0];
    assert!(first.contains(&format!("Subject: Invitation: {title}")), "{first}");
    assert!(first.contains("text/calendar; charset=utf-8; method=REQUEST"), "{first}");
    assert!(first.contains("invite.ics") && first.contains("text/html"), "{first}");
    assert!(first.contains(&format!("To: alex <{alex}>")) && first.contains(&format!("Cc: sam <{sam}>")), "{first}");
    // Alex's mail program can read it as an invitation to her, from the organiser.
    let ics = itip_of(first);
    let inv = ical::parse_invitation(&ics, std::slice::from_ref(&alex)).unwrap();
    assert_eq!((inv.method.as_str(), inv.can_reply, inv.my_status), ("REQUEST", true, Some(AttendeeStatus::NeedsAction)));
    assert_eq!(inv.event.organizer.as_ref().unwrap().email, org.email);
    assert_eq!(ical::sequence(&ics), 0);
    // The server's copy has them all, the organiser accepted.
    let copy = org.server_copy_when(&uid, "pushed", |c| c.is_some_and(|c| c.contains(&alex) && c.contains(&sam))).await.unwrap();
    assert!(copy.contains(&format!("mailto:{}", org.email)) && copy.contains(&alex) && copy.contains(&sam), "{copy}");
    let stored = org.event(id, None);
    assert_eq!(stored.attendees.iter().find(|a| a.email == org.email).unwrap().status, AttendeeStatus::Accepted);

    // Two hours later: an update (SEQUENCE 1) to both.
    let mut ev = org.event(id, None);
    ev.start += 7200;
    ev.end += 7200;
    org.dav.fx.engine.send_meeting(ev, org.account, EditScope::Series, MeetingNotify::All).await.unwrap();
    exactly(&[(&alex, 2), (&sam, 2)], &org.email).await;
    let update = &inbox_of(&sam).await[1];
    assert!(update.contains(&format!("Subject: Updated invitation: {title}")), "{update}");
    let ics = itip_of(update);
    assert_eq!(ical::sequence(&ics), 1);
    assert_eq!(ical::parse_invitation(&ics, std::slice::from_ref(&sam)).unwrap().event.start, start + 7200);
    org.server_copy_when(&uid, "the update", |c| c.is_some_and(|c| c.contains("SEQUENCE:1"))).await;

    // Sam off, Casey on: Alex and Casey get the invitation, Sam a cancellation.
    let mut ev = org.event(id, None);
    ev.attendees.retain(|a| a.email != sam && a.email != org.email);
    ev.attendees.push(Attendee { name: Some("Casey".into()), email: casey.clone(), status: AttendeeStatus::NeedsAction, role: "REQ-PARTICIPANT".into() });
    let sent = org.dav.fx.engine.send_meeting(ev, org.account, EditScope::Series, MeetingNotify::All).await.unwrap();
    assert_eq!((sent.invited.len(), sent.cancelled.clone()), (2, vec![sam.clone()]));
    exactly(&[(&alex, 3), (&sam, 3), (&casey, 1)], &org.email).await;
    let cancel = itip_of(&inbox_of(&sam).await[2]);
    assert!(cancel.contains("METHOD:CANCEL") && cancel.contains("STATUS:CANCELLED") && cancel.contains(&sam) && !cancel.contains(&alex), "{cancel}");
    assert_eq!(ical::sequence(&cancel), 2);
    let ics = itip_of(&inbox_of(&casey).await[0]);
    assert_eq!(ical::parse_invitation(&ics, std::slice::from_ref(&casey)).unwrap().my_status, Some(AttendeeStatus::NeedsAction));
    org.server_copy_when(&uid, "Casey in, Sam out", |c| c.is_some_and(|c| c.contains(&casey) && !c.contains(&sam))).await;
    // The organiser's own Inbox got nothing either.
    assert!(inbox_of(&org.email).await.is_empty());

    // Control: the same meeting changed with a plain PUT (no Schedule-Reply: F) does make
    // Nextcloud mail Alex, so its mail really would have shown up above.
    let (href, copy) = org.user.find(&org.user.calendar("personal"), &uid).await.unwrap();
    let changed = copy.replace("SEQUENCE:2", "SEQUENCE:3").replacen("END:VEVENT", "STATUS:TENTATIVE\r\nEND:VEVENT", 1);
    assert!(changed.contains("SEQUENCE:3"), "{copy}");
    let s = org.user.put(&href, &changed).await;
    assert!(s == 201 || s == 204, "control PUT: {s}");
    wait_server(60, "Nextcloud's own mail to Alex", || {
        let alex = alex.clone();
        async move { inbox_of(&alex).await.len() >= 4 }
    })
    .await;
    let theirs = &inbox_of(&alex).await[3];
    let from_line = theirs.lines().find(|l| l.starts_with("From:")).unwrap_or("");
    assert!(!from_line.contains(&org.email), "the control mail comes from Nextcloud: {from_line}");
}

/// Cancelling one occurrence, then the whole series, of a weekly meeting OtherLook
/// organises: each time Alex gets exactly one METHOD:CANCEL from the organiser (with the
/// occurrence's RECURRENCE-ID the first time), and the calendar follows (an EXDATE, then
/// gone from the server). Nextcloud sends nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore]
async fn nextcloud_meeting_cancel_occurrence_and_series() {
    if !enabled() {
        return;
    }
    let _mail = NcMailToGreenMail::new();
    let mut org = Organiser::new("mtc").await;
    let alex = format!("alex-{}@otherlook.test", short_id());
    let start = future_hour(30);
    let weekly = Repeat { freq: RepeatFreq::Weekly, interval: 1, by_day: Vec::new(), until: None, count: Some(4), raw_rule: None, custom_dates: vec![] };
    let ev = org.meeting("Sample weekly meeting", start, &[(&alex, false)], Some(weekly));
    let id = org.dav.fx.engine.send_meeting(ev, org.account, EditScope::Series, MeetingNotify::All).await.unwrap().event_id;
    let uid = org.event(id, None).uid;
    exactly(&[(&alex, 1)], &org.email).await;
    org.server_copy_when(&uid, "pushed", |c| c.is_some()).await;

    // The second occurrence.
    let second = start + 7 * 86_400;
    org.dav.fx.engine.cancel_meeting(id, Some(second), EditScope::ThisOccurrence, true).await.unwrap();
    exactly(&[(&alex, 2)], &org.email).await;
    let mail = &inbox_of(&alex).await[1];
    assert!(mail.contains("Subject: Cancelled: Sample weekly meeting"), "{mail}");
    let cancel = itip_of(mail);
    assert!(cancel.contains("METHOD:CANCEL") && cancel.contains("STATUS:CANCELLED") && cancel.contains("RECURRENCE-ID"), "{cancel}");
    // Alex's calendar program would take it as a cancellation of that one occurrence.
    let inv = ical::parse_invitation(&cancel, std::slice::from_ref(&alex)).unwrap();
    assert_eq!((inv.method.as_str(), inv.event.recurrence_id), ("CANCEL", Some(second)));
    assert!(ical::is_single_occurrence(&cancel));
    assert_eq!(ical::sequence(&cancel), 1);
    org.server_copy_when(&uid, "the EXDATE", |c| c.is_some_and(|c| c.contains("EXDATE"))).await;
    let left = org.dav.with(|s| ops::list_events(s, start - 3600, start + 30 * 86_400).unwrap());
    assert_eq!(left.iter().filter(|o| o.event_id == id).count(), 3);

    // The series.
    org.dav.fx.engine.cancel_meeting(id, None, EditScope::Series, true).await.unwrap();
    exactly(&[(&alex, 3)], &org.email).await;
    let cancel = itip_of(&inbox_of(&alex).await[2]);
    assert!(cancel.contains("METHOD:CANCEL") && !cancel.contains("RECURRENCE-ID"), "{cancel}");
    assert_eq!(ical::sequence(&cancel), 2);
    org.server_copy_when(&uid, "gone", |c| c.is_none()).await;
    assert!(org.dav.with(|s| ops::event_id_for_uid(s, &uid).unwrap()).is_none());
}

/// Puts a message straight into an address's GreenMail Inbox (as if it had been delivered).
async fn deliver_raw(addr: &str, raw: &[u8]) {
    let mut s = GREENMAIL.login(addr).await;
    s.append("INBOX", None, None, raw).await.unwrap();
    let _ = s.logout().await;
}

/// An attendee's answer to the invitation `invite` (the email they got), as their mail
/// program sends it, but with `from` as the sender: OtherLook's own iTIP REPLY builder.
fn reply_mail(invite: &str, attendee: &str, from: &str, organiser: &str, status: AttendeeStatus) -> Vec<u8> {
    let ics = ical::reply(&itip_of(invite), attendee, status).unwrap();
    let from = Address { name: Some("Sample Replier".into()), email: from.into() };
    let to = Address { name: None, email: organiser.into() };
    mime::build_calendar_reply(&from, &to, &format!("Response from {attendee}"), "Answered.\r\n", &ics, None).unwrap()
}

/// An attendee's response arriving in the organiser's Inbox updates the meeting's
/// tracking: automatically (the default), or with "Update tracking" when that's turned off;
/// pushed to the server quietly. A response sent by someone other than the attendee it
/// answers for is shown with the reason and never recorded.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore]
async fn nextcloud_meeting_replies_update_tracking() {
    if !enabled() {
        return;
    }
    let _mail = NcMailToGreenMail::new();
    let mut org = Organiser::new("mtr").await;
    let tag = short_id();
    let (alex, sam) = (format!("alex-{tag}@otherlook.test"), format!("sam-{tag}@otherlook.test"));
    let ev = org.meeting("Sample review", future_hour(30), &[(&alex, false), (&sam, false)], None);
    let id = org.dav.fx.engine.send_meeting(ev, org.account, EditScope::Series, MeetingNotify::All).await.unwrap().event_id;
    let uid = org.event(id, None).uid;
    exactly(&[(&alex, 1), (&sam, 1)], &org.email).await;
    let (alex_invite, sam_invite) = (inbox_of(&alex).await.remove(0), inbox_of(&sam).await.remove(0));
    let status = |org: &Organiser, who: &str| org.event(id, None).attendees.into_iter().find(|a| a.email == who).unwrap().status;
    let inbox = org.dav.fx.role(org.account, FolderRole::Inbox).unwrap().id;
    let message = |org: &Organiser, subject: &str| {
        org.dav.fx.messages(inbox).into_iter().find(|m| m.subject == subject).unwrap_or_else(|| panic!("no message {subject}")).id
    };

    // Alex accepts: tracked as it arrives, and the server copy says so.
    deliver_raw(&org.email, &reply_mail(&alex_invite, &alex, &alex, &org.email, AttendeeStatus::Accepted)).await;
    org.dav.fx.sync(org.account).await;
    assert_eq!(status(&org, &alex), AttendeeStatus::Accepted);
    let m = message(&org, &format!("Response from {alex}"));
    let shown = org.dav.with(|s| meetings::meeting_reply_for_message(s, m).unwrap().unwrap());
    assert_eq!((shown.event_id, shown.tracked, shown.problem.clone()), (Some(id), true, None));
    let answered = |who: &str, status: &str, c: Option<&str>| {
        c.and_then(|c| c.lines().find(|l| l.starts_with("ATTENDEE") && l.contains(who)).map(|l| l.contains(&format!("PARTSTAT={status}"))))
            .unwrap_or(false)
    };
    org.server_copy_when(&uid, "Alex accepted", |c| answered(&alex, "ACCEPTED", c)).await;

    // Spoofer answers for Sam: shown with the reason, not recorded.
    deliver_raw(&org.email, &reply_mail(&sam_invite, &sam, &format!("spoofer-{tag}@example.org"), &org.email, AttendeeStatus::Declined)).await;
    org.dav.fx.sync(org.account).await;
    let spoof = message(&org, &format!("Response from {sam}"));
    let shown = org.dav.with(|s| meetings::meeting_reply_for_message(s, spoof).unwrap().unwrap());
    assert!(shown.problem.as_deref().is_some_and(|p| p.contains("wasn't sent from the address")), "{shown:?}");
    assert!(org.dav.with(|s| meetings::track_meeting_reply(s, spoof)).is_err());
    assert_eq!(status(&org, &sam), AttendeeStatus::NeedsAction);

    // Automatic tracking off: Sam's own answer waits for "Update tracking".
    org.dav.with(|s| s.set_setting(meetings::AUTO_TRACK_REPLIES_SETTING, "false").unwrap());
    let tentative = reply_mail(&sam_invite, &sam, &sam, &org.email, AttendeeStatus::Tentative);
    let tentative = String::from_utf8(tentative).unwrap().replacen(&format!("Subject: Response from {sam}"), "Subject: Sample tentative reply", 1);
    deliver_raw(&org.email, tentative.as_bytes()).await;
    org.dav.fx.sync(org.account).await;
    let m = message(&org, "Sample tentative reply");
    assert_eq!(status(&org, &sam), AttendeeStatus::NeedsAction);
    let shown = org.dav.with(|s| meetings::meeting_reply_for_message(s, m).unwrap().unwrap());
    assert_eq!((shown.tracked, shown.problem.clone(), shown.attendee.status), (false, None, AttendeeStatus::Tentative));
    let done = org.dav.with(|s| meetings::track_meeting_reply(s, m).unwrap());
    assert!(done.tracked);
    assert_eq!(status(&org, &sam), AttendeeStatus::Tentative);
    org.server_copy_when(&uid, "Sam tentative", |c| answered(&sam, "TENTATIVE", c)).await;

    // Tracking mailed nobody: still one message each.
    exactly(&[(&alex, 1), (&sam, 1)], &org.email).await;
}
