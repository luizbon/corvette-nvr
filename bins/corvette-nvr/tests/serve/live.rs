use super::*;
const MSE: &str = "/api/live/door/mse";
const INDEX: &str = "live/door/index.m3u8";

async fn binary_frame(ws: &mut Ws, expected: &[[u8; 4]]) -> Bytes {
    let Message::Binary(bytes) = timeout(Duration::from_secs(3), ws.next())
        .await
        .expect("missing live frame")
        .expect("open socket")
        .expect("message")
    else {
        panic!("expected binary frame")
    };
    let boxes = corvette_media::parse_top_level_boxes(&bytes).expect("BMFF");
    assert_eq!(boxes.iter().map(|b| b.0).collect::<Vec<_>>(), expected);
    bytes
}
async fn playlist(rest: &mut Rest, cookie: &str) -> String {
    let data = rest
        .fetch("GET", INDEX, cookie, 200, "application/vnd.apple.mpegurl")
        .await;
    String::from_utf8(data.to_vec()).expect("playlist")
}
async fn mp4(rest: &mut Rest, cookie: &str, name: &str) -> Bytes {
    rest.fetch(
        "GET",
        &format!("live/door/{name}"),
        cookie,
        200,
        "video/mp4",
    )
    .await
}
async fn shared_live() {
    let root = tempfile::tempdir().expect("root");
    let (client, camera, path) = camera_fixture(root.path(), "viewers: {guest: [door]}").await;
    bootstrap(&path, PASSWORD, true);
    provision(&path, Some("guest"), VIEWER, true);
    let server = client.start(&path).await;
    let mut active = rtsp::open(&camera, &rtsp::h264()).await.into_inner();
    let cookie = client.sign_in("guest", VIEWER).await;
    let mut rest = client.rest().await;
    for file in ["index.m3u8", "init-1.mp4", "1.m4s"] {
        rest.get(&format!("live/door/{file}"), "", 401).await;
        rest.get(&format!("live/yard/{file}"), &cookie, 403).await;
    }
    assert!(matches!(client.upgrade("", ORIGIN, MSE).await, Err(401)));
    assert!(matches!(
        client.upgrade(&cookie, ORIGIN, "/api/live/yard/mse").await,
        Err(403)
    ));
    assert!(matches!(
        client.upgrade(&cookie, "https://other", MSE).await,
        Err(403)
    ));
    rest.get(INDEX, &cookie, 503).await;
    let mut viewers = Vec::new();
    for _ in 0..10 {
        viewers.push(
            client
                .upgrade(&cookie, ORIGIN, MSE)
                .await
                .expect("authorized MSE"),
        );
    }
    rtsp::send_units(&mut active, &rtsp::AVC[..3], 1).await;
    let init = binary_frame(&mut viewers[0], &[*b"ftyp", *b"moov"]).await;
    let first = binary_frame(&mut viewers[0], &[*b"moof", *b"mdat"]).await;
    for ws in &mut viewers[1..] {
        assert_eq!(binary_frame(ws, &[*b"ftyp", *b"moov"]).await, init);
        assert_eq!(binary_frame(ws, &[*b"moof", *b"mdat"]).await, first);
    }
    let list = playlist(&mut rest, &cookie).await;
    assert!(list.starts_with("#EXTM3U\n#EXT-X-VERSION:7\n"));
    assert!(list.contains("#EXT-X-MEDIA-SEQUENCE:1\n"));
    assert!(
        list.contains("#EXT-X-MAP:URI=\"init-1.mp4\"\n#EXTINF:1.000000,\n1.m4s\n"),
        "{list}"
    );
    assert_eq!(mp4(&mut rest, &cookie, "init-1.mp4").await, init);
    assert_eq!(mp4(&mut rest, &cookie, "1.m4s").await, first);
    rest.get("live/door/2.m4s", &cookie, 404).await;
    let mut late = client
        .upgrade(&cookie, ORIGIN, MSE)
        .await
        .expect("late join");
    assert_eq!(binary_frame(&mut late, &[*b"ftyp", *b"moov"]).await, init);
    assert_eq!(binary_frame(&mut late, &[*b"moof", *b"mdat"]).await, first);
    rtsp::send_units(&mut active, &rtsp::AVC[3..6], 4).await;
    let second = binary_frame(&mut late, &[*b"moof", *b"mdat"]).await;
    assert_ne!(first, second);
    assert_eq!(mp4(&mut rest, &cookie, "2.m4s").await, second);
    let store = root.path().join("recordings");
    recorded(&store, "door", 1).await;
    let db = StorageDb::open(&store.join("index.sqlite")).expect("db");
    let id = CameraId::new("door").expect("cam");
    let rows = db.list_segments_for_camera(&id).expect("rows");
    let payload = |f: &Bytes| {
        let i = corvette_media::parse_top_level_boxes(f).expect("boxes")[0].1;
        f.slice(i + 8..)
    };
    assert_eq!(
        [payload(&first), payload(&second)].concat(),
        recorded_payload(&store, &id, &rows[0])
    );
    drop(db);
    assert!(
        timeout(Duration::from_millis(50), camera.accept())
            .await
            .is_err()
    );
    client.request("logout", &cookie, "", 204).await;
    closed(&mut late).await;
    rest.get("live/door/1.m4s", &cookie, 401).await;
    server.stop(Signal::TERM, true).await;
}
// @REQ-STR-002 @REQ-STR-001 @REQ-SEC-006
#[tokio::test]
async fn authorized_mse_and_hls_share_one_upstream_while_recording() {
    timeout(Duration::from_secs(15), shared_live())
        .await
        .expect("live deadline");
}

async fn start_live(dir: &Path, roles: &str, days: u32) -> (Client, TcpListener, Server) {
    let (client, camera, path) = camera_fixture(dir, "").await;
    let config = fs::read_to_string(&path)
        .expect("config")
        .replace("[record]", roles)
        .replace("continuous_days: 1", &format!("continuous_days: {days}"));
    fs::write(&path, config).expect("live config");
    bootstrap(&path, PASSWORD, true);
    let server = client.start(&path).await;
    (client, camera, server)
}

async fn change_source() {
    let root = tempfile::tempdir().expect("root");
    let (client, camera, server) = start_live(root.path(), "[live]", 0).await;
    let mut active = timeout(Duration::from_secs(3), rtsp::open(&camera, &rtsp::h264()))
        .await
        .expect("live-only source")
        .into_inner();
    let cookie = client.session().await;
    let mut rest = client.rest().await;
    rest.get(INDEX, &cookie, 503).await;
    rtsp::send_units(&mut active, &rtsp::AVC[..3], 1).await;
    // HLS alone can start the shared mux; MSE should then join the latest GOP.
    timeout(Duration::from_secs(2), async {
        loop {
            let response = rest
                .send("GET", INDEX, &cookie, "application/vnd.apple.mpegurl")
                .await;
            if response.status() == 200 {
                break;
            }
            assert_eq!(response.status(), 503);
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("HLS starts without a WebSocket");
    let mut socket = client.upgrade(&cookie, ORIGIN, MSE).await.expect("socket");
    let first = binary_frame(&mut socket, &[*b"ftyp", *b"moov"]).await;
    let _ = binary_frame(&mut socket, &[*b"moof", *b"mdat"]).await;
    drop(active);
    closed(&mut socket).await;
    let mut next = rtsp::open(&camera, rtsp::H265).await.into_inner();
    let mut socket = client
        .upgrade(&cookie, ORIGIN, MSE)
        .await
        .expect("reconnected");
    for g in 0..=13u16 {
        let units = rtsp::HEVC
            .iter()
            .map(|(n, nal, m)| (u32::from(g) * 2 + n, *nal, *m))
            .collect::<Vec<_>>();
        rtsp::send_units(&mut next, &units, g * 2 + 1).await;
        if g == 0 {
            let init = binary_frame(&mut socket, &[*b"ftyp", *b"moov"]).await;
            assert!(init.windows(4).any(|k| k == b"hvcC"));
            assert_ne!(first, init);
            assert_eq!(mp4(&mut rest, &cookie, "init-2.mp4").await, init);
        } else {
            let bytes = binary_frame(&mut socket, &[*b"moof", *b"mdat"]).await;
            assert_eq!(
                bytes,
                mp4(&mut rest, &cookie, &format!("{}.m4s", g + 1)).await
            );
        }
        if g == 1 {
            let list = playlist(&mut rest, &cookie).await;
            assert!(list.contains("1.m4s\n#EXT-X-DISCONTINUITY\n#EXT-X-MAP:URI=\"init-2.mp4\"\n#EXTINF:1.000000,\n2.m4s\n"),"{list}");
        }
    }
    let list = playlist(&mut rest, &cookie).await;
    assert!(
        list.contains("#EXT-X-MEDIA-SEQUENCE:3\n#EXT-X-DISCONTINUITY-SEQUENCE:1\n"),
        "{list}"
    );
    assert_eq!(list.matches("#EXTINF:").count(), 12);
    assert_eq!(mp4(&mut rest, &cookie, "init-1.mp4").await, first);
    assert!(!root.path().join("recordings").exists());
    server.stop(Signal::TERM, true).await;
}
// @REQ-STR-002 @REQ-ING-001
#[tokio::test]
async fn live_only_slides_through_avc_to_hevc_reconnect() {
    timeout(Duration::from_secs(12), change_source())
        .await
        .expect("reconnect deadline");
}

async fn audio_video() {
    let root = tempfile::tempdir().expect("root");
    let (client, camera, server) = start_live(root.path(), "[record, live, audio]", 1).await;
    let mut active = rtsp::open_tracks(&camera, &rtsp::h264(), true)
        .await
        .into_inner();
    let cookie = client.session().await;
    let mut ws = client.upgrade(&cookie, ORIGIN, MSE).await.expect("MSE");
    let mut rest = client.rest().await;
    for n in 0..=4 {
        rtsp::send_units(&mut active, &rtsp::AVC[n..=n], (n + 1) as u16).await;
        if n == 4 {
            break;
        }
        // 48 kHz AAC-LC mono silence, 1024 samples per AU, RFC 3640 headers.
        for i in (n * 24000).div_ceil(1024)..((n + 1) * 24000).div_ceil(1024) {
            let mut bytes = Vec::new();
            rtsp::append_rtp(
                &mut bytes,
                (i + 1) as u16,
                i as u32 * 1024,
                true,
                &[0, 16, 0, 32, 1, 24, 32, 7],
            );
            bytes[1] = 2;
            bytes[5] = 0xe1;
            active.write_all(&bytes).await.expect("audio");
        }
    }
    let init = binary_frame(&mut ws, &[*b"ftyp", *b"moov"]).await;
    let mvhd = init.windows(4).position(|w| w == b"mvhd").expect("mvhd");
    assert_eq!(&init[mvhd + 100..mvhd + 104], &3u32.to_be_bytes());
    let tkhd = init
        .windows(4)
        .enumerate()
        .filter(|(_, s)| *s == b"tkhd")
        .nth(1)
        .expect("audio")
        .0;
    assert_eq!(&init[tkhd + 40..tkhd + 42], &256u16.to_be_bytes());
    for tag in [b"avc1", b"mp4a", b"esds", b"soun", b"smhd"] {
        assert!(init.windows(4).any(|x| x == tag));
    }
    for seq in 1..=2 {
        let data = binary_frame(&mut ws, &[*b"moof", *b"mdat"]).await;
        let runs: Vec<_> = data
            .windows(4)
            .enumerate()
            .filter(|(_, x)| *x == b"trun")
            .map(|(i, _)| i)
            .collect();
        assert_eq!(runs.len(), 2);
        let at = |i: usize| u32::from_be_bytes(data[i..i + 4].try_into().expect("u32"));
        let audio_time = data
            .windows(4)
            .enumerate()
            .filter(|(_, w)| *w == b"tfdt")
            .nth(1)
            .expect("audio tfdt")
            .0;
        assert_eq!(at(audio_time + 12), (seq - 1) * 47 * 1024);
        assert_eq!(at(20), seq);
        assert_eq!(at(runs[0] + 16), 45_000);
        assert_eq!(at(runs[0] + 24), 0x0200_0000);
        assert_eq!(at(runs[0] + 36), 0x0101_0000);
        assert_eq!(at(runs[0] + 8), 2);
        assert_eq!(at(runs[1] + 8), 47);
        assert_eq!(at(runs[1] + 16), 1024);
        assert_eq!(
            &data[at(runs[1] + 12) as usize..],
            &[1, 24, 32, 7].repeat(47)
        );
        assert_eq!(mp4(&mut rest, &cookie, &format!("{seq}.m4s")).await, data);
    }
    let store = root.path().join("recordings");
    recorded(&store, "door", 1).await;
    assert_eq!(
        rest.get("stats", &cookie, 200).await["cameras"]["door"]["packets_received"],
        5
    );
    server.stop(Signal::TERM, true).await;
}
// @REQ-ING-001 @REQ-STR-002 @REQ-REC-001
#[tokio::test]
async fn optional_aac_uses_one_rtsp_session_without_entering_the_video_recorder() {
    timeout(Duration::from_secs(15), audio_video())
        .await
        .expect("AAC deadline");
}

#[path = "privacy.rs"]
mod privacy;

#[path = "hd1080p15.rs"]
mod hd1080p15;

// @REQ-ING-003 @REQ-ING-006 @REQ-STR-001 @REQ-ING-002 @REQ-MOT-001
#[tokio::test]
async fn cpu_decode_requires_opt_in_and_is_independent_of_recording() {
    timeout(Duration::from_secs(15), async {
        for mode in ["detect", "record,detect", "record"] {
            decode_source(mode, false).await;
        }
    })
    .await
    .expect("decode deadline");
}

// @REQ-MOT-002 @REQ-DET-001
#[tokio::test]
async fn masked_motion_does_not_wake_eco_or_change_recording() {
    timeout(Duration::from_secs(8), decode_source("record,detect", true))
        .await
        .expect("masked deadline");
}

/// Eco and recorder health are published by different workers. Readiness
/// requires both observed counters; the caller still asserts `online`.
fn eco_ready(door: &serde_json::Value, skipped: u64) -> bool {
    door["eco_skipped"].as_u64() == Some(skipped)
        && door["packets_received"]
            .as_u64()
            .is_some_and(|received| received > 0)
}

async fn decode_source(roles: &str, masked: bool) {
    let root = tempfile::tempdir().expect("root");
    let main = listener().await;
    let sub = listener().await;
    let path = root.path().join("config.yml");
    let client = fixture(root.path(), |port| {
        let mut cfg = config(port, main.local_addr().expect("main"), "")
            .replace("detect_fps: 7", "decode: true")
            .replace("[record]", &format!("[{roles}]"));
        if masked {
            cfg = cfg.replace(
                "decode: true",
                "decode: true\n    masks: {tree: {points: [[0,0],[1,0],[1,1],[0,1]]}}",
            );
        }
        if roles == "detect" {
            cfg = cfg.replace("continuous_days: 1", "continuous_days: 0");
        }
        if roles == "record" {
            cfg = cfg.replace(
                "}]",
                &format!(
                    "}}, {{url: 'rtsp://{}/sub/', roles: [detect]}}]",
                    sub.local_addr().expect("sub")
                ),
            );
        }
        cfg
    })
    .await;
    bootstrap(&path, PASSWORD, true);
    let server = client.start(&path).await;
    let cookie = client.session().await;
    let mut rest = client.rest().await;
    let mut active = rtsp::camera(&main, rtsp::h264(), &rtsp::AVC[..2]).await;
    let secondary = if roles == "record" {
        Some(rtsp::camera(&sub, rtsp::H265.into(), rtsp::HEVC).await)
    } else {
        None
    };
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        let stats = rest.get("stats", &cookie, 200).await;
        let door = &stats["cameras"]["door"];
        assert!(tokio::time::Instant::now() < deadline, "idle: {door}");
        if eco_ready(door, 1) {
            assert_eq!(door["decoded_frames"], 1);
            assert_eq!(door["keyframe_frames"], 1);
            assert_eq!(door["inter_frames"], 0);
            assert_eq!(door["decode_backend"], "cpu");
            assert_eq!(door["decode_fallback"], false);
            assert_eq!(door["motion_frames"], 0);
            assert_eq!(door["status"], "online");
            assert_eq!(door["decode_errors"], 0);
            break;
        }
        sleep(Duration::from_millis(15)).await;
    }
    drop(secondary);
    // libx264 constrained baseline, same SPS/PPS, 8x8 white square appears on IDR.
    let burst = [
        (
            2,
            "ZYiCP/x8AHFRQABBD/A4ABwAAQHwAIZdwcAA6AAIDxHw//yEgrrw",
            true,
        ),
        (3, "QZo4I5Y=", true),
    ];
    rtsp::send_units(&mut active, &burst, 3).await;
    if roles != "record" {
        loop {
            let stats = rest.get("stats", &cookie, 200).await;
            let door = &stats["cameras"]["door"];
            assert!(tokio::time::Instant::now() < deadline, "burst: {door}");
            if masked && door["eco_skipped"] == 2 {
                assert_eq!(door["motion_frames"], 0);
                assert_eq!(door["detection_regions"], 0);
                break;
            }
            if door["decoded_frames"] == 3 {
                assert!(!masked);
                assert_eq!(door["keyframe_frames"], 2);
                assert_eq!(door["inter_frames"], 1);
                assert!(door["motion_us"].as_u64().expect("motion_us") > 0);
                assert_eq!(door["detection_regions"], 1);
                assert_eq!(door["motion_frames"], 1);
                assert_eq!(door["motion_samples"], 3);
                assert_eq!(door["eco_skipped"], 1);
                break;
            }
            sleep(Duration::from_millis(15)).await;
        }
    }
    rtsp::send_units(&mut active, &rtsp::AVC[4..6], 5).await;
    if roles != "detect" {
        // The first P picture was skipped for analysis, never for recording.
        assert_recorded_unit(root.path(), rtsp::AVC[1].1).await;
    } else {
        assert!(!root.path().join("recordings").exists());
        rest.get(INDEX, &cookie, 503).await;
    }
    assert!(
        timeout(Duration::from_millis(70), main.accept())
            .await
            .is_err()
    );
    rest.call("PUT", "door/privacy", &cookie, 204).await;
    let stats = rest.get("stats", &cookie, 200).await;
    assert_eq!(stats["cameras"]["door"]["decoded_frames"], 0);
    assert_eq!(stats["cameras"]["door"]["eco_skipped"], 0);
    assert_eq!(stats["cameras"]["door"]["motion_frames"], 0);
    assert_eq!(stats["cameras"]["door"]["status"], "private");
    server.stop(Signal::TERM, true).await;
}

async fn assert_recorded_unit(root: &std::path::Path, encoded: &str) {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let dir = root.join("recordings");
    recorded(&dir, "door", 1).await;
    let cam = CameraId::new("door").expect("id");
    let db = StorageDb::open(&dir.join("index.sqlite")).expect("index");
    let rows = db.list_segments_for_camera(&cam).expect("segments");
    let media = recorded_payload(&dir, &cam, &rows[0]);
    let unit = STANDARD.decode(encoded).expect("fixture");
    assert!(media.windows(unit.len()).any(|w| w == unit));
}

fn recorded_tiers(root: &std::path::Path) -> Vec<(u32, u32, bool, bool, u16)> {
    use corvette_storage::{RetentionConfig, effective_retention_days};
    let db = StorageDb::open(&root.join("recordings/index.sqlite")).expect("index");
    let policy = RetentionConfig {
        continuous_days: 1,
        motion_days: 7,
        detections_days: 14,
        alerts_days: 30,
        emergency_free_min_bytes: 0,
        emergency_high_water_bytes: 0,
    };
    db.list_segments_for_camera(&CameraId::new("door").expect("camera"))
        .expect("rows")
        .iter()
        .map(|s| {
            (
                s.motion_count,
                s.object_count,
                s.has_detection,
                s.has_alert,
                effective_retention_days(s, &policy),
            )
        })
        .collect()
}

const QUIET: (u32, u32, bool, bool, u16) = (0, 0, false, false, 1);

// @REQ-DET-003 @REQ-DET-001 @REQ-ING-006 @REQ-REC-001 @REQ-REC-002 @REQ-TRK-004
#[tokio::test]
async fn mobilenet_runs_on_shared_rtsp_without_changing_recording() {
    timeout(Duration::from_secs(90), async {
        let root = tempfile::tempdir().expect("root");
        let main = listener().await;
        let path = root.path().join("config.yml");
        fs::copy(
            "../../crates/corvette-inference/fixtures/coral/mobilenet.tflite",
            root.path().join("mobilenet.tflite"),
        )
        .expect("pinned model");
        let client = fixture(root.path(), |port| {
            config(port, main.local_addr().expect("main"), "")
                .replace(
                    "detect_fps: 7",
                    "decode: true\n    mobilenet: true\n    motion: {threshold: 8}\n    zones: {porch: {points: [[0,0],[1,0],[1,1],[0,1]], objects: [person]}}",
                )
                .replace("[record]", "[record,detect]")
        })
        .await;
        bootstrap(&path, PASSWORD, true);
        let server = client.start(&path).await;
        let cookie = client.session().await;
        let mut rest = client.rest().await;
        // Black reference, then a single change. Repeat IDRs to keep the stream
        // online even under debug instrumentation and slow CPU inference.
        let mut source = rtsp::camera(
            &main,
            rtsp::PORTRAIT.into(),
            &[
                (0, include_str!("black.idr.b64"), true),
                (1, rtsp::PHOTO, true),
                (4, rtsp::PHOTO, true),
            ],
        )
        .await;
        assert_recorded_unit(root.path(), rtsp::PHOTO).await;
        for seq in 4.. {
            let stats = rest.get("stats", &cookie, 200).await;
            let door = &stats["cameras"]["door"];
            assert_eq!(door["inference_errors"], 0, "{door}");
            if door["inference_runs"] == 1 {
                assert_eq!(door["decode_dropped"], 0, "{door}");
                assert_eq!(door["decode_backend"], "cpu");
                assert_eq!(door["decode_fallback"], false);
                assert!(door["model_load_us"].as_u64().expect("load") > 1);
                for field in [
                    "decode_us",
                    "keyframe_decode_us",
                    "motion_us",
                    "decode_wait_us",
                ] {
                    assert!(door[field].as_u64().expect("duration") > 0, "{door}");
                }
                assert_eq!(door["inference_busy"], 0);
                assert_eq!(door["detections"], 2, "{door}");
                assert!(door["inference_us"].as_u64().expect("elapsed") > 0);
                attributes::label_person(root.path(), &client, &mut rest, &cookie).await;
                break;
            }
            sleep(Duration::from_millis(500)).await;
            rtsp::send_units(&mut source, &[(u32::from(seq) + 1, rtsp::PHOTO, true)], seq).await;
        }
        rest.call("PUT", "door/privacy", &cookie, 204).await;
        rest.create("events/door/stale/sub_label", &cookie, json!({"sub_label":"held"}), ORIGIN, 503).await;
        let stats = rest.get("stats", &cookie, 200).await;
        for key in [
            "inference_runs",
            "inference_us",
            "detections",
            "model_load_us",
            "decode_us",
            "keyframe_decode_us",
            "inter_decode_us",
            "va_open_us",
            "va_reset_us",
            "va_submit_us",
            "va_output_us",
            "motion_us",
            "keyframe_frames",
            "inter_frames",
            "decode_wait_us",
        ] {
            assert_eq!(stats["cameras"]["door"][key], 0);
        }
        assert_eq!(stats["cameras"]["door"]["decode_backend"], "none");
        assert_eq!(stats["cameras"]["door"]["decode_fallback"], false);
        server.stop(Signal::TERM, true).await;
        // The hold discarded the unpublished best frame with its admission.
        assert_eq!(snapshots::files(root.path()), Vec::<String>::new());
        let tiers = recorded_tiers(root.path());
        assert_eq!(tiers[0], (1, 2, true, false, 14));
        assert!(tiers.len() >= 2);
        assert!(tiers[1..].iter().all(|tier| *tier == QUIET), "{tiers:?}");
    })
    .await
    .expect("inference deadline");
}

// @REQ-REC-002 @REQ-ING-006
#[tokio::test]
async fn mobilenet_independent_rtsp_enriches_recording_retention() {
    timeout(Duration::from_secs(90), async {
        let root = tempfile::tempdir().expect("root");
        let record = listener().await;
        let detect = listener().await;
        let path = root.path().join("config.yml");
        fs::copy(
            "../../crates/corvette-inference/fixtures/coral/mobilenet.tflite",
            root.path().join("mobilenet.tflite"),
        )
        .expect("pinned model");
        let client = fixture(root.path(), |port| {
            config(port, record.local_addr().expect("record"), "")
                .replace("segment_seconds: 2", "segment_seconds: 60")
                .replace(
                    "detect_fps: 7",
                    "decode: true\n    mobilenet: true\n    motion: {threshold: 8}",
                )
                .replace(
                    "}]",
                    &format!(
                        "}}, {{url: 'rtsp://{}/detect/', roles: [detect]}}]",
                        detect.local_addr().expect("detect")
                    ),
                )
        })
        .await;
        bootstrap(&path, PASSWORD, true);
        let server = client.start(&path).await;
        let cookie = client.session().await;
        let mut rest = client.rest().await;
        let units = [
            (0, include_str!("black.idr.b64"), true),
            (1, rtsp::PHOTO, true),
            (4, rtsp::PHOTO, true),
        ];
        let mut recorded = rtsp::camera(&record, rtsp::PORTRAIT.into(), &units).await;
        let mut detected = rtsp::camera(&detect, rtsp::PORTRAIT.into(), &units).await;
        for seq in 4.. {
            rtsp::send_units(
                &mut recorded,
                &[(u32::from(seq) + 1, rtsp::PHOTO, true)],
                seq,
            )
            .await;
            rtsp::send_units(
                &mut detected,
                &[(u32::from(seq) + 1, rtsp::PHOTO, true)],
                seq,
            )
            .await;
            let stats = rest.get("stats", &cookie, 200).await;
            let door = &stats["cameras"]["door"];
            assert_eq!(door["inference_errors"], 0, "{door}");
            if door["inference_runs"] == 1 {
                assert_eq!(door["detections"], 2, "{door}");
                break;
            }
            sleep(Duration::from_millis(100)).await;
        }
        server.stop(Signal::TERM, true).await;
        let tiers = recorded_tiers(root.path());
        assert!(
            tiers.iter().any(|tier| tier.1 > 0 && tier.2),
            "independent detection did not enrich a recording: {tiers:?}"
        );
    })
    .await
    .expect("independent RTSP deadline");
}

// @REQ-ING-002 @REQ-ING-003 @REQ-REC-001 @REQ-MOT-001 @REQ-REC-002
#[tokio::test]
async fn hd_1080p_inter_frame_separates_decode_motion_skips_and_recording() {
    timeout(Duration::from_secs(30), async {
        let root = tempfile::tempdir().expect("root");
        let main = listener().await;
        let path = root.path().join("config.yml");
        let client = fixture(root.path(), |port| {
            config(port, main.local_addr().expect("main"), "")
                .replace(
                    "detect_fps: 7",
                    "decode: true\n    hwaccel: vaapi\n    detect_fps: 1\n    motion: {threshold: 8}",
                )
                .replace("[record]", "[record,detect]")
        })
        .await;
        bootstrap(&path, PASSWORD, true);
        let server = client.start(&path).await;
        let cookie = client.session().await;
        let mut rest = client.rest().await;

        let mut active = rtsp::open(&main, hd1080p15::FORMAT).await.into_inner();
        // GOP 1: black 1080p IDR + two P-frames at 15 fps (6000 ticks/frame at 90 kHz).
        let gop1 = [
            (0, hd1080p15::BLACK_IDR, true),
            (1, hd1080p15::BLACK_P1, true),
            (2, hd1080p15::BLACK_P2, true),
        ];
        rtsp::send_units_at_rate(&mut active, &gop1, 1, 6_000).await;

        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            let stats = rest.get("stats", &cookie, 200).await;
            let door = &stats["cameras"]["door"];
            assert!(tokio::time::Instant::now() < deadline, "1080p idle: {door}");
            if eco_ready(door, 2) {
                assert_eq!(door["keyframe_frames"], 1);
                assert_eq!(door["inter_frames"], 0);
                assert_eq!(door["decoded_frames"], 1);
                assert!(door["keyframe_decode_us"].as_u64().expect("kf_us") > 0);
                assert_eq!(door["inter_decode_us"], 0);
                assert_eq!(door["motion_frames"], 0);
                assert_eq!(door["decode_errors"], 0);
                assert_eq!(door["decode_dropped"], 0);
                assert!(door["va_open_us"].as_u64().expect("device open") > 0);
                assert_eq!(door["va_reset_us"], 0);
                assert_eq!(door["keyframe_decode_us"], door["decode_us"]);
                assert_eq!(door["decode_codec"], "h264");
                assert_eq!(door["decode_requested"], "vaapi");
                assert_eq!(door["decode_pending"], false);
                assert_eq!(door["va_reuses"], 0);
                if door["decode_fallback"] == true {
                    assert_eq!(door["decode_backend"], "cpu");
                    assert_eq!(door["decode_fallbacks"], 1);
                    assert_eq!(door["decode_last_failure"], "vaapi_open");
                    assert_eq!(door["va_last_open_failure"]["codec"], "h264");
                    if !cfg!(target_os = "linux") {
                        assert_eq!(door["va_last_open_failure"]["stage"], "platform");
                    }
                } else {
                    assert_eq!(door["decode_backend"], "vaapi");
                    assert_eq!(door["decode_fallbacks"], 0);
                    assert!(door["va_last_open_failure"].is_null());
                    assert_eq!(door["decode_last_failure"], "none");
                }
                if cfg!(not(target_os = "linux")) {
                    assert_eq!(door["decode_backend"], "cpu");
                    assert_eq!(door["decode_fallback"], true);
                }
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }

        // GOP 2 (2.0 s later at 15 fps, rotating the 2 s recording segment): white square IDR wakes Eco burst, followed by two P-frames.
        let gop2 = [
            (30, hd1080p15::MOTION_IDR, true),
            (31, hd1080p15::MOTION_P1, true),
            (32, hd1080p15::MOTION_P2, true),
        ];
        rtsp::send_units_at_rate(&mut active, &gop2, 4, 6_000).await;

        loop {
            let stats = rest.get("stats", &cookie, 200).await;
            let door = &stats["cameras"]["door"];
            assert!(tokio::time::Instant::now() < deadline, "1080p burst: {door}");
            if door["inter_frames"].as_u64().expect("inter") >= 2 {
                assert_eq!(door["keyframe_frames"], 2);
                assert_eq!(door["motion_samples"], 2);
                assert_eq!(door["decoded_frames"], 4);
                assert_eq!(door["eco_skipped"], 2);
                assert!(door["keyframe_decode_us"].as_u64().expect("kf_us") > 0);
                assert!(door["inter_decode_us"].as_u64().expect("inter_us") > 0);
                assert!(door["motion_us"].as_u64().expect("motion_us") > 0);
                assert!(door["decode_wait_us"].as_u64().expect("wait_us") > 0);
                assert!(door["motion_frames"].as_u64().expect("motion") >= 1);
                assert!(door["detection_regions"].as_u64().expect("regions") >= 1);
                assert_eq!(door["inference_runs"], 0);
                assert_eq!(door["decode_errors"], 0);
                assert_eq!(door["decode_dropped"], 0);
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }

        // Original encoded 1080p P-frame bytes must be preserved on the recording path.
        assert_recorded_unit(root.path(), hd1080p15::BLACK_P1).await;

        rest.call("PUT", "door/privacy", &cookie, 204).await;
        let stats = rest.get("stats", &cookie, 200).await;
        let door = &stats["cameras"]["door"];
        assert_eq!(door["decode_requested"], "none");
        assert_eq!(door["decode_last_failure"], "none");
        assert!(door["decode_codec"].is_null());
        assert!(door["va_last_open_failure"].is_null());
        assert_eq!(door["decode_pending"], false);
        assert_eq!(door["decode_fallbacks"], 0);
        assert_eq!(door["va_reuses"], 0);
        assert_eq!(door["decode_backend"], "none");
        assert_eq!(door["decode_fallback"], false);
        for key in [
            "decoded_frames",
            "keyframe_frames",
            "inter_frames",
            "keyframe_decode_us",
            "inter_decode_us",
            "va_open_us", "va_reset_us", "va_submit_us", "va_output_us",
            "motion_us",
            "eco_skipped",
            "motion_frames",
        ] {
            assert_eq!(door[key], 0, "{key}: {door}");
        }
        server.stop(Signal::TERM, true).await;
        assert_eq!(recorded_tiers(root.path()), [QUIET, (1,0,false,false,7)]);
    })
    .await
    .expect("1080p inter-frame deadline");
}

#[cfg(test)]
mod eco_readiness_tests {
    use super::eco_ready;
    use serde_json::json;

    // @REQ-ING-002
    #[test]
    fn decode_first_without_recorder_health_waits() {
        let door = json!({"eco_skipped": 1, "packets_received": 0, "status": "offline"});
        assert!(!eco_ready(&door, 1));
    }

    // @REQ-ING-002
    #[test]
    fn recorder_first_without_decode_waits() {
        let door = json!({"eco_skipped": 0, "packets_received": 2, "status": "offline"});
        assert!(!eco_ready(&door, 1));
        assert!(!eco_ready(&door, 2));
    }

    // @REQ-ING-002
    #[test]
    fn both_prerequisites_enter_the_ready_block() {
        let door = json!({"eco_skipped": 1, "packets_received": 2, "status": "offline"});
        assert!(eco_ready(&door, 1));
        assert!(!eco_ready(&door, 2));
        let door = json!({"eco_skipped": 2, "packets_received": 2, "status": "offline"});
        assert!(eco_ready(&door, 2));
    }

    // @REQ-ING-002
    #[test]
    fn missing_recorder_health_never_enters_the_ready_block() {
        for door in [
            json!({"eco_skipped": 1}),
            json!({"eco_skipped": 1, "packets_received": null}),
            json!({"eco_skipped": 1, "packets_received": 0}),
        ] {
            assert!(!eco_ready(&door, 1));
        }
    }
}

#[path = "attributes.rs"]
mod attributes;

#[path = "snapshots.rs"]
mod snapshots;
