//! Upstream Frigate (`v0.16`–`v0.18`) `config.yml` importer and migration diagnostics.

use std::collections::BTreeMap;

use corvette_domain::HardwareTier;
use serde::Deserialize;

use crate::{
    CameraConfig, CameraProfileOverride, ConfigError, CorvetteConfig, DetectDefaults,
    FrigateFfmpegConfig, GlobalDefaultsConfig, ObjectFilterConfig, ObjectsConfig,
    ProfileDefinition, RecordDefaults, SnapshotDefaults, is_forbidden_stream_scheme,
};

/// Severity of a Frigate configuration migration diagnostic.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiagnosticSeverity {
    /// Informational recommendation (e.g. hardware-tier tuning).
    Info,
    /// Deprecated or unsupported upstream field warning.
    Warning,
}

/// Actionable migration diagnostic produced during Frigate config import.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportDiagnostic {
    /// Diagnostic severity.
    pub severity: DiagnosticSeverity,
    /// Config path associated with the diagnostic.
    pub path: String,
    /// Human-readable message.
    pub message: String,
}

/// Result returned by [`import_frigate_yaml`].
#[derive(Debug, Clone, PartialEq)]
pub struct ImportReport {
    /// Normalised and validated Corvette configuration.
    pub config: CorvetteConfig,
    /// Migration warnings and recommendations.
    pub diagnostics: Vec<ImportDiagnostic>,
}

#[derive(Debug, Default, Deserialize)]
struct RawFrigateConfig {
    #[serde(default)]
    detectors: BTreeMap<String, RawDetector>,
    #[serde(default)]
    go2rtc: Option<RawGo2Rtc>,
    #[serde(default)]
    detect: Option<RawDetect>,
    #[serde(default)]
    objects: Option<RawObjects>,
    #[serde(default)]
    record: Option<RawRecord>,
    #[serde(default)]
    snapshots: Option<RawSnapshots>,
    #[serde(default)]
    ui: Option<RawUi>,
    #[serde(default)]
    profiles: BTreeMap<String, ProfileDefinition>,
    #[serde(default)]
    cameras: BTreeMap<String, RawFrigateCamera>,
}

#[derive(Debug, Default, Deserialize)]
struct RawDetector {
    #[serde(default, rename = "type")]
    detector_type: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct RawGo2Rtc {
    #[serde(default)]
    streams: BTreeMap<String, serde_yaml_value::StringOrVec>,
}

mod serde_yaml_value {
    use serde::Deserialize;

    #[derive(Debug, Deserialize)]
    #[serde(untagged)]
    pub enum StringOrVec {
        One(String),
        Many(Vec<String>),
    }

    impl StringOrVec {
        pub fn as_slice(&self) -> Vec<&str> {
            match self {
                Self::One(s) => vec![s.as_str()],
                Self::Many(v) => v.iter().map(String::as_str).collect(),
            }
        }
    }
}

#[derive(Debug, Default, Deserialize)]
struct RawDetect {
    #[serde(default)]
    fps: Option<u8>,
    #[serde(default)]
    width: Option<u32>,
    #[serde(default)]
    height: Option<u32>,
}

#[derive(Debug, Default, Deserialize)]
struct RawRecord {
    #[serde(default)]
    enabled: Option<bool>,
    #[serde(default)]
    continuous: Option<RawRetentionDays>,
    #[serde(default)]
    motion: Option<RawRetentionDays>,
    #[serde(default)]
    alerts: Option<RawRetentionDays>,
    #[serde(default)]
    detections: Option<RawRetentionDays>,
}

#[derive(Debug, Default, Deserialize)]
struct RawRetentionDays {
    #[serde(default)]
    days: Option<u16>,
}

#[derive(Debug, Default, Deserialize)]
struct RawSnapshots {
    #[serde(default)]
    enabled: Option<bool>,
    #[serde(default)]
    quality: Option<u8>,
    #[serde(default)]
    clean_copy: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
struct RawUi {
    #[serde(default)]
    strftime_fmt: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct RawObjects {
    #[serde(default)]
    filters: BTreeMap<String, RawObjectFilter>,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct RawObjectFilter {
    #[serde(default)]
    min_area: Option<f32>,
    #[serde(default)]
    max_area: Option<f32>,
    #[serde(default)]
    min_ratio: Option<f32>,
    #[serde(default)]
    max_ratio: Option<f32>,
    #[serde(default)]
    min_score: Option<f32>,
    #[serde(default)]
    threshold: Option<f32>,
}

#[derive(Debug, Default, Deserialize)]
struct RawFrigateCamera {
    #[serde(default = "default_true")]
    enabled: bool,
    #[serde(default)]
    ffmpeg: Option<FrigateFfmpegConfig>,
    #[serde(default)]
    detect: Option<RawDetect>,
    #[serde(default)]
    objects: Option<RawObjects>,
    #[serde(default)]
    record: Option<RawRecord>,
    #[serde(default)]
    snapshots: Option<RawSnapshots>,
    #[serde(default)]
    profiles: BTreeMap<String, RawCameraProfile>,
}

#[derive(Debug, Default, Deserialize)]
struct RawCameraProfile {
    #[serde(default)]
    enabled: Option<bool>,
    #[serde(default)]
    detect: Option<RawDetect>,
}

const fn default_true() -> bool {
    true
}

/// Imports an upstream Frigate `config.yml` (`v0.16`–`v0.18`), validates safety, and emits diagnostics.
pub fn import_frigate_yaml(
    yaml: &str,
    host_tier: HardwareTier,
) -> Result<ImportReport, ConfigError> {
    let raw: RawFrigateConfig = crate::yaml::parse(yaml)?;
    let mut diagnostics = Vec::new();

    check_go2rtc_safety(&raw.go2rtc)?;
    collect_global_diagnostics(&raw, host_tier, &mut diagnostics);

    let defaults = build_global_defaults(&raw, host_tier);
    let global_objects = to_objects(
        &raw.objects,
        raw.detect.as_ref(),
        "global",
        &mut diagnostics,
    );
    let mut cameras = BTreeMap::new();
    for (name, raw_cam) in raw.cameras {
        let cam = convert_camera(
            name.as_str(),
            raw_cam,
            raw.detect.as_ref(),
            &mut diagnostics,
        );
        cameras.insert(name, cam);
    }

    let mut config = CorvetteConfig {
        ha_privacy: None,
        mqtt_privacy: None,
        frigate_mqtt: None,
        face_recognition: Default::default(),
        restream: None,
        https: None,
        storage: Default::default(),
        defaults,
        objects: global_objects,
        cameras,
        profiles: raw.profiles,
        active_profile: None,
    };
    config.normalise_and_validate()?;

    Ok(ImportReport {
        config,
        diagnostics,
    })
}

fn check_go2rtc_safety(go2rtc: &Option<RawGo2Rtc>) -> Result<(), ConfigError> {
    let Some(g) = go2rtc else {
        return Ok(());
    };
    for (stream_name, sources) in &g.streams {
        for src in sources.as_slice() {
            if is_forbidden_stream_scheme(src) {
                return Err(ConfigError::UnsafeDirective {
                    scope: format!("go2rtc.streams.{stream_name}"),
                    reason: "exec:/echo:/expr: stream sources are forbidden in Corvette NVR"
                        .to_owned(),
                });
            }
        }
    }
    Ok(())
}

fn collect_global_diagnostics(
    raw: &RawFrigateConfig,
    host_tier: HardwareTier,
    diagnostics: &mut Vec<ImportDiagnostic>,
) {
    for (name, det) in &raw.detectors {
        if det.detector_type.as_deref() == Some("deepstack") {
            diagnostics.push(ImportDiagnostic {
                severity: DiagnosticSeverity::Warning,
                path: format!("detectors.{name}"),
                message: "DeepStack detector is deprecated upstream and excluded; migrate to ort or tract".to_owned(),
            });
        }
    }
    if let Some(snap) = &raw.snapshots
        && snap.clean_copy.is_some()
    {
        diagnostics.push(ImportDiagnostic {
            severity: DiagnosticSeverity::Warning,
            path: "snapshots.clean_copy".to_owned(),
            message: "snapshots.clean_copy was removed in Frigate 0.18; Corvette always stores clean WebP snapshots".to_owned(),
        });
    }
    if let Some(ui) = &raw.ui
        && ui.strftime_fmt.is_some()
    {
        diagnostics.push(ImportDiagnostic {
            severity: DiagnosticSeverity::Warning,
            path: "ui.strftime_fmt".to_owned(),
            message: "ui.strftime_fmt was removed in Frigate 0.17 and ignored".to_owned(),
        });
    }
    if host_tier == HardwareTier::EcoLegacy {
        diagnostics.push(ImportDiagnostic {
            severity: DiagnosticSeverity::Info,
            path: "defaults.detect.eco_keyframe_idle".to_owned(),
            message: "EcoLegacy host detected; enabling eco_keyframe_idle by default to reduce CPU decode load".to_owned(),
        });
    }
}

fn build_global_defaults(raw: &RawFrigateConfig, host_tier: HardwareTier) -> GlobalDefaultsConfig {
    let mut detect = DetectDefaults {
        eco_keyframe_idle: host_tier != HardwareTier::HighThroughput,
        ..DetectDefaults::default()
    };
    if let Some(d) = &raw.detect {
        if let Some(fps) = d.fps {
            detect.fps = fps;
        }
        detect.width = d.width;
        detect.height = d.height;
    }

    GlobalDefaultsConfig {
        detect,
        record: convert_record(raw.record.as_ref()),
        snapshots: convert_snapshots(raw.snapshots.as_ref()),
    }
}

fn convert_record(raw: Option<&RawRecord>) -> RecordDefaults {
    let mut out = RecordDefaults::default();
    if let Some(r) = raw {
        if let Some(enabled) = r.enabled {
            out.enabled = enabled;
        }
        if let Some(days) = r.continuous.as_ref().and_then(|c| c.days) {
            out.continuous_days = days;
        }
        if let Some(days) = r.motion.as_ref().and_then(|m| m.days) {
            out.motion_days = days;
        }
        if let Some(days) = r.alerts.as_ref().and_then(|a| a.days) {
            out.alerts_days = days;
        }
        if let Some(days) = r.detections.as_ref().and_then(|d| d.days) {
            out.detections_days = days;
        }
    }
    out
}

fn convert_snapshots(raw: Option<&RawSnapshots>) -> SnapshotDefaults {
    let mut out = SnapshotDefaults::default();
    if let Some(s) = raw {
        if let Some(enabled) = s.enabled {
            out.enabled = enabled;
        }
        if let Some(quality) = s.quality {
            out.quality = quality;
        }
    }
    out
}

fn frame_pixels(detect: Option<&RawDetect>) -> Option<f32> {
    let d = detect?;
    Some(d.width? as f32 * d.height? as f32)
}

fn normalise_area(
    value: f32,
    pixels: Option<f32>,
    path: &str,
    diagnostics: &mut Vec<ImportDiagnostic>,
) -> Option<f32> {
    if value < 1.0 {
        return Some(value);
    }
    let Some(px) = pixels else {
        diagnostics.push(ImportDiagnostic {
            severity: DiagnosticSeverity::Warning,
            path: path.to_owned(),
            message:
                "pixel area bounds require detect.width and detect.height to normalise; ignored"
                    .to_owned(),
        });
        return None;
    };
    Some(value / px)
}

fn to_objects(
    raw: &Option<RawObjects>,
    detect: Option<&RawDetect>,
    scope: &str,
    diagnostics: &mut Vec<ImportDiagnostic>,
) -> ObjectsConfig {
    let mut out = ObjectsConfig::default();
    let pixels = frame_pixels(detect);
    for (label, filter) in raw.as_ref().map(|o| o.filters.clone()).unwrap_or_default() {
        let path = format!("{scope}.objects.filters.{label}");
        if filter.threshold.is_some() && filter.min_score.is_none() {
            diagnostics.push(ImportDiagnostic {
                severity: DiagnosticSeverity::Info,
                path: format!("{path}.threshold"),
                message: "Frigate detector threshold is mapped to min_score".to_owned(),
            });
        }
        out.filters.insert(
            label.clone(),
            ObjectFilterConfig {
                min_area: filter.min_area.and_then(|v| {
                    normalise_area(v, pixels, &format!("{path}.min_area"), diagnostics)
                }),
                max_area: filter.max_area.and_then(|v| {
                    normalise_area(v, pixels, &format!("{path}.max_area"), diagnostics)
                }),
                min_ratio: filter.min_ratio,
                max_ratio: filter.max_ratio,
                min_score: filter.min_score.or(filter.threshold),
            },
        );
    }
    out
}

fn convert_camera(
    name: &str,
    raw_cam: RawFrigateCamera,
    global_detect: Option<&RawDetect>,
    diagnostics: &mut Vec<ImportDiagnostic>,
) -> CameraConfig {
    if let Some(snap) = &raw_cam.snapshots
        && snap.clean_copy.is_some()
    {
        diagnostics.push(ImportDiagnostic {
            severity: DiagnosticSeverity::Warning,
            path: "camera.snapshots.clean_copy".to_owned(),
            message: "clean_copy is obsolete and ignored".to_owned(),
        });
    }

    let profile_overrides = raw_cam
        .profiles
        .into_iter()
        .map(|(k, v)| {
            (
                k,
                CameraProfileOverride {
                    enabled: v.enabled,
                    detect_fps: v.detect.and_then(|d| d.fps),
                    eco_keyframe_idle: None,
                },
            )
        })
        .collect();

    CameraConfig {
        enabled: raw_cam.enabled,
        privacy_hold: false,
        decode: false,
        mobilenet: false,
        motion: Default::default(),
        masks: Default::default(),
        zones: Default::default(),
        objects: to_objects(
            &raw_cam.objects,
            raw_cam.detect.as_ref().or(global_detect),
            name,
            diagnostics,
        ),
        stationary: None,
        streams: Vec::new(),
        ffmpeg: raw_cam.ffmpeg,
        detect_fps: raw_cam.detect.and_then(|d| d.fps),
        eco_keyframe_idle: None,
        record: raw_cam.record.as_ref().map(|r| convert_record(Some(r))),
        snapshots: raw_cam
            .snapshots
            .as_ref()
            .map(|s| convert_snapshots(Some(s))),
        profile_overrides,
    }
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;
    use corvette_domain::CameraId;

    // @REQ-CFG-002
    #[test]
    fn imports_frigate_config_with_tiered_retention_profiles_and_diagnostics() {
        let frigate_yml = r#"
detectors:
  legacy_ds:
    type: deepstack
detect:
  fps: 6
  width: 1280
  height: 720
record:
  enabled: true
  continuous:
    days: 3
  motion:
    days: 14
  alerts:
    days: 60
snapshots:
  enabled: true
  quality: 75
  clean_copy: true
ui:
  strftime_fmt: "%Y-%m-%d"
profiles:
  away:
    friendly_name: Away Mode
cameras:
  front_door:
    ffmpeg:
      inputs:
        - path: rtsp://admin:pass@192.168.1.20:554/stream1
          roles: [detect, record]
    profiles:
      away:
        detect:
          fps: 10
"#;
        let report =
            import_frigate_yaml(frigate_yml, HardwareTier::EcoLegacy).expect("import succeeds");
        assert_eq!(report.config.defaults.detect.fps, 6);
        assert!(report.config.defaults.detect.eco_keyframe_idle);
        assert_eq!(report.config.defaults.record.continuous_days, 3);
        assert_eq!(report.config.defaults.record.motion_days, 14);
        assert_eq!(report.config.defaults.record.alerts_days, 60);
        assert_eq!(report.config.defaults.snapshots.quality, 75);

        let cam_id = CameraId::new("front_door").expect("valid");
        let eff = report
            .config
            .effective_camera_state(&cam_id)
            .expect("camera exists");
        assert!(eff.enabled);
        assert_eq!(eff.detect_fps, 6);

        let high_report =
            import_frigate_yaml(frigate_yml, HardwareTier::HighThroughput).expect("high import");
        assert!(!high_report.config.defaults.detect.eco_keyframe_idle);

        assert!(
            report
                .diagnostics
                .iter()
                .any(|d| d.path == "detectors.legacy_ds"
                    && d.severity == DiagnosticSeverity::Warning)
        );
        assert!(
            report
                .diagnostics
                .iter()
                .any(|d| d.path == "snapshots.clean_copy")
        );
        assert!(
            report
                .diagnostics
                .iter()
                .any(|d| d.path == "ui.strftime_fmt")
        );
        assert!(
            report
                .diagnostics
                .iter()
                .any(|d| d.path == "defaults.detect.eco_keyframe_idle"
                    && d.severity == DiagnosticSeverity::Info)
        );
    }

    // @REQ-CFG-002 @REQ-SEC-007
    #[test]
    fn rejects_unsafe_go2rtc_exec_directives_during_import() {
        let bad_yml = r#"
go2rtc:
  streams:
    bad_stream:
      - exec:/bin/sh -c id
cameras: {}
"#;
        let err = import_frigate_yaml(bad_yml, HardwareTier::Balanced).expect_err("must reject");
        assert!(matches!(err, ConfigError::UnsafeDirective { .. }));
    }
}
