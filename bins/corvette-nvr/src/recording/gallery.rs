//! Best clean frame per live object. Selection runs on analysis workers;
//! encoding takes one turn at a time and never blocks analysis or recording.
use super::{Archive, LOW_DISK_BYTES, available, retention, unix_now};
use corvette_api::ObjectWriter;
use corvette_config::EffectiveCameraConfig;
use corvette_domain::{BoundingBox, CameraId, DomainEvent, Transition};
use corvette_media::decode::Luma;
use corvette_runtime::{FlushHook, RuntimeError, supervisor::BoxFuture};
use corvette_storage::{
    RetentionConfig, StorageError,
    snapshot::{BestSnapshot, FrameInfo, MAX_PIXELS},
};
use std::{collections::BTreeMap, sync::Arc};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio_util::task::{TaskTracker, task_tracker::TaskTrackerToken};

/// Charge at least this much per frame, so tiny pictures cannot queue without bound.
const MIN_CHARGE: usize = 65_536;

/// Limits shared by every camera of one archive.
#[derive(Clone)]
pub(crate) struct Gallery {
    bytes: Arc<Semaphore>,
    turn: Arc<Semaphore>,
    jobs: TaskTracker,
}

impl Gallery {
    pub(super) fn new(bytes: usize) -> Self {
        Self {
            bytes: Arc::new(Semaphore::new(bytes)),
            turn: Arc::new(Semaphore::new(1)),
            jobs: TaskTracker::new(),
        }
    }

    /// Reserve before converting. None when over budget or above 1080p.
    fn develop(&self, image: &Image) -> Option<Developed> {
        let (width, height) = (image.frame.stride, image.frame.height);
        let pixels = width.checked_mul(height).filter(|n| *n <= MAX_PIXELS)?;
        let charge = u32::try_from((pixels * 3).max(MIN_CHARGE)).ok()?;
        let permit = self.bytes.clone().try_acquire_many_owned(charge).ok()?;
        Some(Developed {
            size: (width as u32, height as u32),
            rgb: image.rgb()?,
            permit: Arc::new(permit),
        })
    }
}

impl FlushHook for Gallery {
    fn name(&self) -> &'static str {
        "snapshots"
    }

    /// Sessions can still be closing on blocking workers. Their tokens keep
    /// the tracker open until the last frame has been handed over.
    fn flush(&self) -> BoxFuture<'static, Result<(), RuntimeError>> {
        let jobs = self.jobs.clone();
        Box::pin(async move {
            jobs.close();
            jobs.wait().await;
            Ok(())
        })
    }
}

/// The exact picture a detector completion came from.
pub(crate) struct Image {
    pub(crate) frame: Arc<Luma>,
    pub(crate) chroma: [Vec<u8>; 2],
}

impl Image {
    fn rgb(&self) -> Option<Arc<[u8]>> {
        #[cfg(unix)]
        {
            let [u, v] = &self.chroma;
            let size = (self.frame.stride, self.frame.height);
            let planes = [self.frame.y.as_slice(), u, v];
            let picture = corvette_inference::I420::from_planes(size, planes).ok()?;
            Some(picture.rgb8())
        }
        #[cfg(not(unix))]
        {
            // Live detection, the only source of images, requires Unix.
            None
        }
    }
}

struct Developed {
    size: (u32, u32),
    rgb: Arc<[u8]>,
    permit: Arc<OwnedSemaphorePermit>,
}

/// One camera's snapshot policy. Holds the archive lock until the last write.
#[derive(Clone)]
pub(crate) struct Snapshots {
    archive: Arc<Archive>,
    camera: CameraId,
    quality: u8,
    retention: RetentionConfig,
}

impl Snapshots {
    /// Only cameras that record: their periodic reaper also expires images.
    pub(crate) fn configured(archive: &Arc<Archive>, cam: &EffectiveCameraConfig) -> Option<Self> {
        (cam.snapshots.enabled && cam.record.continuous()).then(|| Self {
            archive: archive.clone(),
            camera: cam.id.clone(),
            quality: cam.snapshots.quality,
            retention: retention(&cam.record),
        })
    }

    /// One capture per stream generation, bound to its original admission.
    pub(crate) fn capture(&self, writer: ObjectWriter) -> Capture {
        Capture {
            policy: self.clone(),
            writer,
            objects: BTreeMap::new(),
            _open: self.archive.gallery.jobs.token(),
        }
    }

    fn store(&self, writer: &ObjectWriter, best: &BestSnapshot) -> Result<(), StorageError> {
        let root = &self.archive.root;
        if low_disk(available(root)?) {
            return Err(StorageError::InvalidConfig("low disk space".into()));
        }
        writer.publish_snapshot(root, best, &self.retention, unix_now())?;
        Ok(())
    }
}

/// Recordings have priority over new images when space is short.
fn low_disk(free: u64) -> bool {
    free < LOW_DISK_BYTES
}

struct Held {
    best: BestSnapshot,
    _bytes: Arc<OwnedSemaphorePermit>,
}

/// An object seen more clearly than in its retained frame.
pub(crate) struct Improvement {
    object: CameraId,
    score: f32,
    bbox: BoundingBox,
}

pub(crate) struct Capture {
    policy: Snapshots,
    writer: ObjectWriter,
    objects: BTreeMap<CameraId, Held>,
    _open: TaskTrackerToken,
}

impl Capture {
    /// Cheap filter, so an unchanged scene never converts a picture.
    pub(crate) fn improvements<'a>(
        &self,
        seen: impl Iterator<Item = (&'a CameraId, f32, BoundingBox)>,
    ) -> Vec<Improvement> {
        seen.filter(|(id, score, _)| {
            let held = self.objects.get(id).and_then(|held| held.best.info());
            held.is_none_or(|info| *score > info.score)
        })
        .map(|(id, score, bbox)| Improvement {
            object: id.clone(),
            score,
            bbox,
        })
        .collect()
    }

    /// Blocking conversion. False when the frame was skipped; any earlier
    /// frame of these objects is still retained.
    pub(crate) fn keep(&mut self, better: Vec<Improvement>, time_us: i64, image: &Image) -> bool {
        let Some(frame) = self.policy.archive.gallery.develop(image) else {
            return false;
        };
        better
            .into_iter()
            .all(|item| self.replace(item, time_us, &frame).is_ok())
    }

    fn replace(
        &mut self,
        item: Improvement,
        time_us: i64,
        frame: &Developed,
    ) -> Result<(), StorageError> {
        let camera = self.policy.camera.clone();
        let mut best = BestSnapshot::new(camera, item.object.clone(), self.policy.quality)?;
        let info = FrameInfo {
            time_us,
            score: item.score,
            bbox: item.bbox,
        };
        best.consider(info, frame.size, frame.rgb.clone())?;
        self.objects.insert(
            item.object,
            Held {
                best,
                _bytes: frame.permit.clone(),
            },
        );
        Ok(())
    }

    /// Hand over the frames of departed objects.
    pub(crate) fn finish(&mut self, events: &[DomainEvent]) {
        for event in events {
            if event.transition == Transition::Gone
                && let Some(held) = self.objects.remove(&event.id)
            {
                self.submit(held);
            }
        }
    }

    fn submit(&self, held: Held) {
        // Teardown can run without a runtime. Losing the image is better than
        // a panic while dropping a session.
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let (policy, writer) = (self.policy.clone(), self.writer.clone());
        let gallery = &self.policy.archive.gallery;
        let turn = gallery.turn.clone();
        let job = async move {
            // Do not hold a lease in the queue: a hold waits for all of them.
            let turn = tokio::select! {
                biased;
                () = writer.revoked().cancelled_owned() => return,
                turn = turn.acquire_owned() => turn,
            };
            let stored = tokio::task::spawn_blocking(move || {
                let _turn = turn;
                if let Err(error) = policy.store(&writer, &held.best) {
                    tracing::warn!(camera = %held.best.camera(), %error, "snapshot not stored");
                }
            });
            if stored.await.is_err() {
                tracing::error!("snapshot task failed");
            }
        };
        gallery.jobs.spawn_on(job, &runtime);
    }
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    #![allow(clippy::expect_used)]
    use super::*;
    use corvette_api::{Lease, Privacy};
    use corvette_config::{CorvetteConfig, StorageConfig};
    use std::{path::Path, time::Duration};

    fn id(value: &str) -> CameraId {
        CameraId::new(value).expect("id")
    }

    fn policy(archive: &Arc<Archive>, yaml: &str) -> Option<Snapshots> {
        let config = CorvetteConfig::from_yaml_str(&format!(
            "cameras: {{door: {{enabled: false, {yaml}}}}}"
        ))
        .expect("config");
        let cam = config.effective_camera_state(&id("door")).expect("camera");
        Snapshots::configured(archive, &cam)
    }

    const RECORDED: &str = "record: {enabled: true, continuous_days: 1}";

    fn archive(root: &Path, bytes: usize) -> Arc<Archive> {
        Archive::open(root, &StorageConfig::default(), bytes).expect("archive")
    }

    async fn capture(root: &Path, archive: &Arc<Archive>) -> (Capture, Lease) {
        let gate = Privacy::load(root, &id("door"), true, false).expect("policy");
        let lease = gate.admitted().await;
        let writer = ObjectWriter::new(lease.clone(), archive.db.clone(), None);
        let policy = policy(archive, RECORDED).expect("enabled");
        (policy.capture(writer), lease)
    }

    fn image(stride: usize, height: usize) -> Image {
        let chroma = stride.div_ceil(2) * height.div_ceil(2);
        Image {
            frame: Arc::new(Luma {
                camera_id: id("door"),
                generation: Arc::new(()),
                start_unix_us: 0,
                pts_us: 0,
                stride,
                height,
                y: vec![90; stride * height],
            }),
            chroma: [vec![128; chroma], vec![128; chroma]],
        }
    }

    fn see(capture: &Capture, seen: &[(&str, f32)]) -> Vec<Improvement> {
        let bbox = BoundingBox::new(0.1, 0.1, 0.5, 0.5).expect("box");
        let ids: Vec<_> = seen
            .iter()
            .map(|(name, score)| (id(name), *score))
            .collect();
        capture.improvements(ids.iter().map(|(id, score)| (id, *score, bbox)))
    }

    fn event(object: &str, transition: Transition) -> DomainEvent {
        DomainEvent {
            camera: id("door"),
            id: id(object),
            label: "car".into(),
            score: 0.5,
            time_us: 1,
            transition,
        }
    }

    fn now_us() -> i64 {
        unix_now() * 1_000_000
    }

    async fn drain(gallery: &Gallery) {
        tokio::time::timeout(Duration::from_secs(5), gallery.flush())
            .await
            .expect("drained")
            .expect("flush");
    }

    // @REQ-REC-004
    #[tokio::test]
    async fn capture_requires_snapshots_and_continuous_recording() {
        let root = tempfile::tempdir().expect("root");
        let store = archive(root.path(), MIN_CHARGE);
        assert!(policy(&store, RECORDED).is_some());
        assert!(policy(&store, "record: {enabled: false, continuous_days: 1}").is_none());
        assert!(policy(&store, "record: {enabled: true, continuous_days: 0}").is_none());
        assert!(
            policy(
                &store,
                &format!("{RECORDED}, snapshots: {{enabled: false}}")
            )
            .is_none()
        );
        assert!(low_disk(LOW_DISK_BYTES - 1) && !low_disk(LOW_DISK_BYTES));
        assert_eq!(store.gallery.name(), "snapshots");
    }

    // @REQ-REC-004
    #[tokio::test]
    async fn only_a_strictly_better_frame_is_kept_and_stored_on_departure() {
        let root = tempfile::tempdir().expect("root");
        let store = archive(root.path(), 4 * MIN_CHARGE);
        let (mut shots, _lease) = capture(root.path(), &store).await;
        let first = now_us();
        let better = see(&shots, &[("a", 0.5), ("b", 0.6)]);
        assert_eq!(better.len(), 2);
        assert!(shots.keep(better, first, &image(4, 2)));
        // One picture shared by both objects is charged once.
        assert_eq!(store.gallery.bytes.available_permits(), 3 * MIN_CHARGE);
        let better = see(&shots, &[("a", 0.5), ("b", 0.7)]);
        assert_eq!(better.len(), 1, "a tie keeps the first frame");
        assert!(shots.keep(better, first + 1, &image(4, 2)));
        assert_eq!(store.gallery.bytes.available_permits(), 2 * MIN_CHARGE);

        shots.finish(&[
            event("a", Transition::Stationary),
            event("b", Transition::Gone),
            event("never_seen", Transition::Gone),
        ]);
        assert!(shots.objects.contains_key(&id("a")));
        shots.finish(&[event("a", Transition::Gone)]);
        assert!(shots.objects.is_empty());
        // An open session keeps the flush waiting for its last frames.
        let early = tokio::time::timeout(Duration::from_millis(50), store.gallery.flush()).await;
        assert!(early.is_err());
        drop(shots);
        drain(&store.gallery).await;
        for (object, time, score) in [("a", first, 0.5), ("b", first + 1, 0.7)] {
            let info = store
                .db
                .snapshot(&id("door"), &id(object))
                .expect("index")
                .expect("row");
            assert_eq!((info.time_us, info.score), (time, score));
            let file = format!("recordings/door/door-{object}-clean.webp");
            assert!(root.path().join(file).is_file());
        }
        assert_eq!(store.gallery.bytes.available_permits(), 4 * MIN_CHARGE);
    }

    // @REQ-REC-004 @REQ-FND-001
    #[tokio::test]
    async fn an_exhausted_budget_skips_the_frame_but_keeps_the_previous_one() {
        let root = tempfile::tempdir().expect("root");
        let store = archive(root.path(), MIN_CHARGE);
        let (mut shots, _lease) = capture(root.path(), &store).await;
        // 160 x 144 RGB needs 69,120 bytes, more than the whole budget.
        assert!(!shots.keep(see(&shots, &[("a", 0.5)]), 1, &image(160, 144)));
        assert!(shots.objects.is_empty());
        assert!(shots.keep(see(&shots, &[("a", 0.5)]), 2, &image(4, 2)));
        assert!(!shots.keep(see(&shots, &[("a", 0.9)]), 3, &image(4, 2)));
        let kept = shots.objects[&id("a")].best.info().expect("kept");
        assert_eq!((kept.time_us, kept.score), (2, 0.5));

        let large = Gallery::new(MAX_PIXELS * 3 * 2);
        assert!(large.develop(&image(1920, 1080)).is_some());
        assert!(large.develop(&image(1920, 1082)).is_none());
        let mut broken = image(4, 2);
        broken.chroma[1].clear();
        assert!(large.develop(&broken).is_none());
        assert_eq!(large.bytes.available_permits(), MAX_PIXELS * 3 * 2);
    }

    // @REQ-REC-004 @REQ-REC-001
    #[tokio::test]
    async fn an_image_that_cannot_be_removed_does_not_fail_recording_cleanup() {
        let root = tempfile::tempdir().expect("root");
        let store = archive(root.path(), MIN_CHARGE);
        let (mut shots, _lease) = capture(root.path(), &store).await;
        assert!(shots.keep(see(&shots, &[("a", 0.5)]), 0, &image(4, 2)));
        let held = shots.objects.remove(&id("a")).expect("held");
        store
            .db
            .publish_snapshot(&store.root, &held.best)
            .expect("expired image");
        let file = root.path().join("recordings/door/door-a-clean.webp");
        std::fs::remove_file(&file).expect("remove");
        std::fs::create_dir(&file).expect("obstacle");
        let config = CorvetteConfig::from_yaml_str("cameras: {}").expect("config");
        let recording = super::super::Recording::recover(
            store.clone(),
            id("door"),
            &config.defaults.record,
            &config.storage,
            None,
        )
        .expect("recorder");
        recording.reap().await.expect("recording cleanup");
        assert!(
            store
                .db
                .snapshot(&id("door"), &id("a"))
                .expect("index")
                .is_some()
        );
        std::fs::remove_dir(&file).expect("clear");
        recording.reap().await.expect("cleanup");
        assert_eq!(
            store.db.snapshot(&id("door"), &id("a")).expect("index"),
            None
        );
    }

    // @REQ-REC-004
    #[test]
    fn teardown_without_a_runtime_drops_the_frame() {
        let root = tempfile::tempdir().expect("root");
        let store = archive(root.path(), MIN_CHARGE);
        let runtime = tokio::runtime::Runtime::new().expect("runtime");
        let (mut shots, _lease) = runtime.block_on(capture(root.path(), &store));
        assert!(shots.keep(see(&shots, &[("a", 0.5)]), now_us(), &image(4, 2)));
        shots.finish(&[event("a", Transition::Gone)]);
        assert_eq!(store.gallery.bytes.available_permits(), MIN_CHARGE);
        assert!(!root.path().join("recordings/door").exists());
    }

    // @REQ-REC-004 @REQ-ING-006
    #[tokio::test]
    async fn a_hold_discards_queued_frames_without_waiting_for_the_encoder() {
        let root = tempfile::tempdir().expect("root");
        let store = archive(root.path(), MIN_CHARGE);
        let (mut shots, lease) = capture(root.path(), &store).await;
        assert!(shots.keep(see(&shots, &[("a", 0.5)]), now_us(), &image(4, 2)));
        let busy = store.gallery.turn.clone().acquire_owned().await;
        shots.finish(&[event("a", Transition::Gone)]);
        drop(shots);
        lease.revoked.cancel();
        // The encoder is still busy, yet the queue lets go of the admission.
        drain(&store.gallery).await;
        assert_eq!(store.gallery.bytes.available_permits(), MIN_CHARGE);
        drop(busy);
        assert_eq!(
            store.db.snapshot(&id("door"), &id("a")).expect("index"),
            None
        );
        assert!(!root.path().join("recordings/door").exists());
    }
}
