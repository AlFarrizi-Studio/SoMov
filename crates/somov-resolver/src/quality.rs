//! Quality classification for resolved streams.
//!
//! The classifier mirrors the audited Qobuz helper but operates on the portable
//! `ResolvedStream` rendition. It never upgrades provenance: provider-declared
//! lossless remains `Original`, and a lossy codec without tier evidence remains
//! `Original`.

use somov_core::{
    ProviderError, ProviderLossyTier, Quality, QualityResult, ResolvedStream, SoMovError,
};

/// Classifies the actual quality of a rendition.
#[must_use]
pub fn classify_actual(stream: &ResolvedStream) -> Quality {
    let rendition = &stream.rendition;
    if rendition.is_hi_res {
        return Quality::HiResLossless;
    }
    if rendition.is_lossless {
        return Quality::Lossless;
    }
    if rendition
        .provider_declared
        .is_some_and(|declared| declared.is_lossless)
    {
        return Quality::Original;
    }
    if rendition.codec.is_lossy() {
        return match rendition
            .provider_declared
            .and_then(|declared| declared.lossy_tier)
        {
            Some(ProviderLossyTier::High) => Quality::High,
            Some(ProviderLossyTier::Normal) => Quality::Normal,
            Some(ProviderLossyTier::Low) => Quality::Low,
            None => Quality::Original,
        };
    }
    Quality::Original
}

/// Builds an honest quality result for a resolved stream.
pub fn quality_result_for_stream(
    requested: Quality,
    stream: &ResolvedStream,
    match_confidence: f32,
) -> Result<QualityResult, SoMovError> {
    let actual = classify_actual(stream);
    let reason = quality_reason(requested, actual, stream);
    QualityResult::from_rendition(
        requested,
        actual,
        &stream.rendition,
        stream.provider,
        match_confidence,
        reason,
    )
    .map_err(|_| {
        if requested.requires_lossless() || requested.requires_hi_res() {
            SoMovError::QualityUnavailable {
                provider: stream.provider,
                requested,
            }
        } else {
            SoMovError::Provider(ProviderError::InvalidResponse {
                provider: stream.provider,
                detail: "resolved stream cannot be classified honestly".to_owned(),
            })
        }
    })
}

fn quality_reason(requested: Quality, actual: Quality, stream: &ResolvedStream) -> Option<String> {
    let rendition = &stream.rendition;
    if rendition
        .provider_declared
        .is_some_and(|declared| declared.is_lossless)
        && !rendition.is_lossless
    {
        return Some(
            "Provider-declared lossless; source provenance is unverified, so no verified \
             Lossless/Hi-Res claim"
                .to_owned(),
        );
    }
    if !rendition.codec.is_known() {
        return Some(
            "Codec unknown; quality classification unavailable; reporting native Original stream"
                .to_owned(),
        );
    }
    if rendition.codec.is_lossy()
        && rendition
            .provider_declared
            .and_then(|declared| declared.lossy_tier)
            .is_none()
    {
        return Some(
            "Lossy codec without audited tier evidence; quality tier unclassified, reporting \
             native Original stream"
                .to_owned(),
        );
    }
    if requested == Quality::Best {
        return None;
    }
    if actual != requested {
        return Some(format!("Actual quality is {actual}"));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use somov_core::{
        AudioRendition, Codec, Container, ManifestType, ProviderId, SourceProvenance,
    };

    fn stream(codec: &str, bit_depth: Option<u8>, sample_rate: Option<u32>) -> ResolvedStream {
        let rendition = AudioRendition::new(
            codec,
            codec,
            bit_depth,
            sample_rate,
            None,
            Some(2),
            false,
            SourceProvenance::Lossless,
        )
        .expect("rendition");
        ResolvedStream::new(
            ProviderId::Qobuz,
            "1",
            "https://cdn.qobuz.com/audio.flac",
            ManifestType::None,
            rendition,
        )
        .expect("stream")
    }

    #[test]
    fn classifies_lossless_and_hi_res_honestly() {
        assert_eq!(
            classify_actual(&stream("flac", Some(24), Some(96_000))),
            Quality::HiResLossless
        );
        assert_eq!(
            classify_actual(&stream("flac", Some(16), Some(44_100))),
            Quality::Lossless
        );
        assert_eq!(
            classify_actual(&stream("mp3", Some(16), Some(44_100))),
            Quality::Original
        );
        assert_eq!(
            classify_actual(&stream("application/octet-stream", None, None)),
            Quality::Original
        );
        let _ = (Codec::Mp3, Container::Mp3);
    }
}
