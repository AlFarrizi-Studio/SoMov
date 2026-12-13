//! BitChord addon manifest contract.

use serde::de::{self, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use super::error::ProtocolError;

/// Manifest identifier served by SoMov.
pub const SOMOV_MANIFEST_ID: &str = "app.somov";
/// Manifest display name served by SoMov.
pub const SOMOV_MANIFEST_NAME: &str = "SoMov";
/// Maximum accepted manifest identifier length.
pub const MAX_MANIFEST_ID_LEN: usize = 256;
/// Maximum accepted manifest name or version length.
pub const MAX_MANIFEST_TEXT_LEN: usize = 64;
/// Maximum accepted number of manifest resources.
pub const MAX_MANIFEST_RESOURCES: usize = 32;
/// Maximum accepted number of manifest settings.
pub const MAX_MANIFEST_SETTINGS: usize = 64;
/// Maximum accepted number of options for one manifest setting.
pub const MAX_SETTING_OPTIONS: usize = 32;

/// BitChord-compatible addon manifest.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Manifest {
    /// Required addon identifier; BitChord rejects a blank id.
    pub id: String,
    #[serde(default)]
    /// Display name.
    pub name: String,
    #[serde(default)]
    /// Display-only version string.
    pub version: String,
    #[serde(default)]
    /// Advertised resources (`search`, `stream`, `settings`).
    pub resources: Vec<String>,
    #[serde(default)]
    /// Addon settings exposed to the client.
    pub settings: Vec<ManifestSetting>,
    #[serde(default, deserialize_with = "deserialize_boolish")]
    /// Whether the addon permits downloads.
    pub allow_downloads: bool,
    #[serde(default, deserialize_with = "deserialize_boolish")]
    /// Whether the client should validate lossless playback.
    pub check_valid_lossless: bool,
    #[serde(default, deserialize_with = "deserialize_boolish")]
    /// Whether `/search` and `/stream` require BitChord authentication.
    pub bitchord_auth: bool,
}

impl Manifest {
    /// Builds the SoMov manifest advertised by the M5 BitChord host.
    #[must_use]
    pub fn somov(
        version: impl Into<String>,
        bitchord_auth: bool,
        allow_downloads: bool,
        check_valid_lossless: bool,
    ) -> Self {
        Self {
            id: SOMOV_MANIFEST_ID.to_owned(),
            name: SOMOV_MANIFEST_NAME.to_owned(),
            version: version.into(),
            resources: vec![
                "search".to_owned(),
                "stream".to_owned(),
                "settings".to_owned(),
            ],
            settings: vec![quality_setting()],
            allow_downloads,
            check_valid_lossless,
            bitchord_auth,
        }
    }

    /// Validates identifiers, resource/setting bounds, and setting keys.
    pub fn validate(&self) -> Result<(), ProtocolError> {
        if self.id.trim().is_empty() {
            return Err(ProtocolError::bad_request(
                "invalid_manifest",
                "manifest id must not be blank",
            ));
        }
        if self.id.chars().count() > MAX_MANIFEST_ID_LEN {
            return Err(ProtocolError::bad_request(
                "invalid_manifest",
                "manifest id is too long",
            ));
        }
        for (field, value) in [("name", &self.name), ("version", &self.version)] {
            if value.trim().is_empty() {
                return Err(ProtocolError::bad_request(
                    "invalid_manifest",
                    format!("manifest {field} must not be blank"),
                ));
            }
            if value.chars().count() > MAX_MANIFEST_TEXT_LEN {
                return Err(ProtocolError::bad_request(
                    "invalid_manifest",
                    format!("manifest {field} is too long"),
                ));
            }
        }
        if self.resources.len() > MAX_MANIFEST_RESOURCES {
            return Err(ProtocolError::bad_request(
                "invalid_manifest",
                "too many manifest resources",
            ));
        }
        if self.settings.len() > MAX_MANIFEST_SETTINGS {
            return Err(ProtocolError::bad_request(
                "invalid_manifest",
                "too many manifest settings",
            ));
        }
        let mut keys = std::collections::HashSet::new();
        for setting in &self.settings {
            if setting.key.trim().is_empty() {
                return Err(ProtocolError::bad_request(
                    "invalid_manifest",
                    "manifest setting key must not be blank",
                ));
            }
            if !keys.insert(setting.key.as_str()) {
                return Err(ProtocolError::bad_request(
                    "invalid_manifest",
                    "manifest setting keys must be unique",
                ));
            }
            if setting.options.len() > MAX_SETTING_OPTIONS {
                return Err(ProtocolError::bad_request(
                    "invalid_manifest",
                    "too many options for a manifest setting",
                ));
            }
        }
        Ok(())
    }

    /// Returns true when BitChord can treat this addon as playable.
    #[must_use]
    pub fn is_playable(&self) -> bool {
        self.resources.is_empty()
            || self
                .resources
                .iter()
                .any(|resource| resource.eq_ignore_ascii_case("search"))
    }
}

/// One setting exposed by the manifest.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ManifestSetting {
    /// Query parameter name.
    pub key: String,
    #[serde(rename = "type", default, skip_serializing_if = "Option::is_none")]
    /// Control type, for example `select`.
    pub kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    /// Human-readable label.
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    /// Default value sent with every request.
    pub default: Option<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    /// Selectable values for this setting.
    pub options: Vec<ManifestOption>,
}

/// One selectable manifest setting value.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ManifestOption {
    /// Value sent to the addon.
    pub value: Value,
    /// Human-readable label.
    pub label: String,
}

fn quality_setting() -> ManifestSetting {
    ManifestSetting {
        key: "quality".to_owned(),
        kind: Some("select".to_owned()),
        label: Some("Audio quality".to_owned()),
        default: Some(Value::String("max".to_owned())),
        options: [
            ("max", "Best Available"),
            ("hi_res_lossless", "Hi-Res Lossless"),
            ("lossless", "Lossless"),
            ("high", "High"),
            ("low", "Low"),
        ]
        .into_iter()
        .map(|(value, label)| ManifestOption {
            value: Value::String(value.to_owned()),
            label: label.to_owned(),
        })
        .collect(),
    }
}

fn deserialize_boolish<'de, D>(deserializer: D) -> Result<bool, D::Error>
where
    D: Deserializer<'de>,
{
    struct BoolishVisitor;

    impl Visitor<'_> for BoolishVisitor {
        type Value = bool;

        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("a boolean, 0/1, or a boolean-ish string")
        }

        fn visit_bool<E>(self, value: bool) -> Result<Self::Value, E> {
            Ok(value)
        }

        fn visit_i64<E>(self, value: i64) -> Result<Self::Value, E>
        where
            E: de::Error,
        {
            match value {
                0 => Ok(false),
                1 => Ok(true),
                _ => Err(E::custom("boolean number must be 0 or 1")),
            }
        }

        fn visit_u64<E>(self, value: u64) -> Result<Self::Value, E>
        where
            E: de::Error,
        {
            match value {
                0 => Ok(false),
                1 => Ok(true),
                _ => Err(E::custom("boolean number must be 0 or 1")),
            }
        }

        #[allow(clippy::float_cmp)]
        fn visit_f64<E>(self, value: f64) -> Result<Self::Value, E>
        where
            E: de::Error,
        {
            if value == 0.0 {
                Ok(false)
            } else if value == 1.0 {
                Ok(true)
            } else {
                Err(E::custom("boolean number must be 0 or 1"))
            }
        }

        fn visit_str<E>(self, value: &str) -> Result<Self::Value, E>
        where
            E: de::Error,
        {
            match value.trim().to_ascii_lowercase().as_str() {
                "1" | "true" | "yes" | "on" => Ok(true),
                "0" | "false" | "no" | "off" | "" => Ok(false),
                _ => Err(E::custom("unrecognized boolean string")),
            }
        }
    }

    deserializer.deserialize_any(BoolishVisitor)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn boolish_fields_accept_contract_values() {
        let manifest: Manifest = serde_json::from_value(serde_json::json!({
            "id": "app.somov",
            "name": "SoMov",
            "version": "0.1.0",
            "resources": ["search", "stream"],
            "settings": [],
            "allowDownloads": 1,
            "checkValidLossless": "yes",
            "bitchordAuth": false
        }))
        .expect("valid manifest");
        assert!(manifest.allow_downloads);
        assert!(manifest.check_valid_lossless);
        assert!(!manifest.bitchord_auth);
        assert!(manifest.is_playable());
    }

    #[test]
    fn boolish_fields_reject_invalid_numbers() {
        let result: Result<Manifest, _> = serde_json::from_value(serde_json::json!({
            "id": "app.somov",
            "allowDownloads": 2
        }));
        assert!(result.is_err());
    }

    #[test]
    fn generated_somov_manifest_is_valid_and_camel_case() {
        let manifest = Manifest::somov("0.1.0", true, false, true);
        manifest.validate().expect("valid manifest");
        let json = serde_json::to_value(&manifest).expect("serialize");
        assert_eq!(json["id"], "app.somov");
        assert_eq!(json["bitchordAuth"], true);
        assert_eq!(json["allowDownloads"], false);
        assert_eq!(json["checkValidLossless"], true);
        assert_eq!(json["settings"][0]["type"], "select");
        assert!(json["settings"][0].get("kind").is_none());
        assert_eq!(json["settings"][0]["default"], "max");
        assert_eq!(
            json["settings"][0]["options"].as_array().map(Vec::len),
            Some(5)
        );
    }

    #[test]
    fn blank_manifest_id_is_rejected() {
        let manifest = Manifest {
            id: "   ".to_owned(),
            name: "SoMov".to_owned(),
            version: "0.1.0".to_owned(),
            resources: vec!["search".to_owned()],
            settings: Vec::new(),
            allow_downloads: false,
            check_valid_lossless: false,
            bitchord_auth: false,
        };
        assert_eq!(
            manifest.validate().expect_err("blank id").status_code(),
            400
        );
    }

    #[test]
    fn empty_resources_still_playable_but_other_resources_are_not() {
        let mut manifest = Manifest::somov("0.1.0", false, false, false);
        manifest.resources.clear();
        assert!(manifest.is_playable());
        manifest.resources = vec!["stream".to_owned()];
        assert!(!manifest.is_playable());
    }
}
