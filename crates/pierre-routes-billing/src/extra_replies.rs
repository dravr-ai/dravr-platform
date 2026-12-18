// ABOUTME: GET and PUT /api/billing/extra-replies — where a payer's extra replies stand, and their opt-in and monthly cap
// ABOUTME: A support session cannot change them, opting in needs billing open, and opting out always works (carnet#1062)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! A payer's extra replies, as their account page reads and sets them.
//!
//! `GET` says where they stand: whether they sell, why not, what one costs,
//! and how many the billing window has counted under the cap. `PUT` records
//! the payer's choice and moves the provider towards it in the same request:
//!
//! - A Plus or Pro payer opts in with a monthly cap from 1 to 10,000, and
//!   out with `enabled: false`, which keeps the cap.
//! - A coach seat's extra replies are automatic: the cap may be set or
//!   cleared, and turning them off is refused.
//! - Opting in needs billing open, and is refused with the reason when the
//!   plan or the account buys none (an alpha or staff grant, a plan that
//!   sells none, an admin's tier pin, no plan or one that ended).
//! - Opting out always works, even with billing closed or the plan past due.
//!
//! The choice spends the owner's money, so a support session is refused.

use std::sync::Arc;

use axum::extract::{Json as AxumJson, State};
use axum::Json;
use dravr_tronc::dates::{SecondsFormat, Timestamp};
use pierre_core::billing::prices::Amounts;
use pierre_core::errors::{AppError, AppResult};
use pierre_middleware::extractors::AuthenticatedUser;
use pierre_runtime_context::{BillingCtx, MiddlewareCtx};
use pierre_services::reply_overage::{
    self, ExtrasChoice, ExtrasStanding, ExtrasView, NotSold, OverageInputs,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tracing::warn;

use crate::entitlement::require_billing_open;

/// `GET /api/billing/extra-replies` and the answer to its `PUT`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ExtraRepliesView {
    /// `off`, `opening`, `live`, `held`, `closing` or `unavailable`, sent as
    /// `state`: the name the quota refusal's `extra_replies` uses.
    #[serde(rename = "state")]
    pub standing: &'static str,
    /// Why none are sold, when `state` is `unavailable`: `billing_closed`,
    /// `no_plan`, `plan_ended`, `plan_not_active`, `plan_sells_none`,
    /// `tier_overridden`, `cohort` or `no_payment_method`.
    pub unavailable_reason: Option<&'static str>,
    /// Whether they sell with no opt-in: a coach seat.
    pub automatic: bool,
    /// A Plus or Pro payer's opt-in.
    pub enabled: bool,
    /// The cap the payer set.
    pub monthly_cap: Option<i64>,
    /// Whether opting in needs a cap.
    pub cap_required: bool,
    /// Extra replies counted under the cap in the current billing window,
    /// while they sell.
    pub used: Option<i64>,
    /// When that window ends and the cap starts again (RFC 3339), while they
    /// sell.
    pub resets_at: Option<String>,
    /// What one extra reply of the plan costs, before tax, per currency in
    /// its smallest unit. `None` for a plan that sells none, and in the
    /// answer to a `PUT` whose change landed while the provider's price list
    /// could not be read.
    pub unit_price: Option<Amounts>,
}

/// The body of `PUT /api/billing/extra-replies`.
#[derive(Debug, Clone, Copy, Deserialize)]
pub struct ExtraRepliesBody {
    /// Whether the payer wants them. A coach seat's are automatic: `true`
    /// changes only the cap, and `false` is refused.
    pub enabled: bool,
    /// The most one billing period may hold: required to opt a Plus or Pro
    /// plan in, optional on a seat. `null` keeps no cap on a seat.
    pub monthly_cap: Option<i64>,
}

/// `GET /api/billing/extra-replies` — where the caller's extra replies stand.
pub(crate) async fn get_extra_replies<C: BillingCtx + MiddlewareCtx>(
    State(resources): State<Arc<C>>,
    auth: AuthenticatedUser,
) -> AppResult<Json<ExtraRepliesView>> {
    let config = resources.admin_config();
    let inputs = OverageInputs {
        repos: BillingCtx::repos(resources.as_ref()).as_ref(),
        provider: resources.billing_provider().as_ref(),
        admin_config: config.as_deref(),
    };
    let view = reply_overage::standing(&inputs, auth.user_id, Timestamp::now()).await?;
    rendered(resources.as_ref(), view).await.map(Json)
}

/// `PUT /api/billing/extra-replies` — record the caller's choice, and move
/// their extra replies towards it.
pub(crate) async fn put_extra_replies<C: BillingCtx + MiddlewareCtx>(
    State(resources): State<Arc<C>>,
    auth: AuthenticatedUser,
    AxumJson(body): AxumJson<ExtraRepliesBody>,
) -> AppResult<Json<ExtraRepliesView>> {
    // It decides what the owner is billed for (carnet#1634).
    auth.refuse_impersonation(
        BillingCtx::repos(resources.as_ref()).admin_audit.as_ref(),
        "change extra replies",
    )
    .await?;
    let config = resources.admin_config();
    let inputs = OverageInputs {
        repos: BillingCtx::repos(resources.as_ref()).as_ref(),
        provider: resources.billing_provider().as_ref(),
        admin_config: config.as_deref(),
    };
    let now = Timestamp::now();
    let before = reply_overage::standing(&inputs, auth.user_id, now).await?;
    if body.enabled && !before.automatic && !before.enabled {
        if let ExtrasStanding::NotSold(why) = before.standing {
            if let Err(refusal) = refuse_unsold(why) {
                reply_overage::announce_refused_by_plan(inputs.repos, auth.user_id, why).await;
                return Err(refusal);
            }
        }
        require_billing_open(config.as_deref(), auth.user_id).await?;
    }
    let choice = ExtrasChoice {
        enabled: body.enabled,
        monthly_cap: body.monthly_cap,
    };
    let view = reply_overage::choose(&inputs, auth.user_id, &choice, now).await?;
    Ok(Json(rendered_after_change(resources.as_ref(), view).await))
}

/// Refuse an opt-in the plan or the account can never be sold, with the
/// reason in `details.reason`; the caller announces it as
/// `extra_replies.refused` by the plan. A plan not paid yet or billing closed
/// are not refused here: an opt-in during a trial opens once the plan is
/// paid, and billing's own refusal names itself. Nor is a missing payment
/// method: the opt-in asks the provider again, once the payer has added one.
fn refuse_unsold(why: NotSold) -> AppResult<()> {
    match why {
        NotSold::BillingClosed | NotSold::PlanNotActive | NotSold::NoPaymentMethod => Ok(()),
        NotSold::NoPlan
        | NotSold::PlanEnded
        | NotSold::PlanSellsNone
        | NotSold::TierOverridden
        | NotSold::Cohort => {
            let mut refusal = AppError::invalid_input("extra replies are not sold to this account");
            refusal.details = Some(Box::new(json!({ "reason": why.as_str() })));
            Err(refusal)
        }
    }
}

/// `view` as the wire shows it, with the plan's unit price from the
/// provider's price list.
///
/// # Errors
///
/// Returns the provider's error when its price list cannot be read.
async fn rendered<C: BillingCtx>(resources: &C, view: ExtrasView) -> AppResult<ExtraRepliesView> {
    let unit_price = unit_price(resources, &view).await?;
    Ok(wire(&view, unit_price))
}

/// [`rendered`] for the answer to a change already made: a price list that
/// cannot be read leaves the unit price out rather than fail the request,
/// since the choice is recorded and the provider moved by then, and an error
/// would tell the payer it was not.
async fn rendered_after_change<C: BillingCtx>(resources: &C, view: ExtrasView) -> ExtraRepliesView {
    let unit_price = unit_price(resources, &view).await.unwrap_or_else(|e| {
        warn!(
            error = %e,
            price_key = view.price_key.as_deref(),
            "the price list did not read after an extra replies change; the unit price is left out"
        );
        None
    });
    wire(&view, unit_price)
}

/// What one extra reply of `view`'s plan costs, from the provider's price
/// list; `None` for a plan that sells none.
async fn unit_price<C: BillingCtx>(resources: &C, view: &ExtrasView) -> AppResult<Option<Amounts>> {
    let Some(key) = view.price_key.as_deref() else {
        return Ok(None);
    };
    Ok(resources
        .billing_provider()
        .prices()
        .await?
        .price(key)
        .map(|price| price.amounts.clone()))
}

/// `view` with `unit_price`, as the wire shows it.
fn wire(view: &ExtrasView, unit_price: Option<Amounts>) -> ExtraRepliesView {
    let (used, resets_at) = match &view.standing {
        ExtrasStanding::Live {
            used, resets_at, ..
        } => (
            Some(*used),
            Some(resets_at.to_rfc3339_opts(SecondsFormat::Secs, true)),
        ),
        ExtrasStanding::NotSold(_)
        | ExtrasStanding::Off
        | ExtrasStanding::Opening
        | ExtrasStanding::Held
        | ExtrasStanding::Closing => (None, None),
    };
    let unavailable_reason = match view.standing {
        ExtrasStanding::NotSold(why) => Some(why.as_str()),
        ExtrasStanding::Off
        | ExtrasStanding::Opening
        | ExtrasStanding::Held
        | ExtrasStanding::Live { .. }
        | ExtrasStanding::Closing => None,
    };
    ExtraRepliesView {
        standing: view.standing.as_str(),
        unavailable_reason,
        automatic: view.automatic,
        enabled: view.enabled,
        monthly_cap: view.monthly_cap,
        cap_required: view.cap_required,
        used,
        resets_at,
        unit_price,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    fn view(standing: ExtrasStanding) -> ExtrasView {
        ExtrasView {
            standing,
            automatic: false,
            enabled: true,
            monthly_cap: Some(50),
            cap_required: true,
            price_key: Some("reply_overage_plus".to_owned()),
            last_error: Some("a Stripe error a payer never sees".to_owned()),
        }
    }

    #[test]
    fn a_live_payer_sees_what_the_window_counted_and_when_it_resets() {
        let resets_at: Timestamp = "2027-01-14T00:00:00Z"
            .parse()
            .expect("bug in the test: a timestamp that does not parse");
        let price = BTreeMap::from([("usd".to_owned(), 30)]);
        let shown = wire(
            &view(ExtrasStanding::Live {
                used: 12,
                cap: Some(50),
                resets_at,
            }),
            Some(price.clone()),
        );
        assert_eq!(
            shown,
            ExtraRepliesView {
                standing: "live",
                unavailable_reason: None,
                automatic: false,
                enabled: true,
                monthly_cap: Some(50),
                cap_required: true,
                used: Some(12),
                resets_at: Some("2027-01-14T00:00:00Z".to_owned()),
                unit_price: Some(price),
            },
            "bug: a live payer's extra replies read wrong"
        );
    }

    #[test]
    fn an_unavailable_payer_is_told_why_and_never_the_providers_error() {
        let shown = wire(&view(ExtrasStanding::NotSold(NotSold::Cohort)), None);
        assert_eq!(
            (shown.standing, shown.unavailable_reason, shown.used),
            ("unavailable", Some("cohort"), None),
            "bug: an alpha account is not told extra replies are not sold to it"
        );
        let body = serde_json::to_value(&shown).expect("bug: the view does not serialise");
        assert!(
            body.get("last_error").is_none(),
            "bug: the billing provider's error text reaches the payer"
        );
    }

    #[test]
    fn only_a_reason_the_plan_never_lifts_refuses_an_opt_in() {
        for why in [
            NotSold::BillingClosed,
            NotSold::PlanNotActive,
            NotSold::NoPaymentMethod,
        ] {
            assert!(
                refuse_unsold(why).is_ok(),
                "bug: an opt-in is refused for {why:?}"
            );
        }
        for why in [
            NotSold::NoPlan,
            NotSold::PlanEnded,
            NotSold::PlanSellsNone,
            NotSold::TierOverridden,
            NotSold::Cohort,
        ] {
            let refusal = refuse_unsold(why).expect_err("bug: an opt-in that never sells passes");
            assert_eq!(
                refusal
                    .details
                    .as_deref()
                    .and_then(|details| details["reason"].as_str()),
                Some(why.as_str()),
                "bug: the refusal of {why:?} does not name its reason"
            );
        }
    }
}
