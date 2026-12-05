#!/usr/bin/env bash
# Lance tous les scripts automatiques et imprime un tableau critère / vert / rouge (docs/internal/verification.md).
# Variables : TMRW (binaire), TMRW_VERIF_LIVE=1 (appels au modèle), TMRW_VERIF_HEAVY=1 (compilation, suites, banc).
# Arguments : un motif de nom (ex. `run.sh t2-`) pour restreindre.
cd "$(dirname "$0")" || exit 2
ROOT=$(cd ../.. && pwd); mkdir -p "$ROOT/target/verif-tmp"
rm -f "$ROOT"/target/verif-tmp/nt-*.status "$ROOT"/target/verif-tmp/perf.status
printf '%-34s %-6s %-6s %-7s %s\n' critere vert rouge ignore bilan
v=0; r=0; i=0
# t1-5-perf passe avant ses lecteurs (t3-6, t4-7) : l'ordre alphabétique de t1 à t4 convient.
for s in t*"${1:-}"*.sh; do
  [ -f "$s" ] || continue
  timeout "${TMRW_VERIF_TIMEOUT:-1800}" bash "$s" >"$ROOT/target/verif-tmp/run.out" 2>&1; rc=$?
  line=$(tail -1 "$ROOT/target/verif-tmp/run.out")
  n=${s%.sh}
  case $rc in
    0)  v=$((v+1)); printf '%-34s %-6s %-6s %-7s %s\n' "$n" x . . "${line#*: }" ;;
    77) i=$((i+1)); printf '%-34s %-6s %-6s %-7s %s\n' "$n" . . x "${line#*: }" ;;
    *)  r=$((r+1)); printf '%-34s %-6s %-6s %-7s %s\n' "$n" . x . "${line#*: }" ;;
  esac
done
echo "total : $v vert, $r rouge, $i ignoré"
[ "$r" = 0 ]
