use super::*;
use corvette_domain::{DomainEvent, Transition};

fn timeline(root: &std::path::Path) -> Vec<DomainEvent> {
    let conn = rusqlite::Connection::open(root.join("recordings/index.sqlite")).expect("index");
    let mut stmt = conn
        .prepare("select payload from object_timeline order by seq")
        .expect("timeline");
    stmt.query_map([], |row| row.get::<_, String>(0))
        .expect("rows")
        .map(|row| serde_json::from_str(&row.expect("row")).expect("event"))
        .collect()
}

pub(super) async fn label_person(
    root: &std::path::Path,
    client: &Client,
    rest: &mut Rest,
    cookie: &str,
) {
    let rows = timeline(root);
    assert_eq!(rows[0].transition, Transition::Visible);
    let person = rows.iter().find(|e| e.label == "person").expect("person");
    let path = format!("events/door/{}/sub_label", person.id);
    let mut ws = client
        .upgrade(cookie, ORIGIN, "/ws?camera=door")
        .await
        .expect("socket");
    send(
        &mut ws,
        json!({"topic":"subscribe","payload":["events","camera_activity"]}),
    )
    .await;
    next(&mut ws, "camera_activity").await;
    let body = json!({"sub_label":"courier"});
    rest.create(
        "events/door/stale/sub_label",
        cookie,
        body.clone(),
        ORIGIN,
        409,
    )
    .await;
    rest.create(&path, cookie, body.clone(), ORIGIN, 204).await;
    rest.create(&path, cookie, body, ORIGIN, 409).await;
    let rows: Vec<_> = timeline(root)
        .into_iter()
        .filter(|e| e.id == person.id)
        .collect();
    assert_eq!(rows.len(), 3, "{rows:?}");
    assert_eq!(rows[0].transition, Transition::Visible);
    assert_eq!(
        rows[1].transition,
        Transition::EnteredZone {
            zone: "porch".into()
        }
    );
    assert_eq!(
        rows[2].transition,
        Transition::Attribute {
            sub_label: "courier".into()
        }
    );
    assert!(rows[2].time_us >= person.time_us);
    assert_eq!(rows[2].score, person.score);
    let delivered: DomainEvent =
        serde_json::from_value(next(&mut ws, "events").await).expect("event");
    assert_eq!(delivered, rows[2]);
}

// @REQ-TRK-004 @REQ-SEC-006
#[tokio::test]
async fn live_sub_labels_require_management_grant_and_valid_body() {
    let root = tempfile::tempdir().expect("root");
    let (client, _camera, path) = camera_fixture(
        root.path(),
        "allowed_cameras: [door]\n  viewers: {guest: [door]}",
    )
    .await;
    bootstrap(&path, PASSWORD, true);
    provision(&path, Some("guest"), VIEWER, true);
    let server = client.start(&path).await;
    let mut rest = client.rest().await;
    let admin = client.session().await;
    let guest = client.sign_in("guest", VIEWER).await;
    let path = "events/door/object/sub_label";
    let body = json!({"sub_label":"courier"});
    rest.create(path, "", body.clone(), ORIGIN, 401).await;
    rest.create(path, &guest, body.clone(), ORIGIN, 403).await;
    rest.create(path, &admin, body.clone(), "https://bad", 403)
        .await;
    rest.create(
        "events/yard/object/sub_label",
        &admin,
        body.clone(),
        ORIGIN,
        403,
    )
    .await;
    rest.create(path, &admin, body, ORIGIN, 409).await;
    for label in ["", "bad\nlabel", &"x".repeat(129)] {
        rest.create(path, &admin, json!({"sub_label":label}), ORIGIN, 400)
            .await;
    }
    rest.create(
        path,
        &admin,
        json!({"sub_label":"courier", "score":1}),
        ORIGIN,
        422,
    )
    .await;
    rest.create(
        path,
        &admin,
        json!({"sub_label":"x".repeat(1100)}),
        ORIGIN,
        413,
    )
    .await;
    server.stop(Signal::TERM, true).await;
}
