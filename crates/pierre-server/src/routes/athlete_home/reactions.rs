// ABOUTME: GET and PUT /api/me/reactions — which of the athlete's workouts the agent reacts to when one syncs
// ABOUTME: Every activity, key sessions only, or off; key sessions until the athlete chooses in Settings (carnet#2022)

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The athlete's reaction choice.
//!
//! - `GET /api/me/reactions` — `{"reactions": "every" | "key" | "off"}`; an
//!   athlete who chose nothing reads `key`.
//! - `PUT /api/me/reactions` with the same body — store the athlete's choice,
//!   answering as `GET` does. Any other value is refused with a 400 and
//!   changes nothing.
//!
//! Stored server-side, keyed by the user alone, so the web, the phone and the
//! routine engine agree whichever device the choice was made on.

use std::sync::Arc;

use axum::extract::State;
use axum::Json;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::ReactionChoice;
use pierre_middleware::extractors::AuthenticatedUser;
use serde::{Deserialize, Serialize};

use crate::mcp::resources::ServerContext;

/// Body of `GET /api/me/reactions`, and the answer to a `PUT`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub(super) struct ReactionsBody {
    /// Which of the athlete's workouts the agent reacts to.
    reactions: ReactionChoice,
}

/// Body of `PUT /api/me/reactions`. The value is read as text and checked
/// here, so a value that is not a choice is a 400 naming the ones that are.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(super) struct ReactionsUpdate {
    /// `every`, `key` or `off`.
    reactions: String,
}

/// `GET /api/me/reactions`.
pub(super) async fn get_reactions(
    State(resources): State<Arc<ServerContext>>,
    auth: AuthenticatedUser,
) -> AppResult<Json<ReactionsBody>> {
    let reactions = resources
        .common
        .repos
        .reaction_preferences
        .get_reactions(auth.user_id)
        .await?;
    Ok(Json(ReactionsBody { reactions }))
}

/// `PUT /api/me/reactions`.
pub(super) async fn put_reactions(
    State(resources): State<Arc<ServerContext>>,
    auth: AuthenticatedUser,
    Json(update): Json<ReactionsUpdate>,
) -> AppResult<Json<ReactionsBody>> {
    let Some(reactions) = ReactionChoice::parse(&update.reactions) else {
        let choices: Vec<&str> = ReactionChoice::ALL
            .into_iter()
            .map(ReactionChoice::as_str)
            .collect();
        return Err(AppError::invalid_input(format!(
            "reactions must be one of {}",
            choices.join(", ")
        )));
    };
    resources
        .common
        .repos
        .reaction_preferences
        .set_reactions(auth.user_id, reactions)
        .await?;
    Ok(Json(ReactionsBody { reactions }))
}
