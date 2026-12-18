// ABOUTME: The notify events of extra replies: an opt-in or cap changed, an open, a close, a refusal, a turn refused at the cap
// ABOUTME: Each is keyed on the payer's plan tenant and names the plan's tier; never the provider's own text (carnet#1062)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! What extra replies tell the operational channel.
//!
//! Every event is its own notify `info!` naming the event by a literal, so
//! the catalogue checks see its name and fields. The extras code runs outside any
//! request span, so each event carries the payer's tenant itself, read from
//! their plan row; a payer whose plan row is missing or unreadable is
//! announced with no tenant (the `service` bucket), with a WARN.
//!
//! - `extra_replies.turned_on` / `.turned_off` / `.cap_changed`: the payer's
//!   choice, on a change only.
//! - `extra_replies.opened`: into live, by our open or a webhook adoption.
//! - `extra_replies.closed`: into off from live or closing, `ended_by` dravr
//!   or the provider.
//! - `extra_replies.refused`: a provider refusal, by its short cause, or an
//!   opt-in the plan never sells.
//! - `extra_replies.cap_reached`: each turn refused at the cap.

use dravr_tronc::dates::SecondsFormat;
use pierre_core::billing::ExtrasRefusal;
use pierre_core::models::Subscription;
use pierre_database::repositories::{
    ExtrasCarrier, ExtrasOffer, ExtrasSettings, ExtrasState, SubscriptionsRepository,
};
use pierre_database::RepositoryRegistry;
use tracing::{info, warn};
use uuid::Uuid;

use super::{ExtrasStanding, NotSold};

/// The plan tier an event names for a payer with no plan row.
const NO_PLAN: &str = "none";

/// The plan tier an event names for a payer whose plan row did not read.
const UNREAD_PLAN: &str = "unknown";

/// The value an event gives a missing carrier or cap.
const NONE: &str = "none";

/// Who pays, as an extras event names them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Payer {
    /// The payer: the coach, on a seat.
    user_id: Uuid,
    /// Their plan's tenant; `None` without a readable plan row.
    tenant_id: Option<String>,
    /// Their plan's tier.
    plan_tier: &'static str,
}

impl Payer {
    /// `user_id` as their latest plan row, `plan`, names them.
    #[must_use]
    pub(crate) fn of_plan(user_id: Uuid, plan: Option<&Subscription>) -> Self {
        let Some(plan) = plan else {
            warn!(
                user_id = %user_id,
                "a payer's extra replies changed with no plan row; the event is keyed on the \
                 service bucket"
            );
            return Self {
                user_id,
                tenant_id: None,
                plan_tier: NO_PLAN,
            };
        };
        Self {
            user_id,
            tenant_id: Some(plan.tenant_id.to_string()),
            plan_tier: plan.plan_tier.as_str(),
        }
    }

    /// `user_id`, read from their latest plan row.
    pub(crate) async fn read(subscriptions: &dyn SubscriptionsRepository, user_id: Uuid) -> Self {
        let plan = match subscriptions.get_subscription_by_user(user_id).await {
            Ok(plan) => plan,
            Err(e) => {
                warn!(
                    user_id = %user_id,
                    error = %e,
                    "a payer's plan row did not read; their extra replies event is keyed on the \
                     service bucket"
                );
                return Self {
                    user_id,
                    tenant_id: None,
                    plan_tier: UNREAD_PLAN,
                };
            }
        };
        Self::of_plan(user_id, plan.as_ref())
    }
}

/// Who ended a payer's extra replies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EndedBy {
    /// Our own close: an opt-out, a plan change or a plan end.
    Dravr,
    /// The provider ended the subscription: its dunning, an admin.
    Provider,
}

impl EndedBy {
    /// As the event spells it.
    const fn as_str(self) -> &'static str {
        match self {
            Self::Dravr => "dravr",
            Self::Provider => "provider",
        }
    }
}

/// A payer's choice of extra replies, as their settings row holds it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Opted {
    /// The Plus or Pro opt-in.
    enabled: bool,
    /// The monthly cap.
    cap: Option<i64>,
}

impl Opted {
    /// The choice `row` holds.
    #[must_use]
    pub(crate) const fn of(row: &ExtrasSettings) -> Self {
        Self {
            enabled: row.enabled,
            cap: row.monthly_cap_units,
        }
    }
}

/// The carrier as an event spells it.
fn carrier_label(carrier: Option<ExtrasCarrier>) -> &'static str {
    carrier.map_or(NONE, ExtrasCarrier::as_str)
}

/// A cap as an event spells it: the number, or `none` for no cap.
fn cap_label(cap: Option<i64>) -> String {
    cap.map_or_else(|| NONE.to_owned(), |cap| cap.to_string())
}

/// Announce what `user_id`'s choice changed, from `before` to `after`, on
/// `carrier` beside their latest plan row `plan`: turned on or off, or else
/// a new cap. Nothing, and no plan read, when it changed nothing.
pub(crate) fn announce_choice(
    user_id: Uuid,
    plan: Option<&Subscription>,
    carrier: ExtrasCarrier,
    before: Opted,
    after: Opted,
) {
    if before == after {
        return;
    }
    let payer = Payer::of_plan(user_id, plan);
    if before.enabled == after.enabled {
        cap_changed(&payer, carrier, before.cap, after.cap);
    } else if after.enabled {
        turned_on(&payer, carrier, after.cap);
    } else {
        turned_off(&payer, carrier, after.cap);
    }
}

/// `extra_replies.turned_on`.
fn turned_on(payer: &Payer, carrier: ExtrasCarrier, cap: Option<i64>) {
    let tenant_id = payer.tenant_id.as_deref();
    let carrier = carrier.as_str();
    let cap = cap_label(cap);
    info!(
        target: "notify",
        event = "extra_replies.turned_on",
        user_id = %payer.user_id,
        tenant_id = tenant_id,
        carrier = carrier,
        plan_tier = payer.plan_tier,
        cap = cap.as_str(),
        "a payer turned extra replies on"
    );
}

/// `extra_replies.turned_off`.
fn turned_off(payer: &Payer, carrier: ExtrasCarrier, cap: Option<i64>) {
    let tenant_id = payer.tenant_id.as_deref();
    let carrier = carrier.as_str();
    let cap = cap_label(cap);
    info!(
        target: "notify",
        event = "extra_replies.turned_off",
        user_id = %payer.user_id,
        tenant_id = tenant_id,
        carrier = carrier,
        plan_tier = payer.plan_tier,
        cap = cap.as_str(),
        "a payer turned extra replies off"
    );
}

/// `extra_replies.cap_changed`.
fn cap_changed(payer: &Payer, carrier: ExtrasCarrier, previous: Option<i64>, cap: Option<i64>) {
    let tenant_id = payer.tenant_id.as_deref();
    let carrier = carrier.as_str();
    let cap = cap_label(cap);
    let previous_cap = cap_label(previous);
    info!(
        target: "notify",
        event = "extra_replies.cap_changed",
        user_id = %payer.user_id,
        tenant_id = tenant_id,
        carrier = carrier,
        plan_tier = payer.plan_tier,
        cap = cap.as_str(),
        previous_cap = previous_cap.as_str(),
        "a payer changed the monthly cap on extra replies"
    );
}

/// `extra_replies.opened`: `row` turned live, by our own open or, `adopted`,
/// by a webhook finding an open whose answer was lost.
pub(crate) fn opened(payer: &Payer, row: &ExtrasSettings, adopted: bool) {
    let tenant_id = payer.tenant_id.as_deref();
    let carrier = carrier_label(row.carrier);
    let price_key = row.price_key.as_deref();
    info!(
        target: "notify",
        event = "extra_replies.opened",
        user_id = %payer.user_id,
        tenant_id = tenant_id,
        carrier = carrier,
        plan_tier = payer.plan_tier,
        price_key = price_key,
        adopted = adopted,
        "extra replies became billable"
    );
}

/// `extra_replies.closed`: a row that billed on `carrier` turned off.
/// `dropped` counts the extra replies it sold and nothing will bill, when
/// the close knows it.
pub(crate) fn closed(
    payer: &Payer,
    carrier: Option<ExtrasCarrier>,
    ended_by: EndedBy,
    dropped: Option<usize>,
) {
    let tenant_id = payer.tenant_id.as_deref();
    let carrier = carrier_label(carrier);
    let ended_by = ended_by.as_str();
    info!(
        target: "notify",
        event = "extra_replies.closed",
        user_id = %payer.user_id,
        tenant_id = tenant_id,
        carrier = carrier,
        plan_tier = payer.plan_tier,
        ended_by = ended_by,
        dropped = dropped,
        "extra replies stopped being billable"
    );
}

/// `extra_replies.refused`, by `refused_by` for `cause`: a short code,
/// never the provider's own text.
fn refused(
    payer: &Payer,
    carrier: Option<ExtrasCarrier>,
    refused_by: &'static str,
    cause: &'static str,
) {
    let tenant_id = payer.tenant_id.as_deref();
    let carrier = carrier_label(carrier);
    info!(
        target: "notify",
        event = "extra_replies.refused",
        user_id = %payer.user_id,
        tenant_id = tenant_id,
        carrier = carrier,
        plan_tier = payer.plan_tier,
        refused_by = refused_by,
        cause = cause,
        "extra replies could not be turned on"
    );
}

/// Announce what the provider answered to an open, once `row` is stored:
/// `opened` when it went live, `refused` with the refusal's cause. `asked_on`
/// is the carrier the open was asked on, which a refusal clears from the
/// row. An answer still unknown announces nothing.
pub(crate) fn open_answered(
    row: &ExtrasSettings,
    plan: &Subscription,
    asked_on: Option<ExtrasCarrier>,
) {
    if row.state == ExtrasState::Live {
        opened(&Payer::of_plan(row.user_id, Some(plan)), row, false);
    } else if let Some(cause) = row.refused_for {
        refused_by_provider(&Payer::of_plan(row.user_id, Some(plan)), asked_on, cause);
    }
}

/// `extra_replies.refused` for a refusal of the provider's, by its cause.
fn refused_by_provider(payer: &Payer, carrier: Option<ExtrasCarrier>, cause: ExtrasRefusal) {
    refused(payer, carrier, "provider", cause.as_str());
}

/// Announce an opt-in to extra replies refused because the plan or the
/// account never buys them, as `extra_replies.refused` with `refused_by`
/// `plan` and `why` as its cause.
///
/// Reads the payer's plan row for the tenant and tier the event names; a row
/// that does not read is logged, and the event keyed on the `service` bucket.
pub async fn announce_refused_by_plan(repos: &RepositoryRegistry, user_id: Uuid, why: NotSold) {
    let payer = Payer::read(repos.subscriptions.as_ref(), user_id).await;
    refused(&payer, None, "plan", why.as_str());
}

/// Announce a turn refused because the payer's extra replies reached their
/// cap, as `extra_replies.cap_reached`: `extras` is where they stand, live
/// with `used` at or past the cap, and `offer` what they sell on.
///
/// Announces nothing for any other standing: a refusal with no cap reached
/// is `quota.limit_reached` alone.
pub(crate) async fn announce_cap_reached(
    subscriptions: &dyn SubscriptionsRepository,
    payer: Uuid,
    offer: Option<&ExtrasOffer>,
    extras: Option<&ExtrasStanding>,
) {
    let (
        Some(offer),
        Some(ExtrasStanding::Live {
            used,
            cap: Some(cap),
            resets_at,
        }),
    ) = (offer, extras)
    else {
        return;
    };
    if used < cap {
        return;
    }
    let payer = Payer::read(subscriptions, payer).await;
    let tenant_id = payer.tenant_id.as_deref();
    let carrier = offer.carrier.as_str();
    let resets_at = resets_at.to_rfc3339_opts(SecondsFormat::Secs, true);
    info!(
        target: "notify",
        event = "extra_replies.cap_reached",
        user_id = %payer.user_id,
        tenant_id = tenant_id,
        carrier = carrier,
        plan_tier = payer.plan_tier,
        used = *used,
        cap = *cap,
        resets_at = resets_at.as_str(),
        "a reply was refused at the cap on extra replies"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_absent_cap_or_carrier_reads_none() {
        assert_eq!(
            cap_label(Some(50)),
            "50",
            "bug: a cap does not read as its number"
        );
        assert_eq!(cap_label(None), "none", "bug: no cap does not read as none");
        assert_eq!(
            carrier_label(Some(ExtrasCarrier::Seat)),
            "seat",
            "bug: a seat does not read as seat"
        );
        assert_eq!(
            carrier_label(None),
            "none",
            "bug: no carrier does not read as none"
        );
    }

    #[test]
    fn a_closed_row_names_who_ended_it() {
        // Pinned on purpose: `ended_by` is a wire value of the catalogued
        // `extra_replies.closed` event, which the ops channel and PostHog read.
        assert_eq!(
            EndedBy::Dravr.as_str(),
            "dravr",
            "bug: our own close is not named dravr"
        );
        assert_eq!(
            EndedBy::Provider.as_str(),
            "provider",
            "bug: the provider's end is not named provider"
        );
    }
}
