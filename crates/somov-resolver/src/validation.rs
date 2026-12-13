//! Stream validation before a resolved stream leaves the resolver.
//!
//! Provider adapters already validate their own responses. The resolver
//! re-checks the shared invariants so a fake or buggy provider cannot bypass the
//! delivery contract.

use somov_core::{ProviderError, ProviderId, ResolvedStream, SoMovError, UnixTimestamp};

/// Validates identity, structural model invariants, and delivery checks.
pub fn validate_stream(
    stream: &ResolvedStream,
    expected_provider: ProviderId,
    expected_track_id: &str,
    now: UnixTimestamp,
) -> Result<(), SoMovError> {
    if stream.provider != expected_provider {
        return Err(SoMovError::Provider(ProviderError::InvalidResponse {
            provider: expected_provider,
            detail: "resolved stream provider does not match the requested provider".to_owned(),
        }));
    }
    if stream.track_id != expected_track_id {
        return Err(SoMovError::Provider(ProviderError::InvalidResponse {
            provider: expected_provider,
            detail: "resolved stream track id does not match the requested track".to_owned(),
        }));
    }
    stream.validate().map_err(SoMovError::Validation)?;
    stream
        .ensure_deliverable(now)
        .map_err(SoMovError::Delivery)?;
    Ok(())
}
