use super::*;

// @REQ-UI-003 @REQ-SEC-006
#[tokio::test]
async fn favorites_survive_login_but_never_cross_camera_or_account_boundaries() {
    let root = tempfile::tempdir().expect("root");
    let (client, _camera, path) = camera_fixture(root.path(), "viewers: {guest: [door]}").await;
    bootstrap(&path, PASSWORD, true);
    provision(&path, Some("guest"), VIEWER, true);
    let server = client.start(&path).await;
    let mut api = client.rest().await;
    let shell = api.send("GET", "/", "", "text/html").await;
    assert_eq!(shell.status(), 200);
    assert_eq!(shell.headers()["x-frame-options"], "DENY");
    assert_eq!(shell.headers()["x-content-type-options"], "nosniff");
    let html = shell.into_body().collect().await.expect("html").to_bytes();
    assert!(
        std::str::from_utf8(&html)
            .expect("utf8")
            .contains("/live.js")
    );
    for path in [
        "/index.html",
        "/live.js.gz",
        "/private",
        "/api/live/door/mse",
    ] {
        assert_eq!(api.send("GET", path, "", "*/*").await.status(), 401);
    }
    api.get("favorites", "", 401).await;
    async fn presence(api: &mut Rest, cookie: &str) -> Bytes {
        let reply = api
            .send("GET", "/session", cookie, "application/json")
            .await;
        assert_eq!(reply.headers()["cache-control"], "no-store");
        reply
            .into_body()
            .collect()
            .await
            .expect("session")
            .to_bytes()
    }
    assert_eq!(presence(&mut api, "").await, "false");
    let guest = client.sign_in("guest", VIEWER).await;
    assert_eq!(presence(&mut api, &guest).await, "true");
    let save = r#"{"username":"guest","cameras":["door"]}"#;
    for (body, status) in [
        (save, 204),
        (r#"{"username":"admin","cameras":[]}"#, 403),
        (r#"{"username":"guest","cameras":["door","yard"]}"#, 403),
        (r#"{"username":"guest","cameras":["../"]}"#, 422),
    ] {
        client.request("favorites", &guest, body, status).await;
    }
    client.request("logout", &guest, "", 204).await;
    assert_eq!(presence(&mut api, &guest).await, "false");
    client.request("favorites", &guest, save, 401).await;
    let other = client.session().await;
    assert_eq!(api.get("favorites", &other, 200).await, json!([]));
    let guest = client.sign_in("guest", VIEWER).await;
    assert_eq!(api.get("favorites", &guest, 200).await, json!(["door"]));
    server.stop(Signal::TERM, true).await;
}

/// Announce the fixture, then serve until Playwright closes stdin.
async fn browse(dir: &std::path::Path, client: &Client) {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let cert = STANDARD.encode(fs::read(dir.join("chain.pem")).expect("certificate"));
    println!("BROWSER https://{} {cert}", client.addr);
    tokio::task::spawn_blocking(|| std::io::stdin().read_line(&mut String::new()))
        .await
        .expect("stdin task")
        .expect("stdin");
}

/// Write native segments of synthetic black video at two frames per second.
/// `clock_us` is the camera's stream time of the first frame.
fn archive(root: &std::path::Path, wide: bool, start_s: i64, clock_us: i64, seconds: i64) {
    use base64::{Engine, engine::general_purpose::STANDARD};
    use corvette_media::{
        EncodedPacket, MediaCodec, StreamDescriptor, VideoDimensions, VideoStream,
    };
    use corvette_storage::{RecorderConfig, SegmentRecorder};
    let decode = |text: &str| STANDARD.decode(text).expect("fixture NAL");
    let (sps, idr, width) = if wide {
        (rtsp::AVC[6].1, rtsp::AVC[8].1, 64)
    } else {
        ("Z0LACtkJbARAAAADAEAAAAMBA8SJkg==", rtsp::AVC[0].1, 32)
    };
    let (sps, pps) = (decode(sps), decode("aMuDyyA="));
    let mut avcc = vec![1, sps[1], sps[2], sps[3], 0xff, 0xe1, 0, sps.len() as u8];
    avcc.extend_from_slice(&sps);
    avcc.extend_from_slice(&[1, 0, pps.len() as u8]);
    avcc.extend_from_slice(&pps);
    let camera = CameraId::new("door").expect("camera");
    let descriptor = StreamDescriptor {
        codec: MediaCodec::H264,
        dimensions: Some(VideoDimensions::new(width, 32).expect("size")),
        clock_rate: 90_000,
        extradata: Bytes::from(avcc),
    };
    let mut recorder = SegmentRecorder::new(RecorderConfig {
        camera_id: camera.clone(),
        recordings_root: root.to_path_buf(),
        segment_duration_us: 10_000_000,
        codec: descriptor.codec,
        dimensions: descriptor.dimensions.expect("size"),
        timescale: descriptor.clock_rate,
        extradata: descriptor.extradata.clone(),
    })
    .expect("recorder");
    let video = std::sync::Arc::new(VideoStream {
        parameters: None,
        start_unix_us: start_s * 1_000_000 - clock_us,
        descriptor,
    });
    let nal = decode(idr);
    let mut payload = (nal.len() as u32).to_be_bytes().to_vec();
    payload.extend_from_slice(&nal);
    for frame in 0..seconds * 2 {
        let pts_us = clock_us + frame * 500_000;
        let packet = EncodedPacket {
            camera_id: camera.clone(),
            role: corvette_domain::StreamRole::Record,
            codec: MediaCodec::H264,
            video: Some(video.clone()),
            pts_us,
            dts_us: pts_us,
            is_keyframe: true,
            payload: payload.clone().into(),
        };
        recorder
            .push_packet(&std::sync::Arc::new(packet))
            .expect("sample");
    }
    recorder.flush().expect("flush");
}

// @REQ-REC-008: twenty seconds, one minute without footage, then ten seconds
// after a reconnect with a restarted clock and another resolution.
#[tokio::test]
#[ignore = "driven by web/tests/recordings.spec.ts"]
async fn recordings_fixture() {
    let root = tempfile::tempdir().expect("root");
    let dir = root.path();
    let (client, _camera, path) = camera_fixture(dir, "viewers: {guest: [door, yard]}").await;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_secs() as i64;
    let start = now - now % 3600 - 7200 + 600;
    let recordings = dir.join("recordings");
    fs::create_dir(&recordings).expect("archive");
    archive(&recordings, false, start, 7_300_000, 20);
    archive(&recordings, true, start + 80, 0, 10);
    bootstrap(&path, PASSWORD, true);
    provision(&path, Some("guest"), VIEWER, true);
    let server = client.start(&path).await;
    browse(dir, &client).await;
    server.stop(Signal::TERM, true).await;
}

// @REQ-UI-003: Playwright owns stdin. Reuse the same two-frame GOP as the recorder tests.
#[tokio::test]
#[ignore = "driven by web/tests/live.spec.ts"]
async fn browser_fixture() {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let root = tempfile::tempdir().expect("root");
    let dir = root.path();
    let door = listener().await;
    let yard = listener().await;
    let client = fixture(dir, |port| format!(
        "https: {{port: {port}, certificate: chain.pem, private_key: key.pem, viewers: {{guest: [door, yard]}}}}\ncameras:\n  door: {{streams: [{{url: 'rtsp://{}/door/', roles: [live]}}]}}\n  yard: {{streams: [{{url: 'rtsp://{}/yard/', roles: [live]}}]}}\n  private: {{enabled: false}}\n",
        door.local_addr().expect("door"), yard.local_addr().expect("yard")
    )).await;
    let path = dir.join("config.yml");
    bootstrap(&path, PASSWORD, true);
    provision(&path, Some("guest"), VIEWER, true);
    let server = client.start(&path).await;
    // Independent tasks allow a held source to disconnect and later reconnect.
    async fn stream(camera: TcpListener) {
        use tokio::io::AsyncWriteExt;
        loop {
            // A hold may outlast the handshake helper's four-second accept deadline.
            let mut socket = rtsp::negotiate(
                camera.accept().await.expect("accept").0,
                &rtsp::h264(),
                false,
            )
            .await
            .into_inner();
            let mut tick = tokio::time::interval(Duration::from_millis(500));
            for n in 0_u16..240 {
                tick.tick().await;
                let nal = STANDARD
                    .decode(rtsp::AVC[usize::from(n % 2)].1)
                    .expect("frame");
                let mut packet = Vec::new();
                rtsp::append_rtp(&mut packet, n + 1, u32::from(n) * 45000, true, &nal);
                if socket.write_all(&packet).await.is_err() {
                    break;
                }
            }
        }
    }
    let tasks = [door, yard].map(|camera| tokio::spawn(stream(camera)));
    browse(dir, &client).await;
    for task in tasks {
        task.abort();
        assert!(task.await.expect_err("still serving").is_cancelled());
    }
    server.stop(Signal::TERM, true).await;
}

/// One keyframe a minute, two frames a second, starting 50 seconds before an
/// hour. See `sparse.sh` for how the video was made.
fn sparse_archive(root: &std::path::Path, start_s: i64) {
    use corvette_media::{
        EncodedPacket, MediaCodec, StreamDescriptor, VideoDimensions, VideoStream,
    };
    use corvette_storage::{RecorderConfig, SegmentRecorder};
    let stream = include_bytes!("sparse.h264");
    let starts: Vec<_> = (0..stream.len() - 3)
        .filter(|&i| stream[i..i + 3] == [0, 0, 1])
        .collect();
    let nals: Vec<&[u8]> = starts
        .iter()
        .enumerate()
        .map(|(n, &at)| {
            let end = starts.get(n + 1).map_or(stream.len(), |&next| next);
            let nal = &stream[at + 3..end];
            &nal[..nal.iter().rposition(|&b| b != 0).expect("NAL") + 1]
        })
        .collect();
    let find = |kind| *nals.iter().find(|nal| nal[0] & 31 == kind).expect("NAL");
    let (sps, pps) = (find(7), find(8));
    let mut avcc = vec![1, sps[1], sps[2], sps[3], 0xff, 0xe1, 0, sps.len() as u8];
    avcc.extend_from_slice(sps);
    avcc.extend_from_slice(&[1, 0, pps.len() as u8]);
    avcc.extend_from_slice(pps);
    let camera = CameraId::new("door").expect("camera");
    let descriptor = StreamDescriptor {
        codec: MediaCodec::H264,
        dimensions: Some(VideoDimensions::new(32, 32).expect("size")),
        clock_rate: 90_000,
        extradata: Bytes::from(avcc),
    };
    let mut recorder = SegmentRecorder::new(RecorderConfig {
        camera_id: camera.clone(),
        recordings_root: root.to_path_buf(),
        segment_duration_us: 10_000_000,
        codec: descriptor.codec,
        dimensions: descriptor.dimensions.expect("size"),
        timescale: descriptor.clock_rate,
        extradata: descriptor.extradata.clone(),
    })
    .expect("recorder");
    let video = std::sync::Arc::new(VideoStream {
        parameters: None,
        start_unix_us: start_s * 1_000_000,
        descriptor,
    });
    let frames = nals.iter().filter(|nal| matches!(nal[0] & 31, 1 | 5));
    for (pts_us, nal) in (0..).step_by(500_000).zip(frames) {
        let mut payload = (nal.len() as u32).to_be_bytes().to_vec();
        payload.extend_from_slice(nal);
        let packet = EncodedPacket {
            camera_id: camera.clone(),
            role: corvette_domain::StreamRole::Record,
            codec: MediaCodec::H264,
            video: Some(video.clone()),
            pts_us,
            dts_us: pts_us,
            is_keyframe: nal[0] & 31 == 5,
            payload: payload.into(),
        };
        recorder
            .push_packet(&std::sync::Arc::new(packet))
            .expect("sample");
    }
    recorder.flush().expect("flush");
}

// @REQ-REC-008 @REQ-REC-001
#[tokio::test]
#[ignore = "driven by web/tests/recordings.spec.ts"]
async fn sparse_keyframes_fixture() {
    let root = tempfile::tempdir().expect("root");
    let dir = root.path();
    let (client, _camera, path) = camera_fixture(dir, "viewers: {guest: [door]}").await;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_secs() as i64;
    let recordings = dir.join("recordings");
    fs::create_dir(&recordings).expect("archive");
    sparse_archive(&recordings, now - now % 3600 - 3600 - 50);
    bootstrap(&path, PASSWORD, true);
    provision(&path, Some("guest"), VIEWER, true);
    let server = client.start(&path).await;
    browse(dir, &client).await;
    server.stop(Signal::TERM, true).await;
}
