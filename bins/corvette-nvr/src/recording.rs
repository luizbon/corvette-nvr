//! Synchronous recording operations, always called at startup or on blocking workers.
mod activity;
mod gallery;
pub(crate) use activity::{Activity, Observation, Reporter};
pub(crate) use gallery::{Capture, Gallery, Image, Improvement, Snapshots};
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use corvette_config::{RecordDefaults, StorageConfig};
use corvette_domain::CameraId;
use corvette_media::EncodedPacket;
use corvette_runtime::{FlushHook, RuntimeError, supervisor::BoxFuture};
use corvette_security::confine_relative_path;
use corvette_storage::{
    NewRecordingSegment, RecorderConfig, RetentionConfig, SegmentRecorder, StorageDb, StorageError,
    reap_segments,
};

const LOW_DISK_BYTES: u64 = 268_435_456;

pub(crate) struct Archive {
    root: PathBuf,
    pub(crate) db: Arc<StorageDb>,
    pub(crate) gallery: Gallery,
    // Recovery may remove partial files. Exclude a second writer until the last I/O completes.
    _lock: File,
}

fn child(root: &Path, name: &Path) -> Result<PathBuf, StorageError> {
    let path = confine_relative_path(root, name)?;
    if path.is_symlink() {
        return Err(StorageError::InvalidConfig("linked storage path".into()));
    }
    Ok(path)
}

impl Archive {
    pub(crate) fn open(
        base: &Path,
        cfg: &StorageConfig,
        snapshot_bytes: usize,
    ) -> Result<Arc<Self>, StorageError> {
        let root = child(base, &cfg.directory)?;
        fs::create_dir_all(&root)?;
        let lock = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(child(&root, Path::new(".writer.lock"))?)?;
        lock.try_lock()
            .map_err(|_| StorageError::InvalidConfig("recording directory busy".into()))?;
        for name in [
            "index.sqlite-wal",
            "index.sqlite-shm",
            "index.sqlite-journal",
        ] {
            child(&root, Path::new(name))?;
        }
        let db = StorageDb::open(&child(&root, Path::new("index.sqlite"))?)?;
        Ok(Arc::new(Self {
            root,
            db: Arc::new(db),
            gallery: Gallery::new(snapshot_bytes),
            _lock: lock,
        }))
    }
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

fn retention(policy: &RecordDefaults) -> RetentionConfig {
    RetentionConfig {
        continuous_days: policy.continuous_days,
        motion_days: policy.motion_days,
        alerts_days: policy.alerts_days,
        detections_days: policy.detections_days,
        emergency_free_min_bytes: LOW_DISK_BYTES,
        emergency_high_water_bytes: 536_870_912,
    }
}

fn available(root: &Path) -> std::io::Result<u64> {
    #[cfg(unix)]
    {
        let info = rustix::fs::statvfs(root)?;
        Ok(info.f_bavail.saturating_mul(info.f_frsize))
    }
    #[cfg(not(unix))]
    {
        // Age-based retention only where we cannot probe the volume.
        let _ = root;
        Ok(u64::MAX)
    }
}

struct Writer {
    archive: Arc<Archive>,
    camera: CameraId,
    policy: RetentionConfig,
    segment_us: i64,
    recorder: Option<SegmentRecorder>,
    pending: Vec<NewRecordingSegment>,
    activity: Option<Activity>,
}

impl Writer {
    fn reap(&self) -> Result<(), StorageError> {
        let root = &self.archive.root;
        let now = unix_now();
        reap_segments(
            &self.archive.db,
            root,
            &self.camera,
            &self.policy,
            now,
            available(root)?,
        )?;
        self.archive
            .db
            .reap_snapshots(root, &self.camera, &self.policy, now)?;
        Ok(())
    }

    fn push(&mut self, packet: &Arc<EncodedPacket>) -> Result<(), StorageError> {
        let recorder = match &mut self.recorder {
            Some(recorder) => recorder,
            None => {
                let desc = &packet
                    .video
                    .as_ref()
                    .ok_or_else(|| StorageError::InvalidConfig("missing video".into()))?
                    .descriptor;
                self.recorder.insert(SegmentRecorder::new(RecorderConfig {
                    camera_id: self.camera.clone(),
                    recordings_root: self.archive.root.clone(),
                    segment_duration_us: self.segment_us,
                    codec: desc.codec,
                    dimensions: desc
                        .dimensions
                        .ok_or_else(|| StorageError::InvalidConfig("missing dimensions".into()))?,
                    timescale: desc.clock_rate,
                    extradata: desc.extradata.clone(),
                })?)
            }
        };
        Self::capture(
            &mut self.activity,
            &mut self.pending,
            recorder,
            Some(packet),
            |recorder| recorder.push_packet(packet),
        )
    }

    // Rotation (including a change of stream parameters) can replace the open
    // samples, so take the same pre-operation snapshot for push and final flush.
    fn capture(
        activity: &mut Option<Activity>,
        pending: &mut Vec<NewRecordingSegment>,
        recorder: &mut SegmentRecorder,
        packet: Option<&Arc<EncodedPacket>>,
        op: impl FnOnce(&mut SegmentRecorder) -> Result<Option<NewRecordingSegment>, StorageError>,
    ) -> Result<(), StorageError> {
        let span = activity.as_ref().and_then(|_| recorder.sample_span());
        let Some(mut row) = op(recorder)? else {
            return Ok(());
        };
        if let Some(activity) = activity {
            let mut span =
                span.ok_or_else(|| StorageError::InvalidConfig("missing recording span".into()))?;
            if let (Some(packet), Some(absolute)) = (packet, span.absolute.as_mut()) {
                let same_source = packet
                    .video
                    .as_ref()
                    .is_some_and(|video| span.video.as_ptr() == Arc::as_ptr(video));
                if packet.is_keyframe && same_source {
                    if let Some(end) = packet
                        .video
                        .as_ref()
                        .and_then(|video| video.start_unix_us.checked_add(packet.pts_us))
                    {
                        if absolute.start < end {
                            absolute.end = end;
                        } else {
                            span.absolute = None;
                        }
                    } else {
                        span.absolute = None;
                    }
                }
            }
            row = activity.close(span, row);
        }
        pending.push(row);
        Ok(())
    }

    fn commit(&mut self) -> Result<(), StorageError> {
        self.archive
            .db
            .commit_recordings(&self.archive.root, &self.pending)?;
        self.pending.clear();
        if let Some(activity) = &mut self.activity {
            activity.persist(&self.archive.db)?;
        }
        Ok(())
    }

    fn finish(&mut self) -> Result<(), StorageError> {
        if let Some(recorder) = &mut self.recorder {
            Self::capture(
                &mut self.activity,
                &mut self.pending,
                recorder,
                None,
                SegmentRecorder::flush,
            )?;
            self.recorder = None;
        }
        self.commit()?;
        if let Some(activity) = &mut self.activity {
            activity.reset();
        }
        Ok(())
    }
}

// Preserve the recorder and uncommitted rows across supervisor restarts. Only one
// batch can be in flight per camera. Never retry an already consumed packet.
#[derive(Clone)]
pub(crate) struct Recording(Arc<Mutex<Writer>>);

impl Recording {
    pub(crate) fn recover(
        archive: Arc<Archive>,
        camera: CameraId,
        policy: &RecordDefaults,
        config: &StorageConfig,
        activity: Option<Activity>,
    ) -> Result<Self, StorageError> {
        archive.db.recover_recordings(&archive.root, &camera)?;
        let writer = Writer {
            activity,
            archive,
            camera,
            policy: retention(policy),
            segment_us: i64::from(config.segment_seconds) * 1_000_000,
            recorder: None,
            pending: Vec::new(),
        };
        Ok(Self(Arc::new(Mutex::new(writer))))
    }

    async fn disk(
        &self,
        op: impl FnOnce(&mut Writer) -> Result<(), StorageError> + Send + 'static,
    ) -> Result<(), RuntimeError> {
        let state = self.0.clone();
        tokio::task::spawn_blocking(move || {
            let mut writer = state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            op(&mut writer).map_err(|_| {
                RuntimeError::WorkerFailed(format!("recording I/O failed for {}", writer.camera))
            })
        })
        .await
        .map_err(|_| RuntimeError::WorkerFailed("recording task failed".into()))?
    }

    pub(crate) fn admit(&self, generation: u64) {
        let mut writer = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(activity) = &mut writer.activity {
            activity.admit(generation);
        }
    }

    pub(crate) fn invalidate(&self) {
        let mut writer = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(activity) = &mut writer.activity {
            activity.invalidate();
        }
    }

    pub(crate) async fn write(&self, packets: Vec<Arc<EncodedPacket>>) -> Result<(), RuntimeError> {
        self.disk(move |writer| {
            for packet in packets {
                match writer.push(&packet) {
                    Err(StorageError::Io(_)) => {
                        writer.reap()?;
                        writer.push(&packet)?;
                    }
                    result => result?,
                }
            }
            writer.commit()
        })
        .await
    }

    pub(crate) async fn reap(&self) -> Result<(), RuntimeError> {
        self.disk(|writer| writer.reap()).await
    }

    pub(crate) async fn finish(&self) -> Result<(), RuntimeError> {
        self.disk(Writer::finish).await
    }
}

impl FlushHook for Recording {
    fn name(&self) -> &'static str {
        "recording"
    }

    fn flush(&self) -> BoxFuture<'static, Result<(), RuntimeError>> {
        let state = self.clone();
        Box::pin(async move { state.finish().await })
    }
}

#[cfg(all(test, unix))]
#[test]
#[allow(clippy::expect_used)]
// @REQ-REC-002
fn missing_volume_is_an_error_not_a_low_disk_signal() {
    let dir = tempfile::tempdir().expect("root");
    assert!(available(dir.path()).expect("volume statistics") > 1);
    assert!(available(&dir.path().join("absent")).is_err());
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used)]
    use super::*;
    use corvette_media::{MediaCodec, StreamDescriptor, VideoDimensions, VideoStream};

    fn packet(video: &Arc<VideoStream>, pts_us: i64) -> Arc<EncodedPacket> {
        Arc::new(EncodedPacket {
            camera_id: CameraId::new("door").expect("camera"),
            role: corvette_domain::StreamRole::Record,
            codec: MediaCodec::H264,
            video: Some(video.clone()),
            pts_us,
            dts_us: pts_us,
            is_keyframe: true,
            payload: vec![1].into(),
        })
    }

    // @REQ-REC-002
    #[test]
    fn rotation_uses_an_exclusive_absolute_boundary() {
        for (detect_pts, expected) in [(1_000_000, 0), (999_999, 1)] {
            let dir = tempfile::tempdir().expect("root");
            let camera = CameraId::new("door").expect("camera");
            let record = Arc::new(VideoStream {
                parameters: None,
                start_unix_us: 1_000_000,
                descriptor: StreamDescriptor {
                    codec: MediaCodec::H264,
                    dimensions: Some(VideoDimensions::new(32, 32).expect("dimensions")),
                    clock_rate: 90_000,
                    extradata: vec![1, 66, 0, 10].into(),
                },
            });
            let detect = Arc::new(VideoStream {
                parameters: None,
                start_unix_us: 2_000_000,
                descriptor: record.descriptor.clone(),
            });
            let mut reporter = Reporter::default();
            let mut activity = reporter.subscribe(2, true);
            activity.admit(1);
            reporter.report(Some(&detect), detect_pts, 1, Observation::Motion);
            let mut recorder = SegmentRecorder::new(RecorderConfig {
                camera_id: camera,
                recordings_root: dir.path().to_path_buf(),
                segment_duration_us: 1_000_000,
                codec: MediaCodec::H264,
                dimensions: VideoDimensions::new(32, 32).expect("dimensions"),
                timescale: 90_000,
                extradata: vec![1, 66, 0, 10].into(),
            })
            .expect("recorder");
            let mut pending = Vec::new();
            let mut activity = Some(activity);
            Writer::capture(
                &mut activity,
                &mut pending,
                &mut recorder,
                Some(&packet(&record, 0)),
                |recorder| recorder.push_packet(&packet(&record, 0)),
            )
            .expect("first packet");
            Writer::capture(
                &mut activity,
                &mut pending,
                &mut recorder,
                Some(&packet(&record, 2_000_000)),
                |recorder| recorder.push_packet(&packet(&record, 2_000_000)),
            )
            .expect("rotation");
            assert_eq!(pending.len(), 1);
            assert_eq!(pending[0].motion_count, expected);
        }
    }
}
