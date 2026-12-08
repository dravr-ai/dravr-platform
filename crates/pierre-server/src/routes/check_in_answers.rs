// ABOUTME: The check-in's tap answers over HTTP — today's state, the day's answer, and its change within fifteen minutes
// ABOUTME: An answer posts its card, alerts the human coach for pain, illness or a pause, then runs the agent's proposal (carnet#1855)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The athlete answers the check-in in one tap.
//!
//! - `GET /api/me/check-in/today` — the athlete's local day, its answer
//!   (`null` until given), the pause standing from their latest answer, and
//!   last night as their sources measured it, shown as a fact rather than
//!   asked. `answered_on_chat` names the chat app the day's check-in was
//!   already answered on, so the app does not ask it again (carnet#1860);
//!   `null` when it was not:
//!
//!   ```json
//!   {"date": "2026-11-29",
//!    "answer": null,
//!    "answered_on_chat": {"channel": "telegram", "at": "2026-11-29T12:41:00Z"},
//!    "pause": {"reason": "travel", "since": "2026-11-28"},
//!    "last_night": {"minutes": 432, "ended_at": "2026-11-29T11:02:00Z", "source": "garmin",
//!                   "attribution": "Garmin Forerunner 965"}}
//!   ```
//!
//! - `POST /api/me/check-in/answers` — the day's answer: one of the four
//!   canonical answers, `{"answer": "plan_ok" | "fatigue" | "pain_or_ill"}`,
//!   or the form, `{"answer": "detailed", "detail": {"legs": "fresh" |
//!   "normal" | "heavy", "energy": "high" | "normal" | "low", "pain": "none" |
//!   "light" | "strong", "note": "…", "pause": "illness" | "injury" |
//!   "travel"}}` (`note` and `pause` optional). `201` with the answer; `409`
//!   when the day is already answered, which is changed instead; `422` for an
//!   answer that is not one.
//! - `PUT /api/me/check-in/answers/{id}` — change it, same body, while its
//!   fifteen minutes run. `200` with the answer; `404` for an answer that is
//!   not the caller's; `409` once the window has closed.
//!
//! Either body may name the day it answers, `"for_date": "2026-11-29"`, as an
//! answer tapped on a check-in's push does (its `dravr.check_in_date`): a day
//! that is no longer the athlete's today is refused `409` with
//! `details.reason` `stale_check_in`, never taken as today's (carnet#1857).
//!
//! Both answer with the stored answer and its card:
//!
//! ```json
//! {"id": "…", "date": "2026-11-29", "answer": "pain_or_ill",
//!  "answered_at": "2026-11-29T12:03:00Z", "editable_until": "2026-11-29T12:18:00Z",
//!  "conversation_id": "…", "message_id": "…", "coach_alerted": true}
//! ```
//!
//! The card is in the thread before the answer returns; the agent's proposal
//! follows in the same thread once its turn ran. A pause stands from the
//! answer that started it until an answer without one.
//!
//! An outside credential (an API key) is refused both answers with `403`:
//! the thread is first-party only (carnet#1966).

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use dravr_tronc::dates::{CivilDate, Timestamp};
use pierre_core::errors::{AppError, AppResult, ErrorCode};
use pierre_core::models::messaging::ChannelType;
use pierre_core::models::{CheckInAnswer, CheckInPause};
use pierre_database::repositories::StoredCheckInAnswer;
use pierre_middleware::extractors::AuthenticatedUser;
use pierre_providers::ai_scope;
use pierre_runtime_context::require_tenant;
use pierre_services::notification_door::DoorResolver;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use uuid::Uuid;

use crate::mcp::resources::ServerContext;
use crate::routes::internal_delivery::verified_runner;
use crate::services::check_in_answer::{
    answer_check_in, athlete_day, edit_check_in_answer, last_night, MeasuredNight,
};
use crate::services::check_in_proposal::{deliver_proposal, queue_proposal, ProposalDelivery};
use crate::services::post_delivery::PostAthlete;

/// A stored answer as the API shows it.
#[derive(Debug, Clone, Serialize)]
struct AnswerBody {
    /// The answer's id, which a change names.
    id: Uuid,
    /// The athlete's local day it answers.
    date: CivilDate,
    /// The answer: `answer`, and `detail` for the form.
    #[serde(flatten)]
    answer: CheckInAnswer,
    /// When it was first given.
    answered_at: Timestamp,
    /// Until when it can be changed.
    editable_until: Timestamp,
    /// The thread its card is in; `null` when no card could be posted.
    conversation_id: Option<String>,
    /// The card's message; `null` when no card could be posted.
    message_id: Option<String>,
    /// Whether the athlete's human coach was told of it.
    coach_alerted: bool,
}

impl From<StoredCheckInAnswer> for AnswerBody {
    fn from(stored: StoredCheckInAnswer) -> Self {
        Self {
            id: stored.id,
            date: stored.date,
            editable_until: stored.editable_until(),
            answer: stored.answer,
            answered_at: stored.answered_at,
            conversation_id: stored.conversation_id,
            message_id: stored.message_id,
            coach_alerted: stored.coach_alerted_at.is_some(),
        }
    }
}

/// The pause standing from the athlete's latest answer.
#[derive(Debug, Clone, Copy, Serialize)]
struct PauseBody {
    /// Why they pause.
    reason: CheckInPause,
    /// The day of the answer that carries it.
    since: CivilDate,
}

/// The day's check-in answered on a chat app rather than in the app.
#[derive(Debug, Clone, Copy, Serialize)]
struct ChatAnswerBody {
    /// The chat app it was answered on (`telegram`).
    channel: ChannelType,
    /// When.
    at: Timestamp,
}

/// Body of `GET /api/me/check-in/today`.
#[derive(Debug, Clone, Serialize)]
struct TodayBody {
    /// The athlete's local day.
    date: CivilDate,
    /// The day's answer, `null` until given.
    answer: Option<AnswerBody>,
    /// The day's check-in answered on a chat app, `null` when it was not:
    /// the app does not ask it again (carnet#1860).
    answered_on_chat: Option<ChatAnswerBody>,
    /// The pause standing, `null` when none.
    pause: Option<PauseBody>,
    /// Last night as the athlete's sources measured it, `null` when none did.
    last_night: Option<MeasuredNight>,
}

/// The caller as the athlete whose check-in it is: their active tenant is
/// the one their thread lives in.
async fn caller(
    resources: &Arc<ServerContext>,
    auth: &AuthenticatedUser,
) -> AppResult<PostAthlete> {
    Ok(PostAthlete {
        user_id: auth.user_id,
        tenant_id: require_tenant(resources, auth).await?,
    })
}

/// `GET /api/me/check-in/today`.
async fn get_today(
    State(resources): State<Arc<ServerContext>>,
    auth: AuthenticatedUser,
) -> AppResult<Json<TodayBody>> {
    let athlete = caller(&resources, &auth).await?;
    let now = Timestamp::now();
    let date = athlete_day(&resources, athlete, now).await;
    let answers = &resources.common.repos.check_in_answers;
    let answer = answers
        .answer_on(athlete.tenant_id, athlete.user_id, date)
        .await?;
    let latest = answers
        .latest_answer(athlete.tenant_id, athlete.user_id)
        .await?;
    let pause = latest.and_then(|latest| {
        latest.answer.pause().map(|reason| PauseBody {
            reason,
            since: latest.date,
        })
    });
    let answered_on_chat = DoorResolver::new(Arc::clone(&resources.common.repos))
        .check_in_answered_on_chat(athlete.user_id, athlete.tenant_id, now)
        .await?
        .map(|(channel, at)| ChatAnswerBody { channel, at });
    Ok(Json(TodayBody {
        date,
        answer: answer.map(AnswerBody::from),
        answered_on_chat,
        pause,
        last_night: last_night(&resources, athlete, now).await,
    }))
}

/// Refuse an outside credential an answer to the check-in (carnet#1966).
///
/// An answer writes its card into the athlete's personal thread, queues the
/// agent's proposal turn there, and returns the thread's id. That thread is
/// first-party only: its turns are built from the agent's memory (T3), which
/// never reaches an outside app. Refused before the tenant is resolved.
fn refuse_outside_answer(auth: &AuthenticatedUser) -> AppResult<()> {
    if ai_scope::served_outside(auth.acts_for_outside_client()) {
        return Err(AppError::new(
            ErrorCode::PermissionDenied,
            "The athlete's check-in is answered only in Dravr, never by outside AI apps.",
        ));
    }
    Ok(())
}

/// A check-in answer's body: the answer, and the day it answers when the app
/// knows it.
#[derive(Deserialize)]
struct AnswerRequest {
    #[serde(flatten)]
    answer: CheckInAnswer,
    /// The athlete's local day the answer is for, as the check-in's push
    /// named it; absent, the answer is today's.
    #[serde(default)]
    for_date: Option<CivilDate>,
}

/// The `details.reason` of an answer naming a day that is no longer today.
const STALE_CHECK_IN: &str = "stale_check_in";

/// Refuse an answer naming `for_date` once the athlete's today at `now` is
/// another day: a check-in pushed yesterday and tapped today would otherwise
/// answer today's in yesterday's words.
async fn refuse_stale(
    resources: &ServerContext,
    athlete: PostAthlete,
    for_date: Option<CivilDate>,
    now: Timestamp,
) -> AppResult<()> {
    let Some(for_date) = for_date else {
        return Ok(());
    };
    let today = athlete_day(resources, athlete, now).await;
    if for_date == today {
        return Ok(());
    }
    let mut error = AppError::new(
        ErrorCode::ResourceLocked,
        format!("This check-in was for {for_date}; today's is {today}"),
    );
    error.details = Some(Box::new(json!({
        "reason": STALE_CHECK_IN,
        "for_date": for_date,
        "today": today,
    })));
    Err(error)
}

/// `POST /api/me/check-in/answers`; refused to an outside credential
/// ([`refuse_outside_answer`]) and for a day that is no longer today
/// ([`refuse_stale`]).
async fn post_answer(
    State(resources): State<Arc<ServerContext>>,
    auth: AuthenticatedUser,
    Json(request): Json<AnswerRequest>,
) -> AppResult<(StatusCode, Json<AnswerBody>)> {
    refuse_outside_answer(&auth)?;
    let athlete = caller(&resources, &auth).await?;
    let now = Timestamp::now();
    refuse_stale(&resources, athlete, request.for_date, now).await?;
    let answered = answer_check_in(&resources, athlete, &request.answer, now).await?;
    let body = AnswerBody::from(answered.stored.clone());
    queue_proposal(&resources, athlete, answered).await;
    Ok((StatusCode::CREATED, Json(body)))
}

/// `PUT /api/me/check-in/answers/{id}`; refused to an outside credential
/// ([`refuse_outside_answer`]) and for a day that is no longer today
/// ([`refuse_stale`]).
async fn put_answer(
    State(resources): State<Arc<ServerContext>>,
    auth: AuthenticatedUser,
    Path(id): Path<Uuid>,
    Json(request): Json<AnswerRequest>,
) -> AppResult<Json<AnswerBody>> {
    refuse_outside_answer(&auth)?;
    let athlete = caller(&resources, &auth).await?;
    let now = Timestamp::now();
    refuse_stale(&resources, athlete, request.for_date, now).await?;
    let answered = edit_check_in_answer(&resources, athlete, id, &request.answer, now).await?;
    let body = AnswerBody::from(answered.stored.clone());
    if answered.changed {
        queue_proposal(&resources, athlete, answered).await;
    }
    Ok(Json(body))
}

/// `POST /internal/check-in/proposal`: run the proposal a check-in answer
/// queued, inside this request (carnet#1352).
///
/// Authenticated by the Cloud Tasks OIDC token alone. A proposal whose answer
/// changed or is gone answers 200 with `superseded`, so Cloud Tasks stops
/// retrying it; so do `proposed` and `nothing_posted`.
///
/// # Errors
///
/// 404 where proposals run in-process; 401 for a missing or refused token;
/// 400 for a body that is not a proposal; an error when the answer cannot be
/// read, which Cloud Tasks retries.
async fn deliver_proposal_route(
    State(resources): State<Arc<ServerContext>>,
    headers: HeaderMap,
    Json(delivery): Json<ProposalDelivery>,
) -> AppResult<(StatusCode, Json<Value>)> {
    verified_runner(&resources, &headers, "check-in proposal").await?;
    let outcome = deliver_proposal(&resources, &delivery).await?;
    Ok((StatusCode::OK, Json(json!({ "status": outcome.as_str() }))))
}

/// Mount-helper for the check-in's tap answers.
#[derive(Debug)]
pub struct CheckInAnswerRoutes;

impl CheckInAnswerRoutes {
    /// User-facing routes. Require a valid session; no admin gate.
    pub fn routes(resources: Arc<ServerContext>) -> Router {
        // Where turns run on Cloud Tasks, an answer's proposal is delivered
        // back here; everywhere else it runs in-process and the path is absent.
        let router = if resources.common.turn_runner.cloud_tasks().is_some() {
            // `check_in_proposal::PROPOSAL_PATH`, spelled out: the route scan
            // reads only literal paths.
            Router::new().route("/internal/check-in/proposal", post(deliver_proposal_route))
        } else {
            Router::new()
        };
        router
            // LIMITATION(registre#1896): /api/me/check-in/today has no caller in this tree until the native check-in reads it
            .route("/api/me/check-in/today", get(get_today))
            // LIMITATION(registre#1896): /api/me/check-in/answers has no caller in this tree until the native check-in sends it
            .route("/api/me/check-in/answers", post(post_answer))
            // LIMITATION(registre#1896): /api/me/check-in/answers/{id} has no caller in this tree until the native check-in sends it
            .route("/api/me/check-in/answers/{id}", put(put_answer))
            .with_state(resources)
    }
}
