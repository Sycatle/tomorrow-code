---
id: 0003
title: Tout l'état durable vit dans un journal SQLite append-only, écrit par un thread unique
status: accepted
spec: 1
paths: ["crates/tmrw-store/**"]
---

## Context

La reprise après crash, la transparence totale, la mesure, l'undo et la projection du contexte
demandent tous un historique fiable et rejouable. Avec des dizaines de sessions concurrentes, les
écritures doivent rester rapides et ne jamais se bloquer entre elles. Les secrets ne doivent jamais
atteindre le disque.

## Decision

Chaque événement (intention, appel et sortie d'outil, réponse du modèle, décision, coût…) est ajouté
à un journal SQLite append-only, via rusqlite.

- **Écriture :** un thread écrivain unique regroupe les écritures en lots (group commit) en mode WAL.
  Les lecteurs sont concurrents.
- **Projections :** les vues (contexte envoyé au modèle, cockpit, métriques) sont calculées à partir
  du journal. On ne les modifie jamais directement.
- **Masquage :** les secrets sont masqués avant l'écriture.
- **Rétention :** le détail est conservé 90 jours (réglable), les métriques agrégées indéfiniment.
- **Reprise :** le harness est jetable et le journal fait foi. Une session se reprend en rejouant son
  journal.
  Chaque message est écrit dès qu'il existe (avant l'appel au modèle, ou dès la réponse complète et
  avant que ses outils démarrent). Un journal laissé par un `kill -9` peut contenir un `tool_use` sans
  `tool_result` : la réparation se fait à la lecture, par une fonction pure du journal (résultat
  d'erreur d'interruption, fusion des messages consécutifs d'un même rôle), jamais en réécrivant les
  lignes. Deux reprises successives envoient donc le même préfixe.

## Amendement (#56) : le journal comme service

- **Qui écrit :** le core, pas l'hôte. `tmrw-core` définit un trait `Journal` (`append`,
  `open_child`, `account_switch`, futures résolues au commit) ; `tmrw-store::Writer` l'implémente.
  Chaque session, sous-agents compris, journalise en direct sous son propre identifiant ; un
  changement de compte est écrit avant d'être émis (`Event::AccountSwitch`). L'enveloppe
  `Recorder` de l'hôte disparaît.
- **Thread écrivain :** un canal mpsc borné (1 024 lignes, la session attend s'il est plein), un
  lot par transaction (jusqu'à 512 lignes) avec un accusé par ligne. WAL avec
  `synchronous = NORMAL` : un commit survit à un `kill -9`, seule une coupure de courant peut
  emporter les derniers. Après un échec, le thread n'écrit plus rien mais acquitte toujours ;
  l'erreur est rapportée une fois à l'hôte (`take_error`).
- **Lectures :** `messages` lit par pages de 512 ; index `sessions(cwd, parent_id)` pour
  `--continue`. La reprise de 10 000 tours sous 50 ms dépend de la projection (#59).
- **Interruption :** l'historique n'est plus tronqué ; `repair` s'applique à chaque requête, et
  la reprise d'un journal interrompu envoie le même préfixe.
- Masquage des secrets et rétention restent à faire.

## Alternatives considered

- **Fichiers JSONL par session :** simple et lisible. Contre : pas de requêtes transverses pour le
  cockpit et la mesure, et des écritures concurrentes fragiles.
- **État mutable en tables relationnelles :** des lectures directes. Contre : on perd l'historique
  rejouable et la transparence, et la reprise après crash devient plus fragile.
- **Base embarquée en Rust pur (redb, sled) :** pas de C. Contre : moins outillée pour les requêtes de
  mesure, et moins éprouvée que SQLite.

## Consequences

- Reprise sans perte ni doublon, et audit complet de ce que l'agent a vu et fait.
- Le masquage des vieilles sorties devient une projection : il est restaurable depuis le journal.
- La taille du journal croît, d'où la rétention et le nettoyage périodique.
- Le schéma des événements est versionné, et toute migration se fait en ajout.
