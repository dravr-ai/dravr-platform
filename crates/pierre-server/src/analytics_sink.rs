// ABOUTME: Platform NotifyLayer seams — AnalyticsProvider (PostHog capture) + NotifyEnricher (user_email/emoji)
// ABOUTME: Maps event tier + consent to a hashed distinct_id and PII-stripped properties; enriches every event
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use std::collections::HashMap;
use std::sync::LazyLock;

use dravr_contremaitre::schemas::NOTIFY_EVENTS_YAML;
use dravr_tronc::dates::Timestamp;
use dravr_tronc::notify::{AnalyticsCapture, AnalyticsProvider, NotifyEnricher};
use pierre_core::models::last_day_of;
use pierre_services::admin_mail::console_users_url;
use pierre_services::analytics::{
    hash_id, is_consented, resolve_user_cohort, resolve_user_email, EventTier, PersonCohort,
};
use serde::Deserialize;
use serde_json::{Map, Value};
use tracing::error;

/// The property an event's own `tier` field (the plan it names) reaches
/// `PostHog` under: `tier` itself carries the consent tier.
const PLAN_TIER_PROPERTY: &str = "plan_tier";

/// Field keys never forwarded to `PostHog`: identity, the tracing message body,
/// and the HTTP/OAuth plumbing inherited from the enclosing request span
/// (mirrors tronc's Slack denylist so neither sink leaks request internals —
/// notably a `username` a sign-in span records).
const STRIPPED_KEYS: &[&str] = &[
    "user_id",
    "tenant_id",
    // `user_email` is forwarded only as a PostHog person property ($set) for
    // consented product events — never as a flat event property. `emoji` is a
    // Slack-display field with no analytics meaning.
    "user_email",
    "emoji",
    // The group a coach-access request names, for the admin deciding it
    // (carnet#1072), and the console link the enricher adds: admin notice
    // detail with no analytics meaning.
    "group_name",
    "review_url",
    "message",
    "uri",
    "method",
    "version",
    "host",
    "grant_type",
    "username",
    "route",
    "id",
    "x-request-id",
    // Log-correlation ids the HTTP request span carries onto every event
    // inside a request; one value per request, with no analytics meaning.
    // (A domain `request_id`, a coach-access request's, is kept.)
    "http_request_id",
    "cloud_trace_id",
    // The admin behind an impersonated request: admin identity.
    "impersonator_id",
];

/// Catalogued events kept out of `PostHog` (Slack still carries them).
///
/// Instance start and stop are the deploy and scale-to-zero timeline the
/// deploys room reads; in `PostHog` they were a third of all events, all on
/// the one `service` identity, and answered no product question.
const NOT_MIRRORED_EVENTS: &[&str] = &["server.started", "server.stopping"];

/// `PostHog` property that captures an event without creating or updating a
/// person profile.
const PERSON_PROFILE_PROPERTY: &str = "$process_person_profile";

#[derive(Deserialize)]
struct RawEvent {
    name: String,
    tier: EventTier,
}

#[derive(Deserialize)]
struct RawCatalogue {
    #[serde(default)]
    events: Vec<RawEvent>,
}

/// Event-name → consent tier, parsed once from the embedded notify catalogue.
///
/// A malformed catalogue would already fail `notify_catalogue_test` at CI; if
/// it somehow fails to parse here the map is empty and every event resolves to
/// `None` — the privacy-safe default, where the sink captures nothing.
static EVENT_TIERS: LazyLock<HashMap<String, EventTier>> = LazyLock::new(|| {
    match serde_saphyr::from_str_with_options::<RawCatalogue>(
        NOTIFY_EVENTS_YAML,
        serde_saphyr::options! { with_snippet: false },
    ) {
        Ok(raw) => raw.events.into_iter().map(|e| (e.name, e.tier)).collect(),
        Err(e) => {
            error!(error = %e, "notify-events.yaml failed to parse; PostHog capture disabled");
            HashMap::new()
        }
    }
});

/// Look up the consent tier for a catalogued notify event, or `None` when the
/// event name is not in the catalogue.
#[must_use]
pub fn event_tier(event: &str) -> Option<EventTier> {
    EVENT_TIERS.get(event).copied()
}

/// Resolves `PostHog` capture decisions for the tronc `NotifyLayer`.
///
/// Holds no state: it reads the static tier catalogue and the process-wide
/// analytics consent cache at call time. Registered once at startup via
/// [`pierre_logging::set_analytics_provider`].
#[derive(Debug)]
pub struct PierreAnalyticsProvider;

impl AnalyticsProvider for PierreAnalyticsProvider {
    fn capture_for(
        &self,
        event: &str,
        fields: &HashMap<String, String>,
    ) -> Option<AnalyticsCapture> {
        if NOT_MIRRORED_EVENTS.contains(&event) {
            return None;
        }
        let tier = event_tier(event)?;
        let raw_tenant = fields.get("tenant_id");

        let distinct_id = match tier {
            // Per-user behavioural event: identity is the hashed user, gated on
            // the user's opt-in consent.
            EventTier::Product => {
                let hashed_user = hash_id(fields.get("user_id")?);
                if !is_consented(&hashed_user) {
                    return None;
                }
                hashed_user
            }
            // System event: no personal dimension. Tenant-level id, or a
            // service-wide bucket when no tenant is in scope.
            EventTier::Operational => {
                raw_tenant.map_or_else(|| "service".to_owned(), |tenant| hash_id(tenant))
            }
        };

        let mut properties = build_properties(fields, tier, raw_tenant);

        // Attach the user's email and cohort as PostHog person properties
        // ($set) — the idiomatic way to make a person profile identifiable
        // and segmentable — but only for consented product-tier events.
        // Operational events key on the hashed tenant and are PII-free by
        // design, so they never carry either.
        if tier == EventTier::Product {
            set_person_properties(&mut properties, person_properties(fields, Timestamp::now()));
        }

        Some(AnalyticsCapture {
            distinct_id,
            properties,
        })
    }
}

/// Merge `person` into the `PostHog` person properties under `$set`.
///
/// The reserved `$set` object is created when absent. No-op when `person` is
/// empty, or if `properties` is not a JSON object (it always is, from
/// [`build_properties`]).
///
/// ```
/// use pierre_mcp_server::analytics_sink::set_person_properties;
/// use serde_json::{json, Map, Value};
///
/// let mut props = json!({ "tier": "product" });
/// let mut person = Map::new();
/// person.insert("email".to_owned(), Value::from("jane@acme.com"));
/// set_person_properties(&mut props, person);
/// assert_eq!(props["$set"]["email"], "jane@acme.com");
/// assert_eq!(props["tier"], "product"); // existing properties untouched
///
/// let mut bare = json!({ "tier": "product" });
/// set_person_properties(&mut bare, Map::new());
/// assert_eq!(bare, json!({ "tier": "product" })); // nothing to set, no `$set`
/// ```
pub fn set_person_properties(properties: &mut Value, person: Map<String, Value>) {
    if person.is_empty() {
        return;
    }
    let Value::Object(map) = properties else {
        return;
    };
    let set = map
        .entry("$set")
        .or_insert_with(|| Value::Object(Map::new()));
    if let Value::Object(set_map) = set {
        set_map.extend(person);
    }
}

/// The person properties a product event sets at `now`: the enricher's
/// `user_email` as `email`, and the cohort cached for its `user_id`.
fn person_properties(fields: &HashMap<String, String>, now: Timestamp) -> Map<String, Value> {
    let mut person = Map::new();
    if let Some(email) = fields.get("user_email") {
        person.insert("email".to_owned(), Value::String(email.clone()));
    }
    if let Some(cohort) = fields.get("user_id").and_then(|id| resolve_user_cohort(id)) {
        person.extend(cohort_person_properties(cohort, now));
    }
    person
}

/// The person properties a cohort membership sets at `now` (carnet#2026):
/// `cohort` names it, `cohort_until` is the last day it holds in the
/// cohort's own zone (`null` for no end), and `cohort_active` says whether it
/// holds at `now`. An ended membership keeps its `cohort`, so retention by
/// cohort stays readable after the window closes.
fn cohort_person_properties(cohort: PersonCohort, now: Timestamp) -> Map<String, Value> {
    let until = cohort
        .until_at
        .and_then(|until| last_day_of(until).ok())
        .map_or(Value::Null, |day| Value::String(day.to_string()));
    let mut person = Map::new();
    person.insert(
        "cohort".to_owned(),
        Value::String(cohort.cohort.label().to_owned()),
    );
    person.insert("cohort_until".to_owned(), until);
    person.insert(
        "cohort_active".to_owned(),
        Value::Bool(cohort.is_active_at(now)),
    );
    person
}

/// Build the `PostHog` property bag: every event field except identity, message,
/// and request plumbing, with values coerced to numbers/bools where possible so
/// `latency_ms` and `cost_usd` are aggregatable. A hashed `tenant` dimension is
/// added for product events (operational events already key on the tenant, and
/// are marked personless), plus the `tier` for filtering.
///
/// An event's own `tier` field names a plan (`quota.limit_reached`,
/// `checkout.started`): it is forwarded as `plan_tier` before the consent
/// tier takes the `tier` key, unless the event already carries a
/// `plan_tier`, which wins.
fn build_properties(
    fields: &HashMap<String, String>,
    tier: EventTier,
    raw_tenant: Option<&String>,
) -> Value {
    let mut map = Map::new();
    for (key, value) in fields {
        if STRIPPED_KEYS.contains(&key.as_str()) {
            continue;
        }
        map.insert(key.clone(), coerce(value));
    }
    if let Some(plan) = fields.get("tier") {
        map.entry(PLAN_TIER_PROPERTY.to_owned())
            .or_insert_with(|| Value::String(plan.clone()));
    }
    match tier {
        EventTier::Product => {
            if let Some(tenant) = raw_tenant {
                map.insert("tenant".to_owned(), Value::String(hash_id(tenant)));
            }
        }
        // An operational event keys on a tenant or on `service`, never on a
        // person: captured personless, so neither shows up as a fake user.
        EventTier::Operational => {
            map.insert(PERSON_PROFILE_PROPERTY.to_owned(), Value::Bool(false));
        }
    }
    map.insert(
        "tier".to_owned(),
        Value::String(tier_label(tier).to_owned()),
    );
    Value::Object(map)
}

const fn tier_label(tier: EventTier) -> &'static str {
    match tier {
        EventTier::Product => "product",
        EventTier::Operational => "operational",
    }
}

/// Coerce a stringified tracing field to a JSON number or bool when it parses
/// cleanly, so `PostHog` can aggregate `latency_ms`, `cost_usd`, counts, and `ok`.
fn coerce(value: &str) -> Value {
    if value == "true" {
        return Value::Bool(true);
    }
    if value == "false" {
        return Value::Bool(false);
    }
    if let Ok(i) = value.parse::<i64>() {
        return Value::from(i);
    }
    if let Ok(f) = value.parse::<f64>() {
        if f.is_finite() {
            return Value::from(f);
        }
    }
    Value::String(value.to_owned())
}

/// The notify event whose decision an admin takes in the console's user
/// list; its notice links there.
const CONSOLE_DECIDED_EVENT: &str = "coach_access.requested";

/// Enriches every notify event with host-derived fields for both sinks.
///
/// Injects a `user_email` resolved from the in-process identity cache (so the
/// private monitoring channel shows who, not an opaque UUID), a per-event
/// display `emoji` for the Slack headline, and on a coach-access request the
/// `review_url` of the console queue that decides it.
///
/// Registered once at startup via [`pierre_logging::set_notify_enricher`]. Runs
/// synchronously on the tracing thread, so it only touches in-memory state —
/// never a database. Events with no `user_id` in scope (pure system events) or
/// a user not yet seen on this pod simply carry no `user_email`.
#[derive(Debug)]
pub struct PierreNotifyEnricher {
    /// The console's user list under the deployment's frontend URL; `None`
    /// when the server has none, and the notice then carries no link.
    review_url: Option<String>,
}

impl PierreNotifyEnricher {
    /// An enricher linking the console under `frontend_url`, when the server
    /// has one.
    #[must_use]
    pub fn new(frontend_url: Option<&str>) -> Self {
        Self {
            review_url: frontend_url.map(console_users_url),
        }
    }
}

impl NotifyEnricher for PierreNotifyEnricher {
    fn enrich(&self, event: &str, fields: &mut HashMap<String, String>) {
        // Per-event display emoji for the Slack headline. `or_insert` so a
        // call site that set its own emoji wins.
        fields
            .entry("emoji".to_owned())
            .or_insert_with(|| event_emoji(event).to_owned());

        // Where the admin reading the notice goes to decide it.
        if event == CONSOLE_DECIDED_EVENT {
            if let Some(url) = &self.review_url {
                fields
                    .entry("review_url".to_owned())
                    .or_insert_with(|| url.clone());
            }
        }

        // Sender identity for both sinks — distinguishes a dev laptop from
        // the deployed Cloud Run revision. Named `sender_host` because
        // `host` is the denylisted HTTP Host header inherited from request
        // spans (tronc's FIELD_DENYLIST and STRIPPED_KEYS above both drop it).
        if let Some(host) = pierre_logging::host_identity() {
            fields
                .entry("sender_host".to_owned())
                .or_insert_with(|| host.to_owned());
        }

        // Resolve the user's email from the identity cache. Clone the id first
        // to release the immutable borrow before the insert.
        if let Some(user_id) = fields.get("user_id").cloned() {
            if let Some(email) = resolve_user_email(&user_id) {
                fields.insert("user_email".to_owned(), email);
            }
        }
    }
}

/// Map a notify event to a Slack-headline emoji by its category (the segment
/// before the first `.`). Every event gets an icon; the `🔔` fallback covers
/// categories without a dedicated glyph.
fn event_emoji(event: &str) -> &'static str {
    match event.split('.').next().unwrap_or_default() {
        "user" => "🔑",
        "chat" => "💬",
        "provider" => "📥",
        "embacle" | "llm" => "🤖",
        "coach" => "🏃",
        "coach_access" => "🔐",
        "billing" | "checkout" | "subscription" | "extra_replies" | "plan_step" => "💳",
        "group" => "👥",
        "messaging" => "📨",
        "oauth" => "🔗",
        _ => "🔔",
    }
}

#[cfg(test)]
mod tests {
    use pierre_core::models::{UserCohort, UserCohortGrant};
    use pierre_services::analytics::cache_user_cohorts;
    use serde_json::json;
    use uuid::Uuid;

    use super::*;

    fn at(text: &str) -> Timestamp {
        text.parse().unwrap()
    }

    #[test]
    fn an_alpha_person_carries_its_cohort_last_day_and_activity() {
        // Through 2027-01-31 in Montreal: stored as the start of 02-01 there.
        let alpha = PersonCohort {
            cohort: UserCohort::Alpha,
            until_at: Some(at("2027-02-01T05:00:00Z")),
        };
        let during = cohort_person_properties(alpha, at("2027-01-31T23:00:00Z"));
        assert_eq!(
            Value::Object(during),
            json!({ "cohort": "alpha", "cohort_until": "2027-01-31", "cohort_active": true })
        );
        // After the window, the person keeps the cohort and is no longer active.
        let after = cohort_person_properties(alpha, at("2027-02-01T05:00:00Z"));
        assert_eq!(
            Value::Object(after),
            json!({ "cohort": "alpha", "cohort_until": "2027-01-31", "cohort_active": false })
        );
    }

    #[test]
    fn a_staff_person_has_no_end_and_stays_active() {
        let staff = PersonCohort {
            cohort: UserCohort::Staff,
            until_at: None,
        };
        let props = cohort_person_properties(staff, at("2030-01-01T00:00:00Z"));
        assert_eq!(
            Value::Object(props),
            json!({ "cohort": "staff", "cohort_until": null, "cohort_active": true })
        );
    }

    #[test]
    fn a_product_event_sets_the_email_and_cached_cohort_on_the_person() {
        let user = format!("person-{}", Uuid::new_v4());
        cache_user_cohorts(
            &user,
            &[UserCohortGrant {
                user_id: Uuid::new_v4(),
                cohort: UserCohort::Alpha,
                granted_at: at("2026-12-01T00:00:00Z"),
                until_at: Some(at("2027-02-01T05:00:00Z")),
                granted_by: None,
                note: None,
            }],
        );
        // The enricher has put the email on the event by the time it is captured.
        let fields = HashMap::from([
            ("user_id".to_owned(), user),
            ("user_email".to_owned(), "frank@acme.com".to_owned()),
        ]);
        let person = person_properties(&fields, at("2027-01-15T12:00:00Z"));
        assert_eq!(
            Value::Object(person),
            json!({
                "email": "frank@acme.com",
                "cohort": "alpha",
                "cohort_until": "2027-01-31",
                "cohort_active": true
            })
        );

        // A user in no cohort sets only the email.
        let other = HashMap::from([
            ("user_id".to_owned(), format!("person-{}", Uuid::new_v4())),
            ("user_email".to_owned(), "gina@acme.com".to_owned()),
        ]);
        assert_eq!(
            Value::Object(person_properties(&other, at("2027-01-15T12:00:00Z"))),
            json!({ "email": "gina@acme.com" })
        );
    }
}
