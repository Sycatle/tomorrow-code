#!/usr/bin/env bash
# Critère T6.6 (déclaration) : une routine s'ajoute, se liste et se retire par un daemon jetable. Son déclenchement à l'heure se joue en main (modèle).
. "$(dirname "$0")/lib.sh"; need_bin; isolate
export XDG_RUNTIME_DIR; XDG_RUNTIME_DIR=$(mktemp -d /tmp/tmrwv.XXXXXX)
cleanup() { "$TMRW" daemon stop --any >/dev/null 2>&1; rm -rf "$XDG_RUNTIME_DIR"; }; trap cleanup EXIT
mkdir -p "$WORK/proj" && cd "$WORK/proj" && git init -q 2>/dev/null
"$TMRW" daemon run >"$WORK/daemon.log" 2>&1 &
for _ in $(seq 1 50); do "$TMRW" daemon status >/dev/null 2>&1 && break; sleep 0.2; done
"$TMRW" schedule add "0 9 * * 1-5" "routine de vérification" >"$WORK/add.txt" 2>&1 || ko "schedule add : $(head -1 "$WORK/add.txt")"
"$TMRW" schedule list 2>&1 | grep -q 'routine de vérification' || ko "routine absente de schedule list"
id=$("$TMRW" schedule list 2>&1 | awk '/routine de vérification/ {print $1; exit}')
"$TMRW" schedule rm "$id" >/dev/null 2>&1 || ko "schedule rm $id"
"$TMRW" schedule list 2>&1 | grep -q 'routine de vérification' && ko "routine encore listée"
ok "add, list, rm d'une routine"
