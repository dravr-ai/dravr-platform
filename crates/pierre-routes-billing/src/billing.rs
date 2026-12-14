// ABOUTME: Provider-agnostic billing routes — checkout, portal, webhook, subscription, invoices
// ABOUTME: Dispatches via Arc<dyn BillingProvider>; concrete impls live in dravr-{stripe,revenuecat,...} repos
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use std::collections::HashMap;
use std::str::FromStr;
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Json as AxumJson, Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use dravr_tronc::dates::Timestamp;
use pierre_core::billing::{
    BillingEvent, CheckoutPromotion, CheckoutRequest, CheckoutResponse, Invoice, PortalRequest,
    PortalResponse, SubscriptionEventPayload, WebhookPayload,
};
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::{
    Subscription, SubscriptionStatus, TenantId, TierQuotaConfig, UserCohort, UserTier,
};
use pierre_database::views::{AuthRepos, UsageRepos};
use pierre_middleware::extractors::AuthenticatedUser;
use pierre_runtime_context::{resolve_tenant, BillingCtx, MiddlewareCtx, TenantMode};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tracing::{error, field, info, instrument, Span};
use uuid::Uuid;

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
    /// Plan tier — `starter`, `professional`, `enterprise`.
    pub plan_tier: String,
    /// Period start (RFC3339).
    pub current_period_start: Option<String>,
    /// Period end (RFC3339).
    pub current_period_end: Option<String>,
    /// True when cancellation is scheduled at the period end.
    pub cancel_at_period_end: bool,
}

/// Wire body of `POST /api/billing/checkout`.
///
/// Carries only what the client legitimately chooses — the plan and the
/// redirect targets. The user and tenant the checkout is for come from the
/// bearer token, never from the body: until 2026-09-18 the handler
/// deserialized [`CheckoutRequest`] straight off the wire, so any caller
/// could start a checkout that attached a paid tier to another user's
/// tenant (carnet#458). Unknown keys are ignored, so a body that still
/// names a `user_id` or `tenant_id` cannot override the token.
#[derive(Debug, Deserialize)]
pub struct CheckoutBody {
    /// Plan tier the user is upgrading to (`starter` / `professional` /
    /// `enterprise`).
    pub tier: String,
    /// Where the provider redirects on a successful checkout.
    pub success_url: String,
    /// Where the provider redirects when the user cancels checkout.
    pub cancel_url: String,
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

/// One plan in the `GET /api/billing/plans` comparison catalog.
///
/// Derived from [`TierQuotaConfig`] so the plan-picker UI shows exactly the
/// caps the server enforces — no second copy of the numbers in the frontend
/// to drift from enforcement. Prices are intentionally absent (set in the
/// provider dashboard, surfaced at checkout).
#[derive(Debug, Clone, Serialize)]
pub struct PlanView {
    /// Tier slug — `starter`, `professional`, `enterprise`.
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
    /// Monthly USD spend included before metered overage. `None` when the
    /// tier has no overage billing (Starter, Enterprise).
    pub included_usd: Option<f64>,
}

/// Container for `GET /api/billing/plans`.
#[derive(Debug, Clone, Serialize)]
pub struct PlansResponse {
    /// Plans ordered Starter → Professional → Enterprise.
    pub plans: Vec<PlanView>,
}

/// Build a [`PlanView`] from a tier's [`TierQuotaConfig`].
fn plan_view(tier: &UserTier) -> PlanView {
    let q = TierQuotaConfig::for_tier(tier);
    PlanView {
        tier: tier.as_str().to_owned(),
        label: tier.display_name().to_owned(),
        unlimited: matches!(tier, UserTier::Enterprise),
        daily_messages: q.daily_messages,
        daily_tokens: q.daily_tokens,
        max_active_agents: q.max_active_agents,
        daily_tool_calls: q.daily_tool_calls,
        included_usd: if q.monthly_cost_cap_usd.is_finite() {
            Some(q.monthly_cost_cap_usd)
        } else {
            None
        },
    }
}

/// The plan-comparison catalog, ordered Starter → Professional → Enterprise.
///
/// Single source for the plan-picker UI; the caps come straight from
/// [`TierQuotaConfig`] so displayed limits always match enforcement.
///
/// LIMITATION(registre#1062): `plan_catalog` lists Starter, Professional and Enterprise only — no athlete Plus plan and no extra-reply metering.
///
/// ```
/// let plans = pierre_routes_billing::plan_catalog();
/// assert_eq!(plans.len(), 3);
/// assert_eq!(plans[0].tier, "starter");
/// assert_eq!(plans[0].daily_messages, 50);
/// assert_eq!(plans[1].tier, "professional");
/// assert_eq!(plans[1].included_usd, Some(50.0));
/// assert!(plans[2].unlimited);
/// assert_eq!(plans[2].included_usd, None);
/// ```
#[must_use]
pub fn plan_catalog() -> Vec<PlanView> {
    vec![
        plan_view(&UserTier::Starter),
        plan_view(&UserTier::Professional),
        plan_view(&UserTier::Enterprise),
    ]
}

/// Build the billing router.
///
/// Each handler that acts for a user takes [`AuthenticatedUser`], so the
/// bearer token — never the request body — names the user and tenant a
/// checkout, portal, subscription or invoice request is for.
/// `/webhooks/{provider}` carries no user token; it is authenticated by the
/// provider's signature check inside `parse_webhook`. `/api/billing/plans`
/// is public tier metadata.
pub fn billing_routes<C>() -> Router<Arc<C>>
where
    C: BillingCtx + MiddlewareCtx,
{
    Router::new()
        .route("/api/billing/checkout", post(checkout::<C>))
        .route("/api/billing/portal", post(portal::<C>))
        .route("/api/billing/subscription", get(get_subscription::<C>))
        .route("/api/billing/invoices", get(list_invoices::<C>))
        .route("/api/billing/plans", get(plans))
        .route("/webhooks/{provider}", post(webhook::<C>))
}

/// `GET /api/billing/plans` — the static plan-comparison catalog.
///
/// Pure tier metadata (no provider call, no per-user state), so the
/// plan-picker can render before any subscription exists.
async fn plans() -> Json<PlansResponse> {
    Json(PlansResponse {
        plans: plan_catalog(),
    })
}

/// The tenant a billing action applies to, selected by the canonical resolver.
///
/// That is the tenant the session names when the user belongs to it, otherwise the user's first membership — the same
/// resolution `GET /api/users/me/quota` uses. A user with no tenant at all has nothing a
/// subscription could attach to, so that is a 404.
async fn resolve_tenant_id<C: BillingCtx + MiddlewareCtx>(
    resources: &Arc<C>,
    auth: &AuthenticatedUser,
) -> AppResult<String> {
    resolve_tenant(resources, auth, TenantMode::Optional)
        .await?
        .map(|tenant_id| tenant_id.to_string())
        .ok_or_else(|| AppError::not_found("user has no active tenant"))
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

/// `POST /api/billing/checkout` — create a hosted-checkout session for the
/// authenticated user on their active tenant.
#[instrument(
    skip(resources, auth, body),
    fields(
        route = "billing_checkout",
        user_id = field::Empty,
        tenant_id = field::Empty,
        tier = field::Empty,
    )
)]
async fn checkout<C: BillingCtx + MiddlewareCtx>(
    State(resources): State<Arc<C>>,
    auth: AuthenticatedUser,
    AxumJson(body): AxumJson<CheckoutBody>,
) -> AppResult<Json<CheckoutResponse>> {
    // A purchase is the account owner's to make, never an admin's acting as
    // them (carnet#1634).
    auth.refuse_impersonation(
        BillingCtx::repos(resources.as_ref()).admin_audit.as_ref(),
        "start a billing checkout",
    )
    .await?;
    let origins = resources.billing_return_origins();
    require_return_origin(&body.success_url, origins)?;
    require_return_origin(&body.cancel_url, origins)?;
    let tenant_id = resolve_tenant_id(&resources, &auth).await?;

    // One live subscription per user: a second checkout would bill twice, so
    // a user whose subscription still exists at the provider manages it in
    // the portal instead. A returning subscriber keeps their customer.
    let existing = BillingCtx::repos(resources.as_ref())
        .subscriptions
        .get_subscription_by_user(auth.user_id)
        .await?;
    if let Some(row) = &existing {
        if still_live(row.status) {
            // A 409's message is sanitized off the wire, so the pointer to
            // the portal travels as `details.action`, as `connect_provider`
            // does on the onboarding refusal.
            let mut refusal = AppError::already_exists(format!(
                "A subscription in status {}",
                row.status.as_str()
            ));
            refusal.details = Some(Box::new(json!({ "action": "open_billing_portal" })));
            return Err(refusal);
        }
    }
    let provider_name = resources.billing_provider().name();
    let provider_customer_id = existing
        .filter(|row| row.provider == provider_name)
        .map(|row| row.provider_customer_id);
    let promotion = checkout_promotion(resources.as_ref(), auth.user_id).await?;

    let req = CheckoutRequest {
        tier: body.tier,
        tenant_id,
        user_id: auth.user_id.to_string(),
        success_url: body.success_url,
        cancel_url: body.cancel_url,
        provider_customer_id,
        promotion,
    };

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
        "checkout started"
    );
    Ok(Json(resp))
}

/// The offer a checkout applies for `user_id`, read from their cohorts.
///
/// Any account with an alpha cohort row gets the founding offer, past its
/// end date included: the offer is what follows the uncapped alpha
/// window, and its own expiry at the provider ends it (carnet#2026).
async fn checkout_promotion<C: BillingCtx>(
    resources: &C,
    user_id: Uuid,
) -> AppResult<Option<CheckoutPromotion>> {
    let grants = BillingCtx::repos(resources)
        .user_cohorts
        .list_for_user(user_id)
        .await?;
    Ok(grants
        .iter()
        .any(|grant| grant.cohort == UserCohort::Alpha)
        .then_some(CheckoutPromotion::Founding50))
}

/// Whether a subscription in `status` still exists at the provider, so a new
/// checkout would open a second one: everything but a canceled or expired
/// subscription. An unpaid or paused one is fixed or resumed in the portal,
/// not replaced. An `incomplete` one is still waiting on its first payment,
/// which can yet succeed and bill; and a checkout reuses the customer, whose
/// one `subscriptions` row the first subscription's later expiry would
/// otherwise overwrite, taking the tier back from a user the second pays for.
const fn still_live(status: SubscriptionStatus) -> bool {
    !matches!(
        status,
        SubscriptionStatus::Canceled | SubscriptionStatus::IncompleteExpired
    )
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
/// An empty list names no origin to hold the redirect to, so it is not
/// restricted; the web-app origins a server configures always hold its
/// issuer's whenever that parses.
fn require_return_origin(url: &str, origins: &[String]) -> AppResult<()> {
    if origins.is_empty() {
        return Ok(());
    }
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
    let row = own_subscription(resources.as_ref(), auth.user_id).await?;
    let req = PortalRequest {
        provider_customer_id: row.provider_customer_id,
        return_url: body.return_url,
    };
    let resp = resources.billing_provider().open_portal(&req).await?;
    Ok(Json(resp))
}

/// `GET /api/billing/subscription` — current authenticated user reads
/// its `subscriptions` row; 404 when none exists yet.
async fn get_subscription<C: BillingCtx + MiddlewareCtx>(
    State(resources): State<Arc<C>>,
    auth: AuthenticatedUser,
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

/// `POST /webhooks/{provider}` — provider-agnostic webhook receiver.
///
/// Routes the raw body to the active [`pierre_core::billing::BillingProvider`]
/// for signature verification + payload normalization, then applies the
/// resulting [`BillingEvent`] to the repositories. Idempotency is enforced
/// via the `billing_events` table keyed on `(provider, event_id)`.
async fn webhook<C: BillingCtx>(
    State(resources): State<Arc<C>>,
    Path(provider_slug): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> AppResult<Response> {
    let expected = resources.billing_provider().name();
    if provider_slug != expected {
        return Err(AppError::not_found(format!(
            "no billing provider matches webhook slug '{provider_slug}'",
        )));
    }

    let header_map: HashMap<String, String> = headers
        .iter()
        .map(|(k, v)| {
            (
                k.as_str().to_ascii_lowercase(),
                String::from_utf8_lossy(v.as_bytes()).into_owned(),
            )
        })
        .collect();

    let envelope = resources
        .billing_provider()
        .parse_webhook(WebhookPayload {
            headers: &header_map,
            body: &body,
        })
        .await?;

    let repos = resources.repos().as_ref();
    if repos
        .subscriptions
        .is_billing_event_processed(expected, &envelope.event_id)
        .await?
    {
        tracing::info!(
            billing_provider = expected,
            event_id = envelope.event_id,
            event_type = envelope.event_type,
            "skipping replay of already-processed billing event",
        );
        return Ok((StatusCode::OK, "ok").into_response());
    }

    tracing::info!(
        billing_provider = expected,
        event_id = envelope.event_id,
        event_type = envelope.event_type,
        "dispatching billing webhook",
    );

    let auth_repos = repos.auth_repos();
    let usage_repos = repos.usage_repos();
    let applied = dispatch_billing_event(
        &auth_repos,
        &usage_repos,
        expected,
        envelope.occurred_at,
        &envelope.event,
    )
    .await?;

    // A superseded event changed nothing, so there is no charge to re-apply.
    if let (EventOutcome::Applied, BillingEvent::SubscriptionUpserted(payload)) =
        (applied, &envelope.event)
    {
        bill_subscriber_athletes(resources.as_ref(), payload).await;
    }

    usage_repos
        .subscriptions
        .mark_billing_event_processed(expected, &envelope.event_id, &envelope.event_type)
        .await?;

    Ok((StatusCode::OK, "ok").into_response())
}

/// Re-apply the subscriber's per-athlete charge after their subscription was
/// created or changed.
///
/// A new subscription starts billing the athletes the coach already holds
/// above the plan's allowance (chat-bound groups never stopped at it), and a
/// plan change re-prices the charge or clears it. The charge is absolute, so
/// this also converges one a failed group-side update left behind. It is
/// logged rather than failed: the subscription row above has landed, and a
/// provider retry of the whole event must not hinge on the add-on.
async fn bill_subscriber_athletes<C: BillingCtx>(
    resources: &C,
    payload: &SubscriptionEventPayload,
) {
    let Some(athlete_billing) = resources.athlete_billing() else {
        return;
    };
    // `dispatch_billing_event` parsed both ids before it wrote the row, so
    // they are well-formed here.
    let (Ok(user_id), Ok(tenant_id)) = (
        Uuid::parse_str(&payload.user_id),
        TenantId::parse_str(&payload.tenant_id),
    ) else {
        return;
    };
    match athlete_billing.sync(user_id, tenant_id).await {
        Ok(charge) => info!(
            user_id = %user_id,
            tenant_id = %tenant_id,
            charge = ?charge,
            "per-athlete charge re-applied after a subscription change"
        ),
        Err(e) => error!(
            user_id = %user_id,
            tenant_id = %tenant_id,
            error = %e,
            "failed to re-apply the per-athlete charge after a subscription change"
        ),
    }
}

/// What dispatching one provider event did to the subscription it names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventOutcome {
    /// The event was written (or, for an ignored event, needed nothing).
    Applied,
    /// The subscription row had already applied a newer event, or is
    /// canceled and the event would have revived it, so nothing was written
    /// and no tier moved (carnet#993).
    Superseded,
}

/// Apply a normalized [`BillingEvent`] that happened at `occurred_at` (the
/// provider's clock) to the repositories.
///
/// Providers deliver events out of order and retry failed deliveries for
/// days, so an event older than the one the subscription row last applied is
/// refused rather than written, and a canceled subscription is never
/// re-activated by an update for the same provider subscription.
///
/// Public so integration tests can drive the dispatch path without
/// reconstructing the signed-webhook layer (signature verification is
/// the [`pierre_core::billing::BillingProvider`] impl's responsibility,
/// not the platform's).
///
/// # Errors
///
/// Returns an error if any underlying repository write fails or the
/// event references a subscription row that does not exist.
pub async fn dispatch_billing_event(
    auth_repos: &AuthRepos,
    usage_repos: &UsageRepos,
    provider: &str,
    occurred_at: Timestamp,
    event: &BillingEvent,
) -> AppResult<EventOutcome> {
    match event {
        BillingEvent::SubscriptionUpserted(payload) => {
            handle_subscription_upsert(auth_repos, usage_repos, provider, occurred_at, payload)
                .await
        }
        BillingEvent::SubscriptionCanceled {
            provider_subscription_id,
            canceled_at,
        } => {
            handle_subscription_canceled(
                auth_repos,
                usage_repos,
                provider,
                occurred_at,
                provider_subscription_id,
                *canceled_at,
            )
            .await
        }
        BillingEvent::PaymentFailed {
            provider_subscription_id,
        } => {
            handle_payment_failed(usage_repos, provider, occurred_at, provider_subscription_id)
                .await
        }
        BillingEvent::Ignored => Ok(EventOutcome::Applied),
    }
}

/// Log an event the subscription row refused as superseded. `subscription`
/// is the provider's subscription id, or its customer id when the event names
/// no subscription (the row is keyed on the customer).
fn log_superseded(provider: &str, occurred_at: Timestamp, subscription: &str) {
    tracing::warn!(
        billing_provider = provider,
        occurred_at = %occurred_at,
        subscription,
        "billing event superseded by a newer one or a cancellation; nothing written",
    );
}

/// Returns `true` when an admin tier override pins this user's tier, in
/// which case the billing webhook must leave `users.tier` and the tenant
/// plan untouched (the caller still persists the subscription row).
async fn admin_override_blocks_tier_change(
    usage_repos: &UsageRepos,
    provider: &str,
    user_id: Uuid,
) -> AppResult<bool> {
    if usage_repos
        .user_tier_overrides
        .get(user_id)
        .await?
        .is_some()
    {
        tracing::info!(
            billing_provider = provider,
            user_id = %user_id,
            "admin tier override in effect — skipping webhook tier change",
        );
        return Ok(true);
    }
    Ok(false)
}

/// Whether an upsert left the subscription's identity, status, tier and
/// billing period as they were.
///
/// The provider re-sends the subscription whenever any part of it moves,
/// including a line-item quantity the platform does not store: the
/// per-athlete add-on follows a coach's athlete count, so every athlete added
/// or removed above the plan's allowance comes back as one of these.
fn subscription_unchanged(prior: &Subscription, stored: &Subscription) -> bool {
    prior.provider == stored.provider
        && prior.provider_customer_id == stored.provider_customer_id
        && prior.provider_subscription_id == stored.provider_subscription_id
        && prior.status == stored.status
        && prior.plan_tier == stored.plan_tier
        && prior.current_period_start == stored.current_period_start
        && prior.current_period_end == stored.current_period_end
        && prior.cancel_at_period_end == stored.cancel_at_period_end
        && prior.canceled_at == stored.canceled_at
        && prior.trial_end == stored.trial_end
}

/// Emit the analytics notify events for an entitled subscription upsert:
/// `checkout.completed` unless the upsert left the subscription as it was
/// (see [`subscription_unchanged`]), plus `tier_changed` when the
/// entitled tier differs from the prior one.
///
/// The webhook runs outside any user-scoped handler span, so `user_id` /
/// `tenant_id` are passed inline rather than read from the enclosing span.
fn notify_entitlement(stored: &Subscription, prior: Option<&Subscription>) {
    if prior.is_some_and(|prior| subscription_unchanged(prior, stored)) {
        return;
    }
    let prior_tier = prior.map(|prior| &prior.plan_tier);
    info!(
        target: "notify",
        event = "checkout.completed",
        user_id = %stored.user_id,
        tenant_id = %stored.tenant_id,
        tier = %stored.plan_tier.as_str(),
        "checkout completed"
    );
    // Emit tier_changed only when the entitled tier actually differs from the
    // prior tier, so renewals at the same tier stay quiet.
    if prior_tier != Some(&stored.plan_tier) {
        let from = prior_tier.map_or_else(|| UserTier::Starter.as_str(), UserTier::as_str);
        info!(
            target: "notify",
            event = "tier_changed",
            user_id = %stored.user_id,
            tenant_id = %stored.tenant_id,
            from = %from,
            to = %stored.plan_tier.as_str(),
            "subscription tier changed"
        );
    }
}

/// Apply (or skip) the tier flip for an upserted subscription: entitled
/// subscriptions push their `plan_tier` onto the user and tenant; one that has
/// stopped paying for good (canceled, unpaid, expired, paused) takes the user
/// and tenant back to Starter; any other status (the `past_due` grace window,
/// an `incomplete` first payment) only logs the update.
///
/// `prior` is the user's subscription row before this upsert (`None` when
/// no prior subscription existed). It drives the notify events: an upsert
/// that left the subscription as it was emits none, and `tier_changed`
/// fires only when the tier moved, so a renewal that keeps the same tier
/// does not emit a spurious change.
async fn apply_entitled_tier(
    auth_repos: &AuthRepos,
    provider: &str,
    stored: &Subscription,
    prior: Option<&Subscription>,
) -> AppResult<()> {
    if stored.is_entitled() {
        auth_repos
            .users
            .set_tier(stored.user_id, stored.plan_tier.clone())
            .await?;
        auth_repos
            .tenants
            .set_plan(stored.tenant_id, stored.plan_tier.as_str())
            .await?;
        tracing::info!(
            billing_provider = provider,
            user_id = %stored.user_id,
            tenant_id = %stored.tenant_id,
            tier = stored.plan_tier.as_str(),
            "billing webhook applied tier change",
        );
        notify_entitlement(stored, prior);
    } else if stored.status.ends_entitlement() {
        let had_tier = prior.is_some_and(Subscription::is_entitled);
        downgrade_to_starter(auth_repos, provider, stored, had_tier).await?;
    } else {
        tracing::info!(
            billing_provider = provider,
            user_id = %stored.user_id,
            status = stored.status.as_str(),
            "billing webhook updated subscription status without tier flip",
        );
    }
    Ok(())
}

/// Take the subscriber and their tenant back to Starter, the end of a paid
/// tier. `had_tier` says the subscription was entitled before this event, so
/// the tier really moved and `tier_changed` is emitted.
async fn downgrade_to_starter(
    auth_repos: &AuthRepos,
    provider: &str,
    stored: &Subscription,
    had_tier: bool,
) -> AppResult<()> {
    auth_repos
        .users
        .set_tier(stored.user_id, UserTier::Starter)
        .await?;
    auth_repos
        .tenants
        .set_plan(stored.tenant_id, UserTier::Starter.as_str())
        .await?;
    tracing::info!(
        billing_provider = provider,
        user_id = %stored.user_id,
        tenant_id = %stored.tenant_id,
        status = stored.status.as_str(),
        "billing subscription ended — downgraded to starter",
    );
    if had_tier && stored.plan_tier != UserTier::Starter {
        info!(
            target: "notify",
            event = "tier_changed",
            user_id = %stored.user_id,
            tenant_id = %stored.tenant_id,
            from = %stored.plan_tier.as_str(),
            to = %UserTier::Starter.as_str(),
            "subscription tier changed"
        );
    }
    Ok(())
}

async fn handle_subscription_upsert(
    auth_repos: &AuthRepos,
    usage_repos: &UsageRepos,
    provider: &str,
    occurred_at: Timestamp,
    payload: &SubscriptionEventPayload,
) -> AppResult<EventOutcome> {
    let tenant_id = TenantId::parse_str(&payload.tenant_id)
        .map_err(|e| AppError::invalid_input(format!("invalid tenant_id metadata: {e}")))?;
    let user_id = Uuid::parse_str(&payload.user_id)
        .map_err(|e| AppError::invalid_input(format!("invalid user_id metadata: {e}")))?;
    let plan_tier = UserTier::from_str(&payload.plan_tier)
        .map_err(|e| AppError::invalid_input(format!("invalid plan_tier metadata: {e}")))?;
    let status =
        SubscriptionStatus::from_str(&payload.status).unwrap_or(SubscriptionStatus::Incomplete);

    // Capture the user's existing subscription (if any) before the upsert
    // overwrites it, so apply_entitled_tier can tell a genuine tier change
    // apart from a same-tier renewal for the `tier_changed` event, and an
    // update that left the subscription as it was from a real one.
    let prior = usage_repos
        .subscriptions
        .get_subscription_by_user(user_id)
        .await?;

    let now = Timestamp::now();
    let sub = Subscription {
        id: Uuid::new_v4(),
        tenant_id,
        user_id,
        provider: provider.to_owned(),
        provider_customer_id: payload.provider_customer_id.clone(),
        provider_subscription_id: payload.provider_subscription_id.clone(),
        status,
        plan_tier,
        current_period_start: payload.current_period_start,
        current_period_end: payload.current_period_end,
        cancel_at_period_end: payload.cancel_at_period_end,
        canceled_at: payload.canceled_at,
        trial_end: payload.trial_end,
        metadata: payload.metadata.clone(),
        created_at: now,
        updated_at: now,
        last_event_at: Some(occurred_at),
    };
    let Some(stored) = usage_repos.subscriptions.upsert_subscription(&sub).await? else {
        log_superseded(
            provider,
            occurred_at,
            payload
                .provider_subscription_id
                .as_deref()
                .unwrap_or(&payload.provider_customer_id),
        );
        return Ok(EventOutcome::Superseded);
    };

    // The subscription row is updated above; the tier flip is gated on the
    // absence of an admin override.
    if admin_override_blocks_tier_change(usage_repos, provider, stored.user_id).await? {
        return Ok(EventOutcome::Applied);
    }

    apply_entitled_tier(auth_repos, provider, &stored, prior.as_ref()).await?;
    Ok(EventOutcome::Applied)
}

async fn handle_subscription_canceled(
    auth_repos: &AuthRepos,
    usage_repos: &UsageRepos,
    provider: &str,
    occurred_at: Timestamp,
    provider_subscription_id: &str,
    canceled_at: Option<Timestamp>,
) -> AppResult<EventOutcome> {
    let mut existing = usage_repos
        .subscriptions
        .get_subscription_by_provider_subscription_id(provider, provider_subscription_id)
        .await?
        .ok_or_else(|| {
            AppError::not_found(format!(
                "subscription {provider_subscription_id} not found for cancel event",
            ))
        })?;
    let had_tier = existing.is_entitled();
    existing.status = SubscriptionStatus::Canceled;
    existing.canceled_at = canceled_at
        .or(existing.canceled_at)
        .or_else(|| Some(Timestamp::now()));
    existing.updated_at = Timestamp::now();
    existing.last_event_at = Some(occurred_at);
    let Some(stored) = usage_repos
        .subscriptions
        .upsert_subscription(&existing)
        .await?
    else {
        log_superseded(provider, occurred_at, provider_subscription_id);
        return Ok(EventOutcome::Superseded);
    };

    // The subscription row is marked canceled above; a cancel event must
    // not downgrade a user whose tier is pinned by an admin override.
    if admin_override_blocks_tier_change(usage_repos, provider, stored.user_id).await? {
        return Ok(EventOutcome::Applied);
    }

    downgrade_to_starter(auth_repos, provider, &stored, had_tier).await?;
    Ok(EventOutcome::Applied)
}

async fn handle_payment_failed(
    usage_repos: &UsageRepos,
    provider: &str,
    occurred_at: Timestamp,
    provider_subscription_id: &str,
) -> AppResult<EventOutcome> {
    let mut existing = usage_repos
        .subscriptions
        .get_subscription_by_provider_subscription_id(provider, provider_subscription_id)
        .await?
        .ok_or_else(|| {
            AppError::not_found(format!(
                "subscription {provider_subscription_id} not found for payment_failed event",
            ))
        })?;
    existing.status = SubscriptionStatus::PastDue;
    existing.updated_at = Timestamp::now();
    existing.last_event_at = Some(occurred_at);
    if usage_repos
        .subscriptions
        .upsert_subscription(&existing)
        .await?
        .is_none()
    {
        log_superseded(provider, occurred_at, provider_subscription_id);
        return Ok(EventOutcome::Superseded);
    }
    tracing::warn!(
        billing_provider = provider,
        provider_subscription_id,
        user_id = %existing.user_id,
        "billing payment failed — subscription marked past_due",
    );
    Ok(EventOutcome::Applied)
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
    fn an_empty_origin_list_does_not_restrict_the_redirect() {
        assert!(
            require_return_origin("https://app.example/billing", &[]).is_ok(),
            "bug: an empty origin list refused a redirect it has nothing to hold to"
        );
    }

    #[test]
    fn only_an_ended_subscription_lets_a_new_checkout_through() {
        for status in [
            SubscriptionStatus::Trialing,
            SubscriptionStatus::Active,
            SubscriptionStatus::PastDue,
            SubscriptionStatus::Unpaid,
            SubscriptionStatus::Paused,
            SubscriptionStatus::Incomplete,
        ] {
            assert!(
                still_live(status),
                "bug: {status:?} still exists at the provider and let a second checkout through"
            );
        }
        for status in [
            SubscriptionStatus::Canceled,
            SubscriptionStatus::IncompleteExpired,
        ] {
            assert!(
                !still_live(status),
                "bug: {status:?} has ended and still blocked a new checkout"
            );
        }
    }
}
