# Release and field handoff

Follow [release policy](../AGENTS.md#release-and-real-world-validation).
A contributor checkout should work **without** operator access. Documentation
or workflow-only changes normally need no new binary: record that decision.
When a release or field trial is needed, it is part of delivery, not a separate
approval round. Missing credentials, an unverified build or an unhealthy pilot
are blockers, not permission to skip verification.

## Reconstruct a Linux amd64 release

1. Confirm the merged tree matches the tested tree. Find the push run with
   `gh run list --branch main --event push --commit SHA`, inspect its jobs and
   steps via `gh run view RUN`, and verify all passed for the exact commit.
   Check version, lockfile, existing tags, drafts and published releases. An
   interrupted release must be reconciled before retrying.
2. Build off-host in a fresh directory. For the last verified recipe, download
   the [alpha.9 native archive](https://github.com/luizbon/corvette-nvr/releases/tag/v0.2.0-alpha.9)
   and its manifest, verify as below **before** extraction, and inspect
   `BUILD.txt` and `Dockerfile.arm64-builder`. They describe an ARM64 builder
   targeting Linux x86-64. Use the **new** `git archive` export, revision and
   version labels. Refresh third-party notices for locked Rust, dashboard and
   model dependencies; do not copy stale notices or old binaries. No local
   configs, build caches, credentials or native-only CPU tuning in the export.
3. Check the extracted native binary and saved/reloaded Docker image with
   `version`, `hardware-info`, `motion-check` and `model-check` (marker model
   directory). Check the fallback without AVX2. Verify image architecture,
   revision, version, ID, model and notices. A marker test is not MobileNet or
   live-camera evidence. Record both archive hashes in `SHA256SUMS`.
4. Pin the manifest SHA-256 in an annotated tag at the verified merge commit.
   Upload both archives and manifest to a draft, verify asset digests, and
   include compatibility, limitations, installation and rollback instructions.
   Use prerelease and `--latest=false` for previews. After publication, download
   and verify again. Never replace published assets or move a tag.

## Verify a named release before use

Use a new empty download directory. Check the trusted annotated tag and its
peeled commit against the recorded release commit; compare the manifest hash
against the annotation, **not** a value from the download itself. Example
from a trusted clone for the previous preview (Linux; `shasum -a 256` on macOS):

```bash
set -euo pipefail
tag=v0.2.0-alpha.9
commit=7779707fce78d2f69a2b1c232f20de910aeaef69
test "$(git cat-file -t "$tag")" = tag
test "$(git rev-parse "$tag^{}")" = "$commit"
pin=$(git tag -l --format='%(contents)' "$tag" | awk '/^SHA256SUMS SHA-256: / {print $3}')
[[ $pin =~ ^[0-9a-f]{64}$ ]]
dir=$(mktemp -d)
gh release download "$tag" --dir "$dir"
cd "$dir"
printf '%s  SHA256SUMS\n' "$pin" | sha256sum -c -
sha256sum -c SHA256SUMS
```

Install from that named GitHub Release on the host, not a branch, working tree
or locally retagged image. Recheck the manifest, selected archive and image
identity there. Preserve the known-good image, config and state.

## Operator boundary

On the authorised workstation, operator-managed connection and playback
helpers live outside the checkout under `~/.config/corvette-nvr/`. See the
operator-only `handoff/README.md` there for the last trial recipes, if present.
They are historical references, not commands to execute blindly. Keep all
host addresses, credentials, certificates, camera identifiers, media, raw
logs and private helper contents out of commits, chat and GitHub. Never read
secret files into model context. Use existing approved helpers; do not search
for alternate hosts, change ACLs or install credentials on another machine.
Without access, leave an explicit field-validation gap on the issue.

- Start read-only. Compare stable and Frigate health, uptime/restarts, per-feed
  packet advancement and drops, authenticated playback, CPU and RSS before and
  after. Report aggregates only. Preserve origin privacy and feed exclusions.
- Preview with isolated config, credentials, storage and network, no public
  ports, bounded resources and guaranteed cleanup. For [#170](https://github.com/luizbon/corvette-nvr/issues/170)
  match the previous 0.5 CPU, 192 MiB, no swap, no recording, 1 detect sample/s.
  Run the public fixture before a single already-approved online relay.
- Stop the trial on regression or loss. Remove trial resources, verify stable
  playback again, and keep the release image for reproduction. If replacing
  a service, restore its matching image, config and data on failure. Link the
  sanitised results and remaining limitations from the PR and issue.

## Offline diagnostic continuity

For a network-disabled fixture run, check continuity by **feed identity**, not
by a constant count of online cameras. Apply this prospectively; never
reclassify a failed attempt. Keep the operator safeguards above.

1. Before launch, declare the required feeds from prior continuous observations,
   the complete inventory, playback probes and resource limits. Add every feed
   online in all three initial samples. Freeze this set before testing; never
   select survivors afterwards. Observe for at least 90 seconds before launch.
2. At every interval before, during and after, require the full inventory,
   healthy services without restarts, successful authenticated playback and
   resources within budget. Every required feed must remain online. For **all**
   feeds online at both ends of an interval, require increasing packet counters.
   Fail on any reported drop, even for an intermittent feed.
3. Record additional feeds joining and leaving separately. Those transitions
   alone are neither a continuity failure nor proof of privacy. Never suppress a
   stream, change exclusions or substitute an arrival for a missing required feed.
   On failure stop, clean up and verify recovery. Report the result separately
   from live qualification.

[Alpha.15 comparison](https://github.com/luizbon/corvette-nvr/issues/181#issuecomment-7899953163):
for like-for-like repeats use the same six required feeds as a minimum, four
playback probes, stable CPU below 5% per interval, stable RSS below 50,000,000
bytes and at most 110% of initial RSS. Keep the isolated preview at 0.5 CPU,
192 MiB and no swap. Record throttling, peak memory and OOM status separately.
