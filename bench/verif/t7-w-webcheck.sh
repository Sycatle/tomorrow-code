#!/usr/bin/env bash
# Critère W (client web) : `pnpm check` du client et types générés à jour. LOURD (TMRW_VERIF_HEAVY=1).
. "$(dirname "$0")/lib.sh"; need_heavy
cd "$ROOT" && pnpm -C web/app check >"$TMP/webcheck.log" 2>&1 || ko "pnpm -C web/app check (log : target/verif-tmp/webcheck.log)"
git diff --exit-code --quiet web/app/src/gen || ko "web/app/src/gen modifié : types générés périmés"
ok "pnpm check vert, types générés à jour"
