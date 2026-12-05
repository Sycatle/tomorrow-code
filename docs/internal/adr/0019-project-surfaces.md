---
id: 0019
title: tmrw lit les surfaces de Claude Code, de Codex et d'AGENTS.md, mais n'écrit que dans les siennes (.tmrw/)
status: accepted
spec: 1
amends: 0005
paths: ["crates/tmrw-config/**", "crates/tmrw-context/**", "crates/tmrw-tools/**", "crates/tmrw/src/**"]
---

## Context

L'ADR 0005 lit les surfaces de Claude Code telles quelles et range les ajouts propres à tmrw dans
`tmrw.jsonc`. Il ne dit pas où tmrw écrit. Le lot des permissions interactives (#113) a donc écrit la
règle « ne plus demander » dans `.claude/settings.local.json`, le fichier d'un autre outil. Or tmrw
est agnostique du provider (ADR 0016) : rien ne justifie qu'il dépende de l'arborescence de Claude
Code pour ses propres écritures, ni que CLAUDE.md soit sa source d'instructions principale alors
qu'AGENTS.md est le format ouvert lu par Codex, opencode et Claude Code.

## Decision

- **Écriture :** tmrw n'écrit que dans ses propres fichiers.
  - Projet : `.tmrw/tmrw.jsonc` (partagé, versionné) et `.tmrw/tmrw.local.jsonc` (personnel ; tmrw
    l'ajoute à `.gitignore` à la première écriture).
  - Utilisateur : `~/.config/tmrw/tmrw.jsonc` (inchangé).
  - La règle « ne plus demander » va dans `.tmrw/tmrw.local.jsonc` (`permissions.allow`, format des
    règles de Claude Code). `.claude/settings*.json` n'est jamais modifié.
- **Lecture :** les surfaces de l'ADR 0005 restent lues telles quelles (settings Claude Code sur 3
  niveaux, opencode.json, configs Codex). `tmrw.jsonc` reste prioritaire. Un `tmrw.jsonc` à la racine
  du projet est encore lu, avec un avertissement qui propose de le déplacer dans `.tmrw/`.
- **Instructions projet :** AGENTS.md est la source principale, CLAUDE.md est lu en plus, quel que
  soit le provider : même hiérarchie et mêmes bornes, AGENTS.md avant CLAUDE.md à chaque niveau. Un
  fichier n'est livré qu'une fois, s'il est importé par l'autre (`@AGENTS.md`) ou si l'un est un lien
  symbolique vers l'autre. `/init` crée AGENTS.md et un CLAUDE.md qui contient seulement `@AGENTS.md`.
  Le prompt ne change pas avec le provider, donc le préfixe en cache non plus (ADR 0015).
- **Extensions (skills, agents, commandes, hooks) :** lues dans `.tmrw/`, `.agents/` et `.claude/`,
  côté projet comme côté utilisateur. Sur un nom en double, `.tmrw/` l'emporte, puis `.agents/`, puis
  `.claude/`. Une création par tmrw va dans `.tmrw/`, ou dans `.agents/` pour un skill à partager
  entre outils.

## Alternatives considered

- **Écrire dans `.claude/`** : les règles seraient communes à Claude Code et tmrw. Contre : tmrw
  modifierait le fichier d'un autre outil et resterait attaché à son arborescence.
- **Choisir le fichier d'instructions selon le provider** : CLAUDE.md pour Claude, AGENTS.md pour les
  autres. Contre : le préfixe change avec le modèle, et le cache est perdu à chaque bascule.
- **Importer `.claude/` une fois dans `.tmrw/`** : déjà écarté par l'ADR 0005, les deux sources
  divergent ensuite.

## Consequences

- Une règle ajoutée depuis tmrw ne s'applique pas dans Claude Code. C'est voulu : chaque outil
  possède ses écritures, et tmrw lit celles de Claude Code.
- #113 est corrigé : la règle « ne plus demander » migre vers `.tmrw/tmrw.local.jsonc`.
- La lecture d'AGENTS.md passe de la tranche 3 (`docs/internal/parity.md`) au lot qui applique cet ADR.
