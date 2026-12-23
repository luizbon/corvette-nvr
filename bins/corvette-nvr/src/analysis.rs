//! Per-camera, per-admission analysis. No CPU work runs on the RTSP pump.
#[cfg(unix)]
pub(crate) mod live;
use crate::recording::{Observation, Reporter};
use corvette_api::DecodeStats;
use corvette_config::EffectiveCameraConfig;
use corvette_domain::{DecodeBackend, HardwareTier};
use corvette_inference::Feedback;
use corvette_media::{
    EncodedPacket, PacketSubscription, VideoStream,
    decode::{Luma, VideoDecoder},
};
use corvette_tracking::{Detector, Masks, Motion, Schedule};
use std::{sync::Arc, time::Instant};
use tokio::sync::{Semaphore, watch};
use tokio::task::JoinSet;

#[derive(Clone)]
pub(crate) struct Plan {
    stats: watch::Sender<DecodeStats>,
    slots: Arc<Semaphore>,
    motion: Motion,
    masks: Masks,
    #[cfg(unix)]
    pub(crate) model: Option<live::Model>,
    pub(crate) reporter: Reporter,
    pub(crate) controls: Option<corvette_api::MqttCamera>,
    eco: bool,
    fps: u8,
    hwaccel: DecodeBackend,
}
impl Plan {
    pub(crate) fn new(
        cam: &EffectiveCameraConfig,
        tier: HardwareTier,
        stats: watch::Sender<DecodeStats>,
        slots: Arc<Semaphore>,
    ) -> Self {
        Self {
            stats,
            slots,
            motion: cam.motion,
            masks: cam.masks.clone(),
            #[cfg(unix)]
            model: None,
            reporter: Default::default(),
            controls: None,
            eco: tier == HardwareTier::EcoLegacy || cam.eco_keyframe_idle,
            fps: cam.detect_fps,
            hwaccel: cam.hwaccel,
        }
    }

    fn session(&self) -> Session {
        Session {
            decoder: VideoDecoder::new(self.hwaccel),
            feedback: Feedback {
                schedule: Schedule::new(self.eco, self.fps),
                tracker: None,
            },
            previous: None,
            source: None,
            jobs: JoinSet::new(),
            detector: Detector::default().with_masks(self.masks.clone()),
            reporter: self.reporter.clone(),
            controls: self.controls.clone(),
        }
    }

    pub(crate) async fn run(self, sub: PacketSubscription) {
        let mut state = self.session();
        let mut stats = DecodeStats {
            requested: Some(self.hwaccel),
            pending: true,
            ..DecodeStats::default()
        };
        #[cfg(unix)]
        if let Some(model) = &self.model {
            stats.model_load_us = model.load_us;
        }
        loop {
            self.stats.send_replace(stats);
            let Some((packet, dropped)) = state.next(&sub, &self.stats, &mut stats).await else {
                return;
            };
            if dropped != stats.dropped || state.changed(&packet) {
                let mut next = self.session();
                next.decoder = state.decoder.after_loss(packet.video.as_ref());
                state = next;
                stats.dropped = dropped;
                stats.pending = true;
            }
            state.source.clone_from(&packet.video);
            if !state.feedback.decode(packet.pts_us, packet.is_keyframe) {
                stats.skipped += 1;
                continue;
            }
            let queued = Instant::now();
            let Ok(permit) = self.slots.clone().acquire_owned().await else {
                return;
            };
            let policy = self.motion;
            let result = tokio::task::spawn_blocking(move || {
                let _permit = permit;
                stats.decode_wait_us = elapsed(queued);
                match state.decode(&packet, policy, &mut stats) {
                    Ok(crops) => Ok((state, stats, crops)),
                    Err(_) => Err(stats.evidence),
                }
            })
            .await;
            match result {
                Ok(Ok((next, counters, crops))) => {
                    state = next;
                    stats = counters;
                    #[cfg(unix)]
                    if let Some(model) = &self.model {
                        for crop in crops {
                            model.submit(&mut state.jobs, crop, &self.masks, &mut stats);
                        }
                    }
                    #[cfg(not(unix))]
                    let _ = crops;
                }
                failed => {
                    // Keep hardware events even if the fallback picture was invalid.
                    if let Ok(Err(evidence)) = failed {
                        stats.evidence = evidence;
                    }
                    state = self.session();
                    stats.errors += 1;
                    stats.pending = true;
                }
            }
        }
    }
}

fn elapsed(start: Instant) -> u64 {
    (start.elapsed().as_micros() as u64).max(1)
}

struct Inference {
    boxes: usize,
    elapsed_us: u64,
    pts_us: i64,
}

// Loss can occur while the decoder is running. Do not publish an old
// completion just because it won the select before the next dequeue.
fn complete(stats: &mut DecodeStats, dropped: u64, result: Option<Inference>) -> Option<Inference> {
    if dropped != stats.dropped {
        return None;
    }
    if let Some(run) = &result {
        stats.inference_runs += 1;
        stats.detections += run.boxes as u64;
        stats.inference_us = run.elapsed_us;
    } else {
        stats.inference_errors += 1;
    }
    result
}

struct Crop {
    frame: Arc<Luma>,
    chroma: Option<[Vec<u8>; 2]>,
    area: corvette_tracking::Rect,
}

struct Session {
    decoder: VideoDecoder,
    feedback: Feedback,
    previous: Option<Arc<Luma>>,
    source: Option<Arc<VideoStream>>,
    jobs: JoinSet<Option<Inference>>,
    reporter: Reporter,
    detector: Detector,
    controls: Option<corvette_api::MqttCamera>,
}
impl Session {
    fn changed(&self, packet: &EncodedPacket) -> bool {
        matches!((&self.source, &packet.video), (Some(a), Some(b)) if !Arc::ptr_eq(a, b))
    }

    // Only the current decoder session can apply a completion. A gap, hold or
    // reconnect drops its JoinSet, even when the CPU call cannot be interrupted.
    async fn next(
        &mut self,
        sub: &PacketSubscription,
        tx: &watch::Sender<DecodeStats>,
        stats: &mut DecodeStats,
    ) -> Option<(Arc<EncodedPacket>, u64)> {
        loop {
            tokio::select! {
                biased;
                Some(result) = self.jobs.join_next(), if !self.jobs.is_empty() => {
                    if let Some(run) = complete(stats, sub.dropped_count(), result.ok().flatten()) {
                        self.reporter.report(self.source.as_ref(), run.pts_us, Observation::Boxes(run.boxes));
                    }
                    tx.send_replace(*stats);
                }
                packet = sub.recv_with_loss() => return packet,
            }
        }
    }

    fn decode(
        &mut self,
        packet: &EncodedPacket,
        policy: Motion,
        stats: &mut DecodeStats,
    ) -> Result<Vec<Crop>, corvette_media::MediaError> {
        let before = stats.frames;
        let (pictures, decode_us) = self.decoder.push_observed(
            packet,
            |pts, key| {
                stats.frames += 1;
                if key {
                    stats.keyframe_frames += 1;
                } else {
                    stats.inter_frames += 1;
                }
                self.feedback.schedule.sample(pts)
            },
            &mut stats.evidence,
        )?;
        if packet.is_keyframe {
            stats.pending = false;
        }
        if stats.frames == before {
            return Ok(Vec::new());
        }
        stats.decode_us = decode_us;
        if !packet.is_keyframe {
            stats.inter_decode_us = decode_us;
        }
        let mut crops = Vec::new();
        for picture in pictures {
            if let Some(area) = self.observe(picture.luma, policy, stats)
                && let Some(frame) = &self.previous
            {
                crops.push(Crop {
                    frame: frame.clone(),
                    chroma: picture.chroma,
                    area,
                });
            }
        }
        Ok(crops)
    }

    fn observe(
        &mut self,
        frame: Luma,
        policy: Motion,
        stats: &mut DecodeStats,
    ) -> Option<corvette_tracking::Rect> {
        stats.samples += 1;
        if let Some(controls) = &mut self.controls {
            controls.apply(&mut self.detector);
        }
        let area = if let Some(prev) = &self.previous
            && Arc::ptr_eq(&prev.generation, &frame.generation)
        {
            let start = Instant::now();
            let area = self
                .detector
                .compare(&prev.y, &frame.y, frame.stride, frame.height, policy)
                .map(|boxes| {
                    if !boxes.is_empty() {
                        self.feedback.schedule.motion(frame.pts_us);
                        stats.motion += 1;
                        self.reporter.report(
                            self.source.as_ref(),
                            frame.pts_us,
                            Observation::Motion,
                        );
                    }
                    let regions =
                        self.feedback
                            .regions((frame.stride, frame.height), (1, 1), boxes);
                    stats.regions += regions.len() as u64;
                    // One CPU pass per motion sample, covering every planned region.
                    regions.into_iter().reduce(corvette_tracking::Rect::union)
                })
                .unwrap_or(None);
            stats.motion_us = elapsed(start);
            area
        } else {
            None
        };
        self.previous = Some(Arc::new(frame));
        area
    }
}

/// Offline diagnostic. Only the reviewed fixture can be opened by this command.
#[cfg(unix)]
pub(crate) fn model_check(
    root: &std::path::Path,
) -> Result<String, corvette_inference::legacy::ModelError> {
    use corvette_inference::legacy::{Legacy, MARKER, ModelError};
    let mut detector = Legacy::load(root, MARKER)?;
    let mut image = [0_i8; 192];
    // Red 2x2 marker at (1,4) in a black 8x8 NHWC image.
    for pixel in [33, 34, 41, 42] {
        image[pixel * 3] = 64;
    }
    let [hit] = detector.infer(&image)? else {
        return Err(ModelError::Run);
    };
    let bbox = serde_json::to_string(&hit.bbox).map_err(|_| ModelError::Output)?;
    let report = format!(
        "tract INT8 {}: {bbox} confidence={}",
        hit.label, hit.confidence
    );
    if !detector.infer(&[0; 192])?.is_empty() {
        return Err(ModelError::Run);
    }
    Ok(format!("{report} blank=0"))
}

/// One synthetic keyframe pair; suitable for a smoke check, not timing or benchmarking.
pub(crate) fn diagnostic(out: &mut impl std::io::Write) {
    let reference = vec![16; 640 * 360];
    let mut changed = reference.clone();
    for row in changed.as_chunks_mut::<640>().0.iter_mut().skip(8).take(8) {
        row[12..20].fill(235);
    }
    for (name, mut detector) in [
        ("baseline", Detector::scalar()),
        ("native", Detector::default()),
    ] {
        let mut schedule = Schedule::new(true, 5);
        let idle = schedule.decode(0, false, false);
        let boxes = detector
            .compare(&reference, &changed, 640, 360, Motion::default())
            .unwrap_or_default();
        if !boxes.is_empty() {
            schedule.motion(1_000_000);
        }
        let burst = schedule.decode(1_100_000, false, false);
        let cooled = schedule.decode(6_000_000, false, false);
        let _ = writeln!(
            out,
            "{name}: {boxes:?} inter_decode={idle}/{burst}/{cooled}"
        );
        let _ = writeln!(out, "lanes={}", detector.lanes());
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used)]
    use super::{
        Arc, DecodeBackend, DecodeStats, Detector, Feedback, HardwareTier, JoinSet, Luma, Motion,
        Plan, Schedule, Semaphore, Session, VideoDecoder, watch,
    };
    use corvette_config::CorvetteConfig;
    use corvette_domain::CameraId;

    // @REQ-DET-003 @REQ-ING-006
    #[test]
    fn completions_are_cumulative_until_a_gap_invalidates_the_worker() {
        let mut stats = DecodeStats::default();
        let run = |boxes, elapsed_us| {
            Some(super::Inference {
                boxes,
                elapsed_us,
                pts_us: 42,
            })
        };
        for result in [run(2, 123), None, run(3, 456)] {
            super::complete(&mut stats, 0, result);
        }
        assert!(super::complete(&mut stats, 1, run(99, 789)).is_none());
        super::complete(&mut stats, 1, None);
        assert_eq!(
            (
                stats.inference_runs,
                stats.detections,
                stats.inference_us,
                stats.inference_errors
            ),
            (2, 5, 456, 1)
        );
    }

    // @REQ-ING-002
    #[test]
    fn legacy_forces_idle_and_other_tiers_follow_camera() {
        let id = CameraId::new("door").expect("id");
        let cfg = CorvetteConfig::from_yaml_str("cameras: {door: {enabled: false, detect_fps: 2}}")
            .expect("config");
        let mut cam = cfg.effective_camera_state(&id).expect("policy");
        for (tier, configured, eco) in [
            (HardwareTier::EcoLegacy, false, true),
            (HardwareTier::Balanced, true, true),
            (HardwareTier::HighThroughput, false, false),
        ] {
            cam.eco_keyframe_idle = configured;
            let plan = Plan::new(
                &cam,
                tier,
                watch::channel(DecodeStats::default()).0,
                Arc::new(Semaphore::new(1)),
            );
            let mut session = plan.session();
            assert_eq!(session.feedback.decode(0, false), !eco);
            assert!(session.feedback.schedule.sample(0));
            assert!(!session.feedback.schedule.sample(499_999));
            assert!(session.feedback.schedule.sample(500_000));
        }
    }

    // @REQ-ING-002 @REQ-MOT-001
    #[test]
    fn first_frame_after_gap_is_a_fresh_reference() {
        let mut session = Session {
            decoder: VideoDecoder::new(DecodeBackend::Cpu),
            feedback: Feedback {
                schedule: Schedule::new(true, 5),
                tracker: None,
            },
            previous: None,
            source: None,
            jobs: JoinSet::new(),
            detector: Detector::default(),
            reporter: Default::default(),
            controls: None,
        };
        let mut stats = DecodeStats::default();
        let source = Arc::new(());
        let mut observe = |generation, pts_us, level| {
            let mut y = vec![0; 32];
            y[..10].fill(level);
            let frame = Luma {
                camera_id: CameraId::new("door").expect("id"),
                generation,
                start_unix_us: 0,
                pts_us,
                stride: 8,
                height: 4,
                y,
            };
            if session.feedback.schedule.sample(pts_us) {
                session.observe(frame, Motion::default(), &mut stats);
            }
        };
        observe(Arc::new(()), 0, 0);
        observe(source.clone(), 200_000, 150);
        observe(source.clone(), 210_000, 0);
        observe(source.clone(), 400_000, 150);
        observe(source, 600_000, 0);
        assert_eq!(stats.samples, 4);
        assert_eq!(stats.motion, 1);
        assert_eq!(stats.regions, 1);
        assert!(session.feedback.decode(600_001, false));
    }

    // @REQ-ING-003 @REQ-SEC-009
    #[tokio::test]
    async fn evicted_frames_are_not_counted_as_decoder_errors() {
        use corvette_media::{EncodedPacket, MediaCodec, PacketBus};
        let id = CameraId::new("door").expect("id");
        let bus = PacketBus::new(id.clone());
        let sub = bus.subscribe_decode().expect("queue");
        let cfg =
            CorvetteConfig::from_yaml_str("cameras: {door: {enabled: false}}").expect("config");
        let (tx, mut rx) = watch::channel(DecodeStats::default());
        let plan = Plan::new(
            &cfg.effective_camera_state(&id).expect("camera"),
            HardwareTier::EcoLegacy,
            tx,
            Arc::new(Semaphore::new(1)),
        );
        for pts_us in 0..6 {
            // Missing video parameters: every retained keyframe must fail independently.
            let packet = EncodedPacket {
                camera_id: id.clone(),
                role: corvette_domain::StreamRole::Detect,
                codec: MediaCodec::H264,
                video: None,
                pts_us,
                dts_us: pts_us,
                is_keyframe: true,
                payload: Default::default(),
            };
            assert_eq!(bus.publish(Arc::new(packet)).delivered, 1);
        }
        let worker = tokio::spawn(plan.run(sub));
        let final_stats = *tokio::time::timeout(
            std::time::Duration::from_secs(2),
            rx.wait_for(|s| s.errors == 4),
        )
        .await
        .expect("decoder deadline")
        .expect("worker");
        worker.abort();
        assert_eq!(
            (final_stats.dropped, final_stats.frames, final_stats.skipped),
            (2, 0, 0)
        );
        assert_eq!(final_stats.evidence.backend, None);
    }

    // @REQ-ING-003 @REQ-FND-003 @REQ-ING-002
    #[tokio::test]
    async fn inter_frame_queue_eviction_reports_drops_and_resets_references() {
        use base64::{Engine, engine::general_purpose::STANDARD};
        use corvette_media::{
            EncodedPacket, MediaCodec, PacketBus, StreamDescriptor, VideoDimensions, VideoStream,
        };

        let id = CameraId::new("door").expect("id");
        let bus = PacketBus::new(id.clone());
        let sub = bus.subscribe_decode().expect("queue");
        let cfg = CorvetteConfig::from_yaml_str(
            "cameras: {door: {enabled: false, eco_keyframe_idle: false}}",
        )
        .expect("config");
        let (tx, mut rx) = watch::channel(DecodeStats::default());
        let plan = Plan::new(
            &cfg.effective_camera_state(&id).expect("camera"),
            HardwareTier::HighThroughput,
            tx,
            Arc::new(Semaphore::new(1)),
        );

        let sps = STANDARD
            .decode("Z0LACtkJbARAAAADAEAAAAMBA8SJkg==")
            .expect("sps");
        let pps = STANDARD.decode("aMuDyyA=").expect("pps");
        let mut extradata = vec![1, 66, 192, 10, 255, 225, 0, sps.len() as u8];
        extradata.extend(sps);
        extradata.extend([1, 0, pps.len() as u8]);
        extradata.extend(pps);
        let video = Arc::new(VideoStream {
            parameters: None,
            start_unix_us: 0,
            descriptor: StreamDescriptor {
                codec: MediaCodec::H264,
                dimensions: Some(VideoDimensions::new(32, 32).expect("dims")),
                clock_rate: 90_000,
                extradata: extradata.into(),
            },
        });
        let idr = STANDARD.decode("ZYiEBTyYoAA/vyddeA==").expect("idr");
        let p = STANDARD.decode("QZo4CXlg").expect("p");
        let frame_payload = |nal: &[u8]| {
            let mut out = (nal.len() as u32).to_be_bytes().to_vec();
            out.extend_from_slice(nal);
            out.into()
        };

        let packet = |idx: i64, is_keyframe, nal: &[u8]| {
            Arc::new(EncodedPacket {
                camera_id: id.clone(),
                role: corvette_domain::StreamRole::Detect,
                codec: MediaCodec::H264,
                video: Some(video.clone()),
                pts_us: idx * 200_000,
                dts_us: idx * 200_000,
                is_keyframe,
                payload: frame_payload(nal),
            })
        };
        // 6 packets into capacity-4 queue: evicts 2 packets (IDR0 + P1), leaving P2, P3, IDR4, P5.
        // P2 and P3 must be discarded cleanly without errors until IDR4 establishes a fresh reference.
        for (idx, is_keyframe, nal) in [
            (0_i64, true, idr.as_slice()),
            (1, false, p.as_slice()),
            (2, false, p.as_slice()),
            (3, false, p.as_slice()),
            (4, true, idr.as_slice()),
            (5, false, p.as_slice()),
        ] {
            bus.publish(packet(idx, is_keyframe, nal));
        }

        let worker = tokio::spawn(plan.run(sub));
        let final_stats = *tokio::time::timeout(
            std::time::Duration::from_secs(2),
            rx.wait_for(|s| s.frames == 2),
        )
        .await
        .expect("decoder deadline")
        .expect("worker");
        assert_eq!(final_stats.dropped, 2);
        assert_eq!(final_stats.errors, 0);
        assert_eq!(final_stats.evidence.backend, Some(DecodeBackend::Cpu));
        assert!(!final_stats.evidence.fallback);
        assert_eq!(final_stats.keyframe_frames, 1);
        assert_eq!(final_stats.inter_frames, 1);
        assert!(final_stats.evidence.keyframe_decode_us > 0);
        assert!(final_stats.inter_decode_us > 0);
        assert!(!final_stats.pending);

        // No await: the current-thread runtime cannot drain these before eviction.
        for idx in 6..11 {
            bus.publish(packet(idx, false, &p));
        }
        let gap = *tokio::time::timeout(
            std::time::Duration::from_secs(2),
            rx.wait_for(|s| s.dropped == 3),
        )
        .await
        .expect("next gap")
        .expect("worker");
        worker.abort();
        assert!(gap.pending);
        assert_eq!(gap.frames, 2);
        assert_eq!(gap.evidence, final_stats.evidence);
    }

    // @REQ-ING-003
    #[tokio::test]
    async fn plan_reports_request_without_claiming_a_backend_before_the_first_packet() {
        use corvette_media::PacketBus;
        let id = CameraId::new("door").expect("id");
        let bus = PacketBus::new(id.clone());
        let sub = bus.subscribe_decode().expect("queue");
        let cfg =
            CorvetteConfig::from_yaml_str("cameras: {door: {enabled: false}}").expect("config");
        let (tx, mut rx) = watch::channel(DecodeStats::default());
        let plan = Plan::new(
            &cfg.effective_camera_state(&id).expect("camera"),
            HardwareTier::EcoLegacy,
            tx,
            Arc::new(Semaphore::new(1)),
        );
        let worker = tokio::spawn(plan.run(sub));
        let initial = *tokio::time::timeout(
            std::time::Duration::from_secs(2),
            rx.wait_for(|s| s.requested.is_some()),
        )
        .await
        .expect("initial stats deadline")
        .expect("worker");
        worker.abort();
        assert_eq!(initial.requested, Some(DecodeBackend::Cpu));
        assert!(initial.pending);
        assert_eq!(initial.evidence, Default::default());
    }
}
