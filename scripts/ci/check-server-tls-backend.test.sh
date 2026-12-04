#!/usr/bin/env bash
# ABOUTME: Fixture test for check-server-tls-backend.sh — drives it with a fake cargo and a copied Dockerfile
# ABOUTME: Pins that a native-tls graph passes and that a rustls graph, http3, a crash, an empty scan, a non-trixie base and an override fail
#
# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) 2026 dravr.ai
#
# Needs no Rust toolchain: CARGO points at a fake that records its arguments
# and prints a planted `cargo tree -e features -i reqwest --prefix none`
# output. The real graph is checked by the gate itself in ci-backend's
# security-audit job and the pre-push tier; this proves each refusal fires.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
UNDER_TEST="${UNDER_TEST:-$SCRIPT_DIR/check-server-tls-backend.sh}"
WORK="$(mktemp -d)"
OUT="$WORK/out"
trap 'rm -rf "$WORK"' EXIT

DOCKERFILE="docker/images/server/Dockerfile"

failures=0
pass() { echo "  ✅ $1"; }
fail() { echo "  ❌ $1"; failures=$((failures + 1)); }

# The fake cargo: records "$@" one per line, prints $FAKE_TREE, exits $FAKE_EXIT.
cat >"$WORK/cargo" <<'FAKE'
#!/usr/bin/env bash
printf '%s\n' "$@" >"$FAKE_ARGS"
cat "$FAKE_TREE"
exit "${FAKE_EXIT:-0}"
FAKE
chmod +x "$WORK/cargo"
export FAKE_ARGS="$WORK/args" FAKE_TREE="$WORK/tree.txt"

# The shape of the real output for the shipped build, trimmed.
NATIVE_TREE='reqwest v0.12.28
reqwest feature "__tls"
reqwest feature "charset"
reqwest feature "default-tls"
reqwest feature "http2"
reqwest feature "json"
reqwest feature "native-tls"
reqwest feature "rustls-tls"
reqwest feature "rustls-tls" (*)'

fixture() { # fresh tree: the real Dockerfile, one crate, the native-tls graph
  rm -rf "$WORK/tree"
  mkdir -p "$WORK/tree/$(dirname "$DOCKERFILE")" "$WORK/tree/crates/demo/src"
  cp "$REPO_ROOT/$DOCKERFILE" "$WORK/tree/$DOCKERFILE"
  echo 'pub fn client() -> reqwest::Client { reqwest::Client::new() }' >"$WORK/tree/crates/demo/src/lib.rs"
  printf '%s\n' "$NATIVE_TREE" >"$FAKE_TREE"
  export FAKE_EXIT=0
  : >"$FAKE_ARGS"
}

run_check() { # prints the exit status, output lands in $OUT
  local code=0
  CARGO="$WORK/cargo" "$UNDER_TEST" "$WORK/tree" >"$OUT" 2>&1 || code=$?
  echo "$code"
}

expect() { # $1 = label, $2 = actual exit, $3 = expected exit
  if [ "$2" = "$3" ]; then pass "$1"; else
    fail "$1 (exit $2, expected $3)"
    sed 's/^/      /' "$OUT"
  fi
}

expect_out() { # $1 = label, $2 = fixed string the output must contain
  if grep -qF -- "$2" "$OUT"; then pass "$1"; else
    fail "$1"
    sed 's/^/      /' "$OUT"
  fi
}

echo "check-server-tls-backend.sh"

fixture
expect "a native-tls graph on trixie passes" "$(run_check)" 0
expect_out "the pass names the base image" "debian:trixie-slim"
# Parity read: the Dockerfile's feature set and the arguments the gate hands
# cargo tree are two artefacts nothing at runtime joins.
FEATURES="$(grep -m1 -oE 'cargo build .*--features "[^"]*"' "$REPO_ROOT/$DOCKERFILE" | sed -E 's/.*--features "([^"]*)"/\1/')"
if [ -n "$FEATURES" ] && grep -qxF -- "$FEATURES" "$FAKE_ARGS"; then
  pass "cargo tree gets the Dockerfile's feature set"
else
  fail "cargo tree gets the Dockerfile's feature set (wanted '$FEATURES')"
  sed 's/^/      /' "$FAKE_ARGS"
fi
for arg in --no-default-features x86_64-unknown-linux-gnu normal,build,features; do
  if grep -qxF -- "$arg" "$FAKE_ARGS"; then pass "cargo tree gets $arg"; else fail "cargo tree gets $arg"; fi
done

fixture
printf '%s\n' "$NATIVE_TREE" | grep -vF -e '"default-tls"' -e '"native-tls"' >"$FAKE_TREE"
expect "a graph without default-tls fails" "$(run_check)" 1
expect_out "the refusal names the lost backend" "no longer enables reqwest's native-tls backend"

fixture
printf '%s\nreqwest feature "http3"\n' "$NATIVE_TREE" >"$FAKE_TREE"
expect "http3 fails" "$(run_check)" 1
expect_out "the refusal names http3" 'http3'

fixture
export FAKE_EXIT=101
expect "a cargo tree crash fails" "$(run_check)" 1
expect_out "the refusal says cargo tree failed" "cargo tree failed"

fixture
: >"$FAKE_TREE"
expect "an empty scan fails" "$(run_check)" 1
expect_out "the refusal says nothing was verified" "verified nothing"

fixture
sed -i.bak 's/^FROM --platform=linux\/amd64 debian:trixie-slim$/FROM --platform=linux\/amd64 debian:bookworm-slim/' "$WORK/tree/$DOCKERFILE"
if grep -q 'debian:bookworm-slim' "$WORK/tree/$DOCKERFILE"; then
  expect "a non-trixie runtime stage fails" "$(run_check)" 1
  expect_out "the refusal quotes the FROM line" "debian:bookworm-slim"
else
  fail "fixture: the runtime FROM line was not found to rewrite"
fi

fixture
sed -i.bak '/cargo build/s/--features "[^"]*"//' "$WORK/tree/$DOCKERFILE"
expect "a Dockerfile without a cargo build --features line fails" "$(run_check)" 1
expect_out "the refusal says nothing was verified" "verified nothing"

fixture
echo 'pub fn c() -> reqwest::ClientBuilder { reqwest::Client::builder().use_rustls_tls() }' >>"$WORK/tree/crates/demo/src/lib.rs"
expect "a per-client rustls override fails" "$(run_check)" 1
expect_out "the refusal names the override" "use_rustls_tls"

fixture
rm -f "$WORK/tree/$DOCKERFILE"
expect "a missing Dockerfile fails" "$(run_check)" 1

# Parity read: the gate only guards the shipped build if a CI job runs it, and
# nothing at runtime joins the workflow to this script.
if grep -q 'scripts/ci/check-server-tls-backend.sh$' "$REPO_ROOT/.github/workflows/ci-backend.yml"; then
  pass "ci-backend.yml runs the gate"
else
  fail "ci-backend.yml no longer runs check-server-tls-backend.sh"
fi

if [ "$failures" -ne 0 ]; then
  echo "❌ $failures check(s) failed"
  exit 1
fi
echo "✅ check-server-tls-backend.sh refuses every planted case"
