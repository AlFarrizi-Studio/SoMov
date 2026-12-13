//! Candidate evaluation, deterministic ranking, and ambiguity policy.
//!
//! The policy is ISRC-first and intentionally conservative. Fuzzy similarity is
//! ranking-only: it never produces an automatic match. A metadata match needs
//! exact normalized title, equal edition signature, compatible artists, and
//! both durations within five seconds. Conflicting ISRCs always reject.

use std::cmp::Ordering;

use somov_core::{Isrc, MatchMethod, ProviderId, TrackCandidate, TrackMatch, TrackQuery};

use crate::duration::{self, DURATION_TOLERANCE_MS, DurationComparison};
use crate::fuzzy::title_similarity;
use crate::isrc::{self, IsrcComparison};
use crate::normalize::{ParsedArtist, ParsedTitle, normalize_text};

/// Maximum confidence emitted for a fuzzy-ranked candidate.
pub const FUZZY_CONFIDENCE_CAP: f32 = 0.89;

/// Candidate evaluation disposition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CandidateDisposition {
    /// Both sides carry the same ISRC.
    IsrcExact,
    /// Strict normalized metadata match.
    MetadataExact,
    /// Ranking-only similarity.
    Fuzzy,
    /// Hard rejection.
    Rejected,
}

/// Explicit reason for a rejection or a capped fuzzy rank.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RejectionReason {
    /// Both sides carry different ISRCs.
    IsrcConflict,
    /// The normalized title is empty.
    EmptyTitle,
    /// The query or candidate has no artist credit.
    MissingArtist,
    /// Artist credit sets are unrelated or only weakly overlap.
    ArtistIncompatible,
    /// Featured credits conflict across query and candidate.
    FeaturedArtistConflict,
    /// Edition/version descriptors differ.
    EditionMismatch,
    /// Normalized base titles differ.
    TitleMismatch,
    /// One or both durations are missing.
    DurationMissing,
    /// Both durations exist but exceed the strict tolerance.
    DurationOutOfTolerance,
    /// Query has an ISRC but the candidate does not.
    QueryIsrcUnverified,
    /// Fuzzy title similarity is too low to rank.
    TitleSimilarityTooLow,
}

/// One candidate evaluation.
#[derive(Debug, Clone, PartialEq)]
pub struct CandidateEvaluation {
    /// Candidate provider.
    pub provider: ProviderId,
    /// Provider track id.
    pub provider_track_id: String,
    /// Verdict.
    pub disposition: CandidateDisposition,
    /// Confidence for non-rejected verdicts.
    pub confidence: Option<f32>,
    /// Explicit reason for rejection or fuzzy capping.
    pub reason: Option<RejectionReason>,
}

impl CandidateEvaluation {
    /// Returns true when this candidate can participate in auto-selection.
    #[must_use]
    pub const fn is_eligible(&self) -> bool {
        matches!(
            self.disposition,
            CandidateDisposition::IsrcExact | CandidateDisposition::MetadataExact
        )
    }
}

/// Automatic match decision.
#[derive(Debug, Clone, PartialEq)]
pub enum MatchDecision {
    /// Exactly one recording group cleared the threshold.
    Matched(TrackMatch),
    /// No candidate was eligible at the threshold.
    NoMatch,
    /// Distinct recordings cleared the threshold.
    Ambiguous {
        /// Number of distinct recording groups.
        candidates: usize,
    },
}

/// Ranked candidates plus the automatic decision.
#[derive(Debug, Clone, PartialEq)]
pub struct RankedCandidates {
    /// Evaluations in deterministic order (rejected rows may remain).
    pub ranked: Vec<CandidateEvaluation>,
    /// Automatic decision for this list.
    pub decision: MatchDecision,
}

/// Evaluates one query/candidate pair.
#[must_use]
pub fn evaluate_candidate(query: &TrackQuery, candidate: &TrackCandidate) -> CandidateEvaluation {
    let prepared = PreparedQuery::new(query);
    evaluate_prepared(&prepared, candidate).public
}

/// Ranks candidates and decides using the default provider order
/// (`ProviderId` enum order: Qobuz before Tidal).
#[must_use]
pub fn rank_candidates(
    query: &TrackQuery,
    candidates: &[TrackCandidate],
    threshold: f32,
) -> RankedCandidates {
    rank_candidates_ordered(query, candidates, threshold, &[])
}

/// Ranks candidates using an explicit provider priority.
///
/// Providers absent from `provider_order` are tie-broken by `ProviderId` order.
#[must_use]
pub fn rank_candidates_ordered(
    query: &TrackQuery,
    candidates: &[TrackCandidate],
    threshold: f32,
    provider_order: &[ProviderId],
) -> RankedCandidates {
    let prepared = PreparedQuery::new(query);
    let mut seen = Vec::new();
    let mut evaluated: Vec<InternalEvaluation> = Vec::new();

    for candidate in candidates {
        if seen.iter().any(|(provider, id): &(ProviderId, String)| {
            *provider == candidate.provider && *id == candidate.provider_track_id
        }) {
            continue;
        }
        seen.push((candidate.provider, candidate.provider_track_id.clone()));
        evaluated.push(evaluate_prepared(&prepared, candidate));
    }

    evaluated.sort_by(|left, right| compare_evaluations(left, right, provider_order));

    let ranked = evaluated
        .iter()
        .map(|evaluation| evaluation.public.clone())
        .collect();
    let decision = decide(&evaluated, threshold);

    RankedCandidates { ranked, decision }
}

struct PreparedQuery {
    title: ParsedTitle,
    artist: ParsedArtist,
    credits: Vec<String>,
    featured: Vec<String>,
    album_key: Option<String>,
    duration_ms: Option<u64>,
    isrc: Option<Isrc>,
}

impl PreparedQuery {
    fn new(query: &TrackQuery) -> Self {
        let title = ParsedTitle::parse(&query.title);
        let artist = ParsedArtist::parse(&query.artist);
        let credits = effective_credits(&artist, &title);
        let featured = effective_featured(&artist, &title);
        Self {
            title,
            artist,
            credits,
            featured,
            album_key: query
                .album
                .as_deref()
                .map(normalize_text)
                .filter(|album| !album.is_empty()),
            duration_ms: query.duration_ms,
            isrc: query.isrc.clone(),
        }
    }
}

struct InternalEvaluation {
    public: CandidateEvaluation,
    title: ParsedTitle,
    credits: Vec<String>,
    duration_ms: Option<u64>,
    isrc: Option<Isrc>,
}

struct CandidateParsed {
    provider: ProviderId,
    provider_track_id: String,
    title: ParsedTitle,
    artist: ParsedArtist,
    credits: Vec<String>,
    featured: Vec<String>,
    album_key: Option<String>,
    duration_ms: Option<u64>,
    isrc: Option<Isrc>,
}

impl CandidateParsed {
    fn new(candidate: &TrackCandidate) -> Self {
        let title = ParsedTitle::parse(&candidate.title);
        let artist = ParsedArtist::parse(&candidate.artist);
        let credits = effective_credits(&artist, &title);
        let featured = effective_featured(&artist, &title);
        Self {
            provider: candidate.provider,
            provider_track_id: candidate.provider_track_id.clone(),
            title,
            artist,
            credits,
            featured,
            album_key: candidate
                .album
                .as_deref()
                .map(normalize_text)
                .filter(|album| !album.is_empty()),
            duration_ms: candidate.duration_ms,
            isrc: candidate.isrc.clone(),
        }
    }
}

fn effective_credits(artist: &ParsedArtist, title: &ParsedTitle) -> Vec<String> {
    let mut credits = artist.credits.clone();
    credits.extend(title.featured.iter().cloned());
    credits.sort();
    credits.dedup();
    credits
}

fn effective_featured(artist: &ParsedArtist, title: &ParsedTitle) -> Vec<String> {
    let mut featured = artist.featured.clone();
    featured.extend(title.featured.iter().cloned());
    featured.sort();
    featured.dedup();
    featured
}

fn evaluate_prepared(query: &PreparedQuery, candidate: &TrackCandidate) -> InternalEvaluation {
    let candidate_parsed = CandidateParsed::new(candidate);
    let public = evaluate_inner(query, &candidate_parsed);
    InternalEvaluation {
        public,
        title: candidate_parsed.title,
        credits: candidate_parsed.credits,
        duration_ms: candidate_parsed.duration_ms,
        isrc: candidate_parsed.isrc,
    }
}

#[allow(clippy::too_many_lines)]
fn evaluate_inner(query: &PreparedQuery, candidate: &CandidateParsed) -> CandidateEvaluation {
    let isrc = isrc::compare(query.isrc.as_ref(), candidate.isrc.as_ref());
    if isrc == IsrcComparison::BothEqual {
        return evaluation(candidate, CandidateDisposition::IsrcExact, Some(1.0), None);
    }
    if isrc == IsrcComparison::BothDiffer {
        return evaluation(
            candidate,
            CandidateDisposition::Rejected,
            None,
            Some(RejectionReason::IsrcConflict),
        );
    }
    if query.title.base_key.is_empty() || candidate.title.base_key.is_empty() {
        return evaluation(
            candidate,
            CandidateDisposition::Rejected,
            None,
            Some(RejectionReason::EmptyTitle),
        );
    }

    let metadata_result = metadata_gates(query, candidate);
    if let Ok(relation) = &metadata_result
        && isrc != IsrcComparison::QueryOnly
    {
        let confidence = metadata_confidence(query, candidate, *relation);
        return evaluation(
            candidate,
            CandidateDisposition::MetadataExact,
            Some(confidence),
            None,
        );
    }

    let metadata_reason = metadata_result.err();
    let title_score = title_similarity(&query.title.base_key, &candidate.title.base_key);
    if title_score < 0.50 {
        return evaluation(
            candidate,
            CandidateDisposition::Rejected,
            None,
            Some(RejectionReason::TitleSimilarityTooLow),
        );
    }

    let artist_score = if query.artist.credits.is_empty() || candidate.credits.is_empty() {
        0
    } else {
        match artist_relation(query, candidate) {
            Ok(relation) => relation.fuzzy_score(),
            Err(RejectionReason::FeaturedArtistConflict) => {
                return evaluation(
                    candidate,
                    CandidateDisposition::Rejected,
                    None,
                    Some(RejectionReason::FeaturedArtistConflict),
                );
            }
            Err(_) => {
                return evaluation(
                    candidate,
                    CandidateDisposition::Rejected,
                    None,
                    Some(RejectionReason::ArtistIncompatible),
                );
            }
        }
    };

    let duration = duration::compare(query.duration_ms, candidate.duration_ms);
    let duration_score: u16 = match duration {
        DurationComparison::Both { delta_ms } if delta_ms <= 1_000 => 100,
        DurationComparison::Both { delta_ms } if delta_ms <= DURATION_TOLERANCE_MS => 80,
        DurationComparison::Both { delta_ms } if delta_ms <= 10_000 => 40,
        _ => 0,
    };
    let album_score = u16::from(
        query.album_key.is_some()
            && candidate.album_key.is_some()
            && query.album_key == candidate.album_key,
    ) * 100;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let title_score = (title_score * 100.0).round().clamp(0.0, 100.0) as u16;
    let weighted_bp = (u32::from(title_score) * 6_000
        + u32::from(artist_score) * 2_500
        + u32::from(duration_score) * 1_000
        + u32::from(album_score) * 500)
        / 100;
    let mut confidence = confidence_from_bp(u16::try_from(weighted_bp).unwrap_or(u16::MAX));

    let mut reason = metadata_reason;
    if isrc == IsrcComparison::QueryOnly && reason.is_none() {
        reason = Some(RejectionReason::QueryIsrcUnverified);
    }
    if query.title.edition != candidate.title.edition {
        confidence = confidence.min(0.40);
        if reason.is_none() {
            reason = Some(RejectionReason::EditionMismatch);
        }
    }
    confidence = confidence.min(FUZZY_CONFIDENCE_CAP);

    evaluation(
        candidate,
        CandidateDisposition::Fuzzy,
        Some(confidence),
        reason,
    )
}

fn evaluation(
    candidate: &CandidateParsed,
    disposition: CandidateDisposition,
    confidence: Option<f32>,
    reason: Option<RejectionReason>,
) -> CandidateEvaluation {
    CandidateEvaluation {
        provider: candidate.provider,
        provider_track_id: candidate.provider_track_id.clone(),
        disposition,
        confidence,
        reason,
    }
}

fn metadata_gates(
    query: &PreparedQuery,
    candidate: &CandidateParsed,
) -> Result<ArtistRelation, RejectionReason> {
    if query.title.base_key != candidate.title.base_key {
        return Err(RejectionReason::TitleMismatch);
    }
    if query.title.edition != candidate.title.edition {
        return Err(RejectionReason::EditionMismatch);
    }
    if query.artist.credits.is_empty() || candidate.credits.is_empty() {
        return Err(RejectionReason::MissingArtist);
    }
    let relation = artist_relation(query, candidate)?;
    match duration::compare(query.duration_ms, candidate.duration_ms) {
        DurationComparison::Both { delta_ms } if delta_ms <= DURATION_TOLERANCE_MS => {}
        DurationComparison::Both { .. } => return Err(RejectionReason::DurationOutOfTolerance),
        DurationComparison::QueryOnly
        | DurationComparison::CandidateOnly
        | DurationComparison::Neither => return Err(RejectionReason::DurationMissing),
    }
    Ok(relation)
}

#[derive(Debug, Clone, Copy)]
struct ArtistRelation {
    exact: bool,
    role_mismatch: bool,
    extra: bool,
}

impl ArtistRelation {
    const fn fuzzy_score(self) -> u16 {
        if self.exact && !self.role_mismatch {
            100
        } else if !self.extra {
            80
        } else {
            50
        }
    }
}

fn artist_relation(
    query: &PreparedQuery,
    candidate: &CandidateParsed,
) -> Result<ArtistRelation, RejectionReason> {
    if query.credits.is_empty() || candidate.credits.is_empty() {
        return Err(RejectionReason::MissingArtist);
    }

    for featured in &query.featured {
        if !candidate.credits.contains(featured) {
            return Err(RejectionReason::FeaturedArtistConflict);
        }
    }
    for featured in &candidate.featured {
        if !query.credits.contains(featured) {
            return Err(RejectionReason::FeaturedArtistConflict);
        }
    }

    let role_mismatch = query.featured != candidate.featured;
    if query.artist.key == candidate.artist.key || query.credits == candidate.credits {
        return Ok(ArtistRelation {
            exact: true,
            role_mismatch,
            extra: false,
        });
    }

    let query_subset = query
        .credits
        .iter()
        .all(|credit| candidate.credits.contains(credit));
    let candidate_subset = candidate
        .credits
        .iter()
        .all(|credit| query.credits.contains(credit));
    let intersects = query
        .credits
        .iter()
        .any(|credit| candidate.credits.contains(credit));
    if (query_subset || candidate_subset) && intersects {
        Ok(ArtistRelation {
            exact: false,
            role_mismatch,
            extra: true,
        })
    } else {
        Err(RejectionReason::ArtistIncompatible)
    }
}

fn metadata_confidence(
    query: &PreparedQuery,
    candidate: &CandidateParsed,
    relation: ArtistRelation,
) -> f32 {
    let mut basis_points: i32 = 9_500;
    if query.album_key.is_some()
        && candidate.album_key.is_some()
        && query.album_key == candidate.album_key
    {
        basis_points += 100;
    }
    if let DurationComparison::Both { delta_ms } =
        duration::compare(query.duration_ms, candidate.duration_ms)
        && delta_ms <= 1_000
    {
        basis_points += 100;
    }
    if relation.exact && !relation.role_mismatch {
        basis_points += 100;
    }
    if relation.role_mismatch {
        basis_points -= 100;
    }
    if relation.extra {
        basis_points -= 200;
    }
    let clamped = basis_points.clamp(9_000, 9_800);
    confidence_from_bp(u16::try_from(clamped).unwrap_or(9_500))
}

fn confidence_from_bp(basis_points: u16) -> f32 {
    (f32::from(basis_points) / 10_000.0).clamp(0.0, 1.0)
}

fn compare_evaluations(
    left: &InternalEvaluation,
    right: &InternalEvaluation,
    provider_order: &[ProviderId],
) -> Ordering {
    disposition_rank(left.public.disposition)
        .cmp(&disposition_rank(right.public.disposition))
        .then_with(|| {
            right
                .public
                .confidence
                .unwrap_or(0.0)
                .partial_cmp(&left.public.confidence.unwrap_or(0.0))
                .unwrap_or(Ordering::Equal)
        })
        .then_with(|| {
            provider_position(provider_order, left.public.provider)
                .cmp(&provider_position(provider_order, right.public.provider))
        })
        .then_with(|| left.public.provider.cmp(&right.public.provider))
        .then_with(|| {
            left.public
                .provider_track_id
                .cmp(&right.public.provider_track_id)
        })
}

fn disposition_rank(disposition: CandidateDisposition) -> u8 {
    match disposition {
        CandidateDisposition::IsrcExact => 0,
        CandidateDisposition::MetadataExact => 1,
        CandidateDisposition::Fuzzy => 2,
        CandidateDisposition::Rejected => 3,
    }
}

fn provider_position(provider_order: &[ProviderId], provider: ProviderId) -> usize {
    provider_order
        .iter()
        .position(|candidate| *candidate == provider)
        .unwrap_or(provider_order.len())
}

fn decide(evaluations: &[InternalEvaluation], threshold: f32) -> MatchDecision {
    if !threshold.is_finite() || !(0.0..=1.0).contains(&threshold) {
        return MatchDecision::NoMatch;
    }

    let eligible: Vec<&InternalEvaluation> = evaluations
        .iter()
        .filter(|evaluation| {
            evaluation.public.is_eligible()
                && evaluation
                    .public
                    .confidence
                    .is_some_and(|confidence| confidence >= threshold && confidence.is_finite())
        })
        .collect();

    if eligible.is_empty() {
        return MatchDecision::NoMatch;
    }

    let mut groups: Vec<Vec<&InternalEvaluation>> = Vec::new();
    for evaluation in &eligible {
        if let Some(group) = groups.iter_mut().find(|group| {
            group
                .first()
                .is_some_and(|representative| same_recording(representative, evaluation))
        }) {
            group.push(evaluation);
        } else {
            groups.push(vec![*evaluation]);
        }
    }

    if groups.len() > 1 {
        return MatchDecision::Ambiguous {
            candidates: groups.len(),
        };
    }

    let Some(best) = groups.first().and_then(|group| group.first()) else {
        return MatchDecision::NoMatch;
    };
    let method = match best.public.disposition {
        CandidateDisposition::IsrcExact => MatchMethod::IsrcExact,
        CandidateDisposition::MetadataExact => MatchMethod::MetadataExact,
        CandidateDisposition::Fuzzy | CandidateDisposition::Rejected => {
            return MatchDecision::NoMatch;
        }
    };
    let confidence = best.public.confidence.unwrap_or(0.0);
    let isrc_verified = method == MatchMethod::IsrcExact;

    match TrackMatch::new(
        best.public.provider,
        best.public.provider_track_id.clone(),
        confidence,
        method,
        isrc_verified,
    ) {
        Ok(track_match) => MatchDecision::Matched(track_match),
        Err(_) => MatchDecision::NoMatch,
    }
}

fn same_recording(left: &InternalEvaluation, right: &InternalEvaluation) -> bool {
    match (left.isrc.as_ref(), right.isrc.as_ref()) {
        (Some(left), Some(right)) => left == right,
        _ => {
            left.title.base_key == right.title.base_key
                && left.title.edition == right.title.edition
                && left.credits == right.credits
                && match (left.duration_ms, right.duration_ms) {
                    (Some(left), Some(right)) => left.abs_diff(right) <= 2_000,
                    _ => false,
                }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn query(title: &str, artist: &str, duration: u64) -> TrackQuery {
        TrackQuery::new(title, artist, None, Some(duration), None).expect("valid query")
    }

    fn candidate(title: &str, artist: &str, duration: u64) -> TrackCandidate {
        TrackCandidate {
            provider: ProviderId::Qobuz,
            provider_track_id: "1".to_owned(),
            title: title.to_owned(),
            artist: artist.to_owned(),
            album: None,
            duration_ms: Some(duration),
            isrc: None,
            artwork_url: None,
            hires_available: None,
        }
    }

    #[test]
    fn metadata_match_requires_all_gates() {
        let evaluation = evaluate_candidate(
            &query("Song", "Artist", 240_000),
            &candidate("Song", "Artist", 242_000),
        );
        assert_eq!(evaluation.disposition, CandidateDisposition::MetadataExact);
        assert!(
            evaluation
                .confidence
                .is_some_and(|confidence| confidence >= 0.90)
        );

        let missing_duration = {
            let mut candidate = candidate("Song", "Artist", 240_000);
            candidate.duration_ms = None;
            evaluate_candidate(&query("Song", "Artist", 240_000), &candidate)
        };
        assert_eq!(missing_duration.disposition, CandidateDisposition::Fuzzy);
        assert_eq!(
            missing_duration.reason,
            Some(RejectionReason::DurationMissing)
        );
    }

    #[test]
    fn isrc_wins_and_conflict_rejects() {
        let isrc = Isrc::parse("USABC2600001").expect("isrc");
        let mut query = query("Song", "Artist", 240_000);
        query.isrc = Some(isrc.clone());
        let mut matching = candidate("Unrelated", "Other", 10_000);
        matching.isrc = Some(isrc);
        let evaluation = evaluate_candidate(&query, &matching);
        assert_eq!(evaluation.disposition, CandidateDisposition::IsrcExact);
        assert_eq!(evaluation.confidence, Some(1.0));

        let mut conflicting = candidate("Song", "Artist", 240_000);
        conflicting.isrc = Some(Isrc::parse("USABC2600002").expect("isrc"));
        let evaluation = evaluate_candidate(&query, &conflicting);
        assert_eq!(evaluation.disposition, CandidateDisposition::Rejected);
        assert_eq!(evaluation.reason, Some(RejectionReason::IsrcConflict));
    }

    #[test]
    fn edition_and_featured_handling() {
        let live = evaluate_candidate(
            &query("Song", "Artist", 240_000),
            &candidate("Song (Live)", "Artist", 240_000),
        );
        assert_eq!(live.reason, Some(RejectionReason::EditionMismatch));
        assert!(!live.is_eligible());

        let featured = evaluate_candidate(
            &query("Song", "Artist", 240_000),
            &candidate("Song (feat. Guest)", "Artist", 240_000),
        );
        assert_eq!(
            featured.reason,
            Some(RejectionReason::FeaturedArtistConflict)
        );
        assert!(!featured.is_eligible());

        let matching = evaluate_candidate(
            &query("Song (feat. Guest)", "Artist", 240_000),
            &candidate("Song", "Artist, Guest", 240_000),
        );
        assert_eq!(matching.disposition, CandidateDisposition::MetadataExact);
    }

    #[test]
    fn rank_and_ambiguity_are_deterministic() {
        let query = query("Song", "Artist", 240_000);
        let first = TrackCandidate {
            provider: ProviderId::Qobuz,
            provider_track_id: "a".to_owned(),
            title: "Song".to_owned(),
            artist: "Artist".to_owned(),
            album: None,
            duration_ms: Some(240_000),
            isrc: Some(Isrc::parse("USABC2600001").expect("isrc")),
            artwork_url: None,
            hires_available: None,
        };
        let second = TrackCandidate {
            provider: ProviderId::Tidal,
            provider_track_id: "b".to_owned(),
            title: "Song".to_owned(),
            artist: "Artist".to_owned(),
            album: None,
            duration_ms: Some(240_000),
            isrc: Some(Isrc::parse("USABC2600002").expect("isrc")),
            artwork_url: None,
            hires_available: None,
        };
        let ranked = rank_candidates(&query, &[first, second], 0.90);
        assert!(matches!(
            ranked.decision,
            MatchDecision::Ambiguous { candidates: 2 }
        ));
    }
}
