// ABOUTME: The coach digest's 15 h default: every hour, the proposals a coach's silence decided keep the coach's plan
// ABOUTME: Each date put back is recorded as kept_at_default; the athlete is told once per sweep that keeps a date, in their room

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Silence keeps the coach's plan (carnet#1856; Phil, 2026-11-26).
//!
//! Once the athlete's clock reaches [`DECISION_HOUR`](super::DECISION_HOUR),
//! a proposal for that day (or an earlier one) is no longer waited on: the
//! hourly sweep ([`keep_plans_at_default`]) puts each such date back to the
//! live plan and tells the athlete the plan stays (carnet#1858).

use std::sync::Arc;

use dravr_tronc::dates::Timestamp;
use pierre_core::errors::AppResult;
use pierre_core::models::{NotificationRoom, TenantId};
use pierre_core::transport::Transport;
use pierre_database::repositories::OpenDraft;
use pierre_providers::ai_scope;
use pierre_services::athlete_clock::athlete_zone;
use pierre_services::athlete_notices::{tell_coach_silent, ProposalNotice};
use pierre_services::coach_plan_draft::{coach_plan_view, CoachDraftTarget};
use pierre_services::coach_roster::{roster_access, RosterAccess};
use pierre_tool_runtime::implementations::coach_session_editor::{
    keep_live_at_default, EditorThread,
};
use pierre_tool_runtime::implementations::plan_scope::PlanWriter;
use tracing::{info, warn};
use uuid::Uuid;

use super::{
    coach_home, dates_past_decision, gated, group_ids, room_thread, session_named, sessions_on,
    ProposedDate,
};
use crate::mcp::resources::ServerContext;
use crate::tools::runtime_adapter::into_runtime;

/// What one sweep of the 15 h default did.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DefaultSweep {
    /// The drafts it read.
    pub drafts: usize,
    /// The dates it put back to the live plan.
    pub kept: usize,
    /// Drafts it could not read or write; logged, retried on the next sweep.
    pub errors: usize,
}

/// The hourly 15 h default (carnet#1856): keep the coach's plan on every
/// proposed date their silence decided at `now`.
///
/// It reads every open draft of every tenant. Each date put back is recorded
/// in the plan's history as `kept_at_default`. A draft whose coach may no
/// longer act for the athlete is left as it stands.
pub(crate) async fn keep_plans_at_default(
    resources: &Arc<ServerContext>,
    now: Timestamp,
) -> DefaultSweep {
    let mut sweep = DefaultSweep::default();
    let tenants = match resources.common.repos.tenants.get_all().await {
        Ok(tenants) => tenants,
        Err(e) => {
            warn!(error = %e, "Coach digest: the tenants are unreadable; the 15 h default waits for the next sweep");
            sweep.errors += 1;
            return sweep;
        }
    };
    let run = async {
        for tenant in tenants {
            sweep_tenant(resources, tenant.id, now, &mut sweep).await;
        }
    };
    ai_scope::serve_over(Transport::PlatformJob, run).await;
    info!(
        drafts = sweep.drafts,
        kept = sweep.kept,
        errors = sweep.errors,
        "Coach digest: the 15 h default swept the open drafts"
    );
    sweep
}

/// The 15 h default over the open drafts of `tenant`.
async fn sweep_tenant(
    resources: &Arc<ServerContext>,
    tenant: TenantId,
    now: Timestamp,
    sweep: &mut DefaultSweep,
) {
    let drafts = match resources
        .common
        .repos
        .training_plans
        .list_open_drafts(&tenant.to_string())
        .await
    {
        Ok(drafts) => drafts,
        Err(e) => {
            warn!(error = %e, tenant_id = %tenant, "Coach digest: a tenant's drafts are unreadable");
            sweep.errors += 1;
            return;
        }
    };
    for draft in drafts {
        sweep.drafts += 1;
        let Some((athlete, coach)) = draft_people(&draft, tenant) else {
            sweep.errors += 1;
            continue;
        };
        match keep_one(resources, tenant, athlete, coach, now).await {
            Ok(kept) => sweep.kept += kept,
            Err(e) => {
                warn!(error = %e, athlete_user_id = %athlete, coach_user_id = %coach, "Coach digest: the 15 h default could not keep a coach's plan; the next sweep retries");
                sweep.errors += 1;
            }
        }
    }
}

/// The athlete and the coach of `draft`; `None` (logged) when either is not
/// a user id.
fn draft_people(draft: &OpenDraft, tenant: TenantId) -> Option<(Uuid, Uuid)> {
    if let (Ok(athlete), Ok(coach)) = (
        Uuid::parse_str(&draft.user_id),
        Uuid::parse_str(&draft.coach_user_id),
    ) {
        return Some((athlete, coach));
    }
    warn!(tenant_id = %tenant, "Coach digest: an open draft names an athlete or coach that is not a user id; the 15 h default skips it");
    None
}

/// Keep the coach's plan on the dates `coach`'s silence decided on
/// `athlete`'s draft; how many dates were put back.
async fn keep_one(
    resources: &Arc<ServerContext>,
    tenant: TenantId,
    athlete: Uuid,
    coach: Uuid,
    now: Timestamp,
) -> AppResult<usize> {
    let repos = &resources.common.repos;
    let target = CoachDraftTarget::new(tenant, athlete, coach);
    let zone = athlete_zone(repos, athlete).await;
    let today = zone.date_at(now);
    let view = coach_plan_view(repos, &target).await?;
    let due = dates_past_decision(view.proposed_dates(), today, &zone, now);
    let (Some(last), Some(draft)) = (due.last().copied(), view.draft.as_ref()) else {
        return Ok(0);
    };
    let live = view
        .live
        .as_ref()
        .map_or(&[][..], |live| live.weeks.as_slice());
    let key = last.to_string();
    let decided = ProposedDate {
        date: last,
        today: last == today,
        planned: sessions_on(live, &key),
        proposed: sessions_on(&draft.weeks, &key),
    };
    // One notice per sweep that keeps dates, keyed on the latest of them: the
    // draft lives on across days, and each of its dates is normally decided
    // on its own day, so a sweep keeping several (a missed hour) tells once.
    let proposal_id = format!("{}/{key}", draft.plan.id);
    let RosterAccess::Granted(groups) = roster_access(repos, coach).await? else {
        return Ok(0);
    };
    let Some(access) = gated(resources, coach, athlete, &group_ids(&groups)).await? else {
        return Ok(0);
    };
    if access.tenant != tenant {
        return Ok(0);
    }
    let thread = EditorThread {
        target,
        group: access.group.id,
        writer: PlanWriter {
            agent_id: None,
            tenant: coach_home(resources, coach).await?,
            user_id: coach,
        },
    };
    let runtime = into_runtime(resources);
    for date in due.clone() {
        keep_live_at_default(&runtime, &thread, date).await?;
    }
    if let Some(conversation_id) = room_thread(resources, &access).await {
        tell_coach_silent(
            repos,
            resources.common.notification_service.as_ref(),
            &ProposalNotice {
                tenant,
                athlete,
                proposal_id: &proposal_id,
                coach,
                session: &session_named(&decided),
                // The silence notice names no watch: the plan stayed as the
                // watch already holds it.
                watch_updated: false,
                conversation_id: &conversation_id,
                room: NotificationRoom::Group(access.group.id),
            },
        )
        .await;
    }
    info!(
        target: "notify",
        event = "coach_digest.kept_at_default",
        user_id = %athlete,
        tenant_id = %tenant,
        coach_user_id = %coach,
        dates = due.len(),
        "a proposal left undecided past 15:00 kept the human coach's plan"
    );
    Ok(due.len())
}
