//! Duration comparison.
//!
//! Durations are milliseconds in the domain. Zero and non-finite inputs are
//! treated as missing defensively; core validation rejects zero for model
//! fields, but provider maps can still be defended here.

/// Strict duration tolerance for metadata matching (five seconds).
pub const DURATION_TOLERANCE_MS: u64 = 5_000;

/// Duration comparison result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DurationComparison {
    /// Both sides have a duration.
    Both {
        /// Absolute difference in milliseconds.
        delta_ms: u64,
    },
    /// Only the query has a duration.
    QueryOnly,
    /// Only the candidate has a duration.
    CandidateOnly,
    /// Neither side has a duration.
    Neither,
}

impl DurationComparison {
    /// Returns the delta when both sides have a duration.
    #[must_use]
    pub const fn delta_ms(self) -> Option<u64> {
        match self {
            Self::Both { delta_ms } => Some(delta_ms),
            Self::QueryOnly | Self::CandidateOnly | Self::Neither => None,
        }
    }

    /// Returns true when both sides exist and are within the strict tolerance.
    #[must_use]
    pub const fn within_tolerance(self) -> bool {
        matches!(self, Self::Both { delta_ms } if delta_ms <= DURATION_TOLERANCE_MS)
    }

    /// Returns true when both sides have any duration.
    #[must_use]
    pub const fn both_present(self) -> bool {
        matches!(self, Self::Both { .. })
    }
}

/// Compares two optional millisecond durations.
#[must_use]
pub fn compare(query: Option<u64>, candidate: Option<u64>) -> DurationComparison {
    match (
        query.filter(|duration| *duration > 0),
        candidate.filter(|duration| *duration > 0),
    ) {
        (Some(query), Some(candidate)) => DurationComparison::Both {
            delta_ms: query.abs_diff(candidate),
        },
        (Some(_), None) => DurationComparison::QueryOnly,
        (None, Some(_)) => DurationComparison::CandidateOnly,
        (None, None) => DurationComparison::Neither,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_present_and_missing_durations() {
        assert_eq!(
            compare(Some(240_000), Some(243_500)),
            DurationComparison::Both { delta_ms: 3_500 }
        );
        assert!(compare(Some(240_000), Some(245_000)).within_tolerance());
        assert!(!compare(Some(240_000), Some(245_001)).within_tolerance());
        assert_eq!(compare(Some(240_000), None), DurationComparison::QueryOnly);
        assert_eq!(
            compare(None, Some(240_000)),
            DurationComparison::CandidateOnly
        );
        assert_eq!(compare(None, None), DurationComparison::Neither);
        assert_eq!(
            compare(Some(0), Some(240_000)),
            DurationComparison::CandidateOnly
        );
    }
}
