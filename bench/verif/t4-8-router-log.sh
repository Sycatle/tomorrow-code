#!/usr/bin/env bash
# Critère T4.8 : décision du Router journalisée avec le calcul de coût espéré. LOURD (compile et lance la suite ciblée, TMRW_VERIF_HEAVY=1). Hors ligne, sans modèle.
. "$(dirname "$0")/lib.sh"
nt -p tmrw-core -p tmrw-provider -p tmrw-store
