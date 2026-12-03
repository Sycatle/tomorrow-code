#!/usr/bin/env bash
# Critère T6.2 : `tmrw acp` répond au handshake ACP (initialize, session/new) sur stdio. Hors ligne, sans modèle.
. "$(dirname "$0")/lib.sh"; need_bin; need_jq; isolate
cd "$WORK" && mkdir -p cwd && cd cwd
out=$({ echo '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1,"clientCapabilities":{}}}'
        echo '{"jsonrpc":"2.0","id":2,"method":"session/new","params":{"cwd":"'"$PWD"'","mcpServers":[]}}'
        sleep 3; } | timeout 10 "$TMRW" acp 2>/dev/null)
echo "$out" | jq -e 'select(.id==1) | .result.protocolVersion == 1 and .result.agentInfo.name == "tmrw"' >/dev/null || ko "initialize : réponse inattendue"
echo "$out" | jq -e 'select(.id==2) | .result.sessionId' >/dev/null || ko "session/new sans sessionId (login requis ? voir parcours main)"
ok "handshake ACP : initialize puis session/new"
