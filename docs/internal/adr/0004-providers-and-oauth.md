---
id: 0004
title: Deux clients de modèles seulement, Anthropic natif avec OAuth de l'abonnement et OpenAI-compatible, avec un plan B si l'OAuth est bloqué
status: accepted
spec: 1
paths: ["crates/tmrw-provider/**"]
---

## Context

L'économie de tokens repose sur des fonctions propres à chaque API : `cache_control` avec TTL, recherche
d'outils, outil advisor et effort côté Anthropic ; `prompt_cache_key` et apply_patch côté OpenAI. Une
couche d'abstraction générique les masquerait. L'usage réel passe par l'abonnement Claude, par
une clé OpenAI et parfois par des modèles locaux. L'OAuth de l'abonnement utilisé par un client tiers peut
être bloqué par Anthropic à tout moment.

## Decision

- **Anthropic Messages natif :**
  - `cache_control` avec TTL de 5 min ou 1 h, et recherche d'outils native ;
  - effort par message (`role: system`), thinking, fast mode, et outil advisor en option ;
  - login OAuth de l'abonnement Claude par `tmrw login`, tokens en 0600 ;
  - clés API lues depuis l'`auth.json` du fork ;
  - pour la parité avec Claude Code : Bedrock, Vertex, Foundry et passerelles LLM, comme variantes
    de transport du même client.
- **Client OpenAI-compatible :** OpenAI et modèles locaux.
  - TTL de cache explicite (`prompt_cache_options.ttl` ou `prompt_cache_retention` selon le modèle) ;
  - `prompt_cache_key` là où il sert au routage ;
  - effort par `configuration_update` ;
  - apply_patch pour GPT.
  - llm-router n'est pas utilisé : le routage est natif (ADR 0014).
- **Modèles :** un exécutant rapide, avec escalade par brief vers un modèle fort (ADR 0014). La spec et
  le plan sont écrits par le modèle fort.
- **Comptage :** l'usage vient de la réponse de l'API, complété par une estimation calibrée, sans
  tokenizer embarqué.
- **Plan B :** risque de blocage accepté. À la première erreur d'auth typée « client non autorisé »,
  les travaux se garent et une décision part dans l'inbox (exécutant Claude Code, clé API ou autre
  provider). Aucune bascule silencieuse vers la facturation API, même avant le daemon : `tmrw -p`
  s'arrête sur une erreur explicite. La clé API ne sert que si l'utilisateur l'a choisie
  (`tmrw login --api-key` ou option explicite) ; `ANTHROPIC_API_KEY` est ignorée par défaut.
- **Sources de l'abonnement, dans l'ordre :** login `tmrw`, OAuth `anthropic` de l'`auth.json` du fork
  (`~/.local/share/opencode/auth.json`), puis `claudeAiOauth` de `~/.claude/.credentials.json`. Un
  token rafraîchi est réécrit atomiquement dans son magasin d'origine, sous verrou, car le refresh
  fait tourner le refresh token partagé avec le fork et Claude Code.

## Alternatives considered

- **Couche multi-provider générique (type AI SDK) :** beaucoup de providers d'un coup. Contre : on
  perd les fonctions de cache et d'outils qui font l'économie, et on ajoute une dépendance lourde.
- **Clé API seulement :** aucun risque de blocage. Contre : coût bien plus élevé que l'abonnement pour un
  usage quotidien.
- **Passer uniquement par Claude Code pour Claude :** conforme à l'abonnement. Contre : on perd le
  contrôle du contexte et du cache, qui est la raison d'être du moteur natif. Cette voie reste le plan B
  (ADR 0011).

## Consequences

- Chaque fonction d'API est exploitable à fond et testée par le rejeu de flux SSE enregistrés.
- Un autre provider s'ajoute par le client OpenAI-compatible, rarement par un
  nouveau client.
- Le flux OAuth doit suivre les changements d'Anthropic. Un blocage se traduit par un incident garé,
  pas par une perte.
- L'OAuth de l'abonnement n'est pas redistribuable tel quel, ce qui pèse sur la distribution publique.
