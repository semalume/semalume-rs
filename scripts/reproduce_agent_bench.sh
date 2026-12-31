#!/bin/sh
# One-command reproduction for the agent code-intelligence benchmark.
# Usage: scripts/reproduce_agent_bench.sh [ARTIFACTS_DIR] [ITERATIONS]
set -eu
ROOT="$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)"
ARTIFACTS="${1:-$ROOT/../build/artifacts}"
ITERATIONS="${2:-25}"
cd "$ROOT"
cargo run --quiet --example agent_bench -- "$ARTIFACTS" "$ITERATIONS"
