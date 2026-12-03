#!/usr/bin/env bash
# ABOUTME: Fixture test for check-build-floor.sh — a throwaway history with a floor in its middle
# ABOUTME: Proves each refusal fires (off main, before the floor, unknown) and that a good sha passes
#
# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) 2026 dravr.ai
#
# The check runs only inside a dev deploy, so this test is its only
# verification before a real deploy meets it. The cases that matter are the
# refusals: a sha older than the floor, as a rollback would request, must never
# pass.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
UNDER_TEST="$SCRIPT_DIR/check-build-floor.sh"

failures=0
pass() { echo "  ✅ $1"; }
fail() { echo "  ❌ $1"; failures=$((failures + 1)); }

OUT="$(mktemp)"
REPO="$(mktemp -d)"
NOMAIN="$(mktemp -d)"
trap 'rm -rf "$OUT" "$REPO" "$NOMAIN"' EXIT

check() { # $1 = sha, $2 = repo, $3 = floor; echoes the exit code, leaves output in $OUT
  local code=0
  (cd "$2" && "$UNDER_TEST" "$1" "$3") >"$OUT" 2>&1 || code=$?
  printf '%s\n' "$code"
}

expect() { # $1 = label, $2 = actual exit, $3 = wanted exit, $4 = output fragment
  if [ "$2" = "$3" ] && grep -qF -- "$4" "$OUT"; then pass "$1"; else
    fail "$1 (exit $2, wanted $3, output lacks '$4')"; sed 's/^/       /' "$OUT"
  fi
}

# Main with the floor in the middle, plus a commit that never merged.
#
#   A --- F --- C      (refs/remotes/origin/main; F is the floor)
#          \
#           X          (diverged, after the floor)
git -C "$REPO" init -q
git -C "$REPO" config user.email test@example.com
git -C "$REPO" config user.name test
git -C "$REPO" config commit.gpgsign false
git -C "$REPO" config maintenance.auto false
commit() { # $1 = message; echoes the new sha
  echo "$1" > "$REPO/$1"
  git -C "$REPO" add -A
  git -C "$REPO" commit -q -m "$1"
  git -C "$REPO" rev-parse HEAD
}
A="$(commit A)"
F="$(commit F)"
C="$(commit C)"
git -C "$REPO" update-ref refs/remotes/origin/main "$C"
git -C "$REPO" checkout -q "$F"
X="$(commit X)"
git -C "$REPO" checkout -q -
UNKNOWN="0000000000000000000000000000000000000001"
git -C "$NOMAIN" init -q

echo "check-build-floor.sh"
expect "a sha on main after the floor is deployable" "$(check "$C" "$REPO" "$F")" 0 "deployable: ${C}"
expect "the floor itself is deployable" "$(check "$F" "$REPO" "$F")" 0 "deployable: ${F}"
expect "a sha on main before the floor is refused" "$(check "$A" "$REPO" "$F")" 1 "predates the build floor"
expect "a sha that never reached main is refused" "$(check "$X" "$REPO" "$F")" 1 "is not an ancestor"
expect "a sha git has never seen is refused" "$(check "$UNKNOWN" "$REPO" "$F")" 1 "is not an ancestor"
expect "a floor missing from the fetched history refuses" "$(check "$C" "$REPO" "$UNKNOWN")" 1 "is not in the fetched history"
expect "a short sha is misuse" "$(check "${C:0:9}" "$REPO" "$F")" 2 "40 lowercase hex"
expect "a checkout without main is misuse" "$(check "$C" "$NOMAIN" "$F")" 2 "no refs/remotes/origin/main"
expect "the default floor is carnet#1347's" "$(check "$C" "$REPO" "")" 1 "937636036291d327ba9d25a069148fd855cd3051"

if [ "$failures" -gt 0 ]; then echo "${failures} case(s) failed"; exit 1; fi
echo "all check-build-floor.sh cases pass"
