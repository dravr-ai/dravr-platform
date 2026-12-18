// ABOUTME: Hosted checkout — who may buy which plan, on which tenant and customer, and with which offer
// ABOUTME: One live plan per user: a second checkout answers a 409 that points at the billing portal
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use std::sync::Arc;

use axum::extract::{Json as AxumJson, State};
use axum::http::HeaderMap;
use axum::Json;
use dravr_tronc::dates::Timestamp;
use pierre_core::billing::prices::BillingInterval;
use pierre_core::billing::{CheckoutPromotion, CheckoutRequest, CheckoutResponse};
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::{Subscription, User, UserCohort, UserCohortGrant, UserStatus, UserTier};
use pierre_middleware::extractors::AwaitingApprovalUser;
use pierre_runtime_context::{AdminConfigLookup, BillingCtx, MiddlewareCtx};
use pierre_services::admin_ops::founding_discount;
use pierre_services::locale::user_locale;
use pierre_services::plan_step::refuse_held_address;
use serde::Deserialize;
use serde_json::json;
use tracing::{field, info, instrument, warn, Span};
use uuid::Uuid;

use crate::billing::require_return_origin;
use crate::entitlement;
use crate::region::visitor_currency;

/// Days a founding coach uses the coach's plan before its first invoice.
const FOUNDING_COACH_TRIAL_DAYS: u32 = 60;

/// Wire body of `POST /api/billing/checkout`.
///
/// Carries only what the client legitimately chooses — the plan, how it is
/// billed and the redirect targets. The user and tenant the checkout is for
/// come from the bearer token, never from the body: until 2026-09-18 the
/// handler deserialized [`CheckoutRequest`] straight off the wire, so any
/// caller could start a checkout that attached a paid tier to another user's
/// tenant (carnet#458). Unknown keys are ignored, so a body that still
/// names a `user_id` or `tenant_id` cannot override the token.
#[derive(Debug, Deserialize)]
pub(crate) struct CheckoutBody {
    /// Plan tier slug the user is upgrading to.
    tier: String,
    /// How often the plan bills; monthly when left out.
    #[serde(default)]
    interval: BillingInterval,
    /// Currency to bill in. When left out, the one the plans were shown in.
    currency: Option<String>,
    /// Where the provider redirects on a successful checkout.
    success_url: String,
    /// Where the provider redirects when the user cancels checkout.
    cancel_url: String,
}

/// `POST /api/billing/checkout` — create a hosted-checkout session for the
/// authenticated user, on the tenant [`entitlement::checkout_tenant`] picks.
///
/// A pending account checks out with its own session: it pays before it is
/// let in (carnet#1062), unless a deleted account's tombstone holds its
/// address. Refused while billing is closed to the account, and while the
/// user has a plan that can still bill.
#[instrument(
    skip(resources, auth, headers, body),
    fields(
        route = "billing_checkout",
        user_id = field::Empty,
        tenant_id = field::Empty,
        tier = field::Empty,
    )
)]
pub(crate) async fn checkout<C: BillingCtx + MiddlewareCtx>(
    State(resources): State<Arc<C>>,
    auth: AwaitingApprovalUser,
    headers: HeaderMap,
    AxumJson(body): AxumJson<CheckoutBody>,
) -> AppResult<Json<CheckoutResponse>> {
    // A purchase is the account owner's to make, never an admin's acting as
    // them (carnet#1634).
    auth.refuse_impersonation(
        BillingCtx::repos(resources.as_ref()).admin_audit.as_ref(),
        "start a billing checkout",
    )
    .await?;
    entitlement::require_billing_open(resources.admin_config().as_deref(), auth.user_id).await?;
    let origins = resources.billing_return_origins();
    require_return_origin(&body.success_url, origins)?;
    require_return_origin(&body.cancel_url, origins)?;
    let tier: UserTier = body.tier.parse()?;
    let book = resources.billing_provider().prices().await?;
    book.plan_price(&tier, body.interval)?;
    let currency = match &body.currency {
        Some(chosen) => book.sold_currency(chosen)?,
        None => visitor_currency(&book, &headers),
    }
    .to_owned();
    let repos = BillingCtx::repos(resources.as_ref());
    // SECURITY: Global lookup — the authenticated caller's own account
    let user = repos
        .users
        .get_global(auth.user_id)
        .await?
        .ok_or_else(|| AppError::not_found(format!("User {}", auth.user_id)))?;
    refuse_held_address(repos, &user).await?;

    // Held until the session exists, so a second click is decided from what
    // the first one left.
    let _guard = repos.subscriptions.lock_billing(auth.user_id).await?;
    let req = purchase(resources.as_ref(), &user, tier, currency, body).await?;

    // Record the requesting user/tenant/tier on the span so the NotifyLayer
    // attributes the checkout.started event without the emit re-passing IDs.
    let span = Span::current();
    span.record("user_id", field::display(&req.user_id));
    span.record("tenant_id", field::display(&req.tenant_id));
    span.record("tier", field::display(&req.tier));

    let resp = resources.billing_provider().start_checkout(&req).await?;

    info!(
        target: "notify",
        event = "checkout.started",
        tier = %req.tier,
        interval = req.interval.as_str(),
        currency = %req.currency,
        founding = req.promotion.is_some(),
        account_status = account_status(&user),
        "checkout started"
    );
    Ok(Json(resp))
}

/// How `checkout.started` names the buyer's standing: `pending` for an
/// account still awaiting approval, `active` otherwise (a suspended one never
/// reaches a checkout).
fn account_status(user: &User) -> &'static str {
    if user.user_status == UserStatus::Pending {
        "pending"
    } else {
        "active"
    }
}

/// What the provider is asked to sell `user`: the plan they chose, on
/// their own tenant and customer, with the offer their account carries.
///
/// The caller holds the user's billing lock.
///
/// # Errors
///
/// Returns the conflict of [`refuse_second_plan`] when the user has a plan
/// that can still bill, on their row or at the provider.
async fn purchase<C: BillingCtx>(
    resources: &C,
    user: &User,
    tier: UserTier,
    currency: String,
    body: CheckoutBody,
) -> AppResult<CheckoutRequest> {
    let user_id = user.id;
    let repos = resources.repos();
    let tenant_id = entitlement::checkout_tenant(repos, user_id).await?;
    let existing = repos
        .subscriptions
        .get_subscription_by_user(user_id)
        .await?;
    if let Some(row) = &existing {
        if !row.status.is_over() {
            return Err(refuse_second_plan(row.status.as_str()));
        }
    }
    let provider = resources.billing_provider();
    let held = existing
        .as_ref()
        .filter(|row| row.provider == provider.name());
    let provider_customer_id = held.map(|row| row.provider_customer_id.clone());
    if let Some(customer) = &provider_customer_id {
        refuse_live_plan(resources, user_id, customer).await?;
    }
    let grants = repos.user_cohorts.list_for_user(user_id).await?;
    let now = Timestamp::now();

    Ok(CheckoutRequest {
        promotion: promotion_for(
            resources.admin_config().as_deref(),
            user_id,
            &grants,
            &tier,
            now,
        )
        .await?,
        trial_days: trial_for(&grants, &tier, existing.as_ref(), now),
        tier,
        interval: body.interval,
        currency,
        tenant_id: tenant_id.to_string(),
        user_id: user_id.to_string(),
        success_url: body.success_url,
        cancel_url: body.cancel_url,
        ended_subscription_id: held.and_then(|row| row.provider_subscription_id.clone()),
        // A customer the provider already knows keeps the email it has there.
        customer_email: match &provider_customer_id {
            Some(_) => None,
            None => Some(user.email.clone()),
        },
        provider_customer_id,
        locale: user_locale(Some(user)),
    })
}

/// Refuse a purchase while `customer` has a plan at the provider that can
/// still bill, whatever the user's row says: a webhook can be late or lost,
/// and a second plan is a second invoice.
async fn refuse_live_plan<C: BillingCtx>(
    resources: &C,
    user_id: Uuid,
    customer: &str,
) -> AppResult<()> {
    let live = resources.billing_provider().live_plans(customer).await?;
    let Some(plan) = live.first() else {
        return Ok(());
    };
    warn!(
        user_id = %user_id,
        provider_subscription_id = %plan.provider_subscription_id,
        status = %plan.status,
        live_plans = live.len(),
        "the provider still has a live plan for a user whose row holds none; checkout refused",
    );
    Err(refuse_second_plan(&plan.status))
}

/// The conflict a user with a plan in `status` gets instead of a second one:
/// they change, fix or resume it in the portal.
///
/// A 409's message is sanitized off the wire, so the pointer to the portal
/// travels as `details.action`, as `connect_provider` does on the onboarding
/// refusal.
fn refuse_second_plan(status: &str) -> AppError {
    let mut refusal = AppError::already_exists(format!("A subscription in status {status}"));
    refusal.details = Some(Box::new(json!({ "action": "open_billing_portal" })));
    refusal
}

/// Whether the account is a founding coach at `now`.
fn is_founding_coach(grants: &[UserCohortGrant], now: Timestamp) -> bool {
    grants
        .iter()
        .any(|grant| grant.cohort == UserCohort::FoundingCoach && grant.is_active_at(now))
}

/// The offer a purchase of `tier` gets from the buyer's cohorts. Only their
/// members are told it exists: the public plans name no offer.
///
/// An athlete's plan gets the founding offer for any account with an alpha
/// cohort row, past its end date included: the offer is what follows the
/// uncapped alpha window, and the launch window's end ends it (carnet#2026).
/// The coach's plan has an offer of its own, for founding coaches.
async fn promotion_for(
    config: Option<&dyn AdminConfigLookup>,
    user_id: Uuid,
    grants: &[UserCohortGrant],
    tier: &UserTier,
    now: Timestamp,
) -> AppResult<Option<CheckoutPromotion>> {
    Ok(match tier {
        UserTier::AthletePlus | UserTier::AthletePro => {
            if grants.iter().any(|grant| grant.cohort == UserCohort::Alpha) {
                founding_discount(config, user_id, now)
                    .await?
                    .map(CheckoutPromotion::FoundingAthlete)
            } else {
                None
            }
        }
        UserTier::Professional => {
            is_founding_coach(grants, now).then_some(CheckoutPromotion::FoundingCoach)
        }
        UserTier::Starter | UserTier::Enterprise => None,
    })
}

/// The trial a purchase of `tier` starts with: a founding coach's first coach
/// plan has one. A row that shows a coach plan, or the trial every later plan
/// keeps on it, says it was already had.
fn trial_for(
    grants: &[UserCohortGrant],
    tier: &UserTier,
    ended: Option<&Subscription>,
    now: Timestamp,
) -> Option<u32> {
    let first =
        ended.is_none_or(|row| row.plan_tier != UserTier::Professional && row.trial_end.is_none());
    (*tier == UserTier::Professional && first && is_founding_coach(grants, now))
        .then_some(FOUNDING_COACH_TRIAL_DAYS)
}
