// ABOUTME: Where a guided walk runs (a coach's Home, when typed in their athlete thread) and the start /calibrate and /season share
// ABOUTME: Supersedes the previous run's window, records the new one, snapshots load, opens the flow, persists the opener
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use dravr_canot::commands::CommandResponse;
use dravr_tronc::dates::Timestamp;
use pierre_contremaitre::messaging_strings::KEY_PRIVATELY_WALK_OPEN_IN_HOME;
use pierre_core::errors::AppError;
use pierre_core::models::{
    AddMessageParams, GuidedFlow, GuidedWindow, LoadSnapshot, OnboardingState, Pillar, WalkAudience,
};
use pierre_providers::ai_scope;
use pierre_providers::registry::global_registry;
use pierre_services::personal_thread::home_for_filing;
use pierre_services::recent_load::recent_load_snapshot;
use serde_json::Value;
use tracing::{info, warn};

use crate::PlatformCommandContext;

/// Where a guided walk typed in a conversation runs (carnet#2048).
#[derive(Debug)]
pub enum WalkPlace {
    /// Where it was typed: every conversation but a coach's thread about one
    /// athlete.
    Here,
    /// The coach's Home, by its id, which runs no walk: the command runs
    /// there and its turn is filed there
    /// ([`PlatformCommandContext::run_in_home`]).
    Home(String),
    /// The coach's Home already runs a walk: the thread hears so, and
    /// nothing is written.
    OpenInHome(CommandResponse),
}

/// Where the guided walk typed in `ctx`'s conversation runs.
///
/// The one place a walk command asks where it was typed. A walk interviews
/// the person typing about their own training, and every turn of a coach's
/// thread about one athlete is about the athlete, so a walk typed there runs
/// in the coach's Home, the conversation that is theirs alone, and its
/// answers are filed on the coach. The thread is detected as the chat
/// pipeline detects it — the conversation's subject binding
/// ([`pierre_core::models::ConversationRecord::subject`]) — and Home is read
/// under the coach's own tenant, forged when they have none
/// ([`home_for_filing`]). An in-app thread about an athlete lives under that
/// same tenant.
///
/// A walk already running in Home is never restarted from the thread: a
/// restart would supersede the answers the coach has given it. The thread
/// then hears that it is open in Home, and nothing is written: no walk
/// state, no superseded answers, no profile stamp and no reclaimed thread
/// slot.
///
/// The dispatcher asks this for every command that
/// [opens a guided walk](crate::CommandHandler::opens_guided_walk), aliases
/// included, before the handler runs.
///
/// # Errors
///
/// The repository error when the conversation or Home cannot be read, or
/// Home cannot be forged. The command then fails without running, which
/// writes nothing either.
pub async fn walk_place(ctx: &PlatformCommandContext) -> Result<WalkPlace, AppError> {
    let Some(conversation_id) = ctx.conversation_id.as_deref() else {
        return Ok(WalkPlace::Here);
    };
    let repos = ctx.ctx.repos();
    let user = ctx.user_id.to_string();
    let subject = repos
        .chat
        .get_conversation(conversation_id, &user, ctx.conversation_tenant_id)
        .await?
        .and_then(|conversation| conversation.subject());
    let Some(subject) = subject else {
        return Ok(WalkPlace::Here);
    };
    let strings = ctx.ctx.messaging_strings_registry();
    let home = home_for_filing(
        repos,
        strings,
        &user,
        ctx.tenant_id,
        &ctx.tool_runtime.config().llm_chain,
    )
    .await?;
    if OnboardingState::from_column(home.onboarding_state.as_deref()).is_some() {
        info!(
            user_id = %ctx.user_id,
            athlete = %subject.athlete_user_id,
            home = %home.id,
            "guided walk typed in a coach's athlete thread: one already runs in their Home"
        );
        return Ok(WalkPlace::OpenInHome(CommandResponse::text(
            strings.get(KEY_PRIVATELY_WALK_OPEN_IN_HOME, &ctx.locale),
        )));
    }
    info!(
        user_id = %ctx.user_id,
        athlete = %subject.athlete_user_id,
        home = %home.id,
        "guided walk typed in a coach's athlete thread runs in their Home"
    );
    Ok(WalkPlace::Home(home.id))
}

/// What distinguishes one fixed-list walk from another at start time. The
/// sequence itself — supersede, record, snapshot, activate, open — is the
/// same for every flow whose topics come from a list.
#[derive(Debug)]
pub struct WalkSpec<'a> {
    /// The flow being started.
    pub flow: GuidedFlow,
    /// The command name, for log lines and error text.
    pub command: &'static str,
    /// Opener key for a walk started in a direct message.
    pub opener_private: &'a str,
    /// Opener key for a walk started in a shared room.
    pub opener_room: &'a str,
    /// Failure key when no conversation row matched.
    pub start_failed: &'a str,
    /// Format arguments for the private opener — the season walk quotes back
    /// what `/calibrate` recorded about the athlete's time.
    pub opener_args: &'a [&'a str],
}

/// The athlete's stored profile, read before anything is written.
///
/// A read that *fails* is not an athlete without a profile, and the two must
/// not collapse: `upsert_profile` replaces the whole document, so starting
/// from `None` after a failed read writes a bare window over the athlete's
/// nutrition block — the one `compose_dossier` reads out of this same blob —
/// and supersedes nothing. The command reports the failure
/// instead, which leaves the stored profile exactly as it was.
///
/// # Errors
///
/// The repository error from the profile read.
pub async fn read_profile(
    ctx: &PlatformCommandContext,
    command: &str,
) -> Result<Option<Value>, AppError> {
    ctx.ctx
        .repos()
        .profiles
        .get_profile(ctx.user_id)
        .await
        .inspect_err(|e| {
            warn!(
                error = %e,
                user_id = %ctx.user_id,
                "{command} could not read the athlete's profile; walk not started"
            );
        })
}

/// Supersede the previous run's answers before capturing new ones.
///
/// The window is the only thing that identifies them: the fixed-list walks
/// cannot be matched by kind and pillar — calibration and the season walk
/// both land `goal`, `physiology` and `preference` facts in the training
/// pillar — and the extractor, not this code, chooses each fact's subject
/// and predicate, so there is no stable natural key to converge on either.
/// Scoping to the training pillar keeps a concurrently-running pillars
/// walk's other five pillars untouched; bounding by the previous run's
/// completion keeps the *other* fixed-list walk's answers, captured after
/// it, untouched too. A walk that never completed has no far bound and is
/// superseded up to now.
///
/// A no-op on a turn served to an outside client, as a `/pillars` re-screen
/// is (carnet#1966): the agent's memory (T3) is first-party only, and an
/// outside app never expires the facts it may not read.
async fn supersede_previous_run(
    ctx: &PlatformCommandContext,
    profile: Option<&Value>,
    spec: &WalkSpec<'_>,
) -> Result<(), AppError> {
    let Some(previous) = GuidedWindow::last(profile, spec.flow) else {
        return Ok(());
    };
    if ai_scope::memory_withheld_outside() {
        info!(
            user_id = %ctx.user_id,
            "{} re-run over an outside transport: the previous walk is not superseded",
            spec.command
        );
        return Ok(());
    }
    let superseded = ctx
        .ctx
        .repos()
        .memory
        .expire_onboarding_facts(
            ctx.tenant_id,
            &ctx.user_id.to_string(),
            Some(Pillar::TrainingAndMovement),
            Some(previous.started_at),
            previous.completed_at,
            // Pillar-scoped re-screen: no per-question narrowing.
            None,
        )
        .await?;
    info!(
        user_id = %ctx.user_id,
        superseded,
        previous = %previous.started_at,
        "{} re-run superseded the previous walk",
        spec.command
    );
    Ok(())
}

/// Record this run's window for the *next* re-run to supersede, and snapshot
/// recent load once so every later turn reads the same figures.
///
/// A failed window write is not fatal to the walk — it costs the next re-run
/// its supersession, which shows up as duplicate answers rather than a broken
/// flow. A missing snapshot means no cached activity: calibration then asks
/// for the athlete's typical week instead of quoting a baseline, and the
/// season walk reads the athlete as single-sport.
async fn record_start_and_snapshot(
    ctx: &PlatformCommandContext,
    profile: Option<Value>,
    spec: &WalkSpec<'_>,
    started_at: &str,
) -> Option<LoadSnapshot> {
    let repos = ctx.ctx.repos();
    let merged = GuidedWindow::record_start(profile, spec.flow, started_at);
    if let Err(e) = repos.profiles.upsert_profile(ctx.user_id, merged).await {
        warn!(error = %e, user_id = %ctx.user_id, "failed to record the {} window", spec.command);
    }
    recent_load_snapshot(
        repos.activity_cache.as_ref(),
        global_registry().as_ref(),
        ctx.user_id,
        &ctx.tenant_id,
    )
    .await
    .unwrap_or_else(|e| {
        warn!(error = %e, "activity cache unreadable; {} runs without a load snapshot", spec.command);
        None
    })
}

/// Persist the opener as an assistant message, for the same two reasons
/// `/pillars` does: the agent otherwise receives the athlete's first answer
/// with no question attached and improvises a reply to a question it cannot
/// see, and with no history row that answer is message #1, which arms the
/// first-turn startup prefetch.
async fn persist_opener(
    ctx: &PlatformCommandContext,
    conversation_id: &str,
    user: &str,
    msg: &str,
    command: &str,
) {
    let opener = AddMessageParams {
        tenant_id: ctx.conversation_tenant_id,
        conversation_id,
        user_id: user,
        role: "assistant",
        content: msg,
        token_count: None,
        finish_reason: None,
        prompt_tokens: None,
        model: None,
        content_blocks: None,
        transport_policy: ai_scope::derived_policy(),
        channel_type: None,
        about_user_id: None,
        turn_attempted_write: None,
        answered_by: None,
        ai_consent_sources: &ai_scope::derived_consent_sources(),
    };
    if let Err(e) = ctx.ctx.repos().chat.add_message(&opener).await {
        warn!(error = %e, "failed to persist {command} opener as assistant message");
    }
}

/// Start the walk described by `spec` on the command's conversation.
///
/// Works in a direct message and in a shared room alike. Typing the command
/// in a room is the athlete's consent to a room-visible walk — the same
/// per-invocation grant `/plan share` established — and the walk binds to
/// them alone: the state carries their `subject_user_id`, so nobody else's
/// message advances it, and their agent follows along read-only. The walk
/// state and opener land on the conversation row's own tenant (the channel
/// tenant in a room), while the athlete-scoped writes — the supersession
/// window, the profile stamp, the load snapshot — stay under the athlete's
/// own tenant, which is also where the turn pipeline stamps every answer's
/// extraction.
///
/// # Errors
///
/// A missing conversation, a failed supersession, an unserializable state,
/// or a failed activation write.
pub async fn start_walk(
    ctx: &PlatformCommandContext,
    profile: Option<Value>,
    spec: WalkSpec<'_>,
) -> Result<CommandResponse, AppError> {
    let reg = ctx.ctx.messaging_strings_registry();
    let command = spec.command;

    let conversation_id = ctx.conversation_id.as_deref().ok_or_else(|| {
        AppError::invalid_input(format!("{command} needs an active conversation to run in"))
    })?;
    let user = ctx.user_id.to_string();
    let started_at = Timestamp::now().to_rfc3339();

    supersede_previous_run(ctx, profile.as_ref(), &spec).await?;
    let snapshot = record_start_and_snapshot(ctx, profile, &spec, &started_at).await;

    // The subject binding is what keeps a shared thread's walk the caller's
    // own; the audience records where they chose to run it, which is the
    // consent record and what filters room-unsafe topics.
    let audience = if ctx.is_direct_message {
        WalkAudience::Private
    } else {
        WalkAudience::Room
    };
    let state = OnboardingState::start(started_at, spec.flow)
        .with_snapshot(snapshot)
        .with_subject(user.clone())
        .with_audience(audience);
    let json = state
        .to_column()
        .map_err(|e| AppError::internal(format!("failed to serialize {command} state: {e}")))?;

    // The returned `bool` reports whether a row actually matched: a tenant
    // mismatch updates nothing, and answering with the opener anyway would
    // start a walk that no turn ever runs in. The conversation row lives
    // under the conversation's own tenant — the caller's in a DM, the channel
    // tenant in a shared room — and the update matches only there.
    let activated = ctx
        .ctx
        .repos()
        .chat
        .set_conversation_onboarding_state(conversation_id, Some(&json), ctx.conversation_tenant_id)
        .await?;
    if !activated {
        warn!(
            user_id = %ctx.user_id,
            conversation_id,
            "{command} matched no conversation row; walk not activated"
        );
        return Ok(CommandResponse::rich_text(reg.render(
            spec.start_failed,
            &ctx.locale,
            &[],
        )));
    }

    info!(
        user_id = %ctx.user_id,
        audience = ?audience,
        flow = ?spec.flow,
        "guided walk activated via {command}"
    );

    // The room opener says out loud what the athlete just chose: the
    // exchange is visible here, and it is theirs alone to answer.
    let msg = match audience {
        WalkAudience::Private => reg.render(spec.opener_private, &ctx.locale, spec.opener_args),
        WalkAudience::Room => reg.render(spec.opener_room, &ctx.locale, &[]),
    };
    persist_opener(ctx, conversation_id, &user, &msg, command).await;

    Ok(CommandResponse::rich_text(msg))
}
