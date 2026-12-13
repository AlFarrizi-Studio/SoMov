//! Canonical codec/container mapping and source provenance.
//!
//! Provider responses use inconsistent spellings: `ec-3`, `e-ac-3`, `EAC3`,
//! `mp4a`, `pcm_s16le`, and so on. This module normalizes codecs and containers
//! without conflating them. In particular, WAV, AIFF, and M4A are containers,
//! not codecs.

use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// Canonical audio codec.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Codec {
    /// FLAC lossless.
    Flac,
    /// Apple Lossless.
    Alac,
    /// Linear PCM.
    Pcm,
    /// MPEG Layer III.
    Mp3,
    /// AAC.
    Aac,
    /// Opus.
    Opus,
    /// Vorbis.
    Vorbis,
    /// Dolby Digital Plus (including JOC/Atmos variants).
    Eac3,
    /// Dolby Digital.
    Ac3,
    /// Dolby AC-4.
    Ac4,
    /// Unknown codec spelling; preserved for honest diagnostics.
    Unknown(String),
}

impl Codec {
    /// Parses and canonicalizes a codec spelling.
    ///
    /// `wav`, `aiff`, and `m4a` deliberately become `Unknown`: they are
    /// containers, not intrinsic codecs.
    #[must_use]
    pub fn parse(value: &str) -> Self {
        let normalized = value.trim().to_ascii_lowercase();
        let key: String = normalized
            .chars()
            .filter(|character| !matches!(character, '-' | '_' | ' '))
            .collect();

        match key.as_str() {
            "flac" => Self::Flac,
            "alac" => Self::Alac,
            "pcm" | "lpcm" | "pcm16" | "pcm24" | "pcm32" | "pcms16le" | "pcms24le" | "pcms32le" => {
                Self::Pcm
            }
            "mp3" | "mpeg" | "mpeg1layer3" => Self::Mp3,
            "aac" | "mp4a" | "heaac" | "aaclc" => Self::Aac,
            "opus" => Self::Opus,
            "vorbis" => Self::Vorbis,
            "eac3" | "eac3joc" | "ec3" | "ec3joc" => Self::Eac3,
            "ac3" => Self::Ac3,
            "ac4" => Self::Ac4,
            _ if key.starts_with("mp4a") => Self::Aac,
            _ if key.starts_with("pcm") => Self::Pcm,
            _ => Self::Unknown(normalized),
        }
    }

    /// Returns the canonical codec string.
    #[must_use]
    pub fn as_str(&self) -> &str {
        match self {
            Self::Flac => "flac",
            Self::Alac => "alac",
            Self::Pcm => "pcm",
            Self::Mp3 => "mp3",
            Self::Aac => "aac",
            Self::Opus => "opus",
            Self::Vorbis => "vorbis",
            Self::Eac3 => "eac3",
            Self::Ac3 => "ac3",
            Self::Ac4 => "ac4",
            Self::Unknown(value) => value,
        }
    }

    /// Returns true only for codecs that are intrinsically lossless.
    #[must_use]
    pub fn is_lossless(&self) -> bool {
        matches!(self, Self::Flac | Self::Alac | Self::Pcm)
    }

    /// Returns true only for codecs that are intrinsically lossy.
    #[must_use]
    pub fn is_lossy(&self) -> bool {
        matches!(
            self,
            Self::Mp3 | Self::Aac | Self::Opus | Self::Vorbis | Self::Eac3 | Self::Ac3 | Self::Ac4
        )
    }

    /// Returns true when the codec was recognized.
    #[must_use]
    pub fn is_known(&self) -> bool {
        !matches!(self, Self::Unknown(_))
    }
}

impl fmt::Display for Codec {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl Serialize for Codec {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for Codec {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = String::deserialize(deserializer)?;
        Ok(Self::parse(&value))
    }
}

/// Canonical audio container.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Container {
    /// Native FLAC stream.
    Flac,
    /// MP3 file.
    Mp3,
    /// MPEG-4 container.
    Mp4,
    /// MPEG-4 audio container (`.m4a`).
    M4a,
    /// WAV container.
    Wav,
    /// AIFF container.
    Aiff,
    /// Ogg container.
    Ogg,
    /// WebM container.
    Webm,
    /// Unknown container spelling; preserved for honest diagnostics.
    Unknown(String),
}

impl Container {
    /// Parses and canonicalizes a container spelling.
    #[must_use]
    pub fn parse(value: &str) -> Self {
        let normalized = value.trim().to_ascii_lowercase();
        match normalized.as_str() {
            "flac" => Self::Flac,
            "mp3" => Self::Mp3,
            "mp4" | "mov" => Self::Mp4,
            "m4a" => Self::M4a,
            "wav" | "wave" => Self::Wav,
            "aiff" | "aif" | "aifc" => Self::Aiff,
            "ogg" | "oga" => Self::Ogg,
            "webm" => Self::Webm,
            _ => Self::Unknown(normalized),
        }
    }

    /// Returns the canonical container string.
    #[must_use]
    pub fn as_str(&self) -> &str {
        match self {
            Self::Flac => "flac",
            Self::Mp3 => "mp3",
            Self::Mp4 => "mp4",
            Self::M4a => "m4a",
            Self::Wav => "wav",
            Self::Aiff => "aiff",
            Self::Ogg => "ogg",
            Self::Webm => "webm",
            Self::Unknown(value) => value,
        }
    }

    /// Returns true when the container was recognized.
    #[must_use]
    pub fn is_known(&self) -> bool {
        !matches!(self, Self::Unknown(_))
    }
}

impl fmt::Display for Container {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl Serialize for Container {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for Container {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = String::deserialize(deserializer)?;
        Ok(Self::parse(&value))
    }
}

/// Provenance of the source that produced a delivered rendition.
///
/// This is deliberately separate from codec losslessness: a FLAC file can be a
/// transcode from a lossy source, and an MP3 can be derived from a lossless
/// master. Only `Lossless` plus a lossless codec allows a verified `Lossless`
/// claim. `ProviderDeclared` records a provider format claim that has not been
/// independently verified and therefore cannot be labelled verified Lossless
/// or Hi-Res.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceProvenance {
    /// The source is independently verified lossless.
    Lossless,
    /// The provider declares a lossless format, but the source is not
    /// independently verified.
    ProviderDeclared,
    /// The source was lossy or is a lossy transcode.
    Lossy,
    /// The source cannot be verified.
    Unknown,
}

impl SourceProvenance {
    /// Returns true only for verified lossless provenance.
    #[must_use]
    pub const fn is_lossless(self) -> bool {
        matches!(self, Self::Lossless)
    }

    /// Returns true when the provider merely declared the format as lossless.
    #[must_use]
    pub const fn is_provider_declared(self) -> bool {
        matches!(self, Self::ProviderDeclared)
    }

    /// Stable identifier used in JSON.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Lossless => "lossless",
            Self::ProviderDeclared => "provider_declared",
            Self::Lossy => "lossy",
            Self::Unknown => "unknown",
        }
    }
}

impl fmt::Display for SourceProvenance {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// Provider-attested lossy tier. A provider may state which lossy tier its
/// rendition belongs to; a codec spelling or MIME type alone is not tier
/// evidence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderLossyTier {
    /// Provider-attested low-tier lossy rendition.
    Low,
    /// Provider-attested normal-tier lossy rendition.
    Normal,
    /// Provider-attested high-tier lossy rendition.
    High,
}

impl ProviderLossyTier {
    /// Stable identifier used in JSON.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Normal => "normal",
            Self::High => "high",
        }
    }
}

impl fmt::Display for ProviderLossyTier {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// Provider-declared quality metadata, kept separate from verified quality
/// flags. A provider declaration may describe codec/resolution or an audited
/// lossy tier, but it does not authorize a verified Lossless or Hi-Res claim.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ProviderDeclaredQuality {
    /// Provider declares the rendition lossless.
    pub is_lossless: bool,
    /// Provider declares the rendition Hi-Res.
    pub is_hi_res: bool,
    /// Provider-attested lossy tier, when the provider contract supplies one.
    #[serde(default)]
    pub lossy_tier: Option<ProviderLossyTier>,
}

/// Returns true when the codec spelling is intrinsically lossless.
#[must_use]
pub fn is_lossless_codec(codec: &str) -> bool {
    Codec::parse(codec).is_lossless()
}

/// Returns true when the codec spelling is intrinsically lossy.
#[must_use]
pub fn is_lossy_codec(codec: &str) -> bool {
    Codec::parse(codec).is_lossy()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codec_aliases_are_canonicalized() {
        for (input, expected, canonical) in [
            ("FLAC", Codec::Flac, "flac"),
            ("alac", Codec::Alac, "alac"),
            ("pcm_s24le", Codec::Pcm, "pcm"),
            ("MP3", Codec::Mp3, "mp3"),
            ("mp4a", Codec::Aac, "aac"),
            ("mp4a.40.2", Codec::Aac, "aac"),
            ("he-aac", Codec::Aac, "aac"),
            ("Opus", Codec::Opus, "opus"),
            ("vorbis", Codec::Vorbis, "vorbis"),
            ("ec-3", Codec::Eac3, "eac3"),
            ("E-AC-3", Codec::Eac3, "eac3"),
            ("ec3-joc", Codec::Eac3, "eac3"),
            ("ac-3", Codec::Ac3, "ac3"),
            ("ac-4", Codec::Ac4, "ac4"),
        ] {
            let parsed = Codec::parse(input);
            assert_eq!(parsed, expected, "{input}");
            assert_eq!(parsed.as_str(), canonical, "{input}");
        }
    }

    #[test]
    fn containers_are_not_codecs() {
        for container in ["wav", "aiff", "m4a"] {
            let codec = Codec::parse(container);
            assert!(matches!(codec, Codec::Unknown(_)), "{container}");
            assert!(!codec.is_lossless(), "{container}");
            assert!(!codec.is_lossy(), "{container}");
            assert!(!is_lossless_codec(container), "{container}");
            assert!(!is_lossy_codec(container), "{container}");
        }
        assert_eq!(Container::parse("wav"), Container::Wav);
        assert_eq!(Container::parse("aiff"), Container::Aiff);
        assert_eq!(Container::parse("m4a"), Container::M4a);
    }

    #[test]
    fn container_aliases_are_canonicalized() {
        for (input, expected, canonical) in [
            ("FLAC", Container::Flac, "flac"),
            ("mp3", Container::Mp3, "mp3"),
            ("mov", Container::Mp4, "mp4"),
            ("M4A", Container::M4a, "m4a"),
            ("wave", Container::Wav, "wav"),
            ("aif", Container::Aiff, "aiff"),
            ("oga", Container::Ogg, "ogg"),
            ("webm", Container::Webm, "webm"),
        ] {
            let parsed = Container::parse(input);
            assert_eq!(parsed, expected, "{input}");
            assert_eq!(parsed.as_str(), canonical, "{input}");
        }
    }

    #[test]
    fn codec_and_container_serde_round_trip() {
        let codec = Codec::Eac3;
        let json = serde_json::to_string(&codec).expect("serialize");
        assert_eq!(json, "\"eac3\"");
        let decoded: Codec = serde_json::from_str("\"EC-3\"").expect("deserialize");
        assert_eq!(decoded, Codec::Eac3);

        let container = Container::M4a;
        let json = serde_json::to_string(&container).expect("serialize");
        assert_eq!(json, "\"m4a\"");
        let decoded: Container = serde_json::from_str("\"M4A\"").expect("deserialize");
        assert_eq!(decoded, Container::M4a);
    }

    #[test]
    fn unknown_codec_is_preserved_honestly() {
        let codec = Codec::parse("weird-codec");
        assert_eq!(codec, Codec::Unknown("weird-codec".to_owned()));
        assert!(!codec.is_known());
        assert!(!codec.is_lossless());
        assert!(!codec.is_lossy());
        assert_eq!(codec.to_string(), "weird-codec");
    }

    #[test]
    fn source_provenance_semantics() {
        assert!(SourceProvenance::Lossless.is_lossless());
        assert!(SourceProvenance::ProviderDeclared.is_provider_declared());
        assert!(!SourceProvenance::ProviderDeclared.is_lossless());
        assert!(!SourceProvenance::Lossy.is_lossless());
        assert!(!SourceProvenance::Unknown.is_lossless());
        assert_eq!(SourceProvenance::Lossless.as_str(), "lossless");
        assert_eq!(
            SourceProvenance::ProviderDeclared.as_str(),
            "provider_declared"
        );
        assert_eq!(
            serde_json::from_str::<SourceProvenance>("\"provider_declared\"").expect("deserialize"),
            SourceProvenance::ProviderDeclared
        );
        assert_eq!(
            serde_json::from_str::<SourceProvenance>("\"lossy\"").expect("deserialize"),
            SourceProvenance::Lossy
        );
    }
}
