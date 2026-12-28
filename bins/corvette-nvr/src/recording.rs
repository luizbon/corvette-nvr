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
    pub(crate) root: PathBuf,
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

fn extend_absolute_end(absolute: &mut std::ops::Range<i64>, end: i64) -> bool {
    if absolute.start < end {
        absolute.end = end;
        true
    } else {
        false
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
        // Never let an image that cannot be removed fail a recording retry.
        if let Err(error) = self
            .archive
            .db
            .reap_snapshots(root, &self.camera, &self.policy, now)
        {
            tracing::warn!(camera = %self.camera, %error, "snapshot expiry failed");
        }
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
        if let Some(mut row) = op(recorder)? {
            if let Some(activity) = activity.as_mut() {
                let mut span = span
                    .ok_or_else(|| StorageError::InvalidConfig("missing recording span".into()))?;
                let rotation_end = packet.and_then(|packet| recorder.rotation_end(packet, &span));
                if let (Some(absolute), Some(end)) = (span.absolute.as_mut(), rotation_end)
                    && !extend_absolute_end(absolute, end)
                {
                    span.absolute = None;
                }
                row = activity.close(span, row);
            }
            pending.push(row);
        }
        if let (Some(activity), Some(video)) = (
            activity.as_mut(),
            packet.and_then(|packet| packet.video.as_ref()),
        ) {
            activity.follow(video);
        }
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
    use corvette_storage::recorder::SampleSpan;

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
    fn empty_rotation_boundary_is_not_extended() {
        let mut absolute = 1_000_000..1_000_000;
        assert!(!extend_absolute_end(&mut absolute, 1_000_000));
        assert_eq!(absolute, 1_000_000..1_000_000);
    }

    // @REQ-REC-002
    #[test]
    fn rotation_uses_an_exclusive_absolute_boundary() {
        for (rotation_pts, detect_pts, expected) in [
            (1_000_000, 1_000_000, 1),
            (1_000_000, 1_500_000, 0),
            (60_000_000, 30_000_000, 0),
        ] {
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
                start_unix_us: 500_000,
                descriptor: record.descriptor.clone(),
            });
            let mut reporter = Reporter::default();
            let mut activity = reporter.subscribe(2, true);
            activity.admit(1);
            reporter.observe(Some(&detect), 1);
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
                Some(&packet(&record, rotation_pts)),
                |recorder| recorder.push_packet(&packet(&record, rotation_pts)),
            )
            .expect("rotation");
            assert_eq!(pending.len(), 1);
            assert_eq!(pending[0].motion_count, expected);
        }
    }

    // @REQ-REC-002
    #[test]
    fn rotation_end_rejects_gaps_and_other_streams() {
        let dir = tempfile::tempdir().expect("root");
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
        let recorder = SegmentRecorder::new(RecorderConfig {
            camera_id: CameraId::new("door").expect("camera"),
            recordings_root: dir.path().to_path_buf(),
            segment_duration_us: 1_000_000,
            codec: MediaCodec::H264,
            dimensions: VideoDimensions::new(32, 32).expect("dimensions"),
            timescale: 90_000,
            extradata: vec![1, 66, 0, 10].into(),
        })
        .expect("recorder");
        let span = SampleSpan {
            video: Arc::downgrade(&record),
            pts: 0..=0,
            absolute: None,
        };
        assert_eq!(
            recorder.rotation_end(&packet(&record, 10_000_000), &span),
            Some(11_000_000)
        );
        assert_eq!(
            recorder.rotation_end(&packet(&record, 1_000_000), &span),
            Some(2_000_000)
        );
        assert_eq!(
            recorder.rotation_end(&packet(&record, 10_000_001), &span),
            None
        );
        let other = Arc::new((*record).clone());
        assert_eq!(
            recorder.rotation_end(&packet(&other, 1_000_000), &span),
            None
        );
        // A dependent frame continues the same footage, however late it is.
        let mut non_keyframe = packet(&record, 10_000_001);
        Arc::get_mut(&mut non_keyframe)
            .expect("unique packet")
            .is_keyframe = false;
        assert_eq!(
            recorder.rotation_end(&non_keyframe, &span),
            Some(11_000_001)
        );
        let offset_span = SampleSpan {
            video: Arc::downgrade(&record),
            pts: 1_000_000..=1_000_000,
            absolute: None,
        };
        assert_eq!(
            recorder.rotation_end(&packet(&record, 2_000_000), &offset_span),
            Some(3_000_000)
        );
    }

    // @REQ-REC-001 @REQ-REC-002
    #[test]
    fn recording_invalidate_clears_independent_pending_evidence() {
        let dir = tempfile::tempdir().expect("root");
        let config = StorageConfig::default();
        let archive = Archive::open(dir.path(), &config, 0).expect("archive");
        let camera = CameraId::new("door").expect("camera");
        let segment = |name: &str| NewRecordingSegment {
            camera_id: camera.clone(),
            relative_path: format!("door/{name}.mp4"),
            start_time_s: 1,
            end_time_s: 2,
            motion_count: 0,
            object_count: 0,
            has_alert: false,
            has_detection: false,
            protected: false,
            segment_size_bytes: 1,
        };
        let stream = |start_unix_us| {
            Arc::new(VideoStream {
                parameters: None,
                start_unix_us,
                descriptor: StreamDescriptor {
                    codec: MediaCodec::H264,
                    dimensions: Some(VideoDimensions::new(32, 32).expect("dimensions")),
                    clock_rate: 90_000,
                    extradata: vec![1, 66, 0, 10].into(),
                },
            })
        };
        let record = stream(1_000_000);
        let next_record = stream(10_000_000);
        let detect = stream(2_000_000);
        let mut reporter = Reporter::default();
        let activity = reporter.subscribe(2, true);
        let recording = Recording::recover(
            archive,
            camera.clone(),
            &RecordDefaults::default(),
            &config,
            Some(activity),
        )
        .expect("recording");
        recording.admit(1);
        reporter.observe(Some(&detect), 1);
        let _ = recording
            .0
            .lock()
            .expect("writer")
            .activity
            .as_mut()
            .expect("activity")
            .close(
                SampleSpan {
                    video: Arc::downgrade(&record),
                    pts: 0..=1_000_000,
                    absolute: None,
                },
                segment("sync"),
            );
        reporter.report(Some(&detect), 500_000, 1, Observation::Motion);
        let first = recording
            .0
            .lock()
            .expect("writer")
            .activity
            .as_mut()
            .expect("activity")
            .close(
                SampleSpan {
                    video: Arc::downgrade(&record),
                    pts: 0..=1_000_000,
                    absolute: Some(1_000_000..3_000_000),
                },
                segment("first"),
            );
        assert_eq!(first.motion_count, 1);
        reporter.report(Some(&detect), 9_000_000, 1, Observation::Motion);
        recording.invalidate();
        let row = recording
            .0
            .lock()
            .expect("writer")
            .activity
            .as_mut()
            .expect("activity")
            .close(
                SampleSpan {
                    video: Arc::downgrade(&next_record),
                    pts: 0..=1_000_000,
                    absolute: Some(10_000_000..12_000_000),
                },
                segment("second"),
            );
        assert_eq!(row.motion_count, 0);
    }

    // @REQ-REC-002 @REQ-ING-006
    #[test]
    fn first_segment_after_a_recording_gap_keeps_its_own_evidence() {
        for independent in [true, false] {
            let dir = tempfile::tempdir().expect("root");
            let stream = |start_unix_us| {
                Arc::new(VideoStream {
                    parameters: None,
                    start_unix_us,
                    descriptor: StreamDescriptor {
                        codec: MediaCodec::H264,
                        dimensions: Some(VideoDimensions::new(32, 32).expect("dimensions")),
                        clock_rate: 90_000,
                        extradata: vec![1, 66, 0, 10].into(),
                    },
                })
            };
            let (first, second) = (stream(1_000_000), stream(10_000_000));
            let detect = if independent {
                stream(1_000_000)
            } else {
                second.clone()
            };
            let mut reporter = Reporter::default();
            let mut activity = reporter.subscribe(2, independent);
            activity.admit(1);
            let mut recorder = SegmentRecorder::new(RecorderConfig {
                camera_id: CameraId::new("door").expect("camera"),
                recordings_root: dir.path().to_path_buf(),
                segment_duration_us: 1_000_000,
                codec: MediaCodec::H264,
                dimensions: VideoDimensions::new(32, 32).expect("dimensions"),
                timescale: 90_000,
                extradata: vec![1, 66, 0, 10].into(),
            })
            .expect("recorder");
            let (mut activity, mut pending) = (Some(activity), Vec::new());
            let mut push = |next: Arc<EncodedPacket>| {
                Writer::capture(
                    &mut activity,
                    &mut pending,
                    &mut recorder,
                    Some(&next),
                    |recorder| recorder.push_packet(&next),
                )
                .expect("push");
                pending.len()
            };
            assert_eq!(push(packet(&first, 0)), 0);
            // The new stream closes the old segment and opens its own.
            assert_eq!(push(packet(&second, 0)), 1);
            reporter.observe(Some(&detect), 1);
            let pts = if independent { 9_500_000 } else { 0 };
            reporter.report(Some(&detect), pts, 1, Observation::Motion);
            assert_eq!(push(packet(&second, 1_000_000)), 2);
            assert_eq!(pending[1].motion_count, 1, "independent={independent}");
        }
    }
}
