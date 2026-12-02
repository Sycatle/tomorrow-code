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

Matrice : `docs/parity-totals.sh` donne le reste à faire.
Pistes A à H, chacune en worktree. Ordre : A, B, C d'abord ; D, E, F au fil des places libres ; G dès qu'une place
se libère ; H en dernier (il lit la config chargée par G).

### Remise à plat

- [x] Matrice synchronisée avec main, totaux recomptés ; plan de A à Z dans ce backlog.
- [x] #179 (hooks 6) et #183 (hooks 7) fusionnés, après relecture ADR ; lot vérifié (suite complète, `perf.sh`).
- [ ] #182 (worktrees) : tenu par une autre session.
- [x] Issues ouvertes triées : aucune entièrement couverte, chacune rattachée à un lot ci-dessous.
- [x] Tests : fuite des settings du développeur dans les tests (#185), #175 (#185), #161 (#186) ; issue du stub
  « unchanged » de `Read` ouverte (#187).
- [ ] Valider les 9 tâches Rust du corpus (`bench/validate.sh --all`) : sur `build-host`, injoignable le 2026-12-02.

### A. CLI, config, headless (`tmrw`, `tmrw-config`, refonte #95)

- [ ] A1 Reste T1 : `stream-json` (blocs texte séparés), `--json`, `-o`, `--color`, sous-agents comptés dans
  `--max-budget-usd`, `run` du fork, installation et MAJ désactivée.
- [ ] A2 Sessions : `-n/--name`, `--fork-session` et `codex fork`, `--no-session-persistence` et `--ephemeral`.
- [ ] A3 `--system-prompt*`, `--add-dir`, `-C` et `/cd`, `-i`, `--autocompact`, `--verbose` et `--debug`.
- [ ] A4 Config : settings sur 3 niveaux et managé, `tmrw.jsonc`, `--settings`, `--setting-sources`, `-c clé=val`,
  variables d'env, dossiers globaux en lecture seule, proxy et certificats.
- [ ] A5 Headless : battement de vie 30 s, watchdog de réessai 429/529, erreurs de chargement dans l'init, appel
  différé par hook repris par `--resume`, protocole `Command`/`Event` en JSON-RPC.
- [ ] A6 Commandes du fork (`models`, `agent`, `session`, `db`, `debug`), mesure de la requête finale, usage
  facturé par étape, taille des événements.

### B. Outils (`tmrw-tools`, refonte #93)

- [ ] B1 Ressources MCP : `ListMcpResourcesTool`, `ReadMcpResourceTool`, `WaitForMcpServers`.
- [ ] B2 `ToolSearch` et outils différés : 50 outils MCP hors préfixe.
- [ ] B3 LSP (définitions, références, diagnostics), diagnostics après édition, plugins LSP par langage.
- [ ] B4 Bash : diff des fichiers modifiés, limite cgroup, récupération des shells inactifs.
- [ ] B5 Glob indexé, stub « unchanged » de `Read` (#187), WebSearch.
- [ ] B6 Code mode et REPL (#85), descriptions compactes, résumé des grosses sorties par petit modèle.

### C. Contexte, cache, prompt (`tmrw-context`, `tmrw-provider`, refonte #99)

- [ ] C1 Reste des messages système (#80), cache-miss au journal avec sa cause, préfixe partagé entre agents (#86), TTL 5 min et 1 h,
  `prompt_cache_key` OpenAI.
- [ ] C2 Environnement figé par session, prompt en couches et version au journal, A/B au banc (#83).
- [ ] C3 CLAUDE.md dans le préfixe et diff en cours de session (#79), skills sur une ligne.
- [ ] C4 Masquage restaurable, compaction structurée au seuil et aux bons moments, réinjection, petit modèle
  plafonné, images dans les résultats (#59).
- [ ] C5 `tmrw doctor prompt` (#84).

### D. Pilotage et modèles

- [ ] D1 Effort par type de pas avec hystérésis (#81), reste de `/effort` et `ultrathink` (#82), thinking et
  résumés, `/fast` et `service_tier`.
- [ ] D2 Login ChatGPT et keyring, passerelles LLM, modèles locaux, rejeu `function_call` Responses.

### E. Permissions et sandbox (`tmrw-policy`, `tmrw-sandbox`)

- [ ] E1 Règles complètes, modes et Maj+Tab, profils nommés, confiance par dossier (#71).
- [ ] E2 `execpolicy`, modes sandbox de Codex, clés de sandbox, écriture limitée au dossier et aux worktrees.
- [ ] E3 Secrets : `sandbox.credentials`, `shell_environment_policy`, masquage, durcissement (#70).
- [ ] E4 Entrées tierces comme données et exfiltration (#72), sandbox par défaut (#68), « accepter à l'avenir »
  (#69), juge en zone grise (#73), audit (#74), friction au banc (#75).

### F. Sous-agents (`tmrw-core`, refonte #61 et #98)

- [ ] F1 `Explore`, `Plan`, `general-purpose` ; fond par défaut (plafond 20), profondeur, plafonds de 200 ;
  écarts de #45 (sous-agent tué journalisé, `mcp_servers` dans l'init, citations, compte épuisé sauté).
- [ ] F2 Fork qui hérite, paramètre `effort`, lecture seule sur le worktree du parent, compaction propre.

### G. Extensions (T3)

- [ ] G1 Hooks restants : `once`, `statusMessage`, `/hooks`, `onFailure: block`, sortie bornée, événements
  manquants, `disableAllHooks` et confiance, contrat testé par fixtures réelles (#34).
- [ ] G2 Skills complets (#35) et skills livrés.
- [ ] G3 Commandes personnalisées, agents complets (#36), mémoire par agent, `--agent` et `--agents`.
- [ ] G4 Plugins (#37) : manifeste, CLI, marketplaces, `/reload-plugins`, dépendances, données, `--plugin-dir`.
- [ ] G5 MCP : CLI, OAuth, `/mcp`, ressources et prompts, élicitation, tâches, `roots`, démarrage paresseux.
- [ ] G6 Mémoire : hiérarchie, `@imports`, `rules/`, `CLAUDE.local.md`, `/init`, `/memory`, mémoire auto,
  output styles, migration d'autres outils.

### H. TUI et sessions (T3, `tmrw-tui`)

- [ ] H1 Ligne d'intention, mode direct, profondeur annoncée et touche de bascule.
- [ ] H2 Palette Ctrl-K, `/` pour commandes et skills, i18n EN et FR complète.
- [ ] H3 Sessions : sélecteur, `/rename` et titre auto, `/branch`, `/rewind` depuis le git fantôme et `gc`,
  `/export`, `/recap`, `/btw`, `/archive`, messages en file, historique des prompts, transcript.
- [ ] H4 Permissions : confiance du dossier, `PermissionRequest`, demandes empilées et de sous-agents, `/tasks`.
- [ ] H5 Affichage : raccourcis, Vim, thèmes, statusline, widgets, `/help`, `/status`, `/config`, `/model`,
  `/compact`, `/context`, `/usage`, rendu, attente expliquée, spinner, suggestion, pins, terminal, accessibilité.
- [ ] H6 Mémoire bornée sur des milliers de tours ; 100 000 fichiers sans parcours complet.
- [ ] H7 Import au premier lancement en un écran et login ; `tmrw doctor` ; `--bare`, `-w`, `--no-alt-screen`.

Sortie : critères T1 à T3 vérifiés dans le binaire, banc refait, refontes #93, #95, #97, #99 et qualité (#62) bouclées,
matrice T1-T3 à zéro.

## Phase 3 : tranche 4

Ouverture : cadrage et élagage.

- [ ] Daemon : `tmrw daemon install` (systemd utilisateur), socket Unix, reprise après coupure, `--bg`, `attach`,
  `logs`, `stop`, état publié.
- [ ] `tmrw-web` (axum) branché sur le core à la place du faux serveur.
- [ ] Objectifs, epics, tickets ; cockpit et digest.
- [ ] Inbox : recommandation, questions asynchrones, frontière de l'irréversible, confirmation destructive.
- [ ] Budgets (ticket 80 et 100 %, arbre 100 et 120 %) ; plan B OAuth.
- [ ] Router : coût espéré journalisé, frontières, sous-agents routés, escalade, advisor, quotas 5 h et 7 j,
  wrap-up 85 et 95 %, Jev.
- [ ] Stagnation ; messagerie entre sessions, `/fork`, `/subtask`, file de messages.
- [ ] Adaptateur GitHub ; `db`, rétention, purge ; `/fewer-permission-prompts`.
- [ ] Fermeture : banc à 50 sessions, critères T4.

## Phase 4 : tranche 5

- [ ] Méthode intégrée : cadrage groupé, plan court, registre de critères, une session par critère.
- [ ] Mission durable, ledger, reset au jalon, `/goal`, boucle `auto`.
- [ ] Preuves, DoD, reviewer froid, merge autonome au vert.
- [ ] Pool de worktrees chauds, conflits notifiés, isolation en worktree, hooks `WorktreeCreate`.
- [ ] `/batch`, workflows, `/code-review`, `/security-review`, `ReportFindings`.
- [ ] Backlog piloté, post-mortem, estimation et best-of-N, méthode de plugin `tomorrow.*`.

## Phase 5 : tranche 6

Ouverture : élagage du cloud et des extras de l'autonomie.

- [ ] ACP dans les deux sens (agent pour Zed, Claude Code et Codex comme exécutants).
- [ ] Canaux : adaptateurs JSON lignes, webhook sortant, `--channels`.
- [ ] Remote : `remote add` par SSH, `attach`, `teleport`, Remote Control, workers distants.
- [ ] Routines : `/loop`, cron, wakeup, planificateur local, déclencheurs, surveillance de PR, créneaux de quota.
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
