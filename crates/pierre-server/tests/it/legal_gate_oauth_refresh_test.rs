// ABOUTME: The legal gate on the OAuth refresh grant: an account with no acceptance in force gets invalid_grant, nothing rotated
// ABOUTME: The family is kept and refreshes once the athlete accepted; status comes first, and A2A-, agent-write-bound or first-party refreshes pass (carnet#1081)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

//! # The legal gate on the refresh grant
//!
//! `/mcp` answers a delegated grant of an owing account with a 401, which
//! sends its client to refresh. The refresh must be refused too, or the
//! client loops: refreshed, refused, refreshed. It is `invalid_grant` naming
//! the Terms, so the client re-authorizes through the hosted accept page.
//! Nothing is rotated or revoked: once the athlete accepts, the same refresh
//! token works again. Status first: a pending or suspended account keeps
//! refreshing (carnet#1884). A family bound to the A2A resource refreshes
//! too: its agent is told at `/a2a` where to accept. So does one bound to
//! the agent-write resource, which the legal gate does not cover at its door.
//! Dravr's own app renews its session: it shows its accept screen instead.

use crate::common;
use crate::legal_gate::{
    accepting_athlete, active_just_now, backdate_last_active, connect, connect_agent_write,
    connect_bound, owing_athlete, server_under, server_with_unreadable_acceptances, Connection,
    AGENT_WRITE_KEY, NOTICE_OPEN, NOTICE_OVER,
};

use pierre_auth::oauth2_server::endpoints::TERMS_NOT_ACCEPTED_DESCRIPTION;
use pierre_auth::oauth2_server::first_party::MOBILE_CLIENT_ID;
use pierre_auth::oauth2_server::models::{OAuth2Error, TokenRequest, TokenResponse};
use pierre_core::models::{LegalRequirement, UserStatus};
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_test_support::account::accept_current_terms;
use secrecy::{ExposeSecret, SecretString};
use uuid::Uuid;

/// The refresh grant at the token endpoint, under `required`.
async fn refresh(
    resources: &ServerContext,
    required: LegalRequirement,
    connection: &Connection,
) -> Result<TokenResponse, OAuth2Error> {
    server_under(resources, required)
        .token(refresh_request(connection))
        .await
}

/// The refresh grant `connection`'s client presents.
fn refresh_request(connection: &Connection) -> TokenRequest {
    TokenRequest {
        grant_type: "refresh_token".to_owned(),
        code: None,
        redirect_uri: None,
        client_id: connection.client_id.clone(),
        client_secret: SecretString::from(connection.client_secret.clone()),
        scope: None,
        refresh_token: Some(SecretString::from(connection.refresh_token.clone())),
        code_verifier: None,
        resource: None,
    }
}

fn assert_terms_refusal(refused: &OAuth2Error) {
    assert_eq!(
        refused.error, "invalid_grant",
        "bug: an acceptance owed sends the client to authorize again: {refused:?}"
    );
    assert_eq!(
        refused.error_description.as_deref(),
        Some(TERMS_NOT_ACCEPTED_DESCRIPTION),
        "bug: the refusal must name the Terms, not a dead token: {refused:?}"
    );
}

/// Whether the presented refresh token is still live: neither consumed nor
/// revoked.
async fn still_live(resources: &ServerContext, refresh_token: &str) -> bool {
    resources
        .common
        .repos
        .oauth2_server
        .get_refresh_token_by_value(refresh_token)
        .await
        .unwrap()
        .is_some_and(|token| !token.revoked)
}

#[tokio::test]
async fn an_owing_account_is_refused_without_rotating_and_refreshes_once_it_accepted() {
    let resources = common::create_test_server_resources().await.unwrap();
    let athlete = owing_athlete(&resources, "refresh").await;
    let connection = connect(&resources, &athlete).await;

    let refused = refresh(&resources, LegalRequirement::CURRENT, &connection)
        .await
        .expect_err("an account with no acceptance in force refreshes nothing");
    assert_terms_refusal(&refused);
    assert!(
        still_live(&resources, &connection.refresh_token).await,
        "bug: a refusal for the Terms must neither rotate nor revoke the family"
    );

    accept_current_terms(&resources.common.repos, athlete.user.id)
        .await
        .unwrap();
    let refreshed = refresh(&resources, LegalRequirement::CURRENT, &connection)
        .await
        .expect("the kept family refreshes once the athlete accepted");
    assert_ne!(
        refreshed.refresh_token.unwrap().expose_secret(),
        connection.refresh_token.as_str(),
        "the successful refresh rotates as usual"
    );
}

#[tokio::test]
async fn an_acceptance_of_the_previous_versions_refreshes_until_the_notice_runs_out() {
    let resources = common::create_test_server_resources().await.unwrap();
    let athlete = accepting_athlete(&resources, "refresh-window").await;

    let connection = connect(&resources, &athlete).await;
    let refused = refresh(&resources, NOTICE_OVER, &connection)
        .await
        .expect_err("past effective_at the previous acceptance lapsed");
    assert_terms_refusal(&refused);
    assert!(
        still_live(&resources, &connection.refresh_token).await,
        "bug: a lapsed notice refuses the refresh without rotating or revoking the family"
    );

    refresh(&resources, NOTICE_OPEN, &connection)
        .await
        .expect("inside the notice the previous acceptance is in force");
}

#[tokio::test]
async fn a_pending_account_is_not_sent_to_reauthorize_by_the_refresh() {
    // carnet#1884: re-authorizing is refused for a pending account, so an
    // invalid_grant would drop a connection it keeps once approved. Only the
    // legal gate runs at the refresh.
    let resources = common::create_test_server_resources().await.unwrap();
    let athlete = accepting_athlete(&resources, "refresh-pending").await;
    let connection = connect(&resources, &athlete).await;
    resources
        .common
        .repos
        .users
        .update_status(athlete.user.id, UserStatus::Pending, None)
        .await
        .unwrap();
    refresh(&resources, LegalRequirement::CURRENT, &connection)
        .await
        .expect("the refresh grant reads no account status");
}

#[tokio::test]
async fn the_first_party_session_refresh_keeps_the_session_and_carries_legal() {
    let resources = common::create_test_server_resources().await.unwrap();
    let athlete = owing_athlete(&resources, "refresh-first-party").await;
    let accounts = resources.account_service();
    let presented = accounts
        .issue_refresh_token(
            athlete.user.id,
            Some(athlete.tenant_id.to_string()),
            MOBILE_CLIENT_ID.to_owned(),
            Uuid::new_v4().to_string(),
        )
        .await
        .unwrap();
    let session = accounts
        .refresh_session(&presented)
        .await
        .expect("Dravr's own app keeps its session: it answers what the account owes with its accept screen");
    assert_eq!(
        session.login.user.user_id,
        athlete.user.id.to_string(),
        "bug: the refreshed session is the owing athlete's"
    );
    let legal = session
        .login
        .user
        .legal
        .as_ref()
        .expect("bug: the renewed session carries what the account owes");
    assert!(
        legal.blocking,
        "bug: the renewed session says the account is held, which the app's accept screen reads: {legal:?}"
    );
}

#[tokio::test]
async fn a_pending_or_suspended_account_that_owes_is_not_sent_to_reauthorize_by_the_refresh() {
    // carnet#1884 and `admit_account`'s order: the account's status comes
    // before what it owes. `/oauth2/authorize` refuses a pending or suspended
    // account, so an invalid_grant here strands the client: it drops the
    // family, and re-authorizing is refused. `/mcp` answers the same account
    // 403 with its status, which keeps the connection.
    for status in [UserStatus::Pending, UserStatus::Suspended] {
        let resources = common::create_test_server_resources().await.unwrap();
        let athlete = owing_athlete(&resources, "refresh-held-owing").await;
        let connection = connect(&resources, &athlete).await;
        resources
            .common
            .repos
            .users
            .update_status(athlete.user.id, status, None)
            .await
            .unwrap();
        let answer = refresh(&resources, LegalRequirement::CURRENT, &connection).await;
        assert!(
            !matches!(&answer, Err(refused) if refused.error == "invalid_grant"),
            "bug: a {status:?} account that owes the Terms is sent to re-authorize, which it cannot: {answer:?}"
        );
        assert!(
            still_live(&resources, &connection.refresh_token).await || answer.is_ok(),
            "bug: the {status:?} account's family must survive the refresh"
        );
    }
}

#[tokio::test]
async fn an_a2a_bound_family_refreshes_while_the_account_owes() {
    // An agent cannot show the accept page: `/a2a` refuses its calls naming
    // where to accept, and once the person accepts on the web its grant works
    // without re-authorizing. Refusing the refresh would strand it instead.
    let resources = common::create_test_server_resources().await.unwrap();
    let athlete = owing_athlete(&resources, "refresh-a2a").await;
    let a2a = resources.common.config.oauth2_server.a2a_resources();
    let connection = connect_bound(&resources, &athlete, Some(&a2a[0])).await;

    let refreshed = refresh(&resources, LegalRequirement::CURRENT, &connection).await;
    assert!(
        refreshed.is_ok(),
        "bug: an A2A-bound family is not refused for the Terms: {refreshed:?}"
    );

    // The MCP-bound family of the same account is.
    let mcp = connect(&resources, &athlete).await;
    let refused = refresh(&resources, LegalRequirement::CURRENT, &mcp)
        .await
        .expect_err("an MCP-bound family of an owing account is refused");
    assert_terms_refusal(&refused);
}

#[tokio::test]
async fn an_agent_write_bound_family_refreshes_while_the_account_owes() {
    // The legal gate does not cover agent-write: its door and introspection let it
    // through, so refusing its renewal would strand a grant nothing else
    // refuses. The family is DPoP-bound (binding A): it rotates with its key.
    let resources = common::create_test_server_resources().await.unwrap();
    let athlete = owing_athlete(&resources, "refresh-agent-write").await;
    let connection = connect_agent_write(&resources, &athlete).await;
    let jkt = AGENT_WRITE_KEY
        .thumbprint()
        .expect("test setup: the DPoP key has a thumbprint");

    let refreshed = server_under(&resources, LegalRequirement::CURRENT)
        .token_with_dpop(refresh_request(&connection), Some(&jkt))
        .await;
    let refreshed = refreshed.unwrap_or_else(|refused| {
        panic!("bug: an agent-write-bound family is not refused for the Terms: {refused:?}")
    });
    assert_ne!(
        refreshed.refresh_token.unwrap().expose_secret(),
        connection.refresh_token.as_str(),
        "bug: the agent-write family's refresh rotates as usual"
    );
    assert_eq!(
        refreshed.token_type, "DPoP",
        "test setup: the refresh ran on the key-bound agent-write family"
    );

    // The MCP-bound family of the same account is.
    let mcp = connect(&resources, &athlete).await;
    let refused = refresh(&resources, LegalRequirement::CURRENT, &mcp)
        .await
        .expect_err("bug: an MCP-bound family of an owing account is refused");
    assert_terms_refusal(&refused);
}

#[tokio::test]
async fn a_refresh_refused_for_the_terms_counts_as_activity() {
    let resources = common::create_test_server_resources().await.unwrap();
    let athlete = owing_athlete(&resources, "refresh-activity").await;
    let connection = connect(&resources, &athlete).await;
    backdate_last_active(&resources, athlete.user.id).await;
    assert!(
        !active_just_now(&resources, athlete.user.id).await,
        "test setup: last_active is a month old"
    );

    let refused = refresh(&resources, LegalRequirement::CURRENT, &connection)
        .await
        .expect_err("test setup: an owing account's refresh is refused");
    assert_terms_refusal(&refused);
    assert!(
        active_just_now(&resources, athlete.user.id).await,
        "bug: a client refused for the Terms is a person in the accept loop, not an idle seat"
    );
}

#[tokio::test]
async fn an_unreadable_acceptance_is_temporarily_unavailable_and_keeps_the_family() {
    // A failed read decides nothing about the grant: `invalid_grant` would
    // tell the client to drop the family and send the athlete through
    // consent again over an outage, and so would `server_error`, which the
    // MCP TypeScript SDK reads as a refresh to give up on.
    let resources = common::create_test_server_resources().await.unwrap();
    let athlete = accepting_athlete(&resources, "refresh-unreadable").await;
    let connection = connect(&resources, &athlete).await;

    let refused = server_with_unreadable_acceptances(&resources)
        .token(TokenRequest {
            grant_type: "refresh_token".to_owned(),
            code: None,
            redirect_uri: None,
            client_id: connection.client_id.clone(),
            client_secret: SecretString::from(connection.client_secret.clone()),
            scope: None,
            refresh_token: Some(SecretString::from(connection.refresh_token.clone())),
            code_verifier: None,
            resource: None,
        })
        .await
        .expect_err("test setup: the acceptance cannot be read");
    assert_eq!(
        refused.error, "temporarily_unavailable",
        "bug: an outage reading the acceptance is no verdict on the grant: {refused:?}"
    );
    assert_eq!(
        refused.http_status().as_u16(),
        503,
        "bug: an outage reading the acceptance answers 503, for the client to retry: {refused:?}"
    );
    assert!(
        still_live(&resources, &connection.refresh_token).await,
        "bug: nothing is rotated or revoked when the acceptance cannot be read"
    );

    refresh(&resources, LegalRequirement::CURRENT, &connection)
        .await
        .expect("the kept family refreshes once the store answers");
}
