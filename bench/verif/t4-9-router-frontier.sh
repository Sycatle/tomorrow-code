#!/usr/bin/env bash
# Critère T4.9 : changement de modèle seulement à une frontière de contexte, jamais vers le haut. LOURD (compile et lance la suite ciblée, TMRW_VERIF_HEAVY=1). Hors ligne, sans modèle.
. "$(dirname "$0")/lib.sh"
nt -p tmrw-core
