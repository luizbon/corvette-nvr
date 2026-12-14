//! Zero-copy `Arc<EncodedPacket>` fan-out bus with per-subscriber bounded backpressure.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use corvette_domain::CameraId;
use tokio::sync::Notify;

use crate::{EncodedPacket, MediaError};

/// Backpressure policy applied when a subscriber's bounded queue reaches capacity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackpressurePolicy {
    /// Drop the oldest queued packet to keep analytics/live views real-time.
    DropOldest,
    /// Disconnect the stalled subscriber cleanly without affecting sibling consumers.
    DisconnectSlow,
}

/// Summary returned by [`PacketBus::publish`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PublishReport {
    /// Number of subscribers that received the packet.
    pub delivered: usize,
    /// Number of subscribers that evicted an older packet (`DropOldest`).
    pub dropped_oldest: usize,
    /// Number of slow subscribers disconnected (`DisconnectSlow`).
    pub disconnected_slow: usize,
}

#[derive(Debug)]
struct SubscriberQueue {
    capacity: usize,
    policy: BackpressurePolicy,
    queue: Mutex<VecDeque<Arc<EncodedPacket>>>,
    closed: AtomicBool,
    dropped: AtomicU64,
    notify: Notify,
}

/// Subscription handle receiving zero-copy `Arc<EncodedPacket>` pointers from a [`PacketBus`].
#[derive(Debug)]
pub struct PacketSubscription {
    inner: Arc<SubscriberQueue>,
}

/// Single-publisher, multi-subscriber zero-copy packet fan-out bus for one camera.
#[derive(Debug)]
pub struct PacketBus {
    camera_id: CameraId,
    subscribers: Mutex<Vec<std::sync::Weak<SubscriberQueue>>>,
}

impl PacketBus {
    /// Creates a new [`PacketBus`] for `camera_id`.
    #[must_use]
    pub fn new(camera_id: CameraId) -> Self {
        Self {
            camera_id,
            subscribers: Mutex::new(Vec::new()),
        }
    }

    /// Returns the camera identifier associated with this bus.
    #[must_use]
    pub fn camera_id(&self) -> &CameraId {
        &self.camera_id
    }

    /// Registers a bounded subscriber with the specified `capacity` and [`BackpressurePolicy`].
    pub fn subscribe(
        &self,
        capacity: usize,
        policy: BackpressurePolicy,
    ) -> Result<PacketSubscription, MediaError> {
        if capacity == 0 {
            return Err(MediaError::InvalidCapacity(
                "subscription capacity must be > 0".to_owned(),
            ));
        }
        let inner = Arc::new(SubscriberQueue {
            capacity,
            policy,
            queue: Mutex::new(VecDeque::with_capacity(capacity)),
            closed: AtomicBool::new(false),
            dropped: AtomicU64::new(0),
            notify: Notify::new(),
        });
        let mut subs = self
            .subscribers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        subs.push(Arc::downgrade(&inner));
        Ok(PacketSubscription { inner })
    }

    /// Publishes an `Arc<EncodedPacket>` to all active subscribers without copying payloads.
    pub fn publish(&self, packet: Arc<EncodedPacket>) -> PublishReport {
        let mut subs = self
            .subscribers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut report = PublishReport::default();

        subs.retain(|weak| {
            let Some(sub) = weak.upgrade() else {
                return false;
            };
            if sub.closed.load(Ordering::Acquire) {
                return false;
            }
            push_to_subscriber(&sub, &packet, &mut report)
        });

        report
    }

    /// Returns the number of currently connected active subscribers.
    #[must_use]
    pub fn subscriber_count(&self) -> usize {
        let mut subs = self
            .subscribers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        subs.retain(|w| {
            w.upgrade()
                .is_some_and(|s| !s.closed.load(Ordering::Acquire))
        });
        subs.len()
    }
}

fn push_to_subscriber(
    sub: &SubscriberQueue,
    packet: &Arc<EncodedPacket>,
    report: &mut PublishReport,
) -> bool {
    let mut queue = sub
        .queue
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);

    if queue.len() >= sub.capacity {
        match sub.policy {
            BackpressurePolicy::DropOldest => {
                let _ = queue.pop_front();
                sub.dropped.fetch_add(1, Ordering::Relaxed);
                report.dropped_oldest += 1;
            }
            BackpressurePolicy::DisconnectSlow => {
                sub.closed.store(true, Ordering::Release);
                sub.notify.notify_waiters();
                report.disconnected_slow += 1;
                return false;
            }
        }
    }

    queue.push_back(Arc::clone(packet));
    report.delivered += 1;
    sub.notify.notify_one();
    true
}

impl PacketSubscription {
    /// Attempts to receive the next packet without awaiting.
    #[must_use]
    pub fn try_recv(&self) -> Option<Arc<EncodedPacket>> {
        self.inner
            .queue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .pop_front()
    }

    /// Awaits the next packet, returning `None` if the subscription was disconnected.
    pub async fn recv(&self) -> Option<Arc<EncodedPacket>> {
        loop {
            if let Some(pkt) = self.try_recv() {
                return Some(pkt);
            }
            if self.inner.closed.load(Ordering::Acquire) {
                return None;
            }
            self.inner.notify.notified().await;
        }
    }

    /// Total number of packets evicted due to [`BackpressurePolicy::DropOldest`].
    #[must_use]
    pub fn dropped_count(&self) -> u64 {
        self.inner.dropped.load(Ordering::Relaxed)
    }

    /// Returns `true` if this subscription was closed due to slow-consumer eviction.
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.inner.closed.load(Ordering::Acquire)
    }
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;
    use crate::MediaCodec;
    use bytes::Bytes;
    use corvette_domain::StreamRole;

    #[test]
    fn validates_subscription_capacity_and_camera_id() {
        let cam = CameraId::new("front_door").expect("valid");
        let bus = PacketBus::new(cam.clone());
        assert_eq!(bus.camera_id(), &cam);
        assert!(bus.subscribe(0, BackpressurePolicy::DropOldest).is_err());

        let sub = bus
            .subscribe(2, BackpressurePolicy::DropOldest)
            .expect("valid");
        assert_eq!(bus.subscriber_count(), 1);
        assert!(!sub.is_closed());

        let pkt = Arc::new(EncodedPacket {
            camera_id: cam,
            role: StreamRole::Record,
            codec: MediaCodec::H264,
            pts_us: 100,
            dts_us: 100,
            is_keyframe: true,
            payload: Bytes::from_static(b"nal"),
        });
        let rep = bus.publish(pkt);
        assert_eq!(rep.delivered, 1);
        drop(sub);
        assert_eq!(bus.subscriber_count(), 0);
    }
}
