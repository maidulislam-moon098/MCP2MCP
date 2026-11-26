#!/bin/sh
# Run the deterministic Python integration and installer suites against target/debug/fabric.
# Uses fixture agents and temporary directories only; never makes paid model calls.
set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
cd "$root"

export FABRIC_TEST_A2A=1
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$root/target}"

if [ ! -x "$CARGO_TARGET_DIR/debug/fabric" ]; then
    cargo build --locked
fi

if [ "$#" -gt 0 ]; then
    for suite in "$@"; do
        echo "==> $suite"
        python3 "$suite"
    done
    exit 0
fi

for suite in \
    tests/install_test.py \
    tests/setup_cli_e2e.py \
    tests/e2e.py \
    tests/a2a_e2e.py \
    tests/pairing_e2e.py \
    tests/collaboration_e2e.py \
    tests/terminals_e2e.py \
    tests/full_e2e.py
do
    if [ -f "$suite" ]; then
        echo "==> $suite"
        python3 "$suite"
    fi
done
