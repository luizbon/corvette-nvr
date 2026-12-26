# EPIC-15: Observability, Telemetry & Embedded React/TypeScript Web UI / PWA

- **Domain Label:** `domain:ui`
- **Primary Milestone:** `M4`
- **Summary:** Provide local hardware/pipeline observability (Prometheus + Linux DRM/sysfs GPU/NPU metrics, log & message inspector) and an embedded, responsive React/TypeScript + Tailwind PWA verified with Playwright.

---

## REQ-UI-001: Hardware & Pipeline Telemetry + Prometheus `/api/metrics`

- **Priority:** `P1`
- **Milestone:** `M4`
- **Labels:** `domain:ui`, `compat:frigate`, `performance`, `scale:high-end`
- **Upstream Reference:** `frigate/stats/` (`emitter.py`, `prometheus.py`, `hardware.py`, `intel_gpu_info.py` DRM counters, `v0.18` GPU/NPU temps)
- **Elastic Hardware Behaviour:** Reads Linux DRM per-client GPU counters and sysfs/hwmon temperatures directly without requiring `intel_gpu_top` or privileged containers, degrading gracefully on older kernels or macOS.
- **Security Constraints:** Exposes `/api/metrics` behind authentication (or explicit metrics-token/CIDR allowlist); zero phone-home external analytics.

### Behavioural Acceptance Criteria
- **Given** active camera and detector pipelines, **When** `/api/stats` or `/api/metrics` is queried, **Then** accurate per-camera FPS, drops, detector inference ms, RAM/RSS, and available GPU/NPU usage and temperatures are returned.
- **Given** a legacy kernel lacking DRM client usage counters, **When** hardware stats are polled, **Then** CPU/RAM/disk metrics still report cleanly without crashing or requiring privileged mode.

---

## REQ-UI-002: Redacted Log Viewer, Live Message Inspector & System Notices

- **Priority:** `P1`
- **Milestone:** `M8`
- **Labels:** `domain:ui`, `compat:frigate`, `security`
- **Upstream Reference:** `frigate/notices/`, `web/src/pages/Logs.tsx` (`v0.18` Messages tab)
- **Elastic Hardware Behaviour:** Streams bounded ring-buffered log lines and WS/MQTT diagnostic messages over WebSocket with minimal memory overhead.
- **Security Constraints:** Admin-only access; guarantees all secrets and `RedactedUrl` credentials remain masked in log streams and message inspectors.

### Behavioural Acceptance Criteria
- **Given** an `admin` opens the Logs or Messages inspector in the UI, **When** live logs or MQTT/WS events emit, **Then** they stream in real time with severity filtering and zero exposed passwords or tokens.
- **Given** a startup warning or hardware fallback occurs, **When** registered in `SystemNotices`, **Then** the notice surfaces in the UI banner and clears once resolved.

---

## REQ-UI-003: Embedded React/TypeScript PWA (`rust-embed`) & Live Dashboard

- **Priority:** `P0`
- **Milestone:** `M1`
- **Labels:** `domain:ui`, `compat:frigate`, `compat:legacy-hw`
- **Upstream Reference:** `web/src/pages/Live.tsx` & `docs/docs/configuration/pwa.md`
- **Elastic Hardware Behaviour:** Embeds pre-compressed static SPA assets directly into the `corvette-nvr` binary via `rust-embed` (zero nginx process); adapts multi-camera Live grids to sub-streams/MJPEG on low-power clients and MSE/WebRTC on modern browsers.
- **Security Constraints:** Serves strict CSP, `X-Frame-Options: DENY`, and `X-Content-Type-Options: nosniff` headers; stores per-user camera group preferences safely without exposing other users' data.

### Behavioural Acceptance Criteria
- **Given** a running `corvette-nvr` binary with zero external web server, **When** a user navigates to `/` in a browser, **Then** the embedded React/TypeScript PWA loads, installs as a PWA, and displays authorised live camera tiles.
- **Given** a Playwright E2E test opening Live view on desktop and mobile viewports, **When** switching camera groups or focusing a camera, **Then** streams connect and upgrade/downgrade cleanly without console errors.

---

## REQ-UI-004: Review Inbox, History Timeline & Detail Lifecycle Stream

- **Priority:** `P0`
- **Milestone:** `M3`
- **Labels:** `domain:ui`, `compat:frigate`
- **Upstream Reference:** `web/src/pages/Events.tsx` & `v0.17` Detail Stream + `v0.18` instant snapshot download
- **Elastic Hardware Behaviour:** Virtualises long timelines and hides rather than unmounts heavy components so older client laptops remain responsive.
- **Security Constraints:** Respects per-camera RBAC and disables admin-only delete/export controls for `viewer` roles.

### Behavioural Acceptance Criteria
- **Given** Review items with overlapping tracked objects, **When** a user switches to Detail mode and clicks a lifecycle entry (`entered_zone`, `stationary`), **Then** the video player seeks to that exact timestamp and renders the object trajectory path overlay.
- **Given** a user clicks the instant snapshot button in History view, **When** clicked, **Then** a clean/annotated snapshot downloads immediately.

---

## REQ-UI-005: Explore, Tracking Details, Motion Search & Agentic Chat UI

- **Priority:** `P1`
- **Milestone:** `M7`
- **Labels:** `domain:ui`, `compat:frigate`
- **Upstream Reference:** `web/src/pages/Explore.tsx`, `MotionSearch.tsx`, `Chat.tsx`
- **Elastic Hardware Behaviour:** Streams Chat responses and lazy-loads Motion Search / Explore views only when navigated to.
- **Security Constraints:** Renders GenAI markdown/tables safely with strict XSS sanitisation (no raw HTML injection).

### Behavioural Acceptance Criteria
- **Given** a user opens Explore and enters a semantic search query, **When** results return, **Then** matching object cards open the Tracking Details pane showing video overlays and top/computed score timelines.
- **Given** a user opens Motion Search, paints heatmap grid cells, and runs search, **When** intervals return, **Then** clicking a result seeks directly to the motion clip.

---

## REQ-UI-006: Exports/Cases, Media Sync, Face Library & Classification Wizard UI

- **Priority:** `P2`
- **Milestone:** `M6`
- **Labels:** `domain:ui`, `compat:frigate`
- **Upstream Reference:** `web/src/pages/Exports.tsx`, `FaceLibrary.tsx`, `ClassificationModel.tsx`
- **Elastic Hardware Behaviour:** Polls/subscribes to background `Job` progress via WebSocket without blocking navigation.
- **Security Constraints:** Gates Face Library, Classification training, Media Sync deletion, and Case deletion behind `admin` role checks in both UI and API.

### Behavioural Acceptance Criteria
- **Given** an admin creates a Case from an Export dialog and bulk-moves exports, **When** saved, **Then** the Exports page groups cases separately and updates progress live.
- **Given** an admin uses the Classification Wizard to regenerate non-representative examples and trigger training, **When** training completes, **Then** the UI displays updated validation accuracy and enables reclassification.

---

## REQ-UI-007: Setup/Add-Camera Wizards, Polygon Mask/Zone Editor & Debug Replay UI

- **Priority:** `P1`
- **Milestone:** `M8`
- **Labels:** `domain:ui`, `compat:frigate`
- **Upstream Reference:** `web/src/pages/SetupWizard.tsx`, `Replay.tsx`, `web/src/components/settings/wizard/`
- **Elastic Hardware Behaviour:** Uses lightweight interactive SVG/Canvas polygon editors overlaid on a single decoded frame snapshot.
- **Security Constraints:** Masks RTSP passwords in Add-Camera Wizard inputs and camera connection diagnostics.

### Behavioural Acceptance Criteria
- **Given** a new deployment with no cameras configured, **When** an admin completes the Setup & Add-Camera Wizards, **Then** camera streams are probed, validated, and saved live.
- **Given** an admin draws a polygon Mask or Zone or toggles Debug view / Debug Replay, **When** saved or replayed, **Then** motion boxes, detection regions, paths, and zones render accurately over the camera frame.

---

## REQ-UI-008: Schema-Driven Hot-Reload Settings UI, Profiles, i18n & Playwright E2E

- **Priority:** `P1`
- **Milestone:** `M8`
- **Labels:** `domain:ui`, `compat:frigate`
- **Upstream Reference:** `web/src/pages/Settings.tsx`, `ConfigEditor.tsx`, `web/public/locales/` (`v0.18` full UI config)
- **Elastic Hardware Behaviour:** Generates form sections dynamically from the backend JSON Schema, keeping bundle size small and strictly typed.
- **Security Constraints:** Highlights restart-required fields, redacts secret fields in Settings forms, and verifies all critical UI flows via an automated **Playwright** E2E suite tagged with `@REQ-UI-*`.

### Behavioural Acceptance Criteria
- **Given** an admin edits camera-level overrides in Settings UI, **When** they click Save All or Reset to Global Default, **Then** unsaved diffs are summarised, validated, and hot-reloaded (or prompt for restart only if restart-required fields changed).
- **Given** the Playwright E2E test suite running against a live `corvette-nvr` test instance, **When** `just preflight` executes browser tests, **Then** auth, Live, Review, Settings, Profiles, and RBAC flows pass across desktop and mobile viewports.

---

## REQ-UI-009: Privacy-aware Live camera membership

- **Priority:** `P0`
- **Milestone:** `M2`
- **Labels:** `domain:ui`, `security`
- **Upstream Reference:** Corvette extension to `web/src/pages/Live.tsx`
- **Elastic Hardware Behaviour:** Share one bounded authenticated state refresh across tiles. Keep unaffected players mounted and avoid hidden media subscriptions.
- **Security Constraints:** Only fresh, server-authorized admissions permit playback. Never infer privacy from a stream failure or change camera settings. Never restore a stale frame, bypass another hold or reveal ungranted identifiers.

### Behavioural Acceptance Criteria
- **Given** a held camera, unknown strict authority or advisory private hint, **When** Live opens or state changes, **Then** remove the tile from All and Favorites without reload, exit its focus, clear frames and retries, reflow the grid and preserve the saved favorite even when the group becomes empty.
- **Given** a fresh authorized snapshot after every hold clears, **When** an enabled, granted camera returns, **Then** restore it once in the correct sorted group with a new player without stealing focus. Offline alone is not private.
- **Given** multiple clients, delayed replies, reconnects or rapid toggles, **When** Live refreshes or returns to the foreground, **Then** ignore obsolete snapshots, preserve unaffected playback and stop all subscriptions on logout. Verify synthetic desktop and mobile sources.
- **Given** an eligible camera without a private hint, **When** playback fails, **Then** retain its tile with “Stream down” during automatic retries and return to Live on playback without a page reload. Never label transport loss as privacy.
