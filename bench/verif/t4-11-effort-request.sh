#!/usr/bin/env bash
# Critère T4.11 : demande d'effort par l'outil : accordée ou refusée journalisée. LOURD (compile et lance la suite ciblée, TMRW_VERIF_HEAVY=1). Hors ligne, sans modèle.
. "$(dirname "$0")/lib.sh"
nt -p tmrw-core -p tmrw-tools
