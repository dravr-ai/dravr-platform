#!/usr/bin/env bash
# ABOUTME: Refuses a dev deploy whose commit is not on main or predates the build floor (carnet#1347)
# ABOUTME: Exit 0 = deployable, 1 = refused, 2 = misuse; fails closed, unlike the rollback guard
#
# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) 2026 dravr.ai
#
# Two rules every dev deploy and redeploy (publish-images.yml deploy-dev,
# deploy-gcp.yml) answers before it touches dev:
#
#   on main  Only commits CI validated on main may serve dev, so a sha that is
#            not an ancestor of origin/main is refused.
#   floor    The key rotation of carnet#1347 (2026-11-30) re-encrypted dev's
#            data under keys a build older than 937636036 cannot read. Such a
#            build must never serve dev again, as a deploy or as a rollback, so
#            a sha that does not descend from the floor is refused.
#
# Fails closed: a sha git cannot find is a refusal. That is the opposite of
# check-deploy-ancestry.sh, which skips only what git can prove is a rollback,
# because a wrong skip there costs a deploy and a wrong pass here costs dev.
#
# Usage:
#   check-build-floor.sh <sha> [floor]
#
#   sha    the commit the deploy rolls, 40 lowercase hex characters
#   floor  the oldest deployable commit (default: the carnet#1347 floor)
#
# Runs in this repository's checkout, which must hold main as
# refs/remotes/origin/main with commits back to the floor (actions/checkout
# with fetch-depth 0 and filter tree:0 is enough).
set -euo pipefail

BUILD_FLOOR="937636036291d327ba9d25a069148fd855cd3051"

sha="${1:-}"
floor="${2:-$BUILD_FLOOR}"
main="refs/remotes/origin/main"

if [[ ! "$sha" =~ ^[0-9a-f]{40}$ ]]; then
  echo "usage: $0 <sha> [floor]" >&2
  echo "the sha must be 40 lowercase hex characters, got '${sha}'" >&2
  exit 2
fi
if ! git rev-parse --verify --quiet "$main" >/dev/null; then
  echo "no ${main} in this checkout ($(pwd)): fetch main's history first" >&2
  exit 2
fi
if ! git cat-file -e "${floor}^{commit}" 2>/dev/null; then
  echo "refused: the build floor ${floor} is not in the fetched history, so ${sha} cannot be shown to descend from it"
  exit 1
fi

if ! git cat-file -e "${sha}^{commit}" 2>/dev/null \
   || ! git merge-base --is-ancestor "$sha" "$main"; then
  echo "refused: ${sha} is not an ancestor of main"
  exit 1
fi
if ! git merge-base --is-ancestor "$floor" "$sha"; then
  echo "refused: ${sha} predates the build floor ${floor} (carnet#1347): a build older than the key rotation cannot read dev's data"
  exit 1
fi

echo "deployable: ${sha} is on main ($(git rev-parse "$main") is the tip) and descends from the build floor ${floor}"
