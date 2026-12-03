#!/usr/bin/env bash
# ABOUTME: Fixture test for fetch-dev-config.sh — runs it against a stub gh serving a fake dravr-savoir and dravr-chantier
# ABOUTME: Pins every fail-closed refusal (empty token, failed clone, missing var-file, failed or empty read) and a good read
#
# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) 2026 dravr.ai
#
# The script runs only inside the eval lanes, against private repositories this
# public repository's CI cannot read, so this test is its only verification
# before a dispatch meets it. The cases that matter are the refusals: a lane
# that ran on a chain it did not read would grade the wrong model.
#
# Usage: scripts/ci/fetch-dev-config.test.sh — bash and coreutils, no network.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
UNDER_TEST="$SCRIPT_DIR/fetch-dev-config.sh"

WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
OUT="$WORK/out"
DEST="$WORK/dev-config"
GH_OUTPUT_FILE="$WORK/github-output"

failures=0
pass() { echo "  ✅ $1"; }
fail() { echo "  ❌ $1"; failures=$((failures + 1)); }

# The stub gh. `repo clone` copies $SAVOIR_FIXTURE (or fails when it is
# "fail"); `api` prints $CHANTIER_FIXTURE's content (or fails when it is
# "fail"). It records the token each call ran with, so the test can tell the
# two tokens were not swapped.
BIN="$WORK/bin"
mkdir -p "$BIN"
cat >"$BIN/gh" <<'STUB'
#!/usr/bin/env bash
set -euo pipefail
case "$1 $2" in
  "repo clone")
    printf 'clone %s\n' "${GH_TOKEN}" >>"${GH_CALLS}"
    [ "${SAVOIR_FIXTURE}" = fail ] && { echo "stub: clone refused" >&2; exit 1; }
    cp -R "${SAVOIR_FIXTURE}" "$4"
    ;;
  "api -H")
    printf 'api %s\n' "${GH_TOKEN}" >>"${GH_CALLS}"
    [ "${CHANTIER_FIXTURE}" = fail ] && { echo '{"message":"Not Found"}'; exit 1; }
    cat "${CHANTIER_FIXTURE}"
    ;;
  *) echo "stub: unexpected gh call: $*" >&2; exit 2 ;;
esac
STUB
chmod +x "$BIN/gh"

SAVOIR_GOOD="$WORK/savoir-good"
mkdir -p "$SAVOIR_GOOD/platform/infra"
printf 'llm_chain = "copilot_sdk=some-model"\n' >"$SAVOIR_GOOD/platform/infra/dev.private.tfvars"
SAVOIR_NOFILE="$WORK/savoir-nofile"
mkdir -p "$SAVOIR_NOFILE/platform"
SAVOIR_EMPTY="$WORK/savoir-empty"
mkdir -p "$SAVOIR_EMPTY/platform/infra"
: >"$SAVOIR_EMPTY/platform/infra/dev.private.tfvars"
MAIN_GOOD="$WORK/main.tf"
printf '  CONTREMAITRE_REPO   = "dravr-ai/dravr-contremaitre"\n' >"$MAIN_GOOD"
MAIN_EMPTY="$WORK/main-empty.tf"
: >"$MAIN_EMPTY"

run() { # $1 = savoir token, $2 = chantier token, $3 = savoir fixture, $4 = chantier fixture; echoes the exit code
  local code=0
  : >"$GH_OUTPUT_FILE"
  : >"$WORK/gh-calls"
  env PATH="$BIN:$PATH" GH_CALLS="$WORK/gh-calls" GITHUB_OUTPUT="$GH_OUTPUT_FILE" \
    SAVOIR_TOKEN="$1" CHANTIER_TOKEN="$2" SAVOIR_FIXTURE="$3" CHANTIER_FIXTURE="$4" \
    "$UNDER_TEST" "$DEST" >"$OUT" 2>&1 || code=$?
  echo "$code"
}

expect() { # $1 = label, $2 = actual exit, $3 = wanted exit, $4 = output fragment
  if [ "$2" = "$3" ] && grep -qF -- "$4" "$OUT"; then pass "$1"; else
    fail "$1 (exit $2, wanted $3, output lacks '$4')"; sed 's/^/       /' "$OUT"
  fi
}

no_outputs() { # $1 = label
  if [ ! -s "$GH_OUTPUT_FILE" ]; then pass "$1"; else fail "$1 ($(tr '\n' ' ' <"$GH_OUTPUT_FILE"))"; fi
}

mode_of() { stat -c '%a' "$1" 2>/dev/null || stat -f '%Lp' "$1"; }

echo "fetch-dev-config.sh"

# ── Misuse ───────────────────────────────────────────────────────────────────
code=0; "$UNDER_TEST" >"$OUT" 2>&1 || code=$?
expect "no output directory is misuse" "$code" 2 "usage:"

# ── Each refusal ─────────────────────────────────────────────────────────────
expect "an empty savoir token refuses" "$(run "" ct "$SAVOIR_GOOD" "$MAIN_GOOD")" 1 "secrets.DRAVR_CARNET_TOKEN is empty"
no_outputs "and writes no output"
expect "a failed savoir clone refuses" "$(run st ct fail "$MAIN_GOOD")" 1 "could not clone dravr-ai/dravr-savoir"
no_outputs "and writes no output"
if [ ! -e "$DEST.savoir" ]; then pass "and leaves no clone behind"; else fail "and leaves no clone behind"; fi
expect "a savoir without the var-file refuses" "$(run st ct "$SAVOIR_NOFILE" "$MAIN_GOOD")" 1 "has no platform/infra/dev.private.tfvars"
expect "an empty var-file refuses" "$(run st ct "$SAVOIR_EMPTY" "$MAIN_GOOD")" 1 "has no platform/infra/dev.private.tfvars"
no_outputs "and writes no output"
expect "an empty chantier token refuses" "$(run st "" "$SAVOIR_GOOD" "$MAIN_GOOD")" 1 "secrets.DRAVR_PRIVATE_DEPS_TOKEN is empty"
no_outputs "and writes no output"
expect "a failed chantier read refuses" "$(run st ct "$SAVOIR_GOOD" fail)" 1 "could not read dravr-ai/dravr-chantier"
no_outputs "and writes no output"
expect "an empty main.tf refuses" "$(run st ct "$SAVOIR_GOOD" "$MAIN_EMPTY")" 1 "read as empty"
no_outputs "and writes no output"

# ── A good read ──────────────────────────────────────────────────────────────
expect "both reads succeed" "$(run savoir-tok chantier-tok "$SAVOIR_GOOD" "$MAIN_GOOD")" 0 "read dev's config"
if cmp -s "$SAVOIR_GOOD/platform/infra/dev.private.tfvars" "$DEST/dev.private.tfvars"; then
  pass "the var-file is savoir's, byte for byte"
else fail "the var-file is savoir's, byte for byte"; fi
if cmp -s "$MAIN_GOOD" "$DEST/main.tf"; then pass "main.tf is chantier's, byte for byte"; else
  fail "main.tf is chantier's, byte for byte"; fi
for f in dev.private.tfvars main.tf; do
  m="$(mode_of "$DEST/$f")"
  if [ "$m" = 600 ]; then pass "$f is mode 600"; else fail "$f is mode 600 (got $m)"; fi
done
m="$(mode_of "$DEST")"
if [ "$m" = 700 ]; then pass "the directory is mode 700"; else fail "the directory is mode 700 (got $m)"; fi
if grep -qxF "private-tfvars=$DEST/dev.private.tfvars" "$GH_OUTPUT_FILE" \
   && grep -qxF "main-tf=$DEST/main.tf" "$GH_OUTPUT_FILE"; then
  pass "both paths reach \$GITHUB_OUTPUT"
else fail "both paths reach \$GITHUB_OUTPUT ($(tr '\n' ' ' <"$GH_OUTPUT_FILE"))"; fi
if grep -qxF "clone savoir-tok" "$WORK/gh-calls" && grep -qxF "api chantier-tok" "$WORK/gh-calls"; then
  pass "each repository is read with its own token"
else fail "each repository is read with its own token ($(tr '\n' ' ' <"$WORK/gh-calls"))"; fi
if grep -qF "some-model" "$OUT"; then fail "the var-file's content stays out of the log"; else
  pass "the var-file's content stays out of the log"; fi
if [ ! -e "$DEST.savoir" ]; then pass "the savoir clone is removed"; else fail "the savoir clone is removed"; fi

if [ "$failures" -gt 0 ]; then echo "❌ fetch-dev-config.test.sh: $failures case(s) failed"; exit 1; fi
echo "✅ fetch-dev-config.test.sh: every case passed"
