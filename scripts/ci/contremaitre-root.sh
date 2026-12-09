#!/bin/bash
# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) 2026 dravr.ai
# ABOUTME: Sourced by the gates that read the dravr-contremaitre corpus: resolves the tree the platform pins
# ABOUTME: Prints that tree with a trailing slash, or nothing when it cannot be resolved (offline, before a fetch)

# One resolution for every gate that reads the corpus, so no two of them can
# read two different revs: check-contremaitre-sync.sh (every check) and
# check-recovery-redirects.sh (the prompts it scans). The pinned rev comes from
# Cargo.lock through `cargo metadata`; a sibling ../dravr-contremaitre checkout
# answers when cargo cannot. Call it from the project root. What an empty
# answer means is the caller's to decide, and so is a --contremaitre-root of its
# own, which takes precedence over this.
resolve_contremaitre_root() {
    local manifest
    # The list comprehension avoids a `((` inside `$( )`, which stock macOS bash
    # (3.2) parses as the start of an arithmetic expansion and then rejects.
    manifest="$(cargo metadata --format-version 1 2>/dev/null \
        | python3 -c 'import json,sys; d=json.load(sys.stdin); m=[p["manifest_path"] for p in d["packages"] if p["name"]=="dravr-contremaitre"]; print(m[0] if m else "")' 2>/dev/null || true)"
    if [[ -n "$manifest" && -d "${manifest%Cargo.toml}tools" ]]; then
        printf '%s\n' "${manifest%Cargo.toml}"
    elif [[ -d "../dravr-contremaitre/tools" ]]; then
        printf '%s\n' "../dravr-contremaitre/"
    fi
}
