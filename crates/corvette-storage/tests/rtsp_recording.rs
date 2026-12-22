//! Loopback RTSP camera; no camera, external executable or network access required.
#![allow(clippy::expect_used)]

use std::fs;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use corvette_domain::{CameraId, StreamRole};
use corvette_media::{
    BackpressurePolicy, EncodedPacket, IngestStats, MediaCodec, MediaError, PacketBus,
    VideoDimensions, ingest::run_video_session,
};
use corvette_storage::{RecorderConfig, SegmentRecorder};
use retina::client::{Session, SessionOptions};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

#[path = "support/rtsp.rs"]
mod rtsp;

async fn receive(bus: &PacketBus) -> Vec<Arc<EncodedPacket>> {
    receive_format(bus, rtsp::h264(), rtsp::AVC).await
}

async fn receive_format(
    bus: &PacketBus,
    format: String,
    units: &'static [(u32, &'static str, bool)],
) -> Vec<Arc<EncodedPacket>> {
    receive_with_gap(bus, format, units, units.len()).await
}

async fn receive_with_gap(
    bus: &PacketBus,
    format: String,
    units: &'static [(u32, &'static str, bool)],
    gap: usize,
) -> Vec<Arc<EncodedPacket>> {
    let sub = bus
        .subscribe(16, BackpressurePolicy::DisconnectSlow)
        .expect("subscribe");
    let stats = play(bus, format, units, gap).await.expect("ingest");
    let packets: Vec<_> = std::iter::from_fn(|| sub.try_recv()).collect();
    assert_eq!(stats.packets_published, packets.len() as u64);
    assert_eq!(packets.len(), units.iter().filter(|u| u.2).count());
    assert_eq!(
        stats.bytes_ingested,
        packets.iter().map(|p| p.payload.len() as u64).sum::<u64>()
    );
    packets
}

async fn play(
    bus: &PacketBus,
    format: String,
    units: &'static [(u32, &'static str, bool)],
    gap: usize,
) -> Result<IngestStats, MediaError> {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind camera");
    let url = format!("rtsp://{}/video/", listener.local_addr().expect("address"));
    let server = tokio::spawn(async move {
        let mut socket = rtsp::camera(&listener, format, &units[..gap]).await;
        rtsp::send_units(&mut socket, &units[gap..], gap as u16 + 2).await;
    });
    // Inject the described session rather than relaxing the NVR's loopback policy.
    let session = Session::describe(url.parse().expect("URL"), SessionOptions::default())
        .await
        .expect("describe");
    let stats = run_video_session(
        session,
        StreamRole::Record,
        64 * 1024,
        bus,
        &CancellationToken::new(),
    )
    .await;
    server.await.expect("camera");
    stats
}

// @REQ-ING-001 @REQ-ING-004
#[tokio::test]
async fn rejects_corrupt_and_reordered_rtp_then_accepts_a_fresh_session() {
    let bus = PacketBus::new(CameraId::new("relay").expect("camera"));
    // The forbidden bit is set on this synthetic NAL header.
    let corrupt = &[(0, "/w==", true)];
    assert_eq!(
        play(&bus, rtsp::h264(), corrupt, 1).await,
        Err(MediaError::Demux)
    );
    const BACKWARD: &[(u32, &str, bool)] = &[rtsp::AVC[0], rtsp::AVC[2], rtsp::AVC[1]];
    assert_eq!(
        play(&bus, rtsp::h264(), BACKWARD, BACKWARD.len()).await,
        Err(MediaError::InvalidTimestamp)
    );
    let recovered = receive(&bus).await;
    assert_eq!(recovered[0].pts_us, 0);
    assert!(recovered[0].is_keyframe);
}

// Non-IDR NAL containing 00 00 00 04.
const BAD_SLICE: &str = "QZoAAAAE";

// @REQ-ING-004 @REQ-ING-001 @REQ-STR-002
#[tokio::test]
async fn corrupt_avc_slice_waits_for_random_access_on_the_same_clock() {
    // The next good P-frame may depend on the missing picture.
    const UNITS: &[(u32, &str, bool)] = &[
        rtsp::AVC[0],
        (1, BAD_SLICE, true),
        (2, rtsp::AVC[1].1, true),
        (3, rtsp::AVC[0].1, true),
        rtsp::AVC[5],
        (6, BAD_SLICE, true),
        (7, rtsp::AVC[0].1, true),
    ];
    let bus = PacketBus::new(CameraId::new("recovery").expect("camera"));
    let sub = bus
        .subscribe(16, BackpressurePolicy::DisconnectSlow)
        .expect("subscribe");
    let feed = corvette_media::live::Feed::default();
    let mut reader = feed.subscribe();
    let relay = tokio::spawn(feed.relay(bus.subscribe_live(false).expect("live")));
    let stats = play(&bus, rtsp::h264(), UNITS, UNITS.len())
        .await
        .expect("same session");
    let packets: Vec<_> = std::iter::from_fn(|| sub.try_recv()).collect();
    assert_eq!(stats.packets_published, 4);
    assert_eq!(
        packets
            .iter()
            .map(|p| (p.pts_us, p.is_keyframe))
            .collect::<Vec<_>>(),
        [
            (0, true),
            (1_500_000, true),
            (2_500_000, false),
            (3_500_000, true)
        ]
    );
    let window = tokio::time::timeout(
        Duration::from_secs(2),
        reader.wait_for(|w| w.retained().len() == 2),
    )
    .await
    .expect("fragment deadline")
    .expect("feed");
    let segments = window.retained();
    assert_eq!(segments[0].init.epoch, segments[1].init.epoch);
    assert_eq!(segments[0].duration, Duration::from_millis(1500));
    assert_eq!(segments[1].duration, Duration::from_secs(2));
    relay.abort();
}

// @REQ-ING-004
#[tokio::test]
async fn corrupt_avc_slice_does_not_mask_backwards_time_or_publish_dependent_frames() {
    let bus = PacketBus::new(CameraId::new("gap").expect("camera"));
    const GAP: &[(u32, &str, bool)] = &[rtsp::AVC[2], (3, BAD_SLICE, true), rtsp::AVC[3]];
    assert_eq!(
        play(&bus, rtsp::h264(), GAP, GAP.len())
            .await
            .expect("EOF")
            .packets_published,
        1
    );
    const REORDER: &[(u32, &str, bool)] = &[rtsp::AVC[2], (3, BAD_SLICE, true), rtsp::AVC[1]];
    assert_eq!(
        play(&bus, rtsp::h264(), REORDER, REORDER.len()).await,
        Err(MediaError::InvalidTimestamp)
    );
}

fn new_recorder(packet: &EncodedPacket) -> (std::path::PathBuf, SegmentRecorder) {
    let first = packet.video.as_ref().expect("parameters");
    let root = std::env::temp_dir().join(format!(
        "corvette-rtsp-{}-{}-{}",
        std::process::id(),
        packet.camera_id.as_str(),
        first.start_unix_us
    ));
    let recorder = SegmentRecorder::new(RecorderConfig {
        camera_id: packet.camera_id.clone(),
        recordings_root: root.clone(),
        segment_duration_us: 2_000_000,
        codec: first.descriptor.codec,
        dimensions: first.descriptor.dimensions.expect("dimensions"),
        timescale: first.descriptor.clock_rate,
        extradata: first.descriptor.extradata.clone(),
    })
    .expect("recorder");
    (root, recorder)
}

// @REQ-ING-004 @REQ-REC-001
#[tokio::test]
async fn reconnect_resets_media_time_and_separates_identical_formats() {
    let bus = PacketBus::new(CameraId::new("reconnect").expect("id"));
    let (initial, restarted) = tokio::time::timeout(Duration::from_secs(5), async {
        (receive(&bus).await, receive(&bus).await)
    })
    .await
    .expect("camera timeout");
    let (root, mut recorder) = new_recorder(&initial[0]);
    for packet in &initial[..2] {
        assert!(recorder.push_packet(packet).expect("record").is_none());
    }
    assert_eq!(restarted[0].pts_us, 0);
    let first = recorder
        .push_packet(&restarted[0])
        .expect("record")
        .expect("rotate on reconnect");
    let second = recorder.flush().expect("flush").expect("new segment");
    assert_ne!(first.relative_path, second.relative_path);
    assert!(root.join(first.relative_path).is_file());
    assert!(root.join(second.relative_path).is_file());
    fs::remove_dir_all(root).expect("clean up segments");
}

// @REQ-ING-001 @REQ-ING-004 @REQ-REC-001 @REQ-FND-003 @REQ-STR-001
#[tokio::test]
async fn real_rtsp_rotates_and_reconfigures_despite_stalled_subscribers() {
    let cam = CameraId::new("fixture").expect("id");
    let bus = PacketBus::new(cam.clone());
    // Leave all ten queues unread through the complete camera session.
    let viewers: Vec<_> = (0..10)
        .map(|_| {
            bus.subscribe(1, BackpressurePolicy::DropOldest)
                .expect("viewer")
        })
        .collect();
    let decoder = bus.subscribe_decode().expect("decode");
    let stalled = bus
        .subscribe(1, BackpressurePolicy::DisconnectSlow)
        .expect("stalled");
    let before = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .expect("clock");
    let packets = tokio::time::timeout(Duration::from_secs(5), receive(&bus))
        .await
        .expect("camera timeout");
    assert!(stalled.is_closed());
    // The actual analytics queue is never read while recording. Its eviction
    // counter must be sampled together with the first surviving access unit.
    let (next, lost) = tokio::time::timeout(Duration::from_secs(1), decoder.recv_with_loss())
        .await
        .expect("bounded queue")
        .expect("decode packet");
    assert_eq!(lost, 4);
    assert!(Arc::ptr_eq(&next, &packets[4]));
    for viewer in viewers {
        assert_eq!(viewer.dropped_count(), packets.len() as u64 - 1);
        let newest = viewer.try_recv().expect("latest only");
        assert!(Arc::ptr_eq(&newest, packets.last().expect("recorded")));
        assert!(viewer.try_recv().is_none());
    }
    let first = packets[0].video.as_ref().expect("parameters");
    assert!(first.start_unix_us >= before.as_micros() as i64);
    assert_eq!(first.descriptor.clock_rate, 90_000);
    assert_eq!(first.descriptor.extradata[0], 1);
    for (i, packet) in packets.iter().enumerate() {
        let video = packet.video.as_ref().expect("video");
        assert_eq!(packet.camera_id, cam);
        assert_eq!(packet.role, StreamRole::Record);
        assert_eq!(packet.codec, MediaCodec::H264);
        assert_eq!(packet.pts_us, i as i64 * 500_000);
        assert_eq!(packet.dts_us, packet.pts_us);
        assert_eq!(packet.is_keyframe, i % 2 == 0);
        assert_eq!(video.start_unix_us, first.start_unix_us);
        assert_eq!(Arc::ptr_eq(first, video), i < 6);
        assert_eq!(
            video.descriptor.dimensions,
            Some(VideoDimensions {
                width: if i < 6 { 32 } else { 64 },
                height: 32
            })
        );
    }
    let (root, mut recorder) = new_recorder(&packets[0]);
    let mut completed = Vec::new();
    for (i, packet) in packets.iter().enumerate() {
        let rotated = recorder.push_packet(packet).expect("record");
        assert_eq!(rotated.is_some(), matches!(i, 4 | 6));
        completed.extend(rotated);
    }
    completed.extend(recorder.flush().expect("flush"));
    assert_eq!(completed.len(), 3);
    for (seg, index) in completed.iter().zip([0, 4, 6]) {
        let pkt = &packets[index];
        assert_eq!(
            seg.start_time_s,
            (first.start_unix_us + pkt.pts_us) / 1_000_000
        );
        let data = fs::read(root.join(&seg.relative_path)).expect("recording");
        let extra = &pkt.video.as_ref().expect("video").descriptor.extradata;
        assert!(data.windows(extra.len()).any(|bytes| bytes == extra));
        let tfdt = data.windows(4).position(|w| w == b"tfdt").expect("tfdt");
        let decode_time =
            u64::from_be_bytes(data[tfdt + 8..tfdt + 16].try_into().expect("decode time"));
        assert_eq!(decode_time, index as u64 * 45_000);
        let mdat = data.windows(4).position(|w| w == b"mdat").expect("mdat");
        let end = if index == 0 { 4 } else { index + 2 };
        let expected: Vec<u8> = packets[index..end]
            .iter()
            .flat_map(|p| p.payload.iter().copied())
            .collect();
        assert_eq!(data[mdat + 4..], expected);
    }
    fs::remove_dir_all(root).expect("clean up segments");
}

// @REQ-ING-001 @REQ-ING-004 @REQ-REC-001
#[tokio::test]
async fn hevc_session_provides_decoder_config_and_rejects_missing_parameters() {
    let bus = PacketBus::new(CameraId::new("hevc").expect("id"));

    let packets = tokio::time::timeout(
        Duration::from_secs(5),
        receive_format(&bus, rtsp::H265.into(), rtsp::HEVC),
    )
    .await
    .expect("camera timeout");
    let desc = &packets[0]
        .video
        .as_ref()
        .expect("HEVC parameters")
        .descriptor;
    assert_eq!(desc.codec, MediaCodec::H265);
    assert_eq!(
        desc.dimensions,
        Some(VideoDimensions {
            width: 64,
            height: 48
        })
    );
    assert!(packets[0].is_keyframe);
    assert!(!packets[1].is_keyframe);
    let (root, mut recorder) = new_recorder(&packets[0]);
    recorder.push_packet(&packets[0]).expect("record");
    let mut missing = packets[1].clone();
    Arc::make_mut(&mut missing).video = None;
    assert!(recorder.push_packet(&missing).is_err());
    recorder.push_packet(&packets[1]).expect("record");
    let segment = recorder.flush().expect("flush").expect("segment");
    let data = fs::read(root.join(segment.relative_path)).expect("recording");
    assert!(data.windows(4).any(|b| b == b"hvcC"));
    assert!(
        data.windows(desc.extradata.len())
            .any(|b| b == desc.extradata)
    );
    fs::remove_dir_all(root).expect("clean up segments");
}

// @REQ-ING-003 @REQ-TRK-005 @REQ-SEC-009
#[tokio::test]
async fn cpu_planes_and_virtual_replay_match_wrapping_camera_clock() {
    use corvette_media::decode::CpuDecoder;
    use corvette_storage::replay::Replay;
    let id = CameraId::new("pixels").expect("id");
    let bus = PacketBus::new(id.clone());
    for (format, units, dims) in [
        (rtsp::h264(), rtsp::AVC, (32, 32)),
        (rtsp::H265.into(), rtsp::HEVC, (64, 48)),
    ] {
        let packets = receive_format(&bus, format, units).await;
        if packets[0].codec == MediaCodec::H265 {
            let mut wrong = (*packets[0]).clone();
            let data = &mut Arc::make_mut(wrong.video.as_mut().expect("HEVC"))
                .descriptor
                .extradata;
            let mut raw = data.to_vec();
            raw[28] = 78; // prefix SEI instead of VPS
            *data = raw.into();
            assert!(CpuDecoder::default().push(&wrong).is_err());
        }
        let (root, mut recorder) = new_recorder(&packets[0]);
        let mut decoder = CpuDecoder::default();
        assert!(decoder.push(&packets[1]).expect("wait for sync").is_none());
        let mut expected = Vec::new();
        for (i, p) in packets.iter().enumerate() {
            let picture = decoder.push_picture(p).expect("decode").expect("frame");
            let f = picture.luma;
            let (w, h) = if i >= 6 { (64, 32) } else { dims };
            assert_eq!((f.stride, f.height), (w, h));
            assert_eq!(f.y, vec![16; w * h]);
            assert_eq!(
                picture.chroma,
                Some([vec![128; w * h / 4], vec![128; w * h / 4]])
            );
            assert_eq!(f.pts_us, i as i64 * 500_000);
            assert_eq!(f.camera_id, id);
            assert_eq!(
                f.start_unix_us,
                p.video.as_ref().expect("clock").start_unix_us
            );
            if i < 2 {
                expected.push((f.pts_us, f.y));
                recorder.push_packet(p).expect("record");
            }
        }
        let segment = recorder.flush().expect("flush").expect("clip");
        let path = std::path::Path::new(&segment.relative_path);
        for _ in 0..2 {
            let mut replay = Replay::open(&root, path).expect("open");
            for (pts, y) in &expected {
                let f = replay.next_frame().expect("decode").expect("replay frame");
                assert_eq!(f.camera_id.as_str(), "replay");
                assert_eq!((f.pts_us, &f.y), (*pts, y));
                assert_eq!(f.start_unix_us, 0);
            }
            assert!(replay.next_frame().expect("end").is_none());
        }
        assert!(Replay::open(&root, &root.join(path)).is_err());
        assert!(Replay::open(&root, std::path::Path::new("../outside.mp4")).is_err());
        let file = root.join(path);
        let mut bytes = fs::read(&file).expect("read");
        bytes.pop();
        fs::write(&file, bytes).expect("truncate");
        assert!(Replay::open(&root, path).is_err());
        fs::remove_dir_all(root).expect("cleanup");
    }
}

// Synthetic testsrc2, libx264 baseline, coded 32x32, visible 30x18. Golden
// SHA-256 of Y and concatenated U,V from ffmpeg yuv420p, not the adapter under test.
// @REQ-ING-003
#[tokio::test]
async fn visible_pixels_exclude_macroblock_padding() {
    use sha2::{Digest, Sha256};
    const FORMAT: &str = "H264/90000\r\na=fmtp:96 packetization-mode=1;sprop-parameter-sets=Z0LACtkJeojARAAAAwAEAAADABA8SJkg,aMuDyyA=";
    const UNITS: &[(u32, &str, bool)] = &[
        (
            0,
            "ZYiEXxCIqAMCELeAhRswAHrUGGAA8L04vIZS8NSd/+AGgDnAzQKrUHvCYk5KV1Bv/sAsvGXMSPh/I//BagxCR9mPs5hL/sFjbpTtglmf+67hqGEQvz8PV66nDH5HlJPV7AfRok3DxBv39QOOz6uDd/98CAAEAgAIAg6BgADYQDgAN8bmlIQfDjleY4kwFfS/rGSNuIA5W//0cAriCRMI0gA3Fwo01jW8zMwNVKwrXsEPpm6gTqkZ/etg2qiyXNxvdiYCPsLlTg0gACBqyDiAIBmXDFoK5CWa25TP//BQGihsK6tQfgAQS0NUvYR+stQ9jgimrGyPV4FM0wlIcgqD1esDfIJ0Qfpv/3zhDE1CW6g6gL1Z4mJCvd/+2NVvuCGLyE96Dq02lD2ScVzv++GAAIDwwAHQgACQFEducgF9+IoY3/zAdJkE432AmUxSYgN0Wv99h74Zxb6kit90yg4taB1UTxEJCEchhjCvJEYM0NFtU62f/u5MyCBHJ9T3+gAfCH4aPYBIg5IEiD+IAAgANEAAKAACAfIQMtxirgdAy3ClXCAADhgADXCBDPcDgAHDAAGuBxDPcw4//DRTwABAd93/vDAAIgDAAHQgAXAg0WFglVw8LBSrggQVggAIIKuDhBWA4AQQVcg=",
            true,
        ),
        (
            1,
            "QZo4T+Ni4AijQYiWVqJ/Xluq8grauPCWzXSv0vhAAHQKLVCCRDAASIiEKrFnsNGsw00W8qU236Lba7GqqUoAAh5B8ji3KgV/7P+tql6MipzL6z4qpsSA",
            true,
        ),
    ];
    let bus = PacketBus::new(CameraId::new("crop").expect("camera"));
    let mut decoder = corvette_media::decode::CpuDecoder::default();
    let frames = receive_format(&bus, FORMAT.into(), UNITS).await;
    for (packet, (expected, uv)) in frames.iter().zip([
        (
            "ef7d6cbf03985c72919a4618ab396c2e79e3bb6404e55ce9ed48ef70d9eb509b",
            "3b1e912ec47740a76614575730e792dd66b4c3a2cee5099bd8e9704ff9ae74e2",
        ),
        (
            "703ee1c6be4a6db9612500c2b3f14a2cad06bdec30378a9c1fed7c1537210000",
            "2f8da88c5eb5b4cea59824b55912aca9caa59ea571557088cbaf4f947b1e41ef",
        ),
    ]) {
        let picture = decoder
            .push_picture(packet)
            .expect("decode")
            .expect("frame");
        assert_eq!(
            format!(
                "{:x}",
                Sha256::digest(picture.chroma.expect("I420").concat())
            ),
            uv
        );
        let f = picture.luma;
        assert_eq!((f.stride, f.height, f.y.len()), (30, 18, 540));
        assert_eq!(format!("{:x}", Sha256::digest(&f.y)), expected);
    }
}

// @REQ-ING-003 @REQ-SEC-009
#[tokio::test]
async fn corrupt_input_clears_decode_references_until_a_new_keyframe() {
    use corvette_media::decode::CpuDecoder;
    let bus = PacketBus::new(CameraId::new("reset").expect("id"));
    let packets = receive(&bus).await;
    let mut decoder = CpuDecoder::default();
    let first = decoder.push(&packets[0]).expect("decode").expect("frame");
    let mut bad = (*packets[0]).clone();
    let mut bytes = bad.payload.to_vec();
    bytes.push(1);
    bad.payload = bytes.into();
    assert!(decoder.push(&bad).is_err());
    assert!(decoder.push(&packets[1]).expect("after loss").is_none());
    let restored = decoder.push(&packets[2]).expect("decode").expect("frame");
    assert!(!Arc::ptr_eq(&first.generation, &restored.generation));
    assert!(decoder.push(&packets[7]).expect("changed format").is_none());
    for width in [31, 4097] {
        let mut wrong = (*packets[0]).clone();
        Arc::make_mut(wrong.video.as_mut().expect("video"))
            .descriptor
            .dimensions = Some(VideoDimensions { width, height: 32 });
        assert!(decoder.push(&wrong).is_err());
    }
}

// @REQ-ING-003
#[tokio::test]
async fn lost_rtp_packet_without_format_change_starts_new_generation() {
    let bus = PacketBus::new(CameraId::new("loss").expect("camera"));
    let packets = receive_with_gap(&bus, rtsp::h264(), rtsp::AVC, 3).await;
    let mut decoder = corvette_media::decode::CpuDecoder::default();
    let mut frames = packets
        .iter()
        .map(|p| decoder.push(p).expect("decode"))
        .collect::<Vec<_>>();
    let first = frames[2].take().expect("before loss");
    assert!(frames[3].is_none());
    let next = frames[4].take().expect("resumed");
    assert!(!Arc::ptr_eq(&first.generation, &next.generation));
    assert_eq!(first.start_unix_us, next.start_unix_us);
    assert_eq!(next.pts_us, 2_000_000);
}

#[cfg(unix)]
async fn color_picture(
    camera: &str,
    format: &str,
    units: &'static [(u32, &'static str, bool)],
) -> corvette_media::decode::Picture {
    let bus = PacketBus::new(CameraId::new(camera).expect("camera"));
    let packets = receive_format(&bus, format.into(), units).await;
    corvette_media::decode::CpuDecoder::default()
        .push_picture(&packets[0])
        .expect("decode")
        .expect("frame")
}

// Synthetic limited-range 32x32 I420 (libx264 baseline QP 1). A 4x4 red
// square (81,90,240) at (20,12) on black (16,128,128), no external tools.
// @REQ-ING-003 @REQ-DET-001 @REQ-DET-003 @REQ-MOT-002 @REQ-TRK-004
#[cfg(unix)]
#[tokio::test]
async fn rtsp_color_crop_reaches_tracking_in_camera_coordinates() {
    use corvette_domain::{BoundingBox, Transition};
    use corvette_inference::{
        I420,
        legacy::{Legacy, MARKER},
    };
    use corvette_tracking::{Filter, Lifecycle, Masks, Rect, Tracker};
    const FORMAT: &str = "H264/90000\r\na=fmtp:96 packetization-mode=1;sprop-parameter-sets=Z0LACtkJaEAAAAMAQAAAAwEDxImS,aMuAZyyA";
    const UNITS: &[(u32, &str, bool)] = &[(
        0,
        "ZYiEa///D0UAAVef//4YLfFAAEx6EAAIDQABgFjYQAAhJgACDuAAIHQAJYAgAQDBRUqB0XNxtq/AEAACAEAAIF4ACwOCwEAEkEk21eu1wA==",
        true,
    )];
    let picture = color_picture("marker_cam", FORMAT, UNITS).await;
    let f = picture.luma;
    let [u, v] = picture.chroma.expect("color");
    let frame = I420::from_planes((f.stride, f.height), [&f.y, &u, &v]).expect("planes");
    let mut model = Legacy::load(
        std::path::Path::new("../corvette-inference/fixtures"),
        MARKER,
    )
    .expect("model");
    let crop = Rect {
        left: 12,
        top: 8,
        right: 27,
        bottom: 23,
    };
    let rows: Vec<_> = model
        .detect(&frame, crop, &Masks::default())
        .expect("crop")
        .collect();
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0].bbox,
        BoundingBox::new(20. / 32., 12. / 32., 24. / 32., 16. / 32.).expect("bbox")
    );
    let mut tracker =
        Tracker::new(2, 1, Filter::new(0.0..=1., 0.1..=2., 0.7).expect("filter")).expect("tracker");
    let mut lifecycle = Lifecycle::new(f.camera_id, f.start_unix_us).expect("lifecycle");
    let events = lifecycle.tick(&mut tracker, f.pts_us, &rows);
    assert_eq!(events[0].transition, Transition::Visible);
    assert_eq!(events[0].label, "marker");
    assert_eq!(events[0].time_us, f.start_unix_us + f.pts_us);
    // Camera centre x=.6875, crop centre x=.625. Mask only the former.
    let masks = serde_json::from_str(
        r#"{"bay":{"object_label":"marker","points":[[0.67,0],[0.71,0],[0.71,1],[0.67,1]]}}"#,
    )
    .expect("mask");
    assert_eq!(model.detect(&frame, crop, &masks).expect("crop").count(), 0);
}

// @REQ-ING-003 @REQ-DET-001 @REQ-DET-003 @REQ-DET-004 @REQ-MOT-002 @REQ-TRK-004
#[cfg(unix)]
#[tokio::test]
async fn rtsp_mobilenet_crop_projects_before_label_masks_and_tracking() {
    use corvette_domain::Transition;
    use corvette_inference::{I420, ModelError, legacy::MobileNet, regions};
    use corvette_tracking::{Filter, Lifecycle, Masks, Rect, Tracker};
    let picture = color_picture("portrait", rtsp::PORTRAIT, &[(0, rtsp::PHOTO, true)]).await;
    let f = picture.luma;
    let [u, v] = picture.chroma.expect("color");
    let size = (f.stride, f.height);
    assert_eq!(size, (640, 400));
    let frame = I420::from_planes(size, [&f.y, &u, &v]).expect("planes");
    let mut model = MobileNet::load(
        std::path::Path::new("../corvette-inference/fixtures/coral"),
        &[(0, "visitor"), (31, "necktie")],
    )
    .expect("trained graph");
    let motion = Rect {
        left: 344,
        top: 50,
        right: 603,
        bottom: 349,
    };
    let crops = regions(size, (300, 300), &[motion], &[]);
    let [crop]: [Rect; 1] = crops.try_into().expect("one padded crop");
    assert_eq!((crop.left, crop.right), (324, 623));
    let masks = Masks::default();
    assert!(matches!(
        model.detect(&frame, Rect { right: 640, ..crop }, &masks),
        Err(ModelError::Shape)
    ));
    let rows: Vec<_> = model.detect(&frame, crop, &masks).expect("crop").collect();
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!((rows[0].label, rows[1].label), ("visitor", "necktie"));
    for (actual, expected) in rows[0]
        .bbox
        .edges()
        .into_iter()
        .zip([0.50625, 0.135, 0.975, 0.865])
    {
        assert!((actual - expected).abs() < 0.03, "{rows:?}");
    }
    // Both centers are near x=.74 in the camera but x=.50 in the crop.
    let masks = serde_json::from_str(
        r#"{"bay":{"object_label":"necktie","points":[[0.68,0],[0.82,0],[0.82,1],[0.68,1]]}}"#,
    )
    .expect("mask");
    let kept: Vec<_> = model
        .detect(&frame, crop, &masks)
        .expect("masked")
        .collect();
    assert_eq!(kept, rows[..1]);
    let mut tracker =
        Tracker::new(2, 1, Filter::new(0.0..=1., 0.1..=2., 0.5).expect("filter")).expect("tracker");
    let mut lifecycle = Lifecycle::new(f.camera_id, f.start_unix_us).expect("lifecycle");
    let events = lifecycle.tick(&mut tracker, f.pts_us, &kept);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].transition, Transition::Visible);
    assert_eq!(events[0].label, "visitor");
}
