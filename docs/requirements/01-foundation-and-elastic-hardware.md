# EPIC-01: Workspace Foundation, Supervision & Elastic Hardware Runtime

- **Domain Label:** `domain:foundation`
- **Primary Milestone:** `M0`
- **Summary:** Establish the Hexagonal DDD single-binary supervisor, bounded backpressure runtime, and elastic hardware capability probing that adapts seamlessly from legacy CPUs to multi-GPU/NPU servers.

---

## REQ-FND-001: Single-Binary Supervisor & Graceful Shutdown

- **Priority:** `P0`
- **Milestone:** `M0`
- **Labels:** `domain:foundation`, `compat:frigate`
- **Upstream Reference:** `frigate/service_manager/` & `frigate/app.py`
- **Elastic Hardware Behaviour:** Runs all core services inside a single Tokio runtime with configurable worker thread counts tuned to `HardwareTier`, avoiding multi-process Python/nginx/go2rtc memory overhead on legacy hardware while scaling across all physical cores on high-end servers.
- **Security Constraints:** Enforces `#![deny(unsafe_code)]` in supervisor crates and redacts all credentials from structured tracing output.

### Behavioural Acceptance Criteria
- **Given** a valid Corvette configuration and active camera tasks, **When** `SIGTERM` or `SIGINT` is received, **Then** the supervisor cancels root `CancellationToken`s, flushes pending WAL transactions and open recording segments, and exits cleanly within 5 seconds.
- **Given** an unexpected panic or channel failure in a single camera task, **When** the supervisor detects task termination, **Then** it isolates the fault to that camera and restarts it with exponential backoff without interrupting sibling cameras.

---

## REQ-FND-002: Runtime Hardware Capability Probing & Tier Classification

- **Priority:** `P0`
- **Milestone:** `M0`
- **Labels:** `domain:foundation`, `compat:legacy-hw`, `scale:high-end`, `performance`
- **Upstream Reference:** `frigate/detectors/hardware.py` & `frigate/util/hwaccel.py`
- **Elastic Hardware Behaviour:** Probes logical CPU cores, physical RAM, SIMD instruction sets (`SSE2`, `AVX2`, `NEON`), and GPU/NPU devices at startup, classifying the host into `EcoLegacy`, `Balanced`, or `HighThroughput` without emitting `SIGILL` on pre-AVX2 CPUs.
- **Security Constraints:** Reads hardware descriptors strictly from read-only OS/kernel interfaces (`/proc`, `/sys/class/drm`, CPUID) with zero elevated privileges or shell execution.

### Behavioural Acceptance Criteria
- **Given** a host with no hardware accelerator and either `<= 2` logical cores, `< 4096 MiB` RAM, or no `AVX2`/`NEON`, **When** `HardwareTier::classify` evaluates its capabilities, **Then** it classifies the host as `EcoLegacy`.
- **Given** a host with a hardware accelerator, `>= 8` logical cores, and `>= 8192 MiB` RAM, **When** `HardwareTier::classify` evaluates its capabilities, **Then** it classifies the host as `HighThroughput`.

---

## REQ-FND-003: Zero-Copy Packet Bus & Bounded Backpressure Channels

- **Priority:** `P0`
- **Milestone:** `M1`
- **Labels:** `domain:foundation`, `performance`, `compat:legacy-hw`, `scale:high-end`
- **Upstream Reference:** `frigate/comms/inter_process.py` & `/dev/shm` frame transport
- **Elastic Hardware Behaviour:** Passes `Arc<EncodedPacket>` references across recording, restreaming, and live viewers without copying payloads, and pools decoded frames in fixed-size arenas so memory remains bounded on 2 GB RAM devices and lock-free at 4K high-FPS.
- **Security Constraints:** Bounded channel capacities prevent unauthenticated or malformed stream bursts from causing unbounded memory exhaustion (OOM DoS).

### Behavioural Acceptance Criteria
- **Given** a camera stream publishing packets to recording, RTSP restream, and MSE viewers simultaneously, **When** a packet is ingested, **Then** all subscribers receive a cloned `Arc<EncodedPacket>` pointer without duplicating compressed media bytes.
- **Given** a slow analytics consumer whose decode queue reaches capacity, **When** new detect frames arrive, **Then** the channel drops the oldest unconsumed analytics frame without blocking the recording writer.

---

## REQ-FND-004: Zero-Cost Lazy Subsystem Loading (< 50 MB Idle RSS)

- **Priority:** `P0`
- **Milestone:** `M1`
- **Labels:** `domain:foundation`, `performance`, `compat:legacy-hw`
- **Upstream Reference:** Corvette-specific efficiency improvement over Frigate's eager Python worker footprint
- **Elastic Hardware Behaviour:** Keeps disabled AI enrichment modules (Face, LPR, Whisper, CLIP, GenAI) unloaded with 0 MB resident memory, targeting `< 50 MB` idle RSS for a core 4-camera NVR configuration.
- **Security Constraints:** Disabled subsystems expose no active network routes, IPC endpoints, or model-loading parsers, minimising attack surface.

### Behavioural Acceptance Criteria
- **Given** a 4-camera configuration with all post-processing enrichments and GenAI disabled, **When** the NVR reaches steady state, **Then** zero enrichment model weights are allocated and RSS remains below the 50 MB core target.
- **Given** a user enables Face Recognition dynamically in configuration, **When** the hot-reload applies, **Then** the enrichment supervisor loads only the face detector and recognizer weights on demand.

---

## REQ-FND-005: Automated Performance & RSS Footprint Regression Gates

- **Priority:** `P1`
- **Milestone:** `M4`
- **Labels:** `domain:foundation`, `performance`, `compat:legacy-hw`, `scale:high-end`
- **Upstream Reference:** Corvette-specific CI benchmarking suite
- **Elastic Hardware Behaviour:** Executes Criterion micro-benchmarks on luma motion, tracker updates, and fMP4 muxing alongside peak RSS measurements under simulated `EcoLegacy` and `HighThroughput` profiles.
- **Security Constraints:** Benchmarks run deterministically in CI against synthetic offline fixtures without network access or external telemetry.

### Behavioural Acceptance Criteria
- **Given** the Criterion benchmark suite for motion, tracking, and fMP4 muxing, **When** `cargo bench --no-run` or benchmark verification executes, **Then** all benchmarks compile and report reproducible latency and allocation metrics.
- **Given** a simulated 4-camera core pipeline benchmark, **When** peak RSS is sampled, **Then** regressions exceeding the configured memory budget fail the benchmark gate.
