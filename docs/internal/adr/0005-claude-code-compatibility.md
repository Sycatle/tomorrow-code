---
id: 0005
title: Tomorrow Code parle Claude Code, avec les mêmes outils, surfaces de config et sortie headless, en ajoutant sa propre config
status: accepted
amended_by: 0019
spec: 1
paths: ["crates/tmrw-config/**", "crates/tmrw-tools/**", "crates/tmrw/src/headless/**"]
---

## Context

Ton outillage existe déjà au format Claude Code : CLAUDE.md, settings, hooks, skills, agents,
plugins dont senior-mode, et scripts autour de `claude -p`. Les modèles Claude sont entraînés sur les
noms et schémas d'outils de Claude Code, et s'en écarter coûte des erreurs d'outils. L'indépendance
veut que tout cela marche sans adaptation, et que Codex et opencode soient lus aussi.

## Decision

- **Outils :** les noms et schémas de Claude Code en interne (Read, Edit, Write, Bash, Grep, Glob,
  Task, TodoWrite, WebFetch). Un mapping n'existe que pour GPT : str_replace pour Claude,
  apply_patch pour GPT.
- **Surfaces lues telles quelles :**
  - settings.json sur 3 niveaux (permissions, hooks au protocole exact, env) ;
  - CLAUDE.md complet (hiérarchie, `@imports`, rules) ;
  - commandes, agents, skills et plugins ;
  - statusline et output styles.
- **Hooks :** le format Claude, plus les types du fork (commande, HTTP, petit modèle, Jev).
- **Headless :** `tmrw -p` est compatible `claude -p` (stream-json, `--resume`, `--allowedTools`,
  `--permission-mode`), avec des extensions qui n'altèrent pas le format existant.
- **Modes de permission :** default, acceptEdits, plan et bypassPermissions, plus `auto`.
- **Config propre :** `tmrw.jsonc` (utilisateur et projet), prioritaire. opencode.json et les configs
  Codex restent lues pour l'existant. L'onboarding détecte tout et confirme en un écran.

## Alternatives considered

- **Format et noms d'outils propres :** liberté de conception. Contre : tout l'écosystème est à
  réécrire, et les modèles se trompent davantage d'outils.
- **Import ponctuel de la config Claude :** un import une fois, puis une config propre. Contre : deux
  sources qui divergent, et une compatibilité qui se perd au fil des changements.

## Consequences

- Les skills, plugins et scripts actuels fonctionnent dès la tranche 3, et `claude -p` est remplaçable
  dès la tranche 1.
- Il faut suivre les évolutions de Claude Code. Des fixtures tirées de vraies versions détectent les
  dérives.
- Les ajouts propres à `tmrw` passent par `tmrw.jsonc` et les champs `tomorrow.*` (ADR 0006), jamais
  en modifiant le sens d'un champ Claude.
