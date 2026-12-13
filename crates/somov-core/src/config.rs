//! Basic configuration schema and validation.
//!
//! Secrets are deliberately absent from this model. Provider tokens and app
//! secrets live in the dedicated secret store; the public configuration only
//! describes routing, quality, cache, and limits.

use serde::{Deserialize, Serialize};

use crate::errors::ConfigError;
use crate::provider::CapabilityStatus;
use crate::quality::Quality;

/// Maximum accepted application name length.
pub const MAX_APP_NAME_LEN: usize = 64;
/// Maximum provider search limit accepted by the resolver.
pub const MAX_SEARCH_LIMIT: usize = 50;
/// Maximum search cache window (one day).
pub const MAX_SEARCH_CACHE_SECONDS: u64 = 86_400;
/// Maximum metadata cache window (seven days).
pub const MAX_METADATA_CACHE_SECONDS: u64 = 604_800;
/// Maximum stream URL cache window (one hour).
pub const MAX_STREAM_CACHE_SECONDS: u64 = 3_600;

/// Top-level configuration.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "ConfigWire")]
pub struct Config {
    /// General application settings.
    pub general: GeneralConfig,
    /// Per-provider settings.
    pub providers: ProvidersConfig,
    /// Resolver behavior.
    pub resolver: ResolverConfig,
}

impl Config {
    /// Parses a TOML document and validates it.
    pub fn from_toml_str(source: &str) -> Result<Self, ConfigError> {
        let wire: ConfigWire = toml::from_str(source).map_err(|error| ConfigError::Parse {
            detail: error.to_string(),
        })?;
        Self::try_from(wire)
    }

    /// Validates all configuration invariants.
    pub fn validate(&self) -> Result<(), ConfigError> {
        let app_name = self.general.app_name.trim();
        if app_name.is_empty() {
            return Err(ConfigError::InvalidField {
                field: "general.app_name",
                detail: "must not be empty".to_owned(),
            });
        }
        if app_name.chars().count() > MAX_APP_NAME_LEN {
            return Err(ConfigError::InvalidField {
                field: "general.app_name",
                detail: format!("must be at most {MAX_APP_NAME_LEN} characters"),
            });
        }

        if !self.resolver.match_threshold.is_finite()
            || !(0.0..=1.0).contains(&self.resolver.match_threshold)
        {
            return Err(ConfigError::InvalidField {
                field: "resolver.match_threshold",
                detail: format!(
                    "must be between 0.0 and 1.0, got {}",
                    self.resolver.match_threshold
                ),
            });
        }
        if !(1..=MAX_SEARCH_LIMIT).contains(&self.resolver.search_limit) {
            return Err(ConfigError::InvalidField {
                field: "resolver.search_limit",
                detail: format!("must be between 1 and {MAX_SEARCH_LIMIT}"),
            });
        }
        if self.resolver.search_cache_seconds > MAX_SEARCH_CACHE_SECONDS {
            return Err(ConfigError::InvalidField {
                field: "resolver.search_cache_seconds",
                detail: format!("must be at most {MAX_SEARCH_CACHE_SECONDS}"),
            });
        }
        if self.resolver.metadata_cache_seconds > MAX_METADATA_CACHE_SECONDS {
            return Err(ConfigError::InvalidField {
                field: "resolver.metadata_cache_seconds",
                detail: format!("must be at most {MAX_METADATA_CACHE_SECONDS}"),
            });
        }
        if self.resolver.stream_cache_seconds > MAX_STREAM_CACHE_SECONDS {
            return Err(ConfigError::InvalidField {
                field: "resolver.stream_cache_seconds",
                detail: format!("must be at most {MAX_STREAM_CACHE_SECONDS}"),
            });
        }

        if self.providers.qobuz.priority == 0 {
            return Err(ConfigError::InvalidField {
                field: "providers.qobuz.priority",
                detail: "must be greater than zero".to_owned(),
            });
        }
        if self.providers.tidal.priority == 0 {
            return Err(ConfigError::InvalidField {
                field: "providers.tidal.priority",
                detail: "must be greater than zero".to_owned(),
            });
        }

        let both_enabled = self.providers.qobuz.enabled && self.providers.tidal.enabled;
        if !both_enabled && !self.providers.qobuz.enabled && !self.providers.tidal.enabled {
            return Err(ConfigError::NoProvidersEnabled);
        }
        if both_enabled {
            if self.providers.qobuz.priority == self.providers.tidal.priority {
                return Err(ConfigError::InvalidField {
                    field: "providers.priority",
                    detail: "Qobuz and Tidal must have different priorities".to_owned(),
                });
            }
            if self.providers.qobuz.priority > self.providers.tidal.priority {
                return Err(ConfigError::PrimaryOrder);
            }
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(default, deny_unknown_fields)]
struct ConfigWire {
    general: GeneralConfig,
    providers: ProvidersConfig,
    resolver: ResolverConfig,
}

impl Default for ConfigWire {
    fn default() -> Self {
        let config = Config::default();
        Self {
            general: config.general,
            providers: config.providers,
            resolver: config.resolver,
        }
    }
}

impl TryFrom<ConfigWire> for Config {
    type Error = ConfigError;

    fn try_from(wire: ConfigWire) -> Result<Self, Self::Error> {
        let config = Self {
            general: wire.general,
            providers: wire.providers,
            resolver: wire.resolver,
        };
        config.validate()?;
        Ok(config)
    }
}

/// General application settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct GeneralConfig {
    /// Display name.
    pub app_name: String,
    /// Whether the resolver may fall back to the secondary provider.
    pub auto_failover: bool,
    /// Default quality preset when a host does not specify one.
    pub default_quality: Quality,
}

impl Default for GeneralConfig {
    fn default() -> Self {
        Self {
            app_name: "SoMov".to_owned(),
            auto_failover: true,
            default_quality: Quality::Best,
        }
    }
}

/// Provider routing settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ProvidersConfig {
    /// Qobuz settings.
    pub qobuz: ProviderConfig,
    /// Tidal settings.
    pub tidal: ProviderConfig,
}

impl Default for ProvidersConfig {
    fn default() -> Self {
        Self {
            qobuz: ProviderConfig {
                enabled: true,
                priority: 1,
                allow_experimental: false,
            },
            tidal: ProviderConfig {
                enabled: true,
                priority: 2,
                allow_experimental: false,
            },
        }
    }
}

/// Settings for one provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ProviderConfig {
    /// Whether the operator has enabled this provider.
    pub enabled: bool,
    /// Priority; lower numbers are tried first.
    pub priority: u8,
    /// Whether Experimental capabilities may be used. Supported capabilities
    /// remain available without this opt-in.
    pub allow_experimental: bool,
}

impl Default for ProviderConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            priority: 1,
            allow_experimental: false,
        }
    }
}

impl ProviderConfig {
    /// Returns true when the provider is enabled and the capability status is
    /// usable under this provider's experimental opt-in.
    #[must_use]
    pub const fn allows(&self, status: CapabilityStatus) -> bool {
        self.enabled && status.is_usable(self.allow_experimental)
    }
}

/// Resolver behavior.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ResolverConfig {
    /// Minimum confidence for automatic selection.
    pub match_threshold: f32,
    /// Maximum candidates requested from a provider.
    pub search_limit: usize,
    /// Search cache TTL in seconds. Zero disables the cache.
    pub search_cache_seconds: u64,
    /// Track metadata cache TTL in seconds. Zero disables the cache.
    pub metadata_cache_seconds: u64,
    /// Maximum signed-stream URL cache TTL in seconds.
    pub stream_cache_seconds: u64,
}

impl Default for ResolverConfig {
    fn default() -> Self {
        Self {
            match_threshold: 0.90,
            search_limit: 25,
            search_cache_seconds: 600,
            metadata_cache_seconds: 3_600,
            stream_cache_seconds: 300,
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::needless_raw_string_hashes)]

    use super::*;

    const FULL_CONFIG: &str = r#"
[general]
app_name = "SoMov Test"
auto_failover = false
default_quality = "max"

[providers.qobuz]
enabled = true
priority = 1

[providers.tidal]
enabled = true
priority = 2

[resolver]
match_threshold = 0.90
search_limit = 25
search_cache_seconds = 600
metadata_cache_seconds = 3600
stream_cache_seconds = 300
"#;

    #[test]
    fn default_config_is_valid() {
        let config = Config::default();
        config.validate().expect("defaults must be valid");
        assert_eq!(config.general.app_name, "SoMov");
        assert!(config.general.auto_failover);
        assert_eq!(config.general.default_quality, Quality::Best);
        assert!(config.providers.qobuz.enabled);
        assert!(config.providers.tidal.enabled);
        assert_eq!(config.providers.qobuz.priority, 1);
        assert_eq!(config.providers.tidal.priority, 2);
        assert!(!config.providers.qobuz.allow_experimental);
        assert!(!config.providers.tidal.allow_experimental);
        assert_eq!(config.resolver.match_threshold, 0.90);
        assert_eq!(config.resolver.search_limit, 25);
    }

    #[test]
    fn parses_full_configuration() {
        let config = Config::from_toml_str(FULL_CONFIG).expect("valid TOML");
        assert_eq!(config.general.app_name, "SoMov Test");
        assert!(!config.general.auto_failover);
        assert_eq!(config.general.default_quality, Quality::Best);
        assert_eq!(config.resolver.stream_cache_seconds, 300);
    }

    #[test]
    fn partial_configuration_uses_defaults() {
        let config = Config::from_toml_str(
            r#"
[general]
app_name = "Custom"
"#,
        )
        .expect("partial TOML");
        assert_eq!(config.general.app_name, "Custom");
        assert!(config.general.auto_failover);
        assert_eq!(config.general.default_quality, Quality::Best);
        assert_eq!(config.providers.qobuz.priority, 1);
        assert_eq!(config.providers.tidal.priority, 2);
        assert_eq!(config.resolver.search_limit, 25);
    }

    #[test]
    fn rejects_unknown_fields() {
        let error = Config::from_toml_str(
            r#"
[general]
app_name = "SoMov"
unexpected = true
"#,
        )
        .expect_err("unknown field");
        assert!(matches!(error, ConfigError::Parse { .. }));
    }

    #[test]
    fn accepts_quality_aliases_in_configuration() {
        for (alias, expected) in [
            ("max", Quality::Best),
            ("HI_RES_LOSSLESS", Quality::HiResLossless),
            ("flac", Quality::Lossless),
            ("320", Quality::High),
        ] {
            let source = format!(
                r#"
[general]
app_name = "SoMov"
default_quality = "{alias}"
"#
            );
            let config = Config::from_toml_str(&source).expect("valid alias");
            assert_eq!(config.general.default_quality, expected);
        }
    }

    #[test]
    fn rejects_invalid_quality() {
        let error = Config::from_toml_str(
            r#"
[general]
app_name = "SoMov"
default_quality = "ultra"
"#,
        )
        .expect_err("invalid quality");
        assert!(matches!(error, ConfigError::Parse { .. }));
    }

    #[test]
    fn rejects_empty_or_long_app_name() {
        assert!(matches!(
            Config::from_toml_str(
                r#"
[general]
app_name = "   "
"#
            ),
            Err(ConfigError::InvalidField {
                field: "general.app_name",
                ..
            })
        ));
        let long_name = "x".repeat(MAX_APP_NAME_LEN + 1);
        let source = format!(
            r#"
[general]
app_name = "{long_name}"
"#
        );
        assert!(matches!(
            Config::from_toml_str(&source),
            Err(ConfigError::InvalidField {
                field: "general.app_name",
                ..
            })
        ));
    }

    #[test]
    fn rejects_invalid_match_threshold() {
        for threshold in ["-0.1", "1.1", "nan"] {
            let source = format!(
                r#"
[resolver]
match_threshold = {threshold}
"#
            );
            assert!(
                matches!(
                    Config::from_toml_str(&source),
                    Err(ConfigError::InvalidField {
                        field: "resolver.match_threshold",
                        ..
                    })
                ),
                "threshold {threshold}"
            );
        }
    }

    #[test]
    fn rejects_invalid_search_limit() {
        for limit in [0, MAX_SEARCH_LIMIT + 1] {
            let source = format!(
                r#"
[resolver]
search_limit = {limit}
"#
            );
            assert!(
                matches!(
                    Config::from_toml_str(&source),
                    Err(ConfigError::InvalidField {
                        field: "resolver.search_limit",
                        ..
                    })
                ),
                "limit {limit}"
            );
        }
    }

    #[test]
    fn rejects_cache_windows_above_bounds() {
        for (field, value, max) in [
            (
                "search_cache_seconds",
                MAX_SEARCH_CACHE_SECONDS + 1,
                MAX_SEARCH_CACHE_SECONDS,
            ),
            (
                "metadata_cache_seconds",
                MAX_METADATA_CACHE_SECONDS + 1,
                MAX_METADATA_CACHE_SECONDS,
            ),
            (
                "stream_cache_seconds",
                MAX_STREAM_CACHE_SECONDS + 1,
                MAX_STREAM_CACHE_SECONDS,
            ),
        ] {
            let source = format!(
                r#"
[resolver]
{field} = {value}
"#
            );
            let error = Config::from_toml_str(&source).expect_err(field);
            let detail = match error {
                ConfigError::InvalidField { detail, .. } => detail,
                other => panic!("unexpected error: {other}"),
            };
            assert!(detail.contains(&max.to_string()), "{field}");
        }
    }

    #[test]
    fn rejects_configuration_with_no_enabled_providers() {
        let error = Config::from_toml_str(
            r#"
[providers.qobuz]
enabled = false

[providers.tidal]
enabled = false
"#,
        )
        .expect_err("no providers");
        assert_eq!(error, ConfigError::NoProvidersEnabled);
    }

    #[test]
    fn rejects_zero_priority() {
        assert!(matches!(
            Config::from_toml_str(
                r#"
[providers.qobuz]
priority = 0
"#
            ),
            Err(ConfigError::InvalidField {
                field: "providers.qobuz.priority",
                ..
            })
        ));
    }

    #[test]
    fn rejects_duplicate_priorities() {
        let error = Config::from_toml_str(
            r#"
[providers.qobuz]
priority = 1

[providers.tidal]
priority = 1
"#,
        )
        .expect_err("duplicate priority");
        assert!(matches!(
            error,
            ConfigError::InvalidField {
                field: "providers.priority",
                ..
            }
        ));
    }

    #[test]
    fn rejects_tidal_before_qobuz() {
        let error = Config::from_toml_str(
            r#"
[providers.qobuz]
priority = 2

[providers.tidal]
priority = 1
"#,
        )
        .expect_err("tidal first");
        assert_eq!(error, ConfigError::PrimaryOrder);
    }

    #[test]
    fn allows_tidal_as_the_only_provider() {
        let config = Config::from_toml_str(
            r#"
[providers.qobuz]
enabled = false

[providers.tidal]
enabled = true
priority = 1
"#,
        )
        .expect("tidal-only config");
        assert!(!config.providers.qobuz.enabled);
        assert!(config.providers.tidal.enabled);
    }

    #[test]
    fn configuration_serializes_and_reparses() {
        let config = Config::default();
        let encoded = toml::to_string(&config).expect("serialize");
        let decoded = Config::from_toml_str(&encoded).expect("reparse");
        assert_eq!(decoded, config);
    }

    #[test]
    fn parses_experimental_opt_in() {
        let config = Config::from_toml_str(
            r#"
[providers.qobuz]
enabled = true
priority = 1
allow_experimental = true

[providers.tidal]
enabled = true
priority = 2
allow_experimental = true
"#,
        )
        .expect("valid opt-in");
        assert!(config.providers.qobuz.allow_experimental);
        assert!(config.providers.tidal.allow_experimental);
    }

    #[test]
    fn provider_config_gates_experimental_capabilities() {
        use crate::provider::CapabilityStatus;

        let mut provider = ProviderConfig::default();
        assert!(!provider.allows(CapabilityStatus::Experimental));
        assert!(provider.allows(CapabilityStatus::Supported));
        provider.allow_experimental = true;
        assert!(provider.allows(CapabilityStatus::Experimental));
        assert!(!provider.allows(CapabilityStatus::Disabled));
        provider.enabled = false;
        assert!(!provider.allows(CapabilityStatus::Supported));
    }

    #[test]
    fn direct_deserialization_validates_config() {
        let source = r#"
[resolver]
match_threshold = 1.5
"#;
        assert!(toml::from_str::<Config>(source).is_err());
    }
}
