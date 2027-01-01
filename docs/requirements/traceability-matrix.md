# Corvette NVR — Requirements Traceability Matrix

This matrix maps all **15 Epics** and **93 Requirements** in `docs/requirements/` across **9 Milestones (`M0`–`M8`)** and upstream Frigate `v0.18.4` references.

## Milestones

| Milestone | Scope |
| :--- | :--- |
| **M0** | Foundation, Security Baseline & Quality Harness |
| **M1** | Core Native Media, Recording & Secure NVR MVP |
| **M2** | Recording Playback, Camera Motion & Detection Engine |
| **M3** | Events, Review, Notifications & Clip Export |
| **M4** | Daily Reliability & Frigate Replacement |
| **M5** | Camera Control (ONVIF, PTZ & Autotracking) |
| **M6** | Lazy-Loaded AI Enrichments |
| **M7** | Semantic Search, Vector Index & Multi-Provider GenAI / Chat |
| **M8** | On-Demand Hardware, Streaming & Integration Extensions |

---

## Complete Requirements Matrix (93 Requirements)

| Req ID | Epic | Milestone | Priority | Title | Upstream Frigate Reference |
| :--- | :--- | :--- | :--- | :--- | :--- |
| `REQ-FND-001` | `EPIC-01` | `M0` | `P0` | Single-Binary Supervisor & Graceful Shutdown | `frigate/service_manager/` & `frigate/app.py` |
| `REQ-FND-002` | `EPIC-01` | `M0` | `P0` | Runtime Hardware Capability Probing & Tier Classification | `frigate/detectors/hardware.py` & `frigate/util/hwaccel.py` |
| `REQ-FND-003` | `EPIC-01` | `M1` | `P0` | Zero-Copy Packet Bus & Bounded Backpressure Channels | `frigate/comms/inter_process.py` & `/dev/shm` |
| `REQ-FND-004` | `EPIC-01` | `M1` | `P0` | Zero-Cost Lazy Subsystem Loading (< 50 MB Idle RSS) | Corvette efficiency design |
| `REQ-FND-005` | `EPIC-01` | `M4` | `P1` | Automated Performance & RSS Footprint Regression Gates | Corvette CI benchmarking suite |
| `REQ-SEC-001` | `EPIC-02` | `M0` | `P0` | Memory-Safe Crate Boundaries & Supply-Chain Auditing | Corvette `#![deny(unsafe_code)]` & `cargo-deny` |
| `REQ-SEC-002` | `EPIC-02` | `M1` | `P0` | Pure-Rust TLS 1.3 Transport & Listener Isolation | `frigate/config/tls.py` & `network.py` |
| `REQ-SEC-003` | `EPIC-02` | `M1` | `P0` | Authenticated-by-Default Bootstrap & Argon2id Rate-Limited Auth | `frigate/api/auth.py` & `config/auth.py` |
| `REQ-SEC-004` | `EPIC-02` | `M4` | `P1` | Passkeys, TOTP MFA, Hardened Sessions & Trusted Proxy Auth | `frigate/api/auth.py` & `config/proxy.py` |
| `REQ-SEC-005` | `EPIC-02` | `M0` | `P0` | Secret Zeroisation & Automatic Credential Redaction | `SecretValue` & `RedactedUrl` |
| `REQ-SEC-006` | `EPIC-02` | `M3` | `P0` | Granular RBAC & Per-Camera Access Control Lists | `frigate/api/auth.py` & `media_auth.py` |
| `REQ-SEC-007` | `EPIC-02` | `M1` | `P0` | Zero-Shell-Execution, Path Confinement & Outbound SSRF Guard | Corvette zero-shell hardening |
| `REQ-SEC-008` | `EPIC-02` | `M4` | `P1` | Tamper-Evident Audit Log & Non-Root OS Sandboxing | `docs/docs/configuration/non_root.md` |
| `REQ-SEC-009` | `EPIC-02` | `M4` | `P2` | Property-Based & Fuzz Testing on Untrusted Inputs | Corvette parser resilience suite |
| `REQ-CFG-001` | `EPIC-03` | `M0` | `P0` | Strongly Typed Hierarchical Config & JSON Schema Generation | `frigate/config/config.py` & `config/camera/` |
| `REQ-CFG-002` | `EPIC-03` | `M0` | `P1` | Upstream Frigate (`v0.16`–`v0.18`) Config Importer & Diagnostics | `frigate/config/config.py` |
| `REQ-CFG-003` | `EPIC-03` | `M1` | `P0` | Secret Interpolation from Environment, Files & Keychain | `frigate/util/env.py` |
| `REQ-CFG-004` | `EPIC-03` | `M4` | `P1` | Atomic Hot-Reload Diff Engine & Persisted Runtime Toggles | `frigate/config/holder.py` & `config_updater.py` |
| `REQ-CFG-005` | `EPIC-03` | `M8` | `P1` | Named Profiles & Dynamic Override Switching | `frigate/config/profile.py` & `profile_manager.py` |
| `REQ-ING-001` | `EPIC-04` | `M1` | `P0` | Native Rust RTSP/RTP, HTTP & File Ingestion | `frigate/video/ffmpeg.py` & `go2rtc` |
| `REQ-ING-002` | `EPIC-04` | `M2` | `P0` | Adaptive "Eco" Keyframe-Only Idle Decoding | Corvette Eco decode optimisation |
| `REQ-ING-003` | `EPIC-04` | `M8` | `P1` | Elastic Hardware Video Decode Backends with CPU Fallback | `frigate/ffmpeg_presets.py` |
| `REQ-ING-004` | `EPIC-04` | `M1` | `P1` | Automatic Stream Codec/Resolution Probing & Timestamp Alignment | `frigate/util/media.py` |
| `REQ-ING-005` | `EPIC-04` | `M1` | `P0` | Per-Camera Stream Watchdog & Connection Quality Scoring | `frigate/camera/state.py` |
| `REQ-ING-006` | `EPIC-04` | `M2` | `P0` | Per-Camera Privacy Hold and Safe Resume | Corvette privacy policy |
| `REQ-ING-007` | `EPIC-04` | `M2` | `P1` | External Motion State via MQTT | Corvette native MQTT motion input |
| `REQ-STR-001` | `EPIC-05` | `M1` | `P0` | Zero-Copy Encoded Packet Fan-Out Bus | `go2rtc` stream sharing & `frigate/output/` |
| `REQ-STR-002` | `EPIC-05` | `M1` | `P0` | Low-Latency MSE (fMP4 over WebSocket) & HLS Live Streaming | `frigate/output/camera.py` |
| `REQ-STR-003` | `EPIC-05` | `M8` | `P1` | Native WebRTC Live Streaming & Two-Way Audio Talkback | `go2rtc` WebRTC & two-way audio |
| `REQ-STR-004` | `EPIC-05` | `M8` | `P2` | Low-Bandwidth MJPEG & Adaptive Sub-Stream Live Mode | `frigate/output/camera.py` |
| `REQ-STR-005` | `EPIC-05` | `M1` | `P1` | Built-In RTSP Restreaming Server | `docs/docs/configuration/restream.md` |
| `REQ-STR-006` | `EPIC-05` | `M8` | `P2` | Birdseye Composite Mosaic View & RTSP Output | `frigate/output/birdseye.py` |
| `REQ-MOT-001` | `EPIC-06` | `M2` | `P0` | Luma (`Y`-Plane) Runtime-SIMD Motion Detector | `frigate/motion/frigate_motion.py` & `improved_motion.py` |
| `REQ-MOT-002` | `EPIC-06` | `M4` | `P2` | Named Polygon Motion Masks & Object Filter Masks | `frigate/config/camera/mask.py` |
| `REQ-MOT-003` | `EPIC-06` | `M2` | `P0` | Named Polygon Zones, Inertia & Velocity Calibration | `frigate/config/camera/zone.py` & `util/velocity.py` |
| `REQ-MOT-004` | `EPIC-06` | `M8` | `P2` | Historical Motion Search & Heatmap Grid Filter | `frigate/jobs/motion_search.py` & `api/motion_search.py` |
| `REQ-MOT-005` | `EPIC-06` | `M8` | `P2` | Motion-Only Preview Clips & Compact Motion-Grid Indexing | `frigate/jobs/motion_search_decode.py` |
| `REQ-DET-001` | `EPIC-07` | `M8` | `P2` | Adaptive Motion/Track Region Cropper & Micro-Batching | `frigate/object_detection/util.py` |
| `REQ-DET-002` | `EPIC-07` | `M8` | `P2` | Primary `ort` (ONNX Runtime) GPU, NPU & CPU Backend | `frigate/detectors/plugins/onnx.py`, `tensorrt.py`, `openvino.py` |
| `REQ-DET-003` | `EPIC-07` | `M2` | `P1` | Pure-Rust `tract` Quantized INT8 Legacy CPU Backend | `frigate/detectors/plugins/cpu_tfl.py` |
| `REQ-DET-004` | `EPIC-07` | `M8` | `P1` | Multi-Architecture Model Output Decoders & Custom Labelmaps | `frigate/detectors/detector_config.py` |
| `REQ-DET-005` | `EPIC-07` | `M8` | `P2` | Sandboxed Out-of-Process IPC External Detector Protocol | `frigate/detectors/plugins/zmq_ipc.py` |
| `REQ-DET-006` | `EPIC-07` | `M8` | `P3` | Specialised Vendor NPU Plugins (Coral, Hailo, RKNN & More) | `frigate/detectors/plugins/` |
| `REQ-DET-007` | `EPIC-07` | `M2` | `P0` | Qualified Live CPU Detection Engine | `frigate/detectors/plugins/cpu_tfl.py` & `openvino.py` |
| `REQ-TRK-001` | `EPIC-08` | `M2` | `P0` | Multi-Object Kalman / Norfair Tracker & Trajectory Paths | `frigate/track/norfair_tracker.py` & `centroid_tracker.py` |
| `REQ-TRK-002` | `EPIC-08` | `M2` | `P0` | Geometric & Statistical Object Filters | `frigate/config/camera/objects.py` & `tracked_object.py` |
| `REQ-TRK-003` | `EPIC-08` | `M2` | `P1` | Stationary Object Classifier & Periodic Re-Verification | `frigate/track/stationary_classifier.py` |
| `REQ-TRK-004` | `EPIC-08` | `M2` | `P0` | Object Lifecycle Timeline & Custom API Events | `frigate/track/tracked_object.py` & `api/event.py` |
| `REQ-TRK-005` | `EPIC-08` | `M4` | `P1` | Virtual Debug Replay Camera | `frigate/debug_replay.py` & `api/debug_replay.py` |
| `REQ-REC-001` | `EPIC-09` | `M1` | `P0` | GOP Pre-Capture Ring Buffer & Direct-to-Disk fMP4 Segmenter | `frigate/record/record.py` & `maintainer.py` |
| `REQ-REC-002` | `EPIC-09` | `M1` | `P0` | Tiered Retention Policy Engine & Emergency Disk Reaper | `frigate/record/cleanup.py` & `events/cleanup.py` |
| `REQ-REC-003` | `EPIC-09` | `M8` | `P1` | Throttled Hourly Timelapse Previews | `frigate/output/preview.py` & `api/preview.py` |
| `REQ-REC-004` | `EPIC-09` | `M2` | `P0` | Clean WebP Disk Snapshots & On-Demand Dynamic Renderer | `frigate/api/media.py` |
| `REQ-REC-005` | `EPIC-09` | `M3` | `P1` | Zero-Shell-Exec Typed Export Job Pipeline | `frigate/record/export.py` & `jobs/export.py` |
| `REQ-REC-006` | `EPIC-09` | `M8` | `P2` | Investigation Case Management | `frigate/api/defs/request/export_case_body.py` |
| `REQ-REC-007` | `EPIC-09` | `M4` | `P2` | Media Sync & Orphan File Cleanup | `frigate/jobs/media_sync.py` |
| `REQ-REC-008` | `EPIC-09` | `M2` | `P0` | Authorised Recording Playback | `frigate/api/media.py` |
| `REQ-REV-001` | `EPIC-10` | `M3` | `P0` | Two-Tier Severity Classification Engine (`Alert`, `Detection`, `Motion`) | `frigate/review/severity.py` |
| `REQ-REV-002` | `EPIC-10` | `M3` | `P0` | Temporal Multi-Object & Multi-Zone Review Aggregation | `frigate/review/maintainer.py` |
| `REQ-REV-003` | `EPIC-10` | `M3` | `P1` | Review Inbox State Workflow, Filtering & Bulk Actions | `frigate/api/review.py` |
| `REQ-REV-004` | `EPIC-10` | `M7` | `P2` | Threat-Level Annotation & GenAI Review Summary Hooks | `frigate/data_processing/post/review_annotations.py` |
| `REQ-ENR-001` | `EPIC-11` | `M6` | `P1` | Lazy-Loaded Enrichment Supervisor & Priority Queue | `frigate/data_processing/` |
| `REQ-ENR-002` | `EPIC-11` | `M6` | `P1` | YAMNet Audio Event Classification | `frigate/events/audio.py` |
| `REQ-ENR-003` | `EPIC-11` | `M6` | `P2` | Real-Time & Post-Event Whisper Speech Transcription | `frigate/data_processing/real_time/audio_transcription.py` |
| `REQ-ENR-004` | `EPIC-11` | `M6` | `P1` | Face Detection, Recognition & Face Library Management | `frigate/data_processing/common/face/` |
| `REQ-ENR-005` | `EPIC-11` | `M6` | `P1` | Licence Plate Recognition (LPR) & OCR | `frigate/data_processing/common/license_plate/` |
| `REQ-ENR-006` | `EPIC-11` | `M6` | `P2` | Bird Species Classification & Local Custom Model Training | `frigate/data_processing/real_time/bird.py` & `custom_classification.py` |
| `REQ-GAI-001` | `EPIC-12` | `M7` | `P1` | Multimodal CLIP & Remote Embeddings in `sqlite-vec` | `frigate/embeddings/` & `db/sqlitevecq.py` |
| `REQ-GAI-002` | `EPIC-12` | `M7` | `P1` | Natural-Language Text & Image Similarity Search | `frigate/api/event.py` |
| `REQ-GAI-003` | `EPIC-12` | `M7` | `P2` | Semantic Triggers | `frigate/data_processing/post/semantic_trigger.py` |
| `REQ-GAI-004` | `EPIC-12` | `M7` | `P1` | Role-Routed Multi-Provider GenAI Gateway | `frigate/genai/manager.py` & `genai/plugins/` |
| `REQ-GAI-005` | `EPIC-12` | `M7` | `P2` | Automated Object Descriptions, Review Summaries & VLM Watch | `frigate/data_processing/post/object_descriptions.py` & `jobs/vlm_watch.py` |
| `REQ-GAI-006` | `EPIC-12` | `M7` | `P2` | Streaming Tool-Calling Agentic Chat Assistant | `frigate/api/chat.py` & `web/src/pages/Chat.tsx` |
| `REQ-PTZ-001` | `EPIC-13` | `M5` | `P1` | ONVIF Discovery, Profile Selection & Hot-Reload | `frigate/ptz/onvif.py` |
| `REQ-PTZ-002` | `EPIC-13` | `M5` | `P1` | Continuous, Relative, Preset & FOV Click-to-Move PTZ Controls | `frigate/ptz/onvif.py` & `comms/mqtt.py` |
| `REQ-PTZ-003` | `EPIC-13` | `M5` | `P2` | Closed-Loop Object Autotracking & Return-to-Home | `frigate/ptz/autotrack.py` |
| `REQ-PTZ-004` | `EPIC-13` | `M5` | `P2` | PTZ Camera Movement Motion Suppression | `frigate/ptz/autotrack.py` |
| `REQ-INT-001` | `EPIC-14` | `M3` | `P0` | Bidirectional Home Assistant MQTT Contract | `frigate/comms/mqtt.py` |
| `REQ-INT-002` | `EPIC-14` | `M1` | `P0` | HTTP/2 REST API & Topic-Multiplexed WebSockets | `frigate/api/` & `comms/ws.py` |
| `REQ-INT-003` | `EPIC-14` | `M3` | `P1` | Native VAPID WebPush PWA Notifications | `frigate/comms/webpush.py` & `api/notification.py` |
| `REQ-INT-004` | `EPIC-14` | `M8` | `P3` | Native HomeKit Accessory Protocol (HAP) Bridge | `docs/docs/integrations/homekit.md` |
| `REQ-INT-005` | `EPIC-14` | `M8` | `P3` | Optional Frigate+ Cloud Integration Client | `frigate/plus.py` & `api/plus_util.py` |
| `REQ-INT-006` | `EPIC-14` | `M3` | `P1` | Read-Only Home Assistant Camera Privacy Binding | Corvette Home Assistant privacy binding |
| `REQ-INT-007` | `EPIC-14` | `M8` | `P2` | Separate Corvette Home Assistant integration | Corvette HA companion |
| `REQ-UI-001` | `EPIC-15` | `M4` | `P1` | Hardware & Pipeline Telemetry + Prometheus `/api/metrics` | `frigate/stats/` |
| `REQ-UI-002` | `EPIC-15` | `M8` | `P1` | Redacted Log Viewer, Live Message Inspector & System Notices | `frigate/notices/` & `web/src/pages/Logs.tsx` |
| `REQ-UI-003` | `EPIC-15` | `M1` | `P0` | Embedded React/TypeScript PWA (`rust-embed`) & Live Dashboard | `web/src/pages/Live.tsx` |
| `REQ-UI-004` | `EPIC-15` | `M3` | `P0` | Review Inbox, History Timeline & Detail Lifecycle Stream | `web/src/pages/Events.tsx` |
| `REQ-UI-005` | `EPIC-15` | `M7` | `P1` | Explore, Tracking Details, Motion Search & Agentic Chat UI | `web/src/pages/Explore.tsx`, `MotionSearch.tsx`, `Chat.tsx` |
| `REQ-UI-006` | `EPIC-15` | `M6` | `P2` | Exports/Cases, Media Sync, Face Library & Classification Wizard UI | `web/src/pages/Exports.tsx`, `FaceLibrary.tsx`, `ClassificationModel.tsx` |
| `REQ-UI-007` | `EPIC-15` | `M8` | `P1` | Setup/Add-Camera Wizards, Polygon Mask/Zone Editor & Debug Replay UI | `web/src/pages/SetupWizard.tsx`, `Replay.tsx` |
| `REQ-UI-008` | `EPIC-15` | `M8` | `P1` | Schema-Driven Hot-Reload Settings UI, Profiles, i18n & Playwright E2E | `web/src/pages/Settings.tsx` & `web/public/locales/` |
| `REQ-UI-009` | `EPIC-15` | `M2` | `P0` | Privacy-aware Live camera membership | Corvette extension to `web/src/pages/Live.tsx` |

---

## Intentionally Excluded Upstream Features

- **Upstream Phone-Home Telemetry (`frigate/analytics/` & `frigate/api/analytics.py`):** Intentionally omitted by design in Corvette NVR to uphold strict privacy-by-default and minimise external attack surface. Local hardware and pipeline observability remain fully available via `/api/stats` and Prometheus `/api/metrics` (`REQ-UI-001`).
- **Deprecated DeepStack Detector (`frigate/detectors/plugins/deepstack`):** Deprecated upstream in Frigate `v0.18.0` for removal in `0.19` and excluded in favour of `ort`, `tract`, and sandboxed IPC detectors.
- **Arbitrary Shell/CLI Execution (`go2rtc exec/echo/expr`, raw `ffmpeg` flags):** Intentionally excluded to eliminate RCE and arbitrary-file-read vulnerability classes (`REQ-SEC-007`, `REQ-REC-005`).
