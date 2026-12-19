set shell := ["bash", "-euo", "pipefail", "-c"]

default:
    @just --list

# Show contributor policy, current priorities and local state without network access
handoff:
    @cat AGENTS.md
    @echo
    @cat docs/handoff.md
    @echo
    @echo "Local checkout (not live GitHub state):"
    @git --no-optional-locks status --short --branch
    @git log -1 --oneline

# Format check, strict clippy, unit/integration tests, supply-chain audit, requirements check, and CRAP gate
preflight:
    python3 -B -m unittest discover -s scripts -p test_mutation.py
    cargo fmt --all -- --check
    cargo clippy --workspace --all-targets --all-features -- -D warnings
    cargo nextest run --workspace --all-features
    cargo test --workspace --doc
    cargo deny check
    cargo run --quiet --bin corvette-nvr -- verify-requirements docs/requirements .
    just crap

# Compute Change Risk Anti-Patterns (CRAP <= 30.0 enforced for every function)
crap:
    python3 scripts/check_crap.py

# Mutate changed functions plus explicit consumers; retain dependent workspace tests.
[positional-arguments]
mutation *args:
    @python3 scripts/mutation.py "$@"

# Verify requirements specification and @REQ-* test traceability report
verify-requirements:
    cargo run --bin corvette-nvr -- verify-requirements docs/requirements .

# Release-only four-camera recording continuity and peak RSS regression gate.
recording-gate:
    cargo nextest run --locked --release -p corvette-nvr --test serve --run-ignored only --no-tests fail --no-capture -E 'test(=recording_gate::four_camera_recording_gate) | test(=recording_gate::four_camera_viewer_gate) | test(=enrichments::release_resident_weights_on_disable)'

# Repeat deterministic contracts after preflight has cached the locked dependencies.
parser-gate:
    CARGO_NET_OFFLINE=true cargo nextest run --locked --workspace --all-features --no-tests fail -E 'test(parser_contract_)'
