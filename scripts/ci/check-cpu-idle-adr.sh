#!/bin/bash
# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) 2026 dravr.ai
# ABOUTME: Fails CI when a Cloud Run cpu_idle=false (instance-based billing) cites no ADR of its own
# ABOUTME: Instance-based billing keeps CPU always-on (costly) — each site must name the ADR that owns it, one ADR per site

# Cloud Run `cpu_idle = false` switches a service from request-based to
# instance-based billing: CPU stays allocated between requests, so the
# service bills for every minute an instance is up, idle or not. That is a
# deliberate, expensive tradeoff (it once drove a ~$210/mo dev bill, and in
# Nov 2026 ~CA$78/mo on a frontend that was busy 2.5% of the time). It is only
# acceptable when an ADR names the service and what owns the floor.
#
# This gate finds every real `cpu_idle = false` (or `cpu_throttling = false`)
# assignment in infra/**/*.tf and requires an `ADR-<n>` reference in the
# comment lines immediately above it. An ADR may own one site only: the same
# number above two sites fails, because that is how a service borrows another
# service's decision to pass this gate (the frontend once cited ADR-019, whose
# owner was the API's Copilot runner; carnet#1352). Whether the cited ADR is
# still true is the ADR drift report's job, not this grep's. Comment lines that
# merely *mention* cpu_idle=false are ignored — only assignments are checked.
#
# Usage: check-cpu-idle-adr.sh [root] — root defaults to the repository.

set -euo pipefail

RED='\033[0;31m'
GREEN='\033[0;32m'
BLUE='\033[0;34m'
NC='\033[0m'

SCRIPT_DIR="$( cd "$( dirname "${BASH_SOURCE[0]}" )" && pwd )"
PROJECT_ROOT="${1:-$( cd "$SCRIPT_DIR/../.." && pwd )}"
cd "$PROJECT_ROOT"

echo -e "${BLUE}==== Cloud Run instance-based billing ADR gate ====${NC}"

# Fail closed: a root with no infra/ is a mistyped root or a broken checkout,
# never a pass.
if [ ! -d infra ]; then
    echo -e "${RED}❌ No infra/ directory under $PROJECT_ROOT — nothing was checked${NC}"
    exit 1
fi

# How many comment lines above the assignment to scan for an ADR reference.
CONTEXT_LINES=8

FAILED=0
# One "ADR-<n> file:line" row per ADR cited at a site, to find shared ADRs.
CITED="$(mktemp)"
trap 'rm -f "$CITED"' EXIT

# Find actual assignments (not comments): a line where cpu_idle / cpu_throttling
# is set to false, whose first non-space character is not '#'.
while IFS=: read -r file line _; do
    [ -z "$file" ] && continue
    # Gather the CONTEXT_LINES comment lines above plus the assignment line itself.
    start=$(( line - CONTEXT_LINES ))
    [ "$start" -lt 1 ] && start=1
    adrs=$(sed -n "${start},${line}p" "$file" | grep -oE 'ADR-[0-9]+' | sort -u || true)
    if [ -n "$adrs" ]; then
        echo -e "${GREEN}  OK — $file:$line references $(echo "$adrs" | tr '\n' ' ')${NC}"
        for adr in $adrs; do echo "$adr $file:$line" >>"$CITED"; done
    else
        echo -e "${RED}  ❌ $file:$line sets instance-based billing with no ADR reference within ${CONTEXT_LINES} lines above${NC}"
        FAILED=1
    fi
done < <(grep -rnE '^[[:space:]]*(cpu_idle|cpu_throttling)[[:space:]]*=[[:space:]]*false' infra --include='*.tf' 2>/dev/null || true)

shared=$(cut -d' ' -f1 "$CITED" | sort | uniq -d)
for adr in $shared; do
    echo -e "${RED}  ❌ $adr is cited above more than one cpu_idle=false site: $(grep "^$adr " "$CITED" | cut -d' ' -f2 | tr '\n' ' ')${NC}"
    FAILED=1
done

if [ "$FAILED" -ne 0 ]; then
    echo -e "${RED}❌ Each instance-based Cloud Run billing site must cite its own ADR (e.g. 'ADR-019') in an adjacent comment.${NC}"
    echo -e "${RED}   cpu_idle=false bills CPU while idle — record the decision in an ADR naming this service, or switch to request-based billing.${NC}"
    exit 1
fi

echo -e "${GREEN}✅ Every instance-based billing site cites an ADR of its own${NC}"
exit 0
