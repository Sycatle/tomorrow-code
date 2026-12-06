# Backlog

Feuille de route cadrée le 2026-12-01, jusqu'à la bascule. « Fini » = matrice de parité à 100 % (fait,
remplacé ou hors périmètre validé), critères d'acceptation des 7 tranches tenus, bascule proposée.

Règles :
- **Ordre :** stabiliser → banc → parité T1-2 et reste de T3 → T4 → T5 → T6 → T7 et bascule.
- **Fusion :** automatique quand fmt, clippy, les tests des crates touchées et de `tmrw`, et la relecture
  ADR 0017 du diff sont verts. Suite complète et `perf.sh` une fois par lot de fusions, en série. Garde locale
  seule, pas de CI GitHub (décisions du 2026-12-02).
- **Lot :** une section de la matrice ; ses lignes passent à `fait` avec leur preuve dans la même PR. L'agent du lot
  fait sa relecture ADR 0017, se remet sur main et fusionne lui-même (décision du 2026-12-02).
- **Lots indépendants :** en parallèle, 4 au plus, dans les worktrees permanents `slot-1` à `slot-4` (`CLAUDE.md`).
- **Refonte ADR 0017 :** au fil de l'eau, une crate est refondue quand une fonctionnalité la touche.
- **Matrice :** élaguée. Les lignes candidates au statut « hors périmètre » sont proposées avec leur
  raison et tranchées par lots, au départ puis à l'ouverture de chaque tranche.
- **Ouverture de tranche :** un lot de questions de cadrage (ce que ni la spec ni `decisions.md` ne
  tranchent) et une passe d'élagage. **Fermeture :** critères d'acceptation vérifiés dans le vrai binaire.

## Phase 0 : stabiliser (faite le 2026-12-01)

- [x] Train web #105, W0-W13 : rebasé sur main et fusionné par avance rapide (`f57285d`), PR empilées fermées.
- [x] #147 points d'arrêt écrits dans les octets, #149 messages système et effort par message (lot 5).
- [x] #150 lot 7 de l'ADR 0018 (relais, chapitres, `/full`, maintien au chaud, échelonnement) ; l'héritage du
  préfixe par les forks passe en tranche 4 (`/fork`, `/subtask`).
- [x] #78 corrections Gemini et catalogue.
- [x] Suites de refonte #151 (MCP, #94), #152 (sandbox, #91), #153 (`allowed_tools`, #98).
- [x] #156 « database is locked » : `journal_mode = WAL` réessayé sur `SQLITE_BUSY` à l'ouverture.
- [x] #157 garde de perf déterministe (provider scripté sans parcours de l'historique, `malloc_trim` avant
  les fenêtres, pic du tour seul à 5 %, pic concurrent contre une cible absolue) ; base refaite au repos.
- [x] Docs : backlog réécrit, `parity.md` à jour des fusions, totaux corrigés (#148).
- [x] Élagage de la matrice (2026-12-01) : 62 lignes au statut `hors périmètre` (doublons, Codex et opencode,
  entreprise, IDE et tiers), à faire 361 → 303 (tranche 1 : 16 → 10, 2 : 113 → 96, 3 : 109 → 91, 4 : 41 → 40,
  5 : 24 → 23, 6 : 26 → 21, 7 : 32 → 22). Reste à trancher à l'ouverture de la tranche 6 : cloud et extras de
  l'autonomie.
- [x] CI GitHub en `startup_failure` depuis #145 : workflows retirés, garde locale seule (2026-12-02).

## Phase 1 : banc contre `claude -p` (#87), porte avant T4 (franchie le 2026-12-01)

- `claude -p` 2.1.330 : 16/21, 0,124 $ médian par réussite. `tmrw` après #162 : 18/21, 0,068 $ (−45 %).
- Reste : valider les 9 tâches Rust du corpus (`bench/validate.sh --all`), refaire le banc à chaque tranche.

## Phase 2 : fin de T1, T2 et T3 (en cours)

Reste à faire : `docs/internal/parity-totals.sh`. Un lot = une section de `docs/internal/parity.md`, lignes T1 à T3, en commençant par
ce qui sert au quotidien (décision du 2026-12-02 : tout garder, prioriser). 4 lots à la fois, pris dans l'ordre.
Dans chaque section, les lignes propres à Codex ou au fork, et le cosmétique, attendent le balayage final (P2).
Livraison rapide (décision du 2026-12-03) : push direct, garde `cargo check`, matrice synchronisée en fin de phase ;
le lot 15 du cadrage passe après la phase 3.

### Remise à plat

- [x] Matrice synchronisée avec main, totaux recomptés ; plan de A à Z dans ce backlog.
- [x] #179 (hooks 6) et #183 (hooks 7) fusionnés, après relecture ADR ; lot vérifié (suite complète, `perf.sh`).
- [ ] #182 (worktrees) : tenu par une autre session.
- [x] Issues ouvertes triées : aucune entièrement couverte, chacune rattachée à un lot ci-dessous.
- [x] Tests : fuite des settings du développeur dans les tests (#185), #175 (#185), #161 (#186) ; issue du stub
  « unchanged » de `Read` ouverte (#187).
- [ ] Valider les 9 tâches Rust du corpus (`bench/validate.sh --all`) : sur `build-host`, injoignable le 2026-12-02.

### Retours d'usage (prioritaire, décision du 2026-12-06)

Détail : `docs/internal/decisions.md`, « Retours d'usage : file, sous-agents, récit du TUI ». TUI et web dans le même lot.

- [x] U1. Boucle : le sandbox ignore un chemin absent au lieu d'échouer (`…/.claude`) ; une erreur d'outil revient au
  modèle sans figer la boucle ; tout arrêt de sous-agent est journalisé et notifié au parent. Rejouer le cas `d9ed2007`.
- [x] U2. File : point sûr élargi (fin de chaque outil, fin du streaming), latence mesurée avant et après ; messages en
  attente en bulles grisées en bas du récit, jamais en compteur.
- [x] U3. Sous-agents : ligne vivante par agent (action en langage humain, durée, dernier outil, état coloré) et récit
  complet en direct (Ctrl-T ou Entrée, clic dans le web).
- [x] U4. Historique : les tours finis gardent demande et réponse ; seules les étapes d'outils se replient.
- [x] U5. Titres : libellé humain par outil, champ `description` écrit par le modèle sur chaque appel, repli par
  règle ; plus aucun nom d'outil brut dans le récit.
- [x] U6. En-tête Horizon en tête du récit, qui défile avec lui.
- [x] U7. Démon : installation proposée par le TUI, la PWA et `tmrw doctor` quand un démon `transient` tourne sans
  service ; `tmrw daemon install` reprend la main du démon `transient` (sessions transmises) ; activation par socket
  systemd du port web ; l'unité garde `--log-file`. À placer juste après U1.

### Versions automatiques (décision du 2026-12-06)

- [x] R1. Versions : SemVer + compteur nightly, prochaine version calculée depuis les commits conventionnels,
  `release.sh` sans argument de version (commit `Cargo.toml` + `CHANGELOG.md`, tag), `-dev+sha[.dirty]` et commit/date
  dans `tmrw --version`, `release/install-dev.sh`, tri correct par la mise à jour du daemon.

### Mode auto dans Shift+Tab (décision du 2026-12-06)

- [x] M1. `auto` dans le cycle après `plan`, accord unique retenu, saut motivé quand le classifieur manque ; web.

### Rendu du fil dans le web (décision du 2026-12-06)

- [x] F1. Markdown GFM partout (messages, plans, exports) et fil « lecture façon Claude.ai » (colonne, bulles, étapes
  sur une ligne, sorties repliées sans défilement imbriqué, actions au survol).

### Audit complet (décision du 2026-12-06, après W1 à W6, M1, F1)

- [ ] A1. Audit du web et des parcours clés du TUI selon `docs/internal/decisions.md`, « Audit complet du web et du
  binaire » ; livrable `docs/internal/audit-web-2026-12.md`, puis cadrage des corrections.

### Charge cognitive et usage intensif (décision du 2026-12-06)

- [x] G1. Garde verte (fmt), mise à jour jamais à rebours, `doctor` sans panique, tests isolés du journal réel.
- [x] P1. État poussé (événements, 30 min, notification) et ligne fixe d'avancement au-dessus de la saisie.
- [x] P2. Pilote actif par défaut, parallèle jusqu'aux places, arrêt sur exception ; Entrée sur saisie vide = « go ».
- [x] P3. Quota géré : wrap-up à 85 %, bascule de compte, file « après réouverture » et reprise seule.
- [ ] P4. Web Push chiffré (VAPID), réponses depuis la notification.
- [x] P5. Preuve obligatoire au « fait », « non vérifié » en ambre.
- [ ] P6. Flotte multi-outils en lecture (Claude Code, opencode/syacode) et « Reprendre dans tmrw ».
- [x] P7. Serveurs MCP relancés quand ils tombent, état visible.
- [ ] P8. Restes de P1 à P7 : état des sessions du daemon dans la Vue (cartes `progress: None`), « suivant » qui retombe
  sur le backlog, preuves de P1 branchées sur `Event::Proof`, raison d'arrêt du pilote dans la ligne d'état du TUI,
  « Suivant » au niveau groupe, « reprise à » dans la Vue et en direct, bascule de compte des sessions interactives,
  `Control` MCP branché dans le daemon (état et « Relancer » sur le web), mots français de `/project` et `/ticket`. Coche de backlog par le daemon alimentée en preuves (`Synchroniser::apply` sans appelant).
- [ ] B1. Bascule : garde verte 3 jours, A1 sans P0/P1, semaine d'usage exclusif avec retours consignés.

### Restes des lots du 2026-12-06

- [x] W6b. Ensembles de PR : branches de chaque dépôt dans des worktrees de session, jamais `git switch` dans la copie
  de l'utilisateur ; livraison aussi quand la session est inactive ; choix des dépôts au TUI.
- [x] X1. TUI : ligne d'attente avec la commande quand il n'y a pas de `description` ; ambre immédiat d'un sous-agent
  qui attend une permission (rattachée à l'agent par le core) ; version `TMRW_VERSION` dans l'en-tête et partout où
  `CARGO_PKG_VERSION` sert d'identité ; offre d'installation du service par une touche dans l'écran (U7).
- [x] X2. Web : en-tête de session sans débordement sur mobile, panneau latéral sans recouvrir le fil, bouton Copier
  des blocs de code, détail gris sous le titre d'étape, version dans l'en-tête du fil, offre du service dans toute
  l'app, `--dev` et cause d'échec dans « Ajouter un hôte ».
- [x] X3. Core : fin d'un sous-agent journalisée même à la sortie du processus ; notification de reprise aussi pour les
  sessions rouvertes par `for_switch`.

### Projets, groupes et hôtes (décision du 2026-12-06)

Détail : `docs/internal/decisions.md`, « Projets, groupes et hôtes ». Nouveau sous-système : W1 pose le modèle et la
migration, la suite en dépend. TUI et web dans le même lot.

- [x] W1. Modèle : registre des projets (identité par remote git, copies par hôte, archivage), groupes (dossier, org,
  confirmation unique), migration depuis la liste déduite du journal ; dossiers conteneurs jamais projets.
- [x] W2. Création et import : `tmrw project new|add|clone`, `/project`, « Nouveau projet » du web, ajout d'office
  signalé au lancement dans un dépôt inconnu (touche pour retirer), propositions issues du journal ; verrou du registre.
- [x] W3. Groupes : vue filtrable, budget, places, couleur ; contexte partagé (`CLAUDE.md`, skills, réglages) ; lien
  org GitHub (lister, cloner, créer).
- [x] W4. Hôtes : bootstrap complet par `tmrw remote add` et Système > Hôtes (binaire signé, service, mises à jour,
  comptes).
- [x] W5. Multi-hôte : routage (hôte préféré, places libres, choix affiché), clone automatique de la copie absente,
  retour du travail par le remote git ou par SSH, revue du diff à distance.
- [x] W5b. Comptes OAuth : le poste détient le jeton de renouvellement et distribue des jetons d'accès aux hôtes par le
  pont SSH (W4 copie aujourd'hui le jeton de renouvellement).
- [x] W5c. Suites du multi-hôte : `session.return` appelé à la fin d'une session distante ; sessions distantes dans la
  Vue et le diff distant dans la revue ; places libres d'un hôte = son vrai plafond ; `--host` et route affichée dans le
  TUI ; jeton poussé bien avant l'expiration ; spec web § Hôtes à jour.
- [x] W6. Objectifs et tickets multi-dépôts d'un groupe (une PR par dépôt, liées).

### Distribution et mises à jour (prioritaire, décision du 2026-12-05)

Dépôt public `tomorrow-dev/tomorrow-code` (transféré depuis `Sycatle/tomorrow-code`) à l'historique réécrit ; l'ancien est `Sycatle/tomorrow-code-archive` (privé).
Les numéros d'issues cités dans ce backlog et dans `parity.md` sont ceux de l'archive ; les 16 issues ouvertes sont
recréées en #1 à #16.

- [x] D1. Clé minisign générée sur la machine de release (`crates/tmrw/minisign.pub` rempli) ; `release/release.sh`
  construit et signe `x86_64` et `aarch64` (musl, compilation croisée) et publie les deux. Première release : `v0.1.0-nightly.202612051353`.
- [x] D2. Nightly : la garde complète des 3 h, verte, publie une release `latest` si main a changé ; `stable` à la
  clôture de phase. `release/nightly.sh` et son timer sont en place ; première passe verte : `v0.1.0-nightly.202612051516`.
- [x] D3. `install.sh` (`curl -fsSL … | sh`) : architecture détectée, binaire vérifié par minisign, `tmrw daemon
  install`, linger systemd, mises à jour automatiques activées. `tmrw update` sans token `gh` (dépôt public).
- [x] D4. Mise à jour par le daemon : vérification périodique du canal (`autoUpdatesChannel`, `latest` par défaut),
  téléchargement et signature, bascule au repos entre deux tours, version précédente gardée, retour arrière si la
  nouvelle ne démarre pas ; état dans Système > Maintenance et `tmrw doctor`. Version figée possible.

### Vitrine publique et organisation (décision du 2026-12-05)

- [x] V1. Org `tomorrow-dev` (créée sur le web par Sycatle) ; transfert de `tomorrow-code`, dépôt cité partout
  (`update.rs`, `install.sh`, `release.sh`, `nightly.sh`, docs), description et topics.
- [x] V2. Logo : planche de variantes, choix, SVG clair/sombre, avatar PNG de l'org, bannière des README.
- [x] V3. Docs internes sous `docs/internal/` (chemins de `CLAUDE.md` et des renvois corrigés).
- [x] V4. `tmrw docs reference` : `docs/reference/` (CLI, réglages, hooks, API) générée depuis le code, test anti-dérive.
- [ ] V5. Doc publique anglaise complète : README vitrine (tous modèles et abonnements, VPS recommandé + Tailscale,
  « tomorrow's tool, today »), guide « VPS en 10 minutes » testé sur machine vierge, guides, concepts, FAQ.
- [x] V6. Socle communautaire : CONTRIBUTING, CODE_OF_CONDUCT, SECURITY, modèles d'issue et de PR, CHANGELOG,
  Discussions ; profil d'org dans `tomorrow-dev/.github`.
- [ ] V7. senior-mode → `tomorrow-dev/tomorrow-skills` : renommage complet (marketplace, plugins, CLI, dossier
  projet), version majeure, note de migration, README anglais seul, description et topics.
- [x] V8. Finitions révélées par la rédaction de la doc (vitrine anglaise, VPS) :
  - `tmrw web pair` donne l'adresse Tailscale quand le port est servi (aujourd'hui `127.0.0.1`, inutile au téléphone) ;
  - le nom Tailscale est relu sans redémarrer le daemon (`Gate::new` le lit une fois : 403 si Tailscale démarre après) ;
  - `install.sh` : redémarre le service quand il existe déjà, et ne promet plus `DISABLE_AUTOUPDATER` depuis le shell ;
  - l'échec de `loginctl enable-linger` est signalé (aujourd'hui ignoré) ;
  - textes français dans une interface anglaise : lignes de Maintenance et `Status::detail`/erreurs de l'updater,
    messages d'appareil non appairé et de lien expiré (`main.tsx`, `data.ts`), manifest (`description`, raccourci
    « Nouvelle session ») ;
  - `/share` ne déclenche plus l'alerte Funnel du port du daemon (`parse_serve` dans `access.rs`) ;
  - `tmrw doctor` n'échoue plus sans login Anthropic quand un autre fournisseur est connecté ;
  - `tmrw uninstall` retire aussi `tmrw.previous` et le service.
- [ ] V9. Suite des écarts relevés par la doc : `model` (et `availableModels`, `modelOverrides`, `advisorModel`,
  `oss_provider`, `cleanupPeriodDays`) lus dans `~/.config/tmrw/settings.json` au lieu des fichiers de réglages
  utilisateur ; découverte du login Claude Code sans `CLAUDE_CONFIG_DIR` (`auth.rs`) ; aide de `--enable-auto-mode`
  périmée ; `POST /api/v1/sessions` rend 201 mais l'OpenAPI dit 200 ; `action.yml` échoue au lieu de sortir 0 quand
  la vérification d'accès échoue ; `router`, `endpoints`, `executors` hors schéma (ni `config set` ni référence) ;
  SDK non publiés (0.0.0, `private`). Parité à resynchroniser : managed settings partiels, login Google natif livré.
- [x] V12. **L'autonomie tient la promesse de la vitrine** (prioritaire avant toute annonce) :
  - le service installé pilote les projets enregistrés, pas le dossier courant (unité sans `WorkingDirectory` : il pilote `~`) ;
  - l'autopilote prend aussi les issues GitHub ; `tickets.source` est câblé (`BacklogFile::locate` reçoit toujours `None`) ;
  - le daemon met à jour sa copie après un merge (sinon l'autopilote attend la case cochée) ;
  - l'exécutant ouvre la PR qu'attend `gh pr merge --squash` (seul `/batch` le demande) ;
  - profil de garde `fast` : une nouvelle dépendance va quand même à une personne (`adds_dependency` n'est vérifié qu'en `safe`) ;
  - `executorModel`/`strongModel` lus par le moteur, montée au modèle fort après deux échecs ;
  - budgets de ticket appliqués aussi au backlog ; critères et tentatives découplés (plus de 3 critères à preuve) ;
  - bouton « Connecter GitHub » (`github: false` en dur), source GitHub persistée, écritures d'issues approuvables
    sur dépôt public (`approve_next`) ;
  - choix d'autonomie du compositeur web lu (`NewSession.autonomy`, `Balanced` en dur) ; question de merge sous
    Livraisons ; entrées d'inbox du moteur avec échéance ;
  - chaînes du daemon vers le web localisées (« Traite le ticket… », leviers, détections).
  Et côté sécurité/coût : jetons lisibles par le Bash sandboxé sans `denyRead` (refus par défaut des fichiers de
  secrets de tmrw), rétention 30 j contre 90 dans l'ADR 0003, doc de `tmrw-store` périmée, `router.mode` hors schéma.
- [ ] V16. Suites de V12 : boutons « Approuver »/« Refuser » de l'inbox GitHub en français ; issue sans milestone jamais
  prise ; `tickets.source` hors schéma ; budgets de ticket GitHub non lus par `autonomy.rs` ; écriture approuvée rejouée
  au cycle suivant seulement ; textes du daemon en anglais aussi dans l'interface française (ids traduits par le web) ;
  `review::BASE` figé à `origin/main` ; `docs/internal/specs/2-web.md` à resynchroniser.
- [ ] V13. Pipeline des visuels : données de démo (projet, journal), fournisseur scripté rejoué par un endpoint
  compatible local, `media/record.sh` (VHS, Playwright, gifski), sorties sombre et clair dans `docs/assets/media/`.
- [ ] V14. Visuels : GIF héros du TUI et captures web bureau et téléphone dans le README et les guides de tomorrow-code ;
  GIF d'un `/frame` puis d'une livraison TDD dans tmrw pour tomorrow-skills.
- [ ] V15. GIF de l'autonomie en action (tickets, agents en parallèle, décision, PR), après V12.
- [x] V10. tomorrow-skills au même standard : doc anglaise complète, catalogue et référence générés (test dans
  `check`), notes internes sous `docs/internal/`, accroche « ship like a senior team ».
- [x] V11. Org : `tomorrow-dev/.github` (README de profil, fichiers communautaires par défaut, Discussions de l'org),
  images de partage 1280×640 des dépôts, dépôts épinglés.

### Lots, par priorité

Fait avant ce découpage : #190 (`stream-json`, budget des sous-agents), #189 (préfixe partagé, clé de cache), #191
(ressources MCP). Les numéros d'issues rattachés restent ouverts jusqu'au lot qui les couvre.

**P0 : la config Claude Code chargée telle quelle**
- [ ] 1. Extensions : skills et commandes (#35, #36).
- [ ] 2. Mémoire et instructions (CLAUDE.md, `@imports`, `rules/`, mémoire auto, #79).
- [ ] 3. Extensions : MCP (CLI, OAuth, `/mcp`, `@ressources`, prompts, élicitation).
- [x] 4. Extensions : plugins (#37) : plugins installés et `--plugin-dir` chargés tels quels (#207), `tmrw plugin`
  (#214, #218). Reste, suivi dans `parity.md` : `/plugin`, `/reload-plugins`, `update`, dépendances,
  `userConfig`, serveurs LSP, output styles.
- [ ] 5. Extensions : hooks, le reste (#34).
- [ ] 6. Contexte et cache (#59, #80, #83, #84, #86, TTL).
- [ ] 7. Sous-agents et orchestration, T2 et T3 (#61, écarts de #45).
- [ ] 8. Permissions et sandbox, T2 et T3 (#68 à #75).

**P1 : le reste du quotidien**
- [ ] 9. Outils (`ToolSearch`, LSP, Bash, Glob indexé, code mode #85, #187, #192).
- [ ] 10. Sessions et historique, T2 et T3.
- [ ] 11. TUI, T3 (ligne d'intention, palette, i18n, statusline, 100 000 fichiers) et mise en page du 2026-12-02
  (`docs/internal/decisions.md`, « Mise en page du TUI »).
- [ ] 11b. Parité TUI → web : chaque fonction du TUI dans le web, test de liaison des commandes du core. Le serveur
  `tmrw-web` branché sur le core (phase 3) en est la base.
- [ ] 12. Pilotage et modèles, T2 et T3 (#81, #82).
- [ ] 13. Entrées et CLI, T1 à T3.
- [ ] 14. Config, auth et installation ; Headless et SDK ; Observabilité, T1 et T2.

**P2 : balayage final**
- [ ] 15. Lignes propres à Codex ou au fork, toutes sections (commandes du fork, `--json`, `-o`, `execpolicy`,
  modes sandbox de Codex, login ChatGPT), et le cosmétique de la TUI.

Sortie : critères T1 à T3 vérifiés dans le binaire, banc refait, refontes #93, #95, #97, #99 et qualité (#62) bouclées,
matrice T1-T3 à zéro.

## Phase 3 : tranche 4

Ouverture : cadrage et élagage.

- [x] Daemon : `tmrw daemon install` (systemd utilisateur), socket Unix, reprise après coupure, `--bg`, `attach`,
  `logs`, `stop`, état publié.
- [x] `tmrw-web` (axum) branché sur le core à la place du faux serveur.
- [x] Objectifs, epics, tickets ; cockpit et digest.
- [x] Inbox : recommandation, questions asynchrones, frontière de l'irréversible, confirmation destructive.
- [x] Budgets (ticket 80 et 100 %, arbre 100 et 120 %) ; plan B OAuth.
- [x] Router : coût espéré journalisé, frontières, sous-agents routés, escalade, advisor, quotas 5 h et 7 j,
  wrap-up 85 et 95 %, Jev.
- [x] Stagnation ; messagerie entre sessions, `/fork`, `/subtask`, file de messages.
- [x] Adaptateur GitHub ; `db`, rétention, purge ; `/fewer-permission-prompts`.
- [x] Fermeture : banc à 50 sessions, critères T4.

## Phase 4 : tranche 5

- [ ] Méthode intégrée : cadrage groupé, plan court, registre de critères, une session par critère.
- [ ] Moteur d'autonomie (décision du 2026-12-03) : graphe de tâches durable dans le daemon, planificateur, exécutant
  neuf par PR, relecteur, superviseur sur événement, concurrence adaptative.
- [ ] Tâches planifiées, ponctuelles et récurrentes, et déclencheurs (avancées de la tranche 6) : `CronCreate`,
  `ScheduleWakeup`, `/loop`, `/schedule`, rattrapage au réveil, daemon distant.
- [ ] Mission durable, ledger, reset au jalon, `/goal`, boucle `auto`.
- [ ] Preuves, DoD, reviewer froid, merge autonome au vert.
- [ ] Pool de worktrees chauds, conflits notifiés, isolation en worktree, hooks `WorktreeCreate`.
- [ ] `/batch`, workflows, `/code-review`, `/security-review`, `ReportFindings`.
- [ ] Backlog piloté, post-mortem, estimation et best-of-N, méthode de plugin `tomorrow.*`.

## Phase 5 : tranche 6

Élagage fait le 2026-12-02 : Remote Control, `/ultrareview` cloud, créneaux de quota, attache distante.

- [ ] ACP dans les deux sens (agent pour Zed, Claude Code et Codex comme exécutants).
- [ ] Canaux : adaptateurs JSON lignes, webhook sortant, `--channels`.
- [ ] Remote : `remote add` par SSH, `attach`, `teleport`, workers distants.
- [ ] Routines : surveillance de PR (le planificateur et les déclencheurs sont avancés en tranche 5).
- [ ] `mcp serve`, `codex apply`.

## Phase 6 : tranche 7 et bascule

- [ ] Client web léger et Tailscale, coque desktop Linux.
- [ ] API HTTP, SDK, Agent SDK TS et Python.
- [ ] Intégrations retenues : VS Code, GitHub Actions et `tmrw github`/`pr`, OTel, dictée, agent teams,
  navigateur par MCP, `Artifact`, export et partage, `update`, évals de skills et de plugins, `/insights`.
- [ ] Matrice à 100 % : bascule proposée dans l'inbox.

## Fait

- 2026-11-30 :
  - TUI quotidienne (#109, #111, #113, #123, #126, #127, #133, #135, #139, #140, #145) ;
  - ADR 0018 lots 1 à 6 (#112, #130, #134, #141 à #144, #146) ;
  - ADR 0019 (#116, #119, #121) ;
  - refontes ADR 0017 de config, context, sandbox, policy et mcp (#100 à #104) ;
  - relectures de sécurité et de revue (#136, #137).
- Audit ADR 0017 par crate : issues #89 à #99. Isolation des sessions et historique partagé (#88, #96).
