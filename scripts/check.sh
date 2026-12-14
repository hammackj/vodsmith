#!/usr/bin/env bash
# Definition of done for every ticket: format, lints and tests.
set -euo pipefail
cd "$(dirname "$0")/.."
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
