#!/usr/bin/env bash
# ABOUTME: Tier 1f's scope: whether CI's no-default-features job compiles a crate exactly as the probe does
# ABOUTME: no-default-unit.sh <crate> exits 0 when the crate is in that graph with no feature on
#
# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) 2026 dravr.ai
#
# CI's no-default-features job runs `cargo check -p pierre_mcp_server --no-default-features`.
# A crate in that graph with no feature on is compiled exactly as Tier 1f's per-crate probe
# compiles it; an optional dependency is absent from it, and a crate the graph turns a
# feature on for is a different unit. Read offline from the lockfile and the manifests.
#
# Exit status: 0 covered, 1 not covered (the line says why), 2 bad usage.

set -euo pipefail

usage() { echo "usage: no-default-unit.sh <crate>" >&2; exit 2; }

no_default_unit() {
    local crate="${1:-}" tree_out features
    [ -n "$crate" ] || usage
    if ! tree_out="$(cargo tree --offline -p pierre_mcp_server --no-default-features -e normal,build \
            --prefix none -f '{p}|{f}' 2>/dev/null)"; then
        echo "not covered: cargo tree cannot read the no-default-features graph offline"
        return 1
    fi
    [ -n "$tree_out" ] || { echo "not covered: cargo tree printed no graph"; return 1; }
    features="$(awk -F'|' -v c="$crate" '{ split($1, p, " ") } p[1] == c { sub(/ \(\*\)$/, "", $2); print $2 }' \
        <<<"$tree_out" | sort -u)"
    if [ -z "$(awk -F'|' -v c="$crate" '{ split($1, p, " ") } p[1] == c' <<<"$tree_out")" ]; then
        echo "not covered: $crate is not in CI's no-default-features graph"
        return 1
    fi
    case "$features" in
        ""|default) echo "covered: CI's no-default-features job compiles $crate with no feature on" ;;
        *) echo "not covered: CI's no-default-features graph turns on $crate's features: $(tr '\n' ' ' <<<"$features")"
           return 1 ;;
    esac
}

cd "$(git rev-parse --show-toplevel)"
no_default_unit "$@"
