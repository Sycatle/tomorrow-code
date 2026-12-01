# Backlog

Feuille de route cadrée le 2026-12-01, jusqu'à la bascule. « Fini » = matrice de parité à 100 % (fait,
remplacé ou hors périmètre validé), critères d'acceptation des 7 tranches tenus, bascule proposée.

Règles :
- **Ordre :** stabiliser → banc → parité T1-2 et reste de T3 → T4 → T5 → T6 → T7 et bascule.
- **Fusion :** automatique quand fmt, clippy, tests, `bench/perf.sh` et la relecture ADR 0017 sont verts.
  `perf.sh` en série, un seul à la fois.
- **Lots indépendants :** en parallèle, dans des worktrees.
- **Refonte ADR 0017 :** au fil de l'eau, une crate est refondue quand une fonctionnalité la touche.
- **Matrice :** élaguée. Les lignes candidates au statut « hors périmètre » sont proposées avec leur
  raison et tranchées par lots, au départ puis à l'ouverture de chaque tranche.
- **Ouverture de tranche :** un lot de questions de cadrage (ce que ni la spec ni `decisions.md` ne
  tranchent) et une passe d'élagage. **Fermeture :** critères d'acceptation vérifiés dans le vrai binaire.

## Phase 0 : stabiliser (faite le 2026-12-01, sauf la CI)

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
- [ ] CI GitHub : tous les runs finissent en `startup_failure` depuis #145 (quota Actions du dépôt privé ?).

## Phase 1 : banc contre `claude -p` (#87), porte avant T4 (franchie le 2026-12-01)

- `claude -p` 2.1.330 : 16/21, 0,124 $ médian par réussite. `tmrw` après #162 : 18/21, 0,068 $ (−45 %).
- Reste : valider les 9 tâches Rust du corpus (`bench/validate.sh --all`), refaire le banc à chaque tranche.

## Phase 2 : parité T1-2 et reste de T3 (en cours)

- Fait :
  - garde de perf déterministe (#157), base suivie (#172, #174) ;
  - T1 : drapeaux de session et auth (#159), mode impression `-p` (#160) ;
  - outils : Bash (#166), Grep (#168), tâches (#169), specs sérialisées une fois (#174) ;
  - hooks : moteur et événements d'outils (#165) ;
  - mode plan : règles, rappels, outils (#176).
- En revue ou en file `perf.sh` : Read (#164), AskUserQuestion (#171), plan TUI (#178), hooks (#167, #170, #173,
  #177, #179).
- À faire, dans l'ordre :
  - outils : Monitor et worktrees, ressources MCP, LSP, diff Bash et cgroup, index Glob, REPL ;
  - skills, agents, commandes et plugins ; settings sur 3 niveaux et `@imports` ;
  - import au premier lancement ; ligne d'intention, bascule direct/autonome, palette Ctrl-K ;
  - i18n complète ; 100 000 fichiers.
- Issues ouvertes : #161 et #175 (tests sensibles à la charge), stub « unchanged » de `Read` (texte prêt,
  à ouvrir).
- Refontes restantes, quand un lot les touche : provider #99, store #97, core #98, tools #93, CLI #95.
- Sortie : critères des tranches 1 à 3 de la spec tenus.

## Phase 3 : tranche 4

Daemon (systemd utilisateur, socket Unix), `tmrw-web` (axum) branché à la place du faux serveur, inbox avec
recommandation, objectifs, epics et tickets, budgets (80 % et 100 %), plan B OAuth, adaptateur GitHub, Router
(coût espéré, frontières, escalade, quotas 5 h et 7 j), banc à 50 sessions.

## Phase 4 : tranche 5

Cadrage, plan et registre de critères pour une grosse intention, une session par critère, preuves et reviewer,
pool de worktrees chauds, conflits notifiés, méthode de plugin.

## Phase 5 : tranche 6

Exécutants ACP, `tmrw` en ACP, canaux, `remote add`, `teleport`, routines.

## Phase 6 : tranche 7 et bascule

Web léger et coque desktop, API HTTP et SDK, intégrations retenues après élagage. Matrice à 100 % → bascule
proposée dans l'inbox.

## Fait

- 2026-11-30 :
  - TUI quotidienne (#109, #111, #113, #123, #126, #127, #133, #135, #139, #140, #145) ;
  - ADR 0018 lots 1 à 6 (#112, #130, #134, #141 à #144, #146) ;
  - ADR 0019 (#116, #119, #121) ;
  - refontes ADR 0017 de config, context, sandbox, policy et mcp (#100 à #104) ;
  - relectures de sécurité et de revue (#136, #137).
- Audit ADR 0017 par crate : issues #89 à #99. Isolation des sessions et historique partagé (#88, #96).
