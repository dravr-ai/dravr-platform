// ABOUTME: Which guided flow owns the turn, whether it refuses a plan save, and how the athlete stops it for one
// ABOUTME: Lives apart from any tool so every surface that resolves a walk asks it the same way

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Which guided flow owns an athlete's turn.
//!
//! An interview must not write a plan nobody asked for, and
//! `save_training_plan` refuses a self-scope save while one owns the
//! conversation. That refusal is the enforcement; the walk directive, last in
//! the prompt's tail, is the instruction. Advertisement is deliberately NOT
//! narrowed: every surface lists the same tools whether or not a walk is
//! running, because the tools block is the head of every cached prefix and
//! changing it on a walk's first and last turn re-wrote the whole prefix
//! (carnet#1256).
//!
//! The refusal is also how an athlete gets a plan mid-walk (carnet#2041). On
//! their own chat turn it records on the walk that it asked, and tells the
//! agent to ask them whether to stop the walk and save now; a save carrying
//! `end_walk` on a turn answering a later message of theirs stops the walk the
//! way every walk ends (`pierre_services::walk_end`) and saves.
//!
//! Each refusal is true only while the walk runs, so it is marked as one the
//! conversation's state caused ([`state_refusal::mark_refused`]): the
//! chokepoint stamps it, and its row never replays into a later turn as a
//! fact about what the agent can do (carnet#2041).

use dravr_tronc::dates::Timestamp;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::{
    ConversationRecord, GuidedFlow, MessageRecord, OnboardingState, TenantId, WalkEnd,
};
use pierre_database::RepositoryRegistry;
use pierre_services::walk_end::{self, WalkEnding};
use serde_json::Value;
use tracing::{info, warn};
use uuid::Uuid;

use crate::state_refusal;

/// Newest conversations consulted when resolving an athlete's guided-flow state
/// without a conversation in scope. An interview keeps its conversation the
/// most recently updated one, so a running walk is always inside this window.
const GUIDED_FLOW_SCAN_LIMIT: i64 = 50;

/// The refusal on the athlete's own chat turn: the agent asks them, and stops
/// the walk only on their agreement.
const ASK_TO_STOP_THE_WALK: &str = "the athlete is in the middle of their profile walk, so this \
     plan was not saved. Ask them whether to stop the walk and save this plan now. Only if they \
     agree in their next message, call save_training_plan again with end_walk: true.";

/// The refusal where no message of the athlete's can carry their agreement: a
/// call over `/mcp`, and a turn the platform composed.
const WALK_HOLDS_THE_SAVE: &str = "the athlete is in the middle of their profile walk, so no \
     training plan is saved until the walk ends.";

/// The refusal when the walk changed between the call reading it and
/// stopping it: nobody agreed to stop the walk that runs now.
const WALK_CHANGED: &str = "the athlete's profile walk changed while this call ran, so the plan \
     was not saved: call save_training_plan again.";

/// A guided walk that owns the turn for one user.
#[derive(Debug)]
pub struct ActiveWalk {
    /// Which flow is running.
    pub flow: GuidedFlow,
    /// The conversation row holding the walk, when the call runs in that
    /// conversation. `None` for the `/mcp` scan, which finds a walk in some
    /// conversation of the athlete's but runs in none: nothing on that path
    /// writes a walk, and an MCP client never stops an athlete's chat walk.
    row: Option<WalkRow>,
}

/// Where a walk lives, as the call read it.
#[derive(Debug)]
struct WalkRow {
    conversation_id: String,
    /// Owns the row: a room's row is filed under the channel tenant.
    tenant: TenantId,
    /// The column as read, which every write to the walk compares against.
    column: String,
    state: OnboardingState,
    /// The member the walk interviews: its bound subject, else the
    /// conversation's owner.
    subject: Uuid,
}

/// The guided walk that owns the turn FOR THIS USER, when one does.
///
/// The walk, not a verdict: whether it refuses a plan save is
/// [`flow_refuses_plan_save`]'s question, asked of its flow.
///
/// The conversation is authoritative when the call arrives through the chat
/// pipeline, which puts its id (and, since room walks exist, the tenant that
/// owns its row) in scope. A `tools/call` on the `/mcp` endpoint has neither,
/// so the state is resolved from the athlete's conversations instead — the
/// `conversation_id` argument is model-supplied and cannot be trusted to
/// answer a question about whether this same model may write.
///
/// `conversation_ref` is the `(id, owning tenant)` pair from
/// [`crate::context::ToolExecutionContext::conversation_ref`]. It matters when
/// `conv` is `None` despite a conversation id being in scope: a shared room
/// files its row under the channel tenant, so the caller's own-tenant lookup
/// missed it — this predicate then retries under the owning tenant, which is
/// exactly the case where a room walk's refusal used to fall through to the
/// scan and silently never fire.
///
/// A walk bound to a subject refuses that member alone: everyone else
/// on the thread is not mid-interview, and refusing the room's human coach a
/// plan save because their athlete is calibrating would be the wrong refusal.
///
/// `save_training_plan` is its one production caller. It is public because
/// `room_guided_walk_test.rs` drives its conversation-tenant fallback against
/// real room rows, which needs a full server context this crate cannot build.
///
/// With no conversation in scope at all — a bare `/mcp` `tools/call` — the
/// athlete's newest unarchived conversations are scanned, first under the
/// caller's home tenant and then under every tenant that holds one of the
/// athlete's channel links (see [`walk_tenants`]). A room's per-member row is
/// filed under the bot tenant that owns the channel, which is exactly the
/// tenant its link lives under, so an active ROOM walk refuses on this path
/// too instead of being invisible to a home-tenant-only scan. Each scan is its
/// own `(user_id, tenant_id)`-scoped query. A walk in a thread `/reset`
/// archived is not in it: the athlete left that walk behind.
///
/// # Errors
///
/// Propagates a repository failure, so a save that cannot tell whether a walk
/// is running fails rather than writing a plan into one.
pub async fn active_guided_flow(
    repos: &RepositoryRegistry,
    conv: Option<&ConversationRecord>,
    conversation_ref: Option<(&str, TenantId)>,
    tenant: TenantId,
    user_id: &str,
) -> AppResult<Option<ActiveWalk>> {
    if let Some(conv) = conv {
        return Ok(walk_on(conv, user_id));
    }
    if let Some((conv_id, conv_tenant)) = conversation_ref {
        if conv_tenant != tenant {
            if let Some(conv) = repos
                .chat
                .get_conversation(conv_id, user_id, conv_tenant)
                .await?
            {
                return Ok(walk_on(&conv, user_id));
            }
        }
    }
    for scan_tenant in walk_tenants(repos, tenant, user_id).await? {
        let states = repos
            .chat
            .list_user_onboarding_states(user_id, scan_tenant, GUIDED_FLOW_SCAN_LIMIT)
            .await?;
        if let Some(state) = states.iter().find_map(|raw| walk_binds(Some(raw), user_id)) {
            return Ok(Some(ActiveWalk {
                flow: state.flow,
                row: None,
            }));
        }
    }
    Ok(None)
}

/// The walk `conv` holds for this user, with the row it lives on.
///
/// A row whose tenant or subject does not parse is corruption: the walk still
/// refuses, but it carries no row, so nothing can stop it from a plan save.
fn walk_on(conv: &ConversationRecord, user_id: &str) -> Option<ActiveWalk> {
    let column = conv.onboarding_state.as_deref()?;
    let state = walk_binds(Some(column), user_id)?;
    let flow = state.flow;
    let tenant = TenantId::parse_str(&conv.tenant_id);
    let subject = Uuid::parse_str(
        state
            .subject_user_id
            .as_deref()
            .unwrap_or(conv.user_id.as_str()),
    );
    let row = if let (Ok(tenant), Ok(subject)) = (tenant, subject) {
        Some(WalkRow {
            conversation_id: conv.id.clone(),
            tenant,
            column: column.to_owned(),
            state,
            subject,
        })
    } else {
        warn!(
            conversation_id = %conv.id,
            "a walk's conversation tenant or subject is not a uuid; a plan save cannot stop it"
        );
        None
    };
    Some(ActiveWalk { flow, row })
}

/// The tenants an athlete's guided walks can live under, home tenant first.
///
/// A DM or web conversation is filed under the athlete's own tenant. A shared
/// room's per-member row is filed under the channel/bot tenant
/// (`resolve_linked_session` keeps group sessions there), and an athlete only
/// ever reaches a room through a channel link stored under that same bot
/// tenant — ingress resolves the sender with `get_channel_link(bot_tenant, ..)`
/// and drops the message when no link exists. So the athlete's own links name
/// every other tenant a walk of theirs can be in, and nothing else.
///
/// The link listing is the user-scoped read `list_channel_links_for_user`
/// documents (a user id is narrower than a tenant: each row names its owner),
/// and the scans it seeds stay `(user_id, tenant_id)`-scoped, so no other
/// member's row — and no tenant the athlete holds nothing in — is ever read.
async fn walk_tenants(
    repos: &RepositoryRegistry,
    home: TenantId,
    user_id: &str,
) -> AppResult<Vec<TenantId>> {
    let mut tenants = vec![home];
    for link in repos.messaging.list_channel_links_for_user(user_id).await? {
        let Some(link_tenant) = link
            .get("tenant_id")
            .and_then(Value::as_str)
            .and_then(|raw| TenantId::parse_str(raw).ok())
        else {
            warn!("channel link carries no valid tenant; skipping it in the guided-flow scan");
            continue;
        };
        if !tenants.contains(&link_tenant) {
            tenants.push(link_tenant);
        }
    }
    Ok(tenants)
}

/// The running walk that binds this user, when one does.
///
/// Returns the walk's state rather than a bool because whether a walk refuses
/// a plan save is a property *of that walk*: an interview must not write a
/// plan, and a walk whose whole purpose is to write one must. Discarding the
/// flow here is what made the refusal flow-agnostic, and a writing flow
/// unbuildable. The state is also what a plan save writes back when it asks
/// to stop the walk or stops it.
fn walk_binds(raw: Option<&str>, user_id: &str) -> Option<OnboardingState> {
    OnboardingState::from_column(raw).filter(|state| {
        state
            .subject_user_id
            .as_deref()
            .is_none_or(|subject| subject == user_id)
    })
}

/// Whether `save_training_plan` refuses a self-scope save while `flow` owns
/// the turn.
///
/// Every walk is an interview — it asks a question and records the answer —
/// so every one of them refuses. It takes the flow because the rule is about
/// what a flow is *for*: one that exists to write a plan cannot be denied the
/// save, and a flow-agnostic rule is what made such a flow unbuildable.
///
/// [`GuidedFlow::Fortnight`] is that flow, and it is the reason this is a
/// function. It never owns a turn today — `/fortnight` decides in Rust and
/// retires its marker in the same breath — so the answer it gives is not read
/// on any live path; it is stated here because the alternative is deciding it
/// implicitly, and a rail whose whole purpose is to save two weeks must never
/// inherit a refusal it was never considered for.
#[must_use]
pub(crate) const fn flow_refuses_plan_save(flow: GuidedFlow) -> bool {
    flow.is_interview()
}

/// A walk the athlete agreed to stop for the plan this call saves.
#[derive(Debug)]
pub(crate) struct WalkStop {
    row: WalkRow,
}

impl WalkStop {
    /// Stop the walk the way every walk ends ([`walk_end::end_walk`]): its
    /// marker retired as stopped for a plan save
    /// ([`WalkEnd::StoppedForPlanSave`]), keeping what it parked for its end
    /// and releasing the next turn from its rules without offering the walk's
    /// wrap-up or the plan again, and its profile window closed.
    ///
    /// Called just before the plan's first write, past every check the save
    /// makes before writing, so a payload refused there never leaves the walk
    /// stopped.
    ///
    /// # Errors
    ///
    /// Refuses when the walk changed while the call ran (a newer state owns
    /// the conversation): nobody agreed to stop that one, so the plan is not
    /// saved into it. Propagates a repository failure.
    pub(crate) async fn stop(self, repos: &RepositoryRegistry) -> AppResult<()> {
        let WalkRow {
            conversation_id,
            tenant,
            column,
            state,
            subject,
        } = self.row;
        let stopped = walk_end::end_walk(
            repos,
            WalkEnding {
                conversation_id: &conversation_id,
                conversation_tenant: tenant,
                read: Some(&column),
                state,
                subject,
                end: WalkEnd::StoppedForPlanSave,
            },
        )
        .await?;
        if stopped {
            Ok(())
        } else {
            state_refusal::mark_refused();
            Err(AppError::invalid_input(WALK_CHANGED))
        }
    }
}

/// What a running walk makes of a self-scope plan save.
///
/// `Ok(None)` when no interview owns the turn: the save goes ahead.
/// `Ok(Some(stop))` when the athlete agreed to stop the walk for this plan:
/// the save stops it before its first write. Refused otherwise.
///
/// On the athlete's own chat turn — `asked_on` is the stored message of
/// theirs the turn answers — the refusal records on the walk that it asked,
/// and tells the agent to ask them whether to stop the walk and save now.
/// `end_walk` counts only on a turn answering a later message of theirs, so
/// the agent can neither confirm on the turn it was refused nor stop a walk it
/// never asked about. Anywhere else — a `/mcp` call, a turn the platform
/// composed — no message can carry their agreement, and `end_walk` is refused
/// with the save.
///
/// [`crate::context::PlanAsk::Requested`] is not this signal: it covers every
/// call on an athlete's turn and every call outside one, while stopping a walk
/// needs the message that carries their answer.
///
/// # Errors
///
/// The refusal, and a repository failure reading the two messages the
/// confirmation compares.
pub(crate) async fn plan_save_under_walk(
    repos: &RepositoryRegistry,
    walk: Option<ActiveWalk>,
    asked_on: Option<&str>,
    end_walk: bool,
    user_id: &str,
) -> AppResult<Option<WalkStop>> {
    let Some(walk) = walk.filter(|walk| flow_refuses_plan_save(walk.flow)) else {
        return Ok(None);
    };
    let (Some(row), Some(message_id)) = (walk.row, asked_on) else {
        state_refusal::mark_refused();
        return Err(AppError::invalid_input(WALK_HOLDS_THE_SAVE));
    };
    if end_walk && answered_after_the_ask(repos, &row, message_id, user_id).await? {
        return Ok(Some(WalkStop { row }));
    }
    record_the_ask(repos, &row, message_id).await;
    state_refusal::mark_refused();
    Err(AppError::invalid_input(ASK_TO_STOP_THE_WALK))
}

/// Whether `message_id` was stored after the athlete message the walk asked
/// to stop on.
///
/// Compared by when each row was stored, since message ids are random. A
/// message that cannot be read, or a time that does not parse, is not later:
/// the walk keeps running.
async fn answered_after_the_ask(
    repos: &RepositoryRegistry,
    row: &WalkRow,
    message_id: &str,
    user_id: &str,
) -> AppResult<bool> {
    let Some(asked) = row.state.save_confirmation_asked_on.as_deref() else {
        return Ok(false);
    };
    if asked == message_id {
        return Ok(false);
    }
    let asked_row = repos
        .chat
        .get_message(&row.conversation_id, user_id, row.tenant, asked)
        .await?;
    let answer = repos
        .chat
        .get_message(&row.conversation_id, user_id, row.tenant, message_id)
        .await?;
    let (Some(asked_row), Some(answer)) = (asked_row, answer) else {
        return Ok(false);
    };
    Ok(matches!(
        (stored_at(&asked_row), stored_at(&answer)),
        (Some(asked_at), Some(answered_at)) if answered_at > asked_at
    ))
}

/// When a message was stored; `None` when its time does not parse.
fn stored_at(message: &MessageRecord) -> Option<Timestamp> {
    Timestamp::parse_from_rfc3339(&message.created_at)
        .inspect_err(|e| {
            warn!(error = %e, message_id = message.id.as_str(), "message time does not parse; it does not count as later");
        })
        .ok()
}

/// Record on the walk that the agent was told to ask whether to stop it, on
/// the turn answering `message_id`.
///
/// A compare-and-set against the column the call read, so a flow started
/// since is never overwritten. Best-effort: the refusal stands either way,
/// and a record that does not land costs the athlete one more question, never
/// a walk stopped without their agreement.
async fn record_the_ask(repos: &RepositoryRegistry, row: &WalkRow, message_id: &str) {
    if row.state.save_confirmation_asked_on.as_deref() == Some(message_id) {
        return;
    }
    let column = match row
        .state
        .clone()
        .with_save_confirmation_asked(message_id.to_owned())
        .to_column()
    {
        Ok(column) => column,
        Err(e) => {
            warn!(error = %e, "the walk state does not serialize; its save confirmation is not recorded");
            return;
        }
    };
    match repos
        .chat
        .compare_and_set_conversation_onboarding_state(
            &row.conversation_id,
            Some(&row.column),
            Some(&column),
            row.tenant,
        )
        .await
    {
        Ok(true) => {}
        Ok(false) => info!(
            conversation_id = %row.conversation_id,
            "a newer guided flow owns this conversation; the save confirmation is not recorded"
        ),
        Err(e) => warn!(error = %e, "failed to record the walk's save confirmation"),
    }
}

#[cfg(test)]
mod tests {
    use super::{flow_refuses_plan_save, walk_binds, walk_on};
    use pierre_core::models::{ConversationRecord, GuidedFlow, OnboardingState, TenantId};
    use serde_json::json;
    use uuid::Uuid;

    /// A conversation row of `owner`'s under `tenant`, running `state`.
    fn conversation(owner: &str, tenant: &str, state: &OnboardingState) -> ConversationRecord {
        let column = state.to_column().expect("a walk state serializes");
        serde_json::from_value(json!({
            "id": "conversation-1",
            "user_id": owner,
            "tenant_id": tenant,
            "title": "walk",
            "model": "test-model",
            "total_tokens": 0,
            "created_at": "2026-12-07T20:00:00Z",
            "updated_at": "2026-12-07T20:00:00Z",
            "channel_type": "web",
            "onboarding_state": column,
        }))
        .expect("test: a conversation row deserializes")
    }

    fn calibration() -> OnboardingState {
        OnboardingState::start("2026-12-07T20:00:00Z".to_owned(), GuidedFlow::Calibration)
    }

    /// A walk bound to its subject is that member's alone; an unbound one is
    /// the conversation's.
    #[test]
    fn a_walk_binds_its_subject_alone() {
        let subject = Uuid::new_v4().to_string();
        let bound = calibration()
            .with_subject(subject.clone())
            .to_column()
            .expect("a walk state serializes");
        assert_eq!(
            walk_binds(Some(&bound), &subject).map(|state| state.flow),
            Some(GuidedFlow::Calibration),
            "bug: the walk's own subject is not mid-interview"
        );
        assert!(
            walk_binds(Some(&bound), &Uuid::new_v4().to_string()).is_none(),
            "bug: another member of the thread is refused for someone else's walk"
        );
        let retired = calibration()
            .completed("2026-12-07T20:30:00Z".to_owned())
            .to_column()
            .expect("a walk state serializes");
        assert!(
            walk_binds(Some(&retired), &subject).is_none(),
            "bug: a retired walk still binds"
        );
    }

    /// The walk a conversation holds carries the row a plan save writes back
    /// to: the column as read, the row's tenant, and the member interviewed.
    #[test]
    fn a_conversation_walk_carries_its_row() {
        let owner = Uuid::new_v4();
        let tenant = TenantId::from_uuid(Uuid::new_v4());
        let state = calibration().with_save_confirmation_asked("message-1".to_owned());
        let conv = conversation(&owner.to_string(), &tenant.to_string(), &state);

        let walk = walk_on(&conv, &owner.to_string()).expect("the owner is mid-walk");
        assert_eq!(
            walk.flow,
            GuidedFlow::Calibration,
            "bug: the walk read off the row is not the flow it runs"
        );
        let row = walk.row.expect("a row whose ids parse can be written back");
        assert_eq!(
            row.conversation_id, "conversation-1",
            "bug: the walk is written back to another conversation"
        );
        assert_eq!(
            row.tenant, tenant,
            "bug: the walk is written under another tenant"
        );
        assert_eq!(
            Some(row.column.as_str()),
            conv.onboarding_state.as_deref(),
            "bug: the compare-and-set would compare against something it never read"
        );
        assert_eq!(
            row.subject, owner,
            "bug: an unbound walk interviews the conversation's owner"
        );
        assert_eq!(
            row.state.save_confirmation_asked_on.as_deref(),
            Some("message-1"),
            "bug: the confirmation the walk asked for is lost on the read"
        );
    }

    /// A row whose tenant is not a uuid still refuses, but nothing can stop
    /// its walk from a plan save.
    #[test]
    fn a_corrupt_row_refuses_and_cannot_be_stopped() {
        let owner = Uuid::new_v4().to_string();
        let conv = conversation(&owner, "not-a-uuid", &calibration());
        let walk = walk_on(&conv, &owner).expect("the walk still refuses");
        assert!(
            flow_refuses_plan_save(walk.flow),
            "bug: a corrupt row disarmed the guard"
        );
        assert!(
            walk.row.is_none(),
            "bug: a walk on a row with a corrupt tenant can be written back"
        );
    }

    /// The four interviews keep their refusal when the fifth flow does not.
    ///
    /// The suppressions and the refusal read one predicate
    /// (`GuidedFlow::is_interview`), so a mistake there is a single edit that
    /// silently disarms the 2026-07-24 guard for every walk at once. This is
    /// the test that fires if that happens.
    #[test]
    fn every_interview_refuses_a_plan_save() {
        for flow in [
            GuidedFlow::Pillars,
            GuidedFlow::Calibration,
            GuidedFlow::Intake,
            GuidedFlow::Season,
        ] {
            assert!(
                flow.is_interview(),
                "bug: {flow:?} is an interview and must stay one"
            );
            assert!(
                flow_refuses_plan_save(flow),
                "bug: {flow:?} asks a question and records the answer — writing a \
                 plan mid-interview is the 2026-07-24 derail"
            );
        }
    }

    /// The fortnight rail is the flow this predicate was made a function for:
    /// a rail that exists to save two weeks and is refused the save would tell
    /// the athlete it wrote them and write nothing.
    #[test]
    fn the_fortnight_rail_may_save() {
        assert!(
            !GuidedFlow::Fortnight.is_interview(),
            "bug: the rail is the one flow that is not an interview"
        );
        assert!(
            !flow_refuses_plan_save(GuidedFlow::Fortnight),
            "bug: a flow whose whole purpose is to write a plan cannot be refused the save"
        );
    }
}
