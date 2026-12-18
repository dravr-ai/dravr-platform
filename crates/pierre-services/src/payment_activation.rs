// ABOUTME: Activation on payment: a plan in force makes its pending account active and announces it once
// ABOUTME: A suspended account or a held address is never approved by a payment; a coach seat gets coach access
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Activation on payment (carnet#1062).
//!
//! A pending account whose plan is in force (trialing or active) is made
//! active by the payment, through the one approval every surface takes
//! ([`admin_ops::approve_user`], as a sign-up rule), and announced with the
//! one announcement ([`announce_approval`]), as approved by
//! [`PAID_PLAN_APPROVER`]. The billing webhook calls it for every applied
//! plan event, so it is idempotent: a renewal finds the account active and
//! announces nothing.
//!
//! A payment never decides what an admin decided: an admin account is left
//! as it is, a suspended account stays suspended, and a pending account whose
//! address a deleted account's tombstone holds is never approved. The last
//! two are logged at ERROR, since money was taken for an account that cannot
//! sign in: a person ends the plan and refunds it at the provider.
//!
//! A coach seat (the only plan on [`UserTier::Professional`]) also gives its
//! account coach access. An ended plan takes nothing back: neither the
//! active standing nor coach access, which an admin revokes.

use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::{Subscription, User, UserStatus, UserTier};
use pierre_database::RepositoryRegistry;
use tracing::{error, info};
use uuid::Uuid;

use crate::admin_ops::{self, AccountCaller, SignUpApproval};
use crate::import_tombstones::live_email_tombstone;
use crate::user_approval::{announce_approval, ApprovedAccount, UserApprovalNotifier};

/// Who a paid activation is announced as: `approved_by` on `user.approved`.
pub const PAID_PLAN_APPROVER: &str = "payment";

/// What a plan's payment did to the account it pays for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaymentActivation {
    /// The account has no plan row, or its plan is not trialing or active.
    NotEntitled,
    /// The account was deleted since the event named it.
    NoAccount,
    /// An admin's standing is never decided by a payment.
    AdminUntouched,
    /// This call made a pending account active, and announced it.
    Activated,
    /// The account was already active: nothing was announced.
    AlreadyActive,
    /// A suspended account pays for a plan. It stays suspended, and an
    /// ERROR asks a person to end the plan and refund it.
    StaysSuspended,
    /// A pending account whose address a deleted account's tombstone holds
    /// pays for a plan. It stays pending, and an ERROR asks a person to end
    /// the plan and refund it. A hold that could not be read is an error,
    /// which the provider retries, never this.
    HeldAddress,
}

impl PaymentActivation {
    /// Stable name for logs.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NotEntitled => "not_entitled",
            Self::NoAccount => "no_account",
            Self::AdminUntouched => "admin_untouched",
            Self::Activated => "activated",
            Self::AlreadyActive => "already_active",
            Self::StaysSuspended => "stays_suspended",
            Self::HeldAddress => "held_address",
        }
    }
}

/// What the status step decided, with the account as it now stands when it
/// is active: the account a coach seat's roles go to.
type Settled = (PaymentActivation, Option<User>);

/// Activate the account a plan in force pays for, and give a coach seat its
/// roles.
///
/// Reads the stored plan row, never the event: the row is what the event
/// left, and it already answers a cancellation that landed in between. The
/// order: no plan in force, no account, an admin, then the account's status.
/// The roles come last, after the announcement, so a failure there is
/// retried without the account going unannounced.
///
/// # Errors
///
/// The cause of an approval that was put back, a read or write failure, or
/// an account still pending after a write that found it decided. The webhook
/// then answers non-2xx and the provider retries the event.
pub async fn activate_on_payment(
    repos: &RepositoryRegistry,
    notifier: Option<&dyn UserApprovalNotifier>,
    user_id: Uuid,
) -> AppResult<PaymentActivation> {
    let Some(plan) = repos
        .subscriptions
        .get_subscription_by_user(user_id)
        .await?
        .filter(Subscription::is_entitled)
    else {
        return Ok(PaymentActivation::NotEntitled);
    };
    // SECURITY: Global lookup — the account a provider-signed plan event names
    let Some(user) = repos.users.get_global(user_id).await? else {
        info!(
            user_id = %user_id,
            "a paid plan names an account deleted since; nothing to activate"
        );
        return Ok(PaymentActivation::NoAccount);
    };
    // Before the approval, which refuses an admin account to a sign-up rule.
    if user.role.is_admin() {
        info!(
            user_id = %user_id,
            status = %user.user_status,
            "a paid plan names an admin account; its standing is left as it is"
        );
        return Ok(PaymentActivation::AdminUntouched);
    }

    let (activation, active) = settle_status(repos, notifier, &plan, user).await?;
    if let Some(account) = active {
        if plan.plan_tier == UserTier::Professional {
            grant_coach_seat_roles(repos, &account).await?;
        }
    }
    Ok(activation)
}

/// Act on the account's status: approve a pending one, keep an active one,
/// and never approve a suspended one or a held address.
async fn settle_status(
    repos: &RepositoryRegistry,
    notifier: Option<&dyn UserApprovalNotifier>,
    plan: &Subscription,
    user: User,
) -> AppResult<Settled> {
    match user.user_status {
        UserStatus::Active => Ok((PaymentActivation::AlreadyActive, Some(user))),
        UserStatus::Suspended => {
            refund_error(plan, "suspended");
            Ok((PaymentActivation::StaysSuspended, None))
        }
        UserStatus::Pending => {
            // A failed read of the hold is returned, never taken as held: the
            // webhook answers non-2xx and the provider retries, where a hold
            // read as held would record the event and strand a paid account.
            if live_email_tombstone(&*repos.import_tombstones, &user.email)
                .await?
                .is_some()
            {
                refund_error(plan, "held_address");
                return Ok((PaymentActivation::HeldAddress, None));
            }
            approve_paid_account(repos, notifier, plan, user).await
        }
    }
}

/// Approve a pending account its plan pays for, as a sign-up rule, then
/// announce it.
async fn approve_paid_account(
    repos: &RepositoryRegistry,
    notifier: Option<&dyn UserApprovalNotifier>,
    plan: &Subscription,
    user: User,
) -> AppResult<Settled> {
    let user_id = user.id;
    let caller = AccountCaller::sign_up_rule(None);
    let acting = caller.acting_on(user)?;
    match admin_ops::approve_user(repos, &acting, None).await? {
        SignUpApproval::Approved(approved) => {
            let account = approved.user;
            info!(
                user_id = %user_id,
                plan_tier = %plan.plan_tier,
                status = plan.status.as_str(),
                "a paid plan activated its pending account"
            );
            announce_approval(
                repos,
                notifier,
                &ApprovedAccount {
                    id: account.id,
                    email: &account.email,
                    display_name: account.display_name.as_deref(),
                },
                PAID_PLAN_APPROVER,
            )
            .await;
            Ok((PaymentActivation::Activated, Some(account)))
        }
        SignUpApproval::LostAtTheWrite => after_lost_write(repos, plan, user_id).await,
        SignUpApproval::PutBack(cause) => {
            error!(
                user_id = %user_id,
                error = %cause,
                "a paid account could not be given its tenant; it is pending again and the provider will retry"
            );
            Err(cause)
        }
    }
}

/// The approval's write found the account no longer pending, and does not
/// say why: read it again and act on what it is now.
async fn after_lost_write(
    repos: &RepositoryRegistry,
    plan: &Subscription,
    user_id: Uuid,
) -> AppResult<Settled> {
    // SECURITY: Global lookup — the account a provider-signed plan event names
    let Some(user) = repos.users.get_global(user_id).await? else {
        info!(
            user_id = %user_id,
            "a paid account was deleted while it was being activated"
        );
        return Ok((PaymentActivation::NoAccount, None));
    };
    match user.user_status {
        UserStatus::Active => Ok((PaymentActivation::AlreadyActive, Some(user))),
        UserStatus::Suspended => {
            refund_error(plan, "suspended");
            Ok((PaymentActivation::StaysSuspended, None))
        }
        UserStatus::Pending => Err(AppError::internal(format!(
            "the paid account {user_id} was decided meanwhile and still reads pending; the provider retries"
        ))),
    }
}

/// Give a coach seat's account coach access: the roster grant and the
/// coaching role, each only when it does not already hold.
///
/// The roster grant goes through the admin path, whose record the
/// `TrainingPeaks` reconciler never takes back; a flag that reconciler earned,
/// with no record, is recorded now. A grant already recorded is left as it
/// is, so the admin who made it stays on it across renewals.
///
/// Every plan event of the seat gives the access again, as it gives the tier
/// again. An admin's tier override is what holds against the plan: the
/// webhook then leaves the tier as the admin set it
/// (`admin_override_blocks_tier_change`), and this leaves coach access as the
/// admin set it, a revoke included.
async fn grant_coach_seat_roles(repos: &RepositoryRegistry, account: &User) -> AppResult<()> {
    let user_id = account.id;
    if repos.user_tier_overrides.get(user_id).await?.is_some() {
        info!(
            user_id = %user_id,
            "an admin tier override holds; the coach seat's access is left as the admin set it"
        );
        return Ok(());
    }
    let recorded = account.manages_roster
        && repos
            .users
            .manages_roster_admin_grant(user_id)
            .await?
            .is_some();
    if !recorded {
        admin_ops::set_user_manages_roster(repos, user_id, true, None).await?;
    }
    if !repos.users.coaches_others(user_id).await? {
        repos.users.set_coaches_others(user_id, true).await?;
        info!(
            user_id = %user_id,
            "a coach seat's account now coaches others"
        );
    }
    Ok(())
}

/// The ERROR a person acts on: a plan in force pays for an account a payment never activates.
///
/// `standing` says why: `suspended` or `held_address`. The plan is to be
/// ended and refunded at the provider; moving money stays a human decision.
fn refund_error(plan: &Subscription, standing: &'static str) {
    error!(
        user_id = %plan.user_id,
        billing_provider = %plan.provider,
        provider_subscription_id = plan.provider_subscription_id.as_deref(),
        plan_tier = %plan.plan_tier,
        status = plan.status.as_str(),
        standing,
        "a paid plan pays for an account a payment never activates; it stays as it is — end the plan and refund it at the provider"
    );
}
