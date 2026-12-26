# EPIC-03: Configuration, Frigate Importer, Hot-Reload & Profiles

- **Domain Label:** `domain:config`
- **Primary Milestone:** `M0`
- **Summary:** Provide strongly typed hierarchical configuration, JSON Schema generation, an upstream Frigate `config.yml` compatibility importer, secret interpolation, atomic hot-reload, and live Profiles.

---

## REQ-CFG-001: Strongly Typed Hierarchical Config & JSON Schema Generation

- **Priority:** `P0`
- **Milestone:** `M0`
- **Labels:** `domain:config`, `compat:frigate`
- **Upstream Reference:** `frigate/config/config.py` & `frigate/config/camera/`
- **Elastic Hardware Behaviour:** Compiles configuration into compact typed structs with zero Python/Pydantic startup overhead, resolving global defaults merged with per-camera overrides once on load.
- **Security Constraints:** Rejects unknown/malformed camera identifiers (`CameraId`), out-of-range numeric bounds, and unrecognised profile references before starting any pipeline.

### Behavioural Acceptance Criteria
- **Given** a YAML configuration defining global defaults and camera-specific overrides, **When** `CorvetteConfig::from_yaml_str` loads it, **Then** each camera inherits global defaults for omitted fields and applies its local overrides.
- **Given** a camera configuration with `detect_fps: 0` or `detect_fps: 61` or an invalid `CameraId`, **When** validation runs, **Then** parsing fails with a descriptive `ConfigError` naming the offending field.

---

## REQ-CFG-002: Upstream Frigate (`v0.16`–`v0.18`) Config Importer & Diagnostics

- **Priority:** `P1`
- **Milestone:** `M0`
- **Labels:** `domain:config`, `compat:frigate`
- **Upstream Reference:** `frigate/config/config.py` (`ffmpeg.inputs`, `detectors`, `objects`, `record`, `review`, `profiles`)
- **Elastic Hardware Behaviour:** Parses legacy and modern Frigate `config.yml` files offline in milliseconds and emits hardware-tier-appropriate recommendations (e.g. `eco_keyframe_idle` on `EcoLegacy`).
- **Security Constraints:** Flags deprecated or insecure upstream patterns (such as `go2rtc` `exec`/`echo` stream sources) as explicit migration warnings and refuses unsafe shell directives.

### Behavioural Acceptance Criteria
- **Given** an upstream Frigate `config.yml` using `cameras.<name>.ffmpeg.inputs` (`path` and `roles`), **When** `CorvetteConfig::from_yaml_str` or `corvette-nvr validate-config` runs, **Then** it imports the camera streams and roles into `CorvetteConfig` without manual rewrites.
- **Given** an imported Frigate config containing unsupported `exec:` stream directives, **When** the importer analyses it, **Then** it emits a clear security diagnostic and refuses arbitrary command execution.

---

## REQ-CFG-003: Secret Interpolation from Environment, Files & Keychain

- **Priority:** `P0`
- **Milestone:** `M1`
- **Labels:** `domain:config`, `security`, `compat:frigate`
- **Upstream Reference:** `frigate/util/env.py` (`FRIGATE_*` secret substitution)
- **Elastic Hardware Behaviour:** Resolves placeholders once at load/reload time into `SecretValue` / `RedactedUrl` wrappers with zero recurring lookup cost.
- **Security Constraints:** Supports `CORVETTE_*` and `FRIGATE_*` environment variables, Docker `/run/secrets/*` files, and OS secret stores without ever writing expanded secrets back to disk config files.

### Behavioural Acceptance Criteria
- **Given** a configuration containing `${FRIGATE_RTSP_PASS}` in a stream URL, **When** the config loader resolves secrets, **Then** the runtime `RedactedUrl` connects with the resolved password while `Display` and `GET /api/config` remain redacted.
- **Given** a configuration save operation from the Settings UI, **When** the YAML file is persisted to disk, **Then** secret placeholder references are preserved rather than replaced with plaintext secret values.

---

## REQ-CFG-004: Atomic Hot-Reload Diff Engine & Persisted Runtime Toggles

- **Priority:** `P1`
- **Milestone:** `M4`
- **Labels:** `domain:config`, `compat:frigate`
- **Upstream Reference:** `frigate/config/holder.py` & `frigate/comms/config_updater.py` (`v0.18` live config)
- **Elastic Hardware Behaviour:** Computes minimal per-camera structural diffs so unmodified cameras experience zero frame drops or pipeline restarts during configuration updates.
- **Security Constraints:** Validates candidate configurations atomically before swapping; records restart-required fields explicitly and prevents partial/corrupt YAML writes via atomic rename.

### Behavioural Acceptance Criteria
- **Given** a running NVR and a config edit modifying motion threshold on `front_door`, **When** the config is saved, **Then** `front_door` updates live without restarting the process and sibling cameras continue uninterrupted.
- **Given** a user toggles `detect`, `record`, `snapshots`, or `audio` via UI or MQTT, **When** the NVR restarts, **Then** the persisted runtime toggle states are restored accurately.

---

## REQ-CFG-005: Named Profiles & Dynamic Override Switching

- **Priority:** `P1`
- **Milestone:** `M8`
- **Labels:** `domain:config`, `compat:frigate`
- **Upstream Reference:** `frigate/config/profile.py` & `frigate/config/profile_manager.py` (`v0.18` Profiles)
- **Elastic Hardware Behaviour:** Pre-validates profile overrides at config load time so switching profiles in real time updates camera policies in microseconds without reallocating media streams.
- **Security Constraints:** Rejects unknown profile names on load and restricts profile switching over REST/MQTT to authenticated/authorised callers.

### Behavioural Acceptance Criteria
- **Given** a configuration defining a `night` profile that sets `detect_fps: 10` and `eco_keyframe_idle: false` on `driveway`, **When** `active_profile` is switched to `night`, **Then** `effective_camera_state` returns the `night` overrides immediately.
- **Given** a configuration referencing an undeclared profile in `active_profile` or `profile_overrides`, **When** `CorvetteConfig::from_yaml_str` validates it, **Then** it returns `ConfigError::UnknownProfile`.
