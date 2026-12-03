---
id: 0006
title: Les extensions passent par des champs namespacés tomorrow.* et par des processus externes, jamais par du code chargé dans le binaire
status: accepted
spec: 1
paths: ["crates/tmrw-config/**", "crates/tmrw/src/channels/**"]
---

## Context

senior-mode contourne 32 limites du harness par des skills : supervision, preuves, résultats typés,
budgets, worktrees… Ces besoins doivent devenir des primitives du runtime, sans casser la compatibilité
avec Claude Code et Codex. Les canaux de notification (Discord, Telegram, mail…) varient selon
l'usage, et les compiler dans le binaire l'alourdirait et l'exposerait.

## Decision

- **Champs `tomorrow.*` :** des champs optionnels namespacés dans le frontmatter des SKILL.md et des
  agents, et dans plugin.json (par exemple `tomorrow.proofs`, `tomorrow.role`, `tomorrow.budget`).
  Ils sont décrits par une spec ouverte et les autres harness les ignorent.
- **Canaux :** des adaptateurs externes qui échangent du JSON lignes sur stdin et stdout avec `tmrw`.
  Un webhook sortant est fourni de base, et aucun canal n'est compilé dans le binaire.
- **Relais de permission :** un canal qui déclare `claude/channel/permission` reçoit les questions
  d'autorisation d'un appel (`notifications/claude/channel/permission_request`) et peut y répondre ;
  le terminal et le canal courent, la première réponse tranche, comme dans Claude Code.
- **Autres extensions :** les autres points d'extension restent des processus : hooks, serveurs MCP,
  exécutants ACP.

## Alternatives considered

- **Plugins chargés dans le binaire (dylib, WASM, JS) :** plus d'intégration. Contre : de la surface
  d'attaque, des problèmes d'ABI et une perf dépendante de code tiers.
- **Format de plugin propre à `tmrw` :** liberté totale. Contre : les plugins ne marchent plus dans
  Claude Code, ce qui casse l'indépendance entre orchestrateur et méthode.
- **Canaux intégrés :** une installation plus simple. Contre : chaque canal alourdit le binaire, et ses
  secrets vivent dans le processus principal.

## Consequences

- Un même plugin marche dans Claude Code et, enrichi, dans `tmrw`.
- La spec `tomorrow.*` doit être maintenue et versionnée comme une interface publique.
- Un canal s'écrit dans n'importe quel langage. Ses messages entrants sont des données, et une
  réponse ne tranche que la décision qu'elle cite.
