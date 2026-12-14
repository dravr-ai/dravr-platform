#!/usr/bin/env bash
# ABOUTME: Fixture test for no-default-unit.sh: a stub cargo serves a no-default-features graph
# ABOUTME: and each case asserts which crates CI's no-default-features job compiles with no feature on
#
# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) 2026 dravr.ai

set -uo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
UNDER_TEST="${UNDER_TEST:-$SCRIPT_DIR/no-default-unit.sh}"
ROOT="$(mktemp -d)"
trap 'rm -rf "$ROOT"' EXIT
FIX="$ROOT/fixtures"
mkdir -p "$FIX" "$ROOT/bin" "$ROOT/repo"
git -C "$ROOT/repo" init -q

failures=0
pass() { echo "  ✅ $1"; }
fail() { echo "  ❌ $1"; failures=$((failures + 1)); }
check() { CODE=0; OUT="$(cd "$ROOT/repo" && PATH="$ROOT/bin:$PATH" FIX="$FIX" "$UNDER_TEST" "$@" 2>&1)" || CODE=$?; }
expect() { # $1 = label, $2 = expected exit, $3 = literal the output must carry
  if [ "$CODE" != "$2" ]; then fail "$1 (exit $CODE, expected $2: $OUT)"
  elif [[ "$OUT" != *"$3"* ]]; then fail "$1 (output '$OUT' is missing: $3)"
  else pass "$1"; fi
}

echo "no-default-unit.sh"
cat >"$ROOT/bin/cargo" <<'STUB'
#!/usr/bin/env bash
[ -f "$FIX/cargo-fails" ] && { echo "error: no matching package" >&2; exit 101; }
cat <<'TREE'
pierre_mcp_server v0.3.0 (/w/crates/pierre-server)|
pierre-auth v0.3.0 (/w/crates/pierre-auth)|default
pierre-auth v0.3.0 (/w/crates/pierre-auth)|default (*)
pierre-tool-runtime v0.3.0 (/w/crates/pierre-tool-runtime)| (*)
pierre-services v0.3.0 (/w/crates/pierre-services)|client-messaging,default
TREE
STUB
chmod +x "$ROOT/bin/cargo"
check pierre-auth
expect "a crate with only its (empty) default on is covered" 0 "covered: CI's no-default-features job compiles pierre-auth"
check pierre-tool-runtime
expect "a crate with no feature on is covered" 0 "covered"
check pierre-routes-agents
expect "an optional dependency absent from the graph is not covered" 1 "not covered: pierre-routes-agents is not in CI's no-default-features graph"
check pierre-services
expect "a crate the graph turns a feature on for is not covered" 1 "turns on pierre-services's features: client-messaging,default"
touch "$FIX/cargo-fails"
check pierre-auth
expect "a cargo failure covers nothing" 1 "not covered: cargo tree cannot read"
check
expect "no crate is a usage error" 2 "usage"

echo ""
if [ "$failures" -ne 0 ]; then
  echo "❌ no-default-unit.test.sh: $failures case(s) failed"
  exit 1
fi
echo "✅ no-default-unit.test.sh: every case passed"
