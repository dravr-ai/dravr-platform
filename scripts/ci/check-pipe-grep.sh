#!/bin/bash
# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) 2026 dravr.ai
# ABOUTME: Fails CI when a pipefail gate pipes into grep -q, which reads a real match as none on a large input
# ABOUTME: grep -q exits at its first match, the writer takes SIGPIPE and pipefail turns the match into a miss

# Under `set -o pipefail`, `cmd | grep -q PATTERN` is false whenever grep
# matches early and `cmd` still has output to write: grep exits, `cmd` dies
# of SIGPIPE (141), and pipefail reports that status instead of grep's. The
# condition then reads a real match as no match — only once the input outgrows
# the pipe buffer (~64 KB), so it hides on small diffs and fires at random on
# large ones. The phantom-surface gate missed 2 of 15 new methods this way
# (689f3af6e), and 37 sites in 17 gates had the same shape (carnet#1889).
#
# The fix is always the same: match from a here-string (`grep -q P <<< "$v"`),
# capturing a command's output into a variable first. This gate refuses the
# pipe in every scripts/ci script that sets pipefail: `|` or `|&` into grep,
# egrep, fgrep or `command grep` with -q (alone, among short flags, or after
# other arguments) or --quiet, including a pipe continued on the next line.
# `||` is a logical or, not a pipe, and a comment line is not code. The
# *.test.sh fixtures are left out: they pipe small, fixed text.
#
# Usage: check-pipe-grep.sh [root] — root defaults to the repository.

set -euo pipefail

RED='\033[0;31m'
GREEN='\033[0;32m'
NC='\033[0m'

ROOT="${1:-$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)}"
SCRIPTS_DIR="$ROOT/scripts/ci"

if [[ ! -d "$SCRIPTS_DIR" ]]; then
    echo -e "${RED}❌ $SCRIPTS_DIR not found — this scan is stale.${NC}"
    exit 1
fi

# A pipe (`|` or `|&`, never `||`) into grep, egrep, fgrep or `command grep`
# whose arguments, before the next pipe or list operator, include -q (alone or
# among short flags) or --quiet.
PIPE_INTO_QUIET_GREP='(^|[^|])\|&?[[:space:]]*(command[[:space:]]+)?[ef]?grep[[:space:]]([^|;&]*[[:space:]])?(-[A-Za-z]*q[A-Za-z]*|--quiet)([[:space:]]|$)'

# Each logical line once, prefixed with the number of its first physical line:
# a line ending in `|` or a backslash continues on the next.
logical_lines() {
    awk '{
        if (buf == "") { start = NR; buf = $0 } else { buf = buf " " $0 }
        if (buf ~ /(\||\\)[[:space:]]*$/) { sub(/\\[[:space:]]*$/, "", buf); next }
        print start ":" buf; buf = ""
    } END { if (buf != "") print start ":" buf }' "$1"
}

scanned=0
found=0
for script in "$SCRIPTS_DIR"/*.sh; do
    [[ -f "$script" ]] || continue
    [[ "$script" == *.test.sh ]] && continue
    grep -qE '^[[:space:]]*set[[:space:]]+-[A-Za-z]*o[[:space:]]+pipefail|^[[:space:]]*set[[:space:]]+-o[[:space:]]+pipefail' "$script" || continue
    scanned=$((scanned + 1))
    while IFS= read -r hit; do
        [[ -z "$hit" ]] && continue
        line="${hit#*:}"
        [[ "$line" =~ ^[[:space:]]*# ]] && continue
        echo -e "${RED}❌ ${script#"$ROOT"/}:${hit%%:*}: a pipe into grep -q under pipefail${NC}"
        echo "     ${line#"${line%%[![:space:]]*}"}"
        found=$((found + 1))
    done < <(logical_lines "$script" | grep -E "^[0-9]+:.*$PIPE_INTO_QUIET_GREP" || true)
done

if [[ "$scanned" -eq 0 ]]; then
    echo -e "${RED}❌ No scripts/ci script sets pipefail — this scan is stale.${NC}"
    exit 1
fi

if [[ "$found" -gt 0 ]]; then
    echo ""
    echo -e "${RED}Match from a here-string instead: grep -q PATTERN <<< \"\$value\"${NC}"
    echo -e "${RED}(capture a command's output into a variable first).${NC}"
    exit 1
fi

echo -e "${GREEN}✅ No pipe into grep -q in the $scanned pipefail gates.${NC}"
