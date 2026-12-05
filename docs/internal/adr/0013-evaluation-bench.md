---
id: 0013
title: Un banc tiré de l'historique git de tes dépôts juge tmrw contre claude -p dès la première tranche
status: accepted
spec: 1
paths: ["bench/**", "crates/tmrw/src/bench/**"]
---

## Context

Le moteur natif doit faire mieux que Claude Code en réussite, en tokens et en perf. Sans mesure,
chaque optimisation de contexte ou de cache reste une intuition, et une régression passe inaperçue.
Les benchmarks publics (SWE-bench Verified, où mini-swe-agent atteint 76,8 %) ne représentent ni tes
dépôts, ni tes langages, ni tes tailles de tâches. Cette décision remplace « pas de mesure avant la
parité ».

## Decision

- **Corpus :** environ 30 tâches tirées de l'historique git de tes dépôts, façon SWE-bench :
  - un commit réel avec tests ;
  - retour au commit parent ;
  - l'intention est donnée, et les tests du commit servent d'oracle ;
  - un mélange de tailles S et M, en TS et en Rust.
- **Harness comparés :** `tmrw` natif, `claude -p`, puis les exécutants ACP quand ils existent.
- **Mesures :**
  - réussite, tokens (entrée, sortie, lecture et écriture de cache), coût, durée ;
  - erreurs d'outils, taux de hit du cache et comportement (appels, relectures) ;
  - perf, suivie sans bloquer : ≤ 50 ms jusqu'à la première saisie, ≤ 10 Mo par session
    supplémentaire, 50 sessions concurrentes.
- **Exécution :** `tmrw bench` est lancé à la demande, sur build-host, avec des sous-ensembles
  ciblés. Les résultats de `claude -p` sont mis en cache par version.
- **Portée :** le banc tranche les choix ouverts du contexte et du cache (fonctions serveur, consignes
  de rôle, seuils de masquage et de compaction).

## Alternatives considered

- **Tâches écrites à la main :** ciblées. Contre : longues à écrire et biaisées par ce qu'on imagine.
- **SWE-bench public seul :** comparable aux publications. Contre : pas représentatif de ton usage, et
  coûteux.
- **Mesurer après la parité :** moins d'effort au départ. Contre : on construit à l'aveugle tout ce qui
  doit justement battre Claude Code.

## Consequences

- Chaque tranche se termine par un rapport chiffré, et la tranche 2 a une porte de sortie mesurable.
- Le banc consomme du quota : il faut garder le corpus court et les sous-ensembles ciblés.
- Le corpus doit être entretenu : les dépôts évoluent, et les tests instables doivent être écartés.
