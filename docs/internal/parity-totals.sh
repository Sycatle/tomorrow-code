#!/usr/bin/env bash
# Totaux de docs/internal/parity.md, calculés sur les lignes des tables (hors section « Hors périmètre »).
# Une ligne à plusieurs sources compte pour chacune dans les totaux par source.
awk -F'|' '
/^## Hors périmètre/ { out = 1 } /^## / && !/^## Hors périmètre/ { out = 0 }
/^\|/ && NF >= 6 && !out {
  st = $(NF-1); tr = $(NF-2); src = $3
  gsub(/^ +| +$/, "", st); gsub(/^ +| +$/, "", tr)
  if (st == "Statut" || st ~ /^-+$/) next
  status[st]++
  if (st == "à faire") todo[tr]++
  if (st != "hors périmètre") { if (src ~ /CC/) cc++; if (src ~ /Codex/) cx++; if (src ~ /Fork/) fk++ }
}
END {
  printf "CC %d, Codex %d, Fork %d (lignes comptées par source)\n", cc, cx, fk
  printf "À faire par tranche :"; for (t = 1; t <= 7; t++) printf " T%d %d", t, todo[t]; print ""
  for (s in status) printf "%s : %d\n", s, status[s]
}' "$(dirname "$0")/parity.md"
