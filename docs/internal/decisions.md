# Journal de cadrage

Cadrage du 2026-11-27. La spec `docs/internal/specs/1-tomorrow-code.md` et les ADR 0001-0013 en dérivent. En
cas de conflit, ce journal fait foi, et une décision plus bas remplace une décision plus haut.

## Principes produit

- **Motif :** performance et scalabilité d'abord, puis distribution en binaire unique.
- **Autonomie :** l'outil travaille seul. L'humain cadre et ne décide que de ce qui est vraiment
  important.
- **Enjeux :** productivité, visibilité sur l'avancée vers les objectifs, mesure.
- **Contrôle absolu :**
  - transparence totale ;
  - pilotage en direct ;
  - politique souveraine ;
  - plan de contrôle multi-agents (Claude Code et Codex CLI comme exécutants).
- **UX :** soignée et simple. Se distinguer de Claude Code, Codex et opencode par la simplicité et
  l'efficacité.
- **Indépendance :** harness indépendant, 100 % compatible avec l'écosystème (Claude Code, Codex,
  skills). L'orchestrateur et la méthode (skills, plugins comme tomorrow-dev) ont des responsabilités
  séparées.
- **Nom :**
  - produit : Tomorrow Code ;
  - commande : `tmrw`, avec des alias simples et mémorisables ;
  - dépôt : `tomorrow-code`, privé au départ. Le fork TS `sycatle/syacode` garde son nom ; il est gelé
    et ne reçoit que des correctifs.
- **Distribution :** usage personnel d'abord (Linux x86_64), public plus tard.

## Architecture

| Sujet | Décision |
|---|---|
| Base | Code neuf. Le fork TS sert de référence produit, codex-rs (Apache-2.0) de référence technique |
| Cohabitation | Binaire parallèle au fork TS, qui reste utilisable jusqu'à la bascule |
| Core | Commandes et flux d'événements typés uniquement, JSON serde de type JSON-RPC, transport pluggable |
| Exécution | Développement en local sur ce PC. Le produit doit être portable et facile à installer sur un VPS pour du 24 h/24 |
| Installation | Binaire statique musl, `tmrw daemon install` (systemd user), `tmrw remote add` (bootstrap SSH, sans copie de secrets) |
| Workspace | ~8 crates par domaine |
| Stockage | Journal append-only SQLite, rusqlite et un thread écrivain unique (group commit) |
| Providers | Anthropic Messages natif + client OpenAI-compatible (OpenAI, modèles locaux ; pas de llm-router) |
| Auth | Login OAuth propre à Tomorrow Code. Les clés API sont lues depuis l'auth.json du fork |
| Config | `tmrw.jsonc` séparé (utilisateur + projet), prioritaire. opencode.json reste lu pour l'existant |
| Dev loop | Local avec garde-fous (-j limité, profil dev allégé, sccache). Release et suites lourdes sur build-host |
| Perf | Remplacé par le banc dès la tranche 1 (voir plus bas). Les règles de conception restent |
| Socle | tokio, reqwest+rustls, serde, thiserror/anyhow, tracing dans un fichier, édition 2024, mimalloc, nextest+insta, ratatui+crossterm |

## Outils et exécution

| Sujet | Décision |
|---|---|
| Noms et schémas | Ceux de Claude Code en interne (Read, Edit, Write, Bash, Grep, Glob, Task, TodoWrite, WebFetch) ; mapping seulement pour GPT |
| Édition | str_replace pour Claude, apply_patch pour GPT |
| Bash | Un processus par appel, cwd et env suivis par le core, PTY à la demande |
| Recherche | Crates ripgrep embarqués (grep-searcher, ignore, globset) |
| Sandbox | Port Rust de la conception de srt (sandbox-runtime de Claude Code, Apache-2.0) : bwrap, seccomp (seccompiler), proxy HTTP/SOCKS embarqué avec filtrage par domaine. Schéma `sandbox` de Claude Code lu tel quel, règles Read/Edit/WebFetch fusionnées, bloc du fork converti |
| MCP | rmcp (SDK officiel), côté client |
| Git | git CLI partout |
| Index | Liste de fichiers incrémentale (ignore + notify) + LSP paresseux pour symboles et diagnostics |
| Undo | Dépôt git fantôme par projet, instantané à chaque tour |
| Isolation | Worktree dédié pour les agents qui écrivent ; les agents en lecture partagent celui du parent |
| Compaction | Résumé structuré par petit modèle + N derniers tours. Les vieilles sorties d'outils deviennent des références au journal. Préfixe intact |
| Tokens | Usage renvoyé par l'API + estimation calibrée, sans tokenizer embarqué |

## TUI

- Plein écran alterné, vue virtualisée.
- pulldown-cmark et syntect, avec des grammaires chargées paresseusement.

## Compatibilité écosystème

- **Hooks :** le format du fork (commande, HTTP, petit modèle, Jev) et les plugins Claude. La
  compatibilité Claude Code est maximisée.
- **Surfaces Claude Code :**
  - settings.json sur 3 niveaux (permissions, hooks au protocole exact, env) ;
  - commandes, agents, skills et plugins ;
  - CLAUDE.md complet (hiérarchie, `@imports`, rules) ;
  - statusline et output styles.
- **Headless :** compatible `claude -p` (stream-json, --resume, --allowedTools, --permission-mode),
  avec des extensions.
- **Modes de permission :** default, acceptEdits, plan et bypassPermissions, plus `auto`.
- **Primitives natives pour les plugins :**
  - des champs optionnels namespacés `tomorrow.*` dans le frontmatter (SKILL.md, agents) et dans
    plugin.json ;
  - une spec ouverte ;
  - les autres harness ignorent ces champs.
- **Daemon :** la méthode (quoi lancer, avec quel rôle) reste dans les plugins. La mécanique
  (supervision, heartbeat, résultats typés, quota, reprise, worktrees chauds) est dans le runtime.

## Productivité, visibilité, mesure

- **Hiérarchie :** objectif > epic > ticket > session. Stockage local d'abord (voir « Travaux » plus
  bas), qui remplace « GitHub source de vérité ».
- **Métriques :** coût, flux, qualité, autonomie.
- **Visibilité :** cockpit TUI et digest d'abord, puis web léger et desktop avant la bascule.
- **Sollicitation :**
  - une inbox de décisions asynchrone, avec une recommandation pour chaque décision ;
  - l'agent continue ses branches indépendantes en attendant ;
  - après un délai, la recommandation est appliquée si la décision est réversible.
- **Frontière de décision :** te remontent le cadrage (produit, design, archi non tranchés) et
  l'irréversible (données, interface publique, argent, sécurité, prod). L'agent décide le reste, merge
  compris quand les preuves sont vertes.
- **Budget :** un budget par ticket, avec une entrée inbox à 80 % et un arrêt propre à 100 %.
- **Accélérateurs :**
  - pool de worktrees chauds ;
  - estimation avant lancement ;
  - routage par phase ;
  - best-of-N sur tickets durs.
- **Canaux :** adaptateurs externes en JSON lignes sur stdin/stdout, webhook sortant fourni. Aucun
  canal compilé dans le binaire.

## UX

- **Accueil :** une ligne d'intention au-dessus du cockpit (À décider, En cours, Livré, avec le coût et
  l'avancée par objectif).
- **Profondeur :**
  - une même entrée, profondeur choisie automatiquement ;
  - une petite tâche part en mode direct, comme Claude Code (dossier courant, sans ticket, sans
    worktree ni cadrage) ;
  - une grosse tâche part en cadrage puis en travail autonome ;
  - le choix est annoncé, et une touche bascule dans les deux sens.
- **Mode direct :**
  - la conversation en plein écran, avec un bandeau cockpit d'une ligne ;
  - journal, mesure, politique et undo restent actifs ;
  - la preuve est suggérée, pas imposée.
- **Notions :** intention, travail, décision, livraison. Le reste (sessions, agents, worktrees, outils,
  payload) est visible au zoom.
- **Onboarding :**
  - détection automatique de Claude Code, Codex et opencode (skills, plugins, MCP, agents, clés) ;
  - un seul écran de confirmation, avec le login OAuth.
- **CLI :** anglais court, alias d'une lettre : `tmrw`, `tmrw "…"`, `d`, `s`, `l`, `p`, `x`, `-p`.
- **Clavier :** palette Ctrl-K, touches uniques contextuelles avec barre d'aide, `/` pour les commandes
  et les skills.
- **Zoom :** récit condensé et dépliable jusqu'au détail brut.
- **Langue :** catalogue EN (par défaut) et FR dès le début.
- **Style :** palette ANSI du terminal, un seul accent, mode contraste élevé.

### Principes directeurs (2026-11-28)

Chaque écran du TUI et du web est jugé sur ces quatre principes, dans cet ordre.

- **Contrôle :** l'utilisateur sait toujours ce que fait l'agent et peut agir à tout moment.
  - Interrompre, réorienter, annuler un tour (undo) et refuser restent à une touche, même pendant
    un stream ou une commande longue.
  - Ce qui va se passer (plan, todos, prochaine action risquée) est visible avant d'arriver.
  - Rien d'irréversible n'arrive sans être annoncé.
- **Agents perçus comme intelligents et productifs :** on montre le travail accompli, pas l'activité.
  - Le récit est formulé en intentions et en résultats (« corrige le parseur », « 3 fichiers
    modifiés, tests verts »). Pas de défilé d'appels d'outils bruts.
  - Chaque tour finit par un bilan court : ce qui a changé, ce qui est prouvé, coût et temps.
  - Les sous-agents parallèles se lisent comme une équipe : une ligne chacun, avec leur objectif et
    leur état.
  - L'attente est toujours expliquée (« lance les tests », « attend ta décision »). Pas de spinner
    muet.
- **Strict nécessaire, le reste à la demande :** chaque information affichée doit servir une décision
  ou rassurer.
  - Le détail (raisonnement, sorties d'outils, payload, calcul du router) est replié à un niveau,
    jamais supprimé.
  - Le même zoom marche partout : une ligne, puis le résumé, puis le brut.
- **Performance et scalabilité d'abord :** l'interface ne ralentit jamais, quelles que soient la
  taille de la session, le nombre d'agents ou la taille du dépôt.
  - Rendu virtualisé : seules les lignes visibles sont construites, et l'historique est lu dans le
    journal par pages.
  - Mémoire bornée par l'écran, pas par l'historique.
  - Le stream ne bloque jamais la saisie ; les rendus sont coalescés à la fréquence de l'écran.
  - Le web reçoit des deltas (SSE), jamais d'état complet. Une page de cockpit tient avec 50 sessions
    en direct.
  - Cibles mesurées au banc avec les autres :
    - première saisie ≤ 50 ms et ≤ 10 Mo par session (déjà en spec) ;
    - latence de frappe ≤ 16 ms pendant un stream ;
    - défilement fluide sur une session de 10 000 tours.

### Cadrage détaillé (2026-11-28)

- **Surfaces :** le TUI est l'outil quotidien et passe d'abord (tranche 3). Le web est un cockpit de
  supervision, pas un second client complet.
- **Conversation TUI :** épurée, pleine largeur, comme Claude Code. Raisonnement replié en une ligne,
  un outil par ligne (« Read src/main.rs (120 lignes) ») dépliable, diffs d'édition visibles, Ctrl-O
  pour tout déplier. Une touche ouvre un panneau latéral à la demande : fichiers modifiés, todos,
  sous-agents, contexte.
- **Ligne d'état permanente :** modèle et effort (avec la profondeur), compte nommé et occupation
  des fenêtres 5 h / 7 j (avertissement avant bascule), contexte utilisé et taux de cache, coût de
  la session (dollars ou équivalent de quota).
- **Clavier :** les touches de Claude Code à l'identique (shift+tab, Échap, double Échap, `@`, `/`,
  `!`, `#`), plus la palette Ctrl-K qui cherche commandes, skills, sessions, modèles et comptes.
- **Permissions :** encadré en ligne avec l'aperçu (diff, commande) ; oui, oui et toujours, non avec
  consigne. La règle « toujours » proposée est éditable avant d'être enregistrée.
- **Plusieurs sessions :** une seule à l'écran ; Ctrl-K ou une touche ouvre la liste (en cours, en
  attente de décision, finies) et y bascule. Ni onglets ni splits.
- **Cockpit web :** sessions en direct (suivre et répondre), inbox des décisions en un clic pensée
  pour le téléphone, coûts et quotas par compte, objectifs et tickets.
- **Stack web :** pages servies par le binaire `tmrw` (HTML, un peu de JS, mises à jour par SSE),
  embarquées dans le binaire. Pas de build JS séparé.

### Fonctions de contrôle (2026-11-28)

Ce qui suit vit dans le core (commandes et événements), pas dans le TUI, pour que le web, le daemon
et l'ACP en profitent aussi.

- **File de prompts :**
  - un prompt tapé pendant que l'agent travaille est un steer par défaut, injecté au prochain point
    sûr (entre deux appels d'outils, comme Claude Code) ;
  - il reste dans une file visible au-dessus de la saisie jusqu'à son injection : ↑ pour le reprendre
    et le modifier, le supprimer ou le réordonner ;
  - une touche le fait passer en file stricte, envoyé seulement à la fin du tour.
- **Retour en arrière :**
  - **rewind par tour :** double Échap liste les tours, puis restaure le code, la conversation ou les
    deux (dépôt git fantôme et journal) ;
  - **éditer un message passé :** crée une branche à ce point, l'ancienne reste consultable et on
    peut y revenir (le `parent_id` du journal v2 le permet déjà) ;
  - **régénérer autrement :** relancer un tour avec un autre modèle ou effort, comparer, garder le
    meilleur ;
  - **pause au point sûr :** suspendre sans tuer, regarder, puis reprendre ou réorienter.
- **Avant le travail :**
  - **plan éditable :** pour une tâche non triviale, plan et todos s'affichent avant l'exécution ;
    on modifie, retire une étape ou valide ;
  - **revue des diffs par hunk :** mode optionnel où les éditions restent en attente, acceptées ou
    refusées hunk par hunk avant d'écrire sur le disque ;
  - **garde-fous par prompt :** plafond attaché à un prompt (« 1 $ », « 10 min », « pas de push ») ;
    l'agent s'arrête proprement en l'atteignant ;
  - **prompt différé :** envoyé sur un événement (« quand les tests sont finis », « après cette
    tâche »).
- **Contexte et agents :**
  - **inspecteur de contexte :** ce qui occupe le contexte (fichiers, sorties d'outils, skills, MCP)
    avec son poids ; retirer ou épingler avant le tour suivant ;
  - **parler à un sous-agent :** envoyer une consigne à un sous-agent en cours depuis le panneau ;
  - **brouillons et historique :** la saisie non envoyée survit à un crash ou à un changement de
    session ; Ctrl-R cherche dans l'historique des prompts de tous les projets ;
  - **épingler pour la compaction :** un message ou une décision gardé mot pour mot quand l'historique
    est compacté.
- **Écarté pour l'instant :** la réécriture des prompts par un LLM avant l'envoi. Les modèles forts
  lisent bien les prompts humains ; un appel de plus coûte, ajoute de la latence et risque de déformer
  l'intention.

## Moteur, exécutants, méthode

- **Moteur natif :** il doit faire mieux que Claude Code (tokens, perf, succès). Il s'inspire des
  réimplémentations open source et des méthodes publiées (recherche en cours).
- **Exécutants externes :**
  - Claude Code et Codex en ACP d'abord, en headless (`claude -p`, `codex exec`) à défaut ;
  - `tmrw` s'expose lui-même en ACP.
- **Abonnement :** le moteur natif utilise l'OAuth de l'abonnement Claude. Le risque de blocage par
  Anthropic est accepté.
  - Plan B : à la première erreur d'auth typée « client non autorisé », les travaux en cours se garent
    et une décision part dans l'inbox (exécutant Claude Code, clé API ou autre provider). Le journal
    fait foi, rien ne se perd.
- **Méthode minimale intégrée :**
  - intention → questions groupées → plan court → exécution → preuves → livraison ;
  - un plugin la remplace entièrement.
- **Preuve :** imposée nativement avant « Livré » en travail autonome :
  - codes de sortie des vérifications déclarées (`tomorrow.proofs`, AGENTS.md, détection
    Cargo/package.json) ;
  - verdict du reviewer si configuré.
- **Licence publique :** FSL, qui bascule en Apache-2.0 après 2 ans.
- **Données :**
  - les secrets sont masqués avant le journal et avant le modèle ;
  - journal détaillé conservé 90 jours (réglable), métriques agrégées conservées indéfiniment ;
  - aucune télémétrie sortante.
- **Mises à jour :** `tmrw update` manuel, signé (minisign). Le daemon redémarre entre deux tours. Amendé le
  2026-12-05 : le daemon applique lui-même les mises à jour (voir « Distribution et mises à jour »).
- **Contexte :**
  - géré côté client par une projection déterministe du journal ;
  - d'abord masquage restaurable des vieilles sorties d'outils ;
  - puis compaction structurée au seuil min(80 % de la fenêtre, plafond tarifaire), groupée ;
  - les fonctions serveur (context-editing, compaction) sont activables par modèle si le banc le
    justifie.
- **Outils :**
  - un noyau fixe d'une douzaine d'outils, dans un ordre figé ;
  - MCP et outils rares différés (`defer_loading`), ajoutés sans casser le cache ;
  - la recherche est le `ToolSearch` client de Claude Code, qui répond par des `tool_reference` : pour
    Anthropic, c'est la recherche native (même texte d'outil, même cache que Claude Code ; les outils serveur de
    recherche d'Anthropic ne sont pas branchés). Son moteur BM25 sert tous les providers ; sans `tool_reference`,
    il décrit chaque outil en texte (décision L9-2 du 2026-12-03).
- **Travail long :** un registre JSON des critères (`passes`, liés aux preuves) et un fichier de
  progression. Une session par critère, qui commit puis s'arrête. Le harness est jetable, le journal fait
  foi.
- **Modèles :** un exécutant rapide, avec escalade par brief vers un modèle fort (voir Router ; cela
  remplace « conseiller fort via advisor »). Spec et plan sont écrits par le modèle fort, et l'effort
  est réglé par message.
- **Reprise de codex-rs :** pas de vendoring (crates non publiées, couplées aux internes de Codex,
  formats différents de Claude Code). Tout est réécrit en s'alignant sur Claude Code :
  - sandbox : port de srt (voir le tableau Outils et exécution) ;
  - politique : évaluateur maison des règles Claude Code, découpe des commandes par tree-sitter-bash ;
  - apply_patch : parseur V4A maison d'après la spec OpenAI, validé sur les cas de test de codex
    (repris avec attribution) ;
  - troncature : limites de Claude Code.
  codex-rs reste une référence technique et une source de cas de test.
- **Banc d'évaluation dès la tranche 1 :**
  - environ 30 tâches réelles, jouées par `tmrw` natif et par `claude -p` ;
  - corpus tiré de l'historique git de tes dépôts, façon SWE-bench : commit avec tests, retour au
    parent, intention donnée, tests du commit comme oracle. Tailles S et M, TS et Rust ;
  - mesure du succès, des tokens, du coût, de la durée, des erreurs d'outils, du taux de hit du cache et
    du comportement ;
  - perf suivie sans bloquer : ≤ 50 ms jusqu'à la première saisie, ≤ 10 Mo par session supplémentaire,
    50 sessions concurrentes ;
  - lancé à la demande et sur build-host. Cette décision remplace « mesurer plus tard ».
- **Adopté sans débat (issu de la recherche) :**
  - préfixe strictement déterministe, cache 1 h pour les sessions longues et 5 min pour le direct ;
  - diagnostics de cache-miss ;
  - troncature alignée sur Claude Code (Bash 30 000 caractères puis fichier et aperçu de 2 000 ;
    Read 25 000 tokens en vue partielle ; MCP 25 000 tokens, fichier au-delà de 50 000 caractères),
    avec consigne actionnable ;
  - erreurs d'outils courtes ;
  - bootstrap de l'environnement au démarrage, timeouts courts ;
  - notifications système injectées en cours de session ;
  - todo obligatoire en autonome ;
  - notification de conflit de fichiers entre agents parallèles.
- **Cache et contexte (priorité d'ingénierie n°1, jugée au banc sur le rapport
  qualité/perf/coût) :**
  - préfixe canonique partagé, octet pour octet, entre agents et rôles d'un projet ; les consignes de
    rôle arrivent en message ;
  - TTL adaptatif par point d'arrêt : 1 h pour le préfixe partagé et les attentes, 5 min quand
    l'agent enchaîne ;
  - code mode local (QuickJS via rquickjs, sandboxé), qui appelle nos outils sous notre politique ;
  - orientation juste à temps et Grep orienté agent (structure englobante, résultats déjà vus
    résumés), symboles via le LSP, pas de repo map ;
  - pas d'index de graphe : graphify reste un skill externe lancé à la main, hors du produit et du
    banc ;
  - données dynamiques en fin de contexte, lectures et éditions diff-aware, sorties filtrées ;
  - `prompt_cache_key` côté OpenAI, compaction de préférence quand le cache est froid ;
  - taux de hit du cache suivi au cockpit, miss expliqués.
- **Travaux :** local d'abord (journal `tmrw`). GitHub, puis GitLab, en adaptateurs de synchronisation
  dans les deux sens.
- **Politique :** syntaxe de permissions Claude étendue (chemins, réseau, frontière de décision),
  évaluée sur l'argv parsé (tree-sitter-bash, sémantique documentée de Claude Code). Amendé le
  2026-12-03 (L8-1) : les coûts sortent de la syntaxe et restent aux budgets ; les modèles passent par
  `Agent(model:…)`, une règle `Tool(param:value)` de Claude Code.
- **Remote :** le daemon écoute sur un socket Unix seul, joint par tunnel SSH. Aucun port exposé.
- **Parité avec le fork (« rien de moins ») :** une matrice de parité est tirée de `docs/fork/seams.md`
  et du backlog du fork. Chaque ligne reçoit un équivalent `tmrw` et une tranche, ou un remplacement
  explicitement meilleur. La bascule n'a lieu qu'à 100 %. La matrice inclut :
  - quota abonnement et wrap-up ;
  - wakeups, loop, schedule et workflow ;
  - Bash en arrière-plan et Monitor ;
  - sous-agents en arrière-plan et `inherit` ;
  - messagerie entre sessions, EnterWorktree et ExitWorktree ;
  - mémoire MEMORY.md ;
  - prompt suggestion, outil question, `plan_enter` et `plan_exit` ;
  - garde contre l'injection, classifieur du mode auto ;
  - pins et aperçu de compaction ;
  - widgets, Discord Rich Presence ;
  - WebSearch, formatters et diagnostics LSP après édition, reconnexion et OAuth MCP.
- **Parité avec Claude Code et Codex (strict minimum) :** toutes leurs fonctionnalités sont incluses,
  sans exception. La matrice de parité les liste à côté de celles du fork (inventaire du 2026-11-27 :
  Claude Code 2.1.332, Codex 0.172), chacune avec sa tranche. Une fonction réservée à une autre
  plateforme (macOS) entre dans la tranche qui ouvre cette plateforme. Moyens retenus :
  - navigateur et computer use par MCP (chrome-devtools, playwright, wayland), avec les commandes et
    drapeaux de Claude Code (`--chrome`, `/chrome`) qui les branchent ;
  - cloud : le daemon distant tient lieu de cloud, avec `tmrw teleport` (session, journal, worktree,
    branche) entre machines, et des routines cron et événementielles. Il est configurable et
    installable par quiconque a un VPS, sans service hébergé ;
  - OpenTelemetry, dictée vocale et agent teams (affichage tmux) inclus explicitement.
- **Router :** natif dans `tmrw`, sans llm-router. On repart de la logique du fork, mais repensée :
  routage relatif au provider et conçu autour du cache (le cache est propre à chaque modèle, donc
  changer de modèle en cours de conversation relit tout le contexte sans cache).
  - **Granularité :**
    - l'effort change à chaque tour, par message `role: system` (Anthropic) ou `configuration_update`
      (OpenAI), sans casser le cache sur les modèles qui le permettent ;
    - le modèle change seulement aux frontières de contexte : nouvelle session, sous-agent,
      compaction, cache expiré, session par critère ;
    - exception : un passage vers le bas en cours de session est permis si le calcul montre qu'il est
      remboursé sur les tours restants. Jamais vers le haut en cours de session.
  - **Escalade :** l'exécutant qui bloque produit un brief borné (état, tentatives, preuves en échec).
    Un sous-agent fort le traite dans un contexte neuf. Si l'échec persiste, la session suivante du
    critère part sur le modèle fort. L'outil advisor n'est pas le défaut : il lit tout le transcript,
    et les gains publiés sont faibles. Le banc le juge comme option.
  - **Calcul :** le coût espéré est appris. Les probabilités de réussite (par type de tâche, modèle et
    effort) partent du banc, puis sont mises à jour par les issues du journal. Le choix minimise
    coût selon l'état du cache + P(échec) × coût de reprise, sous une cible de qualité. Chaque décision
    est journalisée avec son calcul, et l'exploration reste prudente.
  - **Monnaie :** sur abonnement, le coût est pondéré par l'occupation des fenêtres de 5 h et 7 j
    (prix fictif croissant). Sur clé API, il est compté en dollars. Les deux s'additionnent.
  - **Provider :** les paliers sont définis par provider. Le provider ne change que sur panne ou
    quota épuisé, avec un handoff compacté par le modèle de destination.
  - **Flotte :** peu de modèles actifs, pour garder chauds leurs préfixes partagés. Un préfixe n'est
    préchauffé sur un modèle que si plusieurs agents l'utiliseront. Le fast mode se décide au début de
    la session (cache séparé).
  - **Signaux :** Jev, ou à défaut le petit modèle, les produit aux frontières seulement. Leur coût
    entre dans le calcul.
- **Effort :**
  - **Granularité :** l'effort varie par type de pas : plan, première tentative, boucle d'outils,
    débogage après un échec, preuve et revue. Il est ajusté en cours de tour par message système,
    avec une hystérésis.
  - **Décision :**
    - le niveau de base vient de l'estimateur, qui choisit conjointement la paire (modèle, effort)
      par type de pas ;
    - les signaux du tour l'ajustent : tests en échec, appels répétés, stagnation ou édition annulée
      le font monter, une série de réussites le fait redescendre ;
    - le modèle peut demander plus d'effort par un outil, que le Router accorde ou refuse selon le
      budget ;
    - tout est journalisé.
  - **Escalade :** d'abord l'effort, puis le brief vers un sous-agent fort, puis le modèle fort à la
    session suivante du critère. Chaque barreau a un plafond de tentatives, et l'inbox est le dernier
    recours.
  - **Rôles et quota :** les sous-agents prennent l'effort de leur rôle (explore bas, reviewer haut),
    sans héritage du parent. Quand la fenêtre de quota se remplit, l'effort baisse, sauf sur les pas
    décisifs.
  - **Contrôle :**
    - `/effort` force un niveau jusqu'à nouvel ordre, et le Router ne fait plus que conseiller ;
    - les mots-clés de Claude Code (`ultrathink`…) valent pour un seul tour ;
    - un plancher et un plafond se règlent par ticket ou par projet ;
    - l'effort courant est affiché au bandeau.
  - **Cache :** sur un modèle sans effort par message, l'effort ne change qu'aux frontières.
  - **Mesure :** effort, tokens de réflexion et issue sont journalisés par pas. Le cockpit montre la
    répartition et la réflexion gaspillée.
- **Jev :** service natif partagé (client unique, timeout, mode shadow, journal). Il sert au Router, au
  classifieur du mode auto, à la garde contre l'injection, au préchargement d'outils et au tri du
  masquage. Le petit modèle prend le relais en son absence.
- **Web et mobile :** un client web léger (cockpit, inbox, conversation, pilotage) sur le protocole du
  daemon, servi en local et joint par tunnel (SSH ou Tailscale), sans port public. Il est requis avant
  la bascule et complété par les canaux.
- **Surfaces de base d'opencode incluses dans la parité :**
  - agent GitHub et commande `pr` ;
  - serveur HTTP et SDK (sur le protocole du daemon) ;
  - app desktop (coque autour du web) ;
  - import et export de sessions, stats, liens de partage (vues du journal).
- **Ordre de construction :**
  1. `tmrw -p` natif minimal et banc contre `claude -p` ;
  2. journal, outils et contexte, itérés jusqu'à battre Claude Code ;
  3. TUI en mode direct ;
  4. daemon, cockpit, inbox, mesure et budgets ;
  5. autonomie (registre, preuves, worktrees chauds) ;
  6. exécutants ACP, canaux et remote. Le moteur natif doit battre Claude Code ; l'ordre sera tranché
  après la recherche.

## System prompts (2026-11-27, après recherche sourcée)

- **Ordre :**
  1. outils ;
  2. noyau ;
  3. couche de famille ;
  4. contexte projet en message ;
  5. environnement en message, figé par session ;
  6. rôle et historique, en ajout seul ;
  7. messages système du tour.

  Les éléments 1 à 3 sont partagés entre projets sur un même modèle (ADR 0015).
- **Dynamique :** l'environnement (cwd, shell, OS, date, branche) arrive en message en tête de
  conversation. Les rappels (plan, unattended, statut, wrap-up, notifications) arrivent en messages
  `role: system` en cours de conversation, avec `clear_at` pour un seul tour. Chez OpenAI, ils passent
  par `developer` et `configuration_update`. Aucun texte n'est collé à un `tool_result`.
- **Variantes :** un noyau commun, une couche courte par famille (Anthropic, OpenAI, locaux) et une
  table par modèle révisée au banc à chaque sortie.
- **Projet :** CLAUDE.md, AGENTS.md et l'index de la mémoire sont livrés en message après le système,
  figés par session. Les rules à `paths:` se chargent à la demande. Une modification en cours de
  session est annoncée par un message système avec un diff court.
- **Style :** ton normal et pourquoi expliqué, sans majuscules ni MUST. `tmrw doctor prompt` audite
  aussi les fichiers de l'utilisateur et propose des corrections sans rien écrire.
- **Consignes de comportement :** elles sont liées au type de pas et arrivent dans le même message
  que le changement d'effort. Le noyau garde l'essentiel.
- **Budget :** il n'est pas montré au modèle, sauf aux seuils d'action (85 et 95 % du quota, 80 % du
  budget d'un ticket, compaction imminente).
- **Source :** le prompt du fork est réécrit. Celui de Claude Code sert de référence de comportement,
  sans être copié.
- **Validation :** les prompts sont versionnés et leur version est inscrite au journal. Un changement
  n'est adopté qu'avec un A/B du banc. GEPA viendra une fois le banc stable.
- **Ordre de construction :** 7 tranches. La 7e, « parité et bascule », comprend le web léger, le
  desktop, l'API HTTP et le SDK, ainsi que les intégrations. La bascule a lieu à 100 % de la matrice.
  Cette décision remplace l'ordre en 6 étapes ci-dessus.

## Périmètre de la parité (2026-11-27, revue de la matrice)

- **Services hébergés sans équivalent local** (Claude Design, Slides, Artifacts hébergés, Claude dans
  Excel, Figma et Teams, apps ChatGPT, comptes et facturation des éditeurs) : section « hors
  périmètre » de `docs/internal/parity.md`, exclue du comptage des 100 %. La règle de parité vaut pour le
  harness, pas pour les services cloud d'un éditeur.
- **Cosmétique :** spinner et astuces sont gardés (tranche 3, ils font découvrir les fonctions). Pets,
  radio et stickers sont hors périmètre.
- **Statut `remplacé` :** il ne laisse rien à construire hors d'une autre ligne `à faire`. Un
  remplacement qui reste à livrer (Router natif, partage par le client web, revue profonde sur le
  daemon) est `à faire`.

## Facturation Claude (2026-11-27)

- **Abonnement d'abord, jamais la facturation API par défaut :** le provider Anthropic utilise l'OAuth
  de l'abonnement Claude (token `sk-ant-oat01-`), réutilisé depuis le fork ou Claude Code sans
  nouveau login. Une erreur d'auth arrête le travail avec un message explicite ; aucune bascule
  silencieuse sur une clé API. La clé API est un opt-in explicite et `ANTHROPIC_API_KEY` est ignorée
  par défaut (ADR 0004).

## WebFetch et navigateur (2026-11-28)

- **WebFetch sans navigateur :** comme Claude Code, un GET HTTP, une conversion HTML vers markdown et
  une extraction par petit modèle (#18). Aucun Chromium ni moteur embarqué : cela tiendrait mal les
  cibles de démarrage à froid et de mémoire.
- **Repli pour les pages rendues en JS :** item séparé, plus tard. Candidat : le binaire externe
  Obscura (`obscura fetch --dump markdown`), détecté dans le PATH, jamais une dépendance obligatoire,
  et jamais son build « stealth » (contournement anti-bot contraire à la politique WebFetch).
- **Tranche 7 :** Obscura (serveur MCP intégré, CDP) est évalué comme backend navigateur à côté de
  chrome-devtools et playwright, sur la fidélité du rendu.

## Écosystème .claude (2026-11-28)

- **Compatibilité complète, avancée en tranche 2 :** skills, hooks, agents, commandes slash et
  plugins écrits pour Claude Code marchent tels quels dans tmrw (#34 à #37). Validation sur une
  copie du `~/.claude` réel de l'utilisateur, comparée à `claude -p`, en plus des tests sans réseau.
- **Plugins :** tmrw charge les plugins installés par `claude` ; l'installation et les marketplaces
  restent faites par `claude plugin`. Amendé le 2026-12-02 : `tmrw plugin` et `tmrw plugin marketplace` installent
  aussi, dans les mêmes fichiers que `claude plugin` (#214, #218), pour se passer de `claude`.

## Providers et comptes (2026-11-28)

- **Agnostique du provider et du modèle, spécialisé selon le choix (ADR 0016) :** adaptateurs natifs
  Anthropic, OpenAI Responses (clé et ChatGPT), Gemini (clé et Google), plus OpenAI-compatible pour
  le reste. Profils par famille de modèles : prompt, format d'édition, cache, effort.
- **Plusieurs comptes par provider :** comptes nommés (cas réel : Claude Ultra et Max), choix par
  `--account` ou config, bascule sur le compte suivant à l'épuisement d'une fenêtre de quota, jamais
  vers une clé API sans opt-in. Répartition de charge entre comptes par le router : gardée en tête,
  pas livrée maintenant.
- **Ordre :** après #31 et #32, avant l'écosystème `.claude`.
- **Modèles locaux (Ollama) :** n'importe quel modèle servi par Ollama, par l'adaptateur
  OpenAI-compatible, avec un profil adapté (prompt court, jeu d'outils réduit, réparation des appels
  d'outils au JSON cassé, fenêtre de contexte lue dans Ollama, coût nul). Pas d'essai réel pour
  l'instant : ni Ollama installé, ni abonnement OpenAI ou Gemini ; #40 et #41 sont validés contre un
  faux serveur.
- **Livré (#41) :** adaptateurs Gemini natif et OpenAI-compatible, profils Gemini, petit modèle
  local et générique. Routage : `gemini-…` vers Gemini, `endpoint/modèle` (`ollama/qwen3:8b`,
  `openrouter/openai/gpt-5`) vers l'endpoint nommé de `tmrw.jsonc`, `--oss` et `--local-provider`
  vers Ollama ou LM Studio. Les clés API ne sont jamais lues dans `GEMINI_API_KEY`,
  `GOOGLE_API_KEY` ni `OPENAI_API_KEY` : `tmrw login --api-key --account`, ou la variable nommée par
  `api_key_env` pour un endpoint. Jamais essayé contre une API réelle ; fixtures réelles reprises du
  fork là où elles existent, le reste écrit à la main (liste dans l'en-tête des tests).

## Performance, concurrence et qualité (2026-11-28, après audit)

L'audit du 28/11 (commit `69a8476`) montre que le core n'est pas prêt pour des sessions longues et
simultanées. État partagé entre sessions, canal d'événements unique, historique entier copié 5 à
6 fois par requête, runtime `current_thread` avec I/O bloquantes, journal hors ADR 0003. Les lots de
remise à niveau passent avant l'écosystème `.claude` (#34 à #37).

- **Runtime :** tokio multi-thread, 2 à 4 workers. Les I/O bloquantes et la sérialisation lourde
  sortent de l'exécuteur. Une session est une tâche avec son jeton d'annulation, ses tâches filles
  (shells, sous-agents, MCP) et son propre canal d'événements ; l'arrêt est en cascade.
  `panic = "unwind"` : une session qui panique ne tue pas les autres.
- **Historique :** chaque message est sérialisé une fois, à l'ajout, en JSON canonique partagé
  (`Arc`). Une requête assemble ces fragments sans copie ; les octets restent identiques d'une
  requête à l'autre pour le cache de prompt. Une vue typée sert l'affichage.
- **Mémoire résidente :** bornée par la fenêtre de contexte projetée (ADR 0007 : projection,
  masquage, compaction), pas par l'historique. Le reste se lit dans le journal par pages. Les
  sorties d'outils sont plafonnées à la source.
- **Journal :** une base SQLite, un thread écrivain unique avec écritures groupées, un pool de
  lecteurs et lecture paginée (ADR 0003). Le core journalise lui-même, au fil de l'eau.
- **Sous-agents :** des sessions filles complètes, qui passent par `Command` et `Event`. Elles sont
  journalisées au fil de l'eau, visibles et pilotables dans le TUI et le web, et annulées avec leur
  parent.
- **Cibles :** ≤ 10 Mo de mémoire privée par session supplémentaire au repos, et ≤ 25 Mo à
  10 000 tours avec 50 sessions actives ; première saisie ≤ 50 ms.
- **Garde de performance :** micro-bancs sur les chemins chauds, plus un banc de charge (50 sessions,
  10 000 tours, faux provider) qui mesure la mémoire, la latence et les allocations. Ils tournent
  en local avant chaque fusion ; une régression de plus de 5 % ou une cible dépassée bloque.
- **Garde de performance, métriques stables (2026-11-29) :** le seuil de 5 % s'applique aux
  instructions utilisateur retirées (`perf_event_open`, noyau exclu), à la mémoire et aux allocations ;
  le temps mural est mesuré, affiché et gardé dans la base, mais ne bloque que contre sa cible absolue
  (première saisie ≤ 50 ms), jamais sur sa croissance relative. Raison : le changement de fréquence du
  CPU sur la machine de dev fait varier de plus de 3 fois des mesures de quelques ms entre deux runs.
- **Lints :** dans `[workspace.lints]`, clippy pedantic et un choix de lints nursery en
  avertissement, `missing_docs` et `unwrap_used` (hors tests) interdits, `unsafe_code` interdit.
  Toute exception porte un `#[expect(..., reason = "...")]`. La dette se résorbe crate par crate,
  dans chaque lot qui touche la crate, puis devient bloquante.
- **Documentation :** doc de crate et de module (rôle, invariants, qui appelle qui), rustdoc sur
  tout item public (erreurs, garanties de concurrence), et un `docs/architecture.md` vivant (carte
  des crates, flux d'un tour, modèle de mémoire et de concurrence). Les ADR gardent les décisions
  et sont amendés dans le lot qui change leur sujet.
- **Séquence :** le banc de charge et le profil release d'abord, pour fixer la base de référence ;
  puis, en série et chacun mesuré contre elle : isolation des sessions, journal, runtime,
  historique, projection, provider, frontière du core, qualité.

## Sécurité sans perte de productivité (2026-11-28)

Principe : la sécurité retire des questions au lieu d'en ajouter. Le sandbox et les règles tranchent
ce qu'ils savent trancher ; l'humain n'est dérangé que pour l'irréversible ou l'inconnu. Complète
l'ADR 0010.

- **Tout accepter :** le mode `bypassPermissions` (`--dangerously-skip-permissions`) reste disponible
  pour l'autonomie : plus aucune question. Le sandbox reste actif par défaut dans ce mode (fichiers
  hors du dossier de travail et domaines non autorisés restent fermés) ; le couper demande un choix
  explicite. Le masquage des secrets et l'audit restent actifs dans tous les cas.
- **Accepter ce type de demande à l'avenir :** chaque question de permission propose, en plus de
  « oui une fois » et « non », d'accepter automatiquement les demandes du même type. On choisit :
  - la portée : cette session, ce projet (settings locaux du projet) ou partout (settings
    utilisateur) ;
  - la largeur : cette commande exacte, le motif proposé (par exemple `Bash(npm test:*)`,
    `WebFetch(domain:docs.rs)`) ou tout l'outil.
  La règle générée s'affiche et reste modifiable avant d'être enregistrée, dans la syntaxe Claude
  Code, donc lisible par `claude` aussi.
- **Posture par défaut :** sandbox actif. Une commande qui tourne dedans (dossier de travail, réseau
  filtré par domaine) passe sans question. On demande seulement pour sortir du sandbox, pour
  l'irréversible (push, suppression hors du dépôt, déploiement) et pour un domaine inconnu.
  Amendé le 2026-12-02 (#68) : le sandbox reste actif par défaut, mais Bash demande comme dans Claude Code ;
  passer sans question dans le sandbox demande d'activer soi-même `sandbox.autoAllowBashIfSandboxed`. tmrw n'est
  jamais plus permissif que Claude Code par défaut.
  Précisé le 2026-12-02 : un dépôt peut durcir le sandbox (l'activer, ajouter des interdits), jamais le relâcher.
  `excludedCommands`, `allowAllUnixSockets`, `allowNestedUserNamespaces`, `allowWrite` et la désactivation ne sont lus
  que dans les réglages de l'utilisateur (`~/.claude`, `~/.config/tmrw`), de la même façon pour les deux.
  Le dialogue « Yes, and don't ask again » : Tab ouvre la règle pour la modifier, Tab dans l'éditeur change la portée
  (projet, utilisateur, session), Échap revient aux choix. Une règle qui semble contenir un secret est gardée pour la
  session seulement, sans être écrite, comme dans Claude Code.
- **Juge en zone grise :** en autonome, ce que règles et sandbox ne tranchent pas (commande hors
  règles, action après un contenu non fiable) passe par un juge au lieu de remonter à l'humain.
  - Backend enfichable : un petit modèle rapide, ou Jev (TypeSafe, classifieur structuré déjà
    utilisé par le fork, `packages/fork/src/jev.ts`), avec les modes `off`, `shadow` et `on`.
  - Contrairement au fork, le juge de sécurité échoue fermé : un appel en échec ou hors délai
    devient une question (ou une entrée d'inbox en autonome), jamais un accord.
- **Secrets, niveau maximal :**
  - lecture refusée sans accord explicite sur tout fichier qui ressemble à un secret, `.env` du
    projet compris, ainsi que les magasins connus (`~/.ssh`, `.credentials.json`, `auth.json`,
    trousseaux) ;
  - l'accord se donne par fichier et par projet, une fois, pour ne pas redemander ;
  - les motifs de secrets connus (clés API, JWT, tokens) sont masqués dans le journal, l'affichage et
    ce qui part au modèle ;
  - les variables d'environnement sensibles sont retirées des commandes.
- **Injection de prompt :** tout contenu externe (WebFetch, WebSearch, MCP, issues, mails) est marqué
  non fiable. Après un tel contenu, une action d'exfiltration (réseau vers un nouveau domaine,
  écriture hors du projet, envoi) passe par le juge ou une question, le temps du tour. Le reste
  continue normalement.
- **Code tiers :** à la première ouverture d'un dépôt, un seul écran liste ce qu'il veut exécuter
  (hooks, serveurs MCP, commandes de statut, plugins activés par le projet). On valide une fois.
  L'empreinte est mémorisée et on ne redemande que si le contenu change. Les configs de
  l'utilisateur sont de confiance d'office.
- **Friction mesurée :** le banc compte les questions de permission, les refus et les échecs dus au
  sandbox par tâche. Une régression de friction bloque comme une régression de performance. Une
  commande propose les règles qui auraient évité les questions récentes.
- **Audit :** chaque décision de sécurité est un événement du journal. Cela couvre la règle
  appliquée, le sandbox, le juge et sa raison, l'accord humain, le secret masqué et le contenu non
  fiable. Le cockpit a une vue « sécurité » et `tmrw audit` interroge ces événements.

## Ordre de la suite (2026-11-29)

- **Ordre des blocs :** performance (#54 à #62), puis sécurité, puis écosystème `.claude` (#34 à
  #37), puis TUI. L'architecture est posée avant que hooks, plugins et TUI ne s'y branchent.
- **#55, #56 et #57 en une seule PR :** isolation des sessions, journal en service et runtime
  multi-thread touchent les mêmes fichiers du core. Une refonte unique évite le code intermédiaire
  jetable ; le banc de #53 est passé à la fin, et le rapport détaille l'effet de chaque partie.
- **Sécurité avant `.claude` :** hooks et plugins exécutent du code tiers. Le sandbox par défaut,
  la confiance par projet et le reste de la section précédente existent avant qu'on les charge.
- **Login Gemini CLI (#65) :** gardé et marqué expérimental. L'identifiant OAuth et la forme de
  l'API Code Assist sont vérifiés dans le code source de Gemini CLI. Même position que pour
  l'OAuth Claude vis-à-vis des conditions du fournisseur.

## Gemini et catalogue compatible (2026-11-29, #76)

- **`finishReason` inconnu :** erreur de type serveur qui nomme la valeur, pas de repli. Une valeur
  qu'on ne connaît pas ne se distingue pas d'un échec ; ce qui a déjà été streamé reste affiché.
  `CONTINUATION` (limite de jetons atteinte, réponse inachevée) vaut `MaxTokens`.
- **DeepSeek, tarif pointe :** le code n'a pas de prix dépendant de l'heure. On encode le tarif de
  pointe (le double du creux), pour que l'estimation ne tombe pas sous la facture.
- **Prix à échéance :** on encode le prix en vigueur le jour de la vérification, l'échéance est
  dans le commentaire. Gemini 4 Carbon et Argon doublent le 2026-12-01, Gemini 3.6 et 3.8 Flash le
  2027-01-01 : le tableau est à refaire à ces dates.
- **`onboardUser` :** suit `setup.ts` de Gemini CLI (palier par défaut de `allowedTiers`, palier
  gratuit sans projet, sondage de l'opération). Le sondage est borné à 2 minutes, là où Gemini CLI
  attend sans limite.

## Cadrage de la suite (2026-11-29, second tour)

- **Suivi :** GitHub Project « Tomorrow Code » (n° 10). Le champ `Ordre` donne la séquence, le champ
  `Bloc` le regroupement. « Go » prend le plus petit `Ordre` encore en `Todo`.
- **Banc comparatif (#87) après #59 et #79 :** mesurer avant que le contexte soit borné et que
  `CLAUDE.md` soit chargé pénaliserait tmrw sur les tâches longues et fausserait la comparaison.
- **Critères de la tranche 2 sans ticket :** ouverts en #79 à #86. #79 (`CLAUDE.md` dans le préfixe,
  absent jusqu'ici) part avec #59, avant le banc. Les autres suivent le banc, avant la sécurité.
- **#58 conditionnel :** fait seulement si le rapport de #87 montre une allocation ou un temps par
  tour au-delà d'une cible.

## Client web : direction et maquettes (2026-11-29)

État en vigueur, consolidé et tenu à jour : `docs/internal/specs/2-web.md`. Les sections ci-dessous restent l'historique.

- **Maquettes :** `web/mockups/`, HTML avec données factices et flux SSE simulé, sans build ni
  dépendance. Écrans : cockpit, inbox, session, nouvelle session, historique, livraison, comptes,
  objectifs, sécurité. Planches comparées : `directions.html`, `couleurs.html`.
- **Direction :** « Instrument », dense et précise, palette monochrome (neutres zinc). Elle remplace
  pour le web la règle « palette ANSI du terminal », qui reste celle du TUI.
- **Couleur :** seulement quand elle informe. Vert pour un succès, rouge pour un échec ou un geste
  irréversible, ambre pour un avertissement (quota ≥ 85 %, budget). Une décision en attente se
  repère par une pastille pleine, un titre en gras et un fond éclairci, sans couleur.
- **Typographie et icônes :** Inter et JetBrains Mono embarquées en woff2 (OFL), icônes Lucide
  inline (ISC). Dense sur desktop, cibles de 44 px et texte de 15 px sous 640 px.
- **Navigation :** rail sur desktop, onglets en bas sur mobile, palette Ctrl-K partout. Un hôte par
  page avec un sélecteur ; hors ligne, un bandeau et le dernier état grisé.
- **Cockpit :** liste groupée (À décider, En cours, Livré aujourd'hui replié) plutôt que des
  colonnes, pour tenir 50 sessions et rester identique sur téléphone.
- **Inbox :** boutons sur la carte, avec quelques secondes pour annuler.
- **Session :** interrompre, annuler le tour, réorienter, changer de modèle, d'effort, de compte et
  de mode de permission. Les sous-agents forment un bloc « Équipe » au-dessus de la saisie, et le
  panneau latéral est ouvert à partir de 1280 px.
- **Lancement :** le web peut lancer une session (intention, dépôt, mode, compte). Le web reste un
  cockpit de supervision, pas un second client complet.
- **Tickets :** registre tmrw, avec un lien vers l'issue ou la PR GitHub.
- **Notifications :** onglet ouvert et canaux, aucun service push tiers.
- **Appairage :** QR code à usage unique (`tmrw web pair`), avec un écran pour révoquer les appareils.

### Audit et pilotage (2026-11-30)

- Gabarit commun centré, deux largeurs : 1180 px pour les écrans de supervision, 860 px pour les
  écrans de lecture.
- Menu en trois groupes (Travail, Pilotage, Système) pour tenir dix écrans.
- Cockpit « attention d'abord » : une seule liste de sessions portant chacune son couloir de temps ;
  la frise et les listes ne se répètent plus.
- Inbox en liste + détail, tri au clavier et décisions par lot ; actions groupées aussi au cockpit.
- Pilotage dans la durée : page Bilan (jour/semaine/mois, export Markdown), objectifs avec tendance et
  date estimée, qualité par modèle et par compte dans la page Router.

### Refonte : pilotage par exception et projets (2026-11-30)

Remplace « Audit et pilotage » ci-dessus pour le menu et le cockpit.

- tmrw web vise à remplacer VSCode : navigation dans les fichiers d'un projet et lancement des TUI
  d'agents (terminaux persistants servis par le daemon), en plus de la supervision.
- Projet = dossier local, dépôt GitHub facultatif ; hiérarchie hôte → projet → objectif → ticket → session.
- Pilotage par exception : chaque objectif porte une enveloppe (autonomie, ce qui revient à l'humain,
  budget, comptes, parallélisme, échéance) ; pilote automatique qui enchaîne les tickets dedans.
- Menu : Aujourd'hui (file d'attention unique par impact + flotte), Objectifs (cartes, calendrier,
  prévisions), Capacité, Journal ; Système en pied ; projets en dessous.
- Couleur : accent noir et blanc (ce qui attend l'humain, action principale) ; couleurs de signal là où
  elles informent (vert livré ou dans les temps, ambre risque ou quota, rouge bloqué ou échec, sarcelle
  agents au travail) ; une couleur par projet ; le reste en neutres zinc.
- Charge cognitive minimale : une question par écran, résumé par défaut et détail à la demande, une
  action principale par élément, écran calme quand rien ne cloche.
- Pas de bordure ou barre colorée sur le côté pour signaler un état ou une sélection : teinte de fond
  ou couleur de l'icône à la place.

## Objectifs et tickets : tmrw ne devient pas un tracker (2026-11-30)

- Source des tickets : là où le projet vit. Adaptateurs en lecture et écriture : fichier du dépôt par
  défaut (backlog, specs), GitHub Issues/Projects en premier adaptateur, Linear ensuite. Un projet sans
  GitHub fonctionne.
- Objectif = jalon existant du tracker (milestone, itération, projet Linear, section du backlog). tmrw
  n'ajoute qu'une surcouche : enveloppe, pilote auto, prévision.
- Avancement = tickets livrés avec preuves (PR fusionnée, critères vérifiés). Prévision = rythme 14 j
  appliqué au reste, sans estimation à saisir.
- Découpage : tmrw n'impose aucun processus. Chacun s'organise comme il veut (skills, à la main,
  agent) ; tmrw lit le résultat et ne rentre pas en conflit avec les skills de l'utilisateur.

## Simplifier par l'UX (2026-11-30)

- Trois concepts au quotidien : projet, travail, décision. Objectif = regroupement venu du tracker
  (un filtre, pas une page à gérer) ; session = détail d'un ticket ; compte choisi par le Router.
- Autonomie par confiance gagnée : défaut prudent par projet ; tmrw observe les décisions et propose
  d'élargir (« 12 fusions vertes acceptées sans retouche : je fusionne seul ? »), oui ou non. Le
  formulaire d'enveloppe reste accessible, rarement utile.
- Entrée unique : la page Aujourd'hui (90 % des visites) et une barre d'intention en tête (commande ou
  question : « lance #87 », « pause perso », « où en est la tranche 2 ? »). Capacité, Journal, Système
  passent en exploration (pied du menu, palette).
- Avancement en tableau de bord : indicateurs, jauges et graphiques visibles d'emblée, vocabulaire
  courant.
- Tout est configurable, sans exception (autonomie, bascule de compte, Router, pilote auto, créneaux,
  notifications, permissions…), avec une portée héritée : utilisateur → hôte → projet → objectif → session.
- Extensions dynamiques par contexte : skills, agents, MCP, hooks et règles sont découverts dans
  `~/.claude`, le `.claude/` du dépôt et les plugins ; l'interface ne propose que ceux du projet courant
  (barre d'intention : `/` pour les skills, `@` pour les agents).
- Sélecteur de contexte en tête du menu : « Tous les projets » par défaut (vue globale), puis les projets
  regroupés par hôte ; il remplace le sélecteur d'hôte et la liste de projets du menu. Le contexte choisi
  filtre toutes les pages (décisions, travail, comptes, extensions).
- Nouveau projet : créer un dossier dans le dossier workspace (réglable), ouvrir un dossier existant ou
  cloner depuis GitHub. tmrw détecte git, le dépôt GitHub, `.claude/` (skills, agents, MCP), CLAUDE.md,
  le backlog et les milestones.
- Réglages : thèmes + sélecteur de portée (global, projet, objectif) + recherche ; chaque réglage dit
  « hérité » ou « modifié ici ». Parallélisme : auto par défaut, plafonds global, projet et objectif,
  créneaux. Extensions : dans le contexte (/ et @, saisie de session, panneau projet) et listées dans
  Réglages avec leur source.

## Espace projet (lot B, 2026-11-30)

- Plein écran, rail compact forcé : arbre (Fichiers, Recherche, Git avec commit), onglets centraux en
  deux groupes au plus (fichier, terminal, diff, session ; Ctrl-\ découpe), panneau projet à droite
  (sessions, objectifs, skills et agents du dépôt, dépôt, réglages). Ctrl-P ouvre un fichier,
  Ctrl-` un shell, Ctrl-Maj-F cherche.
- Éditeur léger : coloration, numéros, Ctrl-S ; pas de LSP. Un fichier qu'une session modifie porte un
  point sarcelle et un bandeau : l'agent travaille dans son worktree, l'utilisateur dans sa copie,
  aucun conflit avant la fusion ; « voir sa version » ouvre le diff.
- Terminaux persistants servis par le daemon (claude, codex, tmrw, shell) ; fermer l'onglet masque le
  terminal sans l'arrêter ; un terminal peut être rattaché à une session.
- Sélecteur de worktree : copie de travail par défaut, worktrees des sessions en lecture seule.

## Lot C : Capacité, Journal, Système, téléphone, états (2026-11-30)

- Capacité parle en part de capacité (% de la semaine), pas en dollars, sauf pour les clés API ;
  prévision de fin de semaine par compte, répartition par projet, charge par jour empilée par projet.
- Journal = Bilan (jour, semaine, mois comparés à la période précédente ; export Markdown, envoi
  sur un canal) + Sessions (recherche dans le journal complet).
- Système = Hôtes (ressources, places d'agents, version, nettoyage des worktrees, hôte hors ligne
  sans perte), Appareils, Maintenance (mise à jour au repos, sauvegarde, rétention, diagnostic
  sans secrets), Journal de sécurité. Un hôte rejoint la flotte par un code à 6 chiffres.
- Téléphone : l'espace projet garde l'éditeur plein écran, arbre et panneau en tiroirs.
- États simulés dans toutes les maquettes (`?etat=chargement|vide|erreur|hors-ligne`, palette) ;
  le premier lancement reprend compte et habitudes de Claude Code avant de demander un projet.
- Nouvelle session : projet du contexte, objectif, autonomie héritée du projet (dérogeable pour la
  session), compte ; si le plafond d'agents du projet est atteint, la session part en file et le dit.
- Session : le bloc Équipe se replie en une ligne de synthèse et disparaît quand le panneau
  (qui la montre déjà) est ouvert.
- Sous forte charge, T'attend montre les 7 décisions à plus fort impact, puis regroupe le reste en
  lots par type tranchables d'un coup, et propose d'en faire une règle quand elles se répètent.
- Logo retenu : Horizon (un « t » dont la barre est l'horizon, un soleil qui se lève ; sarcelle
  et qui monte quand un agent travaille), appliqué au menu, au rail compact et au favicon vivant.

### Menu, Vue et saisie unique (maquettes web, 2026-11-30)

- Menu : même squelette dans les deux contextes. Piloter (Vue, Objectifs, Tickets, Sessions) ; en vue globale,
  les projets listés avec leur état ; dans un projet, Construire (Code, Pull requests, Extensions) et Projet
  (journal, réglages), puis Capacité et Système en pied sous « Global ».
- Nouvelles pages : Sessions (places par projet, file), Tickets (là où vit le projet), Pull requests
  (contrôles, fusion auto si accordée), Extensions (skills, agents, MCP, hooks, instructions, par projet).
- « Aujourd'hui » devient « Vue » : période Aujourd'hui (par défaut, non mémorisée), Depuis ta visite, 7 j,
  30 j. La période change les chiffres, le livré et le fil ; T'attend, Travail et Comptes restent en direct.
- La barre d'intention de la Vue est le composant de Nouvelle session, replié jusqu'au focus : pastilles
  Projet, Objectif, Autonomie, Compte selon le contexte. En vue globale le projet est déduit du texte, sinon
  demandé ; « Tout le workspace » lance sur le dossier racine. Un seul champ : question ou commande, réponse
  sur place ; sinon, session. Une ligne sous le champ dit ce qui va se passer. La page Nouvelle session reste.

### Stack du client web (2026-11-30)

Remplace « pas de build JS séparé » (Cadrage détaillé, 2026-11-28) : l'espace projet a besoin de
CodeMirror et de xterm.js, donc d'un bundler. Le binaire reste unique, le front y est embarqué.

- Serveur Rust (`axum`, crate `tmrw-web` appelée par le daemon) ; front TypeScript + Solid compilé par
  Vite et embarqué. Solid pour sa réactivité fine : un delta SSE ne touche que son nœud.
- SSE pour les événements, POST pour les commandes, WebSocket pour les terminaux.
- Le daemon local fédère les autres hôtes : le navigateur et le téléphone ne parlent qu'à lui.
- Types TS générés depuis le core (`ts-rs`). Sans front compilé, le binaire se construit sans le web.
- Calendrier : après la TUI quotidienne, avec le daemon (tranche 4). Détail : `docs/internal/specs/2-web.md` § 1.

### Construction du client web (2026-11-30)

- Front construit avant le daemon, sur un contrat `ts-rs` figé et un faux serveur SSE/POST ; branchement réel
  en tranche 4. Premier lot : squelette puis Vue. Maquettes réécrites en composants Solid, écarts corrigés
  au portage.
- PWA installable (manifest, service worker écrit à la main, hors ligne = état du § 6.3), sans Web Push.
- Légèreté en priorité : budgets durcis et bloquants au build (Vue ≤ 40 Ko JS, ≤ 10 Ko CSS), banc front
  à côté de `bench/baseline/perf.json`.
- Feuille « Plus » sur téléphone ; règles allow/deny dans Réglages > Permissions et sécurité ; « Renvoyer… »
  ouvre un champ de consigne ; planches de choix dans `web/mockups/archive/`.
- Conventions (même jour) : contrat dans la crate `tmrw-web-types` ; protocole instantané + deltas numérotés ;
  faux serveur Node ; pnpm, Biome, Vitest, Obscura au lieu de Playwright (spike W0, Chromium en repli pour
  LCP et tas) ; i18n dès W1 ; une PR par lot ; fidélité aux maquettes vérifiée à la main. Détail : spec § 13.
- Spike Solid contre Leptos (2026-11-30, liste de 50 sessions, Chrome headless local, `wasm-opt -Oz`) :
  - Solid : 13,5 Ko bruts, 5,4 Ko gzip ; premier rendu 36-44 ms ; 50 mises à jour en ≤ 0,2 ms ; tas 1,5 Mo.
  - Leptos CSR : 63 Ko de WASM + 24,5 Ko de JS, 31,5 Ko gzip ; premier rendu 56-100 ms ; 50 mises à jour en
    ≤ 0,1 ms ; tas 1,2 Mo.
  - Le rendu des deltas est équivalent, mais Leptos consomme 80 % du budget de 40 Ko avant la première
    fonctionnalité, et le WASM grossit avec l'application. Solid est confirmé.
- File T'attend (même jour) : jamais de page qui s'allonge, « Tout voir » ouvre un cadre de 8 lignes à scroll interne
  virtualisé (plein écran sur téléphone), puces de filtre, clavier `A` et `Maj-X`, pastille « n nouvelles ». Splash
  inline et squelette de chargement. La Vue reprend le CSS et le DOM des maquettes (fidélité exigée).

### Autonomie et sources de tickets (2026-11-30)

- **Deux notions séparées :** « Autonomie » (permissions des sessions, toujours disponible) et « Pilote auto »
  (enchaîne les tickets, exige une source de tickets et un objectif). Réglages : la section Autonomie est toujours
  là ; Pilote automatique et enveloppe par objectif n'apparaissent qu'avec une source, sinon une ligne explique et
  propose « Connecter ».
- **Projet sans source :** Objectifs et Tickets restent dans le menu avec un état vide (lire `docs/backlog.md`,
  en créer un, connecter GitHub ou Linear). tmrw ne crée pas de tickets de lui-même.
- **Vue globale :** agrège les projets qui ont une source et étiquette les autres (« 2 projets sans source de
  tickets », cliquable). Ces projets gardent Sessions, T'attend et Comptes.

### Hauteur de la Vue et chargement paresseux (2026-11-30)

- Chaque bloc de la Vue a un plafond de hauteur : T'attend (7 lignes + une ligne de puces par type), Travail (4 objectifs,
  3 sessions sur les 2 premiers). Au-delà, renvoi vers la page dédiée. Banc et e2e rejouent 145 décisions et 120 sessions.
- Ce qui est sous la ligne de flottaison n'est pas construit avant d'en approcher.

### Espace Code : CodeMirror 6 et xterm.js (2026-11-30)

- Éditeur CodeMirror 6, chargé à l'ouverture d'un fichier, grammaire par fichier en chunk séparé : un éditeur maison (textarea sur
  `pre`, comme la maquette) n'aurait ni sélection multiple, ni historique, ni accessibilité.
- Terminaux xterm.js sur WebSocket brut vers un PTY du daemon, qui reste propriétaire du processus : fermer l'onglet masque, ne tue pas.
- Rien de tout cela n'entre dans le JS initial (budget 40 Ko) : Code est une page paresseuse.

### Modèle par défaut et alias de Claude Code (2026-12-01)

- Le modèle par défaut passe de `claude-sonnet-4-5` à `claude-sonnet-5-5`, le modèle de l'alias `sonnet` de Claude
  Code 2.1.330 (son défaut hors forfaits Max et Team premium, qui ont Opus). `TMRW_MODEL` le remplace toujours.
- Les alias suivent la résolution de Claude Code 2.1.330 sur l'API Anthropic : `sonnet` `claude-sonnet-5-5`, `opus`
  `claude-opus-5-5`, `haiku` `claude-haiku-5-5`, `fable` `claude-fable-5-2`, `best` Opus (Fable demande un droit que
  tmrw ne vérifie pas). `[1m]` est accepté et ignoré : ces modèles ont 1 M de jetons sans en-tête. `opusplan` n'a pas
  d'équivalent tant que le modèle ne change pas avec le mode.
- `/model` propose Fable 5.2, Opus 5.5, Sonnet 5.5, Haiku 5.5 et Opus 4.8.

### Ordre des identifiants Anthropic : login avant `apiKeyHelper` (2026-12-01)

- Un login d'abonnement trouvé (celui de tmrw, du fork ou de Claude Code) passe avant la clé d'`apiKeyHelper`. Le
  helper ne sert que sans `--account`, sans compte nommé enregistré et sans aucun login : il ne déclenche pas une
  facturation à l'API à l'insu d'un utilisateur abonné.
- `apiKeyHelper` et `forceLoginMethod` ne sont lus que dans le `settings.json` de l'utilisateur : la commande tourne
  hors sandbox, et tout fichier `.claude` d'un projet peut venir d'un dépôt cloné, d'un dossier vendu, d'un
  sous-module, ou du modèle lui-même en `bypassPermissions`.

### Hooks : protocole de Claude Code 2.1.330, hors sandbox, confiance du dossier (2026-12-01)

- Les hooks suivent Claude Code 2.1.330 : sa référence `hooks` et les messages de son binaire (entrée JSON sur stdin,
  codes de sortie, sortie JSON validée, textes que lit le modèle). Crate `tmrw-hooks` : config, matchers, un trait par
  type de handler, lecture des réponses. Les événements d'outils passent par la garde des outils (`Guarded`), qui tient
  déjà le flux de permission dont `PreToolUse` et `PermissionRequest` font partie.
- Un hook tourne avec les droits de l'utilisateur, hors sandbox, comme dans Claude Code : le sandbox borne ce que fait
  le modèle, pas la config de l'utilisateur. Son `if` reprend la syntaxe des règles de permission.
- Confiance : `tmrw -p` exécute les hooks de tous les fichiers, comme `claude -p`. Au terminal, Claude Code retient les
  hooks jusqu'au dialogue de confiance du dossier ; tant que tmrw ne l'a pas, il exécute ceux de l'utilisateur et
  retient ceux des fichiers du projet (`.claude/settings*.json`, `.tmrw/tmrw*.jsonc`), qu'un dépôt cloné apporte.

### senior-mode v2 : la rigueur dans le plugin, l'autonomie dans tmrw (2026-12-02)

Cadrage croisé avec senior-mode (son ADR 0035). Amende les ADR 0008 et 0009.

- Le plugin garde son nom : `senior-mode`, avec des modules `senior-*` (security, devops, legacy, ui, org).
  `tomorrow-dev` est abandonné.
- senior-mode retire toute son autonomie (daemon, supervision, sandbox, inbox, canaux, budgets, routage) :
  c'est la mécanique de tmrw. Le cadrage reste dans le plugin, qui remplace la méthode intégrée via `tomorrow.*`.
- Frontière de décision : le plugin déclare ce qui remonte à l'humain (taille L, sécurité haute et critique,
  zones protégées, irréversible), tmrw l'applique.
- Preuve : le plugin déclare `senior-mode check` dans `tomorrow.proofs`.
- Champs `tomorrow.*` figés en version 1 (2026-12-02) : `version`, `method` (phase → skill), `proofs`, `boundary`
  (`sizes`, `commands`, `{base}`) dans plugin.json, `tomorrow.role` (`reviewer`, `security`) dans le frontmatter
  des agents, verdict `VERDICT: ok` ou `block`. Spec : `docs/internal/specs/3-tomorrow-fields.md`. Code à la tranche 5.
- Tracker : le plugin ne dépend d'aucun outil (`docs/backlog.md` par défaut, GitHub Projects en option). Le
  journal tmrw synchronise ce que le plugin écrit, il n'est pas imposé au plugin.

### Parité fonctionnelle TUI → web (2026-12-02)

Renverse « le web est un cockpit de supervision, pas un second client complet » (2026-11-28, 2026-11-29).

- Le web couvre tout le TUI : chaque fonction du TUI existe dans le web. Le sens inverse n'est pas exigé, les pages
  de pilotage restent propres au web.
- Pas d'exception de support : la fonction existe partout, la forme suit le support (`!` → terminal xterm,
  `$EDITOR` → CodeMirror).
- Garantie : toute action est une commande du core ; un test échoue si une commande du TUI n'a pas sa liaison web,
  et une PR qui ajoute une fonction au TUI la livre dans le web dans la même PR.
- L'écart actuel est rattrapé par un lot « parité TUI/web » dès qu'un worktree se libère.
- Design du TUI : voir « Mise en page du TUI » ci-dessous.

### Mise en page du TUI (2026-12-02)

S'inspirer fortement de Claude Code sans le copier : ses touches, ses glyphes (`⏺`, `⎿`, `❯`) et sa mise en page
restent, pour ne pas dérouter qui en vient ; tout ajout vient en plus et ne reprend jamais une touche de Claude Code.
Planche : `web/mockups/tui-directions.html` (réponse `1B 2B 3C 4B 5B 6B 7A 8A 9A 10A 11B 12A`). Le web reprend chaque
fonction (parité ci-dessus), sous sa propre forme.

- **Accueil :** point de reprise. Branche et état git dans l'en-tête, ce qui attend, les dernières sessions du
  dossier ; Entrée reprend, taper ignore la liste.
- **Tours :** tous les tours finis sauf le dernier se replient sur une ligne (demande à gauche ; bilan et heure à
  droite : fichiers, preuves, temps, coût). Un tour en échec reste ouvert. Entrée ou Ctrl-O rouvre.
- **Récit :** les lectures et recherches d'affilée tiennent en une ligne (« Explored 9 files, 2 searches ») suivie
  des noms en gris, tronqués à la largeur. Une édition porte son diff chiffré (+4 −1) et le montre en entier
  jusqu'à 8 lignes, replié au-delà. La sortie des tests est lue : total, échecs listés avec `fichier:ligne`.
  Chemins cliquables (OSC 8). L'attente dit ce que fait l'agent (« Running the tests of tmrw-config · 1m 12s »).
- **Au-dessus de la saisie :** file de messages (modifiable avec ↑), plan en une ligne, équipe (une ligne par agent
  jusqu'à 4, au-delà une synthèse et Ctrl-T ; un agent qui attend reste affiché), attente. Empilé au-delà de 40
  lignes de terminal, une ligne de synthèse en dessous (seul ce qui attend reste détaillé).
- **Panneau latéral :** ouvert d'office à partir de 180 colonnes (fichiers modifiés, plan, équipe, contexte et
  compte), Ctrl-\ l'ouvre ou le ferme ; la pile au-dessus de la saisie disparaît quand il est ouvert.
- **Pied :** mode à gauche, touches utiles au contexte au milieu, à droite les sessions qui attendent ou, sinon, le
  worktree et la branche. Quota, contexte et coût n'apparaissent qu'au-delà d'un seuil (ambre à 85 %).
- **Ctrl-O :** le récit complet avec un curseur, une teinte de fond sur tout l'élément (jamais de barre de
  couleur). ↑↓ ou j/k, `[` `]` entre tours, `n`/`N` entre échecs, Entrée déplie, `e` ouvre l'éditeur à la ligne,
  `y` copie, `r` relance, `d` ouvre la revue.
- **Revue du diff du tour :** deux colonnes (fichiers, blocs), garder ou annuler par bloc, commentaire à l'agent.
  Ouverte par `d` dans Ctrl-O, Entrée sur un bilan ou `/diff`.
- **Annuler un tour :** double Échap ouvre un dialogue qui montre ce qui sera restauré et ce qui ne peut pas l'être
  (commit annulé par un nouveau commit), puis les choix du rewind de Claude Code.
- **Palette Ctrl-K :** saisie vide seulement (sinon Ctrl-K efface jusqu'à la fin de la ligne). La liste monte depuis
  la saisie comme les suggestions de `/` et `@` ; ce qui attend vient en premier.
- **Permissions :** l'irréversible est signalé en rouge ; la règle « toujours » est montrée et modifiable (Tab).
- **Autres sessions :** une notification bureau quand une session attend.
- **Identité :** logo Horizon en blocs ; le soleil monte et passe en sarcelle quand un agent travaille, l'indicateur
  d'attente `◒` aussi. Couleurs de signal du web : vert livré, ambre risque, rouge échec ou irréversible, sarcelle
  agents au travail.

### Questions de l'agent et autres cas du TUI (2026-12-02)

Planche : `web/mockups/tui-questions.html` (réponse `1A 2B 3C 4B 5B 6B 7B 8B 9B 10B 11B 12B`).

- **Plusieurs questions :** onglets comme Claude Code (←/→, onglet Submit qui relit tout avant l'envoi).
- **Recommandation :** marquée à part (le libellé perd « (Recommended) ») ; `a` accepte toutes les recommandations
  restantes et envoie.
- **Réponse libre :** un champ toujours présent sous les options (les lettres y écrivent, les chiffres choisissent) ;
  Tab ajoute une note à l'option choisie, envoyée avec elle (`annotations` de Claude Code).
- **Aperçus :** côte à côte à partir de 120 colonnes, sous la liste en dessous.
- **Origine :** une ligne grise dit qui demande (session ou sous-agent) et pendant quoi ; Ctrl-O montre le contexte.
- **Arrivée pendant la frappe :** la question est annoncée dans la pile au-dessus de la saisie sans couper la
  frappe ; Entrée sur une saisie vide ou Ctrl-Entrée l'ouvre. Notification bureau si le terminal n'a pas le focus.
- **Plusieurs agents :** les questions en attente sont regroupées dans le même dialogue à onglets, chaque onglet
  préfixé par son agent ; un envoi débloque tous les agents.
- **Plan à approuver :** les choix de Claude Code, avec les étapes numérotées ; `e` ouvre le plan dans `$EDITOR`,
  `c` commente une étape (renvoyé à l'agent avec « keep planning »).
- **Erreur d'API ou quota :** l'attente dit pourquoi et jusqu'à quand, en ambre ; Ctrl-A bascule sur un compte qui a
  de la marge.
- **Commande longue :** les 5 dernières lignes de sortie en direct, en gris, avec la durée et le compte des tests ;
  à la fin, le résumé lu.
- **Compaction :** un repère dans le récit avec l'heure, le gain et ce qui a été gardé (plan, skills, fichiers,
  tests en échec).
- **Tâches de fond :** une ligne par tâche dans la pile avec sa durée ; finie, elle montre son résultat quelques
  secondes puis passe dans le récit en une ligne repliée.
- **Seuils du pied** (précisé le 2026-12-02) : quota 5 h et 7 j et contexte visibles en gris à 70 %, en ambre à
  85 %, en rouge à 95 % ; le coût seulement si un budget est réglé, dès 50 % du budget.
- **Tour interrompu :** replié comme un tour fini, « interrupted » en ambre dans son bilan.
- **Parité TUI → web d'ici le branchement de `tmrw-web` :** chaque PR du TUI expose ses données dans les événements
  du core et ajoute sa ligne dans la matrice TUI → web (`docs/internal/parity.md`) ; la règle de la même PR s'applique dès
  que `tmrw-web` est branché sur le core.

### Autres cas du TUI (2026-12-02)

Planche : `web/mockups/tui-cas.html` (réponse `1B 2B 3B 4B 5B 6B 7B 8B 9B 10C 11B` ; les questions 12 et 13 sur le
rythme des fenêtres de quota, tranchées ensuite : `12C 13B`).

- **Sous-agent :** ↑ depuis une saisie vide monte dans l'équipe ; Entrée ouvre le récit de l'agent en plein écran,
  avec la même mise en page, et on peut lui écrire ; Échap revient, Ctrl-X l'arrête.
- **Liste des sessions** (Ctrl-K, `/resume`) : groupée par état (attend, travaille, fini aujourd'hui replié, plus
  ancien), une ligne par session avec la couleur de son projet et ce qu'elle fait ou attend.
- **Menus `/` et `@` :** une étiquette dit d'où vient l'entrée (intégrée, skill, plugin, MCP) ; Tab complète ; pour
  `@`, la taille du fichier.
- **Permission sur une édition :** diff chiffré ; `e` ouvre l'édition proposée dans `$EDITOR`, la version retouchée
  est appliquée et l'agent en est informé.
- **Refus :** une ligne dit qui a bloqué (règle et fichier, hook, sandbox) et pourquoi ; Ctrl-O montre la règle.
- **Interruption :** ce qui a été gardé et coupé (éditions, commande, agents encore actifs), puis `r` reprendre,
  `u` annuler le tour, `s` arrêter aussi les agents, ou une nouvelle consigne.
- **Modèle, effort et compte :** `/model` ouvre un sélecteur unique (↑↓ modèle, ←→ effort, Tab compte avec la marge
  de chaque compte) ; `/effort` et le reste demeurent.
- **Collage et images :** le jeton dit sa taille en tokens ; Tab sur un jeton montre un aperçu, Suppr le retire.
- **Plan détaillé** (Ctrl-T) : durée de chaque étape faite, étape en cours en gras, agent qui porte une étape déléguée.
- **Absence :** notification bureau (session et question, un clic ramène au terminal) et titre de l'onglet
  « ● waits · <session> » tant que rien n'est réglé.
- **Quitter :** bilan de session (tours, temps, coût, fichiers, tests, commit), ce qui reste ouvert (étapes, agents
  en fond), puis la commande de reprise.
- **Rythme des fenêtres 5 h et 7 j :** le core calcule, pour chaque fenêtre, le consommé, le rythme attendu (part
  du temps écoulé depuis son ouverture) et la projection de l'heure où la limite sera atteinte au rythme actuel.
  L'affichage montre une barre avec le repère attendu ; ambre si la projection tombe avant la remise à zéro, avec
  l'heure prévue (« at this pace: limit at 16:40, 50m before the reset »).
- **Quand le pied montre le quota :** aux seuils fixes (70, 85, 95 %), ou dès que la projection atteint la limite
  avant la remise à zéro, en ambre avec l'heure prévue.
- **File stricte** (2026-12-02) : un message tapé pendant un tour réoriente l'agent au prochain point sûr ; Ctrl-Q le
  met plutôt en file stricte, envoyé après la fin du tour (le pied l'indique pendant que l'agent travaille).
  Les messages restés en file à la fin d'un tour partent ensemble, fusionnés en un seul, comme dans Claude Code.
- **Coût dans le pied :** pas avant les budgets de la phase 3 ; d'ici là, le coût est dans le bilan de chaque tour,
  le bilan de session et `/cost`.

### Précisions remontées par les lots (2026-12-02)

- **Réseau d'un dépôt :** `sandbox.network.allowedDomains` et les règles allow `WebFetch(domain:…)` d'un dépôt sont
  ignorés (signalés au démarrage) ; seuls ceux de l'utilisateur ouvrent un hôte sans question. Complète « un dépôt
  durcit le sandbox, jamais ne le relâche ».
- **WebSearch :** pas de repli. Sans recherche native du provider, l'outil n'est pas offert, comme dans Claude Code ;
  un serveur MCP de recherche installé par l'utilisateur reste utilisable tel quel.
- **`stream-json` :** la raison d'un refus s'ajoute à chaque entrée de `permission_denials` dans un champ `refusal`
  (source : règle et fichier, hook, sandbox, personne), extension que les clients de Claude Code ignorent.
- **TUI :** Ctrl-O ouvre le récit complet, tout déplié, puis le curseur replie à la demande. En mode par défaut, le
  pied montre le libellé de Claude Code 2.1.331 (« ⏸ manual mode » en gris).
- **Hooks `DirectoryAdded` :** leur `systemMessage` va au modèle, comme dans Claude Code.
- **Output styles :** `keep-coding-instructions` est lu sans effet, le prompt système de tmrw n'ayant pas de section
  de consignes de code à retirer ; le préfixe de cache reste intact.
- **`CLAUDE_CODE_TOOL_MEMORY_LIMIT` :** sans `CLAUDE_CODE_TOOL_MEMORY_CGROUP_EXCLUDE`, seuls les processus lancés par
  Bash et Monitor sont plafonnés.

### Confiance du dossier, juge, secrets et `/skill-doctor` (2026-12-03)

Planche `web/mockups/tui-securite.html`, toutes les recommandations retenues.

- **Écran de confiance (#71) :** celui de Claude Code (« Accessing workspace: », mêmes choix), mais la liste nomme ce
  qui va tourner : chaque commande de hook avec son événement, chaque serveur MCP avec sa commande, les helpers, les
  règles allow, les dossiers ajoutés ; Ctrl-O ouvre le fichier. Pas d'accord élément par élément.
- **Quand redemander :** une empreinte du contenu exécutable (commandes de hooks, serveurs MCP, helpers, règles allow,
  dossiers ajoutés) ; si elle change, l'écran revient avec le diff seul (« Yes, trust the changes » / « No, keep the
  previous ones »). Un changement ailleurs dans ces fichiers ne redemande pas.
- **Headless :** `tmrw -p` exécute tout, comme `claude -p` ; le `system/init` liste dans `tomorrow.untrusted_ran` ce qui
  a tourné sans approbation.
- **Où garder l'accord :** un dossier approuvé dans `~/.claude.json` (`hasTrustDialogAccepted`) ne redemande pas ; tmrw
  garde son empreinte dans `~/.config/tmrw/trust.json` et n'écrit jamais dans `~/.claude.json`.
- **Juge des zones grises (#73) :** backend par défaut le petit modèle du compte actif (Haiku 5.5 ou le petit modèle du
  fournisseur), prompt court et politique ; Jev reste un backend au choix. Échec ou délai dépassé = question, jamais
  un accord. Mode `shadow` à l'arrivée : l'avis va au journal et au banc, sans décider ; le passage à `on` est une
  décision prise sur le taux d'accord mesuré avec les réponses humaines.
- **Ce qu'on voit du juge :** un accord ne se voit pas dans le récit (Ctrl-O le montre) ; un refus dit sa raison comme
  les autres refus (« Blocked by judge · … ») ; un renvoi devient une question normale avec l'avis du juge.
- **Secrets, fichiers qui demandent avant lecture :** seulement les vrais identifiants : `.env` et ses copies, clés
  (`~/.ssh`, `.pem`, `.key`), magasins (`~/.aws`, `.credentials.json`, `auth.json`, `accounts.json`, `.netrc`,
  trousseaux, `pass`, `.tfstate`). Les fichiers de config (`.bashrc`, `.gitconfig`, `.envrc`, `.mcp.json`,
  `.claude/settings.json`) se lisent sans question ; le scanner de jetons y masque ce qui ressemble à un secret.
  Corrige #284, qui avait repris toute la liste des chemins protégés de Claude Code.
- **Secrets en `bypassPermissions` :** aucune question, comme Claude Code ; le masquage s'applique quand même.
- **`/skill-doctor`, usages :** le journal de tmrw (exact, par session et par projet) ; `skillUsage` de `~/.claude.json`
  est lu en plus pour l'historique d'avant, jamais écrit.
- **`/skill-doctor`, « 7d tokens » :** les tokens du tour (ou du sous-agent pour un skill `context: fork`) depuis
  l'invocation jusqu'à la fin du tour, lus du journal, avec à part ceux du texte du skill.

### Précisions remontées par les lots (2026-12-03)

- **Environnement des commandes :** comme Claude Code 2.1.330, rien n'est retiré par défaut (les secrets restent
  masqués dans les sorties) ; `CLAUDE_CODE_SUBPROCESS_ENV_SCRUB` (et GitHub Actions) retire les identifiants, et ce mode
  exige le sandbox bwrap, comme Claude Code. `shell_environment_policy` de Codex rejoint le lot 15. Remplace le point
  « variables sensibles retirées » de la décision du 2026-11-28.
- **Dialogue d'interruption :** la lettre (`r`, `u`, `s`) s'écrit dans la saisie ; Entrée sur une saisie qui ne
  contient que cette lettre déclenche l'action, tout texte plus long part comme consigne. `s` arrête les tâches de fond
  de tout l'arbre de la session. `d` sur un tour sans snapshot dit qu'il n'a rien changé.
- **`isolation: "worktree"` :** comme Claude Code en phase 2 (worktree temporaire, nettoyé s'il est inchangé, gardé
  avec sa branche sinon) ; le pool chaud de la tranche 5 se branchera dessous.
- **Définitions d'agents :** un skill préchargé dont une commande `!` échoue fait échouer le lancement de l'agent, comme
  Claude Code. Les `mcpServers` inline d'un dossier projet passent par la confiance du dossier (#300) : nommés à
  l'écran, comptés dans l'empreinte. `--agent` applique aussi les `skills` et `mcpServers` de l'agent principal.
- **Outil LSP :** offert seulement quand un serveur est déclaré, comme Claude Code ; `clientInfo` vaut `tmrw`.
- **Citations de WebSearch :** un champ `citations` optionnel sur `ContentBlock::Text`, comme l'API Anthropic, avec
  `citations_delta` dans le flux.
- **Confiance du dossier :** le refus garde « No, continue without these permissions » ; les hooks du frontmatter des
  skills et agents du projet sont nommés à l'écran et comptés dans l'empreinte. Le juge en `shadow` ne tourne qu'au
  terminal (en `-p`, aucune réponse humaine à comparer).

### Moteur d'autonomie et tâches planifiées (2026-12-03)

Tiré de deux jours d'orchestration de tmrw lui-même : un agent long par lot s'essouffle après 2 ou 3 PR, un
orchestrateur LLM qui pilote tout coûte cher en contexte, la ressource rare est la machine, et les questions de design
bloquent quand elles arrivent au fil de l'eau.

- **Un seul moteur :** le daemon exécute un graphe de tâches durable (dépendances, état, reprise), piloté par du code.
  Pilote auto, `/batch`, workflows et routines remplissent ce graphe ; aucun orchestrateur LLM permanent par tranche ou
  par objectif.
- **LLM aux points de jugement seulement :** un planificateur (modèle fort) découpe un objectif en PR avec leurs
  dépendances et prépare les questions groupées ; un exécutant neuf par PR ; un relecteur à froid ; un superviseur
  appelé seulement sur événement (échec, stagnation, question). Les questions partent à l'inbox par lots et le moteur
  continue les PR qui n'en dépendent pas.
- **Unité de travail :** une session neuve par PR (worktree, garde, fusion), le ticket étant découpé en PR de taille M.
  Les critères du registre deviennent les preuves de la PR. Remplace « une session par critère » (Travail long).
- **Concurrence adaptative :** une PR démarre seulement si la charge CPU, la RAM, le disque et le rythme des fenêtres
  5 h et 7 j le permettent ; plafond réglable ; exécutants distants ajoutés quand ils sont configurés.
- **Tâches planifiées :** ponctuelles (date précise, « demain 9 h ») et récurrentes (cron, langage naturel), plus des
  déclencheurs (PR, CI, issue, fichiers) ; elles posent un déclencheur sur le graphe. Elles tournent dans le daemon
  local et sur le daemon distant quand le portable dort ; un run manqué est rattrapé une fois au réveil. Outils et
  commandes de Claude Code (`CronCreate`, `CronDelete`, `CronList`, `ScheduleWakeup`, `/loop`, `/schedule`) branchés
  dessus. Avancées de la tranche 6 à la tranche 5, avec le moteur.
- **Workflows :** scripts écrits par le modèle (API de l'outil `Workflow` de Claude Code) exécutés par le même moteur.


**Leçons d'exécution (2026-12-03, soir).** Tirées du passage de tmrw lui-même en ordonnanceur sobre :
- **Fiche de nœud :** le planificateur écrit pour chaque nœud une fiche de 4 Ko au plus (spec, décisions utiles,
  fichiers visés, preuves attendues), stockée dans le graphe ; l'exécutant ne lit que sa fiche et le code. Quand la
  source est déjà découpée (backlog, cadrage), un extracteur sans LLM produit les fiches.
- **Modèles par rôle :** exécutant sur le modèle moyen en effort bas, qui passe au modèle fort après deux échecs ; le
  modèle fort fait le planificateur, le relecteur à froid et les clôtures. Réglable par profil ; le coût de chaque nœud
  va au journal.
- **Deux profils de garde, rapide par défaut :** *rapide* = compilation seule par nœud et push direct, garde complète
  par script sans LLM toutes les N fusions ou X heures, agent seulement si elle est rouge, avec les seules erreurs ;
  *sûr* = une PR par nœud, garde complète et relecteur à froid avant la fusion. Choisi par projet.
- **Disque :** aucun nœud ne démarre sous un seuil de disque libre ; le moteur nettoie d'abord les caches de build des
  worktrees inactifs.
- **Pas de kill en replanification :** un changement de plan laisse finir les nœuds en cours ; un nœud interrompu
  reprend le travail laissé dans son worktree.
- **Budget de tokens par nœud :** estimé au découpage ; un dépassement réveille le superviseur (couper, redécouper,
  escalader) ; le coût par nœud est montré au cockpit.
### Cadrage de la phase 2 (2026-12-03)

Les 63 décisions ouvertes des lots 1 à 15 sont arrêtées (toutes les recommandations de la planche
`web/mockups/cadrage-phase-2.html`) et consignées, avec le travail restant de chaque lot en PR, dans
`docs/internal/cadrage/phase-2.md`, qui fait foi au même titre que ce fichier.

### Cadrage des phases 3 à 6 (2026-12-03)

Les 90 décisions ouvertes des chantiers des phases 3 à 6 (daemon, web, tickets, inbox, budgets et router, messagerie,
moteur d'autonomie, tâches planifiées, preuves et worktrees, workflows, ACP, canaux et remote, client web, API et SDK,
intégrations) sont arrêtées (toutes les recommandations de `web/mockups/cadrage-phases-3-6.html`) et consignées, avec
le travail en PR de chaque chantier, dans `docs/internal/cadrage/phases-3-6.md`, qui fait foi au même titre que ce fichier.

### Travaux : objectifs, epics et tickets (2026-12-03)

Amende l'ADR 0009 (décisions D1, D2 et D7 du chantier P3-3, `docs/internal/cadrage/phases-3-6.md`) :
- l'epic est un ticket parent, sans entité propre (issue à sous-issues, item de backlog à sous-liste) ;
- la source de tickets fait foi ; tmrw garde des observations en ajout seul au journal et une surcouche, jamais
  une copie des tickets ;
- le fichier de backlog et GitHub Issues sont livrés en tranche 4 ; GitHub Projects v2, Linear et GitLab passent
  en tranche 7 (« Intégrations retenues ») et s'affichent « bientôt » dans le web. La ligne des adaptateurs de
  synchronisation de `docs/internal/parity.md` est réécrite dans ce sens à la synchronisation de la matrice.

Le domaine des travaux vit dans la crate `tmrw-work`, dont dépend `tmrw`.

### Livraison rapide de la phase 2 (2026-12-03)

Pour finir la phase 2 vite, la cérémonie est suspendue jusqu'à sa clôture :
- push direct sur `main`, sans PR, un commit par élément ;
- garde par commit réduite à `cargo check -p <crates> --all-targets`, sans fmt, sans clippy, sans tests ni relecture ;
- `docs/internal/parity.md` et les issues ne sont plus touchés par commit : le message cite les lignes livrées (`parity: …`), une
  synchronisation unique les met à jour d'après `git log` en fin de phase ;
- 8 pistes en parallèle, un agent par lot entier ou par sous-partie de 6 éléments au plus ;
- le lot 15 (lignes propres à Codex et au fork, cosmétique de la TUI) passe après la phase 3.

La clôture de la phase 2 refait la garde complète une fois : fmt, clippy du workspace, suite complète, `bench/perf.sh`,
corrections, puis synchronisation de la matrice. La garde par PR de `CLAUDE.md` reprend ensuite.

Étendue le même jour à toutes les phases : le mode rapide devient la règle du projet (voir `CLAUDE.md`). Les phases se
chevauchent : une file unique des sous-lots des phases 2 à 6, ordonnée par dépendances, alimente 12 pistes ; une tâche
démarre dès que ses dépendances sont livrées. La garde complète (fmt, clippy du workspace, suite) passe toutes les 3 h
sans arrêter les pistes, et corrige ce qu'elle trouve ; `bench/perf.sh` et la synchronisation de la matrice passent à
la clôture de chaque phase.

### Coût des agents (2026-12-03)

Le premier passage en 12 pistes a consommé environ 7 M de tokens de sortie pour environ 140 commits. Il y avait trois
causes : la réflexion d'Opus à chaque tour (environ 125 tours par agent), un contexte moyen de 160 000 tokens (chaque
agent lisait decisions.md, parity.md et le cadrage) et des relances qui tuaient des agents en plein travail. Décisions :
- les agents qui codent tournent sur Sonnet, effort `low` ; une tâche qui échoue deux fois repasse sur Opus ; Opus est
  réservé aux clôtures de phase et à ces cas durs ;
- chaque tâche a une fiche de 1 à 7 Ko, extraite du cadrage par script sans token : l'agent ne lit que sa fiche, le code
  utile et la consigne de cycle, avec des sorties de cargo et de git filtrées ;
- 6 pistes, 3 éléments par agent au plus ;
- la garde périodique est un script sans LLM ; un agent Sonnet n'est lancé que si elle est rouge, avec les seules erreurs ;
- le travail interrompu dans un slot est repris par sa tâche, et on ne tue plus d'agent en cours pour changer de stratégie ;
- suivi par un script compact toutes les heures, avec un message seulement en cas d'échec ou de clôture.

## Plan de fin (2026-12-03)

Tout ce qui reste, de la matrice à la bascule, part dans un seul workflow, dans le mode de « Coût des agents » :

- la file vient de `docs/internal/parity.md` après la passe précise (d4b9b649) : 157 lignes de tranche et 57 lignes « TUI → web »,
  en paquets de 3 lignes d'une même section, une ligne seule quand rien n'en est livré ; plus les relances L15e, P5-1b et
  les PR 12 à 15 de P4-1. Aucun élagage : tout est livré ;
- les doutes de la passe ne sont pas retranchés : l'exécutant saute ce qui est déjà livré, la campagne de vérification
  attrape les faux `fait` ;
- 4 pistes Rust et 2 pistes web (garde `pnpm -C web/app check`) ; une piste dont la file est vide emprunte l'autre ;
- clôtures P2 à P6 sur Opus : garde, `bench/perf.sh`, matrice, issues livrées fermées avec le commit en preuve, retours
  de `docs/internal/retours.md` changés en rattrapages ;
- puis campagne `bench/verif` (hors ligne, lourde, live) et banc contre `claude -p`, en local ; ses échecs font une vague
  de rattrapages ;
- bascule déclarée par le workflow si tout est vert : 0 ligne à faire, garde et perf vertes, critères automatiques verts,
  banc T2.17 tenu. Sinon, rapport de ce qui manque ;
- plafond de 4 M de tokens de sortie : au-delà, plus de nouvelle tâche, on fait le point ; statut compact toutes les heures.

## Cadrage des dernières lignes (2026-12-04)

- `/rewind` : chaque instantané garde le HEAD de l'utilisateur ; `/rewind` prévient, sans bloquer, si le HEAD a changé
  depuis le point choisi.
- `/fast` reste manuel : le Router ne choisit pas le mode rapide en début de session.
- `/share` : le lien passe par `tailscale funnel`, ouvert au partage et fermé à sa révocation.
- Sessions détachées : un gardien de pty par worker, sur une socket Unix, pour qu'un daemon redémarré réadopte ses
  workers.
- Banc A/B du 2026-12-04 (`tmrw` contre `tmrw-b`, phrase « vérifie avant de rendre compte ») : B fait 18/21 pour $2,04,
  A 19/21 pour $1,69. La phrase n'est pas adoptée.
- Notifications des tâches de fond (l.191) : elles restent des messages `<task-notification>`, comme Claude Code ; pas de
  message système avec `clear_at`.
- Serveurs MCP du client SDK (l.475, l.483) : implémentés (`sdkMcpServers`, `mcp_message` dans les deux sens,
  `mcp_set_servers`).
- Coloration syntaxique (l.503) : tmrw colore les blocs de code et les diffs au TUI, avec la bascule de `/theme`.
- Preuves dans l'environnement de l'utilisateur (l.400, l.607, l.623) : tmrw en prépare les scripts et la marche à
  suivre, l'utilisateur les lance et rend les sorties.

## Cadrage des derniers chantiers (2026-12-04, suite)

- Budget JS du web : relevé de 40 à 45 Ko brotli, pour les six lignes qui attendent le front (l.141, l.258, l.357,
  l.396, l.439, l.467) et la suite.
- SDK (l.483) : SDK Python en plus du TypeScript, à parité avec Claude Code ; un SDK Rust est hors périmètre,
  `tmrw-core` s'utilisant déjà en Rust.
- Router (l.234) : en mode `on`, il change aussi de modèle à une frontière (cache froid, nouvelle session,
  compaction), par le Switcher qui reconstruit la session sur la famille choisie, avec `PreModelSwitch` de source
  `auto` ; un modèle explicite reste figé (décision router-mode).
- Installation de plugin par commande de marketplace avec `--accept-command` (l.430) et volet tmux par coéquipier
  (l.307) : implémentés.
- Obscura (l.467), évalué le 2026-12-04 : moteur headless en Rust sous licence Apache-2.0, avec un serveur MCP stdio
  (`obscura mcp` : navigate, snapshot, click, fill, evaluate, console, network, screenshot et pdf dans la version
  `render`) et un CDP partiel (`obscura serve`). Son rendu est un moteur indépendant (CSS de longue traîne, certaines
  API web et le WebGL diffèrent de Chromium). Il entre comme backend optionnel, avec `TMRW_CHROME_BACKEND=obscura` ;
  chrome-devtools reste le backend par défaut.
- `mcp serve` (l.462) : les enregistrements des commandes de fond de `--transport http` (`background-commands`,
  extension `anthropic/backgroundCommands`) sont hors périmètre, comme `--session-tunnel` : ils ne servent qu'aux
  workers hébergés d'Anthropic.
- Coéquipiers (l.307) : visibles dans le daemon et le web en lecture seule, comme sessions enfants de leur chef
  (journal, état), sans pilotage distinct.
- Fixtures de hooks (l.400) : `PermissionDenied` et `TeammateIdle`, que `claude -p` ne déclenche pas, sont écrites
  d'après le schéma du binaire 2.1.332 et marquées comme dérivées.
- Web (l.631) : `JoinHost` (appairage par code à six chiffres, `tmrw daemon --join`), `MoveUp` (file de sessions
  à plafond réglable) et `ApplyLever` (leviers calculés depuis la prévision de l'objectif) sont implémentés.
- Plan B effectif (l.235, 356) : le daemon applique le choix de la personne à toutes les sessions garées sur un
  crédit refusé, pas seulement à celle qui a demandé. La clé API relance la session sur ce compte (`--account`) ;
  un autre provider la relance sur son premier modèle (`--model`), qui compacte d'abord la conversation reprise
  (`/compact` de handoff) puis continue. Réessayer ou enregistrer une clé laisse la session où elle est.
- Synchro GitHub réelle (l.355, 2026-12-04) : vérifiée sur le dépôt privé `Sycatle/tmrw-sync-sandbox` par le test
  `tmrw-work/tests/github_live.rs` (ignoré par défaut, `TMRW_SYNC_SANDBOX=owner/repo`). Elle a trouvé un bug :
  la politique d'écriture lisait `/repos/<repo>/`, que GitHub refuse en 404 ; toute écriture réelle échouait. La
  liste des issues de GitHub retarde de quelques secondes sur une écriture : la synchro périodique l'absorbe.
  GitLab passe hors périmètre (aucun GitLab utilisé) ; il reste affiché « bientôt » dans le web.

## Cadrage de la fin (2026-12-04)

- Campagne `bench/verif` jouée ici, sous `nice`/`ionice`, un cargo à la fois : hors ligne puis lourde. Ni scripts live
  ni banc contre `claude -p` : les critères live sont notés « non rejoué » avec leur dernier résultat connu (banc
  T2.17 : coût médian −45 %, réussite ≥ `claude -p`) et ne bloquent pas la bascule.
- Parcours « main » : joués par l'agent quand il peut les piloter (TUI en pty, web par chrome-devtools, daemon
  jetable) ; le reste (Zed, Tailscale, VS Code, hôte distant) revient à l'utilisateur, sans bloquer.
- Critère T6.4 (hôte distant sur build-host, l.623) : hors périmètre de la bascule ; `tmrw remote` reste livré.
- Ligne 607 (VS Code réel) : non bloquante, fermée sur preuve de l'utilisateur.
- Retours traités avant la bascule : échéance de milestone GitHub comme date cible, test instable des hooks, champ
  `scratchpad_dir` toléré par le contrat des hooks, et `TaskCreate`/`TaskGet`/`TaskList`/`TaskUpdate` retirés de `-p`
  comme dans `claude -p` 2.1.332.
- Bascule : déclarée dans l'inbox et ici, binaire release installé dans `~/.local/bin/tmrw` ; l'utilisateur change ses
  habitudes lui-même.

## Sessions du terminal dans le web (2026-12-04)

- **Suivi complet à deux clients.** Une session lancée au terminal apparaît dans la Vue et dans Sessions, avec son
  récit ; le web y envoie des prompts et répond à ses demandes pendant que le TUI tourne. Le TUI publie déjà son état
  et ses événements au daemon par son canal de contrôle ; il s'y reconnecte désormais toutes les 5 s quand le daemon
  manque ou redémarre, et la page d'une session ouverte en cours de route reprend son récit depuis le journal. Un
  prompt venu du web s'affiche au terminal (`Event::RemotePrompt`) comme s'il y avait été tapé.
- **Projets.** La barre latérale liste tous les dossiers où une session a tourné selon le journal, en plus des
  sessions du daemon et des ajouts manuels ; les dossiers disparus, temporaires, de cache ou sous un `target/` sont
  écartés.

## Sélection et lisibilité du TUI (2026-12-04)

- **Sélection intégrée**, comme Claude Code : glisser sélectionne le récit (surbrillance qui suit le défilement,
  défilement au bord), double clic un mot, triple clic une ligne ; la molette marche toujours. Au relâchement, le
  texte part au presse-papiers (OSC 52, plus `wl-copy` ou `xclip` en local) avec l'avis « Copié ». On copie le texte
  sans la mise en page : ni marques (⏺, ⎿, ›, heure du prompt), ni marge commune, et une ligne coupée par le retour
  à la ligne redevient entière. Une touche efface la sélection ; Échap ne fait alors rien d'autre.
- **Lisibilité** (planche `web/mockups/tui-lisibilite.html`, toutes les recommandations) : Markdown rendu comme
  Claude Code, plus aéré (titre précédé d'une ligne vide, bloc de code sur fond teinté avec son langage, tableau à
  filets fins, rien à gauche du texte) ; avis de démarrage regroupés par sorte avec où agir, instructions en un
  compte ; ligne d'état en jauges courtes, l'heure de la limite en ambre seulement si l'allure l'atteint avant la
  remise, et sans jauges quand le panneau latéral les montre ; ⏺ devant chaque réponse et prompt sur fond teinté ;
  la ligne « mode direct » une fois par session puis au changement de profondeur ; la langue de l'interface suit
  le réglage `language`, la locale en secours ; le panneau latéral masque ses sections vides.

## Distribution et mises à jour (2026-12-05)

- **Dépôt public.** Le code est publié sous FSL (ADR 0012) dans un **nouveau dépôt** à l'historique réécrit : les
  refs des PR de l'ancien gardent les commits d'origine, et GitHub ne les réécrit pas. L'ancien dépôt est renommé et
  reste privé en archive, avec ses PR et ses issues ; seules les issues ouvertes sont recréées, après relecture.
- **Réécriture :** sans trailer `Co-Authored-By` de Claude, e-mail d'auteur ramené au noreply GitHub, sans corpus du
  banc ni fichiers compilés ; les noms d'hôtes internes deviennent `build-host` et les chemins personnels `~`. Les
  docs, ADR et maquettes restent publics (auditabilité). Audit avant publication : gitleaks sur tout l'historique,
  plus une recherche des données personnelles, dans les commits, les issues et les PR.
- **Corpus du banc :** privé, hors dépôt (`bench/corpus.jsonl` ignoré) ; `bench/corpus.example.jsonl` montre le format.
- **Releases :** nightly sur le canal `latest`, publiée seulement quand la garde complète des 3 h est verte ; `stable`
  à la clôture de chaque phase. Construites et signées (minisign) sur la machine qui construit la release, pour
  `x86_64` et `aarch64` (musl).
- **Installation :** `curl -fsSL …/install.sh | sh` pose le binaire après vérification de la signature, installe le
  daemon (systemd utilisateur, linger) et active les mises à jour automatiques.
- **Mises à jour automatiques :** le daemon vérifie périodiquement le canal (`autoUpdatesChannel`, `latest` par
  défaut), télécharge, vérifie la signature et bascule au repos, entre deux tours ; il garde la version précédente et
  y revient seul si la nouvelle ne démarre pas. Système > Maintenance en montre l'état. Un client peut passer sur
  `stable` ou figer une version.

## Vitrine publique et organisation (2026-12-05)

- **Organisation `tomorrow-dev`** (nom affiché « Tomorrow », bio « Tools for building software with AI agents, on
  your own terms. », sans site ni e-mail public pour l'instant) ; profil commun dans `tomorrow-dev/.github`. Elle
  accueille `tomorrow-dev/tomorrow-code` (produit « Tomorrow Code », binaire `tmrw` inchangé) et
  `tomorrow-dev/tomorrow-skills`.
- **Accroche :** « Your coding agent, on your own machine: Claude Code compatible, provider-agnostic, written in Rust. »
- **Licence :** présentée franchement comme *source-available* (Fair Source, FSL-1.1-ALv2 : libre d'usage, de
  modification et d'auto-hébergement, sans offre commerciale concurrente, chaque release passe en Apache 2.0 deux ans
  plus tard) ; jamais « open source ».
- **Documentation publique en anglais seul,** en Markdown dans le dépôt (`README.md` et `docs/`), complète ; un site
  dédié (Starlight sur GitHub Pages) reste une idée pour plus tard. Les références (CLI, réglages, hooks, API) sont
  **générées depuis le code** et un test échoue quand la version commitée dérive.
- **Docs internes** (décisions, cadrage, parité, ADR, specs, retours) : restent en français, rangées sous
  `docs/internal/` et signalées comme notes de travail. Le backlog reste en `docs/backlog.md` : c'est le chemin que
  tmrw lit dans un projet (`BacklogFile::DEFAULT`), et le nôtre sert de banc.
- **Identité** (planche `web/mockups/vitrine.html`) : le symbole « Horizon » du web pour toute la famille ; avatar de
  l'org blanc sur noir ; bannière des README « [symbole] Tomorrow *Code* », le nom du produit en retrait, en clair et
  en sombre ; Tomorrow Skills garde le même symbole, seul le mot change.
- **Socle communautaire complet :** CONTRIBUTING, CODE_OF_CONDUCT, SECURITY (signalement privé GitHub), modèles
  d'issue et de PR, CHANGELOG des releases, Discussions.
- **senior-mode devient tomorrow-skills, entièrement :** dépôt, marketplace et cœur `tomorrow-skills`, modules
  `tomorrow-security`, `tomorrow-devops`, `tomorrow-legacy`, `tomorrow-ui`, `tomorrow-org`, CLI `tomorrow-skills`,
  dossier projet `.tomorrow-skills/` ; version majeure avec note de migration ; README anglais seul.
- **Positionnement (complément du même jour) :** on vend l'outil de demain, disponible aujourd'hui (« the tool you'll
  use tomorrow, today »). La vitrine met en avant : **tous les modèles et abonnements** (Claude, ChatGPT/Codex, Gemini
  par leurs connexions natives, Ollama et endpoints compatibles en local) ; l'**auto-hébergement sur un VPS,
  recommandé**, joint par Tailscale (ou tunnel SSH), daemon et mises à jour automatiques, pour un flux de dev qui
  tourne seul. Leviers de persuasion assumés : peur de rater le virage, aversion à la perte (abonnements déjà payés
  qui dorment), ancrage du coût, adoption précoce, garder son setup Claude Code. Limite : uniquement des faits vrais
  (pas de chiffres, témoignages ni rareté inventés).
- **Mise en route :** un guide « VPS en 10 minutes » (achat, `install.sh`, Tailscale, connexion des comptes, premier
  agent) est la pièce centrale de la doc, testé de bout en bout sur une machine vierge avant publication.
- **Même exigence pour Tomorrow Skills et l'org (complément du même jour).** tomorrow-skills : accroche « Make your
  coding agent ship like a senior engineering team: framed, tested, reviewed, every time. », doc anglaise complète
  (démarrage, un guide par harnais, concepts, FAQ), catalogue des skills et référence CLI générés avec un test
  anti-dérive dans `check`, notes internes sous `docs/internal/`. Org : README de profil et fichiers communautaires
  par défaut dans `tomorrow-dev/.github`, un seul espace Discussions pour l'org, images de partage 1280×640 cohérentes
  pour chaque dépôt, dépôts épinglés. Dossiers locaux et dépôt bac à sable renommés (`tomorrow-skills`,
  `Sycatle/tomorrow-skills-sandbox`).
- **Visuels des vitrines (complément du même jour).** GIF et captures de la **vraie interface** sur des **données de
  démo** : projet et journal générés, fournisseur scripté qui rejoue des réponses écrites d'avance (endpoint compatible
  local), jamais de compte ni de donnée réelle, jamais de maquette qui montrerait un écran non construit. Pipeline
  rejouable (`media/record.sh` : VHS pour le terminal, Playwright pour le web, gifski, GIF < 3 Mo, PNG optimisés,
  sombre et clair), relancé à chaque clôture de phase. Visuels : GIF héros du TUI, web bureau et téléphone, autonomie
  en action (après V12), Tomorrow Skills en action. Ordre : pipeline, terminal, web et Skills en parallèle de V12 ;
  le GIF d'autonomie quand V12 est livré.

## Retours d'usage : file, sous-agents, récit du TUI (2026-12-06)

Constat sur la session `tomorrow-labs` du 2026-12-05 (`d9ed2007`) : les 4 sous-agents lancés à 19:13:42 échouent au
premier `Bash` (`bwrap: Can't find source path …/tomorrow-dev/.claude`), leur boucle ne relance aucune requête après
l'erreur, trois sont arrêtés « by parent » à 19:14:14 et le quatrième n'a jamais de fin journalisée ; le parent n'en
est pas averti et attend une notification qui ne vient pas.

- **Boucle et sous-agents (bugs) :** un chemin absent n'est jamais monté par le sandbox (ignoré, pas d'échec) ; une
  erreur d'outil revient au modèle et la boucle continue ; tout arrêt d'un sous-agent (parent, `task_stop`, erreur)
  produit une fin journalisée et une notification au parent.
- **File de messages :** remplace « File de prompts » (§ core) et « Au-dessus de la saisie » (mise en page du
  2026-12-02) pour l'affichage. Point sûr élargi : le message part à la fin de chaque outil, y compris au milieu d'un
  lot parallèle, et à la fin d'un texte en streaming ; rien n'est interrompu. Latence mesurée avant et après.
  Affichage : chaque message en attente est une bulle grisée, en entier, en bas du récit (comme Claude Code et Codex),
  qui devient normale à l'envoi ; jamais résumé en compteur ; ↑ sert seulement à le modifier.
- **Sous-agents visibles :** une ligne par agent (ce qu'il fait en langage humain, durée, dernier outil), ouverte par
  Ctrl-T ou Entrée dans le TUI, par un clic dans le web, sur son récit complet en direct ; bloqué en ambre, arrêté ou en
  échec en rouge.
- **Historique :** remplace « Tours » de la mise en page du 2026-12-02. Un tour fini ne se replie plus : la demande et
  la réponse restent visibles ; seules ses étapes d'outils se réduisent en lignes (« Explored 9 files »).
- **Titres des actions :** jamais un nom d'outil brut (`AskUserQuestion(…)`, `Bash(…)`) dans le récit. Chaque outil a
  un libellé humain (« Asking you questions », « Running a command », « Reading a file ») ; chaque appel porte un
  champ `description` court écrit par le modèle (comme `description` de Bash dans Claude Code), affiché en titre,
  repli sur un titre dérivé par règle ; le détail brut reste en gris dessous, et complet dans Ctrl-O. Les libellés
  fixes suivent la langue de l'interface (`Localized`) ; la `description` est écrite dans la langue de la conversation.
- **Démon après un redémarrage :** constat du 2026-12-06, un binaire de dev jamais passé par `install.sh` n'a pas de
  `tmrw.service` ; le redémarrage tue le démon et la PWA reste déconnectée. Un démon `transient` sans service fait
  proposer l'installation par le TUI, la PWA et `tmrw doctor` (une touche ou un clic, accord demandé une fois et
  retenu). `tmrw daemon install` reprend la main d'un démon `transient` en cours : ses sessions de fond passent au
  service, puis il s'arrête (aujourd'hui le service échoue 5 fois sur « a daemon is already running » et systemd
  abandonne). Le port web est activé par socket systemd : la première connexion de la PWA démarre le démon.
- **En-tête :** le logo Horizon, la version, le modèle, le dossier et la branche restent en tête du récit et défilent
  avec lui (comme Claude Code), au lieu de disparaître au premier message.
- **Ordre :** boucle et sous-agents, puis file, puis visibilité des sous-agents, puis historique, titres et en-tête.
  Chaque lot livre le TUI et le web ensemble.

## Projets, groupes et hôtes (2026-12-06)

Remplace « Projets » des sessions du terminal dans le web (2026-12-04) et la hiérarchie de la spec web (§ 3.1).
Douleurs : liste de projets bruitée (`~/Workspace`, `tomorrow-dev` y figurent), aucun groupe pour des dépôts liés,
multi-hôte absent, création et import pénibles.

- **Hiérarchie :** hôte (où ça tourne) et groupe → projet → objectif → ticket → session. Un projet est un dépôt (ou un
  dossier sans git ajouté explicitement). Un dossier qui ne fait que contenir des projets n'est jamais un projet.
- **Liste des projets :** explicite. Projets ajoutés, créés ou clonés, plus le dépôt où `tmrw` est lancé (ajouté
  d'office). Les autres dossiers du journal sont proposés une fois ; un projet s'archive.
- **Groupe :** un dossier du workspace qui contient au moins deux projets, ou les dépôts d'une même org GitHub, est
  proposé comme groupe une fois (nom, org) ; renommer, fusionner, détacher un projet. Le groupe porte : objectifs et
  tickets multi-dépôts (une PR par dépôt, liées entre elles) ; contexte partagé (`CLAUDE.md`, skills et réglages du
  dossier du groupe pour tous ses projets) ; une vue filtrable, un budget, des places d'agents et une couleur ; le lien
  à une org GitHub (lister ses dépôts pour cloner en un clic, y créer les nouveaux). Une session lancée dans le dossier
  du groupe y est rattachée et peut toucher tous ses dépôts.
- **Un projet, plusieurs hôtes :** le projet est identifié par son dépôt (remote git) et a une copie par hôte ;
  objectifs, tickets et historique sont réunis. Une session part sur un hôte qui n'a pas la copie : clone automatique
  dans le workspace de l'hôte, au même chemin relatif (sans GitHub : poussée par SSH depuis le poste).
- **Routage :** hôte préféré par projet ou groupe (ex. `sya-dev-01` pour les builds Rust de `tomorrow-code`), sinon
  l'hôte en ligne qui a le plus de places, le poste d'abord ; affiché et modifiable avant le départ.
- **Retour du travail :** par le remote git (la session distante pousse sa branche ; relue et fusionnée comme une PR
  locale) ; sans GitHub, le poste récupère la branche par SSH. La revue du diff marche depuis le poste et le téléphone
  sans rien récupérer.
- **Ajout d'hôte :** `tmrw remote add <hôte>` ou Système > Hôtes, bootstrap complet par SSH : binaire signé de la
  bonne architecture, service, mises à jour, comptes choisis transmis ; l'hôte apparaît en ligne.
- **Comptes OAuth sur plusieurs hôtes (précisé le même jour) :** le daemon du poste détient seul le jeton de
  renouvellement ; un hôte lui demande un jeton d'accès frais par le pont SSH ; coupé du poste, il vit sur le jeton en
  cours. Les clés API se copient telles quelles.
- **Création :** `tmrw project new|add|clone`, `/project` dans le TUI et « Nouveau projet » dans le web (groupe, hôte,
  nom, dépôt GitHub privé dans l'org du groupe en option, CLAUDE.md de départ). `tmrw` lancé dans un dépôt inconnu
  l'ajoute d'office et le signale d'une ligne discrète, avec la touche pour le retirer (précisé le même jour).

## Versions automatiques (2026-12-06)

Constat : la nightly porte `0.1.0-nightly.<date>` et la base `0.1.0` de `Cargo.toml` ne bouge jamais ; la stable reçoit
son numéro à la main ; un build local annonce `0.1.0` sans identité (le binaire du poste, copié à la main, dit `0.0.0`).

- **Schéma :** SemVer. Stable `X.Y.Z` ; nightly `X.Y.Z-nightly.N`, compteur repartant à 1 après chaque stable, où
  `X.Y.Z` est la prochaine stable calculée ; build local `X.Y.Z-dev+<sha>[.dirty]`. `tmrw --version` montre aussi le
  commit et la date du build.
- **Incrément de la stable :** depuis les commits conventionnels depuis la dernière stable (`feat` → mineure, le reste
  → patch, `!` ou `BREAKING` → majeure, mineure tant qu'on est en 0.x). `release.sh` calcule le numéro, met à jour
  `Cargo.toml` et `CHANGELOG.md` (généré depuis les commits) dans un commit, tague, publie ; la nightly suivante part
  de là.
- **Cadence :** inchangée, nightly toutes les 3 h si `main` a changé et la garde est verte, stable à la clôture de
  phase ; chaque build publié incrémente.
- **Poste :** suit le canal nightly par la mise à jour du daemon ; un build de dev passe par `cargo run` ou
  `release/install-dev.sh` (étiqueté `-dev+sha`, remplacé à la nightly suivante).

## Mode auto dans Shift+Tab (2026-12-06)

Constat : le mode `auto` (classifieur) n'est atteint que par `--permission-mode auto` ; Shift+Tab ne le propose pas
(`crates/tmrw/src/session/permissions.rs`, `cycle_mode`). Complète la ligne « Modes » de la parité.

- **Cycle :** `default` → `acceptEdits` → `plan` → `auto` → `bypassPermissions` (s'il est offert) → `default`, comme
  Claude Code.
- **Accord :** au premier passage, un écran court (le classifieur décide, `sandbox_escape` reste à la personne, refus
  dans `/permissions`) ; l'accord est retenu dans les réglages utilisateur, ensuite plus de question.
- **Indisponible** (fast mode, pas de petit modèle, Jev coupé) : le cycle saute `auto` et le pied dit pourquoi
  quelques secondes. Le web propose le même choix dans le compositeur.

## Rendu du fil dans le web (2026-12-06)

Constat : la réponse de l'agent s'affiche en texte brut, sauts de ligne écrasés (tableaux en `| … |`, `**gras**` visible) ;
le rendu Markdown maison (`web/app/src/pages/session/Markdown.tsx`) ne sert qu'aux plans ; sorties de commande dans des
cadres à double barre de défilement.

- **Markdown :** une bibliothèque GFM (tableaux, listes de tâches, barré), HTML assaini, coloration par lezer, chemins
  `fichier:ligne` cliquables ; le même rendu pour messages, plans et exports.
- **Direction : lecture façon Claude.ai.** Colonne centrée (~760 px), prose de l'agent aérée (16 px, interligne 1.6),
  message de l'utilisateur en bulle ; chaque étape d'outil tient sur une ligne avec son titre humain (U5) et se déplie ;
  sorties repliées, jamais de défilement imbriqué (hauteur bornée et « Afficher tout ») ; réflexion repliée ; actions
  (Copier, Rembobiner, Brancher) au survol ; bilan du tour discret en pied.

## Audit complet du web et du binaire (2026-12-06)

- **Quand :** une fois W1 à W6, M1 et F1 livrés, sur la dernière version de `main` installée.
- **Environnement :** une instance isolée (HOME et port à part, journal et projets de démo, fournisseur scripté) pour
  tout ce qui écrit ou détruit ; puis une passe en lecture seule sur le daemon et les données réelles.
- **Périmètre :** tout le web (chaque page, bouton, formulaire, raccourci, états vide, chargement, erreur et hors ligne,
  console et réseau, parité TUI → web) ; visuel et UX (décisions de design, lisibilité, textes, clair et sombre) ;
  responsive (390, 768, 1280, 1920 px, PWA installée). Plus les parcours clés du TUI dans un terminal piloté (lancement,
  file, sous-agents, Shift+Tab, Ctrl-O, `/permissions`, `tmrw doctor`, commandes du daemon). Hors périmètre :
  Lighthouse, accessibilité, sécurité.
- **Coût :** fournisseur scripté pour l'essentiel ; quelques vraies sessions sur un petit modèle, plafond 2 $.
- **Livrable :** `docs/internal/audit-web-2026-12.md`, un problème par entrée (identifiant, P0 bloquant, P1 gênant au
  quotidien, P2 défaut visible, P3 finition ; page, reproduction, capture), groupé par priorité puis par zone ; base
  d'un cadrage avant correction.

## Charge cognitive et usage intensif (2026-12-06)

Analyse de l'usage réel (30 jours, Claude Code, opencode/syacode, tmrw) : environ 17 % des prompts servent à piloter
(« go » ×40, « Alors ? » ×24, « on en est où » ×43, « Enchaines. » ×18) ; quota et compte opaques (`/usage` ×22,
56 prompts sur le compte) ; doute sur les affirmations de l'agent (« t'es sûr ? ») ; sessions éparpillées entre outils ;
parallélisme géré à la main. État de tmrw : pas prêt comme outil unique (garde rouge sur fmt, mise à jour à rebours,
`doctor` qui panique, tests qui écrivent dans le journal réel, usage réel trop mince).

- **État poussé :** à chaque fin de lot, blocage, question ou échec, et au plus toutes les 30 min de travail autonome,
  un état en trois lignes (fait, en cours, suivant, ETA) dans le récit et en notification ; une ligne fixe au-dessus de
  la saisie (« 3 agents · 2/5 lots · ETA 25 min · rien n'attend »).
- **Pilote actif par défaut :** un lot cadré, le pilote enchaîne le backlog et lance en parallèle les items
  indépendants jusqu'aux places libres ; arrêt seulement sur question, échec répété, irréversible ou quota ; coupable
  d'une touche. Entrée sur une saisie vide = « go ».
- **Quota géré :** à 85 % wrap-up ; le reste passe sur un compte qui a de la marge, sinon en file « après réouverture »
  et reprise seule à la réouverture de la fenêtre ; le pied montre compte actif, reste et heure de réouverture. Rouvre
  les « créneaux de quota » élagués le 2026-12-02.
- **Web Push :** remplace « aucun service push tiers » (2026-11-30). Web Push standard, clés VAPID du daemon, contenu
  chiffré et minimal ; réponse depuis la notification (approuver, recommandation).
- **Preuve obligatoire :** rien n'est « fait » (bilan, état poussé, coche du backlog) sans preuve attachée (commit,
  commande de vérification et résultat, PR ou capture) ; sinon « non vérifié » en ambre.
- **Flotte multi-outils :** la Vue et la recherche listent aussi, en lecture seule, les sessions de Claude Code
  (`~/.claude/projects`) et d'opencode/syacode (`opencode-v1.db`) ; « Reprendre dans tmrw » importe le contexte utile.
- **Serveurs MCP :** le navigateur relève du serveur MCP et du skill, pas de tmrw ; tmrw relance un serveur MCP tombé
  (« Transport channel closed ») et montre son état.
- **Bascule depuis Claude Code :** garde nocturne verte trois jours d'affilée, audit A1 sans P0 ni P1, puis une semaine
  d'usage exclusif (≥ 200 sessions, au moins une bascule de compte sous quota, aucune session perdue) ; Claude Code reste
  en secours, chaque retour à Claude Code est consigné avec sa raison et devient un item.
