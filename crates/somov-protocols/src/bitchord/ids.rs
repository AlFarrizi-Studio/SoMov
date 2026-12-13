//! Provider-prefixed track identifiers used by BitChord search and stream rows.

use std::fmt;

use somov_core::{MAX_ID_LEN, ProviderId};

use super::error::ProtocolError;

/// Maximum accepted provider track id length.
pub const MAX_PROVIDER_TRACK_ID_LEN: usize = MAX_ID_LEN;
/// Maximum accepted encoded `<provider>:<track-id>` length.
pub const MAX_PREFIXED_TRACK_ID_LEN: usize = MAX_PROVIDER_TRACK_ID_LEN + 8;

/// A decoded `<provider>:<track-id>` identifier.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ProviderTrackId {
    provider: ProviderId,
    track_id: String,
}

impl ProviderTrackId {
    /// Creates an identifier after validating the provider track id.
    pub fn new(provider: ProviderId, track_id: impl Into<String>) -> Result<Self, ProtocolError> {
        let track_id = track_id.into();
        validate_track_id(&track_id)?;
        Ok(Self { provider, track_id })
    }

    /// Parses `/stream/{id}` input, splitting at the first colon.
    ///
    /// The provider prefix is lowercased and must name a configured provider.
    /// Empty, oversized, non-ASCII, percent-encoded, or extra-colon values are
    /// rejected. The track id itself is never URL-encoded a second time.
    pub fn parse(value: &str) -> Result<Self, ProtocolError> {
        let value = value.trim();
        if value.is_empty() {
            return Err(invalid_id());
        }
        if value.chars().count() > MAX_PREFIXED_TRACK_ID_LEN {
            return Err(invalid_id());
        }
        let Some((provider, track_id)) = value.split_once(':') else {
            return Err(invalid_id());
        };
        if provider.trim().is_empty() || track_id.trim().is_empty() || track_id.contains(':') {
            return Err(invalid_id());
        }
        let provider = provider.parse::<ProviderId>().map_err(|_| {
            ProtocolError::bad_request("unknown_provider", "the provider prefix is not supported")
        })?;
        validate_track_id(track_id)?;
        Ok(Self {
            provider,
            track_id: track_id.to_owned(),
        })
    }

    /// Provider that owns the track.
    #[must_use]
    pub const fn provider(&self) -> ProviderId {
        self.provider
    }

    /// Provider-specific track id without the prefix.
    #[must_use]
    pub fn track_id(&self) -> &str {
        &self.track_id
    }

    /// Encodes the identifier as `<provider>:<track-id>`.
    #[must_use]
    pub fn encode(&self) -> String {
        format!("{}:{}", self.provider.as_str(), self.track_id)
    }
}

impl fmt::Display for ProviderTrackId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.encode())
    }
}

/// Encodes a provider track id after validating it.
pub fn encode_track_id(provider: ProviderId, track_id: &str) -> Result<String, ProtocolError> {
    validate_track_id(track_id)?;
    Ok(format!("{}:{track_id}", provider.as_str()))
}

/// Parses a provider-prefixed identifier.
pub fn parse_track_id(value: &str) -> Result<ProviderTrackId, ProtocolError> {
    ProviderTrackId::parse(value)
}

fn validate_track_id(track_id: &str) -> Result<(), ProtocolError> {
    if track_id.trim().is_empty()
        || track_id.chars().count() > MAX_PROVIDER_TRACK_ID_LEN
        || !track_id.chars().all(is_track_id_character)
    {
        return Err(invalid_id());
    }
    Ok(())
}

fn is_track_id_character(character: char) -> bool {
    character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.' | '~')
}

fn invalid_id() -> ProtocolError {
    ProtocolError::bad_request("invalid_track_id", "the track id is not valid")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_both_provider_prefixes() {
        let qobuz = ProviderTrackId::parse("qobuz:123").expect("valid id");
        assert_eq!(qobuz.provider(), ProviderId::Qobuz);
        assert_eq!(qobuz.track_id(), "123");
        assert_eq!(qobuz.encode(), "qobuz:123");

        let tidal = ProviderTrackId::parse("TIDAL:abc-def_1.2~3").expect("valid id");
        assert_eq!(tidal.provider(), ProviderId::Tidal);
        assert_eq!(tidal.track_id(), "abc-def_1.2~3");
        assert_eq!(tidal.encode(), "tidal:abc-def_1.2~3");
    }

    #[test]
    fn encoding_round_trips() {
        let encoded = encode_track_id(ProviderId::Qobuz, "456").expect("valid");
        assert_eq!(encoded, "qobuz:456");
        assert_eq!(
            parse_track_id(&encoded).expect("parse").provider(),
            ProviderId::Qobuz
        );
        assert_eq!(
            ProviderTrackId::new(ProviderId::Tidal, "789")
                .expect("valid")
                .to_string(),
            "tidal:789"
        );
    }

    #[test]
    fn rejects_empty_missing_colon_extra_colon_and_unknown_provider() {
        for value in ["", " ", "qobuz", "qobuz:", ":123", "qobuz:1:2"] {
            let error = ProviderTrackId::parse(value).expect_err(value);
            assert_eq!(error.status_code(), 400);
            assert_eq!(error.code(), "invalid_track_id");
        }
        let error = ProviderTrackId::parse("spotify:123").expect_err("unknown provider");
        assert_eq!(error.code(), "unknown_provider");
    }

    #[test]
    fn rejects_oversized_malformed_and_percent_encoded_ids() {
        let oversized = "a".repeat(MAX_PROVIDER_TRACK_ID_LEN + 1);
        for value in [
            format!("qobuz:{oversized}"),
            "qobuz:a b".to_owned(),
            "qobuz:12%2F34".to_owned(),
            "qobuz:abc/def".to_owned(),
            "qobuz:abc?def".to_owned(),
            "qobuz:ümlaut".to_owned(),
        ] {
            let error = ProviderTrackId::parse(&value).expect_err(&value);
            assert_eq!(error.code(), "invalid_track_id");
        }
    }
}
