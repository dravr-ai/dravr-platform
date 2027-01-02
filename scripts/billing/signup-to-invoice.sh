#!/usr/bin/env bash
# ABOUTME: The billing run from sign-up to invoice in Stripe test mode (carnet#1062 Slice 8), against the published server image
# ABOUTME: Boots the image in Docker with its own SQLite, forwards Stripe webhooks to it, pays Checkout in a browser and checks each outcome
#
# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) 2026 dravr.ai
#
# Nothing here compiles: the server is the image CI published, pinned by
# digest, so the run proves what dev would serve. It runs on this machine
# only: the server, its database, a stand-in for Resend that keeps every
# email, and `stripe listen` forwarding the sandbox's events. Stripe is the
# sandbox the catalogue script set up, in test mode; a live key is refused.
#
# Scenarios (the plan's Slice 8, in its order):
#   1. sign up, choose Plus, pay: active, athlete_plus, GST and QST on the invoice
#   2. refused at the allowance, opt in to extra replies, report them: the
#      next invoice bills exactly those units (test clock)
#   3. the same purchase on a yearly price
#   4. Plus to Pro, then cancel at period end: back to Starter (test clock)
#   5. a renewal that fails through the final retry: back to Starter (test clock)
#   6. a founding coach: 60-day trial with no card, account and coach access
#      active, 16 athletes, the 16th on the seat, a pool of 680
#   7. choose Free, verify the email: the account activates
#   8. two checkouts open at once, both paid: one plan, the other logged as a
#      duplicate
#
# Where the run cannot do what an athlete does, it says so in its output:
#   - a reply is counted only after a model answers, and the run has no
#     model: scenario 2 is refused at an allowance of 0, then opts in, then
#     seeds the extra replies a model would have produced and lets the
#     server's own sweep report them to Stripe;
#   - the server keeps the wall clock while Stripe's test clock moves, so the
#     monthly refill of a yearly plan is not observed;
#   - scenario 4 opens the billing portal, then makes the switch and the cancel
#     through Stripe's API, as the portal makes them;
#   - Stripe challenges a cardless trial in an automated browser, so scenario
#     6 pays in the Chrome SLICE8_TRIAL_CDP names, where a person may solve it.
#
# Usage:
#   signup-to-invoice.sh --image REF --account acct_... [--only 1,2,...] [--keep]
#     --image     the server image, by digest (…/server@sha256:…)
#     --account   the Stripe sandbox; the key must answer for it
#     --only      run these scenarios (default: all)
#     --keep      leave the container, the mail stand-in and the listener up
#                 (a run with a failed check leaves them up too)
#
# Credentials (never printed):
#   SLICE8_STRIPE_KEY_FILE   the sandbox secret key (default
#                            ~/.config/dravr-stripe/sandbox-secret-key)
#
# Browser:
#   SLICE8_TRIAL_CDP         a real Chrome's DevTools URL (http://127.0.0.1:9222)
#                            for scenario 6's cardless trial, which Stripe
#                            challenges with hCaptcha in an automated browser
#
# Needs: docker, stripe, jq, sqlite3, python3, node, curl, openssl, uuidgen,
# lsof, column, Google Chrome, and `bun install` done in this checkout
# (Playwright, resolved from frontend/).

set -euo pipefail
# A trace would print the sandbox key with every command that holds it.
[[ $- != *x* ]] || { echo "❌ refusing to run under xtrace: it would print the Stripe key" >&2; exit 2; }

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$HERE/../.." && pwd)"
IMAGE="" ACCOUNT="" ONLY="1,2,3,4,5,6,7,8" KEEP=0
PORT=8091 MAIL_PORT=8092
KEY_FILE="${SLICE8_STRIPE_KEY_FILE:-$HOME/.config/dravr-stripe/sandbox-secret-key}"

while [[ $# -gt 0 ]]; do
  case "$1" in
    --image) IMAGE="$2"; shift 2 ;;
    --account) ACCOUNT="$2"; shift 2 ;;
    --only) ONLY="$2"; shift 2 ;;
    --keep) KEEP=1; shift ;;
    -h|--help) sed -n '2,/^set -euo/p' "$0" | sed 's/^# \{0,1\}//; /^set -euo/d'; exit 0 ;;
    *) echo "unknown argument: $1" >&2; exit 2 ;;
  esac
done

die() { echo "❌ $*" >&2; exit 1; }
say() { echo "▸ $*" >&2; }
uuid() { uuidgen | tr '[:upper:]' '[:lower:]'; }
[[ "$IMAGE" == *@sha256:* ]] || die "--image must name the image by digest (…/server@sha256:…)"
[[ "$ACCOUNT" == acct_* ]] || die "--account acct_… is required"
[[ "$ONLY" =~ ^[1-8](,[1-8])*$ ]] || die "--only takes scenario numbers 1 to 8, comma-separated: $ONLY"
for tool in docker stripe jq sqlite3 python3 node curl openssl uuidgen lsof column; do
  command -v "$tool" >/dev/null || die "$tool is required"
done
node -e "require.resolve('@playwright/test', { paths: [process.argv[1]] })" "$ROOT/frontend" 2>/dev/null \
  || die "Playwright does not resolve from frontend/: bun install"
[[ -s "$KEY_FILE" ]] || die "no sandbox key at $KEY_FILE"
STRIPE_KEY="$(tr -d '[:space:]' <"$KEY_FILE")"
[[ "$STRIPE_KEY" == sk_test_* || "$STRIPE_KEY" == rk_test_* ]] || die "the key in $KEY_FILE is not a test-mode key"
# The stripe CLI takes STRIPE_API_KEY ahead of any profile, so every call
# below, and `stripe listen`, works on the account this key opens.
export STRIPE_API_KEY="$STRIPE_KEY"
# Every Stripe read is in the API version the catalogue pins, whatever the
# sandbox's default: the fields read below (total_taxes, the items' periods)
# are that version's.
STRIPE_VERSION="$(jq -er .api_version "$ROOT/crates/pierre-core/src/billing/catalogue.json")"

want_scenario() { [[ ",$ONLY," == *",$1,"* ]]; }

WORK="$(mktemp -d "${TMPDIR:-/tmp}/signup-to-invoice.XXXXXX")"
RUN_ID="$(date +%s)"
chmod 700 "$WORK"
mkdir -p "$WORK/data" "$WORK/mail" "$WORK/shots"
CONTAINER="signup-to-invoice-$$"
BASE="http://127.0.0.1:$PORT"
RESULTS="$WORK/results.tsv"
: >"$RESULTS"
PIDS=()
# Subscriptions on no test clock (scenarios 1, 3, 6 and 8's kept plan), which
# no clock deletion ends: cleanup ends them.
UNCLOCKED_SUBS=()

cleanup() {
  local rc=$?
  if [[ $KEEP -eq 1 ]]; then
    say "kept: container $CONTAINER, mail stand-in and stripe listen (pids ${PIDS[*]:-none}), work dir $WORK"
    return
  fi
  for pid in "${PIDS[@]:-}"; do [[ -n "$pid" ]] && kill "$pid" 2>/dev/null || true; done
  # A run that stopped keeps the server's log with its other evidence.
  if [[ $rc -ne 0 ]]; then
    docker logs "$CONTAINER" >"$WORK/server.log" 2>&1 && say "server log kept in $WORK/server.log" || true
  fi
  docker rm -f "$CONTAINER" >/dev/null 2>&1 || true
  local sub
  for sub in "${UNCLOCKED_SUBS[@]:-}"; do
    [[ -n "$sub" ]] && sapi DELETE "/v1/subscriptions/$sub" >/dev/null 2>&1 || true
  done
  # Deleting a test clock deletes its customers and their subscriptions.
  local clock
  [[ -n "${STRIPE_KEY:-}" ]] && for clock in $(sapi GET '/v1/test_helpers/test_clocks?limit=100' 2>/dev/null |
    jq -r --arg run "signup-to-invoice $RUN_ID " '.data[]? | select(.name | startswith($run)) | .id'); do
    sapi DELETE "/v1/test_helpers/test_clocks/$clock" >/dev/null 2>&1 || true
  done
  # A clean pass leaves nothing behind: the work dir holds the webhook secret.
  [[ $rc -eq 0 ]] && rm -rf "$WORK"
  return 0
}
trap cleanup EXIT

# --- Stripe ------------------------------------------------------------------

# sapi METHOD PATH [curl args…]: the Stripe API with the sandbox key, given to
# curl on stdin so it never appears in a process list.
sapi() {
  local method="$1" route="$2"
  shift 2
  printf 'user = "%s:"\n' "$STRIPE_KEY" |
    curl -sS -K - -H "Stripe-Version: $STRIPE_VERSION" -X "$method" "https://api.stripe.com$route" "$@"
}

# stripe_ok METHOD PATH [curl args…]: a Stripe write that must be accepted;
# a refusal is printed and the status is non-zero (curl exits 0 on a 4xx).
stripe_ok() {
  local answer
  answer="$(sapi "$@")" || true
  jq -e 'has("error") | not' <<<"$answer" >/dev/null 2>&1 && return 0
  echo "    Stripe refused $1 $2: $(jq -r '.error.message // empty' <<<"$answer" 2>/dev/null || echo "${answer:-no answer}")" >&2
  return 1
}

answering="$(sapi GET /v1/account | jq -r .id)"
[[ "$answering" == "$ACCOUNT" ]] || die "the key opens $answering, not $ACCOUNT"
say "Stripe sandbox $ACCOUNT"

"$ROOT/scripts/billing/stripe-catalogue.sh" --account "$ACCOUNT" --check >"$WORK/catalogue.txt" 2>&1 ||
  die "the sandbox does not match the catalogue: $(tail -3 "$WORK/catalogue.txt")"
PROMO_COACH="$(awk '$1 == "promotion_code:FOUNDINGCOACH" {print $2}' "$WORK/catalogue.txt")"

# A test clock at now. Checkout keeps a customer the server already knows, so
# a returning customer on the clock (below) is how a clock reaches a plan.
new_clock() {
  sapi POST /v1/test_helpers/test_clocks -d "frozen_time=$(date +%s)" -d "name=signup-to-invoice $RUN_ID $1" | jq -r .id
}

advance_clock() {
  local clock="$1" to="$2" state
  sapi POST "/v1/test_helpers/test_clocks/$clock/advance" -d "frozen_time=$to" |
    jq -e 'has("error") | not' >/dev/null || die "test clock $clock refused the advance to $to"
  for _ in $(seq 1 90); do
    state="$(sapi GET "/v1/test_helpers/test_clocks/$clock" | jq -r .status)"
    [[ "$state" == ready ]] && return 0
    sleep 2
  done
  die "test clock $clock did not settle"
}

clock_time() { sapi GET "/v1/test_helpers/test_clocks/$1" | jq -r .frozen_time; }

# --- The server and what stands around it -------------------------------------

# A run kept with --keep (or after a failure) holds both ports until removed.
for port in "$PORT" "$MAIL_PORT"; do
  holder="$( (lsof -nP -iTCP:"$port" -sTCP:LISTEN 2>/dev/null || true) | awk 'NR == 2 {print $1, $2}')"
  [[ -z "$holder" ]] || die "port $port is held by $holder: a kept run? docker rm -f signup-to-invoice-…, then stop its mail-sink.py and stripe listen"
done
# Docker Desktop reaches the Mac's loopback; a Linux bridge needs every address.
MAIL_BIND=0.0.0.0
[[ "$(uname -s)" == Darwin ]] && MAIL_BIND=127.0.0.1
python3 "$HERE/signup-to-invoice/mail-sink.py" "$MAIL_PORT" "$WORK/mail" "$MAIL_BIND" &
PIDS+=($!)

WEBHOOK_SECRET="$(stripe listen --print-secret 2>/dev/null)"
[[ "$WEBHOOK_SECRET" == whsec_* ]] || die "stripe listen gave no signing secret"
# Forward exactly what the sandbox's own endpoint subscribes to (the catalogue
# script sets that list), so the run sees the events a deployment would.
EVENTS="$(sapi GET '/v1/webhook_endpoints?limit=100' \
  | jq -r '[.data[] | select(.url | endswith("/webhooks/stripe")) | .enabled_events[]] | unique | join(",")')"
[[ -n "$EVENTS" ]] || die "the sandbox has no endpoint for /webhooks/stripe: run stripe-catalogue.sh"
stripe listen --events "$EVENTS" --forward-to "$BASE/webhooks/stripe" >"$WORK/listen.log" 2>&1 &
PIDS+=($!)
for _ in $(seq 1 30); do grep -q "Ready!" "$WORK/listen.log" && break; sleep 1; done
grep -q "Ready!" "$WORK/listen.log" || die "stripe listen is not forwarding: $(tail -2 "$WORK/listen.log")"

MASTER_KEY="$(head -c 32 /dev/urandom | base64)"
say "server $IMAGE"
# The image runs as its own appuser (uid 1001). Docker Desktop maps a bind
# mount's ownership; a Linux engine does not, so there the container runs as
# this user, who owns $WORK/data and reads and writes its database below.
RUN_AS=()
[[ "$(uname -s)" == Darwin ]] || RUN_AS=(--user "$(id -u):$(id -g)")
# The Stripe secrets and the master key reach docker from its own environment
# by name only, so none is on its command line.
STRIPE_SECRET_KEY="$STRIPE_KEY" STRIPE_WEBHOOK_SECRET="$WEBHOOK_SECRET" PIERRE_MASTER_ENCRYPTION_KEY="$MASTER_KEY" \
docker run -d --name "$CONTAINER" --platform linux/amd64 ${RUN_AS[@]+"${RUN_AS[@]}"} \
  -p "127.0.0.1:$PORT:8081" -v "$WORK/data:/app/data" \
  --add-host host.docker.internal:host-gateway \
  -e DATABASE_URL=sqlite:./data/users.db \
  -e PIERRE_MASTER_ENCRYPTION_KEY \
  -e HOST=0.0.0.0 -e BASE_URL="$BASE" -e SIGN_UP_RATE_LIMIT_RPM=1000 -e LOG_FORMAT=json \
  -e STRIPE_SECRET_KEY -e STRIPE_WEBHOOK_SECRET \
  -e STRIPE_PROMOTION_FOUNDINGCOACH="$PROMO_COACH" \
  -e RESEND_API_KEY=re_signup_to_invoice -e "RESEND_FROM_EMAIL=Dravr <no-reply@example.com>" \
  -e RESEND_API_ORIGIN="http://host.docker.internal:$MAIL_PORT" \
  "$IMAGE" >/dev/null 2>"$WORK/docker-run.err" ||
  die "docker run: $(cat "$WORK/docker-run.err")"
for _ in $(seq 1 120); do
  curl -sf "$BASE/health" >/dev/null 2>&1 && break
  sleep 2
done
curl -sf "$BASE/health" >/dev/null || die "the server never answered /health: $(docker logs "$CONTAINER" 2>&1 | tail -5)"
server_log() { docker logs "$CONTAINER" 2>&1 | sed 's/\x1b\[[0-9;]*m//g'; }
# Only scenario 7 follows an email link, so only it needs an image that
# sends email to the stand-in. The log is read whole before the grep, so an
# early grep exit cannot fail the pipe.
if want_scenario 7; then
  boot_log="$(server_log)"
  grep -q "RESEND_API_ORIGIN set" <<<"$boot_log" || die "the image predates RESEND_API_ORIGIN: scenario 7 cannot follow an email link (leave it out with --only)"
fi

# --- Accounts -----------------------------------------------------------------

# One password for every account the run makes: they live only in its database.
PASSWORD="Run-$(openssl rand -hex 8)!Aa1"
b64url() { openssl base64 -A | tr '+/' '-_' | tr -d '='; }

# register EMAIL -> the new user's id, read from the database: an account that
# waits is not named in the answer. The cookie it leaves is kept, since a
# password is kept only when its address is confirmed from the same browser.
register() {
  local email="$1" cfg answer
  cfg="$(curl -sf "$BASE/api/auth/signup-config")" || die "signup-config"
  answer="$(curl -s -c "$WORK/browser-$email" -X POST "$BASE/api/auth/register" -H 'content-type: application/json' \
    -d "$(jq -n --arg e "$email" --arg p "$PASSWORD" \
      --arg t "$(jq -r .legal.terms_version <<<"$cfg")" --arg v "$(jq -r .legal.privacy_version <<<"$cfg")" \
      '{email:$e,password:$p,legal_acceptance:{terms_version:$t,privacy_version:$v,age_16_plus:true}}')")"
  jq -e .user_status <<<"$answer" >/dev/null 2>&1 || die "register $email: $answer"
  db "SELECT id FROM users WHERE email = '$email'" | grep . || die "register $email opened no account: $answer"
}

# sign_in EMAIL -> an access token, through the hosted login form with PKCE,
# as the phone app signs in.
sign_in() {
  local email="$1" jar verifier challenge state q loc hops=0 code
  jar="$(mktemp "$WORK/jar.XXXXXX")"
  verifier="$(openssl rand -base64 48 | tr -d '\n' | b64url | cut -c1-64)"
  challenge="$(printf '%s' "$verifier" | openssl dgst -sha256 -binary | b64url)"
  state="run-$RANDOM$RANDOM"
  q="response_type=code&client_id=dravr-mobile&redirect_uri=dravr%3A%2F%2Fauth%2Fcallback&code_challenge=$challenge&code_challenge_method=S256&state=$state"
  curl -s -c "$jar" -b "$jar" -o /dev/null "$BASE/oauth2/authorize?$q"
  loc="$(curl -s -c "$jar" -b "$jar" -o /dev/null -w '%{redirect_url}' -X POST "$BASE/oauth2/login" \
    --data-urlencode "email=$email" --data-urlencode "password=$PASSWORD" \
    --data-urlencode response_type=code --data-urlencode client_id=dravr-mobile \
    --data-urlencode redirect_uri=dravr://auth/callback --data-urlencode "code_challenge=$challenge" \
    --data-urlencode code_challenge_method=S256 --data-urlencode "state=$state")"
  while [[ "$loc" != dravr://* && -n "$loc" && $hops -lt 5 ]]; do
    loc="$(curl -s -c "$jar" -b "$jar" -o /dev/null -w '%{redirect_url}' "$loc")"
    hops=$((hops + 1))
  done
  rm -f "$jar"
  [[ "$loc" == dravr://auth/callback* ]] || die "sign-in for $email ended at '${loc:-no redirect}'"
  code="$(sed -E 's/.*[?&]code=([^&]+).*/\1/' <<<"$loc")"
  curl -sf -X POST "$BASE/oauth/token" \
    --data-urlencode grant_type=authorization_code --data-urlencode client_id=dravr-mobile \
    --data-urlencode "code=$code" --data-urlencode redirect_uri=dravr://auth/callback \
    --data-urlencode "code_verifier=$verifier" | jq -er .access_token
}

# api TOKEN METHOD ROUTE [JSON] -> "HTTP_CODE BODY" on one line
api() {
  local token="$1" method="$2" route="$3" body="${4:-}" out code
  out="$(mktemp "$WORK/api.XXXXXX")"
  local args=(-s -o "$out" -w '%{http_code}' -X "$method" "$BASE$route" -H "authorization: Bearer $token")
  [[ -n "$body" ]] && args+=(-H 'content-type: application/json' -d "$body")
  code="$(curl "${args[@]}")"
  printf '%s %s\n' "$code" "$(tr -d '\n' <"$out")"
  rm -f "$out"
}
# body/code split api's "HTTP_CODE BODY" line, given as an argument or on stdin
body() { if (($#)); then cut -d' ' -f2- <<<"$1"; else cut -d' ' -f2-; fi; }
code() { if (($#)); then cut -d' ' -f1 <<<"$1"; else cut -d' ' -f1; fi; }

# docker exec runs with the container's environment: its database and master key.
cli() { docker exec "$CONTAINER" /app/pierre-cli "$@"; }
db() { sqlite3 -cmd '.timeout 5000' "$WORK/data/users.db" "$@"; }

# --- Checks -------------------------------------------------------------------

SCENARIO=""
FAILED=0
check() {
  local what="$1"
  shift
  if "$@"; then
    printf '%s\tPASS\t%s\n' "$SCENARIO" "$what" >>"$RESULTS"
    echo "  ✅ $what" >&2
  else
    printf '%s\tFAIL\t%s\n' "$SCENARIO" "$what" >>"$RESULTS"
    echo "  ❌ $what" >&2
    FAILED=$((FAILED + 1))
  fi
}
note() {
  printf '%s\tNOTE\t%s\n' "$SCENARIO" "$1" >>"$RESULTS"
  echo "  · $1" >&2
}
eq() { [[ "$1" == "$2" ]] || { echo "    expected '$2', got '$1'" >&2; return 1; }; }

# until_ok SECONDS CMD…: run CMD every 2 s until it succeeds
until_ok() {
  local limit="$1"
  shift
  for _ in $(seq 1 $((limit / 2))); do
    "$@" >/dev/null 2>&1 && return 0
    sleep 2
  done
  return 1
}

# --- Admin --------------------------------------------------------------------

ADMIN_EMAIL="admin-$RUN_ID@example.com"
cli user create --email "$ADMIN_EMAIL" --password "$PASSWORD" --accept-terms >/dev/null 2>&1 ||
  die "pierre-cli user create failed"
ADMIN="$(sign_in "$ADMIN_EMAIL")"
SERVICE="$(cli token generate --service signup-to-invoice --super-admin 2>&1 | grep -o -E 'eyJ[A-Za-z0-9._-]+' | head -1 || true)"
[[ -n "$SERVICE" ]] || die "pierre-cli token generate gave no token"

r="$(api "$ADMIN" PUT /api/admin/config '{"parameters":{"billing_launch.open":true},"reason":"signup-to-invoice run"}')"
[[ "$(code "$r")" == 200 ]] || die "opening billing: $r"
r="$(api "$SERVICE" PUT /admin/settings/signup '{"daily_limit":0,"hourly_limit":0}')"
[[ "$(code "$r")" == 200 ]] || die "signup settings: $r"
eq "$(curl -sf "$BASE/api/billing/plans" | jq -r .open)" true || die "billing reads closed"

per_user() { # USER_ID JSON_PARAMETERS
  local r
  r="$(api "$ADMIN" PUT "/api/admin/config?user_id=$1" "{\"parameters\":$2,\"reason\":\"signup-to-invoice run\"}")"
  [[ "$(code "$r")" == 200 ]] || die "per-user config for $1: $r"
}
tier_of() { db "SELECT tier FROM users WHERE id='$1'"; }
status_of() { db "SELECT user_status FROM users WHERE id='$1'"; }
# until_tier USER TIER: the webhook moved the account to TIER within 2 minutes
until_tier() { until_ok 120 bash -c "[[ \$(sqlite3 -cmd '.timeout 5000' '$WORK/data/users.db' \"SELECT tier FROM users WHERE id='$1'\") == $2 ]]"; }
# until_status TOKEN STATUS: the subscription the account reads has STATUS
until_status() { until_ok 120 bash -c "[[ \$(curl -s -H 'authorization: Bearer $1' $BASE/api/billing/subscription | jq -r .status) == $2 ]]"; }
sub_field() { api "$1" GET /api/billing/subscription | body | jq -r ".$2 // empty" 2>/dev/null; }

# checkout TOKEN TIER INTERVAL [TAG] -> the Checkout URL
checkout() {
  local r
  r="$(api "$1" POST /api/billing/checkout "$(jq -n --arg t "$2" --arg i "$3" --arg b "$BASE" --arg g "${4:-$RANDOM}" \
    '{tier:$t,interval:$i,currency:"cad",success_url:"\($b)/billing/return?paid=\($g)",cancel_url:"\($b)/billing/return?cancel=\($g)"}')")"
  [[ "$(code "$r")" == 200 ]] || die "checkout $2/$3: $r"
  body "$r" | jq -er .checkout_url
}

# pay URL [CARD]: pay a Checkout page in a visible Google Chrome, or in the
# real Chrome SLICE8_CDP names
pay() {
  SLICE8_SHOTS="$WORK/shots" FRONTEND_DIR="$ROOT/frontend" \
    node "$HERE/signup-to-invoice/pay-checkout.mjs" "$1" "$BASE/billing/return" "${2:-4242424242424242}" >&2
}

# returning_customer USER_ID EMAIL CLOCK -> the Stripe customer on CLOCK, held
# by an ended subscription row so checkout sends it rather than an email.
returning_customer() {
  local user="$1" email="$2" clock="$3" customer tenant now
  customer="$(sapi POST /v1/customers -d "email=$email" -d "test_clock=$clock" | jq -er .id)"
  tenant="$(db "SELECT tenant_id FROM users WHERE id='$user'")"
  now="$(date -u +%Y-%m-%dT%H:%M:%SZ)"
  db "INSERT INTO subscriptions (id, tenant_id, user_id, provider, provider_customer_id, status, plan_tier,
        cancel_at_period_end, canceled_at, created_at, updated_at)
      VALUES ('$(uuid)', '$tenant', '$user', 'stripe', '$customer', 'canceled', 'starter',
        0, '$now', '$now', '$now')"
  echo "$customer"
}

live_sub_of() { # CUSTOMER -> the customer's subscription that can still bill
  sapi GET "/v1/subscriptions?customer=$1&status=all&limit=10" |
    jq -r '[.data[] | select(.status != "canceled" and .status != "incomplete_expired")][0].id // empty'
}
price_id() { sapi GET "/v1/prices?lookup_keys[]=$1&limit=1" | jq -er '.data[0].id'; }

# --- 1. Sign up, choose Plus, pay ---------------------------------------------

if want_scenario 1; then
  SCENARIO=1
  say "1. sign up, choose Plus monthly, pay"
  email="plus-$RUN_ID@example.com"
  user="$(register "$email")"
  check "a new account waits for payment" eq "$(status_of "$user")" pending
  token="$(sign_in "$email")"
  check "the plan step asks the new account" eq "$(api "$token" GET /api/billing/plan-step | body | jq -r .ask)" true
  pay "$(checkout "$token" athlete_plus month s1)"
  check "the subscription is active" until_status "$token" active
  check "the account is on Athlete Plus" eq "$(tier_of "$user")" athlete_plus
  check "paying activated the account" eq "$(status_of "$user")" active
  customer="$(sub_field "$token" provider_customer_id)"
  invoice="$(sapi GET "/v1/invoices?customer=$customer&limit=1" | jq -c '.data[0]')"
  tax="$(jq -r '[.total_taxes[]?.amount] | add // 0' <<<"$invoice")"
  # One total_taxes entry per rate: GST and QST are two, each above zero.
  charged="$(jq -r '[.total_taxes[]? | select(.amount > 0)] | length' <<<"$invoice")"
  check "the invoice is paid" eq "$(jq -r .status <<<"$invoice")" paid
  check "the invoice charges GST and QST (two taxes, $tax cents)" eq "$charged" 2
  UNCLOCKED_SUBS+=("$(live_sub_of "$customer" || true)")
  check "the invoice is listed to the athlete" until_ok 30 bash -c "curl -s -H 'authorization: Bearer $token' $BASE/api/billing/invoices | jq -e '.invoices | length > 0'"
fi

# --- 2. The allowance, extra replies, and their invoice -----------------------

if want_scenario 2; then
  SCENARIO=2
  say "2. refused at the allowance, opt in to extra replies, invoice them"
  email="extras-$RUN_ID@example.com"
  user="$(register "$email")"
  clock="$(new_clock extras)"
  customer="$(returning_customer "$user" "$email" "$clock")"
  token="$(sign_in "$email")"
  pay "$(checkout "$token" athlete_plus month s2)"
  check "the Plus plan is active on the test clock" until_status "$token" active
  check "checkout kept the clocked customer" eq "$(sub_field "$token" provider_customer_id)" "$customer"
  # An allowance of 0 refuses the next reply before any model is asked.
  per_user "$user" '{"reply_allowance.launch_monthly.athlete_plus":0,"reply_allowance.monthly.athlete_plus":0}'
  conversation="$(api "$token" POST /api/chat/conversations '{"title":"run","model":"gpt-4o-mini"}' | body | jq -r .id)"
  refused="$(api "$token" POST "/api/chat/conversations/$conversation/messages" '{"content":"one more"}')"
  check "the reply past the allowance is refused (429)" eq "$(code "$refused")" 429
  check "the refusal names the monthly replies" eq "$(body "$refused" | jq -r .details.limit_type)" monthly_replies
  r="$(api "$token" PUT /api/billing/extra-replies '{"enabled":true,"monthly_cap":50}')"
  check "opting in to extra replies is accepted" eq "$(code "$r")" 200
  check "extra replies open at Stripe" until_ok 120 bash -c "[[ \"\$(curl -s -H 'authorization: Bearer $token' $BASE/api/billing/extra-replies | jq -r .state)\" == live ]]"
  extras_sub="$(db "SELECT provider_subscription_id FROM reply_overage_settings WHERE user_id='$user'")"
  period="$(db "SELECT period_start FROM reply_overage_settings WHERE user_id='$user'")"
  # The run has no model, so it writes the three extra replies a model's
  # answers would have, already due; the server's own sweep reports them.
  now="$(date -u +%Y-%m-%dT%H:%M:%SZ)"
  for n in 1 2 3; do
    db "INSERT INTO reply_ledger (turn_id, message_id, asker_user_id, payer_user_id, period_start, tier,
          delivered_at, kind, due_at)
        VALUES ('$(uuid)', '$(uuid)', '$user', '$user', '$period',
          'athlete_plus', '$now', 'overage', '2000-01-01T00:00:00Z')"
  done
  note "the three extra replies are seeded: no model answers in this run"
  sent="$(api "$SERVICE" POST /admin/routines/reconcile | body | jq -r '.extra_replies.sent // 0')"
  check "the sweep reported the 3 extra replies to Stripe" eq "$sent" 3
  check "every extra reply is marked sent" eq "$(db "SELECT count(*) FROM reply_ledger WHERE payer_user_id='$user' AND kind='overage' AND sent_at IS NOT NULL")" 3
  # Stripe aggregates meter events within minutes; then the period closes.
  sleep 60
  end="$(sapi GET "/v1/subscriptions/$extras_sub" | jq -r '.items.data[0].current_period_end // .current_period_end')"
  advance_clock "$clock" "$((end + 3600))"
  check "the extras invoice bills exactly 3 extra replies" until_ok 120 bash -c "
    printf 'user = \"%s:\"\n' \"\$STRIPE_API_KEY\" | curl -s -K - -H 'Stripe-Version: $STRIPE_VERSION' 'https://api.stripe.com/v1/invoices?subscription=$extras_sub&limit=5' |
      jq -e '[.data[].lines.data[] | select(.quantity == 3)] | length >= 1'"
fi

# --- 3. A yearly plan -----------------------------------------------------------

if want_scenario 3; then
  SCENARIO=3
  say "3. Plus on a yearly price"
  email="yearly-$RUN_ID@example.com"
  user="$(register "$email")"
  token="$(sign_in "$email")"
  pay "$(checkout "$token" athlete_plus year s3)"
  check "the yearly subscription is active" until_status "$token" active
  check "the account is on Athlete Plus" eq "$(tier_of "$user")" athlete_plus
  sub="$(live_sub_of "$(sub_field "$token" provider_customer_id)")"
  UNCLOCKED_SUBS+=("$sub")
  check "Stripe bills it yearly" eq "$(sapi GET "/v1/subscriptions/$sub" | jq -r '.items.data[0].price.recurring.interval')" year
  note "the monthly refill within a yearly plan is not observed: the server keeps the wall clock"
fi

# --- 4. Plus to Pro, then cancel at period end ----------------------------------

if want_scenario 4; then
  SCENARIO=4
  say "4. switch Plus to Pro, cancel at period end, back to Starter"
  email="switch-$RUN_ID@example.com"
  user="$(register "$email")"
  clock="$(new_clock switch)"
  customer="$(returning_customer "$user" "$email" "$clock")"
  token="$(sign_in "$email")"
  pay "$(checkout "$token" athlete_plus month s4)"
  check "Plus is active" until_tier "$user" athlete_plus
  portal="$(api "$token" POST /api/billing/portal "{\"return_url\":\"$BASE/billing/return\"}")"
  check "the billing portal opens" eq "$(body "$portal" | jq -r '.portal_url // "" | startswith("https://billing.stripe.com/")' 2>/dev/null)" true
  # What the portal does when the athlete picks Pro and then cancels.
  sub="$(live_sub_of "$customer")"
  item="$(sapi GET "/v1/subscriptions/$sub" | jq -r '.items.data[0].id')"
  pro_price="$(price_id athlete_pro_monthly)"
  stripe_ok POST "/v1/subscriptions/$sub" -d "items[0][id]=$item" -d "items[0][price]=$pro_price" \
    -d proration_behavior=create_prorations || die "the switch to Pro was refused"
  note "the switch and the cancel are made through Stripe's API, as the portal makes them"
  check "the switch reaches the account: Athlete Pro" until_tier "$user" athlete_pro
  stripe_ok POST "/v1/subscriptions/$sub" -d cancel_at_period_end=true || die "the cancel at period end was refused"
  check "the cancel at period end is recorded" until_ok 60 bash -c "[[ \$(curl -s -H 'authorization: Bearer $token' $BASE/api/billing/subscription | jq -r .cancel_at_period_end) == true ]]"
  check "Pro stays until the period ends" eq "$(tier_of "$user")" athlete_pro
  end="$(sapi GET "/v1/subscriptions/$sub" | jq -r '.items.data[0].current_period_end // .current_period_end')"
  advance_clock "$clock" "$((end + 3600))"
  check "the period ended: back to Starter" until_tier "$user" starter
fi

# --- 5. A renewal that fails through the final retry ---------------------------

if want_scenario 5; then
  SCENARIO=5
  say "5. failed renewal, through the final retry, to Starter"
  email="dunning-$RUN_ID@example.com"
  user="$(register "$email")"
  clock="$(new_clock dunning)"
  customer="$(returning_customer "$user" "$email" "$clock")"
  token="$(sign_in "$email")"
  pay "$(checkout "$token" athlete_plus month s5)"
  check "Plus is active" until_tier "$user" athlete_plus
  sub="$(live_sub_of "$customer")"
  # A card that attaches but is declined on every charge.
  pm="$(sapi POST /v1/payment_methods/pm_card_chargeCustomerFail/attach -d "customer=$customer" | jq -er .id)"
  stripe_ok POST "/v1/subscriptions/$sub" -d "default_payment_method=$pm" || die "the declining card was refused"
  end="$(sapi GET "/v1/subscriptions/$sub" | jq -r '.items.data[0].current_period_end // .current_period_end')"
  # Stripe holds a renewal invoice in draft about an hour before it charges:
  # two hours past the period end leaves the charge attempted.
  advance_clock "$clock" "$((end + 7200))"
  check "the renewal fails: past due" until_status "$token" past_due
  check "a past-due plan keeps its tier" eq "$(tier_of "$user")" athlete_plus
  # Stripe retries over up to a few weeks; walk the clock through them.
  t="$(clock_time "$clock")"
  for _ in 1 2 3 4 5 6; do
    t=$((t + 7 * 86400))
    advance_clock "$clock" "$t"
    state="$(sapi GET "/v1/subscriptions/$sub" | jq -r .status)"
    [[ "$state" == canceled || "$state" == unpaid ]] && break
  done
  note "after the final retry Stripe left the subscription $state"
  check "the final retry ends the plan: back to Starter" until_tier "$user" starter
fi

# --- 6. A founding coach's seat -----------------------------------------------

if want_scenario 6; then
  SCENARIO=6
  say "6. founding coach: trial with no card, 16 athletes, pool of 680"
  email="coach-$RUN_ID@example.com"
  user="$(register "$email")"
  r="$(api "$SERVICE" POST "/admin/users/$user/cohorts/founding_coach" '{"note":"signup-to-invoice"}')"
  [[ "$(code "$r")" == 2* ]] || note "cohort grant answered: $r"
  check "the founding-coach cohort is granted" bash -c "[[ $(code "$r") == 2* ]]"
  token="$(sign_in "$email")"
  # Stripe challenges an automated browser on a cardless trial: it is paid in
  # the real Chrome SLICE8_TRIAL_CDP names, where a person may solve it.
  [[ -n "${SLICE8_TRIAL_CDP:-}" ]] || note "SLICE8_TRIAL_CDP unset: Stripe's hCaptcha may stop the trial's checkout"
  SLICE8_CDP="${SLICE8_TRIAL_CDP:-}" pay "$(checkout "$token" professional month s6)"
  check "the seat starts on its trial" until_status "$token" trialing
  check "the account is a coach (professional)" until_tier "$user" professional
  check "the trial activated the account" eq "$(status_of "$user")" active
  customer="$(sub_field "$token" provider_customer_id)"
  sub="$(live_sub_of "$customer")"
  UNCLOCKED_SUBS+=("$sub")
  seat="$(sapi GET "/v1/subscriptions/$sub")"
  check "the trial lasts 60 days" bash -c "(( ($(jq -r .trial_end <<<"$seat") - $(jq -r .trial_start <<<"$seat")) / 86400 == 60 ))"
  check "the trial asked for no card" eq "$(jq -r 'select(.id) | .default_payment_method // "none"' <<<"$seat")" none
  check "a trial that ends with no card pauses" eq "$(jq -r .trial_settings.end_behavior.missing_payment_method <<<"$seat")" pause
  # Every group needs an agent the coach can see; a fresh database has none.
  agent="$(api "$ADMIN" POST /api/admin/agents '{"title":"Run coach","system_prompt":"You coach endurance athletes.","visibility":"global"}' |
    body | jq -r '.id // empty')"
  [[ -n "$agent" ]] || die "no agent for the coach's groups"
  for n in $(seq 1 16); do
    r="$(api "$token" POST /api/groups "$(jq -n --arg n "Athlete $n" --arg a "$agent" '{name:$n,agent_id:$a,coach_is_me:true}')")"
    [[ "$(code "$r")" == 2* ]] || die "group $n: $r"
  done
  extra_price="$(price_id coach_extra_athlete_monthly)"
  check "the 16th athlete is on the seat at Stripe" until_ok 60 bash -c "
    printf 'user = \"%s:\"\n' \"\$STRIPE_API_KEY\" | curl -s -K - -H 'Stripe-Version: $STRIPE_VERSION' https://api.stripe.com/v1/subscriptions/$sub |
      jq -e '[.items.data[] | select(.price.id == \"$extra_price\") | .quantity] == [1]'"
  quota="$(api "$token" GET /api/users/me/quota | body)"
  echo "$quota" >"$WORK/coach-quota.json"
  check "the coach's pool is 680 replies" eq "$(jq -r '.counters[] | select(.counter_type == "monthly_replies") | .limit' "$WORK/coach-quota.json")" 680
fi

# --- 7. Free, with a verified email --------------------------------------------

if want_scenario 7; then
  SCENARIO=7
  say "7. choose Free, verify the email, the account activates"
  email="free-$RUN_ID@example.com"
  # An allowed address activates once proven, with no admin approval.
  r="$(api "$SERVICE" POST /admin/pre-approved-emails "$(jq -n --arg e "$email" '{email:$e}')")"
  [[ "$(code "$r")" == 2* ]] || die "allowing $email: $r"
  user="$(register "$email")"
  token="$(sign_in "$email")"
  r="$(api "$token" PUT /api/billing/plan-step '{"choice":"starter"}')"
  check "Starter is chosen at the plan step" eq "$(code "$r")" 200
  check "choosing Free activates nothing by itself" eq "$(status_of "$user")" pending
  # The server mailed a verification link to the stand-in at sign-up. The
  # link opens the web app's page with the token in its fragment
  # (/verify-email#token=…); the page POSTs it, as below.
  link_token=""
  for _ in $(seq 1 30); do
    link_token="$(jq -r --arg e "$email" 'select((.to | tostring) | contains($e)) | .html // .text // ""' "$WORK"/mail/*.json 2>/dev/null |
      grep -o -E 'verify-email[?#]token=[A-Za-z0-9._~%-]+' | head -1 | cut -d= -f2- || true)"
    [[ -n "$link_token" ]] && break
    sleep 2
  done
  check "the verification email was sent" test -n "$link_token"
  r="$(curl -s -b "$WORK/browser-$email" -o /dev/null -w '%{http_code}' -X POST "$BASE/api/auth/verify-email" -H 'content-type: application/json' \
    -d "$(jq -n --arg t "$(printf '%b' "${link_token//%/\\x}")" '{token:$t}')")"
  check "following the link verifies the address" bash -c "[[ $r == 2* ]]"
  sign_in "$email" >/dev/null
  check "the verified Free account is active" eq "$(status_of "$user")" active
  check "and stays on Starter" eq "$(tier_of "$user")" starter
fi

# --- 8. Two checkouts paid at once ----------------------------------------------

if want_scenario 8; then
  SCENARIO=8
  say "8. two checkout tabs, both paid: one plan, the other logged"
  email="twice-$RUN_ID@example.com"
  user="$(register "$email")"
  token="$(sign_in "$email")"
  first="$(checkout "$token" athlete_plus month s8a)"
  second="$(checkout "$token" athlete_plus month s8b)"
  check "the two tabs are two Checkout sessions" bash -c "[[ '$first' != '$second' ]]"
  pay "$first"
  pay "$second"
  check "the account is on one plan" until_tier "$user" athlete_plus
  # Both payments' webhooks must have landed before the rows are counted, or
  # the count reads before the second plan arrives. One JSON event per line:
  # the duplicate's line names this account.
  check "the second plan is logged as a duplicate" until_ok 120 bash -c "
    docker logs '$CONTAINER' >'$WORK/s8.log' 2>&1
    grep 'a user has two plans the provider can bill' '$WORK/s8.log' | grep -q '$user'"
  check "one subscription row for the account" eq "$(db "SELECT count(*) FROM subscriptions WHERE user_id='$user'")" 1
  # Leave the sandbox clean: end the plan the server did not keep.
  kept="$(db "SELECT provider_subscription_id FROM subscriptions WHERE user_id='$user'")"
  UNCLOCKED_SUBS+=("$kept")
  for customer in $(sapi GET "/v1/customers?email=$email&limit=5" | jq -r '.data[].id'); do
    for sub in $(sapi GET "/v1/subscriptions?customer=$customer&limit=5" | jq -r '.data[].id'); do
      [[ "$sub" != "$kept" ]] || continue
      if stripe_ok DELETE "/v1/subscriptions/$sub"; then
        note "ended the duplicate $sub at Stripe"
      else
        note "the duplicate $sub could not be ended at Stripe"
      fi
    done
  done
fi

# --- Result -----------------------------------------------------------------------

echo >&2
echo "Server image: $IMAGE" >&2
echo "Stripe sandbox: $ACCOUNT" >&2
column -t -s $'\t' "$RESULTS" >&2
# A run that checked nothing proves nothing.
grep -q -E $'\t(PASS|FAIL)\t' "$RESULTS" || die "no check ran (evidence in $WORK)"
if [[ $FAILED -gt 0 ]]; then
  echo "❌ $FAILED check(s) failed (evidence in $WORK)" >&2
  KEEP=1
  exit 1
fi
echo "✅ every check passed" >&2
