---
id: 0012
title: Le code de Tomorrow Code est publié sous FSL, qui bascule en Apache-2.0 après deux ans
status: accepted
spec: 1
paths: ["LICENSE", "NOTICE"]
---

## Context

Le dépôt est privé au départ, puis public plus tard. On veut que le code soit lisible, auditable et
utilisable par tous, sans qu'un concurrent puisse revendre le produit tel quel dès sa publication. Ce
qui est porté depuis srt ou repris de codex-rs (cas de test) est sous Apache-2.0.

## Decision

- **Notre code :** Functional Source License (FSL), dont chaque version bascule automatiquement en
  Apache-2.0 deux ans après sa publication.
- **Reprises Apache-2.0 :** la conception portée de srt et les cas de test de codex-rs sont attribués
  dans NOTICE, avec la licence d'origine.
- **Contributions externes :** si elles viennent, elles seront acceptées sous la même licence, ce qui
  demandera alors un accord de contribution.

## Alternatives considered

- **Apache-2.0 ou MIT dès le départ :** une adoption maximale. Contre : aucune protection contre une
  revente immédiate.
- **AGPL :** protège contre l'usage en service fermé. Contre : rebute beaucoup d'utilisateurs et
  d'entreprises, et se combine mal avec un usage d'outil local.
- **Propriétaire :** un contrôle total. Contre : on perd l'auditabilité, qui sert la promesse de
  transparence.

## Consequences

- Le code est lisible et utilisable, et devient pleinement libre avec deux ans de décalage.
- Il faut tenir NOTICE à jour et vérifier la compatibilité de chaque dépendance (tree-sitter-bash et
  seccompiler sont sous licence permissive).
- Certaines distributions et entreprises n'acceptent pas la FSL avant sa bascule.
