//! Optional Linux VA-API hardware decode with automatic CPU fallback.
use super::{
    CpuDecoder, Luma, Picture, Planes, build_annex_b_access_unit, invalid, nv12_to_planes,
    validate_stream_bounds,
};
use crate::{EncodedPacket, MediaCodec, MediaError, VideoDimensions, VideoStream};
use corvette_domain::DecodeBackend;
use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Instant;

/// Wall time per hardware submission. Zero means the phase did not run.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VaTimings {
    pub open_us: u64,
    pub reset_us: u64,
    pub submit_us: u64,
    pub output_us: u64,
}

/// Bounded labels only; raw driver diagnostics do not belong in camera stats.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum VaFailure {
    #[default]
    None,
    VaapiOpen,
    VaapiReset,
}

/// Safe to retain across decoder resets; never store device paths or driver text.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
pub struct VaOpenFailure {
    pub codec: MediaCodec,
    pub stage: VaOpenStage,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum VaOpenStage {
    Platform,
    NoRenderNode,
    DeviceAccess,
    Library,
    Display,
    ProfileQuery,
    NoDecodeEntrypoint,
    Unknown,
}

impl VaOpenStage {
    // kodecs-vaapi 0.5.1 flattens render-node errors into one anyhow message.
    // Recognise only its single-node form. Never re-probe or change fallback
    // policy based on diagnostic text; mixed nodes and new formats are unknown.
    fn classify(codec: MediaCodec, reason: &str) -> Self {
        if reason == UNSUPPORTED_PLATFORM {
            return Self::Platform;
        }
        let prefix = format!("find a render node that decodes {codec:?}: ");
        let Some(detail) = reason.strip_prefix(&prefix) else {
            return Self::Unknown;
        };
        if detail == "no DRM render node under /dev/dri/renderD*" {
            return Self::NoRenderNode;
        }
        let Some((node, error)) = detail
            .strip_prefix("no DRM render node qualifies (/dev/dri/renderD")
            .and_then(|s| s.strip_suffix(')'))
            .and_then(|s| s.split_once(": "))
        else {
            return Self::Unknown;
        };
        if node.parse::<u8>().is_err() || error.contains("; ") {
            return Self::Unknown;
        }
        Self::node_error(codec, error)
    }

    fn node_error(codec: MediaCodec, error: &str) -> Self {
        if error == format!("driver exposes no {codec:?} decode entrypoint") {
            return Self::NoDecodeEntrypoint;
        }
        match error.split_once(": ").map_or(error, |(stage, _)| stage) {
            "query VA profiles" => Self::ProfileQuery,
            "cannot open DRM device" => Self::DeviceAccess,
            "libva could not be loaded" => Self::Library,
            "call to vaInitialize failed" | "vaGetDisplayDRM returned NULL" => Self::Display,
            _ => Self::Unknown,
        }
    }
}

const UNSUPPORTED_PLATFORM: &str = "VA-API hardware decode is only supported on Linux";

/// Owned by one analysis admission, not by an individual decoder worker.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DecodeEvidence {
    // Last successful keyframe submission (including delayed output).
    pub codec: Option<MediaCodec>,
    pub backend: Option<DecodeBackend>,
    pub fallback: bool,
    pub keyframe_decode_us: u64,
    pub va: VaTimings,
    // Cumulative across gaps, even if decoding subsequently fails.
    pub fallbacks: u64,
    pub reuses: u64,
    pub last_failure: VaFailure,
    pub last_open_failure: Option<VaOpenFailure>,
}

fn timed<T>(us: &mut u64, work: impl FnOnce() -> T) -> T {
    let start = Instant::now();
    let result = work();
    *us = (start.elapsed().as_micros() as u64).max(1);
    result
}

pub(super) struct RawNv12 {
    pub(super) timestamp: u64,
    pub(super) width: u32,
    pub(super) height: u32,
    download: Box<dyn FnOnce() -> Result<Vec<u8>, String> + Send>,
}

#[cfg(any(target_os = "linux", test))]
impl RawNv12 {
    fn deferred<T: Send + 'static>(
        timestamp: u64,
        width: u32,
        height: u32,
        source: T,
        read: fn(T) -> Result<Vec<u8>, String>,
    ) -> Self {
        Self {
            timestamp,
            width,
            height,
            download: Box::new(move || read(source)),
        }
    }

    fn resident(timestamp: u64, width: u32, height: u32, data: Vec<u8>) -> Self {
        Self::deferred(timestamp, width, height, data, Ok)
    }
}

pub(super) trait HardwareCodec: Send {
    fn reset(&mut self) -> Result<(), String>;
    fn decode(&mut self, access_unit: &[u8], timestamp: u64) -> Result<Vec<RawNv12>, String>;
}

pub(super) type Opener = fn(MediaCodec) -> Result<Box<dyn HardwareCodec>, String>;

/// Elastic video decoder supporting CPU and Linux VA-API with automatic CPU fallback.
pub struct VideoDecoder {
    active: DecodeBackend,
    fallback: bool,
    opener: Opener,
    cpu: CpuDecoder,
    hw: Option<HwSession>,
    warm: Option<WarmWorker>,
    timings: VaTimings,
}

struct WarmWorker {
    video: Arc<VideoStream>,
    codec: Box<dyn HardwareCodec>,
}

impl WarmWorker {
    fn matches(&self, video: &Arc<VideoStream>) -> bool {
        Arc::ptr_eq(&self.video, video)
    }
}

struct HwSession {
    video: Arc<VideoStream>,
    generation: Arc<()>,
    codec: Box<dyn HardwareCodec>,
    next_seq: u64,
    pending: VecDeque<(u64, i64, bool)>,
}

impl VideoDecoder {
    /// Creates a new decoder for `requested` backend.
    #[must_use]
    pub fn new(requested: DecodeBackend) -> Self {
        Self::with_opener(requested, open_vaapi)
    }

    pub(super) fn with_opener(requested: DecodeBackend, opener: Opener) -> Self {
        Self {
            active: requested,
            fallback: false,
            opener,
            cpu: CpuDecoder::default(),
            hw: None,
            warm: None,
            timings: VaTimings::default(),
        }
    }

    /// Invalidate all presentation and CPU state immediately. Only the next
    /// keyframe of the very same stream can reclaim a worker, after a DPB flush.
    #[must_use]
    pub fn after_loss(self, source: Option<&Arc<VideoStream>>) -> Self {
        let requested = if self.fallback {
            DecodeBackend::Vaapi
        } else {
            self.active
        };
        let mut next = Self::with_opener(requested, self.opener);
        next.warm = self
            .hw
            .map(|s| WarmWorker {
                video: s.video,
                codec: s.codec,
            })
            .or(self.warm)
            .filter(|w| source.is_some_and(|v| w.matches(v)));
        next
    }

    #[must_use]
    pub const fn timings(&self) -> VaTimings {
        self.timings
    }

    /// Returns the currently active decode backend.
    #[must_use]
    pub const fn active_backend(&self) -> DecodeBackend {
        self.active
    }

    /// Returns `true` if hardware decode fell back to software CPU decode.
    #[must_use]
    pub const fn is_fallback(&self) -> bool {
        self.fallback
    }

    /// Decodes `packet`, returning zero or more pictures in presentation order.
    pub fn push_pictures(&mut self, packet: &EncodedPacket) -> Result<Vec<Picture>, MediaError> {
        self.push_sampled(packet, |_, _| true)
    }

    /// Decode all references. Select output by original PTS and keyframe flag in
    /// presentation order, before downloading exportable hardware surfaces.
    pub fn push_sampled(
        &mut self,
        packet: &EncodedPacket,
        select: impl FnMut(i64, bool) -> bool,
    ) -> Result<Vec<Picture>, MediaError> {
        self.push_observed(packet, select, &mut DecodeEvidence::default())
            .map(|(pictures, _)| pictures)
    }

    /// Like `push_sampled`, returning the elapsed submission time (µs) and
    /// retaining keyframe evidence across worker resets within one admission.
    pub fn push_observed(
        &mut self,
        packet: &EncodedPacket,
        mut select: impl FnMut(i64, bool) -> bool,
        evidence: &mut DecodeEvidence,
    ) -> Result<(Vec<Picture>, u64), MediaError> {
        let mut duration = 0;
        self.timings = VaTimings::default();
        let pictures = timed(&mut duration, || match self.active {
            DecodeBackend::Cpu => self.push_cpu(packet, &mut select),
            DecodeBackend::Vaapi => self.push_hw(packet, &mut select, evidence),
        })?;
        if packet.is_keyframe {
            evidence.codec = packet.video.as_ref().map(|v| v.descriptor.codec);
            evidence.backend = Some(self.active);
            evidence.fallback = self.fallback;
            evidence.keyframe_decode_us = duration;
            evidence.va = self.timings;
        }
        Ok((pictures, duration))
    }

    fn push_cpu(
        &mut self,
        packet: &EncodedPacket,
        select: &mut dyn FnMut(i64, bool) -> bool,
    ) -> Result<Vec<Picture>, MediaError> {
        Ok(self
            .cpu
            .push_picture(packet)?
            .filter(|p| select(p.luma.pts_us, p.is_keyframe))
            .into_iter()
            .collect())
    }

    fn push_hw(
        &mut self,
        packet: &EncodedPacket,
        select: &mut dyn FnMut(i64, bool) -> bool,
        evidence: &mut DecodeEvidence,
    ) -> Result<Vec<Picture>, MediaError> {
        let video = packet.video.as_ref().ok_or_else(invalid)?;
        let (expected_dims, _) = validate_stream_bounds(video).ok_or_else(invalid)?;
        let previous = self.hw.take();
        let mut session = match previous.filter(|s| Arc::ptr_eq(&s.video, video)) {
            Some(s) => s,
            None if packet.is_keyframe => match self.open_hw_session(video, evidence) {
                Ok(session) => session,
                Err(reason) => {
                    evidence.last_failure = VaFailure::VaapiOpen;
                    evidence.fallbacks += 1;
                    let codec = video.descriptor.codec;
                    let failure = VaOpenFailure {
                        codec,
                        stage: VaOpenStage::classify(codec, &reason),
                    };
                    evidence.last_open_failure = Some(failure);
                    return self.fallback_to_cpu(packet, failure, select);
                }
            },
            None => return Ok(Vec::new()),
        };
        let au = build_annex_b_access_unit(video, &packet.payload, packet.is_keyframe)
            .ok_or_else(invalid)?;
        if session.pending.len() >= 32 {
            return Err(invalid());
        }
        let seq = session.next_seq;
        session.next_seq = session.next_seq.saturating_add(1);
        session
            .pending
            .push_back((seq, packet.pts_us, packet.is_keyframe));
        let raw_frames = match timed(&mut self.timings.submit_us, || {
            session.codec.decode(&au, seq)
        }) {
            Ok(frames) => frames,
            Err(reason) => {
                tracing::warn!(
                    camera = %packet.camera_id,
                    codec = ?video.descriptor.codec,
                    %reason,
                    "hardware decode failed; clearing session"
                );
                return Err(invalid());
            }
        };
        let pictures = timed(&mut self.timings.output_us, || {
            finish_hw_frames(&mut session, packet, expected_dims, raw_frames, select)
        })?;
        self.hw = Some(session);
        Ok(pictures)
    }

    fn acquire_codec(
        &mut self,
        video: &Arc<VideoStream>,
        evidence: &mut DecodeEvidence,
    ) -> Result<Box<dyn HardwareCodec>, String> {
        if let Some(mut warm) = self.warm.take().filter(|w| w.matches(video)) {
            match timed(&mut self.timings.reset_us, || warm.codec.reset()) {
                Ok(()) => {
                    evidence.reuses += 1;
                    return Ok(warm.codec);
                }
                Err(_) => {
                    evidence.last_failure = VaFailure::VaapiReset;
                    tracing::warn!("VA-API reset failed; reopening worker");
                }
            }
        }
        timed(&mut self.timings.open_us, || {
            (self.opener)(video.descriptor.codec)
        })
    }

    fn open_hw_session(
        &mut self,
        video: &Arc<VideoStream>,
        evidence: &mut DecodeEvidence,
    ) -> Result<HwSession, String> {
        let codec = self.acquire_codec(video, evidence)?;
        Ok(HwSession {
            video: video.clone(),
            generation: Arc::new(()),
            codec,
            next_seq: 0,
            pending: VecDeque::new(),
        })
    }

    fn fallback_to_cpu(
        &mut self,
        packet: &EncodedPacket,
        failure: VaOpenFailure,
        select: &mut dyn FnMut(i64, bool) -> bool,
    ) -> Result<Vec<Picture>, MediaError> {
        tracing::warn!(
            codec = ?failure.codec,
            stage = ?failure.stage,
            "hardware decode unavailable; falling back to software CPU decode"
        );
        self.active = DecodeBackend::Cpu;
        self.fallback = true;
        self.push_cpu(packet, select)
    }
}

fn finish_hw_frames(
    session: &mut HwSession,
    packet: &EncodedPacket,
    expected_dims: VideoDimensions,
    raw_frames: Vec<RawNv12>,
    select: &mut dyn FnMut(i64, bool) -> bool,
) -> Result<Vec<Picture>, MediaError> {
    let mut out = Vec::with_capacity(raw_frames.len());
    for raw in raw_frames {
        let pos = session
            .pending
            .iter()
            .position(|(seq, _, _)| *seq == raw.timestamp)
            .ok_or_else(invalid)?;
        let (_, pts_us, is_keyframe) = session.pending.remove(pos).ok_or_else(invalid)?;
        let dims = VideoDimensions::new(raw.width, raw.height).map_err(|_| invalid())?;
        if dims != expected_dims {
            return Err(invalid());
        }
        if !select(pts_us, is_keyframe) {
            continue;
        }
        let data = (raw.download)().map_err(|reason| {
            tracing::warn!(%reason, "VA-API surface download failed");
            invalid()
        })?;
        let Planes {
            dimensions,
            y,
            chroma,
        } = nv12_to_planes(dims, data).ok_or_else(invalid)?;
        let luma = Luma {
            camera_id: packet.camera_id.clone(),
            generation: session.generation.clone(),
            start_unix_us: session.video.start_unix_us,
            pts_us,
            stride: dimensions.width as usize,
            height: dimensions.height as usize,
            y,
        };
        out.push(Picture {
            luma,
            chroma,
            is_keyframe,
        });
    }
    Ok(out)
}

#[cfg(any(target_os = "linux", test))]
type Reply = Result<Vec<RawNv12>, String>;
#[cfg(any(target_os = "linux", test))]
enum Command {
    Submit(Vec<u8>, u64),
    Reset,
}
#[cfg(any(target_os = "linux", test))]
type DecodeFn = Box<dyn FnMut(Command) -> Reply>;

#[cfg(any(target_os = "linux", test))]
struct WorkerHandle {
    tx: Option<std::sync::mpsc::SyncSender<Command>>,
    rx: std::sync::mpsc::Receiver<Reply>,
    worker: Option<std::thread::JoinHandle<()>>,
}

#[cfg(any(target_os = "linux", test))]
impl HardwareCodec for WorkerHandle {
    fn reset(&mut self) -> Result<(), String> {
        self.request(Command::Reset).map(drop)
    }

    fn decode(&mut self, access_unit: &[u8], timestamp: u64) -> Reply {
        self.request(Command::Submit(access_unit.to_vec(), timestamp))
    }
}

#[cfg(any(target_os = "linux", test))]
impl WorkerHandle {
    fn request(&mut self, command: Command) -> Reply {
        let tx = self
            .tx
            .as_ref()
            .ok_or_else(|| "VA-API worker closed".to_owned())?;
        tx.send(command)
            .map_err(|_| "VA-API worker stopped".to_owned())?;
        self.rx
            .recv()
            .map_err(|_| "VA-API worker disconnected".to_owned())
            .and_then(|reply| reply)
    }
}

#[cfg(any(target_os = "linux", test))]
impl Drop for WorkerHandle {
    fn drop(&mut self) {
        self.tx.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[cfg(any(target_os = "linux", test))]
fn spawn_worker(
    make: impl FnOnce() -> Result<DecodeFn, String> + Send + 'static,
) -> Result<Box<dyn HardwareCodec>, String> {
    let (init_tx, init_rx) = std::sync::mpsc::sync_channel(1);
    let (req_tx, req_rx) = std::sync::mpsc::sync_channel(1);
    let (rep_tx, rep_rx) = std::sync::mpsc::sync_channel(1);
    let worker = std::thread::spawn(move || run_worker(make, init_tx, req_rx, rep_tx));
    await_init(init_rx, req_tx, rep_rx, worker)
}

#[cfg(any(target_os = "linux", test))]
fn await_init(
    init_rx: std::sync::mpsc::Receiver<Result<(), String>>,
    req_tx: std::sync::mpsc::SyncSender<Command>,
    rep_rx: std::sync::mpsc::Receiver<Reply>,
    worker: std::thread::JoinHandle<()>,
) -> Result<Box<dyn HardwareCodec>, String> {
    match init_rx.recv() {
        Ok(Ok(())) => Ok(Box::new(WorkerHandle {
            tx: Some(req_tx),
            rx: rep_rx,
            worker: Some(worker),
        })),
        Ok(Err(err)) => {
            let _ = worker.join();
            Err(err)
        }
        Err(_) => {
            let _ = worker.join();
            Err("VA-API worker failed to initialize".to_owned())
        }
    }
}

#[cfg(any(target_os = "linux", test))]
fn run_worker(
    make: impl FnOnce() -> Result<DecodeFn, String>,
    init_tx: std::sync::mpsc::SyncSender<Result<(), String>>,
    req_rx: std::sync::mpsc::Receiver<Command>,
    rep_tx: std::sync::mpsc::SyncSender<Reply>,
) {
    let mut decode = match make() {
        Ok(decode) => {
            let _ = init_tx.send(Ok(()));
            decode
        }
        Err(err) => {
            let _ = init_tx.send(Err(err));
            return;
        }
    };
    while let Ok(command) = req_rx.recv() {
        if rep_tx.send(decode(command)).is_err() {
            break;
        }
    }
}

// None means the driver refused export after submission, not an empty batch.
// Drain the ready queue once without replaying the AU or flushing the DPB.
#[cfg(any(target_os = "linux", test))]
fn readback<D>(
    decoder: &mut D,
    export: &mut bool,
    au: &[u8],
    try_export: impl FnOnce(&mut D) -> Result<Option<Vec<RawNv12>>, String>,
    eager: impl FnOnce(&mut D, &[u8]) -> Reply,
) -> Reply {
    if *export {
        if let Some(frames) = try_export(decoder)? {
            return Ok(frames);
        }
        tracing::warn!("VA-API surface export unavailable; using eager readback");
        *export = false;
        return eager(decoder, &[]);
    }
    eager(decoder, au)
}

fn avc_codec(codec: MediaCodec) -> Result<bool, String> {
    match codec {
        MediaCodec::H264 => Ok(true),
        MediaCodec::H265 => Ok(false),
        other => Err(format!("unsupported VA-API codec {other:?}")),
    }
}

fn open_vaapi(codec: MediaCodec) -> Result<Box<dyn HardwareCodec>, String> {
    let is_h264 = avc_codec(codec)?;
    #[cfg(target_os = "linux")]
    {
        use kodecs_vaapi::Codec;
        use kodecs_vaapi::decode::{Config, DecodeExportedError, Decoder, ExportError};
        let deferred = |f: kodecs_vaapi::decode::ExportedFrame| {
            RawNv12::deferred(f.timestamp, f.width, f.height, f, |surface| {
                surface
                    .download()
                    .map(|frame| frame.data)
                    .map_err(|e| format!("{e:#}"))
            })
        };
        let resident = |f: kodecs_vaapi::decode::Frame| {
            RawNv12::resident(f.timestamp, f.width, f.height, f.data)
        };
        let va_codec = [Codec::H265, Codec::H264][usize::from(is_h264)];
        spawn_worker(move || {
            let mut decoder = Decoder::new(Config {
                codec: va_codec,
                device: None,
            })
            .map_err(|err| format!("{err:#}"))?;
            let mut export = true;
            Ok(Box::new(move |command| {
                let Command::Submit(au, ts) = command else {
                    // flush() resets reference and order state; never publish its tail.
                    return decoder
                        .flush()
                        .map(|_| Vec::new())
                        .map_err(|e| format!("{e:#}"));
                };
                readback(
                    &mut decoder,
                    &mut export,
                    &au,
                    |d| match d.decode_exported(&au, ts) {
                        Ok(frames) => Ok(Some(frames.into_iter().map(deferred).collect())),
                        Err(DecodeExportedError::Export(
                            ExportError::ExportPrime(_) | ExportError::UnexpectedFourcc(_),
                        )) => Ok(None),
                        Err(err) => Err(format!("{err:#}")),
                    },
                    |d, input| {
                        d.decode(input, ts)
                            .map(|frames| frames.into_iter().map(resident).collect())
                            .map_err(|err| format!("{err:#}"))
                    },
                )
            }))
        })
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = is_h264;
        Err(UNSUPPORTED_PLATFORM.to_owned())
    }
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;
    use crate::StreamDescriptor;
    use base64::{Engine, engine::general_purpose::STANDARD};
    use corvette_domain::{CameraId, StreamRole};
    use std::sync::Mutex;

    fn h264_stream() -> Arc<VideoStream> {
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
            start_unix_us: 1_000_000,
            descriptor: StreamDescriptor {
                codec: MediaCodec::H264,
                dimensions: Some(VideoDimensions::new(32, 32).expect("dimensions")),
                clock_rate: 90_000,
                extradata: config.into(),
            },
        })
    }

    fn h264_packet(
        video: Option<Arc<VideoStream>>,
        pts_us: i64,
        is_keyframe: bool,
        slice_b64: &str,
    ) -> EncodedPacket {
        let nal = STANDARD.decode(slice_b64).expect("nal");
        let mut payload = (nal.len() as u32).to_be_bytes().to_vec();
        payload.extend(nal);
        EncodedPacket {
            camera_id: CameraId::new("door").expect("id"),
            role: StreamRole::Detect,
            codec: MediaCodec::H264,
            video,
            pts_us,
            dts_us: pts_us,
            is_keyframe,
            payload: payload.into(),
        }
    }

    const IDR_B64: &str = "ZYiEBTyYoAA/vyddeA==";
    const P_B64: &str = "QZo4CXlg";

    type CallLog = Arc<Mutex<Vec<(Vec<u8>, u64)>>>;

    struct MockCodec {
        log: CallLog,
        script: VecDeque<Result<Vec<RawNv12>, String>>,
    }

    impl HardwareCodec for MockCodec {
        fn reset(&mut self) -> Result<(), String> {
            panic!("unexpected reset")
        }
        fn decode(&mut self, access_unit: &[u8], timestamp: u64) -> Result<Vec<RawNv12>, String> {
            self.log
                .lock()
                .expect("log")
                .push((access_unit.to_vec(), timestamp));
            self.script.pop_front().expect("scripted result")
        }
    }

    // @REQ-ING-003 @REQ-SEC-009
    #[test]
    fn annex_b_builder_validates_avc_hevc_and_filters_non_slice_nals() {
        let stream = h264_stream();
        let idr = STANDARD.decode(IDR_B64).expect("idr");
        let sei = [0x06_u8, 0x05, 0x01, 0x80];
        let mut payload = Vec::new();
        for nal in [&sei[..], idr.as_slice()] {
            payload.extend_from_slice(&(nal.len() as u32).to_be_bytes());
            payload.extend_from_slice(nal);
        }
        let sps = STANDARD
            .decode("Z0LACtkJbARAAAADAEAAAAMBA8SJkg==")
            .expect("sps");
        let pps = STANDARD.decode("aMuDyyA=").expect("pps");
        let with_params =
            build_annex_b_access_unit(&stream, &payload, true).expect("annex-b with params");
        let mut expected_h264 = Vec::new();
        for nal in [sps.as_slice(), pps.as_slice(), idr.as_slice()] {
            expected_h264.extend_from_slice(&[0, 0, 0, 1]);
            expected_h264.extend_from_slice(nal);
        }
        assert_eq!(with_params, expected_h264);

        let without_params =
            build_annex_b_access_unit(&stream, &payload, false).expect("annex-b slice only");
        let mut expected_slice = vec![0, 0, 0, 1];
        expected_slice.extend_from_slice(&idr);
        assert_eq!(without_params, expected_slice);

        // Invalid avcC (length_size != 4 or wrong SPS count) must fail parameter extraction.
        let mut bad_avcc = stream.descriptor.extradata.to_vec();
        bad_avcc[4] = 0xfe;
        assert!(super::super::avc_parameter_sets(&bad_avcc).is_none());
        let mut zero_sps = stream.descriptor.extradata.to_vec();
        zero_sps[5] = 0xe0;
        assert!(super::super::avc_parameter_sets(&zero_sps).is_none());
        // Non-slice only payload must be rejected.
        let mut sei_only = (sei.len() as u32).to_be_bytes().to_vec();
        sei_only.extend_from_slice(&sei);
        assert!(build_annex_b_access_unit(&stream, &sei_only, false).is_none());

        // HEVC hvcC with VPS/SPS/PPS + VCL slice.
        let vps = STANDARD
            .decode("QAEMAf//AWAAAAMAkAAAAwAAAwAekoCQ")
            .expect("vps");
        let sps = STANDARD
            .decode("QgEBAWAAAAMAkAAAAwAAAwAeoCCDFlkq5MrwFoCAAAADAIAAAAMBBA==")
            .expect("sps");
        let pps = STANDARD.decode("RAHBc9CJ").expect("pps");
        let mut hvcc = vec![1; 23];
        hvcc[21] = 3;
        hvcc[22] = 3;
        for (hdr, raw) in [(0xa0_u8, &vps), (0xa1, &sps), (0xa2, &pps)] {
            hvcc.extend_from_slice(&[hdr, 0, 1]);
            hvcc.extend_from_slice(&(raw.len() as u16).to_be_bytes());
            hvcc.extend_from_slice(raw);
        }
        let hevc_stream = VideoStream {
            parameters: None,
            start_unix_us: 0,
            descriptor: StreamDescriptor {
                codec: MediaCodec::H265,
                dimensions: Some(VideoDimensions::new(64, 48).expect("dims")),
                clock_rate: 90_000,
                extradata: hvcc.into(),
            },
        };
        let hevc_idr = STANDARD
            .decode("KAGvePhedf/+UYD7NWZ2vA==")
            .expect("hevc idr");
        // Prepend a non-VCL HEVC VPS NAL (type 32, header 0x40 0x01) to confirm VCL filtering.
        let mut hevc_payload = Vec::new();
        for nal in [vps.as_slice(), hevc_idr.as_slice()] {
            hevc_payload.extend_from_slice(&(nal.len() as u32).to_be_bytes());
            hevc_payload.extend_from_slice(nal);
        }
        let hevc_au =
            build_annex_b_access_unit(&hevc_stream, &hevc_payload, true).expect("hevc annex-b");
        let mut expected_hevc = Vec::new();
        for nal in [&vps, &sps, &pps, &hevc_idr] {
            expected_hevc.extend_from_slice(&[0, 0, 0, 1]);
            expected_hevc.extend_from_slice(nal);
        }
        assert_eq!(hevc_au, expected_hevc);
    }

    // @REQ-ING-003 @REQ-SEC-009
    #[test]
    fn nv12_to_planes_validates_bounds_and_splits_i420_chroma() {
        let dims = VideoDimensions::new(4, 4).expect("dims");
        let mut nv12 = vec![16_u8; 16];
        nv12.extend_from_slice(&[100, 200, 101, 201, 102, 202, 103, 203]);
        let planes = nv12_to_planes(dims, nv12).expect("valid nv12");
        assert_eq!(planes.y, vec![16; 16]);
        assert_eq!(
            planes.chroma,
            Some([vec![100, 101, 102, 103], vec![200, 201, 202, 203]])
        );
        assert!(nv12_to_planes(dims, vec![0; 23]).is_none());
        assert!(nv12_to_planes(dims, vec![0; 25]).is_none());

        for (w, h, len) in [(3, 3, 12), (4, 3, 16), (3, 4, 18)] {
            let odd = VideoDimensions::new(w, h).expect("odd");
            let odd_planes = nv12_to_planes(odd, vec![7; len]).expect("odd nv12");
            assert_eq!(odd_planes.y, vec![7; (w * h) as usize]);
            assert!(odd_planes.chroma.is_none());
        }
    }

    // @REQ-ING-003
    #[test]
    fn selects_supported_vaapi_codecs() {
        assert_eq!(avc_codec(MediaCodec::H264), Ok(true));
        assert_eq!(avc_codec(MediaCodec::H265), Ok(false));
        assert!(open_vaapi(MediaCodec::Aac).is_err());
    }

    // @REQ-ING-003
    #[test]
    fn refused_export_drains_once_without_resubmitting_the_access_unit() {
        let mut export = true;
        let mut attempts = Vec::new();
        let eager = |inputs: &mut Vec<Vec<u8>>, input: &[u8]| {
            inputs.push(input.to_vec());
            Ok(Vec::new())
        };
        readback(&mut attempts, &mut export, &[1], |_| Ok(None), eager).expect("drain");
        readback(
            &mut attempts,
            &mut export,
            &[2],
            |_| panic!("retried export"),
            eager,
        )
        .expect("eager");
        assert_eq!(attempts, [vec![], vec![2]]);
        let mut export = true;
        assert!(
            readback(
                &mut attempts,
                &mut export,
                &[3],
                |_| Err("sync".into()),
                eager
            )
            .is_err()
        );
        assert!(
            readback(
                &mut attempts,
                &mut export,
                &[4],
                |_| Ok(Some(Vec::new())),
                eager
            )
            .is_ok()
        );
        assert!(export);
        assert_eq!(attempts.len(), 2);
    }

    // @REQ-ING-003 @REQ-SEC-009
    #[test]
    fn failed_surface_download_discarded_with_the_reference_chain() {
        fn open(_: MediaCodec) -> Result<Box<dyn HardwareCodec>, String> {
            Ok(Box::new(MockCodec {
                log: Arc::default(),
                script: VecDeque::from([Ok(vec![RawNv12 {
                    timestamp: 0,
                    width: 32,
                    height: 32,
                    download: Box::new(|| Err("map failed".into())),
                }])]),
            }))
        }
        let stream = h264_stream();
        let mut decoder = VideoDecoder::with_opener(DecodeBackend::Vaapi, open);
        assert!(
            decoder
                .push_pictures(&h264_packet(Some(stream.clone()), 0, true, IDR_B64))
                .is_err()
        );
        assert!(
            decoder
                .push_pictures(&h264_packet(Some(stream), 1, false, P_B64))
                .expect("wait")
                .is_empty()
        );
    }

    // @REQ-ING-002 @REQ-ING-003
    #[test]
    fn sampling_reads_only_selected_surfaces_in_presentation_order() {
        fn open(_: MediaCodec) -> Result<Box<dyn HardwareCodec>, String> {
            let surface = |timestamp| {
                RawNv12::deferred(timestamp, 32, 32, timestamp, |id| match id {
                    1 => Ok(vec![42; 1536]),
                    _ => panic!("unsampled surface was read"),
                })
            };
            Ok(Box::new(MockCodec {
                log: Arc::default(),
                script: VecDeque::from([
                    Ok(vec![]),
                    Ok(vec![]),
                    Ok(vec![surface(0), surface(2), surface(1)]),
                ]),
            }))
        }
        let stream = h264_stream();
        let mut decoder = VideoDecoder::with_opener(DecodeBackend::Vaapi, open);
        let mut seen = Vec::new();
        let mut pictures = Vec::new();
        for (pts, key, payload) in [(0, true, IDR_B64), (200, false, P_B64), (100, false, P_B64)] {
            let packet = h264_packet(Some(stream.clone()), pts, key, payload);
            pictures.extend(
                decoder
                    .push_sampled(&packet, |pts, key| {
                        seen.push((pts, key));
                        pts == 200
                    })
                    .expect("decode"),
            );
        }
        assert_eq!(seen, [(0, true), (100, false), (200, false)]);
        assert_eq!(pictures.len(), 1);
        assert_eq!(pictures[0].luma.y, vec![42; 1024]);
        assert_eq!(pictures[0].luma.pts_us, 200);
        assert!(decoder.hw.as_ref().expect("session").pending.is_empty());
    }

    // @REQ-ING-003
    #[test]
    fn hardware_decoder_exports_y_and_chroma_and_handles_reordered_timestamps() {
        static LOG: Mutex<Option<CallLog>> = Mutex::new(None);
        let log: CallLog = Arc::new(Mutex::new(Vec::new()));
        *LOG.lock().expect("set log") = Some(log.clone());

        fn open_ok(_codec: MediaCodec) -> Result<Box<dyn HardwareCodec>, String> {
            let log = LOG.lock().expect("log").clone().expect("initialized");
            let frame0 = RawNv12::resident(0, 32, 32, vec![20; 32 * 32 + 32 * 16]);
            let frame1 = RawNv12::resident(1, 32, 32, vec![30; 32 * 32 + 32 * 16]);
            let frame2 = RawNv12::resident(2, 32, 32, vec![40; 32 * 32 + 32 * 16]);
            Ok(Box::new(MockCodec {
                log,
                script: VecDeque::from([Ok(vec![]), Ok(vec![frame0, frame1]), Ok(vec![frame2])]),
            }))
        }

        let stream = h264_stream();
        let mut decoder = VideoDecoder::with_opener(DecodeBackend::Vaapi, open_ok);
        assert_eq!(decoder.active_backend(), DecodeBackend::Vaapi);
        assert!(!decoder.is_fallback());

        // Inter-frame before any keyframe waits cleanly.
        assert!(
            decoder
                .push_pictures(&h264_packet(Some(stream.clone()), 0, false, P_B64))
                .expect("wait keyframe")
                .is_empty()
        );

        // Even when output is deferred, phases and total must move together.
        let mut evidence = DecodeEvidence::default();
        let key = h264_packet(Some(stream.clone()), 100_000, true, IDR_B64);
        assert!(
            decoder
                .push_observed(&key, |_, _| true, &mut evidence)
                .expect("idr")
                .0
                .is_empty()
        );
        assert_eq!(evidence.backend, Some(DecodeBackend::Vaapi));
        assert!(!evidence.fallback);
        assert!(evidence.keyframe_decode_us > 0);
        assert_eq!(evidence.va, decoder.timings());
        assert!(evidence.va.open_us > 0 && evidence.va.submit_us > 0);
        assert_eq!(evidence.codec, Some(MediaCodec::H264));
        assert_eq!(evidence.last_open_failure, None);
        let submitted = evidence;
        let inter = h264_packet(Some(stream.clone()), 200_000, false, P_B64);
        let (pics, _) = decoder
            .push_observed(&inter, |_, _| true, &mut evidence)
            .expect("p-frame");
        assert_eq!(evidence, submitted);
        assert_eq!(pics.len(), 2);
        assert!(pics[0].is_keyframe);
        assert_eq!(pics[0].luma.pts_us, 100_000);
        assert_eq!(pics[0].luma.y, vec![20; 32 * 32]);
        assert_eq!(pics[0].chroma, Some([vec![20; 16 * 16], vec![20; 16 * 16]]));
        assert!(!pics[1].is_keyframe);
        assert_eq!(pics[1].luma.pts_us, 200_000);
        assert_eq!(pics[1].luma.y, vec![30; 32 * 32]);
        assert_eq!(pics[1].chroma, Some([vec![30; 16 * 16], vec![30; 16 * 16]]));
        assert!(Arc::ptr_eq(
            &pics[0].luma.generation,
            &pics[1].luma.generation
        ));

        // Second IDR on the same VideoStream also includes parameter sets.
        let pics2 = decoder
            .push_pictures(&h264_packet(Some(stream), 300_000, true, IDR_B64))
            .expect("second idr");
        assert_eq!(pics2.len(), 1);
        assert!(pics2[0].is_keyframe);

        let calls = log.lock().expect("calls");
        assert_eq!(calls.len(), 3);
        assert_eq!(calls[0].1, 0);
        assert_eq!(
            calls[0].0.windows(4).filter(|w| *w == [0, 0, 0, 1]).count(),
            3
        );
        assert_eq!(calls[1].1, 1);
        assert_eq!(
            calls[1].0.windows(4).filter(|w| *w == [0, 0, 0, 1]).count(),
            1
        );
        assert_eq!(calls[2].1, 2);
        assert_eq!(
            calls[2].0.windows(4).filter(|w| *w == [0, 0, 0, 1]).count(),
            3
        );
    }

    // @REQ-ING-003
    #[test]
    fn hardware_init_failure_logs_and_falls_back_to_cpu_without_losing_keyframe() {
        fn open_fail(_codec: MediaCodec) -> Result<Box<dyn HardwareCodec>, String> {
            Err("no render node".to_owned())
        }
        let stream = h264_stream();
        let mut decoder = VideoDecoder::with_opener(DecodeBackend::Vaapi, open_fail);
        let pics = decoder
            .push_pictures(&h264_packet(Some(stream.clone()), 500_000, true, IDR_B64))
            .expect("fallback decode");
        assert_eq!(decoder.active_backend(), DecodeBackend::Cpu);
        assert!(decoder.is_fallback());
        assert_eq!(pics.len(), 1);
        assert!(pics[0].is_keyframe);
        assert_eq!((pics[0].luma.stride, pics[0].luma.height), (32, 32));
        let p_pics = decoder
            .push_pictures(&h264_packet(Some(stream), 600_000, false, P_B64))
            .expect("cpu p-frame after fallback");
        assert_eq!(p_pics.len(), 1);
        assert!(!p_pics[0].is_keyframe);
        let fresh = decoder.after_loss(None);
        assert_eq!(fresh.active_backend(), DecodeBackend::Vaapi);
        assert!(!fresh.is_fallback());
    }

    // @REQ-ING-003
    #[test]
    fn open_diagnostics_accept_only_known_unambiguous_driver_stages() {
        use VaOpenStage::*;
        let prefix = "find a render node that decodes H264: ";
        let cause = |detail: &str| {
            format!("{prefix}no DRM render node qualifies (/dev/dri/renderD128: {detail})")
        };
        let stage = |detail: &str| VaOpenStage::classify(MediaCodec::H264, &cause(detail));
        assert_eq!(
            stage("driver exposes no H264 decode entrypoint"),
            NoDecodeEntrypoint
        );
        assert_eq!(stage("query VA profiles: failed"), ProfileQuery);
        assert_eq!(stage("call to vaInitialize failed: driver"), Display);
        assert_eq!(stage("vaGetDisplayDRM returned NULL"), Display);
        assert_eq!(stage("cannot open DRM device: denied"), DeviceAccess);
        assert_eq!(stage("libva could not be loaded: missing"), Library);
        assert_eq!(stage("driver exposes no H265 decode entrypoint"), Unknown);
        assert_eq!(
            stage("driver exposes no H264 decode entrypoint; /dev/dri/renderD129: denied"),
            Unknown
        );
        assert_eq!(
            stage(
                "cannot open DRM device: denied; /dev/dri/renderD129: driver exposes no H264 decode entrypoint"
            ),
            Unknown
        );
        assert_eq!(stage("unknown failure"), Unknown);
        assert_eq!(
            VaOpenStage::classify(MediaCodec::H264, UNSUPPORTED_PLATFORM),
            Platform
        );
        let invalid = cause("query VA profiles: failed").replace("renderD128", "renderDinvalid");
        assert_eq!(VaOpenStage::classify(MediaCodec::H264, &invalid), Unknown);
        assert_eq!(VaOpenStage::classify(MediaCodec::H264, prefix), Unknown);
        let missing = format!("{prefix}no DRM render node under /dev/dri/renderD*");
        assert_eq!(
            VaOpenStage::classify(MediaCodec::H264, &missing),
            NoRenderNode
        );
        assert_eq!(VaOpenStage::classify(MediaCodec::H265, &missing), Unknown);
    }

    // @REQ-ING-003
    #[test]
    fn failed_hevc_open_does_not_relabel_a_previous_avc_keyframe() {
        let mut evidence = DecodeEvidence::default();
        let packet = h264_packet(Some(h264_stream()), 0, true, IDR_B64);
        VideoDecoder::new(DecodeBackend::Cpu)
            .push_observed(&packet, |_, _| true, &mut evidence)
            .expect("cpu");
        assert_eq!(evidence.codec, Some(MediaCodec::H264));
        assert_eq!(evidence.last_open_failure, None);
        let mut broken = packet;
        let stream = Arc::make_mut(broken.video.as_mut().expect("stream"));
        stream.descriptor.codec = MediaCodec::H265;
        broken.codec = MediaCodec::H265;
        let mut decoder = VideoDecoder::with_opener(DecodeBackend::Vaapi, |_| {
            Err("find a render node that decodes H265: no DRM render node qualifies (/dev/dri/renderD129: driver exposes no H265 decode entrypoint)".into())
        });
        assert!(
            decoder
                .push_observed(&broken, |_, _| true, &mut evidence)
                .is_err()
        );
        assert_eq!(evidence.codec, Some(MediaCodec::H264));
        assert_eq!(
            evidence.last_open_failure,
            Some(VaOpenFailure {
                codec: MediaCodec::H265,
                stage: VaOpenStage::NoDecodeEntrypoint
            })
        );
    }

    // @REQ-ING-003
    #[test]
    fn failed_open_then_loss_and_skipped_inter_keep_the_cpu_snapshot() {
        let stream = h264_stream();
        let mut decoder =
            VideoDecoder::with_opener(DecodeBackend::Vaapi, |_| Err("driver detail".into()));
        let mut evidence = DecodeEvidence::default();
        let key = h264_packet(Some(stream.clone()), 0, true, IDR_B64);
        let inter = h264_packet(Some(stream.clone()), 1, false, P_B64);
        let (pics, _) = decoder
            .push_observed(&key, |_, _| true, &mut evidence)
            .expect("cpu");
        assert_eq!(pics.len(), 1);
        assert_eq!(evidence.backend, Some(DecodeBackend::Cpu));
        assert!(evidence.fallback && evidence.keyframe_decode_us > 0);
        assert_eq!(evidence.fallbacks, 1);
        assert_eq!(evidence.reuses, 0);
        assert_eq!(evidence.last_failure, VaFailure::VaapiOpen);
        assert!(evidence.va.open_us > 0);
        assert_eq!(evidence.va.submit_us, 0);
        assert_eq!(evidence.codec, Some(MediaCodec::H264));
        assert_eq!(
            evidence.last_open_failure,
            Some(VaOpenFailure {
                codec: MediaCodec::H264,
                stage: VaOpenStage::Unknown
            })
        );
        let cpu = evidence;
        decoder = decoder.after_loss(Some(&stream));
        assert_eq!(decoder.active_backend(), DecodeBackend::Vaapi);
        assert!(
            decoder
                .push_observed(&inter, |_, _| true, &mut evidence)
                .expect("skip")
                .0
                .is_empty()
        );
        assert_eq!(evidence, cpu);
        decoder
            .push_observed(&key, |_, _| false, &mut evidence)
            .expect("retry");
        decoder
            .push_observed(&key, |_, _| false, &mut evidence)
            .expect("still cpu");
        assert_eq!(evidence.fallbacks, 2);
        assert_eq!(evidence.va, VaTimings::default());
        assert_eq!(evidence.last_failure, VaFailure::VaapiOpen);
        assert!(evidence.fallback);
        // Even an invalid CPU payload must not conceal the open failure.
        let mut bad = key;
        bad.payload = Default::default();
        assert!(
            decoder
                .after_loss(None)
                .push_observed(&bad, |_, _| true, &mut evidence)
                .is_err()
        );
        assert_eq!(evidence.fallbacks, 3);
        assert_eq!(evidence.va, VaTimings::default());
    }

    // @REQ-ING-003 @REQ-SEC-009
    #[test]
    fn hardware_runtime_error_and_bad_dimensions_clear_references() {
        fn open_bad(_codec: MediaCodec) -> Result<Box<dyn HardwareCodec>, String> {
            let log = Arc::new(Mutex::new(Vec::new()));
            Ok(Box::new(MockCodec {
                log,
                script: VecDeque::from([
                    Ok(vec![RawNv12::resident(
                        0,
                        64,
                        32,
                        vec![0; 64 * 32 + 64 * 16],
                    )]),
                    Err("device hung".to_owned()),
                ]),
            }))
        }
        let stream = h264_stream();
        let mut decoder = VideoDecoder::with_opener(DecodeBackend::Vaapi, open_bad);
        assert!(
            decoder
                .push_pictures(&h264_packet(Some(stream.clone()), 0, true, IDR_B64))
                .is_err()
        );
        // Session cleared on dimension mismatch; subsequent P-frame must wait for a keyframe.
        assert!(
            decoder
                .push_pictures(&h264_packet(Some(stream.clone()), 1, false, P_B64))
                .expect("wait for sync")
                .is_empty()
        );
        // Next keyframe hits runtime error and also clears session.
        assert!(
            decoder
                .push_pictures(&h264_packet(Some(stream), 2, true, IDR_B64))
                .is_err()
        );
        assert!(decoder.hw.is_none());
    }

    // @REQ-ING-003
    #[test]
    fn default_vaapi_opener_falls_back_cleanly_when_driver_absent() {
        let stream = h264_stream();
        let mut decoder = VideoDecoder::new(DecodeBackend::Vaapi);
        let pics = decoder
            .push_pictures(&h264_packet(Some(stream), 0, true, IDR_B64))
            .expect("decode");
        assert_eq!(pics.len(), 1);
        assert!(pics[0].is_keyframe);

        let aac_err = open_vaapi(MediaCodec::Aac)
            .err()
            .expect("unsupported codec must fail");
        assert!(aac_err.contains("unsupported VA-API codec"), "{aac_err}");
        for codec in [MediaCodec::H264, MediaCodec::H265] {
            if let Err(err) = open_vaapi(codec) {
                assert!(!err.contains("unsupported VA-API codec"), "{err}");
            }
        }
    }

    // @REQ-ING-003
    #[test]
    fn worker_handle_runs_decode_errors_and_joins_on_drop() {
        use std::sync::atomic::{AtomicBool, Ordering};

        let init_err = spawn_worker(|| Err("driver missing".to_owned()))
            .err()
            .expect("init error");
        assert_eq!(init_err, "driver missing");

        let panic_err = spawn_worker(|| -> Result<DecodeFn, String> {
            panic!("simulated init panic");
        })
        .err()
        .expect("panic error");
        assert_eq!(panic_err, "VA-API worker failed to initialize");

        struct Guard(Arc<AtomicBool>);
        impl Drop for Guard {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Release);
            }
        }
        let dropped = Arc::new(AtomicBool::new(false));
        let guard_flag = dropped.clone();
        let mut handle = spawn_worker(move || {
            let guard = Guard(guard_flag);
            Ok(Box::new(move |command| {
                let Command::Submit(au, ts) = command else {
                    panic!("unexpected reset")
                };
                let _ = &guard;
                if au.is_empty() {
                    return Err("empty au".to_owned());
                }
                Ok(vec![RawNv12::resident(ts, 2, 2, vec![1; 6])])
            }))
        })
        .expect("worker handle");

        let frames = handle.decode(&[0, 0, 0, 1], 77).expect("ok frame");
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].timestamp, 77);
        assert_eq!(handle.decode(&[], 78).err().as_deref(), Some("empty au"));
        drop(handle);
        assert!(dropped.load(Ordering::Acquire));
    }
    // @REQ-ING-002 @REQ-ING-003
    #[test]
    fn loss_reuses_only_the_same_stream_worker_after_flushing_references() {
        fn open(_: MediaCodec) -> Result<Box<dyn HardwareCodec>, String> {
            spawn_worker(|| {
                let mut fresh = true;
                let mut value = 10;
                Ok(Box::new(move |command| match command {
                    Command::Reset => {
                        fresh = true;
                        value += 1;
                        Ok(Vec::new())
                    }
                    Command::Submit(_, ts) if fresh => {
                        fresh = false;
                        Ok(vec![RawNv12::resident(ts, 32, 32, vec![value; 1536])])
                    }
                    Command::Submit(..) => Ok(Vec::new()), // deferred in DPB
                }))
            })
        }
        let mut decoder = VideoDecoder::with_opener(DecodeBackend::Vaapi, open);
        let stream = h264_stream();
        let idr = |pts| h264_packet(Some(stream.clone()), pts, true, IDR_B64);
        let inter = h264_packet(Some(stream.clone()), 1, false, P_B64);
        let first = decoder.push_pictures(&idr(0)).expect("first");
        assert_eq!(first[0].luma.y[0], 10);
        let cold = decoder.timings();
        assert!(cold.open_us > 0 && cold.submit_us > 0 && cold.output_us > 0);
        assert_eq!(cold.reset_us, 0);
        assert!(decoder.push_pictures(&inter).expect("queued").is_empty());
        decoder = decoder.after_loss(Some(&stream));
        assert!(decoder.push_pictures(&inter).expect("skip").is_empty());
        assert_eq!(decoder.timings(), VaTimings::default());
        decoder = decoder.after_loss(Some(&stream));
        let mut evidence = DecodeEvidence::default();
        let (second, _) = decoder
            .push_observed(&idr(2), |_, _| true, &mut evidence)
            .expect("second");
        assert_eq!(evidence.reuses, 1);
        assert_eq!(evidence.fallbacks, 0);
        assert_eq!(evidence.last_failure, VaFailure::None);
        assert_eq!((second[0].luma.y[0], second[0].luma.pts_us), (11, 2));
        assert!(!Arc::ptr_eq(
            &first[0].luma.generation,
            &second[0].luma.generation
        ));
        let warm = decoder.timings();
        assert_eq!(warm.open_us, 0);
        assert!(warm.reset_us > 0 && warm.submit_us > 0 && warm.output_us > 0);
        assert!(decoder.hw.as_ref().expect("hw").pending.is_empty());
        decoder = decoder.after_loss(Some(&stream));
        let other = h264_packet(Some(h264_stream()), 3, true, IDR_B64);
        let (third, _) = decoder
            .push_observed(&other, |_, _| true, &mut evidence)
            .expect("other source");
        assert_eq!(evidence.reuses, 1);
        assert_eq!(third[0].luma.y[0], 10);
        assert_eq!(decoder.timings().reset_us, 0);
        assert!(decoder.timings().open_us > 0);
        // A stream switch before the next keyframe also invalidates a parked worker.
        decoder = decoder
            .after_loss(other.video.as_ref())
            .after_loss(Some(&stream));
        assert!(decoder.warm.is_none());
    }

    // @REQ-ING-003
    #[test]
    fn failed_reset_discards_the_worker_before_reopening() {
        fn open(_: MediaCodec) -> Result<Box<dyn HardwareCodec>, String> {
            spawn_worker(|| {
                let mut used = false;
                Ok(Box::new(move |command| match command {
                    Command::Reset => Err("failed flush".into()),
                    Command::Submit(_, ts) => {
                        assert!(!used);
                        used = true;
                        Ok(vec![RawNv12::resident(ts, 32, 32, vec![9; 1536])])
                    }
                }))
            })
        }
        let mut decoder = VideoDecoder::with_opener(DecodeBackend::Vaapi, open);
        let packet = h264_packet(Some(h264_stream()), 0, true, IDR_B64);
        assert_eq!(decoder.push_pictures(&packet).expect("initial").len(), 1);
        decoder = decoder.after_loss(packet.video.as_ref());
        let mut evidence = DecodeEvidence::default();
        assert_eq!(
            decoder
                .push_observed(&packet, |_, _| true, &mut evidence)
                .expect("reopened")
                .0
                .len(),
            1
        );
        assert_eq!(evidence.reuses, 0);
        assert_eq!(evidence.last_failure, VaFailure::VaapiReset);
        assert!(decoder.timings().reset_us > 0 && decoder.timings().open_us > 0);
    }
}
