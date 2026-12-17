//! iCalendar (RFC 5545) events, tasks and invitations.
//!
//! Editing is lossless: the stored text is parsed into a line store (`lines`), only the
//! properties OtherLook models are rewritten, and everything else (VALARMs it can't map,
//! X- properties, VTIMEZONEs, ATTENDEE and ORGANIZER) is written back as it was read.
//! Event and task edits never add or edit ATTENDEE or ORGANIZER, except the user's own
//! PARTSTAT (`set_my_status`); only a meeting's organiser changes them, through `itip`.

mod common;
mod event;
mod invite;
pub mod itip;
mod split;
pub(crate) mod lines;
mod task;
pub(crate) mod tz;

pub use event::{
    apply_event, apply_event_for, delete_occurrence, delete_occurrence_for, expand, override_ids, parse_event, MAX_OCCURRENCES,
};
pub use invite::{
    cancel_occurrences, from_organiser, is_single_occurrence, merge_occurrences, my_attendee_email, only_uid, parse_invitation,
    reply, sequence, set_my_status, supersedes, with_uid, without_method,
};
pub use split::{end_series_before, split_series, split_series_dropping, Split, CHANGED_OCCURRENCES_LOST, MEETING_NOT_SPLIT};
pub use task::{apply_task, parse_task};

use crate::dav_model::AttendeeStatus;

/// One occurrence of an event in a time window.
#[derive(Debug, Clone, PartialEq)]
pub struct Occurrence {
    pub start: i64,
    pub end: i64,
    /// The occurrence's original start (RECURRENCE-ID) for recurring events.
    pub recurrence_id: Option<i64>,
    pub all_day: bool,
    pub title: String,
    pub location: String,
    pub has_attendees: bool,
    /// "busy", "free", "tentative" or "oof".
    pub show_as: String,
    /// (lower-cased email, status) for each attendee.
    pub attendee_statuses: Vec<(String, AttendeeStatus)>,
}

impl Occurrence {
    /// The account owner's status, if one of `emails` is an attendee.
    pub fn my_status_for(&self, emails: &[String]) -> Option<AttendeeStatus> {
        self.attendee_statuses.iter().find(|(e, _)| emails.iter().any(|m| m.trim().eq_ignore_ascii_case(e))).map(|(_, s)| *s)
    }
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_d1031;
