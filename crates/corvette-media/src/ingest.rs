//! Native Rust RTSP/RTP (`retina`) and offline stream ingestion into [`PacketBus`].

use std::sync::Arc;
use std::time::SystemTime;

use bytes::Bytes;
use corvette_domain::{CameraId, StreamRole};
use corvette_security::{RedactedUrl, SsrfPolicy, validate_outbound_host};
use futures_core::Stream;
use retina::client::{Credentials, Session, SessionOptions, SetupOptions};
use retina::codec::{CodecItem, FrameFormat, ParametersRef, VideoFrame, VideoParametersCodec};
use tokio_util::sync::CancellationToken;

use crate::{
    EncodedPacket, MAX_PACKET_PAYLOAD_BYTES, MediaCodec, MediaError, PacketBus, StreamDescriptor,
    VideoDimensions, VideoStream,
};

/// Summary of packets and bytes published during an ingestion run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct IngestStats {
    /// Total valid packets published to [`PacketBus`].
    pub packets_published: u64,
    /// Total compressed payload bytes published.
    pub bytes_ingested: u64,
}

impl IngestStats {
    fn publish(&mut self, bus: &PacketBus, packet: EncodedPacket) {
        self.bytes_ingested = self
            .bytes_ingested
            .saturating_add(packet.payload.len() as u64);
        self.packets_published = self.packets_published.saturating_add(1);
        bus.publish(Arc::new(packet));
    }
}

/// Configuration for native RTSP/RTP ingestion via `retina`.
#[derive(Debug, Clone)]
pub struct RtspIngestConfig {
    /// Camera identifier.
    pub camera_id: CameraId,
    /// Stream role (`detect`, `record`, `audio`, `live`).
    pub role: StreamRole,
    /// Redacted RTSP/RTSPS endpoint URL.
    pub url: RedactedUrl,
    /// Maximum permitted packet payload size in bytes.
    pub max_payload_bytes: usize,
}

/// Validates an incoming compressed packet against size and emptiness invariants.
pub fn validate_incoming_packet(
    _codec: MediaCodec,
    payload: &[u8],
    max_bytes: usize,
) -> Result<(), MediaError> {
    if payload.is_empty() {
        return Err(MediaError::InvalidPacket(
            "packet payload must not be empty".to_owned(),
        ));
    }
    if payload.len() > max_bytes {
        return Err(MediaError::InvalidPacket(format!(
            "packet payload {} bytes exceeds limit {} bytes",
            payload.len(),
            max_bytes
        )));
    }
    Ok(())
}

/// Validates an RTSP/RTSPS URL scheme and checks its host against [`SsrfPolicy::lan_camera`].
pub fn validate_rtsp_endpoint(url: &RedactedUrl) -> Result<url::Url, MediaError> {
    let parsed = url::Url::parse(url.expose_unredacted())
        .map_err(|e| MediaError::InvalidEndpoint(format!("invalid url: {e}")))?;
    if !matches!(parsed.scheme(), "rtsp" | "rtsps") {
        return Err(MediaError::InvalidEndpoint(format!(
            "unsupported scheme '{}' (expected rtsp or rtsps)",
            parsed.scheme()
        )));
    }
    let host = parsed
        .host_str()
        .ok_or_else(|| MediaError::InvalidEndpoint("missing RTSP host".to_owned()))?;
    validate_outbound_host(host, SsrfPolicy::lan_camera())
        .map_err(|e| MediaError::InvalidEndpoint(e.to_string()))?;
    Ok(parsed)
}

/// Extracts optional `retina` credentials from a validated RTSP URL without logging secrets.
#[must_use]
pub fn extract_retina_credentials(url: &url::Url) -> Option<Credentials> {
    if url.username().is_empty() && url.password().is_none() {
        return None;
    }
    Some(Credentials {
        username: url.username().to_owned(),
        password: url.password().unwrap_or_default().to_owned(),
    })
}

/// Deterministic offline stream source publishing pre-framed packets into [`PacketBus`].
#[derive(Debug, Clone)]
pub struct FileStreamSource {
    max_payload_bytes: usize,
    packets: Vec<EncodedPacket>,
}

impl FileStreamSource {
    /// Creates a [`FileStreamSource`] enforcing `max_payload_bytes`.
    #[must_use]
    pub fn new(packets: Vec<EncodedPacket>, max_payload_bytes: usize) -> Self {
        Self {
            max_payload_bytes,
            packets,
        }
    }

    /// Validates and publishes every packet onto `bus`, rejecting malformed/oversized frames.
    pub fn pump_into(&self, bus: &PacketBus) -> Result<IngestStats, MediaError> {
        let mut stats = IngestStats::default();
        for pkt in &self.packets {
            validate_incoming_packet(pkt.codec, &pkt.payload, self.max_payload_bytes)?;
            stats.publish(bus, pkt.clone());
        }
        Ok(stats)
    }
}

/// Connects to an RTSP/RTSPS camera via `retina` and publishes demuxed frames to `bus` until cancelled.
pub async fn run_rtsp_ingest(
    cfg: RtspIngestConfig,
    bus: Arc<PacketBus>,
    cancel: CancellationToken,
) -> Result<IngestStats, MediaError> {
    if bus.camera_id() != &cfg.camera_id {
        return Err(MediaError::InvalidEndpoint(
            "camera does not match packet bus".into(),
        ));
    }
    let parsed = validate_rtsp_endpoint(&cfg.url)?;
    let session = describe_rtsp_session(pin_camera_host(parsed).await?).await?;
    run_video_session(session, cfg.role, cfg.max_payload_bytes, &bus, &cancel).await
}

/// Set up the video track of an already described session and publish its frames.
/// Use `run_rtsp_ingest` for configured URLs so the endpoint policy runs before connection.
pub async fn run_video_session(
    mut session: Session<retina::client::Described>,
    role: StreamRole,
    max_payload_bytes: usize,
    bus: &PacketBus,
    cancel: &CancellationToken,
) -> Result<IngestStats, MediaError> {
    let video_idx = setup_video_stream(&mut session).await?;
    if bus.wants_audio() {
        setup_audio(&mut session, bus).await?;
    }
    let mut demuxed = play_and_demux(session).await?;
    let mut stats = IngestStats::default();
    let mut video = VideoMapper::default();
    let max_bytes = effective_max_bytes(max_payload_bytes);
    let mut recovering = false;
    while let Some(item) = next_or_cancel(&mut demuxed, cancel).await {
        let item = match item {
            Ok(item) => item,
            Err(e) if discarded_avc_unit(demuxed.streams()[video_idx].encoding_name(), &e) => {
                recovering = true;
                continue;
            }
            Err(e) => return Err(MediaError::IngestIo(e.to_string())),
        };
        let packet = match item {
            CodecItem::VideoFrame(frame) => video.packet(
                &demuxed.streams()[frame.stream_id()],
                frame,
                bus.camera_id(),
                role,
                max_bytes,
            )?,
            CodecItem::AudioFrame(frame) => {
                validate_incoming_packet(MediaCodec::Aac, frame.data(), max_bytes)?;
                let ts = frame.timestamp();
                let pts_us = relative_us(ts, i64::from(ts.start()))?;
                EncodedPacket {
                    camera_id: bus.camera_id().clone(),
                    role: StreamRole::Audio,
                    codec: MediaCodec::Aac,
                    video: None,
                    pts_us,
                    dts_us: pts_us,
                    is_keyframe: true,
                    payload: Bytes::copy_from_slice(frame.data()),
                }
            }
            _ => continue,
        };
        // Still validate timestamps and track parameter changes while waiting.
        // Neither audio nor dependent pictures can refresh the video watchdog.
        if recovering {
            if !matches!((&packet.video, packet.is_keyframe), (Some(_), true)) {
                continue;
            }
            recovering = false;
        }
        stats.publish(bus, packet);
    }
    Ok(stats)
}

// Retina 0.4.22 discards the in-progress H.264 access unit on a scanner
// push error and permits another poll. Its public Error is opaque. Match
// only this diagnostic, never log its context, and fail closed on changes.
fn discarded_avc_unit(encoding: &str, error: &retina::Error) -> bool {
    encoding == "h264" && error.to_string().starts_with("invalid sequence 00 00 00 ")
}

async fn next_or_cancel(
    demuxed: &mut retina::client::Demuxed,
    cancel: &CancellationToken,
) -> Option<Result<CodecItem, retina::Error>> {
    tokio::select! {
        () = cancel.cancelled() => None,
        item = futures_util_next(demuxed) => item,
    }
}

fn effective_max_bytes(configured: usize) -> usize {
    if configured == 0 {
        MAX_PACKET_PAYLOAD_BYTES
    } else {
        configured
    }
}

// Validate the resolved destination and use that exact address for the connection.
// Retina would otherwise resolve the name again, after validation.
async fn pin_camera_host(mut url: url::Url) -> Result<url::Url, MediaError> {
    let blocked = || MediaError::InvalidEndpoint("no permitted RTSP camera address".into());
    let addr = tokio::net::lookup_host((
        url.host_str().ok_or_else(blocked)?.trim_matches(['[', ']']),
        url.port().unwrap_or(554),
    ))
    .await
    .map_err(|_| MediaError::IngestIo("camera name lookup failed".into()))?
    .find(|addr| corvette_security::validate_ip(addr.ip(), SsrfPolicy::lan_camera()).is_ok())
    .ok_or_else(blocked)?;
    url.set_ip_host(addr.ip()).map_err(|_| blocked())?;
    Ok(url)
}

async fn describe_rtsp_session(
    mut parsed: url::Url,
) -> Result<Session<retina::client::Described>, MediaError> {
    let creds = extract_retina_credentials(&parsed);
    let malformed = |_| MediaError::InvalidEndpoint("invalid RTSP URL".into());
    parsed.set_password(None).map_err(malformed)?;
    parsed.set_username("").map_err(malformed)?;
    let session_group = Arc::new(retina::client::SessionGroup::default());
    let options = SessionOptions::default()
        .creds(creds)
        .session_group(session_group);
    Session::describe(parsed, options)
        .await
        .map_err(|e| MediaError::IngestIo(format!("RTSP DESCRIBE failed: {e}")))
}

async fn setup_video_stream(
    session: &mut Session<retina::client::Described>,
) -> Result<usize, MediaError> {
    let Some(video_idx) = session.streams().iter().position(|s| s.media() == "video") else {
        return Err(MediaError::MalformedStream("no video track in SDP".into()));
    };
    setup_track(session, video_idx).await?;
    Ok(video_idx)
}

async fn setup_audio(
    session: &mut Session<retina::client::Described>,
    bus: &PacketBus,
) -> Result<(), MediaError> {
    let selected = session.streams().iter().enumerate().find_map(|(idx, s)| {
        let ParametersRef::Audio(params) = s.parameters()? else {
            return None;
        };
        let entry = params.mp4_sample_entry().build().ok()?;
        Some((
            idx,
            crate::fmp4::Aac {
                entry,
                timescale: params.clock_rate(),
                frame_ticks: params.frame_length()?.get(),
            },
        ))
    });
    if let Some((idx, track)) = selected {
        setup_track(session, idx).await?;
        let _ = bus.audio.set(track);
    }
    Ok(())
}

async fn setup_track(
    session: &mut Session<retina::client::Described>,
    index: usize,
) -> Result<(), MediaError> {
    session
        .setup(
            index,
            SetupOptions::default().frame_format(FrameFormat::MP4),
        )
        .await
        .map_err(|e| MediaError::IngestIo(format!("RTSP SETUP failed: {e}")))
}

async fn play_and_demux(
    session: Session<retina::client::Described>,
) -> Result<retina::client::Demuxed, MediaError> {
    session
        .play(retina::client::PlayOptions::default())
        .await
        .map_err(|e| MediaError::IngestIo(format!("RTSP PLAY failed: {e}")))?
        .demuxed()
        .map_err(|e| MediaError::IngestIo(format!("RTSP demux init failed: {e}")))
}

async fn futures_util_next(
    demuxed: &mut retina::client::Demuxed,
) -> Option<Result<CodecItem, retina::Error>> {
    std::future::poll_fn(|cx| std::pin::Pin::new(&mut *demuxed).poll_next(cx)).await
}

fn video_stream(
    stream: &retina::client::Stream,
    start_unix_us: i64,
) -> Result<VideoStream, MediaError> {
    let Some(ParametersRef::Video(params)) = stream.parameters() else {
        return Err(MediaError::MalformedStream(
            "missing video parameters".into(),
        ));
    };
    let codec = match params.codec_params() {
        VideoParametersCodec::H264 { .. } => MediaCodec::H264,
        VideoParametersCodec::H265 { .. } => MediaCodec::H265,
        _ => {
            return Err(MediaError::MalformedStream(
                "unsupported video codec".into(),
            ));
        }
    };
    let (width, height) = params.pixel_dimensions();
    Ok(VideoStream {
        start_unix_us,
        parameters: Some(params.codec_params().clone()),
        descriptor: StreamDescriptor {
            codec,
            dimensions: Some(VideoDimensions::new(width, height)?),
            clock_rate: stream.clock_rate_hz(),
            extradata: Bytes::copy_from_slice(params.extra_data()),
        },
    })
}

/// Retina already unwraps the 32-bit RTP clock. Scale the absolute difference
/// from the first picture, not a succession of rounded frame durations.
fn relative_us(timestamp: retina::Timestamp, origin: i64) -> Result<i64, MediaError> {
    let ticks = i128::from(timestamp.timestamp()) - i128::from(origin);
    crate::probe::ticks_to_us(ticks, timestamp.clock_rate().get())
        .map_err(|_| MediaError::MalformedStream("video timestamp out of range".into()))
}

#[derive(Default)]
struct VideoMapper {
    video: Option<Arc<VideoStream>>,
    first_ticks: i64,
    last_pts_us: i64,
}

impl VideoMapper {
    fn packet(
        &mut self,
        stream: &retina::client::Stream,
        frame: VideoFrame,
        camera_id: &CameraId,
        role: StreamRole,
        max_bytes: usize,
    ) -> Result<EncodedPacket, MediaError> {
        let timestamp = frame.timestamp();
        let video = self.parameters(stream, &frame)?;
        let pts_us = relative_us(timestamp, self.first_ticks)?;
        // RTP carries presentation time, not a separate DTS. Only accept
        // decode-order streams until the muxer supports composition offsets.
        if pts_us < self.last_pts_us {
            return Err(MediaError::MalformedStream(
                "reordered video timestamps are unsupported".into(),
            ));
        }
        self.last_pts_us = pts_us;
        validate_incoming_packet(video.descriptor.codec, frame.data(), max_bytes)?;
        Ok(EncodedPacket {
            camera_id: camera_id.clone(),
            role,
            codec: video.descriptor.codec,
            video: Some(video),
            pts_us,
            dts_us: pts_us,
            is_keyframe: frame.is_random_access_point(),
            payload: Bytes::from(frame.into_data()),
        })
    }

    fn parameters(
        &mut self,
        stream: &retina::client::Stream,
        frame: &VideoFrame,
    ) -> Result<Arc<VideoStream>, MediaError> {
        let start_unix_us = if let Some(current) = &self.video {
            if !frame.has_new_parameters() {
                return Ok(Arc::clone(current));
            }
            current.start_unix_us
        } else {
            self.first_ticks = frame.timestamp().timestamp();
            let received = SystemTime::from(frame.start_ctx().received_wall());
            received
                .duration_since(SystemTime::UNIX_EPOCH)
                .ok()
                .and_then(|d| i64::try_from(d.as_micros()).ok())
                .ok_or_else(|| MediaError::IngestIo("invalid receive time".into()))?
        };
        let video = Arc::new(video_stream(stream, start_unix_us)?);
        self.video = Some(Arc::clone(&video));
        Ok(video)
    }
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;
    use crate::BackpressurePolicy;

    // @REQ-SEC-007
    #[tokio::test]
    async fn resolves_and_pins_camera_addresses_before_connection() {
        for host in ["localhost", "127.0.0.1", "[::1]", "169.254.169.254"] {
            let url = url::Url::parse(&format!("rtsp://{host}/video")).expect("url");
            assert!(pin_camera_host(url).await.is_err());
        }
        let url = url::Url::parse("rtsp://192.168.2.1:8554/video").expect("url");
        assert_eq!(pin_camera_host(url.clone()).await.expect("allowed"), url);
    }

    // @REQ-ING-004
    #[test]
    fn rescales_unwrapped_ticks_from_the_first_frame_without_rounding_drift() {
        let rate = std::num::NonZeroU32::new(90_000).expect("rate");
        let origin = i64::from(u32::MAX);
        let time = |ticks| retina::Timestamp::new(ticks, rate, 0).expect("timestamp");
        assert_eq!(relative_us(time(origin + 3003), origin), Ok(33_366));
        assert_eq!(relative_us(time(origin + 3003 * 30), origin), Ok(1_001_000));
        assert!(relative_us(time(i64::MAX), origin).is_err());
    }

    // @REQ-ING-001 @REQ-SEC-007
    #[test]
    fn validates_rtsp_endpoints_credentials_and_packet_size_bounds() {
        let valid_url =
            RedactedUrl::parse("rtsp://admin:pass@192.168.1.50:554/stream1").expect("url");
        let parsed = validate_rtsp_endpoint(&valid_url).expect("valid rtsp");
        let creds = extract_retina_credentials(&parsed).expect("has creds");
        assert_eq!(creds.username, "admin");
        assert_eq!(creds.password, "pass");

        let anon_url = RedactedUrl::parse("rtsps://cam.local/live").expect("url");
        let anon_parsed = validate_rtsp_endpoint(&anon_url).expect("valid rtsps");
        assert!(extract_retina_credentials(&anon_parsed).is_none());

        let user_only_url = RedactedUrl::parse("rtsp://admin@192.168.1.50/live").expect("url");
        let user_only_parsed = validate_rtsp_endpoint(&user_only_url).expect("valid user-only");
        let user_only_creds = extract_retina_credentials(&user_only_parsed).expect("has username");
        assert_eq!(user_only_creds.username, "admin");
        assert_eq!(user_only_creds.password, "");

        let loopback = RedactedUrl::parse("rtsp://127.0.0.1/live").expect("url");
        assert!(validate_rtsp_endpoint(&loopback).is_err());

        let http_url = RedactedUrl::parse("http://192.168.1.50/stream").expect("url");
        assert!(matches!(
            validate_rtsp_endpoint(&http_url),
            Err(MediaError::InvalidEndpoint(_))
        ));

        let ssrf_url = RedactedUrl::parse("rtsp://169.254.169.254/latest").expect("url");
        assert!(matches!(
            validate_rtsp_endpoint(&ssrf_url),
            Err(MediaError::InvalidEndpoint(_))
        ));

        assert!(validate_incoming_packet(MediaCodec::H264, &[], 1024).is_err());
        assert!(validate_incoming_packet(MediaCodec::H264, &[1, 2, 3], 2).is_err());
        assert!(validate_incoming_packet(MediaCodec::H264, &[1, 2], 2).is_ok());
        assert_eq!(effective_max_bytes(0), MAX_PACKET_PAYLOAD_BYTES);
        assert_eq!(effective_max_bytes(512), 512);
    }

    // @REQ-ING-001 @REQ-SEC-007
    #[tokio::test]
    async fn run_rtsp_ingest_rejects_ssrf_endpoint_before_connecting() {
        let cam = CameraId::new("porch").expect("valid");
        let bus = Arc::new(PacketBus::new(cam.clone()));
        let cfg = RtspIngestConfig {
            camera_id: cam,
            role: StreamRole::Record,
            url: RedactedUrl::parse("rtsp://169.254.169.254/live").expect("url"),
            max_payload_bytes: 0,
        };
        let cancel = CancellationToken::new();
        let other = Arc::new(PacketBus::new(CameraId::new("other").expect("valid")));
        assert_eq!(
            run_rtsp_ingest(cfg.clone(), other, cancel.clone()).await,
            Err(MediaError::InvalidEndpoint(
                "camera does not match packet bus".into()
            ))
        );
        let err = run_rtsp_ingest(cfg, bus, cancel)
            .await
            .expect_err("ssrf rejected");
        assert!(matches!(err, MediaError::InvalidEndpoint(_)));
    }

    // @REQ-ING-001
    #[test]
    fn file_stream_source_publishes_valid_packets_and_rejects_oversized_frames() {
        let cam = CameraId::new("porch").expect("valid");
        let bus = PacketBus::new(cam.clone());
        let sub = bus
            .subscribe(8, BackpressurePolicy::DisconnectSlow)
            .expect("sub");

        let ok_src = FileStreamSource::new(
            vec![
                EncodedPacket {
                    video: None,
                    camera_id: cam.clone(),
                    role: StreamRole::Record,
                    codec: MediaCodec::H264,
                    pts_us: 0,
                    dts_us: 0,
                    is_keyframe: true,
                    payload: Bytes::from_static(b"idr"),
                },
                EncodedPacket {
                    video: None,
                    camera_id: cam.clone(),
                    role: StreamRole::Audio,
                    codec: MediaCodec::Aac,
                    pts_us: 20_000,
                    dts_us: 20_000,
                    is_keyframe: true,
                    payload: Bytes::from_static(b"aac"),
                },
            ],
            16,
        );
        let stats = ok_src.pump_into(&bus).expect("pumps");
        assert_eq!(stats.packets_published, 2);
        assert_eq!(stats.bytes_ingested, 6);
        assert!(sub.try_recv().is_some());
        assert!(sub.try_recv().is_some());

        let bad_src = FileStreamSource::new(
            vec![EncodedPacket {
                video: None,
                camera_id: cam,
                role: StreamRole::Record,
                codec: MediaCodec::H264,
                pts_us: 0,
                dts_us: 0,
                is_keyframe: true,
                payload: Bytes::from_static(b"oversized"),
            }],
            4,
        );
        assert!(matches!(
            bad_src.pump_into(&bus),
            Err(MediaError::InvalidPacket(_))
        ));
    }
}
