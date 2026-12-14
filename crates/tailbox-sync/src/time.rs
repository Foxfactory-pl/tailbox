//! The only module that touches `tokio::time` (CONTRIBUTING.md testability rules).
//!
//! Everything else sleeps, times out and reads "now" through these helpers, so tests that run
//! with `#[tokio::test(start_paused = true)]` drive backoffs, the undo window and IDLE timeouts
//! in virtual time.

use std::future::Future;
use std::time::Duration;
use tailbox_core::{Clock, Timestamp};
use tokio::time::Instant;

/// Sleep for `d` (virtual time under a paused test runtime).
pub async fn sleep(d: Duration) {
    tokio::time::sleep(d).await;
}

/// Sleep until the [`Clock`] reaches `at`; returns at once when it already has.
pub async fn sleep_until(clock: &dyn Clock, at: Timestamp) {
    let ms = at.as_millis() - clock.now().as_millis();
    if ms > 0 {
        sleep(Duration::from_millis(ms.unsigned_abs())).await;
    }
}

/// Run `f`, giving up after `d`. `None` means the time ran out.
pub async fn timeout<F: Future>(d: Duration, f: F) -> Option<F::Output> {
    tokio::time::timeout(d, f).await.ok()
}

/// A point in (virtual) time, for loops that wait for a message but only until a deadline.
///
/// ```
/// # #[tokio::main(flavor = "current_thread", start_paused = true)]
/// # async fn main() {
/// use std::time::Duration;
/// use tailbox_sync::time::Deadline;
/// let at = Deadline::after(Duration::from_millis(100));
/// assert_eq!(at.timeout(std::future::pending::<()>()).await, None);
/// # }
/// ```
#[derive(Debug, Clone, Copy)]
pub struct Deadline(Instant);

impl Deadline {
    /// The moment `d` from now.
    pub fn after(d: Duration) -> Self {
        Self(Instant::now() + d)
    }

    /// Run `f` until this deadline. `None` means the deadline came first.
    pub async fn timeout<F: Future>(self, f: F) -> Option<F::Output> {
        tokio::time::timeout_at(self.0, f).await.ok()
    }
}

/// A [`Clock`] that follows tokio's clock from a fixed starting [`Timestamp`].
///
/// Production code may use it with the real wall-clock start (read once by the app through
/// its own `Clock`); tests use it so that the clock and paused tokio time never drift apart.
///
/// ```
/// # #[tokio::main(flavor = "current_thread", start_paused = true)]
/// # async fn main() {
/// use tailbox_core::{Clock, Timestamp};
/// use tailbox_sync::time::{TokioClock, sleep};
/// let clock = TokioClock::starting_at(Timestamp::from_secs(100));
/// sleep(std::time::Duration::from_millis(1500)).await;
/// assert_eq!(clock.now(), Timestamp::from_millis(101_500));
/// # }
/// ```
#[derive(Debug, Clone, Copy)]
pub struct TokioClock {
    base: Timestamp,
    start: Instant,
}

impl TokioClock {
    /// A clock that reads `base` now and advances with tokio time.
    pub fn starting_at(base: Timestamp) -> Self {
        Self {
            base,
            start: Instant::now(),
        }
    }
}

impl Clock for TokioClock {
    fn now(&self) -> Timestamp {
        let ms = i64::try_from(self.start.elapsed().as_millis()).unwrap_or(i64::MAX);
        self.base.plus_millis(ms)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn sleep_until_and_timeout_use_virtual_time() {
        let clock = TokioClock::starting_at(Timestamp::from_secs(10));
        sleep_until(&clock, Timestamp::from_secs(15)).await;
        assert_eq!(clock.now(), Timestamp::from_secs(15));
        sleep_until(&clock, Timestamp::from_secs(1)).await; // in the past: no wait
        assert_eq!(clock.now(), Timestamp::from_secs(15));
        assert_eq!(timeout(Duration::from_secs(1), async { 7 }).await, Some(7));
        let slow = timeout(Duration::from_secs(1), sleep(Duration::from_secs(9))).await;
        assert_eq!(slow, None);
        assert_eq!(clock.now(), Timestamp::from_secs(16));
    }
}
