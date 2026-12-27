//! Pre-capture GOP ring buffer, direct-to-disk fMP4 segmenter, SQLite WAL, and tiered retention.

pub mod clip;
pub mod db;
pub mod pre_capture;
pub mod recorder;
pub mod replay;
pub mod retention;
mod segment_file;
pub mod snapshot;

use corvette_media::MediaError;
use corvette_security::SecurityError;
use thiserror::Error;

pub use db::events;
pub use db::{NewRecordingSegment, RecordingSegment, StorageDb};
pub use pre_capture::GopRingBuffer;
pub use recorder::{RecorderConfig, SegmentLimits, SegmentRecorder};
pub use retention::{ReapReport, RetentionConfig, effective_retention_days, reap_segments};

/// Errors produced by recording storage, SQLite WAL indexing, and retention reaping.
#[derive(Debug, Error)]
pub enum StorageError {
    /// Invalid configuration or capacity parameter.
    #[error("invalid storage configuration: {0}")]
    InvalidConfig(String),
    /// Media framing or muxing error.
    #[error("media error: {0}")]
    Media(#[from] MediaError),
    /// Path confinement or security policy violation.
    #[error("security error: {0}")]
    Security(#[from] SecurityError),
    /// SQLite database error.
    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    /// Filesystem I/O error.
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
}
