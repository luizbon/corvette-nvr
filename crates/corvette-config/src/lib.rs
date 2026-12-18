//! Typed configuration, JSON Schema generation, Frigate YAML importer, and Profile resolution.

pub mod frigate_import;
pub mod secrets;
mod yaml;
pub use yaml::{MAX_CONFIG_BYTES, read_config_text};

use std::collections::BTreeMap;
use std::ops::RangeInclusive;

use corvette_domain::{CameraId, DomainError, StreamRole};
use corvette_security::RedactedUrl;
use schemars::{JsonSchema, schema_for};
use serde::{Deserialize, Serialize};
use thiserror::Error;

pub use frigate_import::{DiagnosticSeverity, ImportDiagnostic, ImportReport, import_frigate_yaml};
pub use secrets::{
    CompositeSecretResolver, EnvSecretResolver, FileSecretResolver, MapSecretResolver,
    ResolvedConfigTemplate, SecretResolver, is_allowed_secret_key,
};

/// Default detection frame rate when omitted.
pub const DEFAULT_DETECT_FPS: u8 = 5;
/// Minimum allowed detection frame rate.
pub const MIN_DETECT_FPS: u8 = 1;
/// Maximum allowed detection frame rate.
pub const MAX_DETECT_FPS: u8 = 60;
/// Default WebP snapshot quality.
pub const DEFAULT_SNAPSHOT_QUALITY: u8 = 60;

/// Configuration parsing and semantic validation errors.
#[derive(Debug, Error)]
pub enum ConfigError {
    /// Raw or interpolated YAML exceeds the configured byte ceiling.
    #[error("configuration exceeds the 1 MiB byte limit")]
    TooLarge,
    /// Restreaming requires an explicit camera and separate service credential.
    #[error("restream needs known cameras and passwords of at least 16 bytes")]
    InvalidRestream,
    #[error("invalid or conflicting broker or privacy authority settings")]
    InvalidBinding,
    /// Recording queue or segment duration outside the supported budget.
    #[error("storage requires queue_packets in 1..=128 and segment_seconds in 1..=60")]
    StorageLimits,
    /// Do not silently accept a stale or misspelled access list.
    #[error("unknown camera in HTTPS allowlist")]
    UnknownCameraGrant,
    /// YAML syntax or deserialisation failure.
    #[error("yaml parse error: {0}")]
    Yaml(#[from] serde_saphyr::Error),
    /// Domain value object validation failed.
    #[error("domain validation error: {0}")]
    Domain(#[from] DomainError),
    /// Camera or global `detect_fps` out of allowed `1..=60` range.
    #[error("{scope} has invalid detect_fps {fps} (expected 1..=60)")]
    InvalidDetectFps {
        /// Scope (`global` or camera identifier).
        scope: String,
        /// Invalid FPS value.
        fps: u8,
    },
    #[error("motion requires contour_area > 0 and lightning_threshold in 1..=100")]
    InvalidMotion,
    #[error("mobilenet requires decode: true")]
    MobileNetWithoutDecode,
    /// Object filter bounds are non-finite, out of range, or inverted.
    #[error("'{scope}' has an invalid object filter for label '{label}'")]
    InvalidObjectFilter {
        /// Scope (`global` or camera identifier).
        scope: String,
        /// Filter label.
        label: String,
    },
    /// Snapshot quality out of allowed `1..=100` range.
    #[error("{scope} has invalid snapshot quality {quality} (expected 1..=100)")]
    InvalidSnapshotQuality {
        /// Scope (`global` or camera identifier).
        scope: String,
        /// Invalid quality value.
        quality: u8,
    },
    /// Enabled camera has no configured streams.
    #[error("enabled camera '{0}' must define at least one stream input")]
    MissingStreams(String),
    /// Stream input has no assigned roles.
    #[error("camera '{camera}' stream '{url}' must assign at least one role")]
    MissingRoles {
        /// Camera identifier.
        camera: String,
        /// Redacted stream URL.
        url: String,
    },
    /// Referenced profile was not declared under top-level `profiles`.
    #[error("unknown profile '{0}'")]
    UnknownProfile(String),
    /// Unsafe upstream directive (such as `exec:`) rejected by security policy.
    #[error("unsafe directive in '{scope}': {reason}")]
    UnsafeDirective {
        /// Scope (`go2rtc` or camera identifier).
        scope: String,
        /// Rejection reason.
        reason: String,
    },
    /// Referenced secret placeholder could not be resolved.
    #[error("unresolved secret placeholder '{0}'")]
    UnresolvedSecret(String),
    /// Referenced secret key did not match `CORVETTE_*` or `FRIGATE_*` naming rules.
    #[error("disallowed secret placeholder key '{0}'")]
    DisallowedSecretKey(String),
}

/// Explicit loopback HTTPS listener. Paths are relative to the configuration directory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HttpsConfig {
    /// TCP port on 127.0.0.1. No plaintext listener is created.
    pub port: std::num::NonZeroU16,
    /// PEM chain, leaf first.
    pub certificate: std::path::PathBuf,
    /// PEM private key file, never the key material itself.
    pub private_key: std::path::PathBuf,
    /// Upper bound on camera visibility, even for the administrator. Empty denies all.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "camera_grants"
    )]
    #[schemars(with = "Vec<CameraId>")]
    pub allowed_cameras: Option<Vec<CameraId>>,
    /// Explicitly provisioned read-only users. Never store passwords in YAML.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub viewers: BTreeMap<corvette_security::admin::ViewerName, Vec<CameraId>>,
}

// Only an omitted key inherits the admin default. Explicit null must not grant access.
fn camera_grants<'de, D: serde::Deserializer<'de>>(
    de: D,
) -> Result<Option<Vec<CameraId>>, D::Error> {
    Vec::deserialize(de).map(Some)
}

/// Optional authenticated RTSP service on IPv4 loopback only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RestreamConfig {
    pub port: std::num::NonZeroU16,
    /// Camera IDs are also the usernames. Supply independent secret placeholders.
    pub streams: BTreeMap<CameraId, corvette_security::SecretValue>,
}

/// Local face model residency. Disabled unless explicitly requested.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FaceRecognitionConfig {
    pub enabled: bool,
}

/// Operator-owned configuration only. The socket destination is never resolved from DNS.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HaPrivacy {
    pub ip: std::net::Ipv4Addr,
    pub port: std::num::NonZeroU16,
    pub name: String,
    pub ca: std::path::PathBuf,
    pub token: corvette_security::SecretValue,
    pub bindings: BTreeMap<CameraId, Switch>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Switch {
    pub entity: corvette_security::SecretValue,
    #[serde(default)]
    pub auto_resume: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Mqtt<B> {
    pub ip: std::net::Ipv4Addr,
    pub port: std::num::NonZeroU16,
    pub ca: std::path::PathBuf,
    pub username: corvette_security::SecretValue,
    pub password: corvette_security::SecretValue,
    pub bindings: BTreeMap<CameraId, B>,
}
pub type MqttPrivacy = Mqtt<MqttBinding>;
pub type FrigateMqtt = Mqtt<FrigateBinding>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FrigateBinding {
    #[serde(default)]
    pub motion_masks: std::collections::BTreeSet<CameraId>,
    #[serde(default)]
    pub events: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MqttBinding {
    /// Optional Live visibility hints only. The origin enforces privacy.
    #[serde(default)]
    pub advisory: bool,
    pub key: corvette_security::SecretValue,
    #[serde(default)]
    pub auto_resume: bool,
}

impl<B> Mqtt<B> {
    fn validate(
        &self,
        cameras: &BTreeMap<String, CameraConfig>,
        key: impl for<'a> Fn(&'a CameraId, &'a B) -> Option<&'a str>,
    ) -> Result<(), ConfigError> {
        if self.username.expose_secret().len() > 128 {
            return Err(ConfigError::InvalidBinding);
        }
        validate_authority(
            self.ip,
            &self.ca,
            &self.password,
            cameras,
            &self.bindings,
            key,
        )
    }
}

impl FrigateBinding {
    fn permits(&self, camera: &CameraConfig) -> bool {
        camera.decode
            && (self.events || !self.motion_masks.is_empty())
            && self
                .motion_masks
                .iter()
                .all(|id| camera.masks.has_motion(id))
    }
}

impl HaPrivacy {
    fn validate(&self, cameras: &BTreeMap<String, CameraConfig>) -> Result<(), ConfigError> {
        use corvette_security::{SsrfPolicy, validate_outbound_host};
        if validate_outbound_host(&self.name, SsrfPolicy::lan_camera()).is_err()
            || !self
                .name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
        {
            return Err(ConfigError::InvalidBinding);
        }
        validate_authority(
            self.ip,
            &self.ca,
            &self.token,
            cameras,
            &self.bindings,
            |_, b| {
                let entity = b.entity.expose_secret();
                privacy_switch(entity).then_some(entity)
            },
        )
    }
}

fn validate_authority<B>(
    ip: std::net::Ipv4Addr,
    ca: &std::path::Path,
    credential: &corvette_security::SecretValue,
    cameras: &BTreeMap<String, CameraConfig>,
    bindings: &BTreeMap<CameraId, B>,
    key: impl for<'a> Fn(&'a CameraId, &'a B) -> Option<&'a str>,
) -> Result<(), ConfigError> {
    if !ip.is_private()
        || ca.as_os_str().is_empty()
        || ca
            .components()
            .any(|c| !matches!(c, std::path::Component::Normal(_)))
        || !(16..=8192).contains(&credential.expose_secret().len())
        || !(1..=64).contains(&bindings.len())
    {
        return Err(ConfigError::InvalidBinding);
    }
    let mut seen = std::collections::BTreeSet::new();
    for (id, binding) in bindings {
        let name = key(id, binding).ok_or(ConfigError::InvalidBinding)?;
        if !cameras.contains_key(id.as_str()) || !seen.insert(name) {
            return Err(ConfigError::InvalidBinding);
        }
    }
    Ok(())
}

fn privacy_switch(entity: &str) -> bool {
    let Some(key) = entity.strip_prefix("switch.") else {
        return false;
    };
    // HA appends a number to resolve name collisions. Only inspect the stem
    // for validation; subscription and matching always use the original ID.
    let stem = match key.rsplit_once('_') {
        Some((name, n)) if !n.starts_with('0') && n.parse::<u32>().is_ok_and(|v| v >= 2) => name,
        _ => key,
    };
    key.bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        && (stem.ends_with("_privacy") || stem.ends_with("_privacy_mode"))
        && !key.contains("privacy_zone")
        && entity.len() <= 255
}

/// Top-level Corvette NVR configuration.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CorvetteConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ha_privacy: Option<HaPrivacy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mqtt_privacy: Option<MqttPrivacy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frigate_mqtt: Option<FrigateMqtt>,
    #[serde(default)]
    pub face_recognition: FaceRecognitionConfig,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restream: Option<RestreamConfig>,
    /// Omit for recording without an API socket.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub https: Option<HttpsConfig>,
    /// Recorder output and buffer budgets.
    #[serde(default)]
    pub storage: StorageConfig,
    /// Global defaults inherited by all cameras unless overridden.
    #[serde(default)]
    pub defaults: GlobalDefaultsConfig,
    /// Global object filter defaults, merged into every camera (Frigate-compatible shape).
    #[serde(default)]
    pub objects: ObjectsConfig,
    /// Named camera configurations keyed by validated camera ID.
    #[serde(default)]
    pub cameras: BTreeMap<String, CameraConfig>,
    /// Declared named profiles.
    #[serde(default)]
    pub profiles: BTreeMap<String, ProfileDefinition>,
    /// Currently active profile name, if any.
    #[serde(default)]
    pub active_profile: Option<String>,
}

/// Recording directory relative to the configuration directory and per-camera budgets.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct StorageConfig {
    /// Relative subtree holding the index and per-camera files.
    pub directory: std::path::PathBuf,
    /// Maximum outstanding packet references per recording input.
    pub queue_packets: usize,
    /// Target keyframe-aligned segment length.
    pub segment_seconds: u32,
}

impl Default for StorageConfig {
    fn default() -> Self {
        Self {
            directory: "recordings".into(),
            queue_packets: 32,
            segment_seconds: 10,
        }
    }
}

/// Global defaults inherited by cameras.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GlobalDefaultsConfig {
    /// Global detection defaults.
    #[serde(default)]
    pub detect: DetectDefaults,
    /// Global recording retention defaults.
    #[serde(default)]
    pub record: RecordDefaults,
    /// Global snapshot defaults.
    #[serde(default)]
    pub snapshots: SnapshotDefaults,
}

/// Global detection defaults.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DetectDefaults {
    /// Target detection FPS (`1..=60`).
    #[serde(default = "default_detect_fps")]
    pub fps: u8,
    /// Whether idle periods decode only keyframes (`I`-frames) to save CPU.
    #[serde(default = "default_true")]
    pub eco_keyframe_idle: bool,
    /// Optional detect frame width.
    #[serde(default)]
    pub width: Option<u32>,
    /// Optional detect frame height.
    #[serde(default)]
    pub height: Option<u32>,
}

impl Default for DetectDefaults {
    fn default() -> Self {
        Self {
            fps: DEFAULT_DETECT_FPS,
            eco_keyframe_idle: true,
            width: None,
            height: None,
        }
    }
}

/// Recording retention defaults (days per tier).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RecordDefaults {
    /// Whether recording is enabled.
    #[serde(default)]
    pub enabled: bool,
    /// Days to retain continuous segments.
    #[serde(default)]
    pub continuous_days: u16,
    /// Days to retain motion segments.
    #[serde(default = "default_motion_days")]
    pub motion_days: u16,
    /// Days to retain alert segments.
    #[serde(default = "default_alerts_days")]
    pub alerts_days: u16,
    /// Days to retain detection segments.
    #[serde(default = "default_detections_days")]
    pub detections_days: u16,
}

impl RecordDefaults {
    /// A continuous writer is required to retain historical event footage.
    pub fn continuous(&self) -> bool {
        self.enabled && self.continuous_days != 0
    }
}

impl Default for RecordDefaults {
    fn default() -> Self {
        Self {
            enabled: false,
            continuous_days: 0,
            motion_days: 7,
            alerts_days: 30,
            detections_days: 14,
        }
    }
}

/// Snapshot defaults.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SnapshotDefaults {
    /// Whether clean WebP snapshots are enabled.
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// WebP quality (`1..=100`).
    #[serde(default = "default_snapshot_quality")]
    pub quality: u8,
}

impl Default for SnapshotDefaults {
    fn default() -> Self {
        Self {
            enabled: true,
            quality: DEFAULT_SNAPSHOT_QUALITY,
        }
    }
}

/// Normalised detection bounds for one label before tracking.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct ObjectFilterConfig {
    /// Minimum normalised bbox area (`0.0..=1.0` of the detect frame).
    #[serde(default)]
    pub min_area: Option<f32>,
    /// Maximum normalised bbox area (`0.0..=1.0` of the detect frame).
    #[serde(default)]
    pub max_area: Option<f32>,
    /// Minimum bbox aspect ratio (width over height).
    #[serde(default)]
    pub min_ratio: Option<f32>,
    /// Maximum bbox aspect ratio (width over height).
    #[serde(default)]
    pub max_ratio: Option<f32>,
    /// Minimum detection confidence (`0.0..=1.0`).
    #[serde(default)]
    pub min_score: Option<f32>,
}

/// Per-label object filters; area bounds are frame-normalised fractions, not pixels.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct ObjectsConfig {
    /// Filters keyed by detection label.
    #[serde(default)]
    pub filters: BTreeMap<String, ObjectFilterConfig>,
}

/// Field-by-field merge of camera overrides over global filters (Frigate `merge_configs` semantics).
fn merge_objects(global: &ObjectsConfig, camera: &ObjectsConfig) -> ObjectsConfig {
    let mut merged = global.clone();
    for (label, camera_override) in &camera.filters {
        let entry = merged.filters.entry(label.clone()).or_default();
        entry.min_area = camera_override.min_area.or(entry.min_area);
        entry.max_area = camera_override.max_area.or(entry.max_area);
        entry.min_ratio = camera_override.min_ratio.or(entry.min_ratio);
        entry.max_ratio = camera_override.max_ratio.or(entry.max_ratio);
        entry.min_score = camera_override.min_score.or(entry.min_score);
    }
    merged
}

fn bound_ok(value: Option<f32>, bounds: RangeInclusive<f32>) -> bool {
    match value {
        Some(v) => v.is_finite() && bounds.contains(&v),
        None => true,
    }
}

fn bounds_ordered(low: Option<f32>, high: Option<f32>) -> bool {
    low.is_none() || high.is_none() || low <= high
}

fn validate_objects(scope: &str, objects: &ObjectsConfig) -> Result<(), ConfigError> {
    for (label, filter) in &objects.filters {
        let valid = bound_ok(filter.min_area, 0.0..=1.0)
            && bound_ok(filter.max_area, 0.0..=1.0)
            && bound_ok(filter.min_ratio, 0.0..=f32::MAX)
            && bound_ok(filter.max_ratio, 0.0..=f32::MAX)
            && bound_ok(filter.min_score, 0.0..=1.0)
            && bounds_ordered(filter.min_area, filter.max_area)
            && bounds_ordered(filter.min_ratio, filter.max_ratio);
        if !valid {
            return Err(ConfigError::InvalidObjectFilter {
                scope: scope.to_owned(),
                label: label.clone(),
            });
        }
    }
    Ok(())
}

/// Named profile metadata.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProfileDefinition {
    /// Optional human-readable profile name.
    #[serde(default)]
    pub friendly_name: Option<String>,
}

/// Per-camera configuration supporting both native `streams` and Frigate `ffmpeg.inputs`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CameraConfig {
    /// Whether the camera is enabled.
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Independent operator hold; an API clear cannot override this.
    #[serde(default)]
    pub privacy_hold: bool,
    /// Opt into software decoding of the detect role.
    #[serde(default)]
    pub decode: bool,
    /// Opt into the shared, pinned CPU object detector on motion samples.
    #[serde(default)]
    pub mobilenet: bool,
    /// Luma motion settings on the detect input.
    #[serde(default)]
    pub motion: corvette_tracking::Motion,
    #[serde(default)]
    pub masks: corvette_tracking::Masks,
    #[serde(default)]
    pub zones: corvette_tracking::Zones,
    /// Per-label object filters for this camera, merged over the global set.
    #[serde(default)]
    pub objects: ObjectsConfig,
    pub stationary: Option<corvette_tracking::Stationary>,
    /// Native Corvette stream inputs.
    #[serde(default)]
    pub streams: Vec<StreamInputConfig>,
    /// Optional upstream Frigate `ffmpeg` input block for compatibility import.
    #[serde(default)]
    pub ffmpeg: Option<FrigateFfmpegConfig>,
    /// Optional per-camera target detection FPS (`1..=60`). Inherits global default if omitted.
    #[serde(default)]
    pub detect_fps: Option<u8>,
    /// Optional per-camera Eco keyframe-idle override. Inherits global default if omitted.
    #[serde(default)]
    pub eco_keyframe_idle: Option<bool>,
    /// Optional per-camera recording settings.
    #[serde(default)]
    pub record: Option<RecordDefaults>,
    /// Optional per-camera snapshot settings.
    #[serde(default)]
    pub snapshots: Option<SnapshotDefaults>,
    /// Per-profile overrides for this camera.
    #[serde(default)]
    pub profile_overrides: BTreeMap<String, CameraProfileOverride>,
}

/// Upstream Frigate `ffmpeg` compatibility block.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FrigateFfmpegConfig {
    /// Frigate-style `inputs` list.
    #[serde(default)]
    pub inputs: Vec<FrigateFfmpegInput>,
}

/// Upstream Frigate `ffmpeg.inputs` entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FrigateFfmpegInput {
    /// Stream path/URL.
    pub path: RedactedUrl,
    /// Assigned stream roles.
    #[serde(default)]
    pub roles: Vec<StreamRole>,
}

/// Native stream input definition.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StreamInputConfig {
    /// Redacted stream URL.
    pub url: RedactedUrl,
    /// Stream roles (`detect`, `record`, `audio`, `live`).
    pub roles: Vec<StreamRole>,
}

/// Per-camera overrides applied when a named profile is active.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CameraProfileOverride {
    /// Override camera enabled state.
    #[serde(default)]
    pub enabled: Option<bool>,
    /// Override target detection FPS (`1..=60`).
    #[serde(default)]
    pub detect_fps: Option<u8>,
    /// Override Eco keyframe-only idle decoding.
    #[serde(default)]
    pub eco_keyframe_idle: Option<bool>,
}

/// Resolved effective runtime state for a camera after applying defaults and any active profile.
#[derive(Debug, Clone, PartialEq)]
pub struct EffectiveCameraConfig {
    /// Validated camera identifier.
    pub id: CameraId,
    /// Effective enabled state.
    pub enabled: bool,
    /// Configured hold, independent of the mutable administrator hold.
    pub privacy_hold: bool,
    /// Software decode enabled explicitly.
    pub decode: bool,
    pub mobilenet: bool,
    pub motion: corvette_tracking::Motion,
    pub masks: corvette_tracking::Masks,
    pub zones: corvette_tracking::Zones,
    /// Effective per-label filters (global defaults merged with camera overrides).
    pub objects: ObjectsConfig,
    pub stationary: Option<corvette_tracking::Stationary>,
    /// Effective stream inputs.
    pub streams: Vec<StreamInputConfig>,
    /// Effective detection FPS.
    pub detect_fps: u8,
    /// Effective Eco keyframe-idle mode.
    pub eco_keyframe_idle: bool,
    /// Effective recording policy.
    pub record: RecordDefaults,
    /// Effective snapshot policy.
    pub snapshots: SnapshotDefaults,
}

impl EffectiveCameraConfig {
    /// Tracker bounds for `label`; unfiltered bounds when the label has no entry.
    ///
    /// # Errors
    /// [`ConfigError::InvalidObjectFilter`] if merged bounds are invalid; configs
    /// accepted by [`CorvetteConfig::from_yaml_str`] are validated at parse time.
    pub fn tracker_filter(&self, label: &str) -> Result<corvette_tracking::Filter, ConfigError> {
        let entry = self.objects.filters.get(label).cloned().unwrap_or_default();
        corvette_tracking::Filter::new(
            entry.min_area.unwrap_or(0.0)..=entry.max_area.unwrap_or(1.0),
            entry.min_ratio.unwrap_or(0.0)..=entry.max_ratio.unwrap_or(f32::MAX),
            entry.min_score.unwrap_or(0.0),
        )
        .map_err(|_| ConfigError::InvalidObjectFilter {
            scope: self.id.as_str().to_owned(),
            label: label.to_owned(),
        })
    }
}

impl CorvetteConfig {
    /// Parses, normalises (importing Frigate `ffmpeg.inputs` if present), and validates YAML.
    pub fn from_yaml_str(yaml: &str) -> Result<Self, ConfigError> {
        let mut cfg: Self = yaml::parse(yaml)?;
        cfg.normalise_and_validate()?;
        Ok(cfg)
    }

    /// Generates the JSON Schema for [`CorvetteConfig`].
    #[must_use]
    pub fn json_schema() -> serde_json::Value {
        serde_json::to_value(schema_for!(Self)).unwrap_or_default()
    }

    /// Resolves effective camera configuration (`active_profile > camera > global default`).
    #[must_use]
    pub fn effective_camera_state(&self, id: &CameraId) -> Option<EffectiveCameraConfig> {
        let cam = self.cameras.get(id.as_str())?;
        let override_cfg = self
            .active_profile
            .as_deref()
            .and_then(|profile| cam.profile_overrides.get(profile));

        let base_fps = cam.detect_fps.unwrap_or(self.defaults.detect.fps);
        let base_eco = cam
            .eco_keyframe_idle
            .unwrap_or(self.defaults.detect.eco_keyframe_idle);

        Some(EffectiveCameraConfig {
            id: id.clone(),
            enabled: override_cfg.and_then(|o| o.enabled).unwrap_or(cam.enabled),
            privacy_hold: cam.privacy_hold,
            decode: cam.decode,
            mobilenet: cam.mobilenet,
            motion: cam.motion,
            masks: cam.masks.clone(),
            zones: cam.zones.clone(),
            objects: merge_objects(&self.objects, &cam.objects),
            stationary: cam.stationary,
            streams: cam.streams.clone(),
            detect_fps: override_cfg.and_then(|o| o.detect_fps).unwrap_or(base_fps),
            eco_keyframe_idle: override_cfg
                .and_then(|o| o.eco_keyframe_idle)
                .unwrap_or(base_eco),
            record: cam
                .record
                .clone()
                .unwrap_or_else(|| self.defaults.record.clone()),
            snapshots: cam
                .snapshots
                .clone()
                .unwrap_or_else(|| self.defaults.snapshots.clone()),
        })
    }

    fn validate_integrations(&self) -> Result<(), ConfigError> {
        let cameras = &self.cameras;
        match (&self.ha_privacy, &self.mqtt_privacy, &self.frigate_mqtt) {
            (None, None, None) => Ok(()),
            (Some(ha), None, None) => ha.validate(cameras),
            (None, Some(mqtt), None) => mqtt.validate(cameras, |_, b| {
                if b.advisory && b.auto_resume {
                    return None;
                }
                let key = b.key.expose_secret();
                CameraId::new(key).ok().map(|_| key)
            }),
            (None, None, Some(mqtt)) => {
                // 64 exact subscriptions fit in one bounded MQTT 5 packet even at max ID length.
                if mqtt
                    .bindings
                    .values()
                    .map(|b| b.motion_masks.len())
                    .sum::<usize>()
                    > 64
                {
                    return Err(ConfigError::InvalidBinding);
                }
                mqtt.validate(cameras, |id, b| {
                    b.permits(cameras.get(id.as_str())?).then_some(id.as_str())
                })
            }
            _ => Err(ConfigError::InvalidBinding),
        }
    }

    pub(crate) fn normalise_and_validate(&mut self) -> Result<(), ConfigError> {
        if !(1..=128).contains(&self.storage.queue_packets)
            || !(1..=60).contains(&self.storage.segment_seconds)
        {
            return Err(ConfigError::StorageLimits);
        }
        self.validate_integrations()?;
        if let Some(service) = &self.restream {
            if service.streams.is_empty() {
                return Err(ConfigError::InvalidRestream);
            }
            for (id, password) in &service.streams {
                if !self.cameras.contains_key(id.as_str()) || password.expose_secret().len() < 16 {
                    return Err(ConfigError::InvalidRestream);
                }
            }
        }
        if let Some(https) = &self.https {
            for id in https
                .allowed_cameras
                .iter()
                .chain(https.viewers.values())
                .flatten()
            {
                if !self.cameras.contains_key(id.as_str()) {
                    return Err(ConfigError::UnknownCameraGrant);
                }
            }
        }
        validate_fps("global", self.defaults.detect.fps)?;
        validate_snapshot_quality("global", self.defaults.snapshots.quality)?;
        validate_objects("global", &self.objects)?;

        if let Some(active) = &self.active_profile
            && !self.profiles.contains_key(active)
        {
            return Err(ConfigError::UnknownProfile(active.clone()));
        }

        for (name, cam) in &mut self.cameras {
            CameraId::new(name)?;
            import_frigate_inputs(name, cam)?;
            validate_camera(name, cam, &self.profiles)?;
            validate_objects(name, &merge_objects(&self.objects, &cam.objects))?;
        }
        Ok(())
    }
}

fn import_frigate_inputs(name: &str, cam: &mut CameraConfig) -> Result<(), ConfigError> {
    let Some(ffmpeg) = cam.ffmpeg.take() else {
        return Ok(());
    };
    if cam.streams.is_empty() {
        for input in ffmpeg.inputs {
            if is_forbidden_stream_scheme(input.path.expose_unredacted()) {
                return Err(ConfigError::UnsafeDirective {
                    scope: name.to_owned(),
                    reason: "exec:/echo:/expr: stream sources are forbidden".to_owned(),
                });
            }
            cam.streams.push(StreamInputConfig {
                url: input.path,
                roles: input.roles,
            });
        }
    }
    Ok(())
}

fn validate_camera(
    name: &str,
    cam: &CameraConfig,
    profiles: &BTreeMap<String, ProfileDefinition>,
) -> Result<(), ConfigError> {
    if !matches!(
        (cam.motion.contour_area, cam.motion.lightning_threshold),
        (1.., 1..=100)
    ) {
        return Err(ConfigError::InvalidMotion);
    }
    if cam.mobilenet && !cam.decode {
        return Err(ConfigError::MobileNetWithoutDecode);
    }
    if let Some(fps) = cam.detect_fps {
        validate_fps(name, fps)?;
    }
    if let Some(snap) = &cam.snapshots {
        validate_snapshot_quality(name, snap.quality)?;
    }
    if cam.enabled && cam.streams.is_empty() {
        return Err(ConfigError::MissingStreams(name.to_owned()));
    }
    validate_camera_streams(name, &cam.streams)?;
    validate_camera_profiles(name, &cam.profile_overrides, profiles)
}

fn validate_camera_streams(name: &str, streams: &[StreamInputConfig]) -> Result<(), ConfigError> {
    for stream in streams {
        if is_forbidden_stream_scheme(stream.url.expose_unredacted()) {
            return Err(ConfigError::UnsafeDirective {
                scope: name.to_owned(),
                reason: "exec:/echo:/expr: stream sources are forbidden".to_owned(),
            });
        }
        if stream.roles.is_empty() {
            return Err(ConfigError::MissingRoles {
                camera: name.to_owned(),
                url: stream.url.redacted().to_owned(),
            });
        }
    }
    Ok(())
}

fn validate_camera_profiles(
    name: &str,
    overrides: &BTreeMap<String, CameraProfileOverride>,
    profiles: &BTreeMap<String, ProfileDefinition>,
) -> Result<(), ConfigError> {
    for (profile_name, over) in overrides {
        if !profiles.contains_key(profile_name) {
            return Err(ConfigError::UnknownProfile(profile_name.clone()));
        }
        if let Some(fps) = over.detect_fps {
            validate_fps(name, fps)?;
        }
    }
    Ok(())
}

pub(crate) fn is_forbidden_stream_scheme(url: &str) -> bool {
    url.starts_with("exec:") || url.starts_with("echo:") || url.starts_with("expr:")
}

fn validate_fps(scope: &str, fps: u8) -> Result<(), ConfigError> {
    if !(MIN_DETECT_FPS..=MAX_DETECT_FPS).contains(&fps) {
        return Err(ConfigError::InvalidDetectFps {
            scope: scope.to_owned(),
            fps,
        });
    }
    Ok(())
}

fn validate_snapshot_quality(scope: &str, quality: u8) -> Result<(), ConfigError> {
    if !(1..=100).contains(&quality) {
        return Err(ConfigError::InvalidSnapshotQuality {
            scope: scope.to_owned(),
            quality,
        });
    }
    Ok(())
}

const fn default_true() -> bool {
    true
}

const fn default_detect_fps() -> u8 {
    DEFAULT_DETECT_FPS
}

const fn default_motion_days() -> u16 {
    7
}

const fn default_alerts_days() -> u16 {
    30
}

const fn default_detections_days() -> u16 {
    14
}

const fn default_snapshot_quality() -> u8 {
    DEFAULT_SNAPSHOT_QUALITY
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;

    // @REQ-MOT-001
    #[test]
    fn motion_policy_is_scoped_and_validated() {
        let parse = |settings: &str| {
            CorvetteConfig::from_yaml_str(&format!(
                "cameras: {{door: {{enabled: false, motion: {{{settings}}}}}}}"
            ))
        };
        for invalid in [
            "contour_area: 0",
            "lightning_threshold: 0",
            "lightning_threshold: 101",
            "threshold: 256",
            "thresholds: 5",
        ] {
            assert!(parse(invalid).is_err());
        }
        let cfg = parse("contour_area: 1, threshold: 3, lightning_threshold: 100").expect("policy");
        let camera = cfg
            .effective_camera_state(&CameraId::new("door").expect("id"))
            .expect("camera");
        assert_eq!(
            camera.motion,
            corvette_tracking::Motion {
                threshold: 3,
                contour_area: 1,
                lightning_threshold: 100
            }
        );
    }

    // @REQ-CFG-001 @REQ-CFG-005
    #[test]
    fn parses_native_config_inherits_defaults_and_applies_profile_overrides() {
        let yaml = r#"
defaults:
  detect:
    fps: 7
    eco_keyframe_idle: true
  record:
    enabled: true
    motion_days: 10
  snapshots:
    enabled: true
    quality: 80
active_profile: night
profiles:
  night:
    friendly_name: Night Mode
cameras:
  front_door:
    streams:
      - url: rtsp://admin:secret123@192.168.1.10:554/main
        roles: [record, detect]
    profile_overrides:
      night:
        detect_fps: 12
        eco_keyframe_idle: false
  side_gate:
    detect_fps: 4
    streams:
      - url: rtsp://192.168.1.11:554/sub
        roles: [detect]
"#;
        let cfg = CorvetteConfig::from_yaml_str(yaml).expect("valid native config");
        assert!(!format!("{cfg:?}").contains("secret123"));

        let front_id = CameraId::new("front_door").expect("valid id");
        let front = cfg
            .effective_camera_state(&front_id)
            .expect("front_door exists");
        assert!(front.enabled);
        assert_eq!(front.detect_fps, 12);
        assert!(!front.eco_keyframe_idle);
        assert!(front.record.enabled);
        assert_eq!(front.record.motion_days, 10);
        assert_eq!(front.snapshots.quality, 80);

        let side_id = CameraId::new("side_gate").expect("valid id");
        let side = cfg
            .effective_camera_state(&side_id)
            .expect("side_gate exists");
        assert_eq!(side.detect_fps, 4);
        assert!(side.eco_keyframe_idle);

        let schema = CorvetteConfig::json_schema();
        assert!(schema.get("properties").is_some());
        assert!(
            schema["properties"]["cameras"].is_object(),
            "schema must describe cameras"
        );

        let minimal = CorvetteConfig::from_yaml_str(
            "defaults:\n  detect: {}\n  record: {}\n  snapshots: {}\ncameras: {}",
        )
        .expect("minimal defaults");
        assert_eq!(minimal.defaults.detect.fps, DEFAULT_DETECT_FPS);
        assert_eq!(minimal.defaults.record.motion_days, 7);
        assert_eq!(minimal.defaults.record.alerts_days, 30);
        assert_eq!(minimal.defaults.record.detections_days, 14);
        assert_eq!(minimal.defaults.snapshots.quality, DEFAULT_SNAPSHOT_QUALITY);
    }

    // @REQ-CFG-002
    #[test]
    fn imports_frigate_ffmpeg_inputs_and_rejects_exec_directives() {
        let frigate_yaml = r#"
cameras:
  driveway:
    ffmpeg:
      inputs:
        - path: rtsp://user:pass@10.0.0.5:554/h264
          roles: [detect, record]
"#;
        let cfg = CorvetteConfig::from_yaml_str(frigate_yaml).expect("frigate yaml imports");
        let id = CameraId::new("driveway").expect("valid id");
        let effective = cfg.effective_camera_state(&id).expect("camera exists");
        assert_eq!(effective.streams.len(), 1);
        assert_eq!(effective.detect_fps, DEFAULT_DETECT_FPS);
        assert!(effective.eco_keyframe_idle);

        let unsafe_yaml = r#"
cameras:
  bad_cam:
    ffmpeg:
      inputs:
        - path: exec://bin/sh
          roles: [detect]
"#;
        assert!(matches!(
            CorvetteConfig::from_yaml_str(unsafe_yaml),
            Err(ConfigError::UnsafeDirective { .. })
        ));

        let unsafe_native = r#"
cameras:
  bad_cam:
    streams:
      - url: echo://hello
        roles: [detect]
"#;
        assert!(matches!(
            CorvetteConfig::from_yaml_str(unsafe_native),
            Err(ConfigError::UnsafeDirective { .. })
        ));
    }

    // @REQ-CFG-001 @REQ-CFG-005
    #[test]
    fn rejects_invalid_fps_snapshot_quality_missing_streams_and_unknown_profiles() {
        let fps_1 = r#"
cameras:
  cam1:
    detect_fps: 1
    streams:
      - url: rtsp://10.0.0.1/s
        roles: [detect]
"#;
        assert!(CorvetteConfig::from_yaml_str(fps_1).is_ok());

        let fps_60 = fps_1.replace("detect_fps: 1", "detect_fps: 60");
        assert!(CorvetteConfig::from_yaml_str(&fps_60).is_ok());

        let fps_0 = fps_1.replace("detect_fps: 1", "detect_fps: 0");
        assert!(matches!(
            CorvetteConfig::from_yaml_str(&fps_0),
            Err(ConfigError::InvalidDetectFps { fps: 0, .. })
        ));

        let fps_61 = fps_1.replace("detect_fps: 1", "detect_fps: 61");
        assert!(matches!(
            CorvetteConfig::from_yaml_str(&fps_61),
            Err(ConfigError::InvalidDetectFps { fps: 61, .. })
        ));

        let bad_quality = r#"
defaults:
  snapshots:
    quality: 101
cameras: {}
"#;
        assert!(matches!(
            CorvetteConfig::from_yaml_str(bad_quality),
            Err(ConfigError::InvalidSnapshotQuality { quality: 101, .. })
        ));

        let missing_streams = r#"
cameras:
  cam1:
    enabled: true
"#;
        assert!(matches!(
            CorvetteConfig::from_yaml_str(missing_streams),
            Err(ConfigError::MissingStreams(_))
        ));

        let unknown_active = r#"
active_profile: missing
cameras: {}
"#;
        assert!(matches!(
            CorvetteConfig::from_yaml_str(unknown_active),
            Err(ConfigError::UnknownProfile(_))
        ));

        let unknown_override = r#"
profiles: {}
cameras:
  cam1:
    streams:
      - url: rtsp://10.0.0.1/s
        roles: [detect]
    profile_overrides:
      ghost:
        detect_fps: 8
"#;
        assert!(matches!(
            CorvetteConfig::from_yaml_str(unknown_override),
            Err(ConfigError::UnknownProfile(_))
        ));
    }

    // @REQ-STR-005
    #[test]
    fn restream_requires_known_cameras_and_redacted_secrets() -> Result<(), ConfigError> {
        let config = |streams: &str| {
            CorvetteConfig::from_yaml_str(&format!(
                "cameras: {{door: {{enabled: false}}}}\nrestream: {{port: 8554, streams: {{{streams}}}}}"
            ))
        };
        for streams in [
            "",
            "door: too-short-token",
            "yard: long-test-password",
            "door: ''",
        ] {
            assert!(config(streams).is_err(), "accepted invalid restream");
        }
        let cfg = config("door: test-password-16")?;
        assert!(!format!("{cfg:?}").contains("test-password-16"));
        assert!(
            !serde_json::to_string(&cfg)
                .unwrap_or_default()
                .contains("test-password-16")
        );
        Ok(())
    }
}

#[cfg(test)]
const PRIVACY_CONFIG: &str = "cameras: {door: {enabled: false}, yard: {enabled: false}}
ha_privacy:
  ip: 10.1.2.3
  port: 8123
  name: ha.example.org
  ca: ha.pem
  token: 'private-test-credential'
  bindings:
    door: {entity: switch.door_privacy}
";

// @REQ-INT-006
#[test]
fn binding_is_explicit_private_exact_unique_and_redacted() -> Result<(), ConfigError> {
    let yaml = PRIVACY_CONFIG;
    for (before, after) in [
        ("10.1.2.3", "127.0.0.1"),
        ("10.1.2.3", "8.8.8.8"),
        ("10.1.2.3", "169.254.169.254"),
        ("ha.example.org", "ha.example.org/foo"),
        ("ha.example.org", "127.0.0.1"),
        ("switch.door_privacy", "switch.privacy_zone_privacy"),
        ("switch.door_privacy", "switch.Door_privacy"),
        ("ha.pem", "../ca"),
        ("    door:", "    absent:"),
        ("switch.door_privacy", "switch.door_privacy_zone"),
        ("switch.door_privacy", "switch.*"),
        ("switch.door_privacy", "light.privacy"),
        ("switch.door_privacy", "switch."),
        ("switch.door_privacy", "switch.Door"),
        ("private-test-credential", "short"),
        ("8123", "0"),
        (
            "  bindings:\n    door: {entity: switch.door_privacy}",
            "  bindings: {}",
        ),
    ] {
        assert!(
            CorvetteConfig::from_yaml_str(&yaml.replace(before, after)).is_err(),
            "accepted {after}"
        );
    }
    for id in ["door", "yard"] {
        assert!(
            CorvetteConfig::from_yaml_str(&format!(
                "{yaml}    {id}: {{entity: switch.door_privacy}}\n"
            ))
            .is_err()
        );
    }
    for suffix in ["_1", "_02", "_0", "_2a", "_2_3", "_", "_zones_2", "_zone_3"] {
        assert!(!privacy_switch(&format!("switch.door_privacy{suffix}")));
    }
    assert!(!privacy_switch("switch.door_privacy_zone_privacy_2"));
    assert!(privacy_switch("switch.2nd_privacy_mode"));
    assert!(privacy_switch(&format!(
        "switch.{}_privacy_2",
        "x".repeat(238)
    )));
    assert!(!privacy_switch(&format!(
        "switch.{}_privacy_2",
        "x".repeat(239)
    )));
    assert!(!privacy_switch(&format!(
        "switch.{}_privacy",
        "x".repeat(250)
    )));
    let cfg = CorvetteConfig::from_yaml_str(yaml)?;
    for repr in [
        format!("{cfg:?}"),
        serde_json::to_string(&cfg).unwrap_or_default(),
    ] {
        assert!(!repr.contains("private-test-credential"));
        assert!(!repr.contains("switch.door_privacy"));
    }
    Ok(())
}

// @REQ-INT-006
#[test]
fn numbered_privacy_switch_keeps_its_exact_identity() -> Result<(), ConfigError> {
    let yaml = PRIVACY_CONFIG.replace("switch.door_privacy", "switch.door_privacy_2");
    let yaml = format!("{yaml}    yard: {{entity: switch.door_privacy_mode_10}}\n");
    let cfg = CorvetteConfig::from_yaml_str(&yaml)?;
    let bindings = cfg.ha_privacy.ok_or(ConfigError::InvalidBinding)?.bindings;
    let ids: Vec<_> = bindings
        .values()
        .map(|b| b.entity.expose_secret())
        .collect();
    assert_eq!(
        ids,
        ["switch.door_privacy_2", "switch.door_privacy_mode_10"]
    );
    Ok(())
}

#[cfg(test)]
// @REQ-INT-006
#[test]
fn mqtt_privacy_is_explicit_confined_and_redacted() -> Result<(), ConfigError> {
    let yaml = "cameras: {door: {enabled: false}, yard: {enabled: false}}
mqtt_privacy:
  ip: 10.2.1.1
  port: 8883
  ca: broker.pem
  username: isolated_reader
  password: '0123456789abcdef'
  bindings: {door: {key: opaque_1}, yard: {key: opaque_2, auto_resume: true}}
";
    for (from, to) in [
        ("10.2.1.1", "127.0.0.1"),
        ("broker.pem", "../outside"),
        ("broker.pem", "/root"),
        ("0123456789abcdef", "0123456789abcde"),
        ("opaque_1", "opaque_2"),
        ("opaque_1", "wild/+"),
        ("opaque_1", "#"),
        ("opaque_1", "wild/#"),
        ("door: {key", "missing: {key"),
        ("8883", "0"),
        ("key: opaque_1", "key: opaque_1, token: wrong"),
        ("auto_resume: true", "auto_resume: true, advisory: true"),
        (
            "{door: {key: opaque_1}, yard: {key: opaque_2, auto_resume: true}}",
            "{}",
        ),
    ] {
        assert!(
            CorvetteConfig::from_yaml_str(&yaml.replace(from, to)).is_err(),
            "{to}"
        );
    }
    for n in [128, 129] {
        assert_eq!(
            CorvetteConfig::from_yaml_str(&yaml.replace("isolated_reader", &"a".repeat(n))).is_ok(),
            n == 128
        );
    }
    assert!(CorvetteConfig::from_yaml_str(&yaml.replace("broker.pem", "''")).is_err());
    let both = format!(
        "{yaml}ha_privacy: {{ip: 10.1.1.2, name: ha.example.org, port: 8123, token: abcdefghijklmnop, ca: ca.pem, bindings: {{door: {{entity: switch.door_privacy}}}}}}"
    );
    assert!(CorvetteConfig::from_yaml_str(&both).is_err());
    let cfg = CorvetteConfig::from_yaml_str(yaml)?;
    for text in [
        format!("{cfg:?}"),
        serde_json::to_string(&cfg).unwrap_or_default(),
    ] {
        assert!(text.contains("mqtt_privacy"));
        for secret in ["isolated_reader", "0123456789abcdef", "opaque_1"] {
            assert!(!text.contains(secret));
        }
    }
    Ok(())
}
