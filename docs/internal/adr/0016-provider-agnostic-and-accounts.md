---
id: 0016
title: tmrw est agnostique du provider et du modèle, par des adaptateurs natifs et des profils de modèle, avec plusieurs comptes nommés par provider
status: accepted
spec: 1
amends: 0004
paths: ["crates/tmrw-provider/**", "crates/tmrw-context/**", "crates/tmrw/src/**"]
---

## Context

L'ADR 0004 limite tmrw à deux clients (Anthropic natif, OpenAI-compatible) et à un seul compte
Anthropic. Décision de l'utilisateur du 2026-11-28 : tmrw doit être entièrement agnostique du
provider et du modèle, tout en se spécialisant selon celui qui est choisi, et accepter plusieurs
abonnements ou comptes par provider (cas réel : deux comptes Claude, un Ultra et un Max). L'argument
de l'ADR 0004 contre une couche générique reste valable : elle masquerait le cache, la recherche
d'outils et l'effort propres à chaque API, qui font l'économie de tokens.

## Decision

- **Adaptateurs natifs, pas de couche générique :** un trait `Provider` commun (requête, flux
  d'événements, usage, coût), implémenté par un adaptateur par API qui exploite ses fonctions :
  - **Anthropic Messages** (existant) : abonnement OAuth, clé API ; Bedrock, Vertex et Foundry comme
    transports du même adaptateur (ADR 0004) ;
  - **OpenAI Responses** : clé API et abonnement ChatGPT (login comme Codex) ; `prompt_cache_key`,
    TTL de cache, effort, apply_patch ;
  - **Gemini** natif : clé API et abonnement Google ; cache de contexte explicite, thinking budget ;
  - **OpenAI-compatible (Chat Completions)** : OpenRouter, Mistral, DeepSeek, Ollama, LM Studio et
    tout endpoint déclaré, avec les capacités déclarées par le provider.
- **Capacités déclarées :** chaque adaptateur annonce ce qu'il sait faire (cache et TTL, recherche
  d'outils différée, outils serveur comme la recherche web, effort, thinking, images, contexte
  maximum). Le cœur choisit le chemin selon ces capacités, sans `if provider == ...` hors des
  adaptateurs : par exemple `ToolSearch` rend des `tool_reference` là où `defer_loading` existe, et
  un bloc de définitions en texte ailleurs.
- **Profils de modèle :** un profil par famille (Claude, GPT, Gemini, modèles ouverts) fixe la couche
  de prompt système (ADR 0015), le format d'édition (Edit pour Claude, apply_patch pour GPT), le
  placement du cache, l'effort et le thinking par type de pas, et les plafonds de contexte. Les
  profils sont mesurés et réglés au banc (ADR 0013), pas écrits une fois pour toutes.
- **Comptes nommés :** un compte = (provider, nom, méthode d'auth, magasin de tokens). `tmrw login
  --provider anthropic --account ultra` ; `tmrw auth list|status|logout --account`. Les sources
  existantes (fork, `~/.claude/.credentials.json`) sont importées comme comptes nommés, et le refresh
  réécrit toujours le magasin d'origine sous verrou (ADR 0004). Choix du compte : `--account`, puis
  la config du projet, puis la config utilisateur, puis le compte par défaut du provider.
- **Bascule sur quota :** quand un compte d'abonnement atteint sa fenêtre de quota (5 h ou 7 j,
  erreur de rate limit typée), tmrw passe au compte suivant du même provider déclaré dans l'ordre
  de bascule, l'écrit sur stderr et dans le journal. Jamais de bascule vers une facturation à l'usage
  (clé API) sans opt-in explicite. Un changement de compte fait relire le cache : il est journalisé
  comme tel.
- **Répartition entre comptes (plus tard) :** le router (ADR 0014) pourra répartir la charge entre
  comptes selon la fenêtre de quota restante. Les comptes et la télémétrie de quota sont conçus
  pour le permettre (quota restant lu dans les en-têtes de réponse et stocké par compte), mais la
  répartition n'est pas livrée avec ce chantier.

## Alternatives considered

- **Couche multi-provider générique (AI SDK, LiteLLM) :** rejetée pour la même raison que dans
  l'ADR 0004.
- **OpenAI-compatible pour Gemini :** moins de travail, mais pas de cache de contexte natif ; rejeté
  pour un provider de premier plan.
- **Un seul compte par provider, changement par re-login :** rejeté, l'usage réel a deux abonnements
  Claude.
- **Répartition dès maintenant :** reportée ; la bascule sur quota couvre le besoin courant.

## Consequences

- L'ADR 0004 reste valable pour Anthropic, l'OAuth et le plan B ; sa limite à deux clients et à un
  compte est levée.
- Le banc compare aussi les profils de modèle et les providers, à coût par tâche réussie.
- Chaque adaptateur se teste par rejeu de flux enregistrés, sans réseau.
- Plus de surface d'auth : chaque login par abonnement suit les changements de son éditeur.
