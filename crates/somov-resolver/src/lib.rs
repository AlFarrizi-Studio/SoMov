//! Source resolution and quality orchestration.
//!
//! The resolver orchestrates ordered `AudioProvider` calls, deterministic
//! matching, identity-preserving failover, quality classification, and delivery
//! validation. It is portable: no HTTP, filesystem, auth, or runtime adapter is
//! imported here.

pub mod fallback;
pub mod quality;
pub mod resolve;
pub mod search;
pub mod validation;

pub use fallback::{ProviderFailure, allows_failover, failover_candidates, find_provider};
pub use quality::{classify_actual, quality_result_for_stream};
pub use resolve::{
    ResolveReport, ResolveRequest, ResolveTarget, is_fallback, resolve_track, resolve_track_cached,
};
pub use search::{
    RankedCandidate, SearchReport, SearchRequest, failure, search_tracks, search_tracks_cached,
};
pub use validation::validate_stream;
