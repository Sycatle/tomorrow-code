#!/usr/bin/env bash
# Critère T2.6 : deux rôles d'un projet partagent le préfixe en cache. LOURD (compile et lance la suite ciblée, TMRW_VERIF_HEAVY=1). Hors ligne, sans modèle.
. "$(dirname "$0")/lib.sh"
nt -p tmrw-context
