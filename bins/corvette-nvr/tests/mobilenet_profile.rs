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
            let expects_usage = args.len() != 2;
            let (mut out, mut err) = (Vec::new(), Vec::new());
            assert_eq!(
                run(args.into_iter().map(str::to_owned), &mut out, &mut err),
                ExitCode::FAILURE
            );
            assert!(out.is_empty());
            let error = String::from_utf8(err).expect("diagnostic");
            assert!(!error.contains("private-path"));
            if expects_usage {
                assert!(
                    error.starts_with("Usage:") && error.contains(cmd),
                    "{error}"
                );
            } else {
                assert!(error.contains("model file unavailable"), "{error}");
            }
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

// @REQ-FND-001
#[test]
fn scaling_validates_arguments_and_the_model_before_reporting() {
    let run_with = |args: &[&str]| {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let args = std::iter::once(&"mobilenet-scaling").chain(args);
        let code = run(args.map(ToString::to_string), &mut out, &mut err);
        (code, out, String::from_utf8(err).expect("diagnostic"))
    };
    let (code, out, err) = run_with(&["private-path", "17"]);
    assert_eq!((code, out.len()), (ExitCode::FAILURE, 0));
    assert!(err.starts_with("Usage:") && err.contains("mobilenet-scaling"));
    let (code, out, err) = run_with(&["private-path", "1"]);
    assert_eq!((code, out.len()), (ExitCode::FAILURE, 0));
    assert!(err.starts_with("MobileNet scaling failed: model file unavailable"));
    assert!(!err.contains("private-path"));
    let root = "../../crates/corvette-inference/fixtures/coral";
    let (code, out, err) = run_with(&[root, "1"]);
    assert_eq!((code, err.as_str()), (ExitCode::SUCCESS, ""));
    let report: serde_json::Value = serde_json::from_slice(&out).expect("one JSON report");
    assert_eq!(report["graph"], "shared");
    assert_eq!(report["calls"], 5);
}

// @REQ-DET-003
#[test]
fn one_report_separates_first_call_and_five_warm_completions() {
    check_report(CONTROL, false);
    check_report(CONTROL, true);
}

// @REQ-DET-003
#[test]
fn traced_calls_account_for_each_operator_and_matmul_dispatch() {
    check_report(TRACE, false);
}

fn check_report(cmd: &str, coalesce: bool) {
    let mut args = vec![
        cmd.to_owned(),
        "../../crates/corvette-inference/fixtures/coral".to_owned(),
    ];
    if coalesce {
        args.push("--coalesce".into());
    }
    let (mut out, mut err) = (Vec::new(), Vec::new());
    assert_eq!(run(args, &mut out, &mut err), ExitCode::SUCCESS);
    assert!(err.is_empty());
    let report: serde_json::Value = serde_json::from_slice(&out).expect("one JSON report");
    assert_eq!(report["layout"].as_str(), coalesce.then_some("coalesced"));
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
            check_operators(call, coalesce);
        }
    }
}

fn check_operators(call: &serde_json::Value, coalesce: bool) {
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
    let count = |n: u64| {
        modes
            .iter()
            .filter(|v| v["m"] == 512 && v["n"] == n)
            .map(|v| v["calls"].as_u64().expect("calls"))
            .sum::<u64>()
    };
    assert_eq!(
        (count(19), count(361)),
        if coalesce { (0, 6) } else { (6, 0) }
    );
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

// @REQ-DET-003
#[test]
fn only_the_offline_candidate_batches_all_six_pointwise_rows() {
    check_report(TRACE, true);
}
