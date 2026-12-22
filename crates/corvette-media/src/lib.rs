//! Zero-copy encoded packet bus, probing, pure-Rust fMP4 muxing, RTSP/file ingest, and watchdog.

pub mod decode;
pub mod fmp4;
pub mod ingest;
pub mod live;
pub mod packet;
pub mod packet_bus;
pub mod probe;
pub mod watchdog;

use thiserror::Error;

pub use fmp4::{FragmentSample, build_init_segment, build_media_fragment, parse_top_level_boxes};
pub use ingest::{
    FileStreamSource, IngestStats, RtspIngestConfig, extract_retina_credentials, run_rtsp_ingest,
    validate_incoming_packet, validate_rtsp_endpoint,
};
pub use packet::{EncodedPacket, FramePool, MediaCodec, PooledFrame, VideoStream};
pub use packet_bus::{BackpressurePolicy, PacketBus, PacketSubscription, PublishReport};
pub use probe::{
    MAX_FRAME_DIMENSION, MAX_PACKET_PAYLOAD_BYTES, StreamDescriptor, TimestampAligner,
    VideoDimensions, probe_h264_sps, probe_sdp_video_track,
};
pub use retina::codec::VideoParametersCodec;
pub use watchdog::{StreamHealthSnapshot, StreamStatus, StreamStatusChange, StreamWatchdog};

/// Errors produced by media bus, probing, muxing, ingestion, and watchdog operations.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum MediaError {
    /// Channel or pool capacity was zero or invalid.
    #[error("invalid capacity: {0}")]
    InvalidCapacity(String),
    /// Watchdog timeout configuration was invalid.
    #[error("invalid watchdog timeout: {0}")]
    InvalidTimeout(String),
    /// Video dimensions were zero or exceeded `MAX_FRAME_DIMENSION`.
    #[error("invalid video dimensions: {0}")]
    InvalidDimensions(String),
    /// Bitstream, SDP, or container format parsing failed.
    #[error("malformed media stream: {0}")]
    MalformedStream(String),
    /// Stream endpoint failed URL, scheme, or SSRF validation.
    #[error("invalid stream endpoint: {0}")]
    InvalidEndpoint(String),
    /// Incoming packet was empty or exceeded configured payload size limits.
    #[error("invalid packet payload: {0}")]
    InvalidPacket(String),
    /// An RTP timestamp cannot be represented in decode order.
    #[error("invalid stream timestamp")]
    InvalidTimestamp,
    /// A playing session failed while reading or depacketizing the next item.
    #[error("RTSP demux failed")]
    Demux,
    /// Live RTSP session or I/O error.
    #[error("ingest i/o error: {0}")]
    IngestIo(String),
}
