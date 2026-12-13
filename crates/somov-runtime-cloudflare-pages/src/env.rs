//! Pages environment bindings forwarded by the JavaScript bridge.

use serde::Deserialize;

/// Environment values required by the Pages runtime.
///
/// The bridge only forwards a fixed allowlist. Secrets remain local to this
/// request and are never serialized into a response.
#[derive(Debug, Default, Deserialize)]
pub struct PagesEnv {
    /// Configured API key, when present.
    #[serde(rename = "SOMOV_API_KEY")]
    pub api_key: Option<String>,
    /// Explicit anonymous opt-in.
    #[serde(rename = "SOMOV_ALLOW_ANONYMOUS")]
    pub allow_anonymous: Option<String>,
    /// Whether the external Durable Object binding is present.
    #[serde(rename = "TOKEN_STORE_BOUND", default)]
    pub token_store_bound: bool,
    /// Base64 encryption key.
    #[serde(rename = "SOMOV_TOKEN_ENCRYPTION_KEY")]
    pub token_encryption_key: Option<String>,
    /// Active encryption key id.
    #[serde(rename = "SOMOV_TOKEN_ENCRYPTION_KEY_ID")]
    pub token_encryption_key_id: Option<String>,
    /// Previous keys in `id:base64` form.
    #[serde(rename = "SOMOV_TOKEN_ENCRYPTION_PREVIOUS_KEYS")]
    pub token_encryption_previous_keys: Option<String>,
    /// Qobuz application id.
    #[serde(rename = "QOBUZ_APP_ID")]
    pub qobuz_app_id: Option<String>,
    /// Qobuz application secret.
    #[serde(rename = "QOBUZ_APP_SECRET")]
    pub qobuz_app_secret: Option<String>,
    /// Qobuz numeric user id.
    #[serde(rename = "QOBUZ_USER_ID")]
    pub qobuz_user_id: Option<String>,
    /// Initial Qobuz user token.
    #[serde(rename = "QOBUZ_USER_AUTH_TOKEN")]
    pub qobuz_user_auth_token: Option<String>,
    /// Qobuz base URL.
    #[serde(rename = "QOBUZ_BASE_URL")]
    pub qobuz_base_url: Option<String>,
    /// Qobuz user agent.
    #[serde(rename = "QOBUZ_USER_AGENT")]
    pub qobuz_user_agent: Option<String>,
    /// Qobuz experimental opt-in.
    #[serde(rename = "SOMOV_ALLOW_EXPERIMENTAL_QOBUZ")]
    pub qobuz_allow_experimental: Option<String>,
    /// TIDAL client id.
    #[serde(rename = "TIDAL_CLIENT_ID")]
    pub tidal_client_id: Option<String>,
    /// TIDAL client secret.
    #[serde(rename = "TIDAL_CLIENT_SECRET")]
    pub tidal_client_secret: Option<String>,
    /// TIDAL auth URL.
    #[serde(rename = "TIDAL_AUTH_URL")]
    pub tidal_auth_url: Option<String>,
    /// TIDAL API URL.
    #[serde(rename = "TIDAL_API_URL")]
    pub tidal_api_url: Option<String>,
    /// TIDAL user agent.
    #[serde(rename = "TIDAL_USER_AGENT")]
    pub tidal_user_agent: Option<String>,
    /// TIDAL country code.
    #[serde(rename = "TIDAL_COUNTRY_CODE")]
    pub tidal_country_code: Option<String>,
    /// TIDAL experimental opt-in.
    #[serde(rename = "SOMOV_ALLOW_EXPERIMENTAL_TIDAL")]
    pub tidal_allow_experimental: Option<String>,
}

impl PagesEnv {
    /// Parses the bridge environment object.
    pub fn parse(json: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(json)
    }

    /// Returns a trimmed non-empty value.
    #[must_use]
    pub fn value(&self, value: &Option<String>) -> Option<String> {
        value
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
    }

    /// Returns whether a boolean-like value is enabled.
    #[must_use]
    pub fn enabled(value: &Option<String>) -> bool {
        value.as_deref().is_some_and(|value| {
            matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        })
    }

    /// Returns the API key when non-empty.
    #[must_use]
    pub fn api_key(&self) -> Option<String> {
        self.value(&self.api_key)
    }

    /// Returns the Qobuz configuration when both credentials are present.
    #[must_use]
    pub fn qobuz_configured(&self) -> bool {
        self.value(&self.qobuz_app_id).is_some() && self.value(&self.qobuz_app_secret).is_some()
    }

    /// Returns whether only part of the Qobuz configuration is present.
    #[must_use]
    pub fn qobuz_incomplete(&self) -> bool {
        self.value(&self.qobuz_app_id).is_some() != self.value(&self.qobuz_app_secret).is_some()
    }

    /// Returns the TIDAL configuration when both credentials are present.
    #[must_use]
    pub fn tidal_configured(&self) -> bool {
        self.value(&self.tidal_client_id).is_some()
            && self.value(&self.tidal_client_secret).is_some()
    }

    /// Returns whether only part of the TIDAL configuration is present.
    #[must_use]
    pub fn tidal_incomplete(&self) -> bool {
        self.value(&self.tidal_client_id).is_some()
            != self.value(&self.tidal_client_secret).is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_known_values_are_parsed_and_booleans_are_explicit() {
        let env = PagesEnv::parse(
            r#"{
                "SOMOV_API_KEY": " key ",
                "SOMOV_ALLOW_ANONYMOUS": "true",
                "TOKEN_STORE_BOUND": true,
                "QOBUZ_APP_ID": "app",
                "QOBUZ_APP_SECRET": "secret"
            }"#,
        )
        .expect("env");
        assert_eq!(env.api_key().as_deref(), Some("key"));
        assert!(PagesEnv::enabled(&env.allow_anonymous));
        assert!(env.token_store_bound);
        assert!(env.qobuz_configured());
        assert!(!env.qobuz_incomplete());
        assert!(!env.tidal_configured());
    }

    #[test]
    fn incomplete_credentials_are_detected() {
        let env = PagesEnv::parse(r#"{"TIDAL_CLIENT_ID":"client"}"#).expect("env");
        assert!(env.tidal_incomplete());
        assert!(!env.tidal_configured());
    }
}
