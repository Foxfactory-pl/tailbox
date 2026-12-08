//! Exponential backoff with deterministic jitter.

use std::time::Duration;

/// Exponential backoff: attempt `n` waits a random time in `[d/2, d]` where
/// `d = min(base * 2^n, max)`.
///
/// The jitter comes from a small xorshift generator seeded by the caller, so tests are
/// reproducible and no RNG dependency is needed.
///
/// ```
/// use std::time::Duration;
/// use tailbox_sync::backoff::Backoff;
/// let mut b = Backoff::new(Duration::from_secs(1), Duration::from_secs(60), 7);
/// let first = b.next_delay();
/// assert!(first >= Duration::from_millis(500) && first <= Duration::from_secs(1));
/// for _ in 0..20 { assert!(b.next_delay() <= Duration::from_secs(60)); }
/// b.reset();
/// assert_eq!(b.attempts(), 0);
/// ```
#[derive(Debug, Clone)]
pub struct Backoff {
    base: Duration,
    max: Duration,
    attempt: u32,
    rng: u64,
}

impl Backoff {
    /// New backoff; `seed` makes the jitter reproducible (0 is replaced by a constant).
    pub fn new(base: Duration, max: Duration, seed: u64) -> Self {
        Self {
            base,
            max: max.max(base),
            attempt: 0,
            rng: if seed == 0 {
                0x9E37_79B9_7F4A_7C15
            } else {
                seed
            },
        }
    }

    /// Delay before the next attempt; counts the attempt.
    pub fn next_delay(&mut self) -> Duration {
        let factor = 1u32.checked_shl(self.attempt.min(30)).unwrap_or(u32::MAX);
        let full = self.base.saturating_mul(factor).min(self.max);
        self.attempt = self.attempt.saturating_add(1);
        let full_ms = u64::try_from(full.as_millis()).unwrap_or(u64::MAX);
        let half = full_ms / 2;
        let span = full_ms - half;
        let jitter = if span == 0 {
            0
        } else {
            self.next_rand() % (span + 1)
        };
        Duration::from_millis(half + jitter)
    }

    /// Attempts counted since the last [`Backoff::reset`].
    pub const fn attempts(&self) -> u32 {
        self.attempt
    }

    /// Start over after a success.
    pub fn reset(&mut self) {
        self.attempt = 0;
    }

    fn next_rand(&mut self) -> u64 {
        let mut x = self.rng;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.rng = x;
        x
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grows_exponentially_within_bounds() {
        let mut b = Backoff::new(Duration::from_millis(100), Duration::from_secs(10), 1);
        let mut prev_cap = 0;
        for n in 0..12u32 {
            let d = u64::try_from(b.next_delay().as_millis()).unwrap();
            let cap = (100u64 << n).min(10_000);
            assert!(
                d >= cap / 2 && d <= cap,
                "attempt {n}: {d} not in [{}, {cap}]",
                cap / 2
            );
            assert!(cap >= prev_cap);
            prev_cap = cap;
        }
        assert_eq!(b.attempts(), 12);
    }

    #[test]
    fn deterministic_for_a_seed_and_zero_seed_works() {
        let run = |seed| {
            let mut b = Backoff::new(Duration::from_secs(1), Duration::from_secs(30), seed);
            (0..5).map(|_| b.next_delay()).collect::<Vec<_>>()
        };
        assert_eq!(run(42), run(42));
        assert_eq!(run(0).len(), 5);
    }

    #[test]
    fn zero_base_and_huge_attempts_do_not_panic() {
        let mut b = Backoff::new(Duration::ZERO, Duration::ZERO, 3);
        assert_eq!(b.next_delay(), Duration::ZERO);
        let mut b = Backoff::new(Duration::from_secs(1), Duration::from_secs(5), 3);
        for _ in 0..100 {
            assert!(b.next_delay() <= Duration::from_secs(5));
        }
    }
}
