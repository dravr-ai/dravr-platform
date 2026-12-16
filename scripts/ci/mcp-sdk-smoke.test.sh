#!/usr/bin/env bash
# ABOUTME: Tests mcp-sdk-smoke.sh against a stand-in SDK bundle that answers as the real one does
# ABOUTME: Pins that a dropped connection is never reported as a rejected credential
#
# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) 2026 dravr.ai

set -euo pipefail

SMOKE="$(cd "$(dirname "$0")" && pwd)/mcp-sdk-smoke.sh"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

# The smoke bounds the SDK with `timeout`, which macOS does not ship.
if ! command -v timeout >/dev/null 2>&1; then
    printf '#!/usr/bin/env bash\nshift\nexec "$@"\n' > "$WORK/timeout"
    chmod +x "$WORK/timeout"
    PATH="$WORK:$PATH"
fi

# Answers the three requests with STUB_TOOLS tools, and logs STUB_LOG.
cat > "$WORK/cli.js" <<'JS'
const tools = Array.from({ length: Number(process.env.STUB_TOOLS) }, (_, i) => ({ name: `tool_${i}` }));
if (process.env.STUB_LOG) console.error(process.env.STUB_LOG);
const results = {
  initialize: { protocolVersion: '2025-06-18', serverInfo: { name: 'pierre-fitness' } },
  'tools/list': { tools },
  'tools/call': { content: [{ type: 'text', text: 'ok' }], isError: false },
};
require('readline').createInterface({ input: process.stdin }).on('line', (line) => {
  const { id, method } = JSON.parse(line);
  console.log(JSON.stringify({ jsonrpc: '2.0', id, result: results[method] }));
});
JS

# check <name> <tools> <sdk log line> <expected exit> <text present> [text absent]
check() {
    local name="$1" tools="$2" log="$3" want="$4" present="$5" absent="${6:-}" out rc=0
    out="$(STUB_TOOLS="$tools" STUB_LOG="$log" SDK_CLI="$WORK/cli.js" \
        PIERRE_SERVER_URL=http://dravr.test PIERRE_JWT_TOKEN=stub "$SMOKE" 2>&1)" || rc=$?
    if [ "$rc" -ne "$want" ] || [[ "$out" != *"$present"* ]] ||
        { [ -n "$absent" ] && [[ "$out" == *"$absent"* ]]; }; then
        echo "FAIL: $name (exit $rc, expected $want)"
        echo "$out"
        exit 1
    fi
    echo "ok: $name"
}

check "the whole catalogue passes" 86 "" 0 "smoke test passed"
check "a lone connect tool is a rejected credential" 1 \
    "[t] [Dravr Bridge] Error getting tools list: Unauthorized" 1 "credential was rejected"
check "a dropped connection is named as one" 1 \
    "[t] [Dravr Bridge] Error getting tools list: fetch failed" 1 \
    "connection to the server dropped" "credential was rejected"
check "a drop the SDK recovered from does not excuse a lone tool" 1 \
    "[t] [Dravr Bridge] tools/list got no reply (fetch failed: ECONNRESET) - sending it again" 1 \
    "credential was rejected" "connection to the server dropped"
check "a connection that dropped before the listing is named as one" 1 \
    "[t] [Dravr Bridge] Proactive connection failed: fetch failed" 1 \
    "connection to the server dropped" "credential was rejected"
check "a refused listing outranks an earlier dropped connection" 1 \
    $'[t] [Dravr Bridge] Proactive connection failed: fetch failed\n[t] [Dravr Bridge] Error getting tools list: Unauthorized' 1 \
    "credential was rejected" "connection to the server dropped"
check "a connection that timed out is named as one" 1 \
    $'[t] [Dravr Bridge] Received MCP message: tools/list (id: 2)\n[t] [Dravr Bridge] Proactive connection timed out after 5000ms - will connect on first tool use' 1 \
    "connection to the server dropped or timed out" "credential was rejected"
check "a refusal slow enough to time out is still a rejected credential" 1 \
    $'[t] [Dravr Bridge] Proactive connection timed out after 5000ms - will connect on first tool use\n[t] [Dravr Bridge] Stored session rejected, retrying... (attempt 1/3)' 1 \
    "credential was rejected" "connection to the server dropped"
check "a lone tool the server listed after an earlier drop is a rejected credential" 1 \
    $'[t] [Dravr Bridge] Proactive connection failed: fetch failed\n[t] [Dravr Bridge] Received 1 tools from Dravr' 1 \
    "credential was rejected" "connection to the server dropped"
check "a lone tool served from the cache after a drop is a rejected credential" 1 \
    $'[t] [Dravr Bridge] Error getting tools list: fetch failed\n[t] [Dravr Bridge] Using cached tools (1 tools)' 1 \
    "credential was rejected" "connection to the server dropped"
check "a short catalogue is not a dropped connection" 30 \
    "[t] [Dravr Bridge] Error getting tools list: fetch failed" 1 \
    "returned 30 tools" "connection to the server dropped"
