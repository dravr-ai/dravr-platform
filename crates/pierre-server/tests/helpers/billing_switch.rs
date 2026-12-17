// ABOUTME: Sets what billing reads in admin configuration as `pierre-cli config set` does, and reads the replies counted
// ABOUTME: Billing is closed on a fresh server, so every suite that checks out or is refused a reply flips it first
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
// Every binary that loads `helpers` compiles this; only some suites call it.
#![allow(dead_code)]

use std::collections::HashMap;
use std::sync::Arc;

use pierre_config::admin_types::{ConfigScope, UpdateConfigRequest};
use pierre_config::cohorts::BILLING_OPEN_KEY;
use pierre_config::reply_allowance::{default_launch_monthly, launch_monthly_key, monthly_key};
use pierre_core::models::UserTier;
use pierre_database::repositories::USER_EXPORT_TABLES;
use pierre_mcp_server::config::admin::service::UpdateConfigContext;
use pierre_mcp_server::mcp::resources::ServerContext;
use serde_json::{json, Value};
use uuid::Uuid;

use crate::common::create_test_user_with_email;

/// Set the billing switch to `open` at `scope`, written by a fresh admin.
pub(crate) async fn set_billing_open(
    resources: &Arc<ServerContext>,
    scope: ConfigScope<'_>,
    open: bool,
) {
    configure_billing(resources, scope, BILLING_OPEN_KEY, json!(open)).await;
}

/// Give `tier` `replies` a month, at launch and after it, so a test reads the
/// same on either side of the launch window's end.
pub(crate) async fn set_monthly_replies(
    resources: &Arc<ServerContext>,
    tier: &UserTier,
    replies: i64,
) {
    let mut parameters = HashMap::from([(monthly_key(tier), json!(replies))]);
    if default_launch_monthly(tier).is_some() {
        parameters.insert(launch_monthly_key(tier), json!(replies));
    }
    set_config(resources, ConfigScope::Global, parameters).await;
}

/// The replies `asker` was counted for, as their export reads them, oldest
/// turn id first.
pub(crate) async fn counted_replies(resources: &ServerContext, asker: Uuid) -> Vec<Value> {
    let table = USER_EXPORT_TABLES
        .iter()
        .find(|candidate| candidate.name == "reply_ledger")
        .expect("the export reads the reply ledger");
    resources
        .common
        .repos
        .user_export
        .export_page(table, asker, "")
        .await
        .unwrap()
        .rows
}

/// Set `key` to `value` at `scope`, written by a fresh admin.
pub(crate) async fn configure_billing(
    resources: &Arc<ServerContext>,
    scope: ConfigScope<'_>,
    key: &str,
    value: Value,
) {
    set_config(resources, scope, HashMap::from([(key.to_owned(), value)])).await;
}

/// Write `parameters` at `scope`, as a fresh admin.
async fn set_config(
    resources: &Arc<ServerContext>,
    scope: ConfigScope<'_>,
    parameters: HashMap<String, Value>,
) {
    let email = format!("billing-config-{}@example.com", Uuid::new_v4());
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
                parameters,
                reason: Some("billing test".to_owned()),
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
        "the configuration was refused: {:?}",
        response.validation_errors
    );
}
