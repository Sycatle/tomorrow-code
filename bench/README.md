# Corpus du banc

Tâches façon SWE-bench tirées de l'historique git des dépôts de l'utilisateur (ADR 0013, ticket #7).
Le dépôt est public : le corpus ne contient ni code, ni diff, ni contenu de fichier. Le code est cloné à l'exécution.

## Manifeste

`bench/corpus.jsonl`, un objet JSON par ligne :

| Champ | Contenu |
|---|---|
| `id` | `<dépôt>-<sha7 de la référence>` |
| `repo` | URL du remote `origin` (SSH, les dépôts privés exigent un accès) |
| `parent` | sha de l'état de départ |
| `reference` | sha du commit de correction |
| `statement` | intention réécrite, comportement attendu sans code collé |
| `oracle` | commande des tests ciblés, lancée à la racine du dépôt |
| `setup` | installation des dépendances (vide si inutile) |
| `tests` | noms des tests ajoutés ou modifiés par le commit, qui doivent passer |
| `kind` | `bug`, `feature` ou `refactor` (`perf` est classé `refactor`) |
| `language` | `rust` ou `ts` |
| `size` | `S` : 100 lignes modifiées ou moins hors tests, docs, lockfiles et fichiers générés ; `M` : au-delà (300 au plus) |
| `validated` | `true` quand `validate.sh` a confirmé l'échec sur le parent et la réussite sur la référence |

## Validation

```sh
bench/validate.sh <id>            # une tâche
bench/validate.sh <id> --update   # et réécrit `validated` dans le manifeste
bench/validate.sh --all
```

Pour chaque tâche, dans un répertoire temporaire (`git worktree` depuis le clone local de `~/Workspace`, sinon `git clone`) :

1. checkout de `parent`, puis application des seuls fichiers de test du diff `parent..reference` (chemins `tests/`, `__tests__/`, `*.test.*`, `*.spec.*`, `tests.rs`, `*_test.rs`) ;
2. `setup`, puis `oracle` : doit échouer ;
3. checkout de `reference`, `setup`, `oracle` : doit sortir à 0, et chaque nom de `tests` doit apparaître dans la sortie.

`BENCH_VERBOSE=1` affiche la sortie de l'oracle sur le parent, pour vérifier que l'échec vient des tests et non de l'environnement. `BENCH_WORKSPACE` et `BENCH_TIMEOUT` règlent le dossier des clones locaux et le délai par commande.

Les commandes `cargo` sont lourdes : `--all` ne se lance pas sur une machine chargée, validez les tâches Rust sur build-host.

## Sélection

Un commit qui ajoute ou modifie des tests et le code qu'ils couvrent, S ou M, avec un oracle rapide et sans service externe. Ont été écartés les commits dont les tests exigent une base de données réelle, un serveur ou le réseau (marqués `#[ignore]` ou `--ignored` en Rust). Seuls des commits de l'utilisateur (e-mail d'auteur `sycatle@users.noreply.github.com` ou `sycatle@users.noreply.github.com`) sont retenus, pas de fork ni de commit tiers. Les tests Rust écrits dans le module testé (`#[cfg(test)]` dans `src/`) ne se séparent pas du code : seuls les commits dont les tests vivent dans des fichiers à part sont retenus, d'où le nombre limité de tâches Rust.

## Répartition

| Langage | bug | feature | refactor | S | M | Total | Validées |
|---|---|---|---|---|---|---|---|
| ts | 11 | 9 | 1 | 19 | 2 | 21 | 21 |
| rust | 0 | 7 | 2 | 5 | 4 | 9 | 0 |
| **Total** | 11 | 16 | 3 | 24 | 6 | 30 | 21 |

| Dépôt | ts | rust |
|---|---|---|
| `example/app` (clone local `sycode-v1`) | 9 | 0 |
| `example/app` | 6 | 4 |
| `example/app` | 5 | 0 |
| `example/app` | 1 | 0 |
| `example/app` | 0 | 5 |

## État de validation

- ts : 21 tâches validées en local (échec sur le parent, réussite sur la référence).
- rust : 9 tâches en attente (`validated: false`), à valider sur build-host avec `bench/validate.sh <id> --update`. Contrôle statique déjà fait : les fichiers de test du diff sont sélectionnés et chaque nom de `tests` existe dans ces fichiers à la référence.
- `awb-add63ff` et `sycode-b53a2f5` : le lockfile est désynchronisé à ces commits, `setup` utilise `npm install` et n'est donc pas strictement reproductible.

## Lancer le banc

```sh
tmrw bench                                  # tâches validées, tmrw puis claude -p
tmrw bench --tasks sycode-428822b,awb-add63ff
tmrw bench --tag ts --tag bug               # toutes les étiquettes doivent correspondre
tmrw bench --harness tmrw --no-perf --json rapport.json
```

Étiquettes : `kind`, `language`, `size` et nom du dépôt. Les tâches `validated: false` sont ignorées (et listées) sauf `--include-unvalidated`.

Pour chaque tâche et chaque harness : worktree jetable au commit `parent` (clone local de `BENCH_WORKSPACE`/`--workspace` s'il a le commit, sinon clone dans le cache), `setup`, agent (`<bin> -p --output-format stream-json --verbose --permission-mode bypassPermissions`, l'énoncé sur stdin), puis les fichiers de test du commit de référence et l'`oracle`. La tâche réussit si l'oracle sort à 0 et que chaque nom de `tests` apparaît dans sa sortie. Une erreur du banc (clone, setup, agent sans `result`, délai dépassé) est rapportée `ERROR`, distincte d'un échec de l'oracle.

Le rapport donne les tokens (entrée, sortie, lecture et écriture de cache), le coût, la durée de l'agent, les erreurs d'outils et le taux de hit du cache (`cache read / (entrée + cache read + cache write)`). Le coût est celui du harness ; `tmrw` n'en émet pas (0), il est alors estimé (`~`) d'après les prix catalogue par famille de modèle. `--json` écrit aussi les relectures de fichiers et le nombre d'appels d'outils.

Les résultats de `claude -p` sont mis en cache dans `$XDG_CACHE_HOME/tmrw/bench/claude/<version>__<modèle>__<tours>/<tâche>.json` (`--cache-dir`) ; `--refresh` les rejoue. `tmrw` n'est jamais mis en cache. Seules les exécutions terminées sont gardées.

Perf de `tmrw` (sans bloquer, `--no-perf` pour l'omettre) : `tmrw -p` est lancé avec un stdin ouvert ; le temps jusqu'à ce qu'il attende sa première saisie (premier lancement, puis médiane de `--perf-runs`) et sa mémoire anonyme (`RssAnon`, ce que coûte une session de plus) sont comparés à 50 ms et 10 Mo ; le pic résident (`VmHWM`) est affiché pour information, car il compte les pages du binaire partagées par toutes les sessions. Mesurer un build release (`cargo run --release -p tmrw -- bench`) : un build debug gonfle les deux. Linux uniquement. C'est une mesure du processus seul, pas encore de l'interface interactive ni de plusieurs sessions concurrentes.
