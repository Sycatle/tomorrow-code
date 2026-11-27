---
id: 0010
title: Une politique souveraine unique, en syntaxe Claude Code étendue, évaluée sur les commandes parsées et appliquée par un sandbox porté de srt
status: accepted
spec: 1
paths: ["crates/tmrw-policy/**"]
---

## Context

Le contrôle absolu demande une seule politique, appliquée de la même façon au moteur natif, au code
mode, aux hooks, aux serveurs MCP et aux exécutants externes (Claude Code, Codex). Ton settings.json
Claude Code doit garder exactement son sens.

Faits connus :
- **Règles Claude Code :** Claude Code documente sa sémantique. Il découpe sur `&& || ; | |& &` et le
  saut de ligne, retire des wrappers (`timeout`, `nice`, `nohup`…), et applique deny et ask aussi aux
  sous-shells et aux substitutions.
- **Sandbox Claude Code :** son sandbox (srt, Apache-2.0) combine bwrap, seccomp et un proxy HTTP et
  SOCKS sur l'hôte qui filtre par domaine. Il est configuré par un schéma `sandbox` documenté
  (`filesystem.*`, `network.allowedDomains`…), fusionné avec les règles Read, Edit et WebFetch.
- **srt :** il tourne sous Node.
- **codex-rs :** ses crates (execpolicy en Starlark, linux-sandbox) ne sont pas publiées et sont
  couplées aux internes de Codex.

## Decision

- **Syntaxe :** celle des permissions Claude Code (allow, ask, deny par outil et motif), étendue aux
  chemins, au réseau, aux coûts, aux modèles et à la frontière de décision.
- **Évaluation :** un évaluateur maison reproduit la sémantique documentée de Claude Code. Les
  commandes sont découpées par tree-sitter-bash. Chaque sous-commande doit passer, et ce qui ne se
  parse pas devient une demande de permission.
- **Sandbox :** un port Rust de la conception de srt.
  - bwrap pour les fichiers et les namespaces, seccomp via seccompiler (sockets Unix, namespaces) ;
  - un proxy HTTP et SOCKS embarqué dans `tmrw`, seule sortie réseau de la commande. Le réseau est
    coupé par défaut, et seuls les domaines autorisés passent. Un domaine inconnu devient une demande
    de permission. Un outil qui ignore `HTTP_PROXY` échoue au lieu de contourner le filtre ;
  - le schéma `sandbox` de Claude Code est lu tel quel, et le bloc du fork (write, read_deny,
    network.allow) est converti.
- **Exécutants externes :** leurs demandes de permission passent par la même politique (ADR 0011).
- **Humain :** en autonome, l'irréversible remonte toujours (frontière de décision, ADR 0009).

## Alternatives considered

- **bwrap simple du fork :** rapide. Contre : réseau tout ou rien, donc `allowedDomains` seulement
  approximé, et une tâche autonome qui a besoin de npm peut joindre n'importe quel hôte.
- **Appeler srt tel quel :** comportement exact de Claude Code. Contre : Node 22, socat et rg requis,
  ce qui casse le binaire unique.
- **Vendre linux-sandbox et execpolicy de codex-rs :** code éprouvé. Contre : à découpler de crates
  internes, règles en Starlark à traduire depuis la syntaxe Claude, et config différente.
- **Motifs de texte seuls :** simples. Contre : contournables par `bash -c`, des pipes ou des alias.
- **brush-parser à la place de tree-sitter-bash :** peut-être du Rust pur. Contre : moins éprouvé sur
  des commandes d'agents.

## Consequences

- Un settings.json Claude Code garde son sens, sandbox compris. Une règle écrite une fois s'applique
  partout et se teste par des tables de cas, issues de la doc de Claude Code et des tests de srt.
- Le proxy embarqué est un composant réseau à maintenir : SNI pour HTTPS, CONNECT, SOCKS5, DNS.
- bwrap devient une dépendance système, dont l'absence est signalée à l'onboarding (Ubuntu 24.04+
  demande l'autorisation des namespaces utilisateur).
- tree-sitter-bash ajoute du C compilé, limité à une seule grammaire.
- Les évolutions de srt et de la sémantique des permissions de Claude Code sont à suivre.
