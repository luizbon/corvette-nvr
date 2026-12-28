use super::*;

async fn playback() {
    let root = tempfile::tempdir().expect("root");
    let dir = root.path();
    let (client, camera, path) = camera_fixture(dir, "viewers: {guest: [door], other: []}").await;
    bootstrap(&path, PASSWORD, true);
    provision(&path, Some("guest"), VIEWER, true);
    provision(&path, Some("other"), VIEWER, true);
    let server = client.start(&path).await;
    let _active = rtsp::camera(&camera, rtsp::h264(), &rtsp::AVC[..6]).await;
    let archive = dir.join("recordings");
    recorded(&archive, "door", 1).await;
    let db = StorageDb::open(&archive.join("index.sqlite")).expect("index");
    let door = CameraId::new("door").expect("camera");
    let row = db.list_segments_for_camera(&door).expect("rows").remove(0);
    let (start, end) = (row.start_time_s, row.end_time_s);

    let mut rest = client.rest().await;
    let guest = client.sign_in("guest", VIEWER).await;
    let other = client.sign_in("other", VIEWER).await;
    let list = format!("door/recordings?start={start}&end={end}");
    let clip = format!("door/recordings/{start}-{end}.mp4");
    assert_eq!(
        rest.get(&list, &guest, 200).await,
        json!([{"camera":"door","start_time":start,"end_time":end,"continues":false}])
    );
    let later = format!("door/recordings?start={end}&end={}", end + 60);
    assert_eq!(rest.get(&later, &guest, 200).await, json!([]));
    let file = archive.join(&row.relative_path);
    let body = rest.fetch("GET", &clip, &guest, 200, "video/mp4").await;
    assert_eq!(body, fs::read(&file).expect("recording"));

    // The same denial whether or not the ungranted camera has footage.
    let missing = format!("door/recordings/{start}-{}.mp4", end + 1);
    for url in [&list, &clip, &missing] {
        rest.get(url, "", 401).await;
        rest.get(url, &other, 403).await;
        rest.get(&url.replace("door", "yard"), &guest, 403).await;
        rest.get(&url.replace("door", "unknown"), &guest, 403).await;
    }
    rest.get(&missing, &guest, 404).await;
    let name = file.file_name().and_then(|n| n.to_str()).expect("name");
    rest.get(&format!("door/recordings/{name}"), &guest, 404)
        .await;
    rest.get("door/recordings/..%2Findex.sqlite", &guest, 404)
        .await;
    rest.get(&format!("{clip}?path=x"), &guest, 400).await;
    let long = format!("door/recordings?start={start}&end={}", start + 3601);
    rest.get(&long, &guest, 400).await;
    rest.call("DELETE", &clip, &guest, 403).await;

    // A damaged file is a fault, not expired footage.
    fs::write(&file, &body[1..]).expect("truncate");
    rest.get(&clip, &guest, 503).await;
    // Retention removes the file before its row.
    fs::remove_file(&file).expect("expire");
    rest.get(&clip, &guest, 404).await;
    let logs = server.stop(Signal::TERM, true).await;
    assert!(!logs.contains(name), "no file names in logs");
}

// @REQ-REC-008 @REQ-SEC-006
#[tokio::test]
async fn recorded_footage_is_served_by_time_only_to_granted_accounts() {
    timeout(Duration::from_secs(30), playback())
        .await
        .expect("playback deadline");
}
