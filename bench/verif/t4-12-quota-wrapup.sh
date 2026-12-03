#!/usr/bin/env bash
# Critère T4.12 : quota à 85 % puis 95 % : wrap-up et baisse d'effort. LOURD (compile et lance la suite ciblée, TMRW_VERIF_HEAVY=1). Hors ligne, sans modèle.
. "$(dirname "$0")/lib.sh"
nt -p tmrw-core -p tmrw-provider
