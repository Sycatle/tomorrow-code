---
id: 0014
title: Un Router natif conçu autour du cache, qui règle l'effort à chaque tour et ne change de modèle qu'aux frontières de contexte, sur un coût espéré appris
status: accepted
spec: 1
paths: ["crates/tmrw-core/src/router/**"]
---

## Context

Le Router du fork classe chaque message par seuils fixés à la main et change de modèle en cours de
session sur une heuristique. Il ignore le coût d'un échec. On ne réutilise pas llm-router. Les faits
(docs Anthropic, OpenAI et Claude Code, arXiv 2610.19292, OpenRouter, vérifiés le 2026-11-27) :

- **Cache propre au modèle et à la vitesse :** changer de modèle, ou passer en fast mode, fait relire
  tout l'historique sans cache, au tarif d'écriture (1,25× ou 2×), alors qu'une lecture coûte 0,1×,
  voire 0,05× sur Opus 5.5 et Sonnet 5.5.
- **Effort sans casse :** changer l'effort par un message `role: system` (Anthropic, modèles
  récents) ou un item `configuration_update` (OpenAI) garde le préfixe. Le changer au niveau de la
  requête invalide les messages.
- **Sens du changement :** un passage vers le bas se rembourse en environ 2 appels. Vers le haut, il
  n'est jamais rentable dans les conditions testées.
- **Advisor :** il lit tout le transcript, n'est pas mis en cache dans Claude Code, et les gains
  publiés sont faibles (+1,7 point pour environ 2,1× le coût ; -7 points ailleurs).
- **Sous-agents :** ils ont leur propre cache. Un fork sur le même modèle lit celui du parent.

## Decision

- **Deux leviers :**
  - l'effort se règle à chaque tour, sans coût de cache ;
  - le modèle ne change qu'aux frontières de contexte : nouvelle session, sous-agent, compaction,
    cache expiré, session par critère ;
  - un passage vers le bas en cours de session n'est permis que si le calcul montre qu'il est
    remboursé, et jamais vers le haut.
- **Effort par type de pas :**
  - plan, première tentative, boucle d'outils, débogage après un échec, preuve et revue ont chacun
    leur effort, ajusté en cours de tour par message système, avec une hystérésis ;
  - l'estimateur choisit conjointement la paire (modèle, effort), car un modèle moins cher en effort
    fort bat souvent un gros modèle en effort faible ;
  - les signaux du tour ajustent l'effort : tests en échec, appels répétés, stagnation ou édition
    annulée le font monter, une série de réussites le fait redescendre ;
  - le modèle peut demander plus d'effort par un outil, accordé ou refusé selon le budget ;
  - les sous-agents prennent l'effort de leur rôle, sans héritage du parent ;
  - `/effort` force un niveau jusqu'à nouvel ordre, et les mots-clés de Claude Code (`ultrathink`…)
    valent pour un tour. Un plancher et un plafond se règlent par ticket ou par projet ;
  - effort, tokens de réflexion et issue sont journalisés par pas.
- **Escalade en trois barreaux :** l'effort d'abord, puis le brief, puis le modèle fort, chacun avec
  un plafond de tentatives. L'inbox est le dernier recours. Pour le brief, l'exécutant qui bloque
  produit un brief borné (état, tentatives, preuves en échec). Un sous-agent fort le traite dans un contexte neuf et rend sa réponse ou son correctif. Si
  l'échec persiste, la session suivante du critère part sur le modèle fort. L'advisor reste une option
  jugée au banc.
- **Coût espéré appris :** pour chaque option, coût = tokens selon l'état du cache (chaud, froid, TTL)
  + P(échec) × coût de reprise, sous une cible de qualité. P(réussite) par type de tâche, modèle et
  effort part du banc, puis est mise à jour par les issues du journal (estimation bayésienne par
  cellule, exploration prudente). Chaque décision est journalisée avec son calcul.
- **Monnaie :**
  - sur abonnement, le coût est pondéré par l'occupation des fenêtres de 5 h et 7 j (prix fictif
    croissant), ce qui pilote aussi le wrap-up et le report du travail lourd ;
  - sur clé API, il est compté en dollars ;
  - les deux s'additionnent quand les deux sont configurés.
- **Provider d'abord :** les paliers sont définis par provider. Le provider ne change que sur panne ou
  quota épuisé, avec un handoff compacté par le modèle de destination.
- **Flotte :** peu de modèles actifs, pour garder chauds leurs préfixes partagés. Un préfixe n'est
  préchauffé sur un modèle que si plusieurs agents l'utiliseront. Le fast mode se décide au début de
  la session.
- **Signaux :** Jev, ou à défaut le petit modèle, les produit aux frontières seulement, et leur coût
  entre dans le calcul.

## Alternatives considered

- **Porter le Router du fork :** déjà écrit et connu. Contre : seuils à la main, changements de modèle
  en cours de session sans calcul de rentabilité, aucun apprentissage sur les issues.
- **Déléguer à llm-router :** moins de code. Contre : il ne voit ni le cache, ni le journal, ni le
  quota.
- **Modèle par tour avec calcul de rentabilité :** le plus flexible. Contre : la montée en cours de
  session n'est presque jamais rentable, et le calcul dépend d'une estimation fragile des tours
  restants.
- **Modèle fixe par session :** simple. Contre : une session longue reste sur un modèle mal adapté.
- **Advisor par défaut :** natif. Contre : cher sur un long contexte, réservé à Claude, gains faibles.
- **Règles déclaratives :** prévisibles. Contre : le même défaut que les seuils du fork, sans
  apprentissage.
- **Effort fixé par session ou par tour :** c'est ce que font la plupart des outils. Contre : la
  réflexion est dépensée sur les pas mécaniques et manque sur les pas décisifs.
- **Escalade directe vers le modèle fort :** plus rapide sur les vrais murs. Contre : plus cher sur les
  blocages que plus de réflexion aurait résolus.
- **Compter en dollars seuls :** simple. Contre : ignore que la vraie limite d'un abonnement est la
  fenêtre de quota.

## Consequences

- Le Router devient mesurable : chaque choix a un calcul et une issue, que le cockpit et le banc
  exploitent.
- L'architecture autonome (une session par critère, sous-agents) crée des frontières naturelles, donc
  le changement de modèle est presque toujours gratuit.
- Avec peu de données, les estimations restent proches des a priori du banc : le banc doit couvrir les
  types de tâches courants.
- Les règles d'invalidation propres à chaque modèle (effort par message, minimums cacheables)
  vivent dans une table par modèle, à tenir à jour.
