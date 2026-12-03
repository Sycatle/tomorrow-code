---
id: 0009
title: Les objectifs, tickets, décisions et mesures vivent d'abord dans tmrw, synchronisés avec GitHub puis GitLab
status: accepted
spec: 1
paths: ["crates/tmrw-store/**", "crates/tmrw-core/**", "crates/tmrw-tui/**", "crates/tmrw-work/**"]
---

## Context

La productivité et la visibilité sur l'avancée vers les objectifs sont des enjeux centraux. Le
cockpit, l'inbox et les budgets doivent répondre instantanément et marcher hors ligne, alors que les
tickets vivent aussi sur GitHub (et GitLab chez certains clients). L'humain ne doit être sollicité que
pour l'important, sans bloquer le reste du travail.

## Decision

- **Hiérarchie :** objectif, epic, ticket, session. L'epic est un ticket parent, sans entité propre
  (amendement du 2026-12-03).
- **Source et observations :** la source de tickets fait foi (amendement du 2026-12-03). tmrw ne copie
  pas les tickets : il garde au journal des observations en ajout seul et une surcouche (enveloppe,
  pilote, prévision, liens session-ticket).
- **Synchronisation :** des adaptateurs synchronisent dans les deux sens : le fichier de backlog et
  GitHub Issues d'abord, GitHub Projects v2, Linear et GitLab ensuite (amendement du 2026-12-03).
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

## Amendement du 2026-12-03 (cadrage des phases 3 à 6, chantier P3-3)

- **Epic (D1) :** un epic est un ticket parent, sans entité propre : sur GitHub, une issue qui a des
  sous-issues ; dans le fichier de backlog, un item qui a une sous-liste. Son avancée vient de ses enfants
  livrés.
- **Stockage (D2) :** la source fait foi, comme le veut la décision du 2026-11-30 (« tmrw ne copie pas les
  tickets »). Le journal garde une ligne d'observation par changement vu à la synchronisation, en ajout
  seul (ADR 0003). La vue du dernier état sert au cockpit hors ligne ; l'historique donne le rythme sur
  14 jours, le digest depuis un instant et les deux versions d'un conflit. La surcouche de tmrw (liens
  session-ticket, enveloppe, pilote) est journalisée à part.
- **Sources (D7) :** ce chantier livre le fichier de backlog et GitHub Issues (jalons, sous-issues), en
  tranche 4. GitHub Projects v2, Linear et GitLab passent en tranche 7 (« Intégrations retenues ») ; le web
  les affiche « bientôt » à la connexion.
- **Écritures dans GitHub (D6) :** des états seulement (label `tmrw:working`, responsable, fermeture,
  réouverture) ; une issue n'est créée que sur demande explicite, jamais de commentaire automatique.
