#!/usr/bin/env bash
# Pré-contrôle du critère T1.4 : le corpus du banc est lisible et le banc répond. Le rapport complet est un parcours main (build-host).
. "$(dirname "$0")/lib.sh"; need_bin; need_jq
c=$ROOT/bench/corpus.jsonl
n=$(wc -l <"$c"); [ "$n" -ge 30 ] || ko "corpus : $n tâches (< 30)"
jq -e 'select((.id and .repo and .parent and .reference and .statement and .oracle and .kind and .language and .size)|not)' "$c" >/dev/null && ko "tâche avec champ manquant"
"$TMRW" bench --help >/dev/null || ko "tmrw bench --help"
v=$(jq -s '[.[]|select(.validated)]|length' "$c")
ok "$n tâches, $v validées ; banc présent"
