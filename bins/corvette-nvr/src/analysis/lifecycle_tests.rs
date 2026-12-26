#![allow(clippy::expect_used)]
use super::*;
use corvette_api::{ObjectWriter, Privacy};
use corvette_config::CorvetteConfig;
use corvette_domain::{BoundingBox, DomainEvent, Transition};
use corvette_media::{MediaCodec, StreamDescriptor, VideoStream};
use corvette_storage::StorageDb;
use futures_util::StreamExt;
use std::sync::Arc;
use tokio::sync::{Semaphore, watch};

fn plan(id: &CameraId) -> Plan {
    let cfg = CorvetteConfig::from_yaml_str(
        "cameras: {door: {enabled: false, decode: true, mobilenet: true}}",
    )
    .expect("config");
    let cam = cfg.effective_camera_state(id).expect("camera");
    Plan::new(
        &cam,
        HardwareTier::EcoLegacy,
        watch::channel(DecodeStats::default()).0,
        Arc::new(Semaphore::new(1)),
    )
    .expect("plan")
}

fn tracker() -> corvette_tracking::Tracker {
    corvette_tracking::Tracker::new(
        4,
        2,
        corvette_tracking::Filter::new(0.0..=1., 0.0..=f32::MAX, 0.5).expect("filter"),
    )
    .expect("tracker")
}

fn row() -> corvette_tracking::Detection<'static> {
    corvette_tracking::Detection {
        bbox: BoundingBox::new(0.1, 0.1, 0.5, 0.5).expect("box"),
        class_id: 5,
        label: "person",
        confidence: 1.,
    }
}

fn session_with_lifecycle(plan: &Plan, _id: &CameraId, start_us: i64) -> Session {
    let stream = Arc::new(VideoStream {
        descriptor: StreamDescriptor {
            codec: MediaCodec::H264,
            dimensions: None,
            clock_rate: 90_000,
            extradata: Default::default(),
        },
        parameters: None,
        start_unix_us: start_us,
    });
    let mut session = plan.session();
    session.feedback.tracker = Some(tracker());
    session.source = Some(stream.clone());
    session.start_lifecycle(Some(&stream)).expect("lifecycle");
    session
}

fn event(id: CameraId) -> DomainEvent {
    DomainEvent {
        camera: id.clone(),
        id: CameraId::new("car_1").expect("object"),
        label: "car".into(),
        score: 0.75,
        time_us: 1,
        transition: Transition::Visible,
    }
}

// @REQ-TRK-004
#[test]
fn reconnect_closes_active_object_with_gone() {
    let id = CameraId::new("door").expect("id");
    let plan = plan(&id);
    let mut session = session_with_lifecycle(&plan, &id, 1_000);
    let visible = session.tick(1, &[row()]);
    assert_eq!(visible.len(), 1);
    assert_eq!(visible[0].transition, Transition::Visible);
    assert_eq!(visible[0].time_us, 1_001);
    let gone = session.finish_lifecycle(2);
    assert_eq!(gone.len(), 1);
    assert_eq!(gone[0].transition, Transition::Gone);
    assert_eq!(gone[0].time_us, 1_002);
    assert!(session.lifecycle.is_none());
}

// @REQ-TRK-004
#[tokio::test]
async fn session_commit_writes_through_the_session_lease() {
    let root = tempfile::tempdir().expect("root");
    let id = CameraId::new("door").expect("id");
    let plan = plan(&id);
    let gate = Privacy::load_policy(root.path(), &id, true, false, false).expect("policy");
    let lease = gate.admitted().await;
    let db = Arc::new(StorageDb::open_in_memory().expect("db"));
    let mut session = plan.session();
    session.object_writer = Some(ObjectWriter::new(lease, db.clone(), None));
    let event = event(id.clone());
    session.commit(std::slice::from_ref(&event));
    let timeline = db.timeline(&id, &event.id).expect("timeline");
    assert_eq!(timeline.len(), 1);
    assert_eq!(timeline[0].transition, Transition::Visible);
}

// @REQ-TRK-004 @REQ-ING-006
#[tokio::test]
async fn revoked_writer_cannot_commit_after_a_fresh_admission() {
    let root = tempfile::tempdir().expect("root");
    let id = CameraId::new("door").expect("id");
    let db = Arc::new(StorageDb::open_in_memory().expect("db"));
    let old_gate = Privacy::load_policy(root.path(), &id, true, false, false).expect("policy");
    let old_lease = old_gate.admitted().await;
    let old_writer = ObjectWriter::new(old_lease.clone(), db.clone(), None);
    let event = event(id.clone());
    old_lease.revoked.cancel();
    assert!(old_writer.commit(std::slice::from_ref(&event)).is_err());
    assert!(db.timeline(&id, &event.id).expect("timeline").is_empty());

    let new_gate = Privacy::load_policy(root.path(), &id, true, false, false).expect("policy");
    let new_lease = new_gate.admitted().await;
    let new_writer = ObjectWriter::new(new_lease, db.clone(), None);
    new_writer
        .commit(std::slice::from_ref(&event))
        .expect("commit");
    assert_eq!(db.timeline(&id, &event.id).expect("timeline").len(), 1);
}

// @REQ-TRK-004
#[tokio::test]
async fn blocking_worker_drop_finishes_the_old_stream_without_another_packet() {
    let root = tempfile::tempdir().expect("root");
    let id = CameraId::new("door").expect("id");
    let plan = plan(&id);
    let gate = Privacy::load_policy(root.path(), &id, true, false, false).expect("policy");
    let lease = gate.admitted().await;
    let db = Arc::new(StorageDb::open_in_memory().expect("db"));
    let mut session = session_with_lifecycle(&plan, &id, 10_000);
    session.object_writer = Some(ObjectWriter::new(lease, db.clone(), None));
    let visible = session.tick(1_000, &[row()]);
    let object_id = visible[0].id.clone();
    session.commit(&visible);
    session.last_pts_us = Some(2_000);
    tokio::task::spawn_blocking(move || drop(session))
        .await
        .expect("worker drop");

    let timeline = tokio::time::timeout(std::time::Duration::from_secs(2), async {
        loop {
            let rows = db.timeline(&id, &object_id).expect("timeline");
            if rows.len() >= 2 {
                break rows;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("worker teardown");
    assert_eq!(timeline.len(), 2);
    assert_eq!(timeline[0].transition, Transition::Visible);
    assert_eq!(timeline[1].transition, Transition::Gone);
    assert_eq!(timeline[0].time_us, 11_000);
    assert_eq!(timeline[1].time_us, 12_000);
}

// @REQ-TRK-004 @REQ-ING-006
#[tokio::test]
async fn cancelled_commit_preserves_visible_before_gone_and_reconnect_gets_a_new_id() {
    let root = tempfile::tempdir().expect("root");
    let id = CameraId::new("door").expect("id");
    let plan = plan(&id);
    let gate = Privacy::load_policy(root.path(), &id, true, false, false).expect("policy");
    let lease = gate.admitted().await;
    let db = Arc::new(StorageDb::open_in_memory().expect("db"));
    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let writer =
        ObjectWriter::new(lease, db.clone(), None).with_commit_gate(entered_tx, release_rx);
    let mut deliveries = writer.subscribe_events();
    let mut session = session_with_lifecycle(&plan, &id, 10_000);
    session.object_writer = Some(writer);
    let visible = session.tick(1_000, &[row()]);
    assert_eq!(visible.len(), 1);
    assert_eq!(visible[0].time_us, 11_000);
    let object_id = visible[0].id.clone();
    session.last_pts_us = Some(2_000);
    let (started, started_rx) = tokio::sync::oneshot::channel();
    let task = tokio::spawn(async move {
        started.send(()).expect("started");
        let committed = session.commit_async(visible).await;
        if committed {
            drop(session);
        }
    });
    started_rx.await.expect("session started");
    tokio::task::spawn_blocking(move || entered_rx.recv_timeout(std::time::Duration::from_secs(2)))
        .await
        .expect("gate task")
        .expect("commit entered");
    task.abort();
    let _ = task.await;
    release_tx.send(()).expect("release commit");

    let timeline = tokio::time::timeout(std::time::Duration::from_secs(2), async {
        loop {
            let rows = db.timeline(&id, &object_id).expect("timeline");
            if rows.len() >= 2 {
                break rows;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("drop commit");
    assert_eq!(timeline.len(), 2);
    assert_eq!(timeline[0].transition, Transition::Visible);
    assert_eq!(timeline[1].transition, Transition::Gone);
    assert_eq!(timeline[0].time_us, 11_000);
    assert_eq!(timeline[1].time_us, 12_000);
    let visible_delivery =
        tokio::time::timeout(std::time::Duration::from_secs(1), deliveries.next())
            .await
            .expect("visible delivery")
            .expect("delivery");
    let gone_delivery = tokio::time::timeout(std::time::Duration::from_secs(1), deliveries.next())
        .await
        .expect("gone delivery")
        .expect("delivery");
    assert_eq!(visible_delivery.transition, Transition::Visible);
    assert_eq!(gone_delivery.transition, Transition::Gone);
    assert_eq!(visible_delivery.time_us, 11_000);
    assert_eq!(gone_delivery.time_us, 12_000);

    let mut next = session_with_lifecycle(&plan, &id, 20_000);
    let fresh = next.tick(1_000, &[row()]);
    assert_eq!(fresh.len(), 1);
    assert_ne!(fresh[0].id, object_id);
}

// @REQ-TRK-004
#[tokio::test]
async fn idle_batches_and_sessions_without_storage_do_not_dispatch_blocking_jobs() {
    use futures_util::FutureExt;
    let id = CameraId::new("door").expect("id");
    let mut session = plan(&id).session();
    assert_eq!(
        session.commit_async(vec![event(id.clone())]).now_or_never(),
        Some(true)
    );
    let root = tempfile::tempdir().expect("root");
    let gate = Privacy::load(root.path(), &id, true, false).expect("policy");
    session.object_writer = Some(ObjectWriter::new(
        gate.admitted().await,
        Arc::new(StorageDb::open_in_memory().expect("db")),
        None,
    ));
    assert_eq!(session.commit_async(Vec::new()).now_or_never(), Some(true));
}

// @REQ-REC-004 @REQ-TRK-004
#[tokio::test]
async fn skipped_snapshots_are_counted_without_losing_the_timeline() {
    use crate::recording::{Archive, Image, Snapshots};
    let id = CameraId::new("door").expect("id");
    let cfg = CorvetteConfig::from_yaml_str(
        "cameras: {door: {enabled: false, record: {enabled: true, continuous_days: 1}}}",
    )
    .expect("config");
    let cam = cfg.effective_camera_state(&id).expect("camera");
    for (budget, skipped) in [(1, 2), (65_536, 0)] {
        let root = tempfile::tempdir().expect("root");
        let gate = Privacy::load_policy(root.path(), &id, true, false, false).expect("policy");
        let archive = Archive::open(root.path(), &cfg.storage, budget).expect("archive");
        let writer = ObjectWriter::new(gate.admitted().await, archive.db.clone(), None);
        let mut session = session_with_lifecycle(&plan(&id), &id, 1_000);
        let policy = Snapshots::configured(&archive, &cam).expect("enabled");
        session.snapshots = Some(policy.capture(writer.clone()));
        session.object_writer = Some(writer);
        let mut stats = DecodeStats::default();
        for pts_us in 1..=2 {
            let run = Inference {
                rows: vec![row().into()],
                elapsed_us: 1,
                pts_us,
                image: Some(Image {
                    frame: Arc::new(Luma {
                        camera_id: id.clone(),
                        generation: Arc::new(()),
                        start_unix_us: 1_000,
                        pts_us,
                        stride: 2,
                        height: 2,
                        y: vec![90; 4],
                    }),
                    chroma: [vec![128], vec![128]],
                }),
            };
            assert!(
                session
                    .apply_completion_async(&mut stats, 0, Some(run))
                    .await
            );
        }
        assert_eq!(stats.inference_runs, 2);
        assert_eq!(stats.snapshots_skipped, skipped);
        let object = session
            .lifecycle
            .as_ref()
            .expect("lifecycle")
            .sightings(session.feedback.tracker.as_ref().expect("tracker"))
            .map(|(object, ..)| object.clone())
            .next()
            .expect("object");
        assert_eq!(
            archive.db.timeline(&id, &object).expect("timeline").len(),
            1
        );
    }
}
