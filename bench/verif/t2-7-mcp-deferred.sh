#!/usr/bin/env bash
# Critère T2.7 : 50 outils MCP hors préfixe, trouvés par la recherche d'outils. LOURD (compile et lance la suite ciblée, TMRW_VERIF_HEAVY=1). Hors ligne, sans modèle.
. "$(dirname "$0")/lib.sh"
nt -p tmrw-mcp -p tmrw-context
