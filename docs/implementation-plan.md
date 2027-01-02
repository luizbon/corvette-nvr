# Corvette NVR implementation plan

**First release goal:** Run one `corvette-nvr serve` process, record playable video from four cameras, and let an authenticated user watch permitted cameras in a browser. A stalled camera or slow viewer must not interrupt other recordings.

The long-term goal is a local-first, single-binary Rust NVR that replaces Frigate on the owner's cameras. The [roadmap](roadmap.md) sets the order of work. Preserve compressed video on the recording path, decode only for consumers that need pixels, and load optional AI only on demand. A legacy CPU without AVX2 must remain usable; accelerators improve throughput rather than determine whether recording works.

For the current priority and deployed baseline, start with the [handoff](handoff.md).
The backlog counts and original sequence below are historical snapshots.

## Backlog and code baseline

Planning snapshot: 2026-12-16, after `0da7f36` (#121). The [GitHub backlog](https://github.com/luizbon/corvette-nvr/issues) has 15 parent epics and **88 requirement issues** (24 closed, 64 open). Count requirements only. The [matrix](requirements/traceability-matrix.md) is the scope ledger; test tags show traceability, not end-to-end acceptance.

| Milestone | Closed / total requirements | Open issue numbers |
| --- | ---: | --- |
| M0 Foundation | 6 / 6 | None |
| M1 Secure recorder and live view | 16 / 16 | None |
| M2 Detection and tracking | 1 / 18 | #20, #29, #36–37, #46–48, #51–54, #57–61, #65 |
| M3 Review and integrations | 1 / 15 | #24, #28, #42, #45, #64, #66–71, #89, #91, #117 |
| M4 Operations and full UI | 0 / 10 | #33–34, #43, #49–50, #94–95, #97, #100–101 |
| M5 Camera control | 0 / 4 | #85–88 |
| M6 Optional enrichments | 0 / 7 | #73–78, #99 |
| M7 Semantic search and GenAI | 0 / 8 | #72, #79–84, #98 |
| M8 Plugins and external services | 0 / 4 | #55–56, #92–93 |

## M2: original sequence

[Implementation sequence, acceptance tests and release gates](m2-implementation-plan.md). Start with local privacy holds, then CPU decode and deterministic replay. Detection and tracking must not block recording. Read-only Home Assistant privacy moved forward from M3.

**Planning [PR #118](https://github.com/luizbon/corvette-nvr/pull/118)** references #116 (REQ-ING-006) and #117 (REQ-INT-006). The [PR record](https://github.com/luizbon/corvette-nvr/pull/118) tracks gate results and merge status. This defines requirements and updates traceability assertions, not runtime behaviour. Neither issue closes on planning.

**PR 13 — [#119: Local camera privacy and safe resume](https://github.com/luizbon/corvette-nvr/pull/119)**

- Resolves [#116](https://github.com/luizbon/corvette-nvr/issues/116) (REQ-ING-006);
  follows up #39 and #26. [Operator contract](../README.md#local-camera-privacy).
- [Two-camera binary tests](../bins/corvette-nvr/tests/serve/privacy.rs) cover
  authenticated holds, restart/backoff, ACLs, recording finalisation, RTSP/MSE
  revocation, HLS eviction, sibling continuity and a single IDR-aligned resume.
  [Lease tests](../crates/corvette-api/src/privacy.rs) cover independent holds,
  disabled cameras and storage errors. No real privacy switch or source is changed.
- [Tested SHA, gate results and merge record](https://github.com/luizbon/corvette-nvr/pull/119)
  and [CI](https://github.com/luizbon/corvette-nvr/pull/119/checks). #117 remains M3.

**PR 14 — [#120: Opt-in CPU decode and offline replay](https://github.com/luizbon/corvette-nvr/pull/120)**

- Partial #37 (`REQ-ING-003`): shared, separate and detect-only sources,
  independent retries and privacy in [binary tests](../bins/corvette-nvr/tests/serve/live.rs).
  [RTSP tests](../crates/corvette-storage/tests/rtsp_recording.rs) cover AVC/HEVC luma,
  loss, wrap, cropping, format changes and recording under queue pressure.
- Partial #61 (`REQ-TRK-005`): two deterministic passes through a confined native
  segment. Partial #29 (`REQ-SEC-009`): [bounds and malformed clips](../crates/corvette-storage/src/replay.rs).
  Hardware adapters, the replay UI and the broader fuzz suite remain open.
- [Configuration and packaging](../README.md#optional-cpu-decoding) ·
  [tested head, gate evidence and merge status](https://github.com/luizbon/corvette-nvr/pull/120) ·
  [CI](https://github.com/luizbon/corvette-nvr/pull/120/checks).

**PR 15 — [#121: Bounded configuration and offline parser contracts](https://github.com/luizbon/corvette-nvr/pull/121)**

- Partial [#29](https://github.com/luizbon/corvette-nvr/issues/29) (`REQ-SEC-009`).
  [Configuration regressions](../crates/corvette-config/tests/budgets.rs) cover
  exact byte and alias boundaries, block/flow depth, multiple documents and
  template expansion. CLI tests reject truncation in validation, import and
  the shared startup/reload loader.
- `just parser-gate` replays [synthetic camera contracts](../crates/corvette-api/tests/parser_contract.rs)
  (64 cases per property, seed `0xC0150009`), incomplete messages and typed
  [HTTP query cases](../crates/corvette-api/src/rest.rs) offline. Keep reduced
  regression examples as assertions beside the relevant contract. Linux CI
  limits each test process to 512 MiB address space, 10 CPU seconds and
  15 seconds wall time with a two-second termination grace period. These are
  test limits, not per-request production guarantees. No live inputs or
  arbitrary-byte `cargo-fuzz` targets; #29 remains open.
- [Tested SHA, gate evidence and merge record](https://github.com/luizbon/corvette-nvr/pull/121) ·
  [CI checks](https://github.com/luizbon/corvette-nvr/pull/121/checks).

**PR 16 — [#122: Motion detection and Eco scheduling](https://github.com/luizbon/corvette-nvr/pull/122)**

- #46 (`REQ-MOT-001`): [scalar and native motion](../crates/corvette-tracking/tests/motion.rs),
  byte-pair parity, geometry limits, noise, connected components and flash suppression.
- Partial #36 (`REQ-ING-002`): [binary tests](../bins/corvette-nvr/tests/serve/live.rs)
  cover keyframe idle, burst, privacy and recorded P pictures. Virtual time tests
  cover cooldown and demand renewal; connecting real tracks remains PR 21.
- Partial #20 (`REQ-FND-005`): [offline Criterion motion](../crates/corvette-tracking/benches/motion.rs)
  in Linux CI. Tracking, muxing, allocations and profile budgets remain PR 27.
- [Operator guide](../README.md#optional-cpu-decoding) ·
  [tested head, gate evidence and merge record](https://github.com/luizbon/corvette-nvr/pull/122) ·
  [CI](https://github.com/luizbon/corvette-nvr/pull/122/checks).

PR 16 merged `1f05bbe` ([gate results](https://github.com/luizbon/corvette-nvr/pull/122#issuecomment-7767106780), [post-merge CI](https://github.com/luizbon/corvette-nvr/actions/runs/49773239285)).

**PR 16a — [#124: Privacy-aware Live](https://github.com/luizbon/corvette-nvr/pull/124)**

- [#123](https://github.com/luizbon/corvette-nvr/issues/123) (`REQ-UI-009`):
  [HTTPS admission tests](../bins/corvette-nvr/tests/serve/privacy.rs) and
  [desktop/mobile browser tests](../web/tests/live.spec.ts). Local holds only;
  #117 tracks Home Assistant. [Gate evidence and merge status](https://github.com/luizbon/corvette-nvr/pull/124),
  [CI](https://github.com/luizbon/corvette-nvr/pull/124/checks).

**PR 16b — [#125: Read-only Home Assistant privacy](https://github.com/luizbon/corvette-nvr/pull/125)**

- [#117](https://github.com/luizbon/corvette-nvr/issues/117) (`REQ-INT-006`, brought forward from M3),
  reuses #116 and #123. [Configuration and limits](../README.md#read-only-home-assistant-privacy).
- [Synthetic TLS and policy tests](../crates/corvette-api/src/home/tests.rs) cover
  subscription, scope, state order, expiry, approval and reconnect. [EcoLegacy startup](../bins/corvette-nvr/src/pipeline.rs)
  and [HTTPS tests](../bins/corvette-nvr/tests/serve/privacy.rs) check initial holds and roles.
- [Tested SHA, gate evidence and merge status](https://github.com/luizbon/corvette-nvr/pull/125)
  · [CI](https://github.com/luizbon/corvette-nvr/pull/125/checks). No pilot or device changes.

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
- #19 (REQ-FND-004) was still open at PR 9: [demand and window bounds](../crates/corvette-media/src/live.rs)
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

- [Merged as `4c1cb5b`](https://github.com/luizbon/corvette-nvr/commit/4c1cb5bfd05901d2d54cd4575414fc73cd154254). #19 closed. [Post-merge checks](https://github.com/luizbon/corvette-nvr/actions/runs/49694168813) passed. The preceding PR entries describe the scope at each merge, not today's open issues.

## Release checkpoints

- [#125](https://github.com/luizbon/corvette-nvr/pull/125) closed #117
  (REQ-INT-006) at `28544f0`. [Post-merge CI](https://github.com/luizbon/corvette-nvr/actions/runs/49879024920)
  passed. The TLS fixture does not establish physical switch behaviour.
- [#127](https://github.com/luizbon/corvette-nvr/pull/127) tracks
  [#126](https://github.com/luizbon/corvette-nvr/issues/126): standing release
  and field checks, starting with `v0.2.0-alpha.2`. See the PR for exact-head
  gates and merge status, and the issue for published assets and pilot evidence.
- [#131](https://github.com/luizbon/corvette-nvr/pull/131) addresses
  [#130](https://github.com/luizbon/corvette-nvr/issues/130) (REQ-INT-006):
  retain numbered switch IDs in validation and TLS subscriptions. The PR tracks
  [gates](https://github.com/luizbon/corvette-nvr/pull/131#issuecomment-7785339402)
  passed; merged `faafec5`. Real-device validation remains separate in #129.
- [#133](https://github.com/luizbon/corvette-nvr/pull/133) addresses #132
  (REQ-STR-002, REQ-UI-009) and #128 (REQ-SEC-006). Check forward-only
  catch-up, silent-stream replacement, unaffected tiles and logout during
  refresh. Merged `9af7582`; [gates and alpha.3 field checks](https://github.com/luizbon/corvette-nvr/pull/133#issuecomment-7786283202).
- [#136](https://github.com/luizbon/corvette-nvr/pull/136) tracks #135:
  post-merge CI for stable backports. See the PR for gate evidence and merge
  status. Merged `af07b5c`; [#138](https://github.com/luizbon/corvette-nvr/pull/138)
  backported #133 to v0.1.1, closing #137 on the stable line ([field results](https://github.com/luizbon/corvette-nvr/issues/137#issuecomment-7792417291)).
- [#139](https://github.com/luizbon/corvette-nvr/pull/139) tracks #134
  (REQ-ING-006): separate lease progress from real filesystem latency in
  privacy policy tests. See the PR for fault probes, gates and merge status.
  No runtime change or release. Merged `e1526a3`.
- [#141](https://github.com/luizbon/corvette-nvr/pull/141) tracks #140
  (REQ-INT-006, REQ-ING-006, REQ-UI-009): MQTT-only privacy authority,
  post-subscription freshness, expiry, revocation and Live restoration.
  See the PR for gates, merge status and alpha.4 validation. #129 still
  needs actual publisher and device evidence; #89 covers broader MQTT work.

- [#144](https://github.com/luizbon/corvette-nvr/pull/144) tracks #143
  (REQ-INT-006, REQ-ING-006, REQ-UI-009). The pilot uses origin enforcement,
  optional MQTT visibility hints and a Stream down badge. Strict mode stays
  available but #142 is not a pilot prerequisite. See the PR for gates, merge
  status and alpha.5 validation. #129 tracks real HA automation and enrollment.

- [#194](https://github.com/luizbon/corvette-nvr/pull/194) tracks #147, a
  test-only follow-up to #146. Isolate the [requirements scanner fixtures](../crates/corvette-reqcheck/src/scanner.rs)
  from stale files and parallel runs. See the PR for exact-head CRAP, scanner
  mutation, deduplication, [CI](https://github.com/luizbon/corvette-nvr/pull/194/checks)
  and merge status. No runtime or pilot change.

- [PR 17 / #152](https://github.com/luizbon/corvette-nvr/pull/152) tracks
  #47 (REQ-MOT-002, named masks and object filter policy) and #51 (REQ-DET-001,
  crop planning and per-camera batch queues). See the linked PR for exact-head
  preflight, CRAP, mutation and dedup results, merge status and alpha.6 field
  evidence. Keep both open pending detector/track integration and authenticated
  mask commands per the [M2 plan](m2-implementation-plan.md).
- [PR 18 / #153](https://github.com/luizbon/corvette-nvr/pull/153) tracks
  #54 (REQ-DET-004): bounded tensor decoders, class-aware NMS and custom
  labels through full-frame mask fixtures. See the PR for exact-head checks,
  deduplication review and merge record. Keep #54 open for model integration,
  tracking and MQTT per the [M2 plan](m2-implementation-plan.md). No runtime
  change to deploy; field validation follows with CPU inference.
- [PR 19 / #154](https://github.com/luizbon/corvette-nvr/pull/154) tracks
  #53 (REQ-DET-003), the legacy CPU backend, and exercises #54's output
  decoder. See the linked PR for exact-head gates, merge and alpha.7 evidence.
  Qualify the same binary on a constrained pre-AVX2 target and the low-memory
  pilot host before closing #53. This is an offline detector check, not live
  camera inference or completion of #54. Also follows up #20 and #62: avoid
  duplicating the segment payload on flush to preserve the four-camera RSS
  ceiling with the new binary. Keep the byte-for-byte recording gate.

- [PR 20 / #155](https://github.com/luizbon/corvette-nvr/pull/155) tracks
  #52 (REQ-DET-002): opt-in ONNX CPU sessions, native run latency, explicit
  fallback policy and reference parity with #53 through #54's shared decoder.
  See the PR for exact-head preflight, CRAP, affected mutations, deduplication
  and merge status. Keep #52 open for actual device adapters and hardware
  evidence in PR 26. No change to the deployed `serve` path or release build.

- [PR 21 / #156](https://github.com/luizbon/corvette-nvr/pull/156) tracks
  #57 (REQ-TRK-001) and #58 (REQ-TRK-002): [bounded association, expiry and
  promotion](../crates/corvette-tracking/tests/tracks.rs). The [INT8 fixture](../crates/corvette-inference/tests/legacy.rs)
  exercises #36 (REQ-ING-002) and #51 (REQ-DET-001) feedback without a camera.
  Keep those integrations open for live model dispatch. Partial #20: offline
  16-track Criterion sample, not a hardware budget. See the PR for exact-head
  preflight, CRAP, affected mutations, deduplication and merge record. No
  release for this library step: `serve` still runs motion-only analysis.

- [PR 22 / #157](https://github.com/luizbon/corvette-nvr/pull/157) tracks
  #48 (REQ-MOT-003) and #59 (REQ-TRK-003): [validated camera policies](../crates/corvette-config/tests/zones.rs),
  [zone inertia, perspective speed, stationary transitions and expiry](../crates/corvette-tracking/tests/tracks.rs)
  and [INT8 crop checks](../crates/corvette-inference/tests/legacy.rs). See the PR
  for exact-head preflight, CRAP, affected mutations, deduplication, [CI](https://github.com/luizbon/corvette-nvr/pull/157/checks)
  and merge record. No release for this offline tracker step. Live dispatch,
  persisted lifecycle events (#60) and hardware budgets (#20) remain separate.

- [PR 23 / #158](https://github.com/luizbon/corvette-nvr/pull/158) tracks
  #47 (REQ-MOT-002) and #54 (REQ-DET-004), partial #89 (REQ-INT-001):
  [isolated controls](../README.md#isolated-mask-controls), [exact grants](../crates/corvette-config/tests/masks.rs)
  and [TLS broker, custom-label and loss tests](../crates/corvette-api/src/mqtt/tests.rs).
  See the PR for the Mosquitto ACL trial, exact-head CRAP, mutation, deduplication,
  [CI](https://github.com/luizbon/corvette-nvr/pull/158/checks) and merge record.
  No production broker or pilot rollout. #60 still needs live model dispatch
  and lifecycle publication; #89 retains native exports and full compatibility.

- [PR 24a / #159](https://github.com/luizbon/corvette-nvr/pull/159) tracks
  the custom API half of #60 (REQ-TRK-004): [authenticated create, end and scoped reads](../bins/corvette-nvr/tests/serve/events.rs),
  [deadlines and quotas](../crates/corvette-storage/tests/events.rs), and
  [recording retention through restart and late commits](../crates/corvette-storage/tests/recording_and_retention.rs).
  See the PR for exact-head CRAP, mutation, deduplication, [CI](https://github.com/luizbon/corvette-nvr/pull/159/checks)
  and merge record. Keep #60 open for live detector dispatch, persisted
  object transitions and MQTT/WS delivery. No standalone pilot build for
  the manual API; validate with the integrated event milestone.

- [PR 24b / #160](https://github.com/luizbon/corvette-nvr/pull/160) tracks
  the object timeline in #60 (REQ-TRK-004): [confirmed transitions and late
  enrichment](../crates/corvette-tracking/tests/tracks.rs), [atomic SQLite
  batches, ordering across reopen and per-camera bounds](../crates/corvette-storage/tests/timeline.rs)
  and [offline INT8 marker to journal](../bins/corvette-nvr/tests/model_check.rs).
  See the PR for exact-head CRAP, affected mutation, deduplication,
  [CI](https://github.com/luizbon/corvette-nvr/pull/160/checks) and merge record.
  Keep #60 open for privacy-aware MQTT/WS delivery and live model dispatch.
  No release for this library step; `serve` still does not run a detector.

- [PR 24c / #161](https://github.com/luizbon/corvette-nvr/pull/161) tracks
  #60 (REQ-TRK-004), partial #89 (REQ-INT-001) and follow-up #90 (REQ-INT-002):
  commit before distribution, [scoped authenticated sockets](../bins/corvette-nvr/tests/serve/objects.rs),
  [privacy and lag](../crates/corvette-api/src/ws.rs), [command-free export](../crates/corvette-config/tests/masks.rs)
  and [TLS MQTT envelopes and queue isolation](../crates/corvette-api/src/mqtt/tests.rs).
  See the PR for exact-head CRAP, affected mutation, deduplication,
  [CI](https://github.com/luizbon/corvette-nvr/pull/161/checks) and merge status.
  No field release until live dispatch (#60); #89 still needs native exports
  and full compatibility. No change to HA, the production broker or the pilot.

- [PR 24d / #162](https://github.com/luizbon/corvette-nvr/pull/162) tracks
  partial #51 (REQ-DET-001), #47 (REQ-MOT-002), #60 (REQ-TRK-004), #37
  (REQ-ING-003) and follow-up #53 (REQ-DET-003). [Color planes and marker
  lifecycle](../crates/corvette-storage/tests/rtsp_recording.rs), [checked
  crops](../crates/corvette-inference/src/crop.rs) and [loss accounting](../bins/corvette-nvr/src/analysis.rs).
  See the PR for exact-head CRAP, affected mutation, deduplication,
  [CI](https://github.com/luizbon/corvette-nvr/pull/162/checks) and merge status.
  No release: synthetic fixture only. Live dispatch with a reviewed model,
  hardware decode and GPU batching remain separate work.

- [PR 24e / #163](https://github.com/luizbon/corvette-nvr/pull/163) tracks
  #54 (REQ-DET-004): [raw SSD anchors, LiteRT agreement, label overrides,
  NMS and malformed inputs](../crates/corvette-inference/tests/outputs.rs).
  See the PR for exact-head CRAP, affected mutation, deduplication,
  [CI](https://github.com/luizbon/corvette-nvr/pull/163/checks) and merge status.
  No release for decoder-only support. Trained graph loading, live dispatch
  and validation on the pilot remain outstanding.

- [PR 24f / #164](https://github.com/luizbon/corvette-nvr/pull/164) tracks
  follow-up #53 (REQ-DET-003) and partial #54 (REQ-DET-004): [pinned CPU
  graph, LiteRT comparison, labels and substitution tests](../crates/corvette-inference/tests/mobilenet.rs)
  and [malformed predictor recovery](../crates/corvette-inference/src/legacy/mobilenet.rs).
  See the PR for exact-head CRAP, affected mutation, deduplication,
  [CI](https://github.com/luizbon/corvette-nvr/pull/164/checks) and merge status.
  No field release for an offline backend. Camera cropping for this unsigned
  input, live dispatch (#60) and old-host validation remain outstanding.

- [PR 24g / #165](https://github.com/luizbon/corvette-nvr/pull/165) tracks
  partial #51 (REQ-DET-001), #54 (REQ-DET-004), #47 (REQ-MOT-002), #60
  (REQ-TRK-004), #37 (REQ-ING-003) and follow-up #53 (REQ-DET-003).
  [Unsigned samples and padding](../crates/corvette-inference/src/crop.rs);
  [loopback RTSP to MobileNet, projected masks and tracking](../crates/corvette-storage/tests/rtsp_recording.rs).
  See the PR for exact-head CRAP, affected mutation, deduplication,
  [CI](https://github.com/luizbon/corvette-nvr/pull/165/checks) and merge status.
  No release for this library path. Bounded live dispatch, MQTT propagation
  and old-host validation of the trained model remain outstanding.

- [PR 24h / #166](https://github.com/luizbon/corvette-nvr/pull/166) tracks partial
  #51 (REQ-DET-001), #37 (REQ-ING-003) and follow-ups #53 (REQ-DET-003),
  #116 (REQ-ING-006) and #62 (REQ-REC-001). [Shared model admission](../bins/corvette-nvr/src/pipeline.rs),
  [busy and malformed samples](../bins/corvette-nvr/src/analysis/live.rs),
  [loopback RTSP, protected counts, recording and hold](../bins/corvette-nvr/tests/serve/live.rs).
  See the PR for exact-head CRAP, affected mutation, deduplication,
  [CI](https://github.com/luizbon/corvette-nvr/pull/166/checks) and merge status.
  Target v0.2.0-alpha.8 for an isolated old-host trial. Live tracking,
  object events and batched inference remain outside this preview.

- [PR 24i / #169](https://github.com/luizbon/corvette-nvr/pull/169) tracks
  #167 and partial #51, #37; follows up #36, #53, #116 and #62.
  [Bounded motion dispatch, stale completions and decode timings](../bins/corvette-nvr/src/analysis.rs)
  (REQ-ING-002/003/006, REQ-DET-001/003), [blocked-model tests](../bins/corvette-nvr/src/analysis/live.rs)
  and [public RTSP recording and hold](../bins/corvette-nvr/tests/serve/live.rs)
  (REQ-REC-001). See the PR for exact-head CRAP, affected mutation, deduplication,
  [CI](https://github.com/luizbon/corvette-nvr/pull/169/checks) and merge status.
  Merged as `7779707`. [Alpha.9 results](https://github.com/luizbon/corvette-nvr/issues/167#issuecomment-7859798250)
  close #167. Real-stream qualification remains open under #170.

- [PR #172](https://github.com/luizbon/corvette-nvr/pull/172) addresses #171,
  portable contributor [handoff](handoff.md) and [delivery](delivery.md).
  Verify entry points and offline `just handoff` from a clean clone, then
  check the previous release manifest against its tag. See the PR for
  exact-head preflight, CRAP, mutation scope, deduplication, [CI](https://github.com/luizbon/corvette-nvr/pull/172/checks)
  and merge status. No runtime or requirement changes; no release or pilot change.

- [PR 24j / #173](https://github.com/luizbon/corvette-nvr/pull/173) tracks #170, #37 (`REQ-ING-003`)
  and #51 (`REQ-DET-001`): opt-in `hwaccel: vaapi` via `kodecs-vaapi` with
  automatic CPU fallback, separated `keyframe_decode_us`, `inter_decode_us`,
  `motion_us`, `keyframe_frames`, `inter_frames`, `decode_backend` and
  `decode_fallback` telemetry, and a public 1080p/15 fps inter-frame
  regression in [live tests](../bins/corvette-nvr/tests/serve/live.rs) and
  [analysis](../bins/corvette-nvr/src/analysis.rs). Merged as `85844af`.
  [Alpha.10](https://github.com/luizbon/corvette-nvr/issues/170#issuecomment-7863859157)
  verified VA-API but lost five analysis packets before inference.

- [PR 24k / #174](https://github.com/luizbon/corvette-nvr/pull/174) tracks
  partial #170, #37 and #51. [Sample after reordering, before VA-API download](../crates/corvette-media/src/decode/vaapi.rs)
  (REQ-ING-002/003), retaining decoded frame counts and independent
  [1080p recording](../bins/corvette-nvr/tests/serve/live.rs) (REQ-REC-001).
  See the PR for exact-head CRAP, affected mutation, deduplication,
  [CI](https://github.com/luizbon/corvette-nvr/pull/174/checks) and merge status.
  Merged as `48e80e4`. [Alpha.11 field evidence](https://github.com/luizbon/corvette-nvr/issues/170#issuecomment-7878948455):
  12 analysis drops before any inter-frame output; no pilot promotion.

- [PR 24l / #175](https://github.com/luizbon/corvette-nvr/pull/175) tracks
  partial #170, #37 (REQ-ING-002/003) and #51. Reuse only a flushed worker
  after same-stream queue loss and measure keyframe phases. See [tests](../crates/corvette-media/src/decode/vaapi.rs)
  and the PR for exact-head CRAP, affected mutation, deduplication,
  [CI](https://github.com/luizbon/corvette-nvr/pull/175/checks) and merge status.
  Merged as `6102278`. [Alpha.12 field evidence](https://github.com/luizbon/corvette-nvr/issues/170#issuecomment-7879664831):
  ten drops and ambiguous backend after loss. Earlier VA-API claims on that
  relay need requalification.

- [PR 24m / #177](https://github.com/luizbon/corvette-nvr/pull/177) tracks
  #176, partial #170 and #37 (REQ-ING-003/006). Separate requested and pending
  state from [keyframe evidence](../crates/corvette-media/src/decode/vaapi.rs),
  count fallback and flush reuse across gaps, and erase history on holds.
  See the PR for exact-head CRAP, affected mutation, deduplication,
  [CI](https://github.com/luizbon/corvette-nvr/pull/177/checks) and merge status.
  Merged `eb00a6f`; [alpha.13 field results](https://github.com/luizbon/corvette-nvr/issues/170#issuecomment-7880543838)
  confirmed CPU fallback on the relay. #176 closed.

- [PR 24n / #179](https://github.com/luizbon/corvette-nvr/pull/179) tracks
  #178 and partial #170 / #37 (REQ-ING-003/006). Separate last successful input
  codec from the last failed open and its bounded stage. Verify on alpha.14
  before closing #178. See PR for exact-head CRAP, affected mutation, deduplication,
  [CI](https://github.com/luizbon/corvette-nvr/pull/179/checks) and merge status.

- [PR 24o / #182](https://github.com/luizbon/corvette-nvr/pull/182) tracks
  #181 and partial #170 (REQ-DET-003, related #51 / #53). Time six sequential
  calls on the pinned public fixture, then measure alpha.15 on the old host.
  Keep live qualification separate. See PR for exact-head CRAP, affected
  mutation, deduplication, [CI](https://github.com/luizbon/corvette-nvr/pull/182/checks)
  and merge status.

- [PR 24p / #187](https://github.com/luizbon/corvette-nvr/pull/187) tracks
  #185 and references the [completed #181 validation](https://github.com/luizbon/corvette-nvr/issues/181#issuecomment-7899953163)
  and open #170. Share one daily contributor scan across worktrees and record
  the [offline continuity protocol](delivery.md#offline-diagnostic-continuity).
  See the PR for exact-head CRAP, mutation applicability, deduplication,
  [CI](https://github.com/luizbon/corvette-nvr/pull/187/checks) and merge status.
  Documentation only; no binary or pilot change.

- [PR 24q / #188](https://github.com/luizbon/corvette-nvr/pull/188) tracks
  #186 (REQ-DET-003; follow-up to #181, related #53 and open #170).
  Attribute the pinned graph's wall time to executed operators and selected
  kernels. Compare alpha.16 against the uninstrumented control and alpha.15
  on the old host before closing #186. No live qualification. See PR for
  exact-head CRAP, affected mutation, deduplication,
  [CI](https://github.com/luizbon/corvette-nvr/pull/188/checks) and merge status.
- [PR 25 / #180](https://github.com/luizbon/corvette-nvr/pull/180) tracks
  partial #58 (REQ-TRK-002) and #8 (EPIC-08): `objects.filters` in config
  (global and per camera, validated at parse), Frigate importer mapping that
  resolves pixel areas and pixel-space ratios against each camera's effective
  detect frame and maps `threshold` to the tracker promotion floor, and
  tracker-bound export (`EffectiveCameraConfig::tracker_filter`).
  [Config regressions](../crates/corvette-config/tests/object_filters.rs).
  See the PR for exact-head CRAP, affected mutation, deduplication,
  [CI](https://github.com/luizbon/corvette-nvr/pull/180/checks) and merge status.
  Wiring the merged bounds into tracker construction in the live path is
  [#183](https://github.com/luizbon/corvette-nvr/issues/183). Merged as
  `40b149e5d7326342e08ee8876a07c88290e08bb1`; #183 remains open.

- [PR 24r / #190](https://github.com/luizbon/corvette-nvr/pull/190) tracks
  #189 (REQ-DET-003, related #186 and #170). Compare the six pinned MobileNet
  pointwise layers with and without spatial row coalescing. Require matching
  tensors, LiteRT tolerances, mask projection and executed dispatch before
  [paired field trials](delivery.md#offline-diagnostic-continuity) on alpha.17.
  Keep the live path direct. See PR for exact-head CRAP, affected mutation,
  deduplication, [CI](https://github.com/luizbon/corvette-nvr/pull/190/checks)
  and merge status. Close #189 only after recording the field decision.

- [#196](https://github.com/luizbon/corvette-nvr/pull/196) tracks #184
  (REQ-STR-005, #5). Reserve the bounded RTSP subscription before PLAY
  succeeds. Verify the first keyframe, repeated PLAY and source replacement
  with [control regressions](../crates/corvette-api/src/restream/control.rs)
  and Linux TCP/UDP and privacy fixtures, with and without instrumentation.
  See PR for exact-head CRAP, mutation, deduplication,
  [CI](https://github.com/luizbon/corvette-nvr/pull/196/checks) and merge status.
  Stable backport and release validation are separate in [#195](https://github.com/luizbon/corvette-nvr/issues/195).

- [#199](https://github.com/luizbon/corvette-nvr/pull/199) references
  [#198](https://github.com/luizbon/corvette-nvr/issues/198) (REQ-ING-001/004/005).
  Distinguish ingest exits without exposing raw errors. Verify queue eviction,
  EOF, cancellation and watchdog categories in the pipeline and corrupt RTP,
  reordering and fresh-session recovery with loopback RTSP. See the PR for
  exact-head CRAP, mutation, deduplication, [CI](https://github.com/luizbon/corvette-nvr/pull/199/checks)
  and merge status. Alpha.18 is diagnostic only; keep #198 open for the
  [isolated trial](delivery.md#operator-boundary), fix and stable validation.

- [#200](https://github.com/luizbon/corvette-nvr/pull/200) references
  [#198](https://github.com/luizbon/corvette-nvr/issues/198) (REQ-ING-001/004, REQ-STR-002).
  Discard the damaged H.264 unit and wait for a random-access picture on
  the same session. Loopback RTSP tests cover repeated corruption, live
  fragment continuity, EOF and backward PTS. See the PR for exact-head
  CRAP, mutation, deduplication, [CI](https://github.com/luizbon/corvette-nvr/pull/200/checks)
  and merge status. Gate alpha.19 for isolation, not stable promotion.

- [#201](https://github.com/luizbon/corvette-nvr/pull/201) merged the verified
  #200 fix on `release/0.1` at `a692608`. [#198](https://github.com/luizbon/corvette-nvr/issues/198)
  closed after stable v0.1.4 validation. See PR and issue for gates and rollout.
- [#202](https://github.com/luizbon/corvette-nvr/pull/202) references
  [#191](https://github.com/luizbon/corvette-nvr/issues/191) (REQ-REC-001/002).
  Link shared-source motion and box counts to the recorded generation and
  sample span. Verify persisted tiers in the MobileNet and 1080p serve fixtures,
  late updates, isolation and bounded queues. See PR for exact-head CRAP,
  mutation, deduplication, [CI](https://github.com/luizbon/corvette-nvr/pull/202/checks)
  and merge outcome. Separate detect clocks and field comparison remain open.

- [PR #203: Apply effective per-label filters in live camera analysis](https://github.com/luizbon/corvette-nvr/pull/203)
  tracks [#183](https://github.com/luizbon/corvette-nvr/issues/183) (`REQ-TRK-002`)
  and references #58, #57 and #170. `TrackerPolicy` carries default and per-label
  bounds, zones and stationary policy. Live model completions own their rows,
  tick the tracker once per result and start a fresh tracker after reconnect.
  Tests cover two labels, two camera overrides, empty results, stale generations,
  quiet-frame stationary rechecks and motion-only sessions. See the PR for
  exact-head CRAP, mutation, deduplication,
  [CI](https://github.com/luizbon/corvette-nvr/pull/203/checks) and merge status.
  Live field qualification and detection events remain open.

- [PR #204: Bound live detector concurrency by hardware tier](https://github.com/luizbon/corvette-nvr/pull/204)
  tracks [#193](https://github.com/luizbon/corvette-nvr/issues/193) (`REQ-FND-001`).
  `RuntimeProfile` carries a bounded inference count. The live path shares independent
  MobileNet instances across cameras and skips a crop when its session already has an
  inference or every slot is busy. The pool is capped at the enabled MobileNet camera
  count. Tests cover crop identity, ordering, admission, profile limits and shared plans.
  Real-camera throughput, detection events and #170 field qualification remain open.
  See the PR for exact-head gates and merge status.

- [PR #205: Persist live object lifecycle transitions](https://github.com/luizbon/corvette-nvr/pull/205)
  references [#60](https://github.com/luizbon/corvette-nvr/issues/60) (`REQ-TRK-004`).
  Live sessions start and finish a lifecycle with each stream generation.
  `ObjectWriter` binds the original privacy lease and attached recording index
  to quiet-frame, completion and teardown commits. A blocking commit retains
  session ownership, so cancellation cannot reorder `gone` before `visible`.
  Teardown closes active objects once, using the retiring stream clock. Tests
  cover visible transitions, reconnect `gone`, delayed revoke/resume, worker
  teardown, in-flight cancellation and storage without HTTPS visibility or
  catalog access. Live sub-label attribution and field qualification remain open.

- [PR #206: Synchronize Eco readiness with recorder health](https://github.com/luizbon/corvette-nvr/pull/206)
  references [#192](https://github.com/luizbon/corvette-nvr/issues/192)
  (`REQ-ING-002`) and keeps [#184](https://github.com/luizbon/corvette-nvr/issues/184)
  separate. The serve fixture waits for both the expected Eco counter and a
  positive recorder packet count before asserting `online`. Controlled snapshots
  cover decode-first, recorder-first, both prerequisites and missing recorder
  health. No production status publisher or deadline changed. See the PR for
  exact-head gates and merge status.

- [PR #207: Label active objects through the live tracker](https://github.com/luizbon/corvette-nvr/pull/207)
  completes the implementation of [#60](https://github.com/luizbon/corvette-nvr/issues/60)
  (`REQ-TRK-004`) after #159–161 and #205. [Scoped management requests](../crates/corvette-api/src/attributes.rs)
  use a bounded per-generation inbox and the existing ordered writer. [Serve
  fixtures](../bins/corvette-nvr/tests/serve/attributes.rs) check admission, zone
  attribution, duplicate suppression, SQLite and WebSocket agreement. The earlier
  custom-event GOP protection and expiry tests remain in scope. See the PR for
  exact-head gates, merge and `v0.2.0-alpha.20` preview evidence. No automatic
  identity recognition, pilot detection enablement or Frigate replacement.

- [PR #209: Independent record/detect URL alignment](https://github.com/luizbon/corvette-nvr/pull/209)
  references [#191](https://github.com/luizbon/corvette-nvr/issues/191)
  (`REQ-REC-001/002`). Keep shared-source pointer and relative-PTS matching.
  Independent sources use checked absolute microsecond intervals, admission
  generations, stream epochs and exclusive rotation boundaries. Missing or
  overflowing clocks do not match. Stale, cancelled, discontinuous, dropped or
  replacement evidence does not enrich a new recording. See the PR for exact-head CRAP,
  mutation, deduplication, CI and merge status. Field comparison remains open.
- [PR #208: Clean WebP snapshot storage](https://github.com/luizbon/corvette-nvr/pull/208)
  references [#65](https://github.com/luizbon/corvette-nvr/issues/65) (`REQ-REC-004`).
  [Storage tests](../crates/corvette-storage/tests/snapshot.rs) exercise best-frame
  selection, exact lossless pixels, lossy encoding, file isolation and recovery.
  See the PR for exact-head gates, deduplication, [CI](https://github.com/luizbon/corvette-nvr/pull/208/checks)
  and merge status. No standalone release: the library is not wired into `serve`.
  Live capture, retention, indexed metadata and the authorised, bounded JPEG
  renderer remain open. [Alpha.20 field validation](https://github.com/luizbon/corvette-nvr/issues/60#issuecomment-8079363160)
  completed #60 after #207; stable stays on v0.1.4.

- [PR #210: Live clean snapshot capture](https://github.com/luizbon/corvette-nvr/pull/210)
  references [#65](https://github.com/luizbon/corvette-nvr/issues/65) (`REQ-REC-004`)
  after #208. [Serve fixtures](../bins/corvette-nvr/tests/serve/snapshots.rs) check
  one indexed WebP per departed object, opt-out and discard on a privacy hold.
  [Capture tests](../bins/corvette-nvr/src/recording/gallery.rs) cover the shared
  memory budget, admission and shutdown drain; [index tests](../crates/corvette-storage/src/db/snapshots.rs)
  cover expiry, quota and failed publication. The authorised, bounded JPEG
  renderer remains open. See the PR for exact-head gates and merge status.

- [PR #211: Scoped object snapshot renderer](https://github.com/luizbon/corvette-nvr/pull/211)
  completes the implementation of [#65](https://github.com/luizbon/corvette-nvr/issues/65)
  (`REQ-REC-004`) after #208 and #210. [Serve fixtures](../bins/corvette-nvr/tests/serve/snapshots.rs)
  check grants, limits, `X-Frame-Time` and that rendering writes nothing.
  [Pixel tests](../crates/corvette-api/src/render.rs) cover crop, scale, box and
  timestamp. A failed image cleanup no longer fails a recording retry. See the
  PR and issue for exact-head gates and `v0.2.0-alpha.21` evidence.

- [PR #212: Share one compiled detector graph](https://github.com/luizbon/corvette-nvr/pull/212)
  references [#193](https://github.com/luizbon/corvette-nvr/issues/193) (`REQ-FND-001`)
  after #204. The live pool compiles MobileNet once; slots keep separate execution
  state. [`mobilenet-scaling`](../README.md#offline-detector-scaling-193) compares
  shared and independent graphs at fixed worker counts and verifies each result
  against its serial run. Live busy skips, decode drops and recording continuity
  under load remain open. See the PR for measurements, gates and merge status.

- [PR #214: Resume Eco decoding only at a keyframe](https://github.com/luizbon/corvette-nvr/pull/214)
  completes [#36](https://github.com/luizbon/corvette-nvr/issues/36) (`REQ-ING-002`).
  A detection finishing after the motion window no longer restarts decoding on
  inter-frames whose references were skipped. A live-worker regression covers the
  late result, the wait and the track-driven burst. Field qualification stays in #170.

- [PR #221: Reset camera backoff after a healthy run](https://github.com/luizbon/corvette-nvr/pull/221)
  references [#193](https://github.com/luizbon/corvette-nvr/issues/193) (`REQ-FND-001`).
  A run that lasts at least the maximum backoff interval starts the next failure
  sequence at the initial delay. Total restart counting is unchanged. Paused-time
  and boundary tests cover the reset; live continuity evidence remains open.

- [PR #228: Exclude tract's AMX kernels](https://github.com/luizbon/corvette-nvr/pull/228)
  completes [#226](https://github.com/luizbon/corvette-nvr/issues/226) (`REQ-DET-003`).
  They could crash the NVR on Intel hosts with AMX. Released in v0.2.0-alpha.23.

- [PR #229: Record without gaps between sparse keyframes](https://github.com/luizbon/corvette-nvr/pull/229) references
  [#224](https://github.com/luizbon/corvette-nvr/issues/224) (`REQ-REC-001`, `REQ-REC-002`,
  `REQ-REC-008`). At a time, size or sample limit the recorder continues in a
  `cv1c_` file instead of discarding frames until the next keyframe. Playback loads
  from the last keyframe and retention keeps what a kept segment needs. See the PR
  for gates and merge status. It passed on two real
  cameras; #231 backports it to stable. H.265 and Safari checks remain open.

- [PR #230: Retry occupied serve fixture ports](https://github.com/luizbon/corvette-nvr/pull/230) references [#227](https://github.com/luizbon/corvette-nvr/issues/227) (`REQ-SEC-002`, `REQ-STR-005`). Test-only startup retries select a fresh port for the failed HTTPS or restream listener. Readiness requires a trusted TLS handshake or an RTSP reply, with a bounded probe deadline. Regressions cover occupied ports, a one-second slow start and a two-port fixture. Production NVR behavior is unchanged. See the PR for exact-head gates; mutation is N/A.

- Preserve an edited Recordings time while a listing loads. [#218](https://github.com/luizbon/corvette-nvr/issues/218) (`REQ-REC-008`). A delayed response no longer overwrites the field after the user edits it. The delayed-response regression and full browser suite cover the page behavior. See the PR for exact-head gates and merge status.

- [PR #236](https://github.com/luizbon/corvette-nvr/pull/236) skips damaged recording segments at the next keyframe for [#234](https://github.com/luizbon/corvette-nvr/issues/234) (`REQ-REC-008`). It rebuilds the media source after a decode error and reports the continuation only after playback resumes. Browser regressions cover corrupted frame data, invalid NAL lengths, media-element errors, terminal damage and retry. See the PR for exact-head gates and merge status.

- [PR #238](https://github.com/luizbon/corvette-nvr/pull/238) handles unsupported recording codecs for [#237](https://github.com/luizbon/corvette-nvr/issues/237) (`REQ-REC-008`). It checks browser codec support before changing the source buffer, skips unsupported footage, and probes three later keyframe segments. Later supported footage can still play. A supported part between the probed segments can be missed. Unsupported formats stay separate from decode damage. See the PR for exact-head gates.

- [PR #239](https://github.com/luizbon/corvette-nvr/pull/239) derives browser codec strings from `hvcC` for [#218](https://github.com/luizbon/corvette-nvr/issues/218) (`REQ-REC-008`). It replaces the fixed H.265 fallback with the stream's profile, tier, level and constraints. Unit regressions cover AVC and HEVC fields. See the PR for exact-head gates. Real-camera, old-host and Safari playback qualification remains open.

- Stream role in logs for [#240](https://github.com/luizbon/corvette-nvr/issues/240) (`REQ-FND-001`, `REQ-ING-005`): failure and status lines name the stream (`Record`, `Detect` or `Live`), so a camera with separate URLs shows which one dropped. Reconnect behaviour is unchanged. See the PR for exact-head gates and merge status.

- [PR #245](https://github.com/luizbon/corvette-nvr/pull/245) adds an emergency-cleanup warning for [#243](https://github.com/luizbon/corvette-nvr/issues/243) (`REQ-REC-002`). The recording writer reports the number of segments and bytes removed only when emergency cleanup deletes footage. Normal retention expiry stays silent, and deletion and protection behaviour stay unchanged. Missing files are not counted again on retries, suppressed emergency counts accumulate under a monotonic interval, and pending counts flush when the writer drops.
- [PR #246](https://github.com/luizbon/corvette-nvr/pull/246) implements [#242](https://github.com/luizbon/corvette-nvr/issues/242) (`REQ-REC-002`). Emergency cleanup selects the oldest eligible unprotected footage across all cameras. Normal expiry keeps per-camera policies, and protected/event and continued-GOP dependencies remain intact. Active and published-but-unindexed chains are pinned until a successful index commit. Writers and reapers use per-camera locks; the retention lock covers short metadata transactions, not segment I/O. A separate cleanup mutex serializes pressure decisions and refreshes free space after waits. Retention state is cached with generation checks. Each emergency pass examines at most 4096 candidates and deletes at most 128 files. Per-camera cursors wrap when no later eligible rows remain, so unrelated camera updates do not reset progress and newer eligible rows are reconsidered. Oversized chains stay intact; later eligible footage can still be reclaimed. Timer cleanup runs outside the writer mutex. Writer, two-camera, large-index, chain-boundary, active-chain, pending-chain and failed-commit regressions passed. Additional regressions cover generation invalidation, event camera scope, cursor equality and wraparound, chain protection, dependency boundaries, candidate-camera reloads and writer recovery. PR #246 merged as `5b1a6703cc28ec9bc7e6bbc1b7457601a9045e5f`; exact-head and post-merge CI passed. Mutation tested 249 cases, caught 233, found 16 unviable, and had zero survivors and zero timeouts. Issue #242 stays open: stable v0.1.6 still cleans up each camera separately, and no release contains the fix yet. No live footage or configuration was changed.

## Next work

**Roadmap re-evaluation, 2026-12-27.** Adds `REQ-REC-008` (recording playback),
`REQ-ING-007` (camera motion events) and `REQ-DET-007` (detection engine choice),
and moves unscheduled hardware and parity work out of M2–M4. This changes planning
and requirements only, not runtime behaviour. See the [roadmap](roadmap.md) for
the order of work, decisions and evidence.

**Recording playback** ([#218](https://github.com/luizbon/corvette-nvr/issues/218),
`REQ-REC-008`). Adds time-addressed segment listing and download plus the
dashboard's Recordings page. [Server](../bins/corvette-nvr/tests/serve/playback.rs)
and [browser](../web/tests/recordings.spec.ts) tests cover grants, expiry, gaps,
clock restarts and resolution changes. Gate results are in the PR. A field test
on the old host remains open.

For each PR, link the issue and its [acceptance criteria](requirements/README.md), tag tests that actually assert the behaviour, and run focused tests plus `just preflight`. Record reproducible evidence before closing an issue. Keep this plan separate from the machine-parsed requirements and GitHub sync inputs.

## External motion via MQTT (M2)

[Planning PR #244](https://github.com/luizbon/corvette-nvr/pull/244) tracks gate
results and merge status. #216 (REQ-ING-007) uses the [motion contract and
acceptance plan](home-assistant.md#external-motion-m2). Only the sensor mapping
and publisher from #148 (REQ-INT-007) and receiver from #89 (REQ-INT-001) move
forward. Implementation, sensor checks and field validation remain open.

## Remaining HA companion delivery track (M8, P2 — not scheduled)

[Planning PR #150](https://github.com/luizbon/corvette-nvr/pull/150) tracks
checks and merge status for #149. [Native contract and ordered test plan](home-assistant.md)
cover #148 (REQ-INT-007, HA component), #89 (REQ-INT-001, NVR transport) and
#129 (field validation of REQ-INT-006). This adds one requirement after the
baseline snapshot; it does not ship the integration or complete those issues.
