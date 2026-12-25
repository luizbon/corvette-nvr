use super::*;
const CREATE: &str = "events/door/front%20gate/create";

impl Rest {
    pub(super) async fn create(
        &mut self,
        path: &str,
        cookie: &str,
        body: Value,
        origin: &str,
        status: u16,
    ) -> Value {
        let req = Request::post(format!("https://localhost/api/{path}"))
            .header("cookie", cookie)
            .header("origin", origin)
            .header("host", "localhost")
            .header("content-type", "application/json")
            .body(Full::new(Bytes::from(body.to_string())))
            .expect("create");
        let res = self.0.send_request(req).await.expect("event response");
        assert_eq!(res.status(), status, "{path}");
        if status != 200 {
            return Value::Null;
        }
        redacted_json(&res.into_body().collect().await.expect("body").to_bytes())
    }
}

// @REQ-TRK-004 @REQ-SEC-006
#[tokio::test]
async fn scoped_custom_events_survive_restart_and_close_once() {
    let root = tempfile::tempdir().expect("root");
    let (client, camera, path) = camera_fixture(
        root.path(),
        "allowed_cameras: [door, yard]\n  viewers: {guest: [yard]}",
    )
    .await;
    bootstrap(&path, PASSWORD, true);
    provision(&path, Some("guest"), VIEWER, true);
    let server = client.start(&path).await;
    let _stream = rtsp::camera(&camera, rtsp::h264(), &rtsp::AVC[..6]).await;
    recorded(&root.path().join("recordings"), "door", 1).await;
    let mut rest = client.rest().await;
    let admin = client.session().await;
    let guest = client.sign_in("guest", VIEWER).await;
    rest.create(CREATE, "", json!({}), ORIGIN, 401).await;
    rest.create(CREATE, &guest, json!({}), ORIGIN, 403).await;
    rest.create(CREATE, &admin, json!({}), "https://bad", 403)
        .await;
    let first = rest
        .create(
            CREATE,
            &admin,
            json!({"duration":null,"pre_capture":5}),
            ORIGIN,
            200,
        )
        .await;
    let id = first["event_id"].as_str().expect("event id");
    let end = format!("events/{id}/end");
    rest.call("PUT", &end, &guest, 403).await;
    assert_eq!(rest.get("events?cameras=all", &guest, 200).await, json!([]));
    assert_eq!(rest.get("events?camera=yard", &admin, 200).await, json!([]));
    let list = rest.get("events", &admin, 200).await;
    assert_eq!(list[0]["id"], id);
    assert_eq!(list[0]["camera"], "door");
    assert_eq!(list[0]["label"], "front gate");
    assert_eq!(list[0]["pre_capture"], 5);
    assert_eq!(list[0]["end_time"], Value::Null);
    let start = list[0]["start_time"].as_i64().expect("start");
    assert!(start > 1_700_000_000);
    let second = rest
        .create(
            CREATE,
            &admin,
            json!({"duration":86400,"pre_capture":60}),
            ORIGIN,
            200,
        )
        .await;
    let latest = rest.get("events?camera=door&limit=1", &admin, 200).await;
    assert_eq!(latest.as_array().expect("array").len(), 1);
    assert_ne!(id, second["event_id"]);
    assert_eq!(latest[0]["id"], second["event_id"]);
    server.stop(Signal::TERM, true).await;
    let server = client.start(&path).await;
    let admin = client.session().await;
    let mut rest = client.rest().await;
    rest.call("PUT", &end, &admin, 204).await;
    rest.call("PUT", &end, &admin, 404).await;
    let after = rest.get("events?cameras=door,yard", &admin, 200).await;
    assert_eq!(after[1]["id"], id);
    assert!(after[1]["end_time"].as_i64().expect("closed") >= start);
    assert_eq!(after[0]["end_time"], Value::Null);
    server.stop(Signal::TERM, true).await;
}

// @REQ-TRK-004
#[tokio::test]
async fn rejects_unrecorded_cameras_bad_labels_and_unbounded_windows() {
    let root = tempfile::tempdir().expect("root");
    let (client, _camera, path) =
        camera_fixture(root.path(), "allowed_cameras: [door, yard]").await;
    // A disabled camera is not recording even with a continuous policy.
    let config = fs::read_to_string(&path).expect("config").replace(
        "yard: {enabled: false}",
        "yard: {enabled: false, record: {enabled: true, continuous_days: 1}}",
    );
    fs::write(&path, config).expect("disabled camera");
    bootstrap(&path, PASSWORD, true);
    let server = client.start(&path).await;
    let admin = client.session().await;
    let mut rest = client.rest().await;
    for (path, status) in [
        ("events/yard/ok/create", 409),
        ("events/lobby/ok/create", 403),
        ("events/NO/ok/create", 400),
        ("events/door/%0A/create", 400),
        (&format!("events/door/{}/create", "a".repeat(129)), 400),
    ] {
        rest.create(path, &admin, json!({}), ORIGIN, status).await;
    }
    for body in [
        json!({"duration":0}),
        json!({"duration":86401}),
        json!({"pre_capture":61}),
    ] {
        rest.create(CREATE, &admin, body, ORIGIN, 400).await;
    }
    rest.create(CREATE, &admin, json!({"camera":"yard"}), ORIGIN, 422)
        .await;
    assert_eq!(rest.get("events", &admin, 200).await, json!([]));
    server.stop(Signal::TERM, true).await;
}
