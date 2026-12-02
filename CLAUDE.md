# tmrw (Tomorrow Code)

Harnais d'agent de code en Rust, compatible Claude Code. Décisions : `docs/decisions.md` et `docs/adr/`.
Spec : `docs/specs/1-tomorrow-code.md` ; client web : `docs/specs/2-web.md` (à corriger avec chaque décision web). Parité : `docs/parity.md`.
Conception : tout le code suit l'ADR 0017 (objet, SOLID, encapsulation) ; un agent de revue confronte chaque diff à l'ADR avant la PR.

## Commandes

```sh
cargo fmt --all --check
nice cargo clippy --workspace --all-targets -- -D warnings
nice cargo test -p <crates du diff> -p tmrw --no-fail-fast -- --test-threads=4   # avant chaque PR
nice cargo test --workspace --no-fail-fast -- --test-threads=4                   # une fois par lot de fusions
bench/perf.sh                                                                    # une fois par lot de fusions
pnpm -C web/app check && git diff --exit-code web/app/src/gen  # si web/ ou tmrw-web-types change
```

Pas de CI GitHub : la garde de fusion est locale (décision du 2026-12-02). Par PR : fmt, clippy, tests des crates
touchées et de `tmrw`, relecture ADR 0017 du diff seul. Par lot de fusions : suite complète et `perf.sh`. Les
commandes lourdes passent sous `nice`, sans limiter `-j`.

## `bench/perf.sh`, une fois par lot de fusions

Banc de charge (50 sessions, jusqu'à 10 000 tours), micro-bancs des chemins chauds, comparaison à
`bench/baseline/perf.json`. Code de sortie 1 si une cible est dépassée (première saisie ≤ 50 ms,
≤ 10 Mo par session au repos, ≤ 25 Mo à 10 000 tours) ou si les instructions retirées, la mémoire
ou les allocations régressent de plus de 5 % (le temps mural ne bloque que sur sa cible). Il faut
`kernel.perf_event_paranoid ≤ 2`.
Machine au repos, un seul cargo à la fois. Une régression se retrouve par bissection des fusions du lot.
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
