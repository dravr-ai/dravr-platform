#!/usr/bin/env bash
# ABOUTME: Calls discover_routes on a deployed MCP endpoint through the real SDK and fails without OpenStreetMap routes
# ABOUTME: The live check of route search after the self-hosted Overpass instance changes (carnet#1940)
#
# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) 2026 dravr.ai
#
# Route discovery asks our own Overpass instance first, then the public ones.
# A tools/list cannot see whether that walk answers: this asks for running
# routes around Montréal, where the Canada database holds hundreds, and fails
# when the answer carries no OpenStreetMap route or says OSM was unavailable.
# Which instance answered is in the API's "Overpass instance answered" log line
# (runbook "Self-hosted Overpass on Cloud Run").
#
# Usage: PIERRE_SERVER_URL=... PIERRE_JWT_TOKEN=... scripts/ci/route-search-smoke.sh

set -euo pipefail

: "${PIERRE_SERVER_URL:?PIERRE_SERVER_URL must be set (deployed base URL)}"
: "${PIERRE_JWT_TOKEN:?PIERRE_JWT_TOKEN must be set (API key or JWT)}"

SDK_CLI="${SDK_CLI:-sdk/dist/cli.js}"
OUT="$(mktemp)"
ERR="$(mktemp)"
trap 'rm -f "$OUT" "$ERR"' EXIT

if [ ! -f "$SDK_CLI" ]; then
    echo "❌ SDK bundle not found at $SDK_CLI — build it first (cd sdk && bun run build)."
    exit 1
fi

echo "==== Route search smoke: discover_routes, running, Montréal 10 km ===="
echo "  target: $PIERRE_SERVER_URL"

# Gated on the SDK's own exit status before its output is read: a crash or a
# timeout fails here with the SDK's stderr, rather than as a bare `set -e` exit.
status=0
printf '%s\n%s\n' \
  '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"ci-route-smoke","version":"1.0.0"}}}' \
  '{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"discover_routes","arguments":{"latitude":45.5017,"longitude":-73.5673,"sport_type":"run","radius_meters":10000}}}' \
  | timeout 120 node "$SDK_CLI" > "$OUT" 2> "$ERR" || status=$?
if [ "$status" -ne 0 ]; then
    echo "❌ the SDK exited $status (124 = the 120 s timeout). SDK stderr tail:"
    tail -n 15 "$ERR"
    exit 1
fi

python3 - "$OUT" "$ERR" <<'PY'
import json
import sys

out_path, err_path = sys.argv[1], sys.argv[2]
called = None
for line in open(out_path):
    line = line.strip()
    if not line:
        continue
    try:
        msg = json.loads(line)
    except json.JSONDecodeError:
        print(f"  raw non-JSON line: {line[:120]}")
        continue
    if msg.get("id") == 2:
        called = msg

if not called or "result" not in called:
    print(f"❌ tools/call discover_routes returned no result: {called}")
    print(open(err_path).read()[-2000:])
    sys.exit(1)

result = called["result"]
if result.get("isError"):
    print(f"❌ discover_routes reported an error: {json.dumps(result)[:400]}")
    sys.exit(1)

body = result.get("structuredContent")
if body is None:
    texts = [c.get("text", "") for c in result.get("content", []) if c.get("type") == "text"]
    try:
        body = json.loads(texts[0]) if texts else {}
    except json.JSONDecodeError:
        print(f"❌ discover_routes answered unreadable content: {texts[:1]}")
        sys.exit(1)

if body.get("osm_unavailable"):
    print(f"❌ OpenStreetMap was unavailable: {body['osm_unavailable']}")
    sys.exit(1)
osm = [r for r in body.get("routes", []) if r.get("source") == "overpass"]
print(f"  routes: {len(body.get('routes', []))}, from OpenStreetMap: {len(osm)}")
for route in osm[:3]:
    print(f"    {route.get('name')} ({route.get('source')})")
if not osm:
    print("❌ no OpenStreetMap route around Montréal: the Overpass walk answered nothing")
    sys.exit(1)
print("✅ discover_routes answers with OpenStreetMap routes")
PY
