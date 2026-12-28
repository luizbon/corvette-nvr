# Corvette NVR implementation plan

**First release goal:** Run one `corvette-nvr serve` process, record playable video from four cameras, and let an authenticated user watch permitted cameras in a browser. A stalled camera or slow viewer must not interrupt other recordings.

The long-term goal is a local-first, single-binary Rust NVR and video analytics platform compatible with Frigate v0.18.4 integrations. Preserve compressed video on the recording path, decode only for consumers that need pixels, and load optional AI only on demand. A legacy CPU without AVX2 must remain usable; accelerators improve throughput rather than determine whether recording works.

## Backlog and code baseline

Snapshot: 2026-12-15, `main` at `d7f5602`. The [GitHub backlog](https://github.com/luizbon/corvette-nvr/issues) contains 15 open parent epics and 86 requirement issues (15 closed, 71 open). Requirement milestones and priorities match the [traceability matrix](requirements/traceability-matrix.md). Count requirements, not their parent epics, when measuring delivery.

| Milestone | Closed / total requirements | Open issue numbers |
| --- | ---: | --- |
| M0 Foundation | 6 / 6 | None |
| M1 Secure recorder and live view | 9 / 16 | #19, #22, #23, #41, #44, #90, #96 |
| M2 Detection and tracking | 0 / 17 | #20, #29, #36–37, #46–48, #51–54, #57–61, #65 |
| M3 Review and integrations | 0 / 14 | #24, #26, #28, #42, #45, #64, #66–71, #89, #91 |
| M4 Operations and full UI | 0 / 10 | #33–34, #43, #49–50, #94–95, #97, #100–101 |
| M5 Camera control | 0 / 4 | #85–88 |
| M6 Optional enrichments | 0 / 7 | #73–78, #99 |
| M7 Semantic search and GenAI | 0 / 8 | #72, #79–84, #98 |
| M8 Plugins and external services | 0 / 4 | #55–56, #92–93 |

**The first blocker is integration, not the absence of an API.** At `d7f5602` the workspace passed 45 tests. `just verify-requirements` finds 19 distinct tagged requirements, including open #34, #41, #58 and #69. Tags establish traceability, not end-to-end acceptance. In particular:

- [`serve`](../bins/corvette-nvr/src/lib.rs) starts `StandbyCameraWorker`, which only waits for cancellation. No recorder or flush hooks are registered. Only Ctrl-C is wired.
- [RTSP ingestion](../crates/corvette-media/src/ingest.rs) sets up video only, labels every video frame H.264 and non-keyframe, and sets both timestamps to zero. The [recorder](../crates/corvette-storage/src/recorder.rs) discards frames until a keyframe arrives. Connecting the two as-is would record nothing.
- The recorder derives file names and database times from packet PTS and writes directly to the final path. Relative stream time is not Unix time. Reconnects must not overwrite footage, and interrupted writes must not publish incomplete files.

## M1: delivery order

**PR 1 — [#104: RTSP frame metadata](https://github.com/luizbon/corvette-nvr/pull/104)**
(follow-ups to #35 / REQ-ING-001, #38 / REQ-ING-004 and #62 / REQ-REC-001; no new closures).
Local preflight: 49 tests passed, maximum CRAP 20.01/30. Deduplication review
consolidated packet accounting and media clock conversion. See the
[PR record](https://github.com/luizbon/corvette-nvr/pull/104) for final-head
mutation results and [CI checks](https://github.com/luizbon/corvette-nvr/pull/104/checks). PR 1
merged as [`20910e6`](https://github.com/luizbon/corvette-nvr/commit/20910e6dabe15a110d2fcafd77dfd879cad10796) after all 636 viable mutants were caught.

Run `cargo test -p corvette-storage --test rtsp_recording`.
The [loopback fixture](../crates/corvette-storage/tests/rtsp_recording.rs) exercises
RTSP setup, RTP wraparound, H.264 demux, packet delivery, segment rotation, an
in-band resolution change and a fresh connection. Independent playback checks
with FFmpeg decoded all eight frames across three segments (4 + 2 + 2). FFmpeg
is not needed by the NVR or tests. The wall-clock anchor is the receiver's first
frame arrival, not the camera's capture clock. Only video with nondecreasing
presentation times is supported; reordered frames need decode timing and MP4
composition offsets. The HEVC fixture checks H.265 parameters, keyframes and hvcC output. This fixture does
not run `serve`; binary integration remains PR 3.

**PR 2 — [#105: Durable segments and indexing](https://github.com/luizbon/corvette-nvr/pull/105)**
(follow-ups to #62 / REQ-REC-001, #63 / REQ-REC-002 and #27 / REQ-SEC-007; no new closures).
Run `cargo test -p corvette-storage` for the 15 storage tests, including forced
collision, disk exhaustion, flush retry, malformed files, camera isolation,
cross-camera rollback and protected retention after recovery. Publication and
recovery share one file naming scheme; normal and recovery batches share one
SQLite transaction implementation. See the [gate results and merge record](https://github.com/luizbon/corvette-nvr/pull/105)
for the tested SHA, CRAP, mutation, deduplication and [CI checks](https://github.com/luizbon/corvette-nvr/pull/105/checks).

- `SegmentRecorder` defaults to 8 MiB of compressed samples and 4,096 packets per
  segment. At twice the target duration, or before exceeding a capacity limit,
  seal the decodable prefix and wait for a keyframe. Retry a failed push with
  the same packet or retry `flush` before proceeding.
- Use `StorageDb::commit_recordings` for published files. If the transaction
  fails, retry the batch. At **exclusive startup**, before writers and retention,
  call `recover_recordings` per camera. It removes only owned partial names and
  indexes missing `cv1` files by canonical name and byte length in bounded batches.
  Existing rows keep their enrichment and protection flags. File-only recovery
  cannot recreate uncommitted analytics or protection flags, repair corrupt media,
  or infer metadata for legacy files. It is not a bitstream integrity check.
- [Merged as `449cddf`](https://github.com/luizbon/corvette-nvr/commit/449cddf856be5f1c00e47a220bd8c6c163455af8): 58 tests passed, maximum CRAP 20.01, all 739 viable mutants caught, no timeouts.

**PR 3 — [#106: Record from `serve`](https://github.com/luizbon/corvette-nvr/pull/106)**

Follow-ups to #16 (REQ-FND-001), #18 (REQ-FND-003), #27 (REQ-SEC-007),
#32 (REQ-CFG-003), #39 (REQ-ING-005), #40 (REQ-STR-001), #62 (REQ-REC-001)
and #63 (REQ-REC-002). No new closures. See the [PR gate and merge record](https://github.com/luizbon/corvette-nvr/pull/106)
and [CI checks](https://github.com/luizbon/corvette-nvr/pull/106/checks) for the final head and results.
Local preflight: 67 tests passed, maximum CRAP 20.01. The binary and storage tests
share one RTSP fixture; reconnects and shutdown use the same recording finaliser.

- [Run the recorder](../README.md#record-an-rtsp-camera). The supervisor owns
  restart backoff and one five-second shutdown deadline. The binary owns
  source selection, exclusive startup recovery, bounded recording subscriptions,
  blocking disk operations, watchdog transitions and retention.
- Run `cargo test -p corvette-nvr -p corvette-runtime`. The Unix binary tests
  require a non-loopback IPv4 interface. They serve synthetic video on that host,
  force a disconnect, reopen a missing index, deliver both signals, obstruct a
  final write and check the exit status. A virtual-clock test covers a stalled
  input and retention. No external RTSP service or physical camera is required.
- This is continuous video recording, not live or detect subscribers, audio,
  TLS transport, or a performance guarantee. #19 remains open for representative
  four-camera measurements and dynamic enrichment loading.
- [Merged as `e8ed071`](https://github.com/luizbon/corvette-nvr/commit/e8ed07101a2efca4d39416bb52572eb59b1da5d9): final 68 tests passed, maximum CRAP 20.01, all 784 viable mutants caught, no timeouts.

**PR 4 — [#107: Four-camera recording gate](https://github.com/luizbon/corvette-nvr/pull/107)**

Partial #19 (REQ-FND-004) and #20 (REQ-FND-005); follow-ups to #16, #18,
#39, #40 and #62. No closures. [CI checks](https://github.com/luizbon/corvette-nvr/pull/107/checks)
run preflight and the separate release gate; see the PR for final mutation,
deduplication and merge evidence. Local preflight: 69 passed, max CRAP 20.01.

- `just recording-gate` starts a separate release `serve` process on Unix. The
  fixture needs a non-loopback IPv4 interface but no external camera or service.
  Four locally paced streams send synthetic 1280×720 H.264 at 10 fps with a
  two-second GOP and padded SEI (~2 Mbit/s per camera). This measures compressed
  recording, not decoding throughput or realistic variable-bitrate bursts.
- Queue: 32 packets per camera. Segments: 10 seconds. Sample only the NVR's RSS
  every 100 ms. Report the median from 20 seconds until the first disconnect;
  require ≥9 samples/s on average over that window. Every reading, including
  warm-up and reconnects, must be positive and strictly below 50,000,000 bytes.
  This is a sampled peak, not a guarantee against sub-interval spikes.
- After 60 seconds, disconnect one camera twice. Require two restarts, SIGTERM
  flush within five seconds, and every sent frame in order in the right camera's
  indexed fMP4 payload. The default run checks 2,650 frames in 29 files. For a
  longer run use `CORVETTE_SOAK_SECONDS=600 just recording-gate` (60–3600 in
  10-second steps; allow about 1 MB per second of temporary recording space).
- The storage RTSP test stalls ten drop-oldest subscribers and one disconnecting
  subscriber while recording. This tests the packet bus, not authenticated live
  clients. Repeat with live view after #41. #19 still needs model lifecycle and
  route checks. #20 still needs Criterion benchmarks and hardware profile coverage.
- [Merged as `ade059c`](https://github.com/luizbon/corvette-nvr/commit/ade059c79c31497d49ea8addbf10f370d201d899) with both CI jobs green, no new duplication, all 784 viable mutants caught and no timeouts.

**PR 5 — [#108: Loopback HTTPS and live certificate renewal](https://github.com/luizbon/corvette-nvr/pull/108)**

- #22 (REQ-SEC-002): `corvette-api` binds only `127.0.0.1` when [configured](../README.md#optional-loopback-https).
  The `https` config test rejects incomplete settings and address overrides.
  The binary tests cover isolated TLS 1.3/1.2 handshakes, bad identities and
  bind failures, a mismatched renewal, replacement on a new handshake, and
  recording before and after rotation on one RTSP connection without a restart.
- Follow-up #21 (REQ-SEC-001): Rustls/AWS-LC with version-specific ISC license
  reviews, not a global allowlist change. No OpenSSL transport dependency.
- Partial #23 (REQ-SEC-003): deny HTTP requests with 401. No authentication,
  account bootstrap, session management or throttling yet. Keep #23 open.
- [CI checks](https://github.com/luizbon/corvette-nvr/pull/108/checks) and the
  [PR record](https://github.com/luizbon/corvette-nvr/pull/108) track the final
  tested SHA, CRAP, mutation, deduplication and merge result. Local preflight:
  72 tests passed, maximum CRAP 20.01; no new duplicated logic.
- [Merged as `57666f7`](https://github.com/luizbon/corvette-nvr/commit/57666f76ad70e96cdcff09336530ccdebbb6dd68): both jobs green, 799 viable mutants caught, no timeouts. #22 closed.

**PR 6 — [#109: Local administrator bootstrap and throttled authentication](https://github.com/luizbon/corvette-nvr/pull/109)**

- #23 (REQ-SEC-003): [local setup](../README.md#local-administrator-setup),
  hardware-tiered Argon2id and a single blocking verification slot. The
  [binary test](../bins/corvette-nvr/tests/serve/auth.rs) checks 401 before setup,
  no overwrite, login, logout, restart invalidation, 429, Retry-After and audit
  redaction. Unit tests check bounded memory costs and independent IP/account
  delays, including exact expiry and saturation boundaries.
- Partial #24 (REQ-SEC-004): bounded, revocable one-hour sessions and hardened
  cookies. Ignore proxy headers. Keep open for passkeys, TOTP, MFA challenges
  and trusted proxy authentication. Follow-up #25 (REQ-SEC-005): redacted
  credentials and sensitive session headers; no plaintext password on disk.
- Preflight: 79 tests, max CRAP 20.01. Deduplication: only test declaration
  boilerplate repeated. See [checks](https://github.com/luizbon/corvette-nvr/pull/109/checks)
  and the [PR record](https://github.com/luizbon/corvette-nvr/pull/109) for the
  exact-head mutation gate, tested commit and merge status.

**PR 7 — [#110: Authenticated HTTP/2 REST and multiplexed WebSockets](https://github.com/luizbon/corvette-nvr/pull/110)**

- #90 (REQ-INT-002): [binary contract test](../bins/corvette-nvr/tests/serve/api.rs)
  covers four protected HTTP/2 routes and two independent WebSocket subscriptions,
  including topic replacement and logout. [Topic tests](../crates/corvette-api/src/ws.rs)
  inject scoped reviews; the M1 event list is empty until detection lands.
- Partial #26 (REQ-SEC-006): one server-side scope for the local administrator;
  [grant tests](../crates/corvette-config/tests/https.rs) and the binary contract
  reject stale grants and hidden cameras. Keep open for users, roles and media ACLs.
  Follow-ups: #25 (REQ-SEC-005) checks redaction; #39 (REQ-ING-005) reports
  frame counts, stream rate, stalls and disconnects. MQTT remains separate.
- [Operator guide](../README.md#authenticated-rest-and-websockets). Preflight:
  85 tests passed. Deduplication: only test declarations repeated; REST and
  WebSockets share the same filtered catalog. See [checks](https://github.com/luizbon/corvette-nvr/pull/110/checks)
  and the [PR record](https://github.com/luizbon/corvette-nvr/pull/110) for
  exact-head CRAP, mutation, release recording results and merge status.

**PR 8 — [#111: Viewer roles and per-camera access](https://github.com/luizbon/corvette-nvr/pull/111)**

- #26 (REQ-SEC-006): [binary role test](../bins/corvette-nvr/tests/serve/rbac.rs)
  exercises admin and viewer sessions on the same HTTP/2 connection, explicit
  camera grants, denied reads and writes, scoped WebSocket handshakes, subscription
  rejection, logout and changed grants after restart. Role permission bits and
  filtered camera maps are compiled at startup. Unknown routes deny viewers.
- Follow-ups: #23 (REQ-SEC-003) reuses local one-time bootstrap and separates
  account penalties; #25 (REQ-SEC-005) protects viewer credentials; #90
  (REQ-INT-002) filters activity, reviews and stats; #62 (REQ-REC-001) adds
  [bounded timeline reads](../crates/corvette-storage/tests/recording_and_retention.rs).
  Live streaming, snapshot and export handlers must use the same scope when
  implemented. There is no remote user management or live config reload.
- [Operator guide](../README.md#read-only-viewers). The only duplicated block after sharing fixture setup was a test declaration.
  See the [PR record](https://github.com/luizbon/corvette-nvr/pull/111) and
  [CI checks](https://github.com/luizbon/corvette-nvr/pull/111/checks) for
  final-head CRAP, mutation counts, recording performance and merge status.

**PR 9 — [#112: Authenticated MSE and HLS](https://github.com/luizbon/corvette-nvr/pull/112)**

- #41 (REQ-STR-002): [binary HTTPS tests](../bins/corvette-nvr/tests/serve/live.rs)
  verify MSE initialization, shared keyframe fragments, sliding HLS, H.264 to
  H.265 reconnects, optional AAC, and live-only operation without an archive.
- Follow-ups: #26 (REQ-SEC-006) covers authorization on upgrades, playlists,
  init and media, including logout. #35 (REQ-ING-001) negotiates the optional
  same-session AAC track. #40 (REQ-STR-001) and #62 (REQ-REC-001) compare ten
  viewers and HLS with recorded payloads on a single upstream. The [cursor
  test](../crates/corvette-api/src/live.rs) exercises lag and format changes.
- #19 (REQ-FND-004) remains open: [demand and window bounds](../crates/corvette-media/src/live.rs)
  cover inactive readers, not enabled-model memory or all active viewer loads.
  See [operator limits](../README.md#authenticated-live-video). The shared mux,
  WebSocket guards and camera fixture avoid duplicating policy and setup.
  [PR record](https://github.com/luizbon/corvette-nvr/pull/112) and
  [checks](https://github.com/luizbon/corvette-nvr/pull/112/checks) track final
  CRAP, mutation, duplication, playback evidence and merge status.

**PR 10 — [#113: Embedded live dashboard](https://github.com/luizbon/corvette-nvr/pull/113)**

- #96 (REQ-UI-003): [Chrome desktop and mobile](../web/tests/live.spec.ts)
  exercise the release binary, installation prerequisites, real H.264 playback,
  camera groups, focus, two-core paging, reload and socket cleanup. [Asset
  tests](../crates/corvette-api/src/ui.rs) verify gzip and identity responses.
- Follow-ups: #23 (REQ-SEC-003), #26 (REQ-SEC-006) and #90 (REQ-INT-002)
  use the existing sign-in and filtered configuration. [HTTPS tests](../bins/corvette-nvr/tests/serve/dashboard.rs)
  verify the public boundary, revocation, atomic favorite updates and account
  isolation. #41 (REQ-STR-002) supplies MSE and native HLS; the Chrome gate
  exercises MSE. WebRTC and MJPEG remain separate work (#42, #43).
- [Operator guide](../README.md#embedded-live-dashboard). Reuse session policy,
  the scoped catalog and RTSP fixture. [PR record](https://github.com/luizbon/corvette-nvr/pull/113)
  and [checks](https://github.com/luizbon/corvette-nvr/pull/113/checks) track
  exact-head browser, CRAP, mutation and duplication evidence and merge status.

**PR 11 — [#114: Authenticated RTSP restreaming](https://github.com/luizbon/corvette-nvr/pull/114)**

- [#44](https://github.com/luizbon/corvette-nvr/issues/44) (REQ-STR-005):
  [binary tests](../bins/corvette-nvr/tests/serve/restream.rs) exercise the
  Basic challenge, camera-scoped access, interleaved TCP and unicast UDP on
  one physical source, both video codecs, recording, teardown and disconnect.
  [Packet tests](../crates/corvette-api/src/restream/rtp.rs) reassemble large
  slices across sequence and timestamp wrap. Reuse the camera worker, packet
  bus, negotiated parameter sets, secret resolution and timestamp conversion.
- [Local-only scope and limits](../README.md#local-rtsp-restreaming). The
  [PR record](https://github.com/luizbon/corvette-nvr/pull/114) and
  [checks](https://github.com/luizbon/corvette-nvr/pull/114/checks) track
  merge status, independent decoding, CRAP, mutation and deduplication results.
  Merged as `1b9a120`; #44 closed. See PR 12 for the memory target.

**PR 12 — [#115: Lazy model residency and memory gates](https://github.com/luizbon/corvette-nvr/pull/115)**

- [#19](https://github.com/luizbon/corvette-nvr/issues/19) (REQ-FND-004):
  [binary tests](../bins/corvette-nvr/tests/serve/enrichments.rs) toggle a
  local SafeTensors pair with SIGHUP, reject incomplete pairs and mixed
  changes, and measure release on disable. [Loader tests](../bins/corvette-nvr/src/enrichments.rs)
  cover exact payloads, limits and confinement. Authenticated requests to
  disabled enrichment endpoints return 404.
- [Four-camera gate](../bins/corvette-nvr/tests/serve/recording_gate.rs):
  zero loaded weights and **every** release RSS sample below 50,000,000 bytes
  both recording alone and with active/stalled RTSP clients. The enabled
  48 MiB reload trial is a separate, intentionally larger workload.
- [Configuration and limits](../README.md#optional-face-model-loading).
  [PR record and gate evidence](https://github.com/luizbon/corvette-nvr/pull/115)
  track merge status, CRAP, mutation and duplicate review alongside
  [CI results](https://github.com/luizbon/corvette-nvr/pull/115/checks).

### 1. Prove a recording from the binary

Track these as follow-ups to closed issues, not new feature requirements. Start with H.264 video and continuous recording; do not wait for a UI, inference model or physical camera.

1. **PR 1 — RTSP metadata and a reproducible fixture** (#35, #38, #62). Feed a short, known-good H.264 stream with several GOPs through the actual `retina` demux path using an in-process test source. Carry the negotiated codec, dimensions, clock and codec configuration to consumers. Read `timestamp()`, `is_random_access_point()` and parameter changes before consuming the frame. Separate media timing from the wall-clock recording anchor. Test wraparound, reconnect, changes of parameters and out-of-bounds dimensions. Verify a downstream recorder starts and rotates on the expected keyframes.
2. **PR 2 — Durable segments and indexing** (#62, #63). Validate timescale conversion, sample durations and decode versus presentation order. Bound buffered bytes and time even when a keyframe never arrives. Use unique, confined paths, finalise via a same-directory temporary file and atomic rename, then batch SQLite WAL inserts. Test interrupted writes, same-second restarts and database failures. Check playback with an independent reader or decoder, not just box names.
3. **PR 3 — Real `serve` worker** (#16, #18, #27, #32, #39, #40). Wire media and storage in `bins/corvette-nvr`, keeping `corvette-runtime` independent of concrete adapters. Resolve secrets and `effective_camera_state`, validate storage paths and queue budgets, and share one upstream connection per distinct camera input across roles. Subscribe the recorder before ingest. Run disk and database work off Tokio workers. Connect the watchdog, reconnect backoff, scheduled retention and shutdown hooks. Handle SIGINT and SIGTERM under one five-second drain-and-flush deadline; report failed flushes.

**Acceptance:** A binary-level test starts `serve` with a fixture camera and nonzero continuous retention, rotates at least two playable segments, then stops mid-segment. Reopen SQLite and check file sizes, camera identity, timestamps and the final flush. Repeat with two cameras, disconnect one, and verify the other continues. Exercise disk pressure without deleting protected footage.

Before declaring ingest complete, verify H.265, AAC/PCMU role selection, RTSPS and the HTTP/file input scope of #35. The existing `FileStreamSource` accepts pre-framed packets, not a media file. Test five-second GOP pre-capture with an injected trigger until M2 supplies real events.

### 2. Secure the service and expose live video

Start security work after the recording pipeline PRs merge. Live delivery depends on both the media and authorization paths. All items below are P0 except #44 (P1).

| Work | Implementation and required evidence |
| --- | --- |
| [#22](https://github.com/luizbon/corvette-nvr/issues/22) TLS and [#23](https://github.com/luizbon/corvette-nvr/issues/23) authentication | Add `corvette-api` with Axum and rustls. Test TLS 1.3 and certificate rotation without stopping cameras. Provide local first-admin setup, bounded Argon2id work, sessions, account/IP throttling and audit events. Protected routes return 401 before bootstrap; repeated failures return 429. |
| [#90](https://github.com/luizbon/corvette-nvr/issues/90) REST and WebSockets | Bring forward the camera permission checks needed from #26. Apply one deny-by-default policy to responses, topic subscriptions and media requests. Contract-test Frigate-compatible `/api/version`, `/api/config`, `/api/events` and `/api/stats` over HTTP/2, redacted configuration and authorized-only topic delivery. |
| [#41](https://github.com/luizbon/corvette-nvr/issues/41) MSE and HLS | Reuse stream descriptors and encoded packets. Serve initialization data, keyframe-aligned fragments and bounded sliding playlists. Authorize upgrades, playlists and individual segments. Test playable output, denied cameras, reconnects and slow viewers while recording. |
| [#96](https://github.com/luizbon/corvette-nvr/issues/96) Live PWA | Build `web/` with React/TypeScript and embed production assets with `rust-embed`. Test installability, security headers, login, permitted camera groups, focus and stream switching in desktop/mobile Playwright. Start with MSE/HLS; WebRTC and MJPEG follow in #42 and #43. |
| [#44](https://github.com/luizbon/corvette-nvr/issues/44) RTSP restream | After PR 3, add an opt-in authenticated TCP/UDP restream subscriber. Verify a 401 challenge, per-stream access and no second upstream connection. Follow the PWA PR. |

### 3. Measure the four-camera target from the start

For [#19](https://github.com/luizbon/corvette-nvr/issues/19), begin measuring with PR 3 and repeat after live view. Run a release binary against four repeatable sources in a separate fixture process. Record host, bitrate, GOP interval, buffer limits, warm-up, steady-state RSS and peak RSS. Require **under 50 MB steady-state RSS** with enrichments off, no disabled model allocations or routes and no recording gaps. Run a separate slow-viewer stress case. Automate the regression budget in #20.

PR 12 isolates the #19 reload and weight-lifecycle requirement from general config diffs (#33), queued enrichment jobs (#73) and face inference/library management (#76). Exercise actual weights separately from deterministic offline CI fixtures. Likewise, publish watchdog status to WebSockets in #90 and verify MQTT delivery when #89 lands.

## Stable patches

- [#138](https://github.com/luizbon/corvette-nvr/pull/138) tracks [#137](https://github.com/luizbon/corvette-nvr/issues/137),
  the v0.1.1 backport of #133 for #132 (REQ-STR-002). Verify forward-only
  catch-up, silent socket recovery and cancellation using the player tests and
  Chrome regression. See the PR for exact-head gates, merge status and field
  results. Includes the maintenance push trigger from #136, not M2 features.

- [#146](https://github.com/luizbon/corvette-nvr/pull/146) tracks [#145](https://github.com/luizbon/corvette-nvr/issues/145),
  v0.1.2 backport of the #144 player fix only (REQ-STR-002, REQ-UI-003).
  Test persistent Stream down feedback, automatic recovery and retry teardown.
  See the PR for exact gates, merge status and field checks. No MQTT, M2 or
  camera inventory changes; #129 tracks the separate Home Assistant rollout.

- [#197](https://github.com/luizbon/corvette-nvr/pull/197) tracks [#195](https://github.com/luizbon/corvette-nvr/issues/195),
  v0.1.3 backport of [#196](https://github.com/luizbon/corvette-nvr/pull/196)
  for #184 (REQ-STR-005). Subscribe before PLAY succeeds and keep queued
  keyframes on repeat PLAY. Test source withdrawal, replacement, TCP/UDP and
  reconnect without importing M2 or its hold API. See the PR for exact-head
  CRAP, mutation, deduplication, CI and merge status, and #195 for release
  verification, field measurements and rollback.

- [#201](https://github.com/luizbon/corvette-nvr/pull/201) tracks [#198](https://github.com/luizbon/corvette-nvr/issues/198),
  v0.1.4 backport of [#200](https://github.com/luizbon/corvette-nvr/pull/200)
  (REQ-ING-001/004, REQ-STR-002). Resume at a random access picture after a
  discarded H.264 unit. Loopback tests verify timed live fragments in one
  epoch, EOF, timestamp validation and fatal NAL errors. See PR for exact-head
  gates, CI and merge status and #198 for pilot validation and rollback.

- [PR #223: Reset stable camera backoff after a healthy run](https://github.com/luizbon/corvette-nvr/pull/223)
  tracks [#222](https://github.com/luizbon/corvette-nvr/issues/222), the v0.1.5
  backport of #221. A healthy run resets the next reconnect delay while total
  restart counting remains unchanged. See the PR for exact-head gates and merge
  status; stable field validation and release remain separate.

- [PR #231: Backport sparse-keyframe recording to stable](https://github.com/luizbon/corvette-nvr/pull/231) tracks [#224](https://github.com/luizbon/corvette-nvr/issues/224) and [#229](https://github.com/luizbon/corvette-nvr/pull/229). At a time, size or sample limit the recorder continues in a `cv1c_` file instead of discarding frames until the next keyframe. Retention keeps the predecessor files needed for decoding. See the PR for exact-head gates, CI and merge status; stable release and field validation remain separate.

## After M1

- **M2:** Build CPU decode and deterministic replay first. Add Eco scheduling, luma motion, masks and zones, then crop batching, detector backends, tracking, lifecycle events and snapshots. Feed events into pre-capture and retention. Replay the same clip on legacy and accelerated paths; compare events and confirm recording continuity. Add performance and untrusted-input tests throughout.
- **M3:** Complete RBAC, session hardening and auditing before broadening access. Use tracked events for review aggregation, MQTT and notifications. Add previews, exports, cases, media reconciliation, WebRTC and Birdseye. Verify Home Assistant contracts and that referenced recordings survive retention.
- **M4:** Implement atomic reload and profiles before editable settings. Index motion before historical search. Add telemetry, redacted diagnostics, adaptive live modes, review history and setup tools. Test invalid reload rollback without interrupting recording.
- **M5:** Deliver discovery and manual PTZ before autotracking. Verify movement suppression and return-to-home against replayable camera responses.
- **M6:** Bound the enrichment queue and load only enabled models. Add audio, speech, face, plate and classification features plus management UI. Repeat disabled-memory and dynamic activation tests.
- **M7:** Build permission-filtered embeddings and search before triggers, summaries and chat. Verify camera isolation and explicit opt-in for remote processing.
- **M8:** Isolate detector plugins behind the IPC contract before vendor adapters. Keep HomeKit and Frigate+ opt-in and independently testable.

For each PR, link the issue and its [acceptance criteria](requirements/README.md), tag tests that actually assert the behaviour, and run focused tests plus `just preflight`. Record reproducible evidence before closing an issue. Keep this plan separate from the machine-parsed requirements and GitHub sync inputs.
