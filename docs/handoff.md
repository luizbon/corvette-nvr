# Corvette NVR handoff

Use [AGENTS.md](../AGENTS.md) for policy. For a new assistant that does not
read repo instructions automatically, paste this:

> Read AGENTS.md and docs/handoff.md. Inspect Git and GitHub before editing.
> Resume the current PR if assigned; otherwise identify the next issue and
> its acceptance test. Report pending gates and blockers. Wait for my task.

OpenCode and other AGENTS.md readers use the root file. Claude Code and Gemini
CLI import it; Copilot has a pointer. With any other tool, attach both files
or run `just handoff` in a trusted checkout. Never send operator files or raw
pilot output to a model. No provider settings or API keys belong in this repo.

## Reconstruct state first

From the repository root, inspect without changing branches or deployments:

```sh
git status -sb
git log -3 --oneline
gh issue list --state open --limit 100
gh release list --limit 5
gh run list --branch main --limit 3
```

- Preserve local edits. For the active PR, check author, reviews, head,
  checks and last evidence comment (`gh pr view NUMBER --comments` and
  `gh pr checks NUMBER`). Do not assume another contributor's PR is yours.
  Coordinate overlapping work. Never reset a dirty checkout to make a gate pass.
- If already merged, check the merge SHA, issue state, post-merge CI and release
  decision **before** starting another PR. A release listing is not installation
  evidence. Do not publish twice. If GitHub is unavailable, local investigation
  is still possible; report what cannot be verified.
- Prefer the current user request, verified repository state and newer linked
  evidence over the dated planning snapshots. The [ledger](implementation-plan.md)
  records delivered work; the [M2 plan](m2-implementation-plan.md) proposes
  review boundaries, not GitHub PR numbers. Check the actual implementation.

### Daily contributor check

On the first session of the UTC day, check for outside submissions. On resume,
use the guard below instead of listing PRs unconditionally. It stores only the
last successful scan date in local Git config, shared by worktrees of this
clone. No scheduled job, background polling or committed state is needed.

```sh
today=$(date -u +%F)
if [ "$(git config --local --get corvette.externalReviewDay || :)" != "$today" ]; then
  gh pr list --state open --limit 100 --json number,title,author,headRefName,headRefOid,isDraft &&
    git config --local corvette.externalReviewDay "$today"
fi
```

Review new or changed external heads against their issues and prior feedback.
Coordinate conflicts without modifying the contributor's branch. Track review
outcomes on GitHub; keep watching the active implementation PR independently.

## Current product checkpoint · #191 draft and live snapshot capture

- PR #207 merged at `c9976462bdb30d5188f7b332048ec0259c7332b9`; #60 is closed.
  PR #206 merged at `24defabb1715524935bc8ccecd061faac74d0e65`; #192 is closed.
  The separate RTSP issue #184 was resolved by #196. See the PRs and issues for
  actual merge, release and isolated validation status. Do not infer live
  qualification (#170), multi-camera throughput (#193), or cross-stream
  retention (#191) from a synthetic lifecycle fixture.
- The #191 draft implements independent record/detect URL alignment with
  admission generations and checked absolute intervals. It is not deployed;
  field comparison and release validation remain separate.
- [#65](https://github.com/luizbon/corvette-nvr/issues/65): PR #208 merged the
  clean WebP library at `6240123`. The follow-up on `feature/65-live-capture`
  wires it into `serve` with a shared memory budget, original-admission checks,
  an index and expiry. See [clean snapshots](../README.md#clean-snapshots).
  Next: the authorised, bounded JPEG route with `X-Frame-Time`. Keep it closed
  until camera grants and rendering limits are enforced. Refresh notices for the
  WebP codec and its transitive dependencies before the next release.
- [Alpha.20 on the old host](https://github.com/luizbon/corvette-nvr/issues/60#issuecomment-8079363160)
  closed #60 with an isolated public fixture. It did not qualify real feeds.
- M1 recorder and Live shipped. M2 detection/tracking is in progress. The pilot
  runs **v0.1.4** alongside Frigate. [#198](https://github.com/luizbon/corvette-nvr/issues/198)
  closed after the isolated alpha.19 trial and stable #201 backport of #200.
  See the final issue comment for deployment evidence and rollback.
- [#191](https://github.com/luizbon/corvette-nvr/issues/191) targets activity
  retention. @cjdell has the [independent-input follow-up](https://github.com/luizbon/corvette-nvr/issues/191#issuecomment-8079275452);
  do not start it in parallel. Verify [shared inputs](../README.md#activity-retention-on-shared-streams)
  separately from independent detect clocks. Do not raise the live retention
  policy, enable pilot analysis or force a live reaper for a comparison.
- Alpha.14 confirmed H.264 VA-API on the
  fixture but no usable HEVC decode entrypoint for the tested relay (#178).
- [Alpha.16 field evidence](https://github.com/luizbon/corvette-nvr/issues/186#issuecomment-7901935747)
  closed #186. The old host selected AVX2; six 512×19 matrix evaluations
  consumed 22.84% of warm graph time. [#189](https://github.com/luizbon/corvette-nvr/issues/189)
  tracks the [offline layout experiment](../README.md#offline-spatial-layout-experiment-189).
  Check the issue for alpha.17 validation before repeating any trial. Use the
  [field protocol](delivery.md#offline-diagnostic-continuity); no relay needed.
  Do not enable pilot detection or close #170 from offline evidence; it needs
  sustained real motion and loss-free analysis.
- Home Assistant is deferred. Keep the [separate MQTT integration](home-assistant.md)
  selective and opt-in; no HA-wide inventory/event forwarding or broker changes.
  In [advisory mode](../README.md#origin-controlled-streaming-pilot), the
  origin controls stream availability. A cut alone means **down**, not private.
  Explicit hints can remove/restore an unavailable tile but must not suppress
  an available stream. Preserve strict mode, local holds and access checks.

## Run the same checks in any harness

Use Bash, Git, authenticated `gh`, Python 3, `just`, stable Rust with rustfmt,
Clippy and `llvm-tools-preview`, cargo-nextest, cargo-deny, cargo-llvm-cov and
cargo-mutants (tested with 27.1). See [CI](../.github/workflows/ci.yml) for Linux
setup and Node 24 dashboard steps. Use the [developer commands](../README.md#quickstart-developer-commands)
to provision the pinned test library. Export `ORT_DYLIB_PATH` in **each** gate
shell; tool calls may not share environment. Never commit a machine path.

Follow the [one-PR workflow](../AGENTS.md#required-github-pr-workflow). On the
clean, committed candidate, after focused tests, use the repo's actual recipes:

```bash
set -euo pipefail
test -z "$(git status --porcelain)"
git fetch origin main
head=$(git rev-parse HEAD)
base=$(git merge-base origin/main "$head")
printf 'merge base %s, head %s\n' "$base" "$head"
git diff --stat "$base" "$head"
git diff --check "$base" "$head"
# On a supported development host, if the pinned test library isn't set yet:
if [[ -z ${ORT_DYLIB_PATH:-} ]]; then
  ORT_DYLIB_PATH=$(python3 scripts/ort-test-runtime.py)
fi
export ORT_DYLIB_PATH
just preflight
just mutation --list
```

Review the **full diff**, including deleted code and indirect consumers. Repeat
`just mutation --list` with the reviewed extra selectors, then `just mutation`
with those same selectors. An empty selection exits nonzero by design; see the
policy for non-code N/A. Review duplication manually. Recheck clean state and
SHAs, record results using the [PR template](../.github/pull_request_template.md),
and watch CI. GitHub CI does **not** run local mutation or manual deduplication.
A green badge alone cannot authorise a merge. Follow the maintenance-branch
instructions instead for backports.

## Leaving a session

Post a sanitised checkpoint on the active PR (or issue if no PR yet). Include
issue IDs, branch, base/head SHAs, what changed, exact tests and gate results,
CI links, remaining checks, deployment/rollback state and next action. State
which changes are local only. Never claim a running job passed. Revalidate
from GitHub and rerun stale or missing gates after switching harnesses. Use
[delivery](delivery.md) for publication and hardware evidence.
