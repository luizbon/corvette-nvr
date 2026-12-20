#![allow(clippy::expect_used)]
use corvette_config::{ConfigError, CorvetteConfig, EffectiveCameraConfig, import_frigate_yaml};
use corvette_domain::{BoundingBox, CameraId, HardwareTier};
use corvette_tracking::{Detection, Tracker};

fn effective(yaml: &str) -> Result<EffectiveCameraConfig, ConfigError> {
    let c = CorvetteConfig::from_yaml_str(yaml)?;
    Ok(
        c.effective_camera_state(&CameraId::new("door").expect("id"))
            .expect("door"),
    )
}

fn person(x: f32, score: f32, half: f32) -> Detection<'static> {
    Detection {
        bbox: BoundingBox::new(x - half, 0.5 - half, x + half, 0.5 + half).expect("box"),
        class_id: 0,
        label: "person",
        confidence: score,
    }
}

const STREAM: &str = "streams: [{url: 'rtsp://10.0.0.1:554/main', roles: [record]}]";

// @REQ-TRK-002
#[test]
fn global_and_camera_object_filters_merge_field_by_field_and_filter_detections() {
    let yaml = "objects: {filters: {person: {min_score: 0.7}}}\ncameras:\n  door: {enabled: false, objects: {filters: {person: {min_area: 0.00276}}}, streams: [{url: 'rtsp://10.0.0.1:554/main', roles: [record]}]}\n";
    let cam = effective(yaml).expect("valid config");
    let filter = cam.tracker_filter("person").expect("filter");
    let mut t = Tracker::new(3, 2, filter).expect("tracker");
    // Box area 0.0025 is below the camera min_area merged over the global set.
    t.tick(&[person(0.5, 0.9, 0.025)]);
    assert!(
        t.active().is_empty(),
        "sub-area detections are filtered out"
    );
    // Global min_score 0.7 gates promotion, not track creation.
    t.tick(&[person(0.5, 0.5, 0.05)]);
    assert_eq!(
        t.active().len(),
        1,
        "within-bounds detections start tentative"
    );
    assert!(!t.active()[0].confirmed());
    t.tick(&[person(0.5, 0.9, 0.05)]);
    assert!(t.active()[0].confirmed(), "median score reaches the floor");
}
// @REQ-TRK-002
#[test]
fn labels_without_entries_track_unfiltered() {
    let yaml = "objects: {filters: {person: {min_area: 0.5}}}\ncameras:\n  door: {enabled: false, streams: [{url: 'rtsp://10.0.0.1:554/main', roles: [record]}]}\n";
    let cam = effective(yaml).expect("valid config");
    let filter = cam.tracker_filter("car").expect("filter");
    let mut t = Tracker::new(3, 2, filter).expect("tracker");
    t.tick(&[person(0.5, 0.9, 0.025)]);
    assert_eq!(t.active().len(), 1, "unlisted labels are unfiltered");
}
// @REQ-TRK-002
#[test]
fn rejects_non_finite_out_of_range_and_inverted_filter_bounds() {
    let bad = [
        "objects: {filters: {person: {min_area: 1.5}}}",
        "objects: {filters: {person: {min_area: .nan}}}",
        "objects: {filters: {person: {min_area: .inf}}}",
        "objects: {filters: {person: {min_score: -0.1}}}",
        "objects: {filters: {person: {min_ratio: .nan}}}",
    ];
    for fragment in bad {
        let yaml = format!("{fragment}\ncameras:\n  door: {{enabled: false, {STREAM}}}\n");
        let err = effective(&yaml).err();
        assert!(
            matches!(err, Some(ConfigError::InvalidObjectFilter { .. })),
            "bad bound must be rejected: {fragment}"
        );
    }
    // Camera max below global min is inverted after the merge.
    let err = effective(
        "objects: {filters: {person: {min_area: 0.9}}}\ncameras:\n  door: {enabled: false, objects: {filters: {person: {max_area: 0.5}}}, streams: [{url: 'rtsp://10.0.0.1:554/main', roles: [record]}]}\n",
    )
    .err();
    assert!(
        matches!(err, Some(ConfigError::InvalidObjectFilter { .. })),
        "inverted merged bounds must be rejected"
    );
}
// @REQ-TRK-002
#[test]
fn frigate_import_maps_objects_and_normalises_pixel_areas() {
    let yaml = "version: 0.18\nobjects:\n  filters:\n    person:\n      min_score: 0.7\ncameras:\n  main:\n    enabled: true\n    detect: {width: 3840, height: 2160, fps: 5}\n    objects:\n      filters:\n        person:\n          min_area: 22932\n    ffmpeg:\n      inputs:\n        - path: rtsp://10.0.0.1:554/main\n          roles: [record]\n";
    let report = import_frigate_yaml(yaml, HardwareTier::Balanced).expect("import");
    let camera = report.config.cameras.get("main").expect("camera");
    let min_area = camera
        .objects
        .filters
        .get("person")
        .expect("filter")
        .min_area;
    assert!(
        min_area.is_some_and(|v| (v - 22_932. / (3840. * 2160.)).abs() < 1e-6),
        "pixel min_area normalises against the detect frame"
    );
    // Camera min_area merges over the global min_score without touching it.
    let effective = report
        .config
        .effective_camera_state(&CameraId::new("main").expect("id"))
        .expect("state");
    assert_eq!(
        effective
            .objects
            .filters
            .get("person")
            .expect("filter")
            .min_score,
        Some(0.7)
    );
    // min_score set directly must not report a threshold mapping.
    assert!(
        !report
            .diagnostics
            .iter()
            .any(|d| d.path.ends_with(".threshold")),
        "min_score without threshold emits no threshold diagnostic"
    );
}
// @REQ-TRK-002
#[test]
fn frigate_import_maps_threshold_to_min_score_and_warns_on_unnormalisable_pixels() {
    let yaml = "cameras:\n  main:\n    enabled: true\n    objects:\n      filters:\n        person:\n          threshold: 0.65\n          min_area: 20000\n    ffmpeg:\n      inputs:\n        - path: rtsp://10.0.0.1:554/main\n          roles: [record]\n";
    let report = import_frigate_yaml(yaml, HardwareTier::Balanced).expect("import");
    let filter = report
        .config
        .cameras
        .get("main")
        .expect("camera")
        .objects
        .filters
        .get("person")
        .expect("filter");
    assert_eq!(
        filter.min_score,
        Some(0.65),
        "threshold becomes the score floor"
    );
    assert!(
        filter.min_area.is_none(),
        "pixel bounds without detect dimensions are dropped"
    );
    assert!(
        report
            .diagnostics
            .iter()
            .any(|d| d.path.ends_with("min_area"))
    );
}
// @REQ-TRK-002
#[test]
fn native_config_unknown_filter_keys_are_rejected_not_ignored() {
    for fragment in [
        "objects: {filters: {person: {min_height: 20}}}",
        "objects: {filters: {person: {threshold: 0.5}}}",
    ] {
        let yaml = format!("{fragment}\ncameras:\n  door: {{enabled: false, {STREAM}}}\n");
        assert!(
            effective(&yaml).is_err(),
            "unknown native filter fields must fail: {fragment}"
        );
    }
}
