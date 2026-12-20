//! Updates through tauri-plugin-updater. `check_for_update` asks the Otherworld Web Services
//! update feed for a newer release, downloads it into memory and checks its signature against
//! the public key in tauri.conf.json. Nothing that failed the check is ever kept, and the
//! plugin checks the signature again just before it installs, so a download cut short (a
//! crash, a kill, a dropped connection) can never be installed: there is no half-file on disk
//! to pick up, only bytes in this process that are gone when it is.
//!
//! What happens next depends on the `updates.mode` setting ([`UpdateMode`]):
//!
//! - **auto** (the default, Windows): the update installs on its own, with the installer's
//!   quiet mode (`/S`, no window; the per-user install needs no UAC prompt). It installs when
//!   the user quits OtherLook (`on_exit_requested`, `on_exit`), without starting it again,
//!   or when OtherLook has been left alone long enough that a restart goes unnoticed
//!   ([`idle_install`], checked every few minutes), and then comes back where the user was.
//!   On Windows a locked session counts as away after [`LOCK_SECS`] (`session_win` watches
//!   for locks, unlocks and resumes from sleep), since people who never close OtherLook
//!   often lock the PC or let it sleep rather than leave it idle. File > Office Account also
//!   offers "Restart now", and an update still waiting after [`NUDGE_AFTER_SECS`] brings one
//!   gentle infobar that offers it ([`nudge_due`]).
//! - **ask**: the infobar offers "Restart to update", as before.
//! - **off**: no checks, unless the user asks for one.
//!
//! On other desktop systems "auto" behaves as "ask" ([`AUTO_INSTALL`]).
//!
//! **Relaunching.** The plugin only takes installer arguments when the updater is built, at
//! check time, so it can't choose per install whether OtherLook comes back. OtherLook turns its
//! restart off (`restart_after_install(false)`, so the installer never gets `/R`) and, for an
//! install that should come back, sets [`RELAUNCH_ENV`] in its own environment just before
//! starting the installer, which inherits it. `windows/hooks.nsh` (NSIS_HOOK_POSTINSTALL)
//! then starts OtherLook with [`RESTORED_ARG`]. Where to come back to ([`Restore`]: whether the
//! window was minimised, and the module and folder the UI reported) is kept in the database, so
//! nothing about it travels on a command line. An install on quit leaves the variable unset.
//!
//! **Failures.** Every install OtherLook starts is recorded first ([`Attempt`]). If the
//! installer can't be started, OtherLook logs it and carries on. If it started but OtherLook is
//! still the old version on the next start, that is logged once. Either way automatic installs
//! wait a day ([`RETRY_SECS`]) before trying again. When the new version starts, the record
//! gives the UI its one-off "OtherLook was updated" infobar, with the release notes.
//!
//! **Endpoints.** They are set here at run time ([`endpoints`]) rather than taken from
//! tauri.conf.json as they stand, so the update channel can be added: the feed, with
//! `?channel=beta` when the `updates.channel` setting is "beta". The old static otherworld.dev
//! feed that 0.1.x listed as a fallback is retired. tauri.conf.json lists the feed too, for
//! reference; the config test below keeps them in step.
//!
//! Every check sends `X-Install-Id`, a random UUID made the first time a database checks for
//! updates and kept in its settings (`updates.installId`). It lets the feed count installs and
//! stage rollouts; it's never tied to an account, an address or anything else.
//!
//! Debug builds also honour `OTHERLOOK_UPDATE_ENDPOINT`, a test-only override of the endpoints
//! (it may be plain http there), so a test build can be pointed at a local server. Release
//! builds ignore it.

// Mobile builds have no updater, so most of this goes unused there.
#![cfg_attr(mobile, allow(dead_code))]

use std::sync::atomic::{AtomicUsize, Ordering};

use otherlook_engine::{OutboxItem, OutboxStatus};
use serde::{Deserialize, Serialize};

/// The test-only endpoint override (debug builds).
pub const ENDPOINT_ENV: &str = "OTHERLOOK_UPDATE_ENDPOINT";

/// The Otherworld Web Services update feed. The updater fills in the placeholders.
pub const FEED_URL: &str = "https://api.otherworld.dev/v1/updates/otherlook/{{target}}/{{arch}}/{{current_version}}";

/// Settings key for the update channel: "beta", or anything else (normally "stable").
pub const CHANNEL_KEY: &str = "updates.channel";

/// Settings key for the random install id sent with update checks. The UI may not write it.
pub const INSTALL_ID_KEY: &str = "updates.installId";

/// The header the install id goes in.
pub const INSTALL_ID_HEADER: &str = "X-Install-Id";

/// Settings key for what to do about updates: "auto", "ask" or "off" ([`UpdateMode`]).
pub const MODE_KEY: &str = "updates.mode";

/// The older on/off setting ("false" turned the checks off), read while `updates.mode` isn't
/// set. The UI still writes it alongside the mode, so an older build keeps "Don't check".
pub const LEGACY_AUTO_KEY: &str = "updates.auto";

/// The last install OtherLook started, as JSON ([`Attempt`]). Managed by OtherLook.
pub const ATTEMPT_KEY: &str = "updates.attempt";

/// Where to come back to after an install that relaunches, as JSON ([`Restore`]). Managed
/// by OtherLook.
pub const RESTORE_KEY: &str = "updates.restore";

/// The argument hooks.nsh starts OtherLook with after an update that should come back.
pub const RESTORED_ARG: &str = "--restored-after-update";

/// Set to "1" in OtherLook's environment just before an install that should come back; the
/// installer inherits it and hooks.nsh relaunches OtherLook. Keep in step with hooks.nsh.
pub const RELAUNCH_ENV: &str = "OTHERLOOK_UPDATE_RELAUNCH";

/// No input for this long (to OtherLook, and on Windows to the whole session) before an
/// update installs while OtherLook is open.
pub const IDLE_SECS: u64 = 20 * 60;

/// An idle install waits if a Send Later message is due within this many seconds.
pub const SEND_MARGIN_SECS: i64 = 5 * 60;

/// Automatic installs wait this long after the last one OtherLook started.
pub const RETRY_SECS: i64 = 24 * 60 * 60;

/// How often an open OtherLook looks at whether it can install.
pub const IDLE_CHECK_EVERY_SECS: u64 = 5 * 60;

/// A session locked this long counts as away, and an update may install.
pub const LOCK_SECS: u64 = 2 * 60;

/// How often OtherLook checks for updates (the UI's timer). After an unlock or a resume
/// from sleep, a check runs if the last one was longer ago than this ([`check_due`]).
pub const CHECK_EVERY_SECS: i64 = 4 * 60 * 60;

/// An update waiting this long without installing brings the "Restart now" infobar, and
/// "Later" hides it for this long again.
pub const NUDGE_AFTER_SECS: i64 = 3 * 24 * 60 * 60;

/// Since when this version has had an update waiting, as JSON ([`PendingSince`]). Managed
/// by OtherLook.
pub const PENDING_KEY: &str = "updates.pendingSince";

/// When the "Restart now" infobar was last shown or put off ("Later"), in Unix seconds.
/// Managed by OtherLook.
pub const NUDGE_KEY: &str = "updates.nudgedAt";

/// Whether this build installs updates by itself ("auto"). Only the Windows installer has a
/// quiet per-user mode; elsewhere "auto" behaves as "ask".
pub const AUTO_INSTALL: bool = cfg!(windows);

/// Settings only OtherLook writes; the UI may not.
pub fn is_managed_setting(key: &str) -> bool {
    matches!(key, INSTALL_ID_KEY | ATTEMPT_KEY | RESTORE_KEY | PENDING_KEY | NUDGE_KEY)
}

/// Which releases this copy is offered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Channel {
    Stable,
    Beta,
}

impl Channel {
    /// The channel an `updates.channel` value means: only "beta" opts in.
    pub fn from_setting(value: Option<&str>) -> Channel {
        match value.map(|v| v.trim().to_ascii_lowercase()) {
            Some(v) if v == "beta" => Channel::Beta,
            _ => Channel::Stable,
        }
    }
}

/// What OtherLook does about updates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateMode {
    /// Check, download and install by itself (on quit or when idle). The default.
    Auto,
    /// Check and download, then offer "Restart to update".
    Ask,
    /// Don't check.
    Off,
}

impl UpdateMode {
    /// The mode from `updates.mode`, or for settings from before it existed, from
    /// `updates.auto`: "false" (checks turned off) is Off; on (or never set) is the new
    /// default, Auto, since that checkbox only ever chose whether to check.
    pub fn from_settings(mode: Option<&str>, legacy_auto: Option<&str>) -> UpdateMode {
        match mode.map(|m| m.trim().to_ascii_lowercase()).as_deref() {
            Some("auto") => UpdateMode::Auto,
            Some("ask") => UpdateMode::Ask,
            Some("off") => UpdateMode::Off,
            _ => match legacy_auto.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
                Some("false") => UpdateMode::Off,
                _ => UpdateMode::Auto,
            },
        }
    }

    /// This database's mode.
    pub fn read(store: &otherlook_engine::Store) -> UpdateMode {
        let mode = store.get_setting(MODE_KEY).ok().flatten();
        let legacy = store.get_setting(LEGACY_AUTO_KEY).ok().flatten();
        UpdateMode::from_settings(mode.as_deref(), legacy.as_deref())
    }
}

/// `url` with the channel query added (none for stable, the feed's default).
fn with_channel(url: &str, channel: Channel) -> String {
    match channel {
        Channel::Stable => url.to_string(),
        Channel::Beta => format!("{url}{}channel=beta", if url.contains('?') { '&' } else { '?' }),
    }
}

/// The endpoint to check: the feed with the channel added. A debug override replaces it.
fn endpoints(channel: Channel, override_url: Option<&str>) -> Vec<String> {
    match override_url {
        Some(url) => vec![with_channel(url, channel)],
        None => vec![with_channel(FEED_URL, channel)],
    }
}

/// A stored install id, if it is a well-formed UUID (normalised to lower-case hyphenated).
fn parse_install_id(value: &str) -> Option<String> {
    uuid::Uuid::parse_str(value.trim()).ok().filter(|u| !u.is_nil()).map(|u| u.hyphenated().to_string())
}

/// This database's install id: a random (v4) UUID made the first time it's asked for, or again
/// if the stored one is damaged. Kept per database, like the keychain scope, so a throwaway
/// database picked with `OTHERLOOK_DB` gets its own and never reports as the real copy.
pub fn install_id(store: &otherlook_engine::Store) -> otherlook_engine::Result<String> {
    if let Some(id) = store.get_setting(INSTALL_ID_KEY)?.as_deref().and_then(parse_install_id) {
        return Ok(id);
    }
    let id = uuid::Uuid::new_v4().hyphenated().to_string();
    store.set_setting(INSTALL_ID_KEY, &id)?;
    Ok(id)
}

/// A downloaded, signature-checked update waiting to install.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct UpdateInfo {
    pub version: String,
    pub current_version: String,
    pub notes: Option<String>,
    pub date: Option<String>,
}

/// The override endpoint, when one applies to this build.
#[cfg_attr(mobile, allow(dead_code))]
fn endpoint_override() -> Option<String> {
    if !cfg!(debug_assertions) {
        return None;
    }
    std::env::var(ENDPOINT_ENV).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

// ------------------------------------------------------------------ when to install

/// What the main window tells us about itself (`report_ui_state`, and "Restart now").
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UiReport {
    /// Where the user is (module, folder, calendar view), as the UI wants it back after a
    /// relaunch. Opaque here; at most [`MAX_VIEW_BYTES`] of JSON is kept.
    #[serde(default)]
    pub view: Option<serde_json::Value>,
    /// An appointment, contact or task editor is open in the main window.
    #[serde(default)]
    pub editor_open: bool,
    /// A dialog is open (the File page and menus don't count: they hold no unsaved input).
    #[serde(default)]
    pub modal_open: bool,
    /// Milliseconds since the last key, click, wheel or pointer movement in the main window.
    #[serde(default)]
    pub idle_ms: u64,
}

/// The most JSON of a reported view kept for the relaunch.
pub const MAX_VIEW_BYTES: usize = 4096;

/// Everything an install decision looks at, gathered fresh each time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallFacts {
    pub mode: UpdateMode,
    /// A downloaded, signature-checked update is waiting.
    pub pending: bool,
    /// Seconds since the last input to OtherLook's main window; `None` if it never reported.
    pub app_idle_secs: Option<u64>,
    /// Seconds since the last input anywhere in this session; `None` where that isn't known.
    pub system_idle_secs: Option<u64>,
    /// Open windows other than the main one: composers (unsent drafts).
    pub other_windows: usize,
    /// An appointment, contact or task editor is open in the main window.
    pub editor_open: bool,
    /// A dialog is open: in the page, or a native file dialog.
    pub modal_open: bool,
    /// A Send Later message is going out right now.
    pub outbox_sending: bool,
    /// Seconds until the next Send Later message is due (negative: overdue), if one is waiting.
    pub next_send_in_secs: Option<i64>,
    /// Seconds since OtherLook last started an install, if it ever did.
    pub last_attempt_secs_ago: Option<i64>,
    /// Windows is shutting down or logging off.
    pub session_ending: bool,
    /// Seconds the session has been locked; `None` while it isn't (or where that isn't known).
    pub session_locked_for: Option<u64>,
    /// Seconds since the user could last have come back: the session unlocked or the computer
    /// woke from sleep. `None` if neither has happened since OtherLook started.
    pub since_wake_secs: Option<u64>,
}

/// Why an install has to wait.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wait {
    NotAutomatic,
    NothingPending,
    TriedRecently,
    SessionEnding,
    NoReport,
    RecentInput,
    RecentSystemInput,
    RecentlyLocked,
    JustWoke,
    WindowOpen,
    EditorOpen,
    ModalOpen,
    Sending,
    SendDue,
}

impl Wait {
    /// For the log.
    pub fn reason(self) -> &'static str {
        match self {
            Wait::NotAutomatic => "updates aren't set to install automatically",
            Wait::NothingPending => "no update is waiting",
            Wait::TriedRecently => "an install was tried in the last day",
            Wait::SessionEnding => "Windows is shutting down",
            Wait::NoReport => "the main window hasn't reported its state",
            Wait::RecentInput => "OtherLook was used recently",
            Wait::RecentSystemInput => "the computer was used recently",
            Wait::RecentlyLocked => "the session was locked only a moment ago",
            Wait::JustWoke => "the computer was unlocked or woke from sleep only a moment ago",
            Wait::WindowOpen => "a message window is open",
            Wait::EditorOpen => "an editor is open",
            Wait::ModalOpen => "a dialog is open",
            Wait::Sending => "a message is being sent",
            Wait::SendDue => "a Send Later message is due soon",
        }
    }

    /// For "Restart now", when it can't go ahead.
    pub fn message(self) -> String {
        match self {
            Wait::NothingPending => "There's no downloaded update to install. Check for updates first.".into(),
            Wait::WindowOpen => {
                "Close the messages you're writing first, so nothing is lost, then choose Restart now again.".into()
            }
            Wait::EditorOpen => "Close the open appointment, contact or task first, then choose Restart now again.".into(),
            Wait::Sending => "A message is being sent. Try again in a moment.".into(),
            other => format!("The update can't install now: {}.", other.reason()),
        }
    }
}

/// Whether enough time has passed since the last install OtherLook started. A record from
/// the future (the clock went back) doesn't block forever.
pub fn retry_allowed(last_attempt_secs_ago: Option<i64>) -> bool {
    last_attempt_secs_ago.is_none_or(|ago| !(0..RETRY_SECS).contains(&ago))
}

/// Whether to install now, while OtherLook is open and the user is away, then relaunch it.
/// Every condition must hold: automatic mode with an update waiting and no install tried in
/// the last day; the user away, which is either
///
/// - the session locked for [`LOCK_SECS`] (the session's idle time is ignored then: the
///   lock screen's own input, such as a nudged mouse, Hello's camera or the display waking,
///   resets it, and nobody can use OtherLook through a locked screen), or
/// - no input for [`IDLE_SECS`] to OtherLook (and to the session, where that's known),
///
/// and either way no unlock or wake from sleep for as long, so a timer that ran on through
/// a sleep can't fire just as the user comes back; no composer, editor or dialog open;
/// nothing sending and no Send Later message due within [`SEND_MARGIN_SECS`].
pub fn idle_install(f: &InstallFacts) -> Result<(), Wait> {
    if f.mode != UpdateMode::Auto {
        return Err(Wait::NotAutomatic);
    }
    if !f.pending {
        return Err(Wait::NothingPending);
    }
    if !retry_allowed(f.last_attempt_secs_ago) {
        return Err(Wait::TriedRecently);
    }
    if f.session_ending {
        return Err(Wait::SessionEnding);
    }
    let Some(app_idle) = f.app_idle_secs else {
        return Err(Wait::NoReport);
    };
    let away_for = match f.session_locked_for {
        Some(locked) => {
            if locked < LOCK_SECS {
                return Err(Wait::RecentlyLocked);
            }
            LOCK_SECS
        }
        None => {
            if app_idle < IDLE_SECS {
                return Err(Wait::RecentInput);
            }
            if f.system_idle_secs.is_some_and(|s| s < IDLE_SECS) {
                return Err(Wait::RecentSystemInput);
            }
            IDLE_SECS
        }
    };
    if f.since_wake_secs.is_some_and(|s| s < away_for) {
        return Err(Wait::JustWoke);
    }
    if f.other_windows > 0 {
        return Err(Wait::WindowOpen);
    }
    if f.editor_open {
        return Err(Wait::EditorOpen);
    }
    if f.modal_open {
        return Err(Wait::ModalOpen);
    }
    if f.outbox_sending {
        return Err(Wait::Sending);
    }
    if f.next_send_in_secs.is_some_and(|s| s <= SEND_MARGIN_SECS) {
        return Err(Wait::SendDue);
    }
    Ok(())
}

/// Whether "Restart now" (or "Restart to update") can go ahead: the user asked, so the idle,
/// mode and once-a-day rules don't apply (and the File page they clicked in is open), but
/// unsent work still comes first.
pub fn manual_install(f: &InstallFacts) -> Result<(), Wait> {
    if !f.pending {
        return Err(Wait::NothingPending);
    }
    if f.session_ending {
        return Err(Wait::SessionEnding);
    }
    if f.other_windows > 0 {
        return Err(Wait::WindowOpen);
    }
    if f.editor_open {
        return Err(Wait::EditorOpen);
    }
    if f.outbox_sending {
        return Err(Wait::Sending);
    }
    Ok(())
}

/// Whether to install as OtherLook quits (the user closed it, so it isn't relaunched).
/// Composers and editors are closed by then, and anything still to send waits for the next
/// start either way.
pub fn quit_install(f: &InstallFacts) -> Result<(), Wait> {
    if f.mode != UpdateMode::Auto {
        return Err(Wait::NotAutomatic);
    }
    if !f.pending {
        return Err(Wait::NothingPending);
    }
    if !retry_allowed(f.last_attempt_secs_ago) {
        return Err(Wait::TriedRecently);
    }
    if f.session_ending {
        return Err(Wait::SessionEnding);
    }
    Ok(())
}

/// Whether the Outbox is sending now, and in how many seconds (from `now`) the next waiting
/// message is due. Failed, unconfirmed and held messages never go by themselves.
pub fn outbox_facts(items: &[OutboxItem], now: i64) -> (bool, Option<i64>) {
    let sending = items.iter().any(|i| i.status == OutboxStatus::Sending);
    let next = items
        .iter()
        .filter(|i| i.status == OutboxStatus::Scheduled)
        .map(|i| i.next_attempt.unwrap_or(i.send_at).max(i.send_at) - now)
        .min();
    (sending, next)
}

// ------------------------------------------------------------- locks and sleep

/// Something the session watch saw (`session_win`), or the debug hook simulated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SessionEvent {
    Lock,
    Unlock,
    Suspend,
    Resume,
}

/// Whether the session is locked, and when the user could last have come back, on a
/// monotonic clock in seconds that the caller supplies. Every event moves `generation` on,
/// so a lock timer started before it can tell that it's stale.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Session {
    locked_at: Option<u64>,
    woke_at: Option<u64>,
    generation: u64,
}

impl Session {
    /// Applies an event seen at `now`. Returns true when a new lock timer should start: the
    /// session is locked and any older timer is now stale.
    pub fn apply(&mut self, event: SessionEvent, now: u64) -> bool {
        match event {
            SessionEvent::Lock => {
                // A repeated lock keeps the first one's time, and its timer.
                if self.locked_at.is_some() {
                    return false;
                }
                self.locked_at = Some(now);
            }
            SessionEvent::Unlock => {
                self.locked_at = None;
                self.woke_at = Some(now);
            }
            // Going to sleep: whatever is waiting is stale once it wakes.
            SessionEvent::Suspend => {}
            SessionEvent::Resume => self.woke_at = Some(now),
        }
        self.generation += 1;
        self.locked_at.is_some() && event != SessionEvent::Suspend
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn locked_for(&self, now: u64) -> Option<u64> {
        self.locked_at.map(|t| now.saturating_sub(t))
    }

    pub fn since_wake(&self, now: u64) -> Option<u64> {
        self.woke_at.map(|t| now.saturating_sub(t))
    }
}

/// Whether to run a check now that the user may be back (an unlock, a resume): updates are
/// checked, nothing is waiting already, and the last check (if any) was longer ago than
/// [`CHECK_EVERY_SECS`], as after a long sleep. A check "in the future" (the clock went
/// back) doesn't hold it up.
pub fn check_due(mode: UpdateMode, pending: bool, last_check_secs_ago: Option<i64>) -> bool {
    mode != UpdateMode::Off
        && !pending
        && last_check_secs_ago.is_none_or(|ago| !(0..=CHECK_EVERY_SECS).contains(&ago))
}

// ------------------------------------------------------------- the nudge

/// Since when the running version has had an update waiting (settings key [`PENDING_KEY`]).
/// Kept per running version rather than per update, so a newer release arriving on top of
/// one that never installed doesn't start the wait again.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PendingSince {
    /// The version that was running.
    pub from: String,
    /// Unix seconds.
    pub since: i64,
}

/// The record to keep once an update has downloaded: the stored one if it's for this
/// version (and not from the future), otherwise a new one from `now`.
pub fn pending_since(stored: Option<PendingSince>, running: &str, now: i64) -> PendingSince {
    stored
        .filter(|p| p.from == running && p.since <= now)
        .unwrap_or_else(|| PendingSince { from: running.into(), since: now })
}

/// Whether to show "An OtherLook update is ready" with "Restart now": only in automatic mode
/// where updates install by themselves, once an update has waited [`NUDGE_AFTER_SECS`], and
/// then no more than once every [`NUDGE_AFTER_SECS`] (showing it, or "Later", starts the wait
/// again). A record "in the future" (the clock went back) doesn't hold it up for ever.
pub fn nudge_due(
    mode: UpdateMode,
    auto_install: bool,
    pending_for_secs: Option<i64>,
    nudged_secs_ago: Option<i64>,
) -> bool {
    mode == UpdateMode::Auto
        && auto_install
        && pending_for_secs.is_some_and(|p| p >= NUDGE_AFTER_SECS)
        && nudged_secs_ago.is_none_or(|ago| !(0..NUDGE_AFTER_SECS).contains(&ago))
}

// ------------------------------------------------------------- install records

/// An install OtherLook started (settings key [`ATTEMPT_KEY`]).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Attempt {
    /// The version being installed.
    pub version: String,
    /// The version that was running.
    pub from: String,
    /// Its release notes, for the "updated" infobar.
    #[serde(default)]
    pub notes: Option<String>,
    /// Unix seconds.
    pub at: i64,
    /// A failure has been logged, so it's logged only once.
    #[serde(default)]
    pub failure_logged: bool,
}

/// What the last recorded install means for the version now running.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// It worked: this is the new version. Show the "updated" infobar once.
    Updated { version: String, notes: Option<String> },
    /// It didn't: this is still the version it started from.
    Failed,
    /// Nothing to say (no record, or another version was installed by hand since).
    Nothing,
}

pub fn outcome(attempt: Option<&Attempt>, running: &str) -> Outcome {
    match attempt {
        Some(a) if a.version == running => Outcome::Updated { version: a.version.clone(), notes: a.notes.clone() },
        Some(a) if a.from == running => Outcome::Failed,
        _ => Outcome::Nothing,
    }
}

/// Where to come back to after an install that relaunches (settings key [`RESTORE_KEY`]).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Restore {
    #[serde(default)]
    pub minimised: bool,
    #[serde(default)]
    pub view: Option<serde_json::Value>,
}

/// The restore record to use at start: only when the installer started OtherLook with
/// [`RESTORED_ARG`], and only a readable one.
pub fn restore_for_launch(raw: Option<&str>, relaunched: bool) -> Option<Restore> {
    if !relaunched {
        return None;
    }
    raw.and_then(|r| serde_json::from_str(r).ok())
}

/// A reported view, if it's an object small enough to keep.
pub fn keep_view(view: Option<serde_json::Value>) -> Option<serde_json::Value> {
    view.filter(|v| v.is_object() && v.to_string().len() <= MAX_VIEW_BYTES)
}

/// What the UI learns once at start (`update_launch_info`).
#[derive(Debug, Clone, Default, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct LaunchInfo {
    /// The update that just installed, for the one-off infobar.
    pub updated: Option<UpdatedInfo>,
    /// Where the user was, after an install that relaunched OtherLook.
    pub restore: Option<serde_json::Value>,
    /// Whether "auto" installs by itself in this build ([`AUTO_INSTALL`]).
    pub auto_install: bool,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct UpdatedInfo {
    pub version: String,
    pub notes: Option<String>,
}

// ------------------------------------------------------------- native dialogs

static NATIVE_DIALOGS: AtomicUsize = AtomicUsize::new(0);

/// Counts a native file dialog as open for as long as it lives, so an idle install waits for
/// it. Held by the Rust commands that show one.
pub struct NativeDialog(());

impl NativeDialog {
    pub fn open() -> NativeDialog {
        NATIVE_DIALOGS.fetch_add(1, Ordering::SeqCst);
        NativeDialog(())
    }

    pub fn any_open() -> bool {
        NATIVE_DIALOGS.load(Ordering::SeqCst) > 0
    }
}

impl Drop for NativeDialog {
    fn drop(&mut self) {
        NATIVE_DIALOGS.fetch_sub(1, Ordering::SeqCst);
    }
}

#[cfg(desktop)]
mod imp {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use std::sync::OnceLock;

    use otherlook_engine::{Engine, Store};
    use serde::Serialize;
    use tauri::{AppHandle, Emitter, Manager, State, WebviewWindow};
    use tauri_plugin_updater::{Update, UpdaterExt};

    use super::{
        check_due, endpoint_override, endpoints, idle_install, install_id, keep_view, manual_install, nudge_due,
        outbox_facts, outcome, pending_since, quit_install, restore_for_launch, Attempt, Channel, InstallFacts,
        LaunchInfo, NativeDialog, Outcome, PendingSince, Restore, Session, SessionEvent, UiReport, UpdateInfo,
        UpdateMode, UpdatedInfo, Wait, ATTEMPT_KEY, AUTO_INSTALL, CHANNEL_KEY, IDLE_CHECK_EVERY_SECS,
        INSTALL_ID_HEADER, LOCK_SECS, NUDGE_KEY, PENDING_KEY, RELAUNCH_ENV, RESTORED_ARG, RESTORE_KEY,
    };

    /// The event that asks the main window to run its silent update check now.
    const CHECK_DUE_EVENT: &str = "update-check-due";

    /// How long after an unlock or a resume to look at whether a check is due: the network
    /// is often not back the moment the computer wakes.
    const CHECK_AFTER_WAKE_SECS: u64 = 30;

    /// What the main window last reported, with when its last input was.
    struct UiSeen {
        last_input: Instant,
        editor_open: bool,
        modal_open: bool,
        view: Option<serde_json::Value>,
    }

    /// The update state: the downloaded update with its verified bytes, the main window's
    /// last report, whether to install on the way out, and what the UI learns at start.
    #[derive(Default)]
    pub struct UpdateState {
        pending: Mutex<Option<(Update, Vec<u8>)>>,
        ui: Mutex<Option<UiSeen>>,
        install_on_exit: AtomicBool,
        launch: Mutex<LaunchInfo>,
        /// Locks, unlocks and resumes, on the [`mono`] clock.
        session: Mutex<Session>,
        /// When `check_for_update` last ran, in Unix seconds.
        last_check: Mutex<Option<i64>>,
    }

    /// Seconds on a monotonic clock that starts with the first call.
    fn mono() -> u64 {
        static START: OnceLock<Instant> = OnceLock::new();
        START.get_or_init(Instant::now).elapsed().as_secs()
    }

    fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
        m.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn info(update: &Update) -> UpdateInfo {
        UpdateInfo {
            version: update.version.clone(),
            current_version: update.current_version.clone(),
            notes: update.body.clone().filter(|b| !b.trim().is_empty()),
            date: update.date.map(|d| d.to_string()),
        }
    }

    fn now() -> i64 {
        chrono::Utc::now().timestamp()
    }

    /// Runs `f` on the database, if it opened.
    fn with_store<T>(app: &AppHandle, f: impl FnOnce(&Store) -> T) -> Option<T> {
        let engine = app.try_state::<Arc<Engine>>()?;
        let store = engine.store();
        let store = crate::commands::lock(&store);
        Some(f(&store))
    }

    fn read_attempt(store: &Store) -> Option<Attempt> {
        store.get_setting(ATTEMPT_KEY).ok().flatten().and_then(|raw| serde_json::from_str(&raw).ok())
    }

    fn write_json<T: Serialize>(store: &Store, key: &str, value: &T) {
        let saved = serde_json::to_string(value)
            .map_err(|e| e.to_string())
            .and_then(|json| store.set_setting(key, &json).map_err(|e| e.to_string()));
        if let Err(e) = saved {
            log::warn!("update: couldn't save {key}: {e}");
        }
    }

    /// Seconds since the last input anywhere in this session.
    #[cfg(windows)]
    fn system_idle_secs() -> Option<u64> {
        use windows::Win32::System::SystemInformation::GetTickCount;
        use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
        let mut last = LASTINPUTINFO { cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
        // SAFETY: plain Win32 calls with a correctly sized struct.
        let (ok, ticks) = unsafe { (GetLastInputInfo(&mut last).as_bool(), GetTickCount()) };
        // Both are 32-bit millisecond tick counts, so this is right across the 49-day wrap.
        ok.then(|| u64::from(ticks.wrapping_sub(last.dwTime)) / 1000)
    }

    #[cfg(not(windows))]
    fn system_idle_secs() -> Option<u64> {
        None
    }

    /// Windows is shutting down or logging off.
    #[cfg(windows)]
    fn session_ending() -> bool {
        use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_SHUTTINGDOWN};
        // SAFETY: a plain Win32 call.
        unsafe { GetSystemMetrics(SM_SHUTTINGDOWN) != 0 }
    }

    #[cfg(not(windows))]
    fn session_ending() -> bool {
        false
    }

    /// Everything an install decision looks at, as it is now.
    fn facts(app: &AppHandle, state: &UpdateState) -> InstallFacts {
        let pending = lock(&state.pending).is_some();
        let (app_idle_secs, editor_open, modal_open) = match lock(&state.ui).as_ref() {
            Some(ui) => (Some(ui.last_input.elapsed().as_secs()), ui.editor_open, ui.modal_open),
            None => (None, false, false),
        };
        let other_windows = app.webview_windows().keys().filter(|label| label.as_str() != "main").count();
        let (session_locked_for, since_wake_secs) = {
            let session = lock(&state.session);
            let t = mono();
            (session.locked_for(t), session.since_wake(t))
        };
        let at = now();
        let (mode, last_attempt) =
            with_store(app, |s| (UpdateMode::read(s), read_attempt(s))).unwrap_or((UpdateMode::Off, None));
        let (outbox_sending, next_send_in_secs) = match app.try_state::<Arc<Engine>>().map(|e| e.outbox()) {
            Some(Ok(items)) => outbox_facts(&items, at),
            Some(Err(e)) => {
                log::warn!("update: couldn't read the Outbox: {e}");
                // Unknown counts as busy.
                (true, None)
            }
            None => (false, None),
        };
        InstallFacts {
            mode,
            pending,
            app_idle_secs,
            system_idle_secs: system_idle_secs(),
            other_windows,
            editor_open,
            modal_open: modal_open || NativeDialog::any_open(),
            outbox_sending,
            next_send_in_secs,
            last_attempt_secs_ago: last_attempt.map(|a| at - a.at),
            session_ending: session_ending(),
            session_locked_for,
            since_wake_secs,
        }
    }

    /// The channel and install id from this database's settings. Without a database (it
    /// failed to open) the check still runs, on the stable channel and with no id.
    async fn feed_settings(app: &AppHandle) -> (Channel, Option<String>) {
        let Some(engine) = app.try_state::<Arc<Engine>>() else {
            return (Channel::Stable, None);
        };
        let store = engine.store();
        let read = tauri::async_runtime::spawn_blocking(move || {
            let store = crate::commands::lock(&store);
            let channel = store.get_setting(CHANNEL_KEY).ok().flatten();
            (Channel::from_setting(channel.as_deref()), install_id(&store))
        })
        .await;
        match read {
            Ok((channel, Ok(id))) => (channel, Some(id)),
            Ok((channel, Err(e))) => {
                log::warn!("update check: couldn't keep an install id: {e}");
                (channel, None)
            }
            Err(e) => {
                log::warn!("update check: couldn't read the update settings: {e}");
                (Channel::Stable, None)
            }
        }
    }

    async fn updater(app: &AppHandle) -> Result<tauri_plugin_updater::Updater, String> {
        let (channel, id) = feed_settings(app).await;
        let override_url = endpoint_override();
        if let Some(url) = &override_url {
            log::info!("update check uses the test endpoint {url}");
        }
        let urls = endpoints(channel, override_url.as_deref())
            .iter()
            .map(|u| u.parse().map_err(|e| format!("{u} isn't a valid update URL: {e}")))
            .collect::<Result<Vec<_>, _>>()?;
        let mut builder = app.updater_builder().endpoints(urls).map_err(|e| e.to_string())?;
        if let Some(id) = id {
            builder = builder.header(INSTALL_ID_HEADER, id).map_err(|e| e.to_string())?;
        }
        log::info!("update check on the {channel:?} channel");
        // OtherLook decides per install whether it comes back (RELAUNCH_ENV and hooks.nsh),
        // so the installer never gets the plugin's /R.
        builder = builder.restart_after_install(false);
        // On Windows `install` runs the installer and exits the process straight away, so
        // RunEvent::Exit never fires (or, on the way out, has already run): stop the engine
        // cleanly first. Stopping it twice is harmless.
        let quitting = app.clone();
        builder = builder.on_before_exit(move || {
            if let Some(engine) = quitting.try_state::<Arc<Engine>>() {
                engine.shutdown();
            }
            log::info!("OtherLook exiting to install an update");
            log::logger().flush();
        });
        builder.build().map_err(|e| format!("Couldn't set up the update check: {e}"))
    }

    /// Checks for a newer release and downloads it. `None` means OtherLook is up to date.
    /// The download's signature is verified before this returns, and a release that fails
    /// the check is reported as an error, never kept.
    #[tauri::command]
    pub async fn check_for_update(app: AppHandle, state: State<'_, UpdateState>) -> Result<Option<UpdateInfo>, String> {
        if let Some((update, _)) = lock(&state.pending).as_ref() {
            return Ok(Some(info(update)));
        }
        *lock(&state.last_check) = Some(now());
        let updater = updater(&app).await?;
        let Some(update) = updater.check().await.map_err(|e| format!("Couldn't check for updates: {e}"))? else {
            log::info!("update check: OtherLook {} is up to date", app.package_info().version);
            return Ok(None);
        };
        log::info!("update check: {} available (running {})", update.version, update.current_version);
        let bytes = update.download(|_, _| {}, || {}).await.map_err(|e| {
            log::warn!("update {}: download failed: {e}", update.version);
            format!("Couldn't download OtherLook {}: {e}", update.version)
        })?;
        log::info!("update {}: downloaded {} bytes, signature verified", update.version, bytes.len());
        let found = info(&update);
        let running = update.current_version.clone();
        with_store(&app, |s| {
            let stored = s.get_setting(PENDING_KEY).ok().flatten().and_then(|raw| serde_json::from_str(&raw).ok());
            let kept = pending_since(stored.clone(), &running, now());
            if stored.as_ref() != Some(&kept) {
                write_json(s, PENDING_KEY, &kept);
                let _ = s.delete_setting(NUDGE_KEY);
            }
        });
        *lock(&state.pending) = Some((update, bytes));
        Ok(Some(found))
    }

    /// Installs the pending update. With `relaunch`, OtherLook comes back afterwards where
    /// the user was (on Windows through hooks.nsh; elsewhere it restarts itself). On Windows a
    /// successful start of the installer never returns: the process exits for it. On failure
    /// the update stays pending, the failure is logged and OtherLook carries on.
    fn install_pending(app: &AppHandle, state: &UpdateState, relaunch: bool) -> Result<(), String> {
        let pending = lock(&state.pending);
        let Some((update, bytes)) = pending.as_ref() else {
            return Err(Wait::NothingPending.message());
        };
        let attempt = Attempt {
            version: update.version.clone(),
            from: update.current_version.clone(),
            notes: update.body.clone().filter(|b| !b.trim().is_empty()),
            at: now(),
            failure_logged: false,
        };
        let restore = relaunch.then(|| Restore {
            minimised: app.get_webview_window("main").is_some_and(|w| w.is_minimized().unwrap_or(false)),
            view: lock(&state.ui).as_ref().and_then(|ui| ui.view.clone()),
        });
        with_store(app, |s| {
            write_json(s, ATTEMPT_KEY, &attempt);
            match &restore {
                Some(r) => write_json(s, RESTORE_KEY, r),
                None => {
                    let _ = s.delete_setting(RESTORE_KEY);
                }
            }
        });
        if relaunch {
            // The window's size and place, which the window-state plugin otherwise saves when
            // the window closes: the process is about to exit without that.
            use tauri_plugin_window_state::{AppHandleExt, StateFlags};
            if let Err(e) = app.save_window_state(StateFlags::SIZE | StateFlags::POSITION | StateFlags::MAXIMIZED) {
                log::warn!("update: couldn't save the window state: {e}");
            }
            std::env::set_var(RELAUNCH_ENV, "1");
        } else {
            std::env::remove_var(RELAUNCH_ENV);
        }
        log::info!(
            "installing update {} quietly{}",
            update.version,
            if relaunch { ", then starting OtherLook again" } else { ", not starting OtherLook again" }
        );
        log::logger().flush();
        let result = update.install(bytes);
        std::env::remove_var(RELAUNCH_ENV);
        match result {
            Ok(()) => {
                // Only reached where install doesn't exit the process (not Windows).
                drop(pending);
                if relaunch {
                    app.restart();
                }
                Ok(())
            }
            Err(e) => {
                log::warn!("update {}: couldn't start the installer: {e}", update.version);
                with_store(app, |s| s.delete_setting(RESTORE_KEY));
                Err(format!("Couldn't install OtherLook {}: {e}", update.version))
            }
        }
    }

    /// "Restart now" / "Restart to update": installs the pending update and brings
    /// OtherLook back where the user was. Refused while a message is being written or sent.
    #[tauri::command]
    pub async fn install_update(app: AppHandle, state: State<'_, UpdateState>, ui: Option<UiReport>) -> Result<(), String> {
        if let Some(ui) = ui {
            remember_ui(&state, ui);
        }
        manual_install(&facts(&app, &state)).map_err(Wait::message)?;
        install_pending(&app, &state, true)
    }

    fn remember_ui(state: &UpdateState, ui: UiReport) {
        let now = Instant::now();
        let last_input = now.checked_sub(Duration::from_millis(ui.idle_ms)).unwrap_or(now);
        *lock(&state.ui) =
            Some(UiSeen { last_input, editor_open: ui.editor_open, modal_open: ui.modal_open, view: keep_view(ui.view) });
    }

    /// The main window's state, reported when it changes and every so often: what an idle
    /// install needs to know, and where to come back to.
    #[tauri::command]
    pub async fn report_ui_state(window: WebviewWindow, state: State<'_, UpdateState>, ui: UiReport) -> Result<(), String> {
        if window.label() != "main" {
            return Err("Only the main window reports its state.".into());
        }
        remember_ui(&state, ui);
        Ok(())
    }

    /// What the UI learns once at start: the update that just installed, and where to come
    /// back to after one that relaunched OtherLook.
    #[tauri::command]
    pub async fn update_launch_info(state: State<'_, UpdateState>) -> Result<LaunchInfo, String> {
        let mut launch = lock(&state.launch);
        Ok(LaunchInfo { updated: launch.updated.take(), restore: launch.restore.take(), auto_install: AUTO_INSTALL })
    }

    /// At start, once the database is open: reads what the last install did, and whether the
    /// installer started this copy to come back where the user was. Returns how to open the
    /// main window after such a relaunch: minimised (`Some(true)`) or in the background
    /// without taking the focus (`Some(false)`); `None` for an ordinary start.
    pub fn on_start(app: &AppHandle) -> Option<bool> {
        // Not for anything this process starts (the browser, attachments' apps).
        std::env::remove_var(RELAUNCH_ENV);
        let relaunched = std::env::args().any(|a| a == RESTORED_ARG);
        let running = app.package_info().version.to_string();
        let (updated, restore) = with_store(app, |s| {
            let attempt = read_attempt(s);
            let updated = match outcome(attempt.as_ref(), &running) {
                Outcome::Updated { version, notes } => {
                    log::info!("updated to OtherLook {version}");
                    let _ = s.delete_setting(ATTEMPT_KEY);
                    let _ = s.delete_setting(PENDING_KEY);
                    let _ = s.delete_setting(NUDGE_KEY);
                    Some(UpdatedInfo { version, notes })
                }
                Outcome::Failed => {
                    if let Some(mut a) = attempt.filter(|a| !a.failure_logged) {
                        log::warn!(
                            "the update to OtherLook {} didn't install (still {running}); automatic installs wait a day",
                            a.version
                        );
                        a.failure_logged = true;
                        write_json(s, ATTEMPT_KEY, &a);
                    }
                    None
                }
                Outcome::Nothing => {
                    if attempt.is_some() {
                        let _ = s.delete_setting(ATTEMPT_KEY);
                    }
                    None
                }
            };
            let raw = s.get_setting(RESTORE_KEY).ok().flatten();
            if raw.is_some() {
                let _ = s.delete_setting(RESTORE_KEY);
            }
            (updated, restore_for_launch(raw.as_deref(), relaunched))
        })
        .unwrap_or((None, None));
        let window = relaunched.then(|| restore.as_ref().is_some_and(|r| r.minimised));
        if relaunched {
            log::info!("started again after an update{}", if window == Some(true) { ", minimised" } else { "" });
        }
        if let Some(state) = app.try_state::<UpdateState>() {
            *lock(&state.launch) =
                LaunchInfo { updated, restore: restore.and_then(|r| r.view), auto_install: AUTO_INSTALL };
        }
        window
    }

    /// The user is closing OtherLook (the last window closed, or File > Exit). Marks the
    /// pending update to install on the way out, in [`on_exit`], if [`quit_install`] agrees.
    /// Decided here rather than in `on_exit` because Exit also fires without this when
    /// Windows ends the session (or the Restart Manager stops OtherLook), and an installer
    /// started then could be cut off half way through.
    pub fn on_exit_requested(app: &AppHandle) {
        if !AUTO_INSTALL {
            return;
        }
        let Some(state) = app.try_state::<UpdateState>() else { return };
        match quit_install(&facts(app, &state)) {
            Ok(()) => state.install_on_exit.store(true, Ordering::SeqCst),
            Err(Wait::NothingPending) => {}
            Err(wait) => log::info!("not installing the update on exit: {}", wait.reason()),
        }
    }

    /// The very end, after the engine has stopped and the plugins have done their exit work
    /// (the window state is saved): installs quietly, without relaunching, if
    /// [`on_exit_requested`] said so.
    pub fn on_exit(app: &AppHandle) {
        let Some(state) = app.try_state::<UpdateState>() else { return };
        if !state.install_on_exit.swap(false, Ordering::SeqCst) || session_ending() {
            return;
        }
        if let Err(e) = install_pending(app, &state, false) {
            log::warn!("{e}");
        }
    }

    /// Every [`IDLE_CHECK_EVERY_SECS`], installs a pending update if [`idle_install`] agrees,
    /// and brings OtherLook back where the user was.
    pub fn start_idle_watch(app: &AppHandle) {
        if !AUTO_INSTALL {
            return;
        }
        let app = app.clone();
        tauri::async_runtime::spawn(async move {
            let mut last_wait = None;
            loop {
                tokio::time::sleep(Duration::from_secs(IDLE_CHECK_EVERY_SECS)).await;
                if let Err(wait) = try_away_install(&app).await {
                    if wait != Wait::NothingPending && last_wait != Some(wait) {
                        log::info!("idle install waits: {}", wait.reason());
                    }
                    last_wait = Some(wait);
                }
            }
        });
    }

    /// Installs the pending update if [`idle_install`] agrees, and brings OtherLook back where
    /// the user was. Only returns if it didn't install (or, off Windows, couldn't start).
    async fn try_away_install(app: &AppHandle) -> Result<(), Wait> {
        let app = app.clone();
        tauri::async_runtime::spawn_blocking(move || {
            let state = app.state::<UpdateState>();
            if lock(&state.pending).is_none() {
                return Err(Wait::NothingPending);
            }
            let facts = facts(&app, &state);
            idle_install(&facts)?;
            if facts.session_locked_for.is_some() {
                log::info!("the session has been locked for a while: installing the update");
            } else {
                log::info!("OtherLook has been idle: installing the update");
            }
            if let Err(e) = install_pending(&app, &state, true) {
                log::warn!("{e}");
            }
            Ok(())
        })
        .await
        .unwrap_or(Err(Wait::NothingPending))
    }

    /// A lock, unlock, sleep or resume (from `session_win`, or the debug hook). While the
    /// session is locked, an install is tried once it has been locked for [`LOCK_SECS`] (the
    /// idle watch keeps trying after that); any other event makes that wait stale, so an
    /// unlock cancels an install that hasn't started and a timer can't fire straight after a
    /// resume. After an unlock or a resume, an update check runs if one is overdue.
    pub fn on_session_event(app: &AppHandle, event: SessionEvent) {
        if !AUTO_INSTALL {
            return;
        }
        let Some(state) = app.try_state::<UpdateState>() else { return };
        let (start_timer, generation) = {
            let mut session = lock(&state.session);
            (session.apply(event, mono()), session.generation())
        };
        log::info!("session event: {event:?}");
        if start_timer {
            let app = app.clone();
            tauri::async_runtime::spawn(async move {
                // A little over, so the locked time has certainly reached LOCK_SECS.
                tokio::time::sleep(Duration::from_secs(LOCK_SECS + 2)).await;
                let current = app.try_state::<UpdateState>().map(|s| lock(&s.session).generation());
                if current != Some(generation) {
                    return;
                }
                if let Err(wait) = try_away_install(&app).await {
                    if wait != Wait::NothingPending {
                        log::info!("locked-session install waits: {}", wait.reason());
                    }
                }
            });
        }
        if matches!(event, SessionEvent::Unlock | SessionEvent::Resume) {
            let app = app.clone();
            tauri::async_runtime::spawn(async move {
                tokio::time::sleep(Duration::from_secs(CHECK_AFTER_WAKE_SECS)).await;
                let Some(state) = app.try_state::<UpdateState>() else { return };
                let pending = lock(&state.pending).is_some();
                let last = *lock(&state.last_check);
                let mode = with_store(&app, UpdateMode::read).unwrap_or(UpdateMode::Off);
                if check_due(mode, pending, last.map(|t| now() - t)) {
                    log::info!("no update check for a while: asking for one");
                    if let Err(e) = app.emit_to("main", CHECK_DUE_EVENT, ()) {
                        log::warn!("update: couldn't ask for a check: {e}");
                    }
                }
            });
        }
    }

    /// The "update is ready, restart now" infobar, if it's due ([`nudge_due`]). Showing it
    /// counts as putting it off, so it comes back no sooner than "Later" would bring it.
    #[tauri::command]
    pub async fn update_nudge(app: AppHandle, state: State<'_, UpdateState>) -> Result<Option<UpdateInfo>, String> {
        let Some(found) = lock(&state.pending).as_ref().map(|(u, _)| info(u)) else {
            return Ok(None);
        };
        let at = now();
        let due = with_store(&app, |s| {
            let since: Option<PendingSince> =
                s.get_setting(PENDING_KEY).ok().flatten().and_then(|raw| serde_json::from_str(&raw).ok());
            let pending_for = since.filter(|p| p.from == found.current_version).map(|p| at - p.since);
            let nudged = s.get_setting(NUDGE_KEY).ok().flatten().and_then(|v| v.trim().parse::<i64>().ok());
            let due = nudge_due(UpdateMode::read(s), AUTO_INSTALL, pending_for, nudged.map(|n| at - n));
            if due {
                let _ = s.set_setting(NUDGE_KEY, &at.to_string());
            }
            due
        })
        .unwrap_or(false);
        Ok(due.then_some(found))
    }

    /// "Later", or closing the infobar: it comes back no sooner than
    /// [`super::NUDGE_AFTER_SECS`] from now.
    #[tauri::command]
    pub async fn snooze_update_nudge(app: AppHandle) -> Result<(), String> {
        with_store(&app, |s| s.set_setting(NUDGE_KEY, &now().to_string())).transpose().map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Debug builds only: simulates a lock, unlock, sleep or resume (`"lock"`, `"unlock"`,
    /// `"suspend"`, `"resume"`), so the locked-session install can be tried without locking
    /// the session. From the main window's devtools:
    /// `__TAURI_INTERNALS__.invoke("debug_session_event", { event: "lock" })`.
    #[cfg(debug_assertions)]
    #[tauri::command]
    pub async fn debug_session_event(app: AppHandle, event: SessionEvent) -> Result<(), String> {
        log::info!("debug: simulating {event:?}");
        on_session_event(&app, event);
        Ok(())
    }

    /// Starts watching for locks, unlocks and resumes from sleep (Windows).
    pub fn start_session_watch(app: &AppHandle) {
        #[cfg(windows)]
        if AUTO_INSTALL {
            super::session_win::start(app.clone());
        }
        #[cfg(not(windows))]
        let _ = app;
    }
}

#[cfg(desktop)]
pub use imp::*;

/// Whether a file next to OtherLook is an `otherlook-mcp.exe` the installer moved aside.
/// A copy Claude or another MCP client was running can't be overwritten, so the installer renames it
/// (`otherlook-mcp.exe.old`, or `otherlook-mcp.exe.<n>.old` when an earlier one is still
/// there) and writes the new one in its place (src-tauri/windows/hooks.nsh).
#[cfg_attr(not(windows), allow(dead_code))]
fn is_replaced_mcp(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    name.starts_with("otherlook-mcp.exe.") && name.ends_with(".old")
}

/// Delete the copies of `otherlook-mcp.exe` the installer moved aside, now that whatever was
/// running them has most likely stopped. One still running stays until the next start.
#[cfg(all(desktop, windows))]
pub fn remove_replaced_mcp() {
    let Some(dir) = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.to_path_buf())) else {
        return;
    };
    let Ok(entries) = std::fs::read_dir(&dir) else { return };
    for entry in entries.flatten() {
        if entry.file_name().to_str().is_some_and(is_replaced_mcp) {
            match std::fs::remove_file(entry.path()) {
                Ok(()) => log::info!("removed the replaced {}", entry.file_name().to_string_lossy()),
                Err(e) => log::debug!("{} is still in use: {e}", entry.file_name().to_string_lossy()),
            }
        }
    }
}

/// Lock, unlock, sleep and resume notifications on Windows. A hidden top-level window of its
/// own, on its own thread with its own message loop, so it doesn't depend on the main window
/// (which can close and open again while OtherLook runs) or on tao's event loop. Top-level so
/// that it also gets the `WM_POWERBROADCAST` broadcasts, which message-only windows don't.
/// It registers for `WM_WTSSESSION_CHANGE` (`WTSRegisterSessionNotification`, this session
/// only) and, for modern standby, `RegisterSuspendResumeNotification`. A resume can arrive
/// twice that way; [`super::Session::apply`] doesn't mind.
#[cfg(all(desktop, windows))]
mod session_win {
    use std::sync::OnceLock;

    use tauri::AppHandle;
    use windows::core::w;
    use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::Power::RegisterSuspendResumeNotification;
    use windows::Win32::System::RemoteDesktop::{WTSRegisterSessionNotification, NOTIFY_FOR_THIS_SESSION};
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, RegisterClassW, TranslateMessage,
        DEVICE_NOTIFY_WINDOW_HANDLE, MSG, PBT_APMRESUMEAUTOMATIC, PBT_APMRESUMESUSPEND, PBT_APMSUSPEND, WINDOW_EX_STYLE,
        WM_POWERBROADCAST, WM_WTSSESSION_CHANGE, WNDCLASSW, WS_EX_TOOLWINDOW, WS_POPUP, WTS_SESSION_LOCK,
        WTS_SESSION_UNLOCK,
    };

    use super::SessionEvent;

    static APP: OnceLock<AppHandle> = OnceLock::new();

    /// The event a window message means, if any.
    fn event(msg: u32, wparam: usize) -> Option<SessionEvent> {
        let code = u32::try_from(wparam).ok()?;
        match (msg, code) {
            (WM_WTSSESSION_CHANGE, WTS_SESSION_LOCK) => Some(SessionEvent::Lock),
            (WM_WTSSESSION_CHANGE, WTS_SESSION_UNLOCK) => Some(SessionEvent::Unlock),
            (WM_POWERBROADCAST, PBT_APMSUSPEND) => Some(SessionEvent::Suspend),
            (WM_POWERBROADCAST, PBT_APMRESUMEAUTOMATIC | PBT_APMRESUMESUSPEND) => Some(SessionEvent::Resume),
            _ => None,
        }
    }

    unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        if let (Some(ev), Some(app)) = (event(msg, wparam.0), APP.get()) {
            super::on_session_event(app, ev);
        }
        // SAFETY: the default handling for every message, with the arguments it came with.
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    pub fn start(app: AppHandle) {
        if APP.set(app).is_err() {
            return;
        }
        let spawned = std::thread::Builder::new().name("session-watch".into()).spawn(|| {
            if let Err(e) = run() {
                log::warn!("couldn't watch for session locks: {e}");
            }
        });
        if let Err(e) = spawned {
            log::warn!("couldn't start the session watch: {e}");
        }
    }

    fn run() -> windows::core::Result<()> {
        // SAFETY: plain Win32 calls; the class name and window procedure live for the
        // process, and the window is only used on this thread.
        unsafe {
            let instance = GetModuleHandleW(None)?.into();
            let class = w!("OtherLookSessionWatch");
            let wc = WNDCLASSW {
                lpfnWndProc: Some(wndproc),
                hInstance: instance,
                lpszClassName: class,
                ..Default::default()
            };
            if RegisterClassW(&wc) == 0 {
                return Err(windows::core::Error::from_thread());
            }
            // Never shown: a popup with no size, kept off the taskbar.
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE(WS_EX_TOOLWINDOW.0),
                class,
                w!("OtherLook session watch"),
                WS_POPUP,
                0,
                0,
                0,
                0,
                None,
                None,
                Some(instance),
                None,
            )?;
            WTSRegisterSessionNotification(hwnd, NOTIFY_FOR_THIS_SESSION)?;
            if let Err(e) = RegisterSuspendResumeNotification(HANDLE(hwnd.0), DEVICE_NOTIFY_WINDOW_HANDLE) {
                // The broadcast still arrives on most systems.
                log::info!("couldn't register for suspend and resume notifications: {e}");
            }
            log::info!("watching for session locks and resumes");
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        Ok(())
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn window_messages_map_to_session_events() {
            assert_eq!(event(WM_WTSSESSION_CHANGE, WTS_SESSION_LOCK as usize), Some(SessionEvent::Lock));
            assert_eq!(event(WM_WTSSESSION_CHANGE, WTS_SESSION_UNLOCK as usize), Some(SessionEvent::Unlock));
            assert_eq!(event(WM_POWERBROADCAST, PBT_APMSUSPEND as usize), Some(SessionEvent::Suspend));
            assert_eq!(event(WM_POWERBROADCAST, PBT_APMRESUMEAUTOMATIC as usize), Some(SessionEvent::Resume));
            assert_eq!(event(WM_POWERBROADCAST, PBT_APMRESUMESUSPEND as usize), Some(SessionEvent::Resume));
            // Logons, remote connections and the like mean nothing here.
            assert_eq!(event(WM_WTSSESSION_CHANGE, 5), None);
            assert_eq!(event(0x0010, WTS_SESSION_LOCK as usize), None);
        }
    }
}

/// Mobile builds are updated by their app store.
#[cfg(mobile)]
mod imp_mobile {
    use super::{LaunchInfo, UpdateInfo};

    /// Nothing is ever pending; a field-less struct (not a unit one) so `lib.rs` can build
    /// it with `default()` on every platform.
    #[derive(Default)]
    pub struct UpdateState {}

    #[tauri::command]
    pub async fn check_for_update() -> Result<Option<UpdateInfo>, String> {
        Ok(None)
    }

    #[tauri::command]
    pub async fn install_update() -> Result<(), String> {
        Err("Updates come from the app store on this device.".into())
    }

    #[tauri::command]
    pub async fn report_ui_state() -> Result<(), String> {
        Ok(())
    }

    #[tauri::command]
    pub async fn update_launch_info() -> Result<LaunchInfo, String> {
        Ok(LaunchInfo::default())
    }

    pub fn on_start(_app: &tauri::AppHandle) -> Option<bool> {
        None
    }

    pub fn on_exit_requested(_app: &tauri::AppHandle) {}

    pub fn on_exit(_app: &tauri::AppHandle) {}

    pub fn start_idle_watch(_app: &tauri::AppHandle) {}

    pub fn start_session_watch(_app: &tauri::AppHandle) {}

    #[tauri::command]
    pub async fn update_nudge() -> Result<Option<UpdateInfo>, String> {
        Ok(None)
    }

    #[tauri::command]
    pub async fn snooze_update_nudge() -> Result<(), String> {
        Ok(())
    }

    #[cfg(debug_assertions)]
    #[tauri::command]
    pub async fn debug_session_event() -> Result<(), String> {
        Ok(())
    }
}

#[cfg(mobile)]
pub use imp_mobile::*;

/// The third-party licence notices shipped next to the app (bundle.resources), for About.
#[tauri::command]
pub fn third_party_notices(app: tauri::AppHandle) -> Result<String, String> {
    use tauri::Manager;
    let path = app
        .path()
        .resolve("THIRD-PARTY-NOTICES.txt", tauri::path::BaseDirectory::Resource)
        .map_err(|e| e.to_string())?;
    std::fs::read_to_string(&path).map_err(|e| format!("Couldn't read {}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_installers_moved_aside_mcp_copies_are_replaced() {
        assert!(is_replaced_mcp("otherlook-mcp.exe.old"));
        assert!(is_replaced_mcp("otherlook-mcp.exe.3.old"));
        assert!(is_replaced_mcp("OtherLook-MCP.EXE.OLD"));
        assert!(!is_replaced_mcp("otherlook-mcp.exe"));
        assert!(!is_replaced_mcp("otherlook.exe.old"));
        assert!(!is_replaced_mcp("otherlook-mcp.exe.old.txt"));
    }

    #[test]
    fn the_endpoint_override_is_debug_only_and_ignores_blanks() {
        // One test owns the variable, so parallel tests can't race on it.
        std::env::set_var(ENDPOINT_ENV, "  http://127.0.0.1:8765/updates  ");
        let got = endpoint_override();
        if cfg!(debug_assertions) {
            assert_eq!(got.as_deref(), Some("http://127.0.0.1:8765/updates"));
        } else {
            assert_eq!(got, None);
        }
        std::env::set_var(ENDPOINT_ENV, "   ");
        assert_eq!(endpoint_override(), None);
        std::env::remove_var(ENDPOINT_ENV);
        assert_eq!(endpoint_override(), None);
    }

    /// The shipped config: a real public key (never a private one), the https endpoints of
    /// [`endpoints`] with the placeholders the updater fills in, and signed update artifacts from the release
    /// script (only there: with them on, a plain `tauri build` fails without the key).
    #[test]
    fn the_updater_config_is_complete() {
        use base64::Engine as _;
        let conf: serde_json::Value = serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        let updater = &conf["plugins"]["updater"];
        let pubkey = updater["pubkey"].as_str().expect("pubkey");
        let decoded = String::from_utf8(base64::engine::general_purpose::STANDARD.decode(pubkey).unwrap()).unwrap();
        assert!(decoded.contains("minisign public key"), "{decoded}");
        assert!(!decoded.to_lowercase().contains("secret"), "that is a private key");
        let listed: Vec<&str> =
            updater["endpoints"].as_array().expect("endpoints").iter().map(|e| e.as_str().unwrap()).collect();
        assert_eq!(listed, [FEED_URL], "keep tauri.conf.json in step with updates.rs");
        for e in listed {
            assert!(e.starts_with("https://"), "{e}");
            assert!(e.contains("{{target}}") && e.contains("{{arch}}") && e.contains("{{current_version}}"), "{e}");
        }
        assert_eq!(conf["bundle"]["createUpdaterArtifacts"], false);
        let release = include_str!("../../scripts/release/build.mjs");
        assert!(release.contains("createUpdaterArtifacts: true") && release.contains("\"--config\", updaterConfig"));
    }

    #[test]
    fn only_beta_opts_in_to_the_beta_channel() {
        assert_eq!(Channel::from_setting(Some("beta")), Channel::Beta);
        assert_eq!(Channel::from_setting(Some(" Beta ")), Channel::Beta);
        for v in [None, Some(""), Some("stable"), Some("nightly")] {
            assert_eq!(Channel::from_setting(v), Channel::Stable, "{v:?}");
        }
    }

    #[test]
    fn the_feed_comes_first_and_beta_adds_the_channel_to_it_only() {
        assert_eq!(endpoints(Channel::Stable, None), [FEED_URL]);
        assert_eq!(endpoints(Channel::Beta, None), [format!("{FEED_URL}?channel=beta")]);
        assert_eq!(
            endpoints(Channel::Beta, Some("http://127.0.0.1:8765/u/{{current_version}}?x=1")),
            ["http://127.0.0.1:8765/u/{{current_version}}?x=1&channel=beta"]
        );
        assert_eq!(endpoints(Channel::Stable, Some("http://127.0.0.1:8765/u")), ["http://127.0.0.1:8765/u"]);
    }

    /// The URL the plugin requests for the beta feed: it parses the endpoint, then fills in
    /// the (percent-encoded) placeholders in the path, and the query survives.
    #[test]
    fn the_beta_feed_url_parses_and_fills_in() {
        let url: tauri::Url = endpoints(Channel::Beta, None)[0].parse().unwrap();
        let filled = url
            .to_string()
            .replace("%7B%7Btarget%7D%7D", "windows")
            .replace("%7B%7Barch%7D%7D", "x86_64")
            .replace("%7B%7Bcurrent_version%7D%7D", "0.1.0");
        assert_eq!(filled, "https://api.otherworld.dev/v1/updates/otherlook/windows/x86_64/0.1.0?channel=beta");
    }

    #[test]
    fn the_install_id_is_made_once_and_kept() {
        let store = otherlook_engine::Store::open_in_memory().unwrap();
        assert_eq!(store.get_setting(INSTALL_ID_KEY).unwrap(), None);
        let id = install_id(&store).unwrap();
        assert_eq!(uuid::Uuid::parse_str(&id).unwrap().get_version_num(), 4);
        assert_eq!(install_id(&store).unwrap(), id);
        assert_eq!(store.get_setting(INSTALL_ID_KEY).unwrap().as_deref(), Some(id.as_str()));
        // It's a header value the updater accepts.
        assert!(tauri::http::HeaderValue::from_str(&id).is_ok());
        // One in another case is normalised, not replaced; a damaged one is replaced.
        store.set_setting(INSTALL_ID_KEY, &id.to_uppercase()).unwrap();
        assert_eq!(install_id(&store).unwrap(), id);
        for bad in ["not-a-uuid", "", "00000000-0000-0000-0000-000000000000"] {
            store.set_setting(INSTALL_ID_KEY, bad).unwrap();
            let fresh = install_id(&store).unwrap();
            assert_ne!(fresh, id);
            assert!(parse_install_id(&fresh).is_some());
        }
    }

    #[test]
    fn each_database_has_its_own_install_id() {
        let a = otherlook_engine::Store::open_in_memory().unwrap();
        let b = otherlook_engine::Store::open_in_memory().unwrap();
        assert_ne!(install_id(&a).unwrap(), install_id(&b).unwrap());
    }

    // ------------------------------------------------------------- automatic installs

    /// Every condition for an idle install met, just.
    fn safe() -> InstallFacts {
        InstallFacts {
            mode: UpdateMode::Auto,
            pending: true,
            app_idle_secs: Some(IDLE_SECS),
            system_idle_secs: Some(IDLE_SECS + 60),
            other_windows: 0,
            editor_open: false,
            modal_open: false,
            outbox_sending: false,
            next_send_in_secs: None,
            last_attempt_secs_ago: None,
            session_ending: false,
            session_locked_for: None,
            since_wake_secs: None,
        }
    }

    #[test]
    fn an_idle_install_goes_ahead_only_when_everything_is_safe() {
        assert_eq!(idle_install(&safe()), Ok(()));
        // Each condition stops it on its own.
        let cases = [
            (InstallFacts { mode: UpdateMode::Ask, ..safe() }, Wait::NotAutomatic),
            (InstallFacts { mode: UpdateMode::Off, ..safe() }, Wait::NotAutomatic),
            (InstallFacts { pending: false, ..safe() }, Wait::NothingPending),
            (InstallFacts { last_attempt_secs_ago: Some(60), ..safe() }, Wait::TriedRecently),
            (InstallFacts { last_attempt_secs_ago: Some(RETRY_SECS - 1), ..safe() }, Wait::TriedRecently),
            (InstallFacts { session_ending: true, ..safe() }, Wait::SessionEnding),
            (InstallFacts { app_idle_secs: None, ..safe() }, Wait::NoReport),
            (InstallFacts { app_idle_secs: Some(0), ..safe() }, Wait::RecentInput),
            (InstallFacts { app_idle_secs: Some(IDLE_SECS - 1), ..safe() }, Wait::RecentInput),
            (InstallFacts { system_idle_secs: Some(0), ..safe() }, Wait::RecentSystemInput),
            (InstallFacts { system_idle_secs: Some(IDLE_SECS - 1), ..safe() }, Wait::RecentSystemInput),
            (InstallFacts { other_windows: 1, ..safe() }, Wait::WindowOpen),
            (InstallFacts { editor_open: true, ..safe() }, Wait::EditorOpen),
            (InstallFacts { modal_open: true, ..safe() }, Wait::ModalOpen),
            (InstallFacts { outbox_sending: true, ..safe() }, Wait::Sending),
            (InstallFacts { next_send_in_secs: Some(SEND_MARGIN_SECS), ..safe() }, Wait::SendDue),
            (InstallFacts { next_send_in_secs: Some(10), ..safe() }, Wait::SendDue),
            (InstallFacts { next_send_in_secs: Some(-30), ..safe() }, Wait::SendDue),
        ];
        for (facts, wait) in cases {
            assert_eq!(idle_install(&facts), Err(wait), "{facts:?}");
            assert!(!wait.reason().is_empty());
        }
    }

    #[test]
    fn the_idle_limits_sit_where_they_should() {
        assert_eq!((IDLE_SECS, SEND_MARGIN_SECS, RETRY_SECS), (20 * 60, 5 * 60, 24 * 60 * 60));
        // Exactly twenty minutes is enough.
        assert_eq!(idle_install(&InstallFacts { system_idle_secs: Some(IDLE_SECS), ..safe() }), Ok(()));
        // Where the session's idle time isn't known, OtherLook's own decides.
        assert_eq!(idle_install(&InstallFacts { system_idle_secs: None, ..safe() }), Ok(()));
        // A message due just after the margin doesn't hold it up.
        assert_eq!(idle_install(&InstallFacts { next_send_in_secs: Some(SEND_MARGIN_SECS + 1), ..safe() }), Ok(()));
        // A day after the last try it may try again, and a try "in the future" (the clock
        // went back) doesn't block it for ever.
        assert_eq!(idle_install(&InstallFacts { last_attempt_secs_ago: Some(RETRY_SECS), ..safe() }), Ok(()));
        assert_eq!(idle_install(&InstallFacts { last_attempt_secs_ago: Some(-3600), ..safe() }), Ok(()));
    }

    // ------------------------------------------------------------- locked sessions

    /// Locked long enough, with OtherLook's own input recent (that clock stops while locked).
    fn locked() -> InstallFacts {
        InstallFacts {
            app_idle_secs: Some(0),
            system_idle_secs: Some(LOCK_SECS),
            session_locked_for: Some(LOCK_SECS),
            ..safe()
        }
    }

    #[test]
    fn a_locked_session_installs_when_everything_else_is_safe() {
        assert_eq!(LOCK_SECS, 2 * 60);
        assert_eq!(idle_install(&locked()), Ok(()));
        // The lock decides, whatever the session's idle time says: input on the lock screen
        // (a nudged mouse, Hello's camera) resets it, as seen live.
        assert_eq!(idle_install(&InstallFacts { system_idle_secs: None, ..locked() }), Ok(()));
        assert_eq!(idle_install(&InstallFacts { system_idle_secs: Some(5), ..locked() }), Ok(()));
        let cases = [
            (InstallFacts { session_locked_for: Some(LOCK_SECS - 1), ..locked() }, Wait::RecentlyLocked),
            (InstallFacts { session_locked_for: Some(0), ..locked() }, Wait::RecentlyLocked),
            (InstallFacts { other_windows: 1, ..locked() }, Wait::WindowOpen),
            (InstallFacts { editor_open: true, ..locked() }, Wait::EditorOpen),
            (InstallFacts { modal_open: true, ..locked() }, Wait::ModalOpen),
            (InstallFacts { outbox_sending: true, ..locked() }, Wait::Sending),
            (InstallFacts { next_send_in_secs: Some(SEND_MARGIN_SECS), ..locked() }, Wait::SendDue),
            (InstallFacts { last_attempt_secs_ago: Some(3600), ..locked() }, Wait::TriedRecently),
            (InstallFacts { mode: UpdateMode::Ask, ..locked() }, Wait::NotAutomatic),
            (InstallFacts { pending: false, ..locked() }, Wait::NothingPending),
            (InstallFacts { session_ending: true, ..locked() }, Wait::SessionEnding),
            (InstallFacts { app_idle_secs: None, ..locked() }, Wait::NoReport),
        ];
        for (facts, wait) in cases {
            assert_eq!(idle_install(&facts), Err(wait), "{facts:?}");
            assert!(!wait.reason().is_empty());
        }
    }

    #[test]
    fn a_lock_starts_one_timer_and_an_unlock_cancels_it() {
        let mut s = Session::default();
        assert_eq!((s.locked_for(10), s.since_wake(10)), (None, None));
        assert!(s.apply(SessionEvent::Lock, 100), "a lock starts a timer");
        let timer = s.generation();
        assert_eq!(s.locked_for(100 + LOCK_SECS), Some(LOCK_SECS));
        // A repeated lock is the same lock: same time, same timer.
        assert!(!s.apply(SessionEvent::Lock, 150));
        assert_eq!((s.generation(), s.locked_for(220)), (timer, Some(120)));
        // Unlocked before the timer fired: it is stale, and nothing is locked.
        assert!(!s.apply(SessionEvent::Unlock, 160));
        assert_ne!(s.generation(), timer);
        assert_eq!((s.locked_for(400), s.since_wake(400)), (None, Some(240)));
        // So the decision falls back to the idle rules, which the user's input stops...
        let back =
            InstallFacts { session_locked_for: None, app_idle_secs: Some(5), since_wake_secs: Some(5), ..locked() };
        assert_eq!(idle_install(&back), Err(Wait::RecentInput));
        // ...and even with stale idle clocks (no input reached them yet), the unlock itself
        // counts as the user coming back.
        let stale = InstallFacts { session_locked_for: None, since_wake_secs: Some(30), ..safe() };
        assert_eq!(idle_install(&stale), Err(Wait::JustWoke));
        assert_eq!(idle_install(&InstallFacts { since_wake_secs: Some(IDLE_SECS), ..stale }), Ok(()));
    }

    #[test]
    fn a_resume_makes_every_timer_start_again() {
        let mut s = Session::default();
        assert!(s.apply(SessionEvent::Lock, 0));
        let before_sleep = s.generation();
        // Asleep: the lock timer is stale and no new one starts.
        assert!(!s.apply(SessionEvent::Suspend, 30));
        assert_ne!(s.generation(), before_sleep);
        let asleep = s.generation();
        // Hours later it wakes, still locked: a fresh timer, measured from the resume.
        assert!(s.apply(SessionEvent::Resume, 30_000));
        assert_ne!(s.generation(), asleep);
        assert_eq!((s.locked_for(30_000), s.since_wake(30_000)), (Some(30_000), Some(0)));
        // The lock has lasted all night, but the computer only just woke: wait.
        let woke = InstallFacts {
            session_locked_for: s.locked_for(30_010),
            since_wake_secs: s.since_wake(30_010),
            ..locked()
        };
        assert_eq!(idle_install(&woke), Err(Wait::JustWoke));
        // Nor can the idle watch, whose clocks ran on through the sleep.
        let stale = InstallFacts {
            app_idle_secs: Some(30_000),
            system_idle_secs: Some(30_000),
            since_wake_secs: Some(10),
            ..safe()
        };
        assert_eq!(idle_install(&stale), Err(Wait::JustWoke));
        // Locked for LOCK_SECS after the wake, it may.
        let t = 30_000 + LOCK_SECS;
        let later = InstallFacts { session_locked_for: s.locked_for(t), since_wake_secs: s.since_wake(t), ..locked() };
        assert_eq!(idle_install(&later), Ok(()));
        // Woken but not locked: a resume starts no timer.
        let mut open = Session::default();
        assert!(!open.apply(SessionEvent::Resume, 5));
        assert_eq!(open.since_wake(5), Some(0));
    }

    #[test]
    fn the_session_events_read_what_the_debug_hook_sends() {
        for (name, event) in [
            ("lock", SessionEvent::Lock),
            ("unlock", SessionEvent::Unlock),
            ("suspend", SessionEvent::Suspend),
            ("resume", SessionEvent::Resume),
        ] {
            assert_eq!(serde_json::from_value::<SessionEvent>(serde_json::json!(name)).unwrap(), event);
        }
    }

    #[test]
    fn a_check_runs_on_waking_only_when_one_is_overdue() {
        assert_eq!(CHECK_EVERY_SECS, 4 * 60 * 60);
        assert!(check_due(UpdateMode::Auto, false, None));
        assert!(check_due(UpdateMode::Ask, false, Some(CHECK_EVERY_SECS + 1)));
        assert!(check_due(UpdateMode::Auto, false, Some(10 * 60 * 60)), "after a long sleep");
        assert!(!check_due(UpdateMode::Auto, false, Some(CHECK_EVERY_SECS)));
        assert!(!check_due(UpdateMode::Auto, false, Some(60)));
        assert!(!check_due(UpdateMode::Off, false, None), "updates are off");
        assert!(!check_due(UpdateMode::Auto, true, None), "one is already waiting");
        assert!(check_due(UpdateMode::Auto, false, Some(-60)), "the clock went back");
    }

    // ------------------------------------------------------------- the nudge

    const DAY: i64 = 24 * 60 * 60;

    #[test]
    fn the_nudge_comes_after_three_days_and_later_puts_it_off_three_more() {
        assert_eq!(NUDGE_AFTER_SECS, 3 * DAY);
        // Not before three days.
        assert!(!nudge_due(UpdateMode::Auto, true, Some(3 * DAY - 1), None));
        assert!(!nudge_due(UpdateMode::Auto, true, None, None));
        assert!(nudge_due(UpdateMode::Auto, true, Some(3 * DAY), None));
        // Shown (or put off with "Later") a day ago: not again yet.
        assert!(!nudge_due(UpdateMode::Auto, true, Some(4 * DAY), Some(DAY)));
        assert!(!nudge_due(UpdateMode::Auto, true, Some(6 * DAY - 1), Some(3 * DAY - 1)));
        // Three days after that, again.
        assert!(nudge_due(UpdateMode::Auto, true, Some(6 * DAY), Some(3 * DAY)));
        // A record from the future does not hold it up for ever.
        assert!(nudge_due(UpdateMode::Auto, true, Some(4 * DAY), Some(-60)));
        // Only in automatic mode, where updates install by themselves.
        assert!(!nudge_due(UpdateMode::Ask, true, Some(9 * DAY), None));
        assert!(!nudge_due(UpdateMode::Off, true, Some(9 * DAY), None));
        assert!(!nudge_due(UpdateMode::Auto, false, Some(9 * DAY), None));
    }

    #[test]
    fn the_wait_is_kept_per_running_version() {
        let now = 10 * DAY;
        let fresh = pending_since(None, "0.1.0", now);
        assert_eq!(fresh, PendingSince { from: "0.1.0".into(), since: now });
        let old = PendingSince { from: "0.1.0".into(), since: 2 * DAY };
        // Another download for the same running version (a newer release, or after a
        // restart) keeps the wait.
        assert_eq!(pending_since(Some(old.clone()), "0.1.0", now), old);
        // A different running version, or a record from the future, starts it again.
        assert_eq!(pending_since(Some(old.clone()), "0.2.0", now).since, now);
        assert_eq!(pending_since(Some(PendingSince { since: now + 60, ..old }), "0.1.0", now).since, now);
        let json = serde_json::to_string(&fresh).unwrap();
        assert_eq!(serde_json::from_str::<PendingSince>(&json).unwrap(), fresh);
    }

    #[test]
    fn restart_now_ignores_idleness_but_not_unsent_work() {
        let busy = InstallFacts {
            mode: UpdateMode::Ask,
            app_idle_secs: Some(0),
            system_idle_secs: Some(0),
            modal_open: true,
            last_attempt_secs_ago: Some(60),
            next_send_in_secs: Some(30),
            ..safe()
        };
        assert_eq!(manual_install(&busy), Ok(()));
        assert_eq!(manual_install(&InstallFacts { app_idle_secs: None, mode: UpdateMode::Off, ..busy.clone() }), Ok(()));
        let cases = [
            (InstallFacts { pending: false, ..busy.clone() }, Wait::NothingPending),
            (InstallFacts { other_windows: 2, ..busy.clone() }, Wait::WindowOpen),
            (InstallFacts { editor_open: true, ..busy.clone() }, Wait::EditorOpen),
            (InstallFacts { outbox_sending: true, ..busy.clone() }, Wait::Sending),
            (InstallFacts { session_ending: true, ..busy.clone() }, Wait::SessionEnding),
        ];
        for (facts, wait) in cases {
            assert_eq!(manual_install(&facts), Err(wait), "{facts:?}");
            assert!(!wait.message().is_empty());
        }
    }

    #[test]
    fn quitting_installs_in_automatic_mode_at_most_once_a_day() {
        let quitting =
            InstallFacts { app_idle_secs: Some(0), system_idle_secs: Some(0), next_send_in_secs: Some(10), ..safe() };
        assert_eq!(quit_install(&quitting), Ok(()));
        let cases = [
            (InstallFacts { mode: UpdateMode::Ask, ..quitting.clone() }, Wait::NotAutomatic),
            (InstallFacts { mode: UpdateMode::Off, ..quitting.clone() }, Wait::NotAutomatic),
            (InstallFacts { pending: false, ..quitting.clone() }, Wait::NothingPending),
            (InstallFacts { last_attempt_secs_ago: Some(3600), ..quitting.clone() }, Wait::TriedRecently),
            (InstallFacts { session_ending: true, ..quitting.clone() }, Wait::SessionEnding),
        ];
        for (facts, wait) in cases {
            assert_eq!(quit_install(&facts), Err(wait), "{facts:?}");
        }
    }

    #[test]
    fn the_mode_comes_from_the_old_toggle_until_it_is_set() {
        use UpdateMode::*;
        // Settings from before: the checkbox only chose whether to check, and was on unless
        // turned off.
        assert_eq!(UpdateMode::from_settings(None, None), Auto);
        assert_eq!(UpdateMode::from_settings(None, Some("true")), Auto);
        assert_eq!(UpdateMode::from_settings(None, Some("false")), Off);
        assert_eq!(UpdateMode::from_settings(None, Some(" FALSE ")), Off);
        assert_eq!(UpdateMode::from_settings(None, Some("something")), Auto);
        // The new setting wins.
        assert_eq!(UpdateMode::from_settings(Some("ask"), Some("false")), Ask);
        assert_eq!(UpdateMode::from_settings(Some("auto"), Some("false")), Auto);
        assert_eq!(UpdateMode::from_settings(Some(" Off "), Some("true")), Off);
        // One it doesn't know falls back to the old toggle.
        assert_eq!(UpdateMode::from_settings(Some("sometimes"), Some("false")), Off);
        assert_eq!(UpdateMode::from_settings(Some(""), None), Auto);
    }

    #[test]
    fn the_mode_is_read_from_the_database() {
        let store = otherlook_engine::Store::open_in_memory().unwrap();
        assert_eq!(UpdateMode::read(&store), UpdateMode::Auto);
        store.set_setting(LEGACY_AUTO_KEY, "false").unwrap();
        assert_eq!(UpdateMode::read(&store), UpdateMode::Off);
        store.set_setting(MODE_KEY, "ask").unwrap();
        assert_eq!(UpdateMode::read(&store), UpdateMode::Ask);
        store.set_setting(MODE_KEY, "auto").unwrap();
        assert_eq!(UpdateMode::read(&store), UpdateMode::Auto);
        // The UI applies the same rules (updates.svelte.ts, updateMode).
        let ui = include_str!("../../ui/src/lib/updates.svelte.ts");
        assert!(ui.contains(&format!("\"{MODE_KEY}\"")) && ui.contains(&format!("\"{LEGACY_AUTO_KEY}\"")));
    }

    #[test]
    fn only_otherlook_writes_its_update_records() {
        for key in [INSTALL_ID_KEY, ATTEMPT_KEY, RESTORE_KEY, PENDING_KEY, NUDGE_KEY] {
            assert!(is_managed_setting(key), "{key}");
        }
        for key in [MODE_KEY, LEGACY_AUTO_KEY, CHANNEL_KEY] {
            assert!(!is_managed_setting(key), "{key}");
        }
    }

    /// Quiet per-user installs, and the hooks: the MCP server stopped first, and OtherLook
    /// started again afterwards only when it asked for that in the environment.
    #[test]
    fn updates_install_quietly_and_relaunch_only_on_request() {
        let conf: serde_json::Value = serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        assert_eq!(conf["plugins"]["updater"]["windows"]["installMode"], "quiet");
        assert_eq!(conf["bundle"]["windows"]["nsis"]["installMode"], "currentUser", "per machine would need UAC");
        let hooks = include_str!("../windows/hooks.nsh");
        assert!(hooks.contains("!macro NSIS_HOOK_PREINSTALL") && hooks.contains("otherlook-mcp.exe"));
        assert!(hooks.contains("!macro NSIS_HOOK_POSTINSTALL"));
        assert!(hooks.contains(&format!("ReadEnvStr $0 {RELAUNCH_ENV}")), "{hooks}");
        assert!(hooks.contains(&format!("\"{RESTORED_ARG}\"")), "{hooks}");
    }

    fn outbox_item(id: i64, status: OutboxStatus, send_at: i64, next_attempt: Option<i64>) -> OutboxItem {
        OutboxItem {
            id,
            account_id: 1,
            subject: "Sample subject".into(),
            to_display: "Sam Sample <sam@example.com>".into(),
            send_at,
            created_at: 0,
            status,
            attempts: 0,
            last_error: None,
            next_attempt,
        }
    }

    #[test]
    fn the_outbox_holds_an_install_while_sending_or_due() {
        use OutboxStatus::*;
        let now = 1_000_000;
        assert_eq!(outbox_facts(&[], now), (false, None));
        let stuck = [
            outbox_item(1, Failed, now + 10, None),
            outbox_item(2, HeldOverdue, now - 10, None),
            outbox_item(3, Unconfirmed, now, None),
        ];
        assert_eq!(outbox_facts(&stuck, now), (false, None), "these never go by themselves");
        let waiting = [outbox_item(1, Scheduled, now + 3600, None), outbox_item(2, Scheduled, now + 120, None)];
        assert_eq!(outbox_facts(&waiting, now), (false, Some(120)));
        // A retry after a failure goes at its next attempt.
        assert_eq!(outbox_facts(&[outbox_item(1, Scheduled, now - 600, Some(now + 900))], now), (false, Some(900)));
        assert_eq!(outbox_facts(&[outbox_item(1, Sending, now - 5, None)], now), (true, None));
    }

    #[test]
    fn the_last_install_is_read_against_the_running_version() {
        let a = Attempt {
            version: "0.2.0".into(),
            from: "0.1.0".into(),
            notes: Some("Sample release notes".into()),
            at: 1,
            failure_logged: false,
        };
        assert_eq!(
            outcome(Some(&a), "0.2.0"),
            Outcome::Updated { version: "0.2.0".into(), notes: Some("Sample release notes".into()) }
        );
        assert_eq!(outcome(Some(&a), "0.1.0"), Outcome::Failed);
        assert_eq!(outcome(Some(&a), "0.3.0"), Outcome::Nothing);
        assert_eq!(outcome(None, "0.2.0"), Outcome::Nothing);
        let json = serde_json::to_string(&a).unwrap();
        assert_eq!(serde_json::from_str::<Attempt>(&json).unwrap(), a);
        let bare: Attempt = serde_json::from_str(r#"{"version":"0.2.0","from":"0.1.0","at":5}"#).unwrap();
        assert_eq!((bare.notes, bare.failure_logged), (None, false));
    }

    #[test]
    fn the_view_comes_back_only_after_a_relaunch() {
        let raw = r#"{"minimised":true,"view":{"section":"calendar","calView":"month"}}"#;
        let r = restore_for_launch(Some(raw), true).unwrap();
        assert!(r.minimised);
        assert_eq!(r.view.unwrap()["section"], "calendar");
        assert_eq!(restore_for_launch(Some(raw), false), None);
        assert_eq!(restore_for_launch(None, true), None);
        assert_eq!(restore_for_launch(Some("not json"), true), None);
        // Only small objects are kept.
        assert!(keep_view(Some(serde_json::json!({"section": "mail", "folder": 3}))).is_some());
        assert_eq!(keep_view(Some(serde_json::json!("mail"))), None);
        assert_eq!(keep_view(Some(serde_json::json!({"x": "a".repeat(MAX_VIEW_BYTES)}))), None);
        assert_eq!(keep_view(None), None);
    }

    #[test]
    fn the_ui_report_reads_what_the_page_sends() {
        let ui: UiReport = serde_json::from_value(serde_json::json!({
            "view": {"section": "mail", "folder": "unified"},
            "editorOpen": true,
            "modalOpen": false,
            "idleMs": 1500
        }))
        .unwrap();
        assert!(ui.editor_open && !ui.modal_open);
        assert_eq!(ui.idle_ms, 1500);
        let empty: UiReport = serde_json::from_value(serde_json::json!({})).unwrap();
        assert!(empty.view.is_none() && empty.idle_ms == 0);
    }

    #[test]
    fn a_native_dialog_counts_while_it_is_open() {
        assert!(!NativeDialog::any_open());
        let first = NativeDialog::open();
        let second = NativeDialog::open();
        drop(first);
        assert!(NativeDialog::any_open());
        drop(second);
        assert!(!NativeDialog::any_open());
    }
}
