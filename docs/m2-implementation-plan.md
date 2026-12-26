# M2 — Motion, object detection and tracking

> **Historical plan.** The [roadmap](roadmap.md) replaced the remaining sequence
> and milestone scope on 2026-12-27. The design and safety rules below still apply.

**Outcome:** An operator enables detection on a camera, sees a confirmed object enter a zone, and retrieves its ordered history, pre-event recording and snapshot. Replaying the same input explains that result without generating another production event. Recording and live viewing still work when analytics are slow, unavailable or disabled.

[M2 on GitHub](https://github.com/luizbon/corvette-nvr/milestone/3) has **19 requirements**: the original 17 plus the [privacy hold](requirements/04-video-ingestion-and-decoding.md#req-ing-006-per-camera-privacy-hold-and-safe-resume) and [privacy-aware Live](https://github.com/luizbon/corvette-nvr/issues/123). The [requirements matrix](requirements/traceability-matrix.md) defines scope; a PR below is a proposed review boundary, not a claim of delivery. Work sequentially under the [PR workflow](../AGENTS.md#required-github-pr-workflow). Split large adapter families into follow-ups rather than closing an issue on partial coverage.

## What changes from M1

At `4c1cb5b`, the [camera worker](../bins/corvette-nvr/src/pipeline.rs) waits on cancellation for a detect-only input. The [packet bus](../crates/corvette-media/src/packet_bus.rs) shares compressed packets, but neither a pixel decoder nor the proposed tracking and inference crates exist. Keep the binary responsible for composing these parts:

1. Apply camera policy **before** opening a source. Group roles by distinct input, sharing a connection when URLs match, but allow a separate detect substream. Maintain a generation per camera session. Drop work from earlier generations on hold, reconnect, format change or shutdown.
2. Keep the encoded recording path intact. Decode only `detect` via `corvette-media`. On compressed packet loss, reset decoder references and wait for a keyframe. Drop old **decoded** work under pressure. Sampling fewer outputs does not make arbitrary inter-frame skipping safe.
3. Pass bounded frame handles with camera ID, generation, presentation time, wall-clock anchor, dimensions and stride to analytics. Keep domain types and tracking independent of I/O. Translate crops back to normalised camera coordinates before filtering. Join detect events to record segments by camera and time, not by frame index or the two streams' unrelated RTP clocks.
4. Validate sizes before allocation. Bound queues, pooled bytes, active tracks, pending batches and event writes. Expose drops, fallback, latency and queue depth for diagnosis. Disable analytics by default; do not allocate model sessions or decode buffers for a live-only camera.

## Proposed implementation PRs

PR numbers below are roadmap sequence numbers, **not** GitHub issue numbers. Start each row with the failing behavioural test described in the last column. A row uses the preceding work unless it explicitly names a later closure condition.

### A. Privacy and reproducible inputs

| PR | Issues | Deliverable and proof |
| --- | --- | --- |
| 13 — Local privacy hold | [#116](https://github.com/luizbon/corvette-nvr/issues/116); follow up #39, #26 | Model `enabled`, independent holds and session generation in the domain. Persist the administrator's local hold atomically; check before startup, retry and publication. Exercise an ACL-scoped status and admin control with two fixture cameras, connected viewers and an in-flight reconnect. Verify no new connections, stale fragments, outage alerts or cross-camera disruption. Restart while held; release twice and observe one fresh keyframe-aligned session. |
| 14 — CPU decode and replay input | [#37](https://github.com/luizbon/corvette-nvr/issues/37), [#61](https://github.com/luizbon/corvette-nvr/issues/61), #29 (partial) | Select a redistributable in-process AVC/HEVC decoder after checking licensing, packaging and non-AVX2 support. Use existing RTSP fixtures and a confined clip reader with virtual time. Compare Y-plane checksums and timestamps twice, including padding, malformed dimensions, loss, clock wrap and resolution change. Prove detect-only, shared and separate sources; a blocked decoder must not change recorded payloads. This is not yet the replay UI. |
| 15 — Untrusted input harness | [#29](https://github.com/luizbon/corvette-nvr/issues/29) | Add seeded property tests and bounded `cargo-fuzz` targets for RTSP/RTP, fMP4, YAML/import and HTTP queries. Enforce time, allocation and recursion ceilings; excessive nesting returns `ConfigError`. Check the seed corpus offline in CI and retain minimal regressions. Extend it with each new parser. |

### B. Motion and inference

| PR | Issues | Deliverable and proof |
| --- | --- | --- |
| 16 — Motion and Eco scheduling | [#46](https://github.com/luizbon/corvette-nvr/issues/46), [#36](https://github.com/luizbon/corvette-nvr/issues/36), #20 | Start `corvette-tracking` with scalar luma differencing, contours and illumination suppression. Compare baseline and supported SIMD paths exactly on noise, motion and flash fixtures. Test keyframe-only idle, motion burst, track demand and cooldown with a virtual clock. Recheck actual track feedback in PR 21. |
| 16a — Privacy-aware Live | [#123](https://github.com/luizbon/corvette-nvr/issues/123) | Use the same admission gate for playback and grid membership. Exercise real holds with two synthetic streams, favorites, focus, stale snapshots and re-entry. Reuse with #117 when available. |
| 17 — Masks and detection regions | [#47](https://github.com/luizbon/corvette-nvr/issues/47), [#51](https://github.com/luizbon/corvette-nvr/issues/51) | Rasterise named motion masks per resolution; keep label-specific object masks separate. Start `corvette-inference` with padded, clamped motion/track crops. Prove edge crops, overlap merging, geometry validation, immediate Eco dispatch, batch-size and wait deadlines, and camera isolation under load. MQTT toggles follow in PR 23. |
| 18 — Output contracts | [#54](https://github.com/luizbon/corvette-nvr/issues/54) | Bound tensor shapes, label indices, candidate counts and NMS scratch storage. Decode SSD/MobileDet, YOLO v4/v7/v8/v9, YOLO-NAS, RF-DETR and DFINE golden outputs. Test custom labels through filters and later MQTT, not just tensor parsing. |
| 19 — Legacy CPU inference | [#53](https://github.com/luizbon/corvette-nvr/issues/53), #54 | Load a small, licensed, hash-pinned INT8 model with `tract` from a confined directory. Compare boxes with published fixture tolerances, validate bad ranks/channels before startup and run on a real or instruction-constrained non-AVX2 target. No network downloads at runtime. |
| 20 — ONNX Runtime | [#52](https://github.com/luizbon/corvette-nvr/issues/52) | Add `ort` CPU behind the same detector interface. Measure inference latency, compare outputs with reference fixtures and test explicitly configured fallback versus failure. Reuse model confinement and shape validation. Accelerator claims require PR 26 evidence. |

### C. From detections to retained evidence

| PR | Issues | Deliverable and proof |
| --- | --- | --- |
| 21 — Track association and promotion | [#57](https://github.com/luizbon/corvette-nvr/issues/57), [#58](https://github.com/luizbon/corvette-nvr/issues/58), #36, #51 | Bound per-camera Kalman/IoU association and history. Preserve IDs across short occlusions; test crossing paths, invalid geometry, median confidence promotion and exactly one `gone` after expiry. Feed active tracks back to Eco and crop selection. |
| 22 — Zone and stationary state | [#48](https://github.com/luizbon/corvette-nvr/issues/48), [#59](https://github.com/luizbon/corvette-nvr/issues/59) | Use bottom-centre anchors, consecutive-frame inertia and calibrated, timestamp-based speed. Test boundary flicker, invalid calibration, periodic and motion-triggered stationary checks, departure, expiry and no repeated alerts. |
| 23 — Narrow MQTT contract | #47, #54, [#89](https://github.com/luizbon/corvette-nvr/issues/89) (partial M3) | Use an isolated test broker, bounded client and authenticated topics. Toggle named masks without worker restart, reject unknown or unauthorised commands and preserve custom labels in events. Test disconnection and duplicate delivery. Do not claim full Home Assistant parity or connect to a production broker. |
| 24 — Lifecycle and event recording | [#60](https://github.com/luizbon/corvette-nvr/issues/60); follow up #62, #63 | Persist ordered visible/zone/attribute/stationary/gone events, publish through scoped WS/MQTT and implement authorised custom create/end. Prove idempotence, bounded open-event retention, five-second GOP pre-capture, finalisation and tiered reaping across mismatched detect/record clocks. Exercise actual `serve`, not just SQLite helpers. |
| 25 — Snapshot and replay UI | [#65](https://github.com/luizbon/corvette-nvr/issues/65), #61; partial #100 | Verify a single clean WebP, bounded JPEG variants with `X-Frame-Time`, and ACL denial. Feed an authorised local clip through the same graph with separate replay-only sinks. Admin Playwright tests show motion, regions and paths; assert zero production writes, alerts, recording mutations or MQTT publishes. Full setup tooling stays in M4. |

### D. Hardware and release qualification

| PR | Issues | Deliverable and proof |
| --- | --- | --- |
| 26 — Device adapters | #37, #52 | Review decode and inference adapters separately per platform. Verify VAAPI, QSV, NVDEC, VideoToolbox and ARM V4L2/RKMPP paths; exercise CUDA/TensorRT, CoreML, OpenVINO and ROCm execution providers. Capture actual device/provider selection, CPU parity within declared tolerance, unavailable driver/session exhaustion and recovery. A mocked selector is not hardware evidence. Leave unsupported targets open. |
| 27 — Performance and release gate | [#20](https://github.com/luizbon/corvette-nvr/issues/20), #29; audit every row | Extend benchmarks introduced with each stage. Compile **and run** offline Criterion motion, tracker and fMP4 cases with latency and allocations. Commit separate reviewed EcoLegacy and HighThroughput budgets before comparison. Fail CI on budget regressions. Replay one full event twice and compare normalised timelines, snapshots and segment coverage. |

## Definition of done and integration checks

- Link each PR to the above issues, recording the actual PR, tested SHA, gate evidence and merge in the [delivery log](implementation-plan.md). Require focused tests, `just preflight`, CRAP ≤30, zero surviving mutants and timeouts, no new duplicated logic and green CI. Tag only asserted behaviours. Use `Refs` until **all** criteria are demonstrated, including later rows. Do not count an unavailable device or skipped test as passing.
- Retain the existing `just recording-gate` workloads and their strict disabled-analytics limit of **50,000,000 bytes** for four cameras. In separate analytics-on workloads report frame age, throughput, drops, inference latency, peak RSS and shutdown. Test a saturated detector, interrupted stream, private transition with a pending inference, and recovery. No recording gaps due to analytics or post-hold output. Do not reuse a recording-only budget as an inference claim.
- Keep CI synthetic and offline. After green merges, compare the trusted release with the existing **six-feed live-only** pilot. Record version, comparable observation windows, RSS, CPU, stream stalls, changes in upstream session IDs, worker restarts, packet drops and Frigate health. Use the 24-hour baseline only after it finishes; missing samples are gaps, not healthy intervals. A sender counter is not proof of decoded playback. Verify authorised playback separately.
- Keep Frigate as the recorder. No additional physical connections, live-host benchmarks, host configuration changes, external publication of footage, private identifiers or credentials. Start any authorised analytics trial on one opted-in feed within existing limits. Stop the trial and restore the last known good Corvette image and configuration if Frigate degrades, a hold leaks data, or resources exceed limits. Keep the excluded cameras out of rollback configurations.
- **Privacy is explicit.** Test transitions only on synthetic sources. A dropped Tapo stream during privacy mode is consistent with intentional unavailability, not proof of either a defect or a privacy signal. Never disable device privacy for testing. M3 [#117](https://github.com/luizbon/corvette-nvr/issues/117) adds the [read-only state binding](requirements/14-integrations-mqtt-notifications-homekit.md#req-int-006-read-only-home-assistant-camera-privacy-binding); loss of state holds mapped cameras, and fresh `off` cannot override a local hold. No pilot camera is opted back in by this plan.
