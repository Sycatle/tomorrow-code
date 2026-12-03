#!/usr/bin/env bash
# Critère T2.8 : masquage par lots puis compaction structurée, préfixe intact. LOURD (compile et lance la suite ciblée, TMRW_VERIF_HEAVY=1). Hors ligne, sans modèle.
. "$(dirname "$0")/lib.sh"
nt -p tmrw-context -p tmrw-core
