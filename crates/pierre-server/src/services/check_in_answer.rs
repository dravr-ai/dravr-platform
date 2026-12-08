// ABOUTME: The athlete answers the day's check-in in one tap: the card in their thread, the human coach's alert, the agent's proposal
// ABOUTME: One answer per local day, editable for fifteen minutes; pain, illness, a strong pain or a pause tell the coach at once (carnet#1855)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Tap answers to the check-in (carnet#1855).
//!
//! An answer ([`CheckInAnswer`]) is stored once per local day of the
//! athlete's calendar, next to whatever they write that day. It does three
//! things:
//!
//! 1. **The card.** It posts into the athlete's own thread — the one the
//!    check-in lands in — as a `user` row whose text is the answer in their
//!    words, for history and the model, and whose blocks carry the card a
//!    client draws ([`CheckInCard`]). For
//!    [`CHECK_IN_EDIT_WINDOW`](pierre_core::models::check_in_answer::CHECK_IN_EDIT_WINDOW)
//!    the athlete can change it, and the card changes in place.
//! 2. **The human coach's alert.** « Douleur ou malade », a strong pain and
//!    any pause tell each human coach the athlete shares their training with,
//!    at once and once a day: a notice in the coach's copy of the group's
//!    chat, which only Dravr's own surfaces carry, and a push whose words name
//!    the athlete and nothing of the answer.
//! 3. **The agent's proposal.** One read-only turn
//!    ([`PostAccess::SuggestOnly`]) in the same thread proposes what the day
//!    becomes. For an athlete with a human coach the proposal says the coach
//!    decides and their plan stands until they answer ([`Answered::coached`]).
//!    It says the coach was told of a pain, an illness or a pause only when
//!    an alert is stamped on the answer; otherwise it suggests telling them. The
//!    caller runs it after answering the athlete ([`propose_for_answer`]): a
//!    model turn takes seconds and the card is already there.
//!
//! Sleep is never asked: a provider measures it ([`last_night`]).

use std::collections::BTreeSet;

use dravr_tronc::dates::{CivilDate, Elapsed, Timestamp};
use pierre_chat_pipeline::hooks::{ReplyAdmission, StoredAs, ToolOffer};
use pierre_contremaitre::messaging_strings::{
    MessagingStringsRegistry, KEY_CHECK_IN_ANSWER_DETAILED, KEY_CHECK_IN_ANSWER_FATIGUE,
    KEY_CHECK_IN_ANSWER_PAIN_OR_ILL, KEY_CHECK_IN_ANSWER_PLAN_OK, KEY_CHECK_IN_ENERGY_HIGH,
    KEY_CHECK_IN_ENERGY_LABEL, KEY_CHECK_IN_ENERGY_LOW, KEY_CHECK_IN_ENERGY_NORMAL,
    KEY_CHECK_IN_LEGS_FRESH, KEY_CHECK_IN_LEGS_HEAVY, KEY_CHECK_IN_LEGS_LABEL,
    KEY_CHECK_IN_LEGS_NORMAL, KEY_CHECK_IN_PAIN_LABEL, KEY_CHECK_IN_PAIN_LIGHT,
    KEY_CHECK_IN_PAIN_NONE, KEY_CHECK_IN_PAIN_STRONG, KEY_CHECK_IN_PAUSE_ILLNESS,
    KEY_CHECK_IN_PAUSE_INJURY, KEY_CHECK_IN_PAUSE_LABEL, KEY_CHECK_IN_PAUSE_TRAVEL,
    KEY_HUMAN_COACH_CHECK_IN_ALERT_NOTICE, KEY_HUMAN_COACH_CHECK_IN_NOTE,
    KEY_PLATFORM_POST_CHECK_IN_ANSWER_COACHED_DECIDES_PROMPT,
    KEY_PLATFORM_POST_CHECK_IN_ANSWER_COACHED_PROMPT, KEY_PLATFORM_POST_CHECK_IN_ANSWER_PROMPT,
};
use pierre_core::errors::{AppError, AppResult, ErrorCode};
use pierre_core::models::groups::CoachingGroup;
use pierre_core::models::{
    AddMessageParams, CheckInAnswer, CheckInAnswerKind, CheckInCard, CheckInPause, Energy, Legs,
    PainLevel, PersistedReplyBlock, PostPurpose, User,
};
use pierre_core::transport::TransportPolicy;
use pierre_database::repositories::{AnswerEdit, CardText, NewCheckInAnswer, StoredCheckInAnswer};
#[cfg(feature = "client-notifications")]
use pierre_notifications::triggers::trigger_check_in_alert;
#[cfg(feature = "client-notifications")]
use pierre_notifications::TenantId as PushTenantId;
use pierre_services::athlete_clock::athlete_zone;
use pierre_services::coach_sharing::{sharing_coaches as read_sharing_coaches, SharingCoach};
use pierre_services::delegated_connections::person_name;
use pierre_services::locale::{resolve_user_locale, user_locale};
use pierre_services::stored_health::{self, SourceFilter};
use serde::Serialize;
use tracing::{info, warn};
use uuid::Uuid;

use crate::mcp::resources::ServerContext;
use crate::services::platform_post::{PlatformPost, PlatformPostRequest, PostAccess, PostSurface};
use crate::services::post_delivery::{personal_thread_id, PostAthlete};

/// How far back a night still counts as last night's: a session that ended
/// longer ago than this is no fact about this morning.
const LAST_NIGHT_WITHIN: Elapsed = Elapsed::hours(18);

/// What answering did.
#[derive(Debug, Clone)]
pub(crate) struct Answered {
    /// The stored answer, with its card.
    pub stored: StoredCheckInAnswer,
    /// Whether the athlete has a human coach they share their training
    /// with ([`sharing_coaches`]): the proposal is then theirs to decide.
    /// Whether its prompt says the coach was told is read off the answer
    /// ([`proposal_key`]), so nothing tells an athlete of an alert that was
    /// not sent.
    pub coached: bool,
    /// Whether the answer changed what it said: an edit that changed
    /// nothing asks for no new proposal.
    pub changed: bool,
}

/// Answer the check-in of `athlete`'s local day at `now`: store it, post its
/// card, and tell their human coaches when it reports pain, illness or a
/// pause.
///
/// # Errors
///
/// Conflict when the day is already answered (the athlete changes it
/// instead), or the repository error when it cannot be stored.
pub(crate) async fn answer_check_in(
    resources: &ServerContext,
    athlete: PostAthlete,
    answer: &CheckInAnswer,
    now: Timestamp,
) -> AppResult<Answered> {
    let repos = &resources.common.repos;
    let date = athlete_zone(repos, athlete.user_id).await.date_at(now);
    let Some(stored) = repos
        .check_in_answers
        .insert_answer(&NewCheckInAnswer {
            tenant_id: athlete.tenant_id,
            user_id: athlete.user_id,
            date,
            answer,
            at: now,
        })
        .await?
    else {
        return Err(AppError::already_exists("today's check-in answer"));
    };
    let stored = post_card(resources, athlete, stored).await;
    let coaches = sharing_coaches(resources, athlete).await;
    let stored = alert_coaches(resources, athlete, stored, &coaches, false, now).await;
    Ok(Answered {
        coached: !coaches.is_empty(),
        stored,
        changed: true,
    })
}

/// Change `athlete`'s answer `id` to `answer` at `now`, while its edit window
/// is open: the card changes in place, and an answer that now reports pain,
/// illness or a pause tells the human coach, unless they were told today.
///
/// # Errors
///
/// Not found when the athlete has no such answer, locked once its edit
/// window has closed, or the repository error.
pub(crate) async fn edit_check_in_answer(
    resources: &ServerContext,
    athlete: PostAthlete,
    id: Uuid,
    answer: &CheckInAnswer,
    now: Timestamp,
) -> AppResult<Answered> {
    let repos = &resources.common.repos;
    let Some(before) = repos
        .check_in_answers
        .answer(athlete.tenant_id, athlete.user_id, id)
        .await?
    else {
        return Err(AppError::not_found("check-in answer"));
    };
    let locale = resolve_user_locale(repos.users.as_ref(), athlete.user_id).await;
    let registry = &resources.mcp.messaging_strings_registry;
    let content = card_words(registry, &locale, answer);
    let blocks = card_blocks(athlete.user_id, &before, answer)?;
    let edit = repos
        .check_in_answers
        .edit_answer(
            athlete.tenant_id,
            athlete.user_id,
            id,
            answer,
            Some(CardText {
                content: &content,
                content_blocks: &blocks,
            }),
            now,
        )
        .await?;
    let stored = match edit {
        AnswerEdit::Edited(stored) => stored,
        AnswerEdit::Closed => {
            return Err(AppError::new(
                ErrorCode::ResourceLocked,
                "the check-in answer can no longer be changed: its 15 minutes are over",
            ));
        }
        AnswerEdit::NotFound => return Err(AppError::not_found("check-in answer")),
    };
    let coaches = sharing_coaches(resources, athlete).await;
    let changed = stored.answer != before.answer;
    let stored = alert_coaches(resources, athlete, stored, &coaches, true, now).await;
    Ok(Answered {
        coached: !coaches.is_empty(),
        stored,
        changed,
    })
}

/// The instruction behind the proposal for `answered`.
///
/// An athlete without a human coach gets their own. One with a human coach
/// is told the coach decides; that the coach "has already been told" is said
/// only when an alert is stamped on the answer, today's or an earlier
/// version's. An answer that alerts nobody, or whose alert could not be
/// sent, suggests telling the coach instead.
fn proposal_key(answered: &Answered) -> &'static str {
    match (answered.coached, answered.stored.coach_alerted_at) {
        (false, _) => KEY_PLATFORM_POST_CHECK_IN_ANSWER_PROMPT,
        (true, Some(_)) => KEY_PLATFORM_POST_CHECK_IN_ANSWER_COACHED_PROMPT,
        (true, None) => KEY_PLATFORM_POST_CHECK_IN_ANSWER_COACHED_DECIDES_PROMPT,
    }
}

/// Run the agent's proposal for `answered` through `post`: one read-only turn
/// in the thread its card is in, worded for an athlete with or without a
/// human coach. `false` when nothing was posted — no card, no instruction in
/// the athlete's language, or the reply was withheld.
pub(crate) async fn propose_for_answer(
    resources: &ServerContext,
    post: &dyn PlatformPost,
    athlete: PostAthlete,
    answered: &Answered,
) -> bool {
    let Some(conversation_id) = answered.stored.conversation_id.as_deref() else {
        warn!("Check-in answer: no card was posted, so no proposal follows");
        return false;
    };
    let repos = &resources.common.repos;
    let locale = resolve_user_locale(repos.users.as_ref(), athlete.user_id).await;
    let registry = &resources.mcp.messaging_strings_registry;
    let key = proposal_key(answered);
    let words = answer_lines(registry, &locale, &answered.stored.answer).join(" · ");
    let prompt = registry.render(key, &locale, &[&words]);
    if registry.get(key, &locale).trim().is_empty() {
        warn!(
            locale,
            "Check-in answer: the catalogue carries no proposal instruction; nothing posted"
        );
        return false;
    }
    let posted = post
        .post(PlatformPostRequest {
            user_id: athlete.user_id,
            tenant_id: athlete.tenant_id,
            conversation_id,
            surface: PostSurface::InApp,
            // The day's check-in, answered: its proposal is the check-in's.
            purpose: PostPurpose::CheckIn,
            locale: &locale,
            prompt: &prompt,
            access: PostAccess::SuggestOnly,
            findings: None,
            admission: ReplyAdmission::Grounded,
            tools: ToolOffer::Offered,
            stored_as: StoredAs::Turn,
            closing: None,
        })
        .await;
    let proposed = posted.is_ok();
    info!(
        answer = answered.stored.answer.kind().as_str(),
        coached = answered.coached,
        proposed,
        "Check-in answer: the agent's proposal turn ran"
    );
    proposed
}

/// Post the card of the freshly stored answer into the athlete's thread and
/// record it on the answer. A card that cannot be posted is logged and the
/// answer stands without one: it was given, and the coach's alert does not
/// wait on a thread.
async fn post_card(
    resources: &ServerContext,
    athlete: PostAthlete,
    stored: StoredCheckInAnswer,
) -> StoredCheckInAnswer {
    match write_card(resources, athlete, &stored).await {
        Ok(Some((conversation_id, message_id))) => StoredCheckInAnswer {
            conversation_id: Some(conversation_id),
            message_id: Some(message_id),
            ..stored
        },
        Ok(None) => stored,
        Err(e) => {
            warn!(error = %e, "Check-in answer: the card could not be posted");
            stored
        }
    }
}

/// Write the card's `user` row; the conversation and row ids, or `None` when
/// the athlete's thread could not be resolved (logged by the resolver).
async fn write_card(
    resources: &ServerContext,
    athlete: PostAthlete,
    stored: &StoredCheckInAnswer,
) -> AppResult<Option<(String, String)>> {
    let Some(conversation_id) = personal_thread_id(resources, athlete).await else {
        return Ok(None);
    };
    let repos = &resources.common.repos;
    let locale = resolve_user_locale(repos.users.as_ref(), athlete.user_id).await;
    let content = card_words(
        &resources.mcp.messaging_strings_registry,
        &locale,
        &stored.answer,
    );
    let blocks = card_blocks(athlete.user_id, stored, &stored.answer)?;
    let user = athlete.user_id.to_string();
    let message = repos
        .chat
        .add_message(&AddMessageParams {
            tenant_id: athlete.tenant_id,
            conversation_id: &conversation_id,
            user_id: &user,
            role: "user",
            content: &content,
            token_count: None,
            finish_reason: None,
            prompt_tokens: None,
            model: None,
            content_blocks: Some(&blocks),
            // The athlete's own words about themselves.
            transport_policy: TransportPolicy::AnyTransport,
            channel_type: None,
            about_user_id: None,
            turn_attempted_write: None,
            answered_by: None,
            ai_consent_sources: &[],
        })
        .await?;
    repos
        .check_in_answers
        .attach_card(
            athlete.tenant_id,
            athlete.user_id,
            stored.id,
            &conversation_id,
            &message.id,
        )
        .await?;
    Ok(Some((conversation_id, message.id)))
}

/// The card's `content_blocks`: who wrote the row, and the card showing
/// `answer` for the stored answer `stored`.
fn card_blocks(
    user_id: Uuid,
    stored: &StoredCheckInAnswer,
    answer: &CheckInAnswer,
) -> AppResult<String> {
    let blocks = [
        PersistedReplyBlock::TurnAuthor {
            user_id: user_id.to_string(),
        },
        PersistedReplyBlock::CheckInAnswer(CheckInCard {
            answer_id: stored.id.to_string(),
            date: stored.date,
            answer: answer.clone(),
            editable_until: stored.editable_until(),
        }),
    ];
    serde_json::to_string(&blocks)
        .map_err(|e| AppError::internal(format!("check-in card does not serialise: {e}")))
}

/// The answer in `locale`, one line per part: the canonical answer, or for
/// the form its legs, energy and pain on one line, then the pause and the
/// note.
pub(crate) fn answer_lines(
    registry: &MessagingStringsRegistry,
    locale: &str,
    answer: &CheckInAnswer,
) -> Vec<String> {
    let word = |key: &str| registry.get(key, locale);
    let Some(detail) = answer.detail() else {
        return vec![word(match answer.kind() {
            CheckInAnswerKind::PlanOk => KEY_CHECK_IN_ANSWER_PLAN_OK,
            CheckInAnswerKind::Fatigue => KEY_CHECK_IN_ANSWER_FATIGUE,
            CheckInAnswerKind::PainOrIll => KEY_CHECK_IN_ANSWER_PAIN_OR_ILL,
            CheckInAnswerKind::Detailed => KEY_CHECK_IN_ANSWER_DETAILED,
        })];
    };
    let legs = word(match detail.legs {
        Legs::Fresh => KEY_CHECK_IN_LEGS_FRESH,
        Legs::Normal => KEY_CHECK_IN_LEGS_NORMAL,
        Legs::Heavy => KEY_CHECK_IN_LEGS_HEAVY,
    });
    let energy = word(match detail.energy {
        Energy::High => KEY_CHECK_IN_ENERGY_HIGH,
        Energy::Normal => KEY_CHECK_IN_ENERGY_NORMAL,
        Energy::Low => KEY_CHECK_IN_ENERGY_LOW,
    });
    let pain = word(match detail.pain {
        PainLevel::None => KEY_CHECK_IN_PAIN_NONE,
        PainLevel::Light => KEY_CHECK_IN_PAIN_LIGHT,
        PainLevel::Strong => KEY_CHECK_IN_PAIN_STRONG,
    });
    let mut lines = vec![[
        registry.render(KEY_CHECK_IN_LEGS_LABEL, locale, &[&legs]),
        registry.render(KEY_CHECK_IN_ENERGY_LABEL, locale, &[&energy]),
        registry.render(KEY_CHECK_IN_PAIN_LABEL, locale, &[&pain]),
    ]
    .join(" · ")];
    if let Some(pause) = detail.pause {
        let reason = word(match pause {
            CheckInPause::Illness => KEY_CHECK_IN_PAUSE_ILLNESS,
            CheckInPause::Injury => KEY_CHECK_IN_PAUSE_INJURY,
            CheckInPause::Travel => KEY_CHECK_IN_PAUSE_TRAVEL,
        });
        lines.push(registry.render(KEY_CHECK_IN_PAUSE_LABEL, locale, &[&reason]));
    }
    if let Some(note) = detail.note.as_deref() {
        lines.push(registry.render(KEY_HUMAN_COACH_CHECK_IN_NOTE, locale, &[note]));
    }
    lines
}

/// The card's text: the answer in `locale`, a line per part.
fn card_words(registry: &MessagingStringsRegistry, locale: &str, answer: &CheckInAnswer) -> String {
    answer_lines(registry, locale, answer).join("\n")
}

/// The human coaches `athlete` shares their training with, as
/// [`read_sharing_coaches`] reads them: each is told of an answer that
/// reports pain, illness or a pause.
async fn sharing_coaches(resources: &ServerContext, athlete: PostAthlete) -> Vec<SharingCoach> {
    read_sharing_coaches(&resources.common.repos, athlete.user_id).await
}

/// Tell `coaches` about `stored` when it reports pain, illness or a pause and
/// nobody was told today — a notice in each coach's copy of each group's
/// chat, and one push per coach — and report the answer, `edited` when it
/// was changed rather than given. The answer as it stands after, stamped
/// when the coaches were told.
async fn alert_coaches(
    resources: &ServerContext,
    athlete: PostAthlete,
    stored: StoredCheckInAnswer,
    coaches: &[SharingCoach],
    edited: bool,
    now: Timestamp,
) -> StoredCheckInAnswer {
    let told = tell_coaches(resources, athlete, &stored, coaches, now).await;
    report_answer(athlete, &stored.answer, edited, told);
    if told == 0 {
        return stored;
    }
    StoredCheckInAnswer {
        coach_alerted_at: Some(now),
        ..stored
    }
}

/// The telling behind [`alert_coaches`]: how many coaches were told.
async fn tell_coaches(
    resources: &ServerContext,
    athlete: PostAthlete,
    stored: &StoredCheckInAnswer,
    coaches: &[SharingCoach],
    now: Timestamp,
) -> usize {
    if !stored.answer.alerts_human_coach() || coaches.is_empty() {
        return 0;
    }
    // The name is read before the day's alert is claimed: a stamp on the
    // answer then always means a coach was told, which is what the proposal
    // reads it for ([`proposal_key`]).
    let Some(athlete_name) = athlete_name(resources, athlete).await else {
        return 0;
    };
    if !claim_alert(resources, athlete, stored, now).await {
        return 0;
    }
    let mut told: BTreeSet<Uuid> = BTreeSet::new();
    for SharingCoach { coach, group } in coaches {
        if let Err(e) =
            post_coach_notice(resources, coach, group, &athlete_name, &stored.answer).await
        {
            warn!(
                error = %e,
                coach_id = %coach.id,
                group_id = %group.id,
                "Check-in answer: the human coach's notice could not be written"
            );
        }
        if told.insert(coach.id) {
            push_coach(resources, coach.id, group, athlete.user_id, &athlete_name).await;
        }
    }
    told.len()
}

/// Stamp `stored` as having told the human coach at `now`: `true` for the
/// one call that stamped it, so a day tells the coach once.
async fn claim_alert(
    resources: &ServerContext,
    athlete: PostAthlete,
    stored: &StoredCheckInAnswer,
    now: Timestamp,
) -> bool {
    resources
        .common
        .repos
        .check_in_answers
        .mark_coach_alerted(athlete.tenant_id, athlete.user_id, stored.id, now)
        .await
        .inspect_err(|e| {
            warn!(error = %e, "Check-in answer: the human coach's alert could not be recorded");
        })
        .unwrap_or(false)
}

/// The name `athlete`'s coaches read them by, or `None` when they are
/// unreadable (logged).
async fn athlete_name(resources: &ServerContext, athlete: PostAthlete) -> Option<String> {
    resources
        .common
        .repos
        .users
        .get_global(athlete.user_id)
        .await
        .inspect_err(|e| warn!(error = %e, "Check-in answer: the athlete is unreadable"))
        .ok()
        .flatten()
        .map(|user| person_name(&user))
}

/// Write the alert into every copy of `group`'s chat `coach` owns, in the
/// coach's language. A platform-authored row that only Dravr's own surfaces
/// carry: it holds the athlete's health.
async fn post_coach_notice(
    resources: &ServerContext,
    coach: &User,
    group: &CoachingGroup,
    athlete_name: &str,
    answer: &CheckInAnswer,
) -> AppResult<()> {
    let repos = &resources.common.repos;
    let registry = &resources.mcp.messaging_strings_registry;
    let locale = user_locale(Some(coach));
    let words = answer_lines(registry, &locale, answer).join(" · ");
    let text = registry.render(
        KEY_HUMAN_COACH_CHECK_IN_ALERT_NOTICE,
        &locale,
        &[athlete_name, &words],
    );
    let coach_id = coach.id.to_string();
    let group_id = group.id.to_string();
    for tenant in repos.tenants.list_for_user(coach.id).await? {
        let Some(conversation) = repos
            .chat
            .find_group_conversation(&coach_id, tenant.id, &group_id)
            .await?
        else {
            continue;
        };
        repos
            .chat
            .add_message(&AddMessageParams {
                tenant_id: tenant.id,
                conversation_id: &conversation.id,
                user_id: &coach_id,
                role: "assistant",
                content: &text,
                // Platform-authored: no model answered.
                token_count: None,
                finish_reason: None,
                prompt_tokens: None,
                model: None,
                content_blocks: None,
                transport_policy: TransportPolicy::FirstPartyOnly,
                channel_type: None,
                about_user_id: None,
                turn_attempted_write: None,
                answered_by: None,
                ai_consent_sources: &[],
            })
            .await?;
    }
    Ok(())
}

/// Push `coach_id` the alert about `athlete_id`, under `group`'s tenant.
#[cfg(feature = "client-notifications")]
async fn push_coach(
    resources: &ServerContext,
    coach_id: Uuid,
    group: &CoachingGroup,
    athlete_id: Uuid,
    athlete_name: &str,
) {
    let Some(service) = resources.common.notification_service.as_ref() else {
        return;
    };
    let Ok(tenant) = Uuid::parse_str(&group.tenant_id) else {
        warn!(group_id = %group.id, "Check-in answer: the group's tenant is not an id; no push");
        return;
    };
    trigger_check_in_alert(
        service,
        coach_id,
        PushTenantId(tenant),
        athlete_id,
        athlete_name,
    )
    .await;
}

/// Without notifications compiled in, the coach reads the notice in the app.
#[cfg(not(feature = "client-notifications"))]
async fn push_coach(
    _resources: &ServerContext,
    _coach_id: Uuid,
    _group: &CoachingGroup,
    _athlete_id: Uuid,
    _athlete_name: &str,
) {
}

/// Report one answer, given or changed. Operational: the answer leaves the
/// server only as a count.
fn report_answer(athlete: PostAthlete, answer: &CheckInAnswer, edited: bool, coaches: usize) {
    info!(
        target: "notify",
        event = "check_in.answered",
        user_id = %athlete.user_id,
        tenant_id = %athlete.tenant_id,
        answer = answer.kind().as_str(),
        edited,
        coaches_alerted = coaches,
        "check-in answered"
    );
}

/// The night a provider measured, shown beside the form as a fact rather than
/// asked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct MeasuredNight {
    /// Minutes asleep.
    pub minutes: u32,
    /// When it ended.
    pub ended_at: Timestamp,
    /// The source that measured it, as it names itself.
    pub source: String,
    /// The attribution a Garmin night owes wherever it is shown (`Garmin
    /// Forerunner 965`); `null` for other sources.
    pub attribution: Option<String>,
}

/// Last night as `athlete`'s connected sources measured it at `now`, merged
/// across them as every sleep read is: the latest night (never a nap) that
/// ended within the last 18 hours and carries its time asleep. `None` when
/// there is none, or it is unreadable (logged).
pub(crate) async fn last_night(
    resources: &ServerContext,
    athlete: PostAthlete,
    now: Timestamp,
) -> Option<MeasuredNight> {
    // A night that ended inside the window started at most a day before it.
    let window = (now - LAST_NIGHT_WITHIN - Elapsed::hours(24), now);
    let read = match stored_health::merged_sleep(
        &resources.common.repos,
        resources.fitness.provider_registry.as_ref(),
        athlete.user_id,
        &athlete.tenant_id,
        window,
        SourceFilter::All,
        stored_health::as_stored,
    )
    .await
    {
        Ok(read) => read,
        Err(e) => {
            warn!(error = %e, "Check-in answer: last night's sleep is unreadable");
            return None;
        }
    };
    let attribution = read.attribution;
    read.records
        .into_iter()
        .map(|merged| merged.record)
        .filter(|night| !night.is_nap && night.end_datetime <= now)
        .filter(|night| night.end_datetime >= now - LAST_NIGHT_WITHIN)
        .filter_map(|night| {
            Some(MeasuredNight {
                minutes: night.total_sleep_seconds? / 60,
                ended_at: night.end_datetime,
                source: night.source_name,
                attribution: None,
            })
        })
        .max_by_key(|night| night.ended_at)
        .map(|night| MeasuredNight {
            attribution,
            ..night
        })
}

/// The day `athlete`'s calendar shows at `now`.
pub(crate) async fn athlete_day(
    resources: &ServerContext,
    athlete: PostAthlete,
    now: Timestamp,
) -> CivilDate {
    athlete_zone(&resources.common.repos, athlete.user_id)
        .await
        .date_at(now)
}

/// Whether `athlete` already answered the check-in of `date`. An unreadable
/// answer reads as none (logged): the check-in then asks as it always did.
pub(crate) async fn answered_on(
    resources: &ServerContext,
    athlete: PostAthlete,
    date: CivilDate,
) -> bool {
    match resources
        .common
        .repos
        .check_in_answers
        .answer_on(athlete.tenant_id, athlete.user_id, date)
        .await
    {
        Ok(answer) => answer.is_some(),
        Err(e) => {
            warn!(error = %e, "Check-in: the day's answer is unreadable");
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pierre_core::models::{CheckInDetail, TenantId};

    fn registry() -> MessagingStringsRegistry {
        let registry = MessagingStringsRegistry::default();
        for (key, text) in [
            (KEY_CHECK_IN_ANSWER_FATIGUE, "Tired: ease off a little"),
            (KEY_CHECK_IN_LEGS_LABEL, "Legs: {0}"),
            (KEY_CHECK_IN_LEGS_HEAVY, "heavy"),
            (KEY_CHECK_IN_ENERGY_LABEL, "Energy: {0}"),
            (KEY_CHECK_IN_ENERGY_LOW, "low"),
            (KEY_CHECK_IN_PAIN_LABEL, "Pain: {0}"),
            (KEY_CHECK_IN_PAIN_STRONG, "strong"),
            (KEY_CHECK_IN_PAUSE_LABEL, "Pause: {0}"),
            (KEY_CHECK_IN_PAUSE_INJURY, "injury"),
            (KEY_HUMAN_COACH_CHECK_IN_NOTE, "Note for my coach: {0}"),
        ] {
            registry.update(key, "en", text.to_owned(), String::new());
        }
        registry
    }

    fn answered(kind: CheckInAnswerKind, coached: bool, alerted: bool) -> Answered {
        let at = Timestamp::from_epoch_millis(1_764_000_000_000).expect("a timestamp");
        Answered {
            stored: StoredCheckInAnswer {
                id: Uuid::from_u128(7),
                tenant_id: TenantId::from_uuid(Uuid::nil()),
                user_id: Uuid::nil(),
                date: CivilDate::from_ymd(2026, 12, 4).expect("a date"),
                answer: CheckInAnswer::try_new(kind, None).expect("an answer"),
                conversation_id: None,
                message_id: None,
                coach_alerted_at: alerted.then_some(at),
                answered_at: at,
                updated_at: at,
            },
            coached,
            changed: true,
        }
    }

    /// The proposal says the human coach was told only of an answer an alert
    /// is stamped on: pain whose alert could not be sent is proposed to as
    /// one the coach decides and was told nothing of.
    #[test]
    fn the_proposal_says_the_coach_was_told_only_when_an_alert_is_stamped() {
        let pain = CheckInAnswerKind::PainOrIll;
        assert_eq!(
            proposal_key(&answered(pain, true, false)),
            KEY_PLATFORM_POST_CHECK_IN_ANSWER_COACHED_DECIDES_PROMPT,
            "bug: an athlete whose coach's alert was not sent is told the coach was told"
        );
        assert_eq!(
            proposal_key(&answered(pain, true, true)),
            KEY_PLATFORM_POST_CHECK_IN_ANSWER_COACHED_PROMPT,
            "bug: an athlete whose coach was told is not told so"
        );
        assert_eq!(
            proposal_key(&answered(pain, false, false)),
            KEY_PLATFORM_POST_CHECK_IN_ANSWER_PROMPT,
            "bug: an athlete without a human coach is proposed to as one with a coach"
        );
    }

    #[test]
    fn a_one_tap_answer_reads_as_its_canonical_words() {
        let answer = CheckInAnswer::try_new(CheckInAnswerKind::Fatigue, None).expect("an answer");
        assert_eq!(
            card_words(&registry(), "en", &answer),
            "Tired: ease off a little",
            "bug: card_words(&registry(), 'en', &answer) read back wrong"
        );
    }

    #[test]
    fn the_form_reads_line_by_line_with_its_pause_and_note() {
        let answer = CheckInAnswer::try_new(
            CheckInAnswerKind::Detailed,
            Some(CheckInDetail {
                legs: Legs::Heavy,
                energy: Energy::Low,
                pain: PainLevel::Strong,
                note: Some("left calf".to_owned()),
                pause: Some(CheckInPause::Injury),
            }),
        )
        .expect("an answer");
        assert_eq!(
            card_words(&registry(), "en", &answer),
            "Legs: heavy · Energy: low · Pain: strong\nPause: injury\nNote for my coach: left calf",
            "bug: card_words(&registry(), 'en', &answer) read back wrong"
        );
    }
}
