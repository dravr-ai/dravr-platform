#!/usr/bin/env bash
# ABOUTME: Makes a Stripe account match crates/pierre-core/src/billing/catalogue.json: products, prices, meter, offers, portal, webhook
# ABOUTME: Idempotent; --check fails when the account differs, --dry-run prints the differences, a plain run writes them
#
# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) 2026 dravr.ai
#
# What stays with a person, in the Stripe Dashboard:
#   - Smart Retries, with "cancel the subscription" after the final failed
#     retry (Billing > Revenue recovery > Retries). No API sets it.
#   - Stripe Tax: the head office, the preset product tax code and the GST/QST
#     registrations (Tax > Locations). Stripe has an API for these; they declare
#     the company's tax position, so this script never sends them.
#   - The default customer portal configuration (Billing > Customer portal).
#     Stripe's API cannot make a configuration the default. The server names
#     the one this script makes, and opens the default only when it cannot read
#     it: leave the default to cards and invoices, with no plan change.
#   - Deleting a coupon or a webhook endpoint whose fixed terms changed. The
#     script names the object and stops; it never deletes anything.
#   - Moving subscribers to a new amount. A changed price is replaced: the new
#     one takes the lookup key, the old one is deactivated, and a subscription
#     already on the old one stays there at the old amount. The old price keeps
#     its lookup key in the metadata key `dravr_catalogue`.
#
# Stripe counts an offer's months from the day it is applied, a free trial
# included. FOUNDINGCOACH therefore lasts 14 months: its 60 free days, then the
# 12 paid months the offer promises.
#
# How an object is found again: a price by its lookup key, the meter by its
# event name (Stripe keeps no metadata on a meter), and every other object by
# the metadata key `dravr_catalogue`. Never by name.
#
# Credentials: the profile `stripe login --project-name dravr` made, or
# STRIPE_API_KEY, which the stripe CLI puts ahead of any profile. The account
# that answers must be the one --account names, or nothing is written.
#
# Usage:
#   stripe-catalogue.sh --account acct_... --dry-run
#   stripe-catalogue.sh --account acct_... --webhook-secret-file PATH
#   stripe-catalogue.sh --account acct_... --check
#
#   --account ID                the account to work on (required)
#   --project-name NAME         the stripe CLI profile (default: dravr)
#   --live                      work in live mode; refused without it
#   --dry-run                   print the differences, write nothing
#   --check                     print the differences, write nothing, exit 1 when there is one
#   --webhook-secret-file PATH  where the endpoint's signing secret goes (mode 600) when this
#                               run creates it; PATH must not exist
#   --catalogue PATH            another catalogue file
#
# Exit status: 0 done, or nothing to do; 1 --check found a difference; 2 any failure.

set -euo pipefail
export LC_ALL=C

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PLANNER="$HERE/stripe-catalogue-plan.jq"
CATALOGUE="$HERE/../../crates/pierre-core/src/billing/catalogue.json"
ACCOUNT=""
PROJECT="dravr"
LIVE=false
MODE="apply"
SECRET_FILE=""

# No key, token or signing secret leaves this script, whatever Stripe answers.
redact() { sed -E 's/(^|[^A-Za-z0-9])(sk|rk|pk|mk|whsec|oak|uak|uk)_[A-Za-z0-9_*]+/\1\2_[redacted]/g'; }
die() {
    printf 'stripe-catalogue: %s\n' "$*" | redact >&2
    exit 2
}

need_value() { [ "$#" -ge 2 ] && [ -n "$2" ] || die "$1 needs a value"; }
set_mode() {
    [ "$MODE" = apply ] || die "--check and --dry-run exclude each other"
    MODE="$1"
}
while [ "$#" -gt 0 ]; do
    case "$1" in
        --account) need_value "$@"; ACCOUNT="$2"; shift ;;
        --project-name) need_value "$@"; PROJECT="$2"; shift ;;
        --catalogue) need_value "$@"; CATALOGUE="$2"; shift ;;
        --webhook-secret-file) need_value "$@"; SECRET_FILE="$2"; shift ;;
        --live) LIVE=true ;;
        --dry-run) set_mode dry-run ;;
        --check) set_mode check ;;
        -h | --help) sed -n '/^# Usage:/,/^$/s/^# \{0,1\}//p' "${BASH_SOURCE[0]}"; exit 0 ;;
        *) die "unknown argument: $1" ;;
    esac
    shift
done

for tool in stripe jq; do
    command -v "$tool" >/dev/null 2>&1 || die "$tool is not installed"
done
case "$ACCOUNT" in
    acct_?*) ;;
    *) die "--account acct_... is required: the account this catalogue is for" ;;
esac
jq -e . "$CATALOGUE" >/dev/null 2>&1 || die "$CATALOGUE is missing or is not JSON"
API_VERSION="$(jq -r '.api_version // empty' "$CATALOGUE")"
[ -n "$API_VERSION" ] || die "$CATALOGUE names no api_version"

CREDENTIAL="the stripe CLI profile '$PROJECT'"
if [ -n "${STRIPE_API_KEY:-}" ]; then
    CREDENTIAL="STRIPE_API_KEY"
    case "$STRIPE_API_KEY" in
        sk_live_* | rk_live_*) [ "$LIVE" = true ] || die "STRIPE_API_KEY is a live-mode key: pass --live to work in live mode" ;;
        sk_test_* | rk_test_*) [ "$LIVE" = false ] || die "--live was passed and STRIPE_API_KEY is a test-mode key" ;;
        *) die "STRIPE_API_KEY is not a secret or restricted Stripe key" ;;
    esac
fi

WORK="$(mktemp -d)"
RESERVED=""
DIFFERS=false
cleanup() {
    local status=$?
    rm -rf "$WORK"
    # The reserved secret file is removed only while it is still empty.
    if [ -n "$RESERVED" ] && [ ! -s "$RESERVED" ]; then rm -f "$RESERVED"; fi
    # Exit 1 means "differs" and nothing else: a command that died with it is a failure.
    if [ "$status" -ne 0 ] && [ "$status" -ne 2 ] && [ "$DIFFERS" = false ]; then
        echo "stripe-catalogue: stopped on an unexpected failure (exit $status)" >&2
        exit 2
    fi
}
trap cleanup EXIT

# call METHOD PATH [name=value]... -> RESPONSE. The stripe CLI exits 0 on most
# API errors, so the body decides. A response is never printed: creating an
# endpoint returns its signing secret.
RESPONSE=""
call() {
    local method="$1" path="$2" status=0 message arg
    local args
    shift 2
    args=("$method" "$path" --stripe-version "$API_VERSION" --project-name "$PROJECT" --color off)
    if [ "$LIVE" = true ]; then args+=(--live); fi
    for arg in "$@"; do args+=(-d "$arg"); done
    RESPONSE="$(stripe "${args[@]}" 2>"$WORK/stderr" </dev/null)" || status=$?
    if [ "$status" -ne 0 ]; then
        die "stripe $method $path failed (exit $status): $(head -c 600 "$WORK/stderr")"
    fi
    if ! printf '%s' "$RESPONSE" | jq -e 'type == "object"' >/dev/null 2>&1; then
        die "stripe $method $path answered something other than one JSON object"
    fi
    message="$(printf '%s' "$RESPONSE" | jq -r 'select(.error) | .error | "\(.type // "error"): \(.message // "no message")\(if .param then " (parameter \(.param))" else "" end)"')"
    [ -z "$message" ] || die "Stripe refused $method $path: $message"
}

# list NAME PATH [name=value]... -> $WORK/NAME.json, every page of it.
list() {
    local name="$1" path="$2" cursor="" more=true
    shift 2
    : >"$WORK/$name.pages"
    while [ "$more" = true ]; do
        if [ -n "$cursor" ]; then call get "$path" limit=100 "$@" "starting_after=$cursor"; else call get "$path" limit=100 "$@"; fi
        printf '%s' "$RESPONSE" | jq -e '(.data | type == "array") and (.has_more | type == "boolean")' >/dev/null \
            || die "stripe get $path did not answer a list"
        printf '%s' "$RESPONSE" | jq -c '.data' >>"$WORK/$name.pages"
        more="$(printf '%s' "$RESPONSE" | jq -r '.has_more')"
        cursor="$(printf '%s' "$RESPONSE" | jq -r '.data[-1].id // empty')"
        if [ "$more" = true ] && [ -z "$cursor" ]; then die "stripe get $path has another page and no last id"; fi
    done
    jq -s 'add' "$WORK/$name.pages" >"$WORK/$name.json"
}

# Reads the account and writes the plan to $WORK/plan.json. currency_options,
# applies_to and the portal's products come back only when expanded.
make_plan() {
    list products /v1/products
    list meters /v1/billing/meters
    list prices /v1/prices "expand[]=data.currency_options"
    list coupons /v1/coupons "expand[]=data.applies_to" "expand[]=data.currency_options"
    list promotion_codes /v1/promotion_codes
    list portal_configurations /v1/billing_portal/configurations "expand[]=data.features.subscription_update.products"
    list webhook_endpoints /v1/webhook_endpoints
    jq -n --slurpfile catalogue "$CATALOGUE" \
        --slurpfile products "$WORK/products.json" --slurpfile meters "$WORK/meters.json" \
        --slurpfile prices "$WORK/prices.json" --slurpfile coupons "$WORK/coupons.json" \
        --slurpfile promotion_codes "$WORK/promotion_codes.json" \
        --slurpfile portal_configurations "$WORK/portal_configurations.json" \
        --slurpfile webhook_endpoints "$WORK/webhook_endpoints.json" \
        '{catalogue: $catalogue[0], now: now, products: $products[0], meters: $meters[0], prices: $prices[0], coupons: $coupons[0],
          promotion_codes: $promotion_codes[0], portal_configurations: $portal_configurations[0], webhook_endpoints: $webhook_endpoints[0]}' \
        >"$WORK/state.json"
    jq -f "$PLANNER" "$WORK/state.json" >"$WORK/plan.json" || die "the plan could not be computed"
    if jq -e '.bad_catalogue' "$WORK/plan.json" >/dev/null; then
        die "$CATALOGUE is refused: $(jq -r '.blockers | join("; ")' "$WORK/plan.json")"
    fi
    OPS="$(jq '.ops | length' "$WORK/plan.json")"
    BLOCKERS="$(jq '.blockers | length' "$WORK/plan.json")"
}

print_plan() {
    jq -r '(.notes[] | "note: " + .), (.ops[] | .title, (.diffs[] | "    " + .)), (.blockers[] | "BLOCKED: " + .)' "$WORK/plan.json" | redact
}

# Creates the secret's file before the endpoint exists, so a path that cannot
# be written stops the run while there is still nothing to lose.
reserve_secret_file() {
    [ -n "$SECRET_FILE" ] || die "this run creates the webhook endpoint, and Stripe shows its signing secret once: pass --webhook-secret-file PATH"
    if [ -e "$SECRET_FILE" ] || [ -L "$SECRET_FILE" ]; then die "$SECRET_FILE already exists: name a path that does not"; fi
    (umask 077 && set -C && : >"$SECRET_FILE") 2>/dev/null || die "$SECRET_FILE cannot be written"
    RESERVED="$SECRET_FILE"
}

store_secret() {
    local secret
    secret="$(printf '%s' "$RESPONSE" | jq -r '.secret // empty')"
    if [ -z "$secret" ] || ! printf '%s\n' "$secret" >"$SECRET_FILE"; then
        die "webhook endpoint $1 was created and its signing secret was not saved: delete the endpoint in the Dashboard, then run this script again"
    fi
    echo "signing secret written to $SECRET_FILE"
}

# Runs the plan's ops in order. Each id Stripe returns replaces its {{ref}} in
# the paths and params of the ops that follow.
apply_plan() {
    local op path title ref secret id param params
    jq -c '.ops[]' "$WORK/plan.json" >"$WORK/ops"
    echo '{}' >"$WORK/created.json"
    while IFS= read -r op <&3; do
        path="$(jq -r --slurpfile created "$WORK/created.json" '
            .path | sub("\\{\\{(?<ref>.+)\\}\\}"; $created[0][.ref] // error("no id for \(.ref)"))' <<<"$op")" || die "a request's path could not be built"
        title="$(jq -r .title <<<"$op")"
        ref="$(jq -r '.ref // empty' <<<"$op")"
        secret="$(jq -r .secret <<<"$op")"
        jq -r --slurpfile created "$WORK/created.json" '
            .params
            | walk(if type == "string" and test("^\\{\\{.+\\}\\}$") then $created[0][.[2:-2]] // error("no id for \(.)") else . end)
            | . as $doc | paths(type != "object" and type != "array") | . as $p
            | (.[0] | tostring) + (.[1:] | map("[\(tostring)]") | join("")) + "=" + ($doc | getpath($p) | tostring)' \
            <<<"$op" >"$WORK/params" || die "the request to $title could not be built"
        params=()
        while IFS= read -r param; do params+=("$param"); done <"$WORK/params"
        call post "$path" ${params[@]+"${params[@]}"}
        id="$(printf '%s' "$RESPONSE" | jq -r '.id // empty')"
        [ -n "$id" ] || die "Stripe answered no id to: $title"
        if [ "$secret" = true ]; then store_secret "$id"; fi
        if [ -n "$ref" ]; then
            jq --arg ref "$ref" --arg id "$id" '.[$ref] = $id' "$WORK/created.json" >"$WORK/created.next"
            mv "$WORK/created.next" "$WORK/created.json"
        fi
        echo "done: $title -> $id"
    done 3<"$WORK/ops"
}

# --- who answers, and in which mode -------------------------------------------
call get /v1/account
ANSWERED="$(printf '%s' "$RESPONSE" | jq -r '.id // empty')"
[ "$ANSWERED" = "$ACCOUNT" ] || die "$CREDENTIAL belongs to ${ANSWERED:-an unnamed account}, not $ACCOUNT: nothing was written"
call get /v1/balance
[ "$(printf '%s' "$RESPONSE" | jq -r '.livemode')" = "$LIVE" ] || die "$CREDENTIAL does not answer in $([ "$LIVE" = true ] && echo live || echo test) mode: nothing was written"
echo "account $ACCOUNT, $([ "$LIVE" = true ] && echo live || echo test) mode, API $API_VERSION"

make_plan
print_plan
case "$MODE" in
    check)
        if [ "$OPS" -gt 0 ] || [ "$BLOCKERS" -gt 0 ]; then
            echo "the account differs from the catalogue"
            DIFFERS=true
            exit 1
        fi
        ;;
    dry-run)
        echo "dry run: $OPS request(s) to send, $BLOCKERS blocked"
        exit 0
        ;;
    apply)
        [ "$BLOCKERS" -eq 0 ] || die "$BLOCKERS difference(s) above need a person: nothing was written"
        if [ "$OPS" -gt 0 ]; then
            if jq -e 'any(.ops[]; .secret)' "$WORK/plan.json" >/dev/null; then reserve_secret_file; fi
            apply_plan
            # The account is read again: a run that ends well has been verified.
            make_plan
            if [ "$OPS" -gt 0 ] || [ "$BLOCKERS" -gt 0 ]; then
                print_plan
                die "every request was accepted and the account still differs, as printed above"
            fi
        fi
        ;;
esac
echo "the account matches the catalogue"
jq -r '.ids | to_entries[] | "  \(.key)  \(.value)"' "$WORK/plan.json"
