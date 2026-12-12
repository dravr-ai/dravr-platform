#!/usr/bin/env bash
# ABOUTME: Removes the runner image's packages.microsoft.com apt source before any apt-get update in CI.
# ABOUTME: No CI step installs from it, and one erroring source fails the whole update (and every install after it).
#
# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) 2026 dravr.ai
#
# Usage: apt-drop-unused-sources.sh [sources-dir]   (default /etc/apt/sources.list.d)
#
# GitHub's ubuntu-24.04 image ships a packages.microsoft.com source next to the
# Ubuntu archive. Every package CI installs (mold, clang, ripgrep, musl-tools,
# osmium-tool, Playwright's Chromium dependencies) comes from the archive, so
# that source only adds a way for apt-get update to fail: when it answers 403,
# apt reports the repository as no longer signed and exits non-zero. Each file
# naming it is deleted, whether a .list or a deb822 .sources; a missing or empty
# directory is a no-op.
set -euo pipefail

dir="${1:-/etc/apt/sources.list.d}"
[ -d "$dir" ] || exit 0

as_owner=()
[ -w "$dir" ] || as_owner=(sudo)

while IFS= read -r -d '' file; do
    if grep -q 'packages\.microsoft\.com' "$file"; then
        # The `+` form expands an empty array to nothing; bash < 4.4 calls a
        # bare "${as_owner[@]}" unbound under `set -u` and exits.
        ${as_owner[@]+"${as_owner[@]}"} rm -f -- "$file"
        echo "apt: dropped ${file} (packages.microsoft.com, unused by CI)"
    fi
done < <(find "$dir" -maxdepth 1 -type f \( -name '*.list' -o -name '*.sources' \) -print0)
