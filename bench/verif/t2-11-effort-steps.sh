#!/usr/bin/env bash
# Critère T2.11 : effort par type de pas, journalisé. LOURD (compile et lance la suite ciblée, TMRW_VERIF_HEAVY=1). Hors ligne, sans modèle.
. "$(dirname "$0")/lib.sh"
nt -p tmrw-core -p tmrw-provider
