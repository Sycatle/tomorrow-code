#!/usr/bin/env bash
# Critère T7.2 : le schéma OpenAPI servi (`tmrw api openapi`) est celui du SDK (sdk/openapi.json). Hors ligne, sans modèle.
. "$(dirname "$0")/lib.sh"; need_bin; need_jq
"$TMRW" api openapi | jq -S . >"$WORK/live.json" || ko "tmrw api openapi"
jq -S . "$ROOT/sdk/openapi.json" >"$WORK/committed.json"
cmp -s "$WORK/live.json" "$WORK/committed.json" || ko "sdk/openapi.json périmé : régénérer avec tmrw api openapi"
ok "sdk/openapi.json à jour ($(jq '.paths|length' "$WORK/live.json") chemins)"
