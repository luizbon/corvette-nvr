#![cfg(unix)]
#![allow(clippy::expect_used)]
use corvette_nvr::run;
use std::process::ExitCode;

const CONTROL: &str = "mobilenet-profile";
const TRACE: &str = "mobilenet-operators";

// @REQ-DET-003
#[test]
fn profile_requires_one_pinned_model_and_never_prints_partial_results() {
    for cmd in [CONTROL, TRACE] {
        for args in [
            vec![cmd],
            vec![cmd, "private-path", "more"],
            vec![cmd, "private-path"],
        ] {
            let (mut out, mut err) = (Vec::new(), Vec::new());
            assert_eq!(
                run(args.into_iter().map(str::to_owned), &mut out, &mut err),
                ExitCode::FAILURE
            );
            assert!(out.is_empty());
            let error = String::from_utf8(err).expect("diagnostic");
            assert!(!error.contains("private-path"));
            assert!(error.contains(cmd) || error.contains("model file unavailable"));
        }
        let dir = tempfile::tempdir().expect("scratch");
        std::fs::write(dir.path().join("mobilenet.tflite"), b"not the pinned model")
            .expect("substitute");
        let (mut out, mut err) = (Vec::new(), Vec::new());
        assert_eq!(
            run(
                [cmd.into(), dir.path().display().to_string()],
                &mut out,
                &mut err
            ),
            ExitCode::FAILURE
        );
        assert!(out.is_empty());
        assert_eq!(err, b"MobileNet profile failed: model digest mismatch\n");
    }
}

// @REQ-DET-003
#[test]
fn one_report_separates_first_call_and_five_warm_completions() {
    check_report(CONTROL);
}

// @REQ-DET-003
#[test]
fn traced_calls_account_for_each_operator_and_matmul_dispatch() {
    check_report(TRACE);
}

fn check_report(cmd: &str) {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    assert_eq!(
        run(
            [
                cmd.into(),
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
        if cmd == CONTROL {
            assert!(call.get("operators").is_none());
        } else {
            check_operators(call);
        }
    }
}

fn check_operators(call: &serde_json::Value) {
    let ops = call["operators"].as_object().expect("operator totals");
    let accounted: u64 = ops
        .values()
        .map(|v| v["ns"].as_u64().expect("duration"))
        .sum();
    assert_eq!(
        call["graph_ns"],
        accounted + call["unaccounted_ns"].as_u64().expect("remainder")
    );
    assert_eq!(ops["Source"]["calls"], 1);
    let mm = &ops["OptMatMul"];
    let modes = mm["dispatch"].as_array().expect("executed kernels");
    assert!(!modes.is_empty());
    for entry in modes {
        assert!(!entry["kernel"].as_str().expect("kernel").is_empty());
        assert_ne!(entry["kernel"], "unknown");
        assert!(entry["mode"].is_u64());
        assert!(entry["m"].as_u64().expect("m") > 0);
        assert!(entry["n"].as_u64().expect("n") > 0);
    }
    for field in ["ns", "calls"] {
        assert_eq!(
            mm[field],
            modes
                .iter()
                .map(|v| v[field].as_u64().expect("metric"))
                .sum::<u64>()
        );
    }
}
