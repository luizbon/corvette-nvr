# EPIC-08: Multi-Object Tracking, Scoring, Lifecycle & Debug Replay

- **Domain Label:** `domain:tracking`
- **Primary Milestone:** `M2`
- **Summary:** Track detected objects across frames using Kalman/Norfair association, enforce geometric/statistical filters, classify stationary objects, emit full lifecycle timelines, and power Debug Replay.

---

## REQ-TRK-001: Multi-Object Kalman / Norfair Tracker & Trajectory Paths

- **Priority:** `P0`
- **Milestone:** `M2`
- **Labels:** `domain:tracking`, `compat:frigate`, `performance`
- **Upstream Reference:** `frigate/track/norfair_tracker.py` & `frigate/track/centroid_tracker.py`
- **Elastic Hardware Behaviour:** Pure-Rust zero-allocation Kalman/IoU/distance matrix tracker (`#![deny(unsafe_code)]`) running in microseconds per frame on any CPU.
- **Security Constraints:** Bounds maximum active tracks per camera (`max_active_tracks`) to prevent pathological noisy scenes from exhausting memory.

### Behavioural Acceptance Criteria
- **Given** sequential frame detections of a moving `person` with brief 1–2 frame occlusion, **When** the tracker associates detections, **Then** it preserves the same stable `track_id` and records smoothed trajectory coordinates.
- **Given** a track missing detections beyond `max_disappeared` frames, **When** the tracker ticks, **Then** it finalises the track and emits a `gone` lifecycle event.

---

## REQ-TRK-002: Geometric & Statistical Object Filters

- **Priority:** `P0`
- **Milestone:** `M2`
- **Labels:** `domain:tracking`, `compat:frigate`
- **Upstream Reference:** `frigate/config/camera/objects.py` & `frigate/track/tracked_object.py`
- **Elastic Hardware Behaviour:** Evaluates normalised `BoundingBox` geometry (`area()`, `aspect_ratio()`) and running median/computed confidence scores with O(1) ring history per track.
- **Security Constraints:** Rejects non-finite (`NaN`/`Inf`) bounding box coordinates and invalid filter bounds at construction time.

### Behavioural Acceptance Criteria
- **Given** object filters `min_area: 0.01`, `max_area: 0.50`, `min_ratio: 0.3`, `max_ratio: 2.5`, and `min_score: 0.70`, **When** a detection violates any bound, **Then** it is filtered out before promoting a false-positive event.
- **Given** a tracked object whose running median confidence score rises above `min_score` after initial frames, **When** its score history updates, **Then** it promotes from tentative to confirmed tracked object.

---

## REQ-TRK-003: Stationary Object Classifier & Periodic Re-Verification

- **Priority:** `P1`
- **Milestone:** `M2`
- **Labels:** `domain:tracking`, `compat:frigate`, `performance`
- **Upstream Reference:** `frigate/track/stationary_classifier.py`
- **Elastic Hardware Behaviour:** Marks motionless objects (e.g. parked cars) as stationary so the pipeline stops wasting inference cycles on them, re-verifying only at configured `interval` frames.
- **Security Constraints:** Caps `max_frames` for stationary retention so abandoned/ghosted tracks cannot leak memory indefinitely.

### Behavioural Acceptance Criteria
- **Given** a `car` bounding box remaining within stationary IoU/movement thresholds for `threshold` frames, **When** evaluated by `StationaryClassifier`, **Then** it transitions to `stationary` and suppresses redundant per-frame alert re-triggers.
- **Given** a stationary object reaches `interval` frames or nearby motion overlaps it, **When** re-verification runs, **Then** a targeted crop confirms whether the object is still present or has departed.

---

## REQ-TRK-004: Object Lifecycle Timeline & Custom API Events

- **Priority:** `P0`
- **Milestone:** `M2`
- **Labels:** `domain:tracking`, `compat:frigate`
- **Upstream Reference:** `frigate/track/tracked_object.py` & `frigate/api/event.py` (`v0.18` indefinite custom events + `pre_capture`)
- **Elastic Hardware Behaviour:** Emits compact structured `DomainEvent` timeline entries (`visible`, `entered_zone`, `stationary`, `attribute`, `gone`) directly to SQLite and MQTT/WS subscribers.
- **Security Constraints:** Custom API event creation (`POST /api/events/<camera>/<label>/create`) requires authenticated permissions, validates `CameraId` and label length, and enforces bounded duration/retention.

### Behavioural Acceptance Criteria
- **Given** a tracked `person` entering a zone, gaining a `sub_label`, and later leaving the frame, **When** the lifecycle completes, **Then** ordered timeline entries (`visible`, `entered_zone`, `attribute`, `gone`) with timestamps and scores are persisted.
- **Given** an authorised API call creating an indefinite custom event with `pre_capture`, **When** `PUT /api/events/<id>/end` is later called, **Then** the event closes cleanly and preserves the full `[start - pre_capture, end]` recording window.

---

## REQ-TRK-005: Virtual Debug Replay Camera

- **Priority:** `P1`
- **Milestone:** `M4`
- **Labels:** `domain:tracking`, `compat:frigate`
- **Upstream Reference:** `frigate/debug_replay.py` & `frigate/api/debug_replay.py` (`v0.18` Debug Replay)
- **Elastic Hardware Behaviour:** Replays a recorded clip through the live motion and object detection pipeline in an isolated virtual camera context without duplicating physical camera streams.
- **Security Constraints:** Restricted to `admin` users; prevents replay events from polluting production alerts, MQTT Home Assistant sensors, or live recordings.

### Behavioural Acceptance Criteria
- **Given** an admin starts Debug Replay on a recorded clip with modified motion/filter parameters, **When** replay executes, **Then** motion boxes, detection regions, and tracked object paths stream to the Debug Replay UI in real time.
- **Given** Debug Replay emits detections, **When** checking production tables and MQTT topics, **Then** zero production alerts or live Home Assistant MQTT events are triggered.
