use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use corvette_domain::{CameraId, StreamRole};
use corvette_media::{
    BackpressurePolicy, EncodedPacket, FramePool, MediaCodec, PacketBus, StreamStatus,
    StreamWatchdog,
};

fn sample_packet(cam: &CameraId, pts: i64) -> Arc<EncodedPacket> {
    Arc::new(EncodedPacket {
        camera_id: cam.clone(),
        role: StreamRole::Record,
        codec: MediaCodec::H264,
        pts_us: pts,
        dts_us: pts,
        is_keyframe: pts % 30 == 0,
        payload: Bytes::from_static(b"compressed-nal-payload"),
    })
}

// @REQ-FND-003 @REQ-STR-001
#[tokio::test]
#[allow(clippy::expect_used)]
async fn packet_bus_fans_out_zero_copy_arc_to_ten_subscribers_and_isolates_slow_consumers() {
    let cam = CameraId::new("front_door").expect("valid");
    let bus = PacketBus::new(cam.clone());

    let mut fast_subs = Vec::new();
    for _ in 0..10 {
        fast_subs.push(
            bus.subscribe(16, BackpressurePolicy::DisconnectSlow)
                .expect("subscribe"),
        );
    }
    let slow_analytics = bus
        .subscribe(2, BackpressurePolicy::DropOldest)
        .expect("analytics sub");
    let stalled_viewer = bus
        .subscribe(2, BackpressurePolicy::DisconnectSlow)
        .expect("stalled viewer");
    assert_eq!(bus.subscriber_count(), 12);

    let p1 = sample_packet(&cam, 1);
    let p2 = sample_packet(&cam, 2);
    let p3 = sample_packet(&cam, 3);

    let r1 = bus.publish(Arc::clone(&p1));
    assert_eq!(r1.delivered, 12);
    let r2 = bus.publish(Arc::clone(&p2));
    assert_eq!(r2.delivered, 12);
    let r3 = bus.publish(Arc::clone(&p3));
    assert_eq!(r3.dropped_oldest, 1);
    assert_eq!(r3.disconnected_slow, 1);
    assert_eq!(r3.delivered, 11);

    assert!(stalled_viewer.is_closed());
    assert!(stalled_viewer.try_recv().is_some());
    assert!(stalled_viewer.try_recv().is_some());
    assert!(stalled_viewer.recv().await.is_none());
    assert_eq!(bus.subscriber_count(), 11);

    assert_eq!(slow_analytics.dropped_count(), 1);
    assert_eq!(slow_analytics.try_recv().expect("p2").pts_us, 2);
    assert_eq!(slow_analytics.try_recv().expect("p3").pts_us, 3);
    assert!(slow_analytics.try_recv().is_none());

    for sub in &fast_subs {
        assert_eq!(sub.dropped_count(), 0);
        let got1 = sub.recv().await.expect("p1");
        assert!(Arc::ptr_eq(&got1, &p1));
        assert_eq!(sub.recv().await.expect("p2").pts_us, 2);
        assert_eq!(sub.recv().await.expect("p3").pts_us, 3);
    }

    let pool = FramePool::new(1, 32).expect("pool");
    let frame = pool.acquire().expect("acquire");
    assert!(pool.acquire().is_none());
    drop(frame);
    assert!(pool.acquire().is_some());
}

// @REQ-ING-005
#[test]
#[allow(clippy::expect_used)]
fn stream_watchdog_tracks_online_degraded_stalled_offline_and_recovery() {
    let cam = CameraId::new("driveway").expect("valid");
    let t0 = Instant::now();
    let mut wd = StreamWatchdog::new(
        cam,
        StreamRole::Detect,
        Duration::from_secs(5),
        Duration::from_secs(15),
        t0,
    )
    .expect("valid watchdog");

    let (snap0, ch0) = wd.evaluate(t0);
    assert_eq!(snap0.status, StreamStatus::Online);
    assert_eq!(snap0.quality_score, 100);
    assert!(ch0.is_none());

    // Heavy packet drops degrade quality below 80
    let ch1 = wd
        .record_packet(t0 + Duration::from_secs(1), 1)
        .expect("degraded");
    assert_eq!(ch1.previous, StreamStatus::Online);
    assert_eq!(ch1.current, StreamStatus::Degraded);

    let (snap_deg, _) = wd.evaluate(t0 + Duration::from_secs(1));
    assert_eq!(snap_deg.quality_score, 50);
    assert_eq!(snap_deg.packets_received, 1);
    assert_eq!(snap_deg.packets_dropped, 1);

    // Stall boundary at exact stall_timeout (5s since last packet at +1s -> +6s)
    let (snap_stall, ch_stall) = wd.evaluate(t0 + Duration::from_secs(6));
    assert_eq!(snap_stall.status, StreamStatus::Stalled);
    assert_eq!(snap_stall.quality_score, 20);
    assert_eq!(
        ch_stall.expect("stall change").current,
        StreamStatus::Stalled
    );

    // Offline boundary at exact offline_timeout (15s since last packet at +1s -> +16s)
    let (snap_off, ch_off) = wd.evaluate(t0 + Duration::from_secs(16));
    assert_eq!(snap_off.status, StreamStatus::Offline);
    assert_eq!(snap_off.quality_score, 0);
    assert_eq!(
        ch_off.expect("offline change").current,
        StreamStatus::Offline
    );

    // Reconnect increments counter and healthy packets recover to Online
    let _ = wd.record_reconnect(t0 + Duration::from_secs(17));
    for i in 0..20 {
        let _ = wd.record_packet(t0 + Duration::from_secs(18 + i), 0);
    }
    let (snap_rec, _) = wd.evaluate(t0 + Duration::from_secs(38));
    assert_eq!(snap_rec.status, StreamStatus::Online);
    assert!(snap_rec.quality_score >= 80);
    assert_eq!(snap_rec.reconnects, 1);

    // Exact quality_score == 80 boundary (2 reconnects => 100 - 20 = 80) stays Online
    let mut wd80 = StreamWatchdog::new(
        CameraId::new("cam_80").expect("valid"),
        StreamRole::Detect,
        Duration::from_secs(5),
        Duration::from_secs(15),
        t0,
    )
    .expect("valid");
    let _ = wd80.record_reconnect(t0 + Duration::from_secs(1));
    let _ = wd80.record_reconnect(t0 + Duration::from_secs(2));
    let (snap80, _) = wd80.evaluate(t0 + Duration::from_secs(2));
    assert_eq!(snap80.quality_score, 80);
    assert_eq!(snap80.status, StreamStatus::Online);
}
