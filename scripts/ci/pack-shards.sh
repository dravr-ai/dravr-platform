#!/usr/bin/env bash
# ABOUTME: Packs server test suites onto N shards by measured run time (longest-processing-time first), for every lane that shards them.
# ABOUTME: Reads suite names on stdin, prints "<shard>\t<suite>" per suite; fails closed unless every suite lands on exactly one shard.
#
# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) 2026 dravr.ai
#
# Usage: pack-shards.sh <shards> <durations.tsv> < suites.txt > assignments.tsv
#
# Longest-processing-time packing, not round-robin. A partition that walks a
# list is duration-blind: on ci-postgres run 33914305535 it produced shard run
# times of 490/801/718/802s, a 1.64x spread, and LPT over the same suites and
# the same weights packed every shard to 703s. The SQLite shards of
# ci-backend.yml dealt round-robin until 2026-12-11, when shard 4 of run
# 48690092715 ran past its 1500s binary deadline while shards 1-3 finished in
# 923-1063s (carnet#2066). A lane costs whatever its slowest shard costs.
#
# The durations file supplies WEIGHTS ONLY. The set of suites is whatever stdin
# names, so a suite the file does not list still runs; it is weighted at the
# file's p90 so a new suite is never assumed free and never rides along on an
# already-full shard. A stale file costs balance, never coverage.
set -euo pipefail

if [ "$#" -ne 2 ]; then
    echo "usage: pack-shards.sh <shards> <durations.tsv> < suites > assignments" >&2
    exit 2
fi
SHARDS="$1"
DURATIONS="$2"

case "$SHARDS" in
    '' | 0* | *[!0-9]*)
        echo "::error::pack-shards.sh: the shard count must be a positive whole number, got '$SHARDS'" >&2
        exit 1
        ;;
esac
if [ ! -s "$DURATIONS" ]; then
    echo "::error::pack-shards.sh: $DURATIONS is missing or empty — refusing to pack shards on unknown weights." >&2
    exit 1
fi

SUITES="$(mktemp)"
OUT="$(mktemp)"
trap 'rm -f "$SUITES" "$OUT"' EXIT
# grep exits 1 when every line was blank (refused just below) and 2 when it
# could not read; only the first is an answer.
grep -v '^[[:space:]]*$' >"$SUITES" || [ "$?" -eq 1 ]
WANTED=$(grep -c . "$SUITES" || true)
if [ "$WANTED" -eq 0 ]; then
    echo "::error::pack-shards.sh: no suites on stdin — refusing to pack an empty lane." >&2
    exit 1
fi

# A file that is present but names no suite (only its header, or rows that are
# not "<suite>\t<seconds>") would pack every suite at one made-up weight: the
# unknown weights refused above, behind a file that merely exists.
ROWS=$(awk -F'\t' '!/^#/ && NF == 2 && $2 ~ /^[0-9]+(\.[0-9]+)?$/ { n++ } END { print n + 0 }' "$DURATIONS")
if [ "$ROWS" -eq 0 ]; then
    echo "::error::pack-shards.sh: $DURATIONS holds no tab-separated \"<suite> <seconds>\" row — refusing to pack shards on unknown weights." >&2
    exit 1
fi

# p90 is computed with `sort -n` rather than inside the packing awk: sorting an
# array needs gawk's asort, and the runner's awk is mawk, which lacks it.
P90=$(
    awk -F'\t' '!/^#/ && NF == 2 { print $2 }' "$DURATIONS" |
        sort -n |
        awk '{ v[NR] = $1 } END { if (NR == 0) { print 1 } else { i = int(0.9 * NR); if (i < 1) i = 1; print v[i] } }'
)

SHARDS="$SHARDS" DURATIONS="$DURATIONS" P90="$P90" awk '
    function weight(n) { return (n in w) ? w[n] : p90 }
    BEGIN {
        shards = ENVIRON["SHARDS"] + 0
        p90 = ENVIRON["P90"] + 0
        while ((getline line < ENVIRON["DURATIONS"]) > 0) {
            if (line ~ /^#/ || line == "") continue
            split(line, f, "\t")
            w[f[1]] = f[2] + 0
        }
    }
    { name[NR] = $0 }
    END {
        # Heaviest first, ties broken by name, so the packing is
        # deterministic: the same tree assigns the same suites every run.
        for (i = 1; i <= NR; i++) ord[i] = name[i]
        for (i = 1; i <= NR; i++)
            for (j = i + 1; j <= NR; j++) {
                wi = weight(ord[i]); wj = weight(ord[j])
                if (wj > wi || (wj == wi && ord[j] < ord[i])) { t = ord[i]; ord[i] = ord[j]; ord[j] = t }
            }
        for (b = 1; b <= shards; b++) load[b] = 0
        for (i = 1; i <= NR; i++) {
            best = 1
            for (b = 2; b <= shards; b++) if (load[b] < load[best]) best = b
            load[best] += weight(ord[i])
            print best "\t" ord[i]
        }
    }
' <"$SUITES" >"$OUT"

# Fail closed: every suite must land on exactly one shard. A packing bug that
# dropped one would otherwise report green over a suite that never ran.
ASSIGNED=$(grep -c . "$OUT" || true)
if [ "$ASSIGNED" -ne "$WANTED" ] ||
    [ "$(cut -f2 "$OUT" | sort)" != "$(sort "$SUITES")" ]; then
    echo "::error::pack-shards.sh: assigned $ASSIGNED of $WANTED suites — refusing to report green over a suite that would not run." >&2
    exit 1
fi
cat "$OUT"
