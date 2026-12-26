#![allow(clippy::expect_used)]
use corvette_domain::{BoundingBox, CameraId};
use corvette_storage::{
    StorageDb,
    snapshot::{BestSnapshot, FrameInfo, Picture, open},
};
use image_webp::WebPDecoder;
use std::{fs, io::BufReader, path::Path, sync::Arc};

fn id(value: &str) -> CameraId {
    CameraId::new(value).expect("valid id")
}
fn frame(time_us: i64, score: f32) -> FrameInfo {
    FrameInfo {
        time_us,
        score,
        bbox: BoundingBox::new(0.1, 0.2, 0.8, 0.9).expect("bounds"),
    }
}
fn candidate(quality: u8) -> BestSnapshot {
    BestSnapshot::new(id("porch"), id("event-1"), quality).expect("policy")
}
fn decode(path: &Path, size: (u32, u32)) -> Vec<u8> {
    let mut decoder =
        WebPDecoder::new(BufReader::new(fs::File::open(path).expect("file"))).expect("WebP");
    assert_eq!(decoder.dimensions(), size);
    let mut out = vec![0; decoder.output_buffer_size().expect("length")];
    decoder.read_image(&mut out).expect("decode");
    out
}

// @REQ-REC-004
#[test]
fn only_the_best_clean_frame_is_published_and_survives_recovery() {
    let dir = tempfile::tempdir().expect("root");
    let root = dir.path();
    let mut best = candidate(100);
    assert_eq!(best.publish(root).expect("empty"), None);
    assert_eq!(fs::read_dir(root).expect("empty dir").count(), 0);
    let old: Arc<[u8]> = vec![0; 18].into();
    let weak = Arc::downgrade(&old);
    assert!(best.consider(frame(10, 0.0), (3, 2), old).expect("first"));
    let selected = FrameInfo {
        bbox: BoundingBox::new(0.2, 0.1, 0.7, 0.6).expect("new bounds"),
        ..frame(20, 0.9)
    };
    let rgb: Arc<[u8]> = [
        255, 0, 0, 0, 255, 0, 0, 0, 255, 5, 6, 7, 21, 22, 23, 255, 255, 255,
    ]
    .into();
    assert!(
        best.consider(selected, (3, 2), rgb.clone())
            .expect("better")
    );
    assert!(weak.upgrade().is_none());
    for score in [0.9, 0.7] {
        assert!(
            !best
                .consider(frame(30, score), (1, 1), [0; 3].into())
                .expect("not better")
        );
    }
    assert!(
        best.consider(frame(40, 1.), (3, 2), [0; 17].into())
            .is_err()
    );
    assert_eq!(best.publish(root).expect("clean image"), Some(selected));
    let path = root.join("porch/porch-event-1-clean.webp");
    assert_eq!(decode(&path, (3, 2)), rgb.as_ref());
    let saved = fs::read(&path).expect("published");
    assert!(
        best.consider(frame(50, 1.), (1, 1), [1; 3].into())
            .expect("newer")
    );
    assert!(best.publish(root).is_err());
    assert_eq!(fs::read(&path).expect("preserved"), saved);
    let db = StorageDb::open_in_memory().expect("db");
    assert_eq!(
        db.recover_recordings(root, &id("porch")).expect("recover"),
        0
    );
    assert!(path.is_file());
    assert_eq!(fs::read_dir(root.join("porch")).expect("camera").count(), 1);
}

// @REQ-REC-004
#[test]
fn quality_and_format_are_bounded_before_encoding() {
    for quality in [0, 101, 255] {
        assert!(BestSnapshot::new(id("cam"), id("a"), quality).is_err());
    }
    for quality in [1, 60, 100] {
        let root = tempfile::tempdir().expect("root");
        let mut best = candidate(quality);
        assert!(
            best.consider(frame(0, 1.), (32, 16), vec![123; 32 * 16 * 3].into())
                .expect("frame")
        );
        best.publish(root.path()).expect("quality");
        let path = root.path().join("porch/porch-event-1-clean.webp");
        let encoded = fs::read(&path).expect("read");
        assert_eq!(
            &encoded[12..16],
            if quality == 100 { b"VP8L" } else { b"VP8 " }
        );
        assert_eq!(decode(&path, (32, 16)).len(), 32 * 16 * 3);
    }
}

// @REQ-REC-004
#[test]
fn rejects_invalid_and_oversize_candidates_without_writing() {
    let mut best = candidate(60);
    for score in [-0.1, 1.1, f32::NAN, f32::INFINITY] {
        assert!(
            best.consider(frame(1, score), (1, 1), [1; 3].into())
                .is_err()
        );
    }
    assert!(best.consider(frame(-1, 1.), (1, 1), [1; 3].into()).is_err());
    for (size, bytes) in [
        ((0, 1), 0),
        ((1, 0), 0),
        ((1, 1), 2),
        ((1, 1), 4),
        ((u32::MAX, u32::MAX), 0),
        ((4097, 1), 4097 * 3),
        ((1, 4097), 4097 * 3),
        ((1920, 1081), 1920 * 1081 * 3),
    ] {
        assert!(
            best.consider(frame(1, 1.), size, vec![0; bytes].into())
                .is_err(),
            "{size:?}"
        );
    }
    for size in [(1, 4096), (4096, 1), (1920, 1080)] {
        assert!(
            candidate(60)
                .consider(
                    frame(0, 1.),
                    size,
                    vec![0; (size.0 * size.1 * 3) as usize].into()
                )
                .expect("at limit")
        );
    }
}

// @REQ-REC-004
#[cfg(unix)]
#[test]
fn rejects_camera_links_and_never_replaces_a_link_at_the_destination() {
    use std::os::unix::fs::symlink;
    let root = tempfile::tempdir().expect("root");
    let dir = root.path().join("porch");
    let other = root.path().join("other");
    fs::create_dir(&other).expect("sibling");
    symlink(&other, &dir).expect("link");
    let mut best = candidate(100);
    best.consider(frame(10, 1.), (1, 1), [1; 3].into())
        .expect("frame");
    assert!(best.publish(root.path()).is_err());
    assert_eq!(fs::read_dir(&other).expect("sibling").count(), 0);
    fs::remove_file(&dir).expect("unlink");
    fs::create_dir(&dir).expect("camera");
    let target = other.join("target");
    fs::write(&target, b"unchanged").expect("target");
    let path = dir.join("porch-event-1-clean.webp");
    symlink(&target, &path).expect("file link");
    assert!(best.publish(root.path()).is_err());
    assert!(path.is_symlink());
    assert_eq!(fs::read(target).expect("sibling file"), b"unchanged");
    assert_eq!(fs::read_dir(dir).expect("dir").count(), 1);
}

// @REQ-REC-004 @REQ-SEC-009
#[test]
fn opens_only_complete_regular_clean_images_within_bounds() {
    use image_webp::{ColorType, WebPEncoder};
    let root = tempfile::tempdir().expect("root");
    let dir = root.path().join("porch");
    let read = || open(root.path(), &id("porch"), &id("event-1"));
    assert_eq!(read().expect("no camera directory"), None);
    fs::write(&dir, b"not a directory").expect("obstacle");
    assert!(read().is_err(), "a storage fault is not an expired image");
    fs::remove_file(&dir).expect("clear");
    let rgb: Vec<u8> = (0..18).collect();
    let mut best = candidate(100);
    best.consider(frame(1, 1.), (3, 2), rgb.clone().into())
        .expect("frame");
    best.publish(root.path()).expect("publish");
    assert_eq!(read().expect("image"), Some(Picture { size: (3, 2), rgb }));
    let path = dir.join("porch-event-1-clean.webp");
    let write = |(width, height): (u32, u32), color, channels| {
        let mut out = Vec::new();
        let data = vec![7; (width * height) as usize * channels];
        WebPEncoder::new(&mut out)
            .encode(&data, width, height, color)
            .expect("encode");
        fs::write(&path, out).expect("write");
    };
    write((4096, 506), ColorType::Rgb8, 3);
    assert_eq!(
        read().expect("at limit").expect("image").rgb.len(),
        4096 * 506 * 3
    );
    write((4096, 507), ColorType::Rgb8, 3);
    assert!(read().is_err(), "too many pixels");
    write((4097, 1), ColorType::Rgb8, 3);
    assert!(read().is_err(), "too wide");
    write((2, 2), ColorType::Rgba8, 4);
    assert!(read().is_err(), "not a clean RGB image");
    fs::write(&path, b"RIFF").expect("truncate");
    assert!(read().is_err());
    fs::remove_file(&path).expect("remove");
    fs::create_dir(&path).expect("directory");
    assert!(read().is_err());
    fs::remove_dir(&path).expect("remove");
    #[cfg(unix)]
    {
        let target = root.path().join("target");
        fs::write(&target, b"x").expect("target");
        std::os::unix::fs::symlink(&target, &path).expect("link");
        assert!(read().is_err());
    }
}
