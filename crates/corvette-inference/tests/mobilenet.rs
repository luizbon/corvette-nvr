#![cfg(unix)]
#![allow(clippy::expect_used)]
use corvette_inference::{
    Detection, DetectorBackend, I420, ModelError,
    legacy::{MobileNet, SpatialLayout, operators::OperatorProfile},
};
use corvette_tracking::{Masks, Rect};
use std::{fs, path::Path};

// @REQ-DET-003 @REQ-DET-004
#[test]
fn trained_mobilenet_matches_litert_above_half_after_nms() {
    let root = Path::new("fixtures/coral");
    let mut detector = MobileNet::load(root, &[(31, "necktie")]).expect("pinned detector");
    let image = fs::read(root.join("hopper.rgb")).expect("public test image");
    for length in [0, 269_999, 270_001] {
        assert_eq!(detector.infer(&vec![0; length]), Err(ModelError::Length));
    }
    let rows = detector.infer(&image).expect("tract");
    reference(rows);
}

// @REQ-DET-003 @REQ-DET-004
#[test]
fn instrumented_portrait_preserves_reference_detections() {
    for layout in [SpatialLayout::Direct, SpatialLayout::Coalesced] {
        portrait(layout);
    }
}

fn portrait(layout: SpatialLayout) {
    let mut detector =
        MobileNet::load_for_profile(Path::new("fixtures/coral"), &[(31, "necktie")], layout)
            .expect("model");
    let (y, uv) = include_bytes!("../fixtures/coral/hopper.i420").split_at(90000);
    let (u, v) = uv.split_at(22500);
    let frame = I420::from_planes((300, 300), [y, u, v]).expect("portrait");
    let area = Rect {
        left: 0,
        top: 0,
        right: 299,
        bottom: 299,
    };
    let mut profile = OperatorProfile::new();
    let rows: Vec<_> = detector
        .detect_profiled(&frame, area, &Masks::default(), |_| {}, &mut profile)
        .expect("profile")
        .collect();
    reference(&rows);
    // Repeat each plane horizontally. The right crop of a non-square frame
    // puts the tie at camera x=.75, outside its crop-relative x=.50.
    let twice = |plane: &[u8], width| {
        plane
            .chunks_exact(width)
            .flat_map(|line| line.iter().chain(line))
            .copied()
            .collect::<Vec<_>>()
    };
    let (y, u, v) = (twice(y, 300), twice(u, 150), twice(v, 150));
    let wide = I420::from_planes((600, 300), [&y, &u, &v]).expect("wide");
    let masks: Masks = serde_json::from_str(
        r#"{"right":{"object_label":"necktie","points":[[0.7,0],[0.8,0],[0.8,1],[0.7,1]]}}"#,
    )
    .expect("mask");
    let projected: Vec<_> = detector
        .detect(
            &wide,
            Rect {
                left: 300,
                right: 599,
                ..area
            },
            &masks,
        )
        .expect("wide projection")
        .collect();
    assert_eq!(projected.len(), 1);
    assert_eq!(projected[0].label, "person");
    assert!((projected[0].bbox.edges()[0] - 0.5).abs() < 0.015);
}

fn reference(rows: &[Detection<'_>]) {
    // LiteRT BUILTIN_REF on the original graph, duplicate people suppressed.
    assert_eq!(rows.len(), 2, "{rows:?}");
    for (row, (id, name, score, edges)) in rows.iter().zip([
        (0, "person", 0.6953125, [0., 0.01811856, 1., 0.98816425]),
        (
            31,
            "necktie",
            0.52734375,
            [0.43318075, 0.70209974, 0.5679634, 0.8994953],
        ),
    ]) {
        assert_eq!((row.class_id, row.label), (id, name));
        assert!((row.confidence - score).abs() < 0.02, "{row:?}");
        for (edge, expected) in row.bbox.edges().into_iter().zip(edges) {
            assert!((edge - expected).abs() < 0.015, "{row:?}");
        }
    }
}

// @REQ-DET-003 @REQ-DET-004
#[test]
fn mobilenet_rejects_substitution_and_unknown_labels() {
    let dir = tempfile::tempdir().expect("directory");
    let root = dir.path();
    assert_eq!(MobileNet::load(root, &[]).err(), Some(ModelError::File));
    fs::write(
        root.join("mobilenet.tflite"),
        include_bytes!("../fixtures/marker.tflite"),
    )
    .expect("substitute");
    assert_eq!(MobileNet::load(root, &[]).err(), Some(ModelError::Digest));
    assert_eq!(
        MobileNet::load(Path::new("fixtures/coral"), &[(90, "bad")]).err(),
        Some(ModelError::Output)
    );
}
