---
id: 0018
title: Le contexte est piloté par un modèle de coût du cache, avec des sorties d'outils bornées à l'entrée, un nettoyage à froid, un passage de relais anticipé et les fonctions serveur des providers
status: accepted
spec: 1
amends: 0007
paths: ["crates/tmrw-context/**", "crates/tmrw-core/src/context.rs", "crates/tmrw-core/src/history/**", "crates/tmrw-core/src/edit.rs", "crates/tmrw-provider/**", "crates/tmrw-store/**", "crates/tmrw-tools/**", "bench/**"]
---

## Context

L'ADR 0007 a posé la projection déterministe du journal et le lot #59 en a livré le socle : journal
des éditions (`context_edits`), reprise exacte, `Command::Compact`, résumé sur cache chaud. Il
décide pourtant par seuils fixes (masquage à 5/8 du seuil, compaction à min(80 % de la fenêtre,
200 000)) et part de faits que la recherche du 2026-11-30 (`research-context.md`, sources dans les
notes ci-dessous) a démentis ou complétés. Cet ADR amende 0007 : il remplace ses sections sur la
fenêtre, les seuils, le masquage, la compaction et le TTL ; le reste de 0007 (préfixe figé, outils
différés, code mode, orientation, plafonds de sortie comme valeurs par défaut) tient.

**Prix du cache, par modèle** (unité : prix d'entrée de base du modèle = 1) :

| Famille | Lecture `r` | Écriture `W` (courte / longue) | Durée de vie |
|---|---|---|---|
| Anthropic : Fable et Mythos 5.1, 5.2 | 0,025 | 1,25 / 2 | 5 min / 1 h |
| Anthropic : Opus 5.5, Sonnet 5.5 | 0,05 | 1,25 / 2 | 5 min / 1 h |
| Anthropic : les autres (Opus 4.x, Sonnet 5, Haiku 5.5) | 0,1 | 1,25 / 2 | 5 min / 1 h |
| OpenAI dès GPT-5.6 | 0,1 (0,05 sur GPT-6.1 et 6.2) | 1,25 / 2,5 | 30 min / 12 h |
| Gemini 3.x et 4 (cache implicite) | ≈ 0,1 | 1 (aucune écriture facturée) | non garantie |
| Endpoint compatible sans cache connu | 1 | 1 | aucune |

Deux paliers tarifaires bornent les fenêtres : Haiku 5.5 au-delà de 100 000 tokens (lecture
0,10 $ → 0,50 $ le million) et Gemini 3.1 Pro au-delà de 200 000 (prix doublés). Minimum
cacheable (plancher d'entrée du cache implicite) : 512 tokens (Claude 5.x récents), 1 024 (Sonnet 5,
OpenAI), 4 096 (Gemini 3.x et 4), 2 048 (Gemini 2.5). Ce plancher n'est pas le seuil de 2 050 tokens
de Gemini 4, qui porte sur l'ajout d'un tour (voir plus bas).

**Faits qui comptent** (état au 2026-11-30) :

- **Anthropic, cache :** 4 points d'arrêt explicites au plus, recherche arrière sur 20 blocs, les
  entrées 1 h doivent précéder les entrées 5 min. Changer les outils invalide tout ; changer
  `tool_choice`, les images, la réflexion ou l'effort invalide les messages. Changer l'effort par un
  message `role: system` garde le préfixe (Fable/Mythos 5.x, Opus 5 et 5.5, Opus 4.8, Sonnet 5.5,
  Haiku 5.5, pas Sonnet 5). Le cache est isolé par workspace, donc par compte.
- **Anthropic, réflexion préservée** (Fable/Mythos 5.x, Opus 5.5, Sonnet 5.5, Haiku 5.5) : les blocs de
  réflexion signés des tours antérieurs sont renvoyés, et l'API contrôle leur préfixe. Si le système,
  les outils ou un message antérieur a changé, elle répond 400, ou (Opus 5.5, Sonnet 5.5, Fable 5.1)
  peut envoyer au modèle des blocs périmés sans le dire. `prefix_mismatch_behavior: "drop_block"`
  récupère, avec un coût. Une édition **serveur** (context-management, compaction serveur)
  n'invalide jamais ces blocs ; une édition **client** le fait.
- **Anthropic, fonctions serveur :** `clear_tool_uses_20250919` (déclencheur 100 000 par défaut,
  `keep` 3, `clear_at_least`, `exclude_tools`, `clear_tool_inputs`) et `clear_thinking_20251015`
  (en-tête `context-management-2025-06-27`) ; compaction par seuil `compact_20260112` (150 000 par
  défaut, 50 000 au minimum), à la demande et en arrière-plan (`compact-2026-09-04`), qui reprend
  modèle, système et outils ; messages système en cours de conversation avec `clear_at`
  (`mid-conversation-system-clear-at-2026-08-21`) ; outils inline `tool_addition` et `tool_removal`
  (`inline-tools-2026-09-15`). Le résumeur **client** échoue au contrôle de préfixe pour la réflexion
  des tours gardés. Un message système compris dans la plage résumée est perdu.
- **Anthropic, fenêtre :** 1 M **par défaut et sans en-tête** pour Fable/Mythos, Opus 4.6+, Sonnet 4.6+
  et Haiku 5.5 ; 128 000 tokens de sortie au plus. `count_tokens` estime, refuse les outils serveur et
  le connecteur MCP, et les modèles 4.7+ comptent environ 30 % de tokens en plus à texte égal.
- **OpenAI :** après tout changement du préfixe (résultat raccourci, résumé), l'API **retire** les items
  de raisonnement chiffrés qui suivent, sauf compaction OpenAI. Compaction serveur
  (`context_management: [{type: "compaction", compact_threshold}]`), explicite
  (`{"type": "compaction_trigger"}`) ou autonome (`POST /v1/responses/compact`, qui rejette
  `configuration_update` et dont on n'élague pas la sortie) ; l'item est chiffré et opaque. Cache
  explicite (GPT-5.6 et suivants seulement ; avant, `prompt_cache_retention`) :
  `prompt_cache_options.mode`, `prompt_cache_breakpoint` (objet `{"mode": "explicit"}` posé sur un
  bloc `input_text`, `input_image` ou `input_file`, ou dans le tableau `output` d'un
  `function_call_output`; 4 écritures au plus), TTL 12 h, `prewarm`, diagnostic
  `comparison_response_id`. `/responses/compact` n'accepte que le TTL `30m`. Usage :
  `cache_write_tokens` et `ttl_12h_tokens` (écriture 1,25× en 30 min, 2,5× en 12 h ; `cached_tokens`
  ne compte pas les écritures). La réponse liste ce que l'API a retiré de l'entrée dans
  `input_transformations` (`prefix_mismatch`, `model_mismatch`, `organization_mismatch`,
  `end_user_mismatch`, `turn_boundary`). L'effort, le schéma et les outils changent par
  `configuration_update` (GPT-6 et suivants) et `additional_tools`, sans toucher au préfixe.
- **Gemini :** cache implicite seul sur Gemini 4, pas d'explicite. Plancher d'entrée : 4 096 tokens
  (3.x et 4), 2 048 (2.5) ; en dessous, rien n'est mis en cache. Sur Gemini 4, un tour n'est mis en
  cache que s'il ajoute au moins 2 050 tokens ; sinon les 2 050 derniers de la fenêtre finale
  retraitée sont retraités à plein prix. Le cache explicite (bêta, Gemini 3 et 2.5) facture un
  stockage à l'heure.
- **Références :** Claude Code compacte à l'inactivité quand le contexte dépasse 200 000 tokens et
  juste avant l'expiration du cache 1 h (2.1.299), garde les gros résultats sur disque (50 000
  caractères) et échelonne les frères d'un fan-out ; Codex expose `tool_output_token_limit` et
  `model_auto_compact_token_limit`. Manus : le taux de hit est la métrique n°1 (écart de 10× de
  coût) ; ajout seul, restaurable toujours. Anthropic : le context rot rend la compaction utile
  même quand le cache coûterait moins cher de ne rien faire.

**Écarts du socle #59 avec ces faits** :

1. 0007 dit que la fenêtre 1 M demande un en-tête et plafonne la compaction à 200 000 : c'est faux,
   sauf aux deux paliers ci-dessus. `ContextWindow::new` (`tmrw-context/src/window.rs`) code ce
   plafond en constante.
2. 0007 ne connaît qu'une lecture à 0,1×.
3. **Le masquage client et `kept_tail` cassent le contrôle de préfixe** sur les cinq familles à
   réflexion préservée : chaque tour suivant un masquage envoie des blocs signés sur un préfixe qui a
   changé (400 ou blocs périmés). Le code n'a ni `prefix_mismatch_behavior` ni règle par modèle.
4. Aucune fonction serveur n'est utilisée.
5. OpenAI : seul `prompt_cache_key` est prévu. Masquer ou raccourcir y coûte la réflexion.
6. Gemini : `docs/internal/parity.md` prévoit un cache explicite qui n'existe pas sur Gemini 4.

## Decision

### Principes figés

Ces règles ne se règlent pas.

- **Le journal reste la vérité, l'historique reste en ajout seul.** Toute réécriture de ce que le
  modèle voit est une édition journalisée, rejouée à l'identique à la reprise (0007, 0015).
- **Le modèle de coût décide, les seuils protègent.** Chaque intervention (effacement, compaction,
  passage de relais, maintien au chaud, changement de TTL) est décidée en comparant son coût aux
  lectures qu'elle économise sur les tours restants. Les seuils (zone de qualité, plafond dur) ne
  servent que de garde-fous.
- **Règle de réécriture par modèle** (section suivante) : une édition client n'est jamais émise là où
  elle casse la réflexion ou le raisonnement.
- **Toute décision est journalisée avec son calcul** (entrées, options comparées, choix), et le banc
  la mesure.
- **Les sorties d'outils sont bornées à l'entrée**, pas masquées après coup.
- **Aucun historique n'est perdu :** un nouveau chapitre ou une compaction laissent l'ancien texte au
  journal, relisible par un outil.
- **Le préfixe partagé (outils, noyau, famille) n'est jamais touché** et son TTL est 1 h (0007, 0015).
- **Le calcul d'une décision est en temps constant par tour** : il ne parcourt pas l'historique
  (garde `bench/perf.sh`).

### Règle de réécriture par modèle

Le profil de modèle (ADR 0016) porte une `RewritePolicy`, et le noyau ne nomme jamais un provider.

| Famille | Édition client (masquage, `kept_tail`) | Effacement | Compaction |
|---|---|---|---|
| Anthropic, réflexion préservée (Fable/Mythos 5.x, Opus 5.5, Sonnet 5.5, Haiku 5.5) | **interdite** | édition serveur `clear_tool_uses` / `clear_thinking` | serveur (seuil, à la demande, arrière-plan) ; repli client **sans tour gardé** |
| Anthropic, sans réflexion préservée (Opus 4.x, Sonnet 5, autres) | permise, décidée par le coût | serveur si disponible, sinon client | serveur ou client, `kept_tail` permis |
| OpenAI | **interdite** (le raisonnement serait retiré) | aucun | compaction OpenAI seule (`compaction_trigger`, `/responses/compact`) |
| Gemini | permise, décidée par le coût | client | client |
| Endpoint compatible | permise, décidée par le coût | client | client |

Sur la réflexion préservée, trois règles complètent le tableau :

1. **Aucune réécriture dans le tour en cours** : les blocs de réflexion d'une boucle d'outils sont
   renvoyés tels quels.
2. **Aucun tour gardé** à la compaction client (`kept = 0`), y compris sur `Command::Compact` : la
   conversation reprend sur le contexte projet et le résumé, sans bloc signé à contrôler. Le résumeur
   rejoue l'historique à l'identique puis ajoute un message : c'est un ajout, il passe le contrôle.
3. **Filet de sécurité** : chaque requête de ces modèles dont la réflexion est active porte
   `thinking.block_binding.prefix_mismatch_behavior: "drop_block"`, avec l'en-tête bêta
   `thinking-binding-controls-2026-08-01` (#115). Sans réflexion, le champ est omis. Il transforme une
   divergence imprévue (reprise d'une ancienne session, changement de compte) en coût, jamais en 400.
   Le signal `input_transformations` de la réponse dit qu'un bloc a été écarté : chaque occurrence est
   journalisée comme un miss de cause `prefix_mismatch` ; la cible du banc est zéro.

**Ce qui change dans le socle #59, et à quel lot :**

- `ContextEdit::Mask` n'est plus émis que si la `RewritePolicy` le permet et que le modèle de coût le
  décide (lot 1 pour l'interdiction, lot 4 pour la décision). Les `Mask` déjà au journal se rejouent
  tels quels à la reprise (reprise exacte), sous `drop_block` ; pas de migration.
- `History::kept_tail` renvoie 0 sur réflexion préservée et sur OpenAI (lot 1).
- `ContextWindow::new` perd la constante `PRICE_TIER` et lit la fenêtre, les paliers et le plafond dur
  du profil de modèle (lot 1).
- Le résumeur client garde le même modèle, système, outils, effort et clé de cache (c'est déjà le
  cas). Il est conservé comme repli ; sur Anthropic il passe après la compaction serveur (lot 5).
- Les sorties d'outils bornées à l'entrée remplacent le masquage comme mécanisme principal (lot 2) ;
  le masquage ne survit que comme repli décidé par le coût, où la règle l'autorise.
- Un simulateur de fournisseur à cache (lot 1) reproduit TTL, correspondance de préfixe et contrôle de
  réflexion, pour que ces règles se testent sans API.

### Modèle de coût

**Unité.** Le prix d'entrée de base du modèle vaut 1 ; les grandeurs s'expriment en tokens
équivalents. La conversion en monnaie suit l'ADR 0014 (dollars sur clé API ; sur abonnement, coût
pondéré par l'occupation des fenêtres de 5 h et 7 j). Le modèle de coût et le routeur partagent donc
la même monnaie.

**Grandeurs.**

| Symbole | Sens | Source |
|---|---|---|
| `P` | tokens du préfixe envoyé | dernier usage mesuré, plus l'estimation de ce qui s'est ajouté |
| `T` | tokens situés après le point de réécriture (la queue) | historique |
| `X` | tokens retirés | l'intervention |
| `S` | tokens du résumé ou du nouveau préfixe | estimation, puis mesure |
| `r`, `W` | lecture, écriture (selon le TTL de l'entrée) | table de prix du profil |
| `o` | prix de sortie / prix d'entrée | table de prix du profil |
| `N̂` | tours restants estimés | voir ci-dessous |
| `τ` | durée de vie restante de l'entrée | horloge de cache de la session |
| `q` | terme de qualité (context rot) | voir ci-dessous |

**Formules.**

- Tour chaud : `r·P` + tokens nouveaux × `W` + sortie × `o`. Tour froid : `W·P` au lieu de `r·P`, soit un
  surcoût de `(W − r)·P`.
- **Effacer `X` tokens avant une queue `T`, à chaud** : surcoût immédiat `(W − r)·T` (la queue est
  réécrite au lieu d'être lue), gain `r·X` par tour. Rentable après
  `N* = (W − r)·T / (r·X) ≈ W·T / (r·X)` tours. L'implémentation garde `(W − r)`.
- **À froid** : le surcoût est nul, car la réécriture est due de toute façon, et le gain est immédiat
  (`W·X` de moins à écrire) puis `r·X` par tour. **À froid, on nettoie toujours d'abord** quand la
  règle de réécriture le permet.
- **Compaction à chaud** : coût `r·P` (lecture du préfixe chaud) + `o·S` (le résumé) + `W·S'` (écriture
  du nouveau préfixe, `S'` = résumé + contexte projet + faits épinglés) ; gain `r·(P − S')` par tour.
- **Compaction à froid** : `P` (lecture au prix de base, sans écriture) + `o·S` + `W·S'`.
- **Décision** pour une action `a` : `net(a) = Σ_{i=1..N̂} gain_i(a) + q(a) − coût_immédiat(a)`. On agit
  quand `net(a) > 0` avec une marge `σ` sur le coût (défaut 1,25) et que `a` est la meilleure des
  options comparées, « ne rien faire » comprise. Une action qui libère moins de `X_min = (W − r)·T /
  (r·N̂)` tokens n'est pas tentée : c'est la valeur transmise à `clear_at_least` côté Anthropic.

**Tours restants `N̂`.** Un quantile prudent (médian) des tours restants observés pour le même type de
tâche, appris du journal (même estimation bayésienne par cellule que le coût espéré de l'ADR 0014). En
headless avec `--max-turns`, c'est ce qu'il reste. Sans donnée, 8. Les forks attendus comptent comme
des lectures supplémentaires.

**Qualité.** `q` est nul sous la zone de qualité `P_q` du modèle, puis vaut `κ·r·X` par tour au-delà :
le gain de l'effacement double (`κ = 1`) quand le contexte dépasse la zone où le modèle se dégrade.
`P_q` démarre à 200 000 tokens (100 000 sur Haiku 5.5, 200 000 sur Gemini 3.1 Pro, mais jamais
au-dessus des paliers tarifaires) et se calibre au banc. Ce n'est pas un seuil de déclenchement :
c'est un terme du calcul.

**Garde-fous.** Le plafond dur, à 90 % de la fenêtre moins `max_tokens`, force une compaction quel que
soit le calcul : sans elle la requête échoue. `/autocompact off` désactive les interventions
automatiques du modèle de coût mais pas le plafond dur ; `/autocompact <tokens>` déplace `P_q`.

**Compteur.** Le rapport octets par token se calibre sur l'usage observé de la session (moyenne
mobile), au lieu de la constante 4 de #59 : les modèles 4.7+ comptent environ 30 % de plus.
`count_tokens` n'est pas appelé par défaut (il refuse les outils serveur et MCP).

**Exemples chiffrés** (hypothèses `o = 5` sur Sonnet 5.5 : le prix de sortie vient de la table de prix) :

| Cas | Calcul | Résultat |
|---|---|---|
| Effacer `X = 60k` avant `T = 20k`, `r = 0,1` / `0,05` / `0,025` | `W·T / (r·X)` | ≈ 4 / ≈ 8 / ≈ 17 tours |
| Compaction chaude, `P = 200k`, `S' = 8k` | `10k + 40k + 10k = 60k` ; gain `9,6k` par tour | rentable après ≈ 6 tours |
| Compaction froide, même cas | `200k + 40k + 10k = 250k` contre `W·200k = 250k` à continuer | à parité, puis `9,6k` gagnés par tour |
| Compaction froide, `P = 100k` | `150k` contre `125k` ; gain `4,6k` par tour | ≈ 5 tours |
| Maintien au chaud, `P = 150k` | `r·P = 7,5k` contre `(W − r)·P = 180k` | rentable si `p(retour) > 4 %` |

Plus `r` est bas, moins l'effacement est rentable, puisque lire coûte peu : sur Fable la compaction sert
la qualité et la fenêtre plus que le coût.

**Prix.** La table de prix est une donnée versionnée du binaire (profil de modèle, ADR 0016), datée,
surchargeable par `tmrw.jsonc`. Les décisions tiennent à ±20 % d'erreur sur un prix : le banc le vérifie.
Un modèle inconnu reçoit `r = W = 1`, et le calcul se réduit alors aux garde-fous.

### Sorties d'outils bornées dès l'entrée

- **Budget unique par résultat.** Au-delà du budget, le modèle reçoit un **aperçu** (tête et queue) et un
  **renvoi** (`output:<id>`), et la sortie complète va au journal. Valeurs par défaut : les plafonds de
  0007 (Bash 30 000 caractères, Read 25 000 tokens, MCP 25 000 tokens), aperçu de 2 000 caractères. Le
  budget se resserre quand `P` dépasse `P_q` (plancher 2 000 tokens), parce qu'un token qui entre coûte
  `W + N̂·r`.
- **Le message du journal est la forme bornée.** La sortie complète est stockée à part (table
  `tool_outputs`, ajout seul, schéma 5), adressée par identifiant. L'historique reste donc en ajout
  seul et la reprise exacte ne demande aucune édition. C'est le contraire du masquage a posteriori de
  #59, où le message complet reste au journal et une édition le remplace.
- **Relisible par outil :** `Read` et `Grep` acceptent `output:<id>` (avec `offset`, `limit`, motif) et
  lisent le journal. Aucun nouvel outil dans le noyau (l'ordre des outils est figé), aucun fichier à
  nettoyer, aucune règle de politique à ouvrir (la sortie est celle de la session).
- **Reste inchangé :** ANSI et barres de progression retirés, relecture d'un fichier inchangé en une
  ligne, diff pour un fichier modifié, erreurs courtes (0007).
- **Chaque résultat texte de 1 Kio ou plus** porte son identifiant dans l'aperçu ou sa ligne d'en-tête,
  pour qu'un effacement serveur ne le rende pas irrécupérable : l'appel, lui, est conservé
  (`clear_tool_inputs: false`).

### Nettoyage à froid

Quand l'horloge de cache donne `τ = 0` (expiration, changement de compte, première requête d'une
reprise), la réécriture est gratuite. Avant d'envoyer le premier message de la session réveillée, le
moteur applique, selon la règle de réécriture :

1. l'effacement des vieux résultats d'outils (`X` quelconque, sans `clear_at_least`) ;
2. l'effacement de la réflexion ancienne où la règle le permet ;
3. la compaction à froid si le calcul la préfère à « continuer » (parité dès `P ≈ 200k`, exemple
   ci-dessus), ou si `P > P_q`.

En interactif, une compaction à froid fait attendre l'utilisateur : elle n'est choisie que si `P > P_q`
ou si le calcul la préfère de plus de `λ` (poids de latence, par défaut 20 % du coût de continuer). En
headless et sans surveillance, le coût seul décide. Sur Anthropic à réflexion préservée, le nettoyage à
froid passe par le serveur comme le reste (le client ne réécrit pas).

### Passage de relais anticipé

Pendant l'inactivité, juste avant l'expiration du TTL, un résumé de relais est préparé en lisant le
préfixe chaud (coût de lecture). Au retour, le modèle de coût choisit entre continuer et ouvrir un
nouveau chapitre.

**Machine d'états** (par session humaine ; désactivée pour les sous-agents et le headless, qui n'attendent
pas, et quand le TTL est inconnu, comme sur Gemini) :

```
                  fin de tour
   Actif ────────────────────────► Chaud(τ = TTL)
     ▲                                │
     │ prompt                         │ τ ≤ marge : décision D1
     │ (normal)                       ▼
     ├────────────────── {Laisser | Maintenir (ping) | Préparer}
     │                       │            │             │
     │                       │            │ ping        │ résumé en cours
     │                       │            └──► Chaud    ▼
     │                       │ τ = 0              Préparation ── prompt ──► Actif (résumé jeté)
     │                       ▼                         │ résumé reçu
     │                     Froid                       ▼
     │                       │               Prêt(τ = TTL, relu du cache)
     │                       │                 │ prompt avant τ = 0 : Actif (résumé jeté)
     │                       │                 │ τ = 0
     │                       ▼                 ▼
     │          prompt : décision D2 ◄──── Froid(avec résumé prêt)
     │                       │
     └── Continuer (nettoyé) ┤
                             ├── Relais (chapitre, résumé prêt)
                             └── Compacter à froid
```

- **D1 (à `τ ≤ marge`).** Options : laisser expirer, maintenir (ping), préparer. Coûts espérés, avec `p`
  la probabilité de retour **après** l'expiration (la loi des écarts est apprise du journal, par
  contexte : après un message de l'utilisateur, après un outil long) :
  - laisser : `p · C_froid`, où `C_froid` est le meilleur coût de D2 sans résumé ;
  - préparer : `r·P + o·S + p · C_relais`, où `C_relais = W·S'` ;
  - maintenir : `r·P` par créneau, tant que `hasard(retour) · (W − r)·P > r·P`.

  Préparer renouvelle aussi le TTL du préfixe (la lecture le rafraîchit) : c'est un ping qui achète
  l'option du relais. Un résumé prêt reste valable tant que l'historique n'a pas changé : les
  expirations suivantes n'en préparent pas un autre, elles décident seulement entre laisser et maintenir.
- **Retour avant expiration** (`Chaud`, `Préparation`, `Prêt`) : on continue normalement, le résumé est
  jeté (il manquerait le nouveau tour), son coût perdu est compté dans la télémétrie.
- **D2 (retour après expiration).** Options : continuer après nettoyage, relais (si un résumé est
  prêt), compacter à froid. Coût de chaque option sur `N̂` tours : `C_continuer = W·P_nettoyé +
  N̂·r·P_nettoyé` ; `C_relais = W·S' + N̂·r·S' + perte_qualité + p_full·W·P_nettoyé`, où `p_full` est la
  fréquence observée du recours. Une petite session (`P_nettoyé` proche de `S'`) donne
  « continuer telle quelle » sans règle spéciale : la formule le dit.
- **Un chapitre est une édition de compaction journalisée** (`ContextEdit::Chapter`, avec le résumé,
  `S'`, le déclencheur `relais`, les coûts calculés). Le prompt de l'utilisateur part dans le nouveau
  chapitre de la même session. L'interface affiche un séparateur « Repris depuis le résumé ». Le
  résumé annonce comment relire l'ancien chapitre : `Read`/`Grep` acceptent `chapter:<n>`, qui lit le
  journal. `-c` reprend la session à son dernier chapitre, par rejeu des éditions.
- **Recours.** Une touche (`ctrl+f`, paramétrable) ou `/full` renvoie **le même prompt avec
  l'historique complet** en payant la réécriture. C'est l'édition `ChapterAbandon` : les messages du
  tour abandonné restent au journal et sortent de la projection, qui revient au contexte nettoyé de
  D2. Disponible pendant le premier tour du chapitre et jusqu'au prompt suivant. Les outils déjà
  exécutés ne sont pas annulés (comme un Esc) : le prompt renvoyé porte un message système qui les
  liste, pour que le modèle ne les refasse pas aveuglément.
- **Garde-fous.** Le relais ne se prépare que si la session est au repos (aucun sous-agent, tâche de fond ou
  outil en cours) ; au plus `max_prepare` préparations par période d'inactivité ; une préparation en cours
  s'annule dès qu'un prompt arrive.
- **Mise en œuvre du résumé.** Par ordre de préférence : compaction serveur à la demande ou en
  arrière-plan (Anthropic, `compact-2026-09-04`) ; `/responses/compact` (OpenAI, résumé opaque : le
  séparateur annonce un résumé non affichable) ; résumé client à cache chaud (socle #59), sans tour gardé
  sur réflexion préservée.

### TTL adaptatif et maintien au chaud

- **TTL.** L'entrée qui porte le dernier point d'arrêt reçoit le TTL long quand
  `π · (W_court − r) · P > (W_long − W_court) · ΔP`, où `π` est la probabilité que l'écart avant le
  prochain tour tombe entre le TTL court et le TTL long (loi des écarts de la session, a priori de 0,3),
  `ΔP` les tokens que ce tour écrit. Comme `ΔP ≪ P`, une attente plausible suffit à justifier 1 h ; un
  enchaînement rapide de tours reste en 5 min. Le préfixe partagé et le contexte projet sont toujours
  en TTL long : l'écriture est amortie sur toute la flotte.
  - **Passage du court au long** (banc du 2026-12-01, Sonnet 5.5) : un point d'arrêt 1 h ne lit pas une
    entrée 5 min (27 passages sur 27 en miss), un point 5 min lit une entrée 1 h (6 sur 6). Passer en
    long réécrit donc une fois, au prix long, les `U` tokens écrits en court depuis la dernière entrée
    longue, alors que le gain revient à chaque attente. La règle devient
    `π · n · (W_court − r) · (P − F) > (W_long − W_court) · ΔP + (W_long − r) · U`, où `n` est le nombre
    de tours restants (`horizon_turns`, 8 par défaut) et `F` le contexte figé, déjà en 1 h, qui ne
    compte ni dans le gain ni dans `U`.
  - **Sans personne qui attend** (`tmrw -p`, sous-agent) : aucun tour ne revient après l'attente d'une
    personne. Une attente reste probable tant qu'un sous-agent ou une commande de la session tourne en
    arrière-plan : on compte alors `π` une fois (`n = 1`). Sinon `π` est nul et la fin reste en 5 min.
    Le préfixe et le contexte figé gardent 1 h.
- **Maintien.** Un ping est un appel de lecture à `max_tokens` minimal sur le préfixe, qui rafraîchit
  l'entrée. Il se fait si `p(retour dans le créneau) · (W − r)·P > r·P`, c'est-à-dire, pour
  `r = 0,05`, une probabilité de retour de 4 % : le seuil tombe à 2 % sur Fable (`r = 0,025`) et monte à
  9 % à `r = 0,1`. Au plus `max_pings` (défaut 3) d'affilée ; au-delà, le relais ou l'expiration
  gagnent. Sur un TTL de 5 min, douze pings par heure coûtent `0,6·P` à `r = 0,05`, contre `0,75·P` de prime pour
  une entrée 1 h : sur une longue attente le TTL 1 h est préférable (il ne coûte rien de plus si l'on ne
  revient pas), et la formule du TTL le choisit avant que `max_pings` ne joue.
- **Sans TTL connu** (Gemini implicite, endpoint sans cache) : ni ping, ni relais, ni choix de TTL.

### Règles par provider

**Anthropic.**
- **Fonctions serveur d'abord, repli maison ensuite.** À chaque requête, le client décide
  (`clear_tool_uses` : `trigger` posé au niveau courant quand le calcul dit « agir », hors d'atteinte sinon ;
  `clear_at_least = X_min` ; `keep` 3 ; `exclude_tools` pour `TodoWrite` et `AskUserQuestion` ;
  `clear_tool_inputs: false`). `clear_thinking` efface la réflexion ancienne selon le même calcul.
  La compaction serveur par seuil (`compact_20260112`) est posée au plafond dur, comme filet pour un
  long tour autonome ; le modèle de coût déclenche les autres à la demande.
- **Détection de capacité.** L'accès aux en-têtes bêta n'est pas garanti sur toutes les voies (compte
  d'abonnement par OAuth, passerelle). Un refus (400 sur l'en-tête) est mémorisé par compte, et le
  moteur retombe sur le repli : aucune édition sur réflexion préservée, des sorties bornées, une compaction
  client sans tour gardé.
- **Disposition des 4 points d'arrêt** (ADR 0015) : 1) fin du préfixe partagé (outils, noyau, famille), TTL
  1 h ; 2) fin du contexte projet figé (CLAUDE.md, AGENTS.md, index mémoire), TTL 1 h ; 3) fin du tour
  précédent (ou fin du résumé d'un chapitre juste après une compaction) ; 4) fin du contexte courant.
  Les deux derniers suivent la règle du TTL, après les entrées 1 h. Le point 3 évite la limite de recherche
  arrière de 20 blocs quand un tour ajoute beaucoup de blocs en parallèle. Le mode « automatic caching »
  n'est pas utilisé : il masque la disposition.
- **Messages système en cours de conversation** : rappels, effort et consignes de pas (0015, 0014) passent
  par `role: system` avec `clear_at` ; Sonnet 5 et les modèles sans support gardent le repli de 0015
  (message utilisateur balisé). Après une compaction ou un chapitre, les messages encore actifs (mode
  plan, unattended) sont réémis : ils seraient perdus dans la plage résumée.
- **Outils inline** (`tool_addition`, `tool_removal`) pour ajouter un outil différé sans toucher au
  préfixe.
- **Mémoire :** l'outil `memory_20250818` n'est pas adopté (voir « Faits épinglés »).

**OpenAI.**
- **Jamais de réécriture :** pas de masquage ni d'effacement client, pas de `kept_tail`. Seules les
  sorties bornées à l'entrée et la compaction OpenAI changent ce qui est envoyé. Une compaction hors
  OpenAI (résumé maison) est interdite : elle retirerait le raisonnement.
- **Compaction :** serveur par seuil posé par le modèle de coût, `compaction_trigger` explicite pour
  les chapitres et la reprise de relais, `/responses/compact` pour la préparation anticipée. Les
  sorties de `/compact` ne sont pas élaguées.
- **Cache :** `prompt_cache_options.mode: explicit` avec `prompt_cache_breakpoint` (objet, sur le
  dernier bloc de la conversation ; 4 écritures au plus), TTL 12 h quand la formule du TTL le
  justifie (écriture 2,5×), `prewarm` avant un fan-out et à la reprise d'une session froide,
  `prompt_cache_key` par préfixe de projet, `comparison_response_id` et `input_transformations` pour
  la cause des miss. Avant GPT-5.6 : `prompt_cache_retention` (`24h`), sans breakpoint.
- **Changements d'effort, de schéma ou d'outils :** `configuration_update` (GPT-6 et suivants ; retiré
  avant `/responses/compact` et réémis après, le serveur en écrit un après une compaction par seuil) et
  `additional_tools`, jamais une réécriture du préfixe.
- **`previous_response_id` :** autorisé comme optimisation de transport seulement quand la politique
  (ADR 0010) accepte l'état côté serveur. Le journal reste la source de vérité et le repli est le
  rejeu complet. Il ne change pas le taux de cache, il épargne des octets : le lot 6 ne l'adopte que si
  le banc le mesure sans régression.

**Gemini.**
- **Cache implicite seul.** Pas de cache explicite (absent de Gemini 4, stockage facturé à l'heure sur
  3 et 2.5) : on retire de `parity.md` la ligne qui le prévoit au lot 6, pas ici.
- **Prix :** `W = 1`, `r ≈ 0,1`, palier doublé de Gemini 3.1 Pro au-delà de 200 000 (compté dans `r`
  et `P_q`). Sous le plancher d'entrée (4 096 tokens sur 3.x et 4, 2 048 sur 2.5), aucun cache : `r = 1`,
  et la télémétrie note le miss `below_minimum` (`Capabilities::min_cacheable`).
- **Gemini 4, tours courts :** un tour qui ajoute moins de 2 050 tokens fait retraiter les 2 050 derniers
  (fenêtre finale retraitée, distincte du plancher d'entrée) à plein prix. Le modèle de coût ajoute ce surcoût aux tours courts ; il ne regroupe pas d'appels (le
  modèle attend les résultats).
- **Aucun TTL connu :** ni ping, ni relais, ni choix de TTL. L'effacement et la compaction restent
  décidés par le coût, avec `W = 1`.

**Endpoint compatible, modèle local.** `r = W = 1` : seuls la zone de qualité et le plafond dur agissent.

### Faits épinglés

Des faits survivent aux compactions et aux chapitres, **sans dépendre du résumeur** : leur extraction est
déterministe, depuis les événements du journal.

- **Fichiers touchés** (chemin et nature : lu, modifié, créé, supprimé), **état du todo**, **décisions**
  (réponses à `AskUserQuestion`, `/pin <texte>` de l'utilisateur, décisions marquées par le modèle dans
  `TodoWrite`), **consignes système actives** (réémises telles quelles).
- Ils sont rendus par un bloc court, déterministe, à la suite du résumé, d'au plus 2 000 tokens (le plus
  récent d'abord). Les fichiers n'y figurent que par leur chemin : le modèle relit à la demande (juste à
  temps, restaurable).
- Skills actifs réinjectés après une compaction : 5 000 tokens chacun et 25 000 au total, comme Claude
  Code. Le contexte projet reste en tête, intact (0015).

### Télémétrie

- **`/context`** affiche la répartition (système, outils, contexte projet, skills, messages, sorties
  d'outils, réflexion, faits épinglés), le taux de cache de la session et du dernier tour, le nombre de
  tours depuis la dernière intervention, `τ`, le coût évité (calculé : lectures à `r` plutôt qu'à 1,
  moins les écritures, comparées au même parcours sans cache ni intervention) et les trois dernières
  décisions avec leurs calculs.
- **Journal :** `Event::CacheTurn { read, write, input, hit_rate, miss_cause }` à chaque tour, et
  `Event::ContextDecision { action, options: [{action, coût}], entrées, choix }` pour chaque décision
  (table `context_decisions`, ajout seul).
- **Causes de miss :** `ttl_expired`, `tools_changed`, `system_changed`, `messages_changed`,
  `effort_changed`, `images_changed`, `tool_choice_changed`, `below_minimum`, `lookback_exceeded`,
  `account_switched`, `prefix_mismatch`, `own_edit(<id de décision>)`, `unknown`. Le client la déduit en
  comparant l'empreinte de chaque segment du préfixe d'une requête à l'autre, et confirme avec ce que
  le provider donne (OpenAI : `comparison_response_id` ; Anthropic : `usage.iterations`).
- **Banc :** `tmrw bench` rapporte par tâche le taux de cache par tour, le coût (en dollars et en
  tokens équivalents), la répartition des causes de miss et le nombre d'interventions de chaque type.
  Il compare à la base de la version précédente (ADR 0013).

### Sous-agents et ADR 0015

- **Forks :** un sous-agent forké hérite du préfixe du parent (système, outils, historique jusqu'au
  point de fork) et en lit l'entrée de cache ; un sous-agent neuf ne partage que le préfixe partagé et
  le contexte projet (points d'arrêt 1 et 2). Un fork part **avant** toute intervention qui réécrit le
  préfixe du parent, et le coût d'une intervention compte les forks attendus comme des lectures en
  plus.
- **Échelonnement :** si l'entrée du point de fork n'est plus chaude (`τ ≤ marge`), le premier frère part
  seul et son propre premier appel écrit l'entrée ; les autres attendent le premier événement de sa réponse
  (`message_start` chez Anthropic, qui porte l'usage : l'entrée est écrite à ce moment), sinon chacun paie
  `W·P`. Si elle est chaude, les frères partent ensemble. Le délai maximal est un réglage
  (`fork.stagger_ms`). Amendement du lot 7 : la version d'origine prévoyait une requête de réchauffage
  dédiée (un token de sortie, `prewarm` chez OpenAI). Elle est écartée : elle écrit l'entrée une fois, comme
  le premier appel, mais coûte en plus `r·P`, une sortie et un aller-retour à chaque lancement, y compris
  pour un sous-agent lancé seul, qui n'a pas de frère à servir.
- **0015 :** le contexte projet reste un message figé par session sous un point d'arrêt 1 h ; une
  compaction ou un chapitre le garde en tête, intact. Les rappels restent en messages système de fin de
  contexte ; changer l'effort par message (routeur, 0014) garde le préfixe et n'est donc jamais une cause
  de miss. Une bascule de compte invalide le cache (isolé par workspace) : le moteur met `τ = 0` et
  applique le nettoyage à froid.

### Ce qui est paramétrable

Réglages du futur schéma `tmrw.jsonc` (noms provisoires, tous avec une valeur par défaut) :

```jsonc
"context": {
  "engine": "cost",                 // "cost" | "threshold" (repli de debug)
  "autocompact": true,              // true | false | nombre de tokens (déplace P_q)
  "quality_tokens": null,           // surcharge de P_q par modèle
  "hard_percent": 90,               // plafond dur, % de la fenêtre
  "margin": 1.25,                   // σ
  "quality_weight": 1.0,            // κ
  "horizon_turns": "auto",          // N̂ : "auto" ou un nombre
  "tool_output": { "budget_tokens": null, "preview_chars": 2000, "per_tool": {} },
  "cold_cleanup": true,
  "latency_weight": 0.2,            // λ
  "relay": { "enabled": true, "margin_seconds": 90, "max_prepare": 2, "full_key": "ctrl+f" },
  "keepalive": { "enabled": true, "max_pings": 3 },
  "ttl": "auto",                    // "auto" | "short" | "long"
  "server_features": "auto",        // "auto" | "off", ou par fonction
  "pinned": { "budget_tokens": 2000 },
  "reinject": { "skill_tokens": 5000, "skills_total": 25000 },
  "fork": { "stagger_ms": 2000 },
  "prices": {}                      // surcharge de la table par modèle
}
```

Le reste est figé : les principes, la règle de réécriture par modèle (elle suit la sémantique du provider,
pas une préférence), la forme des formules, l'ordre des points d'arrêt et les invariants de la machine
d'états (le relais n'est jamais préparé pendant un tour ; le prompt part toujours, jamais bloqué par
un résumé ; un chapitre laisse l'historique au journal).

### Conception (ADR 0017)

- **`ModelProfile`** (ADR 0016) gagne `Prices`, `CacheModel` (`Explicit { ttls, breakpoints }`,
  `Implicit { min_turn }`, `None`), `RewritePolicy` et `Window`. Le noyau lit ces valeurs sans nommer un
  provider.
- **`CostModel`** est une valeur pure : `decide(&CostInputs) -> Decision` (action, options comparées,
  calcul). Elle ne touche ni le journal ni le réseau, donc elle se teste en table.
- **`ContextOps`** est le trait d'extension des fonctions serveur (`clear`, `compact`, `prewarm`,
  `capabilities`), implémenté par chaque adaptateur. Un adaptateur sans fonction implémente
  `capabilities() = none` et reçoit le repli maison : l'ajouter ne modifie pas le code partagé.
- **`CacheClock`** (par compte et préfixe) suit `τ` et la loi des écarts ; **`RelayPlanner`** porte la
  machine d'états et ne parle qu'à `CostModel` et `ContextOps`.
- **`ContextEdit`** reste un enum fermé et gagne `Chapter`, `ChapterAbandon` et `ServerEdit`
  (enregistrement de ce que l'API a appliqué, sans rejeu côté client : la requête suivante renvoie la
  même configuration).

## Alternatives considered

- **Seuils fixes (0007 + #59) :** simples, prévisibles. Contre : ils ignorent le prix de chaque modèle et
  l'état du cache, et le masquage casse la réflexion préservée.
- **Garder le masquage client et compenser par `drop_block` :** aucune édition serveur à écrire. Contre :
  chaque masquage coûte un bloc de réflexion perdu, donc de la qualité ; `drop_block` est un filet, pas
  un mécanisme.
- **Édition serveur seule, sans repli client :** moins de code. Contre : la disponibilité n'est pas garantie
  sur toutes les voies (OAuth, passerelles) et OpenAI n'en a pas d'équivalent.
- **Toujours compacter à l'inactivité (Claude Code) :** simple. Contre : sur une petite session ou un
  retour rapide, le résumé est un coût perdu ; le modèle de coût décide au cas par cas.
- **Pings périodiques systématiques :** gardent le cache, mais le TTL 1 h est souvent moins cher ; le ping
  n'est qu'une option de D1.
- **Fichiers sur disque pour les gros résultats (Claude Code) :** relisibles par `Read`. Contre : un
  second lieu de vérité à nettoyer, et une règle de politique à ouvrir. Le journal suffit.
- **Un outil mémoire côté modèle (`memory_20250818`) :** persistant. Contre : il dépend du modèle pour
  décider quoi garder ; les faits épinglés viennent du journal, sans lui.
- **Cache explicite Gemini (3 et 2.5) :** possible. Contre : bêta, stockage facturé à l'heure, absent de
  Gemini 4.
- **Calibrer `P_q` à la main :** rapide. Contre : le context rot dépend du modèle ; le banc mesure.

## Consequences

- Le masquage cesse d'être le mécanisme principal. Entre les lots 1 et 5, les modèles à réflexion
  préservée n'ont ni masquage ni effacement serveur : les sorties bornées (lot 2) et la compaction sans
  tour gardé portent seules la croissance du contexte. Le banc surveille ce creux.
- Le journal gagne deux tables (`tool_outputs`, `context_decisions`) et trois variantes d'édition ;
  chaque lot qui touche le schéma le monte d'une version.
- Chaque décision est auditable : le coût d'une intervention, ce qu'elle a gagné et ce qu'un relais
  inutile a coûté se lisent dans `/context` et au banc.
- Un relais préparé pour rien coûte `r·P + o·S`. Le modèle de coût l'accepte quand `p` le justifie, et
  la télémétrie compte les relais perdus : si leur taux dépasse ce que le modèle prévoyait, la loi des
  écarts est à revoir.
- La table de prix devient une donnée à tenir à jour à chaque sortie de modèle, avec la table par modèle
  de 0015.
- Le noyau reste indépendant du provider : une règle de réécriture se lit dans un profil, jamais dans un
  `match` sur un nom.
- Le banc de perf (`bench/perf.sh`) garde la boucle chaude : le calcul d'une décision est en temps
  constant par tour, et un lot qui change les chiffres refait la base.
- Le banc de charge ne refuse plus une session qui masque ou compacte (décision L6-1) : la cible de
  mémoire à 10 000 tours porte sur la vue projetée plus ce qui reste après compaction, mesurée une fois
  la mémoire libérée rendue au système.

## Questions ouvertes

1. **Édition serveur sur requêtes successives.** Le client garde l'historique complet et renvoie la
   même configuration ; il reste à vérifier que l'API réapplique le même effacement (préfixe stable
   d'un tour à l'autre), et qu'elle est offerte aux comptes OAuth d'abonnement. Test du lot 5 : le
   taux de cache du tour suivant une édition.
2. **`prefix_mismatch_behavior` : tranchée (#115).** Le champ est `thinking.block_binding.prefix_mismatch_behavior`,
   avec l'en-tête bêta `thinking-binding-controls-2026-08-01`, envoyé seulement si la réflexion est
   active ; la réponse signale l'écart par `input_transformations`.
3. **Durée de vie des items de compaction OpenAI** et reprise (`-c`) d'un chapitre opaque (lot 6).
   Les items sont gardés au journal et rejoués tels quels à la reprise ; leur durée de vie reste
   inconnue. Un item que l'API refuserait à la reprise n'a pas de repli automatique : la
   compaction suivante le remplace.
4. **Forme de `q` et valeur de `P_q`.** Un terme linéaire à `κ = 1` est un point de départ ; le banc
   (tâches à contexte croissant) calibre.
5. **Loi des écarts a priori** (`π = 0,3`, `p` du retour) et conservation des écarts au journal (donnée
   de comportement de l'utilisateur, locale).
6. **Palier de Haiku 5.5** : la table complète au-delà de 100 000 tokens est à relever.
7. **Quotas d'abonnement :** comment les lectures de cache pèsent sur les fenêtres de 5 h et 7 j, qui
   définit la « monnaie » du modèle de coût sur abonnement (ADR 0014).
8. **Recours :** la forme exacte du message qui liste les outils déjà exécutés.

## Lots

Chaque lot est une PR, vert sur `cargo fmt`, `clippy -D warnings`, `cargo test` et `bench/perf.sh`
(base refaite et committée si les chiffres changent). Dépendances : 1 → 2 → 3 → 4 → 5, 6 et 7 après 4.

1. **Sûreté du socle #59 : réflexion préservée et fenêtre.**
   - `RewritePolicy` et `Window` dans le profil de modèle ; `Mask` et `kept_tail` interdits selon la
     règle ; `prefix_mismatch_behavior: "drop_block"` sur les cinq familles ; fenêtre 1 M, paliers
     Haiku 5.5 et Gemini 3.1 Pro, constante `PRICE_TIER` supprimée.
   - Simulateur de fournisseur à cache (TTL, préfixe, contrôle de réflexion) dans `tmrw-provider` (test).
   - Critères : le test du simulateur échoue avant le lot (masquage puis tour suivant → 400) et passe
     après ; sur les cinq familles, aucune édition client ni tour gardé sur trois sessions longues
     simulées ; `Mask` rejoué à la reprise sans panique ; ADR 0007 corrigée sur les faits de fenêtre ;
     tests existants de #59 verts.
2. **Sorties d'outils bornées à l'entrée.**
   - Budget unique, aperçu et renvoi, table `tool_outputs` (schéma 5), `Read` et `Grep` sur
     `output:<id>`.
   - Critères : propriété (aucun résultat envoyé au-dessus du budget, quelle que soit la sortie) ;
     aller-retour journal et reprise exacte ; `Read` d'un `output:` rend les octets d'origine par plages ;
     au banc, tokens de sortie d'outils par tâche en baisse et réussite non inférieure, par rapport à la
     base du lot 1.
3. **Télémétrie et banc du cache.**
   - `Event::CacheTurn`, causes de miss, `/context`, rapport du banc (taux par tour, coût par tâche).
   - Critères : chaque cause de miss est produite par un cas du simulateur ; `/context` affiche
     répartition, taux et coût évité sur une session rejouée ; le banc publie la base de taux de cache
     et de coût par tâche, sur laquelle les lots suivants se comparent. Cible initiale : au moins 90 %
     des tokens d'entrée lus du cache sur les tours chauds, à confirmer sur la base mesurée.
4. **Modèle de coût, nettoyage à froid, faits épinglés, `/autocompact`.**
   - `CostModel`, table de prix versionnée, `Event::ContextDecision`, compteur calibré, nettoyage à
     froid, faits épinglés, `/autocompact`, remplacement des seuils 80 % et 5/8 par le calcul et les
     garde-fous.
   - Critères : tests en table sur les exemples chiffrés de cet ADR (les trois `N*`, les deux
     compactions) ; la décision ne change pas à ±20 % sur un prix ; une session simulée froide est
     nettoyée avant son premier envoi ; les faits survivent à une compaction et se rejouent à la reprise ;
     au banc, coût par tâche non supérieur à la base du lot 3 et taux de cache non inférieur.
5. **Anthropic : fonctions serveur, points d'arrêt, TTL adaptatif.**
   - `clear_tool_uses` et `clear_thinking` pilotés par le calcul (`trigger`, `clear_at_least`),
     compaction serveur au plafond dur, messages système avec `clear_at`, outils inline, détection de
     capacité avec repli, disposition à 4 points d'arrêt, règle du TTL.
   - Critères : contre le simulateur, une édition serveur ne produit aucun `prefix_mismatch` ; le taux
     de cache du tour qui suit une édition est supérieur à celui d'un tour froid (question ouverte 1
     tranchée par la mesure, sinon repli) ; un refus d'en-tête retombe sur le repli sans erreur ; aucun
     miss de cause `own_edit` inattendu ; au banc, sur les cinq familles à réflexion préservée, coût par
     tâche inférieur à celui du lot 4.
6. **OpenAI et Gemini.**
   - Compaction OpenAI (seuil, `compaction_trigger`, `/responses/compact`), `prompt_cache_options`
      explicite et `prewarm`, TTL 12 h, `configuration_update` ; Gemini implicite avec surcoût des tours de
     moins de 2 050 tokens et miss `below_minimum` sous le plancher d'entrée (4 096 ou 2 048 tokens) ;
     retrait du cache explicite Gemini de `docs/internal/parity.md`.
   - Critères : le simulateur OpenAI retire le raisonnement quand le préfixe change, et aucune
     intervention client n'en provoque ; la compaction OpenAI conserve le raisonnement ; au banc, taux de
     cache OpenAI supérieur à la base du lot 3 ; Gemini 4 : le coût des tours courts apparaît dans la
     télémétrie ; `previous_response_id` n'est adopté que si le banc le montre sans régression.
7. **Relais anticipé, chapitres, maintien au chaud, forks.**
   - `CacheClock`, `RelayPlanner`, D1 et D2, `ContextEdit::Chapter` et `ChapterAbandon`, séparateur
     dans l'interface, `chapter:<n>`, touche et `/full`, pings, échelonnement et héritage du préfixe des
     forks. Si la PR dépasse ce qu'une revue tient, on la scinde en deux au moment de la préparation du lot.
   - Critères : tests de la machine d'états (chaque transition du schéma, annulation par un prompt,
     recours, `-c` à travers un chapitre) ; sur une session simulée de 150 000 tokens laissée inactive,
     un retour après expiration coûte moins que la reprise froide quand le calcul le dit, et autant qu'elle
     (aucun relais) sur une petite session ; un retour avant expiration jette le résumé et n'ajoute que
     `r·P + o·S` ; fan-out de 8 frères sur préfixe froid : une seule écriture du préfixe ; au banc, les
     relais perdus sont comptés, et le coût par tâche inactive baisse sans perte de réussite.
   - Écarts du lot 7, livré sans les forks : l'héritage du préfixe par un sous-agent forké passe en tranche 4,
     avec `/fork` et `/subtask` (aucun sous-agent forké n'existe encore) ; l'échelonnement porte sur les
     sous-agents neufs d'un même lancement, qui partagent les points d'arrêt 1 et 2. La loi des écarts n'est
     pas rejouée à la reprise : `-c` repart de l'a priori (les pings et les préparations ne sont pas au
     journal, et les écarts entre tours ne s'y lisent pas sans ambiguïté). La condition du ping porte la
     marge `σ` comme les autres options : `h·(W − r)·P > σ·r·P`.
