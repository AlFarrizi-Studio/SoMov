//! Wall-clock abstraction.
//!
//! Business logic receives time through this contract instead of reading
//! `SystemTime` directly. Monotonic time (`Instant`) is deliberately not part of
//! this abstraction; rate limiting and elapsed-time measurement keep their
//! existing monotonic mechanisms.

use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};

use thiserror::Error;

use crate::models::UnixTimestamp;

/// Failure while obtaining wall-clock time.
///
/// Variants are intentionally static and do not expose runtime internals.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum ClockError {
    /// The runtime clock is at or before the Unix epoch.
    #[error("system clock is at or before the Unix epoch")]
    BeforeUnixEpoch,
    /// The runtime clock value cannot be represented as `UnixTimestamp`.
    #[error("system clock value is out of range")]
    Overflow,
    /// The runtime clock is unavailable in this environment.
    #[error("system clock is unavailable")]
    Unavailable,
}

/// Synchronous wall-clock source.
///
/// Native implementations require `Send + Sync` so shared managers and
/// providers remain safe across Tokio workers. On `wasm32-unknown-unknown` the
/// bounds are omitted so a single-threaded runtime clock can implement the same
/// contract.
#[cfg(not(target_arch = "wasm32"))]
pub trait Clock: Send + Sync {
    /// Returns the current Unix timestamp.
    fn now(&self) -> Result<UnixTimestamp, ClockError>;
}

/// Synchronous wall-clock source for `wasm32-unknown-unknown`.
#[cfg(target_arch = "wasm32")]
pub trait Clock {
    /// Returns the current Unix timestamp.
    fn now(&self) -> Result<UnixTimestamp, ClockError>;
}

/// Shared clock handle used by authentication managers and provider adapters.
pub type SharedClock = Arc<dyn Clock>;

/// Deterministic clock for tests and fixed-time execution.
///
/// `ManualClock` never reads the machine clock. It can be fixed, advanced,
/// moved backward, or configured to return an error.
#[derive(Debug)]
pub struct ManualClock {
    seconds: AtomicI64,
    failure: Mutex<Option<ClockError>>,
}

impl ManualClock {
    /// Creates a clock at a raw Unix second value.
    ///
    /// Values at or below zero are stored and reported as
    /// [`ClockError::BeforeUnixEpoch`] by [`Clock::now`], allowing error-path
    /// tests without fabricating a valid timestamp.
    #[must_use]
    pub fn new(seconds: i64) -> Self {
        Self {
            seconds: AtomicI64::new(seconds),
            failure: Mutex::new(None),
        }
    }

    /// Creates a clock fixed at a validated timestamp.
    #[must_use]
    pub fn fixed(timestamp: UnixTimestamp) -> Self {
        Self::new(timestamp.get())
    }

    /// Advances the clock by `seconds` and returns the new value.
    ///
    /// Uses a checked atomic update: it never wraps at the integer boundary.
    pub fn advance(&self, seconds: i64) -> Result<i64, ClockError> {
        let mut current = self.seconds.load(Ordering::SeqCst);
        loop {
            let next = current.checked_add(seconds).ok_or(ClockError::Overflow)?;
            match self
                .seconds
                .compare_exchange(current, next, Ordering::SeqCst, Ordering::SeqCst)
            {
                Ok(_) => return Ok(next),
                Err(actual) => current = actual,
            }
        }
    }

    /// Sets the clock to a raw Unix second value.
    pub fn set(&self, seconds: i64) {
        self.seconds.store(seconds, Ordering::SeqCst);
    }

    /// Sets the clock to a validated timestamp.
    pub fn set_timestamp(&self, timestamp: UnixTimestamp) {
        self.set(timestamp.get());
    }

    /// Makes subsequent [`Clock::now`] calls return `error`.
    pub fn fail_with(&self, error: ClockError) {
        *self.failure.lock().expect("manual clock lock") = Some(error);
    }

    /// Clears a configured failure.
    pub fn clear_failure(&self) {
        *self.failure.lock().expect("manual clock lock") = None;
    }
}

impl Clock for ManualClock {
    fn now(&self) -> Result<UnixTimestamp, ClockError> {
        if let Some(error) = *self.failure.lock().expect("manual clock lock") {
            return Err(error);
        }
        let seconds = self.seconds.load(Ordering::SeqCst);
        UnixTimestamp::new(seconds).map_err(|_| ClockError::BeforeUnixEpoch)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manual_clock_returns_valid_timestamp() {
        let clock = ManualClock::new(1_700_000_000);
        let now = clock.now().expect("timestamp");
        assert_eq!(now.get(), 1_700_000_000);
    }

    #[test]
    fn manual_clock_advances_sets_and_moves_backward() {
        let clock = ManualClock::new(1_000);
        assert_eq!(clock.advance(500).expect("advance"), 1_500);
        assert_eq!(clock.now().expect("timestamp").get(), 1_500);
        clock.set(2_000);
        assert_eq!(clock.now().expect("timestamp").get(), 2_000);
        clock.advance(-750).expect("backward advance");
        assert_eq!(clock.now().expect("timestamp").get(), 1_250);
    }

    #[test]
    fn manual_clock_advance_detects_overflow_without_wrapping() {
        let high = ManualClock::new(i64::MAX);
        assert_eq!(high.advance(1).expect_err("overflow"), ClockError::Overflow);
        assert_eq!(high.now().expect("unchanged").get(), i64::MAX);

        let low = ManualClock::new(i64::MIN);
        assert_eq!(
            low.advance(-1).expect_err("underflow"),
            ClockError::Overflow
        );
        assert_eq!(
            low.now().expect_err("negative timestamp"),
            ClockError::BeforeUnixEpoch
        );
    }

    #[test]
    fn manual_clock_reports_pre_epoch_values() {
        for seconds in [0, -1, i64::MIN] {
            let clock = ManualClock::new(seconds);
            assert_eq!(
                clock.now().expect_err("must reject"),
                ClockError::BeforeUnixEpoch
            );
        }
    }

    #[test]
    fn manual_clock_propagates_and_clears_failure() {
        let clock = ManualClock::new(1_000);
        clock.fail_with(ClockError::Unavailable);
        assert_eq!(clock.now().expect_err("failure"), ClockError::Unavailable);
        clock.clear_failure();
        assert_eq!(clock.now().expect("timestamp").get(), 1_000);
    }

    #[test]
    fn clock_is_object_safe() {
        let clock: SharedClock = Arc::new(ManualClock::new(42));
        assert_eq!(clock.now().expect("timestamp").get(), 42);
    }

    #[test]
    fn clock_error_display_is_sanitized() {
        for error in [
            ClockError::BeforeUnixEpoch,
            ClockError::Overflow,
            ClockError::Unavailable,
        ] {
            let text = format!("{error:?} {error}");
            assert!(!text.contains("token"));
            assert!(!text.contains("secret"));
            assert!(!text.contains("http"));
        }
    }
}
