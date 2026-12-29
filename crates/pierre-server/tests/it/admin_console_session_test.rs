// ABOUTME: The admin console answers an admin signed in to Dravr, not an API key the admin holds
// ABOUTME: One route of each admin guard, the support session it opens, and the tenants an admin's key reads

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

//! The admin role is read from the account, so it answered for every
//! credential the account holds. The console belongs to the signed-in admin:
//! `require_admin_session` and `refuse_outside_admin` refuse an API key with a
//! `403`. A program uses an admin token, whose permissions are its own.
//!
//! Every request here goes through the router the server mounts.

use std::sync::Arc;

use axum::http::StatusCode;
use axum::Router;
use pierre_mcp_server::mcp::multitenant::ProviderToolRouter;
use pierre_mcp_server::mcp::resources::ServerContext;
use serde_json::{json, Value};
use uuid::Uuid;

use crate::common::{create_test_server_resources, create_test_tenant, issue_test_api_key};
use crate::helpers::axum_test::{AxumTestRequest, AxumTestResponse};

/// The refusal an admin's API key gets from the console.
const SESSION_ONLY: &str = "The admin console is served to a signed-in admin session only";

/// An admin with their signed-in session and an API key of their own.
struct Admin {
    resources: Arc<ServerContext>,
    app: Router,
    id: Uuid,
    session: String,
    key: String,
}

async fn admin(label: &str) -> Admin {
    let resources = create_test_server_resources().await.unwrap();
    let (user, token) = create_test_tenant(&resources, &format!("{label}@example.com"))
        .await
        .unwrap();
    resources
        .common
        .repos
        .users
        .set_admin_status(user.id, true)
        .await
        .unwrap();
    let key = issue_test_api_key(&resources.agent.database, user.id, label)
        .await
        .unwrap();
    Admin {
        app: ProviderToolRouter::build_http_app(&resources),
        id: user.id,
        session: format!("Bearer {token}"),
        key,
        resources,
    }
}

impl Admin {
    async fn get(&self, credential: &str, uri: &str) -> AxumTestResponse {
        AxumTestRequest::get(uri)
            .header("authorization", credential)
            .send(self.app.clone())
            .await
    }
}

fn assert_session_only(response: &AxumTestResponse, what: &str) {
    let body = response.body_text();
    assert_eq!(
        response.status_code(),
        StatusCode::FORBIDDEN,
        "bug: an admin's API key reached {what}: {body}"
    );
    assert!(
        body.contains(SESSION_ONLY),
        "bug: the refusal of {what} is not the console's: {body}"
    );
}

/// One route behind each guard: the cookie layer, the impersonation routes,
/// the web-admin routes, the agent routes and the config routes.
#[tokio::test]
async fn each_console_guard_serves_the_admins_session_and_refuses_their_key() {
    let a = admin("console-guards").await;

    for uri in [
        "/api/admin/users",
        "/api/admin/impersonate/sessions",
        "/api/admin/analytics/recent-activity",
        "/api/admin/agents",
        "/api/admin/config/catalog",
    ] {
        assert_session_only(&a.get(&a.key, uri).await, uri);

        let served = a.get(&a.session, uri).await;
        assert_eq!(
            served.status_code(),
            StatusCode::OK,
            "bug: the signed-in admin was refused {uri}: {}",
            served.body_text()
        );
    }
}

/// A support session is itself a credential, so only the signed-in admin
/// opens one.
#[tokio::test]
async fn a_support_session_is_opened_by_the_signed_in_admin_only() {
    let a = admin("console-support").await;
    let (athlete, _) = create_test_tenant(&a.resources, "console-athlete@example.com")
        .await
        .unwrap();
    let request = json!({ "target_user_id": athlete.id.to_string(), "reason": "support" });
    let start = |credential: &str| {
        AxumTestRequest::post("/api/admin/impersonate")
            .header("authorization", credential)
            .json(&request)
            .send(a.app.clone())
    };
    let open = || async {
        a.resources
            .common
            .repos
            .impersonation
            .get_active_session(a.id)
            .await
            .unwrap()
            .is_some()
    };

    assert_session_only(&start(&a.key).await, "support sessions");
    assert!(!open().await, "bug: the refused request opened a session");

    let served = start(&a.session).await;
    assert!(
        served.status_code().is_success(),
        "bug: the signed-in admin opens no support session: {}",
        served.body_text()
    );
    assert!(open().await, "bug: the admin's support session is not open");
}

/// The usage analytics admit a tenant's owner too, so an admin's API key
/// still reads them, held to the admin's own tenant as any owner's key is.
#[tokio::test]
async fn an_admins_key_reads_its_own_tenants_usage_alone() {
    let a = admin("console-usage").await;
    let analytics = "/api/dashboard/analytics";
    let every_tenant = "/api/dashboard/analytics?tenant_id=all";

    let everywhere = a.get(&a.key, every_tenant).await;
    assert_eq!(
        everywhere.status_code(),
        StatusCode::FORBIDDEN,
        "bug: an API key read every tenant's usage: {}",
        everywhere.body_text()
    );
    let own = a.get(&a.key, analytics).await;
    assert_eq!(
        own.status_code(),
        StatusCode::OK,
        "bug: an owner's API key no longer reads their tenant's usage: {}",
        own.body_text()
    );
    let own: Value = own.json();
    assert_eq!(
        own["scope"]["kind"], "tenant",
        "bug: an API key read past its own tenant: {own}"
    );

    let session = a.get(&a.session, every_tenant).await;
    assert_eq!(
        session.status_code(),
        StatusCode::OK,
        "bug: the signed-in admin no longer reads every tenant: {}",
        session.body_text()
    );
    let session: Value = session.json();
    assert_eq!(
        session["scope"]["kind"], "all_tenants",
        "bug: the signed-in admin was held to one tenant: {session}"
    );
}
