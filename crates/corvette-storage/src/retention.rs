//! Tiered retention policy engine (`continuous`, `motion`, `detections`, `alerts`) and emergency reaper.

use std::collections::HashSet;
use std::fs;
use std::path::Path;

use corvette_domain::CameraId;
use corvette_security::confine_relative_path;

use crate::{
    RecordingSegment, StorageDb, StorageError,
    segment_file::{LONGEST_CHAIN_S, continues},
};

pub(crate) const SECONDS_PER_DAY: i64 = 86_400;

/// Tiered retention configuration and emergency disk space thresholds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetentionConfig {
    /// Days to retain plain continuous segments.
    pub continuous_days: u16,
    /// Days to retain segments with motion.
    pub motion_days: u16,
    /// Days to retain segments with tracked detections.
    pub detections_days: u16,
    /// Days to retain segments with alerts.
    pub alerts_days: u16,
    /// Trigger emergency reaper when free space drops below this byte threshold.
    pub emergency_free_min_bytes: u64,
    /// Reclaim oldest non-protected segments until free space reaches this high-water mark.
    pub emergency_high_water_bytes: u64,
}

impl RetentionConfig {
    /// A snapshot is detection evidence: keep it as long as a quiet segment
    /// carrying a detection. Zero means snapshots are not retained at all.
    #[must_use]
    pub fn snapshot_days(&self) -> u16 {
        self.continuous_days.max(self.detections_days)
    }
}

/// Summary of segments removed during a retention/emergency reap pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ReapReport {
    /// Number of segments deleted due to tier expiry.
    pub expired_deleted: usize,
    /// Number of segments deleted due to emergency low-disk pressure.
    pub emergency_deleted: usize,
    /// Total bytes reclaimed from disk.
    pub bytes_reclaimed: u64,
}

/// Computes the highest applicable retention days for `seg` under `cfg`.
#[must_use]
pub fn effective_retention_days(seg: &RecordingSegment, cfg: &RetentionConfig) -> u16 {
    let mut days = cfg.continuous_days;
    if seg.motion_count > 0 {
        days = days.max(cfg.motion_days);
    }
    if seg.has_detection {
        days = days.max(cfg.detections_days);
    }
    if seg.has_alert {
        days = days.max(cfg.alerts_days);
    }
    days
}

/// Enforces tiered retention expiry and emergency low-disk reaping for `camera_id`.
///
/// Protected segments (`seg.protected == true`) and files outside `recordings_root` are never deleted.
pub fn reap_segments(
    db: &StorageDb,
    recordings_root: &Path,
    camera_id: &CameraId,
    cfg: &RetentionConfig,
    now_unix_s: i64,
    current_free_bytes: u64,
) -> Result<ReapReport, StorageError> {
    let _snapshot = db
        .retention
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let segments = db.list_segments_for_camera(camera_id)?;
    let mut free = segments.clone();
    db.exclude_event_windows(camera_id, now_unix_s, &mut free)?;
    let free: HashSet<_> = free.iter().filter(|s| !s.protected).map(|s| s.id).collect();
    let pinned = with_dependencies(&segments, |seg| !free.contains(&seg.id));
    let current = with_dependencies(&segments, |seg| !is_expired(seg, cfg, now_unix_s));
    let mut report = ReapReport::default();
    let mut delete_ids = Vec::new();
    let mut surviving = Vec::new();

    for seg in segments {
        if pinned.contains(&seg.id) {
            continue;
        }
        if !current.contains(&seg.id) {
            remove_confined_file(recordings_root, &seg.relative_path)?;
            report.expired_deleted += 1;
            report.bytes_reclaimed = report
                .bytes_reclaimed
                .saturating_add(seg.segment_size_bytes);
            delete_ids.push(seg.id);
        } else {
            surviving.push(seg);
        }
    }

    if current_free_bytes.saturating_add(report.bytes_reclaimed) < cfg.emergency_free_min_bytes {
        let mut head = None;
        for seg in surviving {
            // Do not stop halfway: the rest of a long GOP could not be decoded.
            let depends = continues(&seg.relative_path);
            let orphaned =
                depends && head.is_some_and(|start| seg.start_time_s - start <= LONGEST_CHAIN_S);
            if current_free_bytes.saturating_add(report.bytes_reclaimed)
                >= cfg.emergency_high_water_bytes
                && !orphaned
            {
                break;
            }
            if !depends || head.is_none() {
                head = Some(seg.start_time_s);
            }
            remove_confined_file(recordings_root, &seg.relative_path)?;
            report.emergency_deleted += 1;
            report.bytes_reclaimed = report
                .bytes_reclaimed
                .saturating_add(seg.segment_size_bytes);
            delete_ids.push(seg.id);
        }
    }

    let _ = db.delete_segments_by_ids(&delete_ids)?;
    Ok(report)
}

/// IDs of the wanted segments and of the earlier ones they need for decoding.
/// Segments ascend by time.
fn with_dependencies(
    segments: &[RecordingSegment],
    wanted: impl Fn(&RecordingSegment) -> bool,
) -> HashSet<i64> {
    let mut ids = HashSet::new();
    let mut needed_by: Option<i64> = None;
    for seg in segments.iter().rev() {
        if wanted(seg) {
            needed_by = Some(seg.start_time_s);
        }
        needed_by = needed_by.filter(|time| time - seg.start_time_s <= LONGEST_CHAIN_S);
        if needed_by.is_some() {
            ids.insert(seg.id);
        }
        needed_by = needed_by.filter(|_| continues(&seg.relative_path));
    }
    ids
}

fn is_expired(seg: &RecordingSegment, cfg: &RetentionConfig, now_unix_s: i64) -> bool {
    let retention_secs =
        i64::from(effective_retention_days(seg, cfg)).saturating_mul(SECONDS_PER_DAY);
    now_unix_s.saturating_sub(seg.end_time_s) > retention_secs
}

fn remove_confined_file(recordings_root: &Path, relative_path: &str) -> Result<(), StorageError> {
    let confined = confine_relative_path(recordings_root, Path::new(relative_path))?;
    if confined.exists() {
        fs::remove_file(confined)?;
    }
    Ok(())
}
