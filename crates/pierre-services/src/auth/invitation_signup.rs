// ABOUTME: Invitation sign-up on AuthService: a redeemed link becomes an active, verified account
// ABOUTME: The form's boxes are recorded as a registration records them; coach seats settle in crate::invitation, alpha invitations grant the cohort
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! An admin's or coach's invitation link redeemed into an account: active at
//! once, its address verified by the link, its answers to the form's boxes
//! recorded as a registration records them.

use std::fmt;
use std::sync::Arc;

use dravr_tronc::dates::Timestamp;
use pierre_auth::dto::auth::{RegisterResponse, RegistrationActivation};
use pierre_core::constants::error_messages;
use pierre_core::error_helpers::{user_state_error, validation_error};
use pierre_core::errors::AppResult;
use pierre_core::models::{
    InvitationKind, LegalAcceptanceInput, LegalAcceptanceSource, LegalAcceptanceSurface,
    ProductUpdateConsentSource, UserCohort, UserStatus,
};
use pierre_runtime_context::AdminConfigLookup;
use secrecy::SecretString;
use tracing::{error, info, warn};
use uuid::Uuid;

use pierre_database::repositories::user_invitations::invalid_invitation;

use super::AuthService;
use crate::admin_ops::{grant_on_sign_up, resolve_until};
use crate::intake::STATUS_NOT_APPLICABLE;
use crate::invitation::settle_coach_seat;
use crate::legal_acceptance::{check_legal_acceptance, record_signup_legal_answer};
use crate::link_token::split_link_token;
use crate::plan_step::STEP_PLAN;

/// The runtime admin configuration [`AuthService`] reads, printed by
/// presence only: the lookup is a trait object with no `Debug` of its own.
#[derive(Clone)]
pub(super) struct AdminConfig(Arc<dyn AdminConfigLookup>);

impl fmt::Debug for AdminConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("AdminConfigLookup")
    }
}

impl AuthService {
    /// Read runtime admin configuration through `config`: the default end
    /// date an alpha invitation's cohort membership takes (carnet#2026).
    /// Without one, the compiled default stands in.
    #[must_use]
    pub fn with_admin_config(mut self, config: Option<Arc<dyn AdminConfigLookup>>) -> Self {
        self.admin_config = config.map(AdminConfig);
        self
    }

    /// The runtime admin configuration this service reads, when one is wired.
    fn admin_config(&self) -> Option<&dyn AdminConfigLookup> {
        self.admin_config.as_ref().map(|config| config.0.as_ref())
    }

    /// Create the account an invitation was mailed for, with the password the
    /// invitee chose.
    ///
    /// The invitation is redeemed first, single-use: the account lands
    /// [`UserStatus::Active`] with `approved_by` set to the admin who sent
    /// it (none when that admin's account has since been deleted), and its
    /// address is recorded as verified, since following the link
    /// is the proof of the inbox that a verification mail would ask for. The
    /// account gets its personal tenant exactly as a registration does.
    ///
    /// # Errors
    ///
    /// Returns a validation error for a password [`Self::is_valid_password`]
    /// refuses, before the invitation is touched; the one uniform
    /// [`invalid_invitation`] error for a token that is malformed, unknown,
    /// expired, already redeemed, revoked or locked out; a user-state error
    /// when an account already exists for the invited address (the invitation
    /// is spent either way); or the repository's error when the account
    /// cannot be created.
    ///
    /// `analytics_consent` is the form's answer to the usage-analytics opt-in,
    /// recorded as a registration records it, `product_updates_email` its
    /// answer to the What's New box, recorded from `invitation`, and
    /// `legal_acceptance` its legal box, checked with the password before the
    /// invitation is touched and recorded from `invitation`.
    ///
    /// A coach-seat invitation also settles coach access and the coach role
    /// for the new account ([`crate::invitation::settle_coach_seat`]), with
    /// the inviter as the admin of the grant. An alpha invitation puts the
    /// new account in the alpha cohort through the cohort's default end date
    /// in admin configuration (carnet#2026), granted by the inviter. Every
    /// invitation settles the plan step (`plan`, `not_applicable`), so an
    /// invitee is never asked to choose a plan (carnet#1062). The answer
    /// carries the kind redeemed, so the caller can attribute the sign-up.
    #[tracing::instrument(skip_all, fields(route = "accept_invitation"))]
    pub async fn accept_invitation(
        &self,
        token: &str,
        password: String,
        display_name: Option<String>,
        analytics_consent: Option<bool>,
        product_updates_email: Option<bool>,
        legal_acceptance: Option<LegalAcceptanceInput>,
    ) -> AppResult<(RegisterResponse, InvitationKind)> {
        if !Self::is_valid_password(&password) {
            return Err(validation_error(error_messages::PASSWORD_TOO_WEAK));
        }
        if let Some(legal) = &legal_acceptance {
            check_legal_acceptance(legal)?;
        }
        let Some((selector, verifier_hash)) = split_link_token(token) else {
            return Err(invalid_invitation());
        };

        let repos = self.data.repos();
        let invitation = repos
            .user_invitations
            .redeem(&selector, &verifier_hash)
            .await?;

        if repos.users.get_by_email(&invitation.email).await?.is_some() {
            return Err(user_state_error(error_messages::USER_ALREADY_EXISTS));
        }

        // The link is spent by now: an admin who cannot be attributed
        // leaves the account unattributed rather than failing it.
        let approved_by = self.existing_admin(invitation.invited_by).await;
        let approval = (UserStatus::Active, Some(Timestamp::now()), approved_by);
        let (user_id, user, tenant_id) = self
            .create_account(
                &invitation.email,
                SecretString::from(password),
                display_name,
                approval,
                false,
                analytics_consent,
            )
            .await?;
        // The Terms first: the What's New sync holds an account that owes them.
        record_signup_legal_answer(
            self.data.repos(),
            user_id,
            legal_acceptance.as_ref(),
            LegalAcceptanceSource::Invitation,
            LegalAcceptanceSurface::Web,
        )
        .await;
        self.record_product_updates_answer(
            user_id,
            &user,
            tenant_id,
            product_updates_email,
            ProductUpdateConsentSource::Invitation,
        )
        .await;

        // Best-effort: the account exists and is active either way, and an
        // unconfirmed address only offers the confirmation mail again.
        if let Err(e) = repos.email_verification.mark_verified(user_id).await {
            warn!(user_id = %user_id, error = %e, "Invited account created but its address not marked verified");
        }

        // The account exists and the link is spent whatever happens here, so a
        // failed write is logged rather than failing the answer: the coach
        // then meets the role question and the request, as an uninvited coach
        // does, and an admin can still grant access from the console.
        if invitation.kind == InvitationKind::CoachSeat {
            if let Err(e) = settle_coach_seat(repos, user_id, tenant_id, approved_by).await {
                error!(user_id = %user_id, error = %e, "Coach-seat invitation redeemed but its seat and role not settled");
            }
        }
        // Likewise: whoever invited the account decided its plan, so it is
        // never asked to choose one; unrecorded, it is asked like a sign-up.
        if let Err(e) = repos
            .user_onboarding
            .set_onboarding_step(
                &user_id.to_string(),
                STEP_PLAN,
                STATUS_NOT_APPLICABLE,
                None,
                Some(&tenant_id.to_string()),
            )
            .await
        {
            error!(user_id = %user_id, error = %e, "Invitation redeemed but its plan step not settled");
        }
        // Likewise: an alpha tester whose membership could not be written
        // lands with their tier's caps, and an admin can still put them in
        // the cohort with `pierre-cli user cohort set`.
        if invitation.kind == InvitationKind::Alpha {
            if let Err(e) = self.grant_alpha_invitation(user_id, approved_by).await {
                error!(user_id = %user_id, error = %e, "Alpha invitation redeemed but its cohort membership not granted");
            }
        }

        info!(user_id = %user_id, invited_by = ?invitation.invited_by, kind = invitation.kind.label(), "Invited user created their account");

        Ok((
            RegisterResponse {
                user_id: user_id.to_string(),
                email: user.email.clone(),
                user_status: user.user_status,
                display_name: user.display_name,
                activation: RegistrationActivation::Active,
                message:
                    "Your account is ready. Sign in with your email and the password you chose."
                        .to_owned(),
                tenant_id,
            },
            invitation.kind,
        ))
    }

    /// Put an account an alpha invitation created in the alpha cohort,
    /// through the cohort's default end date in admin configuration and in
    /// the inviter's name.
    async fn grant_alpha_invitation(
        &self,
        user_id: Uuid,
        invited_by: Option<Uuid>,
    ) -> AppResult<bool> {
        let cohort = UserCohort::Alpha;
        let until_at = resolve_until(self.admin_config(), cohort, None).await?;
        grant_on_sign_up(
            self.data.repos(),
            user_id,
            cohort,
            until_at,
            invited_by,
            "alpha invitation",
        )
        .await
    }
}
