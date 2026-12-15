#!/usr/bin/env bash
# ABOUTME: Fixture test for pre-push-validate.sh tier selection — one changed file per case,
# ABOUTME: asserting which client tiers the gate selects and, for a Rust-only diff, that it selects none.
#
# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) 2026 dravr.ai
#
# Tier selection is the part of the gate nothing else covers: a tier that fails
# to run reports nothing, so the push is green over a diff CI reds. Each case
# builds a throwaway repo with a base commit, applies ONE changed file as HEAD,
# runs the real validator there and asserts on its own output.
#
# The throwaway is what makes this seconds rather than minutes: PROJECT_ROOT
# resolves to it, so the tiers invoke the no-op stubs written below instead of
# the real frontend/design-system suites. Each stub stands in for a
# script that carries its own coverage; what is under test here is which tiers
# the classification selects, not what those scripts do.
set -euo pipefail
# The gate reads these from the caller's shell; each case sets the one it tests.
unset REMOTE_TRIGGER_LOCAL REMOTE_TRIGGER CLAUDE_CODE_REMOTE CLAUDE_CODE_REMOTE_SESSION_ID

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
UNDER_TEST="${UNDER_TEST:-$SCRIPT_DIR/pre-push-validate.sh}"

ROOT="$(mktemp -d)"
trap 'rm -rf "$ROOT"' EXIT
OUT="$ROOT/validator.out"
LAST_EXIT=0
# Every cargo command the gate runs, as the stub cargo logs it (see make_repo).
export CARGO_LOG="$ROOT/cargo.log"

failures=0
pass() { echo "  ✅ $1"; }
fail() { echo "  ❌ $1"; failures=$((failures + 1)); }

# Every fixture repo is addressed by path, and `git -C ""` is a documented
# no-op: an unset path silently runs `git add -A` and `git commit` in the
# developer's own repository instead. Nothing here touches a directory that is
# not a throwaway under $ROOT.
require_fixture() {
  case "${1:-}" in
    "$ROOT"/*) [ -d "$1/.git" ] && return 0 ;;
  esac
  echo "❌ not a fixture repo under $ROOT: '${1:-}'" >&2
  exit 1
}

# Every helper the validator invokes, stubbed as a no-op so the tier body it
# guards runs and returns. Tiers 1b-recovery, 1e-move and 1o are invoked with no existence
# guard (as is 1o-pipes, whenever a scripts/ci script changes), so without
# their stubs a diff aborts there and every later assertion passes vacuously. Tier 4 is the exception to the pattern: it calls no script,
# so it is stubbed by its inputs instead — a package test file for its count
# guard and a `bun` on PATH for the two scripts it runs.
STUBS="check-inline-paths.sh architectural-validation.sh check-contremaitre-sync.sh \
check-phantom-surfaces.sh check-turn-envelope.sh check-moved-symbols.sh check-backend-pairs.sh \
pre-push-frontend-tests.sh design-system-validation.sh check-workflow-test-targets.sh \
check-merge-risk.sh check-unused-deps.sh check-actions-lock.sh check-actions-lock.test.sh \
check-pipe-grep.sh check-pipe-grep.test.sh check-server-tls-backend.sh check-server-tls-backend.test.sh \
check-recovery-redirects.sh check-recovery-redirects.test.sh"

make_repo() {
  local dir
  dir="$(mktemp -d "$ROOT/case-XXXXXX")"
  mkdir -p "$dir/src" "$dir/scripts/ci"
  git -C "$dir" init -q
  git -C "$dir" config user.email test@example.com
  git -C "$dir" config user.name test
  printf '[package]\nname = "probe"\nversion = "0.0.0"\nedition = "2021"\n' >"$dir/Cargo.toml"
  printf 'pub fn probe() {}\n' >"$dir/src/lib.rs"
  local stub
  for stub in $STUBS; do
    printf '#!/bin/sh\nexit 0\n' >"$dir/scripts/ci/$stub"
    chmod +x "$dir/scripts/ci/$stub"
  done
  # The base resolver is not a stub: the validator sources it to pick the base
  # every tier diffs against, so the fixture runs the real rule.
  cp "$SCRIPT_DIR/gate-base-ref.sh" "$dir/scripts/ci/gate-base-ref.sh"
  cp "$SCRIPT_DIR/server-suites.sh" "$dir/scripts/ci/server-suites.sh"
  # Not a stub either: Tier 1f reads its probe crates from it, the list the cloud run checks.
  cp "$SCRIPT_DIR/remote-compile-gate.sh" "$dir/scripts/ci/remote-compile-gate.sh"
  mkdir -p "$dir/.build/validation"
  # The branch CI proof answers from FIXTURE_PROVEN (the tiers a case declares proven)
  # rather than GitHub, and proves nothing by default, as a branch never pushed does.
  # Tier 1f's unit check answers from it the same way, by crate name.
  # Single quotes on purpose: the stubs expand their variables when they run, not here.
  # shellcheck disable=SC2016
  printf '#!/bin/sh\ncase " ${FIXTURE_PROVEN:-} " in *" $2 "*) echo "proven by branch CI: fixture"; exit 0 ;; esac\necho "no proof: fixture"\nexit 1\n' \
    >"$dir/.build/validation/branch-ci-proof.sh"
  chmod +x "$dir/.build/validation/branch-ci-proof.sh"
  # shellcheck disable=SC2016
  printf '#!/bin/sh\ncase " ${FIXTURE_PROVEN:-} " in *" $1 "*) echo "covered: fixture"; exit 0 ;; esac\necho "not covered: fixture"\nexit 1\n' \
    >"$dir/scripts/ci/no-default-unit.sh"
  chmod +x "$dir/scripts/ci/no-default-unit.sh"
  # Tier 1-shared runs the .build submodule's validate.sh on every push and
  # fails closed when it is missing, so the fixture carries a no-op in its place.
  printf '#!/bin/sh\nexit 0\n' >"$dir/.build/validation/validate.sh"
  chmod +x "$dir/.build/validation/validate.sh"
  # Tier 4 counts the shared-package suites first and fails when it finds none,
  # so a packages/ diff needs one to reach the tier body at all. The two scripts
  # it then runs are real commands rather than scripts/ci helpers, so `bun` is
  # stubbed on PATH the way the helpers above are stubbed on disk.
  mkdir -p "$dir/packages/probe/__tests__" "$dir/.stubbin"
  printf 'export {};\n' >"$dir/packages/probe/__tests__/probe.test.ts"
  printf '{"scripts":{"typecheck:packages":"true","test:packages":"true"}}\n' >"$dir/package.json"
  printf '#!/bin/sh\nexit 0\n' >"$dir/.stubbin/bun"
  chmod +x "$dir/.stubbin/bun"
  # No case compiles: cargo is a stub that logs its arguments outside the fixture and
  # succeeds, so a compile is proven by its logged command and its absence by an empty log.
  # shellcheck disable=SC2016
  printf '#!/bin/sh\n[ "$1" = --version ] && { echo "cargo 1.97.0"; exit 0; }\necho "$*" >>"$CARGO_LOG"\n' \
    >"$dir/.stubbin/cargo"
  chmod +x "$dir/.stubbin/cargo"
  git -C "$dir" add -A
  git -C "$dir" commit -qm base
  printf '%s\n' "$dir"
}

# Applies one changed file as HEAD and runs the validator in that repo.
# $1 = repo dir, $2 = path inside it, $3 = file contents.
run_change() {
  local dir="$1" path="$2" body="$3"
  require_fixture "$dir"
  mkdir -p "$dir/$(dirname "$path")"
  printf '%s\n' "$body" >"$dir/$path"
  git -C "$dir" add -A
  git -C "$dir" commit -qm "change $path"
  run_gate "$dir"
}

# Runs the validator on the repo's HEAD as it stands. $1 = repo dir.
run_gate() {
  local code=0
  require_fixture "$1"
  : >"$CARGO_LOG"
  ( cd "$1" && PATH="$1/.stubbin:$PATH" "$UNDER_TEST" ) >"$OUT" 2>&1 || code=$?
  LAST_EXIT="$code"
}

dump() { sed 's/^/      /' "$OUT"; }

expect_contains() { # $1 = label, $2 = literal the output must carry
  if grep -qF -- "$2" "$OUT"; then pass "$1"; else
    fail "$1 (output is missing: $2)"
    dump
  fi
}

expect_absent() { # $1 = label, $2 = literal the output must NOT carry
  if grep -qF -- "$2" "$OUT"; then
    fail "$1 (output carries: $2)"
    dump
  else pass "$1"; fi
}

expect_exit() { # $1 = label, $2 = expected exit code
  if [ "$LAST_EXIT" = "$2" ]; then pass "$1"; else
    fail "$1 (exit $LAST_EXIT, expected $2)"
    dump
  fi
}

expect_compiled() { # $1 = label, $2 = the cargo command the gate must have run
  if grep -qF -- "$2" "$CARGO_LOG"; then pass "$1"; else
    fail "$1 (cargo never ran: $2)"
    dump
  fi
}

expect_no_compile() { # $1 = label; only clippy and check compile, fmt does not
  if grep -qE '^(clippy|check|build|test)( |$)' "$CARGO_LOG"; then
    fail "$1 (cargo ran: $(cat "$CARGO_LOG"))"
    dump
  else pass "$1"; fi
}

expect_marker() { # $1 = label, $2 = repo dir, $3 = plain | deferred | none
  local marker="$2/.git/validation-passed" line="" want
  require_fixture "$2"
  [ ! -f "$marker" ] || line="$(cat "$marker")"
  want="^[0-9]+ $(git -C "$2" rev-parse HEAD)$"
  case "$3" in
    none) want='^$' ;;
    deferred) want="${want%$} deferred$" ;;
  esac
  if [[ "$line" =~ $want ]]; then pass "$1"; else
    fail "$1 (marker is '$line', expected $3)"
    dump
  fi
}

# What the push hook says of the marker the gate just wrote.
# $1 = label, $2 = repo dir, $3 = destination ref, $4 = expected exit, $5 = literal it must print
expect_hook() {
  local sha code=0 said
  require_fixture "$2"
  sha="$(git -C "$2" rev-parse HEAD)"
  said="$(cd "$2" && printf 'refs/heads/probe %s %s %040d\n' "$sha" "$3" 0 \
    | PATH="$2/.stubbin:$PATH" bash "$SCRIPT_DIR/../../.build/hooks/pre-push" 2>&1)" || code=$?
  if [ "$code" = "$4" ] && grep -qF -- "$5" <<<"$said"; then pass "$1"; else
    fail "$1 (exit $code, expected $4 and: $5)"
    sed 's/^/      /' <<<"$said"
  fi
}

echo "pre-push-validate.sh tier-selection fixture tests"

# 1. A locale-only diff. The web app reads its whole string catalogue out of
#    packages/i18n, so both web tiers (frontend and design system) must run
#    even though frontend/ was not touched. The SDK does not import it, so Tier 6 must not.
echo "  case 1: packages/i18n/src/locales only"
dir="$(make_repo)"
run_change "$dir" packages/i18n/src/locales/en/translation.json '{"common":{"probe":"probe"}}'
expect_contains "locale diff runs the frontend tier" "Tier 5: Frontend Validation"
expect_contains "locale diff runs the design system tier" "Tier 5b: Design System Validation"
expect_absent "locale diff leaves the SDK tier alone" "Tier 6: SDK Validation"
expect_contains "the echo block names the package" "Changed packages: i18n"
expect_contains "the echo block shows why the web tier ran" "Frontend: false (tier runs: true)"
expect_contains "the catalogue flag still reaches Tier 1b" "Tier 1b: Contremaitre Coupling Sync"
expect_contains "the shared-package flag still reaches Tier 1d" "Tier 1d: Turn Envelope Convergence"
expect_contains "the Merge-Risk tier runs whatever the diff touches" "Tier 1o: Merge-Risk one-way doors"
expect_contains "the recovery-redirect tier runs whatever the diff touches" "Tier 1b-recovery: Recovery redirects"
expect_exit "locale diff passes" 0

# 2. packages/mcp-types is the SDK's alone — no client imports it, so widening
#    every shared package to every client tier would fail here.
echo "  case 2: packages/mcp-types only"
dir="$(make_repo)"
run_change "$dir" packages/mcp-types/src/tools.ts "export const PROBE_TOOL = 'probe';"
expect_contains "mcp-types diff runs the SDK tier" "Tier 6: SDK Validation"
expect_contains "the echo block shows why the SDK tier ran" "SDK: false (tier runs: true)"
expect_absent "mcp-types diff leaves the frontend tier alone" "Tier 5: Frontend Validation"
expect_contains "the mcp-types flag still reaches Tier 1b" "Tier 1b: Contremaitre Coupling Sync"
expect_exit "mcp-types diff passes" 0

# 3. design-system-validation.sh reads packages/shared-constants/src/design-system.ts,
#    so that file changing must run the gate that consumes it.
echo "  case 3: packages/shared-constants only"
dir="$(make_repo)"
run_change "$dir" packages/shared-constants/src/design-system.ts "export const PROBE_TOKEN = '#0f172a';"
expect_contains "shared-constants diff runs the design system tier" "Tier 5b: Design System Validation"
expect_contains "shared-constants diff runs the frontend tier" "Tier 5: Frontend Validation"
expect_contains "the echo block names the package" "Changed packages: shared-constants"
expect_exit "shared-constants diff passes" 0

# 4. api-client feeds the web app, and its own flag drives Tier 1c.
echo "  case 4: packages/api-client only"
dir="$(make_repo)"
run_change "$dir" packages/api-client/src/domains/probe.ts "export const probeEndpoint = '/api/probe';"
expect_contains "api-client diff runs the frontend tier" "Tier 5: Frontend Validation"
expect_contains "the api-client flag still reaches Tier 1c" "Tier 1c: Phantom Surface Detection"
expect_contains "the echo block names the package" "Changed packages: api-client"
expect_exit "api-client diff passes" 0

# 5. A web-only diff stays web-only: the fix follows the dependency edge, it
#    does not make every client tier run for every client diff.
echo "  case 5: frontend/ only"
dir="$(make_repo)"
run_change "$dir" frontend/src/App.tsx "export const App = () => null;"
expect_contains "frontend diff runs the frontend tier" "Tier 5: Frontend Validation"
expect_contains "the echo block reads true for its own directory" "Frontend: true (tier runs: true)"
expect_absent "frontend diff names no changed package" "Changed packages:"
expect_exit "frontend diff passes" 0

# 6. The cost guard. A Rust-only push pays no client tier — this fails the
#    moment anyone makes one of them unconditional.
echo "  case 6: Rust source only"
dir="$(make_repo)"
run_change "$dir" src/lib.rs "$(printf 'pub fn probe() {}\n\npub fn probe_two() {}')"
expect_contains "Rust diff still runs the formatting tier" "Tier 0: Code Formatting"
expect_contains "Rust diff still runs the moved-symbol tier" "Tier 1e-move: moved-symbol importer check"
expect_absent "Rust diff pays no frontend tier" "Tier 5: Frontend Validation"
expect_absent "Rust diff pays no SDK tier" "Tier 6: SDK Validation"
expect_absent "Rust diff names no changed package" "Changed packages:"
expect_absent "Rust source outside tests/ pays no workflow-target tier" "Tier 1m: Workflow test targets"
expect_exit "Rust diff passes" 0

# 7. One base for every tier. The validator resolves its base through
#    gate-base-ref.sh and exports it, so a gate it calls with no argument (the
#    agent-vocabulary tier) diffs against the same commit as the gates it hands
#    $BASE_REF to. The fixture has no origin/main, so the rule lands on HEAD~1.
echo "  case 7: the base reaches a gate called without one"
dir="$(make_repo)"
# Single quotes on purpose: the stub expands the variable when it runs, not here.
printf '#!/bin/sh\necho "vocabulary-base=${GATE_BASE_REF:-unset}"\n' >"$dir/scripts/ci/check-agent-vocabulary.sh"
chmod +x "$dir/scripts/ci/check-agent-vocabulary.sh"
git -C "$dir" add -A
git -C "$dir" commit -qm "vocabulary stub"
base_sha="$(git -C "$dir" rev-parse HEAD)"
run_change "$dir" frontend/src/App.tsx "export const App = () => null;"
expect_contains "the argument-less vocabulary gate reads the exported base" "vocabulary-base=$base_sha"
expect_exit "the base-propagation case passes" 0

# 8. Fail closed. A checkout whose .build submodule was never initialised has no
#    validate.sh, and a push from it must stop rather than skip the shared scans.
echo "  case 8: .build submodule missing"
dir="$(make_repo)"
rm -rf "$dir/.build"
run_change "$dir" src/lib.rs "$(printf 'pub fn probe() {}\n\npub fn probe_three() {}')"
expect_contains "a missing validate.sh names the fix" "validate.sh missing — run: git submodule update --init --recursive"
expect_exit "a missing validate.sh fails the push" 1

# 8. A workflow-only diff. No Rust, client or package flag is set, so the
#    workflow-target tier is the only thing that reads it: a --test flag naming
#    a moved test file must be caught here, before the cron lane that runs it.
echo "  case 8: .github/workflows only"
dir="$(make_repo)"
run_change "$dir" .github/workflows/probe.yml "name: probe"
expect_contains "workflow diff runs the workflow-target tier" "Tier 1m: Workflow test targets"
expect_absent "workflow diff pays no frontend tier" "Tier 5: Frontend Validation"
expect_exit "workflow diff passes" 0

# 9. The tier's verdict reaches the push: a failing check fails the validator.
echo "  case 9: workflow diff, check reports a dead target"
dir="$(make_repo)"
printf '#!/bin/sh\necho "UNRESOLVED probe"\nexit 1\n' >"$dir/scripts/ci/check-workflow-test-targets.sh"
run_change "$dir" .github/workflows/probe.yml "name: probe"
expect_contains "a dead target names the failure" "FAIL: a workflow runs a cargo test target the workspace does not have!"
expect_exit "a dead target fails the push" 1

# 10. The root manifest. Its `overrides` pin react and react-dom for every
#     workspace, so a bump there moves the web app and the shared packages with
#     neither directory in the diff. The SDK is not a workspace, so its tier
#     stays out.
echo "  case 10: root package.json only"
dir="$(make_repo)"
run_change "$dir" package.json '{"scripts":{"typecheck:packages":"true","test:packages":"true"},"overrides":{"react":"19.2.3"}}'
expect_contains "root manifest diff runs the frontend tier" "Tier 5: Frontend Validation"
expect_absent "root manifest diff leaves the SDK tier alone" "Tier 6: SDK Validation"
expect_contains "the echo block shows why the client tiers ran" "Root manifest: true"
expect_exit "root manifest diff passes" 0

# 11. The root lockfile, which a dependency bump moves on its own.
echo "  case 11: root bun.lock only"
dir="$(make_repo)"
run_change "$dir" bun.lock '{"lockfileVersion":1,"workspaces":{}}'
expect_contains "root lockfile diff runs the frontend tier" "Tier 5: Frontend Validation"
expect_absent "root lockfile diff leaves the SDK tier alone" "Tier 6: SDK Validation"
expect_exit "root lockfile diff passes" 0

# 12. A nested manifest is its own workspace's, not the root's.
echo "  case 12: frontend/package.json only"
dir="$(make_repo)"
run_change "$dir" frontend/package.json '{"name":"probe-frontend"}'
expect_contains "the nested manifest reads as not the root one" "Root manifest: false"
expect_exit "web manifest diff passes" 0

# 13. Tier 1o takes the base as given, not the HEAD~1 fallback. It judges
#     commit messages, and the tip's message alone is not the push's. The
#     fixture has no origin/main, so every other tier lands on HEAD~1 while
#     this one must still be handed origin/main. GATE_BASE_REF is emptied for
#     the run so a value inherited from a caller cannot stand in for the rule.
echo "  case 13: Tier 1o is handed the push's own base"
dir="$(make_repo)"
# Single quotes on purpose: the stub expands its argument when it runs, not here.
printf '#!/bin/sh\necho "merge-risk-base=$1"\n' >"$dir/scripts/ci/check-merge-risk.sh"
chmod +x "$dir/scripts/ci/check-merge-risk.sh"
git -C "$dir" add -A
git -C "$dir" commit -qm "merge-risk stub"
GATE_BASE_REF="" run_change "$dir" README.md "probe"
expect_contains "Tier 1o receives origin/main, not the fallback" "merge-risk-base=origin/main"
expect_absent "Tier 1o never receives the HEAD~1 fallback" \
  "merge-risk-base=$(git -C "$dir" rev-parse HEAD~1)"
expect_exit "the base-as-given case passes" 0

# 14. A manifest diff runs the unused-dependency tier; a client diff does not.
echo "  case 14: Cargo.toml only"
dir="$(make_repo)"
run_change "$dir" Cargo.toml "$(printf '[package]\nname = "probe"\nversion = "0.0.1"\nedition = "2021"')"
expect_contains "manifest diff runs the unused-dependency tier" "Tier 1p: Unused dependencies"
expect_contains "manifest diff runs the server TLS backend tier" "Tier 1n-tls: Server TLS backend"
expect_exit "manifest diff passes" 0
dir="$(make_repo)"
run_change "$dir" crates/probe/src/lib.rs "pub fn probe() {}"
expect_contains "crate source diff runs the unused-dependency tier" "Tier 1p: Unused dependencies"
dir="$(make_repo)"
run_change "$dir" frontend/src/App.tsx "export const App = () => null;"
expect_absent "frontend diff pays no unused-dependency tier" "Tier 1p: Unused dependencies"
expect_absent "frontend diff pays no server TLS backend tier" "Tier 1n-tls: Server TLS backend"

# 15. The tier's verdict reaches the push.
echo "  case 15: Cargo.toml diff, the gate reports an unused dependency"
dir="$(make_repo)"
printf '#!/bin/sh\necho "unused dependency probe"\nexit 1\n' >"$dir/scripts/ci/check-unused-deps.sh"
run_change "$dir" Cargo.toml "$(printf '[package]\nname = "probe"\nversion = "0.0.2"\nedition = "2021"')"
expect_contains "an unused dependency names the failure" "FAIL: a crate declares a dependency its code never names"
expect_exit "an unused dependency fails the push" 1

# 16. A workflow or composite diff runs the lockfile tier; a client diff does
# not. The tier must not read the developer's own session as remote.
echo "  case 16: workflow and composite diffs"
dir="$(make_repo)"
run_change "$dir" .github/workflows/probe.yml "name: probe"
expect_contains "workflow diff runs the lockfile tier" "Tier 1q: Workflow lockfile"
expect_exit "workflow diff passes" 0
dir="$(make_repo)"
run_change "$dir" .github/actions/probe/action.yml "name: probe"
expect_contains "composite diff runs the lockfile tier" "Tier 1q: Workflow lockfile"
dir="$(make_repo)"
run_change "$dir" .gitattributes ".claude/skills export-ignore"
expect_contains ".gitattributes diff runs the lockfile tier" "Tier 1q: Workflow lockfile"
dir="$(make_repo)"
run_change "$dir" frontend/src/App.tsx "export const App = () => null;"
expect_absent "frontend diff pays no lockfile tier" "Tier 1q: Workflow lockfile"

# 17. The lockfile verdict reaches the push; a remote session defers to CI.
echo "  case 17: workflow diff, the lockfile gate reports a finding"
dir="$(make_repo)"
printf '#!/bin/sh\necho "not-pinned: probe"\nexit 1\n' >"$dir/scripts/ci/check-actions-lock.sh"
run_change "$dir" .github/workflows/probe.yml "name: probe"
expect_contains "an unlocked workflow names the failure" "FAIL: .github/workflows/actions.lock does not cover"
expect_exit "an unlocked workflow fails the push" 1
dir="$(make_repo)"
printf '#!/bin/sh\necho "not-pinned: probe"\nexit 1\n' >"$dir/scripts/ci/check-actions-lock.sh"
require_fixture "$dir"
mkdir -p "$dir/.github/workflows"
printf 'name: probe\n' >"$dir/.github/workflows/probe.yml"
git -C "$dir" add -A
git -C "$dir" commit -qm "change workflow"
code=0
( cd "$dir" && CLAUDE_CODE_REMOTE=true PATH="$dir/.stubbin:$PATH" "$UNDER_TEST" ) >"$OUT" 2>&1 || code=$?
LAST_EXIT="$code"
expect_contains "a remote session names the lane that checks instead" "runs this check on the push"
expect_exit "a remote session does not fail on the missing tool" 0

# A fixture whose compile tiers can be proven: the real verdict script, on branch $1. The
# remote-trigger skill is there and answers that a cloud run can be sent and that the machine is
# idle, so a gate that asks it anything compiles, and leaves a trace in $ROOT/skill.log.
compile_repo() {
  local dir
  dir="$(make_repo)"
  cp "$SCRIPT_DIR/../../.build/validation/remote-verdict.sh" "$dir/.build/validation/remote-verdict.sh"
  mkdir -p "$dir/.claude/skills/remote-trigger"
  printf '#!/bin/sh\necho "$1" >>"%s"\n[ "$1" = available ]\n' "$ROOT/skill.log" \
    >"$dir/.claude/skills/remote-trigger/remote-trigger.sh"
  # The push hook reads the marker only in a repo that carries the gate at this path.
  printf '#!/bin/sh\nexit 0\n' >"$dir/scripts/ci/pre-push-validate.sh"
  git -C "$dir" add -A
  git -C "$dir" commit -qm "verdict script and the remote-trigger skill"
  git -C "$dir" checkout -qB "$1"
  printf '%s\n' "$dir"
}
record_clean() { # $1 = repo dir: a compile-gate CLEAN for HEAD's tree
  require_fixture "$1"
  printf 'verdict=CLEAN\nscope=compile-gate\nfeatures=--all-features\ntree=%s\n' \
    "$(git -C "$1" rev-parse 'HEAD^{tree}')" >"$(git -C "$1" rev-parse --absolute-git-dir)/remote-verdict"
}
SERVER_TEST=crates/pierre-server/tests/it/probe.rs
SERVER_CLIPPY="clippy -p pierre_mcp_server --test it --all-features"
PROBE_SRC=crates/pierre-auth/src/lib.rs
PROBE_CHECK="check -p pierre-auth --no-default-features"
: >"$ROOT/skill.log"

# 18. A proof for HEAD's exact tree skips Tier 1e, and its marker is plain.
echo "  case 18: changed server test, proven"
dir="$(compile_repo main)"
run_change "$dir" "$SERVER_TEST" "#[test] fn probe() {}"
record_clean "$dir"
run_gate "$dir"
expect_contains "a CLEAN for HEAD's tree skips the compile" "skipped: cloud compile-gate CLEAN covers HEAD's tree"
expect_no_compile "a covered push compiles nothing"
expect_absent "a covered push gets no clippy advice" "NOT COVERED HERE — clippy"
expect_exit "a covered push passes" 0
expect_marker "a covered push is not deferred" "$dir" plain
# No cloud verdict, but branch CI linted the workspace on this tree: the other proof.
dir="$(compile_repo main)"
export FIXTURE_PROVEN="1e"
run_change "$dir" "$SERVER_TEST" "#[test] fn probe() {}"
unset FIXTURE_PROVEN
expect_contains "the tier says why the cloud verdict did not cover it" "cloud clippy: no cloud verdict recorded"
expect_contains "a branch CI proof skips the compile" "skipped: branch CI linted the whole workspace on this tree"
expect_no_compile "a proven push compiles nothing"
expect_exit "a proven push passes" 0
expect_marker "a proven push is not deferred" "$dir" plain
# A crate neither tier compiles for: nothing to prove, so main and a branch both pass with a
# plain marker, and the closing advice names the cloud run, never a local cargo clippy.
for branch in main claude/probe; do
  dir="$(compile_repo "$branch")"
  run_change "$dir" crates/probe/src/lib.rs "pub fn probe() {}"
  expect_contains "uncovered clippy advice names the cloud run ($branch)" ".claude/skills/remote-trigger/remote-trigger.sh prepare"
  expect_contains "the advice names the crate the push reaches ($branch)" "this push reaches: probe"
  expect_absent "the advice prints no local clippy command ($branch)" "cargo clippy -p probe"
  expect_no_compile "a push neither tier reads compiles nothing ($branch)"
  expect_exit "a push neither tier reads passes ($branch)" 0
  expect_marker "a push neither tier reads is not deferred ($branch)" "$dir" plain
done
expect_hook "the hook admits its marker to main" "$dir" refs/heads/main 0 "Validation marker OK"

# 18b. With no proof, Tier 1e compiles only under REMOTE_TRIGGER_LOCAL=1 or in a cloud session.
echo "  case 18b: changed server test, no proof"
dir="$(compile_repo main)"
run_change "$dir" "$SERVER_TEST" "#[test] fn probe() {}"
expect_contains "an idle Mac is refused" "FAIL: Tier 1e would compile here, and nothing proves HEAD's tree."
expect_contains "the refusal names the branch route" "1. branch CI, which needs no cloud environment"
expect_contains "the refusal names the cloud run" ".claude/skills/remote-trigger/remote-trigger.sh prepare"
expect_contains "the refusal names the record scope" "remote-verdict.sh record <PATCH_SHA> compile-gate"
expect_no_compile "a refused push compiles nothing"
expect_exit "a refused push fails" 1
expect_marker "a refused push leaves no marker" "$dir" none
# Neither a missing skill nor the off switch opens a local compile.
dir="$(compile_repo main)"
rm -rf "$dir/.claude"
run_change "$dir" "$SERVER_TEST" "#[test] fn probe() {}"
expect_contains "a missing skill is refused" "FAIL: Tier 1e would compile here"
expect_no_compile "a missing skill compiles nothing"
dir="$(compile_repo main)"
export REMOTE_TRIGGER=off
run_change "$dir" "$SERVER_TEST" "#[test] fn probe() {}"
unset REMOTE_TRIGGER
expect_contains "the off switch is refused" "FAIL: Tier 1e would compile here"
expect_no_compile "the off switch compiles nothing"
# Only the branches whose CI runs on the push defer: a fix/* branch and a detached HEAD do not.
dir="$(compile_repo fix/probe)"
run_change "$dir" "$SERVER_TEST" "#[test] fn probe() {}"
expect_contains "a fix branch is refused" "FAIL: Tier 1e would compile here"
git -C "$dir" checkout -q --detach
run_gate "$dir"
expect_contains "a detached HEAD is refused" "FAIL: Tier 1e would compile here"
# The escape hatch compiles and says why, even on a branch that would defer.
dir="$(compile_repo claude/probe)"
export REMOTE_TRIGGER_LOCAL=1
run_change "$dir" "$SERVER_TEST" "#[test] fn probe() {}"
unset REMOTE_TRIGGER_LOCAL
expect_contains "REMOTE_TRIGGER_LOCAL=1 compiles here" "compiles here: REMOTE_TRIGGER_LOCAL=1"
expect_compiled "REMOTE_TRIGGER_LOCAL=1 runs clippy on the target" "$SERVER_CLIPPY"
expect_marker "a compiled push is not deferred" "$dir" plain
# A cloud session compiles, by either of the two variables that name one.
for remote in CLAUDE_CODE_REMOTE=true CLAUDE_CODE_REMOTE_SESSION_ID=probe; do
  dir="$(compile_repo claude/probe)"
  export "${remote?}"
  run_change "$dir" "$SERVER_TEST" "#[test] fn probe() {}"
  unset "${remote%%=*}"
  expect_contains "a cloud session compiles ($remote)" "compiles here: this is a cloud session"
  expect_compiled "a cloud session runs clippy on the target ($remote)" "$SERVER_CLIPPY"
  expect_exit "a cloud session passes ($remote)" 0
  expect_marker "a cloud session's push is not deferred ($remote)" "$dir" plain
done
# A feature/* or claude/* branch defers to its CI. The marker says so, and the push hook admits
# it to that branch and never to main.
for branch in feature/probe claude/probe; do
  dir="$(compile_repo "$branch")"
  run_change "$dir" "$SERVER_TEST" "#[test] fn probe() {}"
  expect_contains "$branch defers to its CI" "deferred: $branch's CI lints the whole workspace"
  expect_contains "$branch's closing text says where the marker goes" "git push origin $branch"
  expect_no_compile "$branch compiles nothing"
  expect_exit "$branch passes" 0
  expect_marker "$branch writes a deferred marker" "$dir" deferred
  expect_hook "the hook admits the deferred marker to $branch" "$dir" "refs/heads/$branch" 0 "Validation marker OK"
  expect_hook "the hook refuses the deferred marker to main" "$dir" refs/heads/main 1 "left clippy and the tests to branch CI"
done

# 18c. Tier 1f follows the same order. FIXTURE_PROVEN naming a crate makes branch CI's
#      no-default job cover it; a crate it does not cover needs the cloud gate for main.
echo "  case 18c: changed probe crate"
dir="$(compile_repo main)"
export FIXTURE_PROVEN="pierre-auth"
run_change "$dir" "$PROBE_SRC" "pub fn probe() {}"
expect_contains "the probe tier runs for a changed probe crate" "Tier 1f: --no-default-features probe"
expect_contains "the probe tier says the cloud gate did not cover it" "cloud compile gate: no cloud verdict recorded"
expect_contains "an idle Mac is refused the probe" "FAIL: Tier 1f would compile here"
expect_absent "branch CI is enough for a crate it checks" "not enough for"
expect_no_compile "a refused probe compiles nothing"
expect_exit "a refused probe fails the push" 1
expect_marker "a refused probe leaves no marker" "$dir" none
dir="$(compile_repo feature/probe)"
run_change "$dir" "$PROBE_SRC" "pub fn probe() {}"
unset FIXTURE_PROVEN
expect_contains "a feature branch defers the probe" "deferred: feature/probe's CI"
expect_no_compile "a deferred probe compiles nothing"
expect_exit "a deferred probe passes" 0
expect_marker "a deferred probe writes a deferred marker" "$dir" deferred
dir="$(compile_repo main)"
export FIXTURE_PROVEN="1f"
run_change "$dir" "$PROBE_SRC" "pub fn probe() {}"
unset FIXTURE_PROVEN
expect_contains "green branch CI does not pass a crate it does not check" "FAIL: Tier 1f would compile here"
expect_contains "the refusal says which crate needs the cloud" "not enough for pierre-auth, which branch CI does not check"
dir="$(compile_repo main)"
export CLAUDE_CODE_REMOTE=true
run_change "$dir" "$PROBE_SRC" "pub fn probe() {}"
unset CLAUDE_CODE_REMOTE
expect_compiled "a cloud session runs the probe" "$PROBE_CHECK"
expect_marker "a cloud session's probe is not deferred" "$dir" plain
dir="$(compile_repo main)"
run_change "$dir" "$PROBE_SRC" "pub fn probe() {}"
record_clean "$dir"
run_gate "$dir"
expect_contains "a compile-gate CLEAN for HEAD's tree skips the probe" "skipped: cloud compile-gate CLEAN covers HEAD's tree"
expect_no_compile "a covered probe compiles nothing"
expect_exit "a covered probe passes" 0

# No case above asked the skill whether the machine is busy or a cloud run can be sent.
if [ ! -s "$ROOT/skill.log" ]; then pass "the gate never asks the remote-trigger skill"; else
  fail "the gate asked the remote-trigger skill: $(sort -u "$ROOT/skill.log" | tr '\n' ' ')"
fi

# 19. A branch CI proof of HEAD's tree skips a compile tier, and only that tier. The
#     frontend suite is stubbed to fail here, so a pass is the proof it was not run; with
#     no proof the same failing suite fails the push.
echo "  case 19: a tier branch CI proved is skipped, one it did not prove runs"
dir="$(make_repo)"
printf '#!/bin/sh\necho "frontend suite ran"\nexit 1\n' >"$dir/scripts/ci/pre-push-frontend-tests.sh"
export FIXTURE_PROVEN="5"
run_change "$dir" frontend/src/App.tsx "export const App = () => null;"
unset FIXTURE_PROVEN
expect_contains "the proof line names the tier" "branch CI (tier 5): proven by branch CI: fixture"
expect_contains "a proven tier says it skipped" "skipped: branch CI type-checked, linted and tested the frontend"
expect_absent "a proven tier runs nothing" "frontend suite ran"
expect_exit "a proven frontend push passes" 0
dir="$(make_repo)"
printf '#!/bin/sh\necho "frontend suite ran"\nexit 1\n' >"$dir/scripts/ci/pre-push-frontend-tests.sh"
run_change "$dir" frontend/src/App.tsx "export const App = () => null;"
expect_contains "no proof says why" "branch CI (tier 5): no proof: fixture"
expect_contains "no proof runs the suite" "frontend suite ran"
expect_exit "no proof leaves the suite's verdict in charge" 1

echo ""
if [ "$failures" -ne 0 ]; then
  echo "❌ $failures tier-selection fixture case(s) failed"
  exit 1
fi
echo "✅ all tier-selection fixture cases passed"
