//! Recording identity and deterministic candidate matching.
//!
//! ISRC-first matching, Unicode-safe metadata normalization, edition/version
//! handling, featured-artist parsing, duration comparison, fuzzy ranking, and
//! ambiguity policy. The crate has no I/O, provider, clock, or network
//! dependencies.

pub mod duration;
pub mod fuzzy;
pub mod isrc;
pub mod normalize;
pub mod ranking;

pub use duration::{DURATION_TOLERANCE_MS, DurationComparison};
pub use isrc::{IsrcComparison, compare as compare_isrc};
pub use normalize::{
    EditionSignature, MAX_NORMALIZED_LEN, ParsedArtist, ParsedTitle, normalize_text,
};
pub use ranking::{
    CandidateDisposition, CandidateEvaluation, FUZZY_CONFIDENCE_CAP, MatchDecision,
    RankedCandidates, RejectionReason, evaluate_candidate, rank_candidates,
    rank_candidates_ordered,
};
