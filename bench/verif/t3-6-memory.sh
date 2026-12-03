#!/usr/bin/env bash
# Critère T3.6 (mémoire bornée) : lit le journal de bench/perf.sh (T1.5) ; exige que t1-5-perf ait tourné.
. "$(dirname "$0")/lib.sh"
[ -f "$TMP/perf.status" ] || skip "lancer d'abord t1-5-perf.sh (TMRW_VERIF_HEAVY=1)"
[ "$(cat "$TMP/perf.status")" = 0 ] || ko "bench/perf.sh rouge : cible de mémoire par session dépassée ou régression"
ok "mémoire par session à 10 000 tours dans la cible (perf.log)"
