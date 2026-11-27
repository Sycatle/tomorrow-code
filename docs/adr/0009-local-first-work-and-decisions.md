---
id: 0009
title: Les objectifs, tickets, décisions et mesures vivent d'abord dans tmrw, synchronisés avec GitHub puis GitLab
status: accepted
spec: 1
paths: ["crates/tmrw-store/**", "crates/tmrw-core/**", "crates/tmrw-tui/**"]
---

## Context

La productivité et la visibilité sur l'avancée vers les objectifs sont des enjeux centraux. Le
cockpit, l'inbox et les budgets doivent répondre instantanément et marcher hors ligne, alors que les
tickets vivent aussi sur GitHub (et GitLab chez certains clients). L'humain ne doit être sollicité que
pour l'important, sans bloquer le reste du travail.

## Decision

- **Hiérarchie :** objectif, epic, ticket, session, stockés localement dans le journal `tmrw`.
- **Synchronisation :** des adaptateurs GitHub, puis GitLab, synchronisent dans les deux sens.
- **Inbox de décisions asynchrone :**
  - chaque décision arrive avec une recommandation ;
  - l'agent continue ses branches indépendantes en attendant ;
  - après un délai, la recommandation est appliquée seulement si la décision est réversible.
- **Frontière de décision :** te remontent le cadrage (produit, design, architecture non tranchés) et
  l'irréversible (données, interface publique, argent, sécurité, prod). L'agent décide le reste, merge
  compris quand les preuves sont vertes. La frontière est réglable par la politique (ADR 0010).
- **Budget par ticket :** une entrée inbox à 80 %, un arrêt propre à 100 %.
- **Métriques :**
  - coût (tokens, argent, taux de hit du cache) ;
  - flux (temps de cycle, débit) ;
  - qualité (preuves, reprises) ;
  - autonomie (décisions par ticket, interventions).
- **Visibilité :** un cockpit TUI (À décider, En cours, Livré, avec le coût et l'avancée par objectif)
  et un digest, puis le client web léger et le desktop avant la bascule.

## Alternatives considered

- **GitHub comme source de vérité :** pas de double stockage. Contre : latence et dépendance réseau pour
  le cockpit et l'inbox, et rien ne marche sans GitHub ni sur GitLab.
- **Sollicitation synchrone (l'agent s'arrête et attend) :** plus simple. Contre : le travail s'arrête
  à chaque question, ce qui ruine l'autonomie.
- **Aucune application automatique après délai :** contrôle maximal. Contre : une décision réversible
  oubliée bloque un ticket indéfiniment.

## Consequences

- Le cockpit et l'inbox sont instantanés et marchent hors ligne.
- Les conflits de synchronisation doivent être résolus. Le journal garde les deux versions et une
  décision remonte en cas de doute.
- La frontière de décision devient une règle explicite et auditable, plutôt qu'une consigne de prompt.
