#!/usr/bin/env bash
# ABOUTME: Pre-push validation — fmt + architectural + secret + vendor-readonly checks only.
# ABOUTME: Heavy compilation (clippy, schema test, targeted tests) runs in CI; the Agent MUST monitor CI after every push.
#
# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) 2026 dravr.ai

set -e

PROJECT_ROOT="$(git rev-parse --show-toplevel)"
GIT_DIR="$(git rev-parse --git-dir)"
MARKER_FILE="$GIT_DIR/validation-passed"
VALIDATION_TTL_MINUTES=15

echo ""
echo "Pre-Push Validation"
echo "==========================================="
echo ""

START_TIME=$(date +%s)

# Remove any stale marker
rm -f "$MARKER_FILE"

# ============================================================================
# Detect changed files and classify them
# ============================================================================
# The base comes from the one rule every diff-scoped gate uses
# (gate-base-ref.sh): $GATE_BASE_REF, else origin/main, and HEAD~1 whenever that
# is missing or already equals HEAD — so pushing a main that origin/main has
# caught up with still inspects the tip commit instead of an empty diff. It is
# then narrowed to its merge-base with HEAD, so a rebased branch does not report
# the main commits it picked up as its own, and exported: the gates below that
# take no argument read the same base as the ones handed $BASE_REF.
# Tier 1o judges commit messages, which belong to the commits a push adds, so
# it takes the base as given: the HEAD~1 fallback below would hand it the tip
# commit alone when nothing is ahead of origin/main.
PUSH_BASE="${GATE_BASE_REF:-origin/main}"
# shellcheck source=scripts/ci/gate-base-ref.sh
. "$PROJECT_ROOT/scripts/ci/gate-base-ref.sh"
if GATE_BASE="$(resolve_gate_base_ref)"; then
    MERGE_BASE="$(git merge-base "$GATE_BASE" HEAD 2>/dev/null || echo "$GATE_BASE")"
    BASE_REF="$(resolve_gate_base_ref "$MERGE_BASE")"
else
    # A root commit: nothing precedes it, so there is no diff to scope a gate to.
    BASE_REF="HEAD"
fi
export GATE_BASE_REF="$BASE_REF"

CHANGED_FILES=$(git diff --name-only "$BASE_REF" HEAD 2>/dev/null || echo "")

# Branch CI proof (.build/validation/branch-ci-proof.sh, the one definition, reading this
# repo's table scripts/ci/branch-ci-proof.tiers). A compile tier whose work a CI job already
# did, green, on a push run of a commit holding HEAD's exact tree skips here: the usual case
# is a squash of a branch that merged current main and went green, which lands the branch's tree. Every tier it covers prints one line naming the
# proof (sha, run, job) or why there is none; any doubt proves nothing. The cache
# holds the API answers and one shared lookup budget for this run only.
BRANCH_CI_PROOF_CACHE="$(mktemp -d)"
export BRANCH_CI_PROOF_CACHE
trap 'rm -rf "$BRANCH_CI_PROOF_CACHE"' EXIT
branch_ci_proof() { # $1 = tier; prints the proof line, returns 0 only when proven
    local out code=0
    out="$("$PROJECT_ROOT/.build/validation/branch-ci-proof.sh" check "$1" 2>&1)" || code=$?
    echo "  branch CI (tier $1): $out"
    return "$code"
}

HAS_RUST_SRC_CHANGES=false
HAS_CARGO_CHANGES=false
HAS_FRONTEND_CHANGES=false
HAS_SDK_CHANGES=false
HAS_MCP_TYPES_CHANGES=false
HAS_I18N_CATALOGUE_CHANGES=false
HAS_API_CLIENT_CHANGES=false
HAS_SHARED_PACKAGE_CHANGES=false
HAS_WEB_INPUT_PACKAGE_CHANGES=false
HAS_SDK_INPUT_PACKAGE_CHANGES=false
HAS_ROOT_MANIFEST_CHANGES=false

# Track which crates have changes (folder name under crates/)
declare -A CHANGED_CRATES

while IFS= read -r file; do
    [[ -z "$file" ]] && continue
    case "$file" in
        *.rs) HAS_RUST_SRC_CHANGES=true ;;
    esac
    case "$file" in
        Cargo.toml|Cargo.lock) HAS_CARGO_CHANGES=true ;;
        */Cargo.toml) HAS_CARGO_CHANGES=true ;;
    esac
    case "$file" in
        crates/*)
            crate_dir="${file#crates/}"
            crate_dir="${crate_dir%%/*}"
            if [[ -n "$crate_dir" ]] && [[ -d "$PROJECT_ROOT/crates/$crate_dir" ]]; then
                CHANGED_CRATES["$crate_dir"]=1
            fi
            ;;
        frontend/*) HAS_FRONTEND_CHANGES=true ;;
        packages/i18n/src/locales/*) HAS_I18N_CATALOGUE_CHANGES=true; HAS_SHARED_PACKAGE_CHANGES=true ;;
        # The server-rendered key list is part of the same copy: Checks 6 and 8.
        packages/i18n/src/server-rendered-keys.txt) HAS_I18N_CATALOGUE_CHANGES=true; HAS_SHARED_PACKAGE_CHANGES=true ;;
        packages/mcp-types/*) HAS_MCP_TYPES_CHANGES=true; HAS_SHARED_PACKAGE_CHANGES=true ;;
        packages/api-client/*) HAS_API_CLIENT_CHANGES=true; HAS_SHARED_PACKAGE_CHANGES=true ;;
        packages/*) HAS_SHARED_PACKAGE_CHANGES=true ;;
        sdk/*) HAS_SDK_CHANGES=true ;;
    esac
    # Which client a shared package feeds. The clients compile against packages/
    # as directly as against their own src: frontend/src/i18n reads its whole
    # locale corpus out of packages/i18n, design-system-validation.sh reads
    # packages/shared-constants. packages/mcp-types is the SDK's alone — the web
    # client does not import it. Anything else added under packages/ feeds the
    # web client, which is the direction that fails safe.
    case "$file" in
        packages/mcp-types/*) HAS_SDK_INPUT_PACKAGE_CHANGES=true ;;
        packages/*) HAS_WEB_INPUT_PACKAGE_CHANGES=true ;;
    esac
    # The root manifest and lockfile resolve every workspace (packages/*,
    # frontend), so an `overrides` pin or a lockfile move changes what the web
    # client compiles and tests against with frontend/ absent from the diff. The SDK is not a workspace and has its own lockfile.
    case "$file" in
        package.json|bun.lock) HAS_ROOT_MANIFEST_CHANGES=true ;;
    esac
done <<< "$CHANGED_FILES"

HAS_RUST_CHANGES=false
if [[ "$HAS_RUST_SRC_CHANGES" == "true" ]] || [[ "$HAS_CARGO_CHANGES" == "true" ]]; then
    HAS_RUST_CHANGES=true
fi

# Tier selection follows the dependency edge, not the directory the diff sits
# in: a client tier runs for that client's own sources AND for the shared
# packages and root manifest it compiles against.
RUN_WEB_TIER=false
if [[ "$HAS_FRONTEND_CHANGES" == "true" ]] || [[ "$HAS_WEB_INPUT_PACKAGE_CHANGES" == "true" ]] \
    || [[ "$HAS_ROOT_MANIFEST_CHANGES" == "true" ]]; then
    RUN_WEB_TIER=true
fi

RUN_SDK_TIER=false
if [[ "$HAS_SDK_CHANGES" == "true" ]] || [[ "$HAS_SDK_INPUT_PACKAGE_CHANGES" == "true" ]]; then
    RUN_SDK_TIER=true
fi

CHANGED_PACKAGE_DIRS=$(echo "$CHANGED_FILES" | grep '^packages/' | cut -d/ -f2 | sort -u | tr '\n' ' ' | sed 's/ $//' || true)

echo "Changed file types:"
echo "   Rust src: $HAS_RUST_SRC_CHANGES"
echo "   Cargo config: $HAS_CARGO_CHANGES"
echo "   Frontend: $HAS_FRONTEND_CHANGES (tier runs: $RUN_WEB_TIER)"
echo "   SDK: $HAS_SDK_CHANGES (tier runs: $RUN_SDK_TIER)"
echo "   MCP types: $HAS_MCP_TYPES_CHANGES"
echo "   API client: $HAS_API_CLIENT_CHANGES"
echo "   Shared packages: $HAS_SHARED_PACKAGE_CHANGES"
echo "   Root manifest: $HAS_ROOT_MANIFEST_CHANGES"
if [[ ${#CHANGED_CRATES[@]} -gt 0 ]]; then
    echo "   Changed crates: ${!CHANGED_CRATES[*]}"
fi
if [[ -n "$CHANGED_PACKAGE_DIRS" ]]; then
    echo "   Changed packages: $CHANGED_PACKAGE_DIRS"
fi
echo ""

# Map crate folder name -> cargo package name.
# Folder == package name except pierre-server which publishes as pierre_mcp_server.
crate_dir_to_package() {
    case "$1" in
        pierre-server) echo "pierre_mcp_server" ;;
        *) echo "$1" ;;
    esac
}

# ============================================================================
# TIER 0: Code Formatting
# ============================================================================
if [[ "$HAS_RUST_CHANGES" == "true" ]]; then
    echo "Tier 0: Code Formatting"
    echo "--------------------------"
    echo -n "Checking cargo fmt... "

    if cargo fmt --all -- --check > /dev/null 2>&1; then
        echo "OK"
    else
        echo "FAIL"
        echo ""
        echo "Code is not properly formatted. Run:"
        echo "  cargo fmt --all"
        exit 1
    fi
    echo ""
fi

# ============================================================================
# TIER 0b: Inline Path Lint (compile-free)
# ============================================================================
# clippy::absolute_paths is denied workspace-wide but only reported by the
# full-workspace clippy job ~12 minutes into CI. Grepping the diff finds the
# same thing in under a second. Added after this rule alone caused three
# separate red-then-fix-then-wait cycles on 2026-08-07.
if [[ "$HAS_RUST_CHANGES" == "true" ]] && [[ -x "$PROJECT_ROOT/scripts/ci/check-inline-paths.sh" ]]; then
    echo "Tier 0b: Inline Path Lint"
    echo "--------------------------"
    if ! "$PROJECT_ROOT/scripts/ci/check-inline-paths.sh" "$BASE_REF"; then
        exit 1
    fi
    echo ""
fi

# ============================================================================
# TIER 0c: Shell Lint (compile-free)
# ============================================================================
# ci-backend's fast-gate runs `shellcheck -S warning` over the dev-stack
# scripts and every scripts/ci/*.test.sh, so a warning in one of them reds
# main ~30 s after the push and nothing here had looked. This is the same
# call over the same set, restricted to the files the push changed; it fails
# closed when shellcheck is absent rather than reading as clean, because a
# scan that ran nothing is not a pass. The pattern set below mirrors the
# workflow step in .github/workflows/ci-backend.yml — extend both together.
SHELL_LINT_PATTERNS='^bin/[^/]+\.sh$|^scripts/ci/[^/]+\.test\.sh$|^scripts/ci/wait-cloud-run-service-ready\.sh$|^scripts/ci/tag-deployed-digest\.sh$|^scripts/ci/carry-forward-frontend-assets\.sh$|^scripts/ci/sweep-landed-branches\.sh$|^scripts/ci/strip-carnet-footer\.sh$|^scripts/ci/branch-ci-proof\.sh$|^scripts/ci/check-build-floor\.sh$|^scripts/ci/fetch-dev-config\.sh$|^scripts/setup/setup-claude-code-mcp\.sh$|^scripts/setup/check-gh-cli\.sh$|^scripts/sciotte-local\.sh$|^scripts/billing/[^/]+\.sh$'
SHELL_LINT_FILES=$(echo "$CHANGED_FILES" | grep -E "$SHELL_LINT_PATTERNS" || true)
SHELL_LINT_FILES=$(for f in $SHELL_LINT_FILES; do if [[ -f "$PROJECT_ROOT/$f" ]]; then echo "$f"; fi; done)
if [[ -n "$SHELL_LINT_FILES" ]]; then
    echo "Tier 0c: Shell Lint"
    echo "-------------------"
    if ! command -v shellcheck >/dev/null 2>&1; then
        echo "FAIL: shellcheck is not installed and the push changes shell scripts CI lints:"
        echo "$SHELL_LINT_FILES" | sed 's/^/  /'
        echo "  Install it (brew install shellcheck) — the fast-gate would red main on the first warning."
        exit 1
    fi
    # shellcheck disable=SC2086 # the list is newline-separated paths without spaces
    if ! (cd "$PROJECT_ROOT" && shellcheck -S warning $SHELL_LINT_FILES); then
        echo ""
        echo "FAIL: shellcheck warnings in changed shell scripts (the fast-gate runs the same call)."
        exit 1
    fi
    echo "  ✅ shellcheck clean on $(echo "$SHELL_LINT_FILES" | wc -l | tr -d ' ') changed script(s)"
    echo ""
fi

# ============================================================================
# TIER 1: Architectural Validation
# ============================================================================
if [[ "$HAS_RUST_CHANGES" == "true" ]] && [[ -f "$PROJECT_ROOT/scripts/ci/architectural-validation.sh" ]]; then
    echo "Tier 1: Architectural Validation"
    echo "------------------------------------"
    if ! "$PROJECT_ROOT/scripts/ci/architectural-validation.sh"; then
        echo ""
        echo "FAIL: Architectural validation failed!"
        exit 1
    fi
    echo ""
fi

# ============================================================================
# TIER 1-shared: dravr-wide validation (.build/validation/validate.sh)
# ============================================================================
# The fleet's shared text scans, plus this repo's validation-patterns.local.toml.
# Unit tests in #[cfg(test)] modules under src/ are allowed (ADR-027); this
# script only warns on them. The pre-push hook skips validate.sh for
# any repo that owns this script, so this tier is the only place it runs
# locally. Every push, not only Rust ones: it also reads .github/workflows/ and
# JS/TS tests. Fails closed when the submodule is missing.
SHARED_VALIDATE="$PROJECT_ROOT/.build/validation/validate.sh"
echo "Tier 1-shared: dravr validate.sh"
echo "------------------------------------"
if [[ ! -x "$SHARED_VALIDATE" ]]; then
    echo "FAIL: $SHARED_VALIDATE missing — run: git submodule update --init --recursive"
    exit 1
fi
if ! (cd "$PROJECT_ROOT" && "$SHARED_VALIDATE"); then
    echo ""
    echo "FAIL: shared validation failed (.build/validation/validate.sh)"
    exit 1
fi
echo ""

# ============================================================================
# TIER 1b: Contremaitre Coupling Sync (compile-free static drift check)
# ============================================================================
# Makes the three platform<->contremaitre drifts (messaging locale completeness,
# notify-event catalogue, MCP tool list) PREVENTIVE at pre-push. The same
# coupling is tested for real by the dev-tests CI job, but that costs a
# Rust compile; this tier is the seconds-long grep that runs before the push.
# Also fires on packages/mcp-types changes, since the tool check reads the
# generated SDK types, and on the string catalogue itself: a JSON-only push
# (a translator fixing one locale) is exactly the push that drops a key from
# four of the five files. See AGENTS.md.
if { [[ "$HAS_RUST_CHANGES" == "true" ]] || [[ "$HAS_MCP_TYPES_CHANGES" == "true" ]] || [[ "$HAS_I18N_CATALOGUE_CHANGES" == "true" ]]; } \
    && [[ -f "$PROJECT_ROOT/scripts/ci/check-contremaitre-sync.sh" ]]; then
    echo "Tier 1b: Contremaitre Coupling Sync"
    echo "------------------------------------"
    if ! "$PROJECT_ROOT/scripts/ci/check-contremaitre-sync.sh"; then
        echo ""
        echo "FAIL: Contremaitre coupling check failed!"
        exit 1
    fi
    echo ""
fi

# ============================================================================
# TIER 1b-vocab: Agent Vocabulary (compile-free)
# ============================================================================
# carnet#366. The coach->agent rename audited clean and then drifted back the
# same day: a route-block change landed on main carrying ten comments calling
# the persona a coach. Not carelessness — decision D6 kept every identifier
# spelling coach on purpose, so the code reads coach while the product speaks
# agent, and each new line is written next to something pulling the wrong way.
# A rename enforced by reading once is a snapshot; this is the fence.
if [[ -f "$PROJECT_ROOT/scripts/ci/check-agent-vocabulary.sh" ]]; then
    echo "Tier 1b-vocab: Agent Vocabulary"
    echo "--------------------------------"
    if ! "$PROJECT_ROOT/scripts/ci/check-agent-vocabulary.sh"; then
        echo ""
        echo "FAIL: the AI persona is called a coach again!"
        exit 1
    fi
    echo ""
fi

# ============================================================================
# TIER 1b-name: Backend name exposure (compile-free, ~1s)
# ============================================================================
# carnet#1207: the session-read backend's name must not be visible to the
# user/athlete/coach. The provider ids are spelled sciotte_* all through the
# code, so the name kept
# reaching athletes through edits that had no reason to think about it — a
# Settings dialog label, the hosted sign-in page's comments. This fails when a
# translation value or a served template names the backend. Every push, like
# the vocabulary fence: the catalogue copy moves only in the bump lane, so a
# diff-scoped run would never see the commit that brings the name back.
if [[ -x "$PROJECT_ROOT/scripts/ci/check-backend-name-exposure.sh" ]]; then
    echo "Tier 1b-name: Backend name exposure"
    echo "-----------------------------------"
    if ! "$PROJECT_ROOT/scripts/ci/check-backend-name-exposure.sh"; then
        echo ""
        echo "FAIL: the session-read backend's name reaches an athlete or coach!"
        exit 1
    fi
    echo ""
fi

# ============================================================================
# TIER 1b-admin: Admin vocabulary (compile-free, ~1s)
# ============================================================================
# carnet#1644: "Please use admin and stop using operator" (ChefFamille,
# 2026-11-13). About 2,000 occurrences were renamed at once; this fails when
# "operator" comes back anywhere under crates/, frontend/ or
# packages/ outside the script's allowlist (a column name, a stored value, a
# shipped wire field, a meaning that is not an admin). Every push, like the
# vocabulary fence: the catalogue copy moves only in the bump lane.
if [[ -x "$PROJECT_ROOT/scripts/ci/check-admin-vocabulary.sh" ]]; then
    echo "Tier 1b-admin: Admin vocabulary"
    echo "-------------------------------"
    if ! "$PROJECT_ROOT/scripts/ci/check-admin-vocabulary.sh"; then
        echo ""
        echo "FAIL: \"operator\" names an admin again!"
        exit 1
    fi
    echo ""
fi

# ============================================================================
# TIER 1b-recovery: Recovery redirects (compile-free, ~1s, every push)
# ============================================================================
# carnet#2041: no text sends anyone elsewhere to get something back. Fails when
# a Rust string literal in pierre-tool-runtime, pierre-chat-pipeline or
# pierre-server, or a contremaitre system or agent prompt, sends someone to a
# new chat, topic or thread, « + », /reset or "start over" (Group A, five
# locales). Every push, like the vocabulary fences: the prompts are the pinned
# corpus, which moves only in the bump lane. Not existence-guarded, like Tier
# 1o: a missing gate fails. An edit to the gate, its self-test or the corpus
# resolver also runs the self-test.
echo "Tier 1b-recovery: Recovery redirects"
echo "------------------------------------"
if ! "$PROJECT_ROOT/scripts/ci/check-recovery-redirects.sh"; then
    echo ""
    echo "FAIL: a text sends someone to a new chat, topic or thread, « + », /reset or \"start over\"!"
    exit 1
fi
if git diff --name-only "$BASE_REF"...HEAD 2>/dev/null \
    | grep -E '^scripts/ci/(check-recovery-redirects(\.test)?|contremaitre-root)\.sh$' >/dev/null; then
    if ! "$PROJECT_ROOT/scripts/ci/check-recovery-redirects.test.sh"; then
        echo ""
        echo "FAIL: the recovery-redirect gate no longer catches what its self-test plants!"
        exit 1
    fi
fi
echo ""

# ============================================================================
# TIER 1c: Phantom Surface Detection (compile-free)
# ============================================================================
# The dual rule says a capability nothing implements or calls is a phantom
# surface. Nothing breaks when a phantom is wrong — no test covers a branch
# that never executes — so these are invisible to every regression gate and
# surface only in a manual cold read months later (QuotaGate, UsageRecorder,
# authApi.refreshToken). Gates the diff: a NEW unimplemented trait or uncalled
# api-client method fails here, while the author still has the context to wire
# a consumer. The standing stock is reported, not blessed — clearing it is a
# per-surface deletion decision tracked in dravr-ai/carnet (carnet#17). The one
# whole-tree rule: every web-only service method (frontend/src/services/api)
# needs a caller, because that stock is zero (carnet#581). The other: every
# route the server registers has a caller in the tree or a declared outside
# caller (`--all-routes`), because that stock is zero too.
# Also fires on web client changes: a component that drops the last caller of
# an api-client method leaves that method orphaned, and that change touches
# neither crates/ nor packages/api-client.
if { [[ "$HAS_RUST_SRC_CHANGES" == "true" ]] || [[ "$HAS_API_CLIENT_CHANGES" == "true" ]] \
    || [[ "$HAS_FRONTEND_CHANGES" == "true" ]]; } \
    && [[ -x "$PROJECT_ROOT/scripts/ci/check-phantom-surfaces.sh" ]]; then
    echo "Tier 1c: Phantom Surface Detection"
    echo "------------------------------------"
    if ! "$PROJECT_ROOT/scripts/ci/check-phantom-surfaces.sh" "$BASE_REF"; then
        echo ""
        echo "FAIL: Phantom surface check failed!"
        exit 1
    fi
    if ! "$PROJECT_ROOT/scripts/ci/check-phantom-surfaces.sh" --all-routes; then
        echo ""
        echo "FAIL: Clientless route check failed!"
        exit 1
    fi
    echo ""
fi

# ============================================================================
# TIER 1d: Turn Envelope Convergence (compile-free)
# ============================================================================
# The surfaces converged onto one profile, one envelope and one transport. What
# makes that a framework rather than a snapshot is that adding a capability to
# one surface without the others fails at authoring time. Nothing did that
# before — which is why every gap in the original parity survey passed CI green.
# Catches a reintroduced channel-identity flag, a reply block the web client
# does not render, a hand-rolled fetch() at /api/chat, and a generated capability
# catalogue that has fallen behind surface_profile.rs.
if { [[ "$HAS_RUST_SRC_CHANGES" == "true" ]] || [[ "$HAS_FRONTEND_CHANGES" == "true" ]] \
    || [[ "$HAS_SHARED_PACKAGE_CHANGES" == "true" ]]; } \
    && [[ -x "$PROJECT_ROOT/scripts/ci/check-turn-envelope.sh" ]]; then
    echo "Tier 1d: Turn Envelope Convergence"
    echo "------------------------------------"
    if ! "$PROJECT_ROOT/scripts/ci/check-turn-envelope.sh" "$BASE_REF"; then
        echo ""
        echo "FAIL: Turn envelope convergence check failed!"
        exit 1
    fi
    echo ""
fi

# ============================================================================
# TIER 1e-move: stranded importers of a moved pub symbol (compile-free)
# ============================================================================
# The complement of Tier 1e below (carnet#197): a push that moves a pub item
# out of a library module touches NO server test file, so the changed-test
# clippy compiles nothing while every test importing the old path fails in
# CI's full-workspace job. Diff-driven and compile-free, like Tiers 1c/1d.
if [[ "$HAS_RUST_SRC_CHANGES" == "true" ]]; then
    echo "Tier 1e-move: moved-symbol importer check"
    echo "------------------------------------------"
    if ! "$PROJECT_ROOT/scripts/ci/check-moved-symbols.sh" "$BASE_REF"; then
        echo ""
        echo "FAIL: moved-symbol check failed!"
        exit 1
    fi
    echo ""
fi

# ============================================================================
# TIER 1e-pair: mirrored SQLite/Postgres repository files (compile-free)
# ============================================================================
# pierre-database implements each repository trait twice, once per backend.
# Where the two files each carry their own SQL, an edit lands on one and not
# the other and nothing local catches it: cargo check, clippy, the test suite
# and every tier above run SQLite, so the Postgres half is first exercised in
# CI (~25 min later) or in production. Two sessions shipped that break on the
# same day, 2026-09-03. Fails a push that adds or edits a mirrored pair whose
# statements are still written twice; reports the standing stock (carnet#436)
# without failing on it, since the conversion is incremental by design.
if [[ "$HAS_RUST_SRC_CHANGES" == "true" ]]; then
    echo "Tier 1e-pair: backend-pair duplication check"
    echo "------------------------------------------"
    if ! "$PROJECT_ROOT/scripts/ci/check-backend-pairs.sh" "$BASE_REF"; then
        echo ""
        echo "FAIL: backend-pair check failed!"
        exit 1
    fi
    echo ""
fi

# Tiers 1e and 1f deny warnings through Cargo's build.warnings rather than
# `-D warnings` / RUSTFLAGS: the setting leaves the build fingerprint alone, so
# these probes share target/ with every other build. Cargo before 1.97 ignores
# the key without a word and would pass every warning, so refuse to run on one
# (a Homebrew cargo ahead of rustup on PATH is the usual way to get it).
require_build_warnings() {
    local version major minor
    version="$(cargo --version | awk '{print $2}')"
    IFS=. read -r major minor _ <<< "$version"
    if (( major < 1 || (major == 1 && minor < 97) )); then
        echo "FAIL: cargo $version predates build.warnings (cargo 1.97) and would"
        echo "  ignore it. Put rustup's cargo first on PATH so rust-toolchain.toml"
        echo "  selects the pinned toolchain."
        exit 1
    fi
}

# Tiers 1e and 1f compile, and Rust compiles never run on a developer machine, however idle it is
# (ChefFamille, 2026-12-11; carnet#2134). Their compiles are children of this script, where the
# remote-trigger guard never looks, so the gate applies the rule itself, in the order of
# .build/validation/satellite-pre-push-validate.sh. With no proof for HEAD's tree, a tier
#   compiles       under REMOTE_TRIGGER_LOCAL=1, only when ChefFamille asked for a local compile, or
#                  in a cloud session, by the test the remote-trigger skill's policy.sh uses;
#   defers         to branch CI when HEAD is on a feature/* or claude/* branch: that push's CI lints
#                  the whole workspace and checks the no-default profile. The marker then ends in
#                  "deferred", and .build/hooks/pre-push admits it only for a push whose every
#                  destination is a feature/* or claude/* branch, so it never carries a push to main;
#   refuses        anywhere else, naming what passes it.
# A push that gives neither tier anything to compile reaches none of this, and its marker is plain.
DEFERRED=""
compile_here() { # returns 0, printing why, when this run may compile
    if [[ "${REMOTE_TRIGGER_LOCAL:-}" == "1" ]]; then
        echo "REMOTE_TRIGGER_LOCAL=1"
        return 0
    fi
    if [[ "${CLAUDE_CODE_REMOTE:-}" == "true" || -n "${CLAUDE_CODE_REMOTE_SESSION_ID:-}" ]]; then
        echo "this is a cloud session"
        return 0
    fi
    return 1
}
defer_to_branch_ci() { # returns 0, printing why, when HEAD's branch has a CI that does this tier's work
    local branch
    branch="$(git symbolic-ref --short -q HEAD || true)"
    case "$branch" in
        feature/*|claude/*)
            echo "$branch's CI lints the whole workspace and checks the no-default profile on this push"
            return 0 ;;
    esac
    return 1
}
refuse_compile() { # $1 = tier, $2 = crates branch CI does not check for it; stops the gate with what passes it
    echo ""
    echo "FAIL: Tier $1 would compile here, and nothing proves HEAD's tree."
    echo "  Any of these passes it:"
    echo "    1. branch CI, which needs no cloud environment: put this commit on a feature/* or claude/*"
    echo "       branch (git switch -c claude/<topic>), re-run this gate there (it defers the tier) and"
    echo "       push the branch; once its CI is green, land the same tree on main"
    if [[ -n "${2:-}" ]]; then
        echo "       not enough for$2, which branch CI does not check with features off: use 2"
    fi
    echo "    2. the cloud compile gate on exactly this tree (~18 min; commit first, an edit after the run drops it):"
    echo "         .claude/skills/remote-trigger/remote-trigger.sh prepare"
    echo "       then RemoteTrigger create with the body it prints. The run follows main until it holds"
    echo "       still (carnet#2114); on VERDICT: CLEAN, rebase onto the FINAL_BASE it reports and"
    echo "         .build/validation/remote-verdict.sh record <PATCH_SHA> compile-gate --base <FINAL_BASE>"
    echo "    3. only when ChefFamille asked for a local compile: REMOTE_TRIGGER_LOCAL=1 ./scripts/ci/pre-push-validate.sh"
    exit 1
}

# ============================================================================
# TIER 1e: Changed server-test clippy (compiles ONLY what this push touched)
# ============================================================================
# A new or edited file under crates/pierre-server/tests compiles into no local
# gate: per-crate clippy on the crate you were thinking about never reaches
# the server's test targets, so the lint fails 10+ minutes later in CI's
# full-workspace job (recurrences b2bd18741 on 08-28, the large_futures case
# on 08-30 — carnet#153). This stays inside the heavy-compilation-lives-in-CI
# rule by asking for exactly the test targets this push touched and nothing
# else, and by compiling them only where compile_here allows it: a push
# touching none pays zero. Most suites are modules of the one
# `it` binary, so a change to any of them, or to common.rs or helpers/, lints
# `--test it` once; a top-level suite (one that writes the environment) lints
# its own binary.
#
# `changed-targets --edited-only` is the lint scope on purpose. The default
# answer is the run scope — every target once a change reaches the server's
# dependency closure — and linting all of them here would compile the server's
# whole test graph on every Rust push, the cost this tier exists to avoid. CI's
# full-workspace clippy lints every target, and ci-postgres.yml runs them.
#
# The filter takes R as well as A and M. git pairs a renamed file with its
# source and reports it as R, so AM alone skipped every test file a rename
# touched — 31 of them on the coach→agent branch, including the one whose
# expect() the full-workspace clippy then caught in CI. A renamed test is a
# changed test: its body moved with it.
if [[ "$HAS_RUST_SRC_CHANGES" == "true" || -n "$(git diff --name-only --diff-filter=AMR "$BASE_REF"...HEAD -- 'crates/pierre-server/tests' 2>/dev/null)" ]]; then
    CHANGED_SERVER_TESTS="$(git diff --name-only --diff-filter=AMR "$BASE_REF"...HEAD -- 'crates/pierre-server/tests' 2>/dev/null \
        | "$PROJECT_ROOT/scripts/ci/server-suites.sh" changed-targets --edited-only)"
    # A cloud compile-gate run (the remote-trigger skill) that returned CLEAN for the whole workspace
    # on exactly HEAD's tree has already linted every one of these targets, so a compile
    # would repeat it. Only an exact tree match counts; with no proof, compile_here,
    # defer_to_branch_ci and refuse_compile decide.
    # A branch CI run whose full-workspace clippy step passed on HEAD's tree is the other
    # proof: it linted every target this would.
    if [[ -n "$CHANGED_SERVER_TESTS" ]]; then
        echo "Tier 1e: Changed server-test clippy"
        echo "------------------------------------"
    fi
    if [[ -n "$CHANGED_SERVER_TESTS" ]] && COVERED="$("$PROJECT_ROOT/.build/validation/remote-verdict.sh" check compile-gate 2>&1)"; then
        echo "  skipped: $COVERED"
        echo ""
    elif [[ -n "$CHANGED_SERVER_TESTS" ]] && { echo "  cloud clippy: $COVERED"; branch_ci_proof 1e; }; then
        echo "  skipped: branch CI linted the whole workspace on this tree"
        echo ""
    elif [[ -n "$CHANGED_SERVER_TESTS" ]] && ! WHY_HERE="$(compile_here)"; then
        if WHY_DEFER="$(defer_to_branch_ci)"; then
            echo "  deferred: $WHY_DEFER"
            echo ""
            DEFERRED=" deferred"
        else
            refuse_compile 1e
        fi
    elif [[ -n "$CHANGED_SERVER_TESTS" ]]; then
        echo "  compiles here: $WHY_HERE"
        require_build_warnings
        while IFS= read -r target; do
            echo "  cargo clippy -p pierre_mcp_server --test $target"
            if ! CARGO_BUILD_WARNINGS=deny \
                cargo clippy -p pierre_mcp_server --test "$target" --all-features; then
                echo ""
                echo "FAIL: clippy on changed test target $target!"
                exit 1
            fi
        done <<< "$CHANGED_SERVER_TESTS"
        echo ""
    fi
fi

# ============================================================================
# TIER 1f: --no-default-features dead_code probe (compiles ONLY changed crates)
# ============================================================================
# CI's feature-profiles job builds `-p pierre_mcp_server --no-default-features`
# with warnings denied. An item whose SOLE caller sits behind a cargo
# feature is unreachable there, so rustc's dead_code — a warning everywhere
# else — is an error. No local gate sees it: per-crate clippy runs
# --all-features, which turns the caller back on (carnet#153; the fix in
# 6f18100f6 had to widen write_through_served_window to `pub`). `cargo check`
# is enough — dead_code is a rustc lint, the clippy driver adds nothing here —
# but only with warnings denied, as CI denies them: a bare check exits 0 on the
# exact failure being chased. The deny rides build.warnings, which does not
# touch fingerprints, so the probe builds in the ordinary target/ and reuses
# whatever the last dev build left there.
#
# The crates below are pierre-server's NON-OPTIONAL deps whose every feature is
# forwarded from a pierre-server feature that --no-default-features turns off,
# so a per-crate zero-feature build is exactly the unit CI compiles. Deliberate
# exclusions:
#   pierre-core / pierre-database / pierre-providers — pierre-server passes
#     their features (or their defaults) unconditionally, so stripping locally
#     is STRICTER than CI and would red on code CI never builds that way.
#   pierre-chat-pipeline, pierre-commands, dravr-canot and the other
#     optional deps — absent from this profile entirely; the `production`
#     matrix arm covers them, in CI.
#   pierre-server itself — its unit is the whole graph, which is the cost this
#     script exists to avoid. CI owns it.
# The list itself lives in scripts/ci/remote-compile-gate.sh, which the cloud run executes, so the
# crates this tier probes and the crates a cloud CLEAN covers are one list.
NO_DEFAULT_PROBE_CRATES="$(bash "$PROJECT_ROOT/scripts/ci/remote-compile-gate.sh" probe-crates | tr '\n' ' ')"
[[ -n "${NO_DEFAULT_PROBE_CRATES// /}" ]] || { echo "FAIL: scripts/ci/remote-compile-gate.sh probe-crates printed no crate"; exit 1; }

if [[ "$HAS_RUST_SRC_CHANGES" == "true" ]]; then
    TIER1F_CRATES=""
    for c in $NO_DEFAULT_PROBE_CRATES; do
        [[ -n "$(git diff --name-only "$BASE_REF" HEAD -- "crates/$c/src" 2>/dev/null)" ]] || continue
        TIER1F_CRATES="$TIER1F_CRATES $c"
    done

    # pierre-server joins the probe ONLY when this push moves a feature gate.
    #
    # It is excluded above because its unit is the whole graph — the cost this
    # script exists to avoid. But the exclusion leaves a real gap, and it red
    # main on 2026-09-09 (85000b1eb): a leaf crate put `pub mod
    # training_history_compute` behind `#[cfg(feature = "tools-data")]` while
    # pierre-server imported it unconditionally. pierre-tool-runtime's own probe
    # was green both sides of the change — the item is simply absent there — so
    # the break existed only from the excluded consumer's side, and CI's Feature
    # Profile Check found it ten minutes later, on main.
    #
    # Same blind spot as carnet#197 on a different axis: 1e-move catches a moved
    # path, this catches a newly-gated one.
    #
    # A compile-free version was measured and abandoned. Grepping for
    # unconditional importers of a cfg-gated item reports 102 hits, of which
    # essentially all are correct: the consumer either enables the feature in its
    # own Cargo.toml (`features = ["http-client"]`) or sits inside a module its
    # parent already gated (`#[cfg(feature = "client-messaging")] pub mod
    # messaging_ingress;`). Filtering on Cargo.toml alone leaves 40, still
    # overwhelmingly correct. Separating the real one needs feature unification
    # across the graph — which is cargo's resolver, i.e. this check.
    #
    # So pay the compile, but only when the trigger fires: a diff that adds or
    # removes a `#[cfg(feature` line in a crate root — 2 of the last 40 commits.
    #
    # Measured with a warm probe cache: 2.3s when a leaf crate changed (the
    # realistic trigger case), 5.7s with nothing changed, and 1m57s when
    # pierre_mcp_server's zero-feature unit has to build from cold. The cold
    # cost is paid once per checkout and is shared with the leaf-crate probes
    # above. A push that only defers or refuses the tier pays none of it.
    if git diff "$BASE_REF" HEAD -- 'crates/*/src/lib.rs' 2>/dev/null \
        | grep -qE '^[+-][[:space:]]*#\[cfg\(feature'; then
        TIER1F_CRATES="$TIER1F_CRATES pierre_mcp_server"
    fi
    if [[ -n "$TIER1F_CRATES" ]]; then
        echo "Tier 1f: --no-default-features probe"
        echo "------------------------------------"
        # CI's no-default-features job checks pierre_mcp_server with every feature off, so
        # it compiles each crate of that graph exactly as this probe does; an optional
        # dependency (pierre-routes-agents) is absent from that graph and still needs its probe.
        TIER1F_PROVEN=false
        # The cloud compile gate checks every probe crate and pierre_mcp_server with features off,
        # so its CLEAN on HEAD's tree covers every crate this tier could pick.
        if TIER1F_COVERED="$("$PROJECT_ROOT/.build/validation/remote-verdict.sh" check compile-gate 2>&1)"; then
            echo "  skipped: $TIER1F_COVERED"
            TIER1F_CRATES=""
        else
            echo "  cloud compile gate: $TIER1F_COVERED"
            if branch_ci_proof 1f; then TIER1F_PROVEN=true; fi
        fi
        # Every crate a green no-default job on this tree covers is skipped below; compile_here,
        # defer_to_branch_ci and refuse_compile decide for what is left.
        TIER1F_LEFT=""
        for c in $TIER1F_CRATES; do
            if [[ "$TIER1F_PROVEN" == "true" ]] \
                && UNIT="$("$PROJECT_ROOT/scripts/ci/no-default-unit.sh" "$c" 2>&1)"; then
                echo "  skipped $c: $UNIT"
                continue
            fi
            [[ "$TIER1F_PROVEN" == "true" ]] && echo "  $c is not covered: $UNIT"
            TIER1F_LEFT="$TIER1F_LEFT $c"
        done
        if [[ -n "$TIER1F_LEFT" ]] && ! WHY_HERE="$(compile_here)"; then
            # Branch CI settles a crate only when its no-default job compiles it. The rest can
            # still go to a branch, but only the cloud compile gate proves them for main.
            TIER1F_CLOUD_ONLY=""
            for c in $TIER1F_LEFT; do
                # pierre_mcp_server is the crate that job checks.
                [[ "$c" == "pierre_mcp_server" ]] && continue
                if ! UNIT="$("$PROJECT_ROOT/scripts/ci/no-default-unit.sh" "$c" 2>&1)"; then
                    echo "  $c needs the cloud compile gate before main: $UNIT"
                    TIER1F_CLOUD_ONLY="$TIER1F_CLOUD_ONLY $c"
                fi
            done
            if WHY_DEFER="$(defer_to_branch_ci)"; then
                echo "  deferred: $WHY_DEFER"
                DEFERRED=" deferred"
                TIER1F_LEFT=""
            else
                refuse_compile 1f "$TIER1F_CLOUD_ONLY"
            fi
        fi
        [[ -z "$TIER1F_LEFT" ]] || { echo "  compiles here: $WHY_HERE"; require_build_warnings; }
        for c in $TIER1F_LEFT; do
            echo "  CARGO_BUILD_WARNINGS=deny cargo check -p $c --no-default-features"
            if ! CARGO_BUILD_WARNINGS=deny cargo check -p "$c" --no-default-features; then
                echo ""
                echo "FAIL: $c has an item unreachable with features off."
                echo "  Its sole caller is behind a #[cfg(feature = ...)]. Either gate"
                echo "  the item with the same cfg, or widen it to \`pub\` if its"
                echo "  siblings are pub for the same reason."
                exit 1
            fi
        done
        echo ""
    fi
fi

# ============================================================================
# TIER 1g: PermissionDenied message review (compile-free)
# ============================================================================
# sanitized_message() passes ErrorCode::PermissionDenied messages through to the
# client verbatim, because the refusal is the only thing that names WHAT was
# refused — the code description says "you do not have permission" and stops
# there. That is a standing commitment, not a one-time review: every future
# refusal a handler writes ships as written, and nothing at the call site says
# so — AppError::new(ErrorCode::PermissionDenied, "…") looks exactly like the
# ~30 codes whose messages are replaced. This tier diffs the construction sites
# in src against the reviewed inventory, so a new refusal fails the push until
# someone reads it, and a stale inventory line cannot outlive its site.
# ============================================================================
# A tool's rejection message reaches the model verbatim, so one naming a
# parameter the schema does not carry tells the caller to retry with a key that
# will never be accepted. Two shapes produce it, and neither reds anything:
# a handler that hard-requires an undeclared parameter fails every
# schema-following caller on every call (detect_patterns required pattern_type
# while declaring nothing), and a rename that moves the schema key and the
# handler's .get() together leaves the message behind (the coach -> agent
# rename left twelve sites reading agent_id and asking for coach_id). The
# handler compiles either way, and a test passing the right key never reads the
# message. Compile-free, module-scoped so a schema in mod.rs covers a handler
# in inner.rs.
if [[ "$HAS_RUST_SRC_CHANGES" == "true" ]] \
    && [[ -x "$PROJECT_ROOT/scripts/ci/check-declared-parameters.sh" ]]; then
    echo "Tier 1i: tool parameter declaration check"
    echo "----------------------------------------"
    if ! "$PROJECT_ROOT/scripts/ci/check-declared-parameters.sh"; then
        echo ""
        echo "FAIL: a tool rejection names a parameter its module never declares!"
        exit 1
    fi
    echo ""
fi

if [[ "$HAS_RUST_SRC_CHANGES" == "true" ]] \
    && [[ -x "$PROJECT_ROOT/scripts/ci/check-permission-denied-messages.sh" ]]; then
    echo "Tier 1g: PermissionDenied message review"
    echo "----------------------------------------"
    if ! "$PROJECT_ROOT/scripts/ci/check-permission-denied-messages.sh"; then
        echo ""
        echo "FAIL: PermissionDenied message review failed!"
        exit 1
    fi
    echo ""
fi

# ============================================================================
# tokio's RwLock is write-preferring with a FIFO queue, so a task holding a
# read guard that then awaits write() on the same lock waits for itself — and
# every later reader and writer queues behind the stuck writer, killing the
# lock for the life of the process. In deployment that is a hang, not a crash:
# Cloud Run 504s each piled-up request at request_timeout while /health keeps
# answering, so the poisoned instance stays in rotation.
#
# Nothing else here catches it. !Send and clippy::await_holding_lock both cover
# only a *std* guard across an await; holding a *tokio* guard across an await is
# the point of tokio locks. Static analysers do not model async guards at all
# (carnet#399). The remaining net is a test that hangs against a job timeout,
# but a branch push runs 8 of 515 server test files. Compile-free, whole-tree,
# and zero findings when it landed — a ratchet, not a cleanup.
if [[ "$HAS_RUST_SRC_CHANGES" == "true" ]] \
    && [[ -x "$PROJECT_ROOT/scripts/ci/check-async-lock-guards.sh" ]]; then
    echo "Tier 1h: Async lock guard check"
    echo "-------------------------------"
    if ! "$PROJECT_ROOT/scripts/ci/check-async-lock-guards.sh"; then
        echo ""
        echo "FAIL: async lock guard check failed!"
        exit 1
    fi
    echo ""
fi

# ----------------------------------------------------------------------------
# Tier 1j: satellite declaration reconciliation (compile-free, no network, ~1s)
# ----------------------------------------------------------------------------
#
# satellites.toml is the single declaration the whole bump chain reads. When it
# disagrees with the manifests the chain does not fail — it does the wrong thing
# quietly. A pin with no stanza gets no lane and no diamond rule, which is how
# dravr-cageux sat five releases behind; a stanza with no pin is a lane pointed at a
# dependency this repo dropped, which resolves a version forever and reports success;
# and a satellite pin in a file outside Cargo.toml / crates/*/Cargo.toml is left
# behind by every bump while the run reports success, with no lockfile to catch it.
#
# Only the OFFLINE half runs here. The release comparison needs ~9 GitHub API calls
# per pin, and it stopped being a useful push gate the day every satellite got a
# lane: a laned pin is reported and never failed on, so gating a push on the network
# half would mostly gate on GitHub's availability. That half stays a daily job.
if [[ -x "$PROJECT_ROOT/scripts/ci/check-satellite-drift.sh" ]] \
    && git diff --name-only "$BASE_REF"...HEAD 2>/dev/null \
       | grep -qE '(^|/)Cargo\.toml$|^satellites\.toml$|^scripts/ci/satellite-pin\.sh$|^scripts/ci/check-satellite-drift\.sh$'; then
    echo "Tier 1j: Satellite declaration reconciliation"
    echo "---------------------------------------------"
    if ! "$PROJECT_ROOT/scripts/ci/check-satellite-drift.sh" --offline; then
        echo ""
        echo "FAIL: satellites.toml does not reconcile with the manifests!"
        exit 1
    fi
    echo ""
fi

# ----------------------------------------------------------------------------
# Tier 1k: i18n key resolution (compile-free, ~1s)
# ----------------------------------------------------------------------------
#
# Locale parity compares the five locales to each other, so a key
# deleted from all five stays in parity while every caller renders the raw key
# to the athlete. `app.weeklyReport` shipped that way as the literal heading of
# the mobile group insights panel, in every language, because the commit that
# moved it to `groups.weeklyReport` repointed its sibling in the same file and
# missed it. This closes the other direction: a literal key a client asks for
# must exist in the catalogue.
if [[ -x "$PROJECT_ROOT/scripts/ci/check-i18n-keys.sh" ]] \
    && git diff --name-only "$BASE_REF"...HEAD 2>/dev/null \
       | grep -qE '^frontend/src/.*\.tsx?$|^packages/i18n/'; then
    echo "Tier 1k: i18n key resolution"
    echo "----------------------------"
    if ! "$PROJECT_ROOT/scripts/ci/check-i18n-keys.sh"; then
        echo ""
        echo "FAIL: a client asks for a translation key the catalogue does not carry!"
        exit 1
    fi
    echo ""
fi

# The same second, the other half of the same promise: the web build strips
# the keys the server alone renders from every catalogue it bundles
# (frontend/scripts/strip-server-rendered-keys.ts), so a listed key a client
# references must be on the web's keep-list or it renders raw. Fires on any
# client source, the list, the keep-list, the native-only families and the
# scan itself.
if [[ -x "$PROJECT_ROOT/scripts/ci/check-server-rendered-keys.sh" ]] \
    && git diff --name-only "$BASE_REF"...HEAD 2>/dev/null \
       | grep -qE '^frontend/src/|^packages/[^/]+/src/|^frontend/scripts/(server-rendered-keys\.keep|native-only-keys)\.txt$|^scripts/ci/(check-server-rendered-keys(\.test)?\.sh|server_rendered_key_refs\.py)$'; then
    echo "Tier 1k: server-rendered keys stay off the client"
    echo "-------------------------------------------------"
    if ! "$PROJECT_ROOT/scripts/ci/check-server-rendered-keys.test.sh" >/dev/null; then
        echo ""
        echo "FAIL: check-server-rendered-keys.test.sh — the scan no longer catches what it is pinned to catch!"
        exit 1
    fi
    if ! "$PROJECT_ROOT/scripts/ci/check-server-rendered-keys.sh"; then
        echo ""
        echo "FAIL: a client references a server-rendered key the web build strips, or the keep-list is stale!"
        exit 1
    fi
    echo ""
fi

# ----------------------------------------------------------------------------
# Tier 1l: generated Boreal stylesheets (compile-free, ~1s)
# ----------------------------------------------------------------------------
#
# Every server-rendered hosted page embeds one stylesheet generated from the
# Boreal tokens (crates/pierre-core/src/hosted_page.css). The crates cannot run
# the generator, so the file is committed, and a committed generated file goes
# stale the moment a token moves. The fourteen templates it replaced had each
# kept a private copy of a palette the product retired months before, because
# nothing tied them to the tokens. The web stylesheet imports a token block
# generated from the same source, for the same reason: it used to keep a hand
# copy of the tree. The Swift app vendors a JSON export of the tokens
# (packages/shared-constants/boreal-tokens.json), committed for the same reason
# again: its repository runs no JavaScript. The gate regenerates and diffs all
# three, holds every hosted template to the shared sheet and the web stylesheet
# to its block.
# It runs when anything a sheet is built from, or anything that embeds one, is
# in the push; a change to the gate or its generators also runs its self-test.
if [[ -x "$PROJECT_ROOT/scripts/ci/check-hosted-css.sh" ]] \
    && git diff --name-only "$BASE_REF"...HEAD 2>/dev/null \
       | grep -qE '^crates/pierre-core/src/hosted_page\.css$|^crates/[^/]+/(templates|src)/.*\.html$|^packages/shared-constants/(src/(design-system|brands|wcag)\.ts|scripts/(generate-hosted-css|generate-client-css|generate-native-tokens)\.ts|boreal-tokens\.json)$|^frontend/public/brand/mark-ink-96\.png$|^frontend/src/(index|boreal-tokens\.generated)\.css$|^scripts/ci/check-hosted-css(\.test)?\.sh$'; then
    echo "Tier 1l: Generated Boreal stylesheets"
    echo "-------------------------------------"
    if ! "$PROJECT_ROOT/scripts/ci/check-hosted-css.sh"; then
        echo ""
        echo "FAIL: a generated Boreal stylesheet is stale, or a template or client stylesheet draws outside it!"
        exit 1
    fi
    if git diff --name-only "$BASE_REF"...HEAD 2>/dev/null \
        | grep -qE '^packages/shared-constants/(scripts/|src/wcag\.ts$)|^scripts/ci/check-hosted-css(\.test)?\.sh$'; then
        if ! "$PROJECT_ROOT/scripts/ci/check-hosted-css.test.sh"; then
            echo ""
            echo "FAIL: the generated-stylesheet gate no longer catches what its self-test plants!"
            exit 1
        fi
    fi
    echo ""
fi

# ----------------------------------------------------------------------------
# Tier 1m: workflow test targets (compile-free, ~1s)
# ----------------------------------------------------------------------------
#
# A workflow names test binaries by `cargo test --test <name>`, and cargo
# refuses the whole command when one name has no target. The push that moves
# or renames a test file does not run the cron lanes that name it, so the break
# surfaces the next morning and every morning after: llm-live-cron.yml went red
# on six scheduled runs over a file 5a20567bb moved to dravr-embacle
# (carnet#474). This resolves every static `--test` in .github/workflows
# against the workspace's test targets, honouring each command's -p selection.
# It runs when either side can change: a workflow, a test file, or a manifest.
if [[ -x "$PROJECT_ROOT/scripts/ci/check-workflow-test-targets.sh" ]] \
    && git diff --name-only "$BASE_REF"...HEAD 2>/dev/null \
       | grep -qE '^\.github/workflows/|^crates/[^/]+/tests/|(^|/)Cargo\.toml$|^scripts/ci/check-workflow-test-targets\.sh$'; then
    echo "Tier 1m: Workflow test targets"
    echo "------------------------------"
    if ! "$PROJECT_ROOT/scripts/ci/check-workflow-test-targets.sh"; then
        echo ""
        echo "FAIL: a workflow runs a cargo test target the workspace does not have!"
        exit 1
    fi
    echo ""
fi

# ----------------------------------------------------------------------------
# Tier 1n: shipped server feature set parity (compile-free, instant)
# ----------------------------------------------------------------------------
#
# carnet#928. The production `--features` string is literal in the Dockerfile's
# builder stage (cook + build), the server-binaries action and ci-backend's
# production clippy entry. A feature added to one ships an image CI never
# linted, or a docker-compose image that differs from dev. Runs when any of the
# four sites or the gate changes; not existence-guarded, so a missing gate fails.
if git diff --name-only "$BASE_REF"...HEAD 2>/dev/null \
    | grep -qE '^(docker/images/server/Dockerfile|\.github/actions/server-binaries/action\.yml|\.github/workflows/ci-backend\.yml|scripts/ci/check-server-features(\.test)?\.sh)$'; then
    echo "Tier 1n: Server feature set parity"
    echo "----------------------------------"
    if ! "$PROJECT_ROOT/scripts/ci/check-server-features.sh"; then
        echo ""
        echo "FAIL: the shipped server feature set differs between its build sites!"
        exit 1
    fi
    if ! "$PROJECT_ROOT/scripts/ci/check-server-features.test.sh"; then
        echo ""
        echo "FAIL: the server feature parity gate no longer catches what its self-test plants!"
        exit 1
    fi
    echo ""
fi

# ----------------------------------------------------------------------------
# Tier 1n-tls: the server's reqwest TLS backend (compile-free, cargo tree, ~1s)
# ----------------------------------------------------------------------------
#
# carnet#1960. Every reqwest client in the shipped server runs on native-tls,
# so on the image's OpenSSL 3.5 and its X25519MLKEM768 post-quantum key
# exchange; rustls in this build runs on ring, which has none. A Cargo.toml
# feature edit anywhere can move that, so the gate runs on any manifest,
# lockfile, Dockerfile or gate change. cargo tree resolves metadata only.
if git diff --name-only "$BASE_REF"...HEAD 2>/dev/null \
    | grep -qE '(^|/)Cargo\.(toml|lock)$|^docker/images/server/Dockerfile$|^scripts/ci/check-server-tls-backend(\.test)?\.sh$'; then
    echo "Tier 1n-tls: Server TLS backend"
    echo "-------------------------------"
    if ! "$PROJECT_ROOT/scripts/ci/check-server-tls-backend.sh"; then
        echo ""
        echo "FAIL: the server's reqwest clients no longer run on native-tls (OpenSSL)!"
        exit 1
    fi
    if ! "$PROJECT_ROOT/scripts/ci/check-server-tls-backend.test.sh"; then
        echo ""
        echo "FAIL: the server TLS backend gate no longer catches what its self-test plants!"
        exit 1
    fi
    echo ""
fi

# ----------------------------------------------------------------------------
# Tier 1p: unused dependencies (compile-free, ~2s)
# ----------------------------------------------------------------------------
#
# A dependency no target of its crate names, or a normal one only its tests
# use, is the phantom dependency the coding standards forbid; the first scan
# found 87 across 24 crates. cargo-shear parses every target's source without
# compiling, so this runs when a manifest changes and also when Rust source
# does: deleting the last `use` of a crate leaves its manifest line unused.
# A change to the gate or its self-test also runs the self-test. CI's fast
# gate runs both on every push; this catches it before the push.
if [[ -x "$PROJECT_ROOT/scripts/ci/check-unused-deps.sh" ]] \
    && git diff --name-only "$BASE_REF"...HEAD 2>/dev/null \
       | grep -qE '(^|/)Cargo\.(toml|lock)$|^crates/.*\.rs$|^scripts/ci/check-unused-deps(\.test)?\.sh$'; then
    echo "Tier 1p: Unused dependencies"
    echo "----------------------------"
    if ! "$PROJECT_ROOT/scripts/ci/check-unused-deps.sh"; then
        echo ""
        echo "FAIL: a crate declares a dependency its code never names, or a normal one only its tests use!"
        exit 1
    fi
    if git diff --name-only "$BASE_REF"...HEAD 2>/dev/null \
        | grep -qE '^scripts/ci/check-unused-deps(\.test)?\.sh$'; then
        if ! "$PROJECT_ROOT/scripts/ci/check-unused-deps.test.sh"; then
            echo ""
            echo "FAIL: the unused-dependency gate no longer catches what its self-test plants!"
            exit 1
        fi
    fi
    echo ""
fi

# ----------------------------------------------------------------------------
# Tier 1q: workflow lockfile (compile-free, network, ~5s)
# ----------------------------------------------------------------------------
#
# .github/workflows/actions.lock records the commit every workflow's actions
# resolved to, and the runner rejects a job whose `uses:` the lock does not
# record. A push that changes a workflow or composite without relocking would
# land a lane that fails at "Set up job", and so would a symlink the repository
# archive cannot hold, which every `$/` step extracts (.gitattributes decides
# what the archive leaves out). `gh actions-lock --verify` is the
# same check the "Guard: actions lockfile" lane runs; it needs gh and the
# pinned extension, and fails with the install command when they are missing.
# A remote session has neither provisioned, so it defers to that lane, the way
# the disk hooks stand down there. Not existence-guarded: a missing gate fails.
if git diff --name-only "$BASE_REF"...HEAD 2>/dev/null \
    | grep -qE '^\.github/(workflows|actions)/|^\.gitattributes$|^scripts/ci/check-actions-lock(\.test)?\.sh$'; then
    echo "Tier 1q: Workflow lockfile"
    echo "--------------------------"
    if [[ -n "${CLAUDE_CODE_REMOTE_SESSION_ID:-}" || "${CLAUDE_CODE_REMOTE:-}" == "true" ]]; then
        echo "Remote session: gh-actions-lock is not provisioned here; the 'Guard: actions"
        echo "lockfile' workflow runs this check on the push."
    else
        if ! "$PROJECT_ROOT/scripts/ci/check-actions-lock.test.sh"; then
            echo ""
            echo "FAIL: the workflow lockfile gate no longer catches what its self-test plants!"
            exit 1
        fi
        if ! "$PROJECT_ROOT/scripts/ci/check-actions-lock.sh"; then
            echo ""
            echo "FAIL: .github/workflows/actions.lock does not cover the workflows as they stand!"
            exit 1
        fi
    fi
    echo ""
fi

# ----------------------------------------------------------------------------
# Tier 1o: Merge-Risk one-way doors (compile-free, instant, every push)
# ----------------------------------------------------------------------------
#
# carnet#663. A revert undoes most changes, but not an applied migration, a
# destroyed secret or a delivered notification, and nothing at commit or squash
# time told those apart. A push whose diff touches one of those surfaces fails
# here until a commit in the range carries `Merge-Risk: ONE-WAY · <why>`, so the
# reviewer reads it in full. Every push, not a changed-file class: the surfaces
# span migrations, crates and any file that could run a whole-set secret
# replace. Not existence-guarded, like Tier 1e-move: a missing gate fails.
echo "Tier 1o: Merge-Risk one-way doors"
echo "---------------------------------"
if ! "$PROJECT_ROOT/scripts/ci/check-merge-risk.sh" "$PUSH_BASE"; then
    echo ""
    echo "FAIL: Merge-Risk one-way-door check failed!"
    exit 1
fi
# The self-test also lifts the fast gate's Merge-Risk step out of ci-backend.yml
# and runs it, so an edit to the workflow runs it too.
if git diff --name-only "$BASE_REF"...HEAD 2>/dev/null \
    | grep -qE '^(scripts/ci/check-merge-risk(\.test)?\.sh|\.github/workflows/ci-backend\.yml)$'; then
    if ! "$PROJECT_ROOT/scripts/ci/check-merge-risk.test.sh"; then
        echo ""
        echo "FAIL: the Merge-Risk gate no longer catches what its self-test plants!"
        exit 1
    fi
fi
echo ""

# Tier 1 runs check-activity-writers.sh inside architectural-validation.sh;
# an edit to the gate itself also runs its self-test, which plants a direct
# cache writer and a by-date prune and expects both to fail (carnet#1482).
if git diff --name-only "$BASE_REF"...HEAD 2>/dev/null \
    | grep -qE '^scripts/ci/check-activity-writers(\.test)?\.sh$'; then
    echo "Tier 1o-writers: activity writers gate self-test"
    echo "-------------------------------------------------"
    if ! "$PROJECT_ROOT/scripts/ci/check-activity-writers.test.sh"; then
        echo ""
        echo "FAIL: the activity writers gate no longer catches what its self-test plants!"
        exit 1
    fi
    echo ""
fi

# A pipefail gate that pipes into grep -q reads a real match as none once its
# input outgrows the pipe buffer (carnet#1889). Any change to a scripts/ci
# script runs the scan; an edit to the scan itself also runs its self-test.
if git diff --name-only "$BASE_REF"...HEAD 2>/dev/null \
    | grep -E '^scripts/ci/[^/]+\.sh$' >/dev/null; then
    echo "Tier 1o-pipes: no pipe into grep -q under pipefail"
    echo "---------------------------------------------------"
    if ! "$PROJECT_ROOT/scripts/ci/check-pipe-grep.sh"; then
        echo ""
        echo "FAIL: a CI gate pipes into grep -q under pipefail!"
        exit 1
    fi
    if git diff --name-only "$BASE_REF"...HEAD 2>/dev/null \
        | grep -E '^scripts/ci/check-pipe-grep(\.test)?\.sh$' >/dev/null; then
        if ! "$PROJECT_ROOT/scripts/ci/check-pipe-grep.test.sh"; then
            echo ""
            echo "FAIL: the pipe scan no longer catches what its self-test plants!"
            exit 1
        fi
    fi
    echo ""
fi

# Tier 1 runs check-history-walk-single-source.sh inside
# architectural-validation.sh; an edit to the gate itself also runs its
# self-test, which plants a spawn in the budgeted read, a history_import and a
# history_keys symbol, a stray coverage type and a second source or read
# order, and expects each to fail (carnet#1482).
if git diff --name-only "$BASE_REF"...HEAD 2>/dev/null \
    | grep -qE '^scripts/ci/check-history-walk-single-source(\.test)?\.sh$'; then
    echo "Tier 1o-history-walk: history walk single-source gate self-test"
    echo "----------------------------------------------------------------"
    if ! "$PROJECT_ROOT/scripts/ci/check-history-walk-single-source.test.sh"; then
        echo ""
        echo "FAIL: the history walk single-source gate no longer catches what its self-test plants!"
        exit 1
    fi
    echo ""
fi

# Tier 1 runs check-test-number-substring.sh inside architectural-validation.sh;
# an edit to the gate itself also runs its self-test, which plants negated
# bare-number substring checks and expects each to fail (carnet#1821).
if git diff --name-only "$BASE_REF"...HEAD 2>/dev/null \
    | grep -qE '^scripts/ci/check-test-number-substring(\.test)?\.sh$'; then
    echo "Tier 1o-number-substring: test number substring gate self-test"
    echo "---------------------------------------------------------------"
    if ! "$PROJECT_ROOT/scripts/ci/check-test-number-substring.test.sh"; then
        echo ""
        echo "FAIL: the number substring gate no longer catches what its self-test plants!"
        exit 1
    fi
    echo ""
fi

# ============================================================================
# REMOVED: Heavy compilation tiers (per-crate clippy, schema test, targeted
# tests) now run in CI's ci-backend.yml as parallel jobs from the start of
# every push:
#
#   - preflight-clippy   — per-crate clippy on changed leaf crates (3–5 min)
#   - clippy             — full-workspace clippy (10–12 min)
#   - backend-tests      — SQLite shards (cron, or a dispatch asking for them)
#
# CI now also runs PostgreSQL integration tests (ci-postgres.yml) and HTTP/MCP
# integration tests (server-e2e.yml) on every push, so the previous
# "targeted tests" local gate is redundant.
#
# The Agent MUST monitor CI on every push and not consider work complete until
# the relevant workflows are green. See AGENTS.md → "After Pushing".
# ============================================================================

# ============================================================================
# TIER 4: Shared Package Tests (if packages/* changed)
# ============================================================================
# packages/chat-utils, ui-logic, domain-utils and mcp-types hold logic that
# lives outside frontend/. Their vitest suites never reach frontend's runner: its
# vitest `include` is 'src/**', so nothing ran them. Seconds to run, and it is the only local gate
# on that code.
if [[ "$HAS_SHARED_PACKAGE_CHANGES" == "true" ]]; then
    echo "Tier 4: Shared Package Tests"
    echo "----------------------------"
    # A filter that matches no package exits 0, so count the suites first: an
    # empty selection must never report green.
    PACKAGE_TEST_FILES="$(find "$PROJECT_ROOT/packages" -path '*__tests__*' -name '*.test.ts*' 2>/dev/null | wc -l | tr -d ' ')"
    if [[ "$PACKAGE_TEST_FILES" -eq 0 ]]; then
        echo "FAIL: no shared-package test files found under packages/*/__tests__/!"
        exit 1
    fi
    echo "  $PACKAGE_TEST_FILES test file(s)"
    if branch_ci_proof 4; then
        echo "  skipped: branch CI type-checked, linted and tested the shared packages on this tree"
    else
        if ! (cd "$PROJECT_ROOT" && bun run typecheck:packages); then
            echo "FAIL: shared package type-check failed!"
            exit 1
        fi
        if ! (cd "$PROJECT_ROOT" && bun run lint:packages); then
            echo "FAIL: shared package lint failed!"
            exit 1
        fi
        if ! (cd "$PROJECT_ROOT" && bun run test:packages); then
            echo "FAIL: shared package tests failed!"
            exit 1
        fi
    fi
    echo ""
fi

# ============================================================================
# TIER 5: Frontend Validation (frontend/ or a shared package it compiles against)
# ============================================================================
if [[ "$RUN_WEB_TIER" == "true" ]]; then
    echo "Tier 5: Frontend Validation"
    echo "---------------------------"
    if branch_ci_proof 5; then
        echo "  skipped: branch CI type-checked, linted and tested the frontend on this tree"
    elif [[ -f "$PROJECT_ROOT/scripts/ci/pre-push-frontend-tests.sh" ]]; then
        if ! "$PROJECT_ROOT/scripts/ci/pre-push-frontend-tests.sh"; then
            echo "FAIL: Frontend validation failed!"
            exit 1
        fi
    else
        echo "WARN: pre-push-frontend-tests.sh not found, skipping"
    fi
    echo ""
fi

# ============================================================================
# TIER 5b: Design System Validation (if web UI changed)
#
# Compile-free token/primitive conformance, for the web client's ratchets.
# ============================================================================
if [[ "$RUN_WEB_TIER" == "true" ]]; then
    echo "Tier 5b: Design System Validation"
    echo "---------------------------------"
    if [[ -f "$PROJECT_ROOT/scripts/ci/design-system-validation.sh" ]]; then
        if ! "$PROJECT_ROOT/scripts/ci/design-system-validation.sh"; then
            echo "FAIL: Design system validation failed!"
            exit 1
        fi
    else
        echo "WARN: design-system-validation.sh not found, skipping"
    fi
    echo ""
fi

# ============================================================================
# TIER 6: SDK Validation (sdk/ or packages/mcp-types)
# ============================================================================
if [[ "$RUN_SDK_TIER" == "true" ]]; then
    echo "Tier 6: SDK Validation"
    echo "----------------------"
    if branch_ci_proof 6; then
        echo "  skipped: branch CI built and unit-tested the SDK on this tree"
    elif [[ -d "$PROJECT_ROOT/sdk/node_modules" ]]; then
        # Build first: several unit tests assert against dist/ (the published
        # bin's shebang, --version, the shipped declarations), so a stale build
        # reports failures the source does not have — and, worse, could pass an
        # artifact that no longer matches src/.
        echo "Building SDK..."
        sdk_build_log="$(mktemp)"
        if ! (cd "$PROJECT_ROOT/sdk" && bun run build) > "$sdk_build_log" 2>&1; then
            tail -20 "$sdk_build_log"
            rm -f "$sdk_build_log"
            echo "FAIL: SDK build failed!"
            exit 1
        fi
        rm -f "$sdk_build_log"

        # The test output is captured rather than piped, because a pipeline
        # reports the LAST command's status — `jest | tail` is always 0, so a
        # piped form reported success over failing tests.
        #
        # jest is invoked through node rather than `bun run test:unit`: `bun run`
        # puts its own `node` shim first on PATH, so everything a script spawns
        # executes on bun's runtime, and jest cannot start there on macOS — all
        # suites die in jest-runtime with "Attempted to assign to readonly
        # property" and report 0 tests. Reproduced on bun 1.3.13 and 1.3.4, so it
        # is the darwin runtime, not version drift. CI keeps using `bun run
        # test:unit` on ubuntu, where it works; this runs the same jest with the
        # same args, only on a runtime that can start it. Keep the args in sync
        # with the `test:unit` script in sdk/package.json.
        # `node` is commonly an nvm lazy-load shell function, which does not
        # exist in a non-interactive script, so resolve a real binary first.
        sdk_node="$(command -v node || true)"
        if [[ -z "$sdk_node" && -s "${NVM_DIR:-$HOME/.nvm}/nvm.sh" ]]; then
            # shellcheck disable=SC1090,SC1091
            . "${NVM_DIR:-$HOME/.nvm}/nvm.sh" >/dev/null 2>&1 || true
            sdk_node="$(command -v node || true)"
        fi

        if [[ -z "$sdk_node" ]]; then
            echo "SKIP: no node binary found to run jest. CI runs the SDK suite."
        else
            echo "Running SDK unit tests..."
            sdk_test_log="$(mktemp)"
            if ! (cd "$PROJECT_ROOT/sdk" && "$sdk_node" node_modules/.bin/jest --testPathPattern=test/unit) > "$sdk_test_log" 2>&1; then
                tail -25 "$sdk_test_log"
                rm -f "$sdk_test_log"
                echo "FAIL: SDK tests failed!"
                exit 1
            fi
            tail -5 "$sdk_test_log"
            rm -f "$sdk_test_log"
            echo "OK: SDK tests passed"
        fi
    else
        echo "WARN: sdk/node_modules not found, skipping"
    fi
    echo ""
fi

# ============================================================================
# SUCCESS - Create marker file
# ============================================================================
END_TIME=$(date +%s)
DURATION=$((END_TIME - START_TIME))

CURRENT_COMMIT=$(git rev-parse HEAD)
# "<unix time> <HEAD sha>", plus " deferred" when Tier 1e or 1f was left to the branch's CI:
# .build/hooks/pre-push reads the three words.
echo "$END_TIME $CURRENT_COMMIT$DEFERRED" > "$MARKER_FILE"

echo "==========================================="
echo "Local pre-push validation passed"
echo "==========================================="
echo ""
echo "Duration: ${DURATION}s (~$((DURATION / 60))m $((DURATION % 60))s)"
echo "Marker:   .git/validation-passed (valid for ${VALIDATION_TTL_MINUTES} minutes)"
if [[ -n "$DEFERRED" ]]; then
    echo "          deferred: it admits a push to feature/* or claude/* branches only, never main"
fi
echo ""
echo "Local validation covers fmt + architecture + secrets + vendor-readonly. Its two"
echo "compile tiers (1e changed server-test clippy, 1f --no-default-features probe) never"
echo "compile on a developer machine: a cloud compile-gate CLEAN or green branch CI for this"
echo "tree passes them, and a feature/* or claude/* branch defers them to its CI. The heavy"
echo "gates run in CI on every push."
echo ""

# ============================================================================
# What this gate CANNOT see — named, because a green run here reads as coverage
# ============================================================================
# Clippy is deliberately not run locally: a full-workspace pass costs more CPU
# than this gate is allowed to spend, and CI runs it on every push. The cost of
# that trade is that a whole lint class — pedantic/nursery lints, doc_markdown
# and too_long_first_doc_paragraph among them — is invisible until CI reports,
# and `cargo check` finds NONE of them. On 2026-08-26 that cost four
# red-then-fix-then-wait cycles on main for four doc comments.
#
# Tier 1f narrows the --no-default-features blind spot but does not close it:
# pierre-server's own cfg sites, the `production` feature matrix arm, and the
# optional-dep crates stay CI-only (feature-profiles job), deliberately. It
# probes the cargo-FEATURE axis only — the target-cfg axis (#[cfg(windows)],
# the bd1afbb85 log_drain class) has no local gate at all: cross-compiling to
# msvc is not feasible here, so the weekly cross-platform cron lane is the
# only check on it.
#
# So this prints the exact scoped commands for what THIS diff touched. Running
# them is a judgement call, not a gate: seconds on a warm target/, minutes on a
# cold one. Nothing below spends CPU — it is git-diff and echo.
if [[ "$HAS_RUST_CHANGES" == "true" ]]; then
    ADVISORY_CRATES=$(echo "$CHANGED_FILES" \
        | grep '^crates/' \
        | sed 's|^crates/||; s|/.*||' \
        | sort -u \
        | grep -v '^pierre-server$' \
        || true)
    # --edited-only, as in Tier 1e: the lint scope. Without it a src change
    # would print a clippy line for every server test binary.
    ADVISORY_TARGETS=$(echo "$CHANGED_FILES" | "$PROJECT_ROOT/scripts/ci/server-suites.sh" changed-targets --edited-only)

    # Clippy runs in a cloud session, not on this machine (the remote-trigger skill), so the
    # advice names that run, and stays quiet when a compile-gate CLEAN already covers HEAD's tree.
    if { [[ -n "$ADVISORY_CRATES" ]] || [[ -n "$ADVISORY_TARGETS" ]]; } \
        && ! "$PROJECT_ROOT/.build/validation/remote-verdict.sh" check compile-gate >/dev/null 2>&1 \
        && ! "$PROJECT_ROOT/.build/validation/branch-ci-proof.sh" check 1e >/dev/null 2>&1; then
        echo "NOT COVERED HERE — clippy (deliberate: CPU). CI runs it; a cloud run catches it sooner:"
        echo "  .claude/skills/remote-trigger/remote-trigger.sh prepare   (workspace clippy + every --no-default-features probe)"
        echo "  this push reaches: $(echo "$ADVISORY_CRATES" $ADVISORY_TARGETS | tr '\n' ' ' | xargs)"
        echo ""
        echo "  A red clippy run's error list is PARTIAL: a crate whose dependency"
        echo "  failed to compile emits nothing, which reads the same as clean. Fix"
        echo "  what it reports and expect the next run to find more, not fewer."
        echo ""
    fi
fi
if [[ -n "$DEFERRED" ]]; then
    echo "You can now push this branch, and land its tree on main once its CI is green:"
    echo "  git push origin $(git symbolic-ref --short HEAD)"
else
    echo "You can now push:"
    echo "  git push"
fi
echo ""
echo "AFTER PUSHING — REQUIRED:"
echo "  Monitor CI until green. The Agent does NOT consider work complete until the"
echo "  relevant CI workflows pass. Watch:"
echo "    https://github.com/dravr-ai/dravr-platform/actions?query=branch%3A$(git rev-parse --abbrev-ref HEAD 2>/dev/null || echo '<branch>')"
echo ""
