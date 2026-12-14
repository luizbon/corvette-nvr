//! Typed configuration, JSON Schema generation, Frigate YAML importer, and Profile resolution.

pub mod frigate_import;
pub mod secrets;

use std::collections::BTreeMap;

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

/// Top-level Corvette NVR configuration.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CorvetteConfig {
    /// Global defaults inherited by all cameras unless overridden.
    #[serde(default)]
    pub defaults: GlobalDefaultsConfig,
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

/// Named profile metadata.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProfileDefinition {
    /// Optional human-readable profile name.
    #[serde(default)]
    pub friendly_name: Option<String>,
}

/// Per-camera configuration supporting both native `streams` and Frigate `ffmpeg.inputs`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CameraConfig {
    /// Whether the camera is enabled.
    #[serde(default = "default_true")]
    pub enabled: bool,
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
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectiveCameraConfig {
    /// Validated camera identifier.
    pub id: CameraId,
    /// Effective enabled state.
    pub enabled: bool,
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

impl CorvetteConfig {
    /// Parses, normalises (importing Frigate `ffmpeg.inputs` if present), and validates YAML.
    pub fn from_yaml_str(yaml: &str) -> Result<Self, ConfigError> {
        let mut cfg: Self = serde_saphyr::from_str(yaml)?;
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

    pub(crate) fn normalise_and_validate(&mut self) -> Result<(), ConfigError> {
        validate_fps("global", self.defaults.detect.fps)?;
        validate_snapshot_quality("global", self.defaults.snapshots.quality)?;

        if let Some(active) = &self.active_profile
            && !self.profiles.contains_key(active)
        {
            return Err(ConfigError::UnknownProfile(active.clone()));
        }

        for (name, cam) in &mut self.cameras {
            CameraId::new(name)?;
            import_frigate_inputs(name, cam)?;
            validate_camera(name, cam, &self.profiles)?;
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
}
