#!/usr/bin/env bash
# Critère T3.3 : la config Claude Code (CLAUDE.md, settings, skills, MCP) est chargée sans réglage. Hors ligne, HOME isolé.
. "$(dirname "$0")/lib.sh"; need_bin; need_jq; isolate
c=$HOME/.claude
mkdir -p "$c/skills/verif-skill" "$c/commands" "$c/agents" "$WORK/proj/.claude"
printf '# Global\n@extra.md\n' >"$c/CLAUDE.md"; echo "import-ok" >"$c/extra.md"
printf -- '---\nname: verif-skill\ndescription: skill de vérification\n---\nCorps.\n' >"$c/skills/verif-skill/SKILL.md"
echo '{"permissions":{"allow":["Bash(git status:*)"]}}' >"$c/settings.json"
echo '{"model":"sonnet"}' >"$WORK/proj/.claude/settings.json"
echo '{"mcpServers":{"verif-mcp":{"command":"/bin/true"}}}' >"$WORK/proj/.mcp.json"
cd "$WORK/proj" && git init -q 2>/dev/null
"$TMRW" debug config | jq -e . >/dev/null || ko "debug config n'est pas du JSON"
"$TMRW" debug config | grep -q 'git status' || ko "settings utilisateur non fusionnés"
"$TMRW" debug skill 2>&1 | grep -q verif-skill || ko "skill non chargé"
timeout 30 "$TMRW" mcp list 2>&1 | grep -q verif-mcp || ko "serveur MCP du projet non listé"
ok "settings 2 niveaux, skill et MCP vus (CLAUDE.md, hooks, plugins : parcours main T3.3)"
