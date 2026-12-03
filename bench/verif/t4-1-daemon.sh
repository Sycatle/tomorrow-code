#!/usr/bin/env bash
# Critère T4.1 (hors systemd) : un daemon transitoire démarre, répond sur son socket Unix, s'arrête. Dossiers XDG jetables ; le service systemd se joue en main.
. "$(dirname "$0")/lib.sh"; need_bin; isolate
export XDG_RUNTIME_DIR; XDG_RUNTIME_DIR=$(mktemp -d /tmp/tmrwv.XXXXXX)   # chemin court : limite de 108 octets des sockets
cleanup() { "$TMRW" daemon stop --any >/dev/null 2>&1; rm -rf "$XDG_RUNTIME_DIR"; }; trap cleanup EXIT
"$TMRW" daemon run >"$WORK/daemon.log" 2>&1 &
for _ in $(seq 1 50); do "$TMRW" daemon status >"$WORK/status.txt" 2>&1 && break; sleep 0.2; done
grep -qi 'pid' "$WORK/status.txt" || ko "daemon status sans pid : $(head -2 "$WORK/status.txt")"
"$TMRW" daemon stop --any >/dev/null 2>&1; sleep 1
"$TMRW" daemon status >/dev/null 2>&1 && ko "le daemon répond encore après stop"
trap 'rm -rf "$XDG_RUNTIME_DIR"' EXIT
ok "daemon transitoire : status avec pid puis arrêt propre"
