#!/usr/bin/env bash
# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) 2026 dravr.ai
# ABOUTME: Fails when client code references a server-rendered key the web build strips from its catalogues
# ABOUTME: And when the web's keep-list names a key no client references — the list stays as long as its evidence

# The web build drops the keys dravr-contremaitre lists in
# strings/server-rendered-keys.txt (the platform's copy:
# packages/i18n/src/server-rendered-keys.txt) from every catalogue it ships:
# about a fifth of the catalogue, rendered only by the server, which every
# first visit used to download before it could paint. A stripped key a client
# asks for renders as the raw key string, in every language, so the strip is
# only as safe as this check: a listed key client code references must be on
# the keep-list (frontend/scripts/server-rendered-keys.keep.txt), named with
# its file here when it is not.
#
# It runs wherever a reference or the list can change: the pre-push gate
# (Tier 1k), the web CI lane, and the contremaitre bump lane before it pushes,
# since a key contremaitre newly lists may be one a client already renders.
#
# What counts as a reference, and what the scan cannot see, is documented in
# scripts/ci/server_rendered_key_refs.py, which does the reading.
#
# Usage:
#   check-server-rendered-keys.sh              # the repo's clients, from the root
#   check-server-rendered-keys.sh DIR...       # those directories, from the cwd
# Env: SERVER_RENDERED_KEYS (the list), SERVER_RENDERED_KEEP (the keep-list),
#      NATIVE_ONLY_KEYS (the native-only families; empty scans the list alone),
#      I18N_LOCALES_DIR (the catalogues those families expand against).

set -euo pipefail

RED='\033[0;31m'
GREEN='\033[0;32m'
BLUE='\033[0;34m'
NC='\033[0m'

SCRIPT_DIR="$( cd "$( dirname "${BASH_SOURCE[0]}" )" && pwd )"
PROJECT_ROOT="$( cd "$SCRIPT_DIR/../.." && pwd )"

# With no arguments this is the gate's invocation: every client tree, from the
# repo root. With arguments it scans exactly those directories in the caller's
# own working directory, which is what the test harness drives.
if [ "$#" -eq 0 ]; then
    cd "$PROJECT_ROOT"
    SOURCE_DIRS=(frontend/src)
    for dir in packages/*/src; do
        [ -d "$dir" ] && SOURCE_DIRS+=("$dir")
    done
else
    SOURCE_DIRS=("$@")
fi

LIST="${SERVER_RENDERED_KEYS:-packages/i18n/src/server-rendered-keys.txt}"
KEEP="${SERVER_RENDERED_KEEP:-frontend/scripts/server-rendered-keys.keep.txt}"
# The families only the native app renders, which the web build strips too.
# Set to empty to scan the server list alone (the check's own test does).
NATIVE="${NATIVE_ONLY_KEYS-frontend/scripts/native-only-keys.txt}"
LOCALES="${I18N_LOCALES_DIR:-packages/i18n/src/locales}"

echo -e "${BLUE}==== Server-rendered keys stay off the client ====${NC}"

NATIVE_ARGS=()
if [ -n "$NATIVE" ]; then
    NATIVE_ARGS=(--native "$NATIVE" --locales "$LOCALES")
fi
for file in "$LIST" "$KEEP" ${NATIVE:+"$NATIVE"}; do
    if [ ! -f "$file" ]; then
        echo -e "${RED}❌ Not found: $file${NC}"
        exit 1
    fi
done

if ! OUT="$(python3 "$SCRIPT_DIR/server_rendered_key_refs.py" --list "$LIST" --keep "$KEEP" ${NATIVE_ARGS[@]+"${NATIVE_ARGS[@]}"} "${SOURCE_DIRS[@]}" 2>&1)"; then
    echo "$OUT" | sed 's/^/    /'
    if grep -q "SCAN INCOMPLETE" <<< "$OUT"; then
        echo -e "${RED}❌ Scan verified nothing — no listed keys, or no source files.${NC}"
        echo -e "${RED}Fix the scan or its inputs; an empty scan is never a pass.${NC}"
    else
        echo -e "${RED}❌ The web's keep-list and the keys client code references disagree.${NC}"
        echo -e "${RED}ON THE CLIENT: the web build strips that key, so it would render as the raw key string.${NC}"
        echo -e "${RED}  Add it to ${KEEP}, with the file that needs it — or, better, give the${NC}"
        echo -e "${RED}  client its own key in dravr-contremaitre and leave the server's alone.${NC}"
        echo -e "${RED}KEEP-LIST: the entry keeps bytes in the first-paint bundle that nothing reads. Drop it.${NC}"
    fi
    exit 1
fi

# Grep for the success marker, never for the absence of a finding: a crashed
# scan produces no findings either.
if ! grep -q "REFERENCES AGREE" <<< "$OUT"; then
    echo "$OUT" | sed 's/^/    /'
    echo -e "${RED}❌ Scan did not report success — treating as failure.${NC}"
    exit 1
fi

grep -v "REFERENCES AGREE" <<< "$OUT" | sed 's/^/    /'
echo -e "${GREEN}✅ No client references a server-rendered key the web build strips${NC}"
exit 0
