# EPIC-07: Object Detection Engine & Multi-Tier Hardware Accelerators

- **Domain Label:** `domain:detection`
- **Primary Milestone:** `M2`
- **Summary:** Deliver adaptive motion-crop region batching paired with `ort` (ONNX Runtime) for modern GPUs/NPUs, pure-Rust `tract` INT8 for legacy CPUs, and sandboxed IPC plugins for specialised vendor NPUs.

---

## REQ-DET-001: Adaptive Motion/Track Region Cropper & Micro-Batching

- **Priority:** `P2`
- **Milestone:** `M8`
- **Labels:** `domain:detection`, `performance`, `compat:frigate`, `compat:legacy-hw`, `scale:high-end`
- **Upstream Reference:** `frigate/object_detection/util.py` & `frigate/track/object_processing.py`
- **Elastic Hardware Behaviour:** Extracts tight square/padded regions around motion clusters and active tracks so small objects retain native pixel detail without full-frame downscaling; dispatches single crops immediately on `EcoLegacy` or micro-batches across cameras on `HighThroughput` GPUs.
- **Security Constraints:** Clamps crop coordinates strictly within decoded frame bounds to guarantee zero out-of-bounds slice panics.

### Behavioural Acceptance Criteria
- **Given** a 4K frame with two small motion clusters and one active tracked object, **When** the region cropper runs, **Then** it merges overlapping regions, pads to model aspect ratio, and emits bounded crop rectangles within `[0, width) x [0, height)`.
- **Given** multiple cameras submitting regions concurrently on a GPU detector, **When** micro-batching is enabled, **Then** crops are batched up to `max_batch_size` within the configured `max_wait_ms` deadline.

---

## REQ-DET-002: Primary `ort` (ONNX Runtime) GPU, NPU & CPU Backend

- **Priority:** `P2`
- **Milestone:** `M8`
- **Labels:** `domain:detection`, `scale:high-end`, `performance`, `compat:frigate`
- **Upstream Reference:** `frigate/detectors/plugins/onnx.py`, `tensorrt.py`, `openvino.py`
- **Elastic Hardware Behaviour:** Supports `ort` execution providers for CUDA/TensorRT (including CUDA Graphs), Apple CoreML/ANE, Intel OpenVINO (CPU/iGPU/Arc/Battlemage/NPU), AMD ROCm, and modern CPU (`AVX2`/`AVX-512`/`NEON`).
- **Security Constraints:** Validates model paths against configured model directories (preventing arbitrary file loads) and verifies tensor input/output shapes before inference.

### Behavioural Acceptance Criteria
- **Given** an ONNX object detection model and configured execution provider (`cpu`, `coreml`, `cuda`, `tensorrt`, `openvino`, `rocm`), **When** `DetectorBackend::infer` runs on a valid tensor batch, **Then** it returns parsed raw detections and records inference latency.
- **Given** a requested hardware execution provider is unavailable at runtime, **When** the detector initialises, **Then** it logs a structured diagnostic and falls back cleanly if fallback is enabled or fails with a clear error.

---

## REQ-DET-003: Pure-Rust `tract` Quantized INT8 Legacy CPU Backend

- **Priority:** `P1`
- **Milestone:** `M2`
- **Labels:** `domain:detection`, `compat:legacy-hw`, `performance`
- **Upstream Reference:** `frigate/detectors/plugins/cpu_tfl.py` & Corvette-specific legacy-CPU engine
- **Elastic Hardware Behaviour:** Executes quantized INT8 TFLite/ONNX models (e.g. MobileDet, NanoDet, YOLOv8n-INT8) in pure Rust via `tract` on pre-AVX2 x86_64 and low-RAM ARM CPUs without C++ runtime bloat or illegal instruction faults.
- **Security Constraints:** 100% pure-Rust memory-safe inference path with `#![deny(unsafe_code)]` and strict tensor dimension bounds checks.

### Behavioural Acceptance Criteria
- **Given** a quantized INT8 ONNX or TFLite detection model on a CPU without `AVX2`, **When** `tract` executes inference, **Then** it completes without `SIGILL` and produces bounding boxes matching the reference model within expected quantisation tolerance.
- **Given** a model with mismatched input tensor rank or channel count, **When** loaded by `tract`, **Then** it returns a structured model-validation error before starting detection.

---

## REQ-DET-004: Multi-Architecture Model Output Decoders & Custom Labelmaps

- **Priority:** `P1`
- **Milestone:** `M8`
- **Labels:** `domain:detection`, `compat:frigate`
- **Upstream Reference:** `frigate/detectors/detector_config.py` & `docker/main/rootfs/labelmap/`
- **Elastic Hardware Behaviour:** Decodes MobileDet/SSD, YOLOv4/v7/v8/v9, YOLO-NAS, RF-DETR, and DFINE output tensors with fast NMS using zero-allocation scratch buffers.
- **Security Constraints:** Bounds maximum decoded candidate boxes per frame and validates labelmap indices against loaded class tables.

### Behavioural Acceptance Criteria
- **Given** raw output tensors from YOLOv8/v9, SSD/MobileDet, or RF-DETR models, **When** the architecture-specific decoder and NMS pass run, **Then** normalised `[0.0, 1.0]` `BoundingBox` detections with class IDs and confidence scores are emitted.
- **Given** a custom labelmap overriding COCO class names, **When** detections are mapped, **Then** custom label names propagate to tracking, filters, and MQTT payloads.

---

## REQ-DET-005: Sandboxed Out-of-Process IPC External Detector Protocol

- **Priority:** `P2`
- **Milestone:** `M8`
- **Labels:** `domain:detection`, `security`, `compat:frigate`
- **Upstream Reference:** `frigate/detectors/plugins/zmq_ipc.py` & Apple Silicon / Degirum external detector proxies
- **Elastic Hardware Behaviour:** Isolates unstable or proprietary vendor C/C++ NPU SDKs into a separate sandboxed worker process communicating over Unix domain sockets / ZeroMQ IPC with watchdog auto-restart.
- **Security Constraints:** A vendor NPU driver segfault cannot crash the `corvette-nvr` recording/API process; IPC frames are size-capped and authenticated via OS socket permissions.

### Behavioural Acceptance Criteria
- **Given** an external IPC detector worker process crashes mid-inference, **When** the IPC watchdog detects socket EOF or timeout, **Then** it restarts the worker automatically while cameras continue recording uninterrupted.
- **Given** an IPC response payload exceeding the maximum frame descriptor size, **When** the adapter reads it, **Then** it rejects the message safely without unbounded allocation.

---

## REQ-DET-006: Specialised Vendor NPU Plugins (Coral, Hailo, RKNN & More)

- **Priority:** `P3`
- **Milestone:** `M8`
- **Labels:** `domain:detection`, `compat:frigate`, `scale:high-end`
- **Upstream Reference:** `frigate/detectors/plugins/` (`edgetpu_tfl.py`, `hailo.py`, `rknn.py`, `memryx.py`, `axelera.py`, `axengine.py`, `deepx.py`, `synaptics.py`)
- **Elastic Hardware Behaviour:** Connects Coral EdgeTPU (including YOLOv9), Hailo-8/8L, Rockchip RKNN (with ONNX→RKNN conversion), MemryX MX3, Axelera, AXERA, DeepX, and Synaptics NPUs via feature-gated plugins or the `REQ-DET-005` IPC adapter.
- **Security Constraints:** Keeps proprietary vendor C libraries out of default builds and behind sandboxed plugin boundaries.

### Behavioural Acceptance Criteria
- **Given** a supported EdgeTPU, Hailo, or RKNN plugin enabled in build/runtime config, **When** the detector initialises against the hardware device, **Then** inference dispatches to the NPU and reports device telemetry.
- **Given** a build without vendor NPU feature flags enabled, **When** compiled on standard Linux/macOS hosts, **Then** zero proprietary NPU SDKs are required to build or run Corvette NVR.

---

## REQ-DET-007: Qualified Live CPU Detection Engine

- **Priority:** `P0`
- **Milestone:** `M2`
- **Labels:** `domain:detection`, `performance`, `security`, `compat:legacy-hw`
- **Upstream Reference:** `frigate/detectors/plugins/cpu_tfl.py` & `openvino.py`
- **Elastic Hardware Behaviour:** Compares `tract`, LiteRT and ONNX Runtime on the same model and inputs, then uses the measured choice in `serve`. Object detection on `EcoLegacy` is optional: a host that cannot sustain it still records and can use camera motion events (`REQ-ING-007`).
- **Security Constraints:** A native C/C++ engine is permitted only behind a narrow adapter, shipped in the release with a pinned hash and licence notices. Never download an engine or model at runtime. Keep model path and tensor shape validation.

### Behavioural Acceptance Criteria
- **Given** the same model, inputs and CPU limit, **When** the candidate engines run on an x86-64 host and on the old host, **Then** a recorded decision compares detections, warm latency, peak memory, package size and non-AVX2 behaviour, and states how a native crash is kept from stopping recording.
- **Given** the selected engine and a host that passes qualification, **When** `serve` analyses sustained real motion, **Then** detections come from that engine with zero analysis queue evictions, and busy skips are reported separately.
- **Given** the engine cannot load, returns an error or is disabled, **When** cameras are recording, **Then** recording and live view continue and the detector state is reported clearly.
