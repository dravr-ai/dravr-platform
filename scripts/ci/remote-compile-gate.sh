#!/usr/bin/env bash
# ABOUTME: The compile work pre-push Tiers 1e and 1f accept from a cloud run: workspace clippy plus every --no-default-features probe
# ABOUTME: Also the one list of the Tier 1f probe crates (probe-crates), so the gate and the cloud run cannot disagree
#
# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) 2026 dravr.ai
#
# pre-push-validate.sh never compiles Tiers 1e and 1f on a developer machine (carnet#2134). A cloud
# run is one of the proofs it accepts for them, and this is what that run executes:
# remote.default_command in .claude/remote-trigger.json, so the default `remote-trigger.sh prepare`
# sends it and its CLEAN, recorded by .build/validation/remote-verdict.sh with the scope
# `compile-gate`, satisfies both compile tiers on exactly the tree it built.
#
#   remote-compile-gate.sh                 run everything; exit non-zero if any part failed
#   remote-compile-gate.sh probe-crates    print the Tier 1f probe crates, one per line
#
# Both parts run whatever the other reported, so one run lists every finding. Warnings are denied
# through Cargo's build.warnings, as CI denies them. It is forced remote by the policy: on the Mac,
# only REMOTE_TRIGGER_LOCAL=1 runs it.

set -uo pipefail

# pierre-server's NON-OPTIONAL deps whose every feature is forwarded from a pierre-server feature
# that --no-default-features turns off, so a per-crate zero-feature build is exactly the unit CI
# compiles. Why the others are left out is written beside Tier 1f in pre-push-validate.sh.
NO_DEFAULT_PROBE_CRATES=(
    pierre-tool-runtime
    pierre-services
    pierre-routes-admin
    pierre-routes-agents
    pierre-runtime-context
    pierre-auth
    pierre-formatters
)

if [ "${1:-}" = probe-crates ]; then
    printf '%s\n' "${NO_DEFAULT_PROBE_CRATES[@]}"
    exit 0
fi
[ $# -eq 0 ] || { echo "usage: remote-compile-gate.sh [probe-crates]" >&2; exit 2; }

export CARGO_BUILD_WARNINGS=deny
failed=()

echo "== cargo clippy --workspace --all-targets --all-features --keep-going"
cargo clippy --workspace --all-targets --all-features --keep-going || failed+=("workspace clippy")

# The cloud run probes the server too, every time: Tier 1f adds it only when a diff moves a
# feature gate, to spare its whole-graph build; here that build is the point.
for c in "${NO_DEFAULT_PROBE_CRATES[@]}" pierre_mcp_server; do
    echo "== cargo check -p $c --no-default-features"
    cargo check -p "$c" --no-default-features || failed+=("$c --no-default-features")
done

if [ "${#failed[@]}" -gt 0 ]; then
    printf 'remote-compile-gate: FAILED: %s\n' "${failed[@]}"
    exit 1
fi
echo "remote-compile-gate: CLEAN"
