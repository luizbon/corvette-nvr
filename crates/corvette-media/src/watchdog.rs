//! Per-camera stream health watchdog and connection quality scoring.

use std::time::{Duration, Instant};

use corvette_domain::{CameraId, StreamRole};
use serde::{Deserialize, Serialize};

use crate::MediaError;

/// Stream health status emitted over WS/MQTT diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StreamStatus {
    /// Stream is delivering packets within latency and quality budgets.
    Online,
    /// Stream is active but experiencing packet drops or recent reconnects.
    Degraded,
    /// No packets arrived within `stall_timeout`.
    Stalled,
    /// Stream exceeded `offline_timeout` and is disconnected/reconnecting.
    Offline,
}

/// Snapshot of stream health and connection quality metrics.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamHealthSnapshot {
    /// Camera identifier.
    pub camera_id: CameraId,
    /// Stream role (`detect`, `record`, `audio`, `live`).
    pub role: StreamRole,
    /// Current stream status.
    pub status: StreamStatus,
    /// Quality score in `0..=100`.
    pub quality_score: u8,
    /// Total packets received.
    pub packets_received: u64,
    /// Total dropped/gap packets observed.
    pub packets_dropped: u64,
    /// Total stream reconnects.
    pub reconnects: u32,
}

/// Status transition emitted whenever a stream changes [`StreamStatus`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamStatusChange {
    /// Camera identifier.
    pub camera_id: CameraId,
    /// Stream role.
    pub role: StreamRole,
    /// Previous status.
    pub previous: StreamStatus,
    /// New status.
    pub current: StreamStatus,
}

/// Deterministic monotonic watchdog monitoring stream packet deadlines and quality.
#[derive(Debug, Clone)]
pub struct StreamWatchdog {
    camera_id: CameraId,
    role: StreamRole,
    stall_timeout: Duration,
    offline_timeout: Duration,
    last_packet_at: Instant,
    status: StreamStatus,
    packets_received: u64,
    packets_dropped: u64,
    reconnects: u32,
}

impl StreamWatchdog {
    /// Creates a [`StreamWatchdog`] starting at `Online` from `now`.
    pub fn new(
        camera_id: CameraId,
        role: StreamRole,
        stall_timeout: Duration,
        offline_timeout: Duration,
        now: Instant,
    ) -> Result<Self, MediaError> {
        if stall_timeout.is_zero() {
            return Err(MediaError::InvalidTimeout(
                "stall_timeout must be > 0".to_owned(),
            ));
        }
        if offline_timeout < stall_timeout {
            return Err(MediaError::InvalidTimeout(
                "offline_timeout must be >= stall_timeout".to_owned(),
            ));
        }
        Ok(Self {
            camera_id,
            role,
            stall_timeout,
            offline_timeout,
            last_packet_at: now,
            status: StreamStatus::Online,
            packets_received: 0,
            packets_dropped: 0,
            reconnects: 0,
        })
    }

    /// Records a received packet and any observed sequence drop gap, returning a status change if any.
    pub fn record_packet(&mut self, now: Instant, dropped_gap: u64) -> Option<StreamStatusChange> {
        self.last_packet_at = now;
        self.packets_received = self.packets_received.saturating_add(1);
        self.packets_dropped = self.packets_dropped.saturating_add(dropped_gap);
        self.evaluate(now).1
    }

    /// Records a stream reconnection attempt.
    pub fn record_reconnect(&mut self, now: Instant) -> Option<StreamStatusChange> {
        self.reconnects = self.reconnects.saturating_add(1);
        self.evaluate(now).1
    }

    /// Evaluates current stream health at `now` and returns any status transition.
    pub fn evaluate(&mut self, now: Instant) -> (StreamHealthSnapshot, Option<StreamStatusChange>) {
        let elapsed = now.saturating_duration_since(self.last_packet_at);
        let (next_status, quality_score) = if elapsed >= self.offline_timeout {
            (StreamStatus::Offline, 0)
        } else if elapsed >= self.stall_timeout {
            (StreamStatus::Stalled, 20)
        } else {
            let score = self.compute_active_quality_score();
            let status = if score < 80 {
                StreamStatus::Degraded
            } else {
                StreamStatus::Online
            };
            (status, score)
        };

        let change = if next_status != self.status {
            let prev = self.status;
            self.status = next_status;
            Some(StreamStatusChange {
                camera_id: self.camera_id.clone(),
                role: self.role,
                previous: prev,
                current: next_status,
            })
        } else {
            None
        };

        let snapshot = StreamHealthSnapshot {
            camera_id: self.camera_id.clone(),
            role: self.role,
            status: self.status,
            quality_score,
            packets_received: self.packets_received,
            packets_dropped: self.packets_dropped,
            reconnects: self.reconnects,
        };
        (snapshot, change)
    }

    fn compute_active_quality_score(&self) -> u8 {
        let total = self.packets_received.saturating_add(self.packets_dropped);
        let drop_penalty = self
            .packets_dropped
            .saturating_mul(100)
            .checked_div(total)
            .unwrap_or(0)
            .min(80) as u8;
        let reconnect_penalty = (self.reconnects.saturating_mul(10)).min(40) as u8;
        100u8
            .saturating_sub(drop_penalty)
            .saturating_sub(reconnect_penalty)
    }
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;

    // @REQ-ING-005
    #[test]
    fn watchdog_validates_timeouts() {
        let cam = CameraId::new("cam1").expect("valid");
        let now = Instant::now();
        assert!(
            StreamWatchdog::new(
                cam.clone(),
                StreamRole::Detect,
                Duration::ZERO,
                Duration::from_secs(5),
                now
            )
            .is_err()
        );
        assert!(
            StreamWatchdog::new(
                cam,
                StreamRole::Detect,
                Duration::from_secs(5),
                Duration::from_secs(4),
                now
            )
            .is_err()
        );
    }
}
