// ABOUTME: Extra replies past a payer's monthly allowance: what should sell, what admission may sell, and the webhook's stop-sales
// ABOUTME: Every write here runs under the payer's billing lock; the reply's own write decides each sale (carnet#1062)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Extra replies.
//!
//! A Plus or Pro payer who opts in, with a monthly cap, is billed for each
//! reply past their allowance on a monthly subscription of its own; a coach
//! seat is billed for them on a metered line of the seat, with no opt-in and
//! an optional cap. One row of `reply_overage_settings` per payer says where
//! they stand.
//!
//! - `wanted` says what the payer's plan, account and choice call for, by
//!   one ordered table.
//! - `offer` and `spent_allowance_extras` are admission's half: what the
//!   payer should be able to buy, and whether the cap has room. The reply's
//!   own write decides whether it can (`reply_overage_sale`).
//! - [`converge()`] moves the row and the provider towards what is wanted.
//! - [`stop_sales_locked`] and [`apply_extras_status`] are the webhook's half,
//!   run inside the lock hold of the event that changes things.
//! - [`send()`] reports one sold extra reply; [`sweep`] and [`reconcile()`] are
//!   the passes over every payer.
//!
//! The lock order is always the billing lock, then the payer lock the
//! settings writes take; the reply's write never takes the billing lock.

mod converge;
mod notice;
mod reconcile;
mod send;
mod webhook;

use std::fmt;
use std::sync::LazyLock;

use dravr_tronc::dates::{SecondsFormat, Timestamp};
use pierre_core::billing::prices::PriceBook;
use pierre_core::billing::{BillingProvider, ExtrasRefusal};
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::{Subscription, SubscriptionStatus, UserTier};
use pierre_database::repositories::reply_overage_sale::{extras_sale, WINDOW_MARGIN};
use pierre_database::repositories::{
    ExtrasCarrier, ExtrasOffer, ExtrasSettings, ExtrasState, ReplyLedgerRepository,
    ReplyOverageSettingsRepository, SoldAs, SubscriptionsRepository, UserCohortRepository,
    UserRepository,
};
use pierre_database::views::{AuthRepos, UsageRepos};
use pierre_database::RepositoryRegistry;
use pierre_runtime_context::AdminConfigLookup;
use serde_json::{json, Value};
use tracing::{error, info};
use uuid::Uuid;

use crate::billing_switch;
use crate::quota_policy;

pub use converge::converge;
pub(crate) use notice::announce_cap_reached;
pub use notice::announce_refused_by_plan;
pub use reconcile::{reconcile, sweep, ExtrasSweep, ReconcileReport};
pub use send::{send, SendOutcome, DUPLICATE_WINDOW, REPORT_LEASE};
pub use webhook::{
    apply_extras_status, extras_payment_failed, stop_sales_locked, ExtrasApplied, ExtrasEvent,
};

/// The largest monthly cap a payer may set.
const MAX_MONTHLY_CAP: i64 = 10_000;

/// What converging and reading extra replies needs.
pub struct OverageInputs<'a> {
    /// Every repository.
    pub repos: &'a RepositoryRegistry,
    /// The billing provider that bills them.
    pub provider: &'a dyn BillingProvider,
    /// Where `billing_launch.open` is read; `None` keeps billing closed.
    pub admin_config: Option<&'a dyn AdminConfigLookup>,
}

impl fmt::Debug for OverageInputs<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OverageInputs")
            .field("provider", &self.provider.name())
            .finish_non_exhaustive()
    }
}

/// The repositories that decide what a payer's extra replies should be,
/// borrowed from the registry or from the webhook's two views.
pub struct ExtrasRepos<'a> {
    /// The account, whose tier an admin may have pinned.
    pub users: &'a dyn UserRepository,
    /// The payer's plan, and the billing lock.
    pub subscriptions: &'a dyn SubscriptionsRepository,
    /// The cohort grants that bar extra replies.
    pub user_cohorts: &'a dyn UserCohortRepository,
    /// The payer's extra replies settings.
    pub settings: &'a dyn ReplyOverageSettingsRepository,
    /// The extra replies sold and not reported yet.
    pub reply_ledger: &'a dyn ReplyLedgerRepository,
}

impl fmt::Debug for ExtrasRepos<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExtrasRepos").finish_non_exhaustive()
    }
}

impl<'a> ExtrasRepos<'a> {
    /// Borrowed from the whole registry.
    #[must_use]
    pub(crate) fn of_registry(repos: &'a RepositoryRegistry) -> Self {
        Self {
            users: repos.users.as_ref(),
            subscriptions: repos.subscriptions.as_ref(),
            user_cohorts: repos.user_cohorts.as_ref(),
            settings: repos.reply_overage_settings.as_ref(),
            reply_ledger: repos.reply_ledger.as_ref(),
        }
    }

    /// Borrowed from the views the webhook dispatch holds.
    #[must_use]
    pub fn of_views(auth: &'a AuthRepos, usage: &'a UsageRepos) -> Self {
        Self {
            users: auth.users.as_ref(),
            subscriptions: usage.subscriptions.as_ref(),
            user_cohorts: usage.user_cohorts.as_ref(),
            settings: usage.reply_overage_settings.as_ref(),
            reply_ledger: usage.reply_ledger.as_ref(),
        }
    }
}

/// Why no extra replies are sold to a payer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotSold {
    /// Billing is not open for the account.
    BillingClosed,
    /// The account never had a plan.
    NoPlan,
    /// The plan is over, or the provider stopped it (unpaid, paused).
    PlanEnded,
    /// The plan is not paid for yet: a trial, or a first payment pending.
    PlanNotActive,
    /// The plan sells none.
    PlanSellsNone,
    /// An admin pinned the account to another tier than the plan's.
    TierOverridden,
    /// An alpha or staff grant is in force.
    Cohort,
    /// The provider refused to open them: the customer has no payment
    /// method to bill them on.
    NoPaymentMethod,
}

impl NotSold {
    /// The reason, as an API spells it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::BillingClosed => "billing_closed",
            Self::NoPlan => "no_plan",
            Self::PlanEnded => "plan_ended",
            Self::PlanNotActive => "plan_not_active",
            Self::PlanSellsNone => "plan_sells_none",
            Self::TierOverridden => "tier_overridden",
            Self::Cohort => "cohort",
            Self::NoPaymentMethod => "no_payment_method",
        }
    }
}

/// What a payer's extra replies should be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Wanted {
    /// None should sell.
    NotSold(NotSold),
    /// None should sell: a Plus or Pro payer has not opted in with a cap.
    NotChosen,
    /// The plan is past due: the row is left as it is, and the reply's write
    /// sells nothing while it is.
    AsTheyAre,
    /// They should sell, billed on `carrier` at `price_key`.
    Sold {
        /// What bills them.
        carrier: ExtrasCarrier,
        /// The catalogue lookup key they sell at.
        price_key: String,
    },
}

impl Wanted {
    /// Whether `row` already sells what this calls for.
    fn sold_as(&self, row: &ExtrasSettings) -> bool {
        match self {
            Self::Sold { carrier, price_key } => {
                row.carrier == Some(*carrier)
                    && row.price_key.as_deref() == Some(price_key.as_str())
            }
            Self::NotSold(_) | Self::NotChosen | Self::AsTheyAre => false,
        }
    }
}

/// What [`wanted`] reads about a payer, once.
#[derive(Debug, Clone)]
pub(crate) struct Facts {
    /// The payer's latest plan row.
    pub(crate) plan: Option<Subscription>,
    /// The account's tier; `None` for an account that is gone.
    pub(crate) account_tier: Option<UserTier>,
    /// Whether a cohort grant bars extra replies.
    pub(crate) bars_extras: bool,
}

/// Read what [`wanted`] decides from.
///
/// # Errors
///
/// Returns the repository error of any read.
pub(crate) async fn read_facts(
    repos: &ExtrasRepos<'_>,
    user_id: Uuid,
    now: Timestamp,
) -> AppResult<Facts> {
    let plan = repos
        .subscriptions
        .get_subscription_by_user(user_id)
        .await?;
    let account_tier = repos.users.get_global(user_id).await?.map(|user| user.tier);
    let memberships = repos.user_cohorts.list_for_user(user_id).await?;
    Ok(Facts {
        plan,
        account_tier,
        bars_extras: quota_policy::grant_bars_extras(&memberships, now),
    })
}

/// The compiled-in price catalogue: the one source of which tier sells extra
/// replies and under which lookup key. The billing provider's book is built
/// from it, so the keys are the same.
static CATALOGUE: LazyLock<Option<PriceBook>> = LazyLock::new(|| {
    PriceBook::catalogue()
        .inspect_err(
            |e| error!(error = %e, "the price catalogue does not read; no extra replies sell"),
        )
        .ok()
});

/// The lookup key an extra reply of `tier` sells at; `None` for a tier that
/// sells none.
fn extra_reply_key(tier: &UserTier) -> Option<String> {
    CATALOGUE
        .as_ref()?
        .extra_reply(tier)
        .map(|price| price.lookup_key.clone())
}

/// What a live row of each tier sells as, from the catalogue.
///
/// The sweep reads it to list a live row whose account no longer calls for
/// what it sells, the key and carrier [`wanted`] would choose.
pub(crate) fn sold_as() -> Vec<SoldAs> {
    UserTier::ALL
        .into_iter()
        .filter_map(|tier| {
            let price_key = extra_reply_key(&tier)?;
            Some(SoldAs {
                carrier: carrier_of(&tier),
                tier,
                price_key,
            })
        })
        .collect()
}

/// Whether `row` bills extra replies on a coach seat that is gone: the
/// payer's latest plan, `plan`, is over or there is none.
///
/// Nothing bills what such a row sold and did not report: the provider takes
/// a report for an ended subscription and invoices it nowhere, and a seat
/// that dunning ended never invoices its last period's usage (measured on
/// test clocks, 2026-12-17).
fn on_an_ended_seat(row: &ExtrasSettings, plan: Option<&Subscription>) -> bool {
    row.carrier == Some(ExtrasCarrier::Seat) && plan.is_none_or(|plan| plan.status.is_over())
}

/// What bills the extra replies of a plan of `tier`: the coach seat's own
/// subscription, or one of their own beside an athlete's plan.
fn carrier_of(tier: &UserTier) -> ExtrasCarrier {
    if *tier == UserTier::Professional {
        ExtrasCarrier::Seat
    } else {
        ExtrasCarrier::Extras
    }
}

/// What `settings`' payer should have, from `facts`. The first row that
/// matches wins:
///
/// 1. no plan, or a plan over or stopped (canceled, unpaid, expired, paused);
/// 2. an alpha or staff grant;
/// 3. an account pinned to another tier than the plan's;
/// 4. a plan that sells none;
/// 5. a Plus or Pro payer not opted in with a cap;
/// 6. a plan past due: as they are;
/// 7. a trial or a first payment pending;
/// 8. a paid coach seat: on the seat, with no opt-in;
/// 9. a paid Plus or Pro plan: on their own subscription.
///
/// An opt-out, a grant or an override so stops them whatever the plan's
/// status; only a past due plan leaves an opted-in payer as they are.
#[must_use]
pub(crate) fn wanted(facts: &Facts, settings: &ExtrasSettings) -> Wanted {
    let Some(plan) = facts.plan.as_ref() else {
        return Wanted::NotSold(NotSold::NoPlan);
    };
    if plan.status.is_over() || plan.status.ends_entitlement() {
        return Wanted::NotSold(NotSold::PlanEnded);
    }
    if facts.bars_extras {
        return Wanted::NotSold(NotSold::Cohort);
    }
    if facts.account_tier.as_ref() != Some(&plan.plan_tier) {
        return Wanted::NotSold(NotSold::TierOverridden);
    }
    let Some(price_key) = extra_reply_key(&plan.plan_tier) else {
        return Wanted::NotSold(NotSold::PlanSellsNone);
    };
    let carrier = carrier_of(&plan.plan_tier);
    if carrier == ExtrasCarrier::Extras
        && (!settings.enabled || settings.monthly_cap_units.is_none())
    {
        return Wanted::NotChosen;
    }
    match plan.status {
        SubscriptionStatus::PastDue => Wanted::AsTheyAre,
        SubscriptionStatus::Trialing | SubscriptionStatus::Incomplete => {
            Wanted::NotSold(NotSold::PlanNotActive)
        }
        SubscriptionStatus::Active => Wanted::Sold { carrier, price_key },
        SubscriptionStatus::Canceled
        | SubscriptionStatus::IncompleteExpired
        | SubscriptionStatus::Unpaid
        | SubscriptionStatus::Paused => Wanted::NotSold(NotSold::PlanEnded),
    }
}

/// The extra replies a payer on `tier` should be able to buy once the
/// allowance is spent, as admission reads them.
///
/// A paid plan of the account's own tier that sells them. `None` when none
/// are sold. The caller has already left out an account a cohort grant bars.
///
/// A plan set to end at its period's end has its sold replies reported
/// shortly before it does.
#[must_use]
pub(crate) fn offer(tier: &UserTier, plan: Option<&Subscription>) -> Option<ExtrasOffer> {
    let plan =
        plan.filter(|plan| plan.status == SubscriptionStatus::Active && plan.plan_tier == *tier)?;
    let price_key = extra_reply_key(tier)?;
    let send_by = if plan.cancel_at_period_end {
        plan.current_period_end.map(|end| end - WINDOW_MARGIN)
    } else {
        None
    };
    Some(ExtrasOffer {
        price_key,
        carrier: carrier_of(tier),
        send_by,
    })
}

/// Where a payer's extra replies stand, as an account page and a refusal
/// show them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExtrasStanding {
    /// None are sold to the payer, for this reason.
    NotSold(NotSold),
    /// They could sell and do not: not opted in, or not opened.
    Off,
    /// The provider was asked to bill them, and has not answered yet.
    Opening,
    /// They are open, and the reply's write sells none right now: a payment
    /// is due, or the plan changed and they are about to close.
    Held,
    /// They sell.
    Live {
        /// Extra replies counted under the cap in the billing window.
        used: i64,
        /// The cap; `None` on a coach seat with none set.
        cap: Option<i64>,
        /// When the billing window ends and the cap starts again.
        resets_at: Timestamp,
    },
    /// They sell no more, and close once every one sold is reported.
    Closing,
}

impl ExtrasStanding {
    /// The state, as an API and a refusal's details spell it.
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::NotSold(_) => "unavailable",
            Self::Off => "off",
            Self::Opening => "opening",
            Self::Held => "held",
            Self::Live { .. } => "live",
            Self::Closing => "closing",
        }
    }

    /// Whether one more extra reply would sell: live, with room under the
    /// cap.
    #[must_use]
    pub fn sells(&self) -> bool {
        match self {
            Self::Live { used, cap, .. } => cap.is_none_or(|cap| *used < cap),
            Self::NotSold(_) | Self::Off | Self::Opening | Self::Held | Self::Closing => false,
        }
    }

    /// What a refusal's details say of them, under `extra_replies`.
    #[must_use]
    pub fn details(&self) -> Value {
        match self {
            Self::Live {
                used,
                cap,
                resets_at,
            } => json!({
                "state": self.as_str(),
                "cap": cap,
                "used": used,
                "resets_at": resets_at.to_rfc3339_opts(SecondsFormat::Secs, true),
            }),
            Self::NotSold(_) | Self::Off | Self::Opening | Self::Held | Self::Closing => json!({
                "state": self.as_str(),
                "cap": Value::Null,
                "used": Value::Null,
                "resets_at": Value::Null,
            }),
        }
    }
}

/// Where the extra replies `offer` names stand for `payer`, on `tier`, once
/// their allowance is spent: whether the next reply may be admitted as one.
///
/// The window and the cap are the ones the reply's write sells against
/// (`extras_sale`), so admission and the write never disagree on the rule;
/// the write still decides, under the payer's lock.
///
/// # Errors
///
/// Returns the repository error of any read.
pub(crate) async fn spent_allowance_extras(
    repos: &RepositoryRegistry,
    payer: Uuid,
    tier: &UserTier,
    offer: &ExtrasOffer,
    now: Timestamp,
) -> AppResult<ExtrasStanding> {
    let Some(row) = repos.reply_overage_settings.get(payer).await? else {
        return Ok(ExtrasStanding::Off);
    };
    match row.state {
        ExtrasState::Off => Ok(ExtrasStanding::Off),
        ExtrasState::Opening => Ok(ExtrasStanding::Opening),
        ExtrasState::Closing => Ok(ExtrasStanding::Closing),
        ExtrasState::Live => {
            let plan = repos.subscriptions.get_subscription_by_user(payer).await?;
            live_standing(repos, &row, tier, offer, plan.as_ref(), now).await
        }
    }
}

/// The carrier one more extra reply of `payer`, on `tier`, would sell on at
/// `now`; `None` when it would not sell.
///
/// Admission's reading, for a reader outside a reply: a paid plan of the
/// tier that sells them, no grant barring them, a live row and room under
/// the cap.
///
/// # Errors
///
/// Returns the repository error of any read.
pub async fn sells_now(
    repos: &RepositoryRegistry,
    payer: Uuid,
    tier: &UserTier,
    now: Timestamp,
) -> AppResult<Option<ExtrasCarrier>> {
    let plan = repos.subscriptions.get_subscription_by_user(payer).await?;
    let Some(offer) = offer(tier, plan.as_ref()) else {
        return Ok(None);
    };
    let memberships = repos.user_cohorts.list_for_user(payer).await?;
    if quota_policy::grant_bars_extras(&memberships, now) {
        return Ok(None);
    }
    let standing = spent_allowance_extras(repos, payer, tier, &offer, now).await?;
    Ok(standing.sells().then_some(offer.carrier))
}

/// A live row's standing: [`ExtrasStanding::Live`] while the write would
/// sell at `offer`, [`ExtrasStanding::Held`] otherwise.
async fn live_standing(
    repos: &RepositoryRegistry,
    row: &ExtrasSettings,
    tier: &UserTier,
    offer: &ExtrasOffer,
    plan: Option<&Subscription>,
    now: Timestamp,
) -> AppResult<ExtrasStanding> {
    let Some(sale) = extras_sale(offer, tier, Some(row), plan, now) else {
        return Ok(ExtrasStanding::Held);
    };
    let used = repos
        .reply_ledger
        .overage_replies(row.user_id, sale.window_start, sale.window_end)
        .await?;
    Ok(ExtrasStanding::Live {
        used,
        cap: sale.cap,
        resets_at: sale.window_end,
    })
}

/// A payer's extra replies, as their account page shows them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtrasView {
    /// Where they stand.
    pub standing: ExtrasStanding,
    /// Whether they sell with no opt-in: a coach seat.
    pub automatic: bool,
    /// A Plus or Pro payer's opt-in.
    pub enabled: bool,
    /// The cap the payer set.
    pub monthly_cap: Option<i64>,
    /// Whether opting in needs a cap.
    pub cap_required: bool,
    /// The catalogue lookup key an extra reply of the plan sells at; `None`
    /// when the plan sells none.
    pub price_key: Option<String>,
    /// Why the last change at the provider failed, if it did.
    pub last_error: Option<String>,
}

/// Where `user_id`'s extra replies stand at `now`.
///
/// # Errors
///
/// Returns the repository error of any read, and the configuration read's
/// own error.
pub async fn standing(
    inputs: &OverageInputs<'_>,
    user_id: Uuid,
    now: Timestamp,
) -> AppResult<ExtrasView> {
    let repos = ExtrasRepos::of_registry(inputs.repos);
    let row = repos
        .settings
        .get(user_id)
        .await?
        .unwrap_or_else(|| ExtrasSettings::off(user_id, now));
    let facts = read_facts(&repos, user_id, now).await?;
    let plan_tier = facts.plan.as_ref().map(|plan| plan.plan_tier.clone());
    let standing = match row.state {
        ExtrasState::Off => match wanted(&facts, &row) {
            Wanted::NotSold(why) => ExtrasStanding::NotSold(why),
            Wanted::NotChosen | Wanted::AsTheyAre | Wanted::Sold { .. } => {
                if !billing_switch::billing_open(inputs.admin_config, Some(user_id)).await? {
                    ExtrasStanding::NotSold(NotSold::BillingClosed)
                } else if row.refused_for == Some(ExtrasRefusal::NoPaymentMethod) {
                    ExtrasStanding::NotSold(NotSold::NoPaymentMethod)
                } else {
                    ExtrasStanding::Off
                }
            }
        },
        ExtrasState::Opening => ExtrasStanding::Opening,
        ExtrasState::Closing => ExtrasStanding::Closing,
        ExtrasState::Live => {
            let tier = facts.account_tier.clone().unwrap_or(UserTier::Starter);
            match offer(&tier, facts.plan.as_ref()).filter(|_| !facts.bars_extras) {
                Some(offer) => {
                    live_standing(inputs.repos, &row, &tier, &offer, facts.plan.as_ref(), now)
                        .await?
                }
                None => ExtrasStanding::Held,
            }
        }
    };
    let automatic = plan_tier
        .as_ref()
        .is_some_and(|tier| carrier_of(tier) == ExtrasCarrier::Seat);
    Ok(ExtrasView {
        standing,
        automatic,
        enabled: row.enabled,
        monthly_cap: row.monthly_cap_units,
        cap_required: !automatic,
        price_key: plan_tier.as_ref().and_then(extra_reply_key),
        last_error: row.last_error,
    })
}

/// What a payer asks of their extra replies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExtrasChoice {
    /// Whether they want them; a coach seat's are automatic and must say
    /// `true`.
    pub enabled: bool,
    /// The most a billing period may hold; required to opt a Plus or Pro
    /// plan in, optional on a seat.
    pub monthly_cap: Option<i64>,
}

/// Record `choice` for `user_id`, then move their extra replies to it.
///
/// A Plus or Pro payer opts in with a cap from 1 to `MAX_MONTHLY_CAP`, and
/// out with `enabled: false`, which keeps the cap. A coach seat's extra
/// replies are automatic: only the cap changes, and `enabled: false` is
/// refused. Opting out always works, whatever the plan's state; opting in is
/// refused on a plan that sells none and on an alpha or staff grant. A
/// change is announced as `extra_replies.turned_on`, `.turned_off` or
/// `.cap_changed`; a choice that changes nothing announces nothing.
///
/// The caller refuses an impersonated session, and an opt-in while billing
/// is closed. Takes the payer's billing lock; the caller must not hold it.
///
/// # Errors
///
/// Returns an invalid-input error for a choice the plan does not allow, and
/// the repository or provider error of what failed.
pub async fn choose(
    inputs: &OverageInputs<'_>,
    user_id: Uuid,
    choice: &ExtrasChoice,
    now: Timestamp,
) -> AppResult<ExtrasView> {
    if let Some(cap) = choice.monthly_cap {
        if !(1..=MAX_MONTHLY_CAP).contains(&cap) {
            return Err(AppError::invalid_input(format!(
                "the monthly cap on extra replies runs from 1 to {MAX_MONTHLY_CAP}"
            )));
        }
    }
    let _guard = inputs.repos.subscriptions.lock_billing(user_id).await?;
    let repos = ExtrasRepos::of_registry(inputs.repos);
    let facts = read_facts(&repos, user_id, now).await?;
    let mut row = repos
        .settings
        .get(user_id)
        .await?
        .unwrap_or_else(|| ExtrasSettings::off(user_id, now));
    let before = notice::Opted::of(&row);
    let plan_tier = facts.plan.as_ref().map(|plan| plan.plan_tier.clone());
    match plan_tier.as_ref().map(carrier_of) {
        Some(ExtrasCarrier::Seat) => {
            if !choice.enabled {
                return Err(AppError::invalid_input(
                    "a coach seat's extra replies are automatic and cannot be turned off",
                ));
            }
            // A row still closing what a Plus or Pro plan opened keeps its
            // cap: that carrier requires one.
            if choice.monthly_cap.is_some() || row.carrier != Some(ExtrasCarrier::Extras) {
                row.monthly_cap_units = choice.monthly_cap;
            }
        }
        Some(ExtrasCarrier::Extras) | None => {
            if choice.enabled {
                if plan_tier.as_ref().and_then(extra_reply_key).is_none() {
                    return Err(AppError::invalid_input(
                        "extra replies are not sold on this plan",
                    ));
                }
                if facts.bars_extras {
                    return Err(AppError::invalid_input(
                        "extra replies are not sold while an alpha or staff grant is in force",
                    ));
                }
                let Some(cap) = choice.monthly_cap else {
                    return Err(AppError::invalid_input(
                        "turning extra replies on needs a monthly cap",
                    ));
                };
                row.enabled = true;
                row.monthly_cap_units = Some(cap);
            } else {
                row.enabled = false;
            }
        }
    }
    if row.state == ExtrasState::Off {
        // A new choice asks the provider again after a refusal.
        row.last_error = None;
        row.refused_for = None;
    }
    row.updated_at = now;
    repos.settings.save(&row).await?;
    info!(
        user_id = %user_id,
        enabled = row.enabled,
        monthly_cap = ?row.monthly_cap_units,
        "a payer changed their extra replies"
    );
    notice::announce_choice(
        user_id,
        facts.plan.as_ref(),
        plan_tier.as_ref().map_or(ExtrasCarrier::Extras, carrier_of),
        before,
        notice::Opted::of(&row),
    );
    converge::converge_locked(inputs, user_id, now).await?;
    standing(inputs, user_id, now).await
}

/// The fields of `row` an `off` row holds no more: what bills it, at which
/// price and over which period. The opt-in, the cap, the customer and the
/// last closed subscription stay.
pub(crate) fn turn_off(row: &mut ExtrasSettings, now: Timestamp) {
    row.state = ExtrasState::Off;
    row.carrier = None;
    row.provider_subscription_id = None;
    row.subscription_status = None;
    row.price_key = None;
    row.period_start = None;
    row.period_end = None;
    row.decision_id = None;
    row.closing_since = None;
    row.close_requested_at = None;
    row.updated_at = now;
}

#[cfg(test)]
mod tests {
    use dravr_tronc::dates::Elapsed;
    use pierre_core::models::TenantId;

    use super::*;

    fn now() -> Timestamp {
        "2027-01-20T12:00:00Z"
            .parse()
            .expect("bug in the test: a timestamp that does not parse")
    }

    fn plan(tier: UserTier, status: SubscriptionStatus) -> Subscription {
        Subscription {
            id: Uuid::new_v4(),
            tenant_id: TenantId::generate(),
            user_id: Uuid::nil(),
            provider: "dummy".to_owned(),
            provider_customer_id: "cus_wanted".to_owned(),
            provider_subscription_id: Some("sub_wanted".to_owned()),
            status,
            plan_tier: tier,
            current_period_start: Some(now() - Elapsed::days(5)),
            current_period_end: Some(now() + Elapsed::days(25)),
            cancel_at_period_end: false,
            canceled_at: None,
            trial_end: None,
            metadata: None,
            created_at: now(),
            updated_at: now(),
            last_event_at: None,
        }
    }

    fn facts(tier: UserTier, status: SubscriptionStatus) -> Facts {
        Facts {
            plan: Some(plan(tier.clone(), status)),
            account_tier: Some(tier),
            bars_extras: false,
        }
    }

    fn opted_in() -> ExtrasSettings {
        let mut row = ExtrasSettings::off(Uuid::nil(), now());
        row.enabled = true;
        row.monthly_cap_units = Some(50);
        row
    }

    fn sold(carrier: ExtrasCarrier, tier: &UserTier) -> Wanted {
        Wanted::Sold {
            carrier,
            price_key: extra_reply_key(tier).expect("bug in the test: the tier sells extras"),
        }
    }

    #[test]
    fn the_first_matching_row_of_the_table_wins() {
        use SubscriptionStatus::{
            Active, Canceled, Incomplete, IncompleteExpired, PastDue, Paused, Trialing, Unpaid,
        };
        let plus = UserTier::AthletePlus;
        let coach = UserTier::Professional;
        let off = ExtrasSettings::off(Uuid::nil(), now());
        for status in [Canceled, Unpaid, IncompleteExpired, Paused] {
            assert_eq!(
                wanted(&facts(plus.clone(), status), &opted_in()),
                Wanted::NotSold(NotSold::PlanEnded),
                "bug: a plan in {status:?} still sells extra replies"
            );
        }
        let mut granted = facts(plus.clone(), Active);
        granted.bars_extras = true;
        assert_eq!(
            wanted(&granted, &opted_in()),
            Wanted::NotSold(NotSold::Cohort),
            "bug: an alpha or staff grant buys extra replies"
        );
        let mut pinned = facts(plus.clone(), Active);
        pinned.account_tier = Some(UserTier::AthletePro);
        assert_eq!(
            wanted(&pinned, &opted_in()),
            Wanted::NotSold(NotSold::TierOverridden),
            "bug: an account pinned to another tier buys at its plan's price"
        );
        assert_eq!(
            wanted(&facts(UserTier::Enterprise, Active), &opted_in()),
            Wanted::NotSold(NotSold::PlanSellsNone),
            "bug: a plan that sells no extra replies opens them"
        );
        assert_eq!(
            wanted(&facts(plus.clone(), PastDue), &off),
            Wanted::NotChosen,
            "bug: an opt-out is left alone because the plan is past due"
        );
        let mut no_cap = opted_in();
        no_cap.monthly_cap_units = None;
        assert_eq!(
            wanted(&facts(plus.clone(), Active), &no_cap),
            Wanted::NotChosen,
            "bug: a Plus payer with no cap buys extra replies"
        );
        assert_eq!(
            wanted(&facts(plus.clone(), PastDue), &opted_in()),
            Wanted::AsTheyAre,
            "bug: a past due plan moves an opted-in payer's extra replies"
        );
        for status in [Trialing, Incomplete] {
            assert_eq!(
                wanted(&facts(coach.clone(), status), &off),
                Wanted::NotSold(NotSold::PlanNotActive),
                "bug: a seat in {status:?} sells extra replies"
            );
        }
        assert_eq!(
            wanted(&facts(coach.clone(), Active), &off),
            sold(ExtrasCarrier::Seat, &coach),
            "bug: a paid coach seat needs an opt-in for its extra replies"
        );
        assert_eq!(
            wanted(&facts(plus.clone(), Active), &opted_in()),
            sold(ExtrasCarrier::Extras, &plus),
            "bug: an opted-in Plus payer is not sold extra replies on their own subscription"
        );
        let nobody = Facts {
            plan: None,
            account_tier: Some(plus),
            bars_extras: false,
        };
        assert_eq!(
            wanted(&nobody, &opted_in()),
            Wanted::NotSold(NotSold::NoPlan),
            "bug: an account with no plan is sold extra replies"
        );
    }

    #[test]
    fn admission_offers_only_a_paid_plan_of_the_accounts_own_tier() {
        let plus = UserTier::AthletePlus;
        let paid = plan(plus.clone(), SubscriptionStatus::Active);
        let offered = offer(&plus, Some(&paid)).expect("bug: a paid Plus plan offers extras");
        assert_eq!(
            offered.carrier,
            ExtrasCarrier::Extras,
            "bug: a Plus plan's extra replies are billed on the plan"
        );
        assert_eq!(
            offered.send_by, None,
            "bug: a plan that renews hurries its reports"
        );
        assert_eq!(
            offer(&UserTier::AthletePro, Some(&paid)),
            None,
            "bug: an account pinned off its plan's tier is offered extras"
        );
        assert_eq!(
            offer(
                &plus,
                Some(&plan(plus.clone(), SubscriptionStatus::PastDue))
            ),
            None,
            "bug: a past due plan is offered extras"
        );
        assert_eq!(
            offer(&UserTier::Starter, None),
            None,
            "bug: the free plan is offered extras"
        );
        let mut ending = paid;
        ending.cancel_at_period_end = true;
        let end = ending
            .current_period_end
            .expect("bug in the test: a period end");
        assert_eq!(
            offer(&plus, Some(&ending)).and_then(|offer| offer.send_by),
            Some(end - WINDOW_MARGIN),
            "bug: a plan ending at its period's end reports its extra replies after it ends"
        );
    }

    #[test]
    fn only_a_live_standing_with_room_sells() {
        let resets_at = now() + Elapsed::days(3);
        let live = |used, cap| ExtrasStanding::Live {
            used,
            cap,
            resets_at,
        };
        assert!(
            live(49, Some(50)).sells(),
            "bug: the last unit under the cap is refused"
        );
        assert!(!live(50, Some(50)).sells(), "bug: a spent cap still sells");
        assert!(
            live(5_000, None).sells(),
            "bug: a seat with no cap stops selling"
        );
        for held in [
            ExtrasStanding::Off,
            ExtrasStanding::Opening,
            ExtrasStanding::Held,
            ExtrasStanding::Closing,
            ExtrasStanding::NotSold(NotSold::Cohort),
        ] {
            assert!(!held.sells(), "bug: {held:?} sells");
        }
        assert_eq!(
            live(50, Some(50)).details(),
            json!({
                "state": "live",
                "cap": 50,
                "used": 50,
                "resets_at": "2027-01-23T12:00:00Z",
            }),
            "bug: a refusal's details lose what the cap words need"
        );
    }
}
