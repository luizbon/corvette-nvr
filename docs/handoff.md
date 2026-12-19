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
gh pr list --state open --json number,title,author,headRefName,isDraft
gh issue list --state open --limit 100
gh release list --limit 5
gh run list --branch main --limit 3
```

- Preserve local edits. Check the current branch's PR, author, reviews, head,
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

## Last verified product checkpoint · after #169

- M1 recorder and Live shipped. M2 detection/tracking is in progress. The pilot
  runs **v0.1.2** alongside Frigate. [Alpha.9](https://github.com/luizbon/corvette-nvr/releases/tag/v0.2.0-alpha.9)
  was installed from the release, tested in isolation and **stopped**. Do not
  promote it or enable broad live detection. [#169](https://github.com/luizbon/corvette-nvr/pull/169)
  closed #167, not #37 or #51.
- **Next candidate: [#170](https://github.com/luizbon/corvette-nvr/issues/170)**.
  Start with a public 1080p/15 fps inter-frame decode-only regression; separate
  keyframes, references, queue evictions and intentional skips. Keep original
  recording independent. Check existing acceleration read-only (#37); do not
  assume an available GPU or substream. See [field measurements](https://github.com/luizbon/corvette-nvr/issues/167#issuecomment-7859798250).
  The fixture lost zero packets after inference was decoupled, but the relay
  still lost packets **without** inference at 0.5 CPU / 192 MiB. Require real
  inference without analysis loss before recommending use. Start at
  [analysis](../bins/corvette-nvr/src/analysis.rs), [decoder](../crates/corvette-media/src/decode.rs)
  and [stream tests](../bins/corvette-nvr/tests/serve/live.rs).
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
