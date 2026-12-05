---
id: 0008
title: Le runtime porte la mécanique de l'autonomie, la méthode reste remplaçable par un plugin
status: accepted
spec: 1
paths: ["crates/tmrw-core/**"]
---

## Context

L'objectif est que l'outil travaille seul et que l'humain cadre et ne décide que de l'important. Une
part de ce travail est de la mécanique, que les skills simulent mal aujourd'hui : supervision, reprise,
preuves, worktrees. Une autre part est de la méthode, qui évolue vite et dépend des goûts : quoi
demander, quel rôle lancer, quand reviewer. senior-mode, qui deviendra tomorrow-dev, porte cette
méthode et doit continuer de marcher dans Claude Code.

## Decision

**Le runtime fournit la mécanique :**
- **Supervision :** heartbeat, résultats typés, quotas, reprise, pool de worktrees chauds.
- **Travail long :** un registre JSON des critères (`passes`, liés aux preuves) et un fichier de
  progression. Une session par critère, qui commit puis s'arrête. Le harness est jetable et le journal
  fait foi.
- **Preuves imposées avant « Livré » en autonome :** les codes de sortie des vérifications déclarées
  (`tomorrow.proofs`, AGENTS.md, détection Cargo ou package.json), et le verdict du reviewer s'il est
  configuré. En mode direct, la preuve est suggérée, pas imposée.
- **Isolation :** un worktree dédié pour chaque agent qui écrit. Les agents en lecture partagent celui
  du parent, et les conflits de fichiers entre agents sont notifiés.
- **Todo :** obligatoire en autonome.
- **Accélérateurs :** estimation avant lancement, routage par phase, best-of-N sur les tickets durs.

**La méthode minimale intégrée :** intention, questions groupées, plan court, exécution, preuves,
livraison. La profondeur (direct ou autonome) est choisie automatiquement, annoncée, et basculable. Un
plugin qui déclare sa méthode via `tomorrow.*` la remplace entièrement.

## Alternatives considered

- **Méthode entièrement dans le runtime :** une expérience intégrée. Contre : chaque évolution de méthode
  demande une release, et tomorrow-dev ne marche plus ailleurs.
- **Tout dans les skills, comme aujourd'hui :** une liberté maximale. Contre : les 32 contournements
  restent fragiles, rien n'impose la preuve, et la supervision dépend du bon vouloir du modèle.

## Consequences

- `tmrw` est utile sans aucun plugin, et tomorrow-dev l'enrichit sans le forker.
- La frontière entre mécanique et méthode doit être tenue en revue : une règle qui dit « quoi faire »
  va dans un plugin, une règle qui dit « comment garantir » va dans le runtime.
- Imposer la preuve peut bloquer un livrable sans vérification déclarée. La détection automatique et
  l'inbox couvrent ce cas.
