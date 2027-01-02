// ABOUTME: Self-serve sign-up on AuthService: the admin's bounds on a stranger's door, activation on a proven address
// ABOUTME: Split from auth.rs; the bounds themselves live in crate::signup_policy (carnet#1063)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The account rules a stranger's sign-up meets on top of a registration:
//! the kill switch and the 24-hour ceiling before anything is written, and,
//! with sign-up open to verified addresses, proving the address as what
//! activates the account.

use std::fmt;
use std::sync::Arc;

use tracing::{info, warn};
use uuid::Uuid;

use pierre_auth::dto::auth::{RegisterRequest, RegisterResponse, RegistrationActivation};
use pierre_auth::human_check::HumanCheck;
use pierre_core::constants::error_messages;
use pierre_core::errors::{AppError, AppResult, ErrorCode};
use pierre_core::models::{LegalAcceptanceSource, LegalAcceptanceSurface, User, UserStatus};

use super::AuthService;
use crate::admin_ops::{activate_pending_sign_up, AccountCaller};
use crate::import_tombstones::email_held;
use crate::signup_domains::SignupDomains;
use crate::signup_policy::{
    admit_self_signup, admits_waiting_accounts, refuse_if_paused, SignupPlace,
};

/// What this server checks a stranger's sign-up with, beyond the admin's
/// bounds.
#[derive(Clone, Default)]
pub struct SignupSafeguards {
    /// The bot check the public form runs, `None` without real keys;
    /// activation on a proven address works only behind one
    pub human_check: Option<Arc<dyn HumanCheck>>,
    /// The check on a typed address's domain; `None` on a local stack
    pub mail_domains: Option<SignupDomains>,
}

impl fmt::Debug for SignupSafeguards {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SignupSafeguards")
            .field("human_check", &self.human_check.is_some())
            .field("mail_domains", &self.mail_domains)
            .finish()
    }
}

/// Whether `error` refuses a registration because an account holds the
/// address. Never shown to whoever typed it on the public form.
#[must_use]
pub fn is_address_taken(error: &AppError) -> bool {
    error.code == ErrorCode::PermissionDenied
        && error.message.ends_with(error_messages::USER_ALREADY_EXISTS)
}

impl AuthService {
    /// Check strangers' sign-ups with `safeguards`.
    #[must_use]
    pub fn with_signup_safeguards(mut self, safeguards: SignupSafeguards) -> Self {
        self.safeguards = safeguards;
        self
    }

    /// Register an account through a door any stranger can reach: the public
    /// form, the messaging link page, in-chat sign-up.
    ///
    /// The admin's bounds apply first ([`admit_self_signup`]): a closed
    /// kill switch or a reached 24-hour ceiling refuses before anything is
    /// validated or written. Then the account is registered and may
    /// activate itself by proving its address.
    ///
    /// # Errors
    ///
    /// Returns a quota-exceeded error when sign-up is paused, and every
    /// error registration returns (invalid email, weak password, an
    /// existing account).
    pub async fn self_register(&self, request: RegisterRequest) -> AppResult<RegisterResponse> {
        self.register_in_place(
            request,
            LegalAcceptanceSource::Signup,
            LegalAcceptanceSurface::Web,
        )
        .await
    }

    /// [`Self::self_register`] from the messaging link page's sign-up form,
    /// whose legal box is recorded as given there (carnet#1081).
    ///
    /// # Errors
    ///
    /// Every error [`Self::self_register`] returns.
    pub async fn self_register_on_link_page(
        &self,
        request: RegisterRequest,
    ) -> AppResult<RegisterResponse> {
        self.register_in_place(
            request,
            LegalAcceptanceSource::LinkPage,
            LegalAcceptanceSurface::Messaging,
        )
        .await
    }

    /// Register within the admin's bounds, returning the place taken in the
    /// hourly ceiling when no account came of it.
    async fn register_in_place(
        &self,
        request: RegisterRequest,
        legal_source: LegalAcceptanceSource,
        legal_surface: LegalAcceptanceSurface,
    ) -> AppResult<RegisterResponse> {
        let place = self.admit_self_signup().await?;
        let registered = self
            .register_through(request, false, legal_source, legal_surface)
            .await;
        if registered.is_err() {
            place.give_back(self.data.repos()).await;
        }
        registered
    }

    /// Refuse now what the admin's bounds would refuse a self-serve sign-up
    /// for, taking no place: for a door with checks of its own to run before
    /// the account is written.
    ///
    /// # Errors
    ///
    /// Returns a quota-exceeded error when sign-up is paused.
    pub async fn refuse_if_signup_paused(&self) -> AppResult<()> {
        refuse_if_paused(self.data.database(), self.data.repos()).await
    }

    /// What the public form tells a registration for `email` it waits on,
    /// whether or not an account holds the address: the rules' answer, with
    /// `code_vouched` saying the form carried a live signup code. It leaves
    /// out an account deleted from the address, which would say one existed;
    /// that person learns they are in review once the address is theirs.
    ///
    /// # Errors
    ///
    /// Returns an error if the stored auto-approval setting cannot be read.
    pub async fn announced_activation(
        &self,
        email: &str,
        code_vouched: bool,
    ) -> AppResult<RegistrationActivation> {
        let admission = self.admission_by_rule(email).await?;
        Ok(if admission.admits(false) {
            RegistrationActivation::Active
        } else if code_vouched || admission.waits_for_proof() {
            RegistrationActivation::ConfirmEmail
        } else {
            RegistrationActivation::Review
        })
    }

    /// Admit a self-serve sign-up into the admin's bounds
    /// ([`admit_self_signup`]).
    ///
    /// A server whose environment sets `AUTO_APPROVE_USERS=true` admits
    /// everyone on purpose (local development, the SDK's test server): its
    /// sign-ups take no place, so the hourly ceiling never fills there. The
    /// switch and the 24-hour ceiling hold all the same.
    pub(super) async fn admit_self_signup(&self) -> AppResult<SignupPlace> {
        let posture = &self.config.app_behavior;
        if posture.auto_approve_users_from_env && posture.auto_approve_users {
            self.refuse_if_signup_paused().await?;
            return Ok(SignupPlace::none());
        }
        admit_self_signup(self.data.database(), self.data.repos()).await
    }

    /// Whether a rule admits `email` once it is proven. Rules that cannot be
    /// read admit nobody.
    pub(super) async fn admitted_once_proven(&self, email: &str) -> bool {
        match self.admission_for(email).await {
            Ok(admission) => admission.waits_for_proof(),
            Err(e) => {
                warn!(error = %e, "Could not read the sign-up rules; the account waits for review");
                false
            }
        }
    }

    /// Whether a sign-up rule may activate `user` without an admin deciding:
    /// it is still pending, no deleted account's tombstone holds its
    /// address, and it does not hold the admin role.
    ///
    /// An admin is approved by an admin (carnet#1589). A pending account
    /// that holds the role (one set back to pending, or given the role by a
    /// write that did not check its status) would otherwise hold every
    /// power the moment an open sign-up rule, a standing allow or a signup
    /// code let it in. It waits for an approval like any account no rule
    /// admits.
    pub(super) async fn may_self_activate(&self, user: &User) -> bool {
        user.user_status == UserStatus::Pending
            && !user.role.is_admin()
            && !email_held(self.data.repos(), &user.email).await
    }

    /// Re-evaluate the sign-up rules for an existing Pending user.
    ///
    /// When `AUTO_APPROVE_DOMAINS` gains a domain, an admin allow-lists the
    /// exact address or sign-up opens to verified addresses after a user
    /// registered, this promotes them to Active on their next login,
    /// attributing `approved_by` to the allow-listing admin when the promotion
    /// comes from a per-email pre-approval. A signup code entered before the
    /// address was proven is applied here too.
    ///
    /// Each of those asks for a proven address; only `AUTO_APPROVE_USERS`
    /// does not (`super::approval`). While the sign-up switch is closed only
    /// an admin's own allow promotes. An address a deleted account's
    /// tombstone holds is never promoted until it is explicitly cleared, nor
    /// an account that holds the admin role, ever
    /// ([`Self::may_self_activate`]).
    ///
    /// `user` is the caller's earlier read, and the promotion lands only
    /// while the stored account is still pending
    /// ([`activate_pending_sign_up`]). Once a rule admits the account,
    /// `user` leaves with the status the store holds, whether or not the
    /// promotion landed: a caller that signs the account in refuses one
    /// suspended since its read (`Self::reject_if_suspended`). An account no
    /// rule admits is not read again, and leaves as the caller read it.
    pub(super) async fn auto_approve_if_eligible(&self, user: &mut User) -> AppResult<()> {
        if !self.may_self_activate(user).await {
            return Ok(());
        }
        let proven = self.address_proven(user.id).await;

        // A signup code entered before the address was proven (carnet#1128).
        if proven && admits_waiting_accounts(self.data.database()).await {
            if let Some(redemption) = self.code_awaiting_activation(user.id).await {
                let stored = self.activate_by_code(user, redemption.granted_by).await?;
                user.user_status = stored.user_status;
                user.approved_at = stored.approved_at;
                return Ok(());
            }
        }

        let admission = self.admission_for(&user.email).await?;
        if !admission.admits(proven) {
            return Ok(());
        }
        let rule = AccountCaller::sign_up_rule(admission.approved_by());
        let activation =
            activate_pending_sign_up(self.data.repos(), &rule.acting_on(user.clone())?).await?;
        // Said only of an activation that landed; one that did not is
        // logged where it was found decided.
        if activation.activated {
            info!(user_id = %user.id, "Retroactive auto-approval for pending user");
        }
        user.user_status = activation.user.user_status;
        user.approved_at = activation.user.approved_at;

        Ok(())
    }

    /// Whether `user_id` has proven their address. A verification state that
    /// cannot be read counts as unproven, so a database hiccup never
    /// activates an account.
    async fn address_proven(&self, user_id: Uuid) -> bool {
        match self
            .data
            .repos()
            .email_verification
            .is_verified(user_id)
            .await
        {
            Ok(verified) => verified,
            Err(e) => {
                warn!(user_id = %user_id, error = %e, "Could not read the verification state; the account stays pending");
                false
            }
        }
    }

    /// Whether `user`, still Pending, waits only on proving its address: no
    /// admin is asked to review it, so the next step is the confirmation
    /// link, not an approval. That holds while a rule admits the address once
    /// it is proven (`super::approval`), or when a signup code it redeemed
    /// waits for the proof (carnet#1128) and sign-up is open. A state that
    /// cannot be read counts as not waiting on the address, so the athlete is
    /// told the account is in review rather than sent after a link that
    /// activates nothing.
    pub async fn awaits_email_proof(&self, user: &User) -> bool {
        // An admin's account waits on an admin's approval, whatever it
        // proves ([`Self::may_self_activate`]).
        if user.user_status != UserStatus::Pending || user.role.is_admin() {
            return false;
        }
        let repos = self.data.repos();
        match repos.email_verification.is_verified(user.id).await {
            Ok(false) => {}
            Ok(true) => return false,
            Err(e) => {
                warn!(user_id = %user.id, error = %e, "Could not read the verification state; reporting the account as in review");
                return false;
            }
        }
        if self.admitted_once_proven(&user.email).await {
            return true;
        }
        admits_waiting_accounts(self.data.database()).await
            && self.code_awaiting_activation(user.id).await.is_some()
    }

    /// What `user` waits on, as a registration would have answered: `Active`
    /// for an active account; for a Pending one `ConfirmEmail` while it waits
    /// only on proving its address ([`Self::awaits_email_proof`]), else
    /// `Review`. `None` for a suspended account, which waits on nothing.
    ///
    /// Nothing about self-activation is stored on the account, so this
    /// re-derives it from the inputs registration used: the sign-up rules,
    /// the address's tombstone, a signup code waiting on the proof, and
    /// whether the address is already proven.
    pub async fn activation_of(&self, user: &User) -> Option<RegistrationActivation> {
        match user.user_status {
            UserStatus::Active => Some(RegistrationActivation::Active),
            UserStatus::Pending => Some(if self.awaits_email_proof(user).await {
                RegistrationActivation::ConfirmEmail
            } else {
                RegistrationActivation::Review
            }),
            UserStatus::Suspended => None,
        }
    }

    /// Apply the approval decision to a user who has just proven their address.
    ///
    /// Verification and approval are separate gates on purpose. Confirming an
    /// address proves the person owns the inbox; it does not decide whether this
    /// deployment lets them in. So a verified user is promoted to `Active` only
    /// when the auto-approval decision already says yes — the global switch, a
    /// per-email pre-approval, or a domain on the allow-list.
    ///
    /// That keeps one code path working in both postures. While the deployment is
    /// invite-only, or its sign-up switch closed, the user stays `Pending`, but
    /// *verified* pending, so the waiting screen can say the address is
    /// confirmed and review is what's outstanding.
    /// Open sign-up to verified addresses (`signup_activate_on_verified_email`)
    /// and the same call promotes them immediately, with no second
    /// implementation for "open signup".
    ///
    /// `first_proof` is what the repository's `mark_verified`
    /// returned: when this proof is the address's first and the account still
    /// waits, the admins are emailed.
    ///
    /// Returns the status the user now holds.
    ///
    /// # Errors
    ///
    /// Returns an error if the user cannot be loaded or the status write fails.
    pub async fn apply_approval_after_verification(
        &self,
        user_id: Uuid,
        first_proof: bool,
    ) -> AppResult<UserStatus> {
        let Some(mut user) = self.data.repos().users.get_global(user_id).await? else {
            return Err(AppError::not_found("User not found"));
        };

        // Suspended accounts are never revived by confirming an email.
        if user.user_status != UserStatus::Pending {
            return Ok(user.user_status);
        }

        self.auto_approve_if_eligible(&mut user).await?;
        if first_proof {
            self.mail_admins_if_pending(&user);
        }
        Ok(user.user_status)
    }
}
