#!/usr/bin/env bash
# Critère T4.4 : erreur OAuth client non autorisé : travaux garés, décision en inbox. LOURD (compile et lance la suite ciblée, TMRW_VERIF_HEAVY=1). Hors ligne, sans modèle.
. "$(dirname "$0")/lib.sh"
nt -p tmrw-provider -p tmrw-core
