# Retours de test

Une ligne par problème vu en testant le TUI ou le web : `- [ ] TUI|web : ce qui se passe, ce qui était attendu`.
Chaque clôture de phase change les lignes non cochées en rattrapages et les coche avec leur identifiant.

- [x] web : les pages de session du daemon n'ont pas de tours, les workers n'envoient pas leurs `Event` au daemon (suite de 56944882 ; parity.md l. 631 était marquée `fait` à tort). → rattrapage P2-01.
- [x] web : projets, décisions, routines et réglages absents de la Vue du daemon (`crates/tmrw/src/daemon/web.rs`). → rattrapage P2-02.
- [x] web : les autres commandes du client sont refusées par le daemon (« the daemon does not run this command yet ») ; les brancher toutes. → rattrapage P2-03.
- [ ] outils : `-p` offre `TaskCreate`, `TaskGet`, `TaskList` et `TaskUpdate` ; `claude -p` 2.1.332 ne les offre pas (« outil désactivé dans cette session »). Vu en enregistrant les fixtures de hooks le 2026-12-04.
