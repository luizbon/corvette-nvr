#![cfg(unix)]
#![allow(clippy::expect_used)]
use corvette_nvr::run;
use std::process::ExitCode;

const CMD: &str = "mobilenet-profile";

// @REQ-DET-003
#[test]
fn profile_requires_one_pinned_model_and_never_prints_partial_results() {
    for args in [
        vec![CMD],
        vec![CMD, "private-path", "more"],
        vec![CMD, "private-path"],
    ] {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        assert_eq!(
            run(args.into_iter().map(str::to_owned), &mut out, &mut err),
            ExitCode::FAILURE
        );
        assert!(out.is_empty());
        let error = String::from_utf8(err).expect("diagnostic");
        assert!(!error.contains("private-path"));
        assert!(error.contains("mobilenet-profile") || error.contains("model file unavailable"));
    }
    let dir = tempfile::tempdir().expect("scratch");
    std::fs::write(dir.path().join("mobilenet.tflite"), b"not the pinned model")
        .expect("substitute");
    let (mut out, mut err) = (Vec::new(), Vec::new());
    assert_eq!(
        run(
            [CMD.into(), dir.path().display().to_string()],
            &mut out,
            &mut err
        ),
        ExitCode::FAILURE
    );
    assert!(out.is_empty());
    assert_eq!(err, b"MobileNet profile failed: model digest mismatch\n");
}

// @REQ-DET-003
#[test]
fn one_report_separates_first_call_and_five_warm_completions() {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    assert_eq!(
        run(
            [
                CMD.into(),
                "../../crates/corvette-inference/fixtures/coral".into()
            ],
            &mut out,
            &mut err
        ),
        ExitCode::SUCCESS
    );
    assert!(err.is_empty());
    let report: serde_json::Value = serde_json::from_slice(&out).expect("one JSON report");
    assert!(report["model_load_ns"].is_u64());
    let warm = report["warm"].as_array().expect("warm calls");
    assert_eq!(warm.len(), 5);
    for call in std::iter::once(&report["first"]).chain(warm) {
        let total: u64 = ["crop_ns", "tensor_ns", "graph_ns", "output_ns"]
            .iter()
            .map(|key| call[*key].as_u64().expect("phase"))
            .sum();
        assert_eq!(call["wall_ns"], total);
        assert_eq!(call["detections"], 2);
    }
}
