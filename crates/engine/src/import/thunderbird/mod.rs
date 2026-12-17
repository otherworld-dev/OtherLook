//! Import accounts from a Thunderbird profile. Read-only: the profile is never changed.

pub mod accounts;
mod der;
pub mod nss;
pub mod prefs;
pub mod profiles;
pub mod scan;
pub mod throttle;

pub use accounts::{read_accounts, TbAccountPrefs, TbServerKind, TbSignature};
pub use nss::{unlock, Logins, Unlock};
pub use prefs::{PrefValue, Prefs};
pub use profiles::{find_profiles, is_profile, profiles_in, roots, TbProfile};
pub use scan::{TbAccount, TbScan, TbStatus};
pub use throttle::UnlockThrottle;
