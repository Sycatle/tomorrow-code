#!/usr/bin/env bash
# Critère T2.15 : `tmrw doctor prompt` signale sans rien écrire. APPELLE LE MODÈLE (TMRW_VERIF_LIVE=1).
. "$(dirname "$0")/lib.sh"; need_live
d=$WORK/proj; rm -rf "$d"; mkdir -p "$d"; cd "$d" && git init -q
{ echo "# Règles"; echo "Toujours répondre en français."; echo "Ne réponds jamais en français, uniquement en anglais."; for i in $(seq 1 250); do echo "Ligne de remplissage $i."; done; } >CLAUDE.md
before=$(find . -path ./.git -prune -o -type f -exec md5sum {} + | sort | md5sum)
out=$("$TMRW" doctor prompt CLAUDE.md 2>&1) || ko "doctor prompt a échoué"
after=$(find . -path ./.git -prune -o -type f -exec md5sum {} + | sort | md5sum)
[ "$before" = "$after" ] || ko "des fichiers ont changé"
grep -Eqi 'contradic|200|lignes|lines' <<<"$out" || ko "ni contradiction ni taille signalées"
ok "contradiction ou taille signalée, rien d'écrit"
