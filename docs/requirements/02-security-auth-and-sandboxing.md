# EPIC-02: Zero-Trust Security, Authentication, RBAC & Sandboxing

- **Domain Label:** `domain:security`
- **Primary Milestone:** `M0`
- **Summary:** Enforce memory safety, zero shell execution, credential redaction, encrypted transport, fine-grained RBAC, and OS-level sandboxing across all Corvette NVR subsystems.

---

## REQ-SEC-001: Memory-Safe Crate Boundaries & Supply-Chain Auditing

- **Priority:** `P0`
- **Milestone:** `M0`
- **Labels:** `domain:security`, `security`
- **Upstream Reference:** Corvette-specific hardening (replacing Python/C-extension dynamic runtime)
- **Elastic Hardware Behaviour:** Enforces `#![deny(unsafe_code)]` across domain, security, config, tracking, storage, integration, and API crates with zero runtime overhead on any hardware tier.
- **Security Constraints:** CI and `just preflight` fail on any `unsafe` block in core crates, any RustSec vulnerability advisory, or any unapproved/unmaintained crate licence via `cargo-deny`.

### Behavioural Acceptance Criteria
- **Given** the workspace `Cargo.toml` lint configuration and `deny.toml`, **When** `just preflight` runs, **Then** `cargo clippy` rejects any `unsafe` code in core crates and `cargo deny check` passes with zero advisories or unapproved licences.
- **Given** a dependency with a known security advisory or unmaintained status is added, **When** `cargo deny check` runs, **Then** the build fails with a non-zero exit code.

---

## REQ-SEC-002: Pure-Rust TLS 1.3 Transport & Listener Isolation

- **Priority:** `P0`
- **Milestone:** `M1`
- **Labels:** `domain:security`, `security`, `compat:frigate`
- **Upstream Reference:** `frigate/config/tls.py` & `frigate/config/network.py`
- **Elastic Hardware Behaviour:** Uses pure-Rust `rustls` with ring/aws-lc crypto primitives supporting hardware AES/SHA instructions on modern CPUs and clean constant-time software fallbacks on older CPUs.
- **Security Constraints:** Eliminates OpenSSL C memory-safety vulnerabilities; enforces TLS 1.2/1.3 modern cipher suites and supports hot-reloading rotated certificates without dropping active camera pipelines.

### Behavioural Acceptance Criteria
- **Given** TLS certificates configured for the HTTPS listener, **When** a client connects over TLS 1.3, **Then** `corvette-api` completes the handshake using `rustls` without linking OpenSSL.
- **Given** a certificate file is renewed on disk, **When** the certificate watcher triggers a reload, **Then** subsequent TLS handshakes serve the new certificate without restarting the NVR process.

---

## REQ-SEC-003: Authenticated-by-Default Bootstrap & Argon2id Rate-Limited Auth

- **Priority:** `P0`
- **Milestone:** `M1`
- **Labels:** `domain:security`, `security`, `compat:frigate`
- **Upstream Reference:** `frigate/api/auth.py` & `frigate/config/auth.py`
- **Elastic Hardware Behaviour:** Tunes Argon2id memory/iteration parameters within safe bounds so authentication succeeds reliably on low-RAM `EcoLegacy` devices without OOM while remaining resistant to GPU cracking.
- **Security Constraints:** Network-accessible listeners require authentication by default; passwords are never stored in plaintext and failed logins trigger per-IP/account exponential rate limiting.

### Behavioural Acceptance Criteria
- **Given** a fresh Corvette NVR installation with no users configured, **When** an unauthenticated request hits a protected API route, **Then** access is denied (`401 Unauthorized`) until the initial admin bootstrap is completed.
- **Given** repeated invalid password submissions for an account, **When** the failure threshold is exceeded, **Then** the auth service returns `429 Too Many Requests` and records an audit event.

---

## REQ-SEC-004: Passkeys, TOTP MFA, Hardened Sessions & Trusted Proxy Auth

- **Priority:** `P1`
- **Milestone:** `M4`
- **Labels:** `domain:security`, `security`, `compat:frigate`
- **Upstream Reference:** `frigate/api/auth.py` & `frigate/config/proxy.py`
- **Elastic Hardware Behaviour:** Stateless JWT/HMAC session verification adds negligible CPU overhead per request across all hardware tiers.
- **Security Constraints:** Cookies enforce `HttpOnly`, `Secure`, and `SameSite=Strict`; proxy header authentication is strictly gated to explicit CIDR allowlists to prevent header spoofing.

### Behavioural Acceptance Criteria
- **Given** a user enrolled with WebAuthn Passkey or TOTP MFA, **When** they authenticate with password only, **Then** a scoped pre-auth challenge is issued and full session cookies are granted only after MFA verification.
- **Given** a request arriving from an untrusted IP address with `X-Forwarded-User` set, **When** trusted proxy validation runs, **Then** the spoofed header is ignored and authentication is rejected.

---

## REQ-SEC-005: Secret Zeroisation & Automatic Credential Redaction

- **Priority:** `P0`
- **Milestone:** `M0`
- **Labels:** `domain:security`, `security`
- **Upstream Reference:** Corvette-specific hardening across `frigate/config/` & `frigate/log.py`
- **Elastic Hardware Behaviour:** Uses `zeroize::ZeroizeOnDrop` wrappers (`SecretValue`, `RedactedUrl`) with zero heap duplication when formatting logs or diagnostics.
- **Security Constraints:** Passwords, RTSP credentials, MQTT passwords, and GenAI API keys are redacted (`[REDACTED]` / `***`) in `Debug`, `Display`, structured logs, error messages, and non-admin API responses.

### Behavioural Acceptance Criteria
- **Given** an RTSP URL containing `rtsp://admin:s3cr3t@192.168.1.50:554/stream1`, **When** `RedactedUrl` is formatted via `Display` or `Debug`, **Then** the output renders `rtsp://***@192.168.1.50:554/stream1` and never contains `s3cr3t`.
- **Given** a `SecretValue` instance is dropped after use, **When** its destructor executes, **Then** the underlying credential bytes are zeroised in memory.

---

## REQ-SEC-006: Granular RBAC & Per-Camera Access Control Lists

- **Priority:** `P0`
- **Milestone:** `M3`
- **Labels:** `domain:security`, `security`, `compat:frigate`
- **Upstream Reference:** `frigate/api/auth.py` & `frigate/api/media_auth.py`
- **Elastic Hardware Behaviour:** Evaluates compiled role-permission bitsets in O(1) per HTTP/WebSocket request.
- **Security Constraints:** Enforces default-deny RBAC (`admin`, `viewer`, custom per-camera ACLs) across REST endpoints, live streams, snapshots, recordings, WebSocket topic subscriptions, and export downloads.

### Behavioural Acceptance Criteria
- **Given** a `viewer` user granted access only to `front_door`, **When** they request snapshots, recordings, or WebSocket updates for `back_yard`, **Then** the server returns `403 Forbidden` and filters out `back_yard` payloads.
- **Given** a non-admin user attempts to modify configuration, delete recordings, or trigger Media Sync, **When** the endpoint checks role permissions, **Then** the request is rejected with `403 Forbidden`.

---

## REQ-SEC-007: Zero-Shell-Execution, Path Confinement & Outbound SSRF Guard

- **Priority:** `P0`
- **Milestone:** `M1`
- **Labels:** `domain:security`, `security`
- **Upstream Reference:** Corvette-specific mitigation of Frigate `v0.18` `go2rtc exec` and `ffmpeg` flag risks
- **Elastic Hardware Behaviour:** Typed in-process APIs eliminate subprocess shell overhead on both legacy and high-end hosts.
- **Security Constraints:** Zero `sh -c` or arbitrary CLI argument pass-through; all media/config file paths are canonicalised within configured root directories; outbound ONVIF/GenAI/webhook URLs block link-local/metadata IPs unless explicitly permitted.

### Behavioural Acceptance Criteria
- **Given** a camera identifier or export filename containing `../` or path separators, **When** validated by `CameraId` or path-confinement helpers, **Then** the input is rejected before any filesystem operation occurs.
- **Given** an outbound GenAI or webhook URL targeting `169.254.169.254` or an unapproved internal metadata address, **When** the SSRF guard inspects the resolved IP, **Then** the outbound request is blocked and logged.

---

## REQ-SEC-008: Tamper-Evident Audit Log & Non-Root OS Sandboxing

- **Priority:** `P1`
- **Milestone:** `M4`
- **Labels:** `domain:security`, `security`, `compat:frigate`
- **Upstream Reference:** `docs/docs/configuration/non_root.md` & security hardening
- **Elastic Hardware Behaviour:** Supports running unprivileged on read-only container root filesystems with minimal memory overhead; applies Linux Landlock/seccomp filters where supported by the host kernel with graceful fallback on older kernels.
- **Security Constraints:** Security-relevant events (logins, MFA changes, config saves, export downloads, permission denials) are appended to a structured security audit log with monotonic timestamps and actor attribution.

### Behavioural Acceptance Criteria
- **Given** a Linux host with Landlock/seccomp enabled and a non-root UID, **When** `corvette-nvr` starts, **Then** it restricts filesystem write access strictly to configured media, config, and database directories.
- **Given** an admin updates configuration or downloads a forensic export, **When** the action completes, **Then** an immutable audit record containing actor, timestamp, action, and target resource is persisted.

---

## REQ-SEC-009: Property-Based & Fuzz Testing on Untrusted Inputs

- **Priority:** `P2`
- **Milestone:** `M4`
- **Labels:** `domain:security`, `security`
- **Upstream Reference:** Corvette-specific parser resilience suite
- **Elastic Hardware Behaviour:** Runs offline in developer/CI workflows without impacting production runtime footprint.
- **Security Constraints:** Exercises RTSP/RTP packet parsers, fMP4 box parsers, YAML config importers, and HTTP query parsers with `proptest` and `cargo-fuzz` to guarantee zero panics, zero integer overflows, and bounded allocations on malformed inputs.

### Behavioural Acceptance Criteria
- **Given** arbitrary byte sequences fed to the RTSP, fMP4, and YAML parser fuzz targets, **When** `proptest` or `cargo-fuzz` runs for the configured corpus, **Then** zero panics, arithmetic overflows, or unbounded allocations occur.
- **Given** a crafted deeply nested or oversized YAML payload, **When** `CorvetteConfig::from_yaml_str` parses it, **Then** it returns a structured `ConfigError` within bounded memory and time.
