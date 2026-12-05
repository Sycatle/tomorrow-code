# shellcheck shell=bash
# Bibliothèque commune des scripts de vérification (docs/internal/verification.md).
# Code de sortie : 0 vert, 1 rouge, 77 ignoré (prérequis absent).
set -u
ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
TMRW=${TMRW:-$ROOT/target/debug/tmrw}
ID=$(basename "${0%.sh}")
TMP=$ROOT/target/verif-tmp
WORK=$TMP/$ID
mkdir -p "$WORK"

ok() { echo "VERT   $ID : $*"; exit 0; }
ko() { echo "ROUGE  $ID : $*"; exit 1; }
skip() { echo "IGNORE $ID : $*"; exit 77; }

need_bin() { [ -x "$TMRW" ] || skip "binaire absent ($TMRW) : cargo build -p tmrw"; }
need_live() { [ "${TMRW_VERIF_LIVE:-}" = 1 ] || skip "appelle le modèle : relancer avec TMRW_VERIF_LIVE=1"; need_bin; }
need_heavy() { [ "${TMRW_VERIF_HEAVY:-}" = 1 ] || skip "compilation ou banc lourd : relancer avec TMRW_VERIF_HEAVY=1 (machine libre)"; }
need_jq() { command -v jq >/dev/null || skip "jq absent"; }

# Environnement isolé : config, données, état et runtime sous $WORK, sans toucher au vrai HOME.
isolate() {
  export HOME=$WORK/home XDG_CONFIG_HOME=$WORK/home/.config XDG_DATA_HOME=$WORK/home/.local/share
  export XDG_STATE_HOME=$WORK/home/.local/state XDG_CACHE_HOME=$WORK/home/.cache
  mkdir -p "$HOME" "$XDG_CONFIG_HOME" "$XDG_DATA_HOME" "$XDG_STATE_HOME" "$XDG_CACHE_HOME"
}

# nt <args de cargo nextest run> : lance une suite, mémorisée le temps d'une campagne (run.sh vide le cache).
nt() {
  need_heavy
  local key; key=$(printf '%s' "$*" | md5sum | cut -c1-12)
  local st=$TMP/nt-$key.status
  if [ ! -f "$st" ]; then
    (cd "$ROOT" && nice cargo nextest run "$@" --no-fail-fast) >"$TMP/nt-$key.log" 2>&1
    echo $? >"$st"
  fi
  if [ "$(cat "$st")" = 0 ]; then ok "cargo nextest run $* (log : target/verif-tmp/nt-$key.log)"
  else ko "cargo nextest run $* en échec (log : target/verif-tmp/nt-$key.log)"; fi
}
