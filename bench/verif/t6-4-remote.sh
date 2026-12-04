#!/usr/bin/env bash
# Critère T6.4 : `tmrw remote add <hôte>` fait tourner le daemon distant sans copier de secret, tmrw s'y rattache par
# SSH et aucun port TCP n'est ouvert sur l'hôte. À lancer par l'utilisateur : TMRW_REMOTE=build-host bench/verif/t6-4-remote.sh
. "$(dirname "$0")/lib.sh"; need_bin
HOST=${TMRW_REMOTE:-}
[ -n "$HOST" ] || skip "hôte absent : relancer avec TMRW_REMOTE=<hôte ssh>"
ssh -o BatchMode=yes "$HOST" true 2>/dev/null || skip "ssh $HOST ne répond pas sans mot de passe"

secrets='~/.claude/.credentials.json ~/.local/share/tmrw/accounts.json ~/.config/tmrw/accounts.json'
before=$(ssh "$HOST" "ls -l $secrets 2>/dev/null; true")
"$TMRW" remote add "$HOST" >"$WORK/add.log" 2>&1 || ko "remote add en échec : $(tail -3 "$WORK/add.log")"
after=$(ssh "$HOST" "ls -l $secrets 2>/dev/null; true")
[ "$before" = "$after" ] || echo "NOTE   les fichiers d'identifiants de l'hôte ont changé : vérifier que c'est le login de l'hôte lui-même" >&2

ssh "$HOST" 'tmrw daemon status' >"$WORK/status.txt" 2>&1 || ko "le daemon distant ne répond pas : $(head -2 "$WORK/status.txt")"
"$TMRW" remote list >"$WORK/list.txt" 2>&1
grep -q "$HOST" "$WORK/list.txt" || ko "remote list ne montre pas $HOST : $(cat "$WORK/list.txt")"
ports=$(ssh "$HOST" "ss -ltnpH 2>/dev/null | grep -i tmrw | grep -v '127.0.0.1\|\[::1\]'; true")
[ -z "$ports" ] || ko "port TCP ouvert par tmrw sur $HOST : $ports"
ok "daemon distant sur $HOST, rattaché par SSH, aucun port public ouvert"
