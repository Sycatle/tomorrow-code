#!/usr/bin/env bash
# Enregistre l'entrée des hooks que seule une session interactive de Claude Code déclenche (l.400 de
# docs/internal/parity.md), pour les fixtures de crates/tmrw-hooks/tests/fixtures/claude-real.
#
#   bench/verif/record-hooks.sh prepare <dossier>   prépare un projet jetable et dit quoi faire dans `claude`
#   bench/verif/record-hooks.sh collect <dossier>   anonymise et copie ce qui a été enregistré
set -eu
ROOT=$(cd "$(dirname "$0")/../.." && pwd)
FIXTURES=$ROOT/crates/tmrw-hooks/tests/fixtures/claude-real
EVENTS="PermissionRequest PermissionDenied Notification TaskCreated TaskCompleted WorktreeCreate WorktreeRemove FileChanged PreModelSwitch"

usage() { echo "usage : $0 prepare|collect <dossier>" >&2; exit 2; }
[ $# -eq 2 ] || usage
DIR=$(mkdir -p "$2" && cd "$2" && pwd)

case $1 in
prepare)
  mkdir -p "$DIR/proj/.claude" "$DIR/out"
  cd "$DIR/proj"
  [ -d .git ] || { git init -q && echo "# jetable" > README.md && git add README.md && git commit -qm init; }
  hooks=""
  for event in $EVENTS; do
    matcher='"*"'
    [ "$event" = FileChanged ] && matcher='"notes.txt"'
    entry="\"$event\": [{\"matcher\": $matcher, \"hooks\": [{\"type\": \"command\", \"command\": \"f=$DIR/out/$event.json; [ -e \\\"\$f\\\" ] || cat > \\\"\$f\\\"\"}]}]"
    hooks="${hooks:+$hooks, }$entry"
  done
  echo "{\"hooks\": {$hooks}}" > .claude/settings.json
  cat <<EOF
Projet prêt : $DIR/proj (hooks dans .claude/settings.json, sorties dans $DIR/out).

Dans un terminal : cd $DIR/proj && claude
Puis, dans la session :
  1. « lance la commande touch a.txt » et refuse la demande          -> PermissionRequest, PermissionDenied
  2. laisse la session attendre une réponse plus d'une minute        -> Notification
  3. « crée une tâche "essai" puis marque-la terminée »              -> TaskCreated, TaskCompleted
  4. « travaille dans un worktree nommé essai » puis quitte-le       -> WorktreeCreate, WorktreeRemove
     (le hook n'imprime pas de chemin : l'échec de création est attendu, l'entrée est enregistrée)
  5. dans un autre terminal : echo x >> $DIR/proj/notes.txt          -> FileChanged
  6. /model, choisis un autre modèle                                 -> PreModelSwitch
Quitte, puis : $0 collect $DIR
EOF
  ;;
collect)
  mkdir -p "$FIXTURES"
  found=0
  for event in $EVENTS; do
    src=$DIR/out/$event.json
    [ -s "$src" ] || { echo "absent : $event"; continue; }
    # Le premier objet JSON seul (un hook concurrent peut avoir écrit à la suite), chemins anonymisés.
    python3 -I - "$src" "$FIXTURES/$event.json" "$HOME" "$DIR" <<'PY'
import json, sys
src, dst, home, work = sys.argv[1:5]
text = open(src).read()
value, _ = json.JSONDecoder().raw_decode(text.lstrip())
# Ajouté par la session Claude Code qui a lancé `claude`, pas par le contrat des hooks.
value.pop("scratchpad_dir", None)
out = json.dumps(value).replace(work, "/home/user/work/rec").replace(home, "/home/user")
open(dst, "w").write(out + "\n")
PY
    echo "copié : $event"
    found=$((found + 1))
  done
  echo "$found fixture(s) dans $FIXTURES ; relire le diff avant de committer."
  ;;
*) usage ;;
esac
