#![allow(clippy::expect_used)]
use corvette_tracking::{Detector, Motion, Rect, Schedule};

// @REQ-MOT-001
#[test]
fn edges_noise_contours_and_flash() {
    let mut after = [25; 100];
    for i in [0, 1, 10, 9, 19, 18, 55, 56, 89, 98, 99] {
        after[i] = 26;
    }
    for mut detector in [Detector::default(), Detector::scalar()] {
        let settings = Motion {
            contour_area: 3,
            ..Motion::default()
        };
        assert_eq!(
            detector.compare(&[0; 100], &after, 10, 10, settings),
            Some(
                &[
                    Rect {
                        left: 0,
                        top: 0,
                        right: 1,
                        bottom: 1
                    },
                    Rect {
                        left: 8,
                        top: 0,
                        right: 9,
                        bottom: 1
                    },
                    Rect {
                        left: 8,
                        top: 8,
                        right: 9,
                        bottom: 9
                    },
                ][..]
            )
        );
        let mut flash = [0; 100];
        flash[..80].fill(255);
        assert_eq!(
            detector.compare(&flash, &[0; 100], 10, 10, settings),
            Some(&[][..])
        );
        flash[79] = 0;
        assert_eq!(
            detector.compare(&flash, &[0; 100], 10, 10, settings),
            Some(
                &[Rect {
                    left: 0,
                    top: 0,
                    right: 9,
                    bottom: 7
                }][..]
            )
        );
    }
}

// @REQ-ING-002
#[test]
fn keyframes_burst_track_renewal_and_exact_cooldown() {
    let mut clock = Schedule::new(true, 5);
    assert!(!clock.decode(0, false, false));
    assert!(clock.decode(0, true, false));
    assert!(clock.sample(0));
    assert!(!clock.decode(1, false, false));
    // Neither motion nor a track can restore the skipped reference.
    clock.motion(0);
    assert!(!clock.decode(1, false, false));
    assert!(!clock.decode(1, false, true));
    assert!(clock.decode(1, true, false));
    assert!(clock.decode(1, false, false));
    assert!(!clock.sample(199_999));
    assert!(clock.sample(200_000));
    assert!(clock.decode(5_000_000, false, false));
    assert!(!clock.decode(5_000_001, false, false));
    assert!(clock.decode(6_000_000, true, true));
    assert!(clock.decode(7_000_000, false, true));
    assert!(clock.decode(11_999_999, false, false));
    assert!(!clock.decode(12_000_000, false, false));
    let mut full = Schedule::new(false, 1);
    assert!(full.decode(0, false, false) && full.decode(60_000_000, false, false));
}

// @REQ-MOT-001
#[test]
fn rejects_wrong_geometry_before_allocating_and_bounds_speckle() {
    let mut d = Detector::default();
    let p = Motion {
        contour_area: 1,
        ..Motion::default()
    };
    for (w, h) in [
        (0, 1),
        (1, 0),
        (1, 2305),
        (4097, 1),
        (usize::MAX, 2),
        (2, 2),
    ] {
        assert_eq!(d.compare(&[], &[], w, h, p), None);
    }
    assert_eq!(d.compare(&[1], &[], 1, 1, p), None);
    assert_eq!(d.compare(&[1, 2], &[2, 3], 1, 1, p), None);
    let speckle: Vec<_> = (0..1024)
        .map(|i| if i % 2 == 1 { 255 } else { 0 })
        .collect();
    let boxes = d
        .compare(&[0; 1024], &speckle, 1024, 1, p)
        .expect("within limits");
    assert_eq!(boxes.len(), 256);
    assert_eq!(
        boxes[255],
        Rect {
            left: 511,
            right: 511,
            top: 0,
            bottom: 0
        }
    );
}

// @REQ-MOT-001
#[test]
fn all_deltas_tail_and_reverse_connections() {
    let mut native = Detector::default();
    let mut reference = Detector::scalar();
    let policy = Motion {
        contour_area: 1,
        ..Motion::default()
    };
    let mut a = vec![0; 257];
    for (i, pixel) in a.iter_mut().enumerate() {
        *pixel = i as u8;
    }
    for threshold in [0, 1, 25, 128, 200, 254, 255] {
        let p = Motion {
            threshold,
            lightning_threshold: 100,
            ..policy
        };
        let b = [0; 257];
        for (x, y) in [(a.as_slice(), b.as_slice()), (b.as_slice(), a.as_slice())] {
            assert_eq!(
                native.compare(x, y, 257, 1, p),
                reference.compare(x, y, 257, 1, p)
            );
        }
    }
    assert_eq!(reference.lanes(), 1);
    #[cfg(target_arch = "aarch64")]
    assert_eq!(native.lanes(), 16);
    #[cfg(target_arch = "x86_64")]
    if fearless_simd::Level::new().as_avx2().is_some() {
        assert!(native.lanes() >= 32);
    }
    // A hook that can only be traversed by walking left and then up.
    let hook = [0, 0, 0, 90, 0, 90, 0, 90, 0, 90, 90, 90];
    let expected = Rect {
        left: 1,
        top: 0,
        right: 3,
        bottom: 2,
    };
    assert_eq!(
        native.compare(&hook, &[0; 12], 4, 3, policy),
        Some(&[expected][..])
    );
}

// @REQ-ING-002
#[test]
fn fractional_rate_uses_media_origin_and_ignores_late_samples() {
    let mut c = Schedule::new(false, 3);
    for (pts, due) in [
        (77, true),
        (333410, false),
        (333411, true),
        (666743, false),
        (666744, true),
        (78, false),
        (1000077, true),
    ] {
        assert_eq!(c.sample(pts), due, "{pts}");
    }
    assert!(c.sample(i64::MAX));
}

// @REQ-MOT-001
#[test]
fn adjacent_bytes_across_a_row_boundary_are_not_neighbours() {
    let rows = [0, 0, 255, 255, 0, 0];
    let policy = Motion {
        contour_area: 2,
        ..Motion::default()
    };
    assert_eq!(
        Detector::default().compare(&rows, &[0; 6], 3, 2, policy),
        Some(&[][..])
    );
}
