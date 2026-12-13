//! BitChord addon protocol.
//!
//! `/manifest.json`, `/search`, `/stream/{id}`, host auth errors, and the
//! serializable contract DTOs used by the native server. Mapping helpers are
//! pure: they consume shared resolver/application types and never call
//! providers, match recordings, or perform network I/O.
//!
//! Implementation is M5. BitChord host authentication itself lives in
//! `bitchord_auth`; this module owns the manifest/search/stream contract and
//! error/status helpers.

use somov_core::{Quality, QualityParseError};

mod error;
mod ids;
mod manifest;
mod search;
mod stream;

pub use error::{
    AUTH_REALM, AUTH_SCHEME, AuthChallenge, AuthErrorCode, ErrorBody, MAX_AUTH_DESCRIPTION_LEN,
    ProtocolError,
};
pub use ids::{
    MAX_PREFIXED_TRACK_ID_LEN, MAX_PROVIDER_TRACK_ID_LEN, ProviderTrackId, encode_track_id,
    parse_track_id,
};
pub use manifest::{
    MAX_MANIFEST_ID_LEN, MAX_MANIFEST_RESOURCES, MAX_MANIFEST_SETTINGS, MAX_MANIFEST_TEXT_LEN,
    MAX_SETTING_OPTIONS, Manifest, ManifestOption, ManifestSetting, SOMOV_MANIFEST_ID,
    SOMOV_MANIFEST_NAME,
};
pub use search::{
    AtmosPreference, MAX_SEARCH_ROWS, SearchParams, SearchRequest, SearchResponse, SearchRow,
};
pub use stream::{StreamParams, StreamRequest, StreamResponse, map_stream_response, quality_label};

/// Normalizes a BitChord quality parameter into a core preset.
///
/// BitChord 1.10 and older send `hires` (and its separators variants) to mean
/// "maximum available", not the strict Hi-Res preset. The core deliberately
/// treats `hires` as strict `HiResLossless`, so the adapter translates the
/// legacy value here before calling the resolver.
pub fn normalize_quality(value: &str) -> Result<Quality, QualityParseError> {
    let normalized = value.trim().to_ascii_lowercase();
    if matches!(
        normalized.as_str(),
        "hires" | "hi-res" | "hi_res" | "high-res" | "highres"
    ) {
        return Ok(Quality::Best);
    }
    normalized.parse()
}

pub(crate) fn parse_quality(value: Option<&str>) -> Result<Quality, ProtocolError> {
    match value.map(str::trim) {
        None | Some("") => Ok(Quality::Best),
        Some(value) => normalize_quality(value).map_err(|_| {
            ProtocolError::bad_request("invalid_quality", "the quality value is not recognized")
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_hires_maps_to_best() {
        for value in ["hires", "hi-res", "hi_res", "high-res", "highres", "HI-RES"] {
            assert_eq!(
                normalize_quality(value).expect("legacy value"),
                Quality::Best,
                "{value}"
            );
        }
    }

    #[test]
    fn strict_hires_and_other_values_remain_unambiguous() {
        assert_eq!(
            normalize_quality("hi_res_lossless").expect("strict value"),
            Quality::HiResLossless
        );
        assert_eq!(
            normalize_quality("HI_RES_LOSSLESS").expect("strict value"),
            Quality::HiResLossless
        );
        assert_eq!(normalize_quality("max").expect("max value"), Quality::Best);
        assert_eq!(
            normalize_quality("LOSSLESS").expect("lossless value"),
            Quality::Lossless
        );
        assert_eq!(
            normalize_quality("HIGH").expect("high value"),
            Quality::High
        );
        assert_eq!(normalize_quality("LOW").expect("low value"), Quality::Low);
    }

    #[test]
    fn unknown_quality_is_rejected() {
        assert!(normalize_quality("ultra").is_err());
    }

    #[test]
    fn missing_quality_defaults_to_best() {
        assert_eq!(parse_quality(None).expect("default"), Quality::Best);
        assert_eq!(parse_quality(Some(" ")).expect("blank"), Quality::Best);
        assert_eq!(
            parse_quality(Some("ultra")).expect_err("unknown").code(),
            "invalid_quality"
        );
    }
}
