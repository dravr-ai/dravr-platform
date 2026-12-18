// ABOUTME: The plan step at sign-up: whether an account is asked to choose a plan, and recording the free one (carnet#1062)
// ABOUTME: Skipped, cheapest read first, for whom billing is closed to, admins, held addresses, invitees, cohorts and payers

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The plan step (carnet#1062, Slice 5).
//!
//! Once billing is open to an account, the account is asked once to choose a
//! plan: a paid one goes through checkout and is recorded by its
//! subscription; the free one is recorded here, as the onboarding step
//! [`STEP_PLAN`] `complete`. The step is the server's alone: it is never one
//! of the wizard's steps, and the onboarding `PUT` route does not accept it.
//!
//! Choosing activates nothing by itself. A Pending account still waits for
//! the one activation rule there is, its verified address under
//! `signup_activate_on_verified_email`, or for a payment.
//!
//! Who is never asked, in the order [`plan_step`] reads it
//! ([`PlanStepSkip::ORDER`], cheapest first): an account billing is closed
//! to, an admin, a Pending account whose address a deleted account's
//! tombstone holds, one that chose the free plan, an invitee (an invitation,
//! a coach's or an admin's sign-up code, a held group invite: somebody else
//! decided or pays), any cohort member (alpha, staff, founding coach, ended
//! memberships included), a payer whose plan is not over, and an account an
//! admin pinned to a tier. A fact that cannot be read skips the step: an
//! account is never asked on a doubt.

use pierre_core::errors::{AppError, AppResult, ErrorCode};
use pierre_core::models::{TenantId, User, UserStatus};
use pierre_database::RepositoryRegistry;
use pierre_runtime_context::AdminConfigLookup;
use serde::Serialize;
use serde_json::json;
use tracing::{info, warn};
use uuid::Uuid;

use crate::billing_switch::{billing_open, closed_refusal};
use crate::import_tombstones;
use crate::intake::{STATUS_COMPLETE, STATUS_NOT_APPLICABLE};

/// The onboarding step the plan choice is recorded on.
pub use pierre_database::repositories::STEP_PLAN;

/// The one plan chosen at the plan step without paying: the free plan. A paid
/// plan is a checkout.
pub const CHOICE_STARTER: &str = "starter";

/// Why an account is not asked to choose a plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanStepSkip {
    /// Billing is closed to the account (`billing_launch.open`).
    BillingClosed,
    /// An admin.
    Admin,
    /// A Pending account whose address a deleted account's tombstone holds.
    EmailHeld,
    /// The account chose the free plan.
    ChoseStarter,
    /// An invitation settled it, or a coach's or an admin's sign-up code, or
    /// a held group invite: the coach's pool pays.
    Invited,
    /// A member of a cohort (alpha, staff, founding coach), ended
    /// memberships included.
    Cohort,
    /// A subscription whose status is not over.
    LiveSubscription,
    /// An admin pinned the account's tier.
    TierOverride,
}

impl PlanStepSkip {
    /// Every skip, in the order [`plan_step`] reads its fact: cheapest first.
    pub const ORDER: [Self; 8] = [
        Self::BillingClosed,
        Self::Admin,
        Self::EmailHeld,
        Self::ChoseStarter,
        Self::Invited,
        Self::Cohort,
        Self::LiveSubscription,
        Self::TierOverride,
    ];

    /// The skip as the API and the logs spell it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::BillingClosed => "billing_closed",
            Self::Admin => "admin",
            Self::EmailHeld => "email_held",
            Self::ChoseStarter => "chose_starter",
            Self::Invited => "invited",
            Self::Cohort => "cohort",
            Self::LiveSubscription => "live_subscription",
            Self::TierOverride => "tier_override",
        }
    }
}

/// Whether an account is asked to choose a plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanStep {
    /// Ask it.
    Ask,
    /// Do not, for this reason.
    Skip(PlanStepSkip),
}

impl PlanStep {
    /// Whether the account is asked.
    #[must_use]
    pub const fn asks(self) -> bool {
        matches!(self, Self::Ask)
    }

    /// Why the account is not asked; `None` when it is.
    #[must_use]
    pub const fn skip(self) -> Option<PlanStepSkip> {
        match self {
            Self::Ask => None,
            Self::Skip(skip) => Some(skip),
        }
    }
}

/// What one fact's read decides: a skip when the fact holds, and when it
/// could not be read (never ask on a doubt); nothing when it does not hold.
fn verdict(skip: PlanStepSkip, read: &AppResult<bool>) -> Option<PlanStep> {
    match read {
        Ok(false) => None,
        Ok(true) | Err(_) => Some(PlanStep::Skip(skip)),
    }
}

/// The facts [`plan_step`] reads about one account, each read only when the
/// skips before it did not hold.
struct Facts<'read> {
    repos: &'read RepositoryRegistry,
    config: Option<&'read dyn AdminConfigLookup>,
    user: &'read User,
    /// The status of the account's [`STEP_PLAN`] row, read once.
    plan_row: PlanRow,
}

/// The account's [`STEP_PLAN`] row status, as far as [`Facts`] has read it.
enum PlanRow {
    /// Not read yet.
    Unread,
    /// Read: the row's status, or `None` when the account has no row.
    Read(Option<String>),
}

impl Facts<'_> {
    /// The status of the account's [`STEP_PLAN`] row, if it has one.
    async fn plan_row(&mut self) -> AppResult<Option<&str>> {
        if matches!(self.plan_row, PlanRow::Unread) {
            let status = self
                .repos
                .user_onboarding
                .get_onboarding_steps(&self.user.id.to_string())
                .await?
                .into_iter()
                .find(|step| step.step_id == STEP_PLAN)
                .map(|step| step.status);
            self.plan_row = PlanRow::Read(status);
        }
        Ok(match &self.plan_row {
            PlanRow::Read(status) => status.as_deref(),
            PlanRow::Unread => None,
        })
    }

    /// Whether an invitation, a sign-up code or a held group invite brought
    /// the account in.
    async fn invited(&mut self) -> AppResult<bool> {
        if self.plan_row().await? == Some(STATUS_NOT_APPLICABLE) {
            return Ok(true);
        }
        let codes = &self.repos.signup_codes;
        Ok(codes.redemption_for(self.user.id).await?.is_some()
            || codes.held_group_invite(self.user.id).await?.is_some())
    }

    /// Whether `skip`'s fact holds for the account.
    async fn holds(&mut self, skip: PlanStepSkip) -> AppResult<bool> {
        let user_id = self.user.id;
        Ok(match skip {
            PlanStepSkip::BillingClosed => !billing_open(self.config, Some(user_id)).await?,
            PlanStepSkip::Admin => self.user.role.is_admin(),
            PlanStepSkip::EmailHeld => {
                self.user.user_status == UserStatus::Pending
                    && import_tombstones::email_held(self.repos, &self.user.email).await
            }
            PlanStepSkip::ChoseStarter => self.plan_row().await? == Some(STATUS_COMPLETE),
            PlanStepSkip::Invited => self.invited().await?,
            PlanStepSkip::Cohort => !self
                .repos
                .user_cohorts
                .list_for_user(user_id)
                .await?
                .is_empty(),
            PlanStepSkip::LiveSubscription => self
                .repos
                .subscriptions
                .get_subscription_by_user(user_id)
                .await?
                .is_some_and(|row| !row.status.is_over()),
            PlanStepSkip::TierOverride => {
                self.repos.user_tier_overrides.get(user_id).await?.is_some()
            }
        })
    }
}

/// Every skip read in [`PlanStepSkip::ORDER`], the first that holds
/// answering; a read that fails stops there, with the skip it was reading.
async fn read_plan_step(
    repos: &RepositoryRegistry,
    config: Option<&dyn AdminConfigLookup>,
    user: &User,
) -> Result<PlanStep, (PlanStepSkip, AppError)> {
    let mut facts = Facts {
        repos,
        config,
        user,
        plan_row: PlanRow::Unread,
    };
    for skip in PlanStepSkip::ORDER {
        let read = facts.holds(skip).await;
        if let Some(step) = verdict(skip, &read) {
            return read.map(|_| step).map_err(|error| (skip, error));
        }
    }
    Ok(PlanStep::Ask)
}

/// Whether `user` is asked to choose a plan, and why not when it is not.
///
/// Every skip is read in [`PlanStepSkip::ORDER`], and the first that holds
/// answers. An active account is asked too: one that proved its address
/// before choosing would otherwise never be. A read that fails is logged and
/// answers its skip: the account is not asked this time.
pub async fn plan_step(
    repos: &RepositoryRegistry,
    config: Option<&dyn AdminConfigLookup>,
    user: &User,
) -> PlanStep {
    match read_plan_step(repos, config, user).await {
        Ok(step) => step,
        Err((skip, error)) => {
            warn!(
                user_id = %user.id,
                skip = skip.as_str(),
                error = %error,
                "a plan-step fact could not be read; the account is not asked this time"
            );
            PlanStep::Skip(skip)
        }
    }
}

/// Settle the plan step of an account that joined its held invite's group.
///
/// The group's coach pays for it, as the hold said while it stood (the
/// `invited` skip), so the account is not asked once the hold is released.
///
/// # Errors
///
/// The onboarding write's failure.
pub async fn settle_by_group_join(
    repos: &RepositoryRegistry,
    user_id: Uuid,
    tenant: TenantId,
) -> AppResult<()> {
    repos
        .user_onboarding
        .set_onboarding_step(
            &user_id.to_string(),
            STEP_PLAN,
            STATUS_NOT_APPLICABLE,
            None,
            Some(&tenant.to_string()),
        )
        .await
}

/// The refusal of a plan choice the plan step does not ask of the account.
///
/// Billing closed is the checkout's own refusal ([`closed_refusal`]); any
/// other skip is a 409 carrying it as `details.reason`.
fn refuse_skipped(skip: PlanStepSkip) -> AppError {
    if skip == PlanStepSkip::BillingClosed {
        return closed_refusal();
    }
    let mut refusal = AppError::new(
        ErrorCode::ResourceAlreadyExists,
        "The plan step does not apply to this account",
    );
    refusal.details = Some(Box::new(json!({ "reason": skip.as_str() })));
    refusal
}

/// Record that `user` chose the free plan: the [`STEP_PLAN`] row `complete`,
/// with `tenant` as its audit column.
///
/// Returns `true` when this call recorded it, `false` when the account had
/// already chosen it, which writes nothing.
///
/// # Errors
///
/// The checkout's `billing_closed` refusal while billing is closed to the
/// account; a 409 naming the skip in `details.reason` for any account the
/// step does not ask; the repository's error when a fact cannot be read or
/// the row cannot be written. A fact that cannot be read is never answered
/// as a choice already made, nor as a skip that does not hold.
pub async fn choose_starter(
    repos: &RepositoryRegistry,
    config: Option<&dyn AdminConfigLookup>,
    user: &User,
    tenant: Option<TenantId>,
) -> AppResult<bool> {
    let step = read_plan_step(repos, config, user)
        .await
        .map_err(|(_, error)| error)?;
    match step {
        PlanStep::Ask => {
            let tenant = tenant.map(|id| id.to_string());
            repos
                .user_onboarding
                .set_onboarding_step(
                    &user.id.to_string(),
                    STEP_PLAN,
                    STATUS_COMPLETE,
                    None,
                    tenant.as_deref(),
                )
                .await?;
            Ok(true)
        }
        PlanStep::Skip(PlanStepSkip::ChoseStarter) => Ok(false),
        PlanStep::Skip(skip) => Err(refuse_skipped(skip)),
    }
}

/// Refuse a Pending `user` whose address a deleted account's tombstone holds
/// a plan choice or a checkout.
///
/// A Pending account that paid would be activated past the hold a deleted
/// account's address keeps on admission; the person clears the tombstone
/// first. An active account, which an admin or the cleared tombstone already
/// let in, is never refused here.
///
/// # Errors
///
/// The tombstone refusal (409, `details.error` `import_tombstoned`) while a
/// live tombstone names the address, and the repository's error when it
/// cannot be read: an address is never let through on a doubt.
pub async fn refuse_held_address(repos: &RepositoryRegistry, user: &User) -> AppResult<()> {
    if user.user_status != UserStatus::Pending {
        return Ok(());
    }
    let held =
        import_tombstones::live_email_tombstone(&*repos.import_tombstones, &user.email).await?;
    match held {
        Some(tombstone) => {
            info!(
                user_id = %user.id,
                tombstone_id = %tombstone.id,
                "a pending account whose address a tombstone holds was refused a plan"
            );
            Err(import_tombstones::refusal(&tombstone))
        }
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_skips_are_read_cheapest_first_in_the_designed_order() {
        // Pinned on purpose: each name is the API's `reason` / `details.reason`
        // value on `/api/billing/plan-step`; the order is the one the Slice 5
        // design fixes (carnet#1062).
        assert_eq!(
            PlanStepSkip::ORDER.map(PlanStepSkip::as_str),
            [
                "billing_closed",
                "admin",
                "email_held",
                "chose_starter",
                "invited",
                "cohort",
                "live_subscription",
                "tier_override",
            ],
            "bug: the plan step reads its skips out of the designed order"
        );
    }

    #[test]
    fn a_skip_serializes_as_it_is_spelled() {
        for skip in PlanStepSkip::ORDER {
            assert_eq!(
                serde_json::to_value(skip).unwrap(),
                json!(skip.as_str()),
                "bug: {skip:?} reaches the client under another name"
            );
        }
    }

    #[test]
    fn a_fact_that_holds_or_cannot_be_read_skips_the_step() {
        let skip = PlanStepSkip::Cohort;
        assert_eq!(
            verdict(skip, &Ok(false)),
            None,
            "bug: a fact that does not hold skips the step"
        );
        assert_eq!(
            verdict(skip, &Ok(true)),
            Some(PlanStep::Skip(skip)),
            "bug: a fact that holds does not skip the step for its reason"
        );
        assert_eq!(
            verdict(skip, &Err(AppError::database("connection reset"))),
            Some(PlanStep::Skip(skip)),
            "bug: an account is asked to pay on a fact nobody could read"
        );
    }

    #[test]
    fn a_choice_the_step_does_not_ask_is_refused_with_its_reason() {
        let closed = refuse_skipped(PlanStepSkip::BillingClosed);
        assert!(
            closed.code == ErrorCode::PermissionDenied,
            "bug: a closed switch is refused with {:?}",
            closed.code
        );
        assert_eq!(
            closed.details.as_deref(),
            Some(&json!({ "reason": "billing_closed" })),
            "bug: a closed switch is refused unlike a checkout"
        );
        for skip in [
            PlanStepSkip::Admin,
            PlanStepSkip::Cohort,
            PlanStepSkip::LiveSubscription,
        ] {
            let refused = refuse_skipped(skip);
            assert_eq!(refused.code, ErrorCode::ResourceAlreadyExists, "{skip:?}");
            assert_eq!(
                refused.details.as_deref(),
                Some(&json!({ "reason": skip.as_str() })),
                "bug: the refusal does not say why the step does not apply"
            );
        }
    }

    #[test]
    fn a_plan_step_says_whether_it_asks() {
        assert!(
            PlanStep::Ask.asks(),
            "bug: the step does not ask when it reads Ask"
        );
        assert_eq!(
            PlanStep::Ask.skip(),
            None,
            "bug: an asking step names a skip"
        );
        let skipped = PlanStep::Skip(PlanStepSkip::Admin);
        assert!(!skipped.asks(), "bug: a skipped step reads as asking");
        assert_eq!(
            skipped.skip(),
            Some(PlanStepSkip::Admin),
            "bug: a skipped step loses its reason"
        );
    }
}
