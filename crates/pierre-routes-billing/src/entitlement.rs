// ABOUTME: What a subscription entitles — who may check out, which tenant it attaches to, whose tier and plan it moves
// ABOUTME: A tenant's plan follows only its owner's subscription, and checkout stays closed until billing_launch.open is on
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use pierre_config::cohorts::BILLING_OPEN_KEY;
use pierre_core::errors::{AppError, AppResult, ErrorCode};
use pierre_core::models::{Subscription, Tenant, TenantId, TenantPlan, UserTier};
use pierre_database::views::{AuthRepos, UsageRepos};
use pierre_database::RepositoryRegistry;
use pierre_runtime_context::{AdminConfigLookup, ConfigLookupScope};
use serde_json::{json, Value};
use tracing::{error, info};
use uuid::Uuid;

/// Whether `user_id` may buy a plan: `billing_launch.open`, the account's own
/// override first, then the system-wide value. `None` is a visitor who is not
/// signed in, who has only the system-wide one.
///
/// Only a stored `true` opens it. With no configuration service, no such
/// parameter or a value that is not a boolean, billing stays closed.
pub(crate) async fn billing_open(
    config: Option<&dyn AdminConfigLookup>,
    user_id: Option<Uuid>,
) -> AppResult<bool> {
    let Some(config) = config else {
        error!("admin configuration is unavailable; billing stays closed");
        return Ok(false);
    };
    let user = user_id.map(|id| id.to_string());
    let scope = ConfigLookupScope {
        user_id: user.as_deref(),
        tenant_id: None,
    };
    match config.get_value(BILLING_OPEN_KEY, scope).await? {
        Some(Value::Bool(open)) => Ok(open),
        other => {
            error!(value = ?other, "{BILLING_OPEN_KEY} is not a boolean; billing stays closed");
            Ok(false)
        }
    }
}

/// Refuse a purchase while billing is closed to `user_id`.
///
/// `details.reason` is `billing_closed`, which tells it apart from the other
/// 403s a checkout answers.
pub(crate) async fn require_billing_open(
    config: Option<&dyn AdminConfigLookup>,
    user_id: Uuid,
) -> AppResult<()> {
    if billing_open(config, Some(user_id)).await? {
        return Ok(());
    }
    let mut refusal = AppError::new(
        ErrorCode::PermissionDenied,
        "Paid plans are not open for this account",
    );
    refusal.details = Some(Box::new(json!({ "reason": "billing_closed" })));
    Err(refusal)
}

/// The tenant a checkout attaches its subscription to: the one the buyer owns,
/// else the first they belong to ([`Tenant::attribution_tenant`]).
///
/// Not the session's tenant: a buyer working in somebody else's tenant pays
/// for their own account. A user with no tenant has nothing a subscription
/// could attach to, so that is a 404.
pub(crate) async fn checkout_tenant(
    repos: &RepositoryRegistry,
    user_id: Uuid,
) -> AppResult<TenantId> {
    let tenants = repos.tenants.list_for_user(user_id).await?;
    Tenant::attribution_tenant(&tenants, user_id)
        .ok_or_else(|| AppError::not_found("A tenant for this user"))
}

/// Put the subscription's tenant on `plan`, when the subscriber owns it.
///
/// A member's subscription pays for the member: it never changes what
/// everybody else in somebody else's tenant may use, up or down.
async fn set_owned_tenant_plan(
    auth_repos: &AuthRepos,
    provider: &str,
    stored: &Subscription,
    plan: TenantPlan,
) -> AppResult<()> {
    let tenant = auth_repos.tenants.get_by_id(stored.tenant_id).await?;
    if tenant.owner_user_id != stored.user_id {
        info!(
            billing_provider = provider,
            user_id = %stored.user_id,
            tenant_id = %stored.tenant_id,
            "subscriber does not own the tenant; its plan is left as it is",
        );
        return Ok(());
    }
    auth_repos
        .tenants
        .set_plan(stored.tenant_id, plan.as_str())
        .await?;
    Ok(())
}

/// Returns `true` when an admin tier override pins this user's tier, in
/// which case the billing webhook must leave `users.tier` and the tenant
/// plan untouched (the caller still persists the subscription row).
pub(crate) async fn admin_override_blocks_tier_change(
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
        info!(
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
/// subscriptions push their `plan_tier` onto the user, and the plan it buys
/// onto the tenant when they own it; one that has stopped paying for good
/// (canceled, unpaid, expired, paused) takes both back to Starter; any other
/// status (the `past_due` grace window, an `incomplete` first payment) only
/// logs the update.
///
/// `prior` is the user's subscription row before this upsert (`None` when
/// no prior subscription existed). It drives the notify events: an upsert
/// that left the subscription as it was emits none, and `tier_changed`
/// fires only when the tier moved, so a renewal that keeps the same tier
/// does not emit a spurious change.
pub(crate) async fn apply_entitled_tier(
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
        set_owned_tenant_plan(auth_repos, provider, stored, stored.plan_tier.tenant_plan()).await?;
        info!(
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
        info!(
            billing_provider = provider,
            user_id = %stored.user_id,
            status = stored.status.as_str(),
            "billing webhook updated subscription status without tier flip",
        );
    }
    Ok(())
}

/// Take the subscriber, and the tenant they own, back to Starter, the end of
/// a paid tier. `had_tier` says the subscription was entitled before this
/// event, so the tier really moved and `tier_changed` is emitted.
pub(crate) async fn downgrade_to_starter(
    auth_repos: &AuthRepos,
    provider: &str,
    stored: &Subscription,
    had_tier: bool,
) -> AppResult<()> {
    auth_repos
        .users
        .set_tier(stored.user_id, UserTier::Starter)
        .await?;
    set_owned_tenant_plan(auth_repos, provider, stored, TenantPlan::Starter).await?;
    info!(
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

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;

    /// A config service that answers every read with one stored value, or
    /// fails it.
    struct Stored(AppResult<Option<Value>>);

    impl Stored {
        fn answer(&self) -> AppResult<Option<Value>> {
            self.0.as_ref().map_or_else(
                |_| Err(AppError::database("connection reset")),
                |value| Ok(value.clone()),
            )
        }
    }

    #[async_trait]
    impl AdminConfigLookup for Stored {
        async fn get_value(
            &self,
            _key: &str,
            _scope: ConfigLookupScope<'_>,
        ) -> AppResult<Option<Value>> {
            self.answer()
        }

        async fn get_override_value(
            &self,
            _key: &str,
            _scope: ConfigLookupScope<'_>,
        ) -> AppResult<Option<Value>> {
            self.answer()
        }
    }

    #[tokio::test]
    async fn only_a_stored_true_opens_billing() {
        let user = Uuid::new_v4();
        assert!(
            require_billing_open(Some(&Stored(Ok(Some(json!(true))))), user)
                .await
                .is_ok(),
            "bug: an open switch refused a purchase"
        );
        for value in [
            Some(json!(false)),
            Some(json!("true")),
            Some(json!(1)),
            Some(Value::Null),
            None,
        ] {
            let refusal = require_billing_open(Some(&Stored(Ok(value.clone()))), user)
                .await
                .expect_err("a closed switch refuses");
            assert_eq!(
                refusal.details.as_deref(),
                Some(&json!({ "reason": "billing_closed" })),
                "bug: {value:?} was not answered as a closed switch"
            );
        }
        assert!(
            require_billing_open(None, user).await.is_err(),
            "bug: a server with no configuration service sells plans"
        );
    }

    #[tokio::test]
    async fn a_failed_switch_read_refuses_the_purchase() {
        let failing = Stored(Err(AppError::database("connection reset")));
        assert!(
            require_billing_open(Some(&failing), Uuid::new_v4())
                .await
                .is_err(),
            "bug: a purchase went through on a switch nobody could read"
        );
    }
}
