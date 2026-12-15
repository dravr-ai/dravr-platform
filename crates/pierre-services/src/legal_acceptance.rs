// ABOUTME: Whether an account owes an acceptance of the terms and privacy policy, and the one checked write that records one
// ABOUTME: Every door that records an acceptance (sign-up, invitation, link page, accept screens, seeders) goes through here (carnet#1081)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Terms and privacy acceptance with the 16+ confirmation (carnet#1081).
//!
//! The read every surface shares, whether an account owes an acceptance, is
//! the repository's
//! ([`pierre_database::repositories::LegalAcceptanceRepository::legal_status`]).
//!
//! [`record_legal_acceptance`] is the one write a person's acceptance goes
//! through. It refuses before anything is stored when the versions sent are
//! not the current ones (a form loaded before a version moved) or the age is
//! not confirmed, with `details.action` [`LEGAL_ACCEPTANCE_ACTION`] so a
//! client shows the accept screen again. [`check_legal_acceptance`] is that
//! refusal alone, for a door that must refuse before it creates the account.
//!
//! An acceptance nobody gave is never recorded: a door that creates an
//! account without a screen (federated sign-in, in-chat sign-up, the CLI)
//! records nothing, and the account is asked later. The one exception is
//! [`seed_legal_acceptance`], for the accounts the server seeds itself.
//!
//! [`send_held`] is the one answer every proactive send asks before it goes
//! to an account: held while the account is `blocking` (phase C). A send
//! fails open, a read of the athlete's data by someone else fails closed
//! ([`LegalGate::holds`] returns the error to it).

use pierre_auth::user_status::LegalGate;
use pierre_core::constants::legal::MIN_AGE;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::{
    supported_ui_locale, LegalAcceptance, LegalAcceptanceInput, LegalAcceptanceSource,
    LegalAcceptanceSurface, LegalRequirement, LEGAL_ACCEPTANCE_ACTION,
};
use pierre_database::RepositoryRegistry;
use serde_json::json;
use tracing::{error, info, warn};
use uuid::Uuid;

/// Refuse an acceptance that cannot be recorded: versions other than the
/// current ones, or an age not confirmed.
///
/// # Errors
/// An invalid-input error carrying `details.action`
/// [`LEGAL_ACCEPTANCE_ACTION`] and the current requirement, so a client can
/// show the accept screen again with what it must show.
pub fn check_legal_acceptance(input: &LegalAcceptanceInput) -> AppResult<()> {
    let message = if !input.age_16_plus {
        format!("You must confirm you are {MIN_AGE} or older to use Dravr")
    } else if !input.names_current_versions() {
        "The Terms of Service or the Privacy Policy changed; review and accept the current versions"
            .to_owned()
    } else {
        return Ok(());
    };
    let mut refusal = AppError::invalid_input(message);
    refusal.details = Some(Box::new(json!({
        "action": LEGAL_ACCEPTANCE_ACTION,
        "required": LegalRequirement::CURRENT,
    })));
    Err(refusal)
}

/// Record `user_id`'s acceptance from `source` in `surface`, after
/// [`check_legal_acceptance`] admits it, and answer with it.
///
/// The locale is kept only when it names a language Dravr speaks.
///
/// # Errors
/// The refusal of [`check_legal_acceptance`], before anything is stored; or
/// the store's error.
pub async fn record_legal_acceptance(
    repos: &RepositoryRegistry,
    user_id: Uuid,
    input: &LegalAcceptanceInput,
    source: LegalAcceptanceSource,
    surface: LegalAcceptanceSurface,
) -> AppResult<LegalAcceptance> {
    check_legal_acceptance(input)?;
    let locale = supported_ui_locale(input.locale.as_deref());
    let accepted = repos
        .legal_acceptances
        .record_legal_acceptance(
            user_id,
            &input.terms_version,
            &input.privacy_version,
            source,
            surface,
            locale,
        )
        .await?;
    info!(%user_id, source = source.as_str(), surface = surface.as_str(), terms = %accepted.terms_version, privacy = %accepted.privacy_version, "Legal acceptance recorded");
    Ok(accepted)
}

/// Record a sign-up form's legal box on the account it just created, already
/// checked with [`check_legal_acceptance`] before the account was. `None` is a
/// door with no box, whose account is asked later.
///
/// A failed write is logged rather than failing the sign-up: the account
/// exists either way, and with no acceptance stored it is asked again, which
/// never claims an acceptance that was not recorded.
pub async fn record_signup_legal_answer(
    repos: &RepositoryRegistry,
    user_id: Uuid,
    legal: Option<&LegalAcceptanceInput>,
    source: LegalAcceptanceSource,
    surface: LegalAcceptanceSurface,
) {
    let Some(legal) = legal else {
        return;
    };
    if let Err(e) = record_legal_acceptance(repos, user_id, legal, source, surface).await {
        error!(%user_id, error = %e, "Account created but its legal acceptance not recorded; it will be asked again");
    }
}

/// Record the current acceptance on an account the server seeded, which no
/// person signed up for.
///
/// The accept screens then do not stand between the fixtures and the lanes
/// that drive them. Records nothing when the account already accepted the
/// current versions, so a seeder that runs at every boot appends no receipt
/// after the first.
///
/// # Errors
/// Returns the store's error.
pub async fn seed_legal_acceptance(repos: &RepositoryRegistry, user_id: Uuid) -> AppResult<()> {
    if repos
        .legal_acceptances
        .outstanding_legal(user_id)
        .await?
        .is_none()
    {
        return Ok(());
    }
    record_legal_acceptance(
        repos,
        user_id,
        &LegalAcceptanceInput::current(None),
        LegalAcceptanceSource::Seed,
        LegalAcceptanceSurface::Server,
    )
    .await
    .map(|_| ())
}

/// Whether a proactive send to `user_id` is held for the Terms.
///
/// A chat post, a notification's chat delivery, a phone push or a What's New
/// contact is held while the account is refused for the Terms (`blocking`,
/// carnet#1081). An account created before the gate is never held.
///
/// Fails open: when the acceptance cannot be read the send goes, and the
/// error is logged. A database hiccup must never silence an account; a read
/// of an athlete's data by someone else asks [`LegalGate::holds`] instead,
/// which refuses on the error.
pub async fn send_held(repos: &RepositoryRegistry, user_id: Uuid) -> bool {
    match LegalGate::new(repos.legal_acceptances.clone())
        .holds(user_id)
        .await
    {
        Ok(held) => held,
        Err(read_error) => {
            warn!(
                user_id = %user_id,
                error = %read_error,
                "Legal status unreadable before a proactive send; sending"
            );
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use pierre_core::constants::legal::{PRIVACY_ACCEPTANCE_VERSION, TERMS_ACCEPTANCE_VERSION};
    use pierre_core::errors::ErrorCode;

    use super::*;

    fn refusal_action(error: &AppError) -> Option<String> {
        error
            .details
            .as_ref()
            .and_then(|details| details["action"].as_str())
            .map(str::to_owned)
    }

    #[test]
    fn the_current_versions_with_the_age_confirmed_pass() {
        assert!(
            check_legal_acceptance(&LegalAcceptanceInput::current(None)).is_ok(),
            "bug: the current acceptance must be admitted"
        );
    }

    #[test]
    fn a_stale_version_is_refused_with_the_action() {
        for input in [
            LegalAcceptanceInput {
                terms_version: "2000-01-01".to_owned(),
                ..LegalAcceptanceInput::current(None)
            },
            LegalAcceptanceInput {
                privacy_version: "2000-01-01".to_owned(),
                ..LegalAcceptanceInput::current(None)
            },
        ] {
            let error = check_legal_acceptance(&input).expect_err("a stale version passed");
            assert_eq!(
                error.code,
                ErrorCode::InvalidInput,
                "bug: a stale form is a 400"
            );
            assert_eq!(
                refusal_action(&error).as_deref(),
                Some(LEGAL_ACCEPTANCE_ACTION),
                "bug: the refusal must tell the client to accept again"
            );
            let details = error.details.as_ref().expect("details");
            assert_eq!(
                details["required"]["terms_version"], TERMS_ACCEPTANCE_VERSION,
                "bug: the refusal carries the current terms version"
            );
            assert_eq!(
                details["required"]["privacy_version"], PRIVACY_ACCEPTANCE_VERSION,
                "bug: the refusal carries the current privacy version"
            );
        }
    }

    #[test]
    fn an_unconfirmed_age_is_refused_whatever_the_versions() {
        let input = LegalAcceptanceInput {
            age_16_plus: false,
            ..LegalAcceptanceInput::current(None)
        };
        let error = check_legal_acceptance(&input).expect_err("an unconfirmed age passed");
        assert_eq!(
            error.code,
            ErrorCode::InvalidInput,
            "bug: an unticked age is a 400"
        );
        assert!(
            error.message.contains("16 or older"),
            "bug: the refusal names the age: {}",
            error.message
        );
        assert_eq!(
            refusal_action(&error).as_deref(),
            Some(LEGAL_ACCEPTANCE_ACTION),
            "bug: the refusal must tell the client to accept again"
        );
    }
}
