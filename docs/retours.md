# Retours de test

Une ligne par problème vu en testant le TUI ou le web : `- [ ] TUI|web : ce qui se passe, ce qui était attendu`.
Chaque clôture de phase change les lignes non cochées en rattrapages et les coche avec leur identifiant.

- [x] web : les pages de session du daemon n'ont pas de tours, les workers n'envoient pas leurs `Event` au daemon (suite de 56944882 ; parity.md l. 631 était marquée `fait` à tort). → rattrapage P2-01.
- [x] web : projets, décisions, routines et réglages absents de la Vue du daemon (`crates/tmrw/src/daemon/web.rs`). → rattrapage P2-02.
- [x] web : les autres commandes du client sont refusées par le daemon (« the daemon does not run this command yet ») ; les brancher toutes. → rattrapage P2-03.
- [ ] outils : `-p` offre `TaskCreate`, `TaskGet`, `TaskList` et `TaskUpdate` ; `claude -p` 2.1.332 ne les offre pas (« outil désactivé dans cette session »). Vu en enregistrant les fixtures de hooks le 2026-12-04.
- [ ] web : le daemon ne sert pas 2 routes (`/api/system`, `/api/settings`, `/api/extensions`, `/api/upload`, `/api/starters`, `/api/tickets`, `/api/history`, `/api/bilan`, `/api/prs`, `/api/discover`, `/api/capacity` et celles de la page Code branchées le 2026-12-04) que les pages appellent (`/api/delivery` (le front n'envoie pas le numéro de la PR : `Delivery.tsx`, `load()` ignore `param("pr")`), `/api/objective`) : seul le faux serveur les a, la page reçoit l'`index.html` du repli. Vu le 2026-12-04 en traitant la ligne 305.
- [ ] web : 6 des 43 commandes du client tombent encore sur « the daemon does not run this command yet » (`crates/tmrw/src/daemon/web.rs`, `execute`) : `SetAutopilot`, `ApplyLever`, `JoinHost`, `ForgetHost`, `MoveUp`, `SetAutopilotGlobal` (P2-03 coché à tort ; `CleanWorktrees`, `SetSetting`, `ResetSetting`, les trois commandes de sandbox, `RunMaintenance`, `SaveFile`, `Commit`, `SetExtension`, `MergePr`, `AddProject`, `SyncTickets`, `GiveToAgent`, `RetryPr`, `SwitchAccount`, `SnoozeDecision`, `SetModel`, `SetPermission`, `SetSessionAccount`, `SetAutoSwitch`, `AnswerTrust` `StartNow` (sur un ticket à faire) et `ConnectSource` (backlog ou issues GitHub) branchées le 2026-12-04). Vu le 2026-12-04.
