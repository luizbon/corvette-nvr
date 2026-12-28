//! Direct-to-disk keyframe-aligned fMP4 segment recorder (zero `/tmp` remux copies).

use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;

use bytes::Bytes;
use corvette_domain::CameraId;
use corvette_media::{
    EncodedPacket, FragmentSample, MediaCodec, VideoDimensions, VideoStream, build_init_segment,
    build_media_fragment,
    fmp4::{sample_duration, ticks},
};

use crate::{NewRecordingSegment, StorageError, segment_file};

// The stream watchdog ends a session after ten silent seconds.
const LONGEST_FRAME_US: i64 = 10_000_000;

/// Whether the last recorded frame lasts until this packet. A dependent frame
/// always continues the same pictures; a keyframe may also follow a gap.
fn continuous(last_us: i64, packet: &EncodedPacket) -> bool {
    !packet.is_keyframe || packet.pts_us - last_us <= LONGEST_FRAME_US
}

/// Configuration for [`SegmentRecorder`].
#[derive(Debug, Clone)]
pub struct RecorderConfig {
    /// Camera identifier.
    pub camera_id: CameraId,
    /// Canonical root directory where recordings are written.
    pub recordings_root: PathBuf,
    /// Target segment duration in microseconds (e.g. `10_000_000` for 10s).
    pub segment_duration_us: i64,
    /// Primary video codec.
    pub codec: MediaCodec,
    /// Video frame dimensions.
    pub dimensions: VideoDimensions,
    /// MP4 track timescale (e.g. `90_000`).
    pub timescale: u32,
    /// Optional codec extradata (SPS/PPS).
    pub extradata: Bytes,
}

/// Hard per-recorder limits. The time ceiling is twice the target duration.
#[derive(Clone, Copy, Debug)]
pub struct SegmentLimits {
    /// Maximum sum of compressed packet payload sizes.
    pub max_bytes: usize,
    /// Independent limit for tiny packets and frozen timestamps.
    pub max_samples: usize,
}

impl Default for SegmentLimits {
    fn default() -> Self {
        Self {
            max_bytes: corvette_media::MAX_PACKET_PAYLOAD_BYTES,
            max_samples: 4096,
        }
    }
}

/// Keyframe-aligned fMP4 recorder. On I/O failure retry the same operation.
/// At a hard limit the next file continues without a keyframe. Its name says
/// so, because it can only be decoded after the files before it.
pub struct SegmentRecorder {
    cfg: RecorderConfig,
    limits: SegmentLimits,
    init_segment: Bytes,
    video: Option<Arc<VideoStream>>,
    sequence_number: u32,
    samples: Vec<FragmentSample>,
    buffered_bytes: usize,
    start_us: i64,
    last_us: i64,
    continues: bool,
    // Keep the published identity if syncing the directory fails.
    published: Option<NewRecordingSegment>,
}

impl SegmentRecorder {
    pub fn new(cfg: RecorderConfig) -> Result<Self, StorageError> {
        Self::with_limits(cfg, SegmentLimits::default())
    }

    pub fn with_limits(cfg: RecorderConfig, limits: SegmentLimits) -> Result<Self, StorageError> {
        if cfg.segment_duration_us <= 0 || [limits.max_bytes, limits.max_samples].contains(&0) {
            return Err(StorageError::InvalidConfig(
                "segment limits must be positive".into(),
            ));
        }
        let init_segment =
            build_init_segment(1, cfg.codec, cfg.dimensions, cfg.timescale, &cfg.extradata)?;
        fs::create_dir_all(&cfg.recordings_root)?;
        fs::create_dir_all(segment_file::camera_dir(
            &cfg.recordings_root,
            &cfg.camera_id,
        )?)?;
        Ok(Self {
            cfg,
            limits,
            init_segment,
            video: None,
            sequence_number: 1,
            samples: Vec::new(),
            buffered_bytes: 0,
            start_us: 0,
            last_us: 0,
            continues: false,
            published: None,
        })
    }

    // Never mux samples from different sessions or parameter sets together.
    fn select_video(
        &mut self,
        video: &Arc<VideoStream>,
    ) -> Result<Option<NewRecordingSegment>, StorageError> {
        if self
            .video
            .as_ref()
            .is_some_and(|old| Arc::ptr_eq(old, video))
        {
            return Ok(None);
        }
        let desc = &video.descriptor;
        let dimensions = desc
            .dimensions
            .ok_or_else(|| StorageError::InvalidConfig("missing video dimensions".into()))?;
        let init = build_init_segment(1, desc.codec, dimensions, desc.clock_rate, &desc.extradata)?;
        let rotated = self.flush()?;
        self.cfg.timescale = desc.clock_rate;
        self.init_segment = init;
        self.video = Some(Arc::clone(video));
        Ok(rotated)
    }

    fn validate(&self, packet: &EncodedPacket) -> Result<(), StorageError> {
        let codec = packet
            .video
            .as_ref()
            .map_or(self.cfg.codec, |v| v.descriptor.codec);
        if packet.codec != codec
            || packet.camera_id != self.cfg.camera_id
            || packet.dts_us != packet.pts_us
            || packet.pts_us < 0
        {
            return Err(StorageError::InvalidConfig(
                "incompatible codec, camera or decode timestamp".into(),
            ));
        }
        corvette_media::validate_incoming_packet(
            packet.codec,
            &packet.payload,
            self.limits.max_bytes,
        )?;
        Ok(())
    }

    /// Recording starts at a keyframe. After that, no frame is discarded.
    pub fn push_packet(
        &mut self,
        packet: &Arc<EncodedPacket>,
    ) -> Result<Option<NewRecordingSegment>, StorageError> {
        self.validate(packet)?;
        let mut rotated = match &packet.video {
            Some(video) => self.select_video(video)?,
            None if self.video.is_some() => {
                return Err(StorageError::InvalidConfig(
                    "missing RTSP video parameters".into(),
                ));
            }
            None => None,
        };
        let recording = !self.samples.is_empty();
        if recording {
            rotated = self.advance(packet)?;
        }
        if self.samples.is_empty() {
            if !packet.is_keyframe && !recording {
                return Ok(rotated);
            }
            self.start_us = packet.pts_us;
            self.continues = !packet.is_keyframe;
        }
        let duration = self.samples.last().map_or_else(
            || sample_duration(0, 33_333, self.cfg.timescale),
            |s| s.duration,
        );
        self.samples.push(FragmentSample {
            duration,
            is_keyframe: packet.is_keyframe,
            payload: packet.payload.clone(),
        });
        self.last_us = packet.pts_us;
        self.buffered_bytes += packet.payload.len();
        Ok(rotated)
    }

    fn advance(
        &mut self,
        packet: &EncodedPacket,
    ) -> Result<Option<NewRecordingSegment>, StorageError> {
        if packet.pts_us < self.last_us {
            return Err(StorageError::InvalidConfig(
                "backwards presentation time".into(),
            ));
        }
        if self.published.is_some() {
            return self.flush();
        }
        // The next frame also determines the last duration at a rotation.
        let duration = sample_duration(self.last_us, packet.pts_us, self.cfg.timescale);
        if continuous(self.last_us, packet)
            && let Some(previous) = self.samples.last_mut()
        {
            previous.duration = duration;
        }
        let elapsed = packet.pts_us - self.start_us;
        let at_target = packet.is_keyframe && elapsed >= self.cfg.segment_duration_us;
        if at_target
            || elapsed >= self.cfg.segment_duration_us.saturating_mul(2)
            || self.samples.len() == self.limits.max_samples
            || self.buffered_bytes.saturating_add(packet.payload.len()) > self.limits.max_bytes
        {
            return self.flush();
        }
        Ok(None)
    }

    /// Finalise an open segment. Samples and sequence survive a failed write.
    pub fn flush(&mut self) -> Result<Option<NewRecordingSegment>, StorageError> {
        let Some(last) = self.samples.last() else {
            return Ok(None);
        };
        if self.published.is_none() {
            let frag = build_media_fragment(
                self.sequence_number,
                1,
                ticks(self.start_us, self.cfg.timescale),
                &self.samples,
            )?;
            let origin = self.video.as_ref().map_or(0, |v| v.start_unix_us);
            let start = origin.saturating_add(self.start_us) / 1_000_000;
            let duration =
                (u64::from(last.duration) * 1_000_000).div_ceil(u64::from(self.cfg.timescale));
            let end_us = origin
                .saturating_add(self.last_us)
                .saturating_add(duration as i64);
            let end = end_us.saturating_add(999_999) / 1_000_000;
            self.published = Some(segment_file::publish(
                &self.cfg.recordings_root,
                &self.cfg.camera_id,
                (start, end),
                self.continues,
                |file| {
                    file.write_all(&self.init_segment)?;
                    file.write_all(&frag)
                },
            )?);
        }
        #[cfg(unix)]
        fs::File::open(segment_file::camera_dir(
            &self.cfg.recordings_root,
            &self.cfg.camera_id,
        )?)?
        .sync_all()?;
        self.sequence_number = self.sequence_number.saturating_add(1);
        self.samples.clear();
        self.buffered_bytes = 0;
        Ok(self.published.take())
    }
}
