#!/usr/bin/env bash
# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) 2026 dravr.ai
# ABOUTME: Fails when the shipped server's reqwest clients stop running on native-tls (OpenSSL) or the image leaves trixie
# ABOUTME: Resolves the Dockerfile's exact feature set with cargo tree and fails closed when the scan resolves nothing
#
# Usage: check-server-tls-backend.sh [REPO_ROOT]
#   CARGO  the cargo to run (default: cargo); the self-test points it at a fake.
#
# Outbound post-quantum TLS (the hybrid X25519MLKEM768 key exchange) reaches
# the server only through OpenSSL (carnet#1960). The runtime image is debian
# trixie, whose OpenSSL 3.5 offers that group by default; every rustls in the
# build runs on ring, which has no ML-KEM. reqwest 0.12 picks its default
# backend at compile time: native-tls when its `default-tls` feature is on and
# `http3` is off, rustls otherwise. pierre-providers turns `native-tls` on, and
# nothing else in the graph does, so one Cargo.toml edit would move every
# provider, LLM and OAuth call off post-quantum TLS without a test noticing.
#
# This resolves the dependency graph the way the Dockerfile's builder stage
# builds it (its features, its target, normal and build edges only, and no -p:
# one cargo build of pierre-mcp-server, pierre-cli and pierre-pdf-text unifies
# reqwest's features across all of them) and
# requires, as success markers, that reqwest 0.12 resolved and that its
# `default-tls` feature is on. It also refuses `http3`, a per-client backend
# override in crates/*/src, and a runtime stage that is not debian trixie.
# The OpenSSL check is static: trixie ships OpenSSL 3.5, and the image upgrades
# within trixie only, so the base image tag is the version that runs. Reading
# the version out of the image would need a docker build.

set -euo pipefail

ROOT="${1:-$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)}"
CARGO="${CARGO:-cargo}"
DOCKERFILE="docker/images/server/Dockerfile"
TARGET="x86_64-unknown-linux-gnu"

fail() {
    echo "❌ check-server-tls-backend: $1"
    shift
    local line
    for line in "$@"; do echo "   $line"; done
    exit 1
}

[[ -f "$ROOT/$DOCKERFILE" ]] || fail "$DOCKERFILE not found under $ROOT; the check verified nothing"

# The builder stage's `cargo build` --features value: the shipped feature set.
# check-server-features.sh keeps the other three sites equal to it.
FEATURES="$(awk '
    /^[ \t]*#/ { next }
    /cargo build/ && match($0, /--features "[^"]*"/) {
        print substr($0, RSTART + 12, RLENGTH - 13)
        exit
    }
' "$ROOT/$DOCKERFILE")"
[[ -n "$FEATURES" ]] || fail "no \`cargo build --features \"…\"\` line in $DOCKERFILE; the check verified nothing"

# The runtime stage is the last FROM.
RUNTIME_FROM="$(awk '/^[ \t]*FROM[ \t]/ { last = $0 } END { print last }' "$ROOT/$DOCKERFILE")"
[[ -n "$RUNTIME_FROM" ]] || fail "no FROM line in $DOCKERFILE; the check verified nothing"
if ! [[ "$RUNTIME_FROM" =~ ([[:space:]]|/library/)debian:trixie(-slim)?([[:space:]]|$) ]]; then
    fail "the server image's runtime stage is no longer debian trixie:" \
        "$RUNTIME_FROM" \
        "trixie's OpenSSL 3.5 is what offers X25519MLKEM768. Confirm the new base ships OpenSSL >= 3.5," \
        "then update this check."
fi

# Exit status first, on its own; the output is judged after.
if ! TREE="$("$CARGO" tree --manifest-path "$ROOT/Cargo.toml" \
        --no-default-features --features "$FEATURES" \
        --target "$TARGET" \
        -e normal,build,features \
        -i reqwest --prefix none 2>&1)"; then
    fail "cargo tree failed, so the server's TLS backend was not checked:" \
        "$TREE" \
        "A second reqwest version in the graph also lands here: choose its TLS backend, then extend this check."
fi

if ! grep -qE '^reqwest v0\.12\.' <<< "$TREE"; then
    fail "cargo tree resolved no reqwest 0.12 for the server build; the check verified nothing"
fi

if ! grep -qF 'reqwest feature "default-tls"' <<< "$TREE"; then
    fail "the server build no longer enables reqwest's native-tls backend." \
        "Every reqwest client would fall back to rustls on ring, which offers no X25519MLKEM768," \
        "dropping post-quantum key exchange on every outbound call (carnet#1960)." \
        "Keep \"native-tls\" in crates/pierre-providers/Cargo.toml's reqwest features."
fi

if grep -qF 'reqwest feature "http3"' <<< "$TREE"; then
    fail "the server build enables reqwest's http3 feature, which makes rustls the default backend" \
        "of every reqwest client even with native-tls on (carnet#1960)."
fi

# A client can still pick its backend at runtime. grep exits 1 on no match and
# 2 on an error; only 1 is a pass.
code=0
OVERRIDES="$(grep -rnE --include='*.rs' '\.(use_rustls_tls|use_preconfigured_tls)[[:space:]]*\(' \
    "$ROOT"/crates/*/src 2>&1)" || code=$?
if [[ "$code" -eq 0 ]]; then
    fail "a reqwest client overrides the TLS backend, moving it off OpenSSL:" "$OVERRIDES"
elif [[ "$code" -ne 1 ]]; then
    fail "scanning crates/*/src for backend overrides failed:" "$OVERRIDES"
fi

echo "✅ check-server-tls-backend: reqwest 0.12 runs on native-tls (OpenSSL) in the server build, on $(awk '{ for (i = 1; i <= NF; i++) if ($i ~ /(^|\/)debian:/) print $i }' <<< "$RUNTIME_FROM")"
