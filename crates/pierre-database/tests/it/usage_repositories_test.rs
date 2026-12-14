// ABOUTME: Covers the usage, usage-counter and LLM-usage repositories against whichever backend DATABASE_URL names
// ABOUTME: Pins the request-log round trip, the JWT month window and override, the counter timestamp, the llm_usage read-back and the since contract
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! `api_key_usage`, `jwt_usage`, `usage_counters` and `llm_usage` are each
//! written once and emitted for both backends, differing only in how a uuid
//! reaches a column, the cast an IP address needs, how a `SERIAL` id is
//! left to the table and how the UTC day of a row is spelled.
//!
//! Every assertion here pins something the two halves used to disagree on
//! or that no test read back: the request log's stored id, sizes and
//! saturated response time; the case-insensitive tool filter; the JWT
//! month-to-date window against a row from last month, and the admin's
//! monthly override read in the same statement; the counter's
//! `updated_at` shape; an `llm_usage` row reading back exactly as its
//! insert returned it; a key's window count and its oldest call; and a
//! `since` given as a bare day or as garbage; and a grant's request limit
//! held by concurrent admits on a pool of several connections.
//! These run on `SQLite` and on `PostgreSQL`: `create_test_db` opens
//! whichever `DATABASE_URL` names, so the same assertions cover both.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_core::errors::ErrorCode;
use pierre_core::models::usage::InsertLlmUsage;
use pierre_core::models::{
    ApiKey, ApiKeyTier, ApiKeyUsage, ConversationTurnId, JwtMonthlyUsage, JwtUsage, LlmUsageRecord,
    MonthlyLimitOverride, TenantId, User, WindowUsage, DIRECT_TOOL_CALL_TYPE,
    TURN_SUMMARY_CALL_TYPE,
};
use pierre_core::models::{TurnOrigin, UsageAttribution, UsageOrigin};
use pierre_database::repositories::UserRateLimitOverride;
use pierre_database::RepositoryRegistry;
use pierre_test_support::db::{create_concurrent_test_db, create_test_db};
use tokio::task::JoinSet;
use uuid::Uuid;

/// A distinct user per call, so one test's rows cannot satisfy another's
/// assertions; `api_keys` and `jwt_usage` both reference `users`.
async fn fresh_user(repos: &RepositoryRegistry) -> Uuid {
    let user = User::new(
        format!("usage-{}@example.com", Uuid::new_v4()),
        "argon2-hash-placeholder".to_owned(),
        Some("Usage Tester".to_owned()),
    );
    repos.users.create(&user).await.unwrap()
}

/// An active key for `user_id` with a one-hour rate-limit window.
async fn fresh_api_key(repos: &RepositoryRegistry, user_id: Uuid) -> ApiKey {
    let api_key = ApiKey {
        id: Uuid::new_v4().to_string(),
        user_id,
        name: "usage-key".to_owned(),
        key_prefix: format!("pk_{}", &Uuid::new_v4().simple().to_string()[..8]),
        key_hash: Uuid::new_v4().to_string(),
        description: None,
        tier: ApiKeyTier::Starter,
        rate_limit_requests: 1000,
        rate_limit_window_seconds: 3600,
        is_active: true,
        last_used_at: None,
        expires_at: None,
        created_at: Timestamp::now(),
    };
    repos.api_keys.create(&api_key).await.unwrap();
    api_key
}

fn api_call(api_key_id: &str, tool_name: &str, status_code: u16, at: Timestamp) -> ApiKeyUsage {
    ApiKeyUsage {
        id: None,
        api_key_id: api_key_id.to_owned(),
        timestamp: at,
        tool_name: tool_name.to_owned(),
        response_time_ms: Some(50),
        status_code,
        error_message: None,
        request_size_bytes: Some(256),
        response_size_bytes: Some(1024),
        ip_address: Some("203.0.113.7".to_owned()),
        user_agent: Some("usage-test/1.0".to_owned()),
    }
}

fn jwt_call(user_id: Uuid, at: Timestamp) -> JwtUsage {
    JwtUsage {
        id: None,
        user_id,
        timestamp: at,
        endpoint: "/api/activities".to_owned(),
        method: "GET".to_owned(),
        status_code: 200,
        response_time_ms: Some(12),
        request_size_bytes: Some(0),
        response_size_bytes: Some(2048),
        ip_address: Some("203.0.113.7".to_owned()),
        user_agent: Some("usage-test/1.0".to_owned()),
        client_grant_id: None,
    }
}

#[tokio::test]
async fn an_api_call_reads_back_from_the_request_log_with_what_was_stored() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let user_id = fresh_user(repos).await;
    let api_key = fresh_api_key(repos, user_id).await;
    let repo = &repos.usage;

    let failed = ApiKeyUsage {
        error_message: Some("upstream timed out".to_owned()),
        response_time_ms: Some(u32::MAX),
        ..api_call(&api_key.id, "get_athlete", 504, Timestamp::now())
    };
    repo.record_api_key(&api_call(
        &api_key.id,
        "get_activities",
        200,
        Timestamp::now() - Elapsed::minutes(5),
    ))
    .await
    .unwrap();
    repo.record_api_key(&failed).await.unwrap();

    let logs = repo
        .get_request_logs(Some(user_id), None, None, None, None, None)
        .await
        .unwrap();
    assert_eq!(logs.len(), 2, "both calls are the user's");
    assert_eq!(logs[0].tool_name, "get_athlete", "newest first");
    assert_eq!(logs[0].api_key_id, api_key.id);
    assert_eq!(
        logs[0].api_key_name, "usage-key",
        "the key's name rides on the join"
    );
    assert_eq!(logs[0].status_code, 504);
    assert_eq!(
        logs[0].response_time_ms,
        Some(i32::MAX),
        "a response time past the column saturates instead of refusing the row"
    );
    assert_eq!(logs[0].error_message.as_deref(), Some("upstream timed out"));
    assert_eq!(logs[0].request_size_bytes, Some(256));
    assert_eq!(logs[0].response_size_bytes, Some(1024));
    assert!(!logs[0].id.is_empty(), "the stored id is returned");
    assert_ne!(logs[0].id, logs[1].id, "each row has its own id");
    assert_eq!(logs[1].status_code, 200);
    assert_eq!(logs[1].response_time_ms, Some(50));

    let by_status = repo
        .get_request_logs(Some(user_id), None, None, None, Some("5"), None)
        .await
        .unwrap();
    assert_eq!(by_status.len(), 1, "the status filter is a prefix");
    assert_eq!(by_status[0].status_code, 504);

    let by_tool = repo
        .get_request_logs(Some(user_id), None, None, None, None, Some("GET_ACTIV"))
        .await
        .unwrap();
    assert_eq!(
        by_tool.len(),
        1,
        "the tool filter ignores case on both engines"
    );
    assert_eq!(by_tool[0].tool_name, "get_activities");

    let by_key = repo
        .get_request_logs(None, Some(&api_key.id), None, None, None, None)
        .await
        .unwrap();
    assert_eq!(by_key.len(), 2);

    let recent = repo
        .get_request_logs(
            Some(user_id),
            None,
            Some(Timestamp::now() - Elapsed::minutes(1)),
            None,
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(recent.len(), 1, "the window binds as an instant");
    assert_eq!(recent[0].tool_name, "get_athlete");
}

#[tokio::test]
async fn the_key_window_stats_and_top_tools_count_the_recorded_calls() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let user_id = fresh_user(repos).await;
    let api_key = fresh_api_key(repos, user_id).await;
    let repo = &repos.usage;
    // Whole seconds, so the oldest call reads back equal on Postgres, whose
    // TIMESTAMPTZ keeps microseconds, as on SQLite.
    let now = Timestamp::from_epoch_seconds(Timestamp::now().epoch_seconds()).unwrap();
    let oldest_in_window = now - Elapsed::minutes(2);

    for (tool, status, at) in [
        ("get_activities", 200, oldest_in_window),
        ("get_activities", 200, now - Elapsed::minutes(1)),
        ("get_athlete", 500, now),
        ("get_athlete", 200, now - Elapsed::hours(2)),
    ] {
        repo.record_api_key(&api_call(&api_key.id, tool, status, at))
            .await
            .unwrap();
    }

    let window_start = now - Elapsed::seconds(i64::from(api_key.rate_limit_window_seconds));
    assert_eq!(
        repo.get_api_key_window_usage(&api_key.id, window_start)
            .await
            .unwrap(),
        WindowUsage {
            count: 3,
            oldest: Some(oldest_in_window),
        },
        "the call two hours ago is outside the key's one-hour window, and the oldest inside it frees the first slot"
    );
    let unused_key = fresh_api_key(repos, user_id).await;
    assert_eq!(
        repo.get_api_key_window_usage(&unused_key.id, window_start)
            .await
            .unwrap(),
        WindowUsage {
            count: 0,
            oldest: None,
        },
        "a key with no calls has an empty window"
    );

    let stats = repo
        .get_api_key_stats(
            &api_key.id,
            Timestamp::now() - Elapsed::hours(1),
            Timestamp::now() + Elapsed::hours(1),
        )
        .await
        .unwrap();
    assert_eq!(stats.total_requests, 3);
    assert_eq!(stats.successful_requests, 2);
    assert_eq!(stats.failed_requests, 1);
    assert_eq!(stats.total_response_time_ms, 150);
    let per_tool: Vec<(&str, u64)> = stats
        .tools
        .iter()
        .map(|t| (t.tool_name.as_str(), t.request_count))
        .collect();
    assert_eq!(
        per_tool,
        [("get_activities", 2), ("get_athlete", 1)],
        "most-called first"
    );
    assert!(
        (stats.tools[0].success_rate - 100.0).abs() < 1e-9,
        "both get_activities calls succeeded"
    );
    assert!(
        stats.tools[1].success_rate.abs() < 1e-9,
        "the one get_athlete call failed"
    );
    assert!((stats.tools[1].average_response_time - 50.0).abs() < 1e-9);

    let tools = repo
        .get_top_tools_analysis(
            user_id,
            Timestamp::now() - Elapsed::hours(1),
            Timestamp::now() + Elapsed::hours(1),
        )
        .await
        .unwrap();
    assert_eq!(tools.len(), 2);
    assert_eq!(tools[0].tool_name, "get_activities", "most called first");
    assert_eq!(tools[0].request_count, 2);
    assert!((tools[0].success_rate - 100.0).abs() < 1e-9);
    assert!((tools[0].average_response_time - 50.0).abs() < 1e-9);
    assert_eq!(tools[1].tool_name, "get_athlete");
    assert_eq!(tools[1].request_count, 1);
    assert!(
        (tools[1].success_rate).abs() < 1e-9,
        "a 500 is not a success"
    );
}

#[tokio::test]
async fn a_redirect_is_no_success_in_a_keys_tools_nor_in_the_users_top_tools() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let user_id = fresh_user(repos).await;
    let api_key = fresh_api_key(repos, user_id).await;
    let repo = &repos.usage;

    let now = Timestamp::now();
    for status in [200, 302, 500, 200] {
        repo.record_api_key(&api_call(&api_key.id, "get_activities", status, now))
            .await
            .unwrap();
    }
    let (start, end) = (now - Elapsed::hours(1), now + Elapsed::hours(1));

    // The two reads answer for the same calls, so they must agree on what
    // succeeded: 2 of 4, the redirect counted as neither success nor failure.
    let stats = repo
        .get_api_key_stats(&api_key.id, start, end)
        .await
        .unwrap();
    assert_eq!(stats.tools[0].request_count, 4);
    assert!(
        (stats.tools[0].success_rate - 50.0).abs() < 1e-9,
        "key: {}",
        stats.tools[0].success_rate
    );

    let top = repo
        .get_top_tools_analysis(user_id, start, end)
        .await
        .unwrap();
    assert_eq!(top[0].request_count, 4);
    assert!(
        (top[0].success_rate - 50.0).abs() < 1e-9,
        "user: {}",
        top[0].success_rate
    );
}

/// The top-tools read stops at ten endpoints. Summing it undercounted a user who
/// called more than that, so the count has its own query.
#[tokio::test]
async fn the_api_key_request_count_covers_every_endpoint() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let user_id = fresh_user(repos).await;
    let api_key = fresh_api_key(repos, user_id).await;
    let repo = &repos.usage;

    let now = Timestamp::now();
    for endpoint in 0..12 {
        repo.record_api_key(&api_call(
            &api_key.id,
            &format!("tool_{endpoint}"),
            200,
            now,
        ))
        .await
        .unwrap();
    }
    let (start, end) = (now - Elapsed::hours(1), now + Elapsed::hours(1));

    let top = repo
        .get_top_tools_analysis(user_id, start, end)
        .await
        .unwrap();
    assert_eq!(top.len(), 10, "the list is capped");
    assert_eq!(
        repo.count_api_key_requests(user_id, start, end)
            .await
            .unwrap(),
        12
    );
}

#[tokio::test]
async fn jwt_usage_counts_this_utc_month_and_not_last_month() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let user_id = fresh_user(repos).await;
    let repo = &repos.usage;

    let now = Timestamp::now();
    let month_start = now
        .utc_date()
        .with_day(1)
        .unwrap()
        .at_midnight()
        .and_utc()
        .unwrap();
    let last_month = month_start - Elapsed::hours(1);

    repo.record_jwt_usage(&jwt_call(user_id, now))
        .await
        .unwrap();
    repo.record_jwt_usage(&jwt_call(user_id, month_start))
        .await
        .unwrap();
    repo.record_jwt_usage(&jwt_call(user_id, last_month))
        .await
        .unwrap();
    repo.record_jwt_usage(&jwt_call(fresh_user(repos).await, now))
        .await
        .unwrap();

    assert_eq!(
        repo.get_jwt_current_usage(user_id).await.unwrap().used,
        2,
        "the month's first instant counts, the hour before it does not, another user's call never does"
    );
}

/// An override row for `user_id` capping the month at `monthly_limit`.
fn monthly_override(user_id: Uuid, monthly_limit: Option<u32>) -> UserRateLimitOverride {
    UserRateLimitOverride {
        user_id,
        monthly_limit,
        note: None,
        set_by: None,
        set_at: Timestamp::now(),
        updated_at: Timestamp::now(),
    }
}

#[tokio::test]
async fn jwt_usage_reads_the_users_own_override_with_the_months_count() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let user_id = fresh_user(repos).await;
    let neighbour = fresh_user(repos).await;
    let now = Timestamp::now();
    for _ in 0..2 {
        repos
            .usage
            .record_jwt_usage(&jwt_call(user_id, now))
            .await
            .unwrap();
    }
    let read = || async { repos.usage.get_jwt_current_usage(user_id).await.unwrap() };

    assert_eq!(
        read().await,
        JwtMonthlyUsage {
            used: 2,
            monthly_override: MonthlyLimitOverride::NotSet,
        },
        "no row: the tier decides"
    );

    // Another user's row is not this user's override
    repos
        .user_rate_limit_overrides
        .upsert(&monthly_override(neighbour, Some(9)))
        .await
        .unwrap();
    assert_eq!(read().await.monthly_override, MonthlyLimitOverride::NotSet);

    repos
        .user_rate_limit_overrides
        .upsert(&monthly_override(user_id, Some(5)))
        .await
        .unwrap();
    assert_eq!(
        read().await,
        JwtMonthlyUsage {
            used: 2,
            monthly_override: MonthlyLimitOverride::Limit(5),
        }
    );

    // A row with a NULL limit is told apart from no row at all
    repos
        .user_rate_limit_overrides
        .upsert(&monthly_override(user_id, None))
        .await
        .unwrap();
    assert_eq!(
        read().await.monthly_override,
        MonthlyLimitOverride::Unlimited
    );

    assert!(repos
        .user_rate_limit_overrides
        .delete(user_id)
        .await
        .unwrap());
    assert_eq!(
        read().await,
        JwtMonthlyUsage {
            used: 2,
            monthly_override: MonthlyLimitOverride::NotSet,
        },
        "clearing the row puts the tier back"
    );
}

#[tokio::test]
async fn a_counter_increment_returns_its_own_value_with_an_rfc3339_timestamp() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let repo = &repos.usage_counters;
    let tenant = Uuid::new_v4().to_string();

    let first = repo
        .increment_counter(&tenant, "user-1", "messages", "2026-09", 3)
        .await
        .unwrap();
    assert_eq!(first.value, 3);
    let stamped = Timestamp::parse_from_rfc3339(&first.updated_at)
        .unwrap_or_else(|e| panic!("updated_at {:?} is RFC 3339: {e}", first.updated_at));
    assert!((Timestamp::now() - stamped).num_seconds().abs() < 60);

    let second = repo
        .increment_counter(&tenant, "user-1", "messages", "2026-09", 4)
        .await
        .unwrap();
    assert_eq!(second.value, 7, "the upsert returns the value it produced");
    assert!(second.updated_at >= first.updated_at);

    let read = repo
        .get_counter(&tenant, "user-1", "messages", "2026-09")
        .await
        .unwrap();
    assert_eq!(read.value, 7);
    assert_eq!(
        read.updated_at, second.updated_at,
        "the read renders the stored stamp the same way"
    );
    assert_eq!(read.period, "2026-09");

    repo.increment_counter(&tenant, "user-1", "messages", "2026-08", 1)
        .await
        .unwrap();
    assert_eq!(
        repo.delete_old_counters("2026-09").await.unwrap(),
        1,
        "only the older bucket of this tenant is pruned here"
    );
    assert_eq!(
        repo.get_counter(&tenant, "user-1", "messages", "2026-08")
            .await
            .unwrap()
            .value,
        0
    );
}

fn llm_call<'a>(
    tenant_id: &'a str,
    user_id: &'a str,
    turn: ConversationTurnId,
    seq: i64,
) -> InsertLlmUsage<'a> {
    InsertLlmUsage {
        tenant_id,
        user_id,
        conversation_id: Some("conv-1"),
        turn_id: turn,
        provider: "gemini",
        model: "gemini-2.5-flash",
        prompt_tokens: 100,
        completion_tokens: 40,
        total_tokens: 140,
        cached_tokens: 10,
        cached_write_tokens: 5,
        cached_write_1h_tokens: 0,
        reasoning_tokens: 2,
        call_type: "chat",
        tool_calls_count: 1,
        tools_called: "[\"get_activities\"]",
        execution_time_ms: Some(320),
        cost_usd: 0.0021,
        call_sequence: Some(seq),
        attribution: UsageAttribution::for_turn(TurnOrigin::Athlete, None, false),
    }
}

#[tokio::test]
async fn an_llm_usage_row_reads_back_as_its_insert_returned_it() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let repo = &repos.llm_usage;
    let tenant = TenantId::generate();
    let tenant_str = tenant.to_string();
    let user = Uuid::new_v4().to_string();
    let turn = ConversationTurnId::from_uuid(Uuid::new_v4());

    let second = repo
        .insert_llm_usage(&llm_call(&tenant_str, &user, turn, 2))
        .await
        .unwrap();
    let first = repo
        .insert_llm_usage(&llm_call(&tenant_str, &user, turn, 1))
        .await
        .unwrap();

    let by_turn = repo.find_llm_usage_by_turn_id(turn).await.unwrap();
    assert_eq!(by_turn.len(), 2);
    assert_eq!(
        by_turn[0].id, first.id,
        "ordered by call_sequence, not insertion"
    );
    assert_eq!(by_turn[0].call_sequence, Some(1));
    assert_eq!(by_turn[1].call_sequence, Some(2));
    assert_eq!(by_turn[0].turn_id, turn);
    assert_eq!(by_turn[0].conversation_id.as_deref(), Some("conv-1"));
    assert_eq!(by_turn[0].tools_called, "[\"get_activities\"]");
    assert_eq!(by_turn[0].cached_write_tokens, 5);
    assert_eq!(by_turn[0].reasoning_tokens, 2);
    assert_eq!(by_turn[0].execution_time_ms, Some(320));
    assert!((by_turn[0].cost_usd - 0.0021).abs() < 1e-12);
    assert_eq!(
        by_turn[0].created_at, first.created_at,
        "the stored instant renders exactly as the insert returned it"
    );
    assert_eq!(by_turn[1].created_at, second.created_at);

    let recent = repo.get_recent_llm_calls_admin(None, 1).await.unwrap();
    assert_eq!(recent.len(), 1);
    assert_eq!(recent[0].id, first.id, "newest first");

    let tool_calls = repo
        .get_tool_calls_since(Some(tenant), "2020-01-01T00:00:00+00:00")
        .await
        .unwrap();
    assert_eq!(tool_calls.len(), 2);
    let silent = InsertLlmUsage {
        tools_called: "[]",
        tool_calls_count: 0,
        ..llm_call(
            &tenant_str,
            &user,
            ConversationTurnId::from_uuid(Uuid::new_v4()),
            1,
        )
    };
    repo.insert_llm_usage(&silent).await.unwrap();
    assert_eq!(
        repo.get_tool_calls_since(Some(tenant), "2020-01-01T00:00:00+00:00")
            .await
            .unwrap()
            .len(),
        2,
        "a call that invoked no tool stays out of the tool view"
    );

    let totals = repo
        .get_llm_usage_aggregates(None, "2020-01-01T00:00:00+00:00")
        .await
        .unwrap();
    let calls: i64 = totals.iter().map(|row| row.calls).sum();
    let tokens: i64 = totals.iter().map(|row| row.total_tokens).sum();
    assert!(calls >= 3, "cross-tenant, at least this test's rows");
    assert!(tokens >= 420);
}

/// The calls the quota reads a conversation's prompt cache from: its own,
/// under its tenant and user, only those that reported a cache split, newest
/// first and no more than asked for (carnet#1195).
#[tokio::test]
async fn a_conversations_cached_calls_read_newest_first_within_their_scope() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let repo = &repos.llm_usage;
    let tenant = TenantId::generate().to_string();
    let user = Uuid::new_v4().to_string();
    let earlier = ConversationTurnId::from_uuid(Uuid::new_v4());
    let turn = ConversationTurnId::from_uuid(Uuid::new_v4());

    let oldest = repo
        .insert_llm_usage(&llm_call(&tenant, &user, earlier, 1))
        .await
        .unwrap();
    // No cache split reported: says nothing about the cache.
    repo.insert_llm_usage(&InsertLlmUsage {
        cached_tokens: 0,
        cached_write_tokens: 0,
        ..llm_call(&tenant, &user, earlier, 2)
    })
    .await
    .unwrap();
    let write_only = repo
        .insert_llm_usage(&InsertLlmUsage {
            cached_tokens: 0,
            ..llm_call(&tenant, &user, turn, 1)
        })
        .await
        .unwrap();
    let newest = repo
        .insert_llm_usage(&llm_call(&tenant, &user, turn, 2))
        .await
        .unwrap();
    // Another conversation, another user, another tenant: none of them read.
    repo.insert_llm_usage(&InsertLlmUsage {
        conversation_id: Some("conv-2"),
        ..llm_call(&tenant, &user, turn, 3)
    })
    .await
    .unwrap();
    let other_user = Uuid::new_v4().to_string();
    repo.insert_llm_usage(&llm_call(&tenant, &other_user, turn, 4))
        .await
        .unwrap();
    let other_tenant = TenantId::generate().to_string();
    repo.insert_llm_usage(&llm_call(&other_tenant, &user, turn, 5))
        .await
        .unwrap();

    let ids = |rows: &[LlmUsageRecord]| rows.iter().map(|row| row.id.clone()).collect::<Vec<_>>();
    let calls = repo
        .find_cached_calls_in_conversation(&tenant, &user, "conv-1", 64)
        .await
        .unwrap();
    assert_eq!(
        ids(&calls),
        vec![newest.id.clone(), write_only.id.clone(), oldest.id],
        "bug: a call outside the conversation's scope or without a cache split was read, \
         or the order is not newest first"
    );
    assert_eq!(
        calls[1].cached_write_tokens, 5,
        "bug: a write-only call's cache write does not read back"
    );

    let capped = repo
        .find_cached_calls_in_conversation(&tenant, &user, "conv-1", 2)
        .await
        .unwrap();
    assert_eq!(
        ids(&capped),
        vec![newest.id, write_only.id],
        "bug: the limit does not keep the newest calls"
    );
}

/// A direct MCP tool execution and a turn summary land in `llm_usage`, and neither
/// is an LLM call: no reader that counts calls may see them, on either engine.
#[tokio::test]
async fn rows_that_are_no_llm_call_stay_out_of_every_call_count() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let repo = &repos.llm_usage;
    let tenant = TenantId::generate();
    let tenant_str = tenant.to_string();
    let user = Uuid::new_v4().to_string();

    repo.insert_llm_usage(&llm_call(
        &tenant_str,
        &user,
        ConversationTurnId::from_uuid(Uuid::new_v4()),
        1,
    ))
    .await
    .unwrap();
    let tool_row = repo
        .insert_llm_usage(&InsertLlmUsage::for_direct_tool_call(
            &tenant_str,
            &user,
            ConversationTurnId::from_uuid(Uuid::new_v4()),
            "get_activities",
            "[\"get_activities\"]",
            40,
            UsageAttribution::for_turn(TurnOrigin::Athlete, None, false),
        ))
        .await
        .unwrap();
    let summary_row = repo
        .insert_llm_usage(&InsertLlmUsage {
            call_type: TURN_SUMMARY_CALL_TYPE,
            ..llm_call(
                &tenant_str,
                &user,
                ConversationTurnId::from_uuid(Uuid::new_v4()),
                1,
            )
        })
        .await
        .unwrap();
    let since = "2020-01-01T00:00:00+00:00";

    let recent = repo.get_recent_llm_calls_admin(None, 1000).await.unwrap();
    assert!(
        recent.iter().any(|row| row.user_id == user),
        "the LLM call itself stays"
    );
    assert!(
        !recent
            .iter()
            .any(|row| row.id == tool_row.id || row.id == summary_row.id),
        "the recent list carries LLM calls only"
    );

    let by_user = repo
        .get_llm_usage_aggregates_by_user(&user, since)
        .await
        .unwrap();
    assert_eq!(by_user.len(), 1, "one LLM group, no `direct` model row");
    assert_eq!(by_user[0].calls, 1);

    let by_tenant = repo
        .get_llm_usage_aggregates(Some(&tenant_str), since)
        .await
        .unwrap();
    assert_eq!(by_tenant.iter().map(|r| r.calls).sum::<i64>(), 1);

    let daily = repo
        .get_llm_usage_daily_series_by_user(&user, since)
        .await
        .unwrap();
    assert_eq!(daily.iter().map(|r| r.calls).sum::<i64>(), 1);

    let all_tenants = repo.get_llm_usage_aggregates(None, since).await.unwrap();
    assert!(
        all_tenants.iter().all(|row| row.provider != "direct"),
        "no tool row in the platform totals"
    );

    assert_eq!(
        repo.get_tool_calls_since(Some(tenant), since)
            .await
            .unwrap()
            .iter()
            .filter(|row| row.call_type == DIRECT_TOOL_CALL_TYPE)
            .count(),
        1,
        "the per-tool view is where the row counts"
    );
    assert!(
        !repo
            .get_tool_calls_since(Some(tenant), since)
            .await
            .unwrap()
            .iter()
            .any(|row| row.id == summary_row.id),
        "bug: a turn-summary row repeats its LLM calls' tools, so the per-tool view counts \
         them once, from the calls"
    );
}

#[tokio::test]
async fn since_is_a_day_or_an_instant_on_both_engines() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let repo = &repos.llm_usage;
    let tenant = Uuid::new_v4().to_string();
    let user = Uuid::new_v4().to_string();
    let turn = ConversationTurnId::from_uuid(Uuid::new_v4());
    repo.insert_llm_usage(&llm_call(&tenant, &user, turn, 1))
        .await
        .unwrap();

    let today = Timestamp::now().utc_date().to_string();
    let daily = repo
        .get_llm_usage_daily_series(Some(&tenant), &today)
        .await
        .unwrap();
    assert_eq!(daily.len(), 1, "a bare day is midnight UTC of that day");
    assert_eq!(daily[0].date, today, "grouped by the UTC calendar day");
    assert_eq!(daily[0].tokens, 140);
    assert_eq!(daily[0].calls, 1);
    assert!((daily[0].avg_execution_time_ms - 320.0).abs() < 1e-9);

    let by_user = repo
        .get_llm_usage_daily_series_by_user(&user, "2020-01-01")
        .await
        .unwrap();
    assert_eq!(by_user.len(), 1);
    assert_eq!(by_user[0].cached_write_tokens, 5);

    let aggregates = repo
        .get_llm_usage_aggregates(
            Some(&tenant),
            &(Timestamp::now() - Elapsed::minutes(1)).to_rfc3339(),
        )
        .await
        .unwrap();
    assert_eq!(aggregates.len(), 1);
    assert_eq!(aggregates[0].total_tokens, 140);
    assert_eq!(aggregates[0].reasoning_tokens, 2);
    assert_eq!(aggregates[0].calls, 1);
    assert!(
        repo.get_llm_usage_aggregates_by_user(
            &user,
            &(Timestamp::now() + Elapsed::minutes(1)).to_rfc3339()
        )
        .await
        .unwrap()
        .is_empty(),
        "an instant after the row excludes it"
    );

    for garbage in ["yesterday", "2026-09-14 00:00:00", ""] {
        let refused = repo.get_llm_usage_aggregates(Some(&tenant), garbage).await;
        assert_eq!(
            refused.as_ref().err().map(|e| e.code),
            Some(ErrorCode::InvalidInput),
            "since {garbage:?} is refused on both engines, got {refused:?}"
        );
    }
}

/// Requests admitted under one consent grant at the same moment, on a pool
/// of several connections so their transactions really overlap in the
/// engine: exactly `limit` are admitted and recorded, and none fails. On
/// `SQLite` the default test pool's one connection queued them in the pool
/// and never reached the engine's locking; with several, a deferred `BEGIN`
/// would read the same count in two transactions and fail one upgrade with a
/// busy error, which the admit's `BEGIN IMMEDIATE` (`PostgreSQL`: the per-grant
/// advisory lock) rules out.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_admits_under_one_grant_never_pass_its_limit() {
    const LIMIT: u32 = 3;
    const CALLS: usize = 8;
    let db = create_concurrent_test_db().await.unwrap();
    let repos = db.repositories();
    let user_id = fresh_user(repos).await;
    let grant = Uuid::new_v4().to_string();
    let window_start = Timestamp::now() - Elapsed::hours(1);

    let mut admits = JoinSet::new();
    for _ in 0..CALLS {
        let usage = JwtUsage {
            client_grant_id: Some(grant.clone()),
            ..jwt_call(user_id, Timestamp::now())
        };
        let repo = repos.usage.clone();
        admits.spawn(async move { repo.admit_grant_request(&usage, LIMIT, window_start).await });
    }
    let mut admitted = 0_u32;
    while let Some(joined) = admits.join_next().await {
        let before = joined
            .unwrap()
            .unwrap_or_else(|e| panic!("bug: a concurrent admit failed instead of queueing: {e}"));
        if before.count < LIMIT {
            admitted += 1;
        }
    }

    assert_eq!(
        admitted, LIMIT,
        "bug: {admitted} of {CALLS} concurrent requests were admitted under a limit of {LIMIT}"
    );
    let recorded = repos
        .usage
        .get_grant_window_usage(user_id, &grant, window_start)
        .await
        .unwrap();
    assert_eq!(
        recorded.count, LIMIT,
        "bug: the grant's window holds {} admitted rows under a limit of {LIMIT}",
        recorded.count
    );
}

/// A user's month-to-date cost counts the calls they asked for, whoever's
/// seat pays, from the instant given (carnet#2026): another user's calls,
/// calls on the user's own key, the platform's own posts, background work and
/// calls before the instant stay out.
#[tokio::test]
async fn a_users_requested_cost_counts_their_own_platform_paid_asks_since_the_instant() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let repo = &repos.llm_usage;
    let tenant = TenantId::generate().to_string();
    let athlete = Uuid::new_v4();
    let coach = Uuid::new_v4();
    let someone_else = Uuid::new_v4();
    let before = Timestamp::now() - Elapsed::hours(1);

    assert_eq!(
        repo.sum_requested_cost_since(athlete, before)
            .await
            .unwrap(),
        0.0,
        "a user with no call has cost nothing"
    );

    let asked = |payer: Uuid, byo_key: bool| {
        UsageAttribution::for_turn(TurnOrigin::Athlete, Some(payer), byo_key)
    };
    let of_origin = |origin: UsageOrigin| UsageAttribution {
        origin,
        purpose: None,
        payer_user_id: Some(athlete),
        byo_key: false,
    };
    for (cost_usd, made_by, attribution) in [
        (1.25, athlete, asked(athlete, false)),
        (0.5, athlete, asked(coach, false)),
        (0.25, athlete, of_origin(UsageOrigin::Coach)),
        (7.0, athlete, asked(athlete, true)),
        (3.0, athlete, of_origin(UsageOrigin::Platform)),
        (5.0, athlete, of_origin(UsageOrigin::Background)),
        (11.0, someone_else, asked(athlete, false)),
    ] {
        let user = made_by.to_string();
        repo.insert_llm_usage(&InsertLlmUsage {
            cost_usd,
            attribution,
            ..llm_call(
                &tenant,
                &user,
                ConversationTurnId::from_uuid(Uuid::new_v4()),
                1,
            )
        })
        .await
        .unwrap();
    }

    let cost = repo
        .sum_requested_cost_since(athlete, before)
        .await
        .unwrap();
    assert!(
        (cost - 2.0).abs() < 1e-9,
        "bug: not exactly the athlete's three platform-paid asks, the one a coach's seat pays included: {cost}"
    );
    assert_eq!(
        repo.sum_requested_cost_since(athlete, Timestamp::now() + Elapsed::hours(1))
            .await
            .unwrap(),
        0.0,
        "a call before the instant does not count"
    );
}
