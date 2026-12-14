//! Zero-copy encoded media packet representation and bounded reusable frame pool.

use std::sync::{Arc, Mutex};

use bytes::Bytes;
use corvette_domain::{CameraId, StreamRole};
use serde::{Deserialize, Serialize};

use crate::MediaError;

/// Compressed media codec identifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MediaCodec {
    /// H.264 / AVC video.
    H264,
    /// H.265 / HEVC video.
    H265,
    /// AAC audio.
    Aac,
    /// G.711 mu-law PCM audio.
    Pcmu,
    /// Opus audio.
    Opus,
}

/// Immutable compressed media packet shared across recording, restreaming, and live viewers via `Arc`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncodedPacket {
    /// Source camera identifier.
    pub camera_id: CameraId,
    /// Source stream role.
    pub role: StreamRole,
    /// Elementary stream codec.
    pub codec: MediaCodec,
    /// Presentation timestamp in microseconds.
    pub pts_us: i64,
    /// Decoding timestamp in microseconds.
    pub dts_us: i64,
    /// Whether this packet is an IDR/keyframe boundary.
    pub is_keyframe: bool,
    /// Compressed NAL/audio payload.
    pub payload: Bytes,
}

/// Fixed-capacity bounded arena of reusable decoded frame buffers.
#[derive(Debug, Clone)]
pub struct FramePool {
    inner: Arc<Mutex<FramePoolState>>,
}

#[derive(Debug)]
struct FramePoolState {
    free: Vec<Vec<u8>>,
    allocated: usize,
    max_buffers: usize,
    buffer_size: usize,
}

/// Reusable frame buffer automatically returned to its [`FramePool`] on drop.
#[derive(Debug)]
pub struct PooledFrame {
    buffer: Option<Vec<u8>>,
    pool: Arc<Mutex<FramePoolState>>,
}

impl FramePool {
    /// Creates a bounded [`FramePool`] holding at most `max_buffers` buffers of `buffer_size` bytes.
    pub fn new(max_buffers: usize, buffer_size: usize) -> Result<Self, MediaError> {
        if max_buffers == 0 || buffer_size == 0 {
            return Err(MediaError::InvalidCapacity(
                "max_buffers and buffer_size must be > 0".to_owned(),
            ));
        }
        Ok(Self {
            inner: Arc::new(Mutex::new(FramePoolState {
                free: Vec::with_capacity(max_buffers),
                allocated: 0,
                max_buffers,
                buffer_size,
            })),
        })
    }

    /// Acquires a zeroed/reused frame buffer if below `max_buffers`, returning `None` under backpressure.
    #[must_use]
    pub fn acquire(&self) -> Option<PooledFrame> {
        let mut state = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let buffer = if let Some(buf) = state.free.pop() {
            buf
        } else if state.allocated < state.max_buffers {
            state.allocated += 1;
            vec![0u8; state.buffer_size]
        } else {
            return None;
        };

        Some(PooledFrame {
            buffer: Some(buffer),
            pool: Arc::clone(&self.inner),
        })
    }

    /// Total buffers allocated so far (capped at `max_buffers`).
    #[must_use]
    pub fn allocated_count(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .allocated
    }

    /// Number of idle buffers currently available for immediate reuse.
    #[must_use]
    pub fn available_count(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .free
            .len()
    }
}

impl PooledFrame {
    /// Mutable slice view over the pooled frame buffer.
    #[must_use]
    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        self.buffer.as_deref_mut().unwrap_or(&mut [])
    }

    /// Immutable slice view over the pooled frame buffer.
    #[must_use]
    pub fn as_slice(&self) -> &[u8] {
        self.buffer.as_deref().unwrap_or(&[])
    }
}

impl Drop for PooledFrame {
    fn drop(&mut self) {
        if let Some(buf) = self.buffer.take() {
            let mut state = self
                .pool
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.free.push(buf);
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;

    // @REQ-FND-003
    #[test]
    fn frame_pool_validates_bounds_and_recycles_buffers_on_drop() {
        assert!(FramePool::new(0, 64).is_err());
        assert!(FramePool::new(2, 0).is_err());

        let pool = FramePool::new(2, 16).expect("valid pool");
        let mut f1 = pool.acquire().expect("first buffer");
        f1.as_mut_slice()[0] = 42;
        assert_eq!(f1.as_slice().len(), 16);
        assert_eq!(f1.as_slice()[0], 42);

        let f2 = pool.acquire().expect("second buffer");
        assert!(pool.acquire().is_none());
        assert_eq!(pool.allocated_count(), 2);
        assert_eq!(pool.available_count(), 0);

        drop(f1);
        assert_eq!(pool.available_count(), 1);
        let f3 = pool.acquire().expect("reused buffer");
        assert_eq!(f3.as_slice().len(), 16);
        assert_eq!(pool.allocated_count(), 2);
        drop(f2);
        drop(f3);
        assert_eq!(pool.available_count(), 2);
    }
}
