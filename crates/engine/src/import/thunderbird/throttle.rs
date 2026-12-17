//! Slows down guessing at Thunderbird primary passwords. Older profiles protect their saved
//! passwords with a single SHA-1 and 3DES, so each guess is cheap, and the right one opens every
//! saved password in the profile. After a wrong primary password the next try is refused,
//! without trying the password, until a wait has passed: 1 s after the first, then doubling up
//! to a minute. Only ten minutes with no wrong tries starts the count over: a right password
//! doesn't, since the window could open a profile it knows (or one with no primary password)
//! between guesses. The state lives in the engine, out of reach of the window asking.
//!
//! There is one wait for all profiles, not one each: on Windows the same folder can be reached
//! by any number of paths (`\\localhost\C$\...`, `\\127.0.0.2\C$\...`, ...) that don't
//! canonicalise to the same thing, so a wait per path could be dodged by changing the path.
//! Only one profile is imported at a time, so sharing the wait costs nothing in practice.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The wait after the first wrong primary password; it doubles with each one after that.
pub const FIRST_WAIT: Duration = Duration::from_secs(1);
/// The longest wait between tries.
pub const MAX_WAIT: Duration = Duration::from_secs(60);
/// How long with no wrong tries before they're forgotten.
pub const FORGET_AFTER: Duration = Duration::from_secs(10 * 60);

/// Where the throttle gets the time from; tests set their own.
pub type Now = Arc<dyn Fn() -> Instant + Send + Sync>;

/// Wrong primary password tries, for all profiles together.
pub struct UnlockThrottle {
    now: Now,
    /// Held from the check until the result is recorded, so tries made at the same time
    /// queue up and then see any wait the one before them earned.
    backoff: Mutex<Backoff>,
}

#[derive(Default)]
struct Backoff {
    /// Wrong tries, none of them more than `FORGET_AFTER` after the one before.
    failures: u32,
    /// When the last wrong try was.
    last_wrong: Option<Instant>,
    /// No try before this.
    until: Option<Instant>,
}

impl Default for UnlockThrottle {
    fn default() -> Self {
        Self::new()
    }
}

impl UnlockThrottle {
    pub fn new() -> UnlockThrottle {
        UnlockThrottle::with_clock(Arc::new(Instant::now))
    }

    pub fn with_clock(now: Now) -> UnlockThrottle {
        UnlockThrottle { now, backoff: Mutex::new(Backoff::default()) }
    }

    /// Runs `attempt` (a try of a primary password on any profile) unless a wrong one was
    /// tried too recently; then it isn't run and the time left to wait comes back instead.
    /// `wrong` says whether the result was a wrong primary password.
    pub fn attempt<T>(&self, attempt: impl FnOnce() -> T, wrong: impl FnOnce(&T) -> bool) -> Result<T, Duration> {
        // A panic while trying leaves nothing half-written here, so a poisoned lock is fine.
        let mut backoff = self.backoff.lock().unwrap_or_else(|e| e.into_inner());
        let now = (self.now)();
        if let Some(until) = backoff.until {
            if now < until {
                return Err(until - now);
            }
        }
        let result = attempt();
        if wrong(&result) {
            let now = (self.now)();
            if backoff.last_wrong.is_some_and(|t| now.duration_since(t) >= FORGET_AFTER) {
                backoff.failures = 0;
            }
            backoff.failures = backoff.failures.saturating_add(1);
            backoff.until = Some(now + wait_after(backoff.failures));
            backoff.last_wrong = Some(now);
        }
        Ok(result)
    }
}

/// The wait after `failures` wrong tries in a row (at least one).
fn wait_after(failures: u32) -> Duration {
    let doublings = failures.saturating_sub(1).min(16);
    FIRST_WAIT.saturating_mul(1 << doublings).min(MAX_WAIT)
}

/// Whole seconds to tell the user to wait, rounded up so trying again then works.
pub fn wait_secs(wait: Duration) -> u64 {
    let secs = wait.as_secs();
    if wait.subsec_nanos() > 0 {
        secs + 1
    } else {
        secs.max(1)
    }
}

/// A clock for tests that only moves when told to.
#[cfg(test)]
pub(crate) struct TestClock {
    start: Instant,
    offset: Arc<Mutex<Duration>>,
}

#[cfg(test)]
impl TestClock {
    pub fn new() -> TestClock {
        TestClock { start: Instant::now(), offset: Arc::new(Mutex::new(Duration::ZERO)) }
    }

    pub fn now(&self) -> Now {
        let (start, offset) = (self.start, self.offset.clone());
        Arc::new(move || start + *offset.lock().unwrap())
    }

    pub fn advance(&self, by: Duration) {
        *self.offset.lock().unwrap() += by;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const WRONG: bool = true;
    const RIGHT: bool = false;

    /// One try of `password_wrong`, through the throttle; the wait if refused.
    fn try_once(t: &UnlockThrottle, password_wrong: bool, tried: &AtomicUsize) -> Result<bool, Duration> {
        t.attempt(
            || {
                tried.fetch_add(1, Ordering::SeqCst);
                password_wrong
            },
            |wrong| *wrong,
        )
    }

    fn secs(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    #[test]
    fn wrong_tries_are_refused_until_the_wait_has_passed() {
        let clock = TestClock::new();
        let t = UnlockThrottle::with_clock(clock.now());
        let tried = AtomicUsize::new(0);

        assert_eq!(try_once(&t, WRONG, &tried), Ok(true));
        // Straight after: refused without the password being tried, even the right one.
        assert_eq!(try_once(&t, WRONG, &tried), Err(secs(1)));
        assert_eq!(try_once(&t, RIGHT, &tried), Err(secs(1)));
        clock.advance(Duration::from_millis(400));
        assert_eq!(try_once(&t, RIGHT, &tried), Err(Duration::from_millis(600)));
        assert_eq!(tried.load(Ordering::SeqCst), 1);

        clock.advance(Duration::from_millis(600));
        assert_eq!(try_once(&t, WRONG, &tried), Ok(true));
        assert_eq!(tried.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn wait_doubles_and_stops_at_a_minute() {
        let clock = TestClock::new();
        let t = UnlockThrottle::with_clock(clock.now());
        let tried = AtomicUsize::new(0);
        let mut waits = Vec::new();
        for _ in 0..9 {
            assert_eq!(try_once(&t, WRONG, &tried), Ok(true));
            let wait = try_once(&t, WRONG, &tried).unwrap_err();
            waits.push(wait.as_secs());
            clock.advance(wait);
        }
        assert_eq!(waits, [1, 2, 4, 8, 16, 32, 60, 60, 60]);
        assert_eq!(tried.load(Ordering::SeqCst), 9);
    }

    #[test]
    fn only_quiet_time_clears_the_count() {
        let clock = TestClock::new();
        let t = UnlockThrottle::with_clock(clock.now());
        let tried = AtomicUsize::new(0);
        for _ in 0..4 {
            try_once(&t, WRONG, &tried).unwrap();
            clock.advance(secs(60));
        }
        // A right password (or a profile with none) goes through once the wait is over, but
        // doesn't start the count over: the window could open such a profile between guesses.
        assert_eq!(try_once(&t, RIGHT, &tried), Ok(false));
        assert_eq!(try_once(&t, RIGHT, &tried), Ok(false));
        assert_eq!(try_once(&t, WRONG, &tried), Ok(true));
        assert_eq!(try_once(&t, RIGHT, &tried), Err(secs(16)));
        // Ten minutes with no wrong tries forgets them.
        clock.advance(FORGET_AFTER);
        assert_eq!(try_once(&t, WRONG, &tried), Ok(true));
        assert_eq!(try_once(&t, RIGHT, &tried), Err(secs(1)));
    }

    #[test]
    fn tries_at_the_same_time_queue_and_see_the_wait() {
        let t = Arc::new(UnlockThrottle::with_clock(TestClock::new().now()));
        let tried = Arc::new(AtomicUsize::new(0));
        let handles: Vec<_> = (0..8)
            .map(|_| {
                let (t, tried) = (t.clone(), tried.clone());
                std::thread::spawn(move || {
                    t.attempt(
                        || {
                            tried.fetch_add(1, Ordering::SeqCst);
                            std::thread::sleep(Duration::from_millis(20));
                            WRONG
                        },
                        |wrong| *wrong,
                    )
                })
            })
            .collect();
        let results: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        assert_eq!(tried.load(Ordering::SeqCst), 1);
        assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
    }

    #[test]
    fn wait_rounds_up_to_whole_seconds() {
        assert_eq!(wait_secs(Duration::from_millis(1)), 1);
        assert_eq!(wait_secs(secs(1)), 1);
        assert_eq!(wait_secs(Duration::from_millis(1001)), 2);
        assert_eq!(wait_secs(secs(60)), 60);
        assert_eq!(wait_secs(Duration::ZERO), 1);
    }
}
