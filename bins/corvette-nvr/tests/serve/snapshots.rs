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
        config(port, main.local_addr().expect("main"), "")
            .replace(
                "detect_fps: 7",
                &format!("decode: true\n    mobilenet: true\n    motion: {{threshold: 8}}\n    snapshots: {{enabled: {enabled}, quality: 100}}"),
            )
            .replace("[record]", "[record,detect]")
    })
    .await;
    bootstrap(&path, PASSWORD, true);
    let server = client.start(&path).await;
    let cookie = client.session().await;
    let mut rest = client.rest().await;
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
    for id in objects {
        let id = CameraId::new(&id).expect("object");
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
}

// @REQ-REC-004 @REQ-TRK-004
#[tokio::test]
async fn departed_objects_keep_one_indexed_clean_image_only_when_enabled() {
    for enabled in [true, false] {
        timeout(Duration::from_secs(90), capture(enabled))
            .await
            .expect("capture deadline");
    }
}
