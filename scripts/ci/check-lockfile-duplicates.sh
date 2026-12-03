#!/usr/bin/env bash
# ABOUTME: Refuses a Cargo.lock in which a dravr-ecosystem crate resolves more than once, or a crate the
# ABOUTME: release binary shed is back — a text parse of the lockfile, so a bump lane runs it pre-push
#
# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) 2026 dravr.ai
#
# Why this exists:
#   Cargo treats two git tags of one crate as two packages and resolves both
#   without complaint, so a bump that moves one arm of a diamond leaves the
#   lockfile carrying the crate twice. The workspace then compiles two copies
#   and a type from one is handed to a trait from the other: E0053/E0308 with
#   nothing in the message naming the duplicate. On 2026-09-04 (carnet#323) the
#   enforme v0.1.49 bump pulled dravr-equilibre 0.2.5 while the platform still
#   pinned 0.2.4, and pierre-services/src/health_sync.rs implemented one copy's
#   trait with the other copy's types.
#
#   It reads the text cargo already wrote and runs in about a second, which is
#   what lets every bump lane refuse the push instead of discovering the split
#   twenty minutes into a gate, on a branch that cannot merge. Before this script
#   each lane counted entries for the one or two crates it moved by hand;
#   carnet#323 was a duplicate in a crate none of them counted.
#
#   It is the one definition of the gate. ci-backend's security-audit job runs it
#   on every push once `cargo tree` has resolved the graph into Cargo.lock, and
#   satellite-bump.yml reads the split crates from `--duplicates` rather than
#   keeping a membership rule of its own — when each kept one, the rule that ran
#   on every push could not see photograveur (carnet#583).
#
# Membership — a package is in the ecosystem when ANY holds:
#   - satellites.toml declares it: every stanza's `crates`, or the stanza name
#     when it has none. That is where a bare-named satellite (embacle,
#     embacle-tool-host, photograveur) is known, whatever registry it ships from;
#   - its name starts with `dravr-` — ecosystem crates nothing pins directly,
#     such as dravr-browser, arrive transitively under that prefix; or
#   - its source is a git dependency under github.com/dravr-ai/.
#   All three, so a rename, a registry move or a new transitive crate cannot slip
#   one past the gate.
#
# A duplicate is a name that owns more than one `[[package]]` block: two
#   versions, or one version from two sources — Cargo never writes the same
#   (name, version, source) triple twice, so any second block is a split graph.
#
# Usage:
#   check-lockfile-duplicates.sh [--duplicates] [path/to/Cargo.lock]
#   (default: the Cargo.lock at the root of the enclosing git repository)
#
#   --duplicates  print the name of each ecosystem crate that resolves more than
#                 once, one per line, and nothing else; exit 0 whether or not
#                 there are any. For a caller that decides what to do about a
#                 split (satellite-bump.yml's stand-down), not for a gate.
#
# Exit 0  every ecosystem crate resolves exactly once
# Exit 1  at least one resolves more than once (each is printed with every
#         version and source it holds), or the lockfile holds no ecosystem
#         crate at all — a scan that verified nothing must not report success
# Exit 2  the lockfile or satellites.toml cannot be read
#
# Portable on purpose: the runners' awk is mawk, so no gawk-only builtins.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

MODE=gate
if [ "${1:-}" = "--duplicates" ]; then
  MODE=duplicates
  shift
fi

LOCK="${1:-$(git rev-parse --show-toplevel)/Cargo.lock}"

if [ ! -r "$LOCK" ]; then
  echo "usage: $0 [--duplicates] [path/to/Cargo.lock]" >&2
  echo "cannot read lockfile '${LOCK}'" >&2
  exit 2
fi

# The declared satellites, read through satellite-pin.sh (the one reader of
# satellites.toml) from the file beside this script unless $SATELLITES_TOML
# names another. An unreadable file or one declaring nothing is exit 2: the
# gate would otherwise run on a membership rule missing every bare-named crate.
export SATELLITES_TOML="${SATELLITES_TOML:-$SCRIPT_DIR/../../satellites.toml}"
declared=" "
if ! stanzas="$("$SCRIPT_DIR/satellite-pin.sh" names)" || [ -z "$stanzas" ]; then
  echo "cannot read the declared satellites from ${SATELLITES_TOML}" >&2
  exit 2
fi
for stanza in $stanzas; do
  if ! crates="$("$SCRIPT_DIR/satellite-pin.sh" crates "$stanza")"; then
    echo "cannot read the crates of [${stanza}] in ${SATELLITES_TOML}" >&2
    exit 2
  fi
  declared="${declared}${crates} "
done

RED='\033[0;31m'; GREEN='\033[0;32m'; NC='\033[0m'

# One line per [[package]] block: name, version, source — tab-separated. A
# workspace member has no `source` line and is reported as `path`, so a crate
# that is both vendored in-tree and pulled from git still counts as two.
# Any other table header ([metadata], [[patch.unused]]) closes the block.
all_entries="$(awk '
  function flush() {
    if (in_pkg && name != "") {
      print name "\t" version "\t" (source == "" ? "path" : source)
    }
    in_pkg = 0; name = ""; version = ""; source = ""
  }
  function unquote(line) {
    sub(/^[a-z]+ = "/, "", line); sub(/"$/, "", line); return line
  }
  /^\[\[package\]\]$/ { flush(); in_pkg = 1; next }
  /^\[/               { flush(); next }
  in_pkg && /^name = "/    { name = unquote($0) }
  in_pkg && /^version = "/ { version = unquote($0) }
  in_pkg && /^source = "/  { source = unquote($0) }
  END { flush() }
' "$LOCK" | sort)"
entries="$(printf '%s\n' "$all_entries" \
  | awk -F '\t' -v declared="$declared" '
      index(declared, " " $1 " ") || $1 ~ /^dravr-/ \
        || $3 ~ /^git\+https:\/\/github\.com\/dravr-ai\// { print }')"

if [ -z "$entries" ]; then
  echo -e "${RED}❌ lockfile-duplicates: ${LOCK} holds no dravr-ecosystem crate — the scan found nothing to verify.${NC}"
  exit 1
fi

scanned="$(printf '%s\n' "$entries" | wc -l | tr -d ' ')"
dups="$(printf '%s\n' "$entries" | cut -f1 | uniq -d)"

if [ "$MODE" = duplicates ]; then
  [ -z "$dups" ] || printf '%s\n' "$dups"
  exit 0
fi

if [ -n "$dups" ]; then
  echo "::error::dravr-ecosystem duplicate(s) detected — every dravr crate must converge on one version:"
  while IFS= read -r name; do
    [ -z "$name" ] && continue
    echo -e "  ${RED}❌ ${name} resolves more than once:${NC}"
    printf '%s\n' "$entries" | awk -F '\t' -v n="$name" '$1 == n { print "       " $2 "  " $3 }'
  done <<< "$dups"
  echo "   Cargo resolves two git tags (or a tag and a registry release) of one crate as"
  echo "   two packages, and the workspace then compiles both. Move every pin of each"
  echo "   crate above to the same version in the same commit — the lockfile cannot"
  echo "   converge while one consumer still asks for the other one."
  exit 1
fi

echo -e "${GREEN}✅ lockfile-duplicates: ${scanned} dravr-ecosystem crate(s), each resolved exactly once${NC}"

# --- crypto libraries the release binary links once (carnet#471, carnet#1962) ---
# Cargo resolves a second copy of a registry crate without a word, and each
# copy links its own stack into the binary. ring and aws-lc-rs are whole
# crypto libraries. aws-lc-rs was shed on 2026-09-18 (carnet#471) and is back
# on purpose since carnet#1962: ring has no ML-KEM, and the server's own
# rustls sockets offer the post-quantum X25519MLKEM768 through aws-lc-rs. Each
# may be linked, but never at two versions — the fixture test runs the guard
# against the real lockfile in the fast gate. A name here is exact.
LINKED_ONCE="ring aws-lc-rs"

shape_failed=0
for name in $LINKED_ONCE; do
  copies="$(printf '%s\n' "$all_entries" | awk -F '\t' -v n="$name" '$1 == n { print "       " $2 "  " $3 }')"
  if [ "$(printf '%s\n' "$copies" | grep -c .)" -gt 1 ]; then
    echo "::error::${name} resolves more than once — each copy links a second crypto library (carnet#471):"
    echo -e "  ${RED}❌ ${name}:${NC}"
    printf '%s\n' "$copies"
    shape_failed=1
  fi
done
if [ "$shape_failed" -ne 0 ]; then
  echo "   Find the consumer with \`cargo tree -i <crate>@<version> -e features\` and move it to the"
  echo "   version the rest of the graph links."
  exit 1
fi

echo -e "${GREEN}✅ lockfile-linked-once: ${LINKED_ONCE} at one version each${NC}"
