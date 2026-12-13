//! Pages clock backed by the JavaScript runtime `Date.now()` bridge.

use somov_core::{ClockError, UnixTimestamp};

/// Converts JavaScript epoch milliseconds to validated Unix seconds.
pub fn millis_to_timestamp(millis: u64) -> Result<UnixTimestamp, ClockError> {
    let seconds = millis / 1_000;
    if seconds == 0 {
        return Err(ClockError::BeforeUnixEpoch);
    }
    let seconds = i64::try_from(seconds).map_err(|_| ClockError::Overflow)?;
    UnixTimestamp::new(seconds).map_err(|_| ClockError::BeforeUnixEpoch)
}

#[cfg(target_arch = "wasm32")]
pub use wasm::PagesClock;

#[cfg(target_arch = "wasm32")]
mod wasm {
    use somov_core::{Clock, ClockError, UnixTimestamp};

    use crate::host::PagesHost;

    /// Pages wall clock backed by the host `Date.now()` bridge.
    #[derive(Clone)]
    pub struct PagesClock {
        host: PagesHost,
    }

    impl PagesClock {
        /// Creates a clock using the host bridge.
        #[must_use]
        pub const fn new(host: PagesHost) -> Self {
            Self { host }
        }
    }

    impl Clock for PagesClock {
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        fn now(&self) -> std::result::Result<UnixTimestamp, ClockError> {
            let millis = self
                .host
                .now_millis()
                .map_err(|_| ClockError::Unavailable)?;
            if !millis.is_finite()
                || millis < 0.0
                || millis.fract() != 0.0
                || millis > 9_007_199_254_740_991.0
            {
                return Err(ClockError::Overflow);
            }
            super::millis_to_timestamp(millis as u64)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn millis_convert_to_unix_seconds() {
        let timestamp = millis_to_timestamp(1_700_000_000_123).expect("timestamp");
        assert_eq!(timestamp.get(), 1_700_000_000);
    }

    #[test]
    fn epoch_and_subsecond_values_are_rejected() {
        assert_eq!(
            millis_to_timestamp(0).expect_err("epoch"),
            ClockError::BeforeUnixEpoch
        );
        assert_eq!(
            millis_to_timestamp(999).expect_err("subsecond"),
            ClockError::BeforeUnixEpoch
        );
    }
}
