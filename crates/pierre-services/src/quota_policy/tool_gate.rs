// ABOUTME: The tool-call gate an account's own plan would hold a connector call to, lift and billing switch aside
// ABOUTME: Read for the connector record, so plan gates can be decided from what outside clients actually hit

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::{TenantId, UserTier};
use pierre_runtime_context::{default_admin_config, AdminConfigLookup};
use uuid::Uuid;

use super::{check_tool_call_ladder, LadderStop, QuotaPolicyInputs};
use crate::usage_counter::UsageCounterService;

/// What the account's own plan would do to a tool call: its tier, and the
/// counter that would refuse the call at that tier, if any.
///
/// "Own" means the tier on the `users` row as it stands: no cohort lift and
/// no billing switch, which can each hold the account to other caps today.
/// The connector record reports it so the gates a plan sells can be decided
/// from the calls outside clients make (carnet#1062).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolGate {
    /// The account's own tier.
    pub plan_tier: UserTier,
    /// The counter that would refuse the call at [`Self::plan_tier`] —
    /// `daily_tool_calls` or `weekly_tool_calls` — or `None` when neither
    /// would.
    pub refused_by: Option<&'static str>,
}

impl ToolGate {
    /// The `gate` value the connector record carries: the counter that would
    /// refuse, or `none`.
    #[must_use]
    pub const fn label(&self) -> &'static str {
        match self.refused_by {
            Some(counter_type) => counter_type,
            None => "none",
        }
    }
}

/// The tool-call gate `user_id`'s own plan would hold their next call to,
/// counted under `tenant_id`.
///
/// Runs the daily and weekly tool-call ladder a direct `/mcp` call passes,
/// with the same counters, caps, admin overrides and burst, at the account's
/// own tier, and reports where it would stop. Refuses nothing and reports no
/// notice: it is a reading, never a decision. Costs one `users` read and one
/// read per counter.
///
/// # Errors
///
/// Returns [`AppError::not_found`] when the account has no `users` row, and
/// the repository error when the row or a counter cannot be read. A tier is
/// never guessed: a record that names one names the account's.
pub async fn own_tool_gate(
    inputs: &QuotaPolicyInputs<'_>,
    tenant_id: TenantId,
    user_id: Uuid,
) -> AppResult<ToolGate> {
    let user = inputs
        .repos
        .users
        .get_global(user_id)
        .await?
        .ok_or_else(|| AppError::not_found(format!("user {user_id}")))?;
    let compiled_defaults: &dyn AdminConfigLookup = default_admin_config();
    let admin_config: &dyn AdminConfigLookup = inputs.admin_config.unwrap_or(compiled_defaults);
    let usage_svc = UsageCounterService::new(inputs.repos.usage_counters.as_ref(), admin_config);
    let refused_by = match check_tool_call_ladder(
        &usage_svc,
        &tenant_id.to_string(),
        &user_id.to_string(),
        &user.tier,
    )
    .await
    {
        Ok(()) => None,
        Err(LadderStop::Cap(breach)) => Some(breach.counter_type),
        Err(LadderStop::Failed(error)) => return Err(error),
    };
    Ok(ToolGate {
        plan_tier: user.tier,
        refused_by,
    })
}

#[cfg(test)]
mod tests {
    use async_trait::async_trait;
    use pierre_config::cohorts::BILLING_OPEN_KEY;
    use pierre_core::errors::{AppResult, ErrorCode};
    use pierre_core::models::{TenantId, UserTier};
    use pierre_runtime_context::{default_admin_config, AdminConfigLookup, ConfigLookupScope};
    use pierre_test_support::db::create_test_db;
    use pierre_test_support::server::create_test_user;
    use serde_json::Value;
    use uuid::Uuid;

    use super::{own_tool_gate, ToolGate};
    use crate::quota_policy::QuotaPolicyInputs;
    use crate::usage_counter::UsageCounterService;

    /// Admin configuration that keeps billing closed for everyone and knows
    /// nothing else: a Starter account is then held to the paid tiers' tool
    /// cap, which the gate must ignore.
    struct BillingClosed;

    #[async_trait]
    impl AdminConfigLookup for BillingClosed {
        async fn get_value(
            &self,
            key: &str,
            _scope: ConfigLookupScope<'_>,
        ) -> AppResult<Option<Value>> {
            Ok((key == BILLING_OPEN_KEY).then_some(Value::Bool(false)))
        }

        async fn get_override_value(
            &self,
            _key: &str,
            _scope: ConfigLookupScope<'_>,
        ) -> AppResult<Option<Value>> {
            Ok(None)
        }
    }

    #[test]
    fn a_gate_is_labelled_by_the_counter_that_would_refuse_or_none() {
        let open = ToolGate {
            plan_tier: UserTier::Starter,
            refused_by: None,
        };
        assert_eq!(open.label(), "none", "bug: an open gate names no counter");
        let shut = ToolGate {
            plan_tier: UserTier::Starter,
            refused_by: Some("daily_tool_calls"),
        };
        assert_eq!(
            shut.label(),
            "daily_tool_calls",
            "bug: a shut gate names the counter that shuts it"
        );
    }

    /// Starter's own plan refuses at its daily burst, 37 calls, even while
    /// billing is closed and the account is actually held to 3,000.
    #[tokio::test]
    async fn a_starter_gate_shuts_at_its_own_burst_whatever_the_billing_switch() {
        let db = create_test_db().await.expect("test database");
        let repos = db.repositories();
        let athlete = create_test_user(&format!("{}@tool-gate.test", Uuid::new_v4()), None);
        assert_eq!(
            athlete.tier,
            UserTier::Starter,
            "fixture bug: a fresh test user is expected on the free plan"
        );
        let user_id = repos.users.create(&athlete).await.expect("user row");
        let tenant_id = TenantId::from_uuid(Uuid::new_v4());
        let closed: &dyn AdminConfigLookup = &BillingClosed;
        let inputs = QuotaPolicyInputs {
            repos,
            admin_config: Some(closed),
        };
        let usage = UsageCounterService::new(repos.usage_counters.as_ref(), default_admin_config());
        let (tenant, user) = (tenant_id.to_string(), user_id.to_string());

        usage
            .increment(&tenant, &user, "daily_tool_calls", 36)
            .await
            .expect("counter write");
        let under = own_tool_gate(&inputs, tenant_id, user_id)
            .await
            .expect("the gate reads");
        assert_eq!(
            under,
            ToolGate {
                plan_tier: UserTier::Starter,
                refused_by: None,
            },
            "bug: 36 calls are under Starter's burst of 37"
        );

        usage
            .increment(&tenant, &user, "daily_tool_calls", 1)
            .await
            .expect("counter write");
        let at = own_tool_gate(&inputs, tenant_id, user_id)
            .await
            .expect("the gate reads");
        assert_eq!(
            at.refused_by,
            Some("daily_tool_calls"),
            "bug: the 37th call reaches Starter's own daily burst, billing closed or not"
        );
    }

    #[tokio::test]
    async fn an_account_with_no_row_has_no_gate_rather_than_a_guessed_one() {
        let db = create_test_db().await.expect("test database");
        let inputs = QuotaPolicyInputs {
            repos: db.repositories(),
            admin_config: None,
        };
        let error = own_tool_gate(&inputs, TenantId::generate(), Uuid::new_v4())
            .await
            .expect_err("an unknown account names no tier");
        assert_eq!(
            error.code,
            ErrorCode::ResourceNotFound,
            "bug: a missing account must be an error, not a Starter gate: {error:?}"
        );
    }
}
