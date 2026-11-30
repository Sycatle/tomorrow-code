---
id: 0007
title: Le contexte est une projection déterministe du journal, construite pour maximiser le cache et minimiser les tokens
status: accepted
amended_by: 0018
spec: 1
paths: ["crates/tmrw-context/**", "crates/tmrw-tools/**"]
---

## Context

C'est la priorité d'ingénierie n°1, jugée au banc sur le rapport qualité, perf et coût.

- **Coût d'une requête :** il dépend surtout du préfixe relu. Une lecture en cache coûte 0,1× le
  prix de base, une écriture 1,25× (TTL 5 min) ou 2× (TTL 1 h). Un octet qui change dans le préfixe
  invalide tout ce qui suit.
- **Gains mesurés :**
  - masquage des vieilles sorties : coût divisé par deux (arXiv 2508.21433) ;
  - recherche d'outils : -85 % de tokens d'outils ;
  - appel programmatique : -37 % sur les tâches complexes.
- **Orientation :** Anthropic recommande l'orientation juste à temps plutôt que le préchargement.
- **Agents parallèles :** avec des dizaines d'agents, chaque préfixe qui diverge se paie à nouveau en
  écriture.

## Decision

Le contexte est géré côté client par `tmrw-context`, comme une fonction pure du journal.

**Préfixe et cache :**
- **Ordre figé :** outils du noyau, système canonique, contexte projet stable, environnement, puis
  consigne de rôle et historique. Les données dynamiques (état git, notifications, todo) arrivent en
  messages système en cours de conversation, toujours en fin de contexte, et l'historique reste en
  ajout seul (ADR 0015).
- **Préfixe partagé :** outils, système et contexte projet sont identiques octet pour octet pour tous
  les agents et tous les rôles d'un projet. Les consignes de rôle arrivent en message.
- **TTL adaptatif :** 1 h pour le préfixe partagé et quand l'agent attend (décision, CI, outil long),
  5 min quand il enchaîne. Les points d'arrêt 1 h précèdent toujours les points 5 min.
- **OpenAI :** `prompt_cache_key` par préfixe de projet.
- **Diagnostic :** chaque cache-miss est journalisé avec sa cause, et le taux de hit est suivi au
  cockpit.

**Outils :**
- **Noyau fixe :** une douzaine d'outils dans un ordre figé.
- **Outils différés :** MCP et outils rares passent par la recherche d'outils native (`defer_loading`)
  et s'ajoutent sans casser le cache. Un repli BM25 maison sert les modèles locaux et les providers sans
  recherche native.
- **Code mode local :** QuickJS via rquickjs, sans accès au système de fichiers ni au réseau. Le
  script appelle nos outils sous notre politique, et seul son résultat final, borné, entre en contexte.

**Sorties :**
- **Plafonds alignés sur Claude Code :** Bash à 30 000 caractères, puis fichier et aperçu de 2 000 ;
  Read à 25 000 tokens en vue partielle ; MCP à 25 000 tokens, fichier au-delà de 50 000 caractères.
  La troncature est actionnable, et l'ANSI et les barres de progression sont retirés.
- **Diff-aware :** une relecture d'un fichier inchangé dit « inchangé », une relecture d'un fichier
  modifié renvoie le diff, et les éditions renvoient le diff seul.
- **Erreurs d'outils :** courtes.

**Orientation :**
- juste à temps, sans repo map ni index de graphe ;
- le Grep est orienté agent : il donne le bloc englobant et la position, et résume en une ligne les
  résultats déjà vus dans la session ;
- les symboles et diagnostics viennent du LSP paresseux.

**Longues sessions :**
- les vieilles sorties d'outils sont d'abord masquées, par lots, en références restaurables au
  journal ;
- puis une compaction structurée par petit modèle, en gardant les N derniers tours, au seuil
  min(80 % de la fenêtre, plafond tarifaire), de préférence quand le cache est déjà froid ;
- le préfixe partagé n'est jamais touché ;
- les fonctions serveur (context-editing, compaction) sont activables par modèle si le banc le
  justifie.

## Alternatives considered

- **Prompt système par rôle :** pilotage plus fort. Contre : un cache par rôle, donc autant d'écritures.
- **Repo map budgétée (type Aider) :** moins d'exploration. Contre : elle change avec le code et
  reconstruit le cache à chaque session, et il faut tree-sitter.
- **Index de graphe (type graphify) :** une vue d'architecture. Contre : coût LLM, fraîcheur, recouvre
  le LSP, et aucun gain publié pour un agent de code. Il reste un skill externe.
- **Pings de maintien du cache :** utiles pour des attentes courtes, souvent plus chers que le TTL 1 h.
- **Appel programmatique Anthropic :** rien à construire. Contre : réservé à Claude, exécuté hors de
  notre politique, et son support via OAuth est incertain.
- **Compaction serveur seule :** moins de code. Contre : moins de contrôle sur le préfixe et sur ce qui
  est gardé, et elle dépend du provider.

## Consequences

- Les octets du préfixe deviennent une interface : des tests snapshot les figent, et tout changement
  volontaire est visible en revue.
- Le masquage modifie l'historique et casse le cache à partir de ce point. Il se fait donc par lots, à
  des seuils, jamais à chaque tour.
- Une consigne de rôle en message pilote un peu moins fort qu'en système. Le banc le mesure.
- Le code mode ajoute un moteur JS embarqué, à tenir à jour et à sandboxer.
