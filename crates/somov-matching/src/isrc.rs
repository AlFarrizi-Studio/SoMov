//! ISRC comparison.
//!
//! Parsing and validation live in `somov-core::Isrc`. This module only defines
//! the comparison outcome used by the matching engine.

use somov_core::Isrc;

/// Result of comparing query and candidate ISRCs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IsrcComparison {
    /// Both sides have an ISRC and they are equal.
    BothEqual,
    /// Both sides have an ISRC and they differ.
    BothDiffer,
    /// Only the query has an ISRC.
    QueryOnly,
    /// Only the candidate has an ISRC.
    CandidateOnly,
    /// Neither side has an ISRC.
    Neither,
}

/// Compares two optional, already-validated ISRC values.
#[must_use]
pub fn compare(query: Option<&Isrc>, candidate: Option<&Isrc>) -> IsrcComparison {
    match (query, candidate) {
        (Some(query), Some(candidate)) if query == candidate => IsrcComparison::BothEqual,
        (Some(_), Some(_)) => IsrcComparison::BothDiffer,
        (Some(_), None) => IsrcComparison::QueryOnly,
        (None, Some(_)) => IsrcComparison::CandidateOnly,
        (None, None) => IsrcComparison::Neither,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn isrc(value: &str) -> Isrc {
        Isrc::parse(value).expect("valid test ISRC")
    }

    #[test]
    fn compares_all_isrc_states() {
        let a = isrc("USABC2600001");
        let b = isrc("USABC2600002");
        assert_eq!(compare(Some(&a), Some(&a)), IsrcComparison::BothEqual);
        assert_eq!(compare(Some(&a), Some(&b)), IsrcComparison::BothDiffer);
        assert_eq!(compare(Some(&a), None), IsrcComparison::QueryOnly);
        assert_eq!(compare(None, Some(&a)), IsrcComparison::CandidateOnly);
        assert_eq!(compare(None, None), IsrcComparison::Neither);
    }
}
