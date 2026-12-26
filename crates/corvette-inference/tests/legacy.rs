#![cfg(unix)]
#![allow(clippy::expect_used)]
use corvette_domain::BoundingBox;
use corvette_inference::legacy::{Legacy, MARKER, Model, ModelError};
use sha2::{Digest, Sha256};
use std::{fs, path::Path};

fn rejected(root: &Path, spec: Model<'_>, expected: ModelError) {
    assert_eq!(Legacy::load(root, spec).err(), Some(expected));
}

// @REQ-DET-003
#[test]
fn file_must_be_local_regular_bounded_and_pinned() -> std::io::Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let name = root.join(MARKER.file);
    rejected(root, MARKER, ModelError::File);
    fs::write(
        root.join("other"),
        include_bytes!("../fixtures/marker.tflite"),
    )?;
    std::os::unix::fs::symlink("other", &name)?;
    rejected(root, MARKER, ModelError::File);
    fs::remove_file(&name)?;
    fs::rename(root.join("other"), &name)?;
    for file in [
        "./marker.tflite",
        "../marker.tflite",
        name.to_str().expect("path"),
    ] {
        rejected(root, Model { file, ..MARKER }, ModelError::File);
    }
    let file = fs::File::create(name)?;
    file.set_len(16_777_216)?;
    rejected(root, MARKER, ModelError::Digest);
    file.set_len(16_777_217)?;
    rejected(root, MARKER, ModelError::Size);
    Ok(())
}

// @REQ-DET-003
#[test]
fn invalid_dimensions_are_rejected_before_building_a_plan() -> std::io::Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let original = include_bytes!("../fixtures/marker.tflite");
    // Only the input shape vector's length and i32 dimensions are changed.
    let header = [4_i32, 1, 8, 8, 3].map(i32::to_le_bytes).concat();
    let start = original
        .windows(header.len())
        .position(|w| w == header)
        .expect("input");
    for (index, value, expected) in [
        (0, 3_i32, ModelError::Shape),
        (1, 2, ModelError::Shape),
        (2, -1, ModelError::Shape),
        (3, 1025, ModelError::Shape),
        (4, 1, ModelError::Channels),
    ] {
        let mut data = *original;
        let offset = start + index * 4;
        data[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
        fs::write(root.join(MARKER.file), data)?;
        let hash = format!("{:x}", Sha256::digest(data));
        rejected(
            root,
            Model {
                sha256: &hash,
                ..MARKER
            },
            expected,
        );
    }
    rejected(
        Path::new("fixtures"),
        Model {
            labels: &["a", "b"],
            ..MARKER
        },
        ModelError::Output,
    );
    Ok(())
}

fn marker(x: usize, y: usize) -> [i8; 192] {
    let mut image = [0; 192];
    for row in y..y + 2 {
        for col in x..x + 2 {
            image[(row * 8 + col) * 3] = 64;
        }
    }
    image
}

// @REQ-DET-003
#[test]
fn int8_matches_litert_reference_across_frames() {
    let mut model = Legacy::load(Path::new("fixtures"), MARKER).expect("load");
    for length in [0, 191, 193] {
        assert_eq!(model.infer(&vec![0; length]), Err(ModelError::Length));
    }
    for (x, y) in [(1, 4), (6, 0), (0, 6)] {
        let image = marker(x, y);
        let found = model.infer(&image).expect("run");
        let unit = |n: usize| n as f32 / 8.;
        let expected =
            BoundingBox::new(unit(x), unit(y), unit(x + 2), unit(y + 2)).expect("reference");
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].bbox, expected);
        assert_eq!(
            (found[0].class_id, found[0].label, found[0].confidence),
            (0, "marker", 1.)
        );
        assert!(model.infer(&[0; 192]).expect("blank").is_empty());
    }
}

// @REQ-TRK-001 @REQ-ING-002 @REQ-DET-001
#[test]
fn int8_track_requests_crops_and_interframes_until_expiry_and_cooldown() {
    use corvette_inference::Feedback;
    use corvette_tracking::{Filter, Rect, Schedule, Tracker};
    let mut model = Legacy::load(Path::new("fixtures"), MARKER).expect("load");
    let filter = Filter::new(0.0..=1., 0.2..=2., 0.7).expect("bounds");
    let mut feedback = Feedback {
        schedule: Schedule::new(true, 5),
        tracker: Some(Tracker::new(4, 1, filter).expect("tracker")),
    };
    assert!(!feedback.decode(0, false));
    let image = marker(1, 4);
    let mut tick = |feedback: &mut Feedback, image: &[i8]| {
        feedback
            .tracker
            .as_mut()
            .expect("tracker")
            .tick(model.infer(image).expect("run"))
            .len()
    };
    assert_eq!(tick(&mut feedback, &image), 0);
    assert!(
        !feedback.decode(100_000, false),
        "its reference was skipped"
    );
    assert!(feedback.decode(100_000, true));
    assert!(feedback.decode(200_000, false));
    assert_eq!(
        feedback.regions((8, 8), (1, 1), &[]),
        [Rect {
            left: 1,
            right: 2,
            top: 4,
            bottom: 5
        }]
    );
    assert_eq!(
        feedback.regions((10, 9), (1, 1), &[]),
        [Rect {
            left: 1,
            right: 3,
            top: 4,
            bottom: 6
        }]
    );
    assert!(feedback.regions((0, 0), (1, 1), &[]).is_empty());
    assert_eq!(tick(&mut feedback, &[0; 192]), 0);
    assert!(feedback.decode(400_000, false));
    let overlap = Rect {
        left: 2,
        right: 3,
        top: 5,
        bottom: 6,
    };
    assert_eq!(
        feedback.regions((8, 8), (1, 1), &[overlap]),
        [Rect {
            left: 1,
            right: 3,
            top: 4,
            bottom: 6
        }]
    );
    assert_eq!(tick(&mut feedback, &[0; 192]), 1);
    assert!(feedback.regions((8, 8), (1, 1), &[]).is_empty());
    assert!(feedback.decode(5_399_999, false));
    assert!(!feedback.decode(5_400_000, false));
}

// @REQ-TRK-003 @REQ-DET-001
#[test]
fn quiet_marker_only_rechecked_on_deadline_or_motion() {
    use corvette_inference::Feedback;
    use corvette_tracking::{Filter, Rect, Schedule, Tracker};
    let mut model = Legacy::load(Path::new("fixtures"), MARKER).expect("load");
    let filter = Filter::new(0.0..=1., 0.2..=2., 0.7).expect("bounds");
    let policy =
        serde_json::from_str(r#"{"threshold":2,"interval":3,"max_frames":5}"#).expect("policy");
    let mut tracker =
        Tracker::configured(4, 0, filter, Default::default(), Some(policy)).expect("tracker");
    let image = marker(1, 4);
    for _ in 0..2 {
        tracker.tick(model.infer(&image).expect("marker"));
    }
    assert!(tracker.active()[0].became_stationary());
    let mut feedback = Feedback {
        schedule: Schedule::new(true, 5),
        tracker: Some(tracker),
    };
    let target = Rect {
        left: 1,
        right: 2,
        top: 4,
        bottom: 5,
    };
    let far = Rect {
        left: 7,
        right: 7,
        top: 7,
        bottom: 7,
    };
    let touch = Rect {
        left: 2,
        right: 2,
        top: 4,
        bottom: 4,
    };
    for motion in [&[][..], &[far]] {
        assert_eq!(feedback.regions((8, 8), (8, 8), motion), motion);
        let t = feedback.tracker.as_mut().expect("tracker");
        assert!(t.tick(&[]).is_empty());
        assert!(!t.active()[0].became_stationary());
    }
    for (motion, present) in [(&[][..], true), (&[touch][..], false)] {
        let crops = feedback.regions((8, 8), (8, 8), motion);
        assert_eq!(crops, [target]);
        // Copy only the requested pixels to their original positions on a blank
        // model canvas (preserves full-frame coordinates without interpolation).
        let mut canvas = [0; 192];
        if present {
            for r in crops {
                for y in r.top..=r.bottom {
                    let row = (y * 8 + r.left) * 3..(y * 8 + r.right + 1) * 3;
                    canvas[row.clone()].copy_from_slice(&image[row]);
                }
            }
        }
        let t = feedback.tracker.as_mut().expect("tracker");
        let gone = t.tick(model.infer(&canvas).expect("crop"));
        if present {
            assert!(gone.is_empty());
            assert_eq!(t.active()[0].id(), 1);
            assert!(!t.active()[0].became_stationary());
        } else {
            assert_eq!(gone[0].id(), 1);
            assert!(t.active().is_empty());
        }
    }
}
