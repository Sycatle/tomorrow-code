---
id: 0011
title: Claude Code et Codex deviennent des exécutants pilotés en ACP, en headless à défaut, et tmrw s'expose lui-même en ACP
status: accepted
spec: 1
paths: ["crates/tmrw/src/acp/**", "crates/tmrw-core/**"]
---

## Context

Le plan de contrôle multi-agents doit pouvoir confier un ticket à Claude Code ou à Codex. Cela sert
quand un modèle ou un abonnement l'impose, ou de plan B si l'OAuth natif est bloqué (ADR 0004). Le
pilotage en direct demande des événements structurés et des demandes de permission interceptables,
ce que le texte d'un terminal ne donne pas. ACP (Agent Client Protocol) est un protocole ouvert
supporté par des adaptateurs pour Claude Code et Codex, et par des éditeurs comme Zed.

## Decision

- **ACP d'abord :** `tmrw` pilote Claude Code et Codex comme agents ACP. Leurs événements sont
  traduits en `Event` du core, journalisés, mesurés et visibles au cockpit comme ceux du moteur natif.
  Leurs demandes de permission passent par la politique `tmrw`.
- **Repli headless :** `claude -p --output-format stream-json` ou `codex exec`, avec moins de contrôle
  en cours de route. Le repli est signalé.
- **`tmrw` en ACP :** il s'expose lui-même comme agent ACP, pour Zed et les autres clients.

## Alternatives considered

- **Headless seul :** rien à intégrer. Contre : pas de permission interceptable ni de pilotage fin en
  cours de tour.
- **Piloter le TUI de Claude Code par PTY :** marche avec tout. Contre : fragile, illisible et
  impossible à mesurer proprement.
- **Pas d'exécutants externes :** moins de surface. Contre : pas de plan B à l'OAuth, et pas de plan de
  contrôle commun.

## Consequences

- Le cockpit, la mesure et la politique couvrent tous les agents, natifs ou non.
- Le banc peut comparer, sur le même ticket, le moteur natif et un exécutant.
- Les adaptateurs ACP évoluent hors de notre contrôle, d'où des tests de contrat et le repli headless.
- Le coût des exécutants externes est estimé quand leur usage n'est pas exposé.
