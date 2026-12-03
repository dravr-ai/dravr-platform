// ABOUTME: The commitment verdict on the routine engine: one athlete's morning pass, and the routine kept in step with their commitments
// ABOUTME: The engine decides when; the verdict is counted and worded by the platform from the athlete's sessions, with no model turn

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The commitment verdict as a routine (ADR-036, carnet#1795).
//!
//! An athlete who holds a commitment still open or labeled has one routine,
//! kind `commitment_verdict`, that fires every morning at 09:00 on their own
//! clock. Its firing runs one pass of
//! [`pierre_services::commitment_sweep`]: their due commitments are counted
//! against what they recorded, and at most one verdict goes out
//! ([`ServerCommitmentReporter`]).
//!
//! - **When** is the engine's: the wake, the morning window, quiet hours and
//!   a conversation the athlete is in.
//! - **What** is the sweep's and the reporter's: the freshness rule and the
//!   counts-only text. No model turn runs.
//! - **Where**: a promise made in a group's chat is answered there while the
//!   chat can take it; every other verdict goes where every routine's
//!   message goes: the athlete's door, the DM they last wrote from while its
//!   window is open, otherwise the app (carnet#1951).
//! - **Once a day** is the day's claim, the one every routine's post takes.
//!
//! The routine follows the athlete's commitments in three places: the
//! transaction that records one creates or resumes it, the firing rests it
//! once none is left, and every reconcile gives one to each athlete who
//! holds something unfinished ([`ensure_commitment_routines`]), which is
//! also what gives existing commitments their routine at deploy.

use std::str::FromStr;
use std::sync::Arc;

use dravr_tronc::dates::{Timestamp, Zone};
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::messaging::ChannelType;
use pierre_core::models::{Routine, TenantId};
use pierre_services::commitment_sweep::{athlete_pass, close_unsweepable, AthletePass, VerdictDay};
use pierre_tool_runtime::ToolRuntime;
use tracing::{info, warn};
use uuid::Uuid;

use crate::mcp::resources::ServerContext;
use crate::services::adapter_resolver::AdapterResolver;
use crate::services::commitment_refresher::ServerActivityRefresher;
use crate::services::commitment_reporter::ServerCommitmentReporter;
use crate::services::platform_post::PostSurface;
use crate::services::routine_engine::ReconcileOutcome;

/// Run `routine`'s morning pass for its owner, whose clock is `zone`, at
/// `now`.
///
/// The reporter and the refresher are built for the firing: held by the
/// engine they would give it a strong handle on the composition root.
///
/// # Errors
///
/// A database error when the athlete's commitments or the day's claim
/// cannot be read, or their local midnight is out of range.
pub(crate) async fn run_commitment_verdict(
    resources: &Arc<ServerContext>,
    resolver: &Arc<dyn AdapterResolver>,
    routine: &Routine,
    zone: &Zone,
    now: Timestamp,
) -> AppResult<AthletePass> {
    let since = zone
        .start_of_day(zone.date_at(now))
        .map_err(|e| AppError::internal(format!("the athlete's local midnight: {e}")))?;
    let reporter = ServerCommitmentReporter::new(Arc::clone(resources), Arc::clone(resolver));
    let runtime: Arc<dyn ToolRuntime> = Arc::<ServerContext>::clone(resources);
    let refresher = ServerActivityRefresher::new(runtime);
    let subject = routine.id.to_string();
    athlete_pass(
        &resources.common.repos,
        Some(&reporter),
        Some(&refresher),
        routine.tenant_id,
        routine.owner_user_id,
        VerdictDay {
            since,
            subject: &subject,
        },
        now,
    )
    .await
}

/// The surface a verdict's route label names: the channel it went out on,
/// or the app for a push.
pub(crate) fn verdict_surface(route: &str) -> PostSurface {
    ChannelType::from_str(route).map_or(PostSurface::InApp, PostSurface::Channel)
}

/// Give every athlete who holds a commitment still open or labeled their
/// verdict routine, active, counting a failure into `outcome`.
///
/// A commitment filed under ids that are not UUIDs names no routine owner
/// and can never be counted: once its window has closed it is closed out
/// here, as the sweep always did, rather than left open for ever.
pub(crate) async fn ensure_commitment_routines(
    resources: &ServerContext,
    now: Timestamp,
    outcome: &mut ReconcileOutcome,
) {
    let repos = &resources.common.repos;
    let athletes = match repos
        .commitments
        .athletes_with_unfinished_commitments()
        .await
    {
        Ok(athletes) => athletes,
        Err(e) => {
            warn!(error = %e, "Routines: the athletes holding a commitment are unreadable");
            outcome.errors += 1;
            return;
        }
    };
    for (tenant, user) in athletes {
        let woken = match (TenantId::parse_str(&tenant), Uuid::parse_str(&user)) {
            (Ok(tenant_id), Ok(user_id)) => {
                repos
                    .routines
                    .wake_commitment_verdict(tenant_id, user_id, now)
                    .await
            }
            _ => close_unsweepable(repos, &tenant, &user, now)
                .await
                .map(|closed| {
                    if closed > 0 {
                        info!(closed, "Routines: commitments filed under ids that name nobody were closed out");
                    }
                }),
        };
        if let Err(e) = woken {
            warn!(error = %e, "Routines: an athlete's verdict routine was not kept in step");
            outcome.errors += 1;
        }
    }
}
