# ABOUTME: The plan of stripe-catalogue.sh: from catalogue.json and an account's objects, the requests that make them match
# ABOUTME: Pure: {catalogue, now, products, meters, prices, coupons, promotion_codes, portal_configurations, webhook_endpoints} -> {ids, ops, blockers, notes}
#
# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) 2026 dravr.ai
#
# An op is {ref, path, params, title, diffs, secret}, always a POST. `ref` names
# the object it creates, and {{ref}} inside a later op's params stands for an
# id that does not exist until that op has run; it works in a later path too.
# A blocker is a difference no request can settle.

def marker: .metadata.dravr_catalogue // null;
def mark($key): {dravr_catalogue: $key};
def ref($key): "{{" + $key + "}}";
def id_of: if type == "object" then .id else . end;

# 2027-03-31T23:59:59-04:00 -> the Unix second it names.
def instant:
  capture("^(?<local>\\d{4}-\\d\\d-\\d\\dT\\d\\d:\\d\\d:\\d\\d)(?<sign>[+-])(?<h>\\d\\d):(?<m>\\d\\d)$")
  | ((.h | tonumber) * 3600 + (.m | tonumber) * 60) as $offset
  | (.local + "Z" | fromdateiso8601) - (if .sign == "-" then -$offset else $offset end);

# Every leaf by its dotted path. A null or empty value is an absent one.
def flat:
  . as $doc
  | [paths(type != "object" and type != "array") | . as $p
     | {key: ($p | map(tostring) | join(".")), value: ($doc | getpath($p))}
     | select(.value != null and .value != "")]
  | from_entries;

# The lines "path: what Stripe holds -> what the catalogue says".
def diffs($current; $desired):
  ($current | flat) as $c | ($desired | flat) as $d
  | [($c + $d) | keys_unsorted[] | . as $k | select($c[$k] != $d[$k])
     | "\($k): \($c[$k] | if . == null then "(none)" else . end) -> \($d[$k] | if . == null then "(none)" else . end)"];

def op($ref; $path; $title; $params; $diffs):
  {ref: $ref, path: $path, title: $title, params: $params, diffs: $diffs, secret: false};

def nothing: {ids: {}, ops: [], late: [], blockers: [], notes: []};
def merge($part):
  .ids += ($part.ids // {}) | .ops += ($part.ops // []) | .late += ($part.late // [])
  | .blockers += ($part.blockers // []) | .notes += ($part.notes // []);

# --- products --------------------------------------------------------------
def plan_product($state; $p):
  ("product:" + $p.key) as $ref
  | [$state.products[] | select(marker == $p.key)] as $found
  | {active: true, name: $p.name, unit_label: ($p.unit_label // "")} as $desired
  | if ($found | length) > 1 then
      {blockers: ["products \($found | map(.id) | join(" and ")) both carry the marker \($p.key): archive one and clear its dravr_catalogue metadata"]}
    elif $found == [] then
      {ids: {($ref): ref($ref)},
       ops: [op($ref; "/v1/products"; "create product \($p.key)";
         {name: $p.name, metadata: mark($p.key)} + (if $p.unit_label then {unit_label: $p.unit_label} else {} end);
         diffs({}; $desired))]}
    else
      $found[0] as $have
      | diffs($have | {active, name, unit_label}; $desired) as $changes
      | {ids: {($ref): $have.id},
         ops: (if $changes == [] then []
               else [op(null; "/v1/products/\($have.id)"; "change product \($p.key) (\($have.id))";
                 $desired | with_entries(.key as $k | select(any($changes[]; startswith($k + ": ")))); $changes)] end)}
    end;

# --- meter: no metadata at Stripe, so its event name is its key ------------
def meter_terms: {default_aggregation, customer_mapping, value_settings, event_time_window: (.event_time_window // null)};

def plan_meter($state; $m):
  ("meter:" + $m.event_name) as $ref
  | [$state.meters[] | select(.event_name == $m.event_name)]
  | sort_by(.status != "active") as $found
  | if $found == [] then
      {ids: {($ref): ref($ref)},
       ops: [op($ref; "/v1/billing/meters"; "create meter \($m.event_name)"; $m; diffs({}; $m))]}
    else
      $found[0] as $have
      | diffs($have | meter_terms; $m | meter_terms) as $terms
      | if $terms != [] then
          {ids: {($ref): $have.id},
           blockers: ["meter \($m.event_name) (\($have.id)) differs and Stripe cannot change a meter's terms: \($terms | join("; ")). Stripe takes an event name on a single meter, so a meter with other terms needs another event_name in the catalogue, and the platform must then send that name"]}
        else
          {ids: {($ref): $have.id},
           ops: ((if $have.status == "active" then []
                  else [op(null; "/v1/billing/meters/\($have.id)/reactivate"; "reactivate meter \($m.event_name) (\($have.id))"; {}; ["status: \($have.status) -> active"])] end)
                 + (if $have.display_name == $m.display_name then []
                    else [op(null; "/v1/billing/meters/\($have.id)"; "change meter \($m.event_name) (\($have.id))"; {display_name: $m.display_name};
                      ["display_name: \($have.display_name) -> \($m.display_name)"])] end))}
        end
    end;

# --- prices ----------------------------------------------------------------
# A price whose terms differ is replaced, never edited. Stripe fixes most of
# them at creation. It does take new currency_options on an existing price, but
# that price is what its current subscribers were sold.
def price_terms:
  {product: (.product | id_of), currency, billing_scheme,
   interval: .recurring.interval, interval_count: .recurring.interval_count,
   usage_type: .recurring.usage_type, meter: .recurring.meter,
   trial_period_days: .recurring.trial_period_days, transform_quantity,
   amounts: ({(.currency): .unit_amount} + ((.currency_options // {}) | map_values(.unit_amount))),
   tax_behavior: ({(.currency): .tax_behavior} + ((.currency_options // {}) | map_values(.tax_behavior)))};

def plan_price($state; $ids; $catalogue; $product; $p):
  ("price:" + $p.lookup_key) as $ref
  | ([$state.prices[] | select(.lookup_key == $p.lookup_key)] | sort_by(.active | not)) as $found
  | (if $p.usage_type == "metered" then $ids["meter:" + $catalogue.meter.event_name] else null end) as $meter
  | {product: $ids["product:" + $product.key], currency: $catalogue.currency, billing_scheme: "per_unit",
     interval: $p.interval, interval_count: 1, usage_type: $p.usage_type, meter: $meter,
     amounts: $p.amounts, tax_behavior: ($p.amounts | map_values($catalogue.tax_behavior))} as $terms
  | ({product: $terms.product, currency: $terms.currency, billing_scheme: "per_unit",
      unit_amount: $p.amounts[$catalogue.currency], tax_behavior: $catalogue.tax_behavior,
      currency_options: ([$catalogue.currency_options[] | {key: ., value: {unit_amount: $p.amounts[.], tax_behavior: $catalogue.tax_behavior}}] | from_entries),
      recurring: ({interval: $p.interval, interval_count: 1, usage_type: $p.usage_type} + (if $meter then {meter: $meter} else {} end)),
      lookup_key: $p.lookup_key, metadata: mark($p.lookup_key)}) as $create
  | if $found == [] then
      {ids: {($ref): ref($ref)}, ops: [op($ref; "/v1/prices"; "create price \($p.lookup_key)"; $create; diffs({}; $terms))]}
    else
      $found[0] as $have
      | diffs($have | price_terms; $terms) as $changes
      | if $changes != [] then
          # The old price is marked before it loses the lookup key, so a run
          # that stops in between still finds it and deactivates it.
          {ids: {($ref): ref($ref)},
           ops: ((if ($have | marker) == null then [op(null; "/v1/prices/\($have.id)"; "mark price \($p.lookup_key) (\($have.id))"; {metadata: mark($p.lookup_key)}; [])] else [] end)
                 + [op($ref; "/v1/prices"; "replace price \($p.lookup_key) (\($have.id))"; $create + {transfer_lookup_key: true}; $changes)]),
           late: (if $have.active then [$have.id] else [] end),
           notes: ["a subscription already on price \($have.id) stays on it, at its amounts: replacing \($p.lookup_key) changes new purchases only"]}
        else
          diffs($have | {active, metadata: {dravr_catalogue: marker}}; {active: true, metadata: mark($p.lookup_key)}) as $edits
          | {ids: {($ref): $have.id},
             ops: (if $edits == [] then []
                   else [op(null; "/v1/prices/\($have.id)"; "change price \($p.lookup_key) (\($have.id))"; {active: true, metadata: mark($p.lookup_key)}; $edits)] end)}
        end
    end;

# --- offers: one coupon and one promotion code each --------------------------
def coupon_terms:
  {percent_off, duration, duration_in_months, max_redemptions, redeem_by,
   products: ((.applies_to.products // []) | sort),
   amounts_off: (if .amount_off == null then null
                 else {(.currency): .amount_off} + ((.currency_options // {}) | map_values(.amount_off)) end)};

def plan_offer($state; $ids; $catalogue; $o):
  ("coupon:" + $o.code) as $coupon_ref | ("promotion_code:" + $o.code) as $promo_ref
  | [$state.coupons[] | select(marker == $o.code)] as $coupons
  | (if $o.expires_at then ($o.expires_at | instant) else null end) as $until
  | ($until != null and $until <= $state.now) as $over
  | [$o.products[] | $ids["product:" + .]] as $products
  | {percent_off: $o.percent_off, duration: "repeating", duration_in_months: $o.duration_in_months,
     max_redemptions: $o.max_redemptions, redeem_by: $until, products: ($products | sort), amounts_off: $o.amounts_off} as $terms
  | ({name: $o.name, duration: "repeating", duration_in_months: $o.duration_in_months,
      applies_to: {products: $products}, metadata: mark($o.code)}
     + (if $o.percent_off then {percent_off: $o.percent_off}
        else {amount_off: $o.amounts_off[$catalogue.currency], currency: $catalogue.currency,
              currency_options: ([$catalogue.currency_options[] | {key: ., value: {amount_off: $o.amounts_off[.]}}] | from_entries)} end)
     + (if $o.max_redemptions then {max_redemptions: $o.max_redemptions} else {} end)
     + (if $until then {redeem_by: $until} else {} end)) as $create
  | if ($coupons | length) > 1 then
      {blockers: ["coupons \($coupons | map(.id) | join(" and ")) both carry the marker \($o.code): delete one in the Dashboard"]}
    elif $coupons == [] and $over then
      {notes: ["offer \($o.code) ended on \($o.expires_at): nothing to create"]}
    else
      ($coupons[0] // null) as $coupon
      | (if $coupon then diffs($coupon | coupon_terms; $terms) else [] end) as $changes
      | if $changes != [] then
          {ids: {($coupon_ref): $coupon.id},
           blockers: ["coupon \($o.code) (\($coupon.id), redeemed \($coupon.times_redeemed // 0) times) differs, and a coupon's terms are never changed in place: \($changes | join("; ")). Delete it in the Dashboard (a customer who has it keeps the discount, and the count of redemptions starts again), then run this script again"]}
        else
          ($coupon.id // ref($coupon_ref)) as $coupon_id
          | [$state.promotion_codes[] | select(marker == $o.code)] as $marked
          | ([$marked[] | select((.coupon | id_of) == $coupon_id and (.code | ascii_upcase) == $o.code and .expires_at == $until)]
             | sort_by(.active | not)) as $matching
          | ($matching[0] // null) as $promo
          | [$state.promotion_codes[] | select(.active and marker == null and (.code | ascii_upcase) == $o.code)] as $foreign
          # An offer that ended, or whose redemptions are used up, has an
          # inactive code at Stripe: that is the state the catalogue asks for.
          | (if $coupon then $coupon.valid and ($over | not) else true end) as $open
          | {ids: ({($coupon_ref): $coupon_id}
                   + (if $promo then {($promo_ref): $promo.id} elif $open then {($promo_ref): ref($promo_ref)} else {} end)),
             blockers: [$foreign[] | "promotion code \(.code) (\(.id)) is active and was not created by this script: deactivate it in the Dashboard"],
             notes: (if $open then [] else ["offer \($o.code) is closed: \(if $over then "it ended on \($o.expires_at)" else "its coupon can no longer be redeemed" end)"] end),
             ops: ((if $coupon == null then [op($coupon_ref; "/v1/coupons"; "create coupon \($o.code)"; $create; diffs({}; $terms + {name: $o.name}))]
                    elif $coupon.name != $o.name then [op(null; "/v1/coupons/\($coupon.id)"; "change coupon \($o.code) (\($coupon.id))"; {name: $o.name}; ["name: \($coupon.name) -> \($o.name)"])]
                    else [] end)
                   + [$marked[] | select(.active and .id != ($promo.id // null))
                      | op(null; "/v1/promotion_codes/\(.id)"; "deactivate promotion code \(.code) (\(.id))"; {active: false}; ["active: true -> false"])]
                   + (if $open | not then []
                      elif $promo == null then
                        [op($promo_ref; "/v1/promotion_codes"; "create promotion code \($o.code)";
                          {coupon: $coupon_id, code: $o.code, metadata: mark($o.code)} + (if $until then {expires_at: $until} else {} end);
                          diffs({}; {coupon: $coupon_id, code: $o.code, expires_at: $until}))]
                      elif $promo.active | not then
                        [op(null; "/v1/promotion_codes/\($promo.id)"; "reactivate promotion code \($o.code) (\($promo.id))"; {active: true}; ["active: false -> true"])]
                      else [] end))}
        end
    end;

# --- customer portal ---------------------------------------------------------
def portal_view:
  {active, features: (.features | {customer_update: {enabled: .customer_update.enabled}, invoice_history: {enabled: .invoice_history.enabled},
     payment_method_update: {enabled: .payment_method_update.enabled},
     subscription_cancel: (.subscription_cancel | {enabled, mode, proration_behavior}),
     subscription_update: (.subscription_update | {enabled, proration_behavior, default_allowed_updates: (.default_allowed_updates | sort),
       schedule_at_period_end: ((.schedule_at_period_end.conditions // []) | map(.type) | sort),
       products: ((.products // []) | map({product, prices: (.prices | sort)}) | sort_by(.product))})})};

def plan_portal($state; $ids; $catalogue):
  "portal_configuration" as $ref
  | [$state.portal_configurations[] | select(marker == "portal")] as $found
  | [$catalogue.portal.switchable_products[] as $key | $catalogue.products[] | select(.key == $key)
     | {product: $ids["product:" + .key], prices: [.prices[] | $ids["price:" + .lookup_key]]}] as $products
  | ($catalogue.portal.features | .subscription_update.products = $products) as $features
  | ({active: true, features: $features} | portal_view) as $desired
  | if ($found | length) > 1 then
      {blockers: ["portal configurations \($found | map(.id) | join(" and ")) both carry the marker portal: clear the dravr_catalogue metadata of one"]}
    elif $found == [] then
      {ids: {($ref): ref($ref)},
       ops: [op($ref; "/v1/billing_portal/configurations"; "create portal configuration"; {features: $features, metadata: mark("portal")}; diffs({}; $desired))]}
    else
      $found[0] as $have | diffs($have | portal_view; $desired) as $changes
      | {ids: {($ref): $have.id},
         ops: (if $changes == [] then []
               else [op(null; "/v1/billing_portal/configurations/\($have.id)"; "change portal configuration (\($have.id))"; {active: true, features: $features}; $changes)] end)}
    end;

# --- webhook endpoint ----------------------------------------------------------
def plan_webhook($state; $catalogue):
  "webhook_endpoint" as $ref | $catalogue.webhook as $w
  | [$state.webhook_endpoints[] | select(marker == "webhook")] as $found
  | [$state.webhook_endpoints[] | select(marker == null and .status == "enabled" and .url == $w.url)] as $foreign
  | {url: $w.url, status: "enabled", enabled_events: ($w.enabled_events | sort)} as $desired
  | if $foreign != [] then
      {blockers: ["webhook endpoint \($foreign[0].id) already sends to \($w.url) and was not created by this script: delete it in the Dashboard, since every event would arrive twice"]}
    elif ($found | length) > 1 then
      {blockers: ["webhook endpoints \($found | map(.id) | join(" and ")) both carry the marker webhook: delete one in the Dashboard"]}
    elif $found == [] then
      # The endpoint says that its secret was saved only once it was. A run that
      # stops in between leaves an endpoint whose secret nobody has.
      {ids: {($ref): ref($ref)},
       ops: [op($ref; "/v1/webhook_endpoints"; "create webhook endpoint";
         {url: $w.url, enabled_events: $w.enabled_events, api_version: $catalogue.api_version, metadata: mark("webhook")};
         diffs({}; $desired + {api_version: $catalogue.api_version})) + {secret: true},
         op(null; "/v1/webhook_endpoints/\(ref($ref))"; "record that the signing secret was saved"; {metadata: {dravr_signing_secret: "saved"}}; [])]}
    else
      $found[0] as $have
      | if $have.api_version != $catalogue.api_version then
          {ids: {($ref): $have.id},
           blockers: ["webhook endpoint \($have.id) sends API version \($have.api_version // "(the account default)"), not \($catalogue.api_version), and Stripe cannot change it: delete it in the Dashboard, then run this script again with --webhook-secret-file"]}
        elif $have.metadata.dravr_signing_secret != "saved" then
          {ids: {($ref): $have.id},
           blockers: ["webhook endpoint \($have.id) was created by a run that stopped before it recorded the signing secret as saved, and Stripe shows that secret once: delete the endpoint in the Dashboard, then run this script again with --webhook-secret-file"]}
        else
          diffs($have | {url, status, enabled_events: (.enabled_events | sort)}; $desired) as $changes
          | {ids: {($ref): $have.id},
             ops: (if $changes == [] then []
                   else [op(null; "/v1/webhook_endpoints/\($have.id)"; "change webhook endpoint (\($have.id))"; {url: $w.url, enabled_events: $w.enabled_events, disabled: false}; $changes)] end)}
        end
    end;

# --- what the catalogue no longer holds ------------------------------------------
# Prices go last: the portal must stop offering one before it is deactivated.
def plan_retired($state; $ids; $catalogue; $replaced):
  ($ids | [.[]]) as $kept
  | [$catalogue.products[].key] as $product_keys | [$catalogue.offers[].code] as $codes
  | [$state.prices[] | select(.active and (marker != null or (.id | IN($replaced[]))) and (.id | IN($kept[]) | not))
     | op(null; "/v1/prices/\(.id)"; "deactivate price \(marker // .lookup_key) (\(.id))"; {active: false}; ["active: true -> false"])]
  + [$state.products[] | select(.active and marker != null and (marker | IN($product_keys[]) | not))
     | op(null; "/v1/products/\(.id)"; "archive product \(marker) (\(.id))"; {active: false}; ["active: true -> false"])]
  + [$state.promotion_codes[] | select(.active and marker != null and (marker | IN($codes[]) | not))
     | op(null; "/v1/promotion_codes/\(.id)"; "deactivate promotion code \(.code) (\(.id))"; {active: false}; ["active: true -> false"])]
  | {ops: .};

# A catalogue that would create something half-priced, misnamed, or discounted
# more widely or for longer than it says is refused.
def catalogue_errors:
  . as $c
  | ([$c.currency] + $c.currency_options | sort) as $currencies
  | [$c.products[].key] as $keys | [$c.products[].prices[].lookup_key] as $lookups
  | def full_set($what): if (keys) != $currencies then "\($what) must be given in exactly \($currencies | join(", "))"
      elif all(.[]; type == "number" and . > 0 and . == floor) | not then "\($what) must be whole positive cents" else empty end;
    (if $keys != [] and ($keys | unique | length) == ($keys | length) then empty else "product keys must exist and be unique" end),
    (if $lookups != [] and ($lookups | unique | length) == ($lookups | length) then empty else "lookup keys must exist and be unique" end),
    (if $c.tax_behavior | IN("exclusive", "inclusive") then empty else "tax_behavior must be exclusive or inclusive" end),
    ($c.products[].prices[] | .lookup_key as $k
      | (.amounts | full_set("amounts of \($k)")),
        (if .usage_type | IN("licensed", "metered") then empty else "usage_type of \($k) must be licensed or metered" end),
        (if .interval | IN("month", "year") then empty else "interval of \($k) must be month or year" end)),
    ($c.offers[] | .code as $k
      | def whole($what): if type == "number" and . > 0 and . == floor then empty else "\($what) of \($k) must be a whole number above 0" end;
        (if ($k | type) == "string" and ($k | test("^[A-Z0-9]+$")) then empty else "the offer code \($k) must be capital letters and digits" end),
        (if (.percent_off == null) == (.amounts_off == null) then "\($k) needs percent_off or amounts_off, not both" else empty end),
        (.percent_off | values | if type == "number" and . > 0 and . <= 100 then empty else "percent_off of \($k) must be above 0 and at most 100" end),
        (.duration_in_months | whole("duration_in_months")),
        (.max_redemptions | values | whole("max_redemptions")),
        (if .expires_at or .max_redemptions then empty else "\($k) needs expires_at or max_redemptions, or it never closes" end),
        # Stripe reads a coupon with no product as a discount on every product.
        (if (.products // []) == [] then "\($k) must name the products it discounts" else empty end),
        (if (.name | length) > 40 then "the name of \($k) is longer than the 40 characters Stripe takes" else empty end),
        (.amounts_off | values | full_set("amounts_off of \($k)")),
        (if .expires_at and ([.expires_at | instant] | length) == 0 then "expires_at of \($k) must read YYYY-MM-DDTHH:MM:SS+HH:MM" else empty end)),
    (([$c.offers[].products[]?] + $c.portal.switchable_products | unique) - $keys | .[] | "\(.) is named by an offer or the portal and is no product");

. as $state | $state.catalogue as $catalogue
| [$catalogue | catalogue_errors] as $errors
| if $errors != [] then nothing + {blockers: $errors, bad_catalogue: true}
  else
    reduce $catalogue.products[] as $p (nothing; merge(plan_product($state; $p)))
    | merge(plan_meter($state; $catalogue.meter))
    | reduce ($catalogue.products[] | . as $product | .prices[] | {product: $product, price: .}) as $x
        (.; .ids as $ids | merge(plan_price($state; $ids; $catalogue; $x.product; $x.price)))
    | reduce $catalogue.offers[] as $o (.; .ids as $ids | merge(plan_offer($state; $ids; $catalogue; $o)))
    | .ids as $ids | merge(plan_portal($state; $ids; $catalogue))
    | .ids as $ids | .late as $replaced | merge(plan_retired($state; $ids; $catalogue; $replaced))
    | merge(plan_webhook($state; $catalogue))
  end
