#!/usr/bin/env bash
# ABOUTME: Refreshes the disposable e-mail domains self-serve sign-up refuses from their public source
# ABOUTME: Writes crates/pierre-services/src/disposable_domains.txt with the source, commit and licence in its header
#
# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) 2026 dravr.ai
#
# Usage: scripts/setup/refresh-disposable-domains.sh
set -euo pipefail

REPO="disposable-email-domains/disposable-email-domains"
OUT="$(cd "$(dirname "$0")/../.." && pwd)/crates/pierre-services/src/disposable_domains.txt"
# A list shorter than this is a broken download, never an upstream cleanup.
MIN_DOMAINS=10000

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

curl -fsS -o "$work/commit.json" "https://api.github.com/repos/$REPO/commits/main"
sha="$(jq -er .sha "$work/commit.json")"
day="$(jq -er '.commit.committer.date[0:10]' "$work/commit.json")"
base="https://raw.githubusercontent.com/$REPO/$sha"
curl -fsS -o "$work/list" "$base/disposable_email_blocklist.conf"
curl -fsS -o "$work/licence" "$base/LICENSE.txt"
head -1 "$work/licence" | grep -q '^CC0 1.0 Universal' ||
  { echo "the source's licence is no longer CC0 1.0: $(head -1 "$work/licence")" >&2; exit 1; }

LC_ALL=C sort -u "$work/list" >"$work/domains"
count="$(wc -l <"$work/domains" | tr -d ' ')"
if [[ "$count" -lt "$MIN_DOMAINS" ]]; then
  echo "only $count domains downloaded, at least $MIN_DOMAINS expected" >&2
  exit 1
fi
if grep -nEv '^[a-z0-9-]+(\.[a-z0-9-]+)+$' "$work/domains" >&2; then
  echo "the lines above are not domains" >&2
  exit 1
fi

{
  echo "# Disposable e-mail domains, one per line, lowercase, sorted. Self-serve sign-up refuses them and their subdomains."
  echo "# Source: https://github.com/$REPO (disposable_email_blocklist.conf)"
  echo "# Commit: $sha ($day)"
  echo "# Licence: CC0 1.0 Universal (public domain dedication)"
  echo "# Refresh: scripts/setup/refresh-disposable-domains.sh"
  cat "$work/domains"
} >"$OUT"
echo "$count disposable domains at $sha ($day)"
