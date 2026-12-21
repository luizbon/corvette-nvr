# Corvette NVR contributor guide

Corvette NVR is a Rust 2024 workspace targeting a single NVR binary. Use the root
`Cargo.toml` for current workspace members. `docs/architecture.md` also describes
planned crates and features; check the code before assuming they exist.

## Start or resume here

This file is the shared policy for humans and coding agents. No particular model,
chat history, agent plugin or private scratch directory is required. Read the
[current handoff](docs/handoff.md) before choosing work. `just handoff` prints
both files and local Git state without contacting GitHub or the pilot. Check
GitHub separately before acting. Do not start product work on a setup-only request.

Keep decisions in the repo, PR and linked issues, not just in chat. Before
stopping mid-PR, leave a [resume note](docs/handoff.md#leaving-a-session).
When priorities or the deployed baseline change, update the handoff in the
next relevant PR. Keep harness-specific entry points as pointers, not forks.

## Where to work

- `bins/corvette-nvr/src/lib.rs` dispatches CLI commands through `run` with injectable
  output streams. Keep `main.rs` thin.
- `crates/corvette-domain` owns shared types and hardware tiers. Keep it free of I/O.
- `corvette-config` handles YAML, schema, secret interpolation and Frigate imports.
  `corvette-security` owns credential wrappers, admin verifiers, path confinement and SSRF policy.
- `corvette-api` owns loopback HTTPS, Rustls renewal, login limits and sessions.
  Register protected routes behind the existing session middleware.
- `corvette-runtime` handles host probing, runtime profiles and camera supervision.
- `corvette-media` handles RTSP ingest, packet distribution, probing and fMP4 muxing.
  `corvette-storage` owns pre-capture, recording, SQLite and retention.
- `corvette-tracking` owns motion, scheduling, regions and track state;
  `corvette-inference` owns model adapters and output decoding. The binary
  wires live analysis together. `web/` owns the dashboard and browser tests.
- `corvette-reqcheck` validates requirement documents, the matrix and test tags.

## Changing behaviour

1. Find the relevant acceptance criteria in `docs/requirements/`. When editing
   requirements, follow the Markdown schema in `docs/requirements/README.md` and
   keep `traceability-matrix.md` in sync with the requirement IDs.
2. Add or update a unit test or a crate-level integration test under `tests/`.
   Put the matching ID directly above the test (e.g. `// @REQ-REC-001`). Only tag
   behaviour the test asserts. The scanner checks IDs, not assertion coverage.
3. Run the affected crate's tests and `just verify-requirements` from the root.

## Implementation constraints

- Inherit workspace dependencies and lints. Avoid `unsafe`, `unwrap()` and `expect()`
  in production. Keep any test-only lint allowances local to the test.
- Use `SecretValue` and `RedactedUrl`. Never include credentials in errors, logs
  or debug output. Reuse the path and outbound-host guards for untrusted input.
  Do not execute shell commands or user-provided media CLI flags in the NVR.
- Share `Arc<EncodedPacket>` over bounded channels. Keep recording independent
  of slow consumers and avoid decoding or transcoding the recording stream.
- Preserve support for older CPUs: detect acceleration at runtime and keep a
  fallback that does not require AVX2.

## Checks

- `cargo test -p corvette-media` — focused example; substitute the affected package.
- `just preflight` — CI checks: formatting, Clippy with warnings denied, nextest,
  doctests, cargo-deny, requirements verification and the per-function CRAP ≤ 30 gate.
- `just crap` — run the coverage-based gate alone. `just mutation` runs the
  affected-path suite with `cargo-mutants` (preview: `just mutation --list`).

Preflight uses stable Rust with rustfmt, Clippy and `llvm-tools-preview`, plus
`just`, Python 3, `cargo-nextest`, `cargo-deny` and `cargo-llvm-cov`. See
`.github/workflows/ci.yml` for CI setup and `justfile` for exact commands.
Before all-feature checks (including mutation), set `ORT_DYLIB_PATH` as in
[developer setup](README.md#quickstart-developer-commands). Only the test setup
downloads a pinned CPU library; the tests and NVR must not fetch models or runtimes.

## Uncle Bob mode (UB-mode)

Use Uncle Bob's engineering principles and gate logic only. Do not install,
invoke or require UB-mode tools. Use the repository's own checks to collect
verification evidence; the commands above are project tooling, not UB-mode.

- Work in small red–green–refactor steps: write a failing behavioural test,
  make it pass with the simplest change, then improve the design with tests green.
- Give functions one responsibility and intention-revealing names. Keep policy
  separate from I/O. Prefer simple code over speculative abstractions.
- Remove duplicated decisions and rules, not just similar-looking lines. Keep
  independent behaviours separate when they change for different reasons.

## Required GitHub PR workflow

Work on **one PR at a time**. Do not start the next PR until the current one
has passed every gate and GitHub confirms it was merged.

Check external contributions **once per UTC day during active work**, not on
every prompt or handoff. Use the [daily contributor check](docs/handoff.md#daily-contributor-check)
to share the last successful scan across harnesses. This does not limit checks
on the active PR or an explicit request to review a specific contribution.
Inspect fork changes before authorising CI; that approval is not a merge review.
Apply the same exact-head gates to outside contributions.

1. Start a focused branch from up-to-date `main`. Identify the GitHub issues,
   requirement IDs and acceptance criteria in scope. Track the PR number/link,
   issue numbers, gate results and merge status in `docs/implementation-plan.md`.
2. Run focused tests and the repository preflight. Verify these three outcomes
   on the exact commit proposed for merge and record evidence for each:
   - **CRAP:** every function scores ≤ 30. Reduce branching or test uncovered
     behaviour rather than suppressing the score.
   - **Mutation:** mutate only affected code paths, not the full workspace.
     Fetch `origin/main`, preview the selection, and run `just mutation` on the
     clean PR head. It selects whole functions intersecting the PR diff from
     the merge base (including internal deletions) and changed top-level
     operators. Keep dependent workspace tests enabled for each mutant.
     Review indirect effects (shared types, constants, flags, dependencies,
     tests and deleted functions); explicitly add affected consumers with
     `just mutation path.rs::Type::method` or a relevant file. This is not
     automatic call-graph analysis. Record base, head, extras and counts in
     the PR. An empty selection is not a pass; document N/A only if there is
     no mutable behaviour. **Zero survivors and zero timeouts** remain required.
     Strengthen assertions for survivors; never narrow scope to omit failures.
   - **Deduplication:** compare the diff with the base branch and existing code.
     Resolve new duplication of the same business rule or algorithm. Document
     what was reviewed and why any similar code represents distinct behaviour.
3. Push the branch to GitHub and open a PR targeting `main`. Use the
   [PR template](.github/pull_request_template.md) even with `gh`. In the PR body,
   map each issue to its acceptance tests. Use `Closes #N` only for fully
   resolved issues; use `Refs #N` for partial work or follow-ups to closed
   issues. Record remaining work and link the PR from the relevant issues.
4. Watch GitHub CI with `gh pr checks <number> --watch`. Verify all required
   checks passed on the latest head SHA. Green preflight alone is insufficient:
   for any gate not covered by CI, run it locally on that SHA and attach the
   results to the PR. A missing, skipped, cancelled or timed-out gate is not a
   pass. Fix failures on the same branch, push and recheck the new head. Never
   bypass protections or weaken a gate to get a green build.
5. Once CI, all three gates and required reviews pass, merge the tested head
   (`gh pr merge <number> --squash --match-head-commit <sha>`). Confirm the PR
   is `MERGED`, verify issue closures and record the merge commit and outstanding
   issues. Sync local `main` before starting the next PR. If blocked, report
   the PR, affected issues and blocker, and stop rather than moving ahead.

### Stable patch backports

Keep new development on `main`. When `main` contains unreleased work, backport
**only a fix already merged and verified on main** via a separate PR targeting
`release/X.Y` from the latest verified stable tag on that line. Never merge the
preview tree into a stable line. Link the original PR and issue, keep the
regression tests, bump only the patch version and review the entire tag diff.

Apply every PR and release gate above and below, substituting the maintenance
branch for `main` as base, merge target and post-merge CI ref. Include the
maintenance push trigger in the first patch if the old tag lacks it. Fetch
that branch and use `just mutation --base origin/release/X.Y` for preview
(add `--list`) and execution with reviewed indirect paths. If the stable tag
predates the selector, run `scripts/mutation.py` from verified main against
the patch checkout with the same arguments. Sync main again after delivery.

## Release and real-world validation

Treat publication and real-host testing as part of delivery, **without asking
for separate permission**. Decide at each merge before moving to the next PR.
Release meaningful milestones and fixes, not every PR. Use a prerelease for
unfinished features that need field validation. Reuse a verified release when
it already contains the change. Record the decision in the PR or linked issue.

Use the [delivery runbook](docs/delivery.md) for the release and operator handoff.

1. Gate the workspace version and lockfile in the PR. Wait for green CI on the
   exact merged `main` commit. Build off-host from a clean export, smoke-test
   the Linux amd64 native and Docker archives, and include notices and checksums.
   Pin the digest of `SHA256SUMS` in an annotated version tag. Verify draft
   assets before publishing on GitHub with compatibility and rollback notes.
   Never move a published tag or replace its assets.
2. Install **from the named GitHub Release** on the Frigate host. Verify the
   manifest against the tag, the archive against the manifest, and the build
   identity before use. Test previews side by side with isolated state and
   bounded resources. Keep the stable pilot pinned during preview tests and
   uninterrupted baselines. Preserve a known-good image and config for rollback.
3. Exercise the affected behaviour on the old hardware. Start read-only; never
   alter Frigate, camera privacy switches or feed exclusions. Compare health,
   restarts, stream continuity, authenticated playback and resource usage before
   and after. Stop the trial or roll back on regressions. Keep secrets, camera
   identifiers and footage out of logs and GitHub. Attach sanitised results,
   version and limitations to the PR or issue. Distinguish fixture tests from
   real device evidence; track missing access or hardware as an explicit gap.
