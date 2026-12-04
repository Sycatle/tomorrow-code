#!/usr/bin/env bash
# Critère T3.4 (détection) : `tmrw import --dry-run` voit Claude Code, Codex et opencode sans rien écrire. L'écran unique se joue en main.
. "$(dirname "$0")/lib.sh"; need_bin; isolate
mkdir -p "$HOME/.claude/skills/a" "$HOME/.codex" "$HOME/.config/opencode"
printf -- '---\nname: a\ndescription: d\n---\n' >"$HOME/.claude/skills/a/SKILL.md"
echo '# agents' >"$HOME/.claude/CLAUDE.md"; echo 'model = "gpt-5"' >"$HOME/.codex/config.toml"
echo '{}' >"$HOME/.config/opencode/opencode.json"
before=$(find "$HOME" -type f ! -name tmrw.log | sort | md5sum)
out=$("$TMRW" import --dry-run 2>&1) || ko "import --dry-run a échoué"
[ "$before" = "$(find "$HOME" -type f ! -name tmrw.log | sort | md5sum)" ] || ko "des fichiers ont été écrits"
for s in claude codex opencode; do grep -qi "$s" <<<"$out" || ko "source non vue : $s"; done
ok "trois sources vues, rien d'écrit"
