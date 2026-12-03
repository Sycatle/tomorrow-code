#!/usr/bin/env bash
# Critère T2.14 : version de prompt inscrite au journal. LOURD (compile et lance la suite ciblée, TMRW_VERIF_HEAVY=1). Hors ligne, sans modèle.
. "$(dirname "$0")/lib.sh"
nt -p tmrw-store -p tmrw-core
