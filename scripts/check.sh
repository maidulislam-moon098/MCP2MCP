#!/bin/sh
# Local verification sequence matching CI: format, clippy, unit tests, desktop check/tests, and Python e2e.
# Pass --quick to skip the multi-daemon Python e2e suites.
set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
cd "$root"

export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$root/target}"

quick=0
if [ "${1:-}" = "--quick" ]; then
    quick=1
    shift
fi

echo "==> cargo fmt --check"
cargo fmt --check
cargo fmt --manifest-path desktop/src-tauri/Cargo.toml --check

echo "==> cargo clippy"
cargo clippy --locked --all-targets -- -D warnings
cargo check --locked --manifest-path desktop/src-tauri/Cargo.toml
cargo clippy --locked --manifest-path desktop/src-tauri/Cargo.toml --all-targets -- -D warnings

echo "==> cargo test"
cargo test --locked
cargo test --locked --manifest-path desktop/src-tauri/Cargo.toml

echo "==> python3 tests/install_test.py"
python3 tests/install_test.py

if [ "$quick" = 0 ]; then
    echo "==> cargo build"
    cargo build --locked
    echo "==> scripts/run-e2e.sh"
    sh "$root/scripts/run-e2e.sh" "$@"
fi
