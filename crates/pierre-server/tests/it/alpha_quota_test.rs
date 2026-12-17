// ABOUTME: The cohort lift of the reply caps — alpha under the fair-use ceiling, staff with none (carnet#2026)
// ABOUTME: Driven through check_quotas: an ended or over-ceiling alpha is refused; staff passes every cap

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! An active `alpha` membership lifts the reply and message caps while the
//! account's seat has paid less than `fair_use.monthly_cost_ceiling_usd` this
//! UTC month, and never lifts the token caps or the tool-call ladder. An
//! active `staff` membership lifts every cap, with no ceiling: the one way an
//! account is exempted from every check.
//!
//! Every case sits at the Starter `daily_messages` hard limit (50 with a 1.5x
//! burst, so 75), the value the tier alone refuses at, and asserts by value
//! which counter refused. End dates are fixed far in the future or the past,
//! so no assertion depends on today's date.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use async_trait::async_trait;
use dravr_tronc::dates::Timestamp;
use pierre_config::cohorts::FAIR_USE_CEILING_KEY;
use pierre_core::errors::{AppError, AppResult, ErrorCode};
use pierre_core::models::usage::InsertLlmUsage;
use pierre_core::models::{
    ConversationTurnId, TenantId, TurnOrigin, UsageAttribution, UserCohort, UserCohortGrant,
    STARTER,
};
use pierre_database::RepositoryRegistry;
use pierre_runtime_context::{default_admin_config, AdminConfigLookup, ConfigLookupScope};
use pierre_services::quota_policy::{check_quotas, PreChatScope, QuotaPolicyInputs, QuotaSurface};
use pierre_services::usage_counter::{LimitCheckResult, UsageCounterService};
use pierre_test_support::db::create_test_db;
use pierre_test_support::server::create_test_user;
use serde_json::{json, Value};
use uuid::Uuid;

/// The Starter `daily_messages` count the tier alone refuses at: 50 with the
/// 1.5x burst.
const STARTER_DAILY_MESSAGE_HARD_LIMIT: i64 = 75;

/// An end no run of this suite reaches.
const FAR_FUTURE: &str = "2099-01-01T00:00:00Z";

/// An end every run of this suite is past.
const FAR_PAST: &str = "2020-01-01T00:00:00Z";

fn at(text: &str) -> Timestamp {
    text.parse().unwrap()
}

/// A Starter athlete with a tenant to count against.
async fn athlete(repos: &RepositoryRegistry) -> (Uuid, TenantId) {
    let user = create_test_user(&format!("{}@alpha-quota.test", Uuid::new_v4()), None);
    let user_id = repos.users.create(&user).await.unwrap();
    (user_id, TenantId::generate())
}

/// Put `user_id` in `cohort` until `until_at` (`None` for no end).
async fn join(
    repos: &RepositoryRegistry,
    user_id: Uuid,
    cohort: UserCohort,
    until_at: Option<Timestamp>,
) {
    repos
        .user_cohorts
        .upsert(&UserCohortGrant {
            user_id,
            cohort,
            granted_at: at("2026-12-01T00:00:00Z"),
            until_at,
            granted_by: None,
            note: None,
        })
        .await
        .unwrap();
}

/// Set `counter` to `count` for this athlete.
async fn spend_counter(
    repos: &RepositoryRegistry,
    tenant_id: TenantId,
    user_id: Uuid,
    counter: &str,
    count: i64,
) {
    UsageCounterService::new(repos.usage_counters.as_ref(), default_admin_config())
        .increment(&tenant_id.to_string(), &user_id.to_string(), counter, count)
        .await
        .unwrap();
}

/// Record one LLM call `payer` asked for now, costing `cost_usd`, on the
/// platform's key unless `byo_key`.
async fn record_cost(
    repos: &RepositoryRegistry,
    tenant_id: TenantId,
    payer: Uuid,
    cost_usd: f64,
    byo_key: bool,
) {
    let tenant = tenant_id.to_string();
    let user = payer.to_string();
    repos
        .llm_usage
        .insert_llm_usage(&InsertLlmUsage {
            tenant_id: &tenant,
            user_id: &user,
            conversation_id: None,
            turn_id: ConversationTurnId::from_uuid(Uuid::new_v4()),
            provider: "gemini",
            model: "gemini-2.5-flash",
            prompt_tokens: 100,
            completion_tokens: 40,
            total_tokens: 140,
            cached_tokens: 0,
            cached_write_tokens: 0,
            cached_write_1h_tokens: 0,
            reasoning_tokens: 0,
            call_type: "chat",
            tool_calls_count: 0,
            tools_called: "[]",
            execution_time_ms: Some(100),
            cost_usd,
            call_sequence: Some(1),
            attribution: UsageAttribution::for_turn(TurnOrigin::Athlete, Some(payer), byo_key),
        })
        .await
        .unwrap();
}

/// A chat turn with no conversation or agent to scope by.
fn chat_turn() -> QuotaSurface<'static> {
    QuotaSurface::ChatTurn(PreChatScope::default())
}

/// The counter a refusal names.
fn refused_on(outcome: AppResult<Option<LimitCheckResult>>) -> String {
    let error = outcome.expect_err("the request is refused");
    assert_eq!(error.code, ErrorCode::QuotaExceeded, "{error:?}");
    let details = error
        .details
        .as_deref()
        .expect("quota errors carry details");
    details["limit_type"].as_str().unwrap().to_owned()
}

/// Admin configuration that pins the fair-use ceiling and knows nothing else,
/// so every cap keeps its tier default.
struct PinnedCeiling(f64);

#[async_trait]
impl AdminConfigLookup for PinnedCeiling {
    async fn get_value(
        &self,
        key: &str,
        _scope: ConfigLookupScope<'_>,
    ) -> AppResult<Option<Value>> {
        Ok((key == FAIR_USE_CEILING_KEY).then(|| json!(self.0)))
    }

    async fn get_override_value(
        &self,
        _key: &str,
        _scope: ConfigLookupScope<'_>,
    ) -> AppResult<Option<Value>> {
        Ok(None)
    }
}

/// Admin configuration whose read of the fair-use ceiling fails and that
/// knows nothing else, so every cap keeps its tier default.
struct UnreadableCeiling;

#[async_trait]
impl AdminConfigLookup for UnreadableCeiling {
    async fn get_value(
        &self,
        key: &str,
        _scope: ConfigLookupScope<'_>,
    ) -> AppResult<Option<Value>> {
        if key == FAIR_USE_CEILING_KEY {
            return Err(AppError::internal("catalogue unreachable"));
        }
        Ok(None)
    }

    async fn get_override_value(
        &self,
        _key: &str,
        _scope: ConfigLookupScope<'_>,
    ) -> AppResult<Option<Value>> {
        Ok(None)
    }
}

#[tokio::test]
async fn a_starter_with_no_cohort_is_refused_at_the_daily_message_limit() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let inputs = QuotaPolicyInputs {
        repos,
        admin_config: None,
    };
    let (user_id, tenant_id) = athlete(repos).await;
    spend_counter(
        repos,
        tenant_id,
        user_id,
        "daily_messages",
        STARTER_DAILY_MESSAGE_HARD_LIMIT,
    )
    .await;

    assert_eq!(
        refused_on(check_quotas(&inputs, tenant_id, user_id, &chat_turn()).await),
        "daily_messages",
        "the baseline every cohort case is measured against"
    );
}

#[tokio::test]
async fn an_alpha_member_at_the_daily_message_limit_is_not_refused_before_the_end() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let inputs = QuotaPolicyInputs {
        repos,
        admin_config: None,
    };
    let (user_id, tenant_id) = athlete(repos).await;
    join(repos, user_id, UserCohort::Alpha, Some(at(FAR_FUTURE))).await;
    spend_counter(
        repos,
        tenant_id,
        user_id,
        "daily_messages",
        STARTER_DAILY_MESSAGE_HARD_LIMIT,
    )
    .await;
    record_cost(repos, tenant_id, user_id, 12.5, false).await;

    let outcome = check_quotas(&inputs, tenant_id, user_id, &chat_turn()).await;
    assert!(
        outcome.is_ok(),
        "US$12.50 this month is under the US$30 default ceiling: {outcome:?}"
    );
    let outcome = check_quotas(&inputs, tenant_id, user_id, &QuotaSurface::McpToolCall).await;
    assert!(
        outcome.is_ok(),
        "the lift holds on the /mcp door too: {outcome:?}"
    );
}

#[tokio::test]
async fn an_alpha_member_past_the_end_is_refused_at_the_daily_message_limit() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let inputs = QuotaPolicyInputs {
        repos,
        admin_config: None,
    };
    let (user_id, tenant_id) = athlete(repos).await;
    join(repos, user_id, UserCohort::Alpha, Some(at(FAR_PAST))).await;
    spend_counter(
        repos,
        tenant_id,
        user_id,
        "daily_messages",
        STARTER_DAILY_MESSAGE_HARD_LIMIT,
    )
    .await;

    assert_eq!(
        refused_on(check_quotas(&inputs, tenant_id, user_id, &chat_turn()).await),
        "daily_messages",
        "an ended membership lifts nothing"
    );
}

#[tokio::test]
async fn an_alpha_member_above_the_ceiling_is_refused_at_the_daily_message_limit() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let inputs = QuotaPolicyInputs {
        repos,
        admin_config: None,
    };
    let (user_id, tenant_id) = athlete(repos).await;
    join(repos, user_id, UserCohort::Alpha, Some(at(FAR_FUTURE))).await;
    spend_counter(
        repos,
        tenant_id,
        user_id,
        "daily_messages",
        STARTER_DAILY_MESSAGE_HARD_LIMIT,
    )
    .await;
    record_cost(repos, tenant_id, user_id, 20.0, false).await;
    record_cost(repos, tenant_id, user_id, 9.5, false).await;

    let outcome = check_quotas(&inputs, tenant_id, user_id, &chat_turn()).await;
    assert!(
        outcome.is_ok(),
        "bug: US$29.50 this month is under the US$30 default ceiling: {outcome:?}"
    );

    record_cost(repos, tenant_id, user_id, 0.5, false).await;
    assert_eq!(
        refused_on(check_quotas(&inputs, tenant_id, user_id, &chat_turn()).await),
        "daily_messages",
        "US$30 this month reaches the US$30 ceiling, so the tier caps apply again"
    );
}

#[tokio::test]
async fn the_ceiling_comes_from_admin_config() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let (user_id, tenant_id) = athlete(repos).await;
    join(repos, user_id, UserCohort::Alpha, Some(at(FAR_FUTURE))).await;
    spend_counter(
        repos,
        tenant_id,
        user_id,
        "daily_messages",
        STARTER_DAILY_MESSAGE_HARD_LIMIT,
    )
    .await;
    record_cost(repos, tenant_id, user_id, 6.0, false).await;

    let lowered = PinnedCeiling(5.0);
    let inputs = QuotaPolicyInputs {
        repos,
        admin_config: Some(&lowered),
    };
    assert_eq!(
        refused_on(check_quotas(&inputs, tenant_id, user_id, &chat_turn()).await),
        "daily_messages",
        "US$6 is over a US$5 ceiling an admin set"
    );

    let raised = PinnedCeiling(50.0);
    let inputs = QuotaPolicyInputs {
        repos,
        admin_config: Some(&raised),
    };
    let outcome = check_quotas(&inputs, tenant_id, user_id, &chat_turn()).await;
    assert!(outcome.is_ok(), "US$6 is under US$50: {outcome:?}");
}

#[tokio::test]
async fn an_unreadable_ceiling_falls_back_to_the_default_not_to_a_refusal() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let (user_id, tenant_id) = athlete(repos).await;
    join(repos, user_id, UserCohort::Alpha, Some(at(FAR_FUTURE))).await;
    spend_counter(
        repos,
        tenant_id,
        user_id,
        "daily_messages",
        STARTER_DAILY_MESSAGE_HARD_LIMIT,
    )
    .await;
    record_cost(repos, tenant_id, user_id, 6.0, false).await;

    let inputs = QuotaPolicyInputs {
        repos,
        admin_config: Some(&UnreadableCeiling),
    };
    let outcome = check_quotas(&inputs, tenant_id, user_id, &chat_turn()).await;
    assert!(
        outcome.is_ok(),
        "US$6 is under the US$30 default the failed read falls back to: {outcome:?}"
    );
}

#[tokio::test]
async fn calls_on_the_athletes_own_key_and_calls_another_seat_pays_do_not_count() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let inputs = QuotaPolicyInputs {
        repos,
        admin_config: None,
    };
    let (user_id, tenant_id) = athlete(repos).await;
    join(repos, user_id, UserCohort::Alpha, Some(at(FAR_FUTURE))).await;
    spend_counter(
        repos,
        tenant_id,
        user_id,
        "daily_messages",
        STARTER_DAILY_MESSAGE_HARD_LIMIT,
    )
    .await;
    record_cost(repos, tenant_id, user_id, 40.0, true).await;
    record_cost(repos, tenant_id, Uuid::new_v4(), 40.0, false).await;

    let outcome = check_quotas(&inputs, tenant_id, user_id, &chat_turn()).await;
    assert!(
        outcome.is_ok(),
        "the platform paid nothing for this seat this month: {outcome:?}"
    );
}

#[tokio::test]
async fn a_staff_member_is_not_refused_at_the_daily_message_limit_whatever_the_cost() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let inputs = QuotaPolicyInputs {
        repos,
        admin_config: None,
    };
    let (user_id, tenant_id) = athlete(repos).await;
    join(repos, user_id, UserCohort::Staff, None).await;
    spend_counter(
        repos,
        tenant_id,
        user_id,
        "daily_messages",
        STARTER_DAILY_MESSAGE_HARD_LIMIT,
    )
    .await;
    record_cost(repos, tenant_id, user_id, 500.0, false).await;

    let outcome = check_quotas(&inputs, tenant_id, user_id, &chat_turn()).await;
    assert!(
        outcome.is_ok(),
        "staff has no fair-use ceiling and no end: {outcome:?}"
    );
}

#[tokio::test]
async fn a_staff_member_past_an_end_an_admin_set_is_refused() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let inputs = QuotaPolicyInputs {
        repos,
        admin_config: None,
    };
    let (user_id, tenant_id) = athlete(repos).await;
    join(repos, user_id, UserCohort::Staff, Some(at(FAR_PAST))).await;
    spend_counter(
        repos,
        tenant_id,
        user_id,
        "daily_messages",
        STARTER_DAILY_MESSAGE_HARD_LIMIT,
    )
    .await;

    assert_eq!(
        refused_on(check_quotas(&inputs, tenant_id, user_id, &chat_turn()).await),
        "daily_messages",
        "an ended staff membership lifts nothing"
    );
}

#[tokio::test]
async fn alpha_never_lifts_the_token_caps() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let inputs = QuotaPolicyInputs {
        repos,
        admin_config: None,
    };
    let (user_id, tenant_id) = athlete(repos).await;
    join(repos, user_id, UserCohort::Alpha, Some(at(FAR_FUTURE))).await;
    spend_counter(
        repos,
        tenant_id,
        user_id,
        "weekly_tokens",
        STARTER.weekly_tokens,
    )
    .await;

    assert_eq!(
        refused_on(check_quotas(&inputs, tenant_id, user_id, &chat_turn()).await),
        "weekly_tokens",
        "the weekly token budget still applies to alpha"
    );
}

#[tokio::test]
async fn alpha_never_lifts_the_tool_call_cap() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let inputs = QuotaPolicyInputs {
        repos,
        admin_config: None,
    };
    let (user_id, tenant_id) = athlete(repos).await;
    join(repos, user_id, UserCohort::Alpha, Some(at(FAR_FUTURE))).await;
    // The free plan's cap is lifted with the replies; the paid tiers' 2000 a
    // day, with a 1.5x burst, still stops a runaway loop.
    spend_counter(repos, tenant_id, user_id, "daily_tool_calls", 3_000).await;

    assert_eq!(
        refused_on(check_quotas(&inputs, tenant_id, user_id, &QuotaSurface::McpToolCall).await),
        "daily_tool_calls",
        "the tool-call ladder still applies to alpha"
    );
}

#[tokio::test]
async fn staff_passes_the_token_and_tool_call_caps_on_both_doors() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let inputs = QuotaPolicyInputs {
        repos,
        admin_config: None,
    };
    let (user_id, tenant_id) = athlete(repos).await;
    join(repos, user_id, UserCohort::Staff, None).await;
    spend_counter(
        repos,
        tenant_id,
        user_id,
        "weekly_tokens",
        STARTER.weekly_tokens,
    )
    .await;
    spend_counter(repos, tenant_id, user_id, "daily_tool_calls", 3_000).await;

    let outcome = check_quotas(&inputs, tenant_id, user_id, &chat_turn()).await;
    assert!(
        matches!(outcome, Ok(None)),
        "staff skips every cap of a chat turn and reports no warning: {outcome:?}"
    );
    let outcome = check_quotas(&inputs, tenant_id, user_id, &QuotaSurface::McpToolCall).await;
    assert!(
        matches!(outcome, Ok(None)),
        "staff skips the /mcp tool-call ladder too: {outcome:?}"
    );
}

#[tokio::test]
async fn an_ended_staff_membership_leaves_the_token_caps_in_force() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let inputs = QuotaPolicyInputs {
        repos,
        admin_config: None,
    };
    let (user_id, tenant_id) = athlete(repos).await;
    join(repos, user_id, UserCohort::Staff, Some(at(FAR_PAST))).await;
    spend_counter(
        repos,
        tenant_id,
        user_id,
        "weekly_tokens",
        STARTER.weekly_tokens,
    )
    .await;

    assert_eq!(
        refused_on(check_quotas(&inputs, tenant_id, user_id, &chat_turn()).await),
        "weekly_tokens",
        "an ended staff membership exempts nothing"
    );
}
