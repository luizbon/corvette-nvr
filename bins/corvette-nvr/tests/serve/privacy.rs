use super::*;
use std::cell::Cell;

const HOLD: &str = "door/privacy";

async fn no_attempt(camera: &TcpListener, wait: Duration) {
    assert!(
        timeout(wait, camera.accept()).await.is_err(),
        "unexpected connection"
    );
}

// @REQ-ING-006 @REQ-UI-009 @REQ-INT-006
#[tokio::test]
async fn private_during_backoff_and_restart() {
    let root = tempfile::tempdir().expect("root");
    let (client, camera, path) = camera_fixture(
        root.path(),
        "allowed_cameras: [door, yard]\n  viewers: {guest: [door]}",
    )
    .await;
    bootstrap(&path, PASSWORD, true);
    provision(&path, Some("guest"), VIEWER, true);
    let server = client.start(&path).await;
    let admin = client.session().await;
    let viewer = client.sign_in("guest", VIEWER).await;
    let mut api = client.rest().await;
    api.call("POST", HOLD, "", 401).await;
    api.call("POST", HOLD, &viewer, 403).await;
    api.call("POST", HOLD, &admin, 409).await;
    api.call("PUT", HOLD, "", 401).await;
    api.call("PUT", HOLD, &viewer, 403).await;
    api.call("PUT", "lobby/privacy", &admin, 403).await;
    drop(
        timeout(Duration::from_secs(3), camera.accept())
            .await
            .expect("connection deadline")
            .expect("normal first attempt"),
    );
    sleep(Duration::from_millis(100)).await;
    api.get("live-view", "", 401).await;
    let snapshot = json!({"username":"guest","cameras":{"door":1}});
    assert_eq!(api.get("live-view", &viewer, 200).await, snapshot);
    api.call("PUT", HOLD, &admin, 204).await;
    let empty = json!({"username":"guest","cameras":{}});
    assert_eq!(api.get("live-view", &viewer, 200).await, empty);
    api.call("DELETE", HOLD, &viewer, 403).await;
    api.call("PUT", "yard/privacy", &admin, 204).await;
    let stats = api.get("stats", &viewer, 200).await;
    assert_eq!(stats["cameras"]["door"]["status"], "private");
    assert!(stats["cameras"].get("yard").is_none());
    no_attempt(&camera, Duration::from_millis(1100)).await;
    let log = server.stop(Signal::TERM, true).await;
    assert!(log.contains("camera_privacy"));
    assert!(log.contains("1 restarts"), "{log}");
    let server = client.start(&path).await;
    let admin = client.session().await;
    let mut api = client.rest().await;
    assert_eq!(
        api.get("stats", &admin, 200).await["cameras"]["door"]["status"],
        "private"
    );
    api.call("DELETE", "yard/privacy", &admin, 204).await;
    no_attempt(&camera, Duration::from_millis(150)).await;
    let log = server.stop(Signal::TERM, true).await;
    assert!(!log.contains("restarting"));
    assert!(!log.contains("Offline"));
    let cfg = fs::read_to_string(&path)
        .expect("read")
        .replace("detect_fps: 7", "privacy_hold: true");
    fs::write(&path, cfg).expect("independent hold");
    let server = client.start(&path).await;
    let admin = client.session().await;
    let mut api = client.rest().await;
    api.call("DELETE", HOLD, &admin, 204).await;
    assert_eq!(
        api.get("live-view", &admin, 200).await["cameras"],
        json!({})
    );
    assert_eq!(
        api.get("stats", &admin, 200).await["cameras"]["door"]["status"],
        "private"
    );
    no_attempt(&camera, Duration::from_millis(150)).await;
    server.stop(Signal::TERM, true).await;
}

// @REQ-UI-009 @REQ-ING-006 @REQ-STR-005 @REQ-STR-002
#[tokio::test]
async fn hold_revokes_media_and_resumes_one_fresh_session() {
    let phase = Cell::new("camera and viewer setup");
    timeout(Duration::from_secs(15), exercise_hold(&phase))
        .await
        .unwrap_or_else(|_| panic!("privacy deadline: {}", phase.get()));
}

async fn exercise_hold(phase: &Cell<&'static str>) {
    use base64::{Engine, engine::general_purpose::STANDARD};
    use tokio::io::AsyncReadExt;
    let root = tempfile::tempdir().expect("root");
    let door = listener().await;
    let yard = listener().await;
    let addr = crate::restream::local_addr().await;
    let client = fixture(root.path(), |port| {
        let base = config(port, door.local_addr().expect("door"), "").replace(
            "yard: {enabled: false}",
            &format!(
                "yard:\n    streams: [{{url: 'rtsp://{}/video/', roles: [live]}}]",
                yard.local_addr().expect("yard")
            ),
        );
        format!(
            "{base}restream:\n  port: {}\n  streams: {{door: {}}}\n",
            addr.port(),
            crate::restream::PASSWORD
        )
    })
    .await;
    let path = root.path().join("config.yml");
    bootstrap(&path, PASSWORD, true);
    let server = client.start(&path).await;
    let mut active = rtsp::open(&door, &rtsp::h264()).await.into_inner();
    let mut sibling = rtsp::open(&yard, &rtsp::h264()).await.into_inner();
    let admin = client.session().await;
    let mut api = client.rest().await;
    let mut viewer = client.upgrade(&admin, ORIGIN, MSE).await.expect("MSE");
    let mut other = client
        .upgrade(&admin, ORIGIN, "/api/live/yard/mse")
        .await
        .expect("other");
    phase.set("RTSP PLAY");
    let mut tcp = crate::restream::Viewer::connect(addr).await;
    let mut frame = 0;
    tokio::select! {
        _ = tcp.play("door", "H264/90000", "RTP/AVP/TCP;unicast;interleaved=2-3") => (),
        _ = async { loop {
            sleep(Duration::from_millis(40)).await;
            rtsp::send_units(&mut active, &[(frame, rtsp::AVC[1].1, true)], frame as u16+1).await;
            frame += 1;
        } } => unreachable!(),
    }
    let units: Vec<_> = rtsp::AVC[..3]
        .iter()
        .map(|&(n, data, end)| (frame + n, data, end))
        .collect();
    rtsp::send_units(&mut active, &units, frame as u16 + 1).await;
    phase.set("RTSP first IDR before hold");
    let packet = tcp.frame().await;
    assert_eq!(&packet[12..], STANDARD.decode(rtsp::AVC[0].1).expect("IDR"));
    phase.set("MSE and playlist before hold");
    binary_frame(&mut viewer, &[*b"ftyp", *b"moov"]).await;
    binary_frame(&mut viewer, &[*b"moof", *b"mdat"]).await;
    assert!(playlist(&mut api, &admin).await.contains("1.m4s"));
    phase.set("hold and revoke");
    api.call("PUT", HOLD, &admin, 204).await;
    closed(&mut viewer).await;
    tcp.socket
        .read_to_end(&mut Vec::new())
        .await
        .expect("RTSP stopped");
    let rows = api.get("door/recordings", &admin, 200).await;
    assert_eq!(rows.as_array().expect("history").len(), 1);
    api.call("PUT", HOLD, &admin, 204).await;
    assert_eq!(
        api.get("stats", &admin, 200).await["cameras"]["door"]["packets_received"],
        0
    );
    api.get("live/door/1.m4s", &admin, 503).await;
    assert!(matches!(
        client.upgrade(&admin, ORIGIN, MSE).await,
        Err(503)
    ));
    phase.set("sibling during hold");
    rtsp::send_units(&mut sibling, &rtsp::AVC[..3], 1).await;
    binary_frame(&mut other, &[*b"ftyp", *b"moov"]).await;
    binary_frame(&mut other, &[*b"moof", *b"mdat"]).await;
    no_attempt(&door, Duration::from_millis(100)).await;
    phase.set("fresh generation after release");
    api.call("DELETE", HOLD, &admin, 204).await;
    let mut fresh = rtsp::open(&door, &rtsp::h264()).await.into_inner();
    api.call("DELETE", HOLD, &admin, 204).await;
    assert_eq!(
        api.get("live-view", &admin, 200).await["cameras"],
        json!({"door":2,"yard":1})
    );
    api.get("live/door/1.m4s", &admin, 404).await;
    api.get("live/door/init-1.mp4", &admin, 404).await;
    let mut v = client
        .upgrade(&admin, ORIGIN, MSE)
        .await
        .expect("new viewer");
    rtsp::send_units(&mut fresh, &rtsp::AVC[1..2], 1).await;
    assert!(timeout(Duration::from_millis(80), v.next()).await.is_err());
    rtsp::send_units(&mut fresh, &rtsp::AVC[2..5], 2).await;
    binary_frame(&mut v, &[*b"ftyp", *b"moov"]).await;
    binary_frame(&mut v, &[*b"moof", *b"mdat"]).await;
    assert!(playlist(&mut api, &admin).await.contains("2.m4s"));
    no_attempt(&door, Duration::from_millis(100)).await;
    let log = server.stop(Signal::TERM, true).await;
    assert!(!log.contains("restarting"), "{log}");
}
