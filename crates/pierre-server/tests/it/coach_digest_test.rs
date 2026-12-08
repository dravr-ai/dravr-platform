// ABOUTME: The coach morning digest end to end: the day's check-ins, each proposal with Valider / Garder, the 15 h default
// ABOUTME: Drives GET /api/coach/brief/digest, POST /api/coach/brief/decisions and the routine engine's hourly sweep (carnet#1856)

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The coach morning digest (carnet#1856).
//!
//! A coach's draft of an athlete's plan is what the thread's agent proposed
//! over the live plan; these tests lay a live week and a draft over it, then
//! pin the issue's done-when: the coach reads who checked in and each
//! proposal with its labels, clears it with « Valider » or « Garder »
//! without opening a room, and silence keeps the coach's plan, recorded in
//! the plan's history. Another coach can neither read nor decide it.
#![cfg(feature = "client-messaging")]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use std::sync::Arc;

use axum::Router;
use dravr_tronc::dates::{CivilDate, Elapsed, Timestamp};
use pierre_contremaitre::messaging_strings::{
    KEY_CHECK_IN_ANSWER_FATIGUE, KEY_CHECK_IN_ANSWER_PAIN_OR_ILL, KEY_CHECK_IN_ANSWER_PLAN_OK,
    KEY_HUMAN_COACH_DIGEST_CHECK_INS, KEY_HUMAN_COACH_DIGEST_DECISION,
    KEY_HUMAN_COACH_DIGEST_DECISIONS, KEY_HUMAN_COACH_DIGEST_DEFAULT_NOTE,
    KEY_HUMAN_COACH_DIGEST_KEEP, KEY_HUMAN_COACH_DIGEST_NOTHING, KEY_HUMAN_COACH_DIGEST_TODAY,
    KEY_HUMAN_COACH_DIGEST_VALIDATE, KEY_HUMAN_COACH_DIGEST_WAITING,
    KEY_PLATFORM_POST_MORNING_BRIEF_PROMPT,
};
use pierre_core::models::{CheckInAnswer, CheckInAnswerKind, RoutineKind, SUPPORTED_LOCALES};
use pierre_core::transport::TransportPolicy;
use pierre_database::repositories::training_plans::{DraftOwner, PlanAuthor};
use pierre_database::repositories::{
    NewCheckInAnswer, PlanChangeKind, PlanChangeQuery, PlanWeekInput, SaveDraftParams,
};
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_mcp_server::routes::coach_brief::CoachBriefRoutes;
use pierre_mcp_server::services::routine_engine::WakeOutcome;
use pierre_mcp_server::services::routine_waker::Wake;
use pierre_memory::training_plans::PlannedDay;
use pierre_services::coach_plan_draft::{coach_plan_view, CoachDraftTarget};
use serde_json::{json, Value};
use uuid::Uuid;

use crate::check_in_post_test::{asked_for, fixture, Fixture};
use crate::helpers::coach_roster_fixtures::{
    coach, coached_group, get, group_agent, join_at, person, plan_with_days, post, ymd, Person,
};
use crate::recording_post::RecordingPost;

/// The digest's words, registered whatever the pinned catalogue carries.
const DIGEST_STRINGS: [(&str, &str); 13] = [
    (
        KEY_PLATFORM_POST_MORNING_BRIEF_PROMPT,
        "Morning brief from these lines:\n{0}",
    ),
    (
        KEY_HUMAN_COACH_DIGEST_CHECK_INS,
        "Check-ins: {0} of {1}, {2} said {3}",
    ),
    (KEY_HUMAN_COACH_DIGEST_WAITING, "Not answered yet: {0}"),
    (KEY_HUMAN_COACH_DIGEST_DECISIONS, "Waiting for your call:"),
    (
        KEY_HUMAN_COACH_DIGEST_DECISION,
        "- {0}, {1}: {2} instead of {3}",
    ),
    (KEY_HUMAN_COACH_DIGEST_TODAY, "today"),
    (KEY_HUMAN_COACH_DIGEST_NOTHING, "nothing planned"),
    (
        KEY_HUMAN_COACH_DIGEST_DEFAULT_NOTE,
        "No answer by {0}:00 and your plan stands.",
    ),
    (KEY_HUMAN_COACH_DIGEST_VALIDATE, "Valider {0}"),
    (KEY_HUMAN_COACH_DIGEST_KEEP, "Garder {0}"),
    (KEY_CHECK_IN_ANSWER_PLAN_OK, "The plan works for me"),
    (KEY_CHECK_IN_ANSWER_FATIGUE, "Tired: ease off a little"),
    (KEY_CHECK_IN_ANSWER_PAIN_OR_ILL, "Pain or ill"),
];

/// What the agent proposes on a date: the session the draft holds there.
const PROPOSED: &str = "3 × 8";

/// What the live plan holds on every date: `plan_with_days` names a ride
/// session so.
const PLANNED: &str = "ride session";

/// A coach with one group, on the routine engine's fixture.
struct Desk {
    fx: Fixture,
    coach: Person,
    group: Uuid,
}

async fn desk(tag: &str) -> Desk {
    let fx = fixture(RecordingPost::posting(true)).await;
    for locale in SUPPORTED_LOCALES {
        for (key, text) in DIGEST_STRINGS {
            fx.resources.mcp.messaging_strings_registry.update(
                key,
                locale,
                text.to_owned(),
                String::new(),
            );
        }
    }
    let res = &fx.resources;
    let coach = coach(res, &format!("casey@{tag}.test"), "Casey Coach").await;
    let agent = group_agent(res, &coach).await;
    let group = coached_group(res, coach.tenant, coach.id, &agent, "Squad").await;
    Desk { fx, coach, group }
}

/// The athlete's today: no zone on file reads as UTC.
fn today() -> CivilDate {
    Timestamp::now().utc_date()
}

fn day_at(offset: i64) -> CivilDate {
    today() + Elapsed::days(offset)
}

impl Desk {
    fn res(&self) -> &Arc<ServerContext> {
        &self.fx.resources
    }

    fn router(&self) -> Router {
        CoachBriefRoutes::routes(Arc::clone(self.res()))
    }

    /// An athlete who joined a month ago, sharing or not.
    async fn athlete(&self, name: &str, shares: bool) -> Person {
        let email = format!("{}@{}.test", name.to_lowercase(), self.coach.id.simple());
        let athlete = person(self.res(), &email, name).await;
        join_at(
            self.res(),
            self.group,
            athlete.id,
            athlete.tenant,
            shares,
            Timestamp::now() - Elapsed::days(30),
        )
        .await;
        athlete
    }

    /// A live week from `first` days from today, a ride every day of it, and
    /// the coach's draft over it proposing [`PROPOSED`] on each of `proposed`
    /// (days from today).
    async fn proposal(&self, athlete: &Person, first: i64, proposed: &[i64]) {
        let dates: Vec<CivilDate> = (first..first + 7).map(day_at).collect();
        let rides: Vec<(CivilDate, &str)> = dates.iter().map(|date| (*date, "ride")).collect();
        plan_with_days(self.res(), (athlete.id, athlete.tenant), dates[0], &rides).await;
        let days: Vec<PlannedDay> = (first..first + 7)
            .map(|offset| {
                let workout = if proposed.contains(&offset) {
                    PROPOSED
                } else {
                    PLANNED
                };
                serde_json::from_value(json!({
                    "date": ymd(day_at(offset)),
                    "sport": "ride",
                    "workout": workout,
                }))
                .unwrap()
            })
            .collect();
        let (tenant, user, coach) = (
            athlete.tenant.to_string(),
            athlete.id.to_string(),
            self.coach.id.to_string(),
        );
        let start = ymd(dates[0]);
        self.res()
            .common
            .repos
            .training_plans
            .save_draft_bundle(&SaveDraftParams {
                owner: DraftOwner {
                    tenant_id: &tenant,
                    user_id: &user,
                    coach_user_id: &coach,
                },
                author: PlanAuthor::none(),
                goal_fact_id: None,
                outline: None,
                weeks: &[PlanWeekInput {
                    week_start: &start,
                    focus: "build the base",
                    days: &days,
                    adjustment_reason: "",
                    phase_index: Some(0),
                }],
                transport_policy: TransportPolicy::AnyTransport,
            })
            .await
            .unwrap();
    }

    /// `athlete` answers today's check-in with `kind`.
    async fn checks_in(&self, athlete: &Person, kind: CheckInAnswerKind) {
        let answer = CheckInAnswer::try_new(kind, None).unwrap();
        self.res()
            .common
            .repos
            .check_in_answers
            .insert_answer(&NewCheckInAnswer {
                tenant_id: athlete.tenant,
                user_id: athlete.id,
                date: today(),
                answer: &answer,
                at: Timestamp::now(),
            })
            .await
            .unwrap()
            .expect("bug: today's first answer was not stored");
    }

    /// `athlete` reports pain or illness today and the coach is told at `at`.
    async fn reports_pain(&self, athlete: &Person, at: Timestamp) {
        let answer = CheckInAnswer::try_new(CheckInAnswerKind::PainOrIll, None).unwrap();
        let repo = &self.res().common.repos.check_in_answers;
        let stored = repo
            .insert_answer(&NewCheckInAnswer {
                tenant_id: athlete.tenant,
                user_id: athlete.id,
                date: today(),
                answer: &answer,
                at,
            })
            .await
            .unwrap()
            .expect("bug: today's first answer was not stored");
        assert!(
            repo.mark_coach_alerted(athlete.tenant, athlete.id, stored.id, at)
                .await
                .unwrap(),
            "bug: the coach's alert was not stamped"
        );
    }

    /// The kinds of the changes this desk's coach made to `athlete`'s plan,
    /// newest first, with the dates each named.
    async fn history(&self, athlete: &Person) -> Vec<(PlanChangeKind, Vec<CivilDate>)> {
        self.res()
            .common
            .repos
            .plan_change_events
            .list_plan_changes(&PlanChangeQuery {
                tenant: athlete.tenant,
                athlete: athlete.id,
                coach: self.coach.id,
                before: None,
                limit: 20,
            })
            .await
            .unwrap()
            .into_iter()
            .map(|event| (event.kind, event.dates))
            .collect()
    }

    /// The workouts `athlete`'s live plan holds on `date`.
    async fn live_on(&self, athlete: &Person, date: CivilDate) -> Vec<String> {
        let repos = &self.res().common.repos;
        let (tenant, user) = (athlete.tenant.to_string(), athlete.id.to_string());
        let plan = repos
            .training_plans
            .get_active_plan(&tenant, &user)
            .await
            .unwrap()
            .expect("bug: the athlete has no live plan");
        let key = ymd(date);
        repos
            .training_plans
            .list_plan_weeks(&tenant, &user, &plan.id, false)
            .await
            .unwrap()
            .into_iter()
            .flat_map(|week| week.days)
            .filter(|day| day.date == key)
            .map(|day| day.workout)
            .collect()
    }

    async fn digest(&self) -> Value {
        let (status, body) = get(&self.router(), "/api/coach/brief/digest", &self.coach.auth).await;
        assert_eq!(
            status, 200,
            "bug: the coach could not read their digest: {body:#}"
        );
        body
    }

    async fn decide(&self, auth: &str, athlete: &Person, decision: &str) -> (u16, Value) {
        post(
            &self.router(),
            "/api/coach/brief/decisions",
            auth,
            &json!({ "athlete_user_id": athlete.id, "decision": decision }),
        )
        .await
    }
}

fn decision_for<'v>(digest: &'v Value, athlete: &Person) -> Option<&'v Value> {
    digest["decisions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["athlete_user_id"] == athlete.id.to_string())
}

#[tokio::test]
async fn the_digest_names_who_checked_in_and_each_proposal_with_its_labels() {
    let d = desk("reads").await;
    let lea = d.athlete("Lea", true).await;
    let tom = d.athlete("Tom", true).await;
    d.athlete("Hugo", false).await;
    d.checks_in(&lea, CheckInAnswerKind::Fatigue).await;
    d.proposal(&lea, -1, &[0, 2]).await;

    let digest = d.digest().await;
    let check_ins = &digest["check_ins"];
    assert_eq!(
        (
            &check_ins["sharing"],
            &check_ins["answered"],
            &check_ins["plan_ok"]
        ),
        (&json!(2), &json!(1), &json!(0)),
        "bug: the tally counted an athlete who does not share, or missed one: {digest:#}"
    );
    assert_eq!(
        check_ins["waiting"],
        json!([{ "athlete_user_id": tom.id, "name": "Tom" }]),
        "bug: who has not answered yet is not named: {digest:#}"
    );
    assert_eq!(
        digest["pending"], 1,
        "bug: the push count is not the proposals waiting: {digest:#}"
    );

    let lea_call = decision_for(&digest, &lea).expect("bug: Lea's proposal is not in the digest");
    assert_eq!(
        lea_call["dates"],
        json!([
            { "date": ymd(day_at(0)), "today": true, "planned": PLANNED, "proposed": PROPOSED },
            { "date": ymd(day_at(2)), "today": false, "planned": PLANNED, "proposed": PROPOSED },
        ]),
        "bug: yesterday's or an unchanged date was listed, or today's was missed: {digest:#}"
    );
    assert_eq!(
        lea_call["validate_label"],
        format!("Valider {PROPOSED}"),
        "bug: Valider does not name what is proposed"
    );
    assert_eq!(
        lea_call["keep_label"],
        format!("Garder {PLANNED}"),
        "bug: Garder does not name what was planned"
    );
    assert_eq!(
        lea_call["check_in"], "fatigue",
        "bug: the proposal does not carry the day's answer"
    );
    assert_eq!(
        lea_call["evidence"], "Tired: ease off a little",
        "bug: the evidence line is not the athlete's answer in the coach's words"
    );
    assert!(
        lea_call["decide_by"].is_string(),
        "bug: a proposal for today carries no 15 h deadline: {lea_call:#}"
    );
}

#[tokio::test]
async fn the_digest_says_what_an_alerted_athlete_reported_and_when() {
    let d = desk("alerted").await;
    let ines = d.athlete("Ines", true).await;
    let lea = d.athlete("Lea", true).await;
    d.checks_in(&lea, CheckInAnswerKind::Fatigue).await;
    let at = Timestamp::now();
    d.reports_pain(&ines, at).await;

    let digest = d.digest().await;
    let alerted = digest["check_ins"]["alerted"].as_array().unwrap();
    assert_eq!(
        alerted.len(),
        1,
        "bug: only the athlete who told the coach at once is alerted: {digest:#}"
    );
    let entry = &alerted[0];
    assert_eq!(
        entry["athlete_user_id"],
        ines.id.to_string(),
        "bug: the alerted athlete is not named by id: {entry:#}"
    );
    assert_eq!(
        entry["name"], "Ines",
        "bug: the alerted athlete lost their name"
    );
    assert_eq!(
        entry["report"], "Pain or ill",
        "bug: the alert does not carry the answer in the coach's words"
    );
    let told: Timestamp = serde_json::from_value(entry["alerted_at"].clone())
        .expect("bug: alerted_at is not a timestamp");
    assert_eq!(
        told.epoch_millis(),
        at.epoch_millis(),
        "bug: the alert does not carry when the coach was told: {entry:#}"
    );
}

#[tokio::test]
async fn garder_keeps_the_coachs_plan_on_every_proposed_date_and_records_each() {
    let d = desk("keep").await;
    let lea = d.athlete("Lea", true).await;
    d.proposal(&lea, 0, &[0, 1]).await;

    let (status, body) = d.decide(&d.coach.auth, &lea, "keep").await;
    assert_eq!(status, 200, "bug: Garder was refused: {body:#}");
    assert_eq!(
        body["decision"], "keep",
        "bug: the answer names another decision"
    );
    assert_eq!(
        body["dates"],
        json!([ymd(day_at(0)), ymd(day_at(1))]),
        "bug: Garder did not name every proposed date"
    );
    assert!(
        decision_for(&body["digest"], &lea).is_none(),
        "bug: the proposal still waits after Garder: {body:#}"
    );
    assert_eq!(
        d.live_on(&lea, day_at(0)).await,
        [PLANNED],
        "bug: Garder changed the athlete's plan"
    );
    let history = d.history(&lea).await;
    let mut reverted: Vec<CivilDate> = history
        .iter()
        .filter(|(kind, _)| *kind == PlanChangeKind::DateRevert)
        .flat_map(|(_, dates)| dates.iter().copied())
        .collect();
    reverted.sort_unstable();
    assert_eq!(
        reverted,
        [day_at(0), day_at(1)],
        "bug: each kept date is not recorded as the coach's refusal: {history:?}"
    );

    let (status, body) = d.decide(&d.coach.auth, &lea, "keep").await;
    assert_eq!(
        (status, &body["details"]["reason"]),
        (404, &json!("nothing_pending")),
        "bug: a decided proposal can be decided again: {body:#}"
    );
}

/// A decision tapped on the digest's lock-screen push names the version of
/// the proposal it offered: a version the coach saved over since is refused
/// `proposal_changed` and nothing is decided; the version waiting is decided
/// (carnet#1857).
#[tokio::test]
async fn a_decision_naming_a_proposal_saved_over_since_is_refused() {
    let d = desk("stamp").await;
    let lea = d.athlete("Lea", true).await;
    d.proposal(&lea, 0, &[0]).await;
    let target = CoachDraftTarget::new(lea.tenant, lea.id, d.coach.id);
    let view = coach_plan_view(&d.res().common.repos, &target)
        .await
        .unwrap();
    let state = view.draft.expect("the coach drafted a proposal").state;
    let stamp = format!("{}:{}", state.draft_id, state.updated_at.epoch_millis());

    let (status, body) = post(
        &d.router(),
        "/api/coach/brief/decisions",
        &d.coach.auth,
        &json!({ "athlete_user_id": lea.id, "decision": "keep", "proposal": format!("{}:1", state.draft_id) }),
    )
    .await;
    assert_eq!(
        (status, &body["details"]["reason"]),
        (409, &json!("proposal_changed")),
        "bug: a decision on an older proposal was taken: {body:#}"
    );
    assert!(
        decision_for(&d.digest().await, &lea).is_some(),
        "bug: a refused decision cleared the proposal"
    );
    assert_eq!(
        d.live_on(&lea, day_at(0)).await,
        [PLANNED],
        "bug: a refused decision changed the athlete's plan"
    );

    let (status, body) = post(
        &d.router(),
        "/api/coach/brief/decisions",
        &d.coach.auth,
        &json!({ "athlete_user_id": lea.id, "decision": "keep", "proposal": stamp }),
    )
    .await;
    assert_eq!(
        status, 200,
        "bug: the proposal waiting was refused: {body:#}"
    );
    assert!(
        decision_for(&body["digest"], &lea).is_none(),
        "bug: the decided proposal still waits: {body:#}"
    );
}

#[tokio::test]
async fn valider_puts_the_proposal_on_the_athletes_plan() {
    let d = desk("validate").await;
    let lea = d.athlete("Lea", true).await;
    d.proposal(&lea, 0, &[0]).await;

    let (status, body) = d.decide(&d.coach.auth, &lea, "validate").await;
    assert_eq!(status, 200, "bug: Valider was refused: {body:#}");
    assert_eq!(
        body["decision"], "validate",
        "bug: the answer names another decision"
    );
    assert_eq!(
        body["dates"],
        json!([ymd(day_at(0))]),
        "bug: Valider did not name the proposed date"
    );
    assert!(
        body["calendar_push"].is_object(),
        "bug: Valider does not say what reached the athlete's calendar: {body:#}"
    );
    assert_eq!(
        d.live_on(&lea, day_at(0)).await,
        [PROPOSED],
        "bug: Valider did not put the proposal on the athlete's plan"
    );
    assert_eq!(
        d.live_on(&lea, day_at(1)).await,
        [PLANNED],
        "bug: Valider changed a date the proposal did not name"
    );
    assert!(
        d.history(&lea)
            .await
            .iter()
            .any(|(kind, dates)| *kind == PlanChangeKind::Publish && dates == &[day_at(0)]),
        "bug: Valider is not in the plan's history as a publish of the proposed date"
    );
    assert!(
        decision_for(&body["digest"], &lea).is_none(),
        "bug: the proposal still waits after Valider: {body:#}"
    );
}

#[tokio::test]
async fn another_coach_neither_reads_nor_decides_a_proposal_they_do_not_coach() {
    let d = desk("mine").await;
    let lea = d.athlete("Lea", true).await;
    d.proposal(&lea, 0, &[0]).await;
    // A coach of another group, in their own tenant, on the same server.
    let stranger = coach(d.res(), "stranger@mine.test", "Sam Stranger").await;
    let agent = group_agent(d.res(), &stranger).await;
    coached_group(d.res(), stranger.tenant, stranger.id, &agent, "Theirs").await;

    let (status, body) = get(&d.router(), "/api/coach/brief/digest", &stranger.auth).await;
    assert_eq!(
        status, 200,
        "bug: a coach with an empty group could not read their digest: {body:#}"
    );
    assert!(
        decision_for(&body, &lea).is_none() && body["check_ins"]["sharing"] == 0,
        "bug: a coach read another coach's athlete: {body:#}"
    );
    let (status, body) = d.decide(&stranger.auth, &lea, "validate").await;
    assert_eq!(
        (status, &body["details"]["reason"]),
        (403, &json!("not_coached")),
        "bug: a coach decided an athlete they do not coach: {body:#}"
    );
    let (status, _) = d.decide(&lea.auth, &lea, "keep").await;
    assert_eq!(
        status, 403,
        "bug: an athlete decided their own coach's proposal"
    );
    assert_eq!(
        d.live_on(&lea, day_at(0)).await,
        [PLANNED],
        "bug: a refused decision changed the athlete's plan"
    );
    assert!(
        decision_for(&d.digest().await, &lea).is_some(),
        "bug: a refused decision cleared the proposal"
    );
}

#[tokio::test]
async fn silence_keeps_the_coachs_plan_on_a_date_past_its_hour_and_says_so_in_the_history() {
    let d = desk("silence").await;
    let lea = d.athlete("Lea", true).await;
    d.proposal(&lea, -1, &[-1, 1]).await;

    // The hourly sweep runs on the engine's own clock: yesterday is past its
    // decision hour whatever the hour now.
    let now = Timestamp::now();
    d.fx.run(now, now).await;

    assert_eq!(
        d.history(&lea).await,
        vec![(PlanChangeKind::KeptAtDefault, vec![day_at(-1)])],
        "bug: silence did not keep the coach's plan on yesterday, or touched another date"
    );
    let digest = d.digest().await;
    let lea_call = decision_for(&digest, &lea).expect("bug: tomorrow's proposal stopped waiting");
    assert_eq!(
        lea_call["dates"][0]["date"],
        ymd(day_at(1)),
        "bug: a date still ahead was decided by silence: {lea_call:#}"
    );
    assert_eq!(
        d.live_on(&lea, day_at(-1)).await,
        [PLANNED],
        "bug: silence changed the athlete's plan"
    );
}

#[tokio::test]
async fn the_brief_posts_for_a_proposal_alone_and_carries_it_word_for_word() {
    let d = desk("brief").await;
    let lea = d.athlete("Lea", true).await;
    // Proposed tomorrow and the day after: still waiting whenever the brief's
    // next slot falls, today or tomorrow morning.
    d.proposal(&lea, 0, &[1, 2]).await;

    let now = Timestamp::now();
    let mut outcomes = routine_outcomes(d.fx.run(now, now).await);
    if outcomes.is_empty() {
        let fire = d
            .res()
            .common
            .repos
            .routines
            .builtin_routine(d.coach.tenant, d.coach.id, RoutineKind::MorningBrief)
            .await
            .unwrap()
            .expect("bug: the engine gave the coach no brief")
            .next_fire
            .expect("bug: the brief has no next firing");
        outcomes = routine_outcomes(d.fx.run_to(fire).await);
    }
    assert!(
        outcomes.iter().any(|o| matches!(o, WakeOutcome::Posted(_))),
        "bug: a proposal waiting on the coach did not make the brief post: {outcomes:?}"
    );
    let asked = asked_for(&d.fx, d.coach.id);
    let brief = asked.last().expect("bug: no brief turn ran");
    assert!(
        brief.prompt.contains("Lea") && brief.prompt.contains("proposal_waiting_on_you"),
        "bug: the proposal never reached the brief's prompt: {}",
        brief.prompt
    );
    let appendix = brief
        .appendix
        .as_deref()
        .expect("bug: the brief carried no appendix");
    assert!(
        appendix.contains("Waiting for your call:")
            && appendix.contains(&format!(
                "- Lea, {}: {PROPOSED} instead of {PLANNED}",
                ymd(day_at(2))
            )),
        "bug: the proposal is not appended word for word: {appendix}"
    );
}

/// The outcomes of the routine wakes `delivered` (the harness leaves the
/// system jobs out).
fn routine_outcomes(delivered: Vec<(Wake, WakeOutcome)>) -> Vec<WakeOutcome> {
    delivered.into_iter().map(|(_, outcome)| outcome).collect()
}

/// What the athlete is told of a decision: compiled only where notifications
/// are (carnet#1858's notices, called from the digest's decisions).
#[cfg(feature = "client-notifications")]
mod notices {
    use std::time::Duration;

    use pierre_database::repositories::{GroupRoomClaim, NewConversation};
    use pierre_notifications::events::NotificationEvent;
    use pierre_notifications::models::Notification;
    use pierre_notifications::TenantId as NoticeTenantId;
    use tokio::time;

    use super::*;

    /// What a publish of the coach's own button tells the athlete.
    const PUBLISHED: &str = "coach_plan_published";

    impl Desk {
        /// The athlete's copy of the group's chat: the thread a notice about
        /// their proposal opens.
        async fn room_of(&self, athlete: &Person) -> String {
            let (user, group) = (athlete.id.to_string(), self.group.to_string());
            let claim = self
                .res()
                .common
                .repos
                .chat
                .open_group_conversation(
                    &NewConversation {
                        id: None,
                        user_id: &user,
                        tenant_id: athlete.tenant,
                        title: "Squad",
                        model: "gemini-2.0-flash",
                        agent_id: None,
                        group_id: Some(&group),
                        plan_thread: false,
                    },
                    None,
                )
                .await
                .unwrap();
            match claim {
                GroupRoomClaim::Opened(room) | GroupRoomClaim::Held(room) => room.id,
                GroupRoomClaim::AtCap { .. } => panic!("bug: an uncapped room open hit a cap"),
            }
        }

        /// `athlete`'s notifications of `kinds`, once at least `expected`
        /// landed or the dispatches had their time, then a beat more so a
        /// second one would show.
        async fn told(
            &self,
            athlete: &Person,
            kinds: &[&str],
            expected: usize,
        ) -> Vec<Notification> {
            let service = self
                .res()
                .common
                .notification_service
                .as_ref()
                .expect("bug: the test server booted without its notification service");
            let read = || async move {
                let (rows, _, _) = service
                    .list_notifications(
                        athlete.id,
                        NoticeTenantId(athlete.tenant.as_uuid()),
                        50,
                        0,
                        None,
                        false,
                    )
                    .await
                    .unwrap();
                rows.into_iter()
                    .filter(|row| kinds.contains(&row.notification_type.as_str()))
                    .collect::<Vec<Notification>>()
            };
            for _ in 0..40 {
                if read().await.len() >= expected {
                    break;
                }
                time::sleep(Duration::from_millis(50)).await;
            }
            time::sleep(Duration::from_millis(200)).await;
            read().await
        }
    }

    /// « Valider » tells the athlete once, in their room's thread, that the
    /// proposal was approved — in place of the publish's own notice.
    #[tokio::test]
    async fn valider_tells_the_athlete_once_in_their_room() {
        let d = desk("approved").await;
        let lea = d.athlete("Lea", true).await;
        let room = d.room_of(&lea).await;
        d.proposal(&lea, 0, &[0]).await;

        let (status, body) = d.decide(&d.coach.auth, &lea, "validate").await;
        assert_eq!(status, 200, "bug: Valider was refused: {body:#}");
        assert_eq!(
            body["athlete_notified"], true,
            "bug: Valider does not say the athlete was told: {body:#}"
        );
        let approved = NotificationEvent::PlanProposalApproved.wire();
        let rows = d.told(&lea, &[approved, PUBLISHED], 1).await;
        let kinds: Vec<&str> = rows
            .iter()
            .map(|row| row.notification_type.as_str())
            .collect();
        assert_eq!(
            kinds,
            [approved],
            "bug: the athlete was not told once, as an approval: {rows:?}"
        );
        assert_eq!(
            rows[0].data.as_ref().map(|data| data["id"].clone()),
            Some(json!(room)),
            "bug: the approval does not open the athlete's room thread: {rows:?}"
        );
    }

    /// An athlete with no copy of the room's chat has no thread to open: the
    /// publish's own notice tells them, once.
    #[tokio::test]
    async fn valider_without_a_room_thread_is_told_by_the_publish() {
        let d = desk("roomless").await;
        let lea = d.athlete("Lea", true).await;
        d.proposal(&lea, 0, &[0]).await;

        let (status, body) = d.decide(&d.coach.auth, &lea, "validate").await;
        assert_eq!(status, 200, "bug: Valider was refused: {body:#}");
        let approved = NotificationEvent::PlanProposalApproved.wire();
        let rows = d.told(&lea, &[approved, PUBLISHED], 1).await;
        let kinds: Vec<&str> = rows
            .iter()
            .map(|row| row.notification_type.as_str())
            .collect();
        assert_eq!(
            kinds,
            [PUBLISHED],
            "bug: an athlete with no room thread was not told once by the publish: {rows:?}"
        );
    }

    /// Silence past the decision hour tells the athlete once that the plan
    /// stays, however often the sweep runs.
    #[tokio::test]
    async fn silence_tells_the_athlete_once_that_the_plan_stays() {
        let d = desk("silent").await;
        let lea = d.athlete("Lea", true).await;
        let room = d.room_of(&lea).await;
        d.proposal(&lea, -1, &[-1, 1]).await;

        // The sweep runs every hour: the next hour's run finds the date
        // already kept and its notice already told.
        let now = Timestamp::now();
        d.fx.run(now, now).await;
        let next_hour = now + Elapsed::hours(1);
        d.fx.run(next_hour, next_hour).await;

        let silent = NotificationEvent::PlanProposalCoachSilent.wire();
        let rows = d.told(&lea, &[silent], 1).await;
        assert_eq!(
            rows.len(),
            1,
            "bug: the athlete was not told once that the coach's plan stays: {rows:?}"
        );
        assert_eq!(
            rows[0].data.as_ref().map(|data| data["id"].clone()),
            Some(json!(room)),
            "bug: the silence notice does not open the athlete's room thread: {rows:?}"
        );
        assert_eq!(
            d.history(&lea).await,
            vec![(PlanChangeKind::KeptAtDefault, vec![day_at(-1)])],
            "bug: a second sweep kept a date again"
        );
    }
}
