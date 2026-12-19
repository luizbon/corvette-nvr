//! Pure domain entities, value objects, and hardware tier policies for Corvette NVR.

mod event;
pub use event::{DomainEvent, Transition};

use std::fmt;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Domain validation errors for core value objects.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum DomainError {
    /// Camera identifier did not meet naming or safety constraints.
    #[error("invalid camera identifier: {0}")]
    InvalidCameraId(String),
    /// Normalised bounding box coordinates were invalid or out of range.
    #[error("invalid bounding box: {0}")]
    InvalidBoundingBox(String),
}

/// Validated, path-safe and MQTT-safe camera identifier.
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(try_from = "String", into = "String")]
pub struct CameraId(String);

impl CameraId {
    /// Maximum allowed byte length for a camera identifier.
    pub const MAX_LEN: usize = 64;

    /// Constructs a validated [`CameraId`].
    ///
    /// Identifiers must be 1..=64 ASCII bytes, start with a lowercase letter or digit,
    /// and contain only `a..=z`, `0..=9`, `_`, or `-`.
    pub fn new(raw: &str) -> Result<Self, DomainError> {
        if raw.is_empty() || raw.len() > Self::MAX_LEN {
            return Err(DomainError::InvalidCameraId(
                "must be between 1 and 64 characters".to_owned(),
            ));
        }
        let mut bytes = raw.bytes();
        let Some(first) = bytes.next() else {
            return Err(DomainError::InvalidCameraId("empty identifier".to_owned()));
        };
        if !(first.is_ascii_lowercase() || first.is_ascii_digit()) {
            return Err(DomainError::InvalidCameraId(
                "must start with a lowercase ASCII letter or digit".to_owned(),
            ));
        }
        if !bytes.all(is_valid_camera_byte) {
            return Err(DomainError::InvalidCameraId(
                "may only contain lowercase ASCII letters, digits, '_' or '-'".to_owned(),
            ));
        }
        Ok(Self(raw.to_owned()))
    }

    /// Returns the underlying identifier string slice.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

fn is_valid_camera_byte(byte: u8) -> bool {
    byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_' || byte == b'-'
}

impl TryFrom<String> for CameraId {
    type Error = DomainError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(&value)
    }
}

impl From<CameraId> for String {
    fn from(value: CameraId) -> Self {
        value.0
    }
}

impl fmt::Display for CameraId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Functional role assigned to a camera media stream.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum StreamRole {
    /// Low-FPS analytics and motion/object detection stream.
    Detect,
    /// Full-quality segment recording stream.
    Record,
    /// Audio analytics and talkback stream.
    Audio,
    /// Dedicated live viewing stream.
    Live,
}

/// Ordered review severity classification.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    /// Unclassified motion-only activity.
    Motion,
    /// Confirmed tracked object outside alert zones/labels.
    Detection,
    /// High-priority alert matching alert labels or required zones.
    Alert,
}

/// Configured video decode backend for the `detect` stream.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DecodeBackend {
    /// Software CPU decode (`rust_h264` / `rust_h265`).
    #[default]
    Cpu,
    /// Linux VA-API hardware decode with automatic CPU fallback.
    Vaapi,
}

impl DecodeBackend {
    /// Stable lowercase identifier for telemetry and diagnostics.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Cpu => "cpu",
            Self::Vaapi => "vaapi",
        }
    }
}

/// Normalised `[0.0, 1.0]` bounding box in image coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(try_from = "Corners")]
pub struct BoundingBox {
    left: f32,
    top: f32,
    right: f32,
    bottom: f32,
}

#[derive(Deserialize, JsonSchema)]
struct Corners {
    left: f32,
    top: f32,
    right: f32,
    bottom: f32,
}
impl TryFrom<Corners> for BoundingBox {
    type Error = &'static str;
    fn try_from(c: Corners) -> Result<Self, Self::Error> {
        Self::checked([c.left, c.top, c.right, c.bottom])
    }
}

impl BoundingBox {
    /// Normalised edges, in constructor order.
    #[must_use]
    pub fn edges(self) -> [f32; 4] {
        [self.left, self.top, self.right, self.bottom]
    }

    /// Constructs a validated normalised [`BoundingBox`].
    pub fn new(left: f32, top: f32, right: f32, bottom: f32) -> Result<Self, DomainError> {
        Self::checked([left, top, right, bottom])
            .map_err(|message| DomainError::InvalidBoundingBox(message.to_owned()))
    }

    /// Same strict validation without allocating an error on malformed detector rows.
    pub fn checked([left, top, right, bottom]: [f32; 4]) -> Result<Self, &'static str> {
        if !all_unit_finite([left, top, right, bottom]) {
            return Err("coordinates must be finite and within [0.0, 1.0]");
        }
        if left >= right || top >= bottom {
            return Err("left must be < right and top must be < bottom");
        }
        Ok(Self {
            left,
            top,
            right,
            bottom,
        })
    }

    /// Normalised box width.
    #[must_use]
    pub fn width(&self) -> f32 {
        self.right - self.left
    }

    /// Normalised box height.
    #[must_use]
    pub fn height(&self) -> f32 {
        self.bottom - self.top
    }

    /// Normalised box area in `[0.0, 1.0]`.
    #[must_use]
    pub fn area(&self) -> f32 {
        self.precise_area() as f32
    }

    // Multiply after widening so two tiny positive spans cannot underflow to zero.
    fn precise_area(&self) -> f64 {
        f64::from(self.width()) * f64::from(self.height())
    }

    /// Intersection over union for class-aware suppression and track association.
    #[must_use]
    pub fn iou(&self, other: &Self) -> f32 {
        let w = (self.right.min(other.right) - self.left.max(other.left)).max(0.0);
        let h = (self.bottom.min(other.bottom) - self.top.max(other.top)).max(0.0);
        let intersection = f64::from(w) * f64::from(h);
        let union = self.precise_area() + other.precise_area() - intersection;
        (intersection / union) as f32
    }

    /// Width-to-height aspect ratio.
    #[must_use]
    pub fn aspect_ratio(&self) -> f32 {
        self.width() / self.height()
    }

    /// Bottom-centre anchor `(x, y)` used for zone floor-point testing.
    #[must_use]
    pub fn bottom_centre(&self) -> (f32, f32) {
        ((self.left + self.right) * 0.5, self.bottom)
    }
}

fn all_unit_finite(values: [f32; 4]) -> bool {
    values
        .into_iter()
        .all(|v| v.is_finite() && (0.0..=1.0).contains(&v))
}

/// Host hardware capabilities probed at startup.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HardwareCapabilities {
    /// Number of logical CPU cores.
    pub logical_cores: usize,
    /// Total physical RAM in MiB.
    pub total_ram_mib: u64,
    /// Whether the CPU supports AVX2 (x86_64) or NEON (ARM64).
    pub has_avx2_or_neon: bool,
    /// Whether a supported GPU/NPU hardware accelerator is present.
    pub has_hw_accelerator: bool,
}

/// Elastic execution tier governing motion, decode, and inference defaults.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum HardwareTier {
    /// Optimised for older/constrained CPUs and low-RAM hosts.
    EcoLegacy,
    /// Balanced mid-range CPU or single iGPU host.
    Balanced,
    /// High-core, high-RAM host with GPU/NPU acceleration.
    HighThroughput,
}

impl HardwareTier {
    /// Classifies host capabilities into an elastic [`HardwareTier`].
    #[must_use]
    pub fn classify(caps: &HardwareCapabilities) -> Self {
        if caps.has_hw_accelerator && caps.logical_cores >= 8 && caps.total_ram_mib >= 8192 {
            return Self::HighThroughput;
        }
        if !caps.has_hw_accelerator
            && (!caps.has_avx2_or_neon || caps.logical_cores <= 2 || caps.total_ram_mib < 4096)
        {
            return Self::EcoLegacy;
        }
        Self::Balanced
    }
}

/// Camera admission precedes the watchdog. Network symptoms never change policy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Admission {
    Disabled,
    Private,
    Ready,
}

impl Admission {
    pub fn resolve(enabled: bool, configured: bool, local: bool) -> Self {
        if configured || local {
            Self::Private
        } else if enabled {
            Self::Ready
        } else {
            Self::Disabled
        }
    }
}

// @REQ-ING-006
#[test]
fn either_hold_wins_and_clear_does_not_enable_a_disabled_camera() {
    use Admission::{Disabled, Private, Ready};
    for enabled in [false, true] {
        for (configured, local) in [(false, true), (true, true), (true, false)] {
            assert_eq!(Admission::resolve(enabled, configured, local), Private);
        }
    }
    assert_eq!(Admission::resolve(false, false, false), Disabled);
    assert_eq!(Admission::resolve(true, false, false), Ready);
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;

    // @REQ-CFG-001 @REQ-SEC-007
    #[test]
    fn camera_id_accepts_valid_and_rejects_unsafe_names() {
        let valid = CameraId::new("front_door-01").expect("valid camera id");
        assert_eq!(valid.as_str(), "front_door-01");
        assert_eq!(valid.to_string(), "front_door-01");
        assert_eq!(String::from(valid.clone()), "front_door-01");
        assert_eq!(
            CameraId::try_from("cam_2".to_owned()).expect("try_from"),
            CameraId::new("cam_2").expect("new")
        );

        let exact_max = "a".repeat(CameraId::MAX_LEN);
        assert!(CameraId::new(&exact_max).is_ok());

        let too_long = "a".repeat(CameraId::MAX_LEN + 1);
        assert!(CameraId::new(&too_long).is_err());
        assert!(CameraId::new("").is_err());
        assert!(CameraId::new("../etc").is_err());
        assert!(CameraId::new("_leading_underscore").is_err());
        assert!(CameraId::new("FrontDoor").is_err());
        assert!(CameraId::new("front/door").is_err());
        assert!(CameraId::new("front door").is_err());
    }

    // @REQ-ING-001 @REQ-REV-001
    #[test]
    fn severity_orders_motion_below_detection_below_alert() {
        assert!(Severity::Motion < Severity::Detection);
        assert!(Severity::Detection < Severity::Alert);
        assert_ne!(StreamRole::Detect, StreamRole::Record);
    }

    // @REQ-TRK-002
    #[test]
    fn bounding_box_validates_bounds_and_computes_geometry() {
        let bbox = BoundingBox::new(0.1, 0.25, 0.6, 1.0).expect("valid box");
        assert!((bbox.width() - 0.5).abs() < 1e-6);
        assert!((bbox.height() - 0.75).abs() < 1e-6);
        assert!((bbox.area() - 0.375).abs() < 1e-6);
        assert!((bbox.aspect_ratio() - (0.5 / 0.75)).abs() < 1e-6);
        let (cx, cy) = bbox.bottom_centre();
        assert!((cx - 0.35).abs() < 1e-6);
        assert!((cy - 1.0).abs() < 1e-6);

        assert!(BoundingBox::new(-0.01, 0.0, 0.5, 0.5).is_err());
        assert!(BoundingBox::new(0.0, 0.0, 1.01, 0.5).is_err());
        assert!(BoundingBox::new(f32::NAN, 0.0, 0.5, 0.5).is_err());
        assert!(BoundingBox::new(0.5, 0.0, 0.5, 0.5).is_err());
        assert!(BoundingBox::new(0.0, 0.5, 0.5, 0.5).is_err());
    }

    // @REQ-FND-002
    #[test]
    fn hardware_tier_classification_respects_all_exact_boundaries() {
        let high_min = HardwareCapabilities {
            logical_cores: 8,
            total_ram_mib: 8192,
            has_avx2_or_neon: true,
            has_hw_accelerator: true,
        };
        assert_eq!(
            HardwareTier::classify(&high_min),
            HardwareTier::HighThroughput
        );

        let high_too_few_cores = HardwareCapabilities {
            logical_cores: 7,
            ..high_min
        };
        assert_eq!(
            HardwareTier::classify(&high_too_few_cores),
            HardwareTier::Balanced
        );

        let high_too_little_ram = HardwareCapabilities {
            total_ram_mib: 8191,
            ..high_min
        };
        assert_eq!(
            HardwareTier::classify(&high_too_little_ram),
            HardwareTier::Balanced
        );

        let balanced_min = HardwareCapabilities {
            logical_cores: 3,
            total_ram_mib: 4096,
            has_avx2_or_neon: true,
            has_hw_accelerator: false,
        };
        assert_eq!(
            HardwareTier::classify(&balanced_min),
            HardwareTier::Balanced
        );

        let eco_no_simd = HardwareCapabilities {
            has_avx2_or_neon: false,
            ..balanced_min
        };
        assert_eq!(
            HardwareTier::classify(&eco_no_simd),
            HardwareTier::EcoLegacy
        );

        let eco_two_cores = HardwareCapabilities {
            logical_cores: 2,
            ..balanced_min
        };
        assert_eq!(
            HardwareTier::classify(&eco_two_cores),
            HardwareTier::EcoLegacy
        );

        let eco_low_ram = HardwareCapabilities {
            total_ram_mib: 4095,
            ..balanced_min
        };
        assert_eq!(
            HardwareTier::classify(&eco_low_ram),
            HardwareTier::EcoLegacy
        );
    }
}
