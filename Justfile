set shell := ["bash", "-euo", "pipefail", "-c"]

default: presubmit

fmt:
    cargo fmt --all

fmt-check:
    cargo fmt --all -- --check

clippy:
    cargo clippy --workspace --all-targets -- -D warnings

test:
    cargo test --workspace

presubmit: fmt-check clippy test

run-nested:
    cargo run --bin leaf -- --config crates/leaf-config/tests/fixtures/daily-driver.kdl | tee leaf.log