// ABOUTME: The plan catalogue behind `GET /api/billing/plans` — what each tier costs and includes
// ABOUTME: Amounts come from the billing provider's price list, replies from admin configuration, caps from what the server enforces
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use std::sync::Arc;

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use dravr_tronc::dates::{CivilDate, Timestamp};
use pierre_config::reply_allowance::{
    default_launch_monthly, default_monthly, launch_monthly_key, monthly_key,
};
use pierre_core::billing::prices::{Amounts, BillingInterval, CataloguePrice, PriceBook};
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::{TierQuotaConfig, UserTier};
use pierre_groups::strategies::tier::{tier_strategy_for, GroupAllowance};
use pierre_middleware::extractors::AuthenticatedUser;
use pierre_runtime_context::{AdminConfigLookup, BillingCtx, ConfigLookupScope, MiddlewareCtx};
use pierre_services::admin_ops::open_launch_window;
use serde::Serialize;
use uuid::Uuid;

use crate::entitlement::billing_open;
use crate::region::visitor_currency;

/// What a plan costs each time it bills.
#[derive(Debug, Clone, Serialize)]
pub struct PlanPrice {
    /// How often it bills.
    pub interval: BillingInterval,
    /// Its amount per currency, before tax, in the currency's smallest unit.
    pub amounts: Amounts,
}

/// One plan in the `GET /api/billing/plans` comparison catalogue.
///
/// Every number is read from the one place that decides it, so the plan
/// picker shows what is charged and enforced.
#[derive(Debug, Clone, Serialize)]
pub struct PlanView {
    /// Tier slug, as [`UserTier::as_str`] spells it.
    pub tier: String,
    /// Human-facing tier name.
    pub label: String,
    /// True when the tier's caps are effectively unlimited (Enterprise).
    /// The UI renders "Unlimited" instead of the sentinel cap values.
    pub unlimited: bool,
    /// Daily chat-message cap.
    pub daily_messages: i64,
    /// Daily billable-token cap.
    pub daily_tokens: i64,
    /// Cap on concurrently active agents.
    pub max_active_agents: i64,
    /// Daily data-tool-call cap.
    pub daily_tool_calls: i64,
    /// What it costs, one entry per interval it is sold by. Empty for a plan
    /// that is free or sold by quote.
    pub prices: Vec<PlanPrice>,
    /// Replies a month the plan carries; for the coach's plan, the pool its
    /// athletes share. `None` for a plan with no limit.
    pub monthly_replies: Option<i64>,
    /// The replies a month it carries instead while the launch lasts
    /// ([`PlansResponse::launch_ends_on`]); `None` for a plan the launch
    /// gives nothing more, and once the launch is over.
    pub launch_monthly_replies: Option<i64>,
    /// What one reply past the allowance costs, per currency. `None` for a
    /// plan that sells none.
    pub extra_reply: Option<Amounts>,
    /// Athletes a coach has on the plan before each further one is billed.
    /// `None` for a plan that bills none.
    pub included_athletes: Option<usize>,
    /// What each athlete above the included ones costs a month, per currency.
    pub extra_athlete: Option<Amounts>,
}

/// Container for `GET /api/billing/plans`.
#[derive(Debug, Clone, Serialize)]
pub struct PlansResponse {
    /// Whether the caller may buy a plan now (`billing_launch.open`). A page
    /// offers none while it is false: the checkout would refuse it.
    pub open: bool,
    /// Every plan, in [`UserTier::ALL`] order.
    pub plans: Vec<PlanView>,
    /// The currency to show this visitor first, and the one a checkout bills
    /// in when none is chosen.
    pub currency: String,
    /// Every currency the amounts are given in.
    pub currencies: Vec<String>,
    /// Last day of the launch window, in Montreal; `None` once it is over.
    pub launch_ends_on: Option<CivilDate>,
}

/// The whole number `key` holds system-wide, or `default` when no
/// configuration answers.
async fn configured(
    config: Option<&dyn AdminConfigLookup>,
    key: &str,
    default: i64,
) -> AppResult<i64> {
    let Some(config) = config else {
        return Ok(default);
    };
    Ok(config
        .get_value(key, ConfigLookupScope::global())
        .await?
        .and_then(|value| value.as_i64())
        .unwrap_or(default))
}

/// The plan `tier` is, priced from `book`. `launching` says whether the
/// launch's larger allowances are still given.
async fn plan_view(
    book: &PriceBook,
    config: Option<&dyn AdminConfigLookup>,
    tier: &UserTier,
    launching: bool,
) -> AppResult<PlanView> {
    let caps = TierQuotaConfig::for_tier(tier);
    let monthly_replies = match default_monthly(tier) {
        Some(default) => Some(configured(config, &monthly_key(tier), default).await?),
        None => None,
    };
    let launch_monthly_replies = match default_launch_monthly(tier) {
        Some(default) if launching => {
            Some(configured(config, &launch_monthly_key(tier), default).await?)
        }
        _ => None,
    };
    let included_athletes = match tier_strategy_for(tier.tenant_plan().as_str()).group_allowance() {
        GroupAllowance::BilledAbove(included) => Some(included),
        GroupAllowance::Capped(_) | GroupAllowance::Unlimited | GroupAllowance::Disabled => None,
    };
    let amounts = |price: &CataloguePrice| price.amounts.clone();
    Ok(PlanView {
        tier: tier.as_str().to_owned(),
        label: tier.display_name().to_owned(),
        unlimited: matches!(tier, UserTier::Enterprise),
        daily_messages: caps.daily_messages,
        daily_tokens: caps.daily_tokens,
        max_active_agents: caps.max_active_agents,
        daily_tool_calls: caps.daily_tool_calls,
        prices: book
            .plan_prices(tier)
            .map(|price| PlanPrice {
                interval: price.interval,
                amounts: price.amounts.clone(),
            })
            .collect(),
        monthly_replies,
        launch_monthly_replies,
        extra_reply: book.extra_reply(tier).map(amounts),
        included_athletes,
        extra_athlete: included_athletes.and_then(|_| book.extra_athlete().map(amounts)),
    })
}

/// Who is asking: a signed-in account, or nobody when no session was sent or
/// the one sent was refused.
///
/// A spent request budget or a failure of ours is an error: answered as a
/// visitor, an account billing is open to would be told it is closed.
fn visitor(caller: Result<AuthenticatedUser, AppError>) -> AppResult<Option<Uuid>> {
    match caller {
        Ok(caller) => Ok(Some(caller.user_id)),
        Err(refusal)
            if [StatusCode::UNAUTHORIZED, StatusCode::FORBIDDEN]
                .iter()
                .any(|refused| refused.as_u16() == refusal.http_status()) =>
        {
            Ok(None)
        }
        Err(failure) => Err(failure),
    }
}

/// `GET /api/billing/plans` — every plan, with what it costs and includes.
///
/// Public and the same for everyone but for the currency named first and
/// whether billing is open to a signed-in caller, so it says nothing of an
/// offer an account may carry: that one is applied at checkout.
pub(crate) async fn plans<C: BillingCtx + MiddlewareCtx>(
    State(resources): State<Arc<C>>,
    caller: Result<AuthenticatedUser, AppError>,
    headers: HeaderMap,
) -> AppResult<Json<PlansResponse>> {
    let book = resources.billing_provider().prices().await?;
    let config = resources.admin_config();
    let config = config.as_deref();
    let launch_ends_on = open_launch_window(config, Timestamp::now()).await?;

    let mut plans = Vec::with_capacity(UserTier::ALL.len());
    for tier in &UserTier::ALL {
        plans.push(plan_view(&book, config, tier, launch_ends_on.is_some()).await?);
    }
    Ok(Json(PlansResponse {
        open: billing_open(config, visitor(caller)?).await?,
        plans,
        currency: visitor_currency(&book, &headers).to_owned(),
        currencies: book.currencies.clone(),
        launch_ends_on,
    }))
}

#[cfg(test)]
mod tests {
    use pierre_core::errors::ErrorCode;

    use super::*;

    #[test]
    fn only_a_refused_session_reads_as_a_visitor() {
        for code in [
            ErrorCode::AuthRequired,
            ErrorCode::AuthInvalid,
            ErrorCode::AccountPending,
        ] {
            let seen = visitor(Err(AppError::new(code, "refused")));
            assert_eq!(seen.unwrap(), None, "bug: {code:?} hides the plans");
        }
        for code in [ErrorCode::RateLimitExceeded, ErrorCode::DatabaseError] {
            let seen = visitor(Err(AppError::new(code, "failed")));
            assert_eq!(
                seen.unwrap_err().code,
                code,
                "bug: {code:?} is answered as billing being closed"
            );
        }
    }
}
