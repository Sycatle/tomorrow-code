#!/usr/bin/env bash
# Critère T1.3 : options de `claude -p` acceptées. Partie hors ligne toujours ; partie flux JSON seulement avec TMRW_VERIF_LIVE=1.
. "$(dirname "$0")/lib.sh"; need_bin; need_jq
help=$("$TMRW" --help 2>&1)
for f in --output-format --input-format --resume --continue --allowedTools --disallowedTools --permission-mode --include-partial-messages --append-system-prompt --model --max-turns; do
  grep -q -- "$f" <<<"$help" || ko "option absente de --help : $f"
done
if [ "${TMRW_VERIF_LIVE:-}" = 1 ]; then
  cd "$WORK" && "$TMRW" -p "dis OK" --output-format stream-json --verbose --permission-mode plan >out.jsonl || ko "sortie non nulle"
  jq -e . out.jsonl >/dev/null || ko "ligne non JSON"
  [ "$(head -1 out.jsonl | jq -r '.type + "/" + (.subtype // "")')" = system/init ] || ko "première ligne ≠ system/init"
  [ "$(tail -1 out.jsonl | jq -r .type)" = result ] || ko "dernière ligne ≠ result"
  ok "options présentes, flux stream-json conforme ($(wc -l <out.jsonl) lignes)"
fi
ok "options présentes (flux non testé : TMRW_VERIF_LIVE=1 pour l'ajouter)"
