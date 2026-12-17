pub mod ical;
pub mod recur;
pub mod vcard;

// Task A1: DAV client, discovery, sync, local-first ops.
pub(crate) mod client;
pub(crate) mod discovery;
pub(crate) mod loginflow;
pub mod meetings;
pub mod ops;
pub(crate) mod sync;
