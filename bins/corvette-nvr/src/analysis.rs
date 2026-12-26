//! Per-camera, per-admission analysis. No CPU work runs on the RTSP pump.
#[cfg(test)]
mod lifecycle_tests;
#[cfg(unix)]
pub(crate) mod live;
use crate::recording::{Capture, Image, Improvement, Observation, Reporter, Snapshots};
use corvette_api::DecodeStats;
use corvette_config::EffectiveCameraConfig;
use corvette_domain::{CameraId, DecodeBackend, DomainEvent, HardwareTier};
use corvette_inference::{Feedback, OwnedDetection};
use corvette_media::{
    EncodedPacket, PacketSubscription, VideoStream,
    decode::{Luma, VideoDecoder},
};
use corvette_tracking::{Detector, Lifecycle, Masks, Motion, Schedule};
use std::{sync::Arc, time::Instant};
use tokio::sync::{Semaphore, watch};
use tokio::task::JoinSet;

const LIVE_MAX_ACTIVE_TRACKS: usize = 16;
const LIVE_MAX_DISAPPEARED: u8 = 2;

#[derive(Clone)]
pub(crate) struct Plan {
    camera: CameraId,
    pub(crate) object_db: Option<Arc<corvette_storage::StorageDb>>,
    pub(crate) snapshots: Option<Snapshots>,
    stats: watch::Sender<DecodeStats>,
    slots: Arc<Semaphore>,
    motion: Motion,
    masks: Masks,
    #[cfg(unix)]
    pub(crate) model: Option<live::Model>,
    pub(crate) reporter: Reporter,
    pub(crate) controls: Option<corvette_api::MqttCamera>,
    tracker: Option<corvette_tracking::TrackerPolicy>,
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
    ) -> Result<Self, corvette_config::ConfigError> {
        let tracker = if cam.mobilenet {
            Some(cam.tracker_policy(LIVE_MAX_ACTIVE_TRACKS, LIVE_MAX_DISAPPEARED)?)
        } else {
            None
        };
        Ok(Self {
            camera: cam.id.clone(),
            object_db: None,
            snapshots: None,
            stats,
            slots,
            motion: cam.motion,
            masks: cam.masks.clone(),
            #[cfg(unix)]
            model: None,
            reporter: Default::default(),
            controls: None,
            tracker,
            eco: tier == HardwareTier::EcoLegacy || cam.eco_keyframe_idle,
            fps: cam.detect_fps,
            hwaccel: cam.hwaccel,
        })
    }

    #[cfg(test)]
    fn session(&self) -> Session {
        self.session_with_writer(None)
    }

    fn session_with_writer(&self, writer: Option<corvette_api::ObjectWriter>) -> Session {
        let tracker = self.tracker.as_ref().map(|policy| policy.build());
        let snapshots = self.snapshots.as_ref().zip(writer.as_ref());
        Session {
            camera: self.camera.clone(),
            lifecycle: None,
            attributes: None,
            snapshots: snapshots.map(|(policy, writer)| policy.capture(writer.clone())),
            object_writer: writer,
            last_pts_us: None,
            decoder: VideoDecoder::new(self.hwaccel),
            feedback: Feedback {
                schedule: Schedule::new(self.eco, self.fps),
                tracker,
            },
            previous: None,
            source: None,
            jobs: JoinSet::new(),
            detector: Detector::default().with_masks(self.masks.clone()),
            reporter: self.reporter.clone(),
            controls: self.controls.clone(),
            admission: 0,
        }
    }

    pub(crate) async fn run(self, sub: PacketSubscription, lease: Option<corvette_api::Lease>) {
        let admission = lease.as_ref().map_or(0, |lease| lease.generation());
        let writer = match (self.object_db.clone(), lease) {
            (Some(db), Some(lease)) => Some(corvette_api::ObjectWriter::new(
                lease,
                db,
                self.controls.clone(),
            )),
            _ => None,
        };
        let mut state = self.session_with_writer(writer);
        state.admission = admission;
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
                self.reporter.invalidate();
                let pts_us = state.last_pts_us.unwrap_or(0);
                let events = state.finish_lifecycle(pts_us);
                if !state.commit_async(events).await {
                    return;
                }
                let mut next = self.session_with_writer(state.object_writer.clone());
                next.decoder = state.decoder_after_loss(packet.video.as_ref());
                state = next;
                stats.dropped = dropped;
                stats.pending = true;
            }
            self.reporter.observe(packet.video.as_ref(), admission);
            state.source.clone_from(&packet.video);
            state.last_pts_us = Some(packet.pts_us);
            if state.start_lifecycle(packet.video.as_ref()).is_err() {
                tracing::error!(camera = %state.camera, "cannot start object lifecycle");
                return;
            }
            if !state.feedback.decode(packet.pts_us, packet.is_keyframe) {
                stats.skipped += 1;
                continue;
            }
            let queued = Instant::now();
            let Ok(permit) = self.slots.clone().acquire_owned().await else {
                return;
            };
            let policy = self.motion;
            let next_writer = state.object_writer.clone();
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
                    state = self.session_with_writer(next_writer);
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
    rows: Vec<OwnedDetection>,
    elapsed_us: u64,
    pts_us: i64,
    image: Option<Image>,
}

// Loss can occur while the decoder is running. Do not publish an old
// completion just because it won the select before the next dequeue.
fn complete(stats: &mut DecodeStats, dropped: u64, result: Option<Inference>) -> Option<Inference> {
    if dropped != stats.dropped {
        return None;
    }
    if let Some(run) = &result {
        stats.inference_runs += 1;
        stats.detections += run.rows.len() as u64;
        stats.inference_us = run.elapsed_us;
    } else {
        stats.inference_errors += 1;
    }
    result
}

struct Exposure {
    better: Vec<Improvement>,
    time_us: i64,
    image: Image,
}

struct Crop {
    frame: Arc<Luma>,
    chroma: Option<[Vec<u8>; 2]>,
    area: corvette_tracking::Rect,
}

struct Session {
    camera: CameraId,
    lifecycle: Option<Lifecycle>,
    attributes: Option<tokio::sync::mpsc::Receiver<corvette_api::AttributeRequest>>,
    object_writer: Option<corvette_api::ObjectWriter>,
    snapshots: Option<Capture>,
    last_pts_us: Option<i64>,
    decoder: VideoDecoder,
    feedback: Feedback,
    previous: Option<Arc<Luma>>,
    source: Option<Arc<VideoStream>>,
    jobs: JoinSet<Option<Inference>>,
    reporter: Reporter,
    detector: Detector,
    controls: Option<corvette_api::MqttCamera>,
    admission: u64,
}
impl Session {
    /// Keep the real session in the blocking commit. The placeholder has no
    /// writer or lifecycle, so dropping it cannot emit or duplicate events.
    fn placeholder(&self) -> Session {
        Session {
            camera: self.camera.clone(),
            lifecycle: None,
            attributes: None,
            object_writer: None,
            snapshots: None,
            last_pts_us: None,
            decoder: VideoDecoder::new(self.decoder.active_backend()),
            feedback: Feedback {
                schedule: Schedule::new(false, 1),
                tracker: None,
            },
            previous: None,
            source: None,
            jobs: JoinSet::new(),
            detector: Detector::default(),
            reporter: self.reporter.clone(),
            controls: self.controls.clone(),
            admission: self.admission,
        }
    }

    fn start_lifecycle(&mut self, video: Option<&Arc<VideoStream>>) -> Result<(), &'static str> {
        if self.lifecycle.is_none() && self.feedback.tracker.is_some() {
            let start_us = video.map_or(0, |stream| stream.start_unix_us);
            self.attributes = self
                .object_writer
                .as_ref()
                .map(|writer| writer.attribute_inbox());
            self.lifecycle = Some(
                Lifecycle::new(self.camera.clone(), start_us)
                    .map_err(|_| "cannot create object lifecycle")?,
            );
        }
        Ok(())
    }

    fn tick(&mut self, pts_us: i64, rows: &[corvette_tracking::Detection<'_>]) -> Vec<DomainEvent> {
        match (self.lifecycle.as_mut(), self.feedback.tracker.as_mut()) {
            (Some(lifecycle), Some(tracker)) => lifecycle.tick(tracker, pts_us, rows),
            (_, Some(tracker)) => {
                tracker.tick_at(pts_us, rows);
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    fn commit(&mut self, events: &[DomainEvent]) {
        let Some(writer) = &self.object_writer else {
            return;
        };
        if events.is_empty() {
            return;
        }
        if let Err(error) = writer.commit(events) {
            tracing::error!(camera = %self.camera, %error, "object timeline commit failed");
        }
        if let Some(snapshots) = &mut self.snapshots {
            snapshots.finish(events);
        }
    }

    async fn commit_async(&mut self, events: Vec<DomainEvent>) -> bool {
        if events.is_empty() || self.object_writer.is_none() {
            return true;
        }
        self.on_worker(move |session| session.commit(&events))
            .await
            .is_some()
    }

    // Keep the real session in the blocking task until persistence finishes.
    // Cancelling the waiter must not let teardown publish Gone before the edit.
    async fn on_worker<T: Send + 'static>(
        &mut self,
        write: impl FnOnce(&mut Session) -> T + Send + 'static,
    ) -> Option<T> {
        let placeholder = self.placeholder();
        let mut owned = std::mem::replace(self, placeholder);
        match tokio::task::spawn_blocking(move || {
            let result = write(&mut owned);
            (owned, result)
        })
        .await
        {
            Ok((session, result)) => {
                *self = session;
                Some(result)
            }
            Err(error) => {
                tracing::error!(camera = %self.camera, %error, "object timeline task failed");
                None
            }
        }
    }

    fn attribute(&mut self, request: corvette_api::AttributeRequest) {
        if let (Some(writer), Some(life), Some(pts)) =
            (&self.object_writer, &mut self.lifecycle, self.last_pts_us)
        {
            writer.apply_attribute(request, life, pts);
        }
    }

    fn finish_lifecycle(&mut self, pts_us: i64) -> Vec<DomainEvent> {
        let Some(lifecycle) = self.lifecycle.take() else {
            return Vec::new();
        };
        let start_us = lifecycle.start_us();
        lifecycle.finish(start_us.saturating_add(pts_us))
    }

    fn decoder_after_loss(&mut self, source: Option<&Arc<VideoStream>>) -> VideoDecoder {
        let requested = self.decoder.active_backend();
        let decoder = std::mem::replace(&mut self.decoder, VideoDecoder::new(requested));
        decoder.after_loss(source)
    }

    fn changed(&self, packet: &EncodedPacket) -> bool {
        matches!((&self.source, &packet.video), (Some(a), Some(b)) if !Arc::ptr_eq(a, b))
    }

    #[cfg(test)]
    fn apply_completion(
        &mut self,
        stats: &mut DecodeStats,
        dropped: u64,
        result: Option<Inference>,
    ) -> Vec<DomainEvent> {
        complete(stats, dropped, result).map_or_else(Vec::new, |run| self.track(&run))
    }

    fn track(&mut self, run: &Inference) -> Vec<DomainEvent> {
        self.last_pts_us = Some(
            self.last_pts_us
                .map_or(run.pts_us, |last| last.max(run.pts_us)),
        );
        let rows = run
            .rows
            .iter()
            .map(OwnedDetection::as_detection)
            .collect::<Vec<_>>();
        let events = self.tick(run.pts_us, &rows);
        self.reporter.report(
            self.source.as_ref(),
            run.pts_us,
            self.admission,
            Observation::Boxes(rows.len()),
        );
        events
    }

    /// Pair the completion's own picture with the objects measured in it.
    fn exposure(&self, run: Inference) -> Option<Exposure> {
        let (snapshots, life) = (self.snapshots.as_ref()?, self.lifecycle.as_ref()?);
        let better = snapshots.improvements(life.sightings(self.feedback.tracker.as_ref()?));
        if better.is_empty() {
            return None;
        }
        Some(Exposure {
            better,
            time_us: life.start_us().saturating_add(run.pts_us),
            image: run.image?,
        })
    }

    async fn apply_completion_async(
        &mut self,
        stats: &mut DecodeStats,
        dropped: u64,
        result: Option<Inference>,
    ) -> bool {
        let Some(run) = complete(stats, dropped, result) else {
            return true;
        };
        let events = self.track(&run);
        let Some(shot) = self.exposure(run) else {
            return self.commit_async(events).await;
        };
        let kept = self
            .on_worker(move |session| {
                session.commit(&events);
                session
                    .snapshots
                    .as_mut()
                    .is_some_and(|s| s.keep(shot.better, shot.time_us, &shot.image))
            })
            .await;
        stats.snapshots_skipped += u64::from(kept == Some(false));
        kept.is_some()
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
                    if !self
                        .apply_completion_async(stats, sub.dropped_count(), result.ok().flatten())
                        .await
                    {
                        return None;
                    }
                    tx.send_replace(*stats);
                }
                packet = sub.recv_with_loss() => return packet,
                Some(request) = async { self.attributes.as_mut()?.recv().await } => {
                    self.on_worker(move |session| session.attribute(request)).await?;
                }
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
            let mut quiet = false;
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
                            self.admission,
                            Observation::Motion,
                        );
                    }
                    let regions =
                        self.feedback
                            .regions((frame.stride, frame.height), (1, 1), boxes);
                    // A quiet frame has no completion to advance parked tracks.
                    if regions.is_empty() {
                        quiet = true;
                    }
                    stats.regions += regions.len() as u64;
                    // One CPU pass per motion sample, covering every planned region.
                    regions.into_iter().reduce(corvette_tracking::Rect::union)
                })
                .unwrap_or(None);
            if quiet {
                let events = self.tick(frame.pts_us, &[]);
                self.commit(&events);
            }
            stats.motion_us = elapsed(start);
            area
        } else {
            None
        };
        self.previous = Some(Arc::new(frame));
        area
    }
}

fn commit_detached(writer: corvette_api::ObjectWriter, events: &[DomainEvent], camera: &CameraId) {
    if let Err(error) = writer.commit(events) {
        tracing::error!(camera = %camera, %error, "object timeline commit failed");
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let pts_us = self.last_pts_us.unwrap_or(0);
        let events = self.finish_lifecycle(pts_us);
        if events.is_empty() {
            return;
        }
        if let Some(snapshots) = &mut self.snapshots {
            snapshots.finish(&events);
        }
        let Some(writer) = self.object_writer.clone() else {
            return;
        };
        let camera = self.camera.clone();
        if tokio::runtime::Handle::try_current().is_ok() {
            drop(tokio::task::spawn_blocking(move || {
                commit_detached(writer, &events, &camera);
            }));
        } else {
            // A decoder worker has no async pump to protect. Commit there
            // instead of losing teardown when no runtime handle is available.
            commit_detached(writer, &events, &camera);
        }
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
mod tests;
