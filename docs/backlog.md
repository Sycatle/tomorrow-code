# Backlog

Cap (2026-11-29) : utiliser `tmrw` au quotidien (TUI minimale), puis finir la parité des tranches 1-2.
Refonte ADR 0017 au fil de l'eau : une crate est refondue quand une fonctionnalité la touche.
Fusion automatique quand fmt, clippy, tests, `bench/perf.sh` et la relecture ADR 0017 sont verts.

## En cours

- Train de fusion, rebasé sur `main` puis vérifié :
  [#100](https://github.com/Sycatle/tomorrow-code/pull/100) refonte config,
  [#101](https://github.com/Sycatle/tomorrow-code/pull/101) context,
  [#102](https://github.com/Sycatle/tomorrow-code/pull/102) sandbox,
  [#103](https://github.com/Sycatle/tomorrow-code/pull/103) policy,
  [#104](https://github.com/Sycatle/tomorrow-code/pull/104) mcp. #102 et #103 se recouvrent sur
  `crates/tmrw/src/headless/permissions.rs` : rebase du second.

## À faire

### TUI quotidienne (tranche 3, plein écran alterné, ratatui + crossterm)

1. Je peux coder avec `tmrw` : `tmrw` sans argument ouvre la TUI (câblage extrait de
   `headless/mod.rs`), conversation rendue depuis `Event`, saisie multiligne, Échap interrompt,
   `-c`/`--resume`, CLAUDE.md chargé dans le prompt (aussi en `-p`). Permissions comme `-p` (refus
   affiché) ; usage avec `acceptEdits` et Bash accepté dans la sandbox.
   Branche `tui-direct` (CLAUDE.md en message figé après le système, ADR 0015). Reste : écran ouvert
   sans attendre (MCP connecté en arrière-plan, outils différés à leur arrivée ; requête du protocole
   clavier sans attente de 2 s).
2. Permissions interactives : événement de demande et commande de réponse dans le core, dialogue
   « n sur N », `Shift+Tab` pour le mode. Choix comme Claude Code (oui ; oui et ne plus demander → règle
   dans `.claude/settings.local.json` ; non avec consigne). Les demandes des sous-agents remontent au
   dialogue avec le nom de l'agent.
3. Contexte long : compaction automatique au seuil, `/compact`, `/context`, CLAUDE.md réinjecté.
   Moteur en cours sur `context-compaction` (#59), fusionné comme socle (journal des éditions, reprise
   exacte, `Command::Compact`, résumé sur le cache chaud).
   Puis moteur de contexte piloté par le coût (ADR 0007 réécrit d'après la recherche état de l'art) :
   chaque masquage ou compaction décidé par un modèle de coût (réécriture du cache contre lectures
   économisées sur les tours restants, TTL, qualité), seuils en garde-fous ; sorties d'outils bornées
   dès l'entrée (aperçu + renvoi au journal) ; nettoyage à froid quand le cache a expiré ; TTL adaptatif
   5 min / 1 h et maintien au chaud rentable ; fonctions serveur des providers (édition de contexte,
   compaction native) avec repli maison ; faits épinglés qui survivent à la compaction ; `/context`
   avec taux de cache et coût évité, taux de cache par tour au banc.
   Passage de relais : résumé préparé pendant l'inactivité, cache encore chaud, juste avant le TTL ; au
   retour après expiration, si le modèle de coût le dit, le prompt part dans un nouveau chapitre de la
   même session (ancien historique relisible) ; `/full` renvoie le prompt avec l'historique complet.
   ADR en rédaction sur `adr-context-v2` (à valider avant tout code). Risque à traiter : le masquage
   et le résumeur côté client cassent le contrôle de préfixe de la réflexion préservée (Opus 5.5,
   Sonnet 5.5, Haiku 5.5, Fable/Mythos).
4. Undo et diff : dépôt git fantôme (`tmrw-tools`), instantané par tour, `/undo`, `/diff`.
5. Réglages (juste après le lot 2) : schéma typé unique dans `tmrw-config` (type, défaut, bornes, portées,
   libellés FR/EN), source de `/config` dans la TUI, de `tmrw config get/set` et plus tard de l'app
   (maquette `web/mockups/reglages.html`). Fichier `tmrw.jsonc` gardé (la maquette se corrige) ;
   portées utilisateur → projet → objectif (`objectives.<id>`). Seuls les réglages implémentés
   apparaissent, le schéma grandit avec les fonctionnalités.
   Profil machine : valeurs « auto » recalculées à chaque démarrage, écran d'accueil au premier
   lancement (détecté + config proposée), une valeur posée à la main l'emporte, `tmrw doctor` le
   réaffiche. Règle : parallélisme et réserve (cœurs, RAM), modèle local Ollama (RAM, VRAM),
   stockage et journal (disque libre, alerte), sandbox et outils (bwrap, git, rg, gh, Docker, hôte
   distant).
6. Commandes et navigation : slash commands de base, `/resume` avec sélecteur, `/model`, `@` fichier,
   liste de fichiers incrémentale (100 000 fichiers, saisie < 50 ms).
7. Confort : i18n EN/FR, thèmes, keybindings, statusline, mode vim, `!`, images, mode en ligne.

### Suites de refonte et décisions

- MCP : noms qui se normalisent pareil → garder le premier, avertir pour les autres (#94).
- Sandbox : règle à chemin relatif ignorée → avertissement nommant la règle (#91).
- Core : `allowed_tools` filtre le registre d'outils à la construction de la session et du sous-agent (#98).
- Refontes restantes, quand une fonctionnalité les touche : provider #99, store #97, core #98,
  tools #93, CLI #95.

### Ensuite

- Banc contre `claude -p` (#87), puis parité des tranches 1-2 (`docs/parity.md`).
- Client web, d'après `docs/specs/2-web.md` (§ 13) : en parallèle du core, front sur contrat `ts-rs` et faux
  serveur ; `tmrw-web` (axum) branché avec le daemon (tranche 4).
  - W0 contrat et outillage (fait : `tmrw-web-types`, `web/app`, faux serveur, e2e Obscura), W1 squelette (+ PWA, budgets, banc front : fait), W2 Vue (fait : fidèle aux maquettes, splash et squelette, file virtualisée), W3 Sessions et Session (fait), W4 Objectifs et Objectif (fait, avec l'état « sans source de tickets »), W6 Tickets, Capacité et Journal, W7 PR, Livraison et Extensions, W8 Réglages et Système, W9 Nouvelle session, W10 Code, W11 Bienvenue et Nouveau projet, W12 saisie `@` et `/`, pièces jointes et dictée (faits), W13 aperçu de fichier et état vide de Système (faits). Toutes les maquettes sont portées ; reste le branchement au daemon.

## Fait

- Audit ADR 0017 par crate : issues #89 à #99.
- [#88](https://github.com/Sycatle/tomorrow-code/pull/88) isolation des sessions, journal en service,
  runtime multi-thread, puis [#96](https://github.com/Sycatle/tomorrow-code/pull/96) historique
  pré-sérialisé partagé et lot de coût fixe. Nouvelle base de perf : le coût fixe d'une session vierge
  (journal, isolation, workers) est accepté.
