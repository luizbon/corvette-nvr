# EPIC-04: Native Video Ingestion, Adaptive Decode & Hardware Acceleration

- **Domain Label:** `domain:ingestion`
- **Primary Milestone:** `M1`
- **Summary:** Replace external FFmpeg/go2rtc ingestion processes with a native Rust RTSP/RTP engine, adaptive Eco keyframe decoding, elastic hardware acceleration, and resilient stream supervision.

---

## REQ-ING-001: Native Rust RTSP/RTP, HTTP & File Ingestion

- **Priority:** `P0`
- **Milestone:** `M1`
- **Labels:** `domain:ingestion`, `compat:frigate`, `performance`
- **Upstream Reference:** `frigate/video/ffmpeg.py` & `go2rtc` stream ingest
- **Elastic Hardware Behaviour:** Runs pure-Rust `retina` RTSP/RTP demuxing in-process with zero FFmpeg subprocess spawning for compressed stream ingestion, saving tens of megabytes of RAM per camera.
- **Security Constraints:** `#![deny(unsafe_code)]` in the RTSP/RTP parser; supports RTSPS (TLS), Digest/Basic auth wrapped in `RedactedUrl`, and strict packet size limits.

### Behavioural Acceptance Criteria
- **Given** a camera configured with `detect`, `record`, and `audio` stream roles over RTSP, **When** ingestion connects, **Then** compressed H.264/H.265 video and AAC/PCMU audio packets are demuxed into `Arc<EncodedPacket>` frames without spawning external processes.
- **Given** an RTSP server sending malformed or oversized RTP headers, **When** the parser processes the packet, **Then** it rejects the malformed frame safely without panicking or crashing the camera supervisor.

---

## REQ-ING-002: Adaptive "Eco" Keyframe-Only Idle Decoding

- **Priority:** `P0`
- **Milestone:** `M2`
- **Labels:** `domain:ingestion`, `compat:legacy-hw`, `performance`
- **Upstream Reference:** Corvette-specific efficiency feature for legacy/CPU-bound hardware
- **Elastic Hardware Behaviour:** On `EcoLegacy` or when `eco_keyframe_idle` is enabled, decodes only `I`-frames (~0.5–1 FPS) while a scene is calm and bursts immediately to full `detect_fps` when motion or an active track is present — cutting CPU decode load by 80–90%.
- **Security Constraints:** Preserves continuous `record` stream capture unaffected by `detect` stream frame skipping so forensic evidence is never lost.

### Behavioural Acceptance Criteria
- **Given** a camera with `eco_keyframe_idle: true` and no active motion or tracked objects, **When** inter-frames (`P`/`B`) arrive on the `detect` stream, **Then** the decoder skips them and decodes only `I`-frames.
- **Given** motion or an active tracked object is detected on a keyframe, **When** subsequent frames arrive, **Then** the decoder bursts to full `detect_fps` until the scene remains idle past the cooldown window.

---

## REQ-ING-003: Elastic Hardware Video Decode Backends with CPU Fallback

- **Priority:** `P1`
- **Milestone:** `M8`
- **Labels:** `domain:ingestion`, `compat:legacy-hw`, `scale:high-end`, `performance`
- **Upstream Reference:** `frigate/ffmpeg_presets.py` & `docs/docs/configuration/hardware_acceleration_video.md`
- **Elastic Hardware Behaviour:** Supports VAAPI (legacy Intel Gen6+ through Battlemage and AMD), Intel QSV, NVIDIA NVDEC, Apple VideoToolbox, and ARM V4L2/RKMPP, automatically falling back to software CPU decode if a hardware context fails.
- **Security Constraints:** Isolates unsafe C codec FFI strictly behind the `corvette-media` decoder adapter boundary with explicit frame dimension and buffer-size validation.

### Behavioural Acceptance Criteria
- **Given** a host with a supported VAAPI, QSV, NVDEC, or VideoToolbox device, **When** a camera configures hardware decode, **Then** `detect` frames are decoded via the hardware surface and exported to `Y`-plane buffers.
- **Given** hardware decoder initialisation fails due to missing driver or exhausted GPU sessions, **When** the camera starts, **Then** it logs a structured warning and falls back to software decode automatically.

---

## REQ-ING-004: Automatic Stream Codec/Resolution Probing & Timestamp Alignment

- **Priority:** `P1`
- **Milestone:** `M1`
- **Labels:** `domain:ingestion`, `compat:frigate`
- **Upstream Reference:** `frigate/util/media.py` & `v0.17` resolution auto-detection
- **Elastic Hardware Behaviour:** Probes SPS/PPS/VPS parameters directly from the RTSP SDP/bitstream without spawning `ffprobe`, eliminating startup CPU/I/O spikes on older machines.
- **Security Constraints:** Rejects absurd resolution headers (e.g. `> 16384x16384`) to prevent integer overflow during frame buffer allocation.

### Behavioural Acceptance Criteria
- **Given** an H.264/H.265 RTSP stream without explicit `width`/`height` in config, **When** the SDP and initial keyframe are received, **Then** the actual codec, resolution, and wall-clock PTS/DTS alignment are resolved automatically.
- **Given** a stream advertising invalid zero or out-of-bounds dimensions, **When** probing completes, **Then** the stream is rejected with a clear diagnostic error rather than allocating invalid buffers.

---

## REQ-ING-005: Per-Camera Stream Watchdog & Connection Quality Scoring

- **Priority:** `P0`
- **Milestone:** `M1`
- **Labels:** `domain:ingestion`, `compat:frigate`
- **Upstream Reference:** `frigate/camera/state.py` & `v0.18` connection quality & `frigate/<camera>/<role>/status`
- **Elastic Hardware Behaviour:** Monitors packet inter-arrival deadlines with lightweight monotonic timers and exponential backoff, avoiding tight retry loops on unreachable cameras.
- **Security Constraints:** Emits camera status (`online`, `offline`, `stalled`) over authenticated WebSocket/MQTT topics without exposing camera credentials in error notices.

### Behavioural Acceptance Criteria
- **Given** an active camera stream stops delivering packets beyond the stall timeout, **When** the watchdog fires, **Then** it marks the stream status offline, publishes an MQTT/WS status update, and reconnects with jittered exponential backoff.
- **Given** a stream experiences intermittent packet loss or reconnects, **When** connection quality metrics are queried, **Then** an accurate quality score and drop counter are reported per stream role.

---

## REQ-ING-006: Per-Camera Privacy Hold and Safe Resume

- **Priority:** `P0`
- **Milestone:** `M2`
- **Labels:** `domain:ingestion`, `security`
- **Upstream Reference:** Corvette-specific privacy policy above the stream watchdog (`REQ-ING-005`).
- **Elastic Hardware Behaviour:** A held camera has no capture, decode or inference workers and no polling or reconnect loop. Other cameras and their resource budgets are unaffected on every tier.
- **Security Constraints:** Only an authenticated administrator may change local policy. Enforce the hold across every stream role and downstream consumer, not only in the UI. Apply camera ACLs to status, audit changes without credentials or media, and never change the physical camera's privacy setting.

### Behavioural Acceptance Criteria
- **Given** an enabled camera with an explicit privacy hold at startup or during retry backoff, **When** the supervisor reconciles it, **Then** it reports `private` rather than `offline`, makes zero source connection attempts and emits no outage alerts or new retry failures, including after restart.
- **Given** active viewers, recorders and analytics, **When** an administrator applies the hold, **Then** block new media immediately, cancel in-flight work, disconnect live and restream clients, invalidate transient buffers and reject late results before acknowledging success. Finalise only pre-hold footage under existing retention and ACLs; other cameras continue uninterrupted.
- **Given** multiple holds or a disabled camera, **When** one hold clears, **Then** remain stopped until enabled and all holds have cleared under authorised policy. Repeated clear requests start at most one fresh session, discard pre-hold state and wait for a new keyframe before publishing video.
- **Given** an unbound, enabled camera with no hold, **When** its stream drops or delivers blank frames, **Then** normal watchdog behaviour remains in force; a transport symptom never establishes privacy. An unauthorised change leaves state untouched and ungranted clients cannot discover the camera's status.

---

## REQ-ING-007: External Motion State via MQTT

- **Priority:** `P1`
- **Milestone:** `M2`
- **Labels:** `domain:ingestion`, `security`, `compat:legacy-hw`
- **Upstream Reference:** Corvette-specific; upstream Frigate computes motion from decoded video.
- **Elastic Hardware Behaviour:** Home Assistant handles device protocols. Corvette uses mapped motion state for retention without decoding. Built-in luma motion remains a separate option; external motion does not require a detector.
- **Security Constraints:** External input is off by default. Use only explicitly mapped keys under the native MQTT contract (REQ-INT-001). No camera credentials for motion, direct HA API access, camera control or privacy overrides.

### Behavioural Acceptance Criteria
- **Given** an external motion source and `decode: false`, **When** Corvette receives `on` then `off`, **Then** segments overlapping the observed interval use at least `motion_days`, adjacent quiet segments receive no motion promotion and no video is decoded.
- **Given** an active mapping, **When** the source becomes unavailable, expires or loses its broker connection, **Then** report unknown rather than quiet, stop extending the interval and continue recording without starting a decoder. Retry broker connections with bounded backoff and require fresh state to recover.
- **Given** a privacy hold, disabled camera or removed mapping, **When** old messages arrive, **Then** discard them, invalidate prior motion and require fresh state after reactivation. Other cameras remain unaffected.
- **Given** disabled or internal motion, **When** external messages arrive, **Then** ignore them without changing recording or built-in motion analysis.
