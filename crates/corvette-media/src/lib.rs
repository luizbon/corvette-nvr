//! Zero-copy encoded packet bus, bounded frame pool, and stream health watchdog.

pub mod packet;
pub mod packet_bus;
pub mod watchdog;

use thiserror::Error;

pub use packet::{EncodedPacket, FramePool, MediaCodec, PooledFrame};
pub use packet_bus::{BackpressurePolicy, PacketBus, PacketSubscription, PublishReport};
pub use watchdog::{StreamHealthSnapshot, StreamStatus, StreamStatusChange, StreamWatchdog};

/// Errors produced by media bus, frame pool, and stream watchdog operations.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum MediaError {
    /// Channel or pool capacity was zero or invalid.
    #[error("invalid capacity: {0}")]
    InvalidCapacity(String),
    /// Watchdog timeout configuration was invalid.
    #[error("invalid watchdog timeout: {0}")]
    InvalidTimeout(String),
}
