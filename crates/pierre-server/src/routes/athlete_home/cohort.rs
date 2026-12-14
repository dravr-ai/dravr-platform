// ABOUTME: GET /api/me/cohort — the cohort the athlete is in, the last day it holds and whether it holds now
// ABOUTME: Home's alpha banner reads it; the athlete only reads it, admins write it (carnet#2026)

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The athlete's own cohort.
//!
//! - `GET /api/me/cohort` — `{cohort, until, active}`: the cohort the account
//!   is known by (the first in listing order, so an alpha tester who is also
//!   staff reads `alpha`), the last day it holds in Montreal as an admin
//!   typed it (`null` for no end), and whether it holds now. An account in no
//!   cohort reads `{cohort: null, until: null, active: false}`. An ended
//!   membership keeps its cohort, with `active: false`.
//!
//! Read-only: an admin designates the cohort (`pierre-cli user cohort`, the
//! console), never the athlete.

use std::sync::Arc;

use axum::extract::State;
use axum::Json;
use dravr_tronc::dates::{CivilDate, Timestamp};
use pierre_core::errors::AppResult;
use pierre_core::models::{carried_cohort, last_day_of, UserCohort};
use pierre_middleware::extractors::AuthenticatedUser;
use serde::Serialize;

use crate::mcp::resources::ServerContext;

/// Body of `GET /api/me/cohort`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct OwnCohort {
    /// The cohort the account is known by; `null` when it is in none.
    pub cohort: Option<UserCohort>,
    /// The last day the membership holds, `YYYY-MM-DD` in Montreal; `null`
    /// for no end, or no cohort.
    pub until: Option<CivilDate>,
    /// Whether the membership holds now.
    pub active: bool,
}

/// `GET /api/me/cohort`.
pub(super) async fn get_cohort(
    State(resources): State<Arc<ServerContext>>,
    auth: AuthenticatedUser,
) -> AppResult<Json<OwnCohort>> {
    let memberships = resources
        .common
        .repos
        .user_cohorts
        .list_for_user(auth.user_id)
        .await?;
    let Some(grant) = carried_cohort(&memberships) else {
        return Ok(Json(OwnCohort {
            cohort: None,
            until: None,
            active: false,
        }));
    };
    Ok(Json(OwnCohort {
        cohort: Some(grant.cohort),
        until: grant.until_at.map(last_day_of).transpose()?,
        active: grant.is_active_at(Timestamp::now()),
    }))
}
