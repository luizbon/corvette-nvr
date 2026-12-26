#!/usr/bin/env python3
"""Synchronise Corvette NVR Milestones, Labels, Epics, and Requirement Issues from docs/requirements/."""

from __future__ import annotations

import argparse
import json
import re
import subprocess
import sys
import time
from dataclasses import dataclass, field
from pathlib import Path

REPO = "luizbon/corvette-nvr"
GITHUB_BLOB_BASE = f"https://github.com/{REPO}/blob/main/docs/requirements"

MILESTONES: dict[str, str] = {
    "M0": "M0: Foundation, Security Baseline & Quality Harness",
    "M1": "M1: Core Native Media, Recording & Secure NVR MVP",
    "M2": "M2: Recording Playback, Camera Motion & Detection Engine",
    "M3": "M3: Events, Review, Notifications & Clip Export",
    "M4": "M4: Daily Reliability & Frigate Replacement",
    "M5": "M5: Camera Control (ONVIF, PTZ & Autotracking)",
    "M6": "M6: Lazy-Loaded AI Enrichments",
    "M7": "M7: Semantic Search, Vector Index & Multi-Provider GenAI / Chat",
    "M8": "M8: On-Demand Hardware, Streaming & Integration Extensions",
}

LABEL_SPECS: list[tuple[str, str, str]] = [
    ("type:epic", "5319E7", "DDD domain epic tracking child requirements"),
    ("type:requirement", "0E8A16", "Testable behavioural requirement (REQ-*)"),
    ("security", "B60205", "Zero-trust security, auth, sandboxing, or redaction"),
    ("performance", "FBCA04", "Throughput, latency, or memory-efficiency requirement"),
    ("compat:frigate", "1D76DB", "Upstream Frigate v0.18.4 feature or API parity"),
    ("compat:legacy-hw", "006B75", "Legacy CPU, low-RAM, or spinning-disk optimisation"),
    ("scale:high-end", "D93F0B", "High-end multi-GPU, NPU, or high-core scaling"),
    ("priority:P0", "B60205", "Critical path / foundational requirement"),
    ("priority:P1", "D93F0B", "High-priority core milestone requirement"),
    ("priority:P2", "FBCA04", "Standard feature parity requirement"),
    ("priority:P3", "C5DEF5", "Optional or specialised extension requirement"),
    ("domain:foundation", "BFDADC", "Workspace foundation, supervision & hardware probing"),
    ("domain:security", "F9D0C4", "Authentication, RBAC, TLS, redaction & sandboxing"),
    ("domain:config", "D4C5F9", "Configuration, Frigate importer, hot-reload & profiles"),
    ("domain:ingestion", "C2E0C6", "Native RTSP/RTP ingestion & adaptive decoding"),
    ("domain:streaming", "FEF2C0", "Zero-copy MSE, HLS, WebRTC, RTSP restream & Birdseye"),
    ("domain:motion", "BFD4F2", "Luma-SIMD motion, masks, zones & motion search"),
    ("domain:detection", "E99695", "Object detection engines & accelerator plugins"),
    ("domain:tracking", "F9D0C4", "Kalman/Norfair tracking, filters & Debug Replay"),
    ("domain:recording", "C5DEF5", "fMP4 recording, retention, snapshots, exports & cases"),
    ("domain:review", "D4C5F9", "Alerts, Detections & Review triage workflow"),
    ("domain:enrichments", "C2E0C6", "Audio, Whisper, Face, LPR, Bird & custom classification"),
    ("domain:genai", "5319E7", "Semantic search, sqlite-vec, GenAI & Agentic Chat"),
    ("domain:ptz", "006B75", "ONVIF discovery, PTZ controls & autotracking"),
    ("domain:integrations", "1D76DB", "Home Assistant MQTT, REST/WS, WebPush, HomeKit, Frigate+"),
    ("domain:ui", "0E8A16", "Observability, Prometheus & embedded React/TS PWA"),
]


@dataclass
class Requirement:
    req_id: str
    epic_id: str
    title: str
    priority: str
    milestone: str
    labels: list[str]
    upstream_reference: str
    elastic_hardware: str
    security_constraints: str
    acceptance_criteria: list[str]
    source_file: str


@dataclass
class Epic:
    epic_id: str
    title: str
    domain_label: str
    primary_milestone: str
    summary: str
    source_file: str
    requirements: list[Requirement] = field(default_factory=list)


def extract_field(block: str, key: str) -> str:
    prefix = f"- {key}"
    for line in block.splitlines():
        s = line.strip()
        if s.startswith(prefix):
            return s[len(prefix) :].strip().strip("`").strip()
    raise ValueError(f"Missing field {key}")


def parse_requirements_dir(req_dir: Path) -> list[Epic]:
    files = sorted(p for p in req_dir.glob("[0-9][0-9]-*.md") if p.is_file())
    epics: list[Epic] = []
    for path in files:
        text = path.read_text(encoding="utf-8")
        parts = text.split("\n## ")
        header = parts[0]
        first = header.splitlines()[0].strip()
        epic_id, epic_title = first.removeprefix("# ").split(": ", 1)
        epic = Epic(
            epic_id=epic_id.strip(),
            title=epic_title.strip(),
            domain_label=extract_field(header, "**Domain Label:**"),
            primary_milestone=extract_field(header, "**Primary Milestone:**"),
            summary=extract_field(header, "**Summary:**"),
            source_file=path.name,
        )
        for block in parts[1:]:
            req_first = block.splitlines()[0].strip()
            req_id, req_title = req_first.split(": ", 1)
            labels_raw = extract_field(block, "**Labels:**")
            labels = [lbl.strip().strip("`").strip() for lbl in labels_raw.split(",") if lbl.strip()]
            criteria = [
                ln.strip()[2:]
                for ln in block.splitlines()
                if ln.strip().startswith("- **Given**")
            ]
            epic.requirements.append(
                Requirement(
                    req_id=req_id.strip(),
                    epic_id=epic.epic_id,
                    title=req_title.strip(),
                    priority=extract_field(block, "**Priority:**"),
                    milestone=extract_field(block, "**Milestone:**"),
                    labels=labels,
                    upstream_reference=extract_field(block, "**Upstream Reference:**"),
                    elastic_hardware=extract_field(block, "**Elastic Hardware Behaviour:**"),
                    security_constraints=extract_field(block, "**Security Constraints:**"),
                    acceptance_criteria=criteria,
                    source_file=path.name,
                )
            )
        epics.append(epic)
    return epics


def gh_api(method: str, endpoint: str, payload: dict | None = None) -> dict | list:
    cmd = ["gh", "api", "--method", method, endpoint]
    if payload is not None:
        cmd.extend(["--input", "-"])
    stdin_data = json.dumps(payload) if payload is not None else None

    for wait_secs in (15, 30, 60, 0):
        res = subprocess.run(cmd, input=stdin_data, text=True, capture_output=True, check=False)
        if res.returncode == 0:
            return json.loads(res.stdout) if res.stdout.strip() else {}
        err_lower = res.stderr.lower()
        if wait_secs > 0 and ("403" in err_lower or "429" in err_lower or "rate limit" in err_lower):
            print(f"Rate limit encountered on {method} {endpoint}; backing off {wait_secs}s...", file=sys.stderr)
            time.sleep(wait_secs)
            continue
        raise RuntimeError(f"gh api {method} {endpoint} failed: {res.stderr.strip()}")
    raise RuntimeError(f"gh api {method} {endpoint} exhausted retries")


def ensure_milestones(apply: bool) -> dict[str, int]:
    existing_raw = subprocess.run(
        ["gh", "api", "--paginate", f"repos/{REPO}/milestones?state=all"],
        text=True,
        capture_output=True,
        check=True,
    ).stdout
    existing = {m["title"]: m["number"] for m in json.loads(existing_raw)}
    mapping: dict[str, int] = {}
    for code, title in MILESTONES.items():
        if title in existing:
            mapping[code] = existing[title]
        elif apply:
            created = gh_api("POST", f"repos/{REPO}/milestones", {"title": title, "state": "open"})
            mapping[code] = int(created["number"])
            print(f"Created milestone {title} (#{mapping[code]})")
        else:
            mapping[code] = -1
            print(f"[dry-run] Would create milestone: {title}")
    return mapping


def ensure_labels(apply: bool) -> None:
    for name, color, desc in LABEL_SPECS:
        if apply:
            subprocess.run(
                ["gh", "label", "create", name, "--repo", REPO, "--color", color, "--description", desc, "--force"],
                check=True,
                capture_output=True,
                text=True,
            )
        else:
            print(f"[dry-run] Would ensure label: {name}")


def fetch_existing_issues() -> dict[str, int]:
    res = subprocess.run(
        ["gh", "api", "--paginate", "--slurp", f"repos/{REPO}/issues?state=all&per_page=100"],
        text=True,
        capture_output=True,
        check=True,
    )
    pages = json.loads(res.stdout) if res.stdout.strip() else []
    indexed: dict[str, int] = {}
    prefix_re = re.compile(r"^\[((?:EPIC|REQ)-[A-Z0-9-]+)\]")
    for page in pages:
        for issue in page:
            if "pull_request" in issue:
                continue
            m = prefix_re.match(issue["title"])
            if m:
                indexed[m.group(1)] = int(issue["number"])
    return indexed


def format_epic_body(epic: Epic, child_numbers: list[tuple[Requirement, int]] | None = None) -> str:
    doc_url = f"{GITHUB_BLOB_BASE}/{epic.source_file}"
    lines = [
        f"## {epic.epic_id}: {epic.title}",
        "",
        f"**Summary:** {epic.summary}",
        "",
        f"- **Domain:** `{epic.domain_label}`",
        f"- **Primary Milestone:** `{epic.primary_milestone}`",
        f"- **Source Specification:** [`docs/requirements/{epic.source_file}`]({doc_url})",
    ]
    if child_numbers:
        lines.extend(["", "### Child Requirements", ""])
        for req, num in child_numbers:
            lines.append(f"- [ ] #{num} — **{req.req_id}**: {req.title} (`{req.milestone}`, `{req.priority}`)")
    return "\n".join(lines)


def format_req_body(req: Requirement, epic_issue_num: int) -> str:
    doc_url = f"{GITHUB_BLOB_BASE}/{req.source_file}"
    criteria_lines = "\n".join(f"- {c}" for c in req.acceptance_criteria)
    return "\n".join(
        [
            f"**Parent Epic:** #{epic_issue_num} (`{req.epic_id}`)",
            f"**Source Specification:** [`docs/requirements/{req.source_file}`]({doc_url})",
            "",
            f"- **Priority:** `{req.priority}`",
            f"- **Target Milestone:** `{req.milestone}`",
            f"- **Upstream Frigate Reference:** {req.upstream_reference}",
            f"- **Elastic Hardware Behaviour:** {req.elastic_hardware}",
            f"- **Security Constraints:** {req.security_constraints}",
            "",
            "### Behavioural Acceptance Criteria",
            criteria_lines,
            "",
            "### Verification",
            f"Tag unit, integration, or Playwright E2E tests with `@{req.req_id}` and verify with `just verify-requirements`.",
        ]
    )


def sync_backlog(apply: bool) -> int:
    root = Path(__file__).resolve().parent.parent
    epics = parse_requirements_dir(root / "docs" / "requirements")
    total_reqs = sum(len(e.requirements) for e in epics)
    print(f"Parsed {len(epics)} Epics and {total_reqs} Requirements from docs/requirements/")

    milestones = ensure_milestones(apply)
    ensure_labels(apply)
    existing = fetch_existing_issues() if apply else {}

    epic_issue_nums: dict[str, int] = {}
    for epic in epics:
        title = f"[{epic.epic_id}] {epic.title}"
        labels = ["type:epic", epic.domain_label]
        body = format_epic_body(epic)
        if epic.epic_id in existing:
            num = existing[epic.epic_id]
            epic_issue_nums[epic.epic_id] = num
            print(f"Exists {title} (#{num})")
        elif apply:
            created = gh_api(
                "POST",
                f"repos/{REPO}/issues",
                {"title": title, "body": body, "labels": labels, "milestone": milestones[epic.primary_milestone]},
            )
            num = int(created["number"])
            epic_issue_nums[epic.epic_id] = num
            print(f"Created {title} (#{num})")
            time.sleep(1.1)
        else:
            epic_issue_nums[epic.epic_id] = -1
            print(f"[dry-run] Would create {title} (milestone={epic.primary_milestone}, labels={labels})")

    epic_children: dict[str, list[tuple[Requirement, int]]] = {e.epic_id: [] for e in epics}
    for epic in epics:
        for req in epic.requirements:
            title = f"[{req.req_id}] {req.title}"
            labels = sorted(set(["type:requirement", f"priority:{req.priority}", *req.labels]))
            body = format_req_body(req, epic_issue_nums[epic.epic_id])
            if req.req_id in existing:
                num = existing[req.req_id]
                epic_children[epic.epic_id].append((req, num))
                print(f"Exists {title} (#{num})")
            elif apply:
                created = gh_api(
                    "POST",
                    f"repos/{REPO}/issues",
                    {"title": title, "body": body, "labels": labels, "milestone": milestones[req.milestone]},
                )
                num = int(created["number"])
                epic_children[epic.epic_id].append((req, num))
                print(f"Created {title} (#{num})")
                time.sleep(1.1)
            else:
                print(f"[dry-run] Would create {title} (milestone={req.milestone}, labels={labels})")

    if apply:
        for epic in epics:
            epic_num = epic_issue_nums[epic.epic_id]
            updated_body = format_epic_body(epic, epic_children[epic.epic_id])
            gh_api("PATCH", f"repos/{REPO}/issues/{epic_num}", {"body": updated_body})
            print(f"Updated Epic checklist on #{epic_num} ({epic.epic_id})")
            time.sleep(0.5)

    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    group = parser.add_mutually_exclusive_group()
    group.add_argument("--dry-run", action="store_true", help="Print planned GitHub API actions without mutating (default)")
    group.add_argument("--apply", action="store_true", help="Create/update Milestones, Labels, and Issues on GitHub")
    args = parser.parse_args()
    return sync_backlog(apply=args.apply)


if __name__ == "__main__":
    sys.exit(main())
