// ABOUTME: The rules that decide whether a reply past the allowance is sold as an extra reply, and when it is reported
// ABOUTME: Pure: the ledger's write reads the payer's settings and plan under the payer's lock and asks these (carnet#1062)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! An extra reply is decided in the reply's own transaction, under the
//! payer's lock.
//!
//! Admission only says what the payer should be able to buy; these rules say
//! whether the write can sell it, and every doubt gives the reply away.

use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_core::models::{Subscription, SubscriptionStatus, UserTier};

use crate::repositories::reply_ledger::{ExtrasOffer, ReplyKind, VoidOutcome};
use crate::repositories::reply_overage_settings::{ExtrasCarrier, ExtrasSettings, ExtrasState};

/// How long a sold extra reply is held before it is reported, so a reply
/// voided soon after delivery is never billed.
pub(crate) const OVERAGE_HOLD: Elapsed = Elapsed::minutes(10);

/// How long before the end of its billing window a held extra reply is
/// reported, so it lands on the invoice of the period that admitted it.
pub const WINDOW_MARGIN: Elapsed = Elapsed::minutes(5);

/// What a void that returned `voided` (the row's kind and attempts) did.
pub(crate) fn void_outcome(voided: Option<(&str, i32)>) -> VoidOutcome {
    match voided {
        None => VoidOutcome::NotCounted,
        Some((kind, attempts)) if kind == ReplyKind::Overage.as_str() && attempts > 0 => {
            VoidOutcome::MayBeBilled
        }
        Some(_) => VoidOutcome::GivenBack,
    }
}

/// How a failed attempt is settled: tried again at `retry_at`, or given up
/// when that falls at or past `give_up_at`.
pub(crate) fn retry_or_give_up(retry_at: Timestamp, give_up_at: Timestamp) -> Option<Timestamp> {
    (retry_at < give_up_at).then_some(retry_at)
}

/// What an extra reply may be sold against: the billing window its cap
/// counts over, and the cap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExtrasSale {
    /// Start of the billing window that invoices the extra reply.
    pub window_start: Timestamp,
    /// Its end.
    pub window_end: Timestamp,
    /// The most extra replies the window may hold; `None` on a seat with no
    /// cap set.
    pub cap: Option<i64>,
}

/// Whether the payer can buy the extra reply `offer` names at `now`, as the
/// write reads it under the payer's lock: `None` gives the reply away.
///
/// Every part must hold. The settings are live at the offered price and
/// carrier, the extras subscription is paid, the plan is active at the tier
/// the turn was admitted at, and `now` falls in the billing window: the
/// extras subscription's period, or the seat's own. Any doubt is the
/// customer's.
#[must_use]
pub fn extras_sale(
    offer: &ExtrasOffer,
    tier: &UserTier,
    settings: Option<&ExtrasSettings>,
    plan: Option<&Subscription>,
    now: Timestamp,
) -> Option<ExtrasSale> {
    let settings = settings?;
    let plan = plan?;
    let opened_as_offered = settings.state == ExtrasState::Live
        && settings.price_key.as_deref() == Some(offer.price_key.as_str())
        && settings.carrier == Some(offer.carrier);
    // A seat's line is paid as its plan is; an extras subscription's own
    // status must say paid, and one not known yet does not.
    let extras_paid = match offer.carrier {
        ExtrasCarrier::Extras => {
            settings.subscription_status.as_deref() == Some(SubscriptionStatus::Active.as_str())
        }
        ExtrasCarrier::Seat => settings
            .subscription_status
            .as_deref()
            .is_none_or(|status| status == SubscriptionStatus::Active.as_str()),
    };
    let plan_paid = plan.status == SubscriptionStatus::Active && plan.plan_tier == *tier;
    if !(opened_as_offered && extras_paid && plan_paid) {
        return None;
    }
    let (window_start, window_end, cap) = match offer.carrier {
        ExtrasCarrier::Extras => (
            settings.period_start?,
            settings.period_end?,
            Some(settings.monthly_cap_units?),
        ),
        ExtrasCarrier::Seat => (
            plan.current_period_start?,
            plan.current_period_end?,
            settings.monthly_cap_units,
        ),
    };
    (window_start <= now && now < window_end).then_some(ExtrasSale {
        window_start,
        window_end,
        cap,
    })
}

/// When an extra reply sold under `sale`, `sold` others already in its
/// window, is due to be reported; `None` when the cap is spent.
///
/// It is held [`OVERAGE_HOLD`], never past `offer.send_by`, and reported
/// [`WINDOW_MARGIN`] before the window ends, so it is invoiced in the period
/// whose cap admitted it. Never before `now`.
pub(crate) fn extra_reply_due(
    sale: &ExtrasSale,
    sold: i64,
    offer: &ExtrasOffer,
    now: Timestamp,
) -> Option<Timestamp> {
    if sale.cap.is_some_and(|cap| sold >= cap) {
        return None;
    }
    let held = (now + OVERAGE_HOLD).min(sale.window_end - WINDOW_MARGIN);
    let due = offer.send_by.map_or(held, |send_by| held.min(send_by));
    Some(due.max(now))
}

#[cfg(test)]
mod tests {
    use pierre_core::models::TenantId;
    use uuid::Uuid;

    use super::*;

    fn at(text: &str) -> Timestamp {
        text.parse()
            .expect("bug in the test: a timestamp that does not parse")
    }

    /// Mid-period on both the plan's and the extras subscription's month.
    fn now() -> Timestamp {
        at("2027-01-20T12:00:00Z")
    }

    fn offer(carrier: ExtrasCarrier) -> ExtrasOffer {
        ExtrasOffer {
            price_key: "reply_overage_plus".to_owned(),
            carrier,
            send_by: None,
        }
    }

    fn plan(status: SubscriptionStatus, tier: UserTier) -> Subscription {
        Subscription {
            id: Uuid::new_v4(),
            tenant_id: TenantId::generate(),
            user_id: Uuid::new_v4(),
            provider: "stripe".to_owned(),
            provider_customer_id: "cus_1".to_owned(),
            provider_subscription_id: Some("sub_plan".to_owned()),
            status,
            plan_tier: tier,
            current_period_start: Some(at("2027-01-10T00:00:00Z")),
            current_period_end: Some(at("2027-02-10T00:00:00Z")),
            cancel_at_period_end: false,
            canceled_at: None,
            trial_end: None,
            metadata: None,
            created_at: now(),
            updated_at: now(),
            last_event_at: None,
        }
    }

    fn live(carrier: ExtrasCarrier) -> ExtrasSettings {
        ExtrasSettings {
            enabled: true,
            monthly_cap_units: Some(50),
            state: ExtrasState::Live,
            carrier: Some(carrier),
            price_key: Some("reply_overage_plus".to_owned()),
            subscription_status: (carrier == ExtrasCarrier::Extras).then(|| "active".to_owned()),
            period_start: Some(at("2027-01-14T00:00:00Z")),
            period_end: Some(at("2027-02-14T00:00:00Z")),
            ..ExtrasSettings::off(Uuid::new_v4(), now())
        }
    }

    fn sale(settings: &ExtrasSettings, plan: &Subscription) -> Option<ExtrasSale> {
        extras_sale(
            &offer(settings.carrier.unwrap_or(ExtrasCarrier::Extras)),
            &UserTier::AthletePlus,
            Some(settings),
            Some(plan),
            now(),
        )
    }

    #[test]
    fn an_extra_reply_sells_only_while_everything_still_holds() {
        let paid = plan(SubscriptionStatus::Active, UserTier::AthletePlus);
        assert!(
            sale(&live(ExtrasCarrier::Extras), &paid).is_some(),
            "bug: a live, paid, opted-in payer was refused an extra reply"
        );

        let mut refused = Vec::new();
        for state in [ExtrasState::Off, ExtrasState::Opening, ExtrasState::Closing] {
            refused.push((
                format!("state {state}"),
                ExtrasSettings {
                    state,
                    ..live(ExtrasCarrier::Extras)
                },
            ));
        }
        refused.push((
            "extras past due".to_owned(),
            ExtrasSettings {
                subscription_status: Some("past_due".to_owned()),
                ..live(ExtrasCarrier::Extras)
            },
        ));
        refused.push((
            "extras status not known".to_owned(),
            ExtrasSettings {
                subscription_status: None,
                ..live(ExtrasCarrier::Extras)
            },
        ));
        refused.push((
            "another price key".to_owned(),
            ExtrasSettings {
                price_key: Some("reply_overage".to_owned()),
                ..live(ExtrasCarrier::Extras)
            },
        ));
        refused.push((
            "another carrier".to_owned(),
            ExtrasSettings {
                carrier: Some(ExtrasCarrier::Seat),
                ..live(ExtrasCarrier::Extras)
            },
        ));
        refused.push((
            "no cap on its own subscription".to_owned(),
            ExtrasSettings {
                monthly_cap_units: None,
                ..live(ExtrasCarrier::Extras)
            },
        ));
        for (why, settings) in &refused {
            assert_eq!(
                extras_sale(
                    &offer(ExtrasCarrier::Extras),
                    &UserTier::AthletePlus,
                    Some(settings),
                    Some(&paid),
                    now(),
                ),
                None,
                "bug: an extra reply was sold with {why}"
            );
        }

        for (why, plan) in [
            (
                "the plan past due",
                plan(SubscriptionStatus::PastDue, UserTier::AthletePlus),
            ),
            (
                "the plan trialing",
                plan(SubscriptionStatus::Trialing, UserTier::AthletePlus),
            ),
            (
                "the plan at another tier",
                plan(SubscriptionStatus::Active, UserTier::AthletePro),
            ),
        ] {
            assert_eq!(
                sale(&live(ExtrasCarrier::Extras), &plan),
                None,
                "bug: an extra reply was sold with {why}"
            );
        }
        assert_eq!(
            extras_sale(
                &offer(ExtrasCarrier::Extras),
                &UserTier::AthletePlus,
                None,
                Some(&paid),
                now()
            ),
            None,
            "bug: an extra reply was sold to a payer who never opened them"
        );
    }

    #[test]
    fn the_window_is_the_extras_period_or_the_seats() {
        let paid = plan(SubscriptionStatus::Active, UserTier::AthletePlus);
        let extras = sale(&live(ExtrasCarrier::Extras), &paid).expect("bug: refused");
        assert_eq!(
            (extras.window_start, extras.window_end, extras.cap),
            (
                at("2027-01-14T00:00:00Z"),
                at("2027-02-14T00:00:00Z"),
                Some(50)
            ),
            "bug: an extras subscription's cap is not counted over its own period"
        );

        let seat = ExtrasSettings {
            monthly_cap_units: None,
            ..live(ExtrasCarrier::Seat)
        };
        let sold = sale(&seat, &paid).expect("bug: a seat with no cap was refused");
        assert_eq!(
            (sold.window_start, sold.window_end, sold.cap),
            (at("2027-01-10T00:00:00Z"), at("2027-02-10T00:00:00Z"), None),
            "bug: a seat's extras are not counted over the seat's period"
        );

        let ended = ExtrasSettings {
            period_end: Some(now()),
            ..live(ExtrasCarrier::Extras)
        };
        assert_eq!(
            sale(&ended, &paid),
            None,
            "bug: an extra reply was sold past its window's end"
        );
    }

    #[test]
    fn a_seat_sells_no_extra_reply_once_its_payment_failed() {
        let seat = live(ExtrasCarrier::Seat);
        let sold_on = |status| {
            extras_sale(
                &offer(ExtrasCarrier::Seat),
                &UserTier::Professional,
                Some(&seat),
                Some(&plan(status, UserTier::Professional)),
                now(),
            )
        };
        assert!(
            sold_on(SubscriptionStatus::Active).is_some(),
            "bug: a paid coach seat was refused an extra reply"
        );
        // Dunning may end the seat, and the usage of the period it ends in
        // is never invoiced (measured on test clocks, 2026-12-17).
        for status in [
            SubscriptionStatus::PastDue,
            SubscriptionStatus::Unpaid,
            SubscriptionStatus::Canceled,
        ] {
            assert_eq!(
                sold_on(status),
                None,
                "bug: a coach seat {status:?} sold an extra reply"
            );
        }
    }

    #[test]
    fn a_held_reply_is_due_before_its_window_ends_and_never_before_now() {
        let sale = ExtrasSale {
            window_start: at("2027-01-14T00:00:00Z"),
            window_end: at("2027-02-14T00:00:00Z"),
            cap: Some(2),
        };
        let extras = offer(ExtrasCarrier::Extras);
        assert_eq!(
            extra_reply_due(&sale, 1, &extras, now()),
            Some(now() + OVERAGE_HOLD),
            "bug: a reply mid-period is not held for its void window"
        );
        assert_eq!(
            extra_reply_due(&sale, 2, &extras, now()),
            None,
            "bug: a reply past the cap was sold"
        );

        let late = at("2027-02-13T23:52:00Z");
        assert_eq!(
            extra_reply_due(&sale, 0, &extras, late),
            Some(at("2027-02-13T23:55:00Z")),
            "bug: a reply held across its window's end lands on the next invoice"
        );
        let last_minute = at("2027-02-13T23:58:00Z");
        assert_eq!(
            extra_reply_due(&sale, 0, &extras, last_minute),
            Some(last_minute),
            "bug: a reply is due before it was delivered"
        );

        let ending = ExtrasOffer {
            send_by: Some(now() + Elapsed::minutes(3)),
            ..extras
        };
        assert_eq!(
            extra_reply_due(&sale, 0, &ending, now()),
            Some(now() + Elapsed::minutes(3)),
            "bug: a reply is held past the end of a plan set to cancel"
        );
    }

    #[test]
    fn a_void_says_whether_the_reply_may_be_billed() {
        assert_eq!(
            void_outcome(None),
            VoidOutcome::NotCounted,
            "bug: a missing row was given back"
        );
        assert_eq!(
            void_outcome(Some(("included", 0))),
            VoidOutcome::GivenBack,
            "bug: an included reply was not given back"
        );
        assert_eq!(
            void_outcome(Some(("overage", 0))),
            VoidOutcome::GivenBack,
            "bug: an extra reply never reported is said to be billed"
        );
        assert_eq!(
            void_outcome(Some(("overage", 1))),
            VoidOutcome::MayBeBilled,
            "bug: an extra reply already reported is said to be given back"
        );
    }

    #[test]
    fn a_retry_at_or_past_the_window_is_given_up() {
        let window_end = now() + Elapsed::hours(20);
        assert_eq!(
            retry_or_give_up(now(), window_end),
            Some(now()),
            "bug: a retry inside the window was given up"
        );
        assert_eq!(
            retry_or_give_up(window_end, window_end),
            None,
            "bug: a retry at the window's end is scheduled"
        );
    }
}
