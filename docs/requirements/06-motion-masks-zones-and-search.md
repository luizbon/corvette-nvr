# EPIC-06: Luma-SIMD Motion Engine, Masks, Zones & Motion Search

- **Domain Label:** `domain:motion`
- **Primary Milestone:** `M2`
- **Summary:** Implement an ultra-fast luma (`Y`-plane) motion detector with runtime SIMD dispatch, polygon masks and zones with velocity estimation, and v0.18-parity historical Motion Search.

---

## REQ-MOT-001: Luma (`Y`-Plane) Runtime-SIMD Motion Detector

- **Priority:** `P0`
- **Milestone:** `M2`
- **Labels:** `domain:motion`, `performance`, `compat:legacy-hw`, `scale:high-end`, `compat:frigate`
- **Upstream Reference:** `frigate/motion/frigate_motion.py` & `frigate/motion/improved_motion.py`
- **Elastic Hardware Behaviour:** Operates directly on 8-bit `Y`-plane buffers (skipping YUV→RGB conversion) using runtime CPU feature detection (`SSE2` floor, `SSE4.2`, `AVX2`, `AVX-512`, `NEON`), achieving sub-millisecond frame differencing on legacy CPUs and ultra-high throughput on modern servers.
- **Security Constraints:** `#![deny(unsafe_code)]` outside isolated SIMD intrinsics or safe `std::arch` wrappers with explicit slice bounds validation; rejects malformed frame dimensions.

### Behavioural Acceptance Criteria
- **Given** consecutive `Y`-plane frames with subtle noise below `threshold` vs genuine movement above `contour_area`, **When** the motion detector processes them, **Then** it outputs accurate motion bounding boxes and suppresses global illumination/lightning spikes (`lightning_threshold`).
- **Given** identical `Y`-plane test frames executed across `SSE2` scalar/baseline and `AVX2`/`NEON` code paths, **When** motion boxes are compared, **Then** both paths produce identical detection results without `SIGILL` on older CPUs.

---

## REQ-MOT-002: Named Polygon Motion Masks & Object Filter Masks

- **Priority:** `P2`
- **Milestone:** `M4`
- **Labels:** `domain:motion`, `compat:frigate`
- **Upstream Reference:** `frigate/config/camera/mask.py` (`v0.18` `enabled` & `friendly_name` masks)
- **Elastic Hardware Behaviour:** Rasterises polygon motion masks once into a compact bitmask/byte-mask per resolution change so per-frame masking is a single SIMD bitwise AND.
- **Security Constraints:** Validates polygon vertex counts and normalised `[0.0, 1.0]` coordinates on load; restricts dynamic MQTT/UI mask toggling to authenticated controllers.

### Behavioural Acceptance Criteria
- **Given** a named motion mask covering a swaying tree and an object filter mask for `car` on a parked bay, **When** motion or a `car` bounding box falls inside the respective mask, **Then** motion is ignored in the motion mask and `car` detections inside the filter mask are discarded.
- **Given** an MQTT command on `frigate/<camera>/motion_mask/<mask_name>/set`, **When** `OFF` or `ON` is published, **Then** the mask toggles dynamically without restarting the camera pipeline.

---

## REQ-MOT-003: Named Polygon Zones, Inertia & Velocity Calibration

- **Priority:** `P0`
- **Milestone:** `M2`
- **Labels:** `domain:motion`, `compat:frigate`
- **Upstream Reference:** `frigate/config/camera/zone.py` & `frigate/util/velocity.py`
- **Elastic Hardware Behaviour:** Evaluates point-in-polygon tests on each tracked object's bottom-centre anchor in nanoseconds with zero heap allocations per frame.
- **Security Constraints:** Validates zone names, polygon geometry, inertia (`>= 1`), and calibration distance matrices against NaN/infinity inputs.

### Behavioural Acceptance Criteria
- **Given** a zone `front_walkway` configured with `objects: [person]` and `inertia: 3`, **When** a `person` bottom-centre anchor remains inside the polygon for 3 consecutive frames, **Then** the object records `entered_zone` for `front_walkway`.
- **Given** calibrated perspective distances on a zone, **When** a `car` traverses the zone across consecutive timestamps, **Then** the zone computes estimated real-world velocity (`km/h` or `mph`).

---

## REQ-MOT-004: Historical Motion Search & Heatmap Grid Filter

- **Priority:** `P2`
- **Milestone:** `M8`
- **Labels:** `domain:motion`, `compat:frigate`
- **Upstream Reference:** `frigate/jobs/motion_search.py` & `frigate/api/motion_search.py` (`v0.18` Motion Search)
- **Elastic Hardware Behaviour:** Uses compact indexed motion-grid summaries (`REQ-MOT-005`) for instant DB-level region queries on `EcoLegacy` hosts, falling back to throttled decode-assisted fine search only for unindexed ranges.
- **Security Constraints:** Enforces per-camera RBAC and bounds concurrent search jobs per user to prevent CPU/I/O denial of service.

### Behavioural Acceptance Criteria
- **Given** a user draws a polygon/grid region on `back_yard` over a 24-hour window, **When** Motion Search executes, **Then** it returns timestamped intervals where motion intersected that region alongside an aggregate heatmap grid.
- **Given** a `viewer` without access to `back_yard` submits a Motion Search query, **When** RBAC validates the request, **Then** the server returns `403 Forbidden`.

---

## REQ-MOT-005: Motion-Only Preview Clips & Compact Motion-Grid Indexing

- **Priority:** `P2`
- **Milestone:** `M8`
- **Labels:** `domain:motion`, `compat:frigate`, `performance`
- **Upstream Reference:** `v0.18` motion previews & `frigate/jobs/motion_search_decode.py`
- **Elastic Hardware Behaviour:** Stores motion activity as compact bit-packed spatial grids alongside recording segments (bytes per minute) so historical region queries require negligible disk and RAM.
- **Security Constraints:** Subject to tiered retention cleanup and Media Sync orphan purging alongside recording segments.

### Behavioural Acceptance Criteria
- **Given** motion occurs on frames without tracked objects, **When** the recording segment flushes, **Then** a compact spatial motion-grid summary is persisted with the segment metadata.
- **Given** a user requests a motion preview in the Review pane for an unrecognised motion interval, **When** the preview is served, **Then** it highlights the active motion regions over the recorded timeframe.
