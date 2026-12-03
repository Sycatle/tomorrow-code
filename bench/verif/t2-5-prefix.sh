#!/usr/bin/env bash
# Critère T2.5 : préfixe identique octet pour octet, cache-miss journalisé avec sa cause. LOURD (compile et lance la suite ciblée, TMRW_VERIF_HEAVY=1). Hors ligne, sans modèle.
. "$(dirname "$0")/lib.sh"
nt -p tmrw-context -p tmrw-provider
