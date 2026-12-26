use super::*;

pub(super) fn files(root: &std::path::Path) -> Vec<String> {
    fs::read_dir(root.join("recordings/door"))
        .expect("camera directory")
        .map(|entry| {
            entry
                .expect("entry")
                .file_name()
                .into_string()
                .expect("name")
        })
        .filter(|name| !name.ends_with(".mp4"))
        .collect()
}

fn pixels(jpeg: &[u8]) -> image::RgbImage {
    image::load_from_memory_with_format(jpeg, image::ImageFormat::Jpeg)
        .expect("JPEG")
        .into_rgb8()
}

fn greenish(image: &image::RgbImage) -> usize {
    image
        .pixels()
        .filter(|p| p[1] > 180 && p[0] < 90 && p[2] < 90)
        .count()
}

/// The camera is unreachable now. Stored images stay available, like recordings.
async fn retrieve(client: &Client, path: &std::path::Path, object: &str, time_us: i64) {
    let server = client.start(path).await;
    let mut rest = client.rest().await;
    let guest = client.sign_in("guest", VIEWER).await;
    let other = client.sign_in("other", VIEWER).await;
    let url = format!("events/{object}/snapshot.jpg");
    rest.get(&url, "", 401).await;
    // No camera grant: the same answer as for an unknown object.
    rest.get(&url, &other, 404).await;
    rest.get("events/unknown/snapshot.jpg", &guest, 404).await;
    rest.call("POST", &url, &guest, 403).await;
    for bad in ["height=0", "quality=0", "crop=yes", "path=x"] {
        rest.get(&format!("{url}?{bad}"), &guest, 400).await;
    }
    let plain = pixels(&rest.fetch("GET", &url, &guest, 200, "image/jpeg").await);
    let query = format!("{url}?bounding_box=1&timestamp=1&crop=1&height=480");
    let response = rest.send("GET", &query, &guest, "image/jpeg").await;
    assert_eq!(response.status(), 200);
    assert_eq!(
        response.headers()["x-frame-time"],
        format!("{}.{:06}", time_us / 1_000_000, time_us % 1_000_000)
    );
    let body = response.into_body().collect().await.expect("body");
    let annotated = pixels(&body.to_bytes());
    assert_eq!(annotated.height(), 480);
    assert_ne!(
        annotated.width() * plain.height(),
        plain.width() * annotated.height(),
        "cropped to the object"
    );
    assert_eq!(greenish(&plain), 0);
    assert!(greenish(&annotated) > 480);
    let capped = format!("{url}?h=9999&quality=255");
    let capped = pixels(&rest.fetch("GET", &capped, &guest, 200, "image/jpeg").await);
    assert!(capped.height() <= 1080 && capped.width() <= 1920);
    // Rendering leaves the archive as it was.
    let root = path.parent().expect("root");
    assert_eq!(files(root).len(), 2);
    fs::remove_file(root.join(format!("recordings/door/door-{object}-clean.webp")))
        .expect("expire");
    rest.get(&url, &guest, 404).await;
    server.stop(Signal::TERM, true).await;
}

async fn capture(enabled: bool) {
    let root = tempfile::tempdir().expect("root");
    let main = listener().await;
    let path = root.path().join("config.yml");
    fs::copy(
        "../../crates/corvette-inference/fixtures/coral/mobilenet.tflite",
        root.path().join("mobilenet.tflite"),
    )
    .expect("pinned model");
    let client = fixture(root.path(), |port| {
        config(port, main.local_addr().expect("main"), "viewers: {guest: [door], other: []}")
            .replace(
                "detect_fps: 7",
                &format!("decode: true\n    mobilenet: true\n    motion: {{threshold: 8}}\n    snapshots: {{enabled: {enabled}, quality: 100}}"),
            )
            .replace("[record]", "[record,detect]")
    })
    .await;
    bootstrap(&path, PASSWORD, true);
    provision(&path, Some("guest"), VIEWER, true);
    provision(&path, Some("other"), VIEWER, true);
    let server = client.start(&path).await;
    let cookie = client.session().await;
    let mut source = rtsp::camera(
        &main,
        rtsp::PORTRAIT.into(),
        &[
            (0, include_str!("black.idr.b64"), true),
            (1, rtsp::PHOTO, true),
        ],
    )
    .await;
    for seq in 3.. {
        // One HTTPS connection lasts at most 30 seconds.
        let mut rest = client.rest().await;
        let stats = rest.get("stats", &cookie, 200).await;
        let door = &stats["cameras"]["door"];
        assert_eq!(door["inference_errors"], 0, "{door}");
        assert_eq!(door["snapshots_skipped"], 0, "{door}");
        if door["inference_runs"] == 1 {
            assert_eq!(door["detections"], 2, "{door}");
            break;
        }
        sleep(Duration::from_millis(500)).await;
        rtsp::send_units(&mut source, &[(u32::from(seq) + 1, rtsp::PHOTO, true)], seq).await;
    }
    // Graceful shutdown closes the active objects and drains their images.
    server.stop(Signal::TERM, true).await;

    let index = root.path().join("recordings/index.sqlite");
    let conn = rusqlite::Connection::open(&index).expect("index");
    let mut objects = conn
        .prepare("select distinct object_id from object_timeline order by 1")
        .expect("timeline")
        .query_map([], |row| row.get::<_, String>(0))
        .expect("rows")
        .collect::<Result<Vec<_>, _>>()
        .expect("ids");
    assert_eq!(objects.len(), 2);
    if !enabled {
        objects.clear();
    }
    let mut found = files(root.path());
    found.sort();
    let expected: Vec<_> = objects
        .iter()
        .map(|id| format!("door-{id}-clean.webp"))
        .collect();
    assert_eq!(found, expected, "one clean image per object, nothing else");
    let db = StorageDb::open(&index).expect("storage");
    let door = CameraId::new("door").expect("camera");
    for id in &objects {
        let id = CameraId::new(id).expect("object");
        let info = db.snapshot(&door, &id).expect("index").expect("row");
        let history = db.timeline(&door, &id).expect("timeline");
        assert_eq!(info.time_us, history[0].time_us);
        assert_eq!(info.score, history[0].score);
        let bytes = fs::read(
            root.path()
                .join(format!("recordings/door/door-{id}-clean.webp")),
        )
        .expect("image");
        assert_eq!(
            (&bytes[..4], &bytes[8..16]),
            (&b"RIFF"[..], &b"WEBPVP8L"[..])
        );
    }
    if let Some(object) = objects.first() {
        let id = CameraId::new(object).expect("object");
        let info = db.snapshot(&door, &id).expect("index").expect("row");
        drop((db, conn));
        retrieve(&client, &path, object, info.time_us).await;
    }
}

// @REQ-REC-004 @REQ-TRK-004
#[tokio::test]
async fn departed_objects_keep_one_indexed_clean_image_only_when_enabled() {
    for enabled in [true, false] {
        timeout(Duration::from_secs(120), capture(enabled))
            .await
            .expect("capture deadline");
    }
}
