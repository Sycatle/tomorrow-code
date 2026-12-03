#!/usr/bin/env bash
# Critère T1.5 : cibles de perf et régressions <= 5 % (bench/perf.sh). LOURD : machine au repos, un seul cargo à la fois.
. "$(dirname "$0")/lib.sh"; need_heavy
cd "$ROOT" && nice bench/perf.sh >"$TMP/perf.log" 2>&1; rc=$?
echo $rc >"$TMP/perf.status"
[ $rc = 0 ] && ok "bench/perf.sh vert (log : target/verif-tmp/perf.log)" || ko "bench/perf.sh code $rc (log : target/verif-tmp/perf.log)"
