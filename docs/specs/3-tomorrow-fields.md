---
id: 3
title: Champs tomorrow.*, version 1
status: accepted
size: S
paths: ["crates/tmrw-config/**", "crates/tmrw-core/**"]
parent: 1
updated: 2026-12-03
---

# Champs `tomorrow.*`, version 1

Interface publique (ADR 0006) par laquelle un plugin Claude Code déclare à `tmrw` sa méthode, ses preuves, sa
frontière de décision et ses agents de revue. Figée avec senior-mode le 2026-12-02 (`docs/decisions.md`). `tmrw`
les lit à la tranche 5 ; avant, il les ignore sans erreur. Claude Code ne les lit pas.

## plugin.json

```json
{
  "name": "senior-mode",
  "tomorrow": {
    "version": 1,
    "method": { "frame": "frame", "deliver": "tdd", "verify": "verify", "review": "review" },
    "proofs": ["senior-mode check"],
    "boundary": { "sizes": ["L"], "commands": ["senior-mode protected {base}"] }
  }
}
```

- **`version`** (entier, requis dès qu'un autre champ `tomorrow` est présent) : `1`. Une version que `tmrw` ne
  connaît pas lui fait ignorer tout le bloc `tomorrow` du plugin, avec un avertissement ; la méthode intégrée reste.
- **`method`** (objet phase → skill) : phases `frame` (intention, questions groupées, plan), `deliver` (exécution),
  `verify` (preuves), `review` (relecture). La valeur est le nom d'un skill du plugin (`<plugin>:<skill>`). La
  présence de `method` désactive la méthode intégrée ; une phase absente n'appelle aucun skill. La mécanique reste :
  preuves, frontière, reviewer, worktrees, budgets.
- **`proofs`** (tableau de commandes) : lancées dans l'ordre par le shell, depuis la racine du dépôt (du worktree),
  dans le sandbox de la session. Toutes à 0 : la preuve est faite avant « Livré ». Présent, il remplace AGENTS.md et la
  détection Cargo ou package.json ; absent, elles s'appliquent.
- **`boundary`** (objet) : ce qui remonte à l'humain. `sizes` : tailles de ticket (`S`, `M`, `L`) tranchées par
  l'humain. `commands` : une commande qui sort non nulle remonte la décision. Les confirmations intégrées de `tmrw`
  (actions destructives, irréversible) s'appliquent toujours, en plus.
- **`{base}`** (dans `proofs` et `boundary.commands`) : le commit de base du changement (merge-base avec la branche
  cible), substitué et protégé pour le shell.
- Un champ inconnu sous `tomorrow` est ignoré avec un avertissement.

## Frontmatter d'un agent

```yaml
---
name: reviewer
tomorrow:
  role: reviewer
---
```

- **`tomorrow.role`** : `reviewer` ou `security`. Avant « Livré », `tmrw` lance l'agent `reviewer` (et `security`
  s'il existe) en contexte neuf, sur le diff depuis `{base}`. Son rapport final commence par une ligne
  `VERDICT: ok` ou `VERDICT: block` ; `block`, ou une première ligne illisible, renvoie le rapport à la session, qui
  corrige et redemande. Deux agents d'un même rôle : `tmrw` les lance tous les deux.

## Ligne `system/init` de `tmrw -p`

```json
{ "type": "system", "subtype": "init", "…": "…", "tomorrow": { "untrusted_ran": ["hook:PostToolUse:Edit:pnpm prettier --write", "mcp:db:npx db-mcp"] } }
```

- **`untrusted_ran`** (tableau de chaînes, #71) : ce que le dossier fait tourner sans approbation de la personne,
  `tmrw -p` exécutant tout comme `claude -p`. Un dossier jamais approuvé (ni dans `~/.config/tmrw/trust.json`, ni
  `hasTrustDialogAccepted` dans `~/.claude.json`) liste tout ; un dossier approuvé dont le contenu exécutable a changé
  liste ce qui s'est ajouté. Clés : `hook:<événement>:<matcher>:<commande>`, `mcp:<nom>:<commande ou URL>`,
  `helper:statusLine:<commande>`, `allow:<règle>`, `directory:<chemin>`, `plugin:<id>`. Le bloc `tomorrow` est absent
  quand la liste est vide.

## Ligne `system/judge` de `tmrw -p`

```json
{ "type": "system", "subtype": "judge", "session_id": "…", "tool_use_id": "toolu_…", "tool": "Bash", "mode": "on", "backend": "small-model", "decision": "allow", "reason": "runs the project's tests", "ms": 412, "cost_usd": 0.0003, "uuid": "…" }
```

- En `stream-json`, après le résultat de l'appel, une ligne par avis du juge des zones grises (#73). Claude Code n'en
  écrit pas ; un lecteur ignore une ligne `system` d'un sous-type inconnu. En `-p`, seul le mode `on` tourne.
- **`decision`** : `allow`, `deny`, `ask` (renvoyé à la personne ou à `--permission-prompt-tool`) ou `failed` (échec
  ou délai dépassé : l'appel est traité comme sans juge). **`reason`** accompagne les trois premières, **`error`**
  la dernière.
- **`backend`** : `small-model` ou `jev`. **`ms`** : du début de la question à la réponse ou à l'échec.
  **`cost_usd`** : prix catalogue de l'appel au petit modèle, `null` quand le backend ne le dit pas.
- `tmrw bench` en compte, par tâche, les avis par décision, la latence totale et maximale et le coût.

## Évolution

Un champ ajouté sans changer le sens des autres garde la version 1. Un changement de sens ou un retrait passe à la
version 2, et `tmrw` lit les deux pendant une tranche.
