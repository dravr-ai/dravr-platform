#!/usr/bin/env bash
# ABOUTME: Fixture test for check-pipe-grep.sh — builds throwaway scripts/ci trees and asserts each verdict
# ABOUTME: Pins that a pipe into grep -q fails a pipefail gate, and that here-strings, `||` and comments pass
#
# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) 2026 dravr.ai
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
UNDER_TEST="${UNDER_TEST:-$SCRIPT_DIR/check-pipe-grep.sh}"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
OUT="$WORK/out"

failures=0
pass() { echo "  ✅ $1"; }
fail() { echo "  ❌ $1"; failures=$((failures + 1)); }

# tree_with <gate body> [file name]: a scripts/ci tree holding one pipefail gate.
tree_with() {
  local dir
  dir="$(mktemp -d "$WORK/tree.XXXXXX")"
  mkdir -p "$dir/scripts/ci"
  printf '#!/bin/bash\nset -euo pipefail\n%s\n' "$1" >"$dir/scripts/ci/${2:-check-demo.sh}"
  printf '%s\n' "$dir"
}

run_gate() {
  local code=0
  bash "$UNDER_TEST" "$1" >"$OUT" 2>&1 || code=$?
  echo "$code"
}

expect() { # $1 = label, $2 = actual exit, $3 = expected exit
  if [ "$2" = "$3" ]; then pass "$1"; else
    fail "$1 (exit $2, expected $3)"
    sed 's/^/      /' "$OUT"
  fi
}

expect_output() { # $1 = label, $2 = literal the last run must print
  if grep -qF -- "$2" "$OUT"; then pass "$1"; else
    fail "$1 (output is missing: $2)"
    sed 's/^/      /' "$OUT"
  fi
}

echo "==== check-pipe-grep.sh fixture test ===="

root="$(tree_with 'if printf "%s\n" "$ADDED" | grep -qE "trait"; then exit 1; fi')"
expect "a printf piped into grep -q fails" "$(run_gate "$root")" 1
expect_output "the refusal names the file and line" "scripts/ci/check-demo.sh:3: a pipe into grep -q under pipefail"

root="$(tree_with 'git log -1 --format=%B | grep -q "Merge-Risk" || exit 1')"
expect "a command piped into grep -q fails" "$(run_gate "$root")" 1

root="$(tree_with 'echo "$x" | grep --quiet foo && exit 1')"
expect "grep --quiet is the same pipe" "$(run_gate "$root")" 1

root="$(tree_with 'echo "$x" | grep -iqE foo && exit 1')"
expect "q among other short flags is the same pipe" "$(run_gate "$root")" 1

root="$(tree_with 'echo "$x" | grep -E -q foo && exit 1')"
expect "-q after other flags is the same pipe" "$(run_gate "$root")" 1

root="$(tree_with 'echo "$x" | grep -e foo -q && exit 1')"
expect "-q after a pattern argument is the same pipe" "$(run_gate "$root")" 1

root="$(tree_with 'echo "$x" | egrep -q foo && exit 1')"
expect "egrep -q is the same pipe" "$(run_gate "$root")" 1

root="$(tree_with 'echo "$x" | command grep -q foo && exit 1')"
expect "command grep -q is the same pipe" "$(run_gate "$root")" 1

root="$(tree_with 'make_output |& grep -q foo && exit 1')"
expect "|& into grep -q is the same pipe" "$(run_gate "$root")" 1

root="$(tree_with $'git log --format=%B |\n    grep -q "Merge-Risk" || exit 1')"
expect "a pipe continued on the next line is the same pipe" "$(run_gate "$root")" 1
expect_output "the refusal names the line the pipe starts on" "scripts/ci/check-demo.sh:3:"

root="$(tree_with $'[ -f a ] ||\n    grep -q PLACEHOLDER a || exit 1')"
expect "|| continued on the next line is still a logical or" "$(run_gate "$root")" 0

root="$(tree_with 'if grep -qE "trait" <<< "$ADDED"; then exit 1; fi')"
expect "a here-string passes" "$(run_gate "$root")" 0

root="$(tree_with '[ -f a ] || grep -q PLACEHOLDER a || exit 1')"
expect "|| is a logical or, not a pipe" "$(run_gate "$root")" 0

root="$(tree_with '# was: echo "$x" | grep -q foo')"
expect "a comment line is not code" "$(run_gate "$root")" 0

root="$(tree_with 'echo "$x" | grep -v foo')"
expect "a pipe into grep without -q passes" "$(run_gate "$root")" 0

root="$(tree_with 'echo "$x" | grep -q foo' check-demo.test.sh)"
printf '#!/bin/bash\nset -euo pipefail\ntrue\n' >"$root/scripts/ci/check-other.sh"
expect "a *.test.sh fixture is left out" "$(run_gate "$root")" 0

root="$(mktemp -d "$WORK/tree.XXXXXX")"
mkdir -p "$root/scripts/ci"
printf '#!/bin/bash\necho "$x" | grep -q foo\n' >"$root/scripts/ci/check-nopf.sh"
expect "a tree with no pipefail gate fails closed" "$(run_gate "$root")" 1

root="$(mktemp -d "$WORK/tree.XXXXXX")"
expect "a missing scripts/ci fails closed" "$(run_gate "$root")" 1

echo ""
if [ "$failures" -gt 0 ]; then
  echo "❌ $failures case(s) failed"
  exit 1
fi
echo "✅ all cases passed"
