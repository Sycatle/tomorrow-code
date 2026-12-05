#!/usr/bin/env bash
# Critère T1.1 : chaque ligne de docs/internal/parity.md a une source, un équivalent et une tranche 1 à 7. Hors ligne, sans modèle.
. "$(dirname "$0")/lib.sh"
out=$(awk -F'|' '
/^## Hors périmètre/ { skip = 1 } /^## / && !/^## Hors périmètre/ { skip = 0 }
/^\|/ && NF >= 6 && !skip {
  st = $(NF-1); tr = $(NF-2); src = $3; eq = $4
  gsub(/^ +| +$/, "", st); gsub(/^ +| +$/, "", tr); gsub(/^ +| +$/, "", src); gsub(/^ +| +$/, "", eq)
  if (st == "Statut" || st ~ /^-+$/) next
  n++
  if (tr !~ /^[1-7]$/ || src == "" || eq == "") { bad++; print "ligne " NR " : " $2 }
}
END { print "TOTAL " n+0 " " bad+0 }' "$ROOT/docs/internal/parity.md")
read -r _ n bad <<<"$(echo "$out" | tail -1)"
[ "$n" -gt 0 ] || ko "aucune ligne lue"
[ "$bad" = 0 ] || { echo "$out" | head -20; ko "$bad lignes sans source, équivalent ou tranche sur $n"; }
ok "$n lignes, toutes avec source, équivalent et tranche"
