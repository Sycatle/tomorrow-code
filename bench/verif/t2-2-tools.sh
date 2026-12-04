#!/usr/bin/env bash
# Critère T2.2 (noms des outils) : la liste d'outils du system/init contient les noms de Claude Code. APPELLE LE MODÈLE (TMRW_VERIF_LIVE=1). Les troncatures se jouent en main.
. "$(dirname "$0")/lib.sh"; need_live; need_jq
cd "$WORK" && "$TMRW" -p "dis OK" --output-format stream-json --verbose --permission-mode plan | head -1 >init.json
for t in Read Edit Write Bash Grep Glob Task WebFetch; do
  jq -e --arg t "$t" '.tools | index($t)' init.json >/dev/null || ko "outil absent : $t"
done
# Claude Code 2.1.330 remplace TodoWrite par TaskCreate et ses voisins ; l'un ou l'autre.
jq -e '.tools | (index("TodoWrite") or index("TaskCreate"))' init.json >/dev/null || ko "ni TodoWrite ni TaskCreate"
ok "outils de Claude Code présents dans system/init"
