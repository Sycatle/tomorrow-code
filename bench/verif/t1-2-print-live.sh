#!/usr/bin/env bash
# Critère T1.2 : `tmrw -p` répond sur stdout et sort 0. APPELLE LE MODÈLE (TMRW_VERIF_LIVE=1, login ou clé requis).
. "$(dirname "$0")/lib.sh"; need_live
cd "$WORK" && rm -rf repo && mkdir repo && cd repo && git init -q && printf 'fn main() { println!("hi"); }\n' > main.rs
out=$("$TMRW" -p "explique main.rs en une phrase"); rc=$?
[ "$rc" = 0 ] || ko "code de sortie $rc"
[ -n "$out" ] || ko "stdout vide"
ok "code 0, ${#out} caractères (le streaming se juge au parcours main T1.2)"
