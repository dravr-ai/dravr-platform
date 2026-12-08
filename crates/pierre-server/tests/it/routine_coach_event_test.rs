// ABOUTME: A routine a human coach built about an athlete or their roster, fired on the engine by an athlete's activity
// ABOUTME: Pins that an activity the coach may not see leaves nothing, the once-a-day rule, the gates, tenants and the cap

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! carnet#1906: an athlete's activity fires what their coach asked for.
//!
//! Routines are created the way a confirmed card creates them, through
//! `user_routines::create`, then a landing is run on the engine at the
//! instant the test chooses. The post is the recording fake: what a real
//! turn may read in the coach's thread about an athlete is the tool layer's
//! rule, pinned beside it.
//!
//! What matters most here is what is *not* left behind. An athlete who does
//! not share, one who left the group, a session from a service whose AI use
//! they withheld (relayed or not) and one that is not in the cache each leave
//! the coach no run, no claim, no thread, no read on the athlete's record and
//! no event: a run stamped with the landing's time would tell the coach that
//! the athlete just trained.
#![cfg(feature = "client-messaging")]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use std::sync::Arc;

use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_chat_pipeline::hooks::ToolOffer;
use pierre_contremaitre::messaging_strings::KEY_PLATFORM_POST_ROUTINE_ATHLETE_EVENT_PROMPT;
use pierre_core::models::{
    Activity, ActivityBuilder, ActivityFilter, AddMessageParams, ConversationSubject, CustomDraft,
    PostPurpose, Routine, RunOutcome, SportFamily, SportType, SUPPORTED_LOCALES,
};
use pierre_core::transport::TransportPolicy;
use pierre_database::backends::factory::DatabaseBackend;
use pierre_database::repositories::NewSubjectConversation;
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_mcp_server::services::activity_landed_post::Landed;
use pierre_mcp_server::services::platform_post::PostAccess;
use pierre_mcp_server::services::routine_engine::{LandingReport, ATHLETE_DAILY_CAP};
use pierre_services::live_activities::LandedSession;
use pierre_services::user_routines::{self, About, Owner, RoutineScheduler, Written};
use uuid::Uuid;

use crate::check_in_post_test::{asked_for, fixture, Fixture};
use crate::helpers::coach_roster_fixtures::{
    coach, coached_group, group_agent, join_at, person, seed_activities, Person,
};
use crate::helpers::notify_capture::{capture_notify, CapturedEvents};
use crate::recording_post::{Asked, RecordingPost};

const AFTER_A_RIDE: &str = "Tell me how the ride went against what was planned.";

/// The wrapper a coach's routine runs inside when an activity fired it.
const WRAPPER: &str = "EVENT about {1}, {3} started {2}: «{0}»";

/// A coach with one group, on the engine's fixture.
struct Desk {
    fx: Fixture,
    coach: Person,
    group: Uuid,
}

async fn desk_with(tag: &str, post: RecordingPost) -> Desk {
    let fx = fixture(post).await;
    for locale in SUPPORTED_LOCALES {
        fx.resources.mcp.messaging_strings_registry.update(
            KEY_PLATFORM_POST_ROUTINE_ATHLETE_EVENT_PROMPT,
            locale,
            WRAPPER.to_owned(),
            String::new(),
        );
    }
    let res = &fx.resources;
    let coach = coach(res, &format!("casey@{tag}.test"), "Casey Coach").await;
    let agent = group_agent(res, &coach).await;
    let group = coached_group(res, coach.tenant, coach.id, &agent, "Squad").await;
    Desk { fx, coach, group }
}

async fn desk(tag: &str) -> Desk {
    desk_with(tag, RecordingPost::posting(true)).await
}

/// Today at noon UTC, the clock of a coach with no zone on file.
fn noon_today() -> Timestamp {
    Timestamp::now()
        .utc_date()
        .and_hms(12, 0, 0)
        .expect("noon is a time")
        .and_utc()
        .unwrap()
}

/// A two-hour ride `id` from `provider`, started an hour before `now`.
fn ride_from(provider: &str, id: &str, now: Timestamp) -> Activity {
    ActivityBuilder::new(
        id.to_owned(),
        format!("ride {id}"),
        SportType::Ride,
        now - Elapsed::hours(1),
        7_200,
        provider.to_owned(),
    )
    .build()
}

/// The landing of `activity`, in a store that already held data, found an
/// hour after it started: the clock its rides are built on.
fn landing_of(activity: &Activity) -> LandedSession {
    LandedSession {
        provider: activity.provider().to_owned(),
        activity_id: activity.id().to_owned(),
        start: activity.start_date(),
        sport: SportType::Ride,
        moving: Elapsed::hours(2),
        first_in_store: false,
        found: activity.start_date() + Elapsed::hours(1),
    }
}

impl Desk {
    fn res(&self) -> &Arc<ServerContext> {
        &self.fx.resources
    }

    /// An athlete on the coach's roster, in a tenant of their own, sharing
    /// or not.
    async fn athlete(&self, name: &str, shares: bool) -> Person {
        self.athlete_of(&self.coach, self.group, name, shares).await
    }

    /// An athlete in `group`, one `coach` coaches.
    async fn athlete_of(&self, coach: &Person, group: Uuid, name: &str, shares: bool) -> Person {
        let email = format!(
            "{}@{}.test",
            name.to_lowercase().replace(' ', "-"),
            coach.id.simple()
        );
        let athlete = person(self.res(), &email, name).await;
        assert_ne!(
            athlete.tenant, coach.tenant,
            "test setup bug: the athlete lives in the coach's tenant"
        );
        // Filed under the group's tenant, as every join path files it.
        join_at(
            self.res(),
            group,
            athlete.id,
            coach.tenant,
            shares,
            Timestamp::now() - Elapsed::days(30),
        )
        .await;
        athlete
    }

    /// Confirm a routine for `coach` that runs after every ride of the
    /// athletes `about` names, as its card does.
    async fn routine_of(&self, coach: &Person, about: About) -> Routine {
        let repos = &self.res().common.repos;
        let filter = ActivityFilter::try_new(Some(SportFamily::Cycling), None)
            .expect("test setup bug: a filter on rides was refused");
        let draft = CustomDraft::try_after_activity(
            filter,
            AFTER_A_RIDE,
            Some("After a ride"),
            about.scope(),
            false,
        )
        .expect("bug: a routine about an athlete that follows an activity was refused");
        let owner = Owner::resolve(repos, coach.id, coach.tenant).await.unwrap();
        let scheduler: &dyn RoutineScheduler = &self.fx.engine;
        match user_routines::create(
            repos,
            Some(scheduler),
            owner,
            &draft,
            about,
            Timestamp::now(),
        )
        .await
        .unwrap()
        {
            Written::Done(routine) => *routine,
            other => panic!("bug: the coach's event routine was not created: {other:?}"),
        }
    }

    async fn routine(&self, about: About) -> Routine {
        self.routine_of(&self.coach, about).await
    }

    /// Cache `activity` for `athlete` and run its landing at `now`.
    async fn lands(&self, athlete: &Person, activity: Activity, now: Timestamp) -> LandingReport {
        let session = landing_of(&activity);
        let provider = activity.provider().to_owned();
        seed_activities(self.res(), athlete, &provider, &[activity]).await;
        self.lands_session(athlete, session, now).await
    }

    /// Run the landing of `session` at `now` as the server runs one: the
    /// athlete's side, whose report is returned, then the coaches' step.
    async fn lands_session(
        &self,
        athlete: &Person,
        session: LandedSession,
        now: Timestamp,
    ) -> LandingReport {
        let engine = &self.fx.engine;
        let report = engine
            .land(athlete.id, athlete.tenant, session.clone(), now)
            .await;
        engine
            .land_for_coaches(athlete.id, athlete.tenant, session, now)
            .await;
        report
    }

    /// A Strava ride `id` of `athlete`'s lands at `now`.
    async fn rides(&self, athlete: &Person, id: &str, now: Timestamp) -> LandingReport {
        self.lands(athlete, ride_from("strava", id, now), now).await
    }

    /// The turns asked for the coach.
    fn turns(&self) -> Vec<Asked> {
        asked_for(&self.fx, self.coach.id)
    }

    async fn count(&self, sql: &'static str, id: &str) -> i64 {
        match self.res().agent.database.backend() {
            DatabaseBackend::SQLite(db) => sqlx::query_scalar(sql)
                .bind(id)
                .fetch_one(db.pool())
                .await
                .unwrap(),
            #[cfg(feature = "postgresql")]
            DatabaseBackend::PostgreSQL(db) => sqlx::query_scalar(sql)
                .bind(id)
                .fetch_one(db.pool())
                .await
                .unwrap(),
        }
    }

    /// How many runs `routine` has on record.
    async fn runs(&self, routine: &Routine) -> i64 {
        const SQL: &str = "SELECT COUNT(*) FROM routine_runs WHERE CAST(routine_id AS TEXT) = $1";
        self.count(SQL, &routine.id.to_string()).await
    }

    /// How many claims `who` holds, of any purpose, posted or not.
    async fn claims(&self, who: &Person) -> i64 {
        const SQL: &str =
            "SELECT COUNT(*) FROM platform_post_claims WHERE CAST(user_id AS TEXT) = $1";
        self.count(SQL, &who.id.to_string()).await
    }

    /// The outcome of `routine`'s latest run.
    async fn last_outcome(&self, routine: &Routine) -> Option<RunOutcome> {
        self.res()
            .common
            .repos
            .routine_runs
            .last_run(routine.tenant_id, routine.id)
            .await
            .unwrap()
            .map(|run| run.outcome)
    }

    /// How many reads a routine left on `athlete`'s who-read-my-data record.
    async fn routine_reads(&self, athlete: &Person) -> usize {
        self.res()
            .common
            .repos
            .coach_data_reads
            .list_coach_reads(athlete.tenant, athlete.id, self.group, 50)
            .await
            .unwrap()
            .into_iter()
            .filter(|read| read.tool == "routine")
            .count()
    }

    /// The coach's thread about `athlete`, if they have one.
    async fn thread_about(&self, athlete: &Person) -> Option<String> {
        self.res()
            .common
            .repos
            .chat
            .subject_conversation(&self.coach.id.to_string(), self.coach.tenant, athlete.id)
            .await
            .unwrap()
            .map(|thread| thread.id)
    }

    /// Open the coach's thread about `athlete`, as their own route does.
    async fn open_thread(&self, athlete: &Person) -> String {
        let repos = &self.res().common.repos;
        let group = repos
            .groups
            .get_group(&self.group.to_string(), self.coach.tenant)
            .await
            .unwrap()
            .expect("test setup bug: the group is gone");
        repos
            .chat
            .open_subject_conversation(&NewSubjectConversation {
                user_id: &self.coach.id.to_string(),
                tenant_id: self.coach.tenant,
                title: "Alex Tremblay",
                model: "mock-model",
                agent_id: &group.agent_id,
                subject: ConversationSubject {
                    athlete_user_id: athlete.id,
                    group_id: self.group,
                },
            })
            .await
            .unwrap()
            .conversation
            .id
    }

    /// The coach writes in `conversation` now.
    async fn coach_writes(&self, conversation: &str) {
        let user = self.coach.id.to_string();
        self.res()
            .common
            .repos
            .chat
            .add_message(&AddMessageParams {
                tenant_id: self.coach.tenant,
                conversation_id: conversation,
                user_id: &user,
                role: "user",
                content: "How is Alex doing?",
                token_count: None,
                finish_reason: None,
                prompt_tokens: None,
                model: None,
                content_blocks: None,
                transport_policy: TransportPolicy::AnyTransport,
                channel_type: None,
                about_user_id: None,
                turn_attempted_write: None,
                answered_by: None,
                ai_consent_sources: &[],
            })
            .await
            .unwrap();
    }

    /// `posts` unprompted posts already landed for the coach at `at`, under
    /// subjects of their own.
    async fn already_posted(&self, posts: u32, at: Timestamp) {
        let claims = &self.res().common.repos.platform_post_claims;
        let (tenant, coach) = (self.coach.tenant, self.coach.id);
        let purpose = PostPurpose::Routine.as_str();
        for post in 0..posts {
            let subject = format!("earlier:{post}");
            let at = at + Elapsed::minutes(i64::from(post));
            let lease = claims
                .claim_platform_post_once(tenant, coach, purpose, &subject, at, at)
                .await
                .unwrap()
                .expect("test setup bug: a fresh claim was refused");
            claims
                .mark_platform_post_posted(tenant, coach, purpose, &subject, &lease, at)
                .await
                .unwrap();
        }
    }

    /// Assert the landing left the coach nothing about `athlete`: no turn,
    /// no run of `routine`, no claim, no thread, no read on the athlete's
    /// record and no routine event.
    async fn assert_no_trace(
        &self,
        routine: &Routine,
        athlete: &Person,
        events: &CapturedEvents,
        case: &str,
    ) {
        assert!(
            self.turns().is_empty(),
            "bug: a turn ran for the coach though {case}"
        );
        assert_eq!(
            self.runs(routine).await,
            0,
            "bug: a run was recorded though {case}: its time tells the coach the athlete trained"
        );
        assert_eq!(
            self.claims(&self.coach).await,
            0,
            "bug: a claim was left under the coach though {case}"
        );
        assert_eq!(
            self.thread_about(athlete).await,
            None,
            "bug: a thread about the athlete was opened for the coach though {case}"
        );
        assert_eq!(
            self.routine_reads(athlete).await,
            0,
            "bug: a read went on the athlete's record though {case}"
        );
        let told: Vec<String> = events
            .events()
            .into_iter()
            .filter(|event| event.fields.get("user_id") == Some(&self.coach.id.to_string()))
            .map(|event| event.event)
            .collect();
        assert!(
            told.is_empty(),
            "bug: events name the coach though {case}: {told:?}"
        );
    }
}

/// A ride of the athlete a routine is about runs it once, for the coach, in
/// the coach's tenant and thread about that athlete, read-only, and the
/// prompt names the workout by start and sport alone.
#[tokio::test]
async fn an_athletes_ride_fires_the_coachs_routine_about_them_in_the_coachs_tenant() {
    let d = desk("fires").await;
    let alex = d.athlete("Alex Tremblay", true).await;
    let routine = d.routine(About::Athlete(alex.id)).await;
    assert_eq!(
        routine.tenant_id, d.coach.tenant,
        "test setup bug: the coach's routine lives outside their tenant"
    );
    let now = noon_today();

    let report = d.rides(&alex, "ride-77", now).await;

    let turns = d.turns();
    assert_eq!(
        turns.len(),
        1,
        "bug: one ride ran other than one turn: {turns:?}"
    );
    let turn = &turns[0];
    let thread = d
        .thread_about(&alex)
        .await
        .expect("bug: the post left the coach no thread about the athlete");
    assert_eq!(
        (
            turn.tenant_id,
            turn.conversation_id.as_str(),
            turn.access,
            turn.tools
        ),
        (
            d.coach.tenant,
            thread.as_str(),
            PostAccess::SuggestOnly,
            ToolOffer::Offered
        ),
        "bug: the routine did not run read-only in the coach's own thread about the athlete, \
         in the coach's tenant"
    );
    assert!(
        turn.prompt.starts_with("EVENT about Alex Tremblay, ")
            && turn.prompt.ends_with(&format!(": «{AFTER_A_RIDE}»")),
        "bug: the turn did not run the stored instruction about the athlete: {}",
        turn.prompt
    );
    for hidden in ["ride-77", "strava", "Strava"] {
        assert!(
            !turn.prompt.contains(hidden),
            "bug: the prompt names the workout's id or the service it came from ({hidden}): {}",
            turn.prompt
        );
    }
    assert_eq!(
        d.last_outcome(&routine).await,
        Some(RunOutcome::Posted),
        "bug: the firing is not on record as posted"
    );
    assert_eq!(
        d.routine_reads(&alex).await,
        1,
        "bug: the routine's read is not on the athlete's record"
    );
    assert!(
        report.routines.is_empty(),
        "bug: a coach's routine entered the athlete's landing report: {report:?}"
    );
    assert!(
        asked_for(&d.fx, alex.id).is_empty(),
        "bug: something was posted to the athlete about their coach's routine"
    );
}

/// The same ride landing again costs no second turn and no second run.
#[tokio::test]
async fn a_ride_that_lands_twice_costs_one_turn() {
    let d = desk("twice").await;
    let alex = d.athlete("Alex Tremblay", true).await;
    let routine = d.routine(About::Athlete(alex.id)).await;
    let now = noon_today();

    d.rides(&alex, "r1", now).await;
    d.rides(&alex, "r1", now + Elapsed::minutes(1)).await;

    assert_eq!(
        d.turns().len(),
        1,
        "bug: a ride that landed twice ran two turns"
    );
    assert_eq!(
        d.runs(&routine).await,
        1,
        "bug: a ride that landed twice left two runs"
    );
}

/// The landing reports the same thing to the athlete's side whether or not
/// a coach's routine fired: the reaction and the digest are the athlete's.
#[tokio::test]
async fn the_athletes_reaction_and_digest_are_unchanged() {
    let d = desk("unchanged").await;
    let alex = d.athlete("Alex Tremblay", true).await;
    let ben = d.athlete("Ben Bouchard", true).await;
    d.routine(About::Athlete(alex.id)).await;
    let now = noon_today();

    let with_routine = d.rides(&alex, "a1", now).await;
    let without = d.rides(&ben, "b1", now).await;

    assert_eq!(
        d.turns().len(),
        1,
        "test setup bug: the coach's routine about one athlete did not fire exactly once"
    );
    assert_eq!(
        (
            &with_routine.reaction,
            &with_routine.routines,
            &with_routine.routine_post,
            with_routine.sends_digest()
        ),
        (
            &without.reaction,
            &without.routines,
            &without.routine_post,
            without.sends_digest()
        ),
        "bug: a coach's routine changed what the athlete's landing reports"
    );
    assert_eq!(
        with_routine.reaction,
        Landed::Digest,
        "test setup bug: an athlete with no thread did not go to the digest"
    );
    assert!(
        with_routine.sends_digest(),
        "bug: a coach's post replaced the athlete's per-session digest"
    );
}

/// A coach's own ride fires none of their routines about athletes: not the
/// one about an athlete, not the one about the roster.
#[tokio::test]
async fn a_coachs_own_ride_fires_none_of_their_athlete_routines() {
    let d = desk("own-ride").await;
    let alex = d.athlete("Alex Tremblay", true).await;
    let about_alex = d.routine(About::Athlete(alex.id)).await;
    let about_roster = d.routine(About::Roster).await;
    let now = noon_today();

    let report = d.rides(&d.coach, "c1", now).await;

    assert!(
        report.routines.is_empty(),
        "bug: the coach's own ride fired a routine about their athletes: {report:?}"
    );
    assert!(
        d.turns().is_empty(),
        "bug: a turn ran for the coach's own ride"
    );
    for routine in [&about_alex, &about_roster] {
        assert_eq!(
            d.runs(routine).await,
            0,
            "bug: the coach's own ride left a run on a routine about athletes"
        );
    }
}

/// Another coach's routine is never fired by an athlete who is not theirs,
/// and a routine about one athlete is not fired by another's ride.
#[tokio::test]
async fn another_coachs_routine_and_another_athletes_routine_are_never_fired() {
    let d = desk("others").await;
    let res = d.res();
    let alex = d.athlete("Alex Tremblay", true).await;
    let ben = d.athlete("Ben Bouchard", true).await;
    let about_ben = d.routine(About::Athlete(ben.id)).await;
    let dana = coach(res, "dana@others-coach.test", "Dana Coach").await;
    let agent = group_agent(res, &dana).await;
    let danas = coached_group(res, dana.tenant, dana.id, &agent, "Other squad").await;
    d.athlete_of(&dana, danas, "Cleo Caron", true).await;
    let danas_roster = d.routine_of(&dana, About::Roster).await;
    let now = noon_today();

    d.rides(&alex, "a1", now).await;

    assert!(
        asked_for(&d.fx, dana.id).is_empty(),
        "bug: a ride fired the roster routine of a coach the athlete does not train with"
    );
    assert_eq!(
        d.runs(&danas_roster).await,
        0,
        "bug: another coach's routine has a run for this athlete's ride"
    );
    assert!(
        d.turns().is_empty(),
        "bug: a routine about one athlete was fired by another athlete's ride"
    );
    assert_eq!(
        d.runs(&about_ben).await,
        0,
        "bug: a routine about one athlete has a run for another athlete's ride"
    );
}

/// An athlete who does not share, and one who left the group, leave nothing.
#[tokio::test]
async fn a_ride_of_an_athlete_who_does_not_share_or_left_leaves_nothing() {
    let d = desk("unreadable").await;
    let quiet = d.athlete("Alex Tremblay", false).await;
    let gone = d.athlete("Ben Bouchard", true).await;
    let roster = d.routine(About::Roster).await;
    assert!(
        d.res()
            .common
            .repos
            .groups
            .remove_member(&d.group.to_string(), gone.id)
            .await
            .unwrap(),
        "test setup bug: the athlete who left was not a member to remove"
    );
    let now = noon_today();
    let (events, _guard) = capture_notify();

    d.rides(&quiet, "q1", now).await;
    d.assert_no_trace(&roster, &quiet, &events, "the athlete does not share")
        .await;
    d.rides(&gone, "g1", now).await;
    d.assert_no_trace(&roster, &gone, &events, "the athlete left the group")
        .await;
}

/// An athlete who stops sharing after the routine about them was built
/// leaves nothing either, and the routine stays as it was.
#[tokio::test]
async fn a_ride_after_the_athlete_stopped_sharing_leaves_nothing() {
    let d = desk("stopped").await;
    let alex = d.athlete("Alex Tremblay", true).await;
    let routine = d.routine(About::Athlete(alex.id)).await;
    assert!(
        d.res()
            .common
            .repos
            .groups
            .update_coach_sharing_consent(&d.group.to_string(), alex.id, false)
            .await
            .unwrap(),
        "test setup bug: the athlete's sharing was not on file to withdraw"
    );
    let (events, _guard) = capture_notify();

    d.rides(&alex, "a1", noon_today()).await;

    d.assert_no_trace(&routine, &alex, &events, "the athlete stopped sharing")
        .await;
}

/// A coach whose coach access was withdrawn after the routine was built is
/// left nothing by a ride of an athlete who still shares with them.
#[tokio::test]
async fn a_ride_after_the_coach_lost_coach_access_leaves_nothing() {
    let d = desk("no-access").await;
    let alex = d.athlete("Alex Tremblay", true).await;
    let routine = d.routine(About::Athlete(alex.id)).await;
    d.res()
        .common
        .repos
        .users
        .set_manages_roster(d.coach.id, false)
        .await
        .unwrap();
    let (events, _guard) = capture_notify();

    d.rides(&alex, "a1", noon_today()).await;

    d.assert_no_trace(
        &routine,
        &alex,
        &events,
        "the coach no longer holds coach access",
    )
    .await;
}

/// A session from a service whose AI use the athlete withheld, read from it
/// or relayed by another, and one that is not in the cache, leave nothing. A
/// Strava ride of the same athlete, whose terms keep it inside Dravr, fires.
#[tokio::test]
async fn a_withheld_relayed_or_missing_session_leaves_nothing_and_a_kept_one_fires() {
    let d = desk("withheld").await;
    let alex = d.athlete("Alex Tremblay", true).await;
    let routine = d.routine(About::Athlete(alex.id)).await;
    let now = noon_today();
    let (events, _guard) = capture_notify();

    // WHOOP's AI consent was never given: its sessions are withheld.
    d.lands(&alex, ride_from("whoop", "w1", now), now).await;
    d.assert_no_trace(
        &routine,
        &alex,
        &events,
        "the session is from a withheld service",
    )
    .await;

    let relayed = ActivityBuilder::new(
        "i1".to_owned(),
        "Relayed session".to_owned(),
        SportType::Ride,
        now - Elapsed::hours(1),
        7_200,
        "intervals_icu".to_owned(),
    )
    .source("WHOOP")
    .build();
    d.lands(&alex, relayed, now).await;
    d.assert_no_trace(
        &routine,
        &alex,
        &events,
        "the session was relayed from a withheld service",
    )
    .await;

    let missing = landing_of(&ride_from("strava", "never-cached", now));
    d.lands_session(&alex, missing, now).await;
    d.assert_no_trace(&routine, &alex, &events, "the session is not in the cache")
        .await;

    d.rides(&alex, "s1", now).await;
    assert_eq!(
        d.turns().len(),
        1,
        "bug: a Strava ride, kept inside Dravr by its terms, did not fire the coach's routine"
    );
}

/// The read goes on the athlete's record when a turn runs, and at no other
/// time: a firing the coach's conversation held writes none.
#[tokio::test]
async fn the_read_is_recorded_only_when_a_turn_runs() {
    let d = desk("who-read").await;
    let alex = d.athlete("Alex Tremblay", true).await;
    let routine = d.routine(About::Athlete(alex.id)).await;
    let thread = d.open_thread(&alex).await;
    d.coach_writes(&thread).await;
    let now = Timestamp::now();

    d.rides(&alex, "held", now).await;
    assert_eq!(
        d.last_outcome(&routine).await,
        Some(RunOutcome::Held),
        "test setup bug: the coach's conversation did not hold the firing"
    );
    assert_eq!(
        d.routine_reads(&alex).await,
        0,
        "bug: a firing that ran no turn left a read on the athlete's record"
    );

    d.rides(&alex, "ran", now + Elapsed::minutes(45)).await;
    assert_eq!(
        (d.turns().len(), d.routine_reads(&alex).await),
        (1, 1),
        "bug: the turn that ran did not leave exactly one read on the athlete's record"
    );
}

/// A conversation the coach is in holds the firing: it is recorded as held,
/// its claim is released, and it is final for that activity. Held, it does
/// not use up the routine's day: the next ride fires.
#[tokio::test]
async fn a_conversation_the_coach_is_in_holds_the_firing_and_keeps_the_day() {
    let d = desk("writing").await;
    let alex = d.athlete("Alex Tremblay", true).await;
    let routine = d.routine(About::Athlete(alex.id)).await;
    let thread = d.open_thread(&alex).await;
    d.coach_writes(&thread).await;
    let now = Timestamp::now();

    d.rides(&alex, "r1", now).await;

    assert!(
        d.turns().is_empty(),
        "bug: a turn ran while the coach was writing in the thread about the athlete"
    );
    assert_eq!(
        (d.last_outcome(&routine).await, d.claims(&d.coach).await),
        (Some(RunOutcome::Held), 0),
        "bug: a firing the conversation caught is not recorded as held with its claim released"
    );

    let later = now + Elapsed::minutes(45);
    d.rides(&alex, "r2", later).await;
    assert_eq!(
        d.turns().len(),
        1,
        "bug: a held firing used up the routine's day, or the next ride did not fire"
    );
    assert_eq!(
        d.last_outcome(&routine).await,
        Some(RunOutcome::Posted),
        "bug: the ride after the conversation went quiet is not on record as posted"
    );
}

/// The coach's quiet hours hold the firing the same way.
#[cfg(feature = "client-notifications")]
#[tokio::test]
async fn the_coachs_quiet_hours_hold_the_firing() {
    use pierre_notifications::models::UpsertNotificationPreferenceParams;
    use pierre_notifications::TenantId as CommTenantId;

    let d = desk("quiet").await;
    let alex = d.athlete("Alex Tremblay", true).await;
    let routine = d.routine(About::Athlete(alex.id)).await;
    d.res()
        .common
        .notification_service
        .as_ref()
        .expect("the test server wires notifications")
        .upsert_notification_preference(&UpsertNotificationPreferenceParams {
            user_id: d.coach.id,
            tenant_id: CommTenantId(d.coach.tenant.as_uuid()),
            category: "coach".to_owned(),
            enabled: true,
            sub_preferences: None,
            quiet_hours_start: Some("00:00".to_owned()),
            quiet_hours_end: Some("23:59".to_owned()),
            timezone: Some("UTC".to_owned()),
            max_per_day: None,
        })
        .await
        .unwrap();

    d.rides(&alex, "r1", noon_today()).await;

    assert!(
        d.turns().is_empty(),
        "bug: a turn ran in the coach's quiet hours"
    );
    assert_eq!(
        (
            d.last_outcome(&routine).await,
            d.claims(&d.coach).await,
            d.routine_reads(&alex).await
        ),
        (Some(RunOutcome::Held), 0, 0),
        "bug: a firing in quiet hours is not recorded as held, with its claim released and \
         nothing read"
    );
}

/// The day's cap does not hold a coach's routine an activity fires: with the
/// coach's posts for the day already at the cap, it still runs.
#[tokio::test]
async fn the_daily_cap_does_not_hold_the_firing() {
    let d = desk("cap").await;
    let alex = d.athlete("Alex Tremblay", true).await;
    let routine = d.routine(About::Athlete(alex.id)).await;
    let now = noon_today();
    d.already_posted(ATHLETE_DAILY_CAP, now - Elapsed::hours(3))
        .await;

    d.rides(&alex, "r1", now).await;

    assert_eq!(
        (d.turns().len(), d.last_outcome(&routine).await),
        (1, Some(RunOutcome::Posted)),
        "bug: the day's cap held a coach's routine fired by an athlete's activity"
    );
}

/// The posts these firings land leave the coach's cap to their other
/// routines: two athletes' rides, each answered, count as nothing toward the
/// day, and a post of another routine still counts.
#[tokio::test]
async fn its_posts_do_not_count_toward_the_coachs_daily_cap() {
    let d = desk("capcount").await;
    let alex = d.athlete("Alex Tremblay", true).await;
    let ben = d.athlete("Ben Bouchard", true).await;
    let routine = d.routine(About::Roster).await;
    let now = noon_today();
    let landed_today = || async {
        d.res()
            .common
            .repos
            .platform_post_claims
            .platform_posts_landed_since(d.coach.tenant, d.coach.id, now - Elapsed::hours(6))
            .await
            .unwrap()
    };

    d.rides(&alex, "a1", now).await;
    d.rides(&ben, "b1", now + Elapsed::minutes(5)).await;

    assert_eq!(
        (
            d.turns().len(),
            d.last_outcome(&routine).await,
            landed_today().await
        ),
        (2, Some(RunOutcome::Posted), 0),
        "bug: a coach's routine fired by their athletes' rides used up the coach's daily cap"
    );

    d.already_posted(1, now + Elapsed::minutes(10)).await;

    assert_eq!(
        landed_today().await,
        1,
        "bug: a post of the coach's other routines no longer counts toward their day"
    );
}

/// A routine about one athlete runs once a day on the coach's clock: a
/// second ride that day fires nothing and records nothing, and the next
/// day's ride fires again.
#[tokio::test]
async fn a_routine_about_one_athlete_runs_once_a_day() {
    let d = desk("daily").await;
    let alex = d.athlete("Alex Tremblay", true).await;
    let routine = d.routine(About::Athlete(alex.id)).await;
    let now = noon_today();

    d.rides(&alex, "morning", now).await;
    d.rides(&alex, "afternoon", now + Elapsed::hours(3)).await;

    assert_eq!(
        (d.turns().len(), d.runs(&routine).await),
        (1, 1),
        "bug: a second ride the same day ran a second turn or left a second run"
    );

    d.rides(&alex, "next-day", now + Elapsed::hours(24)).await;
    assert_eq!(
        (d.turns().len(), d.runs(&routine).await),
        (2, 2),
        "bug: the next day's ride did not fire the routine again"
    );
}

/// A routine about the roster fires for any athlete's ride, about that one
/// athlete, in the coach's thread about them, once a day for each.
#[tokio::test]
async fn a_roster_routine_fires_once_a_day_for_each_athlete() {
    let d = desk("roster").await;
    let alex = d.athlete("Alex Tremblay", true).await;
    let ben = d.athlete("Ben Bouchard", true).await;
    let routine = d.routine(About::Roster).await;
    let now = noon_today();

    d.rides(&alex, "a1", now).await;
    d.rides(&ben, "b1", now + Elapsed::minutes(5)).await;
    d.rides(&alex, "a2", now + Elapsed::hours(2)).await;

    let turns = d.turns();
    assert_eq!(
        turns.len(),
        2,
        "bug: a roster routine did not run once for each athlete who rode: {turns:?}"
    );
    let about_alex = d
        .thread_about(&alex)
        .await
        .expect("bug: no thread about Alex");
    let about_ben = d
        .thread_about(&ben)
        .await
        .expect("bug: no thread about Ben");
    assert_ne!(
        about_alex, about_ben,
        "test setup bug: both athletes share one thread"
    );
    assert_eq!(
        (
            turns[0].conversation_id.as_str(),
            turns[1].conversation_id.as_str()
        ),
        (about_alex.as_str(), about_ben.as_str()),
        "bug: a roster firing did not post in the coach's thread about the athlete who rode"
    );
    assert!(
        turns[0].prompt.starts_with("EVENT about Alex Tremblay, ")
            && turns[1].prompt.starts_with("EVENT about Ben Bouchard, "),
        "bug: a roster firing is not about the one athlete who rode: {turns:?}"
    );
    assert!(
        turns.iter().all(|turn| turn.tools == ToolOffer::Offered
            && turn.access == PostAccess::SuggestOnly
            && turn.appendix.is_none()),
        "bug: a roster firing ran as the scheduled roster read, not as a read-only turn about \
         one athlete"
    );
    assert_eq!(
        d.runs(&routine).await,
        2,
        "bug: the roster routine's runs are not one for each athlete's first ride"
    );
}

/// The coaches' step runs after the athlete's side of a landing is settled,
/// driven here through the server's own landing router and ledger.
#[cfg(feature = "client-notifications")]
mod after_the_athletes_landing {
    use std::future::Future;
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    use async_trait::async_trait;
    use pierre_core::models::{CoachingPersona, TenantId};
    use pierre_mcp_server::services::platform_post::{
        PlatformPost, PlatformPostRequest, PostedReply, Unposted,
    };
    use pierre_mcp_server::services::routine_engine::RoutineEngine;
    use pierre_notifications::{NotificationEvent, NotificationService, PushTier};
    use pierre_tool_runtime::runtime::SessionLandedSink;
    use tokio::time::sleep;

    use super::*;
    use crate::messaging_fixtures::{CapturingChannel, FakeResolver};
    use crate::notification_persona_digest_test::digest_tests::{
        digests_of, hold, seed_user, POWER_P2_PER_SESSION,
    };
    use crate::routine_harness::QueuedWakes;

    /// A post that records, each time a coach's turn starts, how many
    /// per-session digests the athlete has been sent by then, and then
    /// answers, or fails, as it was built to.
    ///
    /// Mocked for the reason `RecordingPost` gives; the record is what lets
    /// the order of the digest and the coach's turn be asserted.
    struct Probe {
        answers: RecordingPost,
        service: Arc<NotificationService>,
        athlete: (Uuid, TenantId),
        coach: Uuid,
        /// The coach's turn panics once it has recorded.
        fails: bool,
        digests_at_each_coach_turn: Mutex<Vec<usize>>,
    }

    impl Probe {
        fn coach_turns(&self) -> Vec<usize> {
            self.digests_at_each_coach_turn.lock().unwrap().clone()
        }
    }

    #[async_trait]
    impl PlatformPost for Probe {
        async fn post(&self, request: PlatformPostRequest<'_>) -> Result<PostedReply, Unposted> {
            if request.user_id == self.coach {
                let sent = sent_digests(&self.service, self.athlete).await;
                self.digests_at_each_coach_turn.lock().unwrap().push(sent);
                assert!(!self.fails, "the coach's turn fails, as this test asks");
            }
            self.answers.post(request).await
        }
    }

    /// How many per-session digests `athlete` has been sent.
    async fn sent_digests(service: &NotificationService, athlete: (Uuid, TenantId)) -> usize {
        digests_of(
            service,
            athlete.0,
            athlete.1,
            NotificationEvent::PersonaSessionDigest,
        )
        .await
        .len()
    }

    /// A coach's desk whose server runs landings through its own router,
    /// with an athlete whose per-session digest has something to return.
    struct Routed {
        d: Desk,
        probe: Arc<Probe>,
        service: Arc<NotificationService>,
        athlete: Person,
    }

    /// `coached` puts the athlete on the coach's roster with a routine about
    /// them that follows a ride; `fails` makes the coach's turn panic.
    async fn routed(tag: &str, coached: bool, fails: bool) -> Routed {
        let d = desk(tag).await;
        let res = d.res();
        res.fitness
            .persona_contract_registry
            .apply_overlay(POWER_P2_PER_SESSION)
            .unwrap();
        let email = format!("alex@{tag}-routed.test");
        let (id, tenant) = seed_user(res, &email, CoachingPersona::PowerAthlete, "en", true).await;
        let athlete = Person {
            id,
            tenant,
            auth: String::new(),
        };
        if coached {
            join_at(
                res,
                d.group,
                id,
                d.coach.tenant,
                true,
                Timestamp::now() - Elapsed::days(30),
            )
            .await;
            d.routine(About::Athlete(id)).await;
        }
        let service = res
            .common
            .notification_service
            .clone()
            .expect("the test server wires notifications");
        hold(&service, id, tenant, "training_load_alert", PushTier::P3).await;
        let probe = Arc::new(Probe {
            answers: RecordingPost::posting(true),
            service: Arc::clone(&service),
            athlete: (id, tenant),
            coach: d.coach.id,
            fails,
            digests_at_each_coach_turn: Mutex::new(Vec::new()),
        });
        let engine = RoutineEngine::new(
            Arc::downgrade(res),
            Arc::<Probe>::clone(&probe),
            Arc::new(FakeResolver::new(Arc::<CapturingChannel>::clone(
                &d.fx.channel,
            ))),
            Arc::<QueuedWakes>::clone(&d.fx.wakes),
        );
        assert!(
            res.mcp.session_landed.install(Arc::new(engine)),
            "test setup bug: the test server already runs landings on an engine"
        );
        Routed {
            d,
            probe,
            service,
            athlete,
        }
    }

    impl Routed {
        /// Cache a ride `id` for the athlete and its landing.
        async fn ride(&self, id: &str) -> LandedSession {
            let ride = ride_from("strava", id, Timestamp::now());
            let session = landing_of(&ride);
            seed_activities(self.d.res(), &self.athlete, "strava", &[ride]).await;
            session
        }

        /// Record the landing of a ride `id` as a live write does, and wait
        /// for its run, on the server's tracker, to send the athlete's digest.
        async fn lands_recorded(&self, id: &str) {
            let session = self.ride(id).await;
            self.d
                .res()
                .mcp
                .session_landed
                .record_landing(self.athlete.id, self.athlete.tenant, session)
                .await;
            self.wait_until("the athlete's digest was sent", || async {
                self.digests().await == 1
            })
            .await;
        }

        async fn digests(&self) -> usize {
            sent_digests(&self.service, (self.athlete.id, self.athlete.tenant)).await
        }

        async fn wait_until<F, Fut>(&self, what: &str, reached: F)
        where
            F: Fn() -> Fut,
            Fut: Future<Output = bool>,
        {
            let deadline = Instant::now() + Duration::from_secs(20);
            while !reached().await {
                assert!(
                    Instant::now() < deadline,
                    "bug: the landing's run never got as far as: {what}"
                );
                sleep(Duration::from_millis(25)).await;
            }
        }
    }

    /// The athlete's digest is sent before any coach's turn starts: when the
    /// coach's turn begins, the digest is already there.
    #[tokio::test]
    async fn the_athletes_digest_is_sent_before_a_coachs_turn_starts() {
        let r = routed("order", true, false).await;

        r.lands_recorded("r1").await;
        r.wait_until("the coach's turn started", || async {
            !r.probe.coach_turns().is_empty()
        })
        .await;

        assert_eq!(
            r.probe.coach_turns(),
            [1],
            "bug: a coach's turn started before the athlete's digest was sent, or ran more \
             than once"
        );
    }

    /// A coach's turn that fails changes nothing for the athlete: their
    /// digest is sent once, as for an athlete nobody coaches.
    #[tokio::test]
    async fn a_coach_turn_that_fails_leaves_the_athletes_landing_as_without_a_coach() {
        let coached = routed("fails", true, true).await;
        let alone = routed("alone", false, false).await;

        coached.lands_recorded("r1").await;
        alone.lands_recorded("r1").await;
        coached
            .wait_until("the coach's turn started, and failed", || async {
                !coached.probe.coach_turns().is_empty()
            })
            .await;
        // Long enough for a failure to have reached anything it could reach.
        sleep(Duration::from_millis(300)).await;

        assert_eq!(
            coached.probe.coach_turns(),
            [1],
            "bug: the coach's turn did not start after the athlete's digest, exactly once"
        );
        assert_eq!(
            (coached.digests().await, alone.digests().await),
            (1, 1),
            "bug: a coach's failed turn changed what the athlete's digest sent"
        );
        assert!(
            coached
                .probe
                .answers
                .asked()
                .iter()
                .all(|asked| asked.user_id != coached.d.coach.id),
            "test setup bug: the coach's turn was answered, so it did not fail"
        );
    }

    /// A landing that runs again, as a swept one does, costs no second coach
    /// turn: the routine's own claims are the guard once the row is finished.
    #[tokio::test]
    async fn a_landing_that_runs_again_costs_no_second_coach_turn() {
        let r = routed("rerun", true, false).await;
        let session = r.ride("r1").await;
        let router = &r.d.res().mcp.session_landed;
        let (id, tenant) = (r.athlete.id, r.athlete.tenant);

        for _ in 0..2 {
            router.land(id, tenant, &session).await;
            router.land_for_coaches(id, tenant, &session).await;
        }

        assert_eq!(
            r.probe.coach_turns().len(),
            1,
            "bug: a landing that ran twice ran the coach's turn twice"
        );
        assert_eq!(
            r.digests().await,
            1,
            "test setup bug: the athlete's digest was not sent exactly once"
        );
    }
}
