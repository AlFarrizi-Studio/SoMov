//! M4 matching contract fixtures.
//!
//! These tests are offline and do not use providers, network, or a database.

use serde_json::Value;
use somov_core::{Isrc, ProviderId, TrackCandidate, TrackQuery};
use somov_matching::{
    CandidateDisposition, MatchDecision, RejectionReason, evaluate_candidate, rank_candidates,
};

const FIXTURES: &str = include_str!("fixtures/matching_cases.json");

#[allow(clippy::cast_possible_truncation)]
fn f64_to_f32(value: f64) -> f32 {
    value as f32
}

fn string_field(value: &Value, field: &str) -> Option<String> {
    value.get(field).and_then(Value::as_str).map(str::to_owned)
}

fn duration_field(value: &Value) -> Option<u64> {
    value.get("duration_ms").and_then(Value::as_u64)
}

fn isrc_field(value: &Value) -> Option<Isrc> {
    string_field(value, "isrc").map(|isrc| Isrc::parse(&isrc).expect("fixture ISRC"))
}

fn query_from(value: &Value) -> TrackQuery {
    TrackQuery::new(
        string_field(value, "title").expect("query title"),
        string_field(value, "artist").unwrap_or_default(),
        string_field(value, "album"),
        duration_field(value),
        isrc_field(value),
    )
    .expect("fixture query is valid")
}

fn candidate_from(value: &Value) -> TrackCandidate {
    TrackCandidate {
        provider: string_field(value, "provider")
            .expect("candidate provider")
            .parse()
            .expect("fixture provider"),
        provider_track_id: string_field(value, "provider_track_id").expect("track id"),
        title: string_field(value, "title").expect("candidate title"),
        artist: string_field(value, "artist").unwrap_or_default(),
        album: string_field(value, "album"),
        duration_ms: duration_field(value),
        isrc: isrc_field(value),
        artwork_url: None,
        hires_available: None,
    }
}

fn expected_disposition(value: &str) -> CandidateDisposition {
    match value {
        "isrc_exact" => CandidateDisposition::IsrcExact,
        "metadata_exact" => CandidateDisposition::MetadataExact,
        "fuzzy" => CandidateDisposition::Fuzzy,
        "rejected" => CandidateDisposition::Rejected,
        other => panic!("unknown expected disposition {other}"),
    }
}

fn expected_reason(value: &str) -> RejectionReason {
    match value {
        "isrc_conflict" => RejectionReason::IsrcConflict,
        "empty_title" => RejectionReason::EmptyTitle,
        "missing_artist" => RejectionReason::MissingArtist,
        "artist_incompatible" => RejectionReason::ArtistIncompatible,
        "featured_artist_conflict" => RejectionReason::FeaturedArtistConflict,
        "edition_mismatch" => RejectionReason::EditionMismatch,
        "title_mismatch" => RejectionReason::TitleMismatch,
        "duration_missing" => RejectionReason::DurationMissing,
        "duration_out_of_tolerance" => RejectionReason::DurationOutOfTolerance,
        "query_isrc_unverified" => RejectionReason::QueryIsrcUnverified,
        "title_similarity_too_low" => RejectionReason::TitleSimilarityTooLow,
        other => panic!("unknown expected reason {other}"),
    }
}

#[test]
fn matching_fixture_cases() {
    let fixtures: Value = serde_json::from_str(FIXTURES).expect("fixture JSON");
    let cases = fixtures["cases"].as_array().expect("cases array");
    assert_ne!(cases.len(), 0);

    for case in cases {
        let name = case["name"].as_str().expect("case name");
        let query = query_from(&case["query"]);
        let candidate = candidate_from(&case["candidate"]);
        let expected = &case["expected"];
        let evaluation = evaluate_candidate(&query, &candidate);

        assert_eq!(
            evaluation.disposition,
            expected_disposition(expected["disposition"].as_str().expect("disposition")),
            "{name}: disposition"
        );

        if let Some(reason) = expected.get("reason").and_then(Value::as_str) {
            assert_eq!(
                evaluation.reason,
                Some(expected_reason(reason)),
                "{name}: reason"
            );
        } else {
            assert_eq!(evaluation.reason, None, "{name}: unexpected reason");
        }

        if let Some(confidence) = expected.get("confidence").and_then(Value::as_f64) {
            let actual = evaluation.confidence.expect("expected confidence");
            let confidence = f64_to_f32(confidence);
            assert!(
                (actual - confidence).abs() < 0.001,
                "{name}: confidence {actual} vs {confidence}"
            );
        }
        if let Some(minimum) = expected.get("confidence_min").and_then(Value::as_f64) {
            let actual = evaluation.confidence.expect("expected confidence");
            let minimum = f64_to_f32(minimum);
            assert!(
                actual >= minimum,
                "{name}: confidence {actual} below minimum {minimum}"
            );
        }
        if let Some(maximum) = expected.get("confidence_max").and_then(Value::as_f64) {
            let actual = evaluation.confidence.expect("expected confidence");
            let maximum = f64_to_f32(maximum);
            assert!(
                actual <= maximum,
                "{name}: confidence {actual} above maximum {maximum}"
            );
        }
    }
}

fn candidate(
    provider: ProviderId,
    track_id: &str,
    title: &str,
    artist: &str,
    duration_ms: u64,
    isrc: Option<&str>,
) -> TrackCandidate {
    TrackCandidate {
        provider,
        provider_track_id: track_id.to_owned(),
        title: title.to_owned(),
        artist: artist.to_owned(),
        album: None,
        duration_ms: Some(duration_ms),
        isrc: isrc.map(|isrc| Isrc::parse(isrc).expect("test ISRC")),
        artwork_url: None,
        hires_available: None,
    }
}

#[test]
fn same_recording_across_providers_is_one_group() {
    let query = TrackQuery::new(
        "Song",
        "Artist",
        None,
        Some(240_000),
        Some(Isrc::parse("USABC2600001").expect("ISRC")),
    )
    .expect("query");
    let qobuz = candidate(
        ProviderId::Qobuz,
        "q1",
        "Song",
        "Artist",
        240_000,
        Some("USABC2600001"),
    );
    let tidal = candidate(
        ProviderId::Tidal,
        "t1",
        "Song",
        "Artist",
        240_000,
        Some("USABC2600001"),
    );
    let ranked = rank_candidates(&query, &[tidal, qobuz], 0.90);
    let MatchDecision::Matched(matched) = ranked.decision else {
        panic!("same ISRC must not be ambiguous");
    };
    assert_eq!(matched.provider, ProviderId::Qobuz);
    assert_eq!(matched.confidence, 1.0);
}

#[test]
fn two_distinct_isrcs_are_ambiguous() {
    let query = TrackQuery::new("Song", "Artist", None, Some(240_000), None).expect("query");
    let first = candidate(
        ProviderId::Qobuz,
        "q1",
        "Song",
        "Artist",
        240_000,
        Some("USABC2600001"),
    );
    let second = candidate(
        ProviderId::Tidal,
        "t1",
        "Song",
        "Artist",
        240_000,
        Some("USABC2600002"),
    );
    let ranked = rank_candidates(&query, &[first, second], 0.90);
    assert_eq!(ranked.decision, MatchDecision::Ambiguous { candidates: 2 });
}

#[test]
fn fuzzy_never_auto_selects_even_above_threshold() {
    let query = TrackQuery::new("Song", "Artist", None, Some(240_000), None).expect("query");
    let close = candidate(ProviderId::Qobuz, "q1", "Songz", "Artist", 240_000, None);
    let ranked = rank_candidates(&query, &[close], 0.10);
    assert_eq!(ranked.decision, MatchDecision::NoMatch);
    assert_eq!(ranked.ranked[0].disposition, CandidateDisposition::Fuzzy);
}

#[test]
fn no_match_and_threshold_behavior() {
    let query = TrackQuery::new("Song", "Artist", None, Some(240_000), None).expect("query");
    let exact = candidate(ProviderId::Qobuz, "q1", "Song", "Artist", 240_000, None);
    assert!(matches!(
        rank_candidates(&query, std::slice::from_ref(&exact), 0.99).decision,
        MatchDecision::NoMatch
    ));
    assert!(matches!(
        rank_candidates(&query, &[exact], 0.90).decision,
        MatchDecision::Matched(_)
    ));
    assert_eq!(
        rank_candidates(&query, &[], 0.90).decision,
        MatchDecision::NoMatch
    );
}

#[test]
fn deterministic_tie_break_uses_provider_and_track_id() {
    let query = TrackQuery::new("Song", "Artist", None, Some(240_000), None).expect("query");
    let tidal = candidate(ProviderId::Tidal, "b", "Song", "Artist", 240_000, None);
    let qobuz_b = candidate(ProviderId::Qobuz, "b", "Song", "Artist", 240_000, None);
    let qobuz_a = candidate(ProviderId::Qobuz, "a", "Song", "Artist", 240_000, None);
    let first = rank_candidates(
        &query,
        &[tidal.clone(), qobuz_b.clone(), qobuz_a.clone()],
        0.90,
    );
    let second = rank_candidates(&query, &[qobuz_a, tidal, qobuz_b], 0.90);
    assert_eq!(
        first
            .ranked
            .iter()
            .map(|evaluation| (evaluation.provider, evaluation.provider_track_id.as_str()))
            .collect::<Vec<_>>(),
        second
            .ranked
            .iter()
            .map(|evaluation| (evaluation.provider, evaluation.provider_track_id.as_str()))
            .collect::<Vec<_>>()
    );
    assert_eq!(first.ranked[0].provider, ProviderId::Qobuz);
    assert_eq!(first.ranked[0].provider_track_id, "a");
}
