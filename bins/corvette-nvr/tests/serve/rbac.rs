use super::*;

async fn deny_management(rest: &mut Rest, cookie: &str) {
    for (method, path) in [
        ("POST", "config"),
        ("PUT", "config/set"),
        ("PATCH", "config"),
        ("DELETE", "door/recordings"),
        ("POST", "media/sync"),
        ("GET", "media/sync/current"),
        ("POST", "events/opaque/snapshot.jpg"),
        ("GET", "exports/opaque/download"),
        ("GET", "live/yard/index.m3u8"),
        ("GET", "not-yet-classified"),
    ] {
        rest.call(method, path, cookie, 403).await;
    }
}

async fn viewer_access() {
    let root = tempfile::tempdir().expect("root");
    let dir = root.path();
    let (client, camera, path) = camera_fixture(
        dir,
        "allowed_cameras: [door, yard]\n  viewers: {guest: [door, lobby]}",
    )
    .await;
    initialize("init-viewer", &path, None, VIEWER, false);
    initialize("init-admin", &path, Some("guest"), VIEWER, false);
    assert!(!dir.join("admin.phc").exists());
    bootstrap(&path, PASSWORD, true);
    provision(&path, Some("guest"), VIEWER, true);
    provision(&path, Some("guest"), PASSWORD, false);
    provision(&path, Some("admin"), VIEWER, false);
    let phc = fs::read_to_string(dir.join("viewer-guest.phc")).expect("hash");
    assert!(phc.starts_with("$argon2id$"));
    assert!(!phc.contains(VIEWER));
    let server = client.start(&path).await;
    let _active = rtsp::camera(&camera, rtsp::h264(), &rtsp::AVC[..6]).await;
    recorded(&dir.join("recordings"), "door", 1).await;
    let mut rest = client.rest().await;
    client.login(VIEWER, 401).await;
    client
        .request(
            "login",
            "",
            &json!({"user":"guest","password":PASSWORD}).to_string(),
            401,
        )
        .await;
    let viewer = client.sign_in("guest", VIEWER).await;
    let admin = client.session().await;
    for (cookie, name, role) in [(&admin, "admin", "admin"), (&viewer, "guest", "viewer")] {
        assert_eq!(
            rest.get("profile", cookie, 200).await,
            json!({"username":name,"role":role})
        );
    }
    let cfg = rest.get("config", &admin, 200).await;
    assert!(cfg["cameras"]["yard"].is_object());
    assert!(cfg["cameras"].get("lobby").is_none());
    for route in ["config", "stats"] {
        let data = rest.get(route, &viewer, 200).await;
        safe_json(data.to_string().as_bytes());
        assert_eq!(data["cameras"].as_object().expect("map").len(), 1);
        assert!(data["cameras"]["door"].is_object());
    }
    let segments = rest.get("door/recordings", &viewer, 200).await;
    assert_eq!(segments.as_array().expect("recordings").len(), 1);
    assert_eq!(segments[0]["camera"], "door");
    assert!(segments[0]["start_time"].is_number());
    assert!(segments[0]["end_time"].is_number());
    assert!(!segments.to_string().contains(".mp4"));
    for route in [
        "yard/recordings",
        "lobby/recordings",
        "unknown/recordings",
        "yard/latest.jpg",
        "yard/snapshot.jpg",
        "events?cameras=door,yard",
    ] {
        rest.get(route, &viewer, 403).await;
    }
    // Implemented and scoped: unknown and ungranted images look the same.
    rest.get("events/opaque/snapshot.jpg", &viewer, 404).await;
    rest.get("yard/recordings", "", 401).await;
    assert_eq!(rest.get("yard/recordings", &admin, 200).await, json!([]));
    rest.get("lobby/recordings", &admin, 403).await;
    rest.get("door/recordings?camera=yard", &viewer, 400).await;
    deny_management(&mut rest, &viewer).await;
    rest.call("POST", "media/sync", &admin, 404).await;
    for route in ["faces", "lpr", "whisper", "clip", "genai", "models"] {
        rest.get(route, &admin, 404).await;
        rest.call("POST", route, &admin, 404).await;
    }
    assert!(matches!(
        client.upgrade(&viewer, ORIGIN, "/ws?camera=yard").await,
        Err(403)
    ));
    let mut limited = client
        .upgrade(&admin, ORIGIN, "/ws?camera=door")
        .await
        .expect("narrowed scope");
    send(
        &mut limited,
        json!({"topic":"subscribe","payload":["camera_activity"]}),
    )
    .await;
    let activity = next(&mut limited, "camera_activity").await;
    assert!(activity["door"].is_object());
    assert_eq!(activity.as_object().expect("only door").len(), 1);
    let mut ws = client.socket(&viewer, ORIGIN).await.expect("viewer socket");
    send(
        &mut ws,
        json!({"topic":"subscribe","payload":["camera_activity","door/record/status"]}),
    )
    .await;
    assert_eq!(
        next(&mut ws, "camera_activity")
            .await
            .as_object()
            .expect("activity")
            .len(),
        1
    );
    next(&mut ws, "door/record/status").await;
    send(
        &mut ws,
        json!({"topic":"subscribe","payload":["stats","yard/record/status"]}),
    )
    .await;
    let Some(Ok(Message::Close(Some(frame)))) = ws.next().await else {
        panic!("expected denial")
    };
    assert_eq!(u16::from(frame.code), 1008);
    assert_eq!(frame.reason, "403 Forbidden");
    client.request("logout", &admin, "", 204).await;
    rest.get("profile", &viewer, 200).await;
    let logs = server.stop(Signal::TERM, true).await;
    assert!(!logs.contains(VIEWER));
    assert!(!logs.contains(&phc));
    fs::write(
        &path,
        fs::read_to_string(&path)
            .expect("config")
            .replace("guest: [door, lobby]", "guest: []"),
    )
    .expect("revoke");
    let server = client.start(&path).await;
    let mut rest = client.rest().await;
    rest.get("profile", &viewer, 401).await;
    let viewer = client.sign_in("guest", VIEWER).await;
    assert_eq!(rest.get("stats", &viewer, 200).await["cameras"], json!({}));
    rest.get("door/recordings", &viewer, 403).await;
    client.request("logout", &viewer, "", 204).await;
    rest.get("profile", &viewer, 401).await;
    server.stop(Signal::TERM, true).await;
}

// @REQ-SEC-006 @REQ-SEC-003 @REQ-INT-002 @REQ-FND-004
#[tokio::test]
async fn viewer_is_scoped_across_http2_ws_and_acl_restart() {
    timeout(Duration::from_secs(20), viewer_access())
        .await
        .expect("RBAC deadline");
}
