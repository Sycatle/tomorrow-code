---
id: 0015
title: Le system prompt est un noyau court et versionné, complété par des couches par famille et des messages système par type de pas, dans un historique en ajout seul
status: accepted
spec: 1
paths: ["crates/tmrw-context/src/prompt/**", "crates/tmrw-context/prompts/**", "bench/**"]
---

## Context

Le system prompt pèse sur la qualité, le coût et le cache. Faits établis le 2026-11-27 (docs
Anthropic, OpenAI, Claude Code, dépôt openai/codex, relevé du fork) :

- **Historique en ajout seul :** sur Claude 5.x, les blocs de réflexion signés sont liés au préfixe.
  Modifier ce qui précède les invalide. Anthropic recommande de faire passer les rappels et les
  changements de consigne en messages `role: system` en cours de conversation, avec `clear_at` pour
  les rappels d'un seul tour. Chez OpenAI, ils passent par un message `developer` placé en tête de
  `input`, puis par `configuration_update`. Le fork perd ses blocs de réflexion au changement plan/build
  dans 13 sessions sur 21.
- **Instructions projet :** Claude Code et Codex livrent CLAUDE.md et AGENTS.md en message après le
  system prompt. Une étude (arXiv 2602.11988) trouve que les fichiers de contexte coûtent plus de 20 % de
  tokens sans gain global, et que seules les règles non standard aident.
- **Rédaction :** sur les modèles récents, les majuscules et les « MUST/NEVER » font sur-déclencher.
  Les cautions empilées font demander des autorisations inutiles. Les consignes contradictoires
  coûtent plus cher sur GPT-5 et au-delà.
- **Consignes de comportement :** la persévérance, la vérification par test et la ligne de statut
  améliorent chacune le résultat, mais chacune a un coût en tokens mesuré.
- **Budget affiché :** retirer le budget de tokens montré au modèle a baissé le coût à qualité égale
  sur Fable 5.2.
- **Variantes :** les deux éditeurs publient des consignes propres à chaque modèle, et Codex a un
  gabarit par modèle. Le fork a dix variantes qui divergent.
- **Placement :** les longs documents en haut et la requête en bas donnent jusqu'à 30 % de qualité
  en plus (tests d'Anthropic). Le texte placé juste après un `tool_result` peut être pris pour une
  injection.

## Decision

- **Ordre de la requête :**
  1. outils du noyau, dans un ordre figé ;
  2. noyau système ;
  3. couche de la famille de modèle ;
  4. contexte projet ;
  5. message d'environnement ;
  6. consigne de rôle et historique ;
  7. messages système d'un tour.

  Les éléments 1 à 3 forment le préfixe partagé, identique pour tous les rôles, agents et projets sur
  un modèle donné. L'élément 4 est partagé au sein d'un projet. La couche de famille ne coûte rien en cache, puisque le cache est déjà propre à
  chaque modèle.
- **Noyau :**
  - court et identique pour tous les rôles : identité, méthode, sécurité, usage des outils ;
  - il part du prompt du fork (`packages/fork/src/system-prompt.ts`, environ 3 k tokens), réécrit ;
  - les règles de style personnelles vont dans ton CLAUDE.md ;
  - le prompt de Claude Code sert de référence de comportement mais n'est pas copié.
- **Couche par famille et table par modèle :**
  - une couche courte par famille : Anthropic, OpenAI, modèles locaux ;
  - une table par modèle avec les consignes connues : ligne de statut, anti-sur-outillage sur GPT,
    rappel de parallélisme, et options d'API (`clear_at`, effort par message, outils inline) ;
  - la table se révise à chaque sortie de modèle, au banc.
- **Contexte projet :**
  - CLAUDE.md, AGENTS.md et l'index de la mémoire sont livrés en message après le système, figés par
    session, sous un point d'arrêt 1 h ;
  - les rules à `paths:` ne se chargent qu'au premier fichier concerné ;
  - une modification en cours de session est annoncée par un message système avec un diff court, sans
    réécrire le préfixe.
- **Environnement :** un message en tête de conversation (cwd, shell, OS, date, branche), figé par
  session. Il vient après le contexte projet, parce qu'il diffère d'un worktree à l'autre : un bloc à
  part, après le point d'arrêt 1 h du contexte projet, jamais dans le prompt système. Une session sans
  fichier d'instructions n'a pas de contexte figé. Une session journalisée avant ce bloc garde le cwd
  à la fin de son prompt système, pour ne pas changer son préfixe.
- **Messages système d'un tour :**
  - les rappels (mode plan, unattended, statut, wrap-up, notifications) et les consignes de type de
    pas passent en messages `role: system`, avec `clear_at` quand ils ne valent que pour un tour ;
  - chez OpenAI, en `developer` et `configuration_update` ;
  - sans support, une phrase dans la couche de famille et un message utilisateur balisé, jamais un
    texte collé à un `tool_result`.
- **Consignes par type de pas :** chaque type de pas apporte ses consignes de comportement dans le
  même message que son changement d'effort (ADR 0014) :
  - « continue jusqu'à la preuve » en boucle d'outils ;
  - « vérifie par un vrai test » en preuve ;
  - l'hypothèse avant le correctif en débogage.

  Le noyau ne garde que l'essentiel.
- **Budget :** ni compteur ni budget dans le contexte en temps normal. Le modèle n'est prévenu qu'aux
  seuils où il doit agir (85 et 95 % du quota, 80 % du budget d'un ticket, compaction imminente).
- **Rédaction :**
  - ton normal, le pourquoi expliqué, des exceptions nommées, sans majuscules ni MUST ;
  - `tmrw doctor prompt` audite aussi tes fichiers (contradictions, cautions empilées, consignes
    obsolètes, plus de 200 lignes) et propose des corrections sans rien écrire seul.
- **Versionnage et validation :**
  - noyau, couches, table et consignes de pas sont des fichiers versionnés dans le binaire, et la
    version est inscrite au journal de chaque session ;
  - tout changement passe au banc en A/B (réussite, coût, hit du cache, sur-outillage) avant d'être
    adopté ;
  - l'optimisation automatique (GEPA) viendra une fois le banc stable, et ses propositions passeront
    par le même A/B.

## Alternatives considered

- **Tout dans une chaîne système figée par session (le fork) :** simple. Contre : les changements
  attendent la compaction, le texte du projet est mêlé au noyau, et les bascules de mode cassent la
  réflexion.
- **Rappels greffés au dernier message utilisateur :** marche partout. Contre : ils peuvent être pris
  pour une injection, et rien ne les nettoie.
- **Un fichier par modèle (Codex, opencode) :** réglage fin. Contre : les fichiers divergent et
  chaque correction est à reporter partout.
- **Prompt unique :** simple. Contre : il ignore les sensibilités documentées de chaque famille.
- **Consignes de comportement toutes dans le noyau :** toujours en cache. Contre : chacune coûte sur
  chaque pas, même là où elle n'apporte rien.
- **Budget toujours visible :** le modèle s'organise. Contre : il écourte ou se presse, et le coût
  baisse quand on le retire.
- **Partir du prompt de Codex :** public et optimisé. Contre : écrit pour GPT, à réadapter pour
  Claude.
- **Validation manuelle :** rapide. Contre : un ajout peut coûter sans rien gagner, sans qu'on le
  voie.

## Consequences

- L'historique devient en ajout seul : hors masquage et compaction (ADR 0007), rien ne réécrit un
  message passé. Les bascules de mode et d'effort ne cassent plus la réflexion.
- Le contexte projet se place derrière le préfixe partagé, donc deux projets partagent aussi le noyau
  en cache.
- Les prompts deviennent du code testé : snapshots des octets et A/B au banc. Un changement de prompt
  coûte un passage au banc.
- La table par modèle et le support des messages système en cours de conversation (en beta pour
  certaines options) sont à tenir à jour à chaque sortie de modèle.
- La parité exige de reproduire les comportements que Claude Code obtient par ses fragments de
  prompt. La matrice de parité les vérifie au comportement, pas au texte.
