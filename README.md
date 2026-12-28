# Corvette NVR

A high-efficiency, security-first **Network Video Recorder (NVR)** and real-time local AI video analytics platform written in **Rust**, designed as an integration-compatible, single-binary re-implementation of [Frigate NVR](https://github.com/blakeblackshear/frigate) (`v0.18.4` parity).

Corvette NVR is engineered to run reliably on **10+ year-old legacy hardware** (pre-AVX2 x86_64, low-RAM SBCs, spinning HDDs) while scaling seamlessly to **modern high-throughput multi-GPU/NPU servers**.

---

## Core Pillars

1. **Elastic Hardware Scaling (Legacy Floor → High-End Ceiling)**
   - **Luma (`Y`-plane) Runtime-SIMD Motion:** Operates directly on decoded `Y`-plane buffers with runtime SIMD dispatch (`SSE2` baseline, `SSE4.2`, `AVX2`, `AVX-512`, `NEON`) — zero mandatory `AVX2`, preventing `SIGILL` on older CPUs.
   - **Adaptive Eco Keyframe Decode:** Idles on keyframe-only (`I`-frame) probing and bursts to full `detect` FPS only on motion or active tracks.
   - **Zero-Cost Disabled Subsystems:** Lazy-loaded AI enrichments (Face, LPR, Audio, Whisper, CLIP, GenAI) consume **0 MB RAM** when disabled, targeting a **< 50 MB idle RSS** baseline on core 4-camera deployments.
   - **High-End Acceleration:** Unlocks `NVDEC`, `QSV`, `VAAPI` (including Intel Battlemage), `VideoToolbox`, `TensorRT` CUDA Graphs, `OpenVINO` NPU, `CoreML`/ANE, and `ROCm` on modern hardware.

2. **Zero-Trust Security by Design**
   - `#![deny(unsafe_code)]` across all domain, security, config, tracking, storage, integration, and API crates (FFI strictly isolated to audited codec/inference adapters).
   - Pure-Rust `rustls` TLS 1.3 transport, authenticated-by-default bootstrap, Argon2id hashing, Passkeys/TOTP MFA, and granular per-camera RBAC.
   - **Zero shell execution:** Eliminates external `go2rtc exec` and raw `ffmpeg` CLI flag injection classes of vulnerabilities.
   - Automatic credential zeroisation (`zeroize`) and URL redaction (`RedactedUrl`) across logs, errors, and APIs.

3. **Single-Binary Native Rust Media Engine**
   - Native RTSP/RTP ingestion (`retina`) with zero-copy `Arc<EncodedPacket>` fan-out to pre-capture ring buffers, direct-to-disk fMP4 segments, MSE/WebRTC/RTSP restreaming, and an embedded React/TypeScript PWA (`rust-embed`).
   - Integration-compatible with **Home Assistant** (MQTT contract + REST/WebSocket APIs) and includes a **Frigate `config.yml` importer**.

4. **Requirements-Driven Behavioural Verification**
   - Every feature requirement (`REQ-*`) is source-controlled in [`docs/requirements/`](docs/requirements/README.md) with Given/When/Then acceptance criteria and verified via `@REQ-*` test annotations.

---

## Record an RTSP camera

Save a `config.yml` beside the directory where you want recordings. Replace the
example LAN address and stream path. Supply `CORVETTE_CAMERA_PASSWORD` through
the environment or a file of that name under `/run/secrets`.

```yaml
storage:
  directory: recordings
  queue_packets: 32
  segment_seconds: 10
cameras:
  driveway:
    record: {enabled: true, continuous_days: 3}
    streams:
      - url: 'rtsp://camera:${CORVETTE_CAMERA_PASSWORD}@192.168.1.20:554/stream1'
        roles: [record]
```

```bash
cargo run --release --bin corvette-nvr -- serve config.yml
```

Use a trusted network: this version records video over plain RTSP/TCP, not
RTSPS. Use H.264 or H.265 without reordered frames. No external media process is
required. Recording needs one distinct `record` URL per enabled camera and
positive continuous retention. Detect-only streams stay idle. This example starts
no web listener or analytics.

`storage` is optional; the example shows the defaults. Use a directory beneath
the config directory, 1–128 queued packets per camera and a target of 1–60
seconds per segment. An exclusive writer stores fMP4 files per camera and a
shared `index.sqlite` there. Unprotected footage expires by policy; on Unix,
free space below 256 MiB also triggers emergency cleanup towards 512 MiB free.
Stop with Ctrl-C or SIGTERM on Unix. A timed-out or failed flush exits nonzero.

Segments normally start at a keyframe. If none arrives before twice the target length, or before 8 MiB, recording continues in a file named `cv1c_…`. That file cannot be decoded without the files before it, back to the last `cv1_…` file. Anyone who opens files directly from the recordings folder needs these predecessors. Retention keeps them for as long as they are needed, up to one hour back. Versions up to `v0.1.5` do not recognise `cv1c_…` names when they rebuild the index, and their cleanup does not keep the files a `cv1c_…` file needs. This matters when rolling back to those versions.

## Optional loopback HTTPS

To enable the transport, add this top-level section to `config.yml`:

```yaml
https:
  port: 8971
  certificate: tls/chain.pem
  private_key: tls/key.pem
```

`serve` binds **127.0.0.1 only**, with TLS 1.3 or 1.2 and no plaintext port.
Protected requests without a valid session return **401**. Only the sign-in shell,
its named assets, the boolean `/session` check and login are public. This listener does
not encrypt the separate RTSP camera connection.

Use regular files smaller than 1 MiB each beneath the configuration directory.
Supply the PEM chain leaf first and the matching unencrypted PEM key. Restrict
key and directory permissions to the NVR operator. `validate-config` checks the
schema; `serve` checks the files and fails startup on an invalid identity or a
port conflict. Clients must trust the issuing CA and verify the hostname.

For renewal, stage complete files and rename them into place. The NVR checks the
certificate chain every 500 ms, reading the key only when the chain changes.
A missing, unreadable or mismatched replacement leaves the previous identity
active and is retried. New connections use the replacement once loaded;
established connections and recording sessions continue. Restart to change the
port or file paths.

## Local administrator setup

Configure loopback HTTPS above. As the NVR service account, initialize the one
`admin` account **before starting `serve`** (or restart after setup). Use a
separate, operator-controlled directory per installation. All configurations in
the same directory share the same administrator and viewer verifier files. There is no default password
and no network setup endpoint.

```bash
# Example with a hidden prompt; the password is not an argument or shell literal.
python3 -c 'import getpass; print(getpass.getpass("New admin password: "))' | corvette-nvr init-admin config.yml
corvette-nvr serve config.yml
```

`init-admin` requires an existing config file and reads a single UTF-8 line
(15–256 characters, no controls) from non-terminal stdin. It never replaces
an existing verifier. Protect `admin.phc` like the TLS key. Only a salted
Argon2id verifier is persisted (Unix mode 0600). Setup on EcoLegacy uses 19 MiB,
two passes; other tiers use 32 MiB, three passes. Verification uses the stored
profile. With HTTPS enabled, a malformed or symlinked file prevents startup;
a missing file keeps access locked.

| Request | Result |
| --- | --- |
| `POST /api/login` | Send JSON with `user` (admin or configured viewer name) and `password` over verified HTTPS. Success: 204 with a Secure, HttpOnly, SameSite=Strict `__Host-corvette` cookie. |
| `GET /api/profile` | Send the session cookie to get the current username and role. Missing, expired or revoked session: 401. |
| `POST /api/logout` | With the cookie, revokes that session and clears the cookie (204). |

Sessions expire after one hour, on restart or when evicted (16 most recent across all users).
Only one password check runs at once. A busy verifier or the fifth failed
login returns **429** with `Retry-After` and emits a `login_throttled` warning
on the `audit` tracing target. Delay doubles from one to 64 seconds. Limits
are in memory per socket IP and configured account, reset on successful
login for that IP/account, after 15 minutes of inactivity or on restart.
Forwarded identity and IP headers are ignored. MFA and trusted proxy login
are not implemented.

## Read-only viewers

Initialize the administrator first. For each viewer, create a separate local
verifier using a new password, following the same password and file rules:

```bash
python3 -c 'import getpass; print(getpass.getpass("Viewer password: "))' | corvette-nvr init-viewer config.yml guest
```

The command creates `viewer-guest.phc` without overwriting it. Names must be
1–64 lowercase ASCII letters, digits, `_` or `-`, starting with a letter or
digit. `admin` is reserved. Put **only camera IDs**, not passwords, under
`https.viewers` in the existing HTTPS block. For example:

```yaml
https:
  port: 8971
  certificate: tls/chain.pem
  private_key: tls/key.pem
  viewers:
    guest: [driveway]
```

Restart `serve` to apply account or grant changes. This invalidates all old
sessions and sockets. Both the named verifier and the YAML entry are required;
a missing administrator locks all accounts. With an administrator present,
a missing or invalid configured viewer file prevents startup. To revoke a
viewer, remove the YAML entry and restart; securely retire the verifier before
reusing that name. `guest: []` permits login but no camera access.

Viewers can read the filtered configuration, stats, events and recording
metadata, watch permitted live video, manage their own favorites, subscribe
to authorized topics and log out. They cannot change
settings, delete recordings or start Media Sync. Unclassified routes, including
as-yet unimplemented snapshot, stream and export downloads, are denied to
viewers (403). This does not create those media or administrative services.

## Embedded live dashboard

With loopback HTTPS and an administrator configured, open the listener root
(e.g. `https://localhost:8971/` with a matching, trusted certificate). Sign in
as admin or a provisioned viewer. Use your browser’s Install option to launch
Corvette NVR as a standalone PWA. It needs a connection to `serve`; no separate
web server, CDN, Node process or plaintext listener is used. The mobile layout
does not expose the loopback listener to other devices.

- **All cameras** shows enabled cameras in your granted set. Use the star to
  add or remove **Favorites**. `GET /api/favorites` returns your IDs. `POST`
  accepts `{"username":"guest","cameras":["driveway"]}` only for the signed-in
  user and authorized IDs. The group is shared across that account's sessions
  **in memory** until `serve` restarts. No password, camera list or video is
  written to web storage or the service worker cache.
- Select a tile to focus it; use **Back to grid** or Escape to return. The
  focused tile keeps its connection and permits audio when present. Other
  streams close. The grid opens at most four tiles, two on narrow screens or
  one when data saving or at most two logical processors are reported.
- Playback uses MSE or browser-native HLS. Codec support depends on your
  device; prefer H.264 for broad compatibility. Use a lower-bitrate `live`
  input for limited devices. The dashboard does not transcode, automatically
  change source resolution, or implement WebRTC or MJPEG.

Rust builds embed `web/public` directly. To change the UI, use Node 24+ and
run `cd web`, `npm ci --ignore-scripts`, `npm run build`, then `npm run check`.
Commit the rebuilt gzip bundles with the source. To run the Playwright gate,
install Chrome, run `cargo test --locked --release -p corvette-nvr --test serve --no-run`
then `npm test` in `web/`. The fixture needs a non-loopback local interface,
uses temporary certificates and exercises the release binary, not a dev server.

## Authenticated REST and WebSockets

Use the login cookie above on the same HTTPS listener. Optionally add
`allowed_cameras: [driveway]` inside `https` to limit what the local admin can
see. Omit the key for all configured cameras or use `[]` for none. Unknown IDs
and `null` are rejected. Restart to change access. This limits API visibility,
not recording. Viewers can never exceed this limit.

| GET request | Response over HTTP/2 or HTTP/1.1 |
| --- | --- |
| `/api/version` | Corvette package version as a JSON string, or plain text with `Accept: text/plain`. |
| `/api/config` | Public camera settings only; no source URLs, credential fields or file paths. |
| `/api/stats` | Service uptime and per-camera watchdog status, counters and quality. `camera_fps` averages frame intervals using stream timestamps since connection; idle, stalled and disconnected cameras report zero. |
| `/api/events?cameras=driveway&limit=10` | Empty JSON array until detection events exist. Optional `cameras` (alias `camera`) takes `all` or comma-separated visible IDs; `limit` is 1–65535. |
| `/api/{camera}/recordings` | Up to 100 indexed segments, newest first, with `camera`, `start_time` and `end_time` in Unix seconds. No file paths or media bytes. |

Unknown query parameters return 400. An inaccessible or unknown camera in the
events filter returns 403. These endpoints implement the M1 subset, not all
Frigate filters or analytics fields.

Connect to `wss://localhost:8971/ws` using the same authenticated session and
an HTTP/1.1 upgrade. Browser origins must match the HTTPS host and port.
Optionally narrow a socket to one authorized camera with `/ws?camera=driveway`.
Forbidden cameras get HTTP 403 before upgrade. A forbidden subscription after
upgrade closes the socket with code 1008 and reason `403 Forbidden`. Send a
text frame to **replace** this socket's subscriptions, for example:

```json
{"topic":"subscribe","payload":["stats","camera_activity","driveway/record/status","reviews"]}
```

Use an empty array to unsubscribe. `{"topic":"onConnect","payload":""}`
selects camera activity. Each message has a `topic` and JSON-encoded text
`payload`. Stats refresh each second. Activity and camera status send an initial
snapshot and then changes. Reviews are future events only; there is no review
producer in M1. The server closes malformed, duplicate, unknown or unauthorized
subscriptions, lagging review consumers and revoked sessions. Limits: 32 sockets,
4 KiB inbound messages, two seconds per write. No camera commands are accepted.

## Authenticated live video

Enable HTTPS, sign in, and use a camera granted to that account. An active
`record` input also supplies live video. To stream without recording, set
`continuous_days: 0` and use `roles: [live]`. To include optional AAC from the
same RTSP input, use `[live, audio]` or `[record, live, audio]`. Recording stays
video-only. Active live and record roles must use one URL per camera. A live-only
source connects at startup; the fMP4 mux waits for a viewer.

For camera `driveway`, use the same origin and session cookie on every request:

- `wss://127.0.0.1:8971/api/live/driveway/mse` (HTTP/1.1 WebSocket): append the
  first binary message (`ftyp` + `moov`) and subsequent binary messages (`moof`
  + `mdat`) to a compatible MediaSource buffer in order. Start at the first
  buffered timestamp. Reconnect with a fresh buffer after a source change or
  slow-reader disconnect. This is a receive-only socket, not a `/ws` topic.
- `https://127.0.0.1:8971/api/live/driveway/index.m3u8`: retry `503` while
  waiting for the first complete keyframe interval. Follow relative `EXT-X-MAP`
  and `.m4s` URLs. Reload the playlist on an expired fragment (`404`). Both the
  manifest and media require authentication (`401`) and camera access (`403`).

Use H.264 or H.265 without reordered frames. Browser codec support varies;
there is no transcoder. Use a keyframe every second for low latency. Each
fragment closes at the next keyframe; intervals longer than four seconds or
larger than 8 MiB are discarded until a fresh keyframe. This is standard HLS,
not LL-HLS. The playlist targets 12 seconds, with up to 32 seconds of history
bounded by 128 fragments and 16 MiB per active camera. Inactive clients do not
block recording. HLS demand expires after 32 seconds without a request. MSE and
`/ws` share the 32-socket limit.

## Local RTSP restreaming

To let a local client watch the `driveway` camera from the recording example,
add this top-level section and restart `serve`:

```yaml
restream:
  port: 8554
  streams:
    driveway: '${CORVETTE_RESTREAM_DRIVEWAY}'
```

Set `CORVETTE_RESTREAM_DRIVEWAY` in the environment or `/run/secrets` to an
independent, randomly generated password (minimum 16 bytes). Use a different
password for each mount, not an upstream password or a dashboard login. In a
client such as VLC, open `rtsp://127.0.0.1:8554/driveway`, use `driveway` as
the username and enter the password when prompted. Avoid putting credentials
in URLs, logs or shell history. Remove the mapping and restart to revoke access.
Remove the section to disable the listener (the default).

- The server listens only on IPv4 loopback. Basic authentication and RTP are
  **not encrypted**. HTTPS does not protect RTSP. Do not forward the port.
  Only listed, enabled cameras are mounted. Sources are configured camera IDs,
  not client-supplied URLs, commands or expressions.
- The server uses the active recording source or a `live` role for a camera
  without continuous recording. If both are configured they must use the same
  URL. No HTTPS, recorder, transcoder or additional camera connection is needed.
- One video track (H.264 or H.265, no audio), interleaved TCP or UDP unicast to
  the control peer. No multicast, RTCP sender reports or seeking. `OPTIONS` is
  public; `DESCRIBE`, `SETUP`, `PLAY`, `GET_PARAMETER` and `TEARDOWN` require
  the mount credential. Start with `DESCRIBE` and use the `track1` control URI.
- Up to 16 connections share compressed packets. Each viewer has a bounded
  eight-packet queue and starts on a keyframe. Retry after an offline camera
  returns, or reconnect for fresh SDP after the source or its parameters change.

## Optional face model loading

`serve` on Unix can keep a detector and recognizer in memory. This loads
**weights only**, not inference, identification or a face database. No model
is downloaded, bundled, scanned or parsed by default. There is no model upload
route or enrichment IPC service.

1. In a trusted `models/` directory next to the YAML, install
   `face-detector.safetensors` and `face-recognizer.safetensors`. Use regular
   files, not symlinks (including `models/`). Each file must contain nonempty
   tensor data, at most 256 MiB total per file and at most 1 MiB of header.
   Verify provenance, hashes, model roles and licensing before installation;
   the loader checks container structure, not identity or architecture.
2. Set the top-level `face_recognition: {enabled: true}` in the YAML. Allow
   enough RAM for both files in addition to the recorder. Startup fails if
   the requested pair cannot be loaded.
3. For a running process, atomically replace the config and send `kill -HUP
   <serve-pid>` to apply just this toggle. Check the `resident face weights`
   byte count or `reload rejected` log before another change. Invalid settings,
   a failed load or unrelated changes to the typed configuration leave the
   previous state intact. Other settings require a restart.
4. Set `enabled: false` or omit `face_recognition` and reload to unmap both
   files. An unchanged setting does not reread models; disable and re-enable
   to pick up new weights. Camera workers stay running throughout.

## Quickstart Developer Commands

```bash
# Verify release RSS and continuity: record, add active/stalled viewers, toggle test weights
just recording-gate

# Run formatting, strict clippy, unit/integration tests, supply-chain audit, requirements verification, and CRAP <= 30 gate
just preflight

# Run Change Risk Anti-Patterns (CRAP <= 30.0) analysis
just crap

# Run mutation testing (0 surviving mutants target)
just mutation

# Verify requirements specification and @REQ-* test traceability
just verify-requirements
```

## Documentation

- [Architecture Specification](docs/architecture.md)
- [Requirements Specification & Schema](docs/requirements/README.md)
- [Requirements Traceability Matrix](docs/requirements/traceability-matrix.md)
