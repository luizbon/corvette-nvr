//! Read-only host hardware capability probing and elastic runtime sizing.

use std::fs;
use std::path::{Path, PathBuf};

use corvette_domain::{HardwareCapabilities, HardwareTier};
use sysinfo::System;

/// Filesystem device directories inspected for GPU/NPU accelerators on Linux.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcceleratorPaths {
    /// DRM render node directory (e.g. `/dev/dri`).
    pub dri_dir: PathBuf,
    /// Root device directory (e.g. `/dev`).
    pub dev_dir: PathBuf,
    /// Linux accel subsystem directory (e.g. `/dev/accel`).
    pub accel_dir: PathBuf,
}

impl AcceleratorPaths {
    /// Standard Linux kernel device paths.
    #[must_use]
    pub fn default_linux() -> Self {
        Self {
            dri_dir: PathBuf::from("/dev/dri"),
            dev_dir: PathBuf::from("/dev"),
            accel_dir: PathBuf::from("/dev/accel"),
        }
    }
}

/// Elastic runtime parameters derived from the host [`HardwareTier`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RuntimeProfile {
    /// Classified host hardware tier.
    pub tier: HardwareTier,
    /// Recommended Tokio worker thread count.
    pub worker_threads: usize,
    /// Whether cameras should default to Eco keyframe-only idle decoding.
    pub default_eco_keyframe_idle: bool,
    /// Maximum concurrent hardware/CPU decode workers.
    pub max_concurrent_decodes: usize,
    /// Maximum concurrent live detector instances.
    pub max_concurrent_inferences: usize,
    /// RGB bytes retained for unpublished snapshots across all cameras.
    pub max_snapshot_bytes: usize,
}

impl RuntimeProfile {
    /// Computes an elastic [`RuntimeProfile`] for the given tier and core count.
    #[must_use]
    pub fn for_tier(tier: HardwareTier, logical_cores: usize) -> Self {
        match tier {
            HardwareTier::EcoLegacy => Self {
                tier,
                worker_threads: logical_cores.clamp(1, 2),
                default_eco_keyframe_idle: true,
                max_concurrent_decodes: 1,
                max_concurrent_inferences: 1,
                max_snapshot_bytes: 25_165_824,
            },
            HardwareTier::Balanced => Self {
                tier,
                worker_threads: logical_cores.clamp(1, 4),
                default_eco_keyframe_idle: true,
                max_concurrent_decodes: 2,
                max_concurrent_inferences: logical_cores.clamp(1, 4),
                max_snapshot_bytes: 75_497_472,
            },
            HardwareTier::HighThroughput => Self {
                tier,
                worker_threads: logical_cores.max(1),
                default_eco_keyframe_idle: false,
                max_concurrent_decodes: logical_cores.clamp(2, 16),
                max_concurrent_inferences: logical_cores.clamp(2, 16),
                max_snapshot_bytes: 201_326_592,
            },
        }
    }
}

/// Parses `MemTotal: <N> kB` from `/proc/meminfo`-formatted text into MiB.
#[must_use]
pub fn parse_proc_meminfo_mib(content: &str) -> Option<u64> {
    for line in content.lines() {
        if let Some(rest) = line.strip_prefix("MemTotal:") {
            let kb_str = rest.split_whitespace().next()?;
            let kb: u64 = kb_str.parse().ok()?;
            return Some(kb / 1024);
        }
    }
    None
}

/// Scans read-only device directories for GPU/NPU accelerator nodes (`renderD*`, `apex_*`, `hailo*`, `rknpu*`, `accel*`).
#[must_use]
pub fn detect_accelerators_in_fs(paths: &AcceleratorPaths) -> bool {
    dir_has_prefix(&paths.dri_dir, &["renderD"])
        || dir_has_prefix(&paths.dev_dir, &["apex_", "hailo", "rknpu"])
        || dir_has_prefix(&paths.accel_dir, &["accel"])
}

fn dir_has_prefix(dir: &Path, prefixes: &[&str]) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    entries
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .any(|name| prefixes.iter().any(|p| name.starts_with(p)))
}

/// Converts byte counts to MiB.
#[must_use]
pub const fn bytes_to_mib(bytes: u64) -> u64 {
    bytes / (1024 * 1024)
}

/// Probes the local host's CPU cores, physical RAM, SIMD support, and GPU/NPU presence.
#[must_use]
pub fn probe_host_capabilities() -> HardwareCapabilities {
    let logical_cores = std::thread::available_parallelism()
        .map(usize::from)
        .unwrap_or(1);

    let total_ram_mib = if let Ok(mut sys) = System::new() {
        sys.refresh_memory();
        bytes_to_mib(sys.total_memory())
    } else {
        0
    };

    #[cfg(target_arch = "x86_64")]
    let has_avx2_or_neon = std::arch::is_x86_feature_detected!("avx2");
    #[cfg(target_arch = "aarch64")]
    let has_avx2_or_neon = true;
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    let has_avx2_or_neon = false;

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    let has_hw_accelerator = true;
    #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
    let has_hw_accelerator = detect_accelerators_in_fs(&AcceleratorPaths::default_linux());

    HardwareCapabilities {
        logical_cores,
        total_ram_mib,
        has_avx2_or_neon,
        has_hw_accelerator,
    }
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;

    // @REQ-FND-002
    #[test]
    fn parses_proc_meminfo_and_detects_accelerators_in_fs() {
        let meminfo = "MemTotal:       16384000 kB\nMemFree:         1024000 kB\n";
        assert_eq!(parse_proc_meminfo_mib(meminfo), Some(16000));
        assert_eq!(parse_proc_meminfo_mib("MemFree: 100 kB\n"), None);
        assert_eq!(parse_proc_meminfo_mib("MemTotal: bad kB\n"), None);

        let base = std::env::temp_dir().join(format!("corvette_hw_{}", std::process::id()));
        let dri = base.join("dri");
        let dev = base.join("dev");
        let accel = base.join("accel");
        fs::create_dir_all(&dri).expect("create dri");
        fs::create_dir_all(&dev).expect("create dev");
        fs::create_dir_all(&accel).expect("create accel");

        let paths = AcceleratorPaths {
            dri_dir: dri.clone(),
            dev_dir: dev.clone(),
            accel_dir: accel.clone(),
        };
        assert!(!detect_accelerators_in_fs(&paths));

        fs::write(dri.join("renderD128"), b"").expect("write renderD128");
        assert!(detect_accelerators_in_fs(&paths));
        fs::remove_file(dri.join("renderD128")).expect("remove renderD128");

        fs::write(dev.join("hailo0"), b"").expect("write hailo0");
        assert!(detect_accelerators_in_fs(&paths));
        fs::remove_file(dev.join("hailo0")).expect("remove hailo0");

        fs::write(accel.join("accel0"), b"").expect("write accel0");
        assert!(detect_accelerators_in_fs(&paths));

        let _ = fs::remove_dir_all(&base);
    }

    // @REQ-FND-002
    #[test]
    fn runtime_profile_scales_elastically_by_tier_and_cores() {
        let eco = RuntimeProfile::for_tier(HardwareTier::EcoLegacy, 4);
        assert_eq!(eco.worker_threads, 2);
        assert!(eco.default_eco_keyframe_idle);
        assert_eq!(eco.max_concurrent_decodes, 1);
        assert_eq!(eco.max_concurrent_inferences, 1);
        // Four 1080p RGB frames: replacing a best frame briefly needs two.
        assert!(eco.max_snapshot_bytes >= 4 * 1920 * 1080 * 3);
        assert_eq!(eco.max_snapshot_bytes, 25_165_824);

        let balanced = RuntimeProfile::for_tier(HardwareTier::Balanced, 8);
        assert_eq!(balanced.worker_threads, 4);
        assert!(balanced.default_eco_keyframe_idle);
        assert_eq!(balanced.max_concurrent_decodes, 2);
        assert_eq!(balanced.max_concurrent_inferences, 4);
        assert_eq!(balanced.max_snapshot_bytes, 75_497_472);

        let high = RuntimeProfile::for_tier(HardwareTier::HighThroughput, 32);
        assert_eq!(high.worker_threads, 32);
        assert!(!high.default_eco_keyframe_idle);
        assert_eq!(high.max_concurrent_decodes, 16);
        assert_eq!(high.max_concurrent_inferences, 16);
        assert_eq!(high.max_snapshot_bytes, 201_326_592);

        assert_eq!(bytes_to_mib(8 * 1024 * 1024), 8);
        let host = probe_host_capabilities();
        assert!(host.logical_cores >= 1);
        assert!(host.total_ram_mib > 0);
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        {
            assert!(host.has_avx2_or_neon);
            assert!(host.has_hw_accelerator);
        }
    }
}
