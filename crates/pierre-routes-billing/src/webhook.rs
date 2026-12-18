// ABOUTME: The billing webhook receiver and the dispatcher that applies a provider event
// ABOUTME: Events apply once, in the order the provider dated them; a second live plan never overwrites the first
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use std::collections::HashMap;
use std::str::FromStr;
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use dravr_tronc::dates::Timestamp;
use pierre_core::billing::{BillingEvent, SubscriptionEventPayload, WebhookPayload};
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::{Subscription, SubscriptionStatus, TenantId, UserTier};
use pierre_database::views::{AuthRepos, UsageRepos};
use pierre_runtime_context::BillingCtx;
use pierre_services::payment_activation;
use pierre_services::reply_overage::{
    self, ExtrasApplied, ExtrasEvent, ExtrasRepos, OverageInputs,
};
use pierre_services::user_approval::ApprovalNotifierSource;
use tracing::{error, info, warn};
use uuid::Uuid;

use crate::entitlement;

/// `POST /webhooks/{provider}` — provider-agnostic webhook receiver.
///
/// Routes the raw body to the active [`pierre_core::billing::BillingProvider`]
/// for signature verification + payload normalization, then applies the
/// resulting [`BillingEvent`] to the repositories. Idempotency is enforced
/// via the `billing_events` table keyed on `(provider, event_id)`.
pub(crate) async fn webhook<C: BillingCtx + ApprovalNotifierSource>(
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
        info!(
            billing_provider = expected,
            event_id = envelope.event_id,
            event_type = envelope.event_type,
            "skipping replay of already-processed billing event",
        );
        return Ok((StatusCode::OK, "ok").into_response());
    }

    info!(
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

    // An event that could not be applied is answered, so the provider does not
    // send it for days, and not recorded, so a person who fixed what it lacked
    // can send it again from the provider's dashboard.
    if applied == EventOutcome::NotApplied {
        return Ok((StatusCode::OK, "ok").into_response());
    }

    // A superseded event changed nothing, so there is nothing to follow it.
    if applied == EventOutcome::Applied {
        Box::pin(follow_applied_event(resources.as_ref(), &envelope.event)).await?;
    }

    usage_repos
        .subscriptions
        .mark_billing_event_processed(expected, &envelope.event_id, &envelope.event_type)
        .await?;

    Ok((StatusCode::OK, "ok").into_response())
}

/// What an applied event sets off before it is recorded: the athletes a
/// subscriber pays for are billed, the payer's extras converge, and the account
/// a plan pays for is activated.
async fn follow_applied_event<C: BillingCtx + ApprovalNotifierSource>(
    resources: &C,
    event: &BillingEvent,
) -> AppResult<()> {
    if let BillingEvent::SubscriptionUpserted(payload) = event {
        bill_subscriber_athletes(resources, payload).await;
    }
    if let Some(user_id) = extras_payer(event) {
        Box::pin(converge_extras(resources, user_id)).await;
    }
    // Last before the event is recorded: a failure answers non-2xx, and the
    // provider's retry runs the charge and the extras above again, both
    // idempotent.
    if let BillingEvent::SubscriptionUpserted(payload) = event {
        Box::pin(activate_paid_account(resources, payload)).await?;
    }
    Ok(())
}

/// Activate the account an applied plan event pays for, and give a coach seat its roles.
///
/// [`payment_activation::activate_on_payment`] reads the stored plan row
/// rather than the event. A superseded or unapplied event never reaches
/// here, so neither does a second plan refused as billing twice.
///
/// # Errors
///
/// What the activation could not finish, which the webhook passes on so the
/// provider retries the event: an approval put back, an account still
/// pending after a lost write, or a failed read or write.
async fn activate_paid_account<C: BillingCtx + ApprovalNotifierSource>(
    resources: &C,
    payload: &SubscriptionEventPayload,
) -> AppResult<()> {
    let user_id = parse_user_id(&payload.user_id)?;
    let notifier = resources.approval_notifier();
    let activation = payment_activation::activate_on_payment(
        resources.repos().as_ref(),
        notifier.as_deref(),
        user_id,
    )
    .await?;
    info!(
        user_id = %user_id,
        activation = activation.as_str(),
        "account standing settled after a plan event"
    );
    Ok(())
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

/// The payer whose extra replies an applied event may move: the plan's
/// owner on a plan's change or end, the payer of an extras subscription.
fn extras_payer(event: &BillingEvent) -> Option<Uuid> {
    let user_id = match event {
        BillingEvent::SubscriptionUpserted(payload) => &payload.user_id,
        BillingEvent::SubscriptionCanceled { user_id, .. }
        | BillingEvent::ExtrasChanged { user_id, .. } => user_id,
        BillingEvent::PaymentFailed { .. } | BillingEvent::Ignored => return None,
    };
    Uuid::parse_str(user_id).ok()
}

/// Move the payer's extra replies to what their plan now calls for: close
/// what it no longer sells, open what it does.
///
/// Runs after the event's own lock hold, which already stopped the sales the
/// change ended (`reply_overage::stop_sales_locked`), so a failure here is
/// logged and left to the sweep: the provider half is all it can miss.
async fn converge_extras<C: BillingCtx>(resources: &C, user_id: Uuid) {
    let config = resources.admin_config();
    let inputs = OverageInputs {
        repos: resources.repos().as_ref(),
        provider: resources.billing_provider().as_ref(),
        admin_config: config.as_deref(),
    };
    match reply_overage::converge(&inputs, user_id, Timestamp::now()).await {
        Ok(state) => info!(
            user_id = %user_id,
            state = %state,
            "extra replies moved after a billing event"
        ),
        Err(e) => error!(
            user_id = %user_id,
            error = %e,
            "extra replies could not be moved after a billing event; the sweep tries again"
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
    /// The event is about a subscription the platform does not act on: it
    /// names no account here, no plan the catalogue knows or no status the
    /// platform knows, is a second live plan of the same user, or is a failed
    /// payment that took no tier. The reason is logged and nothing was
    /// written.
    NotApplied,
}

/// Apply a normalized [`BillingEvent`] that happened at `occurred_at` (the
/// provider's clock) to the repositories.
///
/// Providers deliver events out of order and retry failed deliveries for
/// days, so an event older than the one the subscription row last applied is
/// refused rather than written, and a canceled subscription is never
/// re-activated by an update for the same provider subscription.
///
/// The user's billing is locked while their row is read and written, so two
/// events for one user are never decided from the same row. The caller must
/// not hold that lock.
///
/// Public so integration tests can drive the dispatch path without
/// reconstructing the signed-webhook layer (signature verification is
/// the [`pierre_core::billing::BillingProvider`] impl's responsibility,
/// not the platform's).
///
/// # Errors
///
/// Returns an error if any underlying repository write fails, the event's
/// metadata is malformed, or a plan is canceled whose row does not exist yet:
/// the provider then sends the event again.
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
            user_id,
            canceled_at,
        } => {
            handle_subscription_canceled(
                auth_repos,
                usage_repos,
                provider,
                occurred_at,
                (provider_subscription_id, parse_user_id(user_id)?),
                *canceled_at,
            )
            .await
        }
        BillingEvent::PaymentFailed {
            provider_subscription_id,
        } => {
            handle_payment_failed(
                auth_repos,
                usage_repos,
                provider,
                occurred_at,
                provider_subscription_id,
            )
            .await
        }
        BillingEvent::ExtrasChanged {
            provider_subscription_id,
            provider_customer_id,
            user_id,
            status,
            price_key,
            current_period_start,
            current_period_end,
        } => {
            let event = ExtrasEvent {
                provider_subscription_id: provider_subscription_id.as_str(),
                provider_customer_id: provider_customer_id.as_str(),
                user_id: parse_user_id(user_id)?,
                status: status.as_str(),
                price_key: price_key.as_deref(),
                current_period_start: *current_period_start,
                current_period_end: *current_period_end,
            };
            let repos = ExtrasRepos::of_views(auth_repos, usage_repos);
            let applied =
                reply_overage::apply_extras_status(&repos, provider, &event, occurred_at).await?;
            Ok(match applied {
                ExtrasApplied::Stored
                | ExtrasApplied::Adopted
                | ExtrasApplied::Expected
                | ExtrasApplied::Ended => EventOutcome::Applied,
                ExtrasApplied::Superseded | ExtrasApplied::Unclaimed => EventOutcome::Superseded,
            })
        }
        BillingEvent::Ignored => Ok(EventOutcome::Applied),
    }
}

/// Stop selling extra replies the plan just changed no longer calls for, in
/// the lock hold of the event that changed it, so no reply is sold at a price
/// or on a plan that is gone. The caller holds the user's billing lock.
async fn stop_extras_sales(
    auth_repos: &AuthRepos,
    usage_repos: &UsageRepos,
    user_id: Uuid,
) -> AppResult<()> {
    let repos = ExtrasRepos::of_views(auth_repos, usage_repos);
    reply_overage::stop_sales_locked(&repos, user_id, Timestamp::now()).await
}

/// Log an event the subscription row refused as superseded. `subscription`
/// is the provider's subscription id, or its customer id when the event names
/// no subscription (the row is keyed on the customer).
fn log_superseded(provider: &str, occurred_at: Timestamp, subscription: &str) {
    warn!(
        billing_provider = provider,
        occurred_at = %occurred_at,
        subscription,
        "billing event superseded by a newer one or a cancellation; nothing written",
    );
}

/// The user an event's metadata names.
fn parse_user_id(user_id: &str) -> AppResult<Uuid> {
    Uuid::parse_str(user_id)
        .map_err(|e| AppError::invalid_input(format!("invalid user_id metadata: {e}")))
}

/// Whether the user an event names has an account here.
///
/// One provider account can serve several environments, and an event can
/// follow the deletion of the account it names. Neither has a tier to move, so
/// it is logged and taken: refused, the provider would send it for days.
async fn has_account(
    auth_repos: &AuthRepos,
    provider: &str,
    user_id: Uuid,
    subscription: Option<&str>,
) -> AppResult<bool> {
    if auth_repos.users.get_global(user_id).await?.is_some() {
        return Ok(true);
    }
    error!(
        billing_provider = provider,
        user_id = %user_id,
        subscription,
        "a billing event names no account on this server; nothing was changed",
    );
    Ok(false)
}

/// What becomes of the user's row when an event names another subscription.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OtherSubscription {
    /// The row's subscription is over, or never started: the event's takes
    /// its place.
    Replaces,
    /// The row's subscription still exists but gives no tier, and the event's
    /// is paid: it takes the row, and the first is left to a person.
    ReplacesUnpaid,
    /// The event's subscription gives nothing the row does not have.
    LeavesRow,
    /// Both can bill the user for a plan. The first keeps the row.
    BillsTwice,
}

/// Decide between the subscription on the user's row, in status `held`, and
/// another one an event puts in status `arriving`.
const fn weigh_other(held: SubscriptionStatus, arriving: SubscriptionStatus) -> OtherSubscription {
    match held {
        SubscriptionStatus::Canceled | SubscriptionStatus::IncompleteExpired => {
            OtherSubscription::Replaces
        }
        _ if arriving.is_over() => OtherSubscription::LeavesRow,
        SubscriptionStatus::Incomplete => OtherSubscription::Replaces,
        _ if matches!(arriving, SubscriptionStatus::Incomplete) => OtherSubscription::LeavesRow,
        SubscriptionStatus::Unpaid | SubscriptionStatus::Paused if arriving.is_entitled() => {
            OtherSubscription::ReplacesUnpaid
        }
        SubscriptionStatus::Trialing
        | SubscriptionStatus::Active
        | SubscriptionStatus::PastDue
        | SubscriptionStatus::Unpaid
        | SubscriptionStatus::Paused => OtherSubscription::BillsTwice,
    }
}

/// Whether the subscription an event names may write the user's row, which
/// holds `prior`. `Some` is the outcome of one that may not.
fn refuse_other_subscription(
    provider: &str,
    occurred_at: Timestamp,
    payload: &SubscriptionEventPayload,
    status: SubscriptionStatus,
    prior: &Subscription,
) -> Option<EventOutcome> {
    let arriving = payload.provider_subscription_id.as_deref()?;
    let held = prior.provider_subscription_id.as_deref()?;
    if arriving == held {
        // A first payment settles once: an `incomplete` arriving after any
        // other status was sent before it, in the same second. A resume
        // settles the same way: it is announced as still `paused` and then as
        // paid or past due, and only a trial is ever paused, so a `paused` of
        // the second that ended the pause was sent before it.
        let sent_before = match status {
            SubscriptionStatus::Incomplete => prior.status != status,
            SubscriptionStatus::Paused => {
                prior.last_event_at == Some(occurred_at)
                    && matches!(
                        prior.status,
                        SubscriptionStatus::Active | SubscriptionStatus::PastDue
                    )
            }
            _ => false,
        };
        if sent_before {
            log_superseded(provider, occurred_at, arriving);
            return Some(EventOutcome::Superseded);
        }
        return None;
    }
    match weigh_other(prior.status, status) {
        OtherSubscription::Replaces => None,
        OtherSubscription::ReplacesUnpaid => {
            error!(
                billing_provider = provider,
                user_id = %prior.user_id,
                first_subscription = held,
                first_status = prior.status.as_str(),
                second_subscription = arriving,
                "a user bought a second plan while an unpaid one still exists; the paid one is in \
                 force and the first must be ended at the provider",
            );
            None
        }
        OtherSubscription::LeavesRow => {
            log_superseded(provider, occurred_at, arriving);
            Some(EventOutcome::Superseded)
        }
        OtherSubscription::BillsTwice => {
            error!(
                billing_provider = provider,
                user_id = %prior.user_id,
                first_subscription = held,
                first_status = prior.status.as_str(),
                second_subscription = arriving,
                second_status = status.as_str(),
                "a user has two plans the provider can bill; the first keeps the row and the \
                 second must be ended, and refunded if it was paid, at the provider",
            );
            Some(EventOutcome::NotApplied)
        }
    }
}

/// The tier of the plan an event describes: the price it bills, else the tier
/// already stored for the same subscription, else the plan it was bought as.
///
/// The stored tier stands between the two because a subscriber keeps a price
/// the catalogue has since replaced, and the purchase can name a plan they
/// switched away from in the portal.
fn plan_tier_of(
    payload: &SubscriptionEventPayload,
    prior: Option<&Subscription>,
) -> Option<UserTier> {
    payload
        .billed_tier
        .clone()
        .or_else(|| {
            prior
                .filter(|row| {
                    row.provider_subscription_id.is_some()
                        && row.provider_subscription_id == payload.provider_subscription_id
                })
                .map(|row| row.plan_tier.clone())
        })
        .or_else(|| payload.purchased_tier.clone())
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
    let user_id = parse_user_id(&payload.user_id)?;
    let subscription = payload.provider_subscription_id.as_deref();
    let Ok(status) = SubscriptionStatus::from_str(&payload.status) else {
        error!(
            billing_provider = provider,
            user_id = %user_id,
            subscription,
            status = %payload.status,
            "a subscription is in a status the platform does not know; nothing was changed",
        );
        return Ok(EventOutcome::NotApplied);
    };
    if !has_account(auth_repos, provider, user_id, subscription).await? {
        return Ok(EventOutcome::NotApplied);
    }
    let _guard = usage_repos.subscriptions.lock_billing(user_id).await?;

    // Capture the user's existing subscription (if any) before the upsert
    // overwrites it, so apply_entitled_tier can tell a genuine tier change
    // apart from a same-tier renewal for the `tier_changed` event, and an
    // update that left the subscription as it was from a real one.
    let prior = usage_repos
        .subscriptions
        .get_subscription_by_user(user_id)
        .await?;
    if let Some(outcome) = prior
        .as_ref()
        .and_then(|prior| refuse_other_subscription(provider, occurred_at, payload, status, prior))
    {
        return Ok(outcome);
    }
    let Some(plan_tier) = plan_tier_of(payload, prior.as_ref()) else {
        error!(
            billing_provider = provider,
            user_id = %user_id,
            subscription,
            status = status.as_str(),
            "a subscription bills no plan the price catalogue knows; nothing was changed",
        );
        return Ok(EventOutcome::NotApplied);
    };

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
        // Kept through every later plan: the one sign that the account's one
        // free trial was had (`checkout::trial_for`).
        trial_end: payload
            .trial_end
            .or_else(|| prior.as_ref().and_then(|row| row.trial_end)),
        metadata: payload.metadata.clone(),
        created_at: now,
        updated_at: now,
        last_event_at: Some(occurred_at),
    };
    let Some(stored) = usage_repos.subscriptions.upsert_subscription(&sub).await? else {
        log_superseded(
            provider,
            occurred_at,
            subscription.unwrap_or(&payload.provider_customer_id),
        );
        return Ok(EventOutcome::Superseded);
    };

    // Before the override's early return: a pinned tier still stops the
    // extra replies the plan no longer sells.
    stop_extras_sales(auth_repos, usage_repos, stored.user_id).await?;

    // The subscription row is updated above; the tier flip is gated on the
    // absence of an admin override.
    if entitlement::admin_override_blocks_tier_change(usage_repos, provider, stored.user_id).await?
    {
        return Ok(EventOutcome::Applied);
    }

    entitlement::apply_entitled_tier(auth_repos, provider, &stored, prior.as_ref()).await?;
    Ok(EventOutcome::Applied)
}

async fn handle_subscription_canceled(
    auth_repos: &AuthRepos,
    usage_repos: &UsageRepos,
    provider: &str,
    occurred_at: Timestamp,
    (provider_subscription_id, user_id): (&str, Uuid),
    canceled_at: Option<Timestamp>,
) -> AppResult<EventOutcome> {
    let subscription = Some(provider_subscription_id);
    if !has_account(auth_repos, provider, user_id, subscription).await? {
        return Ok(EventOutcome::NotApplied);
    }
    let _guard = usage_repos.subscriptions.lock_billing(user_id).await?;
    let Some(mut existing) = usage_repos
        .subscriptions
        .get_subscription_by_provider_subscription_id(provider, provider_subscription_id)
        .await?
    else {
        return cancel_without_a_row(
            auth_repos,
            usage_repos,
            provider,
            occurred_at,
            provider_subscription_id,
            user_id,
        )
        .await;
    };
    // The user's row is the one written last. When that is another live plan,
    // under another customer, this one was replaced: ending it takes no tier,
    // and its row must not become the latest again.
    let replaced = usage_repos
        .subscriptions
        .get_subscription_by_user(user_id)
        .await?
        .is_some_and(|row| row.id != existing.id && !row.status.is_over());
    let had_tier = existing.is_entitled();
    existing.status = SubscriptionStatus::Canceled;
    existing.canceled_at = canceled_at
        .or(existing.canceled_at)
        .or_else(|| Some(Timestamp::now()));
    if !replaced {
        existing.updated_at = Timestamp::now();
    }
    existing.last_event_at = Some(occurred_at);
    let Some(stored) = usage_repos
        .subscriptions
        .upsert_subscription(&existing)
        .await?
    else {
        log_superseded(provider, occurred_at, provider_subscription_id);
        return Ok(EventOutcome::Superseded);
    };
    stop_extras_sales(auth_repos, usage_repos, user_id).await?;
    if replaced {
        info!(
            billing_provider = provider,
            provider_subscription_id,
            user_id = %user_id,
            "a replaced plan ended; the plan in force is left as it is",
        );
        return Ok(EventOutcome::Applied);
    }

    // The subscription row is marked canceled above; a cancel event must
    // not downgrade a user whose tier is pinned by an admin override.
    if entitlement::admin_override_blocks_tier_change(usage_repos, provider, stored.user_id).await?
    {
        return Ok(EventOutcome::Applied);
    }

    entitlement::downgrade_to_starter(auth_repos, provider, &stored, had_tier).await?;
    Ok(EventOutcome::Applied)
}

/// The end of a plan no row holds.
///
/// A user whose row holds another plan, live or ended since, loses nothing:
/// this one was replaced, or was a second one that never reached the row.
///
/// # Errors
///
/// Returns not-found when no such row explains it: the event overtook the one
/// that creates the row, and the provider sends it again.
async fn cancel_without_a_row(
    auth_repos: &AuthRepos,
    usage_repos: &UsageRepos,
    provider: &str,
    occurred_at: Timestamp,
    provider_subscription_id: &str,
    user_id: Uuid,
) -> AppResult<EventOutcome> {
    stop_extras_sales(auth_repos, usage_repos, user_id).await?;
    let replaced = usage_repos
        .subscriptions
        .get_subscription_by_user(user_id)
        .await?
        .is_some_and(|row| {
            !row.status.is_over() || row.last_event_at.is_some_and(|at| at >= occurred_at)
        });
    if replaced {
        log_superseded(provider, occurred_at, provider_subscription_id);
        return Ok(EventOutcome::Superseded);
    }
    Err(AppError::not_found(format!(
        "subscription {provider_subscription_id} not found for cancel event",
    )))
}

async fn handle_payment_failed(
    auth_repos: &AuthRepos,
    usage_repos: &UsageRepos,
    provider: &str,
    occurred_at: Timestamp,
    provider_subscription_id: &str,
) -> AppResult<EventOutcome> {
    let find = || {
        usage_repos
            .subscriptions
            .get_subscription_by_provider_subscription_id(provider, provider_subscription_id)
    };
    // The event names no user, so the row says whose billing to lock; it is
    // read again once nobody else can be writing it.
    let Some(seen) = find().await? else {
        // Not a plan: an extras subscription's invoice holds its sales, and
        // never marks the plan past due.
        let repos = ExtrasRepos::of_views(auth_repos, usage_repos);
        match reply_overage::extras_payment_failed(
            &repos,
            provider,
            provider_subscription_id,
            occurred_at,
        )
        .await?
        {
            Some(ExtrasApplied::Superseded) => return Ok(EventOutcome::Superseded),
            Some(_) => return Ok(EventOutcome::Applied),
            None => {}
        }
        info!(
            billing_provider = provider,
            provider_subscription_id,
            "a payment failed for a subscription no row holds; nothing to mark",
        );
        return Ok(EventOutcome::NotApplied);
    };
    let _guard = usage_repos.subscriptions.lock_billing(seen.user_id).await?;
    let Some(mut existing) = find().await? else {
        return Ok(EventOutcome::NotApplied);
    };
    if !existing.is_entitled() && existing.status != SubscriptionStatus::PastDue {
        // `past_due` is the grace of a plan in force. A first payment, or the
        // one that would end a pause, leaves the status it had.
        info!(
            billing_provider = provider,
            provider_subscription_id,
            user_id = %existing.user_id,
            status = existing.status.as_str(),
            "a payment failed for a plan not in force; its status is left as it is",
        );
        return Ok(EventOutcome::NotApplied);
    }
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
    warn!(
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

    #[test]
    fn a_second_plan_takes_the_row_only_when_the_first_gives_no_tier() {
        use OtherSubscription::{BillsTwice, LeavesRow, Replaces, ReplacesUnpaid};
        use SubscriptionStatus::{
            Active, Canceled, Incomplete, IncompleteExpired, PastDue, Paused, Trialing, Unpaid,
        };
        for (held, arriving, expected) in [
            (Active, Active, BillsTwice),
            (Trialing, Active, BillsTwice),
            (PastDue, Trialing, BillsTwice),
            (Active, PastDue, BillsTwice),
            (Paused, Unpaid, BillsTwice),
            (Paused, Active, ReplacesUnpaid),
            (Unpaid, Trialing, ReplacesUnpaid),
            (Active, Incomplete, LeavesRow),
            (Active, Canceled, LeavesRow),
            (Incomplete, IncompleteExpired, LeavesRow),
            (Incomplete, Active, Replaces),
            (Canceled, Active, Replaces),
            (IncompleteExpired, Incomplete, Replaces),
        ] {
            assert_eq!(
                weigh_other(held, arriving),
                expected,
                "bug: a row in {held:?} meeting another subscription in {arriving:?}"
            );
        }
    }
}
