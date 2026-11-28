# Matrice de parité

Matrice de parité de Tomorrow Code (`tmrw`) avec Claude Code (CC), Codex CLI (Codex) et le fork TS
syacode (Fork). Elle découle de la règle de parité de `docs/specs/1-tomorrow-code.md` et de
`docs/decisions.md`, qui fait foi.

**Règle.** Chaque ligne a un équivalent `tmrw` et une tranche (1 à 7, voir la spec), ou un
remplacement explicitement meilleur et justifié dans la ligne. Une fonctionnalité présente chez
plusieurs sources tient en une seule ligne. La bascule n'a lieu qu'à 100 % : toutes les lignes à `fait`
ou `remplacé`.

**Statuts.** `à faire` : pas encore livré. `fait` : livré, avec une preuve d'usage. `remplacé` : aucun
équivalent à l'identique, le remplacement retenu est dit dans la colonne « Équivalent tmrw » et il est
meilleur. Un `remplacé` ne laisse rien à construire hors d'une autre ligne `à faire` qui porte
son remplacement : sinon la ligne reste `à faire` jusqu'à la livraison du remplacement.

**Sources et versions** (inventaire du 2026-11-27) :
- CC : Claude Code 2.1.332, docs `code.claude.com/docs/en` (pages citées par leur slug). Le `CHANGELOG.md` de
  `anthropics/claude-code` est relu des versions 2.1.153 à 2.1.332 : `changelog 2.1.x` dans la colonne Source
  cite la version qui fonde ou modifie la ligne.
- Codex : Codex CLI 0.172, dépôt `openai/codex` (`codex-rs/cli`, `codex-rs/tui/src/slash_command.rs`,
  `codex-rs/core/config.schema.json`, `codex-rs/features`). Ses `docs/` locaux ne sont que des
  renvois vers developers.openai.com, l'inventaire vient donc du code.
- Fork : `docs/fork/seams.md` (88 seams, cités par leur identifiant), `docs/backlog.md` (items 1 à 21,
  tous encore au `Todo`) et les commandes de `packages/opencode/src/cli/cmd/` (citées `cmd <nom>`).

**Lecture.** Colonne Source : `CC`, `Codex` ou `Fork`, suivi de la référence, séparées par `;`.
**Hors périmètre** (section dédiée, exclue du comptage des 100 %) : les fonctions propres à macOS et à
Windows, les services hébergés par Anthropic ou OpenAI sans équivalent local (ce sont des services
cloud d'un éditeur, pas des fonctions du harness), et le cosmétique sans usage (mascottes, radio,
stickers). La règle de parité vaut pour le harness. Quand un service hébergé a un équivalent local
(sessions web, routines, partage), il reste une ligne `remplacé` : le daemon distant tient lieu de
cloud, sans télémétrie sortante.

## Entrées et CLI

| Fonctionnalité | Source | Équivalent tmrw | Tranche | Statut |
|---|---|---|---|---|
| Session interactive avec prompt initial (`claude "q"`, `codex "q"`) | CC cli-reference; Codex cli | `tmrw "…"` (alias `tmrw`, `d`, `s`, `l`, `p`, `x`) | 3 | à faire |
| Mode impression `-p`/`--print`, entrée par stdin, sortie dans un script | CC headless, cli-reference; Codex exec | `tmrw -p` natif, streaming sur stdout, code de sortie 0 | 1 | à faire |
| `--output-format text, json, stream-json` | CC cli-reference, headless | Mêmes trois formats, schéma d'événements identique à `claude -p` | 1 | à faire |
| `--input-format stream-json`, `--replay-user-messages`, `--include-partial-messages` | CC cli-reference, headless | Entrée JSON lignes sur stdin, mêmes drapeaux | 1 | à faire |
| `--json` (événements JSON lignes), `-o/--output-last-message`, `--color` | Codex exec | Sortie JSON lignes de `tmrw -p`, dernier message dans un fichier, couleur auto | 1 | à faire |
| `--json-schema` et `--output-schema <fichier>` : sortie validée par un schéma | CC cli-reference, headless; Codex exec | `--json-schema` accepte un fichier ou du JSON en ligne ; `--output-schema` en alias | 1 | à faire |
| `-r/--resume <id ou nom>` (sélecteur sans argument), `codex resume`, `exec resume` | CC cli-reference, sessions; Codex cli (resume, exec resume) | Reprise depuis le journal par ID, nom ou chemin ; sélecteur interactif | 1 | à faire |
| `-c/--continue`, `resume --last` : reprise de la dernière session du dossier | CC cli-reference; Codex cli | Reprise sans événement perdu ni dupliqué après Ctrl-C ou crash : chaque message est journalisé dès qu'il existe, un `tool_use` sans `tool_result` reçoit un résultat d'erreur `[Request interrupted by user for tool use]` à la lecture, les rôles alternent, le préfixe reste stable d'une reprise à l'autre ; `resume --last` : `-c` | 2 | fait |
| `--session-id <uuid>`, `-n/--name` | CC cli-reference | Session à ID imposé, nom affiché dans le sélecteur | 2 | à faire |
| `--fork-session`, `codex fork [--last]` | CC cli-reference; Codex cli (fork) | Nouvelle session issue d'une reprise, journal copié jusqu'au point choisi | 2 | à faire |
| `--no-session-persistence`, `--ephemeral` | CC cli-reference; Codex exec | Session sans écriture au journal durable (mémoire seule) | 2 | à faire |
| `--allowedTools`, `--disallowedTools`, `--tools` | CC cli-reference | Mêmes règles, un nom nu retire l'outil du contexte | 1 | à faire |
| `--permission-mode` (`default`, `acceptEdits`, `plan`, `auto`, `dontAsk`, `bypassPermissions`) | CC cli-reference, permission-modes; Codex cli (`-a`, `--sandbox`); Fork seam `permission-mode` | Même sélecteur ; `-a/--ask-for-approval` et `--sandbox` de Codex mappés sur la politique | 1 | à faire |
| `--dangerously-skip-permissions`, `--allow-dangerously-skip-permissions`, `--enable-auto-mode`, `--dangerously-bypass-approvals-and-sandbox`, `--approve-for-me`, `--yolo` | CC cli-reference; Codex cli; Fork seam `auto-mode` | Alias de `bypassPermissions` ; ne contourne jamais `sandbox_escape` ni l'irréversible (ADR 0010) | 1 | à faire |
| `--permission-prompt-tool <mcp__srv__outil>`, `--permission-prompts` | CC cli-reference, headless | Délégation des demandes de permission à un outil MCP ou à l'hôte SDK | 1 | à faire |
| `--model`, `-m`, `--fallback-model` | CC cli-reference, model-config; Codex cli (`-m`) | Choix du modèle par alias ou ID ; repli sur surcharge ou indisponibilité. Livré : le nom du modèle choisit l'adaptateur (`gpt-`, `codex-`, `chatgpt-`, `o3` et suivants vers OpenAI, `gemini-` vers Gemini, `endpoint/modèle` vers l'endpoint OpenAI-compatible de ce nom, le reste vers Anthropic), `--provider` le force, `--effort` est ramené au maximum du modèle ; l'init et le résultat `stream-json` gardent leur forme. Adaptateurs Responses (clé API et abonnement ChatGPT), Gemini et OpenAI-compatible testés contre un faux serveur seulement, jamais essayés contre l'API réelle. Reste les alias de Claude Code et `--fallback-model` | 1 | à faire |
| `--effort <niveau>` | CC cli-reference, model-config | Niveau forcé jusqu'à nouvel ordre (voir Pilotage et modèles) | 2 | à faire |
| `--max-turns`, `--max-budget-usd` (mode impression) | CC cli-reference, headless | Plafonds de tours et de dollars, arrêt propre et code de sortie dédié | 1 | à faire |
| `--system-prompt`, `--system-prompt-file`, `--append-system-prompt`, `--append-system-prompt-file`, `--append-subagent-system-prompt-file` | CC cli-reference | Remplacent ou complètent le noyau ; la version de prompt est inscrite au journal | 2 | à faire |
| `--append-subagent-system-prompt(-file)`, `--forward-subagent-text` | CC cli-reference | Consigne ajoutée aux sous-agents ; texte des sous-agents relayé dans le flux | 2 | à faire |
| `--exclude-dynamic-system-prompt-sections`, `--system-prompt-snapshot` | CC cli-reference | Remplacé : l'environnement, la mémoire et le contexte projet arrivent déjà en messages figés par session et la version du prompt est au journal (ADR 0007, 0015), donc aucun drapeau n'est nécessaire | 2 | remplacé |
| `--add-dir`, `/add-dir`, `permissions.additionalDirectories` | CC cli-reference, commands, permissions; Codex cli (`--add-dir`) | Dossiers supplémentaires lisibles et inscriptibles, hooks `DirectoryAdded` | 2 | à faire |
| `-C/--cd <dir>`, `/cd`, `/pwd` | Codex cli (`--cd`, `/cd`, `/pwd`); CC commands (`/cd`) | Changement de dossier de travail de la session en gardant la conversation | 2 | à faire |
| `--mcp-config`, `--strict-mcp-config` | CC cli-reference, mcp | Serveurs MCP passés en JSON, exclusion des autres sources | 2 | fait |
| `--settings`, `--setting-sources` | CC cli-reference, settings | Surcharge de réglages en ligne ou par fichier, choix des niveaux lus | 2 | à faire |
| `-c clé=valeur` (surcharge de config), `--strict-config`, `--ignore-user-config`, `--ignore-rules` | Codex cli, exec | Surcharges `tmrw.jsonc` en ligne ; rejet des clés inconnues ; ignorer config utilisateur ou règles | 2 | à faire |
| `--profile <nom>` : profils de config | Codex cli (config `profiles`) | Profils nommés dans `tmrw.jsonc`, sélectionnés par `--profile` | 2 | à faire |
| `--skip-git-repo-check` | Codex exec | Exécution hors dépôt git sans erreur | 1 | à faire |
| `-i/--image <fichier>` : images jointes au prompt | Codex cli, exec | Images jointes en entrée (CLI, TUI, stream-json) | 2 | à faire |
| `--oss`, `--local-provider <ollama, lmstudio>` | Codex cli | Provider local OpenAI-compatible (Ollama, LM Studio) sélectionné en un drapeau. Livré : `--oss` envoie `gpt-oss:20b` à Ollama (ou à `--model`), `--local-provider ollama|lmstudio` préfixe un nom sans endpoint ; testé contre un faux serveur, jamais essayé contre un vrai Ollama ou LM Studio | 2 | fait |
| `--search` : recherche web en direct | Codex cli | Outil WebSearch activé pour la session | 2 | à faire |
| `--verbose`, `--debug [catégories]`, `--debug-file`, `/debug` | CC cli-reference, commands | Journal de debug filtrable par catégorie, vers un fichier | 2 | à faire |
| `--betas` | CC cli-reference | En-têtes bêta Anthropic passés aux requêtes (clé API) | 1 | à faire |
| `--bare`, `--safe-mode`, `--restricted`, `--disable-slash-commands` | CC cli-reference | Démarrage sans découverte (hooks, skills, plugins, MCP, mémoire, CLAUDE.md), ou avec toutes les personnalisations coupées | 3 | à faire |
| `--agent <nom>`, `--agents <json>` | CC cli-reference, sub-agents | Agent principal imposé ; sous-agents définis en JSON pour la session | 3 | à faire |
| `--plugin-dir`, `--plugin-url` | CC cli-reference, plugins | Plugins chargés depuis un dossier, un `.zip` ou une URL pour la session | 3 | à faire |
| `-w/--worktree [nom]`, `--tmux`, `/worktree`, `--worktree` de Codex | CC cli-reference, worktrees; Codex cli (`--worktree`, `/worktree`) | Session lancée dans un worktree isolé, avec session tmux en option | 3 | à faire |
| `--init`, `--init-only`, `--maintenance` (hooks Setup) | CC cli-reference, hooks | Hooks `Setup` lancés avant la session, ou seuls puis sortie | 3 | à faire |
| `--prompt-suggestions` | CC cli-reference; Fork seam `prompt-suggestion` | Message `prompt_suggestion` émis après un tour, avec la suggestion du petit modèle | 3 | à faire |
| `--ax-screen-reader` | CC cli-reference, accessibility | Rendu texte plat sans bordures ni animations | 3 | à faire |
| `--no-alt-screen` | Codex cli | Rendu en ligne qui garde le défilement du terminal | 3 | à faire |
| `--bg/--background`, `--exec`, `claude agents, attach, logs, stop, respawn, rm`, `codex agents` | CC cli-reference, agent-view; Codex cli (agents) | Sessions détachées dans le daemon : `tmrw bg`, `agents`, `attach`, `logs`, `stop`, `respawn`, `rm` | 4 | à faire |
| `claude daemon run/status/logs/stop`, `codex app-server`, `--no-daemon`, `/daemon` | CC cli-reference, agent-view; Codex cli (app-server, daemon, `--no-daemon`) | `tmrw daemon install/status/logs/stop` ; `--no-daemon` lance sans lui | 4 | à faire |
| État des sessions détachées publié par le daemon : travaille, attend, fini, avec battement de vie | CC agent-view, changelog 2.1.295, 2.1.326 | Le daemon tient l'état de chaque session détachée, y compris rouverte par `attach` ou `--resume`, et un battement ; le TUI en tire l'OSC 7501. Priorité basse | 4 | à faire |
| `--advisor <modèle>`, `/advisor` | CC cli-reference, advisor | Option de banc, pas le défaut : brief borné vers un modèle fort (voir Router) | 4 | à faire |
| `--remote-control/--rc`, `--remote-control-session-name-prefix`, `claude remote-control`, `/remote-control`, `/rc`, `codex remote-control` | CC cli-reference, remote-control; Codex cli (remote-control, `/rc`) | Piloter une session depuis un autre appareil : client web par tunnel SSH ou Tailscale | 7 | à faire |
| `--teleport`, `--cloud`, `--remote`, `/teleport`, `/tp`, `/remote-env`, `/web-setup` | CC cli-reference, claude-code-on-the-web, cloud-environments | `tmrw teleport <hôte>` : session, journal, branche, worktree vers le daemon distant et retour | 6 | à faire |
| `--environment`, `--ref`, `--metadata`, `--correlation-id`, `claude self-hosted-runner` | CC cli-reference, self-hosted-environments | Remplacé : le daemon distant installable par `tmrw remote add` tient lieu d'environnement auto-hébergé, sans service ni orchestrateur à enregistrer | 6 | remplacé |
| `--chrome`, `--no-chrome`, `/chrome`, `/claude-in-chrome` | CC cli-reference, chrome | Branche un MCP navigateur (chrome-devtools, playwright) sous la politique `tmrw` | 7 | à faire |
| `--ide`, `/ide` | CC cli-reference, vs-code, jetbrains; Codex slash (`/ide`) | Connexion à l'extension IDE ouverte (serveur MCP IDE) | 7 | à faire |
| `--desktop`, `/desktop`, `/app`, `codex app` | CC cli-reference, desktop, desktop-linux; Codex cli (app, `/app`) | Ouvre la coque desktop (web local) sur le dossier courant, hors macOS et Windows | 7 | à faire |
| `--from-pr <n ou URL>` | CC cli-reference, sessions | Sélecteur de sessions liées à une PR GitHub ou GitLab | 7 | à faire |
| `--channels`, `--dangerously-load-development-channels` | CC cli-reference, channels | Canaux entrants : notifications d'un serveur MCP écoutées par la session (voir Distant) | 6 | à faire |
| `--autocompact <auto ou tokens>` | CC cli-reference, model-config | Fenêtre de compaction automatique fixée pour la session | 2 | à faire |
| `-v/--version`, `completion <shell>` | CC cli-reference; Codex cli (completion) | `tmrw --version`, complétions bash, zsh, fish générées | 1 | à faire |
| `claude update`, `claude install [version]`, `codex update`, `/restart`, `/update`, `/release-notes` | CC cli-reference, commands; Codex cli (update); Fork seam `no-upstream-autoupdate`, cmd upgrade | `tmrw update` manuel et signé (minisign) ; aucune mise à jour automatique ; redémarrage du daemon entre deux tours | 7 | à faire |
| `claude doctor`, `/doctor`, `/checkup`, `codex doctor` | CC cli-reference, commands; Codex cli (doctor) | `tmrw doctor` : diagnostic d'installation, de config, d'auth et de santé du daemon, sans écriture | 3 | à faire |
| `claude purge [chemin]` | CC cli-reference | `tmrw purge` : efface l'état local d'un projet (journal, tâches, logs, historique de prompts) | 4 | à faire |
| `claude import`, `/import [codex, gemini, cursor]`, `codex /import` | CC cli-reference, commands; Codex slash (`/import`) | Import de config, instructions, MCP, commandes, agents et skills d'autres outils ; premier lancement : écran unique de détection | 3 | à faire |
| `claude gateway`, passerelle d'apps, `claude-apps-gateway-*` | CC cli-reference, claude-apps-gateway | Remplacé : un proxy HTTP/SOCKS embarqué filtre déjà le réseau par domaine et le provider OpenAI-compatible couvre les passerelles LLM ; aucun service d'organisation à héberger pour un usage personnel | 4 | remplacé |

## Outils

Noms et schémas de Claude Code en interne (décisions, section Outils et exécution). Pour GPT, un
mapping seulement. Les outils rares sont différés derrière la recherche d'outils.

| Fonctionnalité | Source | Équivalent tmrw | Tranche | Statut |
|---|---|---|---|---|
| Profil d'outils aux noms et schémas de Claude Code (`Read`, `Edit`, `Write`, `Bash`, `Agent`, `TodoWrite`…) | CC tools-reference; Fork seam `claude-tools` | Noyau natif aux noms et schémas de Claude Code, ordre figé | 2 | à faire |
| Conversion des appels entrants, relecture de l'historique et permissions sur les noms opencode | Fork seams `claude-tools-inbound`, `claude-tools-history`, `claude-tools-permission` | Remplacé : le journal stocke directement les noms et schémas de Claude Code, il n'y a plus de couche de traduction à garder déterministe | 2 | remplacé |
| Retrouver l'outil d'un nom mal casé | Fork seam `claude-tools-repair` | Résolution d'outil insensible à la casse dans le noyau ; l'OAuth natif n'impose plus le nom en minuscules | 2 | à faire |
| `Read` : fichiers, vue partielle limitée à 25 000 tokens, images, PDF par pages, notebooks | CC tools-reference, changelog 2.1.296; Codex tools (`view_image`) | Read aux limites de Claude Code, images et PDF, relecture « inchangé » ou diff ; paramètre `allow_large` pour lire en un appel un fichier texte au-delà des limites habituelles quand le contexte a la place | 2 | à faire |
| `Edit` (str_replace), `Write`, `NotebookEdit` | CC tools-reference | Édition exacte avec garde « lu avant d'éditer », écriture, cellules Jupyter. `NotebookEdit` livré (`replace`, `insert`, `delete`, id `cell-N`, JSON nbformat réécrit avec indentation 1, garde « lu avant d'éditer ») | 2 | à faire |
| `apply_patch` (format V4A) pour les modèles GPT, relecture si le fichier a changé | Codex tools (`apply_patch`); Fork seam `patch-reread` | Parseur V4A maison validé sur les cas de test de codex ; demande de relire quand les lignes attendues ont bougé. Livré : `apply_patch` (entrée `input`, `Add`, `Update` avec `@@`, `Move to`, `Delete`, `End of File`, CRLF) remplace `Edit` et `Write` pour la famille GPT ; le patch est calculé en mémoire puis écrit, un échec ne touche aucun fichier ; la politique le contrôle fichier par fichier comme une édition. Jamais essayé avec un vrai modèle GPT | 2 | à faire |
| `Bash` : un processus par appel, cwd et env suivis, PTY à la demande, timeouts | CC tools-reference; Codex tools (shell, `unified_exec`, `write_stdin`) | Bash natif, sortie tronquée à 30 000 caractères puis fichier et aperçu, ANSI retiré | 2 | à faire |
| Diff des fichiers modifiés par une commande Bash (`bashEditDiffEnabled`) | CC tools-reference, changelog 2.1.269 | Résultat de `Bash` complété d'un diff des fichiers que la commande a changés, activé par le réglage | 2 | à faire |
| Bash en arrière-plan, `shell_output`, `shell_kill`, notification de fin | CC tools-reference (`Bash` background, `TaskStop`, `/bashes`, `/tasks`); Codex slash (`/ps`, `/stop`); Fork seam `background-shell` | Paramètre `background`, lecture et arrêt de la tâche, notification système à la fin. Livré : `run_in_background` (sandbox appliqué, sortie dans un fichier que le modèle lit avec `Read`, limite 30 min par défaut et 2 h au plus, ligne finale `[Command exited with code N]`), arrêt par `TaskStop`. Comme `claude -p`, la session attend ses commandes de fond et reçoit une `<task-notification>` à la fin de chacune. Pas d'outil `BashOutput` ni `KillShell` (absents de Claude Code 2.1.326) | 2 | fait |
| Limite mémoire des commandes Bash (cgroup, Linux) et récupération des shells de fond inactifs | CC tools-reference, changelog 2.1.193, 2.1.233 | Cgroup mémoire optionnel (`CLAUDE_CODE_TOOL_MEMORY_LIMIT`) pour qu'un build qui s'emballe ne bloque pas la session ; shells de fond inactifs récupérés sous pression mémoire (`CLAUDE_CODE_DISABLE_BG_SHELL_PRESSURE_REAP=1` pour couper) | 2 | à faire |
| `Monitor` : suivre la sortie d'une commande en arrière-plan | CC tools-reference; Fork seam `monitor` | Attente d'un motif, de la fin ou du succès d'une commande relancée | 2 | à faire |
| `Grep` (ripgrep : `output_mode`, `-i`, contexte, `type`, `head_limit`, `multiline`) | CC tools-reference; Fork seams `grep-options`, `ripgrep-search` | Crates ripgrep embarqués, options de Claude Code, structure englobante et résultats déjà vus résumés | 2 | à faire |
| `Glob` | CC tools-reference | Globset sur la liste de fichiers incrémentale (ignore et notify) | 2 | à faire |
| `LSP` : définitions, références, diagnostics ; sortie compacte `chemin:ligne:col` | CC tools-reference, plugins/code-intelligence; Fork seams `lsp-default`, `lsp-format` | LSP paresseux, outil actif par défaut, sortie compacte | 2 | à faire |
| Diagnostics LSP et formatters après édition | Fork decisions (parité) ; CC plugins/code-intelligence | Formatters et diagnostics LSP lancés après chaque édition, erreurs rendues au modèle | 2 | à faire |
| `WebFetch` (domaine contrôlé par la politique) | CC tools-reference | WebFetch avec extraction par petit modèle et règles `WebFetch(domain:…)` | 2 | à faire |
| `WebSearch`, `web_search` du provider | CC tools-reference; Codex cli (`--search`, `web_search`); Fork decisions (parité) | Recherche native du provider quand elle existe, repli par un MCP de recherche. Livré : outil serveur `web_search_20250305` (`max_uses` 8, `blocked_domains` tirés des règles `WebFetch(domain:)` en `deny` et du sandbox), envoyé seulement si la politique autorise `WebSearch`, blocs `server_tool_use` et `web_search_tool_result` gardés tels quels et renvoyés, `pause_turn` repris, `webSearchRequests` et 0,01 $ par recherche dans le coût. Reste le repli MCP, les `citations` des blocs texte, non conservées, et le `web_search` d'OpenAI : l'adaptateur Responses ne déclare pas d'outil serveur, l'outil n'est donc pas proposé aux modèles GPT | 2 | fait |
| `TodoWrite`, `TaskCreate/Get/List/Update`, `update_plan` | CC tools-reference; Codex tools (`plan`) | Liste de tâches de session, obligatoire en travail autonome | 2 | à faire |
| `AskUserQuestion`, `request_user_input` : questions à choix | CC tools-reference; Codex tools (`request_user_input`); Fork decisions (outil question) | Outil question ; sans humain disponible, la question part dans l'inbox (tranche 4) | 2 | à faire |
| `EnterPlanMode`, `ExitPlanMode`, `plan_enter`, `plan_exit` | CC tools-reference, permission-modes; Codex slash (`/plan`); Fork seams `plan-default`, `plan-enter` | Mode plan par message système ajouté à la suite, outils de bascule toujours listés | 2 | à faire |
| `EnterWorktree`, `ExitWorktree` | CC tools-reference, worktrees; Fork seam `session-worktree` | La session principale passe dans un worktree git et en revient | 2 | à faire |
| `ToolSearch`, `tool_search`, outils différés (`defer_loading`) | CC tools-reference, mcp; Codex tools (`tool_search`); Fork seams `deferred-tools`, `native-tool-search` | Recherche d'outils native, repli BM25 maison pour les modèles locaux ; ajout sans invalider le cache. Livré : `ToolSearch` côté client (`select:`, BM25, `+terme`) qui répond par des blocs `tool_reference`, outils MCP envoyés avec `defer_loading` ; et pour un provider sans `defer_loading` (OpenAI), `ToolSearch` répond par un bloc texte qui décrit les outils trouvés puis par les références, et l'adaptateur n'envoie un outil différé qu'une fois référencé ; reste la recherche native du provider | 2 | à faire |
| `ListMcpResourcesTool`, `ReadMcpResourceTool`, `WaitForMcpServers`, ressources MCP | CC tools-reference, mcp; Codex tools (mcp_resource) | Outils de ressources MCP, attente des serveurs encore en connexion | 2 | à faire |
| `REPL` / code mode : un script JS enchaîne des appels d'outils | CC tools-reference, code-mode; Codex tools (code mode, `js_repl`); Fork backlog #6 | Code mode QuickJS (rquickjs) sans FS ni réseau, outils sous la politique, résultat final borné | 2 | à faire |
| Descriptions d'outils compactes | CC changelog 2.1.248; Fork seam `slim-tool-descriptions`; Fork backlog #6 | Descriptions courtes d'origine dans le noyau, mesurées au banc ; référence de Claude Code : la description de l'outil Workflow est passée de 5,7 k à 1 k tokens, son guide d'écriture déplacé dans un skill livré | 2 | à faire |
| Troncature des sorties d'outils (Bash 30 000 caractères, Read 25 000 tokens, MCP 25 000 tokens) | CC tools-reference, changelog 2.1.261, 2.1.265, 2.1.277, 2.1.280, 2.1.295, 2.1.296; Codex config (`tool_output_token_limit`); Fork seam `tool-output-limits`; Fork backlog #3 | Limites de Claude Code, consigne actionnable, ANSI et lignes répétées retirés ; `bashOutputMaxChars` réglable (jusqu'à 128 000 caractères en ligne avant fichier ; `taskOutputMaxChars` sans effet depuis le retrait de TaskOutput en 2.1.277, outil absent de `tmrw`) ; plafond de 1 Go sur les résultats d'outils écrits sur disque, l'aperçu dit quand le fichier est tronqué ; descriptions d'outils MCP et instructions de serveur coupées à 4 096 caractères d'avance (2 048 avant 2.1.296, `CLAUDE_CODE_MAX_MCP_DESCRIPTION_LENGTH`) et à 16 384 quand l'outil est chargé par la recherche d'outils | 2 | à faire |
| Résumé des grosses sorties par petit modèle, original consultable | Fork backlog #9 | Sortie volumineuse écrite dans un fichier, aperçu et résumé du petit modèle, original au journal | 2 | à faire |
| Lecture diff-aware, l'édition renvoie la zone modifiée | Fork backlog #4 | « Inchangé » ou diff à la relecture ; la zone éditée fait foi | 2 | à faire |
| `Skill` (outil), `ListSkills`, `SearchSkills`, `SuggestSkills` | CC tools-reference, skills; Codex config (`skills`) | Outil Skill ; les listes et recherches sur claude.ai sont remplacées par la liste locale (voir Skills). Livré : outil `Skill` (découverte de `~/.claude/skills` et `.claude/skills`, liste dans la description, `$ARGUMENTS`, `disable-model-invocation`, règles `Skill(nom)` et `Skill(nom *)`) ; absent s'il n'y a aucun skill ou si la politique le refuse | 3 | fait |
| `SendMessage`, `ListAgents`, messagerie entre sessions | CC tools-reference, cross-session-messaging, changelog 2.1.222, commands (`/list-agents`, `/peers`); Codex tools (`send_input`, message board); Fork seam `messaging` | Outils différés `list_agents` et `send_message` entre sessions vivantes du daemon ; en mode auto, le classifieur évalue chaque `SendMessage` avant l'envoi | 4 | à faire |
| `PushNotification`, `SendUserFile`, notification de fin | CC tools-reference; Codex config (`notify`); Fork seam `tui-widgets` | Notification système et fichier envoyé à l'utilisateur par l'inbox et les canaux | 4 | à faire |
| `ReportFindings` | CC tools-reference, code-review | Constats de revue structurés (fichier, résumé, scénario d'échec) consommés par `/code-review` | 5 | à faire |
| `EndConversation` | CC tools-reference | Outil de fin de conversation sur abus répété ou demande explicite | 2 | à faire |
| `Artifact` : publier un fichier HTML ou Markdown | CC tools-reference, artifacts, commands (`/artifacts`, `/artifact-*`) | Fichier servi par le client web local (127.0.0.1) et partagé par tunnel, sans compte ni hébergement claude.ai | 7 | à faire |
| `view_image`, génération d'image | Codex tools (`view_image`, `image_generation`) | Image lue par Read ; génération par un MCP | 2 | à faire |
| `request_permissions` : demande de droits en cours de tour | Codex tools (`request_permissions`, `request_rule`) | Demande de permission élargie remontée par la politique | 2 | à faire |
| `get_context_remaining`, `new_context_window`, `sleep`, `current_time` | Codex tools | Place restante au bandeau et dans `/context`, nouvelle fenêtre par compaction, attente, heure en message système | 2 | à faire |
| Outil `workflow` : lance un run multi-étapes en arrière-plan, budget hérité | CC tools-reference, workflows (`Workflow`, `/workflows`, `/deep-research`); Fork seam `workflow-tool`, cmd workflow | `tmrw workflow` en travail du daemon, budget hérité, notification de fin | 5 | à faire |

## Sessions et historique

| Fonctionnalité | Source | Équivalent tmrw | Tranche | Statut |
|---|---|---|---|---|
| Persistance des sessions et reprise après crash | CC sessions; Codex config (rollout, `sqlite_home`); Fork cmd session | Journal append-only SQLite (ADR 0003), reprise sans événement perdu ni dupliqué | 2 | à faire |
| `/resume`, `/continue`, sélecteur de sessions (nom, PR, `bg`) | CC commands, sessions; Codex slash (`/resume`) | Sélecteur dans le TUI, filtre par dossier, nom, PR et profondeur | 3 | à faire |
| `/clear`, `/reset`, `/new`, restauration de la conversation effacée | CC commands, checkpointing; Codex slash (`/new`, `/clear`) | Nouvelle conversation vide, la précédente reste au sélecteur | 3 | à faire |
| `/branch` : bifurquer la conversation | CC commands | Branche du journal au point choisi, l'original reste reprenable | 3 | à faire |
| `/fork`, `/subtask` : copie en session de fond ou sous-agent forké | CC commands, sub-agents, changelog 2.1.257; Codex slash (`/fork`) | Copie du journal vers une session du daemon, ou sous-agent `inherit` ; la copie garde le cache du préfixe de la conversation d'origine : le briefing de worktree arrive en message, pas en changement de prompt système | 4 | à faire |
| `/rename`, titre automatique, `/title` | CC commands; Codex slash (`/rename`, `/title`) | Nom de session, génération par le petit modèle, éléments du titre du terminal | 3 | à faire |
| `/rewind`, `/checkpoint`, `/undo`, `codex undo`, restauration de fichiers et de conversation | CC commands, checkpointing; Codex features (`undo`, `ghost_snapshot`); Fork cmd debug snapshot | Dépôt git fantôme par projet, instantané à chaque tour, retour des fichiers et du journal | 3 | à faire |
| Nettoyage du dépôt de snapshots (`gc`, alternates orphelins) | Fork seam `snapshot-alternates` | `gc` du dépôt fantôme sans retenter un échec sur objets illisibles | 3 | à faire |
| `/export`, export en texte ou Markdown, `/copy [N]`, `/raw` | CC commands (`/export`, `/copy`); Codex slash (`/export`, `/copy`, `/raw`); Fork cmd export | Export de la conversation, copie d'une réponse ou d'un bloc, mode brut | 3 | à faire |
| Export et import de session (fichier) | Fork cmd export, cmd import | `tmrw export` et `tmrw import` comme vues du journal ; pas d'import des sessions du fork TS (hors périmètre de la spec) | 7 | à faire |
| `/share`, liens de partage de session | CC commands, share-sessions; Fork cmd run (--share) | Lien servi par le client web local par tunnel, sans dépôt sur un serveur tiers | 7 | à faire |
| `/recap` et récapitulatif automatique au retour | CC commands, interactive-mode; Codex slash (`/recap`) | Résumé en une ligne du petit modèle, à la demande et après absence | 3 | à faire |
| `/btw`, `/side` : question à côté sans polluer la conversation | CC commands, interactive-mode; Codex slash (`/side`, `/btw`) | Question éphémère hors historique projeté | 3 | à faire |
| `/archive`, `/delete`, `codex archive/unarchive/delete`, `claude rm` | Codex cli (archive, unarchive, delete), slash; CC cli-reference (`rm`); Fork cmd session | Archivage et suppression de session par ID ou nom | 3 | à faire |
| `/rollout`, chemin du fichier de session | Codex slash (`/rollout`); Fork cmd db | Chemin du journal et de la base affichés ; `tmrw db path` | 3 | à faire |
| `codex queue` : message mis en file pour une session existante | Codex cli (queue); CC interactive-mode (messages en file) | `tmrw queue <session> "…"` livré au prochain point sûr | 4 | à faire |
| Messages envoyés pendant un tour : mise en file, envoi au tour suivant ou en direction | CC interactive-mode, changelog 2.1.275; Codex features (`steer`) | Prompts qui orientent au prochain tour de fournisseur ; option « en file » en fin de tour ; option à côté de l'orientation par défaut : touche d'envoi immédiat (Ctrl+Entrée) qui interrompt le tour en cours et envoie toute la file d'un coup, messages en gris jusqu'à réception par le modèle | 3 | à faire |
| `codex apply` : appliquer le dernier diff de l'agent à la copie locale | Codex cli (apply) | `tmrw apply` rejoue le dernier diff d'une session (cloud ou distante) en local | 6 | à faire |
| Historique des prompts (flèche haut, recherche) et `cleanupPeriodDays` | CC interactive-mode, settings; Codex config (`history`) | Historique des saisies par projet, rétention du journal 90 jours réglable | 3 | à faire |
| Mode transcript, vue condensée, `/focus`, `/tui` | CC interactive-mode, fullscreen, commands (`/focus`, `/tui`); Codex slash (`/tui`) | Zoom condensé jusqu'au détail brut, rendu plein écran ou classique | 3 | à faire |
| Taille des événements : patchs trop gros et fichiers secrets exclus des résumés | Fork seam `event-size`; Fork cmd db (prune) | Aucun événement au-delà du plafond, secrets masqués avant le journal, `tmrw db prune` | 2 | à faire |
| `db` : chemin, shell SQL, nettoyage et migrations | Fork cmd db; Codex cli (migrate-rollouts, migrate-nfs-db) | `tmrw db path/prune/check` ; pas de migration de format à reprendre (journal neuf) | 4 | à faire |
| Rétention et purge du journal détaillé | CC settings (`cleanupPeriodDays`), data-usage | Journal détaillé 90 jours, métriques agrégées indéfiniment | 4 | à faire |
| Liste de sessions en JSON, état lisible par script | CC agent-view (`claude agents --json`) | `tmrw agents --json` et lecture d'état depuis un script | 4 | à faire |
| Retour au dossier d'un worktree déplacé | CC vs-code (reopen), worktrees | La session retrouve son worktree par le journal | 5 | à faire |

## Contexte et cache

Priorité d'ingénierie n°1 (ADR 0007, 0015). Tout est jugé au banc sur le rapport qualité, perf et coût.

| Fonctionnalité | Source | Équivalent tmrw | Tranche | Statut |
|---|---|---|---|---|
| Préfixe de requête identique octet pour octet d'un tour à l'autre et entre rôles | CC prompt-caching; Codex features (`stable_environment_tools`); Fork seams `mcp-tool-order`, `stable-prefix` | Projection déterministe du journal : outils dans un ordre figé, noyau, couche de famille, contexte projet figé par session | 2 | à faire |
| Points d'arrêt de cache et TTL (5 min, 1 h), `promptCacheTtl`, `subagentPromptCacheTtl` | CC prompt-caching, settings-reference, changelog 2.1.243, 2.1.248; Fork seam `cache-ttl` | TTL adaptatif par point d'arrêt : 1 h pour le préfixe partagé et les attentes, 5 min quand l'agent enchaîne ; TTL propre à un agent (`experimental.cacheTtl` du frontmatter, 5 min ou 1 h) quand aucun réglage de sous-agent n'est posé | 2 | à faire |
| Breakpoint de cache posé quand un plugin d'auth déplace le système | Fork seam `auth-cache` | Remplacé : l'OAuth est natif (ADR 0004) et `tmrw-context` pose lui-même les points d'arrêt ; il n'y a plus de plugin à contourner | 2 | remplacé |
| `prompt_cache_key` et cache côté OpenAI | Codex config (`responses`); Fork decisions (adopté sans débat) | Clé de cache OpenAI posée par session et par préfixe partagé | 2 | à faire |
| Diagnostic de cache-miss avec sa cause, taux de hit au cockpit | Fork backlog #7; Fork seam `telemetry-record` | Chaque miss journalisé avec sa cause, taux de hit affiché | 2 | à faire |
| Messages système en cours de conversation (`role: system`, `clear_at`, `configuration_update`) pour plan, effort, rappels, notifications | CC context-window; Codex features (`current_time_reminder`, `steer`); Fork seam `unattended` | Rappels ajoutés à la suite sans réécrire l'historique, jamais collés à un `tool_result` ; rappel « personne ne peut répondre » en session sans humain | 2 | à faire |
| Environnement (cwd, shell, OS, date, branche) en message figé par session | CC context-window; Codex config (`include_environment_context`) | Message d'environnement en tête de conversation, figé | 2 | à faire |
| Prompt système : noyau commun, couche par famille (Anthropic, OpenAI, locaux), table par modèle, consignes de pas | CC prompt-caching (prompt de référence); Fork seam `claude-tools` (`ForkSystemPrompt`); Codex config (`model_instructions_file`, `developer_instructions`) | Prompt réécrit, versionné ; la version est inscrite au journal et un changement exige un A/B du banc. Livré : couches courtes pour Gemini, pour les petits modèles locaux (un pas à la fois, JSON d'arguments valide) et pour tout modèle inconnu (profil générique) ; ni table par modèle, ni version au journal, ni A/B du banc : couches jamais réglées ni mesurées | 2 | à faire |
| `tmrw doctor prompt` : audit des fichiers d'instructions | CC commands (`/doctor prompt-audit`) | Signale contradictions, cautions empilées, consignes obsolètes, fichiers de plus de 200 lignes, sans rien écrire | 2 | à faire |
| Liste des skills sur une ligne par skill | Fork seam `slim-skills` | Liste de skills compacte dans le contexte projet, descriptions coupées | 2 | à faire |
| Masquage des vieilles sorties d'outils avec stub informatif, restaurables depuis le journal | CC context-window; Fork seams `prune-default`, `pruned-stub`; Fork backlog #5 | Masquage par lots restaurable ; les anciennes versions de fichiers partent aux points de compaction seulement | 2 | à faire |
| Compaction structurée automatique au seuil min(80 % de la fenêtre, plafond tarifaire) | CC context-window, model-config (`/autocompact`), changelog 2.1.332; Codex config (`model_auto_compact_token_limit`, `model_post_turn_compact_threshold_percent`) | Résumé structuré par petit modèle et N derniers tours, préfixe intact ; si le résumé dépasse trois fois la limite de sortie, dernier essai en demandant un résumé plus court | 2 | à faire |
| `/compact [instructions]`, `compact_prompt`, `/context [all]` | CC commands (`/compact`, `/context`); Codex slash (`/compact`); Codex config (`compact_prompt`) | Compaction manuelle avec consigne de focus ; grille d'usage du contexte | 3 | à faire |
| Compaction aux bons moments : fin de tâche, cache froid | Fork seam `smart-compaction` | Compaction de préférence quand le cache est froid ou à une frontière de tâche, si le gain est positif | 2 | à faire |
| Compaction à l'inactivité : conversation de 200 000 tokens ou plus laissée au repos environ 54 min, compactée avant l'expiration du cache de 1 h | CC context-window, changelog 2.1.299, 2.1.302, 2.1.314 | Résumé préparé pendant l'attente et utilisé au message suivant si le cache a expiré ; seuil réglable (`CLAUDE_CODE_IDLE_COMPACT_MIN_TOKENS`, 200 000 par défaut) et interrupteur (`idleCompaction`, ligne de `/config`) ; actif aussi sans télémétrie et hors API Anthropic une fois le cache de 1 h activé | 2 | à faire |
| Résumé qui rejoue la dernière requête pour profiter du cache | Fork seams `compaction-remember`, `cached-compaction` | Le résumé réutilise le préfixe encore chaud quand c'est moins cher que le transcript, sinon attend le cache froid | 2 | à faire |
| Faits ajoutés au résumé : fichiers modifiés, todo, erreurs récentes | Fork seam `compaction-facts` | Faits tirés des données du journal, insérés dans le résumé structuré | 2 | à faire |
| Compaction côté serveur et édition de contexte (`context-management`) | Codex features (`context_management`, `remote_compaction_v2`, `async_compaction`) | Fonctions serveur activables par modèle si le banc le justifie | 2 | à faire |
| Fenêtre de contexte longue (1M), `/autocompact` | CC model-config, commands (`/autocompact`); Codex config (`model_context_window`) | Fenêtre lue par modèle, seuil de compaction réglable | 2 | à faire |
| Orientation juste à temps, Grep orienté agent, pas de repo map | Fork backlog #8 | Remplacé : liste de fichiers incrémentale, LSP paresseux et Grep qui renvoie la structure englobante ; un repo map se périme et coûte des tokens à chaque tour, l'orientation à la demande non (spec, hors périmètre) | 2 | remplacé |
| Index de graphe de code (graphify) | Fork backlog #8 | Remplacé : graphify reste un skill externe lancé à la main, hors du produit et du banc (décisions) | 2 | remplacé |
| Appel court du petit modèle avec plafond de tokens de sortie | Fork seam `small-output-cap` | Plafond `max_tokens` sur les appels du petit modèle (titre, suggestion, signaux) | 2 | à faire |
| Résultats d'outils avec images, plafond d'images | Codex features (`unified_image_budget`, `compaction_image_budget`) | Budget d'images par requête et à la compaction | 2 | à faire |
| Réinjection du contexte après compaction (règles, skills, mémoire) | CC context-window (what survives compaction) | CLAUDE.md, rules, skills invoqués et mémoire rechargés après compaction | 2 | à faire |
| Prise en compte d'un CLAUDE.md modifié en cours de session | CC memory; Fork decisions (System prompts) | Message système avec diff court, préfixe inchangé | 2 | à faire |
| Prédiction préservant les outils du parent (sous-agents) | Codex features (`prediction_preserve_parent_tools`, `subagent_default_context_limits`) | Sous-agents lancés avec le même préfixe d'outils que le parent | 2 | à faire |

## Pilotage et modèles

Router natif (ADR 0014), providers (ADR 0004), effort, quota et fast mode.

| Fonctionnalité | Source | Équivalent tmrw | Tranche | Statut |
|---|---|---|---|---|
| `/model`, sélecteur, alias (`sonnet`, `opus`, `haiku`), `availableModels`, `modelOverrides`, `/models` | CC commands, model-config; Codex slash (`/model`), config (`model`, `model_catalog_json`); Fork cmd models | Sélecteur de modèle par session ou par défaut, catalogue par provider, `tmrw models` | 3 | à faire |
| Presets réutilisables de prompts et de commandes (`/presets`) | Codex slash (`/presets`) | Prompts enregistrés et rejouables, alias des commandes personnalisées (voir Skills) | 3 | à faire |
| Provider Anthropic natif : OAuth d'abonnement (`tmrw login`), clé API, `claude setup-token` | CC cli-reference (`auth login`, `setup-token`), authentication; Fork cmd providers (login) | Login OAuth propre à `tmrw`, tokens 0600, clés lues dans l'`auth.json` du fork. Livré (ADR 0016) : comptes nommés par provider (`tmrw login --provider anthropic --account <nom>`, `--api-key` pour un compte à la clé), registre `accounts.json` 0600 sans aucun token, import des magasins existants (tmrw, fork, tout `CLAUDE_CONFIG_DIR`) dont le refresh réécrit toujours le magasin d'origine sous verrou. Le login OAuth réel n'est testé que contre un faux serveur. Hors périmètre : `claude setup-token` | 1 | fait |
| Provider OpenAI-compatible (OpenAI, modèles locaux), `model_providers`, Responses API | Codex config (`model_provider`, `model_providers`, `openai_base_url`); Fork cmd providers | Client OpenAI-compatible, `prompt_cache_options`, effort par `configuration_update`. Livré : adaptateur Chat Completions en flux, endpoints nommés de `tmrw.jsonc` (`endpoints`: `base_url`, `api_key_env`, `models`, `local`, `ollama`, `cache`, `short_tool_ids`, projet par-dessus utilisateur champ par champ), préréglages OpenRouter, Mistral, DeepSeek, Ollama et LM Studio, clé lue dans la variable nommée par `api_key_env` seulement, coût des modèles Mistral et DeepSeek connus, inconnu sans coût. Adaptateur Gemini natif (API `streamGenerateContent`, signatures de pensée rejouées, jetons en cache, quota épuisé distingué du 429 transitoire pour la bascule de comptes, clé stockée par `tmrw login --provider gemini --api-key --account <nom>`, login Google importé de Gemini CLI par `tmrw auth import --source gemini-cli`, point d'accès Code Assist). Tout testé contre des faux serveurs, jamais essayé contre l'API réelle ; les enregistrements réels viennent du fork pour Gemini, DeepSeek, OpenRouter et Groq, le reste est écrit à la main. Reste : login Google natif, `onboardUser` de Code Assist, cache de contexte explicite Gemini, palier Gemini au-delà de 200k jetons | 2 | fait |
| Rejeu d'items `function_call` sans arguments vers l'API Responses | Fork seam `responses-arguments` | `"{}"` injecté pour les items rejoués sans arguments | 2 | à faire |
| Login ChatGPT, `codex login/logout`, stockage des identifiants (keyring) | Codex cli (login, logout), config (`cli_auth_credentials_store`) | Login OpenAI par clé ou OAuth quand le provider l'autorise ; stockage 0600 | 2 | à faire |
| `/login`, `/logout`, `claude auth status`, `apiKeyHelper`, `forceLoginMethod` | CC commands, cli-reference, authentication | `tmrw login/logout/auth status`, aide de clé externe, méthode de login imposée. Livré : `tmrw auth list`, `status`, `logout`, `import`, `default`, `failover` (sortie sans secret, type d'abonnement et âge du quota). Pas livré : commandes `/login` et `/logout` du TUI, aide de clé externe, méthode de login imposée | 1 | fait |
| Bedrock, Vertex (Agent Platform), Foundry, Claude Platform on AWS, `/setup-bedrock`, `/setup-vertex` | CC amazon-bedrock, google-vertex-ai, microsoft-foundry, commands | Variantes de transport du client Anthropic, assistants de configuration | 7 | à faire |
| Passerelles LLM (`ANTHROPIC_BASE_URL`, proxy d'entreprise, `llm-gateway`) | CC llm-gateway, network-config; Codex cli (responses-api-proxy) | URL de base et en-têtes personnalisés, proxy et CA lus dans l'environnement | 2 | à faire |
| `/effort`, `effortLevel`, `maxEffortLevel`, `ultrathink` (un tour), `ultracode` | CC commands, model-config, settings-reference, changelog 2.1.251, 2.1.257; Codex config (`model_reasoning_effort`, `plan_mode_reasoning_effort`) | Effort forcé jusqu'à nouvel ordre ; mot-clé pour un tour ; niveau au bandeau ; effort par défaut mémorisé par modèle (chacun garde le sien au changement) ; `s` dans `/effort` pour la session seule | 2 | à faire |
| Effort par type de pas (plan, première tentative, boucle d'outils, débogage, preuve et revue) avec hystérésis | Fork seam `route-effort`; Codex features (`reasoning_effort_override`) | Table d'effort par type de pas, message système, journal par pas | 2 | à faire |
| Thinking, résumés de réflexion, `alwaysThinkingEnabled`, `showThinkingSummaries`, `hide_agent_reasoning`, `model_reasoning_summary` | CC settings-reference, model-config; Codex config | Réflexion activable, résumés affichés ou masqués, tokens de réflexion journalisés | 2 | à faire |
| `model_verbosity`, `personality` | Codex config (`model_verbosity`, `personality`) | Verbosité et ton réglables par profil et par output style | 2 | à faire |
| `/fast`, `fastMode`, `service_tier`, mode ultra-rapide | CC commands, fast-mode; Codex config (`service_tier`), features (`fast_mode`, `ultrafast_mode`) | Fast mode décidé au début de la session (cache séparé) | 2 | à faire |
| `--fallback-model`, `fallbackModel`, `switchModelsOnFlag`, `deniedModels` | CC cli-reference, settings-reference | Modèles de repli et modèles interdits par la politique | 2 | à faire |
| Router : choix de la paire (modèle, effort) par coût espéré, journalisé avec son calcul | Fork seams `route-turn`, `route-global`, `route-provider`, `route-language`, `route-session-model` | Router natif (ADR 0014) : fournisseur puis paire (modèle, effort) par coût espéré, avec santé du fournisseur, marge de fenêtre, cache chaud et pression de quota ; reste sur le fournisseur courant sauf gain net ; décision journalisée avec son calcul ; P(réussite) apprises du banc puis du journal. Remplace llm-router et le provider virtuel `router/*`, sans modèle fictif à résoudre par session | 4 | à faire |
| Router relatif au provider : bascule seulement sur panne, quota ou gain net, handoff compacté | Fork seams `handoff`, `route-fallback` | Provider changé sur panne ou quota épuisé, handoff compacté par le modèle de destination, cooldown du modèle en échec | 4 | à faire |
| Modèle de sous-agent routé, `explore` sur le petit modèle, effort le plus bas | Fork seams `subagent-model-routing`, `route-subagent` | Effort de rôle sans héritage du parent, petit modèle pour l'exploration | 4 | à faire |
| Rappel de `plan_enter` sur demande ambiguë | Fork seam `route-plan` | Le Router suggère le plan une fois, au premier pas, selon l'ambiguïté | 4 | à faire |
| Escalade en trois barreaux (effort, brief vers un sous-agent fort, session suivante sur le modèle fort) | Fork backlog #11; Fork cmd auto | Brief borné, plafond de tentatives par barreau, inbox en dernier recours | 4 | à faire |
| Outil advisor : second modèle consulté aux moments clés | CC advisor, commands (`/advisor`), settings-reference (`advisorModel`) | Option jugée au banc, pas le défaut (lit tout le transcript) | 4 | à faire |
| Quota d'abonnement : fenêtres 5 h et 7 j, `/usage`, `/rate-limit-options`, attente de remise à zéro | CC commands, costs, interactive-mode; Codex slash (`/usage`); Fork seam `quota-headers` | Lecture des en-têtes `anthropic-ratelimit-unified-*`, occupation des fenêtres, attente et reprise automatiques. Livré : lecture des fenêtres 5 h et 7 j à chaque réponse, rangée par compte dans `accounts.json` (visible par `tmrw auth list`), distinction quota épuisé (`ErrorKind::QuotaExhausted`) et 429 transitoire, bascule sur le compte suivant. Reste : `/usage`, `/rate-limit-options`, attente de remise à zéro, répartition par le Router | 4 | à faire |
| Wrap-up à 85 % puis 95 % d'une fenêtre : commandes de fond refusées, effort réduit | Fork seam `wrap-up`; Fork cmd auto (`--quota-threshold`) | Wrap-up du fork appliqué, effort réduit sauf sur les pas décisifs | 4 | à faire |
| Budget en dollars par arbre de sessions : conclusion à 100 %, arrêt à 120 % | Fork seam `budget`; CC cli-reference (`--max-budget-usd`) | Budget par ticket : inbox à 80 %, arrêt propre à 100 % | 4 | à faire |
| Créneaux de quota : travail lourd sur fenêtre fraîche ou hors heures | Fork backlog #17 | Planification du travail lourd selon l'occupation des fenêtres | 6 | à faire |
| Modèles locaux : Ollama, LM Studio, `oss_provider` | Codex cli (`--oss`), config (`oss_provider`); CC model-config | Providers locaux OpenAI-compatibles, repli BM25 pour la recherche d'outils. Livré : Ollama et LM Studio par l'adaptateur OpenAI-compatible, profil de petit modèle local (couche courte, six outils : Read, Grep, Glob, Bash, Edit, Write, sans sous-agent ni MCP), réparation du JSON d'arguments cassé, fenêtre de contexte lue dans `/api/show` d'Ollama avec avertissement quand `num_ctx` n'est pas fixé (Ollama sert alors 4096 jetons par défaut), coût nul, aucun cache supposé. Jamais essayé contre un vrai Ollama ou LM Studio. Reste : contexte de LM Studio, appels d'outils en texte (`<tool_call>`), balises `<think>` en ligne, repli BM25 | 2 | fait |
| Préchargement d'outils différés et tri du masquage par Jev | Fork seams `tools-preload`, `prune-keep`; Fork decisions (Jev) | Service Jev partagé (ou petit modèle) : préchargement d'outils et tri du masquage aux frontières | 4 | à faire |
| Jev : signaux du Router, classifieur du mode auto, garde contre l'injection | Fork decisions (Jev); Fork seams `route-turn`, `guard-plugin` | Service natif partagé : client unique, timeout, mode shadow, journal | 4 | à faire |
| `tool_suggest`, recommandation de plugins | Codex config (`tool_suggest`), features (`recommended_plugins`) | Suggestion d'outil différé au modèle par la recherche d'outils | 2 | à faire |

## Permissions et sandbox

Politique souveraine (ADR 0010), sémantique de Claude Code étendue, sandbox porté de srt.

| Fonctionnalité | Source | Équivalent tmrw | Tranche | Statut |
|---|---|---|---|---|
| Règles `allow`, `ask`, `deny` : `Bash(cmd:*)`, `Read`, `Edit`, `WebFetch(domain:…)`, `mcp__srv__outil`, `Agent(…)`, `Skill(…)` | CC permissions, settings-reference, changelog 2.1.178, 2.1.331 | Évaluateur maison des règles de Claude Code, étendu aux chemins, au réseau, aux coûts et aux modèles ; règles `Tool(param:value)` sur les paramètres d'entrée d'un outil, joker `*`, par exemple `Agent(model:opus)` pour refuser les sous-agents Opus, sans bloquer le message de suite à un sous-agent lancé sans modèle nommé | 2 | à faire |
| Chaque sous-commande Bash évaluée séparément (`git status && curl … sh`) | CC permissions, changelog 2.1.246; Codex execpolicy | Découpe par tree-sitter-bash, verdict par sous-commande sur l'argv parsé ; avertissement au démarrage pour une règle `Bash` à joker avant la sous-commande (`Bash(git * main)`), qui couvre aussi des options insérées avant elle | 2 | à faire |
| Règles d'exécution `execpolicy` (`.rules`), `codex execpolicy check`, `request_rule` | Codex cli (execpolicy), docs/execpolicy | Règles de préfixes de commandes lues en plus des règles de Claude Code, commande `tmrw policy check` | 2 | à faire |
| Modes `default`, `acceptEdits`, `plan`, `dontAsk`, `bypassPermissions` ; `Shift+Tab` pour les parcourir ; mode retenu par session | CC permission-modes, commands (`/plan`, `/permissions`), changelog 2.1.257; Codex slash (`/permissions`, `/plan`); Fork seam `permission-mode` | Mêmes modes, cycle au clavier, mode du fork converti en règle marqueur ; `defaultMode: "bypassPermissions"` ignoré dans les réglages de projet et locaux, accepté seulement en réglages utilisateur ou managés ou par `--permission-mode` | 2 | à faire |
| Mode `auto` : classifieur qui décide, `autoMode.environment`, `/auto-mode-setup`, `claude auto-mode defaults/reset`, revue des refus | CC permission-modes, auto-mode-config, approvals-classifiers; Codex slash (`/auto-review`), config (`auto_review`, `approvals_reviewer`); Fork seam `auto-mode` | Classifieur sur Jev ou le petit modèle, règles éditables, refus consultables ; `--auto` et `--yolo` n'approuvent jamais `sandbox_escape` | 4 | à faire |
| Approbation par politique d'organisation (Claude Approvals, règles GitHub, PR) | CC approvals, approvals-policy, approvals-github-rules, approvals-pull-requests, commands (`/claude-approvals`) | Politique souveraine locale en fichier, règles sur les PR via l'adaptateur GitHub | 7 | à faire |
| Politiques d'approbation Codex : `untrusted`, `on-request`, `granular`, `never` ; `--ask-for-approval` | Codex cli (`-a`), config (`approval_policy`) | Correspondances vers les modes de la politique, `granular` en règles par catégorie | 2 | à faire |
| `default_permissions`, profils de permissions nommés, `projects` (niveau de confiance par dossier) | Codex config (`default_permissions`, `permissions`, `projects`) | Profils de permissions dans `tmrw.jsonc`, confiance par projet avant de charger hooks et MCP | 2 | à faire |
| Dialogue de confiance du dossier à la première ouverture | CC security, settings; Codex config (`projects`, hook trust) | Écran de confiance avant d'exécuter hooks, MCP ou commandes du dépôt | 3 | à faire |
| `PermissionRequest`, `permission.ask`, décision par hook | CC hooks; Codex hooks; Fork seam `permission-ask-hook` | Les demandes passent par les hooks avant l'humain ; un `deny` de la politique l'emporte toujours | 3 | à faire |
| Frontière de décision : l'irréversible remonte toujours à l'humain | Fork backlog #12; Fork decisions (frontière de décision) | Politique de frontière (données, interface publique, argent, sécurité, prod) ; autonomie graduée par risque | 4 | à faire |
| Sandbox : bwrap, namespaces, seccomp, schéma `sandbox` de Claude Code lu tel quel | CC sandboxing, settings-reference (`sandbox.*`); Codex features (`use_linux_sandbox_bwrap`), cli (sandbox, debug); Fork seams `sandbox`, `sandbox-config` | Port Rust de srt : bwrap, seccompiler, schéma `sandbox` ; bloc du fork converti | 2 | à faire |
| Réseau par domaine : proxy HTTP/SOCKS embarqué, `network.allowedDomains`, refus qui remonte en demande | CC sandboxing; Codex features (`network_proxy`), config (`sandbox_workspace_write`) | Proxy embarqué filtrant par domaine ; un hôte non autorisé devient une demande de permission | 2 | fait |
| `/sandbox`, `sandbox.enabled`, `excludedCommands`, `autoAllowBashIfSandboxed`, `failIfUnavailable` | CC commands, sandboxing, settings-reference | Bascule de la sandbox, commandes exclues, auto-approbation des commandes sandboxées | 2 | à faire |
| `sandbox.credentials` : fichiers d'identifiants et variables secrètes illisibles pour les commandes, masquage de valeurs et de JWT | CC sandboxing, settings-reference, changelog 2.1.187, 2.1.221, 2.1.224 | Les commandes confinées ne lisent ni fichiers d'identifiants ni variables secrètes ; copie sentinelle (fichier entier ou portions captées par `extract`) dont le proxy substitue la vraie valeur à la sortie (`mode: "mask"`, Linux, repli sur `deny` ailleurs), masquage des JWT par claim (`decode: "jwt"`, `maskClaims`), re-signature SigV4 AWS ; ces options exigent `network.tlsTerminate` et ne se lisent que des réglages utilisateur, managés ou `--settings` | 2 | à faire |
| Clés de sandbox : `network.strictAllowlist`, `filesystem.disabled`, `allowed_domains` par commande | CC sandboxing, settings-reference, changelog 2.1.216, 2.1.219, 2.1.271 | Hôtes hors liste refusés sans demande (étend la ligne Réseau par domaine) ; isolation du système de fichiers coupée en gardant le contrôle du réseau ; en mode auto avec sandbox, `allowed_domains` sur Bash et Monitor : les hôtes nécessaires sont revus avec la commande et ouverts pour elle seule | 2 | à faire |
| `dangerouslyDisableSandbox` et permission `sandbox_escape` | CC sandboxing; Fork seam `sandbox` | Paramètre Bash soumis à la permission `sandbox_escape`, toujours demandé à l'humain | 2 | fait |
| Modes `read-only`, `workspace-write` (racines inscriptibles, réseau), `danger-full-access` ; `codex sandbox`, `/elevate-sandbox` | Codex cli (`--sandbox`, sandbox, debug), config (`sandbox_mode`, `sandbox_workspace_write`) | Correspondance vers `sandbox.filesystem` et `network` ; `tmrw sandbox <cmd>` lance une commande confinée | 2 | à faire |
| Environnement des commandes : `shell_environment_policy`, `env`, masquage des secrets, durcissement du processus | Codex config (`shell_environment_policy`, `allow_login_shell`), features (`credential_masking`); CC settings (`env`) | Variables d'environnement filtrées avant Bash, secrets masqués avant le journal, les logs et le modèle | 2 | à faire |
| Écriture limitée au dossier de travail et aux worktrees de la session | CC permissions (`blockWritesOutsideWorkingDirectories`); Fork seam `memory-permission` | Règle par défaut ; la mémoire du projet est inscriptible sans demande | 2 | à faire |
| Chemins protégés (`.git`, `.claude`, `.env`) | CC permissions, sandboxing | Chemins sensibles refusés ou confirmés par défaut, y compris `.tmrw` | 2 | à faire |
| Garde contre l'injection de prompt dans les sorties `WebFetch` et MCP | CC security, sub-agents (subagent output scanning); Fork seam `guard-plugin` | Détection par Jev, avertissement fixe, session marquée 10 minutes, mode auto sans approbation sur ce seul signal | 4 | à faire |
| Entrées tierces comme données : sorties d'outils, MCP, fichiers, canaux, ACP | CC security; Fork decisions | Bornées en taille, jamais interprétées comme config ou instructions | 2 | à faire |
| `/fewer-permission-prompts` : allowlist tirée des transcripts | CC commands | Skill natif qui propose des règles `allow` depuis le journal | 4 | à faire |
| Paramètres managés : `managed-settings.json`, `allowManagedPermissionRulesOnly`, `disableBypassPermissionsMode`, `denyInsteadOfPrompting` | CC managed-settings, permissions, settings-reference; Codex config (`requirements`) | Niveau managé lu sous `/etc/tmrw/` et prioritaire sur les trois autres | 3 | à faire |
| Paramètres managés par le serveur de l'éditeur, `server-managed-settings`, `claude-security` | CC server-managed-settings, claude-security | Remplacé : le niveau managé par fichier couvre la politique d'organisation sans serveur d'éditeur ni télémétrie | 3 | remplacé |
| Revue de sécurité du diff : `/security-review`, plugin security-guidance | CC commands, security-guidance | Commande et skill de revue de sécurité du diff, via le reviewer | 5 | à faire |
| Confirmation avant action destructive : `push --force`, `DROP`, `rm` hors worktree | Fork backlog #12 | Actions destructives classées irréversibles : approbation obligatoire, jamais en `bypassPermissions` | 4 | à faire |
| Sessions restreintes pour banc d'évaluation (`--restricted`) | CC cli-reference | Démarrage qui n'exécute rien et ne lit pas la machine | 3 | à faire |

## Sous-agents et orchestration

| Fonctionnalité | Source | Équivalent tmrw | Tranche | Statut |
|---|---|---|---|---|
| Outil `Agent` / `Task` : sous-agent au contexte propre, rapport borné et structuré | CC tools-reference, sub-agents, changelog 2.1.212; Codex tools (`spawn_agent`, `wait`); Fork backlog #5 | `Task` du noyau ; retour borné en tokens ; appel au parent sans polluer son contexte ; le paramètre `mode` est déprécié (ignoré) : le sous-agent hérite du mode de permission du parent | 2 | à faire |
| Sous-agents intégrés (`Explore`, `Plan`, `general-purpose`) | CC sub-agents | Agents livrés d'origine, rôles à effort propre (explore bas, reviewer haut) | 2 | à faire |
| Définitions d'agents : `.claude/agents/*.md`, frontmatter (`tools`, `disallowedTools`, `model`, `permissionMode`, `maxTurns`, `skills`, `mcpServers`, `hooks`, `memory`, `effort`, `isolation`, `color`, `initialPrompt`, `background`) | CC sub-agents; Codex config (`agents`, rôles d'agents) | Lus tels quels (surface Claude Code) avec champs `tomorrow.*` ; `/agents` | 3 | à faire |
| Sous-agents en arrière-plan : actifs par défaut, plafond de 20 simultanés, `run_in_background` | CC sub-agents, tools-reference, changelog 2.1.217; Fork seams `background-default`, `background-cap` | Au plus 20 sous-agents simultanés comme Claude Code (`CLAUDE_CODE_MAX_CONCURRENT_SUBAGENTS`), réglable, notification de fin ; le plafond de 4 du fork n'est pas repris (les limites suivent Claude Code). Code encore à 4 (`MAX_CONCURRENT` dans `tmrw-tools`) | 2 | à faire |
| Profondeur de sous-agents : un sous-agent peut en lancer d'autres | CC sub-agents (nested), changelog 2.1.217; Fork seam `subagent-depth` | Pas d'imbrication par défaut comme Claude Code (`CLAUDE_CODE_MAX_SUBAGENT_SPAWN_DEPTH` pour autoriser plus), réglable ; le défaut de profondeur 2 du fork n'est pas repris. Code encore à profondeur 2 (`MAX_DEPTH` dans `tmrw-tools`) | 2 | à faire |
| Sous-agent forké qui reprend historique, agent, modèle et permissions du parent (`inherit`) | CC sub-agents (fork), commands (`/subtask`); Fork seam `subagent-inherit` | Paramètre `inherit` avec préambule de fork ; préfixe partagé avec le parent | 2 | à faire |
| Plafonds de délégation : 200 sous-agents lancés et 200 recherches web par session | CC sub-agents, tools-reference, changelog 2.1.212, 2.1.290 | Compteurs par session remis à zéro par `/clear`, refus avec consigne actionnable au-delà, réglables (`CLAUDE_CODE_MAX_SUBAGENTS_PER_SESSION`, `CLAUDE_CODE_MAX_WEB_SEARCHES_PER_SESSION`). Claude Code a remplacé le plafond de recherches par un budget rechargé de 100 appels par heure en session interactive (2.1.290) : choix du mode interactif laissé ouvert | 2 | à faire |
| Effort d'un sous-agent : paramètre `effort` de l'outil `Agent`, `CLAUDE_CODE_SUBAGENT_EFFORT` | CC sub-agents, tools-reference, changelog 2.1.292, 2.1.316 | Le modèle choisit l'effort du sous-agent à l'appel ; à défaut, la variable le fixe quand rien d'autre n'en nomme un, au lieu d'hériter de la session ; priorité à écrire avec l'effort de rôle (voir Pilotage et modèles) | 2 | à faire |
| Demandes de permission d'un sous-agent de fond : elles remontent dans la session principale | CC sub-agents, permissions, changelog 2.1.186 | Plus de refus automatique : le dialogue nomme l'agent demandeur et Échap refuse cet outil seulement | 3 | à faire |
| Sous-agent en worktree (`isolation: "worktree"`), changements rendus en commit sur une branche | CC sub-agents, worktrees; Fork seam `worktree-isolation` | Worktree dédié pour les agents qui écrivent, pool chaud en tranche 5, branche `tmrw/<nom>` | 5 | à faire |
| Agents en lecture seule partageant le worktree du parent | Fork decisions (Isolation) | Les agents qui ne font que lire n'ont pas de worktree propre | 2 | à faire |
| `opencode run` attend les sous-agents de fond avant de quitter | Fork seam `run-wait-background` | `tmrw -p` attend les tâches de fond et émet leur résultat avant de sortir | 1 | à faire |
| `/tasks`, `/bashes`, `TaskStop`, gestion du travail de fond de la session | CC commands, tools-reference; Codex slash (`/ps`, `/stop`) | Vue des tâches de fond (shell, sous-agents, workflows) avec arrêt. `TaskStop` livré pour les commandes Bash de fond (`task_id`, `shell_id` accepté), sans approbation ; reste la vue `/tasks` | 3 | à faire |
| `/background`, `/bg`, `/fork`, `/stop`, vue des agents (`claude agents`), peek et réponse | CC commands, agent-view; Codex slash (`/agents`, `/multi-agents`), cli (agents) | Sessions détachées dans le daemon, vue agents du cockpit, aperçu et réponse sans s'attacher | 4 | à faire |
| Messagerie entre sessions vivantes, noms de pairs | CC cross-session-messaging, changelog 2.1.222, 2.1.224, 2.1.236, 2.1.238, 2.1.248; Codex features (`agent_message_board`, `send_async_message`); Fork seam `messaging` | Boîte par session dans le daemon, livrée en message synthétique, outils différés ; politique d'acceptation des messages entrants (`crossSessionInbound`, `dialogExpiry`) : un message vers une session en permissions contournées attend l'approbation de l'utilisateur, les autres sont livrés ; un refus est signalé à l'expéditeur ; une valeur invalide retient les messages (réglages utilisateur) ou les refuse (managés) jusqu'à correction ; `notify_when_idle` : un avis unique quand l'autre session devient inactive | 4 | à faire |
| `/batch` : changement de grande ampleur découpé en 5 à 30 unités, un worktree et une PR par unité | CC commands (`/batch`), worktrees, changelog 2.1.229; Fork backlog #20 | Fan-out en worktrees, file de merge interne, agent de résolution de conflits ; agents frères d'un même fan-out échelonnés pour que les suivants lisent le préfixe déjà en cache au lieu de le repayer (`CLAUDE_CODE_WORKFLOW_PREFIX_STAGGER_MS`) | 5 | à faire |
| Pool de worktrees chauds, notification de conflit de fichiers entre agents | Fork decisions (Accélérateurs); CC worktrees (`worktree.*`, hooks `WorktreeCreate`, `WorktreeRemove`) | Pool chaud, conflit notifié aux deux agents, hooks de worktree pour les VCS non git | 5 | à faire |
| Workflows dynamiques : un script orchestre de nombreux sous-agents (`/workflows`, `/deep-research`) | CC workflows, commands, changelog 2.1.229; Fork seam `workflow-tool`, cmd workflow | Workflow en travail du daemon, vue d'avancement avec pause, reprise et sauvegarde ; mêmes agents frères échelonnés pour réutiliser le préfixe en cache | 5 | à faire |
| Agent teams : coéquipiers qui se parlent, tâches partagées, affichage tmux ou iTerm2 | CC agent-teams, cli-reference (`--teammate-mode`), hooks (`TeammateIdle`); Codex features (`multi_agent_v2`, `enable_fanout`, `multi_agent_mode`) | Équipes sous tmux avec liste de tâches partagée et messages directs, mode en processus | 7 | à faire |
| Modes de collaboration (plan, défaut) et `collaboration-mode-templates` | Codex features (`collaboration_modes`), slash (`/plan`) | Modes de session par message système (plan, build) | 2 | à faire |
| Outils multi-agents : `spawn_agent`, `send_input`, `wait`, `resume_agent`, `close_agent` | Codex tools (multi_agents) | `Task`, `SendMessage`, attente d'une tâche, reprise et fermeture d'un sous-agent | 2 | à faire |
| Plafond de contexte et fenêtre de compaction des sous-agents (`autoCompactWindow`, `omitClaudeMd`) | CC sub-agents; Codex features (`subagent_default_context_limits`) | Fenêtre et contexte projet réglables par agent | 2 | à faire |
| Sous-agent reviewer froid avant de déclarer fini | Fork backlog #10 | Reviewer configuré par `tomorrow.*`, appelé avant « Livré » (voir Autonomie) | 5 | à faire |
| Mémoire persistante par agent (`memory: user, project, local`) | CC sub-agents (persistent memory) | Mémoire d'agent dans les trois portées, lue au démarrage du sous-agent | 3 | à faire |
| Workers distants : missions longues et builds lourds sur un autre hôte | Fork backlog #21 | Travaux déportés sur un daemon distant (voir Distant) | 6 | à faire |
| Messages d'erreur et filtrage de la sortie d'un sous-agent (scan de sortie) | CC sub-agents (API errors, output scanning) | Erreurs d'API des sous-agents remontées au parent, sortie bornée et scannée | 2 | à faire |

## Planification et routines

Le daemon local ou distant lance les routines sans TUI ouvert (spec, tranche 6).

| Fonctionnalité | Source | Équivalent tmrw | Tranche | Statut |
|---|---|---|---|---|
| `/loop [intervalle] [prompt]` à intervalle fixe, auto-rythmé, ou prompt de maintenance (`loop.md`) | CC commands, scheduled-tasks | `/loop` dans le daemon, rythme choisi par le modèle, `loop.md` lu | 6 | à faire |
| `CronCreate`, `CronList`, `CronDelete` : tâches planifiées dans la session | CC tools-reference, scheduled-tasks | Outils cron de session, exécutés par le daemon, annulables | 6 | à faire |
| `ScheduleWakeup`, réveil unique en message `<scheduled-wakeup>`, un seul en attente par session | CC tools-reference; Fork seam `wakeups`, backlog #7 | Réveils durables du daemon, cadence alignée sur le TTL du cache | 6 | à faire |
| Rappel unique (« rappelle-moi dans 30 minutes ») | CC scheduled-tasks | Réveil à date fixe livré à la session | 6 | à faire |
| `/schedule`, `/routines`, `RemoteTrigger` : routines dans le cloud (planning, API, GitHub) | CC routines, commands, tools-reference | Remplacé par des routines du daemon distant : cron, déclencheur HTTP local et événements GitHub, sans service hébergé et avec le même plafond de budget | 6 | remplacé |
| Planification en langage naturel, vue des runs passés et à venir | Fork backlog #18; CC routines | Parseur de planning par le petit modèle, vue des runs au cockpit et au web | 6 | à faire |
| `opencode schedule add/list/rm/run/tick/install/uninstall`, routines cron du fork | Fork cmd schedule | `tmrw schedule …` sur le daemon ; plus de `tick` externe ni de crontab à installer | 6 | à faire |
| Tâches planifiées de l'app desktop | CC desktop-scheduled-tasks | Même moteur de routines, vue dans la coque desktop | 7 | à faire |
| Déclencheurs événementiels : CI, issue étiquetée `agent`, webhook HTTP, surveillance de fichiers | Fork backlog #16; CC routines (GitHub, API) | Déclencheurs du daemon sur webhooks, adaptateur GitHub et surveillance de fichiers | 6 | à faire |
| `/goal [condition]` : travailler jusqu'à ce que la condition soit vraie | CC commands, goal; Codex slash (`/goal`), config (`goals`) | Condition évaluée à chaque fin de tour, preuve exigée avant d'arrêter | 5 | à faire |
| Mode `opencode auto` : boucle jusqu'à une condition, budget, seuil de quota, itérations max | Fork cmd auto (`--until`, `--budget`, `--quota-threshold`, `--max-iterations`) | Travail autonome avec preuves, budget et seuil de quota | 5 | à faire |
| Surveillance de PR : correctifs sur CI rouge, traitement des commentaires, rebase | CC commands (`/ship`, `/steward`, `/autofix-pr`), pr-steward; Fork backlog #15 | Surveillant de PR dans le daemon, sans cloud ; arrêt par `/ship stop` | 6 | à faire |
| Reprise de session « pendant ton absence », digest | Fork backlog (Plus tard) | Digest du cockpit : à décider, en cours, livré, coût | 4 | à faire |
| Tâches de fond lancées par un hook ou un MCP (canaux) | CC channels, channels-reference | Canaux entrants qui réveillent une session (voir Distant) | 6 | à faire |

## Autonomie, travaux et décisions

Le fork n'a que des items de backlog ici (aucun fait) ; Claude Code et Codex n'ont pas d'équivalent complet.
Ces lignes couvrent donc ce que la spec ajoute aux trois sources.

| Fonctionnalité | Source | Équivalent tmrw | Tranche | Statut |
|---|---|---|---|---|
| Mission durable multi-sessions : objectif, critères, jalons, budget, ledger réinjecté ; outil `mission`, `/mission` | Fork backlog #1; Fork cmd auto | Objectif, epic, ticket, session en journal local ; registre JSON des critères (`passes`) et fichier de progression | 5 | à faire |
| Reset au jalon : session fraîche avec le ledger et l'état git | Fork backlog #2 | Une session par critère, qui commit puis s'arrête ; le harnais est jetable, le journal fait foi | 5 | à faire |
| DoD automatique et reviewer froid avant « Livré » | Fork backlog #10 | Vérifications déclarées (`tomorrow.proofs`, AGENTS.md, Cargo ou package.json) à 0 et verdict du reviewer | 5 | à faire |
| Détection de stagnation (N pas sans diff utile, appels répétés), replanification | Fork backlog #11 | Signaux de stagnation qui font monter l'effort puis déclenchent l'escalade | 4 | à faire |
| Backlog piloté : l'agent tient `docs/backlog.md` et enchaîne l'item suivant au vert | Fork backlog #13 | Travail autonome qui lit le backlog, marque l'item livré et lance le suivant | 5 | à faire |
| Questions asynchrones : parquer une décision, continuer les branches indépendantes, appliquer la recommandation après délai | Fork backlog #14; CC tools-reference (`AskUserQuestion`) | Inbox de décisions avec recommandation ; appliquée après le délai seulement si réversible | 4 | à faire |
| Post-mortem vers la mémoire : motifs d'échec remontés en instructions | Fork backlog #19; Fork seam `outcome` | Chaque travail alimente la mémoire projet ; issues des pas dans le journal | 5 | à faire |
| Issues des tours journalisées (interrompu, erreur, annulé) par message | Fork seam `outcome` | Issue journalisée par pas, croisée avec les décisions du Router | 2 | à faire |
| Méthode minimale intégrée : intention, questions groupées, plan court, exécution, preuves, livraison | Fork backlog #1; Fork decisions (Méthode minimale) | Méthode du runtime remplaçable entièrement par un plugin `tomorrow.*` | 5 | à faire |
| Profondeur automatique : mode direct (petite tâche) ou autonome (grosse tâche), touche de bascule | Fork decisions (UX) | Choix annoncé, bascule dans les deux sens | 3 | à faire |
| Cockpit : À décider, En cours, Livré, coût, avancée par objectif, taux de hit | Fork decisions (Visibilité) | Cockpit TUI puis web ; digest du même contenu | 4 | à faire |
| Adaptateurs de synchronisation de tickets GitHub puis GitLab, dans les deux sens | Fork decisions (Travaux), cmd github | Adaptateurs GitHub (tranche 4) puis GitLab | 4 | à faire |
| Plan B d'auth : travaux garés à l'erreur « client non autorisé », décision dans l'inbox | Fork decisions (Abonnement) | Exécutant Claude Code, clé API ou autre provider proposé, rien n'est perdu | 4 | à faire |
| Estimation avant lancement, routage par phase, best-of-N sur tickets durs | Fork decisions (Accélérateurs), backlog (Plus tard) | Estimation du coût au lancement, paire (modèle, effort) par phase, N essais sur les tickets durs | 5 | à faire |
| Todo obligatoire en autonome, bootstrap de l'environnement, notifications système injectées | Fork decisions (Adopté sans débat) | Todo exigé, environnement amorcé au démarrage, notifications en messages système | 5 | à faire |
| Lecture obligatoire des preuves avant d'écrire « fini » en autonomie | Fork backlog #10; Fork decisions (Preuve) | « Livré » refusé tant qu'une preuve sort non nulle | 5 | à faire |
| Session sans humain disponible : aucune demande à l'humain en session de fond | Fork seam `unattended`; CC permission-modes | Sans humain disponible, la question part dans l'inbox et la session continue ses branches | 4 | à faire |

## Mémoire et instructions

| Fonctionnalité | Source | Équivalent tmrw | Tranche | Statut |
|---|---|---|---|---|
| `CLAUDE.md` : hiérarchie (managé, utilisateur, projet, local), sous-dossiers à la demande | CC memory | Chargé au démarrage, livré en message figé par session | 3 | à faire |
| `@imports` dans CLAUDE.md, `claudeMdExcludes`, répertoires supplémentaires | CC memory | Imports récursifs bornés, exclusions par motif | 3 | à faire |
| `.claude/rules/*.md` avec `paths:` chargées à la demande | CC memory | Rules à `paths:` chargées à la première lecture d'un fichier concerné | 3 | à faire |
| `AGENTS.md` (hiérarchie, `project_doc_max_bytes`, noms de repli, marqueurs de racine) | CC memory (AGENTS.md); Codex agents_md, config (`project_doc_fallback_filenames`, `project_root_markers`, `project_doc_max_bytes`) | Lu à côté de CLAUDE.md, mêmes bornes et repli | 3 | à faire |
| `/init` : générer un CLAUDE.md ou un AGENTS.md | CC commands (`/init`); Codex slash (`/init`) | `tmrw init` interactif, propose skills, hooks et fichiers perso | 3 | à faire |
| `/memory` : éditer les fichiers de mémoire, activer la mémoire auto | CC commands (`/memory`); Codex slash (`/memories`), config (`memories`) | Éditeur de mémoire et bascule de la mémoire auto | 3 | à faire |
| Mémoire auto : index `MEMORY.md` figé par session, fichiers par sujet, écriture sans demande | CC memory (auto memory); Fork seams `memory-index`, `memory-permission`; Codex features (`memories`) | Index lu en début de session (préfixe stable), dossier de mémoire du projet inscriptible sans demande | 2 | à faire |
| Instructions personnelles du projet non versionnées (`CLAUDE.local.md`) | CC memory | Fichier local ignoré par git, chargé en dernier | 3 | à faire |
| `instructions`, `developer_instructions`, `model_instructions_file` | Codex config | Instructions de session et de modèle dans `tmrw.jsonc` | 3 | à faire |
| Output styles : `/output-style`, styles personnalisés, `outputStyle` | CC output-styles, commands | Styles en frontmatter Markdown, sélection par session ou par défaut | 3 | à faire |
| Changement d'un fichier d'instructions annoncé en cours de session (diff court) | Fork decisions (System prompts) | Message système, préfixe inchangé | 2 | à faire |
| Cache des résumés de fichiers entre sessions, invalidé par hash | Fork backlog #9 | Résumés de fichiers par hash dans le journal, rechargés à la demande | 2 | à faire |
| Migration des instructions d'autres outils (`.cursorrules`, `GEMINI.md`) | CC memory (migrate), commands (`/import`) | Importées par l'écran du premier lancement | 3 | à faire |

## Extensions : hooks

Protocole exact de Claude Code (entrée JSON sur stdin, sortie et codes de sortie), plus le format du fork.

| Fonctionnalité | Source | Équivalent tmrw | Tranche | Statut |
|---|---|---|---|---|
| Configuration des hooks (`hooks` de settings.json, matchers, `if`, `timeout`, `once`, `statusMessage`) | CC hooks, hooks-guide; Codex config (`hooks`), features (`hooks`); Fork seams `hooks-config`, `hooks-plugin` | Chargement au protocole exact, `/hooks` pour voir la config | 3 | à faire |
| Types de handlers : `command`, `http`, `mcp_tool`, `prompt`, `agent` ; formats du fork (commande, HTTP, petit modèle, Jev) | CC hooks; Fork seam `hooks-config`, decisions (Hooks) | Cinq types de Claude Code et type `jev` du fork, `allowedHttpHookUrls` respecté | 3 | à faire |
| `onFailure: "block"` : un hook qui ne démarre pas, dépasse son délai ou sort avec un code inattendu bloque l'action | CC hooks, changelog 2.1.295, 2.1.317, 2.1.328 | Option par hook de type `command`, `http`, `mcp_tool` et pour les callbacks du SDK ; sans elle, l'échec laisse passer l'action | 3 | à faire |
| Sortie de hook bornée : au-delà d'environ 50 000 caractères le texte est raccourci, aucun gel sur une sortie infinie | CC hooks, changelog 2.1.314, 2.1.332 | Sortie d'un hook coupée avant d'entrer dans le contexte, lecture bornée qui ne gèle ni la session ni le tour ; la sortie de chaque hook `PreCompact` est coupée à 10 000 caractères | 3 | à faire |
| Événements d'outils : `PreToolUse`, `PostToolUse`, `PostToolUseFailure`, `PostToolBatch`, `PermissionRequest`, `PermissionDenied` | CC hooks; Codex hooks (PreToolUse, PostToolUse, PermissionRequest); Fork seams `tool-failure-hook`, `permission-ask-hook` | Événements émis par le core, un échec d'outil peut ajouter du contexte à l'erreur | 3 | à faire |
| Événements de session : `SessionStart`, `Setup`, `SessionEnd`, `InstructionsLoaded`, `ConfigChange`, `CwdChanged`, `DirectoryAdded`, `FileChanged` | CC hooks; Codex hooks (SessionStart) | Émis aux mêmes points ; le contexte d'un `SessionStart` entre dans le premier message d'une session racine | 3 | à faire |
| Événements de prompt : `UserPromptSubmit`, `UserPromptExpansion`, `PreSkillShellCommand`, `MessageDisplay` | CC hooks; Codex hooks (UserPromptSubmit); Fork seam `prompt-block-hook` | Un `UserPromptSubmit` bloquant publie l'erreur avec sa raison et arrête avant persistance | 3 | à faire |
| Événements d'agents : `SubagentStart`, `SubagentStop`, `TaskCreated`, `TaskCompleted`, `TeammateIdle`, `Stop`, `StopFailure` | CC hooks; Codex hooks (SubagentStart, SubagentStop, Stop, Interrupt) | Émis par le core, `Stop` peut relancer le modèle | 3 | à faire |
| Événements de contexte et de modèle : `PreCompact`, `PostCompact`, `PreModelSwitch`, `PostModelSwitch`, `PreModelRequest`, `PostModelRequest` | CC hooks; Codex hooks | Émis aux frontières de compaction et de changement de modèle du Router | 3 | à faire |
| `Notification`, `Elicitation`, `ElicitationResult` | CC hooks | Notifications et demandes d'information des serveurs MCP exposées aux hooks | 3 | à faire |
| `WorktreeCreate`, `WorktreeRemove` | CC hooks, worktrees | Hooks de création et de retrait de worktree, y compris hors git | 5 | à faire |
| Hooks en arrière-plan : `async`, `asyncRewake` | CC hooks | Handlers non bloquants qui réveillent la session sur code de sortie 2 | 3 | à faire |
| Hooks définis dans un agent ou un skill (portée limitée) | CC sub-agents, skills | Hooks du frontmatter actifs le temps de l'agent ou du skill | 3 | à faire |
| Hooks des plugins Claude Code activés, ajoutés après ceux de l'utilisateur | CC plugins/components; Fork seam `cc-plugins-hooks` | Fusion des hooks de plugins sous ceux de l'utilisateur | 3 | à faire |
| Contrat des hooks documenté et testé par fixtures de versions réelles | Fork seam `prompt-block-hook` (`docs/fork/hooks.md`); Fork decisions (risque de dérive) | Fixtures de compatibilité tirées de vraies versions, mises à jour à chaque dérive constatée | 3 | à faire |
| `--include-hook-events` dans le flux de sortie | CC cli-reference, headless | Événements de hooks émis en stream-json sur demande | 3 | à faire |
| `disableAllHooks`, confiance des hooks (`--dangerously-bypass-hook-trust`) | CC settings-reference; Codex cli | Coupure globale ; hooks du dépôt exécutés après confiance seulement | 3 | à faire |

## Extensions : skills et commandes

| Fonctionnalité | Source | Équivalent tmrw | Tranche | Statut |
|---|---|---|---|---|
| Skills `SKILL.md` : frontmatter (`name`, `description`, `allowed-tools`, `disable-model-invocation`, `user-invocable`, `model`, `effort`, `context: fork`, `agent`, `paths`, `hooks`, `arguments`, `shell`…) et fichiers de support | CC skills; Codex config (`skills`), docs/skills | Lu tel quel (écosystème de skills de Claude Code et Codex) avec champs `tomorrow.*` | 3 | à faire |
| Emplacements : utilisateur, projet, sous-dossiers de monorepo, dossiers externes, plugins | CC skills; Fork seam `cc-plugins-skills`; Fork cmd debug skill | Découverte des mêmes emplacements ; skills de plugins nommés `<plugin>:<skill>` | 3 | à faire |
| Arguments (`$ARGUMENTS`, `$name`), injection de contexte dynamique (`!` + commande), skill en sous-agent | CC skills | Substitutions et blocs de commande exécutés sous la politique, `context: fork` | 3 | à faire |
| `/skills`, filtre, tri par coût en tokens, visibilité (`skillOverrides`), `/reload-skills`, `/skill-doctor` | CC commands, skills; Codex slash (`/skills`), features (`skill_search`) | Liste, tri par coût, surcharge de visibilité, rechargement à chaud, usage par skill | 3 | à faire |
| Plusieurs skills dans un seul message (`/a /b texte`, jusqu'à six) | CC commands | Enchaînement jusqu'à six skills avec le reste du texte en argument | 3 | à faire |
| Commandes personnalisées `.claude/commands/*.md`, commandes de plugins | CC skills (custom commands), commands; Fork opencode.json (command) | Même dossier et même frontmatter ; commandes de la config opencode lues | 3 | à faire |
| Prompts MCP exposés comme commandes (`/mcp__srv__prompt`) | CC commands, mcp | Prompts des serveurs MCP listés dans `/` | 3 | à faire |
| Skills livrés : `/simplify`, `/loop`, `/debug`, `/doctor`, `/code-review`, `/security-review`, `/batch`, `/verify`, `/run`, `/run-skill-generator`, `/update-config`, `/fewer-permission-prompts`, `/claude-api`, `/dataviz` | CC commands, skills (bundled) | Skills et commandes natives livrés : revue, simplification, vérification de l'app, mise à jour de config ; `/claude-api` et `/dataviz` repris comme skills tiers | 3 | à faire |
| `/code-review [niveau] [--fix] [--comment]`, `/review`, `codex review`, `/review` de Codex | CC commands, code-review-local; Codex cli (review), slash (`/review`) | Revue du diff, d'une PR ou d'une branche ; `--fix` applique, `--comment` poste ; `tmrw review` non interactif | 5 | à faire |
| `/ultrareview`, `/code-review ultra`, `claude ultrareview` (revue profonde en cloud) | CC commands, ultrareview, code-review | Revue multi-agents sur le daemon distant, sans sandbox cloud hébergée | 6 | à faire |
| Évaluation de skills (skill-creator, evals) | CC skills (evaluate), plugin-evals | `tmrw skill eval` branché sur le banc | 7 | à faire |
| Palette de commandes `/` avec skills et commandes, correspondance floue | CC commands; Codex slash | `/` liste commandes et skills ; Ctrl-K ouvre la palette | 3 | à faire |
| `/pr-comments`, `/ultraplan` (retirés de Claude Code), `/ship:review` (alias de `/code-review`) | CC commands | Remplacé : commandes retirées ou alias ; la lecture des commentaires de PR passe par `gh` et le mode plan couvre la planification | 3 | remplacé |
| `/workflow-authoring` : référence pour écrire des scripts de workflow | CC commands, workflows | Skill livré qui documente l'API de l'outil `workflow` | 5 | à faire |

## Extensions : plugins

Plugins de Claude Code et de Codex lus tels quels. Aucun code tiers n'est chargé dans le binaire (ADR 0006).

| Fonctionnalité | Source | Équivalent tmrw | Tranche | Statut |
|---|---|---|---|---|
| Manifeste `plugin.json` et composants : skills, agents, commandes, hooks, serveurs MCP, serveurs LSP, output styles | CC plugins/overview, plugins/components, plugins/manifest-reference; Codex cli (plugin), features (`plugins`, `plugin_hooks`) | Chargés tels quels, plus champs `tomorrow.*` (par exemple `tomorrow.proofs`, `tomorrow.role`, `tomorrow.budget`) | 3 | à faire |
| `claude plugin install/uninstall/enable/disable/update/list/validate`, `/plugin`, portées `user`, `project`, `local`, `managed` | CC plugins/cli-reference, plugins/install, commands (`/plugin`); Codex cli (plugin), slash (`/plugins`) | `tmrw plugin …` et `/plugin`, mêmes portées et sortie `--json` | 3 | à faire |
| Marketplaces : `marketplace add/remove/list/update`, `marketplace.json`, `extraKnownMarketplaces`, `enabledPlugins` | CC plugins/marketplace-reference, plugins/create-marketplace, plugins/host-marketplace; Codex cli (marketplace), config (`marketplaces`) | `tmrw plugin marketplace …`, écrit comme Claude Code dans `~/.claude/plugins` et `~/.claude/settings.json` | 3 | à faire |
| `opencode plugin-cc add/list/rm/marketplace add` : plugins Claude Code activés dans le fork | Fork seams `cc-plugins-command`, `cc-plugins-config`, cmd plugin-cc | Remplacé : les plugins Claude Code sont natifs dans `tmrw` (commandes, agents, MCP, skills, hooks), sans commande de pont | 3 | remplacé |
| `/reload-plugins [--force]` avec avertissement si le cache serait invalidé | CC commands, plugins/cli-reference | Rechargement à chaud ; refus d'invalider le préfixe sans `--force` | 3 | à faire |
| Dépendances de plugins avec plages de version (`^1.2`), installation transitive | CC plugins/dependencies, changelog 2.1.323, 2.1.331 | Résolution et installation des dépendances, `--prune` ; `engines["claude-code"]` dans `plugin.json` : un plugin hors de la plage de version n'est ni installé, ni mis à jour, ni chargé, et l'installation prend la plus récente version compatible ; `optionalDependencies` : plugins installés avec le plugin mais désactivables seuls | 3 | à faire |
| Données persistantes d'un plugin, `--keep-data`, `userConfig`, confiance et sécurité d'un plugin | CC plugins/install, plugins/security | Dossier de données par plugin, valeurs utilisateur, confirmation de la commande d'installation | 3 | à faire |
| Plugins d'intelligence de code (serveurs LSP par langage) | CC plugins/code-intelligence | Serveurs LSP déclarés par les plugins, lancés paresseusement | 2 | à faire |
| Plugins JS d'opencode chargés dans le binaire (`opencode plugin <module>`, hooks de plugins, `dev-plugin-version`) | Fork cmd plug, Fork seam `dev-plugin-version` | Remplacé : tout passe par des processus (hooks, MCP, canaux, ACP) selon l'ADR 0006, ce qui retire la surface d'attaque, les problèmes d'ABI et la version npm à fixer | 3 | remplacé |
| Plugin qui déclare sa méthode via `tomorrow.*` : la méthode intégrée se désactive, la mécanique reste | Fork decisions (Compatibilité) | Remplacement complet de la méthode minimale par un plugin | 5 | à faire |
| Tests de plugins (`claude plugin eval`), mesure de coût et d'usage des plugins | CC plugin-evals, plugins/measure | Évaluation de plugin sur le banc, coût en tokens par plugin au cockpit | 7 | à faire |
| Publication, plugins d'organisation, marketplaces officielles | CC plugins/publish, plugins/org, plugins/anthropic-marketplaces | Remplacé : distribution par dépôt git ou archive ; aucun annuaire hébergé (distribution privée au départ) | 3 | remplacé |
| Plugins `mods` intégrés et `/plugin-authoring` | CC commands, plugins/overview | Skill de création de plugin livré | 3 | à faire |

## Extensions : MCP

Client MCP avec rmcp (ADR 0005). Les outils MCP sont différés (`defer_loading`) derrière la recherche d'outils.

| Fonctionnalité | Source | Équivalent tmrw | Tranche | Statut |
|---|---|---|---|---|
| Client MCP : transports stdio, HTTP, SSE ; `.mcp.json`, portées locale, projet, utilisateur | CC mcp; Codex config (`mcp_servers`); Fork cmd mcp | Client rmcp, mêmes fichiers et portées (`.mcp.json`, `~/.claude.json`, `--mcp-config`) ; `opencode.json` n'est pas lu ; les serveurs d'un `.mcp.json` de projet sont utilisés sans étape d'approbation ; sous-agents : héritent des outils MCP sauf si leur `tools` les exclut | 2 | fait |
| `mcp add/add-json/list/get/remove/reset-project-choices/add-from-claude-desktop` | CC mcp, cli-reference; Codex cli (mcp add, list, get, remove); Fork cmd mcp (add, list) | `tmrw mcp …` avec les mêmes sous-commandes. Livré : `add`, `add-json`, `list`, `get`, `remove` ; reste `reset-project-choices` et `add-from-claude-desktop` | 2 | à faire |
| OAuth MCP : `mcp login/logout`, `/mcp`, rappel local, magasin d'identifiants | CC mcp, cli-reference; Codex cli (mcp login, logout), config (`mcp_oauth_*`); Fork cmd mcp (auth, logout) | Flux OAuth des serveurs HTTP et SSE, jetons 0600 | 2 | à faire |
| `/mcp` : liste, `reconnect`, `enable`, `disable` | CC commands, mcp, changelog 2.1.284; Codex slash (`/mcp`) | Panneau MCP et sous-commandes sans ouvrir le panneau ; `/mcp reconnect all` relance d'un coup tous les serveurs en échec ou à authentifier | 3 | à faire |
| Reconnexion automatique (3 essais), serveur coupé exprès reste coupé | CC mcp; Fork seam `mcp-reconnect` | Reconnexion à 2 s, 10 s et 30 s | 2 | fait |
| Recherche d'outils MCP : aucun outil dans le préfixe, ajout sans invalider le cache | CC mcp (tool search); Codex features (`tool_search`, `mcp_tool_list_changed`); Fork seam `deferred-tools` | Outils MCP envoyés à chaque requête avec `defer_loading: true`, après les outils non différés, sans `cache_control` : l'API les exclut du préfixe, un serveur de 50 outils n'ajoute rien au préfixe et `ToolSearch` les charge par `tool_reference` (le schéma est appliqué, y compris en mode strict). Reste `list_changed` | 2 | fait |
| Limite de sortie MCP à 25 000 tokens, fichier au-delà de 50 000 caractères | CC mcp, tools-reference; Codex config (`tool_output_token_limit`) | Mêmes seuils avec consigne actionnable | 2 | fait |
| Ressources MCP (`@serveur:ressource`), prompts MCP, élicitation, `list_changed` | CC mcp, changelog 2.1.281, 2.1.287; Codex features (`tool_call_mcp_elicitation`, `mcp_tool_list_changed`) | Ressources mentionnables, prompts en commandes, formulaires d'élicitation ; élicitation en mode URL (le serveur demande d'ouvrir un flux dans le navigateur, par exemple pour se connecter ; `bareElicitationCapability` pour un serveur qui ne se connecte plus) | 3 | à faire |
| Skills servis par les serveurs MCP (`serveur:skill`, bêta) | CC mcp, skills, changelog 2.1.332 | Skills des serveurs MCP listés dans `/` sous `serveur:skill`, les autres gardent leur nom | 3 | à faire |
| Tâches MCP : un appel d'outil que le serveur exécute comme tâche passe en arrière-plan | CC mcp, changelog 2.1.319 | Passage immédiat en fond, résultat annoncé au modèle à la fin ; `CLAUDE_CODE_DISABLE_MCP_TASK_BACKGROUND` pour attendre dans l'appel, `CLAUDE_CODE_DISABLE_MCP_TASKS=1` pour couper | 2 | à faire |
| Dossiers supplémentaires envoyés aux serveurs MCP : `roots/list`, `notifications/roots/list_changed` | CC mcp, changelog 2.1.203 | Les dossiers de travail de la session sont exposés comme racines, notification quand l'ensemble change | 2 | à faire |
| MCP géré : `managed-mcp.json`, listes d'autorisation et de refus | CC managed-mcp, mcp; Codex config (`mcp_enterprise_managed_auth`) | Niveau managé des serveurs MCP lu sous `/etc/tmrw/` | 3 | à faire |
| `claude mcp serve` : exposer l'outil comme serveur MCP | CC mcp, cli-reference | `tmrw mcp serve` expose les outils du noyau à un autre client | 6 | à faire |
| Démarrage paresseux des serveurs stdio, délai de grâce, partage de connexion | Codex features (`mcp_lazy_stdio_startup`, `mcp_connection_sharing`), config (`mcp_optional_startup_grace_ms`) | Serveurs lancés à la première utilisation, `WaitForMcpServers` en `-p` | 2 | à faire |
| Variables d'environnement dans les configs, `headersHelper`, `MCP_TIMEOUT` | CC mcp, env-vars | Expansion `${VAR}` et en-têtes dynamiques par aide externe | 2 | fait |
| Garde d'injection en option sur les sorties MCP | Fork seam `guard-plugin` | Détection par Jev, activable par option de config | 4 | à faire |
| Débogage d'un serveur MCP | Fork cmd mcp (debug) | `tmrw mcp debug <nom>` | 2 | à faire |
| Navigateur et computer use par MCP (chrome-devtools, playwright, wayland ; Obscura candidat) | CC chrome, computer-use; Codex config (`browser_use`, `computer_use`), features (`in_app_browser`, `computer_use`) | Configurés comme MCP avec `--chrome` et `/chrome` qui les branchent | 7 | à faire |

## Headless et SDK

`tmrw -p` remplace `claude -p` sans rien changer d'autre (spec, tranche 1).

| Fonctionnalité | Source | Équivalent tmrw | Tranche | Statut |
|---|---|---|---|---|
| Schéma de messages `stream-json` de Claude Code (system init, assistant, user, result, usage) | CC headless, agent-sdk/overview | Sortie identique octet pour octet sur les champs documentés ; fixtures de versions réelles | 1 | à faire |
| `codex exec` : mode non interactif, événements JSON lignes, `exec resume` | Codex cli (exec), docs/exec | `tmrw exec` en alias de `tmrw -p` avec sortie d'événements de Codex en option | 1 | à faire |
| Codes de sortie, erreurs typées (`error_max_turns`, budget, permission refusée) | CC headless | Codes de sortie distincts et sous-type d'erreur dans le résultat | 1 | à faire |
| Battement de vie en `-p` : progression toutes les 30 s pendant les hooks et outils longs, ligne stderr sur ce qu'attend le processus | CC headless, changelog 2.1.214, 2.1.295, 2.1.323 | Événement de progression toutes les 30 s tant qu'un hook ou un outil tourne sans sortie, pour qu'un hôte ne tienne pas le tour pour bloqué ; sur stderr quand c'est un terminal, une ligne dit ce que `tmrw -p` attend quand il reste ouvert après son dernier tour | 2 | à faire |
| Réessai sans surveillance : `CLAUDE_CODE_RETRY_WATCHDOG` pour les erreurs 429 et 529 | CC headless, env-vars, changelog 2.1.239, 2.1.295, 2.1.301, 2.1.305 | Attente bornée des 429 et 529 (`…_MAX_WAIT_MS`, `…_MAX_USAGE_LIMIT_WAIT_MS`, recontrôle d'une limite d'usage levée `…_USAGE_LIMIT_RECHECK_MS`), échec immédiat sur limite de dépense ou crédits épuisés ; alias `TMRW_*` | 2 | à faire |
| Erreurs de chargement dans l'init `stream-json` : `mcp_server_errors`, `plugin_errors` | CC headless, changelog 2.1.219, 2.1.283, 2.1.323 | L'événement `system/init` liste les entrées `--mcp-config` écartées à la validation et les plugins non chargés avec leur `path` ; un terminal affiche un avertissement au démarrage. Voisin du ticket #45 (`mcp_servers` de l'init) | 2 | à faire |
| Appel d'outil différé par un hook, repris par `-p --resume` ou `--continue` | CC headless, hooks, changelog 2.1.319, 2.1.328 | L'appel différé reprend à la reprise de session ; `CLAUDE_CODE_DISABLE_DEFERRED_TOOL_RESUME` permet à l'hôte de l'empêcher ; sans son serveur MCP, la reprise sort en 1 et garde l'appel | 2 | à faire |
| Entrée par pipe (`cat log`, puis `tmrw -p`), prompt de stdin, `--input-format stream-json` multi-tours | CC headless; Codex exec | Stdin lu comme prompt ou comme flux de messages | 1 | à faire |
| Agent SDK (TypeScript, Python) : `query`, hooks, outils personnalisés, sous-agents, sessions | CC agent-sdk/overview, agent-sdk/quickstart; Codex sdk (typescript, python) | SDK sur le protocole du core : Rust, TypeScript, Python | 7 | à faire |
| Protocole du core : `Command` et `Event` en JSON-RPC, transport pluggable | Codex cli (app-server), features (`tui_app_server`); Fork cmd serve | Protocole typé du core, parlé par le TUI, le daemon, ACP et les clients | 2 | à faire |
| API HTTP et serveur (`opencode serve`, `opencode web`, `attach`, `generate`) et SDK du fork | Fork cmd serve, cmd web, cmd attach, cmd generate | API HTTP sur 127.0.0.1 avec jeton, SDK, schéma OpenAPI généré ; un script du fork retrouve les mêmes capacités | 7 | à faire |
| Serveur d'application pour IDE (`codex app-server`) et client distant (`--remote`) | Codex cli (app-server, `--remote`, `--remote-auth-token-env`), features (`app_server_websocket_compression`) | API du daemon ouverte aux extensions IDE, par socket ou tunnel | 7 | à faire |
| Permissions déléguées à l'hôte SDK (`--permission-prompts host`) | CC cli-reference, headless | Demandes de permission renvoyées dans le flux au client | 1 | à faire |
| Variables d'environnement documentées (`ANTHROPIC_*`, `CLAUDE_CODE_*`) | CC env-vars | Variables `TMRW_*` plus alias `CLAUDE_CODE_*` pour celles qui existent chez `tmrw` | 2 | à faire |
| Fichier de configuration global `~/.claude.json` et réglages d'onglets | CC settings (global config) | Réglages globaux lus ; écriture dans `tmrw.jsonc` | 2 | à faire |

## TUI

ratatui et crossterm, plein écran alterné, vue virtualisée, mémoire indépendante de l'historique.

| Fonctionnalité | Source | Équivalent tmrw | Tranche | Statut |
|---|---|---|---|---|
| Écran d'accueil : ligne d'intention au-dessus du cockpit, mode direct avec bandeau d'une ligne | Fork decisions (UX); CC overview | Mode direct (dossier courant, sans ticket ni worktree) ou cadrage puis autonome | 3 | à faire |
| Saisie : multiligne, historique, `@` pour mentionner un fichier, `!` pour une commande shell, collage d'images, `/mention` | CC interactive-mode, terminal-config; Codex slash (`/mention`), config (`disable_paste_burst`) | Éditeur de saisie avec complétion de fichiers, mode shell, images | 3 | à faire |
| Raccourcis clavier, `/keybindings`, `keybindings.json`, `/keymap`, accords | CC keybindings, commands; Codex slash (`/keymap`) | Raccourcis lus depuis `keybindings.json` de Claude Code, touches uniques contextuelles avec barre d'aide | 3 | à faire |
| Mode Vim de la saisie (`/vim`, `Editor mode`) | CC interactive-mode, commands; Codex slash (`/vim`) | Mode Vim activable | 3 | à faire |
| Palette Ctrl-K, `/` pour commandes et skills, i18n EN et FR | Fork decisions (Clavier); CC commands | Palette de commandes ; tous les libellés en EN et FR | 3 | à faire |
| `/help`, `/status`, `/config`, `/settings`, `/debug-config`, `/experimental`, `/warnings` | CC commands (`/help`, `/status`, `/config`), changelog 2.1.181; Codex slash (`/status`, `/config`, `/debug-config`, `/experimental`, `/warnings`) | Aide, statut de session, panneau de réglages, couches de config, bascules expérimentales, avertissements retenus ; `/config clé=valeur` règle n'importe quel réglage depuis le prompt (interactif, `-p`, contrôle distant) | 3 | à faire |
| Thèmes : `/theme`, `auto`, daltonisme, thèmes ANSI, thèmes personnalisés, thème de coloration | CC commands, terminal-config; Codex slash (`/theme`) | Palette ANSI du terminal, un seul accent, mode contraste élevé, thèmes personnalisés | 3 | à faire |
| Couleur de la barre de saisie (`/color`) | CC commands | Couleur de session persistée | 3 | à faire |
| Rendu plein écran sans scintillement, défilement souris, `/scroll-speed`, `/tui` | CC fullscreen, commands; Codex slash (`/tui`) | Alt-screen par défaut, classique en option, vitesse de défilement | 3 | à faire |
| Ligne de statut : `statusLine` (commande, `interval`), JSON sur stdin, `/statusline`, éléments du bandeau | CC statusline, commands; Codex slash (`/statusline`, `/title`); Fork seam `statusline-config` | Ligne intégrée (modèle choisi, effort, quota, prochain wakeup) ; commande personnalisée lue au format de Claude Code | 3 | à faire |
| Widgets : Usage, Subagents, budget, notification de fin de job de fond | Fork seam `tui-widgets` | Panneaux d'usage et de sous-agents du cockpit, notification de fin | 3 | à faire |
| Pins de messages pour la compaction et aperçu de compaction | Fork seam `tui-widgets`; Fork decisions (parité) | Messages épinglés conservés à la compaction, aperçu avant de compacter | 3 | à faire |
| Discord Rich Presence | Fork seam `tui-widgets` | Présence Discord (activité, projet) par un processus externe, désactivée par défaut | 7 | à faire |
| Suggestion du prochain prompt (touche pour l'accepter) | CC interactive-mode; Fork seam `prompt-suggestion` | Suggestion du petit modèle en fin de boucle d'une session racine du TUI | 3 | à faire |
| Aperçu et revue des changements : `/diff`, diff visuel | CC commands, interactive-mode; Codex slash (`/diff`) | Vue du diff de l'arbre de travail, fichiers non suivis inclus | 3 | à faire |
| Dialogue de permission, choix de mode, `Shift+Tab` | CC permission-modes; Fork seam `permission-mode` | Dialogue d'approbation avec règles proposées, bascule de mode au clavier | 3 | à faire |
| Attente toujours expliquée : compteur de temps écoulé sur la ligne d'outil, heure de fin de tour, `esc to stop` dans la vue d'un sous-agent | CC interactive-mode, changelog 2.1.210, 2.1.246, 2.1.326 | Ligne d'outil réduite avec compteur qui avance (un outil long ne paraît pas figé), ligne de fin de tour avec durée et heure (`✻ … for 23s · done 6:05 PM`), indice `esc to stop` là où Échap arrête le sous-agent affiché ; les lignes d'agents disent ce qu'un agent attend | 3 | à faire |
| Demandes de permission empilées et mode lisible : « 2 sur 5 », badge ⏸ en mode manuel | CC permission-modes, interactive-mode, changelog 2.1.203, 2.1.286 | Compteur « n sur N » dans le dialogue quand plusieurs demandes s'empilent ; badge gris ⏸ au bandeau en mode manuel pour que le mode actif soit toujours visible | 3 | à faire |
| `/tasks` : modèle et effort de chaque sous-agent, ligne « Plus tôt dans cette session » | CC commands, changelog 2.1.243, 2.1.319 | Vue des tâches avec le modèle et l'effort de chaque sous-agent ; ligne qui liste les sous-agents terminés pour les rouvrir et leur écrire, même après un redémarrage | 3 | à faire |
| Questions à choix dans la conversation (`AskUserQuestion`) | CC tools-reference; Fork decisions (outil question) | Rendu des questions et des réponses libres | 3 | à faire |
| `/exit`, `/quit`, `/copy`, `/raw`, `/clear` | CC commands; Codex slash | Sortie propre, copie, mode brut pour la sélection terminal | 3 | à faire |
| Terminal : `/terminal-setup`, Shift+Entrée, tmux, SSH, bell, titre de l'onglet, notifications de terminal | CC terminal-config, commands (`/terminal-setup`) | Détection du terminal, Shift+Entrée, OSC 8 pour les liens, bell réglable | 3 | à faire |
| Protocole d'état de programme (OSC 7501) : le terminal sait si l'agent travaille, attend ou a fini | CC terminal-config, changelog 2.1.295, 2.1.326 | Séquence OSC 7501 émise avec trois états ; commandes de fond, moniteurs et tâches MCP comptent comme « travaille » ; « attend » aussi pendant la confiance du dossier ; état correct pour une session rouverte. Priorité basse | 3 | à faire |
| Accessibilité : lecteur d'écran, contraste, sans animation | CC accessibility; Codex config (`tui`) | Rendu plat, contraste élevé, animations coupables | 3 | à faire |
| Spinner d'activité et astuces : verbes et astuces personnalisables, désactivables | CC settings (`spinnerTipsEnabled`, `spinnerTipsOverride`, `spinnerVerbs`); Codex tui (`tooltips.rs`, `turn_tip.rs`) | Spinner pendant le tour et astuces tournantes qui font découvrir les fonctions de `tmrw`, réglables dans `tmrw.jsonc` | 3 | à faire |
| Contrôle de la mémoire : historique de milliers de tours sans croissance du processus | Fork decisions (TUI); spec (tranche 3) | Seul le visible est rendu ; l'historique vit dans le journal | 3 | à faire |
| Dépôt de plus de 100 000 fichiers sans parcours complet au lancement | spec (tranche 3); Fork seam `lsp-default` | Liste de fichiers incrémentale, saisie utilisable immédiatement | 3 | à faire |
| Palette « Fork features » : liste et valeurs des variables `OPENCODE_FORK_*` | Fork seam `fork-config`; Fork seam `tui-widgets` | Palette de réglages `tmrw.jsonc`, bascules visibles avec leur valeur | 3 | à faire |
| `/feedback`, `/bug`, `/insights`, `/heapdump`, `/release-notes`, `/mobile`, `/stats` | CC commands; Codex slash (`/feedback`) | `/insights` sur le journal local ; `/release-notes` du changelog ; `/heapdump` et `/mobile` remplacés : diagnostic de mémoire par `tmrw doctor` et accès mobile par le client web | 3 | à faire |
| Attache distante : widgets d'usage qui signalent des données absentes | Fork seam `remote-attach` | Le client affiche la provenance (local ou daemon distant) de chaque donnée | 6 | à faire |
| `/auto-review` (accepter un essai après un refus du classificateur), `/rollout` (chemin du journal de session) | Codex slash | Reprise d'un essai refusé en un geste ; chemin du journal affiché | 3 | à faire |
| `/daybreak`, `/elevate-sandbox`, `/test-approval`, `/memory-drop`, `/memory-update` | Codex slash | Remplacé : `/daybreak` (programme d'accès hébergé) et `/elevate-sandbox` (sandbox élevé hors Linux) sans objet ici ; `/test-approval` (diagnostic interne) et `/memory-*` (« DO NOT USE ») ne sont pas des fonctionnalités | 3 | remplacé |

## Intégrations

| Fonctionnalité | Source | Équivalent tmrw | Tranche | Statut |
|---|---|---|---|---|
| Extension VS Code et dérivés (Cursor, Windsurf) : diff dans l'éditeur, sélection partagée, `@`-mentions, `/ide` | CC vs-code, commands (`/ide`); Codex cli (app-server), slash (`/ide`) | Extension fine qui parle à l'API du daemon, `/ide` branche la session | 7 | à faire |
| Plugin JetBrains | CC jetbrains | Plugin JetBrains sur la même API du daemon | 7 | à faire |
| GitHub Actions : `/install-github-app`, `@claude` sur issues et PR, action officielle | CC github-actions, commands; Fork cmd github | `tmrw github install` génère le workflow ; action qui lance `tmrw -p` | 7 | à faire |
| `opencode github run`, `opencode pr <n>` : exécution sur événement GitHub, checkout d'une PR | Fork cmd github, cmd pr | `tmrw github run` et `tmrw pr <n>` | 7 | à faire |
| GitHub Enterprise Server | CC github-enterprise-server | Hôte GitHub configurable pour l'action et les commandes `gh` | 7 | à faire |
| GitLab CI/CD | CC gitlab-ci-cd | Modèle de job GitLab qui lance `tmrw -p` | 7 | à faire |
| Slack : `/install-slack-app`, `@claude` dans un fil | CC slack, commands; Fork packages/slack | Remplacé : le canal Slack est un adaptateur JSON-lines du daemon (tranche 6) ; pas d'application Slack hébergée | 7 | remplacé |
| Dictée vocale (`/voice`, push-to-talk) | CC voice-dictation, commands; Codex slash (`/voice`), features (`in_app_dictation`) | Dictée locale par un processus externe qui injecte du texte dans la saisie | 7 | à faire |
| Conteneurs de développement | CC devcontainer | Image de référence et configuration `devcontainer.json` documentée | 7 | à faire |

## Distant et multi-appareils

| Fonctionnalité | Source | Équivalent tmrw | Tranche | Statut |
|---|---|---|---|---|
| Daemon utilisateur : `tmrw daemon install` (unité systemd utilisateur), socket Unix, reprise après redémarrage | Codex cli (daemon); Fork cmd serve; spec (tranche 4) | Un daemon par utilisateur, socket sous `$XDG_RUNTIME_DIR`, supervision systemd | 4 | à faire |
| Attacher un client à un daemon : `attach`, `--remote` | Codex cli (`--remote`); Fork cmd attach; Fork seam `remote-attach` | `tmrw attach <hôte>` | 6 | à faire |
| Hôtes distants : `tmrw remote add` (tunnel SSH), jetons par hôte | CC remote-control; Codex cli (`remote-control`, `--remote-auth-token-env`); Fork cmd attach | Tunnel SSH vers le socket du daemon, authentification par jeton | 6 | à faire |
| Téléportation de session entre machines (`--teleport`, `/teleport`, `/tp`) | CC web-quickstart, commands, cli-reference | Reprise d'une session du journal sur un autre daemon, avec transfert du worktree | 6 | à faire |
| Remote Control, `/remote-control`, `/rc`, `/remote-env`, `claude remote-control` | CC remote-control, commands, cli-reference; Codex cli (`remote-control`) | Pilotage d'une session du daemon depuis un autre client, sans service hébergé | 6 | à faire |
| `--remote`, `--remote-control`, `/web-setup`, sessions cloud (Claude Code on the web) | CC claude-code-on-the-web, web-scheduled-tasks, commands | Remplacé : le daemon distant tient lieu de cloud (sessions persistantes, tâches planifiées, tunnel), aucun service hébergé | 6 | remplacé |
| ACP : tmrw comme agent ACP pour Zed et autres clients | Fork cmd acp; ADR 0011 | `tmrw acp` sur stdio | 6 | à faire |
| ACP : Claude Code et Codex comme exécuteurs de tâches (agents ACP pilotés par tmrw) | ADR 0011; Codex cli (`exec-server`); CC agent-sdk/overview | Exécuteurs ACP derrière une interface unique, usage visible au Router | 6 | à faire |
| Canaux : adaptateurs JSON-lines (Telegram, Slack, email…) et webhook sortant | CC channels, channels-reference; Fork decisions (canaux) | Adaptateurs externes en processus, événements entrants vers la session, webhook sortant | 6 | à faire |
| Channels : push d'événements dans une session en cours (`--channels`) | CC channels, cli-reference | Même mécanisme, un canal injecte un message dans la boîte de la session | 6 | à faire |
| Client web et accès mobile par Tailscale | CC remote-control; Fork cmd web; spec (tranche 7) | Client web servi par le daemon, accessible sur le réseau privé | 7 | à faire |
| Shell de bureau (Linux) | CC desktop, desktop-linux; Codex features (`app`) | Shell léger autour du client web ; version Linux d'abord | 7 | à faire |
| Tâches planifiées hébergées (Routines, `/schedule`) | CC routines, web-scheduled-tasks, commands (`/schedule`) | Remplacé : routines exécutées par le daemon (cron local, GitHub, API), sans cloud | 6 | remplacé |
| Planificateur local : `opencode schedule add/list/rm/run/tick/install/uninstall` | Fork cmd schedule | `tmrw schedule …` sur le daemon, `tick` par minuteur systemd | 6 | à faire |
| Reprise du daemon après coupure, session en cours reprise depuis le journal | Fork seam `outcome`; spec (tranche 4) | Journal d'abord, exécutions interrompues marquées puis reprises | 4 | à faire |

## Observabilité et mesure

| Fonctionnalité | Source | Équivalent tmrw | Tranche | Statut |
|---|---|---|---|---|
| Mesure de la requête finale : système, outils, historique, sorties d'outils | Fork seam `telemetry-measure` | Mesure du préfixe et des sections de chaque requête, journalisée | 2 | à faire |
| Enregistrement de l'usage facturé à chaque fin d'étape | Fork seam `telemetry-record` | Usage par étape (entrée, sortie, lecture et écriture de cache, coût) dans le journal | 2 | à faire |
| `opencode usage` (`--route`, `--jev`), `opencode stats`, usage par route et par session | Fork seam `usage-command`, cmd usage, cmd stats | `tmrw usage` et `tmrw stats` lus dans le journal | 4 | à faire |
| `/usage`, `/cost`, `/stats`, `/status`, `/context` | CC commands, costs; Codex slash (`/status`, `/usage`) | Panneaux d'usage, de coût et de contexte, avec taux de cache et part de chaque section | 3 | à faire |
| `/insights` : rapport de sessions | CC commands | Rapport tiré du journal local | 7 | à faire |
| OpenTelemetry : métriques, événements, traces, `OTEL_*` | CC monitoring-usage, env-vars; Codex config (`otel`, `analytics`, `feedback`) | Export OTel vers un collecteur choisi par l'utilisateur, désactivé par défaut ; aucune télémétrie sortante | 7 | à faire |
| Télémétrie envoyée au fournisseur, `DISABLE_TELEMETRY`, Statsig | CC data-usage, env-vars; Codex config (`analytics`) | Remplacé : aucune télémétrie sortante par construction | 7 | remplacé |
| Banc `tmrw bench` : tâches reproductibles, tokens et coût par tâche, comparaison à Claude Code et Codex | ADR 0013; spec (tranche 1) | Banc intégré, résultats versionnés | 1 | à faire |
| `/doctor`, `claude doctor`, `/debug`, journaux de débogage (`--debug`, `--debug-file`) | CC commands, cli-reference; Codex cli (`debug`), slash (`/debug-config`); Fork cmd debug | `tmrw doctor` et journaux de débogage filtrés par catégorie | 2 | à faire |

## Config, auth et installation

| Fonctionnalité | Source | Équivalent tmrw | Tranche | Statut |
|---|---|---|---|---|
| Installation : script, binaire unique, `claude install`, `claude update`, `claude uninstall`, canal stable ou latest | CC setup, cli-reference, commands (`/upgrade`); Codex cli (`update`, `uninstall`); Fork cmd upgrade, cmd uninstall | `tmrw update` et `tmrw uninstall`, canaux stable et latest | 1 | à faire |
| Mise à jour automatique désactivée par défaut, aucun appel au réseau du fork | Fork seam `no-upstream-autoupdate`; CC setup | Aucune vérification de mise à jour sans demande | 1 | à faire |
| Complétions de shell | Codex cli (`completion`) | `tmrw completion bash, zsh, fish` | 1 | à faire |
| Authentification : clé API, jeton `setup-token`, OAuth abonnement, `claude auth login/logout/status`, `/login`, `/logout` | CC authentication, cli-reference, commands; Codex cli (`login`, `logout`), slash (`/logout`); Fork cmd account (login, logout, switch, orgs, open) | `tmrw auth login/logout/status`, clés et jetons 0600, plusieurs comptes. Livré pour Anthropic : plusieurs comptes nommés, choix par `--account`, `tmrw.jsonc` (projet puis utilisateur) ou défaut, bascule sur quota épuisé, compte dans l'init stream-json et le journal. Gemini et OpenAI : clé par `--api-key --account`, login Google importé de Gemini CLI (risque : usage du jeton OAuth de Gemini CLI hors de Gemini CLI, aux conditions de Google), id et secret OAuth du client public de Gemini CLI écrits de mémoire, non vérifiés ; jamais essayé contre l'API réelle. Reste : `setup-token`, `orgs`, `switch`, sign-in Google et ChatGPT natifs | 1 | à faire |
| Fichiers de configuration : `tmrw.jsonc`, niveaux managé, utilisateur, projet, local ; lecture de `settings.json`, `opencode.json`, `config.toml` | CC settings, settings-reference, server-managed-settings; Codex config (`config.toml`); Fork seam `fork-config` | `tmrw.jsonc` natif, importeurs des trois formats, `/config` pour éditer | 2 | à faire |
| Réglages gérés par l'organisation : `managed-settings.json`, MDM, `requirements` | CC server-managed-settings, settings; Codex config (`requirements`) | Niveau managé sous `/etc/tmrw/`, prioritaire et non surchargeable | 3 | à faire |
| Surcharge de config en ligne de commande (`-c clé=valeur`), `--settings` | Codex cli (`-c`); CC cli-reference (`--settings`, `--setting-sources`) | `-c clé=valeur` et `--settings <fichier ou json>` | 1 | à faire |
| Variables d'environnement : `CLAUDE_CODE_*`, `ANTHROPIC_*`, `CODEX_*`, `OPENCODE_*` | CC env-vars; Codex config; Fork seam `fork-config` | Variables `TMRW_*` et alias de compatibilité pour celles de Claude Code | 2 | à faire |
| Dossier de config global `~/.claude`, `~/.codex`, `~/.config/opencode` lus en lecture seule | CC claude-directory, settings; Codex config (`CODEX_HOME`); Fork seam `fork-config` | Répertoires lus en repli, écriture dans `~/.config/tmrw` | 2 | à faire |
| Proxy d'entreprise, certificats, réseau | CC network-config, corporate-proxy | Variables `HTTPS_PROXY` et `NODE_EXTRA_CA_CERTS` honorées ; certificats d'entreprise | 2 | à faire |
| Sécurité, confiance du dossier (`trust`), avertissement de dossier | CC security, settings; Codex config (`projects`, trust_level) | Dialogue de confiance au premier lancement d'un dossier | 3 | à faire |

## Commandes de base du fork

Commandes conservées de `packages/opencode/src/cli/cmd/`, reprises sous `tmrw`.

| Fonctionnalité | Source | Équivalent tmrw | Tranche | Statut |
|---|---|---|---|---|
| `run` avec ses drapeaux : `--continue`, `--session`, `--fork`, `--model`, `--agent`, `--format`, `--file`, `--title`, `--dir`, `--variant`, `--thinking`, `--yolo`, `--interactive`, `--auto` | Fork cmd run | `tmrw -p` accepte les équivalents ; les alias du fork sont conservés | 1 | à faire |
| `run --replay`, `--replay-limit`, `--demo` | Fork cmd run | Rejeu d'une session depuis le journal ; `--demo` est abandonné avec les données de démonstration | 3 | à faire |
| `run --share`, `export`, `import`, partage de session | Fork cmd run, cmd export, cmd import; CC commands (`/export`) | Export et import de sessions en fichier ; le lien de partage hébergé est remplacé par l'export | 4 | remplacé |
| `models`, `agent` (liste et création), `session list/delete`, `db` | Fork cmd models, cmd agent, cmd session, cmd db | `tmrw models`, `tmrw agent`, `tmrw session`, `tmrw db` sur le journal | 2 | à faire |
| `debug` : `agent`, `config`, `file`, `lsp`, `ripgrep`, `scrap`, `skill`, `snapshot`, `startup` | Fork cmd debug | `tmrw debug …` pour les mêmes sujets | 2 | à faire |
| `tui` : lancement du TUI et `attach` | Fork cmd tui | `tmrw` sans argument ouvre le TUI | 3 | à faire |

## Hors périmètre

Exclu de la matrice et des totaux (décision du 2026-11-27).

### Services hébergés sans équivalent local

Services cloud d'Anthropic ou d'OpenAI, liés à un compte chez l'éditeur. Ils ne sont pas des
fonctions du harness.

- Catalogue et retours claude.ai : `ListPlugins`, `SearchPlugins`, `SuggestPluginInstall`,
  `ShareOnboardingGuide`, `SendFeedback` (CC tools-reference), `/bug` (CC commands). `SubagentHandback` est couvert par la
  ligne `Agent`.
- Claude Design, Slides, Artifacts hébergés et onboarding d'équipe : `/design`, `/design-login`,
  `/design-sync`, `/slides`, `/motion`, `/whiteboard`, `/artifact-*`, `/artifact-capabilities`,
  `/artifact-diagramming`, `/powerup`, `/team-onboarding` (CC commands). Les skills `docx`, `pptx` et
  frontend de l'utilisateur se chargent tels quels.
- Skills synchronisés depuis claude.ai : `ListSkills`, `SearchSkills` (CC skills, tools-reference).
  Les skills du disque et des plugins sont dans la matrice.
- Claude dans Slack, Teams, Excel et Figma (CC overview). Le canal Slack du daemon et les sessions web
  ont leurs propres lignes.
- Applications et connecteurs ChatGPT : `/apps`, config `apps`, features `apps` et `plugin_sharing`
  (Codex). Les serveurs MCP couvrent les mêmes services.
- Comptes, abonnement et facturation : `/usage-credits`, `/extra-usage`, `/upgrade`, `/passes`,
  `/privacy-settings` (CC commands) ; comptes et organisations opencode : `login [url]`, `console`,
  `orgs`, `switch`, `account` (Fork cmd providers, cmd console, cmd account).

### Cosmétique

- Animaux de terminal : `/pets` (Codex slash).
- `/radio` et `/stickers` (CC commands).

### Plateformes

Fonctionnalités propres à macOS et à Windows (cible : Linux).

- Outil PowerShell (`CLAUDE_CODE_USE_POWERSHELL_TOOL`, `shell: powershell` des hooks) et configuration Windows de la ligne de statut.
- Sandbox Seatbelt de macOS, sandbox Windows de Codex (`windows_sandbox`, `WindowsSandboxLevel`), `codex sandbox macos`.
- Application de bureau macOS et Windows de Claude et de Codex (`/desktop`, `codex app`), installateurs `.dmg`, `.msi`.
- Intégration Apple Terminal, iTerm2, Terminal Windows (`/terminal-setup` propre à ces terminaux).
- WSL, installation Windows (`install.ps1`, WinGet), chemins `C:\`.
- Importation depuis Claude Desktop sous macOS et Windows (`mcp add-from-claude-desktop`), trousseau macOS.
- Computer use et dictée dépendant d'API macOS ou Windows.

## Totaux

Calculés sur les lignes des tables ; une ligne à plusieurs sources compte pour chacune. Hors périmètre exclu.

- CC : 316
- Codex : 181
- Fork : 178

- Tranche 1 : 30
- Tranche 2 : 151
- Tranche 3 : 124
- Tranche 4 : 43
- Tranche 5 : 24
- Tranche 6 : 30
- Tranche 7 : 34

- à faire : 403
- fait : 14
- remplacé : 19

Total : 436 lignes. Seams du fork : les 88 de `docs/fork/seams.md` sont référencés.
