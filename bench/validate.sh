#!/usr/bin/env bash
# Valide les tâches de bench/corpus.jsonl.
#
#   bench/validate.sh <id|--all> [--update]
#
# Pour chaque tâche : checkout du parent, application des seuls fichiers de TEST du commit
# de référence, `setup`, puis `oracle` (doit ÉCHOUER) ; checkout de la référence, `setup`,
# `oracle` (doit RÉUSSIR, et chaque test de `tests` doit apparaître dans la sortie).
# `--update` réécrit le champ `validated` du manifeste selon le résultat.
#
# Variables : BENCH_WORKSPACE (clones locaux, défaut ~/Workspace), BENCH_TIMEOUT (secondes
# par commande, défaut 1800), BENCH_VERBOSE (non vide : affiche la sortie de l'oracle sur le
# parent, pour vérifier que l'échec vient bien des tests et non de l'environnement).
set -uo pipefail

here=$(cd "$(dirname "$0")" && pwd)
corpus=$here/corpus.jsonl
workspace=${BENCH_WORKSPACE:-$HOME/Workspace}
limit=${BENCH_TIMEOUT:-1800}
export CI=1

target=${1:-}
update=false
[ "${2:-}" = "--update" ] && update=true
if [ -z "$target" ]; then
  echo "usage: bench/validate.sh <id|--all> [--update]" >&2
  exit 2
fi

ts_tests='(^|/)(__tests__|tests?)/|\.(test|spec)\.[cm]?[jt]sx?$'
rust_tests='(^|/)tests?/|(^|/)tests?\.rs$|_tests?\.rs$'

# Le dépôt `sycode-v1` local a pour remote `private-repo`.
local_clone() {
  local name
  name=$(basename "$1" .git)
  [ "$name" = "private-repo" ] && name=sycode-v1
  local dir=$workspace/$name
  [ -d "$dir/.git" ] && [ "$(git -C "$dir" remote get-url origin 2>/dev/null)" = "$1" ] && echo "$dir"
}

run() { (cd "$1" && timeout "$limit" bash -c "$2"); }

validate() {
  local task=$1
  local id repo parent reference setup oracle language
  id=$(jq -r .id <<<"$task")
  repo=$(jq -r .repo <<<"$task")
  parent=$(jq -r .parent <<<"$task")
  reference=$(jq -r .reference <<<"$task")
  setup=$(jq -r '.setup // ""' <<<"$task")
  oracle=$(jq -r .oracle <<<"$task")
  language=$(jq -r .language <<<"$task")
  local pattern=$ts_tests
  [ "$language" = rust ] && pattern=$rust_tests

  local tmp wt src out
  tmp=$(mktemp -d)
  wt=$tmp/wt
  out=$tmp/out.log
  src=$(local_clone "$repo")
  if [ -n "$src" ] && git -C "$src" cat-file -e "$reference^{commit}" 2>/dev/null; then
    git -C "$src" worktree add -q --detach "$wt" "$parent" || return 3
  else
    git clone -q --no-checkout "$repo" "$wt" && git -C "$wt" checkout -q --detach "$parent" || return 3
    src=
  fi

  local verdict=ok
  local files
  files=$(git -C "$wt" diff --name-status --no-renames "$parent" "$reference" | awk -F'\t' -v re="$pattern" '$2 ~ re {print $1 "\t" $2}')
  if [ -z "$files" ]; then
    verdict="aucun fichier de test dans le diff"
  else
    while IFS=$'\t' read -r status path; do
      if [ "$status" = D ]; then rm -f "$wt/$path"; else git -C "$wt" checkout -q "$reference" -- "$path"; fi
    done <<<"$files"

    [ -n "$setup" ] && ! run "$wt" "$setup" >"$out" 2>&1 && verdict="setup en échec sur le parent"
    if [ "$verdict" = ok ]; then
      if run "$wt" "$oracle" >"$out" 2>&1; then
        verdict="l'oracle réussit sur le parent"
      else
        cp "$out" "$tmp/parent.log"
        [ -n "${BENCH_VERBOSE:-}" ] && { echo "--- $id, sortie sur le parent (dernières lignes) ---"; tail -n 40 "$out"; }
        git -C "$wt" reset -q --hard && git -C "$wt" clean -fdq
        git -C "$wt" checkout -q -f --detach "$reference"
        if [ -n "$setup" ] && ! run "$wt" "$setup" >"$out" 2>&1; then
          verdict="setup en échec sur la référence"
        elif ! run "$wt" "$oracle" >"$out" 2>&1; then
          verdict="l'oracle échoue sur la référence"
        else
          local name
          while IFS= read -r name; do
            grep -qF -- "$name" "$out" || verdict="test absent de la sortie : $name"
          done < <(jq -r '.tests[]' <<<"$task")
        fi
      fi
    fi
  fi

  if [ "$verdict" = ok ]; then
    echo "$id: OK"
  else
    echo "$id: ÉCHEC ($verdict)"
    tail -n 25 "$out"
  fi

  [ -n "$src" ] && git -C "$src" worktree remove --force "$wt" && git -C "$src" worktree prune
  rm -rf "$tmp"
  [ "$verdict" = ok ]
}

tasks=$(jq -c --arg id "$target" 'select($id == "--all" or .id == $id)' "$corpus")
[ -n "$tasks" ] || { echo "tâche introuvable : $target" >&2; exit 2; }

status=0
while IFS= read -r task; do
  validate "$task" </dev/null
  result=$?
  [ "$result" -eq 0 ] || status=1
  if $update; then
    id=$(jq -r .id <<<"$task")
    flag=false
    [ "$result" -eq 0 ] && flag=true
    jq -c --arg id "$id" --argjson flag "$flag" 'if .id == $id then .validated = $flag else . end' "$corpus" >"$corpus.tmp" && mv "$corpus.tmp" "$corpus"
  fi
done <<<"$tasks"
exit $status
