//! Offline detector scaling on the public portrait. No scheduler, model queue
//! or camera input. Peak memory is measured by the caller, outside the process.
use corvette_inference::{I420, ModelError, OwnedDetection, legacy::MobileNet};
use corvette_tracking::{Masks, Rect};
use serde_json::{Value, json};
use std::{
    io::Write,
    path::Path,
    process::ExitCode,
    sync::{RwLock, mpsc},
    thread,
    time::{Duration, Instant},
};

const CALLS: usize = 5;
const SIDE: usize = 300;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Graph {
    /// One compiled graph, as in the live pool.
    Shared,
    /// A separately compiled graph per worker, for comparison only.
    Independent,
}

/// The live pool never exceeds 16 detectors.
fn options(args: &[String]) -> Option<(&Path, usize, Graph)> {
    let (root, workers, graph) = match args {
        [root, workers] => (root, workers, Graph::Shared),
        [root, workers, flag] if flag == "--independent" => (root, workers, Graph::Independent),
        _ => return None,
    };
    let workers = workers.parse().ok().filter(|n| (1..=16).contains(n))?;
    Some((Path::new(root), workers, graph))
}

/// None on invalid arguments, before opening the model.
pub(super) fn run(args: &[String], out: &mut impl Write, err: &mut impl Write) -> Option<ExitCode> {
    let (root, workers, graph) = options(args)?;
    Some(match measure(root, workers, graph, CALLS) {
        Ok(report) if writeln!(out, "{report}").is_ok() => ExitCode::SUCCESS,
        Ok(_) => ExitCode::FAILURE,
        Err(e) => {
            let _ = writeln!(err, "MobileNet scaling failed: {e}");
            ExitCode::FAILURE
        }
    })
}

/// A different crop per worker, so a result from another input is noticed.
fn region(worker: usize) -> Rect {
    Rect {
        left: 0,
        top: 0,
        right: SIDE - 1 - worker,
        bottom: SIDE - 1,
    }
}

fn detect(
    model: &mut MobileNet<'static>,
    worker: usize,
) -> Result<Vec<OwnedDetection>, ModelError> {
    let image: &[u8; 135000] =
        include_bytes!("../../../crates/corvette-inference/fixtures/coral/hopper.i420");
    let (y, chroma) = image.split_at(90000);
    let (u, v) = chroma.split_at(22500);
    let frame = I420::from_planes((SIDE, SIDE), [y, u, v])?;
    let masks = Masks::default();
    let rows = model.detect(&frame, region(worker), &masks)?;
    Ok(rows.map(OwnedDetection::from).collect())
}

/// Wall time of `calls` timed results per worker, all running at once. Each
/// worker first completes one untimed call. None if any result differs.
fn contend<M: Send, T: PartialEq + Sync>(
    workers: &mut [M],
    expected: &[T],
    calls: usize,
    work: impl Fn(&mut M, usize) -> Option<T> + Sync,
) -> Option<Duration> {
    let gate = RwLock::new(());
    let (ready, warmed) = mpsc::channel();
    thread::scope(|scope| {
        let closed = gate.write();
        let jobs: Vec<_> = workers
            .iter_mut()
            .zip(expected)
            .enumerate()
            .map(|(index, (worker, expected))| {
                let (gate, work, ready) = (&gate, &work, ready.clone());
                scope.spawn(move || {
                    let warm = work(worker, index);
                    drop(ready);
                    drop(gate.read());
                    let timed = (0..calls).filter_map(|_| work(worker, index));
                    warm.into_iter()
                        .chain(timed)
                        .filter(|result| result == expected)
                        .count()
                })
            })
            .collect();
        // Every sender is gone once each worker is warm, or has failed.
        drop(ready);
        let _: Option<()> = warmed.recv().ok();
        let start = Instant::now();
        drop(closed);
        let matching: Vec<_> = jobs.into_iter().map(|job| job.join().ok()).collect();
        let wall = start.elapsed();
        matching
            .into_iter()
            .all(|count| count == Some(calls + 1))
            .then_some(wall)
    })
}

fn measure(root: &Path, workers: usize, graph: Graph, calls: usize) -> Result<Value, ModelError> {
    let start = Instant::now();
    let first = MobileNet::load(root, &[])?;
    let mut models = vec![first];
    for _ in 1..workers {
        models.push(match graph {
            Graph::Shared => models[0].sharing_graph(&[])?,
            Graph::Independent => MobileNet::load(root, &[])?,
        });
    }
    let load = start.elapsed();
    let expected = (0..workers)
        .map(|worker| detect(&mut models[0], worker))
        .collect::<Result<Vec<_>, _>>()?;
    let wall = contend(&mut models, &expected, calls, |model, worker| {
        detect(model, worker).ok()
    })
    .ok_or(ModelError::Run)?;
    let total = workers * calls;
    Ok(json!({
        "graph": match graph {
            Graph::Shared => "shared",
            Graph::Independent => "independent",
        },
        "workers": workers,
        "model_load_ns": load.as_nanos(),
        "calls": total,
        "wall_ns": wall.as_nanos(),
        "calls_per_second": total as f64 / wall.as_secs_f64(),
        "detections": expected.iter().map(Vec::len).collect::<Vec<_>>(),
    }))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used)]
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    // @REQ-FND-001
    #[test]
    fn arguments_are_bounded_before_loading() {
        let parse = |args: &[&str]| {
            let args: Vec<_> = args.iter().map(ToString::to_string).collect();
            options(&args).map(|(root, workers, graph)| (root.to_owned(), workers, graph))
        };
        let root = Path::new("models").to_owned();
        assert_eq!(
            parse(&["models", "1"]),
            Some((root.clone(), 1, Graph::Shared))
        );
        assert_eq!(
            parse(&["models", "16", "--independent"]),
            Some((root, 16, Graph::Independent))
        );
        for bad in [
            &["models"][..],
            &["models", "0"],
            &["models", "17"],
            &["models", "two"],
            &["models", "2", "--shared"],
            &["models", "2", "--independent", "x"],
        ] {
            assert_eq!(parse(bad), None, "{bad:?}");
        }
        assert_eq!((region(0).right, region(3).right), (299, 296));
        assert_eq!(
            (region(3).left, region(3).top, region(3).bottom),
            (0, 0, 299)
        );
    }

    // @REQ-FND-001
    #[test]
    fn every_warm_and_timed_result_must_match_its_own_worker() {
        let calls = AtomicUsize::new(0);
        // Worker state counts its calls; `wrong` picks the call that differs.
        let run = |wrong: Option<(usize, usize)>| {
            calls.store(0, Ordering::Relaxed);
            contend(&mut [0, 0, 0], &[10, 11, 12], 2, |seen, worker| {
                calls.fetch_add(1, Ordering::Relaxed);
                *seen += 1;
                (wrong != Some((worker, *seen))).then_some(10 + worker)
            })
        };
        assert!(run(None).is_some());
        assert_eq!(calls.load(Ordering::Relaxed), 9);
        for wrong in [(0, 1), (1, 2), (2, 3)] {
            assert!(run(Some(wrong)).is_none(), "{wrong:?}");
        }
        assert!(contend(&mut [0, 0], &[1, 2], 1, |_, worker| Some(2 - worker)).is_none());
    }

    // @REQ-FND-001
    #[test]
    fn a_failed_worker_cannot_block_the_others() {
        let result = contend(&mut [0, 0], &[0, 1], 1, |_, worker| {
            assert_eq!(worker, 0, "simulated worker failure");
            Some(worker)
        });
        assert!(result.is_none());
    }

    // @REQ-FND-001
    #[test]
    fn wall_time_spans_the_timed_calls_but_not_the_warm_one() {
        let pause = Duration::from_millis(300);
        let wall = contend(&mut [0], &[()], 1, |seen, _| {
            *seen += 1;
            thread::sleep(if *seen == 1 { 4 * pause } else { pause });
            Some(())
        })
        .expect("matching");
        assert!(wall >= pause / 2 && wall < 3 * pause, "{wall:?}");
    }

    // @REQ-FND-001
    #[test]
    fn an_unwritable_report_is_a_failure() {
        let args = ["../../crates/corvette-inference/fixtures/coral", "1"].map(str::to_owned);
        let (mut full, mut err) = ([0_u8; 0], Vec::new());
        assert_eq!(
            run(&args, &mut full.as_mut_slice(), &mut err),
            Some(ExitCode::FAILURE)
        );
        assert!(err.is_empty());
    }

    // @REQ-FND-001 @REQ-DET-003
    #[test]
    fn both_graph_modes_report_verified_concurrent_calls() {
        let root = Path::new("../../crates/corvette-inference/fixtures/coral");
        for (graph, name) in [
            (Graph::Shared, "shared"),
            (Graph::Independent, "independent"),
        ] {
            let report = measure(root, 2, graph, 1).expect("report");
            assert_eq!(report["graph"], name);
            assert_eq!(
                (&report["workers"], &report["calls"]),
                (&json!(2), &json!(2))
            );
            assert_eq!(report["detections"], json!([2, 2]));
            assert!(report["model_load_ns"].as_u64().expect("load") > 0);
            let seconds = report["wall_ns"].as_u64().expect("wall") as f64 / 1e9;
            let rate = report["calls_per_second"].as_f64().expect("rate");
            assert!((rate * seconds - 2.).abs() < 1e-6, "{report}");
        }
    }
}
