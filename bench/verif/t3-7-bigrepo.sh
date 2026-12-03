#!/usr/bin/env bash
# Critère T3.7 : dépôt de 100 000 fichiers, démarrage sans parcours complet. Crée ~100 000 fichiers vides sous target/verif-tmp (idempotent).
. "$(dirname "$0")/lib.sh"; need_bin; isolate
r=$TMP/bigrepo
if [ ! -f "$r/.done" ]; then
  rm -rf "$r"; mkdir -p "$r" && cd "$r" && git init -q
  seq 1 100000 | awk '{printf "d%d/f%d.txt\n", $1%1000, $1}' | xargs -n 1000 sh -c 'for f in "$@"; do mkdir -p "$(dirname "$f")"; : >"$f"; done' _
  touch .done
fi
cd "$r"
s=$(date +%s%N)
timeout 60 "$TMRW" debug startup >"$WORK/startup.txt" 2>&1 || ko "debug startup en échec ou > 60 s"
ms=$(( ($(date +%s%N) - s) / 1000000 ))
[ "$ms" -le 2000 ] || ko "démarrage ${ms} ms sur 100 000 fichiers (> 2000)"
ok "debug startup en ${ms} ms sur $(find "$r" -type f | wc -l) fichiers (saisie : parcours main T3.7)"
