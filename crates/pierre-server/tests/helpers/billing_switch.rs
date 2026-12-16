// ABOUTME: Opens or closes billing (`billing_launch.open`) as `pierre-cli config set` does, system-wide or for one account
// ABOUTME: Billing is closed on a fresh server, so every suite that checks out flips it first
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
// Every binary that loads `helpers` compiles this; only some suites call it.
#![allow(dead_code)]

use std::iter;
use std::sync::Arc;

use pierre_config::admin_types::{ConfigScope, UpdateConfigRequest};
use pierre_config::cohorts::BILLING_OPEN_KEY;
use pierre_mcp_server::config::admin::service::UpdateConfigContext;
use pierre_mcp_server::mcp::resources::ServerContext;
use serde_json::json;
use uuid::Uuid;

use crate::common::create_test_user_with_email;

/// Set the billing switch to `open` at `scope`, written by a fresh admin.
pub(crate) async fn set_billing_open(
    resources: &Arc<ServerContext>,
    scope: ConfigScope<'_>,
    open: bool,
) {
    let email = format!("billing-switch-{}@example.com", Uuid::new_v4());
    let (admin_id, _) = create_test_user_with_email(&resources.agent.database, &email)
        .await
        .unwrap();
    let response = resources
        .agent
        .admin_config
        .as_ref()
        .expect("the server has its admin configuration")
        .update_config(
            &UpdateConfigRequest {
                parameters: iter::once((BILLING_OPEN_KEY.to_owned(), json!(open))).collect(),
                reason: Some("billing switch test".to_owned()),
            },
            UpdateConfigContext {
                admin_user_id: &admin_id.to_string(),
                admin_email: &email,
                scope,
                ip_address: None,
                user_agent: None,
            },
        )
        .await
        .unwrap();
    assert!(
        response.success && response.validation_errors.is_empty(),
        "the billing switch was refused: {:?}",
        response.validation_errors
    );
}
