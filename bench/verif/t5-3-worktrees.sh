#!/usr/bin/env bash
# Critère T5.3 : pool chaud de worktrees et conflit notifié aux deux agents. LOURD (compile et lance la suite ciblée, TMRW_VERIF_HEAVY=1). Hors ligne, sans modèle.
. "$(dirname "$0")/lib.sh"
nt -p tmrw-worktree -p tmrw-work -p tmrw-core
