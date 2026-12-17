// ABOUTME: Provider-agnostic subscription domain model — rows mirrored from any BillingProvider impl
// ABOUTME: Webhook handlers upsert keyed on (provider, provider_customer_id); status mirrors RFC-style lifecycle
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use dravr_tronc::dates::Timestamp;
use serde::{Deserialize, Serialize};
use std::str::FromStr;
use uuid::Uuid;

use crate::models::{TenantId, UserTier};

/// Subscription lifecycle states.
///
/// Provider-agnostic — concrete `BillingProvider` impls map their own
/// status strings into one of these variants. Persisted as TEXT in
/// `SQLite` / TEXT (CHECK) in PG.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubscriptionStatus {
    /// In a free trial window — entitlement granted.
    Trialing,
    /// Paid and current — entitlement granted.
    Active,
    /// Most recent invoice failed; in dunning grace period.
    PastDue,
    /// Cancelled — entitlement revoked at `canceled_at`.
    Canceled,
    /// Initial payment is still pending confirmation.
    Incomplete,
    /// Initial payment never confirmed and the window expired.
    IncompleteExpired,
    /// Past dunning, never recovered.
    Unpaid,
    /// A trial ended with no payment method, so the provider paused the
    /// subscription instead of invoicing it.
    Paused,
}

impl SubscriptionStatus {
    /// Stable string form for DB storage and provider payload comparison.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Trialing => "trialing",
            Self::Active => "active",
            Self::PastDue => "past_due",
            Self::Canceled => "canceled",
            Self::Incomplete => "incomplete",
            Self::IncompleteExpired => "incomplete_expired",
            Self::Unpaid => "unpaid",
            Self::Paused => "paused",
        }
    }

    /// True when the subscription grants access to its plan tier.
    #[must_use]
    pub const fn is_entitled(self) -> bool {
        matches!(self, Self::Trialing | Self::Active)
    }

    /// True while an account on this subscription is on the tier it sells:
    /// entitled, or `past_due`, the dunning grace window that keeps the tier.
    ///
    /// What the account gets by the billing period (its monthly replies, its
    /// billed athletes) follows this and not [`Self::is_entitled`]: a card
    /// that fails once does not move the period or shrink the plan.
    #[must_use]
    pub const fn keeps_tier(self) -> bool {
        self.is_entitled() || matches!(self, Self::PastDue)
    }

    /// True once the subscription has ended at the provider and can never bill
    /// again. Every other status still exists there: an unpaid or paused one is
    /// fixed or resumed, not replaced, and an `incomplete` one is waiting on a
    /// first payment that can yet succeed.
    #[must_use]
    pub const fn is_over(self) -> bool {
        matches!(self, Self::Canceled | Self::IncompleteExpired)
    }

    /// True when the subscription has stopped paying for its tier for good,
    /// so the tier it granted is taken back.
    ///
    /// `past_due` is not one: it is the dunning grace window, which keeps the
    /// tier while the provider retries the payment. `incomplete` is not one
    /// either: it never granted the tier in the first place.
    #[must_use]
    pub const fn ends_entitlement(self) -> bool {
        matches!(
            self,
            Self::Canceled | Self::Unpaid | Self::IncompleteExpired | Self::Paused
        )
    }
}

impl FromStr for SubscriptionStatus {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "trialing" => Ok(Self::Trialing),
            "active" => Ok(Self::Active),
            "past_due" => Ok(Self::PastDue),
            "canceled" => Ok(Self::Canceled),
            "incomplete" => Ok(Self::Incomplete),
            "incomplete_expired" => Ok(Self::IncompleteExpired),
            "unpaid" => Ok(Self::Unpaid),
            "paused" => Ok(Self::Paused),
            other => Err(format!("unknown subscription status: {other}")),
        }
    }
}

/// One row of `subscriptions`.
///
/// `(provider, provider_customer_id)` is the upsert key the webhook
/// dispatcher uses; `provider_subscription_id` becomes set on the
/// first subscription-created webhook.
#[derive(Debug, Clone, Serialize)]
pub struct Subscription {
    /// Local primary key (UUID).
    pub id: Uuid,
    /// Tenant the subscription belongs to. Billing is per-tenant.
    pub tenant_id: TenantId,
    /// User who initiated checkout — receives portal/invoice access.
    pub user_id: Uuid,
    /// Provider slug — `stripe`, `revenuecat`, `dummy`, … — matching
    /// the `BillingProvider::name()` of the impl that owns this row.
    pub provider: String,
    /// Provider-side customer identifier; logically the upsert key for
    /// this row even when `provider_subscription_id` is still `None`.
    pub provider_customer_id: String,
    /// Provider-side subscription identifier; `None` between checkout
    /// and the first subscription-created webhook.
    pub provider_subscription_id: Option<String>,
    /// Current lifecycle state.
    pub status: SubscriptionStatus,
    /// Plan tier this subscription entitles when active/trialing.
    pub plan_tier: UserTier,
    /// Start of the current billing period (provider-supplied).
    pub current_period_start: Option<Timestamp>,
    /// End of the current billing period (provider-supplied).
    pub current_period_end: Option<Timestamp>,
    /// Whether the subscription will not auto-renew at period end.
    pub cancel_at_period_end: bool,
    /// Timestamp of the cancellation event, if any.
    pub canceled_at: Option<Timestamp>,
    /// End of the account's free trial. A later plan sold without one keeps
    /// it, so the row still says the trial was had.
    pub trial_end: Option<Timestamp>,
    /// JSON blob carrying any non-canonical provider metadata.
    pub metadata: Option<serde_json::Value>,
    /// Row creation timestamp (server local).
    pub created_at: Timestamp,
    /// Last-touched timestamp; bumped on every webhook upsert.
    pub updated_at: Timestamp,
    /// When the provider event last applied to this row happened, by the
    /// provider's clock; `None` before any event carried a time. An upsert
    /// carrying an older event is refused, so a late or retried delivery
    /// never overwrites what a newer one wrote.
    pub last_event_at: Option<Timestamp>,
}

impl Subscription {
    /// True when the subscription's status entitles its tier.
    #[must_use]
    pub const fn is_entitled(&self) -> bool {
        self.status.is_entitled()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [SubscriptionStatus; 8] = [
        SubscriptionStatus::Trialing,
        SubscriptionStatus::Active,
        SubscriptionStatus::PastDue,
        SubscriptionStatus::Canceled,
        SubscriptionStatus::Incomplete,
        SubscriptionStatus::IncompleteExpired,
        SubscriptionStatus::Unpaid,
        SubscriptionStatus::Paused,
    ];

    #[test]
    fn only_a_canceled_or_expired_subscription_is_over() {
        for status in ALL {
            let ended = matches!(
                status,
                SubscriptionStatus::Canceled | SubscriptionStatus::IncompleteExpired
            );
            assert_eq!(
                status.is_over(),
                ended,
                "bug: {status:?} is over: {}, so a second checkout is let through or blocked",
                status.is_over()
            );
        }
    }

    #[test]
    fn every_status_round_trips_through_its_stored_string() -> Result<(), String> {
        for status in ALL {
            assert_eq!(
                SubscriptionStatus::from_str(status.as_str())?,
                status,
                "bug: {status:?} does not parse back from the string it is stored as"
            );
        }
        // `paused` is a wire value: the status string Stripe sends.
        assert_eq!(
            SubscriptionStatus::from_str("paused")?,
            SubscriptionStatus::Paused,
            "bug: the provider's `paused` status does not parse as Paused"
        );
        Ok(())
    }

    #[test]
    fn the_grace_window_keeps_the_tier_and_the_terminal_states_end_it() {
        let ending: Vec<SubscriptionStatus> = ALL
            .into_iter()
            .filter(|status| status.ends_entitlement())
            .collect();
        assert_eq!(
            ending,
            [
                SubscriptionStatus::Canceled,
                SubscriptionStatus::IncompleteExpired,
                SubscriptionStatus::Unpaid,
                SubscriptionStatus::Paused,
            ],
            "bug: past_due must keep the tier, the terminal states must end it"
        );
        assert!(
            ALL.into_iter()
                .all(|status| !(status.is_entitled() && status.ends_entitlement())),
            "bug: a status both grants the tier and ends it"
        );
        let keeping: Vec<SubscriptionStatus> = ALL
            .into_iter()
            .filter(|status| status.keeps_tier())
            .collect();
        assert_eq!(
            keeping,
            vec![
                SubscriptionStatus::Trialing,
                SubscriptionStatus::Active,
                SubscriptionStatus::PastDue,
            ],
            "bug: dunning keeps the tier, and an incomplete checkout never had it"
        );
    }
}
