// ABOUTME: The tool-call gate an account's own plan would hold a connector call to, lift and billing switch aside
// ABOUTME: And how far back a call's served rows reach, so plan gates can be decided from what outside clients hit

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use dravr_tronc::dates::Timestamp;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::{TenantId, UserTier};
use pierre_providers::ai_scope::HistoryReach;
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

/// The history gate's line: a call reaching a row dated before the start of
/// the UTC day this many days back reads history a 30-day floor would drop.
const HISTORY_GATE_DAYS: i64 = 30;

/// The bands past the history gate's line, oldest last: a call reaching back
/// no further than a band's days is named by it.
const HISTORY_BANDS: [(i64, &str); 3] = [
    (HISTORY_GATE_DAYS, "within_30_days"),
    (90, "within_90_days"),
    (365, "within_365_days"),
];

/// The `history_reach` value the connector record carries for a call whose
/// readers served rows reaching `reach`, made `now`.
///
/// `whole_history` for a tool aggregating the athlete's whole history into
/// undated totals, whatever it served; `none` when no dated row was served;
/// otherwise the band the oldest served row falls in, counted in UTC days
/// back from today: a row on the 30th day back, from its UTC midnight on, is
/// `within_30_days`, one before it reaches beyond. A row dated after today
/// is within. A day row is the athlete's own day, read as a UTC day: the
/// error is at most a day, and no zone is read for it.
#[must_use]
pub fn history_reach_label(
    reach: HistoryReach,
    whole_history: bool,
    now: Timestamp,
) -> &'static str {
    if whole_history {
        return "whole_history";
    }
    let Some(oldest) = reach.oldest_utc_day() else {
        return "none";
    };
    let back = now.utc_date().days_since(oldest);
    HISTORY_BANDS
        .iter()
        .find(|(days, _)| back <= *days)
        .map_or("beyond_365_days", |&(_, label)| label)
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
    use dravr_tronc::dates::{CivilDate, Elapsed, Timestamp};
    use pierre_config::cohorts::BILLING_OPEN_KEY;
    use pierre_core::errors::{AppResult, ErrorCode};
    use pierre_core::models::{TenantId, UserTier};
    use pierre_providers::ai_scope::HistoryReach;
    use pierre_runtime_context::{default_admin_config, AdminConfigLookup, ConfigLookupScope};
    use pierre_test_support::db::create_test_db;
    use pierre_test_support::server::create_test_user;
    use serde_json::Value;
    use uuid::Uuid;

    use super::{history_reach_label, own_tool_gate, ToolGate, HISTORY_GATE_DAYS};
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

    /// A reach whose oldest row is dated `at`.
    fn reaching_moment(at: Timestamp) -> HistoryReach {
        HistoryReach {
            oldest_at: Some(at),
            oldest_day: None,
        }
    }

    /// A reach whose oldest row is the day `day`.
    fn reaching_day(day: CivilDate) -> HistoryReach {
        HistoryReach {
            oldest_at: None,
            oldest_day: Some(day),
        }
    }

    /// Midday UTC on 2026-12-17: far from both edges of its day.
    fn midday() -> Timestamp {
        Timestamp::parse_from_rfc3339("2026-12-17T12:00:00+00:00").expect("a fixed instant")
    }

    #[test]
    fn a_row_thirty_days_back_at_utc_midnight_is_within() {
        let now = midday();
        let line = now
            .utc_date()
            .checked_sub_days(HISTORY_GATE_DAYS)
            .expect("a date 30 days back");
        let midnight = Timestamp::parse_from_rfc3339(&format!("{line}T00:00:00+00:00"))
            .expect("the line's UTC midnight");
        assert_eq!(
            history_reach_label(reaching_moment(midnight), false, now),
            "within_30_days",
            "bug: a row at the line's UTC midnight is inside the 30 days"
        );
        assert_eq!(
            history_reach_label(reaching_day(line), false, now),
            "within_30_days",
            "bug: the line's own day is inside the 30 days"
        );
    }

    #[test]
    fn the_day_before_it_is_beyond() {
        let now = midday();
        let line = now
            .utc_date()
            .checked_sub_days(HISTORY_GATE_DAYS)
            .expect("a date 30 days back");
        let midnight = Timestamp::parse_from_rfc3339(&format!("{line}T00:00:00+00:00"))
            .expect("the line's UTC midnight");
        assert_eq!(
            history_reach_label(reaching_moment(midnight - Elapsed::seconds(1)), false, now),
            "within_90_days",
            "bug: a row a second before the line reaches beyond 30 days"
        );
        assert_eq!(
            history_reach_label(
                reaching_day(line.checked_sub_days(1).expect("the day before")),
                false,
                now
            ),
            "within_90_days",
            "bug: the day before the line reaches beyond 30 days"
        );
        for (days, label) in [
            (90, "within_90_days"),
            (91, "within_365_days"),
            (365, "within_365_days"),
            (366, "beyond_365_days"),
        ] {
            assert_eq!(
                history_reach_label(reaching_moment(now - Elapsed::days(days)), false, now),
                label,
                "bug: a row {days} days back is named {label}"
            );
        }
    }

    #[test]
    fn whole_history_wins_over_any_reach() {
        let now = midday();
        for reach in [
            HistoryReach::default(),
            reaching_moment(now - Elapsed::days(3)),
            reaching_moment(now - Elapsed::days(800)),
        ] {
            assert_eq!(
                history_reach_label(reach, true, now),
                "whole_history",
                "bug: an all-time total is named by the rows it served: {reach:?}"
            );
        }
        assert_eq!(
            history_reach_label(HistoryReach::default(), false, now),
            "none",
            "bug: a call that served no dated row reaches no history"
        );
    }

    #[test]
    fn a_future_row_is_within() {
        let now = midday();
        assert_eq!(
            history_reach_label(reaching_moment(now + Elapsed::days(10)), false, now),
            "within_30_days",
            "bug: a planned session dated ahead reaches no history"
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
