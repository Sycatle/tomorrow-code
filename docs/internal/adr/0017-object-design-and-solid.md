---
id: 0017
title: Tout le code est pensé objet - types qui portent leurs invariants, principes SOLID, encapsulation, traits aux seules coutures réelles
status: accepted
spec: 1
paths: ["crates/**"]
---

## Context

Décision de l'utilisateur du 2026-11-29, pendant le lot #58 : le code doit être pensé objet, selon
les principes SOLID et avec une encapsulation stricte, et cela vaut pour tout le dépôt. Le lot #58
en a montré les manques : un historique exposé comme `Vec` nu, modifié par des fonctions libres qui
ne garantissent pas son invariant, un enum fermé qui nomme tous les adaptateurs dans un type
partagé, et un contrat implicite (une sentinelle cherchée dans du texte sérialisé). En Rust, il n'y
a pas d'héritage : « objet » se traduit par des types et des traits, pas par une hiérarchie.

## Decision

- **Encapsulation :** un type qui a un invariant le porte. Ses champs sont privés et sa construction
  passe par un constructeur qui valide ; aucun appelant ne peut le mettre dans un état invalide. La
  visibilité est la plus étroite possible : `pub(crate)` ou privé par défaut, `pub` pour l'API d'une
  crate. On ne met pas d'accesseurs ni de mutateurs systématiques : on expose des opérations du
  domaine (`record`, `request`), pas des champs.
- **Responsabilité unique :** un type ou un module a une raison de changer. La boucle d'agent, la
  tenue de l'historique, la traduction vers un fil et l'écriture du journal sont des types
  distincts. Les fonctions libres qui modifient l'état d'un autre type deviennent des méthodes de ce
  type.
- **Ouvert/fermé :** ajouter une variante d'une famille ouverte (un adaptateur, un outil, un
  transport) ne modifie pas le code partagé. Le point d'extension est un trait que chaque variante
  implémente chez elle. Un enum reste le bon choix pour une famille fermée (rôles, types de blocs).
- **Substitution et ségrégation :** un trait est petit et cohérent. Chaque implémentation en tient
  tout le contrat, sans `unimplemented!` ni cas ignoré en silence. Un client ne dépend que des
  méthodes qu'il appelle.
- **Inversion de dépendance, aux coutures réelles :** une crate de haut niveau dépend d'un trait
  qu'elle définit (`Provider`, `Journal`, `Tool`) et non d'une implémentation concrète. On n'écrit un
  trait que là où existent plusieurs implémentations ou un double de test ; un service à
  implémentation unique reste un type concret.
- **Contrats explicites :** une contrainte se lit dans une signature, pas dans une convention
  (sentinelle, ordre d'appel, couplage à un voisin). Quand ce n'est pas possible, le type la vérifie.
- **Chemins chauds :** la garde de perf (`bench/perf.sh`) reste bloquante. Les abstractions des
  chemins chauds passent par des génériques ou un dispatch statique, et `dyn` est réservé aux
  frontières (provider, journal, outils). On garde le même découpage, sans régression.

## Alternatives considered

- **Un trait par service, même à implémentation unique :** les tests gagnent des coutures, mais le
  code prend des indirections et des doubles qu'aucune deuxième implémentation ne justifie. Écarté :
  les coutures de test existantes (`Provider`, `Journal`) suffisent.
- **SOLID au détriment de la perf :** cela vide la garde de perf de son sens. Écarté.

## Consequences

- Le code existant est audité crate par crate, en lecture seule. Les constats, priorisés, vont dans
  une issue GitHub par crate. Les lots de refonte suivent l'ordre des dépendances (les crates du bas
  d'abord, puis tools, mcp, core et le CLI `tmrw`) et ne changent aucun comportement : les tests
  existants servent de filet. Ils passent après #58 et avant le découpage de la tranche 3 (TUI).
- L'audit couvre le code de prod. Les tests et `tmrw-perf` ne sont revus que pour leurs aides
  dupliquées évidentes.
- Avant chaque PR, un agent de revue confronte le diff à cette ADR.
