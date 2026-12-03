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

## A/B de version de prompt

`tmrw bench --harness tmrw,tmrw-b --prompt-b-file <texte>` rejoue le corpus avec deux versions du prompt
système : `tmrw` (A) et `tmrw-b` (B, texte ajouté par `--append-system-prompt-file`, ou autre binaire par
`--tmrw-bin-b`). Les empreintes des deux versions sont au journal (table `prompt_versions`). Le rapport
met côte à côte réussite, coût, hit du cache et sur-outillage (relectures et erreurs d'outil pour 100 appels).

Règle : un changement de prompt sans rapport A/B est refusé. Toute PR qui modifie le prompt de base ou
une couche par modèle joint le rapport du banc.

## Garde de performance (avant fusion)

`bench/perf.sh` (crate `tmrw-perf`) : la version bloquante des cibles de perf (décision du 28/11). Elle compile en release, puis mesure et compare à `bench/baseline/perf.json`.

```sh
bench/perf.sh                     # check : code de sortie 1 si cible dépassée ou régression
bench/perf.sh run                 # mesure et affiche, sans comparer
bench/perf.sh baseline            # réécrit bench/baseline/perf.json (à committer avec le lot qui change les chiffres)
bench/perf.sh check --runs 5      # les options de `tmrw-perf check` : --sessions, --turns, --tolerance, --json
cargo bench -p tmrw-perf          # les micro-bancs sous divan, pour regarder (ne bloque pas)
cargo run --release -q -p tmrw-perf -- hot   # les micro-bancs des chemins chauds et le pic de la première requête, sans comparer
```

**Banc de charge.** Le core (`tmrw_core::Core`, runtime multi-thread de 2 à 4 workers comme `tmrw`) est piloté en processus avec un provider scripté, le vrai registre d'outils et le thread écrivain du journal : chaque message des tours vivants est commité. Un point = 50 sessions ouvertes (`Core::open`, canaux propres à chacune) avec T tours d'historique, puis un prompt par session. Un tour = 4 messages (prompt, texte + `tool_use`, `tool_result` de 300 o à 28 ko, réponse), 4,9 ko en moyenne. Points : 0, 1 000, 2 500, 5 000 et 10 000 tours, chacun dans un processus propre, médiane de 3 exécutions. Mesures : `RssAnon` ajouté par session (repos puis après le tour), tas vivant de l'allocateur compteur (exact), latence de première réponse (un prompt seul, puis les 50 d'un coup), instructions retirées du tour seul (`solo_turn_instr`) et de la phase des 50 tours (`turn_instr`), allocations des 50 tours, pic du tas d'un tour seul (`solo_turn_peak_heap_kib`) et des 50 tours (`turn_peak_heap_mib`), et pour `tmrw -p` le temps jusqu'à la première saisie et sa mémoire anonyme.

Le provider scripté ne lit que le dernier message de la requête. Avant, il parcourait l'historique (`Transcript::iter`, qui le recopie dans un `Vec` de 160 à 320 Ko à 5 000 et 10 000 tours) : un coût du banc, proportionnel à l'historique, qui comptait pour plus de la moitié de `solo_turn_instr` et, selon le chemin d'allocation de ce `Vec`, le rendait bimodal (à 10 000 tours, 1,89 M ou 3,71 M sur le même commit). Le tour seul coûte maintenant 0,6 M d'instructions quelle que soit la longueur de l'historique, ce que promet `Transcript`.

Avant le premier tour mesuré, `malloc_trim(0)` (`alloc::release_freed`) : la mise en place d'un point libère des millions de blocs (historique modèle, lignes rejouées), que glibc ne trie qu'au premier `malloc` de la même arène qui en a besoin, environ 12,7 M d'instructions à 10 000 tours. Selon l'arène de chaque thread, ce coût tombait dans le tour seul (`solo_turn_instr` à 14,6 M au lieu de 1,9 M), dans la phase des 50 tours (`turn_instr` à 99 M au lieu de 86 M) ou hors des fenêtres.

`solo_turn_peak_heap_kib` : cinq tours seuls, chacun sur sa session, l'un après l'autre. Ces cinq sessions s'ajoutent aux 50 (même historique), ouvertes après la mesure au repos et fermées avant les 50 tours, qui restent les premiers tours de leurs sessions ; on garde le plus bas des pics (tas vivant le plus haut moins tas vivant au prompt). D'un tour à l'autre le pic bouge de 5 à 11 Ko : une des deux copies du résultat d'outil (5,3 Ko) est libérée par un autre thread avant ou après que la session agrandit ses tampons suivants, et un tampon partagé par les sessions grandit de temps en temps. Le plus bas est le transitoire qu'aucun entrelacement n'évite : identique d'un run à l'autre. Comparé à 5 % sans plancher (`Unit::Count` : le plancher de 16 Kio de `Unit::Kib` ferait +60 % sur 26 Kio). `turn_peak_heap_mib`, le pic des 50 tours simultanés, additionne les tours qui se chevauchent et varie selon l'entrelacement (jusqu'à 15 % sur un même commit) : il n'est comparé qu'à sa cible, 1,5 × 50 × `solo_turn_peak_heap_kib`.

**Sessions dans le daemon.** `tmrw-perf` démarre le vrai `tmrw daemon run` sur des dossiers XDG jetables, ouvre 50 sessions de fond par son socket (`job.spawn`), au repos, le provider pointant sur un port fermé, puis lit le `RssAnon` de chaque worker et la croissance du daemon : mémoire privée par session, comparée à la cible de 10 Mo. Informatif, ne bloque pas ; le rapport donne `daemon` (par session, worker médian, croissance du daemon). Si le daemon ne démarre pas, le banc est sauté avec la raison sur stderr. Le point à 10 000 tours n'est pas mesuré ici.

**Micro-bancs.** `prepare` de l'adaptateur Anthropic (100 et 1 000 tours), `next_request/{anthropic,openai,gemini,compat}/{100,1000,10000}_turns` (la requête qui suit une autre sur le même historique : son coût ne dépend que des messages ajoutés, les trois tailles doivent donner les mêmes instructions et les mêmes allocations), ajout au journal (3 ko, fsync compris), décodage d'un flux SSE de 300 événements, `Glob` sur 100 000 fichiers, masquage des secrets d'un résultat d'outil de 28 ko sans secret (`secrets/mask_28kb_none`, aucune allocation) et avec trois (`secrets/mask_28kb_three`). Chaque cas donne aussi ses instructions retirées par appel (le lot qui en retire le moins parmi 21). divan plutôt que criterion : cinq petites crates de plus (divan, condtype, divan-macros, regex-lite, terminal_size), contre les dizaines de criterion, et c'est une dépendance de développement.

**Cibles** (échec si dépassées) : première saisie ≤ 50 ms, ≤ 10 Mo de mémoire privée au repos (`tmrw -p` et session à 0 tour), ≤ 25 Mo par session à 10 000 tours, pic du tas des 50 tours simultanés ≤ 1,5 × 50 × le pic d'un tour seul (`turn_peak_heap_mib`), pic d'allocation de la première requête sur un historique de 1 000 tours ≤ 1,5 × la taille de cet historique (`peak.{adapter}.ratio`, un par adaptateur ; `peak.{adapter}.bytes` suit le pic en octets, famille mémoire). Une cible que l'architecture actuelle rate est listée dans `known_misses` de la base avec sa raison, et ne bloque plus ; elle bloque dès qu'elle est atteinte puis perdue, et une régression de sa valeur bloque toujours.

**Régression.** Plus de 5 % au-dessus de la base bloque, pour trois familles déterministes : instructions utilisateur retirées, mémoire, allocations. Le temps mural (`Ms`, `Ns`, y compris la première saisie de `tmrw -p`) est mesuré, affiché et gardé dans la base, mais ne bloque que contre sa cible absolue (50 ms) ; une hausse de plus de 5 % s'affiche `slower`, pour information. Raison : sur le portable de dev (governor `powersave`, machine partagée) des mesures de quelques ms varient jusqu'à 3,6 fois entre deux runs à vingt minutes d'écart, à charge faible, à cause de la fréquence du CPU ; un seuil de 5 % sur le temps n'y est pas tenable. Les instructions n'en dépendent pas.

**Instructions retirées.** Compteur matériel `PERF_COUNT_HW_INSTRUCTIONS` du processus lui-même (crate `perf-event2`, noyau et hyperviseur exclus : fsync et défauts de page ne comptent pas), ouvert avec `inherit` avant la construction du runtime, donc il couvre aussi les threads lancés ensuite (workers et pool bloquant de tokio, thread du journal). Banc de charge : activé autour du tour seul puis autour des 50 tours, dans le processus du point. Micro-bancs : par appel, dans le lot le moins coûteux des 21. Il faut `kernel.perf_event_paranoid ≤ 2` (`sudo sysctl kernel.perf_event_paranoid=2`) et un hôte qui expose le compteur matériel (pas de conteneur ni de VM sans PMU) : sinon `check`, `run` et `baseline` échouent avec ce message, sans rien sauter. Écart mesuré sur 4 exécutions complètes du même commit (médianes de 3 runs, 2026-12-01, load average 1,4 à 1,9) : au plus 0,5 % sur le tour seul (2 % à 10 000 tours), 0,9 à 1,6 % sur les 50 tours, 0 % sur `solo_turn_peak_heap_kib`, 1,7 % sur `turn_allocs`. Les 50 tours coûtent maintenant 18 à 21 M d'instructions à toutes les longueurs d'historique : leur écart vient de l'entrelacement des workers et des lots du journal, il n'est plus noyé dans le parcours de l'historique par le banc. Mesures antérieures : 0,01 % sur `prepare`, 0,3 % sur le journal et le décodage SSE. Tout est sous les 5 % : pas de plancher absolu.

La base dépend de la machine et du compilateur : la refaire après un changement de matériel ou de toolchain. Le load average est affiché ; mesurer machine au repos reste utile pour la mémoire.

**Pas mesurable** : voir `not_measurable` dans la base (mémoire attribuée à une session précise, mémoire bornée par la projection avant #58-#59).
