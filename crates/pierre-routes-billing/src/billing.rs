// ABOUTME: Provider-agnostic billing routes — checkout, portal, resume, webhook, subscription, invoices, plans
// ABOUTME: Dispatches via Arc<dyn BillingProvider>; concrete impls live in dravr-{stripe,revenuecat,...} repos
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use std::sync::Arc;

use axum::extract::{Json as AxumJson, State};
use axum::routing::{get, post};
use axum::{Json, Router};
use dravr_tronc::dates::Timestamp;
use pierre_core::billing::{Invoice, PortalRequest, PortalResponse, ResumeResponse};
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::{Subscription, SubscriptionStatus};
use pierre_middleware::extractors::{AuthenticatedUser, AwaitingApprovalUser};
use pierre_runtime_context::{BillingCtx, MiddlewareCtx};
use pierre_services::user_approval::ApprovalNotifierSource;
use serde::{Deserialize, Serialize};
use tracing::info;
use uuid::Uuid;

use crate::checkout::checkout;
use crate::extra_replies::{get_extra_replies, put_extra_replies};
use crate::plan_step::{get_plan_step, put_plan_step};
use crate::plans::plans;
use crate::webhook::webhook;

/// `GET /api/billing/subscription` view returned to the frontend.
///
/// Mirrors the row shape but exposes only string-typed fields the UI
/// needs to render the Current Plan card.
#[derive(Debug, Serialize)]
pub struct SubscriptionView {
    /// Subscription row id.
    pub id: String,
    /// Tenant the subscription belongs to.
    pub tenant_id: String,
    /// User who initiated the upgrade.
    pub user_id: String,
    /// Provider slug (`stripe`, `revenuecat`, `dummy`, …).
    pub provider: String,
    /// Provider-side customer identifier.
    pub provider_customer_id: String,
    /// Provider-side subscription identifier (when one exists).
    pub provider_subscription_id: Option<String>,
    /// Lifecycle status mirrored from the provider.
    pub status: String,
    /// Plan tier slug, as [`UserTier::as_str`] spells it.
    pub plan_tier: String,
    /// Period start (RFC3339).
    pub current_period_start: Option<String>,
    /// Period end (RFC3339).
    pub current_period_end: Option<String>,
    /// True when cancellation is scheduled at the period end.
    pub cancel_at_period_end: bool,
}

/// Wire body of `POST /api/billing/portal`.
///
/// The provider customer is read from the caller's own `subscriptions`
/// row, so a body cannot open another customer's portal by naming its id.
#[derive(Debug, Deserialize)]
pub struct PortalBody {
    /// Where the provider redirects when the user closes the portal.
    pub return_url: String,
}

/// Container for `GET /api/billing/invoices`.
#[derive(Debug, Serialize)]
pub struct InvoicesResponse {
    /// Invoice rows for the customer, newest first.
    pub invoices: Vec<Invoice>,
}

/// Build the billing router.
///
/// Each handler that acts for a user takes [`AuthenticatedUser`], so the
/// bearer token — never the request body — names the user a checkout, portal,
/// resume, subscription, invoice or extra replies request is for. The
/// checkout, the subscription read and the plan step take
/// [`AwaitingApprovalUser`] instead: an account still awaiting approval
/// chooses and pays for its plan before it is let in (carnet#1062).
/// `/webhooks/{provider}` carries no user token; it is authenticated by the
/// provider's signature check inside `parse_webhook`. `/api/billing/plans`
/// is public: what is sold, at which price.
pub fn billing_routes<C>() -> Router<Arc<C>>
where
    C: BillingCtx + MiddlewareCtx + ApprovalNotifierSource,
{
    Router::new()
        .route("/api/billing/checkout", post(checkout::<C>))
        .route("/api/billing/portal", post(portal::<C>))
        .route("/api/billing/resume", post(resume::<C>))
        .route("/api/billing/subscription", get(get_subscription::<C>))
        .route("/api/billing/invoices", get(list_invoices::<C>))
        .route("/api/billing/plans", get(plans::<C>))
        // LIMITATION(registre#1062): /api/billing/extra-replies has no caller in this tree until the plans page reads and sets it
        .route(
            "/api/billing/extra-replies",
            get(get_extra_replies::<C>).put(put_extra_replies::<C>),
        )
        // LIMITATION(registre#1062): /api/billing/plan-step has no caller in this tree until the web's plan step reads and sets it
        .route(
            "/api/billing/plan-step",
            get(get_plan_step::<C>).put(put_plan_step::<C>),
        )
        .route("/webhooks/{provider}", post(webhook::<C>))
}

/// The caller's own `subscriptions` row. Returns 404 when no row exists
/// rather than fabricating a free-tier shell, so the frontend can drive
/// the upgrade flow off a clean signal.
async fn own_subscription<C: BillingCtx>(resources: &C, user_id: Uuid) -> AppResult<Subscription> {
    BillingCtx::repos(resources)
        .subscriptions
        .get_subscription_by_user(user_id)
        .await?
        .ok_or_else(|| {
            AppError::not_found(
                "no subscription record yet — run /api/billing/checkout to create one",
            )
        })
}

/// The `scheme://host[:port]` a URL starts with, lowercased, or `None` for
/// anything that is not an absolute `http` or `https` URL.
fn url_origin(url: &str) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    let scheme = scheme.to_ascii_lowercase();
    if scheme != "https" && scheme != "http" {
        return None;
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    // userinfo would let `https://app.dravr.ai@evil.test` read as the app.
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    Some(format!("{scheme}://{}", authority.to_ascii_lowercase()))
}

/// Refuse a redirect the provider would send the user to unless it lands on
/// one of `origins`.
///
/// An empty list accepts none: a server none of whose configured origins
/// parses sends nobody to a page it cannot tell is its own.
pub(crate) fn require_return_origin(url: &str, origins: &[String]) -> AppResult<()> {
    let allowed = url_origin(url).is_some_and(|origin| {
        origins
            .iter()
            .filter_map(|allowed| url_origin(allowed.trim_end_matches('/')))
            .any(|allowed| allowed == origin)
    });
    if allowed {
        Ok(())
    } else {
        Err(AppError::invalid_input(
            "the return URL must point at this app",
        ))
    }
}

/// `POST /api/billing/portal` — create a hosted-portal session for the
/// customer on the authenticated user's own subscription row.
async fn portal<C: BillingCtx + MiddlewareCtx>(
    State(resources): State<Arc<C>>,
    auth: AuthenticatedUser,
    AxumJson(body): AxumJson<PortalBody>,
) -> AppResult<Json<PortalResponse>> {
    // The portal session signs in to the owner's billing account and outlives
    // an admin's support session (carnet#1634).
    auth.refuse_impersonation(
        BillingCtx::repos(resources.as_ref()).admin_audit.as_ref(),
        "open the billing portal",
    )
    .await?;
    require_return_origin(&body.return_url, resources.billing_return_origins())?;
    let _guard = BillingCtx::repos(resources.as_ref())
        .subscriptions
        .lock_billing(auth.user_id)
        .await?;
    let row = own_subscription(resources.as_ref(), auth.user_id).await?;
    let req = PortalRequest {
        provider_customer_id: row.provider_customer_id,
        return_url: body.return_url,
    };
    let resp = resources.billing_provider().open_portal(&req).await?;
    Ok(Json(resp))
}

/// `POST /api/billing/resume` — start the caller's own plan again after its
/// trial ended with no card.
///
/// The provider never does it by itself: the subscriber adds a card in the
/// portal, then asks for this. It stays open while billing is closed, since
/// the plan is already theirs. The tier comes back with the provider's
/// webhook once the plan is active, not with this answer.
async fn resume<C: BillingCtx + MiddlewareCtx>(
    State(resources): State<Arc<C>>,
    auth: AuthenticatedUser,
) -> AppResult<Json<ResumeResponse>> {
    // It starts charging the owner's card, which is theirs to decide
    // (carnet#1634).
    auth.refuse_impersonation(
        BillingCtx::repos(resources.as_ref()).admin_audit.as_ref(),
        "resume a paused plan",
    )
    .await?;
    let _guard = BillingCtx::repos(resources.as_ref())
        .subscriptions
        .lock_billing(auth.user_id)
        .await?;
    let held = own_subscription(resources.as_ref(), auth.user_id).await?;
    if held.status != SubscriptionStatus::Paused {
        return Err(AppError::invalid_input(format!(
            "A plan in status {} is not paused",
            held.status.as_str()
        )));
    }
    let plan = held
        .provider_subscription_id
        .ok_or_else(|| AppError::not_found("a plan to resume"))?;
    let resumed = resources.billing_provider().resume(&plan).await?;
    info!(
        user_id = %auth.user_id,
        provider_subscription_id = %plan,
        status = %resumed.status,
        "a subscriber asked to resume their paused plan",
    );
    Ok(Json(resumed))
}

/// `GET /api/billing/subscription` — current authenticated user reads
/// its `subscriptions` row; 404 when none exists yet.
///
/// A pending account reads it too: it paid before it was let in, and waits
/// for the payment to activate it.
async fn get_subscription<C: BillingCtx + MiddlewareCtx>(
    State(resources): State<Arc<C>>,
    auth: AwaitingApprovalUser,
) -> AppResult<Json<SubscriptionView>> {
    let row = own_subscription(resources.as_ref(), auth.user_id).await?;
    Ok(Json(SubscriptionView {
        id: row.id.to_string(),
        tenant_id: row.tenant_id.to_string(),
        user_id: row.user_id.to_string(),
        provider: row.provider,
        provider_customer_id: row.provider_customer_id,
        provider_subscription_id: row.provider_subscription_id,
        status: row.status.as_str().to_owned(),
        plan_tier: row.plan_tier.as_str().to_owned(),
        current_period_start: row.current_period_start.map(Timestamp::to_rfc3339),
        current_period_end: row.current_period_end.map(Timestamp::to_rfc3339),
        cancel_at_period_end: row.cancel_at_period_end,
    }))
}

/// `GET /api/billing/invoices` — proxy through to the provider's invoice
/// listing for the customer attached to the user's subscription row.
async fn list_invoices<C: BillingCtx + MiddlewareCtx>(
    State(resources): State<Arc<C>>,
    auth: AuthenticatedUser,
) -> AppResult<Json<InvoicesResponse>> {
    let row = BillingCtx::repos(resources.as_ref())
        .subscriptions
        .get_subscription_by_user(auth.user_id)
        .await?
        .ok_or_else(|| {
            AppError::not_found(
                "no subscription on file — invoices are only available after a successful checkout",
            )
        })?;
    let invoices = resources
        .billing_provider()
        .list_invoices(&row.provider_customer_id)
        .await?;
    Ok(Json(InvoicesResponse { invoices }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn origins() -> Vec<String> {
        vec![
            "https://app.dravr.ai/".to_owned(),
            "https://dravr-frontend.example.run.app".to_owned(),
        ]
    }

    #[test]
    fn a_return_url_on_a_configured_origin_is_accepted() {
        for url in [
            "https://app.dravr.ai/billing?upgrade=success",
            "https://APP.dravr.ai",
            "https://dravr-frontend.example.run.app/settings#billing",
        ] {
            assert!(
                require_return_origin(url, &origins()).is_ok(),
                "bug: {url} lands on a configured origin and was refused"
            );
        }
    }

    #[test]
    fn a_return_url_elsewhere_is_refused() {
        for url in [
            "https://evil.test/billing",
            "https://app.dravr.ai.evil.test/billing",
            "https://app.dravr.ai@evil.test/billing",
            "http://app.dravr.ai/billing",
            "javascript:alert(1)",
            "/billing",
            "",
        ] {
            assert!(
                require_return_origin(url, &origins()).is_err(),
                "bug: {url} leaves the configured origins and was accepted"
            );
        }
    }

    #[test]
    fn no_configured_origin_accepts_no_redirect() {
        assert!(
            require_return_origin("https://app.example/billing", &[]).is_err(),
            "bug: a server with no known origin redirects a buyer anywhere"
        );
    }
}
