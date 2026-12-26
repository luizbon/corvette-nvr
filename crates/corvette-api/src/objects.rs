//! The one analysis writer for a camera commits before best-effort fan-out.
//! A queued notification holds a cancellation token, never an active lease.
use crate::{Lease, MqttCamera};
use corvette_domain::{CameraId, DomainEvent};
use corvette_storage::{RetentionConfig, StorageDb, StorageError, snapshot::BestSnapshot};
use futures_util::{
    StreamExt,
    stream::{self, BoxStream, SelectAll},
};
use std::sync::Arc;
use tokio::sync::broadcast::{self, error::RecvError};
use tokio_util::sync::CancellationToken;

#[derive(Clone)]
pub(crate) struct Delivery {
    pub event: Arc<DomainEvent>,
    pub revoked: CancellationToken,
}

/// One admitted analysis session's persistence writer.
/// The lease is captured at admission, never reacquired by a delayed worker.
#[derive(Clone)]
pub struct ObjectWriter {
    pub(crate) lease: Lease,
    db: Arc<StorageDb>,
    mqtt: Option<MqttCamera>,
    #[cfg(any(test, feature = "test-util"))]
    gate: Option<CommitGate>,
}

#[cfg(any(test, feature = "test-util"))]
#[derive(Clone)]
struct CommitGate {
    entered: std::sync::mpsc::Sender<()>,
    release: Arc<std::sync::Mutex<std::sync::mpsc::Receiver<()>>>,
    paused: Arc<std::sync::atomic::AtomicBool>,
}

impl ObjectWriter {
    pub fn new(lease: Lease, db: Arc<StorageDb>, mqtt: Option<MqttCamera>) -> Self {
        Self {
            lease,
            db,
            mqtt,
            #[cfg(any(test, feature = "test-util"))]
            gate: None,
        }
    }

    /// Pause only the first commit. This is compiled into corvette-nvr tests,
    /// never into the recorder binary.
    #[cfg(any(test, feature = "test-util"))]
    pub fn with_commit_gate(
        mut self,
        entered: std::sync::mpsc::Sender<()>,
        release: std::sync::mpsc::Receiver<()>,
    ) -> Self {
        self.gate = Some(CommitGate {
            entered,
            release: Arc::new(std::sync::Mutex::new(release)),
            paused: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        });
        self
    }

    /// Test-only subscription for ordered fan-out assertions.
    #[cfg(feature = "test-util")]
    pub fn subscribe_events(&self) -> BoxStream<'static, DomainEvent> {
        self.lease
            .objects
            .subscribe()
            .filter_map(
                |item| async move { item.ok().map(|delivery| delivery.event.as_ref().clone()) },
            )
            .boxed()
    }

    /// Cancelled when this admission ends. Await it instead of holding the
    /// writer in a queue, which would delay the hold.
    pub fn revoked(&self) -> CancellationToken {
        self.lease.revoked.clone()
    }

    /// Blocking. False when the admission ended first: an unpublished frame is
    /// discarded, even if the camera has since resumed. As with a timeline
    /// commit, a publication already running may finish during a hold.
    pub fn publish_snapshot(
        &self,
        root: &std::path::Path,
        best: &BestSnapshot,
        policy: &RetentionConfig,
        now_unix_s: i64,
    ) -> Result<bool, StorageError> {
        if self.lease.revoked.is_cancelled() {
            return Ok(false);
        }
        if best.camera() != &self.lease.objects.camera {
            return Err(StorageError::InvalidConfig("inadmissible snapshot".into()));
        }
        let published = self.db.publish_snapshot(root, best)?.is_some();
        self.db
            .reap_snapshots(root, best.camera(), policy, now_unix_s)?;
        Ok(published)
    }

    pub fn commit(&self, batch: &[DomainEvent]) -> Result<(), StorageError> {
        #[cfg(any(test, feature = "test-util"))]
        if let Some(gate) = &self.gate
            && gate
                .paused
                .compare_exchange(
                    false,
                    true,
                    std::sync::atomic::Ordering::AcqRel,
                    std::sync::atomic::Ordering::Acquire,
                )
                .is_ok()
        {
            let _ = gate.entered.send(());
            if let Ok(release) = gate.release.lock() {
                let _ = release.recv_timeout(std::time::Duration::from_secs(5));
            }
        }
        self.lease
            .commit_objects(&self.db, batch, self.mqtt.as_ref())
    }
}

pub(crate) type Streams = SelectAll<BoxStream<'static, Result<Delivery, RecvError>>>;

pub(crate) struct Objects {
    pub(crate) camera: CameraId,
    sender: broadcast::Sender<Delivery>,
}
impl Objects {
    pub fn new(camera: &CameraId) -> Self {
        Self {
            camera: camera.clone(),
            sender: broadcast::channel(32).0,
        }
    }
    pub fn subscribe(&self) -> BoxStream<'static, Result<Delivery, RecvError>> {
        stream::unfold(self.sender.subscribe(), |mut rx| async move {
            Some((rx.recv().await, rx))
        })
        .boxed()
    }
}

impl Lease {
    /// Call in sample order on the camera's blocking analysis worker. An
    /// admitted transaction may finish during a hold; do not replay it.
    pub fn commit_objects(
        &self,
        db: &StorageDb,
        batch: &[DomainEvent],
        mqtt: Option<&MqttCamera>,
    ) -> Result<(), StorageError> {
        if self.revoked.is_cancelled()
            || batch.iter().any(|e| {
                e.camera != self.objects.camera || !corvette_tracking::valid_class_name(&e.label)
            })
        {
            return Err(StorageError::InvalidConfig(
                "inadmissible object batch".into(),
            ));
        }
        db.append_timeline(batch)?;
        for event in batch {
            let item = Delivery {
                event: Arc::new(event.clone()),
                revoked: self.revoked.clone(),
            };
            if let Some(target) = mqtt {
                target.publish(&item);
            }
            let _ = self.objects.sender.send(item);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used)]
    use super::*;
    use crate::Privacy;
    use corvette_domain::Transition;
    use futures_util::StreamExt;
    use tokio::time::{Duration, timeout};

    // @REQ-REC-004 @REQ-ING-006
    #[test]
    fn snapshots_follow_the_original_admission_and_camera() {
        use corvette_domain::BoundingBox;
        use corvette_storage::snapshot::FrameInfo;
        let root = tempfile::tempdir().expect("root");
        let id = CameraId::new("door").expect("camera");
        let db = Arc::new(StorageDb::open_in_memory().expect("db"));
        let policy = RetentionConfig {
            continuous_days: 0,
            motion_days: 0,
            detections_days: 1,
            alerts_days: 0,
            emergency_free_min_bytes: 0,
            emergency_high_water_bytes: 0,
        };
        let best = |camera: &str, object: &str, time_us| {
            let mut best = BestSnapshot::new(
                CameraId::new(camera).expect("camera"),
                CameraId::new(object).expect("object"),
                100,
            )
            .expect("policy");
            let bbox = BoundingBox::new(0., 0., 1., 1.).expect("box");
            let info = FrameInfo {
                time_us,
                score: 0.5,
                bbox,
            };
            best.consider(info, (1, 1), [9; 3].into()).expect("frame");
            best
        };
        let gate = Privacy::load(root.path(), &id, true, false).expect("policy");
        let lease = gate.acquire().expect("ready on load");
        let writer = ObjectWriter::new(lease.clone(), db.clone(), None);
        let publish =
            |best: &BestSnapshot, now| writer.publish_snapshot(root.path(), best, &policy, now);
        let file = |object: &str| {
            root.path()
                .join(format!("door/door-{object}-clean.webp"))
                .is_file()
        };
        assert!(publish(&best("yard", "a", 0), 0).is_err());
        assert!(!root.path().join("yard").exists());
        assert!(publish(&best("door", "a", 0), 0).expect("admitted"));
        assert!(file("a"));
        // A later publication also expires this camera's older images.
        assert!(publish(&best("door", "b", 90_000_000_000), 90_000).expect("next day"));
        assert!(!file("a") && file("b"));
        assert!(!writer.revoked().is_cancelled());
        lease.revoked.cancel();
        assert!(writer.revoked().is_cancelled());
        assert!(!publish(&best("door", "c", 90_000_000_000), 90_000).expect("held"));
        assert!(!file("c"));
        let held = CameraId::new("c").expect("object");
        assert_eq!(db.snapshot(&id, &held).expect("index"), None);
    }

    // @REQ-TRK-004 @REQ-ING-006
    #[tokio::test]
    async fn delayed_revoked_writer_never_writes_or_delivers_after_resume() {
        let root = tempfile::tempdir().expect("root");
        let id = CameraId::new("door").expect("camera");
        let old_event = DomainEvent {
            camera: id.clone(),
            id: CameraId::new("old_car").expect("object"),
            label: "car".into(),
            score: 0.75,
            time_us: 1,
            transition: Transition::Visible,
        };
        let fresh_event = DomainEvent {
            id: CameraId::new("fresh_car").expect("object"),
            time_us: 2,
            ..old_event.clone()
        };
        let db = Arc::new(StorageDb::open_in_memory().expect("db"));
        let old_gate = Privacy::load(root.path(), &id, true, false).expect("old policy");
        let old_lease = old_gate.acquire().expect("ready on load");
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let old_writer = ObjectWriter::new(old_lease.clone(), db.clone(), None)
            .with_commit_gate(entered_tx, release_rx);
        let mut old_events = old_gate.objects.subscribe();
        let delayed = {
            let writer = old_writer.clone();
            let event = old_event.clone();
            tokio::task::spawn_blocking(move || writer.commit(std::slice::from_ref(&event)))
        };
        tokio::task::spawn_blocking(move || {
            entered_rx.recv_timeout(std::time::Duration::from_secs(2))
        })
        .await
        .expect("gate task")
        .expect("commit entered");
        old_lease.revoked.cancel();

        let new_gate = Privacy::load(root.path(), &id, true, false).expect("new policy");
        let new_lease = new_gate.acquire().expect("ready on load");
        let new_writer = ObjectWriter::new(new_lease, db.clone(), None);
        let mut new_events = new_gate.objects.subscribe();
        new_writer
            .commit(std::slice::from_ref(&fresh_event))
            .expect("fresh commit");
        release_tx.send(()).expect("release old commit");
        assert!(delayed.await.expect("delayed task").is_err());
        assert!(
            db.timeline(&id, &old_event.id)
                .expect("old timeline")
                .is_empty()
        );
        assert_eq!(
            db.timeline(&id, &fresh_event.id)
                .expect("fresh timeline")
                .len(),
            1
        );
        assert!(
            timeout(Duration::from_millis(20), old_events.next())
                .await
                .is_err()
        );
        let delivery = timeout(Duration::from_secs(1), new_events.next())
            .await
            .expect("fresh event")
            .expect("stream")
            .expect("delivery");
        assert_eq!(delivery.event.id, fresh_event.id);
        assert_eq!(delivery.event.transition, Transition::Visible);
    }
}
