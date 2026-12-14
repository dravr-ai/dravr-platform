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
# The compile tiers read these from the developer's shell; each case sets the one it tests.
unset REMOTE_TRIGGER_LOCAL REMOTE_TRIGGER

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
UNDER_TEST="${UNDER_TEST:-$SCRIPT_DIR/pre-push-validate.sh}"

ROOT="$(mktemp -d)"
trap 'rm -rf "$ROOT"' EXIT
OUT="$ROOT/validator.out"
LAST_EXIT=0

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
  # Tier 0 runs `cargo fmt --all -- --check` on any Rust diff, so the fixture is
  # a well-formed one-crate package whose source is already rustfmt-clean.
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
  git -C "$dir" add -A
  git -C "$dir" commit -qm base
  printf '%s\n' "$dir"
}

# Applies one changed file as HEAD and runs the validator in that repo.
# $1 = repo dir, $2 = path inside it, $3 = file contents.
run_change() {
  local dir="$1" path="$2" body="$3" code=0
  require_fixture "$dir"
  mkdir -p "$dir/$(dirname "$path")"
  printf '%s\n' "$body" >"$dir/$path"
  git -C "$dir" add -A
  git -C "$dir" commit -qm "change $path"
  # A remote session's markers would turn Tier 1q into its deferral, so every
  # case runs as a local one unless it sets them itself.
  ( cd "$dir" && env -u CLAUDE_CODE_REMOTE -u CLAUDE_CODE_REMOTE_SESSION_ID \
      PATH="$dir/.stubbin:$PATH" "$UNDER_TEST" ) >"$OUT" 2>&1 || code=$?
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

# 18. Tier 1e trusts a cloud clippy verdict only for HEAD's exact tree. With no
#     record it compiles locally. The fixture has no pierre_mcp_server, so the
#     local compile fails, and that failure is the proof it ran. With a workspace
#     CLEAN pinned to HEAD's tree, it skips the compile and passes.
echo "  case 18: changed server test, with and without a cloud verdict"
dir="$(make_repo)"
cp "$SCRIPT_DIR/../../.build/validation/remote-verdict.sh" "$dir/.build/validation/remote-verdict.sh"
git -C "$dir" add -A
git -C "$dir" commit -qm "verdict script"
run_change "$dir" crates/pierre-server/tests/it/probe.rs "#[test] fn probe() {}"
# The compile line prints only past the cargo-version check, which a fixture with
# no rust-toolchain.toml may stop at. Either way the tier ran its local path.
expect_contains "no verdict runs the tier" "Tier 1e: Changed server-test clippy"
expect_contains "no skill checked out compiles here, saying why" "compiles here: the remote-trigger skill is not checked out"
expect_absent "no verdict skips nothing" "skipped: cloud compile-gate CLEAN"
expect_exit "the local compile's failure fails the push" 1
dir="$(make_repo)"
cp "$SCRIPT_DIR/../../.build/validation/remote-verdict.sh" "$dir/.build/validation/remote-verdict.sh"
require_fixture "$dir"
mkdir -p "$dir/crates/pierre-server/tests/it"
printf '#[test] fn probe() {}\n' >"$dir/crates/pierre-server/tests/it/probe.rs"
git -C "$dir" add -A
git -C "$dir" commit -qm "change server test"
printf 'verdict=CLEAN\nscope=compile-gate\nfeatures=--all-features\ntree=%s\n' "$(git -C "$dir" rev-parse 'HEAD^{tree}')" \
  >"$(git -C "$dir" rev-parse --absolute-git-dir)/remote-verdict"
code=0
( cd "$dir" && env -u CLAUDE_CODE_REMOTE -u CLAUDE_CODE_REMOTE_SESSION_ID \
    PATH="$dir/.stubbin:$PATH" "$UNDER_TEST" ) >"$OUT" 2>&1 || code=$?
LAST_EXIT="$code"
expect_contains "a CLEAN for HEAD's tree skips the local compile" "skipped: cloud compile-gate CLEAN covers HEAD's tree"
expect_absent "a covered push compiles nothing" "  cargo clippy -p pierre_mcp_server --test"
expect_absent "a covered push gets no clippy advice" "NOT COVERED HERE — clippy"
expect_exit "a covered push passes" 0
# No cloud verdict, but branch CI linted the workspace on this tree: the other proof.
dir="$(make_repo)"
cp "$SCRIPT_DIR/../../.build/validation/remote-verdict.sh" "$dir/.build/validation/remote-verdict.sh"
git -C "$dir" add -A
git -C "$dir" commit -qm "verdict script"
export FIXTURE_PROVEN="1e"
run_change "$dir" crates/pierre-server/tests/it/probe.rs "#[test] fn probe() {}"
unset FIXTURE_PROVEN
expect_contains "the tier says why the cloud verdict did not cover it" "cloud clippy: no cloud verdict recorded"
expect_contains "a branch CI proof skips the local compile" "skipped: branch CI linted the whole workspace on this tree"
expect_absent "a proven push compiles nothing" "  cargo clippy -p pierre_mcp_server --test"
expect_exit "a proven push passes" 0
# With no verdict, the closing advice names the cloud run, never a local cargo clippy.
dir="$(make_repo)"
cp "$SCRIPT_DIR/../../.build/validation/remote-verdict.sh" "$dir/.build/validation/remote-verdict.sh"
git -C "$dir" add -A
git -C "$dir" commit -qm "verdict script"
run_change "$dir" crates/probe/src/lib.rs "pub fn probe() {}"
expect_contains "uncovered clippy advice names the cloud run" ".claude/skills/remote-trigger/remote-trigger.sh prepare"
expect_contains "the advice names the crate the push reaches" "this push reaches: probe"
expect_absent "the advice prints no local clippy command" "cargo clippy -p probe"

# 18b. With a cloud path (remote-trigger.sh available exits 0) and no proof, Tier 1e
#      compiles nothing: it fails fast naming the run that would pass it. The stub's
#      `available` is the only question the gate asks the skill.
echo "  case 18b: a cloud path, a busy Mac and no proof refuses the local compile"
# $1 = repo dir, $2 = exit code of the stub's `available`, $3 = exit code of its `busy` (0 = busy,
# the default). These two are the only questions the gate asks the skill.
with_cloud_path() {
  mkdir -p "$1/.claude/skills/remote-trigger"
  printf '#!/bin/sh\n[ "$1" = available ] && { echo "stub says %s"; exit %s; }\n[ "$1" = busy ] && { [ %s = 0 ] && echo "stub load"; exit %s; }\nexit 2\n' \
    "$2" "$2" "${3:-0}" "${3:-0}" >"$1/.claude/skills/remote-trigger/remote-trigger.sh"
  chmod +x "$1/.claude/skills/remote-trigger/remote-trigger.sh"
}
dir="$(make_repo)"
cp "$SCRIPT_DIR/../../.build/validation/remote-verdict.sh" "$dir/.build/validation/remote-verdict.sh"
with_cloud_path "$dir" 0
git -C "$dir" add -A
git -C "$dir" commit -qm "verdict script and a cloud path"
run_change "$dir" crates/pierre-server/tests/it/probe.rs "#[test] fn probe() {}"
expect_contains "the refusal names the tier" "FAIL: Tier 1e does not compile here (this machine is busy: stub load)"
expect_contains "the refusal names the cloud run" ".claude/skills/remote-trigger/remote-trigger.sh prepare"
expect_contains "the refusal names the record scope" "remote-verdict.sh record <PATCH_SHA> compile-gate"
expect_absent "a refused push compiles nothing" "  cargo clippy -p pierre_mcp_server --test"
expect_exit "a refused push fails" 1
# The escape hatch compiles here, and says why.
dir="$(make_repo)"
cp "$SCRIPT_DIR/../../.build/validation/remote-verdict.sh" "$dir/.build/validation/remote-verdict.sh"
with_cloud_path "$dir" 0
git -C "$dir" add -A
git -C "$dir" commit -qm "verdict script and a cloud path"
export REMOTE_TRIGGER_LOCAL=1
run_change "$dir" crates/pierre-server/tests/it/probe.rs "#[test] fn probe() {}"
unset REMOTE_TRIGGER_LOCAL
expect_contains "REMOTE_TRIGGER_LOCAL=1 compiles here" "compiles here: REMOTE_TRIGGER_LOCAL=1"
expect_absent "the escape hatch is not refused" "FAIL: Tier 1e does not compile here"
# No cloud path (available exits 1) compiles here and names the reason.
dir="$(make_repo)"
cp "$SCRIPT_DIR/../../.build/validation/remote-verdict.sh" "$dir/.build/validation/remote-verdict.sh"
with_cloud_path "$dir" 1
git -C "$dir" add -A
git -C "$dir" commit -qm "verdict script and no cloud path"
run_change "$dir" crates/pierre-server/tests/it/probe.rs "#[test] fn probe() {}"
expect_contains "no cloud path compiles here, saying why" "compiles here: no cloud path: stub says 1"
expect_absent "no cloud path is not refused" "FAIL: Tier 1e does not compile here"
# An idle Mac compiles here: warm, that is seconds, against a cloud round trip of ~18 min.
dir="$(make_repo)"
cp "$SCRIPT_DIR/../../.build/validation/remote-verdict.sh" "$dir/.build/validation/remote-verdict.sh"
with_cloud_path "$dir" 0 1
git -C "$dir" add -A
git -C "$dir" commit -qm "verdict script and an idle Mac"
run_change "$dir" crates/pierre-server/tests/it/probe.rs "#[test] fn probe() {}"
expect_contains "an idle Mac compiles here, saying why" "compiles here: this machine is idle"
expect_absent "an idle Mac is not refused" "FAIL: Tier 1e does not compile here"
# A busy Mac on a feature/* or claude/* branch defers to that branch's CI: nothing compiles,
# nothing is refused, and the marker lets the branch push go out for CI to lint.
dir="$(make_repo)"
cp "$SCRIPT_DIR/../../.build/validation/remote-verdict.sh" "$dir/.build/validation/remote-verdict.sh"
with_cloud_path "$dir" 0
git -C "$dir" add -A
git -C "$dir" commit -qm "verdict script and a busy Mac"
git -C "$dir" checkout -qb feature/probe
run_change "$dir" crates/pierre-server/tests/it/probe.rs "#[test] fn probe() {}"
expect_contains "a busy Mac on a feature branch defers to its CI" "deferred (this machine is busy: stub load): feature/probe's CI lints the whole workspace"
expect_absent "a deferred tier compiles nothing" "  cargo clippy -p pierre_mcp_server --test"
expect_absent "a deferred tier is not refused" "FAIL: Tier 1e does not compile here"
expect_exit "a deferred push passes" 0

# 18c. Tier 1f follows the same rule: a changed probe crate with a cloud path and no proof
#      fails fast, and a compile-gate CLEAN for HEAD's tree skips the probe.
echo "  case 18c: Tier 1f refuses the local probe with a cloud path, and a compile-gate CLEAN skips it"
dir="$(make_repo)"
cp "$SCRIPT_DIR/../../.build/validation/remote-verdict.sh" "$dir/.build/validation/remote-verdict.sh"
with_cloud_path "$dir" 0
git -C "$dir" add -A
git -C "$dir" commit -qm "verdict script and a cloud path"
run_change "$dir" crates/pierre-auth/src/lib.rs "pub fn probe() {}"
expect_contains "the probe tier runs for a changed probe crate" "Tier 1f: --no-default-features probe"
expect_contains "the probe tier says the cloud gate did not cover it" "cloud compile gate: no cloud verdict recorded"
expect_contains "the refusal names Tier 1f" "FAIL: Tier 1f does not compile here (this machine is busy: stub load)"
expect_absent "a refused probe compiles nothing" "cargo check -p pierre-auth --no-default-features"
expect_exit "a refused probe fails the push" 1
dir="$(make_repo)"
cp "$SCRIPT_DIR/../../.build/validation/remote-verdict.sh" "$dir/.build/validation/remote-verdict.sh"
with_cloud_path "$dir" 0
mkdir -p "$dir/crates/pierre-auth/src"
printf 'pub fn probe() {}\n' >"$dir/crates/pierre-auth/src/lib.rs"
git -C "$dir" add -A
git -C "$dir" commit -qm "change a probe crate"
printf 'verdict=CLEAN\nscope=compile-gate\nfeatures=--all-features\ntree=%s\n' "$(git -C "$dir" rev-parse 'HEAD^{tree}')" \
  >"$(git -C "$dir" rev-parse --absolute-git-dir)/remote-verdict"
code=0
( cd "$dir" && env -u CLAUDE_CODE_REMOTE -u CLAUDE_CODE_REMOTE_SESSION_ID \
    PATH="$dir/.stubbin:$PATH" "$UNDER_TEST" ) >"$OUT" 2>&1 || code=$?
LAST_EXIT="$code"
expect_contains "a compile-gate CLEAN for HEAD's tree skips the probe" "skipped: cloud compile-gate CLEAN covers HEAD's tree"
expect_absent "a covered probe is not refused" "FAIL: Tier 1f does not compile here"
expect_absent "a covered probe compiles nothing" "cargo check -p pierre-auth --no-default-features"
expect_exit "a covered probe passes" 0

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
