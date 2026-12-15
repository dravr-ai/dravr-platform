// ABOUTME: POST /api/user/legal-acceptance — the signed-in account accepts the current Terms and Privacy Policy and confirms it is 16+
// ABOUTME: The app's accept screen posts here; a Pending account reaches it, as the waiting screen's routes do (carnet#1081)

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The accept screen's one write.
//!
//! An account that owes an acceptance (its session payload's
//! `legal.outstanding`) is shown the accept screen, which posts the versions
//! it showed, the age confirmation and the client it runs in. The versions
//! must be the current ones; the acceptance is recorded from `gate`, the
//! account's What's New contact is synced (an account held for the Terms
//! had none, carnet#1081), and the account's legal status comes back.
//!
//! The account may be Pending: an account accepts before an admin approves
//! it, so the session is verified without the status gate
//! ([`crate::pending_session`]), as the waiting screen's routes are. A
//! support session is refused: an admin never accepts in a person's name.

use axum::{extract::State, http::HeaderMap, Json};
use serde::Deserialize;

use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::{
    LegalAcceptanceInput, LegalAcceptanceSource, LegalAcceptanceSurface, LegalStatus,
};
use pierre_services::legal_acceptance::record_legal_acceptance;
use pierre_services::product_update_contacts::sync_reader_contact;

use crate::pending_session::session_account;
use crate::AuthRoutesContext;

/// Body of `POST /api/user/legal-acceptance`.
#[derive(Debug, Deserialize)]
pub(crate) struct LegalAcceptanceRequest {
    /// The versions the screen showed and the age confirmation
    #[serde(flatten)]
    pub acceptance: LegalAcceptanceInput,
    /// The client the screen ran in
    pub surface: LegalAcceptanceSurface,
}

/// `POST /api/user/legal-acceptance` — record the signed-in account's
/// acceptance from its app's accept screen, and answer with its legal
/// status.
///
/// # Errors
///
/// An authentication error without a valid first-party session; a `403` for
/// a support session or a suspended account; a `400` carrying
/// `details.action` `accept_legal_terms` for versions other than the
/// current ones or an age not confirmed, and for the `server` surface, which
/// no person accepts in; or the store's error.
pub(crate) async fn handle_accept_legal(
    State(resources): State<AuthRoutesContext>,
    headers: HeaderMap,
    Json(body): Json<LegalAcceptanceRequest>,
) -> AppResult<Json<LegalStatus>> {
    let user = session_account(&resources, &headers, "accept the Terms and Privacy Policy").await?;
    if body.surface == LegalAcceptanceSurface::Server {
        return Err(AppError::invalid_input(
            "An acceptance is given in an app, never by the server",
        ));
    }
    record_legal_acceptance(
        &resources.repos,
        user.id,
        &body.acceptance,
        LegalAcceptanceSource::Gate,
        body.surface,
    )
    .await?;
    sync_reader_contact(&resources.config, &resources.repos, user.id).await;
    Ok(Json(
        resources
            .repos
            .legal_acceptances
            .legal_status(user.id)
            .await?,
    ))
}
