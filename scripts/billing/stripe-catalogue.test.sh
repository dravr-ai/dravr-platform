#!/usr/bin/env bash
# ABOUTME: Pins stripe-catalogue.sh against a stub stripe CLI that keeps an account's state and records every request
# ABOUTME: Covers create, no-op, price replacement, paging, interruption, blockers, modes, refusals and secret handling
#
# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) 2026 dravr.ai
#
# The stub stands in for the stripe CLI because the real one needs an account
# and a key. It copies what the script leans on: exit 0 with an error body on a
# refused request, two objects a page, fields left out unless expanded, the
# parameters each endpoint takes at 2025-03-31.basil, and the terms Stripe
# fixes at creation.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
UNDER_TEST="${UNDER_TEST:-$SCRIPT_DIR/stripe-catalogue.sh}"
REAL_CATALOGUE="$SCRIPT_DIR/../../crates/pierre-core/src/billing/catalogue.json"
ACCOUNT="acct_under_test"
KEY="sk_test_SENTINELKEY123"

WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
failures=0
checks=0
pass() { checks=$((checks + 1)); echo "  ok   — $1"; }
fail() { checks=$((checks + 1)); failures=$((failures + 1)); echo "  FAIL — $1"; }
# expect NAME ACTUAL WANTED
expect() { if [ "$2" = "$3" ]; then pass "$1"; else fail "$1: got '$2', wanted '$3'"; fi; }
# says NAME TEXT: the last run printed TEXT
says() { if grep -qF -- "$2" "$WORK/out"; then pass "$1"; else fail "$1: no '$2' in: $(cat "$WORK/out")"; fi; }

mkdir -p "$WORK/bin"
cat >"$WORK/bin/stripe" <<'STUB'
#!/usr/bin/env python3
import json, os, re, sys

state_path, log_path = os.environ["STUB_STATE"], os.environ["STUB_LOG"]
key = os.environ.get("STRIPE_API_KEY", "")
argv, method, path = sys.argv[1:], sys.argv[1], sys.argv[2]
flags, params, i = {}, [], 2
while i < len(argv):
    if argv[i] == "-d":
        params.append(argv[i + 1].split("=", 1)); i += 2
    elif argv[i] == "--live":
        flags["live"] = True; i += 1
    else:
        flags[argv[i].lstrip("-")] = argv[i + 1]; i += 2
with open(log_path, "a") as log:
    log.write(json.dumps({"method": method, "path": path, "params": params, "flags": flags}) + "\n")

def answer(body):
    print(json.dumps(body, indent=2)); sys.exit(0)

def refuse(message, param=None):
    answer({"error": {"type": "invalid_request_error", "message": message, "param": param}})

def nest(pairs):
    root = {}
    for name, value in pairs:
        steps = re.findall(r"[^\[\]]+", name) + ([""] if name.endswith("[]") else [])
        node = root
        for step in steps[:-1]:
            node = node.setdefault(step, {})
        node[str(len(node)) if steps[-1] == "" else steps[-1]] = value
    def lists(node):
        if not isinstance(node, dict): return node
        if node and all(k.isdigit() for k in node): return [lists(node[k]) for k in sorted(node, key=int)]
        return {k: lists(v) for k, v in node.items()}
    return lists(root)

if os.environ.get("STUB_NOT_AN_OBJECT") == path: print("[]"); sys.exit(0)
if os.environ.get("STUB_CRASH") == path:
    sys.stderr.write("Invalid API Key provided: " + key + "\n"); sys.exit(1)
state = json.load(open(state_path))
live = flags.get("live", False) or "_live_" in key
if path == "/v1/account": answer({"id": state["account"], "object": "account"})
if path == "/v1/balance": answer({"object": "balance", "livemode": live or state.get("really_live", False)})

RECURRING = r"recurring\[(interval|interval_count|usage_type|meter)\]"
OPTION = r"currency_options\[\w+\]\[(unit_amount|tax_behavior)\]"
MARK = r"metadata\[\w+\]"
FEATURES = (r"features\[(customer_update|invoice_history|payment_method_update)\]\[enabled\]|"
            r"features\[subscription_cancel\]\[(enabled|mode|proration_behavior)\]|"
            r"features\[subscription_update\]\[(enabled|proration_behavior|default_allowed_updates\]\[\d+|schedule_at_period_end\]\[conditions\]\[\d\]\[type|products\]\[\d\]\[(product|prices\]\[\d+))\]")
# resource: (path, id prefix, fields returned only when expanded, create parameters, update parameters)
RESOURCES = {
    "products": ("/v1/products", "prod", [], "name|unit_label|active|" + MARK, "name|unit_label|active|" + MARK),
    "meters": ("/v1/billing/meters", "mtr", [],
               r"event_name|display_name|default_aggregation\[formula\]|customer_mapping\[(type|event_payload_key)\]|value_settings\[event_payload_key\]", "display_name"),
    "prices": ("/v1/prices", "price", ["currency_options"],
               "product|currency|billing_scheme|unit_amount|tax_behavior|lookup_key|transfer_lookup_key|active|" + "|".join([RECURRING, OPTION, MARK]), "active|lookup_key|transfer_lookup_key|" + MARK),
    "coupons": ("/v1/coupons", "cpn", ["applies_to", "currency_options"],
                r"name|percent_off|amount_off|currency|currency_options\[\w+\]\[amount_off\]|duration|duration_in_months|max_redemptions|redeem_by|applies_to\[products\]\[\d+\]|" + MARK, "name|" + MARK),
    "promotion_codes": ("/v1/promotion_codes", "promo", [], "coupon|code|expires_at|active|" + MARK, "active|" + MARK),
    "portal_configurations": ("/v1/billing_portal/configurations", "bpc", ["features.subscription_update.products"], FEATURES + "|" + MARK, "active|" + FEATURES + "|" + MARK),
    "webhook_endpoints": ("/v1/webhook_endpoints", "we", [], r"url|enabled_events\[\d+\]|api_version|" + MARK, r"url|enabled_events\[\d+\]|disabled|" + MARK),
}
name, (base, prefix, hidden, creates, updates) = next((n, r) for n, r in RESOURCES.items() if path == r[0] or path.startswith(r[0] + "/"))
rows = state[name]

def shown(row, expanded):
    row = json.loads(json.dumps(row))
    for field in hidden:
        if field in expanded: continue
        *parents, leaf = field.split(".")
        node = row
        for parent in parents: node = node[parent]
        node.pop(leaf, None)
    return row

if method == "get":
    query = nest(params)
    expanded = [e.removeprefix("data.") for e in query.get("expand", [])]
    start = 1 + next(i for i, r in enumerate(rows) if r["id"] == query["starting_after"]) if "starting_after" in query else 0
    answer({"object": "list", "has_more": start + 2 < len(rows), "data": [shown(r, expanded) for r in rows[start:start + 2]]})

writes = sum(1 for line in open(log_path) if json.loads(line)["method"] == "post")
if str(writes) == os.environ.get("STUB_REFUSE_WRITE"): refuse("the stub refuses write " + str(writes))
creating, reactivating = path == base, path.endswith("/reactivate")
for pname, _ in params:
    if reactivating or not re.fullmatch(creates if creating else updates, pname):
        refuse("Received unknown parameter: " + pname, pname)
def typed(v):
    if isinstance(v, dict): return {k: typed(x) for k, x in v.items()}
    if isinstance(v, list): return [typed(x) for x in v]
    return {"true": True, "false": False}.get(v, int(v) if v.isdigit() else v)
body = typed(nest(params))
transfer = body.pop("transfer_lookup_key", False)

if creating:
    row = {"id": f"{prefix}_{state['next']}", "livemode": live, "metadata": {}}
    state["next"] += 1
    if name in ("products", "prices", "promotion_codes", "portal_configurations"): row["active"] = True
    if name == "meters":
        if any(m["event_name"] == body["event_name"] for m in rows): refuse("a meter already uses that event name")
        row["status"] = "active"
    if name == "prices":
        if body["product"] not in [p["id"] for p in state["products"]]: refuse("No such product")
        if "meter" in body["recurring"] and body["recurring"]["meter"] not in [m["id"] for m in state["meters"]]: refuse("No such meter")
        for other in rows:
            if other.get("lookup_key") == body["lookup_key"]:
                if not transfer: refuse("A price already uses that lookup key")
                other["lookup_key"] = None
        body["currency_options"][body["currency"]] = {"unit_amount": body["unit_amount"], "tax_behavior": body["tax_behavior"]}
    if name == "coupons":
        if len(body["name"]) > 40: refuse("Invalid string: must be at most 40 characters", "name")
        row.update(valid=True, times_redeemed=0, percent_off=None, amount_off=None, currency=None, max_redemptions=None, redeem_by=None)
        if "amount_off" in body: body["currency_options"][body["currency"]] = {"amount_off": body["amount_off"]}
    if name == "promotion_codes":
        coupon = next((c for c in state["coupons"] if c["id"] == body["coupon"]), None)
        if coupon is None or not coupon["valid"]: refuse("No such coupon, or it is no longer valid")
        if any(p["active"] and p["code"].upper() == body["code"].upper() for p in rows): refuse("An active promotion code with that code already exists")
        row["expires_at"] = None
        body["coupon"] = {"id": coupon["id"], "object": "coupon"}
    if name == "webhook_endpoints": row["status"] = "enabled"
    row.update(body)
    rows.insert(0, row)
    reply = shown(row, [])
    if os.environ.get("STUB_NO_ID") == path: reply.pop("id")
    if name == "webhook_endpoints": reply["secret"] = "" if os.environ.get("STUB_NO_SECRET") else "whsec_SENTINELSECRET"
else:
    row = next((r for r in rows if r["id"] == path[len(base) + 1:].split("/")[0]), None)
    if row is None: refuse("No such object: " + path)
    if reactivating: row["status"] = "active"
    if "disabled" in body: row["status"] = "disabled" if body.pop("disabled") else "enabled"
    row["metadata"].update(body.pop("metadata", {}))
    row.update(body)
    reply = shown(row, [])
# STUB_LOSE_WRITE: accepted and not kept. STUB_CRASH_AFTER: kept and not answered.
if os.environ.get("STUB_LOSE_WRITE") != path: json.dump(state, open(state_path, "w"))
if os.environ.get("STUB_CRASH_AFTER") == path: sys.stderr.write("connection reset\n"); sys.exit(1)
answer(reply)
STUB
chmod +x "$WORK/bin/stripe"

# The real catalogue, and beside its offer the other kind the script makes: a
# percentage off with a last day.
CATALOGUE="$WORK/catalogue.json"
jq '.offers = [{code: "HALFYEAR", name: "Half off for a year", percent_off: 50, duration_in_months: 12,
        expires_at: "2099-03-31T23:59:59-04:00", products: ["athlete_plus", "athlete_pro"]}] + .offers' "$REAL_CATALOGUE" >"$CATALOGUE"

# An empty account, but for a product of the same name that is not ours.
fresh() {
    export STUB_STATE="$WORK/state.json" STUB_LOG="$WORK/log.jsonl"
    jq -n --arg account "$ACCOUNT" '{account: $account, next: 1, meters: [], prices: [], coupons: [], promotion_codes: [],
        portal_configurations: [], webhook_endpoints: [],
        products: [{id: "prod_theirs", name: "Dravr Plus", active: true, metadata: {}, livemode: false}]}' >"$STUB_STATE"
    rm -f "$WORK/secret"
}
edit_state() { jq "$@" "$STUB_STATE" >"$WORK/state.next" && mv "$WORK/state.next" "$STUB_STATE"; }
state() { jq -r "$@" "$STUB_STATE"; }
# run ARGS... -> STATUS, $WORK/out (both streams) and a log of this run alone
run() {
    : >"$STUB_LOG"
    STATUS=0
    PATH="$WORK/bin:$PATH" STRIPE_API_KEY="${RUN_KEY-$KEY}" "$UNDER_TEST" --catalogue "$CATALOGUE" "$@" >"$WORK/out" 2>&1 || STATUS=$?
}
writes() { jq -s 'map(select(.method == "post")) | length' "$STUB_LOG"; }
paths_written() { jq -rs 'map(select(.method == "post") | .path) | join(" ")' "$STUB_LOG"; }
applied() { fresh; run --account "$ACCOUNT" --webhook-secret-file "$WORK/secret"; }
# matched: the account as the first run below left it
matched() { fresh; cp "$WORK/matched.json" "$STUB_STATE"; }
# An edit of the catalogue for the cases that follow, and its undoing.
edit_catalogue() { jq "$1" "$WORK/catalogue.saved" >"$CATALOGUE"; }
restore_catalogue() { cp "$WORK/catalogue.saved" "$CATALOGUE"; }
cp "$CATALOGUE" "$WORK/catalogue.saved"

echo "stripe-catalogue.sh"
echo "an empty account"
fresh
run --account "$ACCOUNT" --check
expect "--check exits 1 on a difference" "$STATUS" 1
expect "--check writes nothing" "$(writes)" 0
run --account "$ACCOUNT" --dry-run
expect "--dry-run exits 0" "$STATUS" 0
expect "--dry-run writes nothing" "$(writes)" 0
says "--dry-run names a price to create" "create price athlete_plus_monthly"
run --account "$ACCOUNT"
expect "an endpoint to create with no --webhook-secret-file stops" "$STATUS" 2
expect "and stops before the first write" "$(writes)" 0

run --account "$ACCOUNT" --webhook-secret-file "$WORK/secret"
expect "the first run succeeds" "$STATUS" 0
cp "$STUB_STATE" "$WORK/matched.json"
says "and verifies the account it wrote" "the account matches the catalogue"
expect "every catalogue price exists with its amounts in each currency" \
    "$(state -c '[.prices[] | {(.lookup_key): (.currency_options | map_values(.unit_amount))}] | add | to_entries | sort_by(.key)' | jq -cS .)" \
    "$(jq -c '[.products[].prices[] | {(.lookup_key): .amounts}] | add | to_entries | sort_by(.key)' "$CATALOGUE" | jq -cS .)"
expect "tax is exclusive in every currency of every price" \
    "$(state '[.prices[] | .tax_behavior, .currency_options[].tax_behavior] | unique | join(",")')" exclusive
expect "the metered prices, and they alone, read the meter" \
    "$(state '(.meters[0].id) as $m | [.prices[] | select(.recurring.meter == $m and .recurring.usage_type == "metered") | .lookup_key] | sort | join(" ")')" \
    "reply_overage reply_overage_plus"
# Each coupon as Stripe holds it, with its products named by their marker.
expect "each offer's coupon takes the catalogue's amount, off its products only, for its months, until its end" \
    "$(state -c '(.products | map({key: .id, value: .metadata.dravr_catalogue}) | from_entries) as $name
        | [.coupons[] | {code: .metadata.dravr_catalogue, percent_off, off: (.currency_options | if . then map_values(.amount_off) else null end),
            duration, duration_in_months, max_redemptions, redeem_by, products: [.applies_to.products[] | $name[.]] | sort}] | sort_by(.code)' | jq -cS .)" \
    "$(jq -c '[.offers[] | {code, percent_off, off: .amounts_off, duration: "repeating", duration_in_months, max_redemptions,
            redeem_by: (if .expires_at then ("2099-04-01T03:59:59Z" | fromdateiso8601) else null end), products: (.products | sort)}] | sort_by(.code)' "$CATALOGUE" | jq -cS .)"
expect "each code redeems its own coupon" \
    "$(state '(.coupons | map({key: .id, value: .metadata.dravr_catalogue}) | from_entries) as $of | [.promotion_codes[] | "\(.code)=\($of[.coupon.id])"] | sort | join(" ")')" \
    "FOUNDINGCOACH=FOUNDINGCOACH HALFYEAR=HALFYEAR"
expect "the endpoint sends the catalogue's events, to its URL, at its version" \
    "$(state -c '.webhook_endpoints[] | [.url, .api_version, (.enabled_events | sort)]')" "$(jq -c '[.webhook.url, .api_version, (.webhook.enabled_events | sort)]' "$CATALOGUE")"
# A switch down applied at once credits money for replies already used, and one
# from yearly to monthly starts a new month of them.
expect "a switch to a cheaper or shorter plan waits for the paid period to end" \
    "$(state '[.portal_configurations[0].features.subscription_update.schedule_at_period_end.conditions[].type] | sort | join(" ")')" \
    "decreasing_item_amount shortening_interval"
expect "the portal switches among the four athlete prices and no other" \
    "$(state '[.portal_configurations[0].features.subscription_update.products[].prices[]] as $p | [.prices[] | select(.id | IN($p[])) | .lookup_key] | sort | join(" ")')" \
    "athlete_plus_annual athlete_plus_monthly athlete_pro_annual athlete_pro_monthly"
expect "an unmarked product of the same name is left alone" "$(state '.products[] | select(.id == "prod_theirs") | .metadata')" "{}"
expect "every request pins the API version" "$(jq -rs 'map(.flags["stripe-version"]) | unique | join(",")' "$STUB_LOG")" "$(jq -r .api_version "$CATALOGUE")"
expect "the profile is dravr by default" "$(jq -rs 'map(.flags["project-name"]) | unique | join(",")' "$STUB_LOG")" dravr

echo "secrets"
expect "the signing secret is in the file" "$(cat "$WORK/secret")" whsec_SENTINELSECRET
expect "the file is owner-only" "$(stat -c %a "$WORK/secret" 2>/dev/null || stat -f %Lp "$WORK/secret")" 600
if grep -q SENTINEL "$WORK/out"; then fail "a key or a signing secret was printed"; else pass "no key and no signing secret is printed"; fi
if grep -q SENTINEL "$STUB_LOG"; then fail "a key or a signing secret was a process argument"; else pass "no key and no signing secret is a process argument"; fi
STUB_CRASH=/v1/prices run --account "$ACCOUNT" --check
expect "a stripe CLI that dies is a failure, not a difference" "$STATUS" 2
says "the CLI's own message is shown" "Invalid API Key provided"
if grep -q SENTINEL "$WORK/out"; then fail "the CLI's message leaked the key"; else pass "the key inside the CLI's message is redacted"; fi

echo "a second run"
run --account "$ACCOUNT"
expect "succeeds without --webhook-secret-file" "$STATUS" 0
expect "writes nothing, with objects spread over several pages" "$(writes)" 0
run --account "$ACCOUNT" --check
expect "--check exits 0 on a match" "$STATUS" 0

echo "a price whose CAD amount changed"
old="$(state '.prices[] | select(.lookup_key == "athlete_pro_annual") | .id')"
edit_catalogue '(.products[].prices[] | select(.lookup_key == "athlete_pro_annual") | .amounts.cad) = 28999'
run --account "$ACCOUNT" --dry-run
says "--dry-run shows the old and the new amount" "amounts.cad: 27499 -> 28999"
says "and says what happens to current subscribers" "a subscription already on price $old stays on it"
# The third write deactivates the old price; stopping there leaves it active.
STUB_REFUSE_WRITE=3 run --account "$ACCOUNT"
expect "a refused write stops the run" "$STATUS" 2
says "with Stripe's message" "the stub refuses write 3"
expect "the old price is still active after the interruption" "$(state --arg id "$old" '.prices[] | select(.id == $id) | .active')" true
run --account "$ACCOUNT"
expect "the next run finishes the replacement" "$STATUS" 0
expect "the old price is deactivated, has lost the lookup key and keeps it as its marker" \
    "$(state --arg id "$old" '.prices[] | select(.id == $id) | "\(.active) \(.lookup_key) \(.metadata.dravr_catalogue)"')" "false null athlete_pro_annual"
expect "at the amount its subscribers pay" "$(state --arg id "$old" '.prices[] | select(.id == $id) | .currency_options.cad.unit_amount')" 27499
new="$(state '.prices[] | select(.lookup_key == "athlete_pro_annual") | .id')"
expect "one active price holds the lookup key, at the new amount" "$(state --arg id "$new" '.prices[] | select(.id == $id) | "\(.active) \(.currency_options.cad.unit_amount)"')" "true 28999"
expect "the portal offers the new price and not the old" \
    "$(state --arg new "$new" --arg old "$old" '[.portal_configurations[0].features.subscription_update.products[].prices[]] | "\(index($new) != null) \(index($old) != null)"')" "true false"
# A price made by hand under our lookup key: the mark goes on before the key
# moves, so the old price is still found when the run stops in between.
unmarked() {
    matched
    edit_state '(.prices[] | select(.lookup_key == "athlete_pro_annual") | .metadata) = {}'
    old="$(state '.prices[] | select(.lookup_key == "athlete_pro_annual") | .id')"
}
unmarked
run --account "$ACCOUNT"
expect "an unmarked price is replaced and deactivated in one run" "$STATUS $(state --arg id "$old" '.prices[] | select(.id == $id) | .active')" "0 false"
unmarked
STUB_REFUSE_WRITE=3 run --account "$ACCOUNT"
run --account "$ACCOUNT"
expect "and across an interruption" "$STATUS $(state --arg id "$old" '.prices[] | select(.id == $id) | .active')" "0 false"
restore_catalogue

echo "a product taken out of the catalogue"
matched
edit_catalogue '.products |= map(select(.key != "coach_extra_athlete"))'
run --account "$ACCOUNT"
expect "it is archived and its price deactivated, and nothing else is written" \
    "$STATUS $(writes) $(state '[(.products[], .prices[]) | select(.active | not) | .metadata.dravr_catalogue] | sort | join(" ")')" "0 2 coach_extra_athlete coach_extra_athlete_monthly"
restore_catalogue

echo "a run that stops midway"
for path in /v1/products /v1/billing/meters /v1/coupons /v1/billing_portal/configurations; do
    fresh
    STUB_CRASH_AFTER="$path" run --account "$ACCOUNT" --webhook-secret-file "$WORK/secret"
    expect "an answer lost after a write to $path is a failure" "$STATUS" 2
    run --account "$ACCOUNT" --webhook-secret-file "$WORK/secret"
    expect "and the next run creates nothing twice" \
        "$STATUS $(state '[.products, .meters, .prices, .coupons, .promotion_codes, .portal_configurations, .webhook_endpoints] | map(length) | join(" ")')" "0 6 1 8 2 2 1 1"
done
fresh
STUB_CRASH_AFTER=/v1/webhook_endpoints run --account "$ACCOUNT" --webhook-secret-file "$WORK/secret"
run --account "$ACCOUNT" --check
expect "an endpoint whose signing secret was lost is not a match" "$STATUS" 1
says "and the way out is named" "Stripe shows that secret once: delete the endpoint in the Dashboard"
matched
edit_state '.coupons[0].name = "Renamed"'
STUB_LOSE_WRITE="$(state '"/v1/coupons/" + .coupons[0].id')" run --account "$ACCOUNT"
expect "a write Stripe accepted and did not apply is a failure" "$STATUS" 2
says "with the difference that remains" "every request was accepted and the account still differs"

echo "an account edited by hand"
matched
edit_state '(.products[] | select(.metadata.dravr_catalogue == "athlete_pro") | .name) = "Renamed"
    | .portal_configurations[0].features.subscription_cancel.mode = "immediately"
    | .webhook_endpoints[0].enabled_events |= map(select(. != "customer.subscription.paused"))
    | .webhook_endpoints[0].status = "disabled" | .meters[0].status = "inactive"
    | (.promotion_codes[] | select(.code == "HALFYEAR") | .active) = false
    | (.products[] | select(.metadata.dravr_catalogue == "coach_seat") | .active) = false
    | (.prices[] | select(.lookup_key == "coach_seat_monthly") | .active) = false
    | (.coupons[] | select(.percent_off) | .name) = "Renamed" | .portal_configurations[0].active = false'
run --account "$ACCOUNT" --check
expect "--check sees it" "$STATUS" 1
says "the name" "name: Renamed -> Dravr Pro"
says "the cancellation mode" "features.subscription_cancel.mode: immediately -> at_period_end"
run --account "$ACCOUNT"
expect "a run repairs it and verifies" "$STATUS" 0
expect "with one write for each object" "$(writes)" 8
expect "what was deactivated is active again" "$(state '[.products[], .prices[], .promotion_codes[], .portal_configurations[] | .active] + [.meters[].status == "active"] | all')" true
matched
edit_state '.meters[0].display_name = "Renamed" | (.promotion_codes[] | select(.code == "HALFYEAR") | .expires_at) = 1
    | (.prices[] | select(.lookup_key == "athlete_plus_monthly") | .recurring.trial_period_days) = 30'
run --account "$ACCOUNT"
expect "the meter's name is set again" "$STATUS $(state '.meters[0].display_name')" "0 $(jq -r .meter.display_name "$CATALOGUE")"
expect "a code with another end is replaced, never left beside the right one" \
    "$(state '[.promotion_codes[] | select(.code == "HALFYEAR") | "\(.active):\(.expires_at == 1)"] | sort | join(" ")')" "false:true true:false"
expect "a price with a trial is replaced by one without" \
    "$(state '[.prices[] | select(.active and .metadata.dravr_catalogue == "athlete_plus_monthly") | .recurring.trial_period_days] | tostring')" "[null]"
expect "the webhook hears the paused event again, and is enabled" "$(state '.webhook_endpoints[0] | "\(.enabled_events | index("customer.subscription.paused") != null) \(.status)"')" "true enabled"

echo "an offer that has closed"
matched
edit_state '(.coupons[] | select(.max_redemptions) | .valid, .active) = false | (.promotion_codes[] | select(.code == "FOUNDINGCOACH") | .active) = false'
run --account "$ACCOUNT" --check
expect "used-up redemptions are not a difference" "$STATUS" 0
edit_catalogue '(.offers[] | select(.expires_at) | .expires_at) = "2020-03-31T23:59:59-04:00"'
applied
expect "an offer past its end is not created" "$(state '[.coupons[], .promotion_codes[] | select(.metadata.dravr_catalogue == "HALFYEAR")] | length')/$STATUS" 0/0
edit_catalogue '.offers |= map(select(.code != "FOUNDINGCOACH"))'
run --account "$ACCOUNT"
expect "an offer taken out of the catalogue loses its code" "$(state '.promotion_codes[] | select(.code == "FOUNDINGCOACH") | .active')" false
restore_catalogue

echo "differences only a person can settle"
# blocked NAME JQ-EDIT TEXT: after the edit, every mode reports TEXT and a run writes nothing
blocked() {
    matched
    edit_state "$2"
    run --account "$ACCOUNT" --webhook-secret-file "$WORK/other-secret"
    expect "$1 stops the run" "$STATUS" 2
    expect "$1 is found before any write" "$(writes)" 0
    says "$1 is explained" "$3"
}
blocked "a coupon with other terms" '(.coupons[] | select(.max_redemptions) | .max_redemptions) = 5' "max_redemptions: 5 -> 20"
blocked "a meter that counts" '.meters[0].default_aggregation.formula = "count"' "needs another event_name in the catalogue"
blocked "an endpoint on another API version" '.webhook_endpoints[0].api_version = "2026-11-18.endive"' "sends API version 2026-11-18.endive"
blocked "someone else's endpoint on our URL" '.webhook_endpoints[0].metadata = {}' "every event would arrive twice"
blocked "someone else's active HALFYEAR" '(.promotion_codes[] | select(.code == "HALFYEAR") | .metadata) = {}' "was not created by this script"
blocked "two products with one marker" '.products[0].metadata.dravr_catalogue = "athlete_plus"' "both carry the marker athlete_plus"

echo "refusals"
fresh
run --check
expect "no --account is refused" "$STATUS" 2
expect "before any request" "$(wc -l <"$STUB_LOG" | tr -d ' ')" 0
run --account "$ACCOUNT" --check --dry-run
expect "--check with --dry-run is refused" "$STATUS/$(wc -l <"$STUB_LOG" | tr -d ' ')" 2/0
run --account acct_another --webhook-secret-file "$WORK/secret"
expect "another account's key is refused" "$STATUS" 2
expect "after the account read and nothing else" "$(jq -rs 'map(.path) | join(" ")' "$STUB_LOG")" "/v1/account"
says "naming the account that answered" "STRIPE_API_KEY belongs to $ACCOUNT, not acct_another"
RUN_KEY=sk_live_SENTINELKEY run --account "$ACCOUNT" --check
expect "a live key without --live is refused" "$STATUS" 2
expect "before any request is sent" "$(wc -l <"$STUB_LOG" | tr -d ' ')" 0
run --account "$ACCOUNT" --live --check
expect "--live with a test key is refused" "$STATUS" 2
edit_state '.really_live = true'
RUN_KEY="" run --account "$ACCOUNT" --webhook-secret-file "$WORK/secret"
expect "a profile that answers in live mode without --live is refused" "$STATUS/$(writes)" 2/0
fresh
RUN_KEY=rk_live_SENTINELKEY run --account "$ACCOUNT" --live --dry-run
expect "a live key with --live is accepted" "$STATUS" 0
expect "and every request asks for live mode" "$(jq -rs 'map(.flags.live) | unique | tostring' "$STUB_LOG")" "[true]"
echo keep >"$WORK/secret"
run --account "$ACCOUNT" --webhook-secret-file "$WORK/secret"
expect "an existing secret file is never overwritten" "$STATUS/$(writes)/$(cat "$WORK/secret")" 2/0/keep
says "and the run says which file" "$WORK/secret already exists"
fresh
STUB_REFUSE_WRITE=1 run --account "$ACCOUNT" --webhook-secret-file "$WORK/secret"
if [ "$STATUS" -eq 2 ] && [ ! -e "$WORK/secret" ]; then pass "a run that stops early leaves no empty secret file"; else fail "early stop: exit $STATUS, secret file left behind"; fi
fresh
STUB_NO_SECRET=1 run --account "$ACCOUNT" --webhook-secret-file "$WORK/secret"
says "an endpoint created without its secret says how to recover" "delete the endpoint in the Dashboard"
fresh
STUB_NO_ID=/v1/products run --account "$ACCOUNT" --webhook-secret-file "$WORK/secret"
expect "a write answered without an id stops the run" "$STATUS/$(writes)" 2/1
STUB_NOT_AN_OBJECT=/v1/products run --account "$ACCOUNT" --check
expect "an answer that is no object is a failure, not a difference" "$STATUS" 2
says "and is named as one" "answered something other than one JSON object"

echo "a malformed catalogue"
fresh
# malformed NAME JQ-EDIT TEXT: no mode takes the edited catalogue for a difference
malformed() {
    edit_catalogue "$2"
    run --account "$ACCOUNT" --check
    expect "$1 is a failure, not a difference" "$STATUS" 2
    says "$1 is explained" "$3"
}
malformed "a price missing a currency" 'del(.products[0].prices[0].amounts.eur)' "amounts of athlete_plus_monthly must be given in exactly cad, eur, usd"
malformed "an amount in dollars" '.products[0].prices[0].amounts.usd = 9.99' "amounts of athlete_plus_monthly must be whole positive cents"
malformed "an unknown usage type" '.products[0].prices[0].usage_type = "tiered"' "usage_type of athlete_plus_monthly"
malformed "prices with no tax behavior" '.tax_behavior = "unspecified"' "tax_behavior must be exclusive or inclusive"
malformed "a coupon on no product" '.offers[0].products = []' "HALFYEAR must name the products it discounts"
malformed "a coupon on an unknown product" '.offers[0].products = ["athlete_max"]' "athlete_max is named by an offer"
malformed "an offer that never closes" 'del(.offers[0].expires_at)' "HALFYEAR needs expires_at or max_redemptions"
malformed "a discount with no length" 'del(.offers[1].duration_in_months)' "duration_in_months of FOUNDINGCOACH"
malformed "a discount above the price" '.offers[0].percent_off = 150' "percent_off of HALFYEAR"
malformed "a code Stripe cannot hold" '.offers[0].code = "founding-50"' "must be capital letters and digits"
malformed "a coupon name Stripe would refuse" '.offers[0].name = ("x" * 41)' "longer than the 40 characters"
run --account "$ACCOUNT" --dry-run
expect "--dry-run refuses it too" "$STATUS" 2
restore_catalogue

echo "the dated offer"
edit_catalogue '(.offers[] | select(.expires_at) | .expires_at) = "2099-01-01T01:30:00-04:00"'
applied
expect "an offset is read as that clock's time" "$(state '.coupons[] | select(.percent_off) | .redeem_by')" "$(jq -n '"2099-01-01T05:30:00Z" | fromdateiso8601')"

echo ""
if [ "$failures" -gt 0 ]; then echo "$failures of $checks checks failed"; exit 1; fi
[ "$checks" -gt 0 ] || { echo "no check ran"; exit 1; }
echo "$checks checks passed"
