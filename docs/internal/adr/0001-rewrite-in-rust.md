---
id: 0001
title: Écrire Tomorrow Code en Rust, en code neuf dans un dépôt séparé, avec le fork TS gelé en référence
status: accepted
spec: 1
paths: ["crates/**", "NOTICE", "Cargo.toml"]
---

## Context

Le fork TS d'opencode (`sycatle/syacode`) est indépendant de l'upstream depuis le passage en V2. Sa
base (Bun, Effect, une session par processus) limite le parallélisme, la mémoire et le démarrage. Le
but premier est la perf et la scalabilité (agents parallèles, sessions longues, gros dépôts, daemon
24 h/24), le second un binaire unique sans runtime. codex-rs (Apache-2.0) résout déjà en Rust
plusieurs problèmes durs. jcode (Rust) montre l'ordre de grandeur atteignable : 19 ms au démarrage et
3,3 Mo par session, selon son auteur.

## Decision

On écrit Tomorrow Code (`tmrw`) en Rust, en code neuf, dans un dépôt privé `tomorrow-code`.

- **Fork TS :** il garde son nom, reste utilisable et ne reçoit plus que des correctifs.
- **Références :**
  - le fork sert de référence produit (comportements, prompts, extras) ;
  - Claude Code et son sandbox-runtime (srt, Apache-2.0) servent de référence de comportement ;
  - codex-rs sert de référence technique et de source de cas de test.
- **Pas de code vendu :** les crates de codex-rs ne sont pas publiées, sont couplées aux internes de
  Codex et n'utilisent pas les formats de Claude Code. Sandbox, politique, apply_patch et troncature
  sont réécrits en s'alignant sur Claude Code. Ce qui est porté ou repris (conception de srt, cas de
  test de codex) est attribué dans NOTICE.
- **Écartés :** claw-code et claurst (provenance de la fuite du code de Claude Code, licence GPL).

## Alternatives considered

- **Forker codex-rs :** fait gagner des mois sur le TUI et la sandbox. Contre : on hérite de choix
  pensés pour OpenAI et on recrée une dépendance à un upstream, le problème qu'on vient de quitter.
- **Remplacer le serveur du fork par un core Rust :** les clients TS restent. Contre : le core se lie à
  une API HTTP vaste, calquée sur Effect.
- **Modules Rust appelés par le TS :** gains locaux, mais le build se complique et la scalabilité n'est
  pas résolue.
- **Partir de jcode :** proche des cibles de perf. Contre : son architecture et son produit ne sont pas
  les nôtres, et on s'en inspire sans le forker.

## Consequences

- On maîtrise toute l'architecture et il n'y a plus d'upstream à suivre.
- Deux outils vivent pendant la transition. Les nouvelles fonctionnalités vont côté Rust.
- Effort initial élevé : sandbox, TUI et providers sont à écrire, même avec codex-rs en référence.
- NOTICE doit rester à jour. Aucun code tiers n'est à resynchroniser, mais les évolutions de srt et
  de Claude Code sont à suivre à la main.
