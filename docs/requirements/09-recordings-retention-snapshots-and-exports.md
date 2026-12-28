# EPIC-09: Recording Engine, Tiered Retention, Snapshots, Previews & Exports/Cases

- **Domain Label:** `domain:recording`
- **Primary Milestone:** `M1`
- **Summary:** Build a low-IOPS direct-to-disk fMP4 recording engine with GOP pre-capture, tiered retention, clean WebP snapshots, hourly previews, zero-shell-exec exports, Case Management, and Media Sync.

---

## REQ-REC-001: GOP Pre-Capture Ring Buffer & Direct-to-Disk fMP4 Segmenter

- **Priority:** `P0`
- **Milestone:** `M1`
- **Labels:** `domain:recording`, `performance`, `compat:legacy-hw`, `compat:frigate`
- **Upstream Reference:** `frigate/record/record.py` & `frigate/record/maintainer.py`
- **Elastic Hardware Behaviour:** Buffers compressed `Arc<EncodedPacket>` GOPs in RAM for `pre_capture`, writes keyframe-aligned fMP4 segments straight to final storage without `/tmp` remux copies, and batches SQLite WAL commits (`synchronous = NORMAL`) for spinning HDD and SD-card longevity.
- **Security Constraints:** Validates all segment paths within the configured media root (`REQ-SEC-007`) and enforces atomic segment finalisation on shutdown.

### Behavioural Acceptance Criteria
- **Given** a camera configured with `pre_capture: 5` seconds and `record` enabled, **When** an alert or motion trigger occurs, **Then** the persisted recording includes at least 5 seconds of GOP-aligned video prior to the trigger without re-encoding.
- **Given** 10-second segment rotation across multiple cameras, **When** segments complete, **Then** metadata rows (`start_time`, `end_time`, `motion`, `objects`, `segment_size`) are committed in batched SQLite WAL transactions.
- **Given** a healthy stream whose keyframes are further apart than a segment may last or grow, **When** a segment reaches its limit, **Then** recording continues in a new segment without losing a frame, and playback and retention treat it as dependent on the segments before it.

---

## REQ-REC-002: Tiered Retention Policy Engine & Emergency Disk Reaper

- **Priority:** `P0`
- **Milestone:** `M1`
- **Labels:** `domain:recording`, `compat:frigate`, `compat:legacy-hw`
- **Upstream Reference:** `frigate/record/cleanup.py` & `frigate/events/cleanup.py` (`v0.17` tiered `continuous`/`motion`/`alerts`/`detections` retention)
- **Elastic Hardware Behaviour:** Runs periodic low-priority SQLite range queries and batch unlinks without stalling active recording writes on slow disks.
- **Security Constraints:** Never deletes files outside the canonicalised recordings directory; preserves active investigation Exports/Cases regardless of segment retention expiry.

### Behavioural Acceptance Criteria
- **Given** tiered retention configured as `continuous: 3d`, `motion: 7d`, `alerts: 30d`, **When** the retention reaper runs, **Then** 4-day-old segments without motion or alerts are purged while motion and alert segments are retained according to their tier.
- **Given** available storage drops below the emergency free-space threshold, **When** the emergency reaper triggers, **Then** oldest non-protected segments are pruned until free space recovers above the high-water mark.

---

## REQ-REC-003: Throttled Hourly Timelapse Previews

- **Priority:** `P1`
- **Milestone:** `M8`
- **Labels:** `domain:recording`, `compat:frigate`, `compat:legacy-hw`
- **Upstream Reference:** `frigate/output/preview.py` & `frigate/api/preview.py` (`v0.18` `qmax` previews)
- **Elastic Hardware Behaviour:** Generates low-bitrate scrubbable hourly preview clips during idle CPU windows with configurable quality (`low`..`very_high`) and throttling on `EcoLegacy` hosts.
- **Security Constraints:** Enforces per-camera RBAC on all preview clip endpoints.

### Behavioural Acceptance Criteria
- **Given** completed recording segments for an hour on `front_door`, **When** the preview generator finishes, **Then** a smooth scrubbable hourly preview clip is available via `/api/<camera>/preview/<hour>`.
- **Given** an `EcoLegacy` host experiencing active object detection load, **When** preview generation is scheduled, **Then** background preview encoding yields CPU priority to live detection.

---

## REQ-REC-004: Clean WebP Disk Snapshots & On-Demand Dynamic Renderer

- **Priority:** `P0`
- **Milestone:** `M2`
- **Labels:** `domain:recording`, `compat:frigate`, `performance`
- **Upstream Reference:** `frigate/api/media.py` (`v0.18` clean `<camera>-<id>-clean.webp` + `/api/events/<id>/snapshot.jpg`)
- **Elastic Hardware Behaviour:** Stores only a single clean unannotated WebP snapshot on disk (saving disk space and I/O) and renders bounding boxes, timestamps, crops, and height scaling on demand in memory.
- **Security Constraints:** Caps maximum requested `height` and `quality` query parameters and enforces per-camera RBAC on snapshot endpoints.

### Behavioural Acceptance Criteria
- **Given** snapshots enabled for an event, **When** the best frame is captured, **Then** only `<camera>-<id>-clean.webp` is written to disk (no duplicate annotated `.jpg`).
- **Given** a client requests `/api/events/<id>/snapshot.jpg?bounding_box=1&timestamp=1&crop=1&height=480`, **When** rendered, **Then** the response returns an annotated cropped JPEG with an `X-Frame-Time` header.

---

## REQ-REC-005: Zero-Shell-Exec Typed Export Job Pipeline

- **Priority:** `P1`
- **Milestone:** `M3`
- **Labels:** `domain:recording`, `security`, `compat:frigate`
- **Upstream Reference:** `frigate/record/export.py`, `frigate/jobs/export.py`, `frigate/api/export.py`
- **Elastic Hardware Behaviour:** Concatenates fMP4 segments directly for fast stream-copy exports and uses typed internal encoder presets (HW accel with automatic CPU fallback) for timelapse/re-encoded exports.
- **Security Constraints:** Completely eliminates arbitrary user-supplied `ffmpeg` CLI flags (`-filter_complex`, `-vf`, `-attach`), using strictly typed export parameters (`speed`, `fps`, `playback_factor`, `source_cameras`) and reaping stale interrupted jobs on startup.

### Behavioural Acceptance Criteria
- **Given** an authorised user requests a single- or multi-camera export over `[start, end]`, **When** the Export Job completes, **Then** a playable MP4 is saved, progress updates stream over WebSocket, and no shell process is spawned.
- **Given** an unprivileged or malicious request attempts to inject raw encoder/filter flags, **When** the typed export API deserialises the request, **Then** unknown or unsafe parameters are rejected with `400 Bad Request`.

---

## REQ-REC-006: Investigation Case Management

- **Priority:** `P2`
- **Milestone:** `M8`
- **Labels:** `domain:recording`, `compat:frigate`
- **Upstream Reference:** `frigate/api/defs/request/export_case_body.py` (`v0.18` Case Management)
- **Elastic Hardware Behaviour:** Lightweight SQLite relational grouping of exports into named investigation cases with zero media duplication.
- **Security Constraints:** Admin-gated bulk delete/case mutation and per-camera ACL enforcement when viewing or downloading case exports.

### Behavioural Acceptance Criteria
- **Given** multiple exports across cameras related to a single incident, **When** a user creates a Case and assigns/moves exports into it, **Then** the exports are grouped under the Case and removing an export from a Case preserves the underlying export file.
- **Given** a Case is deleted without deleting files or with delete-exports confirmed by an admin, **When** executed, **Then** DB records and disk files update atomically.

---

## REQ-REC-007: Media Sync & Orphan File Cleanup

- **Priority:** `P2`
- **Milestone:** `M4`
- **Labels:** `domain:recording`, `compat:frigate`, `security`
- **Upstream Reference:** `frigate/jobs/media_sync.py` (`v0.18` Media Sync)
- **Elastic Hardware Behaviour:** Streams directory scans incrementally with bounded memory so large multi-terabyte archives can be audited on low-RAM hosts.
- **Security Constraints:** Admin-only endpoint; canonicalises all paths within managed media roots before reporting or deleting orphaned files.

### Behavioural Acceptance Criteria
- **Given** orphaned media files on disk not referenced in SQLite (or stale DB rows missing files on disk), **When** an admin runs Media Sync in dry-run or verbose mode, **Then** a categorised report of orphaned paths is returned without deleting anything.
- **Given** an admin confirms orphan purge, **When** Media Sync executes cleanup, **Then** only verified orphaned files within managed media roots are removed.

---

## REQ-REC-008: Authorised Recording Playback

- **Priority:** `P0`
- **Milestone:** `M2`
- **Labels:** `domain:recording`, `domain:ui`, `security`, `compat:frigate`
- **Upstream Reference:** `frigate/api/media.py` & `web/src/pages/Events.tsx`
- **Elastic Hardware Behaviour:** Serves recorded fMP4 segments without decoding or transcoding, using bounded reads and playlist sizes so playback does not disturb recording on spinning disks or low-RAM hosts.
- **Security Constraints:** Requires a session and camera grant for every playlist and media request. Clients address footage by camera and time, never by file path. Confine reads to the recordings root and write no footage to browser caches.

### Behavioural Acceptance Criteria
- **Given** an authorised user picks a camera and time with recorded footage, **When** playback starts, **Then** the browser plays from the nearest keyframe, continues across segment boundaries and allows seeking within the selected range.
- **Given** a range containing gaps, expired segments or a codec change, **When** it is requested, **Then** gaps are shown as unavailable and playback resumes at the next footage without implying continuous coverage.
- **Given** a missing session, an ungranted camera or an invalid or oversized range, **When** a playlist or segment is requested, **Then** the server denies it without revealing whether footage exists.
- **Given** retention deletes a segment during playback, **When** the client requests it, **Then** the request fails cleanly and recording is unaffected.
