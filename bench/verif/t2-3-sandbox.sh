#!/usr/bin/env bash
# Critère T2.3 : sandbox : réseau par domaine et écritures hors chemins. LOURD (compile et lance la suite ciblée, TMRW_VERIF_HEAVY=1). Hors ligne, sans modèle.
. "$(dirname "$0")/lib.sh"
nt -p tmrw --test sandbox -p tmrw-sandbox -p tmrw-policy
