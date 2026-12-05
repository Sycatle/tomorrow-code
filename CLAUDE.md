# tmrw (Tomorrow Code)

Harnais d'agent de code en Rust, compatible Claude Code. Décisions : `docs/internal/decisions.md` et `docs/internal/adr/`.
Spec : `docs/internal/specs/1-tomorrow-code.md` ; client web : `docs/internal/specs/2-web.md` (à corriger avec chaque décision web). Champs `tomorrow.*` : `docs/internal/specs/3-tomorrow-fields.md` (interface publique). Parité : `docs/internal/parity.md`.
Conception : tout le code suit l'ADR 0017 (objet, SOLID, encapsulation) ; un agent de revue confronte chaque diff à l'ADR avant la PR.

## Commandes

```sh
nice -n 19 cargo check -j 6 -p <crates touchées> --all-targets                   # avant chaque push (seule garde en chemin)
cargo fmt --all --check                                                          # garde complète : toutes les 3 h
nice cargo clippy --workspace --all-targets -- -D warnings                       #   et en clôture de phase
nice cargo test --workspace --no-fail-fast -- --test-threads=4
bench/perf.sh                                                                    # en clôture de phase seulement
pnpm -C web/app check && git diff --exit-code web/app/src/gen  # si web/ ou tmrw-web-types change
tmrw api openapi | diff - sdk/openapi.json                                       # si l'API /api/v1 change
release/release.sh <version> [--stable]                                          # release signée, x86_64 et aarch64
```

Build : `mold` et `clang` sont requis (`.cargo/config.toml`) ; le profil dev ne garde que les numéros de ligne.

Pas de CI GitHub. Livraison rapide (décision du 2026-12-03, toutes les phases) : push direct sur `main`, un commit
par élément, garde réduite à `cargo check` des crates touchées ; ni PR, ni fmt, ni clippy, ni tests, ni relecture en
chemin. La garde complète passe toutes les 3 h (`release/nightly.sh`, timer `tmrw-nightly` : verte, elle publie la nightly ;
agent seulement si rouge) et à la clôture de chaque phase. Les
commandes lourdes passent sous `nice`.

## Méthode de travail (systématique)

- **Slots :** 6 pistes en parallèle, dans des worktrees permanents `~/.cache/tmrw-work/slot-{1..6}`, détachés sur
  `origin/main` et réutilisés (l'incrémental reste chaud). `cargo clean` si `target` dépasse 20 Go.
- **Attente :** jamais de boucle `until pgrep -f …` : le motif se trouve dans la boucle elle-même, qui ne s'arrête
  jamais (28 boucles mortes le 2026-12-03). Lancer la commande en arrière-plan et attendre sa notification.
- **Ordonnancement :** un workflow, avec un agent neuf (Sonnet, effort `low` ; Opus après deux échecs) par tâche de
  3 éléments au plus, pris dans une file unique ordonnée par dépendances. L'agent ne lit que la fiche de sa tâche, extraite
  du cadrage par script (décision « Coût des agents »). Les phases se chevauchent.
- **Matrice :** un commit ne touche ni `docs/internal/parity.md` ni les issues ; sa dernière ligne cite les lignes livrées
  (`parity: …`, `Reste: …`). Une synchro d'après `git log` les met à jour à la clôture de phase ; les totaux
  sortent de `docs/internal/parity-totals.sh`.
- **Commits et PR :** jamais de ligne `Co-Authored-By` ni d'attribution Claude.
- **TUI → web :** une PR du TUI livre le web dans la même PR (en livraison directe : le même lot). Le test de
  liaison `crates/tmrw/tests/web_bindings.rs` échoue si une variante de `tmrw_core::Command` manque à
  `web/app/src/core/bindings.ts`.

## `bench/perf.sh`, en clôture de phase

Banc de charge (50 sessions, jusqu'à 10 000 tours), micro-bancs des chemins chauds, comparaison à
`bench/baseline/perf.json`. Code de sortie 1 si une cible est dépassée (première saisie ≤ 50 ms,
≤ 10 Mo par session au repos, ≤ 25 Mo à 10 000 tours) ou si les instructions retirées, la mémoire
ou les allocations régressent de plus de 5 % (le temps mural ne bloque que sur sa cible). Il faut
`kernel.perf_event_paranoid ≤ 2`.
Machine au repos si possible ; sous charge, seul le temps mural est bruité. Une régression se retrouve par bissection.
Un lot qui change les chiffres refait la base (`bench/perf.sh baseline`) et la committe. Détail :
`bench/README.md`, section « Garde de performance ».

## Carte du code

- `tmrw-core` : boucle d'agent, `spawn` (`Command` en entrée, `Event` en sortie), sous-agents.
- `tmrw-provider` : Anthropic (OAuth, comptes, quotas), OpenAI, Gemini, endpoints compatibles.
- `tmrw-hooks` : hooks au protocole de Claude Code (config, matchers, handlers, réponses).
- `tmrw-tools`, `tmrw-sandbox`, `tmrw-policy`, `tmrw-mcp`, `tmrw-context`, `tmrw-config`, `tmrw-store`
  (journal SQLite), `tmrw-tui`.
- `tmrw` : CLI, headless (`-p`), banc du corpus (`tmrw bench`).
- `tmrw-perf` : outil de mesure uniquement, rien n'en dépend. Les allocateurs compteurs ne vivent que dans des
  binaires de mesure : `tmrw-perf` et le test `prepare_cost` du provider (`src/prepare_cost.rs`).

## Pièges

- Ne pas écrire puis exécuter un script dans un test : ETXTBSY quand un autre thread fork (voir
  `crates/tmrw/src/bench/perf.rs`, tests sur `/bin/sh`). Un test qui exécute un fichier le fait depuis un binaire système.
- La feature `bench` de `tmrw-provider` n'expose que les chemins chauds des micro-bancs, hors API.
- La base de perf dépend de la machine : la refaire après un changement de matériel.
