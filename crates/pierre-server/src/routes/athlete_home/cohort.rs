// ABOUTME: GET /api/me/cohort — the cohort the athlete is in, the last day it holds and whether it holds now
// ABOUTME: Home's alpha banner reads it; the athlete only reads it, admins write it (carnet#2026)

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The athlete's own cohort.
//!
//! - `GET /api/me/cohort` — `{cohort, until, active, founding_offer}`: the cohort the account
//!   is known by (the first in listing order, so an alpha tester who is also
//!   staff reads `alpha`), the last day it holds in Montreal as an admin
//!   typed it (`null` for no end), whether it holds now, and whether a plan
//!   bought now carries the founding offer (carnet#1062). An account in no
//!   cohort reads `null`, `null`, `false` and `false`. An ended membership
//!   keeps its cohort, with `active: false`.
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
use pierre_runtime_context::AdminConfigLookup;
use pierre_services::admin_ops::founding_discount;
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
    /// Whether an athlete plan bought now carries the founding offer: an
    /// alpha membership, ended or not, while an admin keeps the offer on.
    pub founding_offer: bool,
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
            founding_offer: false,
        }));
    };
    let now = Timestamp::now();
    let config = resources
        .agent
        .admin_config
        .as_deref()
        .map(|config| -> &dyn AdminConfigLookup { config });
    let founding_offer = memberships
        .iter()
        .any(|held| held.cohort == UserCohort::Alpha)
        && founding_discount(config, auth.user_id, now)
            .await?
            .is_some();
    Ok(Json(OwnCohort {
        cohort: Some(grant.cohort),
        until: grant.until_at.map(last_day_of).transpose()?,
        active: grant.is_active_at(now),
        founding_offer,
    }))
}
