// ABOUTME: The legal gate on /oauth2/validate-and-refresh: an owing account's token is invalid with reason terms_not_accepted
// ABOUTME: Covers a live token and an expired one refreshed through the route, the notice window, and the session, A2A and agent-write exemptions (carnet#1081)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

//! # The legal gate on validate-and-refresh
//!
//! The SDK bridge asks this route whether its stored token is still good
//! before it connects. A token `/mcp` would refuse for the Terms is called
//! `invalid` with reason `terms_not_accepted`, whether it is still live or
//! expired and presented with its refresh token, so the bridge tells the
//! person to sign in again and accept instead of reporting an expiry. The
//! refresh family is not rotated by that refusal. Status comes first: a
//! pending or suspended account is never told to re-authorize (carnet#1884);
//! a token bound to the A2A resource is not declared dead either, nor one
//! bound to the agent-write resource, which the legal gate does not cover.
//! Nor is Dravr's own session: its REST calls are refused 403 with the session
//! kept, and its app shows the accept screen.

use crate::common;
use crate::legal_gate::{
    accepting_athlete, active_just_now, backdate_last_active, connect, connect_agent_write,
    connect_bound, expired, owing_athlete, server_under, server_with_unreadable_acceptances,
    NOTICE_OPEN, NOTICE_OVER,
};

use pierre_auth::oauth2_server::models::{
    ValidateRefreshRequest, ValidateRefreshResponse, ValidationStatus,
};
use pierre_core::models::{LegalRequirement, UserStatus, TERMS_NOT_ACCEPTED_REASON};
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_test_support::account::accept_current_terms;
use secrecy::SecretString;

/// The route's verdict on `token`, with `refresh_token` offered, under
/// `required`.
async fn verdict(
    resources: &ServerContext,
    required: LegalRequirement,
    token: &str,
    refresh_token: Option<&str>,
) -> ValidateRefreshResponse {
    server_under(resources, required)
        .validate_and_refresh(
            token,
            ValidateRefreshRequest {
                refresh_token: refresh_token.map(|value| SecretString::from(value.to_owned())),
            },
        )
        .await
        .unwrap()
}

fn assert_terms_refusal(verdict: &ValidateRefreshResponse) {
    assert_eq!(
        verdict.status,
        ValidationStatus::Invalid,
        "bug: an owing account's token is invalid until it accepts: {:?}",
        verdict.reason
    );
    assert_eq!(
        verdict.reason.as_deref(),
        Some(TERMS_NOT_ACCEPTED_REASON),
        "bug: the bridge must be told why, not that the token expired"
    );
}

#[tokio::test]
async fn a_live_token_of_an_owing_account_is_invalid_for_the_terms() {
    let resources = common::create_test_server_resources().await.unwrap();
    let athlete = owing_athlete(&resources, "validate-live").await;
    let connection = connect(&resources, &athlete).await;

    let refused = verdict(
        &resources,
        LegalRequirement::CURRENT,
        &connection.access_token,
        None,
    )
    .await;
    assert_terms_refusal(&refused);

    accept_current_terms(&resources.common.repos, athlete.user.id)
        .await
        .unwrap();
    let accepted = verdict(
        &resources,
        LegalRequirement::CURRENT,
        &connection.access_token,
        None,
    )
    .await;
    assert_eq!(
        accepted.status,
        ValidationStatus::Valid,
        "bug: the same token is valid once the account accepted: {:?}",
        accepted.reason
    );
}

#[tokio::test]
async fn an_expired_token_of_an_owing_account_is_not_refreshed() {
    let resources = common::create_test_server_resources().await.unwrap();
    let athlete = owing_athlete(&resources, "validate-expired").await;
    let connection = connect(&resources, &athlete).await;
    let stale = expired(&resources, &connection.access_token);

    let refused = verdict(
        &resources,
        LegalRequirement::CURRENT,
        &stale,
        Some(&connection.refresh_token),
    )
    .await;
    assert_terms_refusal(&refused);
    assert!(refused.access_token.is_none(), "bug: nothing is minted");
    let kept = resources
        .common
        .repos
        .oauth2_server
        .get_refresh_token_by_value(&connection.refresh_token)
        .await
        .unwrap()
        .expect("the refresh token is kept");
    assert!(
        !kept.revoked,
        "bug: a refusal for the Terms keeps the family"
    );

    accept_current_terms(&resources.common.repos, athlete.user.id)
        .await
        .unwrap();
    let refreshed = verdict(
        &resources,
        LegalRequirement::CURRENT,
        &stale,
        Some(&connection.refresh_token),
    )
    .await;
    assert_eq!(
        refreshed.status,
        ValidationStatus::Refreshed,
        "the kept family refreshes once the athlete accepted: {:?}",
        refreshed.reason
    );
}

#[tokio::test]
async fn an_acceptance_of_the_previous_versions_validates_until_the_notice_runs_out() {
    let resources = common::create_test_server_resources().await.unwrap();
    let athlete = accepting_athlete(&resources, "validate-window").await;
    let connection = connect(&resources, &athlete).await;

    let open = verdict(&resources, NOTICE_OPEN, &connection.access_token, None).await;
    assert_eq!(
        open.status,
        ValidationStatus::Valid,
        "bug: inside the notice the previous acceptance is in force: {:?}",
        open.reason
    );

    let over = verdict(&resources, NOTICE_OVER, &connection.access_token, None).await;
    assert_terms_refusal(&over);
}

#[tokio::test]
async fn a_first_party_session_is_never_told_to_reauthorize() {
    let resources = common::create_test_server_resources().await.unwrap();
    let athlete = owing_athlete(&resources, "validate-session").await;
    let session = common::generate_test_token(&resources, &athlete.user).await;

    let answered = verdict(&resources, LegalRequirement::CURRENT, &session, None).await;
    assert_ne!(
        answered.reason.as_deref(),
        Some(TERMS_NOT_ACCEPTED_REASON),
        "bug: Dravr's own app keeps its session and shows its accept screen; never told to re-authorize"
    );
}

#[tokio::test]
async fn a_pending_account_that_owes_is_not_told_to_reauthorize() {
    // The bridge clears its credentials on any `invalid` verdict
    // (`requires_full_reauth`); a pending account cannot re-authorize
    // (carnet#1884), and `/mcp` answers it 403 pending, keeping the token.
    let resources = common::create_test_server_resources().await.unwrap();
    let athlete = owing_athlete(&resources, "validate-pending-owing").await;
    let connection = connect(&resources, &athlete).await;
    resources
        .common
        .repos
        .users
        .update_status(athlete.user.id, UserStatus::Pending, None)
        .await
        .unwrap();

    let live = verdict(
        &resources,
        LegalRequirement::CURRENT,
        &connection.access_token,
        None,
    )
    .await;
    assert_ne!(
        live.reason.as_deref(),
        Some(TERMS_NOT_ACCEPTED_REASON),
        "bug: a pending account's live token is declared dead for the Terms: {:?}",
        live.status
    );

    let stale = expired(&resources, &connection.access_token);
    let refreshed = verdict(
        &resources,
        LegalRequirement::CURRENT,
        &stale,
        Some(&connection.refresh_token),
    )
    .await;
    assert_ne!(
        refreshed.reason.as_deref(),
        Some(TERMS_NOT_ACCEPTED_REASON),
        "bug: a pending account's refresh is declared dead for the Terms: {:?}",
        refreshed.status
    );
}

#[tokio::test]
async fn an_a2a_bound_token_is_not_declared_dead_for_the_terms() {
    // `/a2a` tells the agent where to accept; the token works again once the
    // person accepted, so it must not read as one to throw away.
    let resources = common::create_test_server_resources().await.unwrap();
    let athlete = owing_athlete(&resources, "validate-a2a").await;
    let a2a = resources.common.config.oauth2_server.a2a_resources();
    let connection = connect_bound(&resources, &athlete, Some(&a2a[0])).await;

    let live = verdict(
        &resources,
        LegalRequirement::CURRENT,
        &connection.access_token,
        None,
    )
    .await;
    assert_eq!(
        live.status,
        ValidationStatus::Valid,
        "bug: a live A2A-bound token is not declared dead, its agent is told at /a2a where to accept: {:?}",
        live.reason
    );

    let stale = expired(&resources, &connection.access_token);
    let refreshed = verdict(
        &resources,
        LegalRequirement::CURRENT,
        &stale,
        Some(&connection.refresh_token),
    )
    .await;
    assert_eq!(
        refreshed.status,
        ValidationStatus::Refreshed,
        "bug: an A2A-bound grant renews, its agent being told at /a2a where to accept: {:?}",
        refreshed.reason
    );
}

#[tokio::test]
async fn an_agent_write_bound_token_is_not_declared_dead_for_the_terms() {
    // The legal gate does not cover agent-write: its door and introspection let it
    // through, so this route must not tell its client to throw it away.
    let resources = common::create_test_server_resources().await.unwrap();
    let athlete = owing_athlete(&resources, "validate-agent-write").await;
    let connection = connect_agent_write(&resources, &athlete).await;

    let live = verdict(
        &resources,
        LegalRequirement::CURRENT,
        &connection.access_token,
        None,
    )
    .await;
    assert_eq!(
        live.status,
        ValidationStatus::Valid,
        "bug: a live agent-write-bound token is not declared dead for the Terms, which its door does not ask: {:?}",
        live.reason
    );

    // Its family is DPoP-bound, so an expired token is sent to the token
    // endpoint before any legal read: that answer must not name the Terms.
    let stale = expired(&resources, &connection.access_token);
    let sent_on = verdict(
        &resources,
        LegalRequirement::CURRENT,
        &stale,
        Some(&connection.refresh_token),
    )
    .await;
    assert_ne!(
        sent_on.reason.as_deref(),
        Some(TERMS_NOT_ACCEPTED_REASON),
        "bug: an agent-write-bound grant is declared dead for the Terms: {:?}",
        sent_on.status
    );

    // The MCP-bound token of the same account is.
    let mcp = connect(&resources, &athlete).await;
    let refused = verdict(
        &resources,
        LegalRequirement::CURRENT,
        &mcp.access_token,
        None,
    )
    .await;
    assert_terms_refusal(&refused);
}

#[tokio::test]
async fn a_verdict_refused_for_the_terms_counts_as_activity() {
    let resources = common::create_test_server_resources().await.unwrap();
    let athlete = owing_athlete(&resources, "validate-activity").await;
    let connection = connect(&resources, &athlete).await;
    let stale = expired(&resources, &connection.access_token);

    for (path, token, refresh_token) in [
        ("a live token", connection.access_token.as_str(), None),
        (
            "an expired token and its refresh",
            stale.as_str(),
            Some(connection.refresh_token.as_str()),
        ),
    ] {
        backdate_last_active(&resources, athlete.user.id).await;
        assert!(
            !active_just_now(&resources, athlete.user.id).await,
            "test setup: last_active is a month old"
        );
        let refused = verdict(&resources, LegalRequirement::CURRENT, token, refresh_token).await;
        assert_terms_refusal(&refused);
        assert!(
            active_just_now(&resources, athlete.user.id).await,
            "bug: {path} refused for the Terms is a person in the accept loop, not an idle seat"
        );
    }
}

#[tokio::test]
async fn an_unreadable_acceptance_asks_to_retry_and_keeps_the_tokens() {
    // A failed read decides nothing about the token: `invalid` with
    // `requires_full_reauth` would make the SDK bridge drop the session over
    // an outage. `retry_later` keeps it, live or expired.
    let resources = common::create_test_server_resources().await.unwrap();
    let athlete = accepting_athlete(&resources, "validate-unreadable").await;
    let connection = connect(&resources, &athlete).await;
    let stale = expired(&resources, &connection.access_token);
    let unreadable = server_with_unreadable_acceptances(&resources);

    for (label, token, refresh_token) in [
        ("a live token", connection.access_token.as_str(), None),
        (
            "an expired token with its refresh token",
            stale.as_str(),
            Some(connection.refresh_token.as_str()),
        ),
    ] {
        let answer = unreadable
            .validate_and_refresh(
                token,
                ValidateRefreshRequest {
                    refresh_token: refresh_token.map(|value| SecretString::from(value.to_owned())),
                },
            )
            .await
            .unwrap();
        assert_eq!(
            answer.status,
            ValidationStatus::RetryLater,
            "bug: {label} is judged over an outage: {:?}",
            answer.reason
        );
        assert_eq!(
            answer.requires_full_reauth,
            Some(false),
            "bug: {label} must not be told to re-authenticate"
        );
        assert!(answer.access_token.is_none(), "bug: nothing is minted");
    }

    let kept = resources
        .common
        .repos
        .oauth2_server
        .get_refresh_token_by_value(&connection.refresh_token)
        .await
        .unwrap()
        .expect("the refresh token is kept");
    assert!(!kept.revoked, "bug: an outage keeps the family");
    let refreshed = verdict(
        &resources,
        LegalRequirement::CURRENT,
        &stale,
        Some(&connection.refresh_token),
    )
    .await;
    assert_eq!(
        refreshed.status,
        ValidationStatus::Refreshed,
        "the kept family refreshes once the store answers: {:?}",
        refreshed.reason
    );
}
