# Retours de test

Une ligne par problème vu en testant le TUI ou le web : `- [ ] TUI|web : ce qui se passe, ce qui était attendu`.
Chaque clôture de phase change les lignes non cochées en rattrapages et les coche avec leur identifiant.

- [x] web : les pages de session du daemon n'ont pas de tours, les workers n'envoient pas leurs `Event` au daemon (suite de 56944882 ; parity.md l. 631 était marquée `fait` à tort). → rattrapage P2-01.
- [x] web : projets, décisions, routines et réglages absents de la Vue du daemon (`crates/tmrw/src/daemon/web.rs`). → rattrapage P2-02.
- [x] web : les autres commandes du client sont refusées par le daemon (« the daemon does not run this command yet ») ; les brancher toutes. → rattrapage P2-03.
- [ ] outils : `-p` offre `TaskCreate`, `TaskGet`, `TaskList` et `TaskUpdate` ; `claude -p` 2.1.332 ne les offre pas (« outil désactivé dans cette session »). Vu en enregistrant les fixtures de hooks le 2026-12-04.
- [ ] web : le daemon ne sert pas 14 routes (`/api/system` et `/api/settings` branchées le 2026-12-04) que les pages appellent (`/api/tickets`, `/api/capacity`, `/api/bilan`, `/api/history`, `/api/prs`, `/api/delivery`, `/api/extensions`, `/api/discover`, `/api/starters`, `/api/objective`, `/api/file`, `/api/files`, `/api/preview`, `/api/upload`) : seul le faux serveur les a, la page reçoit l'`index.html` du repli. Vu le 2026-12-04 en traitant la ligne 305.
- [ ] web : 27 des 43 commandes (`CleanWorktrees`, `SetSetting` et `ResetSetting` branchées le 2026-12-04) du client tombent encore sur « the daemon does not run this command yet » (`crates/tmrw/src/daemon/web.rs`, `execute`) : `SetModel`, `SetPermission`, `SetSessionAccount`, `SwitchAccount`, `SetAutoSwitch`, `AnswerTrust`, `SnoozeDecision`, `MoveUp`, `StartNow`, `GiveToAgent`, `AddProject`, `SaveFile`, `Commit`, `RunMaintenance`, `SetSandboxMode`, `SetSandboxStrict`, `ExcludeSandboxCommand`, `JoinHost`, `ForgetHost`, `SetExtension`, `ConnectSource`, `SyncTickets`, `MergePr`, `RetryPr`, `SetAutopilot`, `SetAutopilotGlobal`, `ApplyLever` (P2-03 coché à tort). Vu le 2026-12-04.
