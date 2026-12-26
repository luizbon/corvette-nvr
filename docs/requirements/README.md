# Corvette NVR — Requirements Specification & Schema

This directory is the **Single Source of Truth** for Corvette NVR's functional, performance, hardware-compatibility, and security requirements with upstream Frigate `v0.18.4` as a reference. Listing a requirement does not schedule it; the [roadmap](../roadmap.md) sets the order of work.

Both human reviewers and automated tooling (`corvette-nvr verify-requirements` and `scripts/sync_github_backlog.py`) parse these files directly.

---

## Deterministic Markdown Schema

Every domain file (`01-*.md` through `15-*.md`) follows this exact structure:

```markdown
# EPIC-NN: <Epic Title>

- **Domain Label:** `domain:<slug>`
- **Primary Milestone:** `M<X>`
- **Summary:** <1-2 sentence epic description>

---

## REQ-XXX-NNN: <Requirement Title>

- **Priority:** `P0` | `P1` | `P2` | `P3`
- **Milestone:** `M0` | `M1` | `M2` | `M3` | `M4` | `M5` | `M6` | `M7` | `M8`
- **Labels:** `domain:<slug>`, `<extra-labels...>`
- **Upstream Reference:** <Frigate v0.18.4 module/feature or Corvette-specific capability>
- **Elastic Hardware Behaviour:** <How it behaves on legacy low-power hardware vs high-end GPU/NPU hardware>
- **Security Constraints:** <Security invariants, redaction, authz, memory/FFI/input safety>

### Behavioural Acceptance Criteria
- **Given** <precondition>, **When** <action/stimulus>, **Then** <observable, testable outcome>.
- **Given** <edge/error/security precondition>, **When** <action>, **Then** <deterministic safe outcome>.
```

---

## Behavioural Test Traceability (`@REQ-*`)

Automated tests bind directly to requirements by including `@REQ-XXX-NNN` in a doc comment, line comment, or test description:

- **Rust unit/integration tests:** `// @REQ-FND-002` or `/// @REQ-SEC-005`
- **Playwright E2E tests:** `test('@REQ-UI-003 live dashboard renders camera stream', ...)`

Run the automated requirements validator and traceability audit at any time:

```bash
just verify-requirements
```
