#!/usr/bin/env bash
# ABOUTME: Fixture test for scripts/ci/pack-shards.sh — every suite on exactly one shard, balanced by weight,
# ABOUTME: deterministic, an unlisted suite weighted at p90, and a refusal on a bad count, empty weights or no suites.
#
# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) 2026 dravr.ai
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PACK="${UNDER_TEST:-$SCRIPT_DIR/pack-shards.sh}"

WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

failures=0
pass() { echo "  ✅ $1"; }
fail() {
    echo "  ❌ $1"
    failures=$((failures + 1))
}

# weights <name> <weight>...: writes a durations file with a comment header.
weights() {
    local out="$WORK/$1"
    shift
    echo "# header" >"$out"
    while [ "$#" -gt 1 ]; do
        printf '%s\t%s\n' "$1" "$2" >>"$out"
        shift 2
    done
}

# load <assignments> <durations> <shard>: the shard's summed weight.
load() {
    awk -F'\t' -v s="$3" 'NR == FNR { if ($0 !~ /^#/) w[$1] = $2; next } $1 == s { t += w[$2] } END { print t + 0 }' "$2" "$1"
}

echo "=== packing"
# Round-robin over this order puts both heavy suites on shard 4 (20 against 2):
# the shape that ran SQLite shard 4 past its deadline (carnet#2066).
weights skewed.tsv s0 1 s1 1 s2 1 s3 10 s4 1 s5 1 s6 1 s7 10
printf 's%s\n' 0 1 2 3 4 5 6 7 >"$WORK/skewed.txt"
if "$PACK" 4 "$WORK/skewed.tsv" <"$WORK/skewed.txt" >"$WORK/out.tsv"; then
    if [ "$(cut -f2 "$WORK/out.tsv" | sort)" = "$(sort "$WORK/skewed.txt")" ]; then
        pass "every suite lands on exactly one shard"
    else
        fail "the suites packed are not the suites given:"$'\n'"$(cat "$WORK/out.tsv")"
    fi
    if [ "$(cut -f1 "$WORK/out.tsv" | sort -u | tr '\n' ' ')" = "1 2 3 4 " ]; then
        pass "the pack fills shards 1..4 and no other"
    else
        fail "the pack fills shards $(cut -f1 "$WORK/out.tsv" | sort -u | tr '\n' ' ')"
    fi
    max=0
    for s in 1 2 3 4; do
        l=$(load "$WORK/out.tsv" "$WORK/skewed.tsv" "$s")
        [ "$l" -gt "$max" ] && max=$l
    done
    if [ "$max" -le 10 ]; then
        pass "the two heavy suites land on different shards (heaviest shard $max)"
    else
        fail "the heaviest shard carries $max, round-robin's imbalance"
    fi
    "$PACK" 4 "$WORK/skewed.tsv" <"$WORK/skewed.txt" >"$WORK/again.tsv"
    if cmp -s "$WORK/out.tsv" "$WORK/again.tsv"; then
        pass "the same input packs the same way twice"
    else
        fail "two runs over one input disagree"
    fi
else
    fail "the packer refused a valid input"
fi

echo "=== a suite the weights do not name"
# p90 of these eleven weights is 20, so "new" packs after x(25) and ahead of
# b(5): shard 2 of 3. Weighted at the maximum (30) it would pack first, onto
# shard 1; at the median (5) or as free it would pack last, onto shard 3.
weights p90.tsv a 20 b 5 c 5 d 5 e 5 f 5 g 5 h 5 i 5 j 30 x 25
printf '%s\n' x b new >"$WORK/p90.txt"
if "$PACK" 3 "$WORK/p90.tsv" <"$WORK/p90.txt" >"$WORK/out.tsv" &&
    [ "$(awk -F'\t' '$2 == "new" { print $1 }' "$WORK/out.tsv")" = "2" ]; then
    pass "an unlisted suite is weighted at the p90, never as free"
else
    fail "an unlisted suite is not weighted at the p90:"$'\n'"$(cat "$WORK/out.tsv" 2>/dev/null)"
fi

echo "=== refusals"
# refuses <label> <shards> <durations> <stdin file>
refuses() {
    local code=0
    "$PACK" "$2" "$3" <"$4" >"$WORK/out.tsv" 2>"$WORK/err.txt" || code=$?
    if [ "$code" -ne 0 ] && [ ! -s "$WORK/out.tsv" ]; then
        pass "$1"
    else
        fail "$1 — exit $code, printed: $(cat "$WORK/out.tsv")"
    fi
}
: >"$WORK/empty.txt"
: >"$WORK/empty.tsv"
echo "# header only" >"$WORK/header-only.tsv"
refuses "a shard count of 0 is refused" 0 "$WORK/skewed.tsv" "$WORK/skewed.txt"
refuses "an empty shard count is refused" "" "$WORK/skewed.tsv" "$WORK/skewed.txt"
refuses "a shard count that is not a number is refused" four "$WORK/skewed.tsv" "$WORK/skewed.txt"
refuses "a zero-padded shard count is refused" 04 "$WORK/skewed.tsv" "$WORK/skewed.txt"
refuses "an empty weights file is refused" 4 "$WORK/empty.tsv" "$WORK/skewed.txt"
refuses "a missing weights file is refused" 4 "$WORK/absent.tsv" "$WORK/skewed.txt"
refuses "a weights file with no weight row is refused" 4 "$WORK/header-only.tsv" "$WORK/skewed.txt"
refuses "no suites on stdin is refused" 4 "$WORK/skewed.tsv" "$WORK/empty.txt"

echo
if [ "$failures" -eq 0 ]; then
    echo "✅ pack-shards.test.sh: every case passed"
else
    echo "❌ pack-shards.test.sh: $failures case(s) failed"
    exit 1
fi
