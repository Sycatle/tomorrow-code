#!/usr/bin/env bash
# Critère T2.9 : relecture d'un fichier inchangé ou diff. LOURD (compile et lance la suite ciblée, TMRW_VERIF_HEAVY=1). Hors ligne, sans modèle.
. "$(dirname "$0")/lib.sh"
nt -p tmrw-tools
