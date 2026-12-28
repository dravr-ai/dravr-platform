// ABOUTME: The usage caps a direct tool call meets at a connector door, one decision for /mcp and A2A
// ABOUTME: The account and tool-call ladder, then the activity-mode counters a get_activities call is held to and charged

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use pierre_core::constants::tools::GET_ACTIVITIES;
use pierre_core::errors::{AppError, AppResult, ErrorCode};
use pierre_core::models::TenantId;
use pierre_core::usage_log::{self, LimitHit};
use pierre_runtime_context::{default_admin_config, AdminConfigLookup};
use serde_json::Value;
use tracing::{debug, error, warn};
use uuid::Uuid;

use super::{check_quotas, resolve_quota_subject, QuotaPolicyInputs, QuotaSurface};
use crate::usage_counter::UsageCounterService;

/// What a caller reads when its caps could not be read: nothing about why.
pub const QUOTA_UNAVAILABLE_MESSAGE: &str =
    "Usage limits could not be verified right now; try again shortly";

/// The mode a `get_activities` call reads in, each with counters of its own:
/// a detailed read costs about ten times the tokens of a summary one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActivityRead {
    /// The default mode.
    Summary,
    /// `mode: "detailed"`.
    Detailed,
}

impl ActivityRead {
    /// The activity read a call of `tool_name` with `args` makes; `None` for
    /// any other tool.
    #[must_use]
    pub fn of(tool_name: &str, args: &Value) -> Option<Self> {
        (tool_name == GET_ACTIVITIES).then(|| {
            if args.get("mode").and_then(Value::as_str) == Some("detailed") {
                Self::Detailed
            } else {
                Self::Summary
            }
        })
    }

    /// The counters this read is held to and charged on.
    const fn counters(self) -> [&'static str; 2] {
        match self {
            Self::Summary => ["daily_activity_summary", "weekly_activity_summary"],
            Self::Detailed => ["daily_activity_detailed", "weekly_activity_detailed"],
        }
    }

    /// Charge one served read. A counter that cannot be written is logged:
    /// the read was already served.
    pub async fn charge(self, inputs: &QuotaPolicyInputs<'_>, tenant_id: TenantId, user_id: Uuid) {
        let usage_svc = usage_counters(inputs);
        let (tenant, user) = (tenant_id.to_string(), user_id.to_string());
        for counter_type in self.counters() {
            if let Err(e) = usage_svc.increment(&tenant, &user, counter_type, 1).await {
                warn!(counter_type, "Failed to increment activity counter: {e}");
            }
        }
        debug!(
            mode = ?self,
            tenant_id = %tenant,
            user_id = %user,
            "Activity access counters incremented"
        );
    }

    /// Refuse the read when one of its counters is past its cap. A per-tool
    /// token-cost guard rather than an account cap, so a counter that cannot
    /// be read is logged and lets the read through: the account ladder, which
    /// fails closed, has already passed.
    async fn check(
        self,
        inputs: &QuotaPolicyInputs<'_>,
        tenant_id: TenantId,
        user_id: Uuid,
        surface: &QuotaSurface<'_>,
    ) -> AppResult<()> {
        let tier = resolve_quota_subject(inputs.repos, user_id).await.tier;
        let usage_svc = usage_counters(inputs);
        let (tenant, user) = (tenant_id.to_string(), user_id.to_string());
        for counter_type in self.counters() {
            let check = match usage_svc
                .check_limit_for_tier(&tenant, &user, counter_type, &tier)
                .await
            {
                Ok(check) => check,
                Err(e) => {
                    warn!(counter_type, "Failed to check activity quota: {e}");
                    continue;
                }
            };
            if !check.allowed {
                usage_log::limit_reached(&LimitHit {
                    user_id: &user,
                    tenant_id: Some(&tenant),
                    limit_type: counter_type,
                    current: check.current,
                    limit: check.limit,
                    surface: surface.label(),
                });
                return Err(AppError::quota_exceeded(
                    counter_type,
                    check.current,
                    check.limit,
                    &check.resets_at,
                ));
            }
        }
        Ok(())
    }
}

/// The usage counters under `inputs`' config, or the compiled tier defaults
/// when there is none: a missing config never skips enforcement.
fn usage_counters<'a>(inputs: &QuotaPolicyInputs<'a>) -> UsageCounterService<'a> {
    let compiled_defaults: &dyn AdminConfigLookup = default_admin_config();
    UsageCounterService::new(
        inputs.repos.usage_counters.as_ref(),
        inputs.admin_config.unwrap_or(compiled_defaults),
    )
}

/// Decide whether a direct tool call may run: the one check `/mcp` and A2A
/// both make before a call reaches the executor.
///
/// The account and tool-call ladder of [`check_quotas`] comes first, then the
/// activity-mode counters when the call is an [`ActivityRead`]. `surface`
/// names the door in the records a refusal leaves; it changes no cap. Each
/// door shapes the refusal its own protocol answers with.
///
/// # Errors
///
/// Returns [`AppError::quota_exceeded`] for a spent cap. Any other error means
/// the caps could not be read, and the caller refuses the call: an outage of
/// the counters must not turn into unmetered tool calls.
pub async fn check_tool_call(
    inputs: &QuotaPolicyInputs<'_>,
    tenant_id: TenantId,
    user_id: Uuid,
    surface: &QuotaSurface<'_>,
    activity_read: Option<ActivityRead>,
) -> AppResult<()> {
    if let Err(e) = check_quotas(inputs, tenant_id, user_id, surface).await {
        if e.code == ErrorCode::QuotaExceeded {
            warn!(
                user_id = %user_id,
                tenant_id = %tenant_id,
                surface = surface.label(),
                "Tool call quota exceeded: {}", e.message
            );
        } else {
            error!(
                user_id = %user_id,
                tenant_id = %tenant_id,
                surface = surface.label(),
                "Failed to check tool call quota, refusing the call: {e}"
            );
        }
        return Err(e);
    }
    match activity_read {
        Some(read) => read.check(inputs, tenant_id, user_id, surface).await,
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn only_get_activities_is_an_activity_read_and_its_mode_picks_the_counters() {
        assert_eq!(
            ActivityRead::of("get_athlete", &json!({})),
            None,
            "bug: another tool is counted as an activity read"
        );
        for args in [
            json!({}),
            json!({ "mode": "summary" }),
            json!({ "mode": 3 }),
        ] {
            assert_eq!(
                ActivityRead::of(GET_ACTIVITIES, &args),
                Some(ActivityRead::Summary),
                "{args}"
            );
        }
        assert_eq!(
            ActivityRead::of(GET_ACTIVITIES, &json!({ "mode": "detailed" })),
            Some(ActivityRead::Detailed),
            "bug: a detailed read is not counted as detailed"
        );
        assert_eq!(
            ActivityRead::Detailed.counters(),
            ["daily_activity_detailed", "weekly_activity_detailed"],
            "bug: a detailed read is charged on other counters"
        );
        assert_eq!(
            ActivityRead::Summary.counters(),
            ["daily_activity_summary", "weekly_activity_summary"],
            "bug: a summary read is charged on other counters"
        );
    }
}
