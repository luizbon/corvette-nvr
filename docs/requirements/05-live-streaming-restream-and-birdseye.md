# EPIC-05: Zero-Copy Live Streaming, Restreaming & Birdseye

- **Domain Label:** `domain:streaming`
- **Primary Milestone:** `M1`
- **Summary:** Deliver ultra-low-latency live viewing (MSE, HLS, WebRTC with 2-way audio), native RTSP restreaming without `go2rtc`, and Birdseye composite views via zero-copy packet fan-out.

---

## REQ-STR-001: Zero-Copy Encoded Packet Fan-Out Bus

- **Priority:** `P0`
- **Milestone:** `M1`
- **Labels:** `domain:streaming`, `performance`, `compat:legacy-hw`, `scale:high-end`
- **Upstream Reference:** `go2rtc` internal stream sharing & `frigate/output/`
- **Elastic Hardware Behaviour:** Serves multiple concurrent live viewers, recording muxers, and RTSP restream clients from a single upstream camera connection via `Arc<EncodedPacket>` fan-out with zero transcoding.
- **Security Constraints:** Enforces per-viewer bounded send queues and RBAC stream authorisation checks before subscribing any client to the fan-out bus.

### Behavioural Acceptance Criteria
- **Given** 10 concurrent live clients watching the same camera, **When** packets arrive from the camera, **Then** only 1 upstream RTSP connection is maintained and CPU usage scales linearly only with lightweight socket writes.
- **Given** a live client disconnects or stalls, **When** its outbound queue fills, **Then** that client subscription is dropped cleanly without affecting recording or other viewers.

---

## REQ-STR-002: Low-Latency MSE (fMP4 over WebSocket) & HLS Live Streaming

- **Priority:** `P0`
- **Milestone:** `M1`
- **Labels:** `domain:streaming`, `compat:frigate`
- **Upstream Reference:** `frigate/output/camera.py` & `web/src/components/player/`
- **Elastic Hardware Behaviour:** Generates fragmented MP4 (`moof`/`mdat`) segments directly from incoming H.264/H.265/AAC packets in-memory with minimal CPU on all hardware tiers.
- **Security Constraints:** Requires valid session/RBAC authorisation on WebSocket upgrade and HLS playlist/segment requests; binds streams to authenticated camera permissions.

### Behavioural Acceptance Criteria
- **Given** an authorised browser client opening an MSE WebSocket stream for `front_door`, **When** the stream initialises, **Then** the server sends an fMP4 `ftyp`+`moov` init segment followed by keyframe-aligned `moof`+`mdat` fragments.
- **Given** an HLS client requesting `index.m3u8` and `.m4s` segments, **When** live packets flow, **Then** valid sliding-window HLS playlists and playable segments are served.

---

## REQ-STR-003: Native WebRTC Live Streaming & Two-Way Audio Talkback

- **Priority:** `P1`
- **Milestone:** `M8`
- **Labels:** `domain:streaming`, `compat:frigate`
- **Upstream Reference:** `go2rtc` WebRTC & two-way audio (`docs/docs/configuration/live.md`)
- **Elastic Hardware Behaviour:** Relays RTP video/audio packets directly into WebRTC DTLS/SRTP sessions without re-encoding, supporting sub-second latency even on low-power servers.
- **Security Constraints:** Uses pure-Rust WebRTC (`str0m` / `webrtc-rs`) with authenticated SDP signalling, ICE candidate filtering, and RBAC permission checks for two-way audio talkback.

### Behavioural Acceptance Criteria
- **Given** an authorised client initiates a WebRTC SDP offer for a camera, **When** ICE/DTLS completes, **Then** live video and audio RTP streams play with sub-second glass-to-glass latency.
- **Given** a client with talkback permission sends microphone audio over the WebRTC return track on a supported camera, **When** packets arrive, **Then** audio is forwarded to the camera's backchannel.

---

## REQ-STR-004: Low-Bandwidth MJPEG & Adaptive Sub-Stream Live Mode

- **Priority:** `P2`
- **Milestone:** `M8`
- **Labels:** `domain:streaming`, `compat:frigate`, `compat:legacy-hw`
- **Upstream Reference:** `frigate/output/camera.py` (`jsmpeg`/MJPEG fallback & Live dashboard grid)
- **Elastic Hardware Behaviour:** Automatically selects low-resolution `detect` sub-streams for multi-camera grid tiles and switches to high-resolution main streams only when enlarged, preserving bandwidth and legacy browser/device decoding budgets.
- **Security Constraints:** Rate-limits on-demand MJPEG frame encoding per user session to prevent CPU exhaustion.

### Behavioural Acceptance Criteria
- **Given** a multi-camera Live grid displaying 8 cameras simultaneously, **When** tiles are rendered at thumbnail size, **Then** the client consumes sub-stream or low-FPS previews and upgrades to the main stream on single-camera focus.
- **Given** a client requesting `/api/<camera>/mjpeg` with valid credentials, **When** frames are decoded, **Then** a multipart JPEG stream is served at the configured FPS/height cap.

---

## REQ-STR-005: Built-In RTSP Restreaming Server

- **Priority:** `P1`
- **Milestone:** `M1`
- **Labels:** `domain:streaming`, `compat:frigate`, `security`
- **Upstream Reference:** `docs/docs/configuration/restream.md` (`go2rtc` restream)
- **Elastic Hardware Behaviour:** Exposes zero-copy RTSP restreams directly from the `Arc<EncodedPacket>` bus without running `go2rtc` as an external daemon.
- **Security Constraints:** Disabled or bound to localhost/authenticated access by default; requires per-stream credentials when exposed on LAN and never supports `exec`/`echo`/`expr` shell sources.

### Behavioural Acceptance Criteria
- **Given** restreaming is enabled for `front_door`, **When** an external RTSP client (e.g., Home Assistant or VLC) connects with valid credentials, **Then** it receives the live H.264/H.265 stream over TCP/UDP RTP without opening a second connection to the physical camera.
- **Given** an unauthenticated RTSP `DESCRIBE` request when restream auth is enabled, **When** the server responds, **Then** it returns `401 Unauthorized` with a Digest/Basic challenge.

---

## REQ-STR-006: Birdseye Composite Mosaic View & RTSP Output

- **Priority:** `P2`
- **Milestone:** `M8`
- **Labels:** `domain:streaming`, `compat:frigate`, `compat:legacy-hw`
- **Upstream Reference:** `frigate/output/birdseye.py` & `frigate/config/camera/birdseye.py`
- **Elastic Hardware Behaviour:** Composes active cameras dynamically (`continuous`, `motion`, `objects` modes) at configurable resolution/FPS and skips compositing entirely when no clients are viewing and RTSP output is disabled.
- **Security Constraints:** Enforces camera ACLs so `viewer` accounts see only authorised cameras in composite views or are denied Birdseye if any included camera is restricted.

### Behavioural Acceptance Criteria
- **Given** Birdseye configured in `objects` mode across 4 cameras, **When** a tracked object appears on `driveway`, **Then** `driveway` is automatically included in the Birdseye layout and removed after the inactivity timeout.
- **Given** zero active Birdseye viewers and `restream: false`, **When** the system idles, **Then** Birdseye frame composition consumes zero CPU/GPU cycles.
