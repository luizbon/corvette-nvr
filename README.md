# Corvette NVR

A high-efficiency, security-first **Network Video Recorder (NVR)** and real-time local AI video analytics platform written in **Rust**, designed to replace [Frigate NVR](https://github.com/blakeblackshear/frigate) on the owner's cameras with one binary. Full Frigate feature parity is not the goal; see the [roadmap](docs/roadmap.md) for what works today and what comes next.

Corvette NVR is engineered to run reliably on **10+ year-old legacy hardware** (pre-AVX2 x86_64, low-RAM SBCs, spinning HDDs) while scaling seamlessly to **modern high-throughput multi-GPU/NPU servers**.

---

## Core Pillars

1. **Elastic Hardware Scaling (Legacy Floor → High-End Ceiling)**
   - **Luma (`Y`-plane) Runtime-SIMD Motion:** Operates directly on decoded `Y`-plane buffers with runtime SIMD dispatch (`SSE2` baseline, `SSE4.2`, `AVX2`, `AVX-512`, `NEON`) — zero mandatory `AVX2`, preventing `SIGILL` on older CPUs.
   - **Adaptive Eco Keyframe Decode:** Idles on keyframe-only (`I`-frame) probing and bursts to `detect_fps` sampling on motion. Live track feedback also requests crops.
   - **Zero-Cost Disabled Subsystems:** Lazy-loaded AI enrichments (Face, LPR, Audio, Whisper, CLIP, GenAI) consume **0 MB RAM** when disabled, targeting a **< 50 MB idle RSS** baseline on core 4-camera deployments.
   - **High-End Acceleration:** Unlocks `NVDEC`, `QSV`, `VAAPI` (including Intel Battlemage), `VideoToolbox`, `TensorRT` CUDA Graphs, `OpenVINO` NPU, `CoreML`/ANE, and `ROCm` on modern hardware.

2. **Zero-Trust Security by Design**
   - `#![deny(unsafe_code)]` across all domain, security, config, tracking, storage, integration, and API crates (FFI strictly isolated to audited codec/inference adapters).
   - Pure-Rust `rustls` TLS 1.3 transport, authenticated-by-default bootstrap, Argon2id hashing, Passkeys/TOTP MFA, and granular per-camera RBAC.
   - **Zero shell execution:** Eliminates external `go2rtc exec` and raw `ffmpeg` CLI flag injection classes of vulnerabilities.
   - Automatic credential zeroisation (`zeroize`) and URL redaction (`RedactedUrl`) across logs, errors, and APIs.

3. **Single-Binary Native Rust Media Engine**
   - Native RTSP/RTP ingestion (`retina`) with zero-copy `Arc<EncodedPacket>` fan-out to pre-capture ring buffers, direct-to-disk fMP4 segments, MSE/WebRTC/RTSP restreaming, and an embedded React/TypeScript PWA (`rust-embed`).
   - Integration-compatible with **Home Assistant** (MQTT contract + REST/WebSocket APIs) and includes a **Frigate `config.yml` importer**.

4. **Requirements-Driven Behavioural Verification**
   - Every feature requirement (`REQ-*`) is source-controlled in [`docs/requirements/`](docs/requirements/README.md) with Given/When/Then acceptance criteria and verified via `@REQ-*` test annotations.

---

## Record an RTSP camera

Save a `config.yml` beside the directory where you want recordings. Replace the
example LAN address and stream path. Supply `CORVETTE_CAMERA_PASSWORD` through
the environment or a file of that name under `/run/secrets`.

Use one UTF-8 YAML document, at most **1 MiB** both before and after secret
expansion. Individual secret files also have a 1 MiB read limit. Validation,
Frigate import, startup and reload share the same parser limits: depth 32,
32,768 nodes, 65,536 events, and at most 256 anchors, 256 aliases and 256
merge keys. The parser also limits the alias-to-anchor ratio. These are
ceilings, not minimum supported sizes. Oversized configurations are rejected,
not truncated. A rejected reload leaves the running configuration intact.

```yaml
storage:
  directory: recordings
  queue_packets: 32
  segment_seconds: 10
cameras:
  driveway:
    record: {enabled: true, continuous_days: 3}
    streams:
      - url: 'rtsp://camera:${CORVETTE_CAMERA_PASSWORD}@192.168.1.20:554/stream1'
        roles: [record]
```

```bash
cargo run --release --bin corvette-nvr -- serve config.yml
```

Use a trusted network: this version records video over plain RTSP/TCP, not
RTSPS. Use H.264 or H.265 without reordered frames. No external media process is
required. Recording needs one distinct `record` URL per enabled camera and
positive continuous retention. Detect-only streams stay idle by default. This example starts
no web listener or analytics.

`storage` is optional; the example shows the defaults. Use a directory beneath
the config directory, 1–128 queued packets per camera and a target of 1–60
seconds per segment. An exclusive writer stores fMP4 files per camera and a
shared `index.sqlite` there. Unprotected footage expires by policy; on Unix,
free space below 256 MiB also triggers emergency cleanup towards 512 MiB free.
Stop with Ctrl-C or SIGTERM on Unix. A timed-out or failed flush exits nonzero.

Segments normally start at a keyframe. If none arrives before twice the target
length, or before 8 MiB, recording continues in a file named `cv1c_…`. That file
cannot be decoded without the ones before it, back to the last `cv1_…` file.
Retention keeps those earlier files for as long as they are needed, up to one
hour back. Older versions do not index or play `cv1c_…` files.

### Activity retention on shared streams

With `decode: true` and `record` and `detect` on the **same URL**, new segments
with motion use at least `motion_days` (default 7). With MobileNet enabled,
nonempty detector results also apply `detections_days` (default 14). Each
segment keeps the longest applicable period, including `continuous_days`.
`object_count` counts boxes, not unique tracks. This does not generate alerts.
Check disk capacity before enabling analysis; emergency cleanup still applies.

Separate detect URLs use checked absolute microsecond intervals derived from
each source's first-frame receive-time origin. These origins are not a
synchronized device clock. Missing, overflowing or ambiguous intervals do not
match. The frame that starts a new segment forms an exclusive boundary, so adjacent segments do
not share one sample. Late results can update the last 128 segments of the
active session only in the same admission and stream generation. Reconnects,
packet discontinuity, privacy changes and replacement sources clear stale
independent evidence. A detect discontinuity also clears valid evidence for
the segment still being recorded.
Skipped, cancelled or dropped analysis and recovery of unindexed files can
leave only continuous coverage. There is no backfill. Set `continuous_days`
for the minimum history you need.

## Optional CPU decoding

Set `decode: true` on an enabled camera and assign `detect` to exactly one
RTSP URL. Prefer a low-resolution, low-FPS substream on small CPUs. Example
using a shared input:

```yaml
cameras:
  driveway:
    decode: true
    eco_keyframe_idle: true
    detect_fps: 5
    motion: {threshold: 25, contour_area: 10, lightning_threshold: 80}
    record: {enabled: true, continuous_days: 3}
    streams:
      - url: 'rtsp://camera:${CORVETTE_CAMERA_PASSWORD}@192.168.1.20:554/stream1'
        roles: [record, detect]
```

For independent connections, move `detect` to a second entry with its own URL.
For decode only, omit recording and use `[detect]`. That role alone grants no
live video. Camera privacy holds stop both inputs. Disabled decoding (also the
Frigate import default) starts no decoder and needs no `detect` input.

The CPU worker reads progressive, non-reordered 8-bit H.264/H.265 pictures
up to 4096×2304 and emits tightly packed visible luma. The example shows the
native motion defaults. `EcoLegacy` forces keyframe-only idle decode; other
tiers honour `eco_keyframe_idle`. A motion box renews five seconds of burst
using media time. After skipping an inter-frame, decoding resumes only at the
next keyframe, even if a detection finishes in between. Burst or non-Eco mode
decodes all reference pictures and
samples at most once per `detect_fps` time slot. A change between keyframes
can be missed in idle mode. The host profile limits concurrent CPU work to
one decode on EcoLegacy, two on Balanced and 2–16 on HighThroughput.

The first sample is a reference. Subsequent samples count pixels whose
absolute Y difference exceeds `threshold` (0–255). Suppress a frame if at
least `lightning_threshold` percent (1–100) changed. Keep up to 256 boxes
from four-connected groups with at least `contour_area` pixels (positive).
These are motion measurements, not objects, alerts or triggers for recording.
Track feedback is available when MobileNet is enabled.

**Optional VA-API hardware decode (Linux).** Set `hwaccel: vaapi` alongside
`decode: true` on an enabled camera (default `cpu`). At runtime on Linux, the
decoder loads `libva-drm.so.2` via `dlopen` (requiring `libva2`, `libva-drm2`,
and the host driver such as `i965-va-driver` or `intel-media-va-driver` plus
access to `/dev/dri/renderD*`). If the driver or hardware entrypoint is
unavailable, Corvette logs a structured warning and falls back to software CPU
decode automatically without dropping the initial keyframe. On drivers that
support DRM PRIME export, burst decoding keeps reference frames on the GPU
and downloads pixels only for motion samples. A driver that refuses export
uses eager VA-API readback for that session. Both modes count all decoded
frames, not only motion samples. Check `decode_dropped` under sustained load;
hardware decode alone does not establish that a camera is sustainable.

On analysis queue loss, Corvette starts a fresh motion and scheduling session.
Only a keyframe from the same stream can reuse a VA-API worker. The worker
flushes its reference pictures and discards all delayed output before reuse;
failed resets force a fresh open. Stream changes and holds do not reuse it.
Authenticated stats for the last successful keyframe submission include
`va_open_us` (device/worker setup), `va_reset_us` (flush), `va_submit_us`
(submission, driver processing and any eager readback) and `va_output_us`
(output validation, sampling, deferred download and plane conversion).
Zero means that phase did not run. A nonzero output time alone does not
prove a download. These wall times exclude motion and are not additive GPU
counters. Both reset and open can be nonzero after a failed reset.

**Optional live MobileNet (Unix, CPU).** Place the reviewed
[`mobilenet.tflite`](crates/corvette-inference/fixtures/coral/README.md)
as a regular file beside the YAML, not a symlink. Set both `decode: true`
and `mobilenet: true` on an enabled camera with a `detect` stream. Restart
`serve`. A missing or substituted model prevents startup. The flag defaults
to false, including on Frigate import; no camera downloads a model.

Start with one low-resolution 8-bit 4:2:0 input and `detect_fps: 1` on
older machines. The first sample establishes a reference. On motion, one
letterboxed crop covers the union of the planned regions, so small objects
can lose detail. Motion and track requests both drive crops. Cameras share
a bounded pool of detectors on one compiled model. Each has its own inputs,
scratch buffers and execution state. EcoLegacy uses one, Balanced
uses one to four, and HighThroughput uses two to sixteen, based on host cores.
A sample uses a free slot and skips when its session already has an inference
or every slot is busy; pictures do not queue. The pool is capped at the number
of enabled MobileNet cameras. Decode continues during inference. An already running CPU call can finish
after a hold, reconnect or gap, but its result does not transfer to the new
session. Recording uses its own subscription to the original encoded video.
CPU contention and slow software decode can still overflow the four-packet
analysis queue. Lowering `detect_fps` limits
sampling, not the cost of decoding reference pictures in a burst. Check
`decode_dropped` under motion before relying on analysis; prefer a smaller
existing detect stream if the host cannot keep up.

Authenticated `/api/stats` camera entries include `inference_runs`,
`inference_busy` (skipped samples), `inference_errors` (including missing
color), `inference_us` (last successful duration in microseconds) and
`detections` (cumulative boxes after label masks, not distinct objects).
`model_load_us` measures shared detector-pool startup. `decode_wait_us` measures
admission and blocking-thread dispatch after dequeue; `decode_us` measures
the last submission that emitted a picture, excluding motion. `inter_decode_us`
measures the last such inter-frame submission. `keyframe_frames` and `inter_frames`
count pictures by original type. `motion_us` measures luma differencing and
region planning.

- `decode_requested` is the configured backend. `decode_pending` means the
  current worker still needs a successful keyframe submission.
- `decode_backend` (`none` until success, then `cpu` or `vaapi`), `decode_fallback`,
  `keyframe_decode_us` and the VA phases describe **one** successful keyframe
  submission, even if output was deferred. A gap preserves that snapshot while
  the next worker is pending. A requested backend is not proof of hardware use.
- `decode_fallbacks` counts failed hardware opens that switched to CPU, not CPU
  frames. `va_reuses` counts successful reference flushes. `decode_last_failure`
  reports the last worker setup failure (`none`, `vaapi_open` or `vaapi_reset`),
  not a driver diagnosis. These survive queue loss and reset on a new admission.
- `decode_codec` is the input codec of the last successful keyframe submission
  (`h264`, `h265` or `null` before success). `va_last_open_failure` is independent:
  `null` until a failed open, then `{ "codec": "h265", "stage": "no_decode_entrypoint" }`
  for example, even if software also fails. A later success does not erase it.
  `no_decode_entrypoint` means the driver probe found no usable decode entrypoint
  for that codec, **not** proof of unsupported silicon or a bad frame. Other stages:
  `platform`, `no_render_node`, `device_access`, `library`, `display`, `profile_query`
  and `unknown` (including ambiguous or unrecognised errors). These diagnostic
  labels never select a backend. Both fields clear with the admission.

All timings are wall-clock microseconds, not CPU time. Compare the first
and subsequent `inference_us` readings on an isolated input to distinguish cold
and warm inference.
A privacy hold clears these readings. With recording enabled, confirmed objects
are written to the [object timeline](#optional-cpu-decoding). Nothing generates alerts yet.

Optional native camera `masks` (at the same level as `motion`):

```yaml
masks:
  tree:
    enabled: true
    friendly_name: Swaying pine
    points: [[0, 0], [0.25, 0], [0.18, 0.6], [0, 0.6]]
  bay:
    object_label: car
    points: [[0.6, 0.7], [1, 0.7], [1, 1], [0.6, 1]]
```

Use up to 32 camera-ID-safe names per camera and 3–64 normalised `[x,y]`
vertices each, clockwise or anticlockwise, starting from the image's top-left
coordinate system. Masks default to enabled. Without `object_label`, the
polygon excludes pixel centres **before** illumination and contour checks.
Enabled motion polygons share one cached byte per visible pixel. They never
redact images or affect recording. `object_label` instead selects an exact
label and the box's bottom-centre anchor; it does not affect motion. The live
MobileNet path applies these label masks after projection. Native
YAML only: no Frigate mask import or HA dependency. See [isolated mask controls](#isolated-mask-controls) for optional runtime overrides.

The tracker accepts optional native camera `zones` and `stationary` settings.
They do not enable a detector, alerts or recording by themselves.

```yaml
zones:
  front_walkway:
    points: [[0.25, 0], [0.75, 0], [1, 1], [0, 1]]
    objects: [person]
    inertia: 3
    metres: [3, 12]
stationary: {threshold: 50, interval: 25, max_frames: 100}
```

Use up to 32 named simple polygons with the same coordinate and naming
rules as masks. Omit redundant straight-line corners. `objects` selects up
to 64 exact labels (empty or omitted means all). The measured bottom centre
must remain inside for `inertia` consecutive confirmed observations (default
1). The left and upper scanline edges count; the opposite edges do not,
except the image floor. Exit or a missed check resets admission. For speed,
mark the four corners of a rectangular ground patch **in perimeter order**.
`metres` gives the physical lengths of the first two edges (0.001–10000 m).
A perspective transform maps successive in-zone anchors to that plane;
`tick_at` uses increasing media timestamps in microseconds to estimate km/h.
No assumed FPS, camera calibration or speed estimate across gaps.

`stationary` is opt-in. All frame counts are 1–65535 detection samples.
After `threshold` confirmed boxes with at least 80% overlap (IoU) with the
first, request a crop every `interval` samples or immediately on overlapping
motion. Pending zone admission continues sampling. Tick even empty plans;
quiet skips preserve state without repeated entry events. A negative check
retries under the track's disappearance grace, but `max_frames` bounds time
since last verification and forces a check if shorter than `interval`.

Motion boxes are clipped and padded to square preview regions. Overlapping
regions merge. The crop library also accepts active track boxes and non-square
model sizes, with letterboxing during [INT8 preprocessing](#int8-color-crops).
The detector queue library uses bounded, nonblocking per-camera inputs. Only
HighThroughput can group jobs (1–64 crops, 0–1000 ms from first submission);
other tiers dispatch one immediately. Live MobileNet does not use this batching queue.

`corvette-nvr motion-check` prints scalar and runtime-selected results on a
synthetic 640×360 pair without reading a config, opening a camera or starting
the server. Expect one box from (12,8) to (19,15) inclusive on both paths and
`inter_decode=false/true/false` for idle, burst and cooldown. `lanes` counts
bytes per processing step, not CPU cores. This is a functional check rather
than a performance measurement. CI runs the separate Criterion benchmark.

**Tracking library.** Use one `corvette_tracking::Tracker` per camera and
stream generation, with a fixed class table. Pass up to 256 ranked, masked
full-frame detections to `tick` per detector sample, including empty results.
The decoder confidence floor should be lower than the promotion threshold
so tentative detections reach the tracker. Geometry bounds are inclusive.
Per-label `objects.filters` select geometry bounds and promotion floors.
Unconfigured labels use the default bounds. The importer maps Frigate
`threshold` to the promotion floor and reports an unrepresented `min_score`
gate. Confirmation requires both the current score and the median of up to five
observations to reach the floor; it lasts until expiry. Ignore tentative
tracks for alerts, including those returned by `tick` on disappearance.
IDs are local to the tracker, not persistent event IDs.

A steady-state Kalman filter predicts each bottom centre. One-to-one greedy
matching uses class, distance and box overlap; the last 32 smoothed observations
are available through `path`. `corvette_inference::Feedback` keeps Eco awake
and includes the last measured boxes in crop planning through short gaps.
[Fixture test](crates/corvette-inference/tests/legacy.rs) and
[live completion tests](bins/corvette-nvr/src/analysis.rs): `serve` creates a
fresh tracker for each camera and stream generation when MobileNet is enabled.
Motion-only sessions have no tracker.

**Object timeline.** Pair one `Lifecycle` with one tracker
per camera and stream generation. `tick` consumes resolved detections (including
empty samples). Confirmed objects emit `visible`, `entered_zone`, `stationary`,
`attribute` on a changed sub-label, and `gone` on expiry or `finish`. Use the
opaque object ID for enrichment, not the local track number. Entries carry
Unix microseconds and the rolling score. `StorageDb::append_timeline` commits
a batch atomically. `timeline(camera, id)` reads in commit order, even for
identical timestamps. The journal retains the last 16,384 entries per camera
(maximum 2 KiB JSON each), so older history can be partial. It does not pin
recordings. `Lease::commit_objects` is the single-writer entry point for
persistence and optional [WebSocket](#websocket-subscriptions) and
[isolated MQTT](#isolated-mask-controls) delivery. Run it in sample order
on a blocking analysis worker, never on the ingest pump. The live session starts
and finishes a lifecycle with its stream generation. A blocking commit retains
session ownership, so a cancelled waiter cannot publish `gone` before `visible`.
Teardown finalizes active objects once on decoder workers and async teardown.
Commits require an admitted camera and an attached recording index. SQLite
commits run through the session's original `ObjectWriter` and admitted lease.
Persistence does not depend on HTTPS or the catalog allowlist. There is no HTTP
timeline route. An administrator can [label an active object](#live-object-sub-labels).
Automatic enrichment and sustained field qualification are separate.

#### Clean snapshots

With MobileNet enabled on a camera that records continuously, `serve` keeps the
clearest frame of each confirmed object and stores it when the object leaves or
the stream ends. This is on by default for those cameras; set
`snapshots: {enabled: false}` globally under `defaults` or per camera to opt out.
`quality` 1–99 uses lossy WebP (default 60) and 100 is lossless.

- One unannotated `<camera>/<camera>-<id>-clean.webp` per object is written under
  the recording root and never overwritten. Its time, score and box are in the
  `object_snapshots` table of `index.sqlite`. There is no JPEG or sidecar.
- A frame replaces the retained one only if the detector's confidence in that
  sample is higher. The picture is the exact one the detector saw.
- Unpublished frames share one memory budget across cameras: 24 MiB on EcoLegacy,
  72 MiB on Balanced and 192 MiB on HighThroughput. One image is encoded at a
  time, off the analysis and recording paths. Frames over budget or above
  2,073,600 pixels are skipped and counted in `snapshots_skipped` in `/api/stats`.
- A privacy hold discards frames not yet published, including after a resume.
  An image already being written may finish, as with object events.
- Images expire after the longer of `detections_days` and `continuous_days`, with
  at most 2,048 per camera. Recordings take priority: no new image is stored when
  free space is below 256 MiB. Emergency cleanup does not delete images early.
- A crash loses unpublished frames and can leave an index row without a file.

`GET /api/events/<id>/snapshot.jpg` renders a stored image as JPEG, using the
object ID from the `events` subscription. It needs a session with a grant for
that camera. Unknown, expired and ungranted IDs all return 404.

| Query | Effect |
| --- | --- |
| `bounding_box=1` (or `bbox`) | Draw the stored object box |
| `timestamp=1` | Draw the frame time in UTC at the bottom left |
| `crop=1` | Crop to the object plus a tenth of its size on each side |
| `height` (or `h`) | Scale to this height, capped at 1080 and at 1,920 pixels wide |
| `quality` | JPEG quality, default 70, capped at 95 |

Flags accept `0` or `1`. Zero, malformed, repeated or unknown parameters return
400. `X-Frame-Time` is the frame's Unix time in seconds, from the stream's
receive-time clock. Nothing rendered is stored. One image renders at a time
across all accounts; a request returns 503 after waiting five seconds. Images
appear only once an object has left. Like existing recordings, they stay
available to granted accounts during a privacy hold.

#### INT8 color crops

On Unix, `CpuDecoder::push_picture` returns the same visible luma and, for
8-bit 4:2:0, the decoder's U and V planes. The ordinary `push` path keeps
only luma. `I420::from_planes` borrows tightly packed visible planes and
checks their sizes before sampling. `Legacy::detect` takes an inclusive
camera rectangle, samples at pixel centres and letterboxes with black.
It uses **limited-range BT.601** and a model expecting RGB in `[0,1]`,
quantized with its signed input scale and zero point. Do not assume color
metadata detection, full-range support or BT.709 conversion. No full-frame
RGB copy is needed. Padding-only detections are discarded; other boxes
are clipped and mapped back to camera coordinates before label masks.

The [RTSP test](crates/corvette-storage/tests/rtsp_recording.rs) exercises
a synthetic red square through decoding, INT8 inference and tracking. This
is a library path; `serve` does not use the synthetic marker.

#### Raw SSD outputs

`Output::SsdAnchors` takes dequantized offsets `[N,4]` and normalized anchors
`[N,4]` in center Y, X, height, width order. It assumes TFLite box scales
`10,10,5,5` and `[N,1+C]` **probabilities**, not logits. Column zero is
background; the remaining columns map to zero-based labels. Corvette clips
boxes and applies its own bounded, class-aware NMS. Use `SsdMobileDet`
instead for already postprocessed boxes, classes, scores and count.
Live MobileNet uses `SsdAnchors` with the pinned Coral export.

The [reference test](crates/corvette-inference/tests/outputs.rs) stores only
numeric samples. To reproduce them offline with `ai-edge-litert` 2.5.0:

1. Use Coral's [SSD MobileNet v1 COCO no-NMS model](https://github.com/google-coral/test_data/blob/104342d2d3480b3e66203073dac24f4e2dbb4c41/ssd_mobilenet_v1_coco_quant_no_nms.tflite)
   (SHA-256 `ecf5d24c37e9605bfa812667aea9d7a6c5811c675c9aa80a1c6f15b7b91c64ed`)
   and TensorFlow's [Grace Hopper photo](https://github.com/tensorflow/tensorflow/blob/v2.19.0/tensorflow/examples/label_image/data/grace_hopper.jpg)
   (`a8ca6d734765703b09728ab47fe59f473d93ae3967fc24c7c0288c3c7adb7130`).
2. Convert to RGB with Pillow 13.0.0, resize directly to 300×300 (bicubic),
   and invoke the interpreter with a batch of one uint8 image, `BUILTIN_REF`
   and `experimental_preserve_all_tensors=True`.
3. Dequantize tensors 165 (offsets), 171 (anchors) and 174 (scores) as
   `(float32(value) - zero_point) * scale`. Keep rows 1862, 1912 and 884,
   score columns 0, 1 and 32 (background, person, tie). Compare to final
   detections 0, 1 and 4 after clipping and swapping YXYX to XYXY. Test
   duplicate suppression separately; the reference uses IoU 1.0.

#### Trained MobileNet check (Unix)

`cargo test --locked -p corvette-inference --test mobilenet` runs a
[public image and pinned Coral export](crates/corvette-inference/fixtures/coral/README.md)
offline through `legacy::MobileNet`. Pass exactly one 300×300 RGB image as
interleaved `u8` samples, not the signed marker input. Tract runs the learned
layers. Corvette dequantizes each predictor separately and applies sigmoid
before passing all 1,917 rows to `SsdAnchors`. This skips the original
concatenation requantization and custom postprocessing. At score and IoU
thresholds of 0.5, the test requires the same person and tie as LiteRT after
suppression, with absolute differences below 0.02 in confidence and 0.015
per normalized edge. This is a single-image regression, not a camera accuracy
or performance benchmark. Only opted-in cameras select this model in `serve`.

`cargo test --locked -p corvette-storage --test rtsp_recording rtsp_mobilenet`
sends the same public portrait over loopback RTSP. `MobileNet::detect` takes
an inclusive region of a limited-range BT.601 I420 frame, samples unsigned RGB,
then projects boxes into full-frame coordinates before applying label masks.
The test checks that the renamed tie is masked and the person reaches tracking
as `visitor`. It does not connect to a real camera.

#### Offline MobileNet profile (Unix)

```sh
cargo run --locked --release -p corvette-nvr -- mobilenet-profile crates/corvette-inference/fixtures/coral
```

Use `/usr/share/corvette-nvr` as the model directory in the release image.
The command loads the digest-pinned graph once, then runs the live detector
synchronously on the entire embedded [public I420 portrait](crates/corvette-inference/fixtures/coral/README.md#offline-phase-benchmark)
with empty masks. It opens no cameras, sockets or config. One JSON report
contains `model_load_ns`, `first` and five `warm` calls. Each call counts
`detections` after filtering and partitions monotonic `wall_ns` into:

- `crop_ns`: validate planes, crop/resize and convert to RGB;
- `tensor_ns`: check length, allocate and copy the model input;
- `graph_ns`: execute the `tract` plan;
- `output_ns`: extract heads, decode, suppress overlaps, project and count.

Compare warm medians on the same host and quota, not debug or CI timings.
Wall time includes preemption and throttling, not worker admission or RTSP.
There are no skipped calls. For #181 run an isolated, network-disabled preview
at 0.5 CPU and 192 MiB with swap disabled; record the cgroup's `cpu.max`,
`cpu.stat` deltas (usage, throttle periods and time), `memory.peak` and OOM
events separately before removing the container. This is not live throughput.

To attribute graph time without instrumenting the live worker, run the same
six calls with operator timing enabled:

```sh
cargo run --locked --release -p corvette-nvr -- mobilenet-operators crates/corvette-inference/fixtures/coral
```

Each call adds `operators` keyed by optimized operator name. `calls` counts
actual evaluations, not model nodes or inner kernel invocations. `ns` measures
`tract` evaluation only. Add these totals **once** to `unaccounted_ns` to get
`graph_ns`. The remainder includes plan setup, scheduling, clocks and aggregation.
`OptMatMul.dispatch` subdivides its total by effective output `m`, `n`, selected
`mode` and `kernel`. The profiler applies tract-core 0.23.11's mode picker to
the executed output shape, not CPU flags. Missing selection data gives an
`unknown` kernel. This identifies the selected implementation, not instruction
counts or cycles spent inside a microkernel.

Use `mobilenet-profile` as the uninstrumented control. Report the signed
change in warm median `graph_ns` (instrumented / control − 1) alongside
first calls and cgroup data under the [same controls](docs/delivery.md#offline-diagnostic-continuity).
That difference includes host variation; it is not `unaccounted_ns` or a
performance threshold for shared CI.

#### Offline detector scaling (#193)

```sh
cargo run --locked --release -p corvette-nvr -- mobilenet-scaling crates/corvette-inference/fixtures/coral 4
```

Runs 1–16 detectors at once on the public portrait, as the live pool would if
every slot were busy. Append `--independent` to compile a separate graph per
worker for comparison; the live pool always shares one. Each worker uses a
different crop, completes one untimed call, then five timed calls. Every result
must equal the same crop run serially, or the command fails without a report.

The JSON report has `calls_per_second` over the timed `wall_ns`, `model_load_ns`
and `detections` per worker. Measure peak memory outside the process, for
example with `/usr/bin/time`. Alternate modes and repeat on an otherwise idle
host. This excludes decoding, recording, scheduling and busy skips, so it is an
upper bound, not live throughput.

#### Offline spatial layout experiment (#189)

Append `--coalesce` **after** the model directory on either command above.
Only the candidate report adds `"layout":"coalesced"`. Omit the flag for the
original graph. There is no live switch. Keep the public portrait, digest,
quota and host fixed. Alternate at least three matched `mobilenet-profile`
pairs; separately compare `mobilenet-operators` subtotals. Compare warm wall
times against run-to-run spread, not just the selected operator times.

The pinned `Conv2d_6` through `Conv2d_11` pointwise layers are NHWC
`[1,19,19,K]`, with K=256 then 512. Each uses 512 OHWI kernels, 1×1, group
one, unit stride/dilation and `SameUpper` (zero actual padding). The direct
optimized matrix has 19 outer rows and n=19. The experiment flattens H,W to
1×361, leaving channels contiguous, then restores both axes before any
spatial consumer. It reuses the quantized operations, bias and scale inputs;
Tract can fuse zero-point correction, rescaling and ReLU6 differently.
Check for **six** m=512, n=361 evaluations instead of n=19 in every traced
call. Microkernel speed cannot be inferred from that subtotal alone.

#### Offline INT8 check (Unix)

`corvette-nvr model-check <directory>` opens only
`marker.tflite` with its compiled SHA-256. From the workspace root:

```sh
cargo run --locked -p corvette-nvr -- model-check crates/corvette-inference/fixtures
```

The Linux archive includes the model alongside the binary; pass `.` there.
In the preview Docker image pass `/usr/share/corvette-nvr`. Expect one
`marker` at `[0.125, 0.5, 0.375, 0.75]`, confidence 1 and `blank=0`.
No config, network, cameras or downloads. `serve` does not use this marker.

[Fixture source](crates/corvette-inference/fixtures/marker.py) (repository MIT
license) builds a spatial-moment convolution, not a trained person detector.
Run it only to regenerate the fixture with the listed Python versions. LiteRT
reference kernels on a black 8×8 RGB frame with a single 2×2 red patch
(signed red = 64) at (1,4), (6,0) or (0,6) give pixel `cx,cy,w,h,score`
`[2,5,2,2,1]`, `[7,1,2,2,1]` or `[1,7,2,2,1]` respectively. All are exactly
representable at the 1/16 output scale; tests require exact agreement.

`corvette_inference::legacy` accepts **reviewed, digest-pinned graphs only**,
not arbitrary uploads. Keep the trusted digest separate from the model file.
The Unix loader requires a regular file directly under the model directory
(≤16 MiB), one signed quantized NHWC input `[1,H,W,3]` (each axis ≤1024),
and one signed quantized `[1,4+C,N]` head or single `[1,1,1,4+C]` row.
Supply quantized RGB samples in model order. The CPU plan uses `tract-tflite`;
no external inference service or C++ runtime is required. Loading a model turns
off tract's Intel AMX kernels, which can crash the process
([#226](https://github.com/luizbon/corvette-nvr/issues/226)), and replaces any
`TRACT_CPU_ISA` setting. This is not a sandbox:
review intermediate tensor sizes and operators before approving a new digest.

**Optional ONNX CPU backend (Unix library only).** Enable the `onnx` feature
of `corvette-inference` and set `ORT_DYLIB_PATH` to an absolute path to a
trusted ONNX Runtime 1.31 CPU library before starting the process. Never
source this setting from the model directory. Initialization (including a
failure) is cached for the process lifetime. The default binary and legacy
CPU backend do not load or require this library.

`onnx::Onnx::load` applies the same file and digest policy to self-contained
graphs. Supply one static FP32 NCHW `[1,3,H,W]` RGB image (1–1024 per axis)
to `DetectorBackend::infer`; the single FP32 output must be `[1,4+C,N]`
with 1–32768 rows. `last_latency` measures the native run, excluding NMS.
This build registers CPU only. Other provider requests log a warning and
fail unless the caller explicitly allows CPU fallback. No accelerator or
live camera integration is implied. The [ONNX fixture generator](crates/corvette-inference/fixtures/export_onnx.py)
exports the same marker with red = 1 and checks exact ONNX reference outputs.

Recording always uses compressed packets. A four-packet decode queue evicts the
oldest on overload. Loss, a format change or a decode error resets references;
output waits for the next keyframe. With HTTPS, `/api/stats` reports per-camera
`decoded_frames`, `decode_dropped` (queue evictions), `decode_errors`,
`eco_skipped` (intentional skips), `motion_samples` (including the reference),
`motion_frames` (samples with at least one accepted contour) and
`detection_regions` (merged crop count, not frames) for
the latest decode session. A private camera reports zeroes. These counters are
not object detection results or a health check of a separate recording source.

For offline tests on Unix, `corvette_storage::replay::Replay::open` takes a
trusted recordings root and one relative native `camera/cv1_….mp4` name. It
opens a bounded regular file without following symlinks, checks the native
one-fragment layout and advances by recorded media timestamps on each
`next_frame()` call. It has no production sinks, network endpoint or UI.

`rust_h264` 0.6.1 and `rust_h265` 0.4.1 (both MIT OR Apache-2.0) compile into
the binary. Neither requires an external player, driver or AVX2 build flag.
AVC has runtime SIMD dispatch; HEVC uses portable Rust. This is source-level
compatibility, not a performance result on a legacy x86 host. Retain license
notices in distributions and review any applicable codec patent obligations
separately from software licensing.

## Optional loopback HTTPS

To enable the transport, add this top-level section to `config.yml`:

```yaml
https:
  port: 8971
  certificate: tls/chain.pem
  private_key: tls/key.pem
```

`serve` binds **127.0.0.1 only**, with TLS 1.3 or 1.2 and no plaintext port.
Protected requests without a valid session return **401**. Only the sign-in shell,
its named assets, the boolean `/session` check and login are public. This listener does
not encrypt the separate RTSP camera connection.

Use regular files smaller than 1 MiB each beneath the configuration directory.
Supply the PEM chain leaf first and the matching unencrypted PEM key. Restrict
key and directory permissions to the NVR operator. `validate-config` checks the
schema; `serve` checks the files and fails startup on an invalid identity or a
port conflict. Clients must trust the issuing CA and verify the hostname.

For renewal, stage complete files and rename them into place. The NVR checks the
certificate chain every 500 ms, reading the key only when the chain changes.
A missing, unreadable or mismatched replacement leaves the previous identity
active and is retried. New connections use the replacement once loaded;
established connections and recording sessions continue. Restart to change the
port or file paths.

## Local administrator setup

Configure loopback HTTPS above. As the NVR service account, initialize the one
`admin` account **before starting `serve`** (or restart after setup). Use a
separate, operator-controlled directory per installation. All configurations in
the same directory share the same administrator and viewer verifier files. There is no default password
and no network setup endpoint.

```bash
# Example with a hidden prompt; the password is not an argument or shell literal.
python3 -c 'import getpass; print(getpass.getpass("New admin password: "))' | corvette-nvr init-admin config.yml
corvette-nvr serve config.yml
```

`init-admin` requires an existing config file and reads a single UTF-8 line
(15–256 characters, no controls) from non-terminal stdin. It never replaces
an existing verifier. Protect `admin.phc` like the TLS key. Only a salted
Argon2id verifier is persisted (Unix mode 0600). Setup on EcoLegacy uses 19 MiB,
two passes; other tiers use 32 MiB, three passes. Verification uses the stored
profile. With HTTPS enabled, a malformed or symlinked file prevents startup;
a missing file keeps access locked.

| Request | Result |
| --- | --- |
| `POST /api/login` | Send JSON with `user` (admin or configured viewer name) and `password` over verified HTTPS. Success: 204 with a Secure, HttpOnly, SameSite=Strict `__Host-corvette` cookie. |
| `GET /api/profile` | Send the session cookie to get the current username and role. Missing, expired or revoked session: 401. |
| `POST /api/logout` | With the cookie, revokes that session and clears the cookie (204). |

Sessions expire after one hour, on restart or when evicted (16 most recent across all users).
Only one password check runs at once. A busy verifier or the fifth failed
login returns **429** with `Retry-After` and emits a `login_throttled` warning
on the `audit` tracing target. Delay doubles from one to 64 seconds. Limits
are in memory per socket IP and configured account, reset on successful
login for that IP/account, after 15 minutes of inactivity or on restart.
Forwarded identity and IP headers are ignored. MFA and trusted proxy login
are not implemented.

## Read-only viewers

Initialize the administrator first. For each viewer, create a separate local
verifier using a new password, following the same password and file rules:

```bash
python3 -c 'import getpass; print(getpass.getpass("Viewer password: "))' | corvette-nvr init-viewer config.yml guest
```

The command creates `viewer-guest.phc` without overwriting it. Names must be
1–64 lowercase ASCII letters, digits, `_` or `-`, starting with a letter or
digit. `admin` is reserved. Put **only camera IDs**, not passwords, under
`https.viewers` in the existing HTTPS block. For example:

```yaml
https:
  port: 8971
  certificate: tls/chain.pem
  private_key: tls/key.pem
  viewers:
    guest: [driveway]
```

Restart `serve` to apply account or grant changes. This invalidates all old
sessions and sockets. Both the named verifier and the YAML entry are required;
a missing administrator locks all accounts. With an administrator present,
a missing or invalid configured viewer file prevents startup. To revoke a
viewer, remove the YAML entry and restart; securely retire the verifier before
reusing that name. `guest: []` permits login but no camera access.

Viewers can read the filtered configuration, stats, events and recording
metadata, fetch object snapshots, watch permitted live video, manage their own favorites, subscribe
to authorized topics and log out. They cannot change
settings, delete recordings or start Media Sync. Unclassified routes, including
as-yet unimplemented stream and export downloads, are denied to
viewers (403). This does not create those media or administrative services.

## Embedded live dashboard

With loopback HTTPS and an administrator configured, open the listener root
(e.g. `https://localhost:8971/` with a matching, trusted certificate). Sign in
as admin or a provisioned viewer. Use your browser’s Install option to launch
Corvette NVR as a standalone PWA. It needs a connection to `serve`; no separate
web server, CDN, Node process or plaintext listener is used. The mobile layout
does not expose the loopback listener to other devices.

- **All cameras** shows enabled cameras in your granted set. Use the star to
  add or remove **Favorites**. `GET /api/favorites` returns your IDs. `POST`
  accepts `{"username":"guest","cameras":["driveway"]}` only for the signed-in
  user and authorized IDs. The group is shared across that account's sessions
  **in memory** until `serve` restarts. No password, camera list or video is
  written to web storage or the service worker cache.
- **Privacy changes** remove held cameras from both groups and exit their
  focus without forgetting favorites. Clearing the last hold restores an
  eligible camera in sorted order without stealing focus. A visible dashboard
  checks `GET /api/live-view` one second after each reply (three-second timeout).
  Hidden, disconnected or unverified views stop playback until refreshed.
  An ordinary camera outage does not remove its tile. Server-side media
  revocation is immediate and does not depend on dashboard polling. This uses
  Corvette holds, not the physical camera switch (Home Assistant: #117).
- Select a tile to focus it; use **Back to grid** or Escape to return. The
  focused tile keeps its connection and permits audio when present. Other
  streams close. The grid opens at most four tiles, two on narrow screens or
  one when data saving or at most two logical processors are reported.
- Playback uses MSE or browser-native HLS. Codec support depends on your
  device; prefer H.264 for broad compatibility. Use a lower-bitrate `live`
  input for limited devices. The dashboard does not transcode, automatically
  change source resolution, or implement WebRTC or MJPEG.

Rust builds embed `web/public` directly. To change the UI, use Node 24+ and
run `cd web`, `npm ci --ignore-scripts`, `npm run build`, then `npm run check`.
Commit the rebuilt gzip bundles with the source. To run the Playwright gate,
install Chrome, run `cargo test --locked --release -p corvette-nvr --test serve --no-run`
then `npm test` in `web/`. The fixture needs a non-loopback local interface,
uses temporary certificates and exercises the release binary, not a dev server.

## Watching recordings

Open **Recordings** in the dashboard, then pick a camera and a time. **Latest**
opens the newest footage. The bar covers one hour: solid where footage exists,
hatched where it does not. Drag it to seek. Playback skips gaps and says so.

Recordings are sent as stored, without decoding or transcoding, so the browser
must support the camera's codec. They have no audio. The newest segment appears
once it is complete; choose **Latest** again to load it. A connection lasts at
most 30 seconds, so a link too slow to fetch one segment in that time cannot
play it. A privacy hold stops new recording but does not hide stored footage.

## Authenticated REST and WebSockets

Use the login cookie above on the same HTTPS listener. Optionally add
`allowed_cameras: [driveway]` inside `https` to limit what the local admin can
see. Omit the key for all configured cameras or use `[]` for none. Unknown IDs
and `null` are rejected. Restart to change access. This limits API visibility,
not recording. Viewers can never exceed this limit.

| GET request | Response over HTTP/2 or HTTP/1.1 |
| --- | --- |
| `/api/version` | Corvette package version as a JSON string, or plain text with `Accept: text/plain`. |
| `/api/config` | Public camera settings only; no source URLs, credential fields or file paths. |
| `/api/stats` | Service uptime and per-camera watchdog status, counters and quality. `camera_fps` averages frame intervals using stream timestamps since connection; idle, stalled and disconnected cameras report zero. |
| `/api/events?cameras=driveway&limit=10` | Custom events, newest first. Optional `cameras` (alias `camera`) takes `all` or comma-separated visible IDs; `limit` is 1–65535 (default 100). |
| `/api/{camera}/recordings` | Up to 100 indexed segments, newest first, with `camera`, `start_time` and `end_time` in Unix seconds. No file paths or media bytes. |
| `/api/{camera}/recordings?start=S&end=E` | Segments overlapping that range, oldest first. Both bounds are Unix seconds, at most one hour apart. `continues` is true for a segment without a keyframe at its start; the segments it needs are listed before it, even if they start before the range. |
| `/api/{camera}/recordings/{start}-{end}.mp4` | One segment as fMP4, addressed by its listed bounds. 404 when it has expired; 503 when four downloads are already running. |

Unknown query parameters return 400. An inaccessible or unknown camera in the
events filter returns 403. These endpoints implement the M1 subset, not all
Frigate filters or analytics fields.

#### Custom recording events

An administrator can mark footage on an enabled, continuously recording
camera in their grants. Send `POST /api/events/driveway/delivery/create`
with `Content-Type: application/json` and `{"duration":null,"pre_capture":5}`.
Use a URL-encoded label (1–128 UTF-8 bytes, no control characters). The
response contains `event_id`; use `PUT /api/events/{id}/end` to close it
(204; unknown, inaccessible or already closed IDs return 404). Browser
origins must match the HTTPS host and port. Viewers can only list events
on their own cameras.

Both fields are optional integer seconds: `pre_capture` defaults to 0
(maximum 60); `duration` is 1–86400. A null or omitted duration means
open until manually ended, with a 24-hour safety deadline. `GET /api/events`
returns `id`, `camera`, `label`, `pre_capture`, `start_time` and `end_time`
in Unix seconds (`end_time` is null while open). Restart does not reset timers.

The index protects whole segments overlapping `[start_time - pre_capture,
end_time]`, including segments committed later, even during emergency reaping.
This does not start a recorder, bypass privacy or recover unavailable video.
The event and protection expire after the camera's `alerts_days` at creation
(positive, capped at 30 days) following the end. Normal retention still
applies afterward. The reaper removes expired metadata. Limit: 4096 retained
events per camera (429 when full). Live tracking writes visible, zone, stationary
and gone transitions for an admitted camera with recording storage. A privacy hold
or a missing index rejects the commit. Detection-only cameras without an index do
not persist a timeline.

#### Live object sub-labels

For an active confirmed object from the `events` WebSocket topic, an administrator
can `POST /api/events/{camera}/{id}/sub_label` with a JSON body such as
`{"sub_label":"courier"}`. Use the opaque object ID from the event, not a custom
recording event ID. This adds an `attribute` transition; it does not replace the
primary class, start recording, change retention, or run a recognition model.
The camera must be granted, admitted and tracking with a recording index.
Normal management session and origin checks apply. The body is limited to 1 KiB;
the only field is a nonempty label of at most 128 UTF-8 bytes without controls.
The tracker supplies the score and stream time. Events may share a timestamp;
use delivery or journal sequence order.

`204` confirms persistence before best-effort delivery. `409` means there is
no active writer, the ID is stale/unknown or the label has not changed. The
session queues at most eight requests (`429` when full). A hold, unavailable
worker, write error or three-second response timeout returns `503`. A write
already in progress may complete after a timeout. A queued request never
transfers to a new stream generation. Privacy revocation still applies.

#### WebSocket subscriptions

Connect to `wss://localhost:8971/ws` using the same authenticated session and
an HTTP/1.1 upgrade. Browser origins must match the HTTPS host and port.
Optionally narrow a socket to one authorized camera with `/ws?camera=driveway`.
Forbidden cameras get HTTP 403 before upgrade. A forbidden subscription after
upgrade closes the socket with code 1008 and reason `403 Forbidden`. Send a
text frame to **replace** this socket's subscriptions, for example:

```json
{"topic":"subscribe","payload":["stats","camera_activity","driveway/record/status","reviews","events"]}
```

Use an empty array to unsubscribe. `{"topic":"onConnect","payload":""}`
selects camera activity. Each message has a `topic` and JSON-encoded text
`payload`. Stats refresh each second. Activity and camera status send an initial
snapshot and then changes. Reviews are future events only; there is no review
producer in M1. The server closes malformed, duplicate, unknown or unauthorized
subscriptions, lagging review consumers and revoked sessions. Limits: 32 sockets,
4 KiB inbound messages, two seconds per write. No camera commands are accepted.

`events` pushes future committed object transitions, **not** manual recording
pins. Example decoded payload:

```json
{"camera":"driveway","id":"example_1","label":"car","time_us":1750000000000000,"score":0.75,"type":"entered_zone","zone":"gate"}
```

The socket subscribes only to granted cameras, in commit order per camera.
Each camera has a 32-entry queue; lag closes the socket rather than silently
skipping entries. Unsubscribing or reconnecting gives no replay. A privacy
hold invalidates queued events for that generation, even after resume.
A display-only visibility hint is not a hold. Neither transport can recall
bytes already sent. Live MobileNet analysis generates these events when
recording is enabled.

## Local camera privacy

A hold stops **Corvette**, not the camera or any other recorder. It never changes
the device's privacy setting. A dropped connection, blank frame or stalled
stream is not a privacy signal.

- For an independent startup hold, set `privacy_hold: true` directly under
  `cameras.<id>` in `config.yml` and restart. Default: `false`. This also works
  without HTTPS. A profile or API clear cannot override this hold.
- For an immediate local hold, send **`PUT /api/{camera}/privacy`** using the
  HTTPS admin session, no body or query. **`DELETE`** on the same path clears
  only this local hold. Both are idempotent. Missing sessions get 401; viewers,
  unknown cameras and cameras outside the admin grant get 403. Changes are
  audited with account, camera, requested hold and result, never credentials.
- HTTP 204 on a hold means new media is blocked, the worker and active viewers
  have stopped, pre-hold recording is finalised and the live window is purged.
  Already delivered media cannot be recalled. Existing recordings retain their
  normal access and retention policies. A clear allows one new session only
  when enabled and otherwise unheld; playback waits for a new keyframe.
- Check `status` in `/api/stats`, `camera_activity` or `{camera}/record/status`
  for `private` instead of `offline`. These are scoped to the account's grants.
  Live hides held cameras. Management controls are API-only.

**Persistence:** keep the configuration directory private, persistent and
writable by the service for API changes. Use one running instance per directory.
Preserve its hidden `.corvette-private-<id>` directories when migrating or
restoring. Their presence is the local hold, even if the camera was removed
and later reused. Do not rename the camera or edit markers to clear a hold.
An invalid marker prevents startup. A failed write or finalisation returns 503;
a failed hold still blocks this running process. Do not rely on persistence
after an error: set the configuration hold before restarting and resolve the
storage problem.

## Read-only Home Assistant privacy

The [planned Home Assistant companion](docs/home-assistant.md) will own optional
entity mappings and expose Corvette events to HA automations. It is not yet
shipped. The manual publisher below is an alternative, not a second publisher
for the same key.

### Isolated mask controls

**Compatibility lab only.** Do not point this at Frigate's broker or the HA
pilot. This optional top-level section is off by default and mutually exclusive
with `mqtt_privacy` and `ha_privacy`. It cannot admit a camera or lift a hold.
For a `decode: true` camera with a detect stream and a named `tree` mask:

```yaml
frigate_mqtt:
  ip: 192.168.1.25
  port: 8883
  ca: broker-ca.pem
  username: '${CORVETTE_LAB_USER}'
  password: '${CORVETTE_LAB_PASSWORD}'
  bindings:
    door: {motion_masks: [tree]}
```

Use the TLS, password and private-address requirements below but **different
credentials and a separate broker**. Disable anonymous access. Deny by default;
only the authenticated controller may write `frigate/door/motion_mask/tree/set`.
Give the NVR read access to that exact topic, not `frigate/#`. Test that a
viewer cannot publish: a subscriber cannot see the publisher's login. Allow
at most 64 exact camera/mask pairs. Unknown names and object-filter masks fail
configuration validation. No `/set` topics in native or privacy mode.

Publish non-retained `ON` (exclude motion) or `OFF` (include it), uppercase,
no whitespace. The MQTT 5 client requests QoS 0 and no retained replay. Repeated
values are idempotent. The next sampled frame uses the latest settings without
restarting RTSP, recording or analysis. They survive reconnects and decoder
resets in memory; restarting Corvette restores YAML. Never use motion masks
as privacy controls.

`events: true` separately enables non-retained QoS 0 publishing on
`frigate/events`. For publish-only use `bindings: {door: {events: true}}`
with a `decode: true` camera. No mask or command grants are needed; the NVR
sends no SUBSCRIBE when all bindings are publish-only. Grant the NVR write
only on that topic and restrict readers to clients allowed to see **all**
exported cameras. When masks are also granted, delivery starts only after
the broker acknowledges every requested subscription.

The partial compatibility envelope uses `type: new` for `visible`, `end` for
`gone` and `update` for other transitions. `before` is an empty object and
`after` is the same object as the decoded WebSocket payload above, including
`zone` for `entered_zone` and `sub_label` for `attribute`. At most 32 pending
events across the broker connection; old ones drop under load. No replay on
reconnect. This is not full Frigate compatibility or the native HA integration.

### MQTT-only privacy (preferred for the pilot)

Use `mqtt_privacy` **instead of** `ha_privacy`. Configuring both is an error.
No Home Assistant token, WebSocket, command topic, discovery or fallback is
used. Omit both to disable external privacy. This does not discover cameras;
keep unverified feeds excluded. Restart after changing the private YAML.

```yaml
mqtt_privacy:
  ip: 192.168.1.25
  port: 8883
  ca: broker-ca.pem
  username: '${CORVETTE_MQTT_USER}'
  password: '${CORVETTE_MQTT_PASSWORD}'
  bindings:
    door: {key: t7q1, advisory: true}
    yard: {key: h6d4, auto_resume: true}
```

- Use an MQTT 5 broker on a private IPv4 address, a certificate with that
  **IP SAN**, and a PEM trust anchor under the config directory. Use a
  dedicated account (username ≤128 bytes, password 16–8192 bytes). Grant
  it read/subscribe access only to the exact topics below. Only the trusted
  publisher may write them. Deny anonymous access and wildcard grants.
  Test ACLs separately: a successful SUBACK alone does not prove delivery.
- Map 1–64 configured cameras to unique opaque keys matching
  `[a-z0-9][a-z0-9_-]{0,63}`. Verify physical switch identity and polarity
  first. Choose one of the following modes **per binding**. Keep the two
  namespaces separate, including in publisher ACLs.

#### Origin-controlled streaming (pilot)

Set `advisory: true` as for `door`. The camera or upstream relay must stop
sending video when privacy is enabled. This is **not an access control**:
recording, analytics, RTSP retries, restreaming and direct authorized media
requests continue even if the switch says private. Local/configured holds,
disabled cameras and account grants still apply. Do not set `auto_resume: true`.

On `corvette/visibility/v1/<key>` publish non-retained QoS 0 plain text
`on` (hide in Live and Favorites), `off` (show), or `unavailable` (show).
Send on HA changes and every 30 s. Cached state is fine for this display
hint only. Map all non-on/off states to `unavailable`. No camera polling or
observation timestamp is required. For example, with a dedicated authorized
publisher, a Home Assistant automation can use:

```yaml
triggers:
  - trigger: state
    entity_id: switch.example_privacy
  - trigger: time_pattern
    seconds: "/30"
actions:
  - action: mqtt.publish
    data:
      topic: corvette/visibility/v1/t7q1
      qos: 0
      retain: false
      payload: >-
        {% set value = states('switch.example_privacy') %}
        {{ value if value in ['on', 'off'] else 'unavailable' }}
```

At startup, on malformed, retained or duplicate-flagged input, after 90 s
of silence or on broker loss, show the eligible tile. With no binding at all,
just configure the camera normally. A stream failure displays **Stream down**
while playback retries, not a privacy decision. No reload is needed.

For recurring disconnects, check the supervisor’s `input:` reason. `source EOF`
means the session ended; `RTSP I/O` covers connection and setup, and `RTSP demux`
means reading the playing session failed. `invalid timestamp` indicates an
out-of-range or reordered timestamp. `watchdog expired` means no video arrived
before the deadline; `video queue overflow` means a local subscriber fell behind.
None of these categories establish a privacy state. Do not post raw logs.

#### Strict authorization (existing default)

Omitting `advisory` or setting it to `false` keeps the original policy, as
for `yard`. Do not use the automation above for strict authorization.

- On `corvette/privacy/v1/<key>` publish non-retained QoS 0 JSON
  `{"observed_ms":1797460000123,"state":"on"}`. States are `on` (private),
  `off` (eligible to resume) and `unavailable` (unknown). No extra fields.
  The packet limit is 16 KiB. Do not use Frigate or command topics.
- Publish on changes and every 5 s **from a verified observation**. The
  strictly increasing UTC Unix millisecond timestamp is when the switch was
  observed, never the time cached state was republished. Synchronize clocks.
  If the source cannot confirm state, send `unavailable` or let it expire.
  A timer reading an unchanged HA cache is not proof of camera freshness.
- Startup, loss of connection, bad reports and 10 s without a valid observation
  hold affected cameras as `privacy_unknown`. An exact duplicate cannot renew
  a grant. A clean subscription requires an observation newer than SUBACK;
  retained or future reports cannot authorize capture. An erroneous future
  timestamp blocks that mapping until surpassed. Check clocks before restarting.
  One TLS session sends only CONNECT, SUBSCRIBE and PINGREQ. The broker must
  support clean start with assigned client ID and non-retained subscriptions.
- Default `auto_resume: false` requires local approval after a fresh `off`;
  unchanged fresh reports preserve approval until a gap or hold. No external
  report can override local or configuration holds. See approval API below.

### Direct WebSocket (existing installations only)

Optional, off by default. Only the administrator controlling the private YAML
can bind cameras. Restart to change bindings. Example for two existing camera IDs:

```yaml
ha_privacy:
  ip: 192.168.1.25
  name: ha.example.org
  port: 8123
  ca: ha-ca.pem
  token: '${CORVETTE_HA_TOKEN}'
  bindings:
    door: {entity: switch.door_privacy_mode}
    yard: {entity: switch.yard_privacy, auto_resume: true}
```

- Verify the actual switch and polarity in Home Assistant first: `on` must
  mean **private**. Use unique `switch.*_privacy` or `switch.*_privacy_mode`
  IDs, not zones. Home Assistant collision suffixes such as `switch.door_privacy_2`
  are supported. Copy the full ID: the numbered and unnumbered switches are
  distinct. Names cannot prove what a device does. Map 1–64 cameras.
- Supply a dedicated least-privilege token via `/run/secrets` or environment.
  Use the private IPv4 address of the TLS endpoint and the server name on its
  certificate. The address is fixed (no DNS lookup or redirects). Put the PEM
  trust anchor under the configuration directory. Invalid configuration or
  unreadable trust material stops startup. There is no plaintext fallback.
- One authenticated `/api/websocket` connection requests `subscribe_entities`
  for those switches only. No service calls. An authenticated snapshot can
  confirm a switch unchanged for days. Keep clocks synchronized: new changes
  may be at most 10 s old or 5 s ahead. Frames and messages are capped at 256 KiB.
- Mapped cameras start held. Missing, malformed or unavailable state and lost
  connections show `privacy_unknown` rather than a camera outage. Heartbeat
  every 5 s with 5 s to answer; reconnect delays double from 1 to 30 s. Each
  reconnect needs a new snapshot. This reflects HA's view, not an independent
  check of physical privacy. Keep a local hold if the source is unreliable.
- `off` normally leaves the camera `private` pending a local admin **`POST
  /api/{camera}/privacy`** (same HTTPS session, no body or query, 204 accepted,
  409 if not pending). Without HTTPS no manual resume is possible. Opt in per
  camera to `auto_resume: true` only if trusted. Neither path overrides other
  holds or enables a disabled camera. Live and Favorites follow admission.

## Authenticated live video

Enable HTTPS, sign in, and use a camera granted to that account. An active
`record` input also supplies live video. To stream without recording, set
`continuous_days: 0` and use `roles: [live]`. To include optional AAC from the
same RTSP input, use `[live, audio]` or `[record, live, audio]`. Recording stays
video-only. Active live and record roles must use one URL per camera. A live-only
source connects at startup; the fMP4 mux waits for a viewer.

For camera `driveway`, use the same origin and session cookie on every request:

- `wss://127.0.0.1:8971/api/live/driveway/mse` (HTTP/1.1 WebSocket): append the
  first binary message (`ftyp` + `moov`) and subsequent binary messages (`moof`
  + `mdat`) to a compatible MediaSource buffer in order. Start at the first
  buffered timestamp. Reconnect with a fresh buffer after a source change or
  slow-reader disconnect. This is a receive-only socket, not a `/ws` topic.
- `https://127.0.0.1:8971/api/live/driveway/index.m3u8`: retry `503` while
  waiting for the first complete keyframe interval. Follow relative `EXT-X-MAP`
  and `.m4s` URLs. Reload the playlist on an expired fragment (`404`). Both the
  manifest and media require authentication (`401`) and camera access (`403`).

Use H.264 or H.265 without reordered frames. Browser codec support varies;
there is no transcoder. Use a keyframe every second for low latency. Each
fragment closes at the next keyframe; intervals longer than four seconds or
larger than 8 MiB are discarded until a fresh keyframe. This is standard HLS,
not LL-HLS. The playlist targets 12 seconds, with up to 32 seconds of history
bounded by 128 fragments and 16 MiB per active camera. Inactive clients do not
block recording. HLS demand expires after 32 seconds without a request. MSE and
`/ws` share the 32-socket limit.

## Local RTSP restreaming

To let a local client watch the `driveway` camera from the recording example,
add this top-level section and restart `serve`:

```yaml
restream:
  port: 8554
  streams:
    driveway: '${CORVETTE_RESTREAM_DRIVEWAY}'
```

Set `CORVETTE_RESTREAM_DRIVEWAY` in the environment or `/run/secrets` to an
independent, randomly generated password (minimum 16 bytes). Use a different
password for each mount, not an upstream password or a dashboard login. In a
client such as VLC, open `rtsp://127.0.0.1:8554/driveway`, use `driveway` as
the username and enter the password when prompted. Avoid putting credentials
in URLs, logs or shell history. Remove the mapping and restart to revoke access.
Remove the section to disable the listener (the default).

- The server listens only on IPv4 loopback. Basic authentication and RTP are
  **not encrypted**. HTTPS does not protect RTSP. Do not forward the port.
  Only listed, enabled cameras are mounted. Sources are configured camera IDs,
  not client-supplied URLs, commands or expressions.
- The server uses the active recording source or a `live` role for a camera
  without continuous recording. If both are configured they must use the same
  URL. No HTTPS, recorder, transcoder or additional camera connection is needed.
- One video track (H.264 or H.265, no audio), interleaved TCP or UDP unicast to
  the control peer. No multicast, RTCP sender reports or seeking. `OPTIONS` is
  public; `DESCRIBE`, `SETUP`, `PLAY`, `GET_PARAMETER` and `TEARDOWN` require
  the mount credential. Start with `DESCRIBE` and use the `track1` control URI.
- Up to 16 connections share compressed packets. Each viewer has a bounded
  eight-packet queue and starts on a keyframe. Retry after an offline camera
  returns, or reconnect for fresh SDP after the source or its parameters change.

## Optional face model loading

`serve` on Unix can keep a detector and recognizer in memory. This loads
**weights only**, not inference, identification or a face database. No model
is downloaded, bundled, scanned or parsed by default. There is no model upload
route or enrichment IPC service.

1. In a trusted `models/` directory next to the YAML, install
   `face-detector.safetensors` and `face-recognizer.safetensors`. Use regular
   files, not symlinks (including `models/`). Each file must contain nonempty
   tensor data, at most 256 MiB total per file and at most 1 MiB of header.
   Verify provenance, hashes, model roles and licensing before installation;
   the loader checks container structure, not identity or architecture.
2. Set the top-level `face_recognition: {enabled: true}` in the YAML. Allow
   enough RAM for both files in addition to the recorder. Startup fails if
   the requested pair cannot be loaded.
3. For a running process, atomically replace the config and send `kill -HUP
   <serve-pid>` to apply just this toggle. Check the `resident face weights`
   byte count or `reload rejected` log before another change. Invalid settings,
   a failed load or unrelated changes to the typed configuration leave the
   previous state intact. Other settings require a restart.
4. Set `enabled: false` or omit `face_recognition` and reload to unmap both
   files. An unchanged setting does not reread models; disable and re-enable
   to pick up new weights. Camera workers stay running throughout.

## Quickstart Developer Commands

**New session or different coding agent?** Start with [AGENTS.md](AGENTS.md)
and the [current handoff](docs/handoff.md), or run `just handoff` locally.
These are also the entry points for human contributors.


```bash
# Verify release RSS and continuity: record, add active/stalled viewers, toggle test weights
just recording-gate

# One-time setup per clean target directory for all-feature checks and mutations:
# download and verify a pinned CPU wheel, extracting just the shared library.
# Linux x86_64/aarch64 or Apple Silicon; elsewhere supply a trusted library.
ORT_DYLIB_PATH=$(python3 scripts/ort-test-runtime.py)
export ORT_DYLIB_PATH
cargo test --locked -p corvette-inference --all-features

# Run formatting, strict clippy, unit/integration tests, supply-chain audit, requirements verification, and CRAP <= 30 gate
just preflight

# Repeat deterministic parser checks offline after preflight caches dependencies
just parser-gate

# Run Change Risk Anti-Patterns (CRAP <= 30.0) analysis
just crap

# Mutate whole affected Rust functions since the merge base (cargo-mutants 27.1).
# Stage new files first. Preview, then include any indirectly affected paths.
git fetch origin main
just mutation --list
just mutation
# Example: add a consumer of changed profile defaults, or override the PR base
just mutation --base origin/main crates/corvette-runtime/src/hardware.rs::RuntimeProfile::for_tier

# Verify requirements specification and @REQ-* test traceability
just verify-requirements
```

Mutation runs use nextest and the `mutants` Cargo profile, which optimises
dependencies so real-model tests finish quickly. Two mutants run at a time at
low priority, with builds and tests limited to about half the CPUs. Set
`NEXTEST_TEST_THREADS` to change test threads. While iterating, check one
function with `just mutation --base HEAD path.rs::Type::method` on a committed
tree. The full selection is still required on the final head.

## Documentation

- [Roadmap](docs/roadmap.md)
- [Architecture Specification](docs/architecture.md)
- [Requirements Specification & Schema](docs/requirements/README.md)
- [Requirements Traceability Matrix](docs/requirements/traceability-matrix.md)
