//! A bounded CPU detector pool shared across cameras. Reserve a free slot
//! before handing off any planes.
use super::{Arc, Crop, DecodeStats, Image, Inference, JoinSet, Masks, elapsed};
use corvette_inference::{I420, ModelError, OwnedDetection, legacy::MobileNet};
use corvette_tracking::Rect;
use std::{
    path::Path,
    sync::atomic::{AtomicUsize, Ordering},
    time::Instant,
};
use tokio::sync::Mutex;

type Detect = dyn FnMut(&I420<'_>, Rect, &Masks) -> Result<Vec<OwnedDetection>, ModelError> + Send;
pub(crate) type Model = Arc<Worker>;

pub(crate) struct Worker {
    pub(super) load_us: u64,
    slots: Vec<Arc<Mutex<Box<Detect>>>>,
    next: AtomicUsize,
}

pub(crate) fn load(base: &Path, count: usize) -> Result<Model, &'static str> {
    let start = Instant::now();
    let count = count.max(1);
    // Compile once. Slots share the immutable graph, never execution state.
    let first = MobileNet::load(base, &[]).map_err(|_| "cannot load pinned mobilenet.tflite")?;
    let mut slots = Vec::with_capacity(count);
    for _ in 1..count {
        let next = first
            .sharing_graph(&[])
            .map_err(|_| "cannot prepare a mobilenet worker")?;
        slots.push(slot(next));
    }
    slots.push(slot(first));
    Ok(Arc::new(Worker {
        load_us: elapsed(start),
        slots,
        next: AtomicUsize::new(0),
    }))
}

fn slot(mut model: MobileNet<'static>) -> Arc<Mutex<Box<Detect>>> {
    let detect: Box<Detect> = Box::new(move |picture, area, masks| {
        Ok(model
            .detect(picture, area, masks)?
            .map(OwnedDetection::from)
            .collect())
    });
    Arc::new(Mutex::new(detect))
}

impl Worker {
    #[cfg(test)]
    pub(crate) fn slot_count(&self) -> usize {
        self.slots.len()
    }

    pub(super) fn submit(
        &self,
        jobs: &mut JoinSet<Option<Inference>>,
        crop: Crop,
        masks: &Masks,
        stats: &mut DecodeStats,
    ) {
        if !jobs.is_empty() {
            stats.inference_busy += 1;
            return;
        }
        if self.slots.is_empty() {
            stats.inference_busy += 1;
            return;
        }
        let start = self.next.fetch_add(1, Ordering::Relaxed);
        for offset in 0..self.slots.len() {
            let index = (start + offset) % self.slots.len();
            let slot = self.slots[index].clone();
            let Ok(mut detect) = slot.try_lock_owned() else {
                continue;
            };
            let masks = masks.clone();
            jobs.spawn_blocking(move || {
                let start = Instant::now();
                let frame = crop.frame;
                let [u, v] = crop.chroma?;
                let picture =
                    I420::from_planes((frame.stride, frame.height), [&frame.y, &u, &v]).ok()?;
                let rows = detect(&picture, crop.area, &masks).ok()?;
                Some(Inference {
                    rows,
                    elapsed_us: elapsed(start),
                    pts_us: frame.pts_us,
                    image: Some(Image {
                        frame,
                        chroma: [u, v],
                    }),
                })
            });
            return;
        }
        stats.inference_busy += 1;
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used)]
    use super::*;
    use crate::analysis::Plan;
    use base64::{Engine, engine::general_purpose::STANDARD};
    use corvette_config::CorvetteConfig;
    use corvette_domain::{CameraId, HardwareTier, StreamRole};
    use corvette_media::{
        EncodedPacket, MediaCodec, PacketBus, StreamDescriptor, VideoDimensions, VideoStream,
    };
    use std::{sync::mpsc, time::Duration};
    use tokio::sync::{Semaphore, watch};

    fn source() -> Arc<VideoStream> {
        let sps = STANDARD
            .decode("Z0LACtkJbARAAAADAEAAAAMBA8SJkg==")
            .expect("sps");
        let pps = STANDARD.decode("aMuDyyA=").expect("pps");
        let mut config = vec![1, 66, 192, 10, 255, 225, 0, sps.len() as u8];
        config.extend(sps);
        config.extend([1, 0, pps.len() as u8]);
        config.extend(pps);
        Arc::new(VideoStream {
            parameters: None,
            start_unix_us: 0,
            descriptor: StreamDescriptor {
                codec: MediaCodec::H264,
                dimensions: Some(VideoDimensions::new(32, 32).expect("dimensions")),
                clock_rate: 90_000,
                extradata: config.into(),
            },
        })
    }

    // Alternate black and an 8x8 white square, each an independent IDR.
    fn send(bus: &PacketBus, video: &Arc<VideoStream>, index: u64) {
        let slice = if index.is_multiple_of(2) {
            "ZYiEBTyYoAA/vyddeA=="
        } else {
            "ZYiCP/x8AHFRQABBD/A4ABwAAQHwAIZdwcAA6AAIDxHw//yEgrrw"
        };
        let nal = STANDARD.decode(slice).expect("idr");
        let mut payload = (nal.len() as u32).to_be_bytes().to_vec();
        payload.extend(nal);
        let pts_us = index as i64 * 1_000_000;
        let report = bus.publish(Arc::new(EncodedPacket {
            camera_id: bus.camera_id().clone(),
            role: StreamRole::Detect,
            codec: MediaCodec::H264,
            video: Some(video.clone()),
            pts_us,
            dts_us: pts_us,
            is_keyframe: true,
            payload: payload.into(),
        }));
        assert_eq!((report.delivered, report.dropped_oldest), (1, 0));
    }

    fn rows(count: usize) -> Vec<OwnedDetection> {
        (0..count)
            .map(|_| OwnedDetection {
                bbox: corvette_domain::BoundingBox::new(0., 0., 0.1, 0.1).expect("box"),
                class_id: 0,
                label: "person".to_owned(),
                confidence: 1.,
            })
            .collect()
    }

    fn setup(detect: Box<Detect>) -> (Plan, PacketBus, watch::Receiver<DecodeStats>) {
        setup_slots(vec![detect])
    }

    fn setup_slots(detects: Vec<Box<Detect>>) -> (Plan, PacketBus, watch::Receiver<DecodeStats>) {
        let id = CameraId::new("door").expect("id");
        let cfg =
            CorvetteConfig::from_yaml_str("cameras: {door: {enabled: false}}").expect("config");
        let (tx, rx) = watch::channel(DecodeStats::default());
        let mut plan = Plan::new(
            &cfg.effective_camera_state(&id).expect("camera"),
            HardwareTier::EcoLegacy,
            tx,
            Arc::new(Semaphore::new(1)),
        )
        .expect("plan");
        plan.model = Some(Arc::new(Worker {
            load_us: 42,
            slots: detects
                .into_iter()
                .map(|detect| Arc::new(Mutex::new(detect)))
                .collect(),
            next: Default::default(),
        }));
        (plan, PacketBus::new(id), rx)
    }

    async fn wait(
        rx: &mut watch::Receiver<DecodeStats>,
        ready: impl Fn(&DecodeStats) -> bool,
    ) -> DecodeStats {
        *tokio::time::timeout(Duration::from_secs(3), rx.wait_for(ready))
            .await
            .expect("progress while model blocked")
            .expect("active admission")
    }

    // @REQ-DET-001 @REQ-ING-002 @REQ-ING-006
    #[tokio::test]
    async fn slow_model_never_stalls_decode_or_crosses_a_generation() {
        for reconnect in [false, true] {
            let (release, hold) = mpsc::channel();
            let (entered, mut started) = tokio::sync::mpsc::unbounded_channel();
            let (plan, bus, mut rx) = setup(Box::new(move |_, _, _| {
                entered.send(()).expect("signal");
                Ok(hold.recv_timeout(Duration::from_secs(5)).expect("released"))
            }));
            let start = || {
                tokio::spawn(
                    plan.clone()
                        .run(bus.subscribe_decode().expect("queue"), None),
                )
            };
            let mut task = start();
            let video = source();
            send(&bus, &video, 0);
            send(&bus, &video, 1);
            let first = wait(&mut rx, |s| s.frames == 2).await;
            assert_eq!((first.model_load_us, first.motion), (42, 1));
            tokio::time::timeout(Duration::from_secs(2), started.recv())
                .await
                .expect("worker")
                .expect("first crop");
            for i in 2..10 {
                send(&bus, &video, i);
                let s = wait(&mut rx, |s| s.frames == i + 1).await;
                assert_eq!(
                    (
                        s.inference_busy,
                        s.inference_runs,
                        s.dropped,
                        s.errors,
                        s.skipped
                    ),
                    (i - 1, 0, 0, 0, 0)
                );
            }
            let prior = if reconnect {
                task.abort();
                assert!(task.await.expect_err("cancelled").is_cancelled());
                task = start();
                0
            } else {
                10
            };
            let new = source();
            send(&bus, &new, 0);
            let fresh = wait(&mut rx, |s| s.frames == prior + 1).await;
            assert_eq!(fresh.samples, prior + 1);
            release.send(rows(99)).expect("old inference");
            drop(plan.model.as_ref().expect("model").slots[0].lock().await);
            release.send(rows(2)).expect("new inference");
            send(&bus, &new, 1);
            let s = wait(&mut rx, |s| s.detections >= 2).await;
            assert_eq!(
                (
                    s.inference_runs,
                    s.detections,
                    s.inference_errors,
                    s.dropped
                ),
                (1, 2, 0, 0)
            );
            task.abort();
        }
    }

    // @REQ-ING-002
    #[tokio::test]
    async fn late_detection_waits_for_a_keyframe_then_keeps_decoding() {
        let (release, hold) = mpsc::channel();
        let (mut plan, bus, mut rx) = setup(Box::new(move |_, _, _| {
            Ok(hold.recv_timeout(Duration::from_secs(5)).expect("released"))
        }));
        let filter = corvette_tracking::Filter::new(0.0..=1., 0.0..=f32::MAX, 0.5).expect("filter");
        plan.tracker = Some(
            corvette_tracking::TrackerPolicy::new(
                4,
                2,
                filter,
                Default::default(),
                Default::default(),
                None,
            )
            .expect("tracker"),
        );
        let task = tokio::spawn(plan.run(bus.subscribe_decode().expect("queue"), None));
        let video = source();
        let inter = |second: i64| {
            let nal = STANDARD.decode("QZo4CXlg").expect("p");
            let mut payload = (nal.len() as u32).to_be_bytes().to_vec();
            payload.extend(nal);
            bus.publish(Arc::new(EncodedPacket {
                camera_id: bus.camera_id().clone(),
                role: StreamRole::Detect,
                codec: MediaCodec::H264,
                video: Some(video.clone()),
                pts_us: second * 1_000_000,
                dts_us: second * 1_000_000,
                is_keyframe: false,
                payload: payload.into(),
            }));
        };
        send(&bus, &video, 0);
        send(&bus, &video, 1);
        wait(&mut rx, |s| s.motion == 1).await;
        // The five-second motion window ends while the model is still busy.
        inter(7);
        wait(&mut rx, |s| s.skipped == 1).await;
        release.send(rows(1)).expect("late result");
        wait(&mut rx, |s| s.inference_runs == 1).await;
        // The new track wants every frame, but this one's reference was skipped.
        inter(8);
        let stats = wait(&mut rx, |s| s.skipped + s.inter_frames == 2).await;
        assert_eq!((stats.skipped, stats.inter_frames), (2, 0));
        send(&bus, &video, 9);
        wait(&mut rx, |s| s.keyframe_frames == 3).await;
        inter(10);
        let stats = wait(&mut rx, |s| s.skipped + s.inter_frames == 3).await;
        assert_eq!((stats.skipped, stats.inter_frames), (2, 1));
        assert_eq!((stats.errors, stats.dropped), (0, 0));
        task.abort();
        drop(release);
    }

    fn crop(pts_us: i64, left: usize) -> Crop {
        let frame = corvette_media::decode::Luma {
            camera_id: CameraId::new("door").expect("id"),
            generation: Arc::new(()),
            start_unix_us: 0,
            pts_us,
            stride: 2,
            height: 2,
            y: vec![0; 4],
        };
        Crop {
            frame: Arc::new(frame),
            chroma: Some([vec![0], vec![0]]),
            area: Rect {
                left,
                top: 0,
                right: left + 1,
                bottom: 1,
            },
        }
    }

    // @REQ-FND-001
    #[tokio::test]
    async fn pool_preserves_crop_identity_and_bounds_admission() {
        let (release_a, hold_a) = mpsc::channel();
        let (release_b, hold_b) = mpsc::channel();
        let (entered_a, mut started_a) = tokio::sync::mpsc::unbounded_channel();
        let (entered_b, mut started_b) = tokio::sync::mpsc::unbounded_channel();
        let first: Box<Detect> = Box::new(move |_, area, _| {
            entered_a.send(()).expect("signal");
            hold_a
                .recv_timeout(Duration::from_secs(5))
                .expect("released");
            Ok(rows(if area.left == 0 { 1 } else { 2 }))
        });
        let second: Box<Detect> = Box::new(move |_, area, _| {
            entered_b.send(()).expect("signal");
            hold_b
                .recv_timeout(Duration::from_secs(5))
                .expect("released");
            Ok(rows(if area.left == 0 { 1 } else { 2 }))
        });
        let (plan, _, _) = setup_slots(vec![first, second]);
        let worker = plan.model.as_ref().expect("model").clone();
        let masks = plan.masks.clone();
        let mut session_a = plan.session();
        let mut session_b = plan.session();
        let mut session_c = plan.session();
        let mut stats = DecodeStats::default();
        worker.submit(&mut session_a.jobs, crop(0, 0), &masks, &mut stats);
        worker.submit(&mut session_a.jobs, crop(1, 1), &masks, &mut stats);
        worker.submit(&mut session_b.jobs, crop(2, 1), &masks, &mut stats);
        worker.submit(&mut session_c.jobs, crop(3, 0), &masks, &mut stats);
        assert_eq!(stats.inference_busy, 2);
        tokio::time::timeout(Duration::from_secs(2), started_a.recv())
            .await
            .expect("first worker")
            .expect("first crop");
        tokio::time::timeout(Duration::from_secs(2), started_b.recv())
            .await
            .expect("second worker")
            .expect("second crop");
        release_a.send(()).expect("release first");
        release_b.send(()).expect("release second");
        let run_a = tokio::time::timeout(Duration::from_secs(3), session_a.jobs.join_next())
            .await
            .expect("job deadline")
            .expect("job")
            .expect("join")
            .expect("inference");
        let run_b = tokio::time::timeout(Duration::from_secs(3), session_b.jobs.join_next())
            .await
            .expect("job deadline")
            .expect("job")
            .expect("join")
            .expect("inference");
        assert_eq!((run_a.pts_us, run_a.rows.len()), (0, 1));
        assert_eq!((run_b.pts_us, run_b.rows.len()), (2, 2));
        assert!(session_a.jobs.is_empty());
        assert!(session_b.jobs.is_empty());
        assert!(session_c.jobs.is_empty());
        let empty = Arc::new(Worker {
            load_us: 0,
            slots: Vec::new(),
            next: Default::default(),
        });
        let mut jobs = JoinSet::new();
        empty.submit(&mut jobs, crop(3, 0), &masks, &mut stats);
        assert_eq!(stats.inference_busy, 3);
    }

    // @REQ-FND-001 @REQ-TRK-002
    #[tokio::test]
    async fn later_detection_cannot_be_overwritten_by_older_result() {
        let (release, hold) = mpsc::channel();
        let older = corvette_domain::BoundingBox::new(0.2, 0.2, 0.6, 0.6).expect("older");
        let newer = corvette_domain::BoundingBox::new(0.25, 0.2, 0.65, 0.6).expect("newer");
        let slow: Box<Detect> = Box::new(move |_, _, _| {
            hold.recv_timeout(Duration::from_secs(10)).expect("release");
            let mut hits = rows(1);
            hits[0].bbox = older;
            Ok(hits)
        });
        let fast: Box<Detect> = Box::new(move |_, _, _| {
            let mut hits = rows(1);
            hits[0].bbox = newer;
            Ok(hits)
        });
        let (plan, _, _) = setup_slots(vec![slow, fast]);
        let worker = plan.model.as_ref().expect("model").clone();
        let mut session = plan.session();
        session.feedback.tracker = Some(
            corvette_tracking::Tracker::new(
                4,
                2,
                corvette_tracking::Filter::new(0.0..=1., 0.0..=f32::MAX, 0.5).expect("bounds"),
            )
            .expect("tracker"),
        );
        let mut stats = DecodeStats::default();
        let first = crop(1_000_000, 0);
        let mut second = crop(2_000_000, 0);
        Arc::get_mut(&mut second.frame).expect("frame").generation = first.frame.generation.clone();
        worker.submit(&mut session.jobs, first, &plan.masks, &mut stats);
        worker.submit(&mut session.jobs, second, &plan.masks, &mut stats);
        assert_eq!(stats.inference_busy, 1);
        release.send(()).expect("release");
        let run = tokio::time::timeout(Duration::from_secs(3), session.jobs.join_next())
            .await
            .expect("deadline")
            .expect("job")
            .expect("join")
            .expect("result");
        assert_eq!(run.pts_us, 1_000_000);
        session.apply_completion(&mut stats, 0, Some(run));
        assert!(session.jobs.is_empty());
        let tracks = session.feedback.tracker.as_ref().expect("tracker").active();
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0].bbox(), older);
    }

    // @REQ-FND-001
    #[tokio::test]
    async fn pool_skips_a_locked_slot_without_losing_the_crop() {
        let first: Box<Detect> = Box::new(|_, _, _| Ok(rows(1)));
        let second: Box<Detect> = Box::new(|_, _, _| Ok(rows(2)));
        let worker = Arc::new(Worker {
            load_us: 42,
            slots: vec![Arc::new(Mutex::new(first)), Arc::new(Mutex::new(second))],
            next: Default::default(),
        });
        let guard = worker.slots[0].clone().lock_owned().await;
        worker.next.store(0, std::sync::atomic::Ordering::Relaxed);
        let mut jobs = JoinSet::new();
        let mut stats = DecodeStats::default();
        worker.submit(&mut jobs, crop(4, 0), &Masks::default(), &mut stats);
        let run = tokio::time::timeout(Duration::from_secs(2), jobs.join_next())
            .await
            .expect("job deadline")
            .expect("job")
            .expect("join")
            .expect("inference");
        assert_eq!((run.pts_us, run.rows.len()), (4, 2));
        assert_eq!(stats.inference_busy, 0);
        drop(guard);
    }

    // @REQ-DET-003
    #[tokio::test]
    async fn malformed_planes_and_model_errors_are_not_successful_runs() {
        let (plan, bus, mut rx) = setup(Box::new(|_, _, _| Err(ModelError::Run)));
        let mut session = plan.session();
        let mut stats = DecodeStats::default();
        let sub = bus.subscribe_decode().expect("queue");
        let video = source();
        for i in 0..4 {
            send(&bus, &video, i);
            let packet = sub.recv().await.expect("packet");
            let crops = session
                .decode(&packet, plan.motion, &mut stats)
                .expect("picture");
            let Some(mut crop) = crops.into_iter().next() else {
                continue;
            };
            if i == 1 {
                crop.chroma = None;
            }
            if i == 2 {
                crop.chroma = Some([vec![], vec![0]]);
            }
            plan.model.as_ref().expect("model").submit(
                &mut session.jobs,
                crop,
                &plan.masks,
                &mut stats,
            );
            tokio::select! {
                _ = session.next(&sub,&plan.stats,&mut stats) => unreachable!(),
                _ = wait(&mut rx, |s| s.inference_errors==i) => {}
            }
            assert_eq!(
                (
                    stats.inference_runs,
                    stats.detections,
                    stats.inference_us,
                    stats.errors
                ),
                (0, 0, 0, 0)
            );
        }
        assert_eq!(stats.inference_errors, 3);
    }
}
