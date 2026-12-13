//! Native wall clock for servers and Vercel Rust Functions.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use somov_core::{Clock, ClockError, UnixTimestamp};

/// Native system clock backed by `SystemTime`.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl SystemClock {
    /// Creates a native system clock.
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

impl Clock for SystemClock {
    fn now(&self) -> Result<UnixTimestamp, ClockError> {
        let duration = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| ClockError::BeforeUnixEpoch)?;
        timestamp_from_duration(duration)
    }
}

fn timestamp_from_duration(duration: Duration) -> Result<UnixTimestamp, ClockError> {
    let seconds = i64::try_from(duration.as_secs()).map_err(|_| ClockError::Overflow)?;
    UnixTimestamp::new(seconds).map_err(|_| ClockError::BeforeUnixEpoch)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn valid_duration_converts_to_timestamp() {
        let timestamp =
            timestamp_from_duration(Duration::from_secs(1_700_000_000)).expect("timestamp");
        assert_eq!(timestamp.get(), 1_700_000_000);
    }

    #[test]
    fn epoch_and_before_epoch_are_rejected() {
        assert_eq!(
            timestamp_from_duration(Duration::ZERO).expect_err("zero"),
            ClockError::BeforeUnixEpoch
        );
    }

    #[test]
    fn overflowing_duration_is_rejected() {
        let too_large = Duration::from_secs(u64::try_from(i64::MAX).expect("i64 max") + 1);
        assert_eq!(
            timestamp_from_duration(too_large).expect_err("overflow"),
            ClockError::Overflow
        );
    }

    #[test]
    fn system_clock_returns_current_positive_timestamp() {
        let timestamp = SystemClock.now().expect("native clock");
        assert!(timestamp.get() > 0);
    }
}
