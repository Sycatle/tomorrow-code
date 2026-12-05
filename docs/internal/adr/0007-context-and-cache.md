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

- **Coût d'une requête :** il dépend surtout du préfixe relu. Une lecture en cache coûte de 0,025× à
  0,1× le prix de base selon le modèle (0,1× sur la plupart, 0,05× sur Opus 5.5 et Sonnet 5.5, 0,025×
  sur Fable et Mythos : table de l'ADR 0018), une écriture 1,25× (TTL 5 min) ou 2× (TTL 1 h). Un octet
  qui change dans le préfixe invalide tout ce qui suit.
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
  min(80 % de la fenêtre, palier tarifaire du modèle s'il en a un), de préférence quand le cache est
  déjà froid (le socle livré compacte avec le modèle de la session et, sur les modèles à réflexion
  préservée, sans tour gardé : ADR 0018) ;
- le préfixe partagé n'est jamais touché ;
- les fonctions serveur (context-editing, compaction) sont activables par modèle si le banc le
  justifie.

**Longues sessions : ce que le lot contexte long a tranché.** Le journal garde chaque message
entier ; ce que la session envoie est une projection qu'il rejoue (voir plus bas).
- **Fenêtre et seuils :** la fenêtre vient de `Provider::capabilities(modèle).max_context`. Corrigé
  par l'ADR 0018 : la fenêtre de 1 M est la fenêtre **par défaut et sans en-tête** de Fable et Mythos,
  d'Opus et Sonnet 4.6+ et de Haiku 5.5 (200 000 pour les autres modèles Claude) ; le plafond de
  200 000 n'existe qu'aux deux paliers tarifaires, Haiku 5.5 au-delà de 100 000 tokens et Gemini 3.1
  Pro au-delà de 200 000. La compaction démarre à 80 % de la fenêtre, ou au palier du modèle s'il est
  plus bas. Claude Code compacte plus tard (fenêtre moins ~13 000 tokens) ; on garde ici la marge de
  l'ADR pour la réponse et la demande de résumé. Le seuil se mesure sur l'usage réel du dernier appel,
  plus l'estimation (octets / 4) de ce qui s'est ajouté depuis.
- **Masquage :** là où la règle de réécriture de l'ADR 0018 le permet (jamais sur les modèles à
  réflexion préservée ni sur OpenAI : un masquage y casse le contrôle de préfixe ou retire le
  raisonnement), dès que la conversation atteint 5/8 du seuil de compaction (100 000 tokens pour une
  fenêtre de 200 000, le déclencheur du context-editing d'Anthropic), les sorties d'outils plus
  anciennes que les 3 derniers résultats sont remplacées par une ligne qui nomme l'outil, l'appel et la
  taille. Seules les sorties texte d'au moins 1 Kio sont masquées (jamais un `tool_reference` ni un
  bloc d'outil serveur), et seulement si le lot libère au moins un dixième du seuil, de sorte qu'un
  masquage coûte un défaut de cache pour un gain qui le vaut. Le texte original reste au journal
  (`tmrw-store` : `Journal::tool_result`).
- **Compaction :** même modèle, mêmes système, outils, effort et clé de cache que la dernière
  requête, suivis d'une demande de résumé : le préfixe chaud est relu du cache. Pas de petit modèle
  ni de compaction à froid : les blocs de réflexion signés sont liés au modèle et un autre modèle ne
  relit pas le cache, ce qui coûte plus que ce que le résumé fait gagner. Le résumé suit les 9
  sections de Claude Code (analyse retirée), et la session reprend sur un message utilisateur « This
  session is being continued… ». Le message de contexte projet (ADR 0015) reste en tête, intact.
  Déclenchée au seuil, en plein tour, la compaction ne garde aucun message ; sur `Command::Compact`, elle
  garde les 2 derniers tours complets s'ils tiennent dans un dixième du seuil, sauf sur les modèles
  que la règle de réécriture de l'ADR 0018 protège, où elle ne garde aucun tour. Une compaction
  automatique n'est retentée qu'après un dixième de seuil de croissance, pour qu'une fenêtre trop
  petite pour son propre résumé ne compacte pas à chaque appel.
- **Journal :** la table `context_edits` (ajout seul, schéma 4) garde chaque édition (`mask`,
  `compact`) avec le nombre de messages validés avant elle. Une reprise rejoue les éditions sur les
  messages à ces positions avec le même code que la session (`History::apply`), donc elle reconstruit
  exactement la vue compactée.
- **Repoussé :** compaction sur erreur « prompt trop long » du provider (aucun `ErrorKind` pour elle),
  compaction à froid, petit modèle, faits (todo, fichiers lus) réinjectés dans le résumé, budget
  d'images, crochets PreCompact et PostCompact.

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
- La mémoire résidente d'une session suit la vue : ce qu'une compaction ou un chapitre clos retire de
  la vue quitte la mémoire (le journal garde tout et se relit par pages). Le banc de charge donne aux
  sessions la fenêtre réelle du modèle (1 M) et laisse masquer et compacter : cible de 25 Mo à 10 000
  tours (#59).
