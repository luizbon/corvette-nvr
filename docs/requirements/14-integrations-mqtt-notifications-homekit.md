# EPIC-14: Integrations — Home Assistant MQTT, WebSockets, WebPush, HomeKit & Frigate+

- **Domain Label:** `domain:integrations`
- **Primary Milestone:** `M3`
- **Summary:** Maintain full Home Assistant integration compatibility via bidirectional MQTT and HTTP/2/WebSocket APIs, plus native WebPush notifications, HomeKit HAP bridging, and optional Frigate+ support.

---

## REQ-INT-001: Bidirectional Home Assistant MQTT Contract

- **Priority:** `P0`
- **Milestone:** `M3`
- **Labels:** `domain:integrations`, `compat:frigate`, `security`
- **Upstream Reference:** `frigate/comms/mqtt.py` & `docs/docs/integrations/mqtt.md` (`v0.18` topics)
- **Elastic Hardware Behaviour:** Uses a single async `rumqttc` client with bounded outbound queues and TLS support.
- **Security Constraints:** Wraps broker credentials in `SecretValue`, supports TLS/mTLS broker connections, and validates inbound `set` payloads (`detect`, `record`, `snapshots`, `audio`, `profile`, `motion_mask`, `zone`, `ptz`) strictly.

### Behavioural Acceptance Criteria
- **Given** native Corvette mode, **When** selected cameras produce supported state or events, **Then** publish only the versioned [native contract](../home-assistant.md) for explicitly exported keys and never publish or accept Frigate topics by default. Keep recording independent of broker availability and queue saturation.
- **Given** native mode, **When** HA sends an unsupported capability, command or schema, **Then** reject it without changing configuration or camera state. The only v1 companion inputs are advisory visibility and external motion.
- **Given** an opted-in motion key (M2 subset for REQ-ING-007), **When** MQTT messages arrive, **Then** accept only valid live state on its exact native topic. Reject retained, malformed and unmapped input without refreshing freshness or affecting visibility, privacy or outbound events.
- **Given** explicitly isolated Frigate compatibility mode and a Home Assistant Frigate integration subscribing to `frigate/#`, **When** events, reviews, `tracked_object_update`, `frigate/<camera>/<role>/status`, or profile changes occur, **Then** schema-compatible JSON payloads are published including `stopped` on graceful LWT shutdown.
- **Given** Frigate compatibility mode enabled and Home Assistant publishing `ON`/`OFF` to `frigate/<camera>/detect/set` or a profile name to `frigate/profile/set`, **When** received, **Then** Corvette NVR applies the change and publishes the updated state topic.

---

## REQ-INT-002: HTTP/2 REST API & Topic-Multiplexed WebSockets

- **Priority:** `P0`
- **Milestone:** `M1`
- **Labels:** `domain:integrations`, `compat:frigate`, `performance`
- **Upstream Reference:** `frigate/api/` & `frigate/comms/ws.py` (`v0.18` fine-grained WS topics)
- **Elastic Hardware Behaviour:** Serves REST and multiplexed WebSockets over a single Axum HTTP/2 + `rustls` server (eliminating separate nginx + FastAPI processes), filtering WebSocket frames per client subscription topic.
- **Security Constraints:** Enforces auth, per-camera RBAC, and strict input deserialisation across every endpoint and WebSocket topic subscription.

### Behavioural Acceptance Criteria
- **Given** a client subscribing to specific WebSocket topics (e.g. `reviews`, `camera_activity`, `stats`), **When** unrelated topics fire, **Then** only subscribed and RBAC-authorised messages are sent to that socket.
- **Given** Home Assistant or UI clients querying `/api/version`, `/api/config`, `/api/events`, and `/api/stats`, **When** authenticated, **Then** compatible JSON responses are returned over HTTP/2.

---

## REQ-INT-003: Native VAPID WebPush PWA Notifications

- **Priority:** `P1`
- **Milestone:** `M3`
- **Labels:** `domain:integrations`, `compat:frigate`, `security`
- **Upstream Reference:** `frigate/comms/webpush.py`, `frigate/api/notification.py`, `docs/docs/configuration/notifications.md`
- **Elastic Hardware Behaviour:** Dispatches async HTTP/2 VAPID-signed WebPush payloads only when notifications are enabled and cooldown timers permit.
- **Security Constraints:** Encrypts VAPID private keys at rest via `SecretValue`, validates push subscription endpoints against SSRF rules, and respects per-user camera ACLs.

### Behavioural Acceptance Criteria
- **Given** a user subscribed to PWA WebPush notifications for `front_door` alerts, **When** an `Alert` fires outside cooldown, **Then** an encrypted VAPID WebPush notification with snapshot/deep-link metadata is delivered.
- **Given** a user's camera ACL is revoked, **When** future alerts occur on that camera, **Then** push notifications to that subscription are suppressed.

---

## REQ-INT-004: Native HomeKit Accessory Protocol (HAP) Bridge

- **Priority:** `P3`
- **Milestone:** `M8`
- **Labels:** `domain:integrations`, `compat:frigate`
- **Upstream Reference:** `docs/docs/integrations/homekit.md`
- **Elastic Hardware Behaviour:** Exposes configured cameras and motion/occupancy sensors as native HAP accessories directly from the single binary without needing external bridge containers.
- **Security Constraints:** Persists HAP pairing keys securely with strict file permissions and requires explicit opt-in per camera.

### Behavioural Acceptance Criteria
- **Given** HomeKit bridging enabled for selected cameras, **When** an Apple Home controller pairs using the setup code, **Then** live video streams and motion/occupancy sensor states appear in Apple Home.
- **Given** HomeKit bridging is disabled, **When** Corvette NVR runs, **Then** no mDNS/HAP listener is bound.

---

## REQ-INT-005: Optional Frigate+ Cloud Integration Client

- **Priority:** `P3`
- **Milestone:** `M8`
- **Labels:** `domain:integrations`, `compat:frigate`, `security`
- **Upstream Reference:** `frigate/plus.py` & `frigate/api/plus_util.py`
- **Elastic Hardware Behaviour:** Executes snapshot uploads and model downloads asynchronously on bounded worker tasks so API responsiveness is never blocked.
- **Security Constraints:** Disabled unless an explicit `PLUS_API_KEY` (`SecretValue`) is configured; requires explicit user confirmation before uploading any snapshot image externally.

### Behavioural Acceptance Criteria
- **Given** a valid Frigate+ API key and an admin submitting a snapshot for annotation, **When** upload executes, **Then** the clean snapshot and metadata are transmitted over TLS with redacted logs.
- **Given** no Frigate+ API key is configured, **When** Corvette NVR runs, **Then** zero outbound connections to Frigate+ endpoints are made.

---

## REQ-INT-006: Read-Only Home Assistant Camera Privacy Binding

- **Priority:** `P1`
- **Milestone:** `M3`
- **Labels:** `domain:integrations`, `security`
- **Upstream Reference:** Corvette-specific Home Assistant state integration for `REQ-ING-006`.
- **Elastic Hardware Behaviour:** Disabled by default with no client allocation. Share one bounded state subscription across explicitly mapped cameras, with bounded retry backoff independent of video workers.
- **Security Constraints:** Only administrators may bind an exact state entity to a camera. Authenticate the state source, confine outbound destinations, verify TLS, redact secrets and entity identifiers, and never call services or write back to devices. Reject ambiguous mappings and unsolicited or stale state changes.

### Behavioural Acceptance Criteria
- **Given** a camera explicitly mapped to a strict privacy authority, **When** a current authenticated `on` state arrives, **Then** apply the external hold through `REQ-ING-006` without changing the switch, unrelated cameras or local policy. A privacy-zone setting is not a privacy switch.
- **Given** a strictly mapped camera at startup, after connection loss or with unknown, unavailable, expired or malformed state, **When** fresh authority is absent, **Then** prevent capture, show `privacy_unknown` to authorised users, surface the integration fault separately from camera outages and never reuse a cached `off` to resume.
- **Given** a fresh `off` for the correct entity after resynchronisation, **When** the operator explicitly authorised automatic resume for that mapping or approves this resume locally, **Then** clear only the external hold. Otherwise remain held; duplicates, older updates and events from an earlier subscription cannot reopen the stream.
- **Given** no binding for a camera, **When** the integration is disabled, fails or receives a different entity's update, **Then** the camera's capture policy is unchanged. No client or subscription is created when no mappings exist.
- **Given** strict MQTT privacy mappings, **When** Corvette starts or reconnects, **Then** use only one clean TLS MQTT 5 subscription to exact `corvette/privacy/v1/<key>` topics, without direct Home Assistant access or publishing. Reject simultaneous direct and MQTT configuration.
- **Given** a trusted publisher reporting changes and confirmed observations every 5 s, **When** validating `state` and `observed_ms`, **Then** require post-subscription observations, expire authority 10 s from observation and never grant or renew from retained, replayed or future data. A cached heartbeat is not an observation.
- **Given** an advisory MQTT binding, **When** a non-retained, non-duplicate `on` arrives on its exact `corvette/visibility/v1/<key>` subscription, **Then** hide only its Live tile. On `off`, unknown input, loss or 90 s of silence, return to normal visibility. No advisory message or absence of messages alters media admission, local holds, ACLs or recording. Never consume visibility hints as strict observations.

---

## REQ-INT-007: Separate Corvette Home Assistant integration

- **Priority:** `P2`
- **Milestone:** `M8`
- **Labels:** `domain:integrations`, `security`
- **Upstream Reference:** Corvette-specific [Home Assistant companion and native MQTT contract](../home-assistant.md).
- **Elastic Hardware Behaviour:** Run on HA, reuse HA MQTT and selected entity change listeners, share one refresh timer and bound event replay memory. No new camera sessions, decoding or physical device polling.
- **Security Constraints:** Require explicit per-key mappings and direction-specific allowlists. No raw HA state objects, device identifiers, arbitrary topics, event bus export, physical switch control, credential sharing or NVR access to the HA API. Topic selection is not authorization.

### Behavioural Acceptance Criteria
- **Given** a separately installed HA config entry, **When** the operator selects a device, compatible entity, role, polarity and opaque Corvette key, **Then** persist only explicit mappings, reject collisions and unsupported roles, and let the operator preview exactly which messages will cross MQTT before enabling them.
- **Given** a mapped motion binary sensor (M2 subset for REQ-ING-007), **When** HA starts, reconnects, observes a change or refreshes, **Then** publish only its current normalized state for that key. Report missing or unknown sources as unavailable, reject Corvette sources and never forward unrelated entities.
- **Given** a visibility source, **When** HA starts, reconnects, sees a mapped change or reaches the refresh interval, **Then** publish only the normalized display hint defined by `REQ-INT-006`. Ignore unrelated changes. Removing the binding clears its hint and stops refreshes, never controlling capture.
- **Given** a selected Corvette camera export, **When** `REQ-INT-001` publishes a valid state or live event, **Then** update a stable camera device's HA entities or fire its native automation trigger once per distinct live event within the replay window. A state refresh, retained event, duplicate, stale event or unsupported payload never fires that event trigger or echoes back.
- **Given** unload, remapping or broker loss, **When** subscriptions end, **Then** detach obsolete listeners and timers, invalidate stale state and avoid duplicate handlers on reload. Unmapped cameras continue streaming independently.
