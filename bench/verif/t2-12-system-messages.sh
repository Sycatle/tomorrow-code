#!/usr/bin/env bash
# Critère T2.12 : bascule plan/build, effort, rappel en message système ajouté. LOURD (compile et lance la suite ciblée, TMRW_VERIF_HEAVY=1). Hors ligne, sans modèle.
. "$(dirname "$0")/lib.sh"
nt -p tmrw-core -p tmrw-context
