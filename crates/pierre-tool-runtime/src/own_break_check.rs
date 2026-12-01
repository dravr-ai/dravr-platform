// ABOUTME: The athlete's own break baseline, read as themselves: is their current break unusual for them?
// ABOUTME: Takes the grant and the proof that no human coach receives their training, so nothing is read without both

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # The athlete's own break check
//!
//! What the unusual-break routine reads each morning for an athlete who
//! trains without a human coach (carnet#1793). The coach's roster check
//! ([`crate::missed_session_check`]) reads through a coach's seat and
//! consents; this one has no coach in it.
//!
//! ## What it takes to read
//!
//! [`OwnBreakRequest`] cannot be built without:
//!
//! - the athlete's **grant** ([`BaselineGrant`]): their active routine row.
//!   Learning a pattern to flag a deviation is profiling (Law 25 art. 8.1),
//!   so there is no reading before they turn it on or after they turn it off;
//! - the proof that they are **self-coached** ([`SelfCoached`]): while they
//!   share their training with a human coach the routine stands by and reads
//!   nothing.
//!
//! Both must be the same athlete's, or the check refuses.
//!
//! ## What it reads
//!
//! 1. The athlete's connections: a source that needs reconnecting makes the
//!    morning [`OwnBreak::Unreadable`], because the break may be sessions
//!    that never arrived.
//! 2. The dates of their recorded sessions over the baseline's window,
//!    scored by dravr-cageux's `training_gap`. No calendar, no plan, no
//!    wellness note.
//! 3. **Only when that reading is unusual**, their check-in answers since
//!    their last session: an athlete who said they are ill, in pain or away
//!    is not told their break is long ([`OwnBreak::Declared`]).
//!
//! The window and the history floor are the fixed ones the consent card
//! names; the shortest unusual break is the Coach Home threshold the coach's
//! check shares.

use std::sync::Arc;

use dravr_cageux::training_gap::{TrainingGap, TrainingGapReading};
use dravr_tronc::dates::{CivilDate, Zone};
use pierre_config::coach_home::CoachHomeConfig;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::BaselineGrant;
use pierre_services::coach_sharing::SelfCoached;
use uuid::Uuid;

use crate::activity_fetch::connection_grant_beside_session;
use crate::runtime::ToolRuntime;
use crate::session_days::score_breaks;

/// What one morning's check of an athlete's own break found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OwnBreak {
    /// A source needs reconnecting, or the activity read was cut or held
    /// back: no reading, so nothing is said.
    Unreadable,
    /// Under the history floor: no pattern to compare against yet.
    NotEnoughHistory,
    /// No break, or one within their own pattern.
    Usual,
    /// Longer than any earlier break of the window, and the athlete said in
    /// a check-in since their last session that they are ill, in pain or
    /// away: nothing is said for this break.
    Declared(TrainingGapReading),
    /// Longer than any earlier break of the window.
    Unusual(TrainingGapReading),
}

/// One athlete's own break check, as the routine asks for it.
#[derive(Debug, Clone, Copy)]
pub struct OwnBreakRequest<'req> {
    /// Their grant: the active routine row.
    pub grant: &'req BaselineGrant,
    /// The proof that no human coach receives their training.
    pub alone: &'req SelfCoached,
    /// Their zone, which their training days are read in.
    pub zone: &'req Zone,
    /// Their own civil today.
    pub today: CivilDate,
    /// The shortest break that can be unusual.
    pub thresholds: &'req CoachHomeConfig,
}

/// The athlete's own break baseline, read as themselves.
///
/// # Errors
///
/// An internal error when the grant and the proof name different athletes;
/// otherwise the repository error from the connection, activity or check-in
/// reads.
pub async fn check_own_breaks(
    resources: &Arc<dyn ToolRuntime>,
    request: OwnBreakRequest<'_>,
) -> AppResult<OwnBreak> {
    let athlete = request.grant.athlete();
    if request.alone.athlete() != athlete {
        return Err(AppError::internal(
            "the break grant and the self-coached proof name different athletes",
        ));
    }
    if source_needs_reconnecting(resources, athlete).await? {
        return Ok(OwnBreak::Unreadable);
    }
    let who = (athlete, request.grant.tenant_id());
    let scored = score_breaks(
        resources,
        who,
        request.zone,
        request.today,
        request.thresholds,
    )
    .await?;
    let reading = match scored {
        None => return Ok(OwnBreak::Unreadable),
        Some(TrainingGap::NotEnoughHistory { .. }) => return Ok(OwnBreak::NotEnoughHistory),
        Some(TrainingGap::Usual(_)) => return Ok(OwnBreak::Usual),
        Some(TrainingGap::Unusual(reading)) => reading,
    };
    if declared_a_pause(resources, athlete, reading.last_session).await? {
        return Ok(OwnBreak::Declared(reading));
    }
    Ok(OwnBreak::Unusual(reading))
}

/// Whether one of `athlete`'s connections needs reconnecting, in any tenant.
///
/// A grant flagged behind a session that still serves asks nothing of the
/// athlete, so it is not a dead source.
async fn source_needs_reconnecting(
    resources: &Arc<dyn ToolRuntime>,
    athlete: Uuid,
) -> AppResult<bool> {
    let connections = resources
        .repos()
        .provider_connections
        .get_for_user(athlete, None)
        .await?;
    for connection in &connections {
        if connection.status.requires_reauth()
            && !connection_grant_beside_session(resources, athlete, connection).await
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Whether `athlete` said in a check-in, on their last training day or any
/// day since, that they are ill, in pain or away. Read in each of their
/// tenants: an answer is filed where its card was posted.
async fn declared_a_pause(
    resources: &Arc<dyn ToolRuntime>,
    athlete: Uuid,
    last_session: CivilDate,
) -> AppResult<bool> {
    let repos = resources.repos();
    for tenant in repos.tenants.list_for_user(athlete).await? {
        let answers = repos
            .check_in_answers
            .answers_since(tenant.id, athlete, last_session)
            .await?;
        if answers.iter().any(|stored| stored.answer.declares_pause()) {
            return Ok(true);
        }
    }
    Ok(false)
}
