// ABOUTME: A human coach's draft of a coached athlete's plan on the tool path — the save into it, the read of it, and publish_training_plan
// ABOUTME: Also the publish entry point the subject-plan route shares: the service's publish, the rails every live plan write runs, the calendar push

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # A coach's draft, on the tool path (carnet#1069)
//!
//! When a group's human coach acts for a coached athlete
//! ([`PlanScope::acting_for`]), `save_training_plan` writes the coach's
//! draft of the athlete's plan rather than the season the athlete reads
//! ([`save_into_draft`]), `get_training_plan` returns the draft beside the
//! live plan ([`draft_section`]), and `publish_training_plan` makes the
//! draft live or throws it away ([`PublishTrainingPlanTool`]).
//!
//! Publishing goes through [`publish_draft_live`], which the subject-plan
//! route behind the coach's Publish button calls too: the service's publish
//! ([`publish_coach_draft`]) — goal fact, one transaction, the
//! `training_plan.published` record, the athlete's `coach_plan_published`
//! notice — then the rails every live plan write runs
//! ([`run_live_plan_rails`]), then the push onto the athlete's chosen
//! calendar (carnet#1492). Neither path can publish without the other's
//! steps.

use crate::annotations::{annotations, Effect, Reach};
use crate::tool_data::{ToolData, WriteKind};
use dravr_barrage::Stream;
use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use dravr_tronc::dates::CivilDate;
use dravr_tronc::mcp::schema::{Tool, ToolResponse};
use dravr_tronc::mcp::tool::{McpTool, ToolCapabilities, ToolContext};
use pierre_core::errors::AppResult;
use pierre_core::models::TenantId;
use pierre_database::repositories::training_plans::PlanAuthor;
use pierre_database::repositories::{
    PlanChangeKind, PlanChangeSource, PlanOutlineInput, PlanWeekInput, SaveDraftParams,
};
use pierre_database::RepositoryRegistry;
use pierre_mcp_schema::PropertySchema;
use pierre_memory::training_plans::PlanWeek;
use pierre_providers::ai_scope;
use pierre_services::coach_plan_draft::{
    discard_coach_draft, draft_over, publish_coach_draft, CoachDraftPublish, CoachDraftTarget,
    DraftState, PublishedCoachDraft,
};
use pierre_services::coach_plan_room_post::{
    plan_change, post_plan_published, PlanRoomPost, RoomPostOutcome,
};
use pierre_services::plan_change_history::{self, record_plan_change, PlanChange};
use pierre_services::plan_fueling::FuelingDisclosure;
use pierre_tools_core::ToolResult;
use serde_json::{json, Value};
use tracing::info;
use uuid::Uuid;

use super::own_plan_telemetry;
use super::plan_scope::{resolve_plan_scope, PlanScope, PlanScopeRequest, PlanSubject};
use super::training_plan_authorship::load_conversation;
use super::training_plan_push::{calendar_preview_after_save, push_after_write, AthleteNotice};
use super::training_plan_rails::{draft_plan_safety, run_live_plan_rails, LivePlanWrite};
use super::training_plans_output::{
    race_summary, saved_weeks, CalendarPushOutcome, DraftSection, PlanEnvelopeReport,
    PlanSafetyReport, PublishStatus, PublishTrainingPlanResult, SaveTrainingPlanResult,
};
use crate::context::ToolExecutionContext;
use crate::conversions::{
    answers_with, object_schema, ok_typed, tool_definition, tool_result_to_response,
};
use crate::runtime::ToolRuntime;
use crate::security::RuntimeTool;
use crate::turn_end::TurnEnd;

/// The tool's name, as the scope check and the log lines name it.
const PUBLISH_TOOL: &str = "publish_training_plan";

/// A coach's save, validated, on its way into their draft.
pub(super) struct DraftSave<'a> {
    /// Whose draft.
    pub(super) target: &'a CoachDraftTarget,
    /// The athlete's roster name, for the reply; `None` on the athlete's own
    /// overlay, which their own agent writes (carnet#1841).
    pub(super) athlete: Option<&'a str>,
    /// The agent the coach's turn answers as.
    pub(super) author: PlanAuthor<'a>,
    /// A goal fact of the athlete's the payload named and the save verified.
    pub(super) goal_fact_id: Option<&'a str>,
    /// The outline, when the save re-lays one.
    pub(super) outline: Option<PlanOutlineInput<'a>>,
    /// The weeks.
    pub(super) weeks: &'a [PlanWeekInput<'a>],
    /// The weeks the save writes over: the coach's draft over the live plan,
    /// else the live weeks the draft opens from. What the plan's change
    /// history compares the saved weeks with (carnet#1815).
    pub(super) written_over: &'a [PlanWeek],
    /// Argument keys the tool does not declare, reported back.
    pub(super) ignored_arguments: Vec<String>,
}

/// Write a coach's save into their draft of the athlete's plan, or the
/// athlete's own agent's unasked save into the athlete's own overlay
/// (carnet#1841).
///
/// Nothing the athlete trains on changes: not their season, not their goal
/// fact, not their calendar, and nothing is reported as a write to their
/// plan. The reply says so, and names what makes the draft live: the coach's
/// publish, or the athlete's accept. It carries the two safety-shaped
/// findings on the draft view ([`draft_plan_safety`]), so the writer learns
/// of a ramp spike or crowded hard days while the draft is still a draft.
///
/// A save that changed a date or laid an outline is recorded in the plan's
/// change history as the agent's, naming the dates whose sessions it changed
/// over the weeks it wrote over (carnet#1815); a save that changed neither
/// records nothing.
///
/// # Errors
///
/// Returns the repository error from the save, and invalid input for a
/// weeks-only save with no season to draft them over.
pub(super) async fn save_into_draft(
    state: &Arc<dyn ToolRuntime>,
    repos: &RepositoryRegistry,
    save: DraftSave<'_>,
) -> AppResult<ToolResult> {
    let target = save.target;
    let laid_outline = save.outline.is_some();
    let saved = repos
        .training_plans
        .save_draft_bundle(&SaveDraftParams {
            owner: target.owner(),
            author: save.author,
            goal_fact_id: save.goal_fact_id,
            outline: save.outline,
            weeks: save.weeks,
            transport_policy: ai_scope::derived_policy(),
        })
        .await?;
    // A draft reaches no calendar, so in a chat turn the save gives back the
    // destructive charge its label took, and a draft written in batches is
    // not refused at its fourth (carnet#1702).
    if let Some(end) = TurnEnd::here() {
        end.hand_over();
    }
    let draft = &saved.draft.plan;
    info!(
        athlete_user_id = %target.athlete(),
        coach_user_id = %target.coach(),
        draft_id = %draft.id,
        opened = saved.opened,
        outline_drafted = saved.draft.outline_drafted,
        weeks_saved = saved.weeks.len(),
        own_overlay = target.is_own(),
        "agent saved into a draft of an athlete's plan"
    );
    let dates = plan_change_history::dates_changed(save.written_over, &saved.weeks);
    if laid_outline || !dates.is_empty() {
        let change = PlanChange {
            source: PlanChangeSource::Agent,
            kind: PlanChangeKind::AgentDraft,
            dates: &dates,
        };
        record_plan_change(repos, target, change).await;
    }
    // The athlete's own agent's unasked save is their proposal (carnet#1845).
    own_plan_telemetry::proposal_made(target, dates.len());
    let safety = draft_plan_safety(state, repos, target, &saved, laid_outline).await;
    let weeks = saved_weeks(&saved.weeks);
    let message = save.athlete.map_or_else(
        || {
            format!(
                "Proposed to the athlete, not applied: {} date(s) wait in their Plan tab for \
                 Accepter or Refuser. Their plan and their calendar are unchanged until they \
                 accept, and nothing is sent until they press « Envoyer ».",
                dates.len()
            )
        },
        |athlete| {
            format!(
                "Saved to your draft of {athlete}'s plan. {athlete} does not see it until you \
                 publish it with publish_training_plan (action \"publish\"); discard it with \
                 action \"discard\"."
            )
        },
    );
    ok_typed(
        "save_training_plan",
        SaveTrainingPlanResult {
            safety: (!safety.is_empty()).then_some(safety),
            envelope: PlanEnvelopeReport::from_days(saved.weeks.iter().flat_map(|w| &w.days)),
            ignored_arguments: save.ignored_arguments,
            plan_id: draft.id.clone(),
            athlete: save.athlete.map(str::to_owned),
            goal_race: race_summary(draft.goal_race.as_ref()),
            superseded_plan_id: None,
            goal_fact_id: draft.goal_fact_id.clone(),
            weeks_saved: weeks.len(),
            weeks,
            draft: true,
            message: Some(message),
        },
    )
}

/// The draft over the athlete's plan for `get_training_plan`: its outline,
/// the live weeks `live_weeks` with the drafted ones in their place, and
/// where it stands. On the coach path, the coach's draft; in the athlete's
/// own scope, their own overlay — what their agent proposed unasked — while
/// it still proposes a date (carnet#1841). `None` when there is none.
///
/// # Errors
///
/// Returns the repository error from the draft reads, and
/// `UnavailableOverTransport` for a draft an external caller may not read.
pub(super) async fn draft_section(
    repos: &RepositoryRegistry,
    scope: &PlanScope,
    live_weeks: &[PlanWeek],
    fueling: &FuelingDisclosure,
) -> AppResult<Option<DraftSection>> {
    let own = scope.acting_for().is_none();
    let target = if own {
        CoachDraftTarget::own(scope.tenant, scope.user_id)
    } else {
        CoachDraftTarget::new(scope.tenant, scope.user_id, scope.writer.user_id)
    };
    let Some(mut view) = draft_over(repos, &target, live_weeks).await? else {
        return Ok(None);
    };
    // An overlay whose every proposal was accepted or refused proposes
    // nothing, and is not shown.
    if own && plan_change_history::dates_changed(live_weeks, &view.weeks).is_empty() {
        return Ok(None);
    }
    // The draft is a plan an agent wrote with the coach, and a result serving
    // it is labelled so.
    ai_scope::note_agent_written();
    let fueling_withheld = fueling.redact_weeks(&mut view.weeks);
    Ok(Some(DraftSection {
        plan: view.plan,
        weeks: view.weeks,
        drafted_weeks: view.drafted_weeks,
        state: view.state,
        fueling_withheld,
    }))
}

/// A published draft, with what the rails found in it.
#[derive(Debug)]
pub struct PublishedDraftReport {
    /// What the publish wrote.
    pub published: PublishedCoachDraft,
    /// The two safety-shaped findings of the rails, empty when none.
    pub safety: PlanSafetyReport,
    /// The athlete's civil date the rails measured against.
    pub today: CivilDate,
    /// Where the line saying the publish in the athlete's room landed
    /// (carnet#1249).
    pub room_post: RoomPostOutcome,
    /// The published plan put on the athlete's chosen calendar, or why it
    /// was not (carnet#1492).
    pub calendar_push: CalendarPushOutcome,
}

/// A coach's publish of their draft, as [`publish_draft_live`] takes it.
#[derive(Debug)]
pub struct DraftPublish<'req> {
    /// Whose draft, and whose plan it becomes.
    pub target: &'req CoachDraftTarget,
    /// The group the coach coaches the athlete in, whose room is told.
    pub group_id: Uuid,
    /// Publish over the weeks the athlete changed since the coach drafted
    /// them, and over a season re-laid under the draft.
    pub overwrite: bool,
    /// The athlete as the call named them, for the calendar push's scope;
    /// `None` when the coach's thread bound to the athlete names them.
    pub athlete: Option<&'req str>,
    /// What published, as the calendar push's notify events name it.
    pub trigger: &'static str,
    /// Who published, as the plan's change history records it (carnet#1815).
    ///
    /// The coach's own button, or the thread's agent on the coach's word.
    pub source: PlanChangeSource,
    /// Who tells the athlete the plan changed.
    pub notice: PublishNotice,
}

/// Who tells the athlete of a publish: one publish, one notice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PublishNotice {
    /// The publish's own notice (`coach_plan_published`).
    Publish,
    /// The caller, once the publish and its calendar push have landed: the
    /// coach digest's « Valider » tells the athlete the proposal was approved
    /// and whether the watch holds it (carnet#1856).
    Caller,
}

/// What [`publish_draft_live`] came to.
#[derive(Debug)]
pub enum DraftPublishOutcome {
    /// The draft is the athlete's live plan.
    Published(Box<PublishedDraftReport>),
    /// The athlete's plan moved under the draft and the coach did not ask to
    /// overwrite it; nothing was written.
    Conflict(DraftState),
    /// The coach holds no open draft of this athlete's plan.
    NoDraft,
}

/// Publish the coach's draft as the athlete's live plan, tell the athlete
/// and the room, run the rails, then put the plan on the athlete's calendar.
///
/// The rails are the ones every live plan write runs, over what this one
/// wrote. The athlete is told through the runtime's notification service,
/// when it has one and [`DraftPublish::notice`] leaves it to the publish
/// ([`PublishedCoachDraft::athlete_notified`]). The room of
/// the group the coach coaches the athlete in gets one line naming the days
/// the publish changed, and the group's bound chat the same line
/// ([`post_plan_published`]); it is built from the plans alone. The push
/// reconciles the athlete's chosen calendar onto the plan just published,
/// as the coach's `push_training_plan` with `athlete` would from `context`
/// ([`push_after_write`]): from a room or an external transport it is
/// refused, and the publish stands either way (carnet#1492).
///
/// This is the entry point both `publish_training_plan` and the
/// subject-plan publish route call; the caller has run the coaching gates
/// for the publish's target in its group, as `context`'s requester.
///
/// # Errors
///
/// The errors of [`publish_coach_draft`].
pub async fn publish_draft_live(
    context: &ToolExecutionContext,
    publish: &DraftPublish<'_>,
) -> AppResult<DraftPublishOutcome> {
    let state = &context.resources;
    let target = publish.target;
    let repos = state.repos();
    #[cfg(feature = "client-notifications")]
    let notifications = state.notification_service();
    #[cfg(not(feature = "client-notifications"))]
    let notifications = None;
    let notifications = notifications.filter(|_| publish.notice == PublishNotice::Publish);
    let published = match publish_coach_draft(
        repos,
        notifications,
        target,
        publish.overwrite,
        publish.source,
    )
    .await?
    {
        CoachDraftPublish::Published(published) => *published,
        CoachDraftPublish::Conflict(standing) => {
            return Ok(DraftPublishOutcome::Conflict(standing))
        }
        CoachDraftPublish::NoDraft => return Ok(DraftPublishOutcome::NoDraft),
    };
    let room_post = say_in_room(state, target, publish.group_id, &published).await;
    let rails = run_live_plan_rails(
        state,
        repos,
        &LivePlanWrite {
            tenant: target.tenant(),
            user_id: target.athlete(),
            plan: &published.plan,
            weeks: &published.weeks,
            laid_outline: published.outline_published,
            flavour: published
                .outline_published
                .then_some(published.plan.flavour.as_ref())
                .flatten(),
        },
    )
    .await;
    let push_args = json!({ "athlete": publish.athlete });
    // The publish's own notice, or the caller's, tells the athlete; the push
    // adds none.
    let calendar_push = Box::pin(push_after_write(
        context,
        &push_args,
        publish.trigger,
        AthleteNotice::ToldByPublish,
    ))
    .await;
    Ok(DraftPublishOutcome::Published(Box::new(
        PublishedDraftReport {
            published,
            safety: rails.safety,
            today: rails.today,
            room_post,
            calendar_push,
        },
    )))
}

/// Say `published` in the room of `group_id`: the days it changed over the
/// season it replaced, or that the plan is new. A publish that changed no
/// day says nothing.
async fn say_in_room(
    state: &Arc<dyn ToolRuntime>,
    target: &CoachDraftTarget,
    group_id: Uuid,
    published: &PublishedCoachDraft,
) -> RoomPostOutcome {
    let previous = published.previous.as_ref();
    let previous_weeks = previous.map(|season| season.weeks.as_slice());
    let Some(change) = plan_change(previous_weeks, &published.weeks) else {
        info!(group_id = %group_id, "plan room post: the publish changed no day; nothing said in the room");
        return RoomPostOutcome::default();
    };
    let transport_policy = previous.map_or(published.plan.transport_policy, |season| {
        season
            .plan
            .transport_policy
            .strictest(published.plan.transport_policy)
    });
    post_plan_published(
        state.repos(),
        state.messaging_strings_registry(),
        state.group_chat_poster().map(AsRef::as_ref),
        &PlanRoomPost {
            group_id,
            coach: target.coach(),
            athlete: target.athlete(),
            change: &change,
            transport_policy,
        },
    )
    .await
}

/// What the coach asks of their draft.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DraftAction {
    Publish,
    Discard,
}

impl DraftAction {
    fn parse(raw: Option<&str>) -> Option<Self> {
        match raw.map(str::trim) {
            Some("publish") => Some(Self::Publish),
            Some("discard") => Some(Self::Discard),
            _ => None,
        }
    }
}

/// A refusal in the tool's error shape, with the code a client branches on.
fn refusal(reason: &str, message: &str) -> ToolResult {
    ToolResult::error(json!({ "reason": reason, "error": message }))
}

/// `publish_training_plan` — a coach's draft of a coached athlete's plan made
/// live, or thrown away.
#[derive(Debug)]
pub struct PublishTrainingPlanTool;

#[async_trait]
impl McpTool<dyn ToolRuntime> for PublishTrainingPlanTool {
    fn definition(&self) -> Tool {
        let mut properties = HashMap::new();
        properties.insert(
            "athlete".to_owned(),
            PropertySchema {
                property_type: "string".to_owned(),
                description: Some(
                    "Roster display name of the consenting athlete whose plan your draft is of. \
                     Only a human coach of their group may set it; in a room, call \
                     `answer_privately` when it is offered. Defaults to the athlete of the \
                     coach's one-athlete thread."
                        .to_owned(),
                ),
                ..Default::default()
            },
        );
        properties.insert(
            "action".to_owned(),
            PropertySchema {
                property_type: "string".to_owned(),
                description: Some(
                    "publish (your draft becomes the athlete's live plan) or discard (it is \
                     thrown away, their plan unchanged)."
                        .to_owned(),
                ),
                ..Default::default()
            },
        );
        properties.insert(
            "overwrite_athlete_changes".to_owned(),
            PropertySchema {
                property_type: "boolean".to_owned(),
                description: Some(
                    "Publish over weeks the athlete's own agent changed since you drafted them \
                     and over a season re-laid under your draft. Set it only after the coach saw \
                     the conflicts and chose to replace the athlete's changes."
                        .to_owned(),
                ),
                ..Default::default()
            },
        );
        let schema = object_schema(properties, Some(vec!["action".to_owned()]));
        // Named by literal: the catalogue checks read the tool's name off
        // this call, never a constant.
        answers_with::<PublishTrainingPlanResult>(tool_definition(
            "publish_training_plan",
            "Publish or discard a group's human coach's draft of a coached athlete's training \
             plan (their save_training_plan for an athlete writes that unseen draft). publish \
             makes it the live plan in one step; weeks not drafted keep the athlete's version. \
             Call it only when the coach asks, in Dravr's app. If the athlete's own agent changed a drafted \
             week or re-laid the season since, publish is refused with status `conflict` and \
             nothing changes: tell the coach which weeks, and publish again with \
             overwrite_athlete_changes only if they choose. publish also puts the plan on the \
             athlete's chosen calendar: relay the reply's calendar_push. The caller's own plan is \
             never published: what they ask for is saved live, and what nobody asked for is \
             theirs to accept date by date in their Plan tab.",
            schema,
            annotations(
                "Publish training plan",
                Effect::Destructive,
                Reach::AthleteAccount,
            ),
        ))
    }

    fn capabilities(&self) -> ToolCapabilities {
        ToolCapabilities::REQUIRES_AUTH
            | ToolCapabilities::REQUIRES_TENANT
            | ToolCapabilities::WRITES_DATA
    }

    async fn execute(
        &self,
        state: &Arc<dyn ToolRuntime>,
        ctx: &ToolContext,
        args: Value,
    ) -> ToolResponse {
        let context = ToolExecutionContext::from_tronc(state, ctx);
        let result: AppResult<ToolResult> = async move {
            let requester_tenant = TenantId::from_uuid(context.require_tenant()?);
            let Some(action) = DraftAction::parse(args.get("action").and_then(Value::as_str))
            else {
                return Ok(refusal(
                    "invalid_action",
                    "action must be \"publish\" or \"discard\".",
                ));
            };
            let overwrite = args
                .get("overwrite_athlete_changes")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let athlete = args
                .get("athlete")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|name| !name.is_empty());
            let repos = context.resources.repos();
            let conversation = load_conversation(
                repos,
                context.conversation_id.as_deref(),
                requester_tenant,
                &context.user_id.to_string(),
            )
            .await?;
            let scope = match resolve_plan_scope(PlanScopeRequest {
                context: &context,
                requester_tenant,
                conversation: conversation.as_ref(),
                arg_agent: None,
                athlete,
                tool_name: PUBLISH_TOOL,
            })
            .await?
            {
                Ok(scope) => scope,
                Err(refused) => return Ok(refused),
            };
            let PlanSubject::Coached { access } = &scope.subject else {
                return Ok(refusal(
                    "own_plan",
                    "Your own plan is never published: what you ask for is saved live, and what \
                     nobody asked for waits in your Plan tab for you to accept or refuse it date \
                     by date. publish_training_plan publishes a group coach's draft of a coached \
                     athlete's plan.",
                ));
            };
            let target = CoachDraftTarget::new(scope.tenant, scope.user_id, scope.writer.user_id);
            match action {
                DraftAction::Discard => discard(repos, &target, access.display_name.clone()).await,
                // The rails a publish runs read the athlete's load to report
                // back to the coach, under the athlete's own AI consents
                // (carnet#1419).
                DraftAction::Publish => {
                    let request = DraftPublish {
                        target: &target,
                        group_id: access.group.id,
                        overwrite,
                        athlete,
                        trigger: PUBLISH_TOOL,
                        source: PlanChangeSource::Agent,
                        notice: PublishNotice::Publish,
                    };
                    let publishing = Box::pin(publish(
                        &context,
                        &scope,
                        &request,
                        access.display_name.clone(),
                    ));
                    scope.read_as_athlete(repos, publishing).await
                }
            }
        }
        .await;
        tool_result_to_response(result)
    }
}

/// The refusal when the coach holds no draft of `name`'s plan.
fn no_draft(name: &str) -> ToolResult {
    refusal(
        "no_draft",
        &format!(
            "You have no draft of {name}'s plan — save_training_plan writes one, and it stays \
             yours until you publish or discard it."
        ),
    )
}

async fn discard(
    repos: &RepositoryRegistry,
    target: &CoachDraftTarget,
    name: String,
) -> AppResult<ToolResult> {
    let Some(draft_id) = discard_coach_draft(repos, target, PlanChangeSource::Agent).await? else {
        return Ok(no_draft(&name));
    };
    let message = format!(
        "Your draft of {name}'s plan is discarded. Their plan is as it was, and they were told \
         nothing."
    );
    ok_typed(
        PUBLISH_TOOL,
        PublishTrainingPlanResult::new(PublishStatus::Discarded, name, draft_id, message),
    )
}

async fn publish(
    context: &ToolExecutionContext,
    scope: &PlanScope,
    request: &DraftPublish<'_>,
    name: String,
) -> AppResult<ToolResult> {
    let report = match publish_draft_live(context, request).await? {
        DraftPublishOutcome::Published(report) => report,
        DraftPublishOutcome::NoDraft => return Ok(no_draft(&name)),
        DraftPublishOutcome::Conflict(standing) => {
            let message = format!(
                "Nothing was published: {name}'s own plan changed under your draft. Tell the \
                 coach which weeks (and whether the season was re-laid), and publish again with \
                 overwrite_athlete_changes only if they choose to replace {name}'s changes."
            );
            let draft_id = standing.draft_id.clone();
            return ok_typed(
                PUBLISH_TOOL,
                PublishTrainingPlanResult {
                    conflict: Some(standing),
                    ..PublishTrainingPlanResult::new(
                        PublishStatus::Conflict,
                        name,
                        draft_id,
                        message,
                    )
                },
            );
        }
    };
    let PublishedDraftReport {
        published,
        safety,
        today,
        room_post,
        calendar_push,
    } = *report;
    // A publish whose push did not run says what one would now change, when
    // the calendar already carries this plan.
    let calendar = match &calendar_push {
        CalendarPushOutcome::Pushed { .. } => None,
        CalendarPushOutcome::NotPushed { .. } => {
            calendar_preview_after_save(context, scope, &published.plan.id, today).await
        }
    };
    let told = if published.athlete_notified {
        format!("{name} was sent a notice that it is published.")
    } else {
        format!("No notice reached {name}: let them know it is published.")
    };
    let room = if room_post.in_room {
        format!(" A line saying so was posted in your group with {name}.")
    } else {
        String::new()
    };
    let on_calendar = match &calendar_push {
        CalendarPushOutcome::Pushed { .. } => format!(
            "It is on {name}'s calendar too: calendar_push.report says what changed, and any day \
             it skipped or failed to write."
        ),
        CalendarPushOutcome::NotPushed { message, .. } => {
            let message = message.trim_end();
            let stop = if message.ends_with(['.', '!', '?']) {
                ""
            } else {
                "."
            };
            format!(
                "It was not put on {name}'s calendar: {message}{stop} Once that is fixed, \
                 push_training_plan puts it there."
            )
        }
    };
    let message = format!(
        "Your draft is {name}'s live plan now. The weeks you did not draft keep {name}'s own \
         version. {told}{room} {on_calendar}"
    );
    ok_typed(
        PUBLISH_TOOL,
        PublishTrainingPlanResult {
            envelope: PlanEnvelopeReport::from_days(published.weeks.iter().flat_map(|w| &w.days)),
            plan_id: Some(published.plan.id),
            superseded_plan_id: published.superseded_plan_id,
            weeks_published: published.weeks.into_iter().map(|w| w.week_start).collect(),
            athlete_notified: Some(published.athlete_notified),
            safety: (!safety.is_empty()).then_some(safety),
            calendar_push: Some(calendar_push),
            calendar,
            ..PublishTrainingPlanResult::new(
                PublishStatus::Published,
                name,
                published.draft_id,
                message,
            )
        },
    )
}

/// Factory for the draft publish tool.
#[must_use]
pub fn create_training_plan_publish_tools() -> Vec<Box<dyn RuntimeTool>> {
    vec![Box::new(PublishTrainingPlanTool)]
}

// Publishing replaces the athlete's live season and weeks — the athlete's own
// changes too, under overwrite — and discarding throws the coach's draft
// away; neither can be undone from here. Irreversible, so it spends the Guardian's
// per-turn destructive budget, as push_training_plan does. Kept in Dravr's
// own app whoever asks: every effect is another athlete's live plan, which an
// external transport refuses for everyone (carnet#1533), so it is never
// listed there.
crate::declare_security!(
    PublishTrainingPlanTool => IRREVERSIBLE ; app_only,
    reads: ToolData::own(&[Stream::Workout])
        .writes(WriteKind::Structured),
);
