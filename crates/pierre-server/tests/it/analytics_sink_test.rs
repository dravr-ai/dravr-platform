// ABOUTME: Tests the platform AnalyticsProvider — tier lookup, distinct_id strategy, PII stripping
// ABOUTME: Operational events capture consent-free at tenant level; product events gate on consent
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use dravr_contremaitre::schemas::NOTIFY_EVENTS_YAML;
use dravr_tronc::dates::Timestamp;
use dravr_tronc::notify::{AnalyticsProvider, NotifyEnricher};
use pierre_core::models::{UserCohort, UserCohortGrant};
use pierre_mcp_server::analytics_sink::{
    event_tier, set_person_properties, PierreAnalyticsProvider, PierreNotifyEnricher,
};
use pierre_services::analytics::{
    cache_user_cohorts, cache_user_email, hash_id, resolve_user_cohort, EventTier, PersonCohort,
};
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use uuid::Uuid;

fn fields(pairs: &[(&str, &str)]) -> HashMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect()
}

#[test]
fn event_tier_resolves_catalogue_entries() {
    assert_eq!(event_tier("user.login"), Some(EventTier::Product));
    assert_eq!(
        event_tier("embacle.call_completed"),
        Some(EventTier::Operational)
    );
    assert_eq!(event_tier("provider.connected"), Some(EventTier::Product));
    assert_eq!(event_tier("not.a.real.event"), None);
}

#[test]
fn operational_event_captures_without_consent_at_tenant_level() {
    let provider = PierreAnalyticsProvider;
    let f = fields(&[
        ("user_id", "user-123"),
        ("tenant_id", "tenant-abc"),
        ("model", "claude-opus"),
        ("latency_ms", "1500"),
        ("ok", "true"),
        ("uri", "/chat"),
    ]);
    let capture = provider
        .capture_for("embacle.call_completed", &f)
        .expect("operational event captures");

    // distinct_id is the hashed tenant, never the raw value.
    assert_ne!(capture.distinct_id, "tenant-abc");
    assert_ne!(capture.distinct_id, "");

    let props = capture.properties.as_object().expect("object properties");
    // Identity + request plumbing stripped; no user dimension on operational.
    assert!(!props.contains_key("user_id"));
    assert!(!props.contains_key("tenant_id"));
    assert!(!props.contains_key("uri"));
    // Event-specific fields kept and coerced for aggregation.
    assert_eq!(
        props.get("model").and_then(Value::as_str),
        Some("claude-opus")
    );
    assert_eq!(props.get("latency_ms").and_then(Value::as_i64), Some(1500));
    assert_eq!(props.get("ok").and_then(Value::as_bool), Some(true));
    assert_eq!(
        props.get("tier").and_then(Value::as_str),
        Some("operational")
    );
}

#[test]
fn operational_event_without_tenant_uses_service_bucket() {
    let provider = PierreAnalyticsProvider;
    let f = fields(&[("remaining", "42")]);
    let capture = provider
        .capture_for("llm.rate_limit_low", &f)
        .expect("operational event captures");
    assert_eq!(capture.distinct_id, "service");
}

#[test]
fn product_event_skips_without_consent() {
    // The default process tracker is the noop (analytics-posthog disabled /
    // uninitialised in tests), so is_consented() is always false → product
    // events are dropped. Proves the opt-in gate holds.
    let provider = PierreAnalyticsProvider;
    let f = fields(&[("user_id", "user-123"), ("tenant_id", "tenant-abc")]);
    assert!(provider.capture_for("user.login", &f).is_none());
}

#[test]
fn uncatalogued_event_is_skipped() {
    let provider = PierreAnalyticsProvider;
    let f = fields(&[("user_id", "user-123")]);
    assert!(provider.capture_for("bogus.event", &f).is_none());
}

#[test]
fn enricher_injects_emoji_and_cached_email() {
    // Unique user id keeps the process-wide identity cache test-isolated.
    cache_user_email("enrich-user-1", "alice@acme.com");
    let mut f = fields(&[("user_id", "enrich-user-1"), ("persona", "casual")]);
    PierreNotifyEnricher::new(None).enrich("chat.question_asked", &mut f);
    assert_eq!(
        f.get("user_email").map(String::as_str),
        Some("alice@acme.com")
    );
    assert_eq!(f.get("emoji").map(String::as_str), Some("💬"));
    // Pre-existing fields are preserved.
    assert_eq!(f.get("persona").map(String::as_str), Some("casual"));
}

#[test]
fn enricher_emoji_by_category_with_fallback() {
    let cases = [
        ("user.login", "🔑"),
        ("provider.fetch_started", "📥"),
        ("embacle.call_completed", "🤖"),
        ("billing.checkout_completed", "💳"),
        ("extra_replies.cap_reached", "💳"),
        ("plan_step.chosen", "💳"),
        ("coach.first_post", "🏃"),
        ("coach_access.requested", "🔐"),
        ("coach_access.granted", "🔐"),
        ("something.uncatalogued", "🔔"),
    ];
    for (event, emoji) in cases {
        let mut f = HashMap::new();
        PierreNotifyEnricher::new(None).enrich(event, &mut f);
        assert_eq!(
            f.get("emoji").map(String::as_str),
            Some(emoji),
            "event {event}"
        );
    }
}

#[test]
fn enricher_no_email_when_user_uncached() {
    let mut f = fields(&[("user_id", "never-cached-xyz")]);
    PierreNotifyEnricher::new(None).enrich("user.login", &mut f);
    assert!(!f.contains_key("user_email"));
    // Emoji is still attached regardless of cache state.
    assert_eq!(f.get("emoji").map(String::as_str), Some("🔑"));
}

#[test]
fn enricher_no_email_without_user_id() {
    let mut f = fields(&[("provider", "strava")]);
    PierreNotifyEnricher::new(None).enrich("provider.fetch_started", &mut f);
    assert!(!f.contains_key("user_email"));
}

#[test]
fn enricher_injects_sender_host_without_clobbering_explicit_value() {
    // host_identity() resolves K_REVISION or the machine hostname; either
    // way a test process always has one.
    let resolved = pierre_logging::host_identity().expect("host identity resolves on test hosts");
    assert_ne!(resolved, "");

    let mut f = HashMap::new();
    PierreNotifyEnricher::new(None).enrich("provider.fetch_started", &mut f);
    assert_eq!(f.get("sender_host").map(String::as_str), Some(resolved));

    // A call site that set its own sender_host wins (entry().or_insert).
    let mut preset = fields(&[("sender_host", "explicit-sender")]);
    PierreNotifyEnricher::new(None).enrich("provider.fetch_started", &mut preset);
    assert_eq!(
        preset.get("sender_host").map(String::as_str),
        Some("explicit-sender")
    );
}

#[test]
fn sender_host_survives_posthog_property_stripping() {
    // `host` is denylisted as HTTP-header noise; `sender_host` must not be.
    let provider = PierreAnalyticsProvider;
    let f = fields(&[
        ("tenant_id", "tenant-1"),
        ("sender_host", "dev-laptop.local"),
        ("host", "api.dravr.ai"),
    ]);
    let capture = provider
        .capture_for("provider.fetch_started", &f)
        .expect("operational event captures");
    assert_eq!(capture.properties["sender_host"], "dev-laptop.local");
    assert!(capture.properties.get("host").is_none());
}

#[test]
fn enricher_keeps_call_site_emoji() {
    let mut f = fields(&[("emoji", "🎯")]);
    PierreNotifyEnricher::new(None).enrich("user.login", &mut f);
    // or_insert: a call-site-provided emoji is not overwritten.
    assert_eq!(f.get("emoji").map(String::as_str), Some("🎯"));
}

#[test]
fn operational_event_strips_email_and_emoji() {
    // Even when the enricher has attached email/emoji, an operational event
    // (hashed-tenant distinct_id, PII-free) forwards neither to PostHog.
    let provider = PierreAnalyticsProvider;
    let f = fields(&[
        ("user_id", "user-789"),
        ("tenant_id", "tenant-xyz"),
        ("provider", "sciotte"),
        ("trigger", "user_initiated"),
        ("user_email", "bob@acme.com"),
        ("emoji", "📥"),
    ]);
    let capture = provider
        .capture_for("provider.fetch_started", &f)
        .expect("operational event captures");
    let props = capture.properties.as_object().expect("object properties");
    assert!(!props.contains_key("user_email"));
    assert!(!props.contains_key("emoji"));
    assert!(!props.contains_key("$set"));
    // distinct_id is the hashed tenant, never the user.
    assert_ne!(capture.distinct_id, "user-789");
}

#[test]
fn product_event_with_email_still_gated_by_consent() {
    // Email present, but without consent (noop tracker in tests) the product
    // event is dropped before any $set promotion — the opt-in gate holds.
    let provider = PierreAnalyticsProvider;
    let f = fields(&[
        ("user_id", "user-123"),
        ("tenant_id", "tenant-abc"),
        ("user_email", "carol@acme.com"),
    ]);
    assert!(provider.capture_for("user.login", &f).is_none());
}

#[test]
fn a_coach_access_request_links_the_console_queue() {
    // A trailing slash on the frontend URL does not double the separator.
    let enricher = PierreNotifyEnricher::new(Some("https://app.dravr.ai/"));
    let mut requested = fields(&[("request_id", "req-1")]);
    enricher.enrich("coach_access.requested", &mut requested);
    assert_eq!(
        requested.get("review_url").map(String::as_str),
        Some("https://app.dravr.ai/#users")
    );

    // The decision is already taken: its notice has nothing to review.
    for event in ["coach_access.granted", "user.login"] {
        let mut f = HashMap::new();
        enricher.enrich(event, &mut f);
        assert!(!f.contains_key("review_url"), "event {event}");
    }
}

#[test]
fn a_server_without_a_frontend_url_links_nothing() {
    let mut f = fields(&[("request_id", "req-1")]);
    PierreNotifyEnricher::new(None).enrich("coach_access.requested", &mut f);
    assert!(!f.contains_key("review_url"));
}

#[test]
fn a_coach_access_request_keeps_who_where_and_the_link_off_posthog() {
    // Who asked, the group's name and the console link are for the
    // admin reading the notice; how the request came and the
    // request's id still reach PostHog.
    let provider = PierreAnalyticsProvider;
    let f = fields(&[
        ("user_id", "user-321"),
        ("request_id", "req-1"),
        ("origin", "intervals_icu_roster"),
        ("coached_active_athletes", "3"),
        ("user_email", "dana@acme.com"),
        ("group_name", "Tuesday Rides"),
        ("review_url", "https://app.dravr.ai/#users"),
    ]);
    let capture = provider
        .capture_for("coach_access.requested", &f)
        .expect("operational event captures");
    let props = capture.properties.as_object().expect("object properties");
    for key in ["user_id", "user_email", "group_name", "review_url"] {
        assert!(!props.contains_key(key), "{key} must stay off PostHog");
    }
    assert_eq!(
        props.get("origin").and_then(Value::as_str),
        Some("intervals_icu_roster")
    );
    assert_eq!(
        props.get("coached_active_athletes").and_then(Value::as_i64),
        Some(3)
    );
    assert_eq!(
        props.get("request_id").and_then(Value::as_str),
        Some("req-1")
    );
}

#[test]
fn operational_event_is_captured_personless() {
    let provider = PierreAnalyticsProvider;
    let f = fields(&[("tenant_id", "tenant-abc"), ("model", "m")]);
    let capture = provider
        .capture_for("embacle.call_completed", &f)
        .expect("operational event captures");
    assert_eq!(
        capture.properties["$process_person_profile"],
        Value::Bool(false)
    );
}

#[test]
fn instance_lifecycle_events_stay_out_of_posthog() {
    let provider = PierreAnalyticsProvider;
    for event in ["server.started", "server.stopping"] {
        assert!(event_tier(event).is_some(), "{event} is catalogued");
        assert!(
            provider.capture_for(event, &fields(&[])).is_none(),
            "{event}"
        );
    }
}

#[test]
fn signup_keyed_on_its_tenant_not_the_service_bucket() {
    let provider = PierreAnalyticsProvider;
    let f = fields(&[
        ("user_id", "user-1"),
        ("tenant_id", "tenant-1"),
        ("source", "web"),
        ("utm_source", "newsletter"),
    ]);
    let capture = provider
        .capture_for("user.signed_up", &f)
        .expect("signup is operational and captures");
    assert_eq!(
        capture.distinct_id,
        hash_id("tenant-1"),
        "sign-up must key on its hashed personal tenant"
    );
    // Operational tier: never the user's hash, as identity or as a property.
    let user_hash = hash_id("user-1");
    let props = capture.properties.as_object().expect("object properties");
    assert!(
        !props
            .values()
            .any(|value| value.as_str() == Some(user_hash.as_str())),
        "an operational event must not carry the user's hash: {props:?}"
    );
    assert!(!props.contains_key("user_id"));
    assert_eq!(capture.properties["utm_source"], "newsletter");
}

#[test]
fn signup_carries_the_dravr_ai_button_and_every_utm_tag() {
    let provider = PierreAnalyticsProvider;
    let tags = [
        ("ref", "dravr.ai"),
        ("placement", "hero"),
        ("lang", "fr"),
        ("utm_source", "newsletter"),
        ("utm_medium", "email"),
        ("utm_campaign", "fall-2026"),
        ("utm_term", "cycling-coach"),
        ("utm_content", "footer"),
    ];
    let mut f = fields(&[("tenant_id", "tenant-1"), ("source", "web")]);
    f.extend(fields(&tags));
    let capture = provider
        .capture_for("user.signed_up", &f)
        .expect("signup is operational and captures");
    for (field, value) in tags {
        assert_eq!(
            capture.properties[field], value,
            "user.signed_up must carry `{field}` to PostHog"
        );
    }
}

#[test]
fn request_correlation_ids_are_not_forwarded() {
    let provider = PierreAnalyticsProvider;
    let f = fields(&[
        ("tenant_id", "tenant-abc"),
        ("http_request_id", "http-1"),
        ("cloud_trace_id", "4bf92f3577b34da6a3ce929d0e0e4736"),
        ("impersonator_id", "admin-1"),
    ]);
    let capture = provider
        .capture_for("embacle.call_completed", &f)
        .expect("operational event captures");
    let props = capture.properties.as_object().expect("object properties");
    for key in ["http_request_id", "cloud_trace_id", "impersonator_id"] {
        assert!(!props.contains_key(key), "{key} must be stripped");
    }
}

fn at(text: &str) -> Timestamp {
    text.parse().unwrap()
}

fn membership(cohort: UserCohort, until_at: Option<Timestamp>) -> UserCohortGrant {
    UserCohortGrant {
        user_id: Uuid::new_v4(),
        cohort,
        granted_at: at("2026-12-01T00:00:00Z"),
        until_at,
        granted_by: None,
        note: None,
    }
}

#[test]
fn person_properties_merge_into_an_existing_set() {
    let mut props = json!({ "tier": "product", "$set": { "email": "erin@acme.com" } });
    let mut person = Map::new();
    person.insert("cohort".to_owned(), Value::from("staff"));
    set_person_properties(&mut props, person);
    assert_eq!(props["$set"]["email"], "erin@acme.com");
    assert_eq!(props["$set"]["cohort"], "staff");
    assert_eq!(props["tier"], "product");

    let mut bare = json!({ "tier": "product" });
    set_person_properties(&mut bare, Map::new());
    assert_eq!(bare, json!({ "tier": "product" }));
}

#[test]
fn the_cohort_cache_prefers_alpha_and_drops_an_account_in_none() {
    // Unique user id keeps the process-wide cohort cache test-isolated.
    let user = format!("cohort-user-{}", Uuid::new_v4());
    let until = at("2027-02-01T05:00:00Z");
    cache_user_cohorts(
        &user,
        &[
            membership(UserCohort::Staff, None),
            membership(UserCohort::Alpha, Some(until)),
        ],
    );
    assert_eq!(
        resolve_user_cohort(&user),
        Some(PersonCohort {
            cohort: UserCohort::Alpha,
            until_at: Some(until),
        }),
        "an alpha tester who is also staff reads as alpha"
    );

    cache_user_cohorts(&user, &[]);
    assert_eq!(resolve_user_cohort(&user), None);
}

#[test]
fn an_operational_event_never_carries_the_cohort() {
    let user = format!("cohort-ops-{}", Uuid::new_v4());
    cache_user_cohorts(&user, &[membership(UserCohort::Alpha, None)]);
    let provider = PierreAnalyticsProvider;
    let f = fields(&[("user_id", user.as_str()), ("tenant_id", "tenant-xyz")]);
    let capture = provider
        .capture_for("provider.fetch_started", &f)
        .expect("operational event captures");
    let props = capture.properties.as_object().expect("object properties");
    assert!(!props.contains_key("$set"), "{props:?}");
    assert!(!props.contains_key("cohort"), "{props:?}");
}

#[test]
fn a_product_event_with_a_cohort_is_still_gated_by_consent() {
    let user = format!("cohort-consent-{}", Uuid::new_v4());
    cache_user_cohorts(&user, &[membership(UserCohort::Alpha, None)]);
    let provider = PierreAnalyticsProvider;
    let f = fields(&[("user_id", user.as_str()), ("tenant_id", "tenant-abc")]);
    assert!(provider.capture_for("user.login", &f).is_none());
}

#[test]
fn an_events_own_tier_reaches_posthog_as_plan_tier() {
    let provider = PierreAnalyticsProvider;
    let f = fields(&[
        ("tenant_id", "tenant-abc"),
        ("limit_type", "monthly_replies"),
        ("tier", "athlete_plus"),
    ]);
    let capture = provider
        .capture_for("quota.limit_reached", &f)
        .expect("operational event captures");
    assert_eq!(
        capture.properties["plan_tier"], "athlete_plus",
        "bug: the plan an event names is lost under the consent tier: {}",
        capture.properties
    );
    assert_eq!(
        capture.properties["tier"], "operational",
        "bug: the consent tier no longer reaches PostHog under `tier`"
    );

    // A call site that names `plan_tier` itself wins over its `tier`.
    let both = fields(&[
        ("tenant_id", "tenant-abc"),
        ("tier", "starter"),
        ("plan_tier", "professional"),
    ]);
    let capture = provider
        .capture_for("quota.limit_reached", &both)
        .expect("operational event captures");
    assert_eq!(
        capture.properties["plan_tier"], "professional",
        "bug: an event's own `tier` overwrote the `plan_tier` it named: {}",
        capture.properties
    );

    // An event with no `tier` of its own names no plan.
    let none = fields(&[("tenant_id", "tenant-abc"), ("model", "m")]);
    let capture = provider
        .capture_for("embacle.call_completed", &none)
        .expect("operational event captures");
    assert!(
        capture.properties.get("plan_tier").is_none(),
        "bug: a plan was made up for an event that names none: {}",
        capture.properties
    );
}

#[derive(Debug, serde::Deserialize)]
struct CataloguedEvent {
    name: String,
}

#[derive(Debug, serde::Deserialize)]
struct Catalogue {
    events: Vec<CataloguedEvent>,
}

/// Billing and allowance events reach `PostHog` for every account, with no
/// consent asked (decision of 2026-12-06, carnet#1062).
#[test]
fn every_billing_event_is_operational() {
    const PREFIXES: [&str; 5] = [
        "checkout.",
        "extra_replies.",
        "plan_step.",
        "quota.",
        "reply_pool.",
    ];
    const NAMED: [&str; 2] = ["tier_changed", "user.approved"];
    let catalogue: Catalogue =
        serde_saphyr::from_str(NOTIFY_EVENTS_YAML).expect("the notify catalogue parses");
    for prefix in PREFIXES {
        let billing: Vec<&str> = catalogue
            .events
            .iter()
            .map(|event| event.name.as_str())
            .filter(|name| name.starts_with(prefix))
            .collect();
        assert!(
            !billing.is_empty(),
            "bug: the catalogue holds no `{prefix}*` event"
        );
        for name in billing {
            assert_eq!(
                event_tier(name),
                Some(EventTier::Operational),
                "bug: the billing event {name} is consent-gated"
            );
        }
    }
    for name in NAMED {
        assert_eq!(
            event_tier(name),
            Some(EventTier::Operational),
            "bug: the billing event {name} is consent-gated or not catalogued"
        );
    }
    let opened = fields(&[("tenant_id", "tenant-abc"), ("carrier", "extras")]);
    assert!(
        PierreAnalyticsProvider
            .capture_for("extra_replies.opened", &opened)
            .is_some(),
        "bug: an extra replies event never reaches PostHog"
    );
}
