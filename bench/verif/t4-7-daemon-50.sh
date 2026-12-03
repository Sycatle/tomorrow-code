#!/usr/bin/env bash
# Critère T4.7 : 50 sessions dans le daemon, coût par session face à 10 Mo. Lit le journal de bench/perf.sh ; exige t1-5-perf.
. "$(dirname "$0")/lib.sh"
[ -f "$TMP/perf.status" ] || skip "lancer d'abord t1-5-perf.sh (TMRW_VERIF_HEAVY=1)"
grep -qi 'daemon' "$TMP/perf.log" || ko "perf.log ne mentionne pas la mesure du daemon"
[ "$(cat "$TMP/perf.status")" = 0 ] || ko "bench/perf.sh rouge"
ok "mesure du daemon présente et dans la cible"
