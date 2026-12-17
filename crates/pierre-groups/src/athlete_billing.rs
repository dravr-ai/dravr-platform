// ABOUTME: The count, the cap and the charge for one group owner's athletes under their tenant plan
// ABOUTME: One count feeds both the group allowance check and the per-athlete add-on billed above it
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # Athlete billing
//!
//! A coach brings each athlete into a group of their own, so the groups an
//! owner holds are the athletes they coach. A tier's [`GroupAllowance`] says
//! what happens past the included count: Starter refuses, Professional bills
//! each further athlete on the coach's subscription, Enterprise neither.
//!
//! [`AthleteBilling`] owns the three steps so they cannot disagree: one
//! count of the owner's active groups, read by both
//! [`ensure_room`](AthleteBilling::ensure_room), the cap, and
//! [`sync`](AthleteBilling::sync), the charge. [`extra_athletes_on`] answers
//! the same count for a subscription, for what else it buys: the coach's
//! monthly reply pool grows with each athlete charged.

use std::fmt;
use std::sync::Arc;

use pierre_core::billing::{BillingProvider, ExtraAthletesRequest};
use pierre_core::errors::{AppError, AppResult, ErrorCode};
use pierre_core::models::{Subscription, SubscriptionStatus, TenantId, TenantPlan};
use pierre_core::usage_log::{self, LimitHit};
use pierre_database::repositories::{
    CoachingGroupRepository, SubscriptionsRepository, TenantRepository,
};
use uuid::Uuid;

use crate::creation_policy::GROUP_COACHING_NOT_INCLUDED;
use crate::strategies::tier::{tier_strategy_for, GroupAllowance};

/// What [`AthleteBilling::sync`] did with an owner's per-athlete charge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AthleteCharge {
    /// The billing provider now bills `quantity` athletes above the plan's
    /// included allowance on this subscription (`0` clears the charge).
    Billed {
        /// The subscription the charge sits on.
        provider_subscription_id: String,
        /// Athletes billed above the included allowance.
        quantity: u64,
    },
    /// The owner holds no live subscription with the active billing provider
    /// on this tenant, so nothing was sent; `quantity` is what the plan would
    /// bill.
    Unbilled {
        /// Athletes above the included allowance that no subscription carries.
        quantity: u64,
    },
}

/// The count, the cap and the charge for one owner's athletes.
///
/// Shared (`Arc`) between [`crate::GroupService`], which consults it on every
/// path that adds or removes one of an owner's active groups, and the billing
/// webhook, which re-applies the charge whenever a subscription changes.
pub struct AthleteBilling {
    /// The group repository the registry shares with every service; its
    /// owner count is the one the cap and the charge both read.
    groups: Arc<dyn CoachingGroupRepository>,
    /// Shared registry repository: the tenant plan names the allowance.
    tenants: Arc<dyn TenantRepository>,
    /// Shared registry repository: the owner's subscription the charge sits on.
    subscriptions: Arc<dyn SubscriptionsRepository>,
    /// The process-wide billing provider, shared with the billing routes.
    provider: Arc<dyn BillingProvider>,
}

impl fmt::Debug for AthleteBilling {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AthleteBilling").finish_non_exhaustive()
    }
}

impl AthleteBilling {
    /// Build over the group, tenant and subscription repositories and the
    /// active billing provider.
    #[must_use]
    pub fn new(
        groups: Arc<dyn CoachingGroupRepository>,
        tenants: Arc<dyn TenantRepository>,
        subscriptions: Arc<dyn SubscriptionsRepository>,
        provider: Arc<dyn BillingProvider>,
    ) -> Self {
        Self {
            groups,
            tenants,
            subscriptions,
            provider,
        }
    }

    /// The active groups `owner_id` holds on `tenant_id`: the count the
    /// allowance check reads and the per-athlete charge bills.
    ///
    /// # Errors
    ///
    /// Returns a database error if the count fails.
    async fn active_groups(&self, owner_id: Uuid, tenant_id: TenantId) -> AppResult<i64> {
        active_groups(self.groups.as_ref(), owner_id, tenant_id).await
    }

    /// Refuse a group creation `allowance` does not cover.
    ///
    /// [`GroupAllowance::Disabled`] refuses every creation without counting:
    /// the plan includes no group coaching. The creation paths have already
    /// refused such a plan through
    /// [`refuses_group_coaching`](crate::creation_policy::refuses_group_coaching),
    /// so this is the defence behind that gate, not a second decision.
    ///
    /// Below the included count every other tier admits the group. At or above it,
    /// [`GroupAllowance::Capped`] refuses, and [`GroupAllowance::BilledAbove`]
    /// admits it only when the owner has an entitled coach subscription on
    /// this tenant to bill the extra athlete to — without one, an athlete's
    /// own plan included, the included count is a cap.
    ///
    /// # Errors
    ///
    /// Returns [`ErrorCode::PermissionDenied`] for a plan without group
    /// coaching, an `invalid_input` error naming the allowance when the
    /// creation is refused, or a database error on failure.
    pub async fn ensure_room(
        &self,
        owner_id: Uuid,
        tenant_id: TenantId,
        allowance: GroupAllowance,
    ) -> AppResult<()> {
        let included = match allowance {
            GroupAllowance::Unlimited => return Ok(()),
            GroupAllowance::Disabled => {
                return Err(AppError::new(
                    ErrorCode::PermissionDenied,
                    GROUP_COACHING_NOT_INCLUDED,
                ))
            }
            GroupAllowance::Capped(count) | GroupAllowance::BilledAbove(count) => count,
        };
        let held = self.active_groups(owner_id, tenant_id).await?;
        let limit = i64::try_from(included).unwrap_or(i64::MAX);
        if held < limit {
            return Ok(());
        }

        if matches!(allowance, GroupAllowance::BilledAbove(_)) {
            let billable =
                self.subscription(owner_id, tenant_id)
                    .await?
                    .is_some_and(|subscription| {
                        subscription.is_entitled() && sold_to_a_coach(&subscription)
                    });
            if billable {
                return Ok(());
            }
            log_allowance_reached(owner_id, tenant_id, held, limit);
            return Err(AppError::invalid_input(format!(
                "Group limit reached ({included} included). Each athlete above {included} is \
                 billed on an active subscription; start one to add more."
            )));
        }

        log_allowance_reached(owner_id, tenant_id, held, limit);
        Err(AppError::invalid_input(format!(
            "Group limit reached ({included}). Upgrade your plan for more groups."
        )))
    }

    /// Bill the owner's current athletes above their plan's allowance.
    ///
    /// Reads the tenant plan and the owner's count of active groups, and
    /// sends the absolute count above the included allowance to the billing
    /// provider on the owner's live subscription. A plan with no per-athlete
    /// charge sends zero, which clears an add-on a previous plan left behind,
    /// and so does an athlete's own subscription, whatever the tenant's plan.
    ///
    /// The owner's billing is locked from the count to the charge, so of two
    /// group changes at once the later count is the one billed. The caller
    /// must not hold that lock.
    ///
    /// # Errors
    ///
    /// Returns a database error, or the billing provider's error when it
    /// refuses the charge.
    pub async fn sync(&self, owner_id: Uuid, tenant_id: TenantId) -> AppResult<AthleteCharge> {
        let _guard = self.subscriptions.lock_billing(owner_id).await?;
        let above_allowance = athletes_above_allowance(
            self.groups.as_ref(),
            self.tenants.as_ref(),
            owner_id,
            tenant_id,
        )
        .await?;

        let live = self
            .subscription(owner_id, tenant_id)
            .await?
            .filter(|subscription| still_billing(subscription.status));
        let quantity = if live.as_ref().is_none_or(sold_to_a_coach) {
            above_allowance
        } else {
            0
        };
        let charged = live.and_then(|subscription| {
            let id = subscription.provider_subscription_id?;
            Some((subscription.provider_customer_id, id))
        });
        let Some((provider_customer_id, provider_subscription_id)) = charged else {
            return Ok(AthleteCharge::Unbilled { quantity });
        };

        self.provider
            .set_extra_athletes(&ExtraAthletesRequest {
                provider_customer_id,
                provider_subscription_id: provider_subscription_id.clone(),
                quantity,
            })
            .await?;
        Ok(AthleteCharge::Billed {
            provider_subscription_id,
            quantity,
        })
    }

    /// The owner's subscription on this tenant with the active billing
    /// provider, when the provider has assigned it a subscription id.
    async fn subscription(
        &self,
        owner_id: Uuid,
        tenant_id: TenantId,
    ) -> AppResult<Option<Subscription>> {
        let provider = self.provider.name();
        Ok(self
            .subscriptions
            .get_subscription_by_user(owner_id)
            .await?
            .filter(|subscription| {
                subscription.tenant_id == tenant_id
                    && subscription.provider == provider
                    && subscription.provider_subscription_id.is_some()
            }))
    }
}

/// The active groups `owner_id` holds on `tenant_id`.
async fn active_groups(
    groups: &dyn CoachingGroupRepository,
    owner_id: Uuid,
    tenant_id: TenantId,
) -> AppResult<i64> {
    groups.count_groups_for_owner(owner_id, tenant_id).await
}

/// The athletes `owner_id` coaches on `tenant_id` above what its plan
/// includes; zero for a plan that charges for none.
async fn athletes_above_allowance(
    groups: &dyn CoachingGroupRepository,
    tenants: &dyn TenantRepository,
    owner_id: Uuid,
    tenant_id: TenantId,
) -> AppResult<u64> {
    let plan = tenants.get_by_id(tenant_id).await?.plan;
    let held = active_groups(groups, owner_id, tenant_id).await?;
    Ok(tier_strategy_for(&plan)
        .group_allowance()
        .billed_athletes(held))
}

/// The athletes charged above the included allowance on `subscription`, the
/// quantity [`AthleteBilling::sync`] sends for it: zero once the provider has
/// stopped invoicing it, and for an athlete's own plan.
///
/// # Errors
///
/// Returns a database error if the plan or the count cannot be read.
pub async fn extra_athletes_on(
    groups: &dyn CoachingGroupRepository,
    tenants: &dyn TenantRepository,
    subscription: &Subscription,
) -> AppResult<u64> {
    if !still_billing(subscription.status) || !sold_to_a_coach(subscription) {
        return Ok(0);
    }
    athletes_above_allowance(
        groups,
        tenants,
        subscription.user_id,
        subscription.tenant_id,
    )
    .await
}

/// Whether the provider still invoices a subscription in this status, so a
/// charge set on it lands on an invoice. A canceled, expired or paused
/// subscription has no further invoice.
const fn still_billing(status: SubscriptionStatus) -> bool {
    !matches!(
        status,
        SubscriptionStatus::Canceled
            | SubscriptionStatus::IncompleteExpired
            | SubscriptionStatus::Paused
    )
}

/// Whether `subscription` is a coach's plan, which alone carries a charge for
/// each athlete coached. An athlete's plan pays for the athlete, so it buys
/// what a Starter tenant holds and no seat past it.
const fn sold_to_a_coach(subscription: &Subscription) -> bool {
    match subscription.plan_tier.tenant_plan() {
        TenantPlan::Starter => false,
        TenantPlan::Professional | TenantPlan::Enterprise => true,
    }
}

/// Log a group creation the owner's plan allowance refused.
fn log_allowance_reached(owner_id: Uuid, tenant_id: TenantId, held: i64, limit: i64) {
    let user_id = owner_id.to_string();
    let tenant_id = tenant_id.to_string();
    usage_log::limit_reached(&LimitHit {
        user_id: &user_id,
        tenant_id: Some(&tenant_id),
        limit_type: "group_allowance",
        current: held,
        limit,
        surface: "groups",
    });
}

#[cfg(test)]
mod tests {
    use pierre_test_support::log_capture::{capture_target, drain};

    use super::*;

    #[test]
    fn only_ended_subscriptions_stop_billing() {
        assert!(still_billing(SubscriptionStatus::Active));
        assert!(still_billing(SubscriptionStatus::Trialing));
        assert!(still_billing(SubscriptionStatus::PastDue));
        assert!(still_billing(SubscriptionStatus::Unpaid));
        assert!(still_billing(SubscriptionStatus::Incomplete));
        assert!(!still_billing(SubscriptionStatus::Canceled));
        assert!(!still_billing(SubscriptionStatus::IncompleteExpired));
        assert!(!still_billing(SubscriptionStatus::Paused));
    }

    /// A refused group creation is logged with the owner, the groups they
    /// hold and their plan's allowance (carnet#1630).
    #[test]
    fn a_refused_allowance_is_logged_with_the_owner_and_count() {
        let (events, _guard) = capture_target(usage_log::TARGET);
        let owner_id = Uuid::new_v4();
        log_allowance_reached(owner_id, TenantId::generate(), 3, 3);
        let lines = drain(&events);
        assert_eq!(lines.len(), 1, "one line per refusal: {lines:?}");
        let line = &lines[0];
        assert_eq!(line.get("user_id"), Some(&owner_id.to_string()));
        assert_eq!(
            line.get("limit_type").map(String::as_str),
            Some("group_allowance")
        );
        assert_eq!(line.get("current").map(String::as_str), Some("3"));
        assert_eq!(line.get("limit").map(String::as_str), Some("3"));
    }
}
