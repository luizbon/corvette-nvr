# Corvette NVR — Architecture Specification

## 1. Architectural Vision

Corvette NVR is structured as a **Modular Monolith following Hexagonal (Ports-and-Adapters) Domain-Driven Design (DDD)** compiled into a single `corvette-nvr` binary. Pure domain logic, configuration validation, motion/zone geometry, tracking, and policy engines have zero dependency on C libraries, databases, or network sockets, enabling deterministic unit testing, strict CRAP ($\le 30$) enforcement, and 100% mutation coverage.

---

## 2. Workspace Crate Boundaries

This is the target layout. `corvette-intelligence`, `corvette-ptz` and
`corvette-integrations` do not exist yet. Hardware probing and supervision live
in `corvette-runtime`, which the diagram omits. MQTT currently lives in
`corvette-api`. The [roadmap](roadmap.md) sets what is built next.

```text
crates/
├── corvette-domain        # Entities, value objects, domain events, port traits (zero I/O)
├── corvette-security      # SecretValue (Zeroize), RedactedUrl, Argon2id/JWT/RBAC, SSRF & audit policies
├── corvette-config        # Typed config schema, Frigate config.yml importer, Profiles, hot-reload diffing
├── corvette-reqcheck      # Machine-verifiable requirements parser & @REQ-* test traceability auditor
├── corvette-tracking      # Luma-SIMD motion contours, polygon masks/zones, Kalman/Norfair tracker, scoring
├── corvette-media         # Native RTSP/RTP (retina), Arc<EncodedPacket> ring buffer, fMP4, WebRTC/MSE, HW decode
├── corvette-inference     # Adaptive cropper, DetectorBackend (ort + tract INT8 + IPC NPU), audio/face/LPR/bird
├── corvette-intelligence  # CLIP/remote embeddings, sqlite-vec search, semantic triggers, GenAI & Agentic Chat
├── corvette-storage       # SQLite WAL, tiered retention & disk reaper, WebP snapshots, previews, exports & Cases
├── corvette-ptz           # ONVIF discovery/control, presets, FOV move, closed-loop autotracking
├── corvette-integrations  # Bidirectional MQTT (Home Assistant parity), WebPush, HomeKit HAP, optional Frigate+
└── corvette-api           # Axum HTTP/2 + rustls TLS 1.3, topic WebSockets, /api/metrics, rust-embed React PWA
bins/
└── corvette-nvr           # Single binary CLI (serve, validate-config, verify-requirements, replay) & supervisor
web/                       # React + TypeScript + Tailwind PWA embedded into corvette-api
```

---

## 3. Zero-Copy Data Flow & Bounded Backpressure

```mermaid
flowchart LR
    RTSP["Camera RTSP/RTP (retina)"] -->|"Arc<EncodedPacket>"| Ring["GOP Pre-Capture Ring Buffer"]
    Ring -->|"Zero-copy mux"| FMP4["Direct-to-Disk fMP4 Segments"]
    Ring -->|"Zero-copy fan-out"| Live["WebRTC / MSE / RTSP Restream"]
    RTSP -->|"Detect stream (Eco I-frame or full FPS)"| Dec["Hardware / CPU Decoder"]
    Dec -->|"Arc<DecodedFrame> (Y-plane)"| Motion["Luma-SIMD Motion + Masks"]
    Motion -->|"Active crop regions"| Infer["DetectorBackend (ort / tract / IPC)"]
    Infer -->|"Detections"| Track["Tracker + Zones + Lifecycle"]
    Track -->|"DomainEvents"| Out["Review / Snapshots / Enrichments / MQTT / WS"]
```

- **Encoded Path (Zero Transcode):** Compressed NAL units are wrapped once in `Arc<EncodedPacket>` and fanned out over bounded Tokio channels to recording, restreaming, and live viewers.
- **Analytics Path (Low-FPS Decode Only):** Only the `detect` stream is decoded into pooled `Arc<DecodedFrame>` buffers. Under load, analytics channels drop oldest frames rather than blocking recording writers or growing RSS unboundedly.
- **Fault Supervision:** Each camera runs under an isolated `CameraSupervisor` with `CancellationToken` graceful shutdown and exponential-backoff reconnection.

---

## 4. Elastic Hardware Tiering

| Tier | Detection Rule | Motion & Decode Strategy | Inference Strategy |
| :--- | :--- | :--- | :--- |
| **`EcoLegacy`** | No HW accelerator AND (`!AVX2/NEON` OR `<= 2` cores OR `< 4096 MiB` RAM) | `SSE2` luma motion, Eco keyframe idle probing, low-IOPS batched WAL writes | `tract` quantized INT8 CPU inference; disabled enrichments use 0 MB RAM |
| **`Balanced`** | Mid-tier CPU / single iGPU without high-core/RAM threshold | `AVX2`/`NEON` luma motion, optional HW decode (`VAAPI`/`VideoToolbox`/`QSV`) | `ort` CPU/iGPU execution provider with adaptive crop micro-batching |
| **`HighThroughput`** | HW accelerator present AND `>= 8` cores AND `>= 8192 MiB` RAM | Multi-stream HW decode (`NVDEC`/`QSV`/`VAAPI` Battlemage/`VideoToolbox`) | Batched `ort` GPU/NPU (`TensorRT` CUDA Graphs, `CoreML`/ANE, `OpenVINO`, `ROCm`) |

---

## 5. Zero-Trust Security Boundaries

```mermaid
flowchart TD
    Ext["External Clients / Cameras / GenAI"] -->|"rustls TLS 1.3 + SSRF Guard"| API["corvette-api (Axum HTTP/2 + RBAC)"]
    API -->|"Argon2id / Passkeys / Proxy Auth"| Auth["Session & Per-Camera ACLs"]
    Config["corvette-config"] -->|"SecretValue + RedactedUrl (Zeroize)"| Logs["Structured Tracing (Redacted)"]
    Core["Domain / Tracking / Storage / API"] -->|"#![deny(unsafe_code)]"| Safe["Memory-Safe Rust"]
    FFI["Isolated Codec / NPU Adapters"] -->|"Sandboxed IPC / Audited FFI"| Hardware["GPU / NPU / Media Drivers"]
```

1. **No `unsafe` in Core Crates:** `#![deny(unsafe_code)]` is enforced at workspace level.
2. **No Shell Execution:** Zero `sh -c`, zero `go2rtc exec`, and zero arbitrary `ffmpeg` CLI flags.
3. **Secret Hygiene:** Stream credentials and API tokens are wrapped in `SecretValue` / `RedactedUrl` (`ZeroizeOnDrop`), never emitted in `Debug`, `Display`, logs, or non-admin API responses.
4. **Authenticated by Default:** Network listeners require authentication out of the box and enforce per-camera RBAC.
