//! Application manifest parsing, capability definitions, and mandatory reason validation.

use crate::vehicle_signals::PropertySelector;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::{collections::HashSet, fmt, str::FromStr};

pub const MANIFEST_VERSION: u32 = 1;
pub const MAX_REASON_LEN: usize = 240;

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioRole {
    Media,
    Navigation,
    Alert,
}

impl AudioRole {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Media => "media",
            Self::Navigation => "navigation",
            Self::Alert => "alert",
        }
    }
}

impl fmt::Display for AudioRole {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for AudioRole {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "media" => Ok(Self::Media),
            "navigation" => Ok(Self::Navigation),
            "alert" => Ok(Self::Alert),
            other => Err(format!("unknown audio role '{other}'")),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SurfaceRole {
    #[default]
    MainContent,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub enum Capability {
    UiMain,
    GpuRender,
    AudioPlayback(AudioRole),
    DrmWidevine,
    ClusterWidget,
    VehicleRead(String),
    VehicleCommand(String),
    NetworkInternet,
    LocationRead,
    PhoneState,
    CompanionAuth,
    NavigationHandoff,
}

impl Capability {
    pub fn as_id(&self) -> String {
        match self {
            Self::UiMain => "ui.main".to_owned(),
            Self::GpuRender => "gpu.render".to_owned(),
            Self::AudioPlayback(role) => format!("audio.playback:{role}"),
            Self::DrmWidevine => "drm.widevine".to_owned(),
            Self::ClusterWidget => "cluster.widget".to_owned(),
            Self::VehicleRead(target) => format!("vehicle.read:{target}"),
            Self::VehicleCommand(target) => format!("vehicle.command:{target}"),
            Self::NetworkInternet => "network.internet".to_owned(),
            Self::LocationRead => "location.read".to_owned(),
            Self::PhoneState => "phone.state".to_owned(),
            Self::CompanionAuth => "companion.auth".to_owned(),
            Self::NavigationHandoff => "navigation.handoff".to_owned(),
        }
    }
}

impl fmt::Display for Capability {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.as_id())
    }
}

impl FromStr for Capability {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "ui.main" => Ok(Self::UiMain),
            "gpu.render" => Ok(Self::GpuRender),
            "drm.widevine" => Ok(Self::DrmWidevine),
            "cluster.widget" => Ok(Self::ClusterWidget),
            "network.internet" => Ok(Self::NetworkInternet),
            "location.read" => Ok(Self::LocationRead),
            "phone.state" => Ok(Self::PhoneState),
            "companion.auth" => Ok(Self::CompanionAuth),
            "navigation.handoff" => Ok(Self::NavigationHandoff),
            _ if s.starts_with("audio.playback:") => {
                let role = s
                    .trim_start_matches("audio.playback:")
                    .parse::<AudioRole>()?;
                Ok(Self::AudioPlayback(role))
            }
            _ if s.starts_with("vehicle.read:") => {
                let target = &s["vehicle.read:".len()..];
                if target != "*" && PropertySelector::parse(target).is_none() {
                    return Err(format!("unknown vehicle signal in '{s}'"));
                }
                Ok(Self::VehicleRead(target.to_owned()))
            }
            _ if s.starts_with("vehicle.command:") => {
                let target = &s["vehicle.command:".len()..];
                if target != "*" && target != "set_cabin_temperature" {
                    return Err(format!("unknown vehicle command in '{s}'"));
                }
                Ok(Self::VehicleCommand(target.to_owned()))
            }
            other => Err(format!("unknown capability '{other}'")),
        }
    }
}

impl Serialize for Capability {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.as_id())
    }
}

impl<'de> Deserialize<'de> for Capability {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        raw.parse().map_err(serde::de::Error::custom)
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CapabilityGrant {
    pub capability: Capability,
    #[serde(default)]
    pub reason: String,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct AppUiSpec {
    pub surface: SurfaceRole,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cluster_widget: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct ResourceLimits {
    pub memory_max_mb: u64,
    pub memory_high_mb: u64,
    pub pids_max: u64,
    pub cpu_weight_fg: u64,
    pub cpu_weight_bg: u64,
    pub gpu_resident_max_mb: u64,
}

impl Default for ResourceLimits {
    fn default() -> Self {
        Self {
            memory_max_mb: 512,
            memory_high_mb: 384,
            pids_max: 64,
            cpu_weight_fg: 100,
            cpu_weight_bg: 20,
            gpu_resident_max_mb: 128,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AppManifest {
    pub manifest_version: u32,
    pub app_id: String,
    pub name: String,
    pub version: String,
    pub entrypoint: Vec<String>,
    #[serde(default)]
    pub ui: AppUiSpec,
    #[serde(default)]
    pub capabilities: Vec<CapabilityGrant>,
    #[serde(default)]
    pub resources: ResourceLimits,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ManifestError {
    Parse(String),
    UnsupportedVersion(u32),
    InvalidAppId(String),
    InvalidField { field: &'static str, detail: String },
    MissingReason { capability: String },
    ReasonTooLong { capability: String, len: usize },
    InvalidReasonControlChars { capability: String },
    DuplicateCapability(String),
    InvalidResources(String),
}

impl fmt::Display for ManifestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Parse(err) => write!(f, "failed to parse app manifest JSON: {err}"),
            Self::UnsupportedVersion(v) => write!(
                f,
                "unsupported manifest_version {v} (expected {MANIFEST_VERSION})"
            ),
            Self::InvalidAppId(id) => write!(f, "invalid app_id '{id}'"),
            Self::InvalidField { field, detail } => write!(f, "invalid field '{field}': {detail}"),
            Self::MissingReason { capability } => write!(
                f,
                "capability '{capability}' is missing a mandatory non-empty reason"
            ),
            Self::ReasonTooLong { capability, len } => write!(
                f,
                "capability '{capability}' reason exceeds {MAX_REASON_LEN} characters ({len})"
            ),
            Self::InvalidReasonControlChars { capability } => write!(
                f,
                "capability '{capability}' reason contains disallowed control characters"
            ),
            Self::DuplicateCapability(cap) => {
                write!(f, "duplicate capability declaration '{cap}'")
            }
            Self::InvalidResources(detail) => write!(f, "invalid resource limits: {detail}"),
        }
    }
}

impl std::error::Error for ManifestError {}

impl AppManifest {
    pub fn parse_json(raw: &[u8]) -> Result<Self, ManifestError> {
        let manifest: Self =
            serde_json::from_slice(raw).map_err(|err| ManifestError::Parse(err.to_string()))?;
        manifest.validate()?;
        Ok(manifest)
    }

    pub fn validate(&self) -> Result<(), ManifestError> {
        if self.manifest_version != MANIFEST_VERSION {
            return Err(ManifestError::UnsupportedVersion(self.manifest_version));
        }

        validate_app_id(&self.app_id)?;
        validate_display_field("name", &self.name, 64)?;
        validate_display_field("version", &self.version, 32)?;

        if self.entrypoint.is_empty()
            || self.entrypoint[0].trim().is_empty()
            || self
                .entrypoint
                .iter()
                .any(|arg| arg.contains('\0') || arg.is_empty())
        {
            return Err(ManifestError::InvalidField {
                field: "entrypoint",
                detail: "must be a non-empty list of non-empty NUL-free strings".to_owned(),
            });
        }

        if let Some(widget_path) = &self.ui.cluster_widget {
            if widget_path.trim().is_empty() || widget_path.contains('\0') {
                return Err(ManifestError::InvalidField {
                    field: "ui.cluster_widget",
                    detail: "must be a non-empty NUL-free path".to_owned(),
                });
            }
        }

        let mut seen = HashSet::new();
        for grant in &self.capabilities {
            let cap_id = grant.capability.as_id();
            let trimmed = grant.reason.trim();
            if trimmed.is_empty() {
                return Err(ManifestError::MissingReason { capability: cap_id });
            }
            let len = trimmed.chars().count();
            if len > MAX_REASON_LEN {
                return Err(ManifestError::ReasonTooLong {
                    capability: cap_id,
                    len,
                });
            }
            if trimmed.chars().any(char::is_control) {
                return Err(ManifestError::InvalidReasonControlChars { capability: cap_id });
            }
            if !seen.insert(grant.capability.clone()) {
                return Err(ManifestError::DuplicateCapability(cap_id));
            }
        }

        let res = &self.resources;
        if !(16..=4096).contains(&res.memory_max_mb) {
            return Err(ManifestError::InvalidResources(format!(
                "memory_max_mb ({}) must be in 16..=4096",
                res.memory_max_mb
            )));
        }
        if res.memory_high_mb < 8 || res.memory_high_mb > res.memory_max_mb {
            return Err(ManifestError::InvalidResources(format!(
                "memory_high_mb ({}) must be in 8..=memory_max_mb ({})",
                res.memory_high_mb, res.memory_max_mb
            )));
        }
        if !(4..=1024).contains(&res.pids_max) {
            return Err(ManifestError::InvalidResources(format!(
                "pids_max ({}) must be in 4..=1024",
                res.pids_max
            )));
        }
        if !(1..=10_000).contains(&res.cpu_weight_fg) {
            return Err(ManifestError::InvalidResources(format!(
                "cpu_weight_fg ({}) must be in 1..=10000",
                res.cpu_weight_fg
            )));
        }
        if res.cpu_weight_bg == 0 || res.cpu_weight_bg > res.cpu_weight_fg {
            return Err(ManifestError::InvalidResources(format!(
                "cpu_weight_bg ({}) must be in 1..=cpu_weight_fg ({})",
                res.cpu_weight_bg, res.cpu_weight_fg
            )));
        }
        if res.gpu_resident_max_mb > 1024 {
            return Err(ManifestError::InvalidResources(format!(
                "gpu_resident_max_mb ({}) must be <= 1024",
                res.gpu_resident_max_mb
            )));
        }

        Ok(())
    }

    pub fn has_capability(&self, cap: &Capability) -> bool {
        self.capabilities.iter().any(|g| &g.capability == cap)
    }

    pub fn capability_reason(&self, cap: &Capability) -> Option<&str> {
        self.capabilities
            .iter()
            .find(|g| &g.capability == cap)
            .map(|g| g.reason.as_str())
    }

    pub fn allows_gpu(&self) -> bool {
        self.has_capability(&Capability::GpuRender)
    }

    pub fn allows_network(&self) -> bool {
        self.has_capability(&Capability::NetworkInternet)
    }

    pub fn allows_location(&self) -> bool {
        self.has_capability(&Capability::LocationRead)
    }

    pub fn allows_phone_state(&self) -> bool {
        self.has_capability(&Capability::PhoneState)
    }

    pub fn allows_companion_auth(&self) -> bool {
        self.has_capability(&Capability::CompanionAuth)
    }

    pub fn allows_navigation_handoff(&self) -> bool {
        self.has_capability(&Capability::NavigationHandoff)
    }

    pub fn allows_cluster_widget(&self) -> bool {
        self.has_capability(&Capability::ClusterWidget)
    }

    pub fn allows_audio_role(&self, role: AudioRole) -> bool {
        self.has_capability(&Capability::AudioPlayback(role))
    }

    pub fn allows_vehicle_any(&self) -> bool {
        self.capabilities.iter().any(|g| {
            matches!(
                g.capability,
                Capability::VehicleRead(_) | Capability::VehicleCommand(_)
            )
        })
    }

    pub fn allows_vehicle_signal(&self, signal: &str) -> bool {
        self.capabilities.iter().any(|g| match &g.capability {
            Capability::VehicleRead(target) => {
                target == "*"
                    || target == signal
                    || PropertySelector::parse(target)
                        .is_some_and(|selector| selector.matches_signal_name(signal))
            }
            _ => false,
        })
    }

    pub fn allows_vehicle_command(&self, action: &str) -> bool {
        self.capabilities.iter().any(|g| match &g.capability {
            Capability::VehicleCommand(target) => target == "*" || target == action,
            _ => false,
        })
    }
}

fn validate_app_id(id: &str) -> Result<(), ManifestError> {
    if !(3..=128).contains(&id.len())
        || id.starts_with('.')
        || id.ends_with('.')
        || id.starts_with('-')
        || id.ends_with('-')
        || id.contains("..")
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
    {
        return Err(ManifestError::InvalidAppId(id.to_owned()));
    }
    Ok(())
}

fn validate_display_field(
    field: &'static str,
    val: &str,
    max_chars: usize,
) -> Result<(), ManifestError> {
    let trimmed = val.trim();
    if trimmed.is_empty() {
        return Err(ManifestError::InvalidField {
            field,
            detail: "cannot be empty".to_owned(),
        });
    }
    if trimmed.chars().count() > max_chars {
        return Err(ManifestError::InvalidField {
            field,
            detail: format!("exceeds {max_chars} chars"),
        });
    }
    if trimmed.chars().any(char::is_control) {
        return Err(ManifestError::InvalidField {
            field,
            detail: "cannot contain control characters".to_owned(),
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn valid_manifest_value() -> serde_json::Value {
        json!({
            "manifest_version": 1,
            "app_id": "org.starship.music",
            "name": "Music",
            "version": "0.1.0",
            "entrypoint": ["/app/bin/starship-music"],
            "ui": {
                "surface": "main_content",
                "cluster_widget": "/app/bin/music-cluster-widget"
            },
            "capabilities": [
                {
                    "capability": "ui.main",
                    "reason": "Renders the primary infotainment media browser."
                },
                {
                    "capability": "gpu.render",
                    "reason": "Hardware-accelerated Qt 6 rendering."
                },
                {
                    "capability": "audio.playback:media",
                    "reason": "Plays music through the vehicle audio mixer."
                },
                {
                    "capability": "vehicle.read:vehicle.speed",
                    "reason": "Applies driving lockouts above safe speed thresholds."
                },
                {
                    "capability": "vehicle.command:set_cabin_temperature",
                    "reason": "Adjusts climate setpoint from voice/media overlay."
                },
                {
                    "capability": "location.read",
                    "reason": "Displays nearby venues and regional station availability."
                },
                {
                    "capability": "companion.auth",
                    "reason": "Completes music service OAuth sign-in on the paired iPhone."
                }
            ],
            "resources": {
                "memory_max_mb": 512,
                "memory_high_mb": 384,
                "pids_max": 64,
                "cpu_weight_fg": 100,
                "cpu_weight_bg": 20,
                "gpu_resident_max_mb": 128
            }
        })
    }

    #[test]
    fn valid_manifest_parses_and_queries_capabilities() {
        let bytes = serde_json::to_vec(&valid_manifest_value()).unwrap();
        let manifest = AppManifest::parse_json(&bytes).unwrap();
        assert_eq!(manifest.app_id, "org.starship.music");
        assert!(manifest.allows_gpu());
        assert!(!manifest.allows_network());
        assert!(manifest.allows_location());
        assert!(manifest.allows_companion_auth());
        assert!(!manifest.allows_phone_state());
        assert!(!manifest.allows_navigation_handoff());
        assert!(manifest.allows_audio_role(AudioRole::Media));
        assert!(!manifest.allows_audio_role(AudioRole::Navigation));
        assert!(manifest.allows_vehicle_signal("vehicle.speed"));
        assert!(!manifest.allows_vehicle_signal("engine.rpm"));
        assert!(manifest.allows_vehicle_command("set_cabin_temperature"));
    }

    #[test]
    fn missing_or_blank_reason_is_rejected() {
        let mut val = valid_manifest_value();
        val["capabilities"][0]["reason"] = json!("   \t  ");
        let err = AppManifest::parse_json(&serde_json::to_vec(&val).unwrap()).unwrap_err();
        assert_eq!(
            err,
            ManifestError::MissingReason {
                capability: "ui.main".to_owned()
            }
        );

        let mut omitted = valid_manifest_value();
        omitted["capabilities"][0]
            .as_object_mut()
            .unwrap()
            .remove("reason");
        let err = AppManifest::parse_json(&serde_json::to_vec(&omitted).unwrap()).unwrap_err();
        assert_eq!(
            err,
            ManifestError::MissingReason {
                capability: "ui.main".to_owned()
            }
        );
    }

    #[test]
    fn overlong_reason_and_duplicates_are_rejected() {
        let mut val = valid_manifest_value();
        val["capabilities"][0]["reason"] = json!("x".repeat(MAX_REASON_LEN + 1));
        let err = AppManifest::parse_json(&serde_json::to_vec(&val).unwrap()).unwrap_err();
        assert!(matches!(err, ManifestError::ReasonTooLong { .. }));

        let mut dup = valid_manifest_value();
        dup["capabilities"].as_array_mut().unwrap().push(json!({
            "capability": "ui.main",
            "reason": "Duplicate capability reason"
        }));
        let err = AppManifest::parse_json(&serde_json::to_vec(&dup).unwrap()).unwrap_err();
        assert_eq!(
            err,
            ManifestError::DuplicateCapability("ui.main".to_owned())
        );
    }

    #[test]
    fn unknown_vehicle_signal_fails_parse() {
        let mut val = valid_manifest_value();
        val["capabilities"].as_array_mut().unwrap().push(json!({
            "capability": "vehicle.read:bogus.signal",
            "reason": "Should be rejected by capability parser"
        }));
        let err = AppManifest::parse_json(&serde_json::to_vec(&val).unwrap()).unwrap_err();
        assert!(matches!(err, ManifestError::Parse(_)));
    }
}
