#!/usr/bin/env bash
# Performance guard: load bench, hot-path micro-benches, comparison with the committed baseline.
#
#   bench/perf.sh               check: exits non-zero on a missed target or a regression (default)
#   bench/perf.sh run           measure and print, compare nothing
#   bench/perf.sh baseline      measure and rewrite bench/baseline/perf.json
#
# Extra arguments go to `tmrw-perf <mode>`, e.g. `bench/perf.sh check --runs 5 --sessions 20`.
# Run it alone on the machine as far as possible: the load average is printed with the result.
set -euo pipefail
cd "$(dirname "$0")/.."

mode=${1:-check}
shift || true

cargo build --release -p tmrw -p tmrw-perf
exec cargo run --release -q -p tmrw-perf -- "$mode" "$@"
