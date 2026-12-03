#!/usr/bin/env bash
# Critère T2.1 : reprise depuis le journal sans perte ni doublon. LOURD (compile et lance la suite ciblée, TMRW_VERIF_HEAVY=1). Hors ligne, sans modèle.
. "$(dirname "$0")/lib.sh"
nt -p tmrw --test resume -p tmrw-store
