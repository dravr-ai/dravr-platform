// ABOUTME: A routine a human coach built about one athlete or their roster, fired on the engine over a real roster
// ABOUTME: Pins consent read at the fire, the one neutral trace of an unreadable athlete, tenants, the cap and the limit

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! carnet#1886: the engine runs a routine a coach built about their athletes.
//!
//! Routines are created the way a confirmed card creates them, through
//! `user_routines::create`, then each firing is delivered at its own time
//! (`routine_harness`) over a roster built the way To handle reads it. The
//! post is the recording fake: what a real turn may read in the coach's
//! thread about an athlete is the tool layer's rule, pinned beside it.
//!
//! What matters most here is what is *not* told. An athlete who stopped
//! sharing, one who left the group and one whose data cannot be reached
//! leave the same run, the same listed line and the same event, and cost no
//! model call.
#![cfg(feature = "client-messaging")]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use std::sync::Arc;

use dravr_tronc::dates::{Elapsed, Timestamp, Zone};
use pierre_chat_pipeline::hooks::{ReplyAdmission, ToolOffer};
use pierre_contremaitre::messaging_strings::{
    KEY_PLATFORM_POST_MORNING_BRIEF_MISSED_UNCHECKED, KEY_PLATFORM_POST_ROUTINE_ATHLETE_PROMPT,
    KEY_PLATFORM_POST_ROUTINE_ROSTER_CUT, KEY_PLATFORM_POST_ROUTINE_ROSTER_NOT_INCLUDED,
    KEY_PLATFORM_POST_ROUTINE_ROSTER_PROMPT,
};
use pierre_core::models::messaging::ChannelType;
use pierre_core::models::{
    ConversationSubject, CustomDraft, CustomSettings, LeftOut, PostPurpose, Routine, RoutineScope,
    RoutineState, RoutineTrigger, RunOutcome, Schedule, Tenant, TenantId, Weekdays,
    MAX_ACTIVE_CUSTOM_ROUTINES, ROSTER_ROUTINE_ATHLETES, SUPPORTED_LOCALES,
};
use pierre_core::permissions::scopes::OAuthScope;
use pierre_core::transport::Transport;
use pierre_database::backends::factory::DatabaseBackend;
use pierre_database::repositories::{
    Activation, CoachDataRead, NewCustomRoutine, NewSubjectConversation,
};
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_mcp_server::routes::user_routines::UserRoutinesRoutes;
use pierre_mcp_server::services::platform_post::{PostAccess, PostSurface};
use pierre_mcp_server::services::routine_engine::{HoldReason, WakeOutcome, ATHLETE_DAILY_CAP};
use pierre_mcp_server::services::routine_waker::Wake;
use pierre_services::user_routines::{self, About, Owner, RoutineScheduler, Written};
use pierre_test_support::account::delete_account;
use pierre_tool_runtime::chat_catalogue::{self, OfferedTo, SwitchedOff, TurnReaders};
use pierre_tool_runtime::coach_seat::{MemberReads, TurnSeat, NO_TOOLS_ERROR_CODE};
use pierre_tool_runtime::protocol::{UniversalExecutor, UniversalRequest};
use pierre_tool_runtime::protocols::{UniversalResponse, UniversalToolExecutor};
use pierre_tool_runtime::runtime::ToolRuntime;
use pierre_tool_runtime::tool_access::CallerRole;
use serde_json::{json, Value};
use uuid::Uuid;

use crate::check_in_post_test::{asked_for, fixture, whatsapp_dm, Fixture};
use crate::coach_athlete_reads_test::fixture as coach_thread;
use crate::helpers::coach_roster_fixtures::{
    coach, coached_group, get, group_agent, join_at, person, seed_ride, Person,
};
use crate::helpers::notify_capture::{capture_notify, named};
use crate::recording_post::RecordingPost;

const ALEX_WEEK: &str = "Summarise the last seven days and tell me the one thing to raise.";
const WHO_TRAINED_LESS: &str = "Tell me who trained less than usual this week.";

/// The routine's words, registered whatever the pinned catalogue carries.
const STRINGS: [(&str, &str); 5] = [
    (
        KEY_PLATFORM_POST_ROUTINE_ATHLETE_PROMPT,
        "Routine about {1}: «{0}»",
    ),
    (
        KEY_PLATFORM_POST_ROUTINE_ROSTER_PROMPT,
        "Roster routine «{0}» from these lines:\n{1}",
    ),
    (
        KEY_PLATFORM_POST_ROUTINE_ROSTER_NOT_INCLUDED,
        "{0} of your athletes not included.",
    ),
    (
        KEY_PLATFORM_POST_ROUTINE_ROSTER_CUT,
        "This covers {0} of your {1} athletes.",
    ),
    (
        KEY_PLATFORM_POST_MORNING_BRIEF_MISSED_UNCHECKED,
        "Missed sessions not checked for {0}",
    ),
];

/// A coach with one group, on the engine's fixture.
struct Desk {
    fx: Fixture,
    coach: Person,
    group: Uuid,
}

async fn desk_with(tag: &str, post: RecordingPost) -> Desk {
    let fx = fixture(post).await;
    for locale in SUPPORTED_LOCALES {
        for (key, text) in STRINGS {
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

async fn desk(tag: &str) -> Desk {
    desk_with(tag, RecordingPost::posting(true)).await
}

fn routine_outcomes(delivered: Vec<(Wake, WakeOutcome)>) -> Vec<WakeOutcome> {
    delivered
        .into_iter()
        .filter(|(wake, _)| matches!(wake, Wake::Routine { .. }))
        .map(|(_, outcome)| outcome)
        .collect()
}

impl Desk {
    fn res(&self) -> &Arc<ServerContext> {
        &self.fx.resources
    }

    /// An athlete on the roster since a month ago, sharing or not, with no
    /// source connected.
    async fn athlete(&self, name: &str, shares: bool) -> Person {
        let email = format!(
            "{}@{}.test",
            name.to_lowercase().replace(' ', "-"),
            self.coach.id.simple()
        );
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

    /// A sharer whose last ride came in two days ago: the roster reads them.
    async fn sharer(&self, name: &str) -> Person {
        let athlete = self.athlete(name, true).await;
        seed_ride(self.res(), &athlete, 2).await;
        athlete
    }

    /// The athlete shares with the coach, or stops.
    async fn share(&self, athlete: &Person, shares: bool) {
        self.res()
            .common
            .repos
            .groups
            .update_coach_sharing_consent(&self.group.to_string(), athlete.id, shares)
            .await
            .unwrap();
    }

    /// Confirm a daily routine about `about` for the coach, as its card
    /// does, its first wake queued on the engine.
    async fn routine(&self, about: About, instruction: &str) -> Routine {
        let repos = &self.res().common.repos;
        // Noon, on the coach's own clock: a first slot later today or
        // tomorrow, with the morning free for the posts a cap test seeds.
        let draft = CustomDraft::try_new(
            Weekdays::EVERY_DAY,
            12,
            instruction,
            Some("Coach routine"),
            about.scope(),
            false,
        )
        .expect("test setup bug: a valid routine was refused");
        let owner = Owner::resolve(repos, self.coach.id, self.coach.tenant)
            .await
            .unwrap();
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
            other => panic!("test setup bug: the routine was not created: {other:?}"),
        }
    }

    /// The routine as it now stands.
    async fn reread(&self, routine: &Routine) -> Routine {
        self.res()
            .common
            .repos
            .routines
            .routine(routine.tenant_id, routine.id)
            .await
            .unwrap()
            .expect("bug: the routine is gone")
    }

    /// Deliver every wake due by the routine's next firing, each at its own
    /// time. Returns what the routine wakes did.
    async fn fire(&self, routine: &Routine) -> Vec<WakeOutcome> {
        let at = self
            .reread(routine)
            .await
            .next_fire
            .expect("bug: an active routine has no next firing");
        routine_outcomes(self.fx.run_to(at).await)
    }

    async fn last_run(&self, routine: &Routine) -> Option<(RunOutcome, u32, LeftOut)> {
        self.res()
            .common
            .repos
            .routine_runs
            .last_run(routine.tenant_id, routine.id)
            .await
            .unwrap()
            .map(|run| (run.outcome, run.items, run.left_out))
    }

    /// The reads a routine left on `athlete`'s who-read-my-data record.
    async fn routine_reads(&self, athlete: &Person) -> Vec<CoachDataRead> {
        self.res()
            .common
            .repos
            .coach_data_reads
            .list_coach_reads(athlete.tenant, athlete.id, self.group, 50)
            .await
            .unwrap()
            .into_iter()
            .filter(|read| read.tool == "routine")
            .collect()
    }

    /// The coach's threads about athletes, by athlete.
    async fn threads(&self) -> Vec<Uuid> {
        self.res()
            .common
            .repos
            .chat
            .list_subject_thread_athletes(self.coach.id)
            .await
            .unwrap()
    }

    /// The coach's routine `id` as `GET /api/routines` lists it.
    async fn listed(&self, routine: &Routine) -> Value {
        let router = UserRoutinesRoutes::routes(Arc::clone(self.res()));
        let (status, body) = get(&router, "/api/routines", &self.coach.auth).await;
        assert_eq!(status, 200, "{body}");
        body["routines"]
            .as_array()
            .expect("bug: the list carries no routines")
            .iter()
            .find(|row| row["id"] == routine.id.to_string())
            .cloned()
            .unwrap_or_else(|| panic!("bug: the routine is not listed: {body}"))
    }
}

#[tokio::test]
async fn a_routine_about_one_athlete_runs_in_the_coachs_thread_about_them_read_only() {
    let d = desk("athlete-thread").await;
    let alex = d.sharer("Alex Tremblay").await;
    let routine = d.routine(About::Athlete(alex.id), ALEX_WEEK).await;

    let outcomes = d.fire(&routine).await;

    assert_eq!(
        outcomes,
        [WakeOutcome::Posted(PostSurface::InApp)],
        "bug: the routine did not post once, in the app"
    );
    let asked = asked_for(&d.fx, d.coach.id);
    assert_eq!(asked.len(), 1, "bug: one firing ran other than one turn");
    let turn = &asked[0];
    // The thread the coach's own route would open about this athlete: opening
    // it again finds the one the routine posted into.
    let group = d
        .res()
        .common
        .repos
        .groups
        .get_group(&d.group.to_string(), d.coach.tenant)
        .await
        .unwrap()
        .expect("test setup bug: the group is gone");
    let thread = d
        .res()
        .common
        .repos
        .chat
        .open_subject_conversation(&NewSubjectConversation {
            user_id: &d.coach.id.to_string(),
            tenant_id: d.coach.tenant,
            title: "Alex Tremblay",
            model: "mock-model",
            agent_id: &group.agent_id,
            subject: ConversationSubject {
                athlete_user_id: alex.id,
                group_id: d.group,
            },
        })
        .await
        .unwrap();
    assert!(
        !thread.created && thread.conversation.id == turn.conversation_id,
        "bug: the turn did not run in the coach's thread about the athlete, the one seat on \
         which every read is the athlete's and is gated on each call"
    );
    assert_eq!(
        turn.access,
        PostAccess::SuggestOnly,
        "bug: a routine's turn about an athlete ran with a grant that can write"
    );
    assert_eq!(
        (turn.admission, turn.tools),
        (ReplyAdmission::Grounded, ToolOffer::Offered),
        "bug: the turn is not held to grounding, or was offered no tool to read the athlete with"
    );
    assert_eq!(
        turn.prompt,
        format!("Routine about Alex Tremblay: «{ALEX_WEEK}»"),
        "bug: the turn did not run the stored instruction, about the athlete by roster name"
    );
    assert!(
        !turn.prompt.contains(&alex.id.to_string()),
        "bug: the athlete's id reached the prompt"
    );
    assert_eq!(
        d.last_run(&routine).await.map(|run| run.0),
        Some(RunOutcome::Posted),
        "bug: the firing's run was not recorded as posted"
    );
}

/// The consent-revocation proof: sharing stopped after the routine was
/// made. No turn, no thread, no claim, no read on the athlete's record.
#[tokio::test]
async fn an_athlete_who_stops_sharing_drops_out_of_a_one_athlete_routine_without_a_turn() {
    let d = desk("revoked").await;
    let alex = d.sharer("Alex Tremblay").await;
    let routine = d.routine(About::Athlete(alex.id), ALEX_WEEK).await;
    d.share(&alex, false).await;

    let fire_at = d.reread(&routine).await.next_fire.unwrap();
    let outcomes = d.fire(&routine).await;

    assert_eq!(
        outcomes,
        [WakeOutcome::Skipped],
        "bug: a routine about an athlete who stopped sharing did something other than skip"
    );
    assert!(
        d.fx.post.asked().is_empty(),
        "bug: a model call was spent on an athlete who cannot be read: {:?}",
        d.fx.post.asked()
    );
    assert!(
        d.threads().await.is_empty(),
        "bug: a thread about the athlete was opened for a routine that read nothing"
    );
    assert!(
        d.routine_reads(&alex).await.is_empty(),
        "bug: a read was recorded on the record of an athlete nothing was read of"
    );
    assert_eq!(
        d.last_run(&routine).await,
        Some((RunOutcome::Skipped, 0, LeftOut::default())),
        "bug: the run is not a plain skipped run"
    );
    // The day was not claimed: a claim on it is still there to take.
    let free = d
        .res()
        .common
        .repos
        .platform_post_claims
        .claim_platform_post_since(
            routine.tenant_id,
            d.coach.id,
            PostPurpose::Routine.as_str(),
            &routine.id.to_string(),
            fire_at - Elapsed::hours(12),
            fire_at,
        )
        .await
        .unwrap();
    assert!(
        free.is_some(),
        "bug: the day was claimed for a firing that ran nothing"
    );
}

/// What one unreadable athlete leaves behind, cause by cause.
struct Trace {
    outcomes: Vec<WakeOutcome>,
    run: Option<(RunOutcome, u32, LeftOut)>,
    last_run_outcome: Value,
    skipped_events: Vec<Vec<(String, String)>>,
    asked: usize,
}

impl Trace {
    /// Everything of it a coach, an analyst or a row could tell apart.
    fn comparable(&self) -> String {
        format!(
            "{:?} | {:?} | {} | {:?} | {}",
            self.outcomes, self.run, self.last_run_outcome, self.skipped_events, self.asked
        )
    }
}

/// Fire a routine about one athlete `unreachable` made unreadable, and
/// collect every trace the firing left.
async fn trace_of(tag: &str, cause: Cause) -> Trace {
    let d = desk(tag).await;
    let alex = d.sharer("Alex Tremblay").await;
    let routine = d.routine(About::Athlete(alex.id), ALEX_WEEK).await;
    let repos = &d.res().common.repos;
    match cause {
        Cause::StoppedSharing => d.share(&alex, false).await,
        Cause::LeftTheGroup => {
            repos
                .groups
                .remove_member(&d.group.to_string(), alex.id)
                .await
                .unwrap();
        }
        Cause::SeveralTenants => {
            let now = Timestamp::now();
            let second = TenantId::generate();
            repos
                .tenants
                .create(&Tenant {
                    id: second,
                    name: "Second home".to_owned(),
                    slug: format!("second-{second}"),
                    domain: None,
                    plan: "professional".to_owned(),
                    owner_user_id: alex.id,
                    created_at: now,
                    updated_at: now,
                })
                .await
                .unwrap();
        }
    }
    let (events, _guard) = capture_notify();
    let outcomes = d.fire(&routine).await;
    let mut skipped_events: Vec<Vec<(String, String)>> = named(&events, "routine.skipped")
        .into_iter()
        .map(|event| {
            let mut fields: Vec<(String, String)> = event
                .fields
                .into_iter()
                // The ids are this run's own; everything else must match.
                .filter(|(name, _)| name != "user_id" && name != "tenant_id")
                .collect();
            fields.sort();
            fields
        })
        .collect();
    skipped_events.sort();
    Trace {
        outcomes,
        run: d.last_run(&routine).await,
        last_run_outcome: d.listed(&routine).await["last_run"]["outcome"].clone(),
        skipped_events,
        asked: d.fx.post.asked().len(),
    }
}

#[derive(Clone, Copy)]
enum Cause {
    StoppedSharing,
    LeftTheGroup,
    SeveralTenants,
}

/// The neutrality proof for one athlete: three causes, one trace. The run
/// row, the line Settings words, and the event are equal across them, and
/// none ran a turn.
#[tokio::test]
async fn a_revoked_athlete_an_unreadable_one_and_one_with_no_tenant_leave_the_same_run() {
    let revoked = trace_of("trace-revoked", Cause::StoppedSharing).await;
    let left = trace_of("trace-left", Cause::LeftTheGroup).await;
    let unreachable = trace_of("trace-tenants", Cause::SeveralTenants).await;

    assert_eq!(
        revoked.comparable(),
        left.comparable(),
        "bug: an athlete who stopped sharing leaves a different trace from one who left"
    );
    assert_eq!(
        revoked.comparable(),
        unreachable.comparable(),
        "bug: an athlete who stopped sharing leaves a different trace from one whose data has \
         no one place to be read"
    );
    assert_eq!(
        (
            &revoked.outcomes[..],
            revoked.run,
            revoked.last_run_outcome.as_str(),
            revoked.asked
        ),
        (
            &[WakeOutcome::Skipped][..],
            Some((RunOutcome::Skipped, 0, LeftOut::default())),
            Some("skipped"),
            0
        ),
        "bug: an unreadable athlete is not one plain skipped run with no turn"
    );
    assert_eq!(
        revoked.skipped_events,
        [vec![
            ("event".to_owned(), "routine.skipped".to_owned()),
            ("kind".to_owned(), "custom".to_owned()),
            ("message".to_owned(), "routine skipped".to_owned()),
            ("reason".to_owned(), "nothing_readable".to_owned()),
            ("scope".to_owned(), "athlete".to_owned()),
        ]],
        "bug: the skip is not reported once, under the one reason that names no cause and no \
         athlete"
    );
}

#[tokio::test]
async fn an_athlete_who_shares_again_is_read_at_the_next_fire() {
    let d = desk("shares-again").await;
    let alex = d.sharer("Alex Tremblay").await;
    let routine = d.routine(About::Athlete(alex.id), ALEX_WEEK).await;
    d.share(&alex, false).await;
    assert_eq!(d.fire(&routine).await, [WakeOutcome::Skipped]);

    d.share(&alex, true).await;
    let outcomes = d.fire(&routine).await;

    assert_eq!(
        outcomes,
        [WakeOutcome::Posted(PostSurface::InApp)],
        "bug: consent given back was not read at the next fire"
    );
    assert_eq!(
        asked_for(&d.fx, d.coach.id).len(),
        1,
        "bug: the two fires ran other than one turn"
    );
}

#[tokio::test]
async fn an_athlete_who_left_the_group_is_skipped_and_the_routine_stays_active() {
    let d = desk("left").await;
    let alex = d.sharer("Alex Tremblay").await;
    let routine = d.routine(About::Athlete(alex.id), ALEX_WEEK).await;
    d.res()
        .common
        .repos
        .groups
        .remove_member(&d.group.to_string(), alex.id)
        .await
        .unwrap();

    let first = d.fire(&routine).await;
    let second = d.fire(&routine).await;

    assert_eq!(
        (first, second),
        (vec![WakeOutcome::Skipped], vec![WakeOutcome::Skipped]),
        "bug: a routine about an athlete who left did something other than skip each fire"
    );
    let after = d.reread(&routine).await;
    assert_eq!(
        (after.state, after.next_fire.is_some()),
        (RoutineState::Active, true),
        "bug: the platform paused or unscheduled the routine on its own, which is itself a \
         trace of what the athlete did"
    );
    assert!(d.fx.post.asked().is_empty(), "bug: a turn ran for nobody");
}

#[tokio::test]
async fn a_coach_whose_access_was_withdrawn_runs_nothing() {
    let d = desk("no-access").await;
    let alex = d.sharer("Alex Tremblay").await;
    let about_alex = d.routine(About::Athlete(alex.id), ALEX_WEEK).await;
    let about_roster = d.routine(About::Roster, WHO_TRAINED_LESS).await;
    d.res()
        .common
        .repos
        .users
        .set_manages_roster(d.coach.id, false)
        .await
        .unwrap();

    let outcomes = d.fire(&about_alex).await;

    assert_eq!(
        outcomes,
        [WakeOutcome::Skipped, WakeOutcome::Skipped],
        "bug: a coach whose access is off still had a routine read their athletes"
    );
    assert!(d.fx.post.asked().is_empty(), "bug: a turn ran");
    assert!(
        d.routine_reads(&alex).await.is_empty(),
        "bug: an athlete was read for a coach whose access is off"
    );
    assert_eq!(
        d.last_run(&about_roster).await.map(|run| run.0),
        Some(RunOutcome::Skipped)
    );
}

/// The consent proof for a roster: three athletes, one revokes between two
/// fires. The second prompt holds two lines, the footer one neutral count,
/// and the athlete who revoked is named nowhere.
#[tokio::test]
async fn a_roster_routine_reads_only_athletes_who_share_at_fire_time() {
    let d = desk("roster-consent").await;
    let alex = d.sharer("Alex Tremblay").await;
    let ben = d.sharer("Ben Stone").await;
    let cleo = d.sharer("Cleo Martin").await;
    let routine = d.routine(About::Roster, WHO_TRAINED_LESS).await;

    assert_eq!(
        d.fire(&routine).await,
        [WakeOutcome::Posted(PostSurface::InApp)]
    );
    let first = asked_for(&d.fx, d.coach.id);
    assert_eq!(
        first.len(),
        1,
        "bug: a roster of three cost other than one turn"
    );
    for name in ["Alex Tremblay", "Ben Stone", "Cleo Martin"] {
        assert!(
            first[0].prompt.contains(name),
            "bug: {name}, who shares, did not reach the prompt: {}",
            first[0].prompt
        );
    }
    assert_eq!(
        first[0].appendix.as_deref(),
        Some(""),
        "bug: a roster read whole says something was left out"
    );

    d.share(&ben, false).await;
    assert_eq!(
        d.fire(&routine).await,
        [WakeOutcome::Posted(PostSurface::InApp)]
    );

    let asked = asked_for(&d.fx, d.coach.id);
    let second = &asked[1];
    let lines = second
        .prompt
        .lines()
        .filter(|line| line.starts_with("- "))
        .count();
    assert_eq!(
        lines, 2,
        "bug: the prompt does not hold one line per athlete who shares now: {}",
        second.prompt
    );
    assert!(
        second.prompt.contains("Alex Tremblay") && second.prompt.contains("Cleo Martin"),
        "bug: an athlete who still shares was dropped: {}",
        second.prompt
    );
    let appendix = second.appendix.as_deref().unwrap_or_default();
    assert_eq!(
        appendix, "1 of your athletes not included.",
        "bug: the footer is not one neutral count"
    );
    for told in [&second.prompt, &appendix.to_owned()] {
        assert!(
            !told.contains("Ben") && !told.contains(&ben.id.to_string()),
            "bug: the athlete who stopped sharing is named: {told}"
        );
        for word in ["shar", "consent", "revok", "stopped"] {
            assert!(
                !told.to_lowercase().contains(word),
                "bug: the turn is told why an athlete was left out ({word}): {told}"
            );
        }
    }
    assert_eq!(
        d.last_run(&routine).await,
        Some((
            RunOutcome::Posted,
            0,
            LeftOut {
                not_sharing: 0,
                unreadable: 1,
                missed_unreadable: 0,
                missed_off: 0,
            }
        )),
        "bug: the run stores who was left out under a column that says why, or lists athletes"
    );
    // Each fire that read an athlete is on their own record; the one who
    // revoked was read once, before, and not again.
    assert_eq!(
        (
            d.routine_reads(&alex).await.len(),
            d.routine_reads(&cleo).await.len(),
            d.routine_reads(&ben).await.len()
        ),
        (2, 2, 1),
        "bug: each read a routine made is not on the athlete's record, or an athlete who \
         stopped sharing was read again"
    );
}

#[tokio::test]
async fn a_roster_routine_turn_is_offered_no_tool_and_a_called_one_is_refused() {
    let d = desk("roster-no-tools").await;
    d.sharer("Alex Tremblay").await;
    let routine = d.routine(About::Roster, WHO_TRAINED_LESS).await;

    d.fire(&routine).await;

    let asked = asked_for(&d.fx, d.coach.id);
    assert_eq!(
        (asked[0].tools, asked[0].access),
        (ToolOffer::None, PostAccess::SuggestOnly),
        "bug: a roster routine's turn is offered tools, with which it could read an athlete \
         the platform did not hand it"
    );
    // What that offer means, on the seat it puts the turn's tools on: the
    // declared list is empty and the executor refuses the roster tool.
    let res = d.res();
    let role = CallerRole::resolve(&res.common.repos, d.coach.id).await;
    let offered = |seat| {
        chat_catalogue::offered_schemas(
            res.tool_registry(),
            seat,
            &SwitchedOff::default(),
            OfferedTo {
                transport: Some(Transport::PlatformJob),
                grant: &OAuthScope::default_grant(),
                role,
                readers: TurnReaders::CallerAlone,
                member_reads: MemberReads::default(),
            },
            &res.common.config,
        )
    };
    assert!(
        !offered(TurnSeat::Subject).is_empty(),
        "premise: the coach's own seat is offered tools"
    );
    assert!(
        offered(TurnSeat::NoTools).is_empty(),
        "bug: a turn offered no tool is declared some"
    );
    let runtime: Arc<dyn ToolRuntime> = Arc::<ServerContext>::clone(res);
    let refused = UniversalExecutor::new(runtime)
        .with_scopes(OAuthScope::default_grant())
        .with_transport(Transport::PlatformJob)
        .with_turn_role(role)
        .with_seat(TurnSeat::NoTools)
        .execute_tool(UniversalRequest {
            tool_name: "get_roster_overview".to_owned(),
            parameters: json!({}),
            user_id: d.coach.id.to_string(),
            protocol: "mcp".to_owned(),
            tenant_id: Some(d.coach.tenant.to_string()),
        })
        .await
        .expect("bug: the refusal is a protocol error");
    assert!(
        !refused.success,
        "bug: the roster tool ran on a turn that is offered no tool"
    );
    assert_eq!(
        refused.result.expect("bug: the refusal carries no code")["error_code"],
        NO_TOOLS_ERROR_CODE,
        "bug: the call was refused for another reason"
    );
}

#[tokio::test]
async fn a_roster_of_sixty_is_read_to_forty_and_the_post_says_so() {
    let d = desk("roster-sixty").await;
    for n in 0..60 {
        d.sharer(&format!("Athlete {n:02}")).await;
    }
    let routine = d.routine(About::Roster, WHO_TRAINED_LESS).await;

    assert_eq!(
        d.fire(&routine).await,
        [WakeOutcome::Posted(PostSurface::InApp)]
    );

    let asked = asked_for(&d.fx, d.coach.id);
    assert_eq!(
        asked.len(),
        1,
        "bug: sixty athletes cost more than one turn"
    );
    let lines = asked[0]
        .prompt
        .lines()
        .filter(|line| line.starts_with("- "))
        .count();
    assert_eq!(
        lines, ROSTER_ROUTINE_ATHLETES,
        "bug: the prompt does not hold the first forty athletes, one line each"
    );
    assert_eq!(
        asked[0].appendix.as_deref(),
        Some("This covers 40 of your 60 athletes."),
        "bug: the post does not say the roster is longer than it read"
    );
    assert!(
        asked[0].prompt.len() < 12_000,
        "bug: forty lines grew the prompt to {} bytes",
        asked[0].prompt.len()
    );
}

#[tokio::test]
async fn a_roster_with_nobody_readable_runs_no_turn() {
    let d = desk("roster-empty").await;
    d.athlete("Hugo Quiet", false).await;
    // Shares, with no source: nothing of theirs to read.
    d.athlete("Ines Sourceless", true).await;
    let routine = d.routine(About::Roster, WHO_TRAINED_LESS).await;
    let (events, _guard) = capture_notify();

    let outcomes = d.fire(&routine).await;

    assert_eq!(
        outcomes,
        [WakeOutcome::Skipped],
        "bug: a roster nobody could be read on did something other than skip"
    );
    assert!(
        d.fx.post.asked().is_empty(),
        "bug: a model call was spent on a roster with nothing to read"
    );
    assert_eq!(
        d.last_run(&routine).await,
        Some((RunOutcome::Skipped, 0, LeftOut::default())),
        "bug: the skipped run counts who could not be read"
    );
    let skipped = named(&events, "routine.skipped");
    assert_eq!(skipped.len(), 1, "bug: the skip is not reported once");
    assert_eq!(
        (skipped[0].field("reason"), skipped[0].field("scope")),
        ("nothing_readable", "roster")
    );
}

#[tokio::test]
async fn each_athlete_read_by_a_routine_finds_it_on_their_who_read_record() {
    let d = desk("who-read").await;
    let alex = d.sharer("Alex Tremblay").await;
    let ben = d.sharer("Ben Stone").await;
    let about_alex = d.routine(About::Athlete(alex.id), ALEX_WEEK).await;
    d.fire(&about_alex).await;

    let reads = d.routine_reads(&alex).await;
    assert_eq!(
        reads.len(),
        1,
        "bug: a routine about one athlete left other than one read on their record"
    );
    assert_eq!(
        (reads[0].coach, reads[0].group, reads[0].tool.as_str()),
        (Some(d.coach.id), d.group, "routine"),
        "bug: the read does not say which coach, in which group, through a routine"
    );
    assert!(
        d.routine_reads(&ben).await.is_empty(),
        "bug: an athlete the routine is not about has a read on their record"
    );

    // A roster routine reads both, each on their own record.
    let d = desk("who-read-roster").await;
    let alex = d.sharer("Alex Tremblay").await;
    let ben = d.sharer("Ben Stone").await;
    let hugo = d.athlete("Hugo Quiet", false).await;
    let about_roster = d.routine(About::Roster, WHO_TRAINED_LESS).await;
    d.fire(&about_roster).await;
    assert_eq!(
        (
            d.routine_reads(&alex).await.len(),
            d.routine_reads(&ben).await.len(),
            d.routine_reads(&hugo).await.len()
        ),
        (1, 1, 0),
        "bug: a roster routine's reads are not on each sharer's record and nobody else's"
    );
}

#[tokio::test]
async fn a_read_that_cannot_be_recorded_is_not_made() {
    let d = desk("unrecorded").await;
    let alex = d.sharer("Alex Tremblay").await;
    let routine = d.routine(About::Athlete(alex.id), ALEX_WEEK).await;
    match d.res().agent.database.backend() {
        DatabaseBackend::SQLite(db) => {
            sqlx::query("DROP TABLE coach_data_reads")
                .execute(db.pool())
                .await
                .unwrap();
        }
        #[cfg(feature = "postgresql")]
        DatabaseBackend::PostgreSQL(db) => {
            sqlx::query("DROP TABLE coach_data_reads CASCADE")
                .execute(db.pool())
                .await
                .unwrap();
        }
    }

    let outcomes = d.fire(&routine).await;

    assert_eq!(
        outcomes,
        [WakeOutcome::Skipped],
        "bug: a read that could not be recorded was not refused"
    );
    assert!(
        d.fx.post.asked().is_empty(),
        "bug: the athlete was read by a turn whose read is on no record"
    );
    assert!(
        d.threads().await.is_empty(),
        "bug: a thread was opened for a read that was refused"
    );
}

/// Tenant isolation: a routine row naming an athlete its owner does not
/// coach reads nothing, whichever tenant that athlete lives in.
#[tokio::test]
async fn a_routine_never_reads_an_athlete_of_another_coach() {
    let a = desk("isolation-a").await;
    let res = a.res();
    let other = coach(res, "blair@isolation-b.test", "Blair Coach").await;
    let agent = group_agent(res, &other).await;
    let other_group = coached_group(res, other.tenant, other.id, &agent, "Other squad").await;
    let theirs = person(res, "dana@isolation-b.test", "Dana Elsewhere").await;
    join_at(
        res,
        other_group,
        theirs.id,
        theirs.tenant,
        true,
        Timestamp::now() - Elapsed::days(30),
    )
    .await;
    seed_ride(res, &theirs, 2).await;
    assert_ne!(
        a.coach.tenant, theirs.tenant,
        "premise: the athlete lives in another tenant"
    );
    // No card can make this row: the service refuses an athlete off the
    // coach's roster. Written straight to the table, as a forged or stale
    // row would be.
    let owner = Owner::resolve(&res.common.repos, a.coach.id, a.coach.tenant)
        .await
        .unwrap();
    let refused = CustomDraft::try_new(
        Weekdays::EVERY_DAY,
        12,
        ALEX_WEEK,
        None,
        RoutineScope::Athlete,
        false,
    )
    .unwrap();
    let through_the_service = user_routines::create(
        &res.common.repos,
        None,
        owner,
        &refused,
        About::Athlete(theirs.id),
        Timestamp::now(),
    )
    .await
    .unwrap();
    assert!(
        matches!(through_the_service, Written::Refused(_)),
        "bug: a routine about another coach's athlete was created: {through_the_service:?}"
    );
    let settings = CustomSettings {
        title: "Forged".to_owned(),
        asks: false,
        push: true,
        on: None,
    };
    let now = Timestamp::now();
    let slot = Schedule::try_new(Weekdays::EVERY_DAY, 12)
        .unwrap()
        .next_after(&Zone::utc(), now)
        .expect("test setup bug: a daily routine has no next slot");
    let created = res
        .common
        .repos
        .routines
        .create_custom_routine(
            &NewCustomRoutine {
                tenant_id: a.coach.tenant,
                owner: a.coach.id,
                scope: RoutineScope::Athlete,
                subject: Some(theirs.id),
                trigger: RoutineTrigger::Schedule(
                    Schedule::try_new(Weekdays::EVERY_DAY, 12).unwrap(),
                ),
                instruction: ALEX_WEEK,
                settings: &settings,
                first_slot: Some(slot),
                at: now,
            },
            MAX_ACTIVE_CUSTOM_ROUTINES,
        )
        .await
        .unwrap();
    let Activation::Done(id) = created else {
        panic!("test setup bug: the forged row could not be stored");
    };

    let delivered = routine_outcomes(a.fx.run(now, slot).await);

    assert!(
        delivered.contains(&WakeOutcome::Skipped)
            && !delivered.iter().any(|outcome| matches!(
                outcome,
                WakeOutcome::Posted(_) | WakeOutcome::Withheld(_)
            )),
        "bug: a routine about another coach's athlete did something other than skip: \
         {delivered:?}"
    );
    assert!(
        a.fx.post.asked().is_empty(),
        "bug: a turn ran about an athlete its owner does not coach: {:?}",
        a.fx.post.asked()
    );
    let reads = res
        .common
        .repos
        .coach_data_reads
        .list_coach_reads_since(theirs.tenant, theirs.id, now - Elapsed::days(1), 50)
        .await
        .unwrap();
    assert!(
        reads.iter().all(|read| read.coach != Some(a.coach.id)),
        "bug: the other coach's athlete was read: {reads:?}"
    );
    let run = res
        .common
        .repos
        .routine_runs
        .last_run(a.coach.tenant, id)
        .await
        .unwrap()
        .expect("bug: the firing recorded no run");
    assert_eq!(
        run.outcome,
        RunOutcome::Skipped,
        "bug: the firing was not recorded as skipped"
    );
}

/// Each athlete is read in their own tenant; the post, the thread and the
/// claim are the coach's, in the coach's.
#[tokio::test]
async fn an_athletes_data_is_read_in_their_tenant_and_the_post_lands_in_the_coachs() {
    let d = desk("two-tenants").await;
    let alex = d.sharer("Alex Tremblay").await;
    assert_ne!(
        d.coach.tenant, alex.tenant,
        "premise: the coach and the athlete live in different tenants"
    );
    let routine = d.routine(About::Athlete(alex.id), ALEX_WEEK).await;
    let fire_at = d.reread(&routine).await.next_fire.unwrap();

    d.fire(&routine).await;

    let asked = asked_for(&d.fx, d.coach.id);
    assert_eq!(
        (asked[0].user_id, asked[0].tenant_id),
        (d.coach.id, d.coach.tenant),
        "bug: the turn did not run as the coach, in the coach's own tenant"
    );
    assert_eq!(
        d.routine_reads(&alex).await.len(),
        1,
        "bug: the read is not on the athlete's record, under the athlete's own tenant"
    );
    let under_the_coachs = d
        .res()
        .common
        .repos
        .coach_data_reads
        .list_coach_reads(d.coach.tenant, alex.id, d.group, 50)
        .await
        .unwrap();
    assert!(
        under_the_coachs.is_empty(),
        "bug: the read was filed under the coach's tenant, where the athlete never looks"
    );
    let landed = d
        .res()
        .common
        .repos
        .platform_post_claims
        .platform_posts_landed_since(d.coach.tenant, d.coach.id, fire_at - Elapsed::hours(12))
        .await
        .unwrap();
    assert_eq!(
        landed, 1,
        "bug: the post does not count toward the coach's own daily cap, in their tenant"
    );
    assert_eq!(
        d.threads().await,
        [alex.id],
        "bug: the coach has no thread about the athlete the routine posted into"
    );
}

#[tokio::test]
async fn a_coach_in_two_tenants_gets_the_post_in_their_home_tenant() {
    let d = desk("home-tenant").await;
    let alex = d.sharer("Alex Tremblay").await;
    let repos = &d.res().common.repos;
    // Confirmed while acting in another tenant, as a card pressed there is.
    let elsewhere = TenantId::generate();
    let owner = Owner {
        user_id: d.coach.id,
        home: d.coach.tenant,
        acting: elsewhere,
    };
    let draft = CustomDraft::try_new(
        Weekdays::EVERY_DAY,
        12,
        ALEX_WEEK,
        None,
        RoutineScope::Athlete,
        false,
    )
    .unwrap();
    let scheduler: &dyn RoutineScheduler = &d.fx.engine;
    let created = user_routines::create(
        repos,
        Some(scheduler),
        owner,
        &draft,
        About::Athlete(alex.id),
        Timestamp::now(),
    )
    .await
    .unwrap();
    let Written::Done(routine) = created else {
        panic!("test setup bug: the routine was not created: {created:?}");
    };
    assert_eq!(
        routine.tenant_id, d.coach.tenant,
        "bug: a coach's routine is not filed in their home tenant"
    );

    d.fire(&routine).await;

    let asked = asked_for(&d.fx, d.coach.id);
    assert_eq!(
        asked.iter().map(|turn| turn.tenant_id).collect::<Vec<_>>(),
        [d.coach.tenant],
        "bug: the post did not land in the coach's home tenant"
    );
}

#[tokio::test]
async fn a_coach_routine_counts_toward_the_three_and_a_roster_one_counts_once() {
    let d = desk("limit").await;
    let alex = d.sharer("Alex Tremblay").await;
    d.sharer("Ben Stone").await;
    d.routine(About::Athlete(alex.id), ALEX_WEEK).await;
    d.routine(About::Roster, WHO_TRAINED_LESS).await;
    let repos = &d.res().common.repos;
    let owner = Owner::resolve(repos, d.coach.id, d.coach.tenant)
        .await
        .unwrap();
    assert_eq!(
        user_routines::active_custom(repos, owner).await.unwrap(),
        2,
        "bug: a routine about an athlete and one about a roster of two are not two routines"
    );
    d.routine(About::Me, "Review my own last seven days of training.")
        .await;

    let draft = CustomDraft::try_new(
        Weekdays::EVERY_DAY,
        12,
        WHO_TRAINED_LESS,
        None,
        RoutineScope::Roster,
        false,
    )
    .unwrap();
    let fourth = user_routines::create(repos, None, owner, &draft, About::Roster, Timestamp::now())
        .await
        .unwrap();

    assert_eq!(
        fourth,
        Written::AtLimit {
            active: MAX_ACTIVE_CUSTOM_ROUTINES
        },
        "bug: a coach routine does not count toward the limit of three"
    );
}

/// The gates run before any read: a post that would pass the day's cap is
/// held with no athlete read and nothing on anyone's record.
#[tokio::test]
async fn a_coach_routine_over_the_daily_cap_is_held_before_any_athlete_is_read() {
    let d = desk("cap").await;
    let alex = d.sharer("Alex Tremblay").await;
    let about_alex = d.routine(About::Athlete(alex.id), ALEX_WEEK).await;
    let about_roster = d.routine(About::Roster, WHO_TRAINED_LESS).await;
    let fire_at = d.reread(&about_alex).await.next_fire.unwrap();
    let claims = &d.res().common.repos.platform_post_claims;
    for post in 0..ATHLETE_DAILY_CAP {
        let subject = format!("earlier:{post}");
        let landed = fire_at - Elapsed::hours(2) + Elapsed::minutes(i64::from(post));
        let purpose = PostPurpose::ActivityLanded.as_str();
        let lease = claims
            .claim_platform_post_once(
                d.coach.tenant,
                d.coach.id,
                purpose,
                &subject,
                landed,
                landed,
            )
            .await
            .unwrap()
            .expect("test setup bug: a fresh claim was refused");
        claims
            .mark_platform_post_posted(
                d.coach.tenant,
                d.coach.id,
                purpose,
                &subject,
                &lease,
                landed,
            )
            .await
            .unwrap();
    }

    let outcomes = d.fire(&about_alex).await;

    assert_eq!(
        outcomes,
        [
            WakeOutcome::Held(HoldReason::DailyCap),
            WakeOutcome::Held(HoldReason::DailyCap)
        ],
        "bug: a coach routine past its owner's daily cap was not held"
    );
    assert!(
        d.fx.post.asked().is_empty(),
        "bug: a held routine ran a turn"
    );
    assert!(
        d.routine_reads(&alex).await.is_empty(),
        "bug: an athlete was read for a post that was never going out"
    );
    assert_eq!(
        d.last_run(&about_roster).await.map(|run| run.0),
        Some(RunOutcome::Held)
    );
}

/// A reply that reports nothing, or is withheld, leaves no empty thread
/// behind in the coach's list.
#[tokio::test]
async fn a_routine_about_an_athlete_that_posts_nothing_leaves_no_empty_thread() {
    let d = desk_with("silent", RecordingPost::silent()).await;
    let alex = d.sharer("Alex Tremblay").await;
    let routine = d.routine(About::Athlete(alex.id), ALEX_WEEK).await;

    let outcomes = d.fire(&routine).await;

    assert_eq!(
        outcomes,
        [WakeOutcome::Empty],
        "bug: a routine with nothing to report did not end its slot as empty"
    );
    assert_eq!(
        asked_for(&d.fx, d.coach.id).len(),
        1,
        "bug: the turn did not run"
    );
    assert!(
        d.threads().await.is_empty(),
        "bug: the thread opened for a post that stored nothing was left in the coach's list"
    );
    assert_eq!(
        d.routine_reads(&alex).await.len(),
        1,
        "bug: a turn that read the athlete and said nothing left no read on their record"
    );
}

/// Erasure, the one case a routine is deleted for whom it is about: an
/// athlete whose account is deleted, or started over, takes the routines
/// about them and their runs. Nothing else of the coach's goes.
#[tokio::test]
async fn deleting_an_athletes_account_deletes_the_routines_about_them() {
    let d = desk("erasure").await;
    let alex = d.sharer("Alex Tremblay").await;
    let ben = d.sharer("Ben Stone").await;
    let about_alex = d.routine(About::Athlete(alex.id), ALEX_WEEK).await;
    let about_ben = d.routine(About::Athlete(ben.id), ALEX_WEEK).await;
    let about_roster = d.routine(About::Roster, WHO_TRAINED_LESS).await;
    // Each has a run on record before the accounts go.
    d.fire(&about_alex).await;
    let repos = &d.res().common.repos;
    for routine in [&about_alex, &about_ben, &about_roster] {
        assert!(
            d.last_run(routine).await.is_some(),
            "test setup bug: a routine has no run to lose"
        );
    }

    delete_account(repos, alex.id, None)
        .await
        .expect("bug: an athlete a routine is about could not delete their account");
    repos
        .account_reset
        .reset_account(ben.id)
        .await
        .expect("bug: an athlete a routine is about could not start their account over");

    for (gone, how) in [(&about_alex, "deleted"), (&about_ben, "reset")] {
        assert!(
            repos
                .routines
                .routine(gone.tenant_id, gone.id)
                .await
                .unwrap()
                .is_none(),
            "bug: a routine about an athlete whose account was {how} outlived them"
        );
        assert!(
            d.last_run(gone).await.is_none(),
            "bug: the runs of a routine about an athlete whose account was {how} outlived them"
        );
    }
    assert!(
        repos
            .routines
            .routine(about_roster.tenant_id, about_roster.id)
            .await
            .unwrap()
            .is_some()
            && d.last_run(&about_roster).await.is_some(),
        "bug: the coach lost a routine that is not about the erased athletes"
    );
}

/// Consent is enforced below the model on the turn itself: in the coach's
/// thread about the athlete, served as a routine's turn is, a training read
/// answers with the athlete's data while they share, and every refusal after
/// that reads the same, whatever refused it. A turn the coach sent in the
/// same thread is still told why.
#[tokio::test]
async fn a_read_refused_on_a_routines_turn_reads_as_unreadable_whatever_refused_it() {
    let f = coach_thread().await;
    let on_routine = || {
        UniversalToolExecutor::new(f.res.clone())
            .with_scopes(OAuthScope::default_grant())
            .with_transport(Transport::PlatformJob)
            .with_conversation_id(f.thread.clone())
            .with_conversation_tenant(f.coach.tenant.as_uuid())
            .with_turn_token(Uuid::new_v4().to_string())
            .with_seat(TurnSeat::AthleteThread)
    };
    let shape = |response: &UniversalResponse| {
        json!({
            "success": response.success,
            "result": response.result,
            "error": response.error,
        })
        .to_string()
    };

    let training = f
        .call(
            &on_routine(),
            f.coach,
            "get_activities",
            json!({ "limit": 50 }),
        )
        .await;
    assert!(
        training.success,
        "bug: a routine's turn cannot read the training of an athlete who shares: {:?}",
        training.error
    );

    // Wellness the athlete has not granted: refused, and the grant is not named.
    let wellness = f
        .call(&on_routine(), f.coach, "get_sleep_sessions", json!({}))
        .await;
    // The athlete stops sharing between the reach check and the call.
    f.repos()
        .groups
        .update_coach_sharing_consent(&f.group.to_string(), f.athlete.id, false)
        .await
        .unwrap();
    let revoked = f
        .call(
            &on_routine(),
            f.coach,
            "get_activities",
            json!({ "limit": 50 }),
        )
        .await;
    // And leaves the group.
    f.repos()
        .groups
        .remove_member(&f.group.to_string(), f.athlete.id)
        .await
        .unwrap();
    let left = f
        .call(
            &on_routine(),
            f.coach,
            "get_activities",
            json!({ "limit": 50 }),
        )
        .await;

    assert!(
        !wellness.success && !revoked.success && !left.success,
        "bug: a refused read answered as a success on a routine's turn"
    );
    assert_eq!(
        (shape(&wellness), shape(&revoked)),
        (shape(&left), shape(&left)),
        "bug: a wellness grant not given, sharing stopped and a membership ended read \
         differently on a routine's turn"
    );
    let told = shape(&left).to_lowercase();
    for word in ["shar", "wellness", "consent", "member", "group", "mira"] {
        assert!(
            !told.contains(word),
            "bug: the refusal a routine's turn reads says why ({word}): {told}"
        );
    }

    // The coach's own turn in the thread keeps the explanation.
    let live = f.in_thread("get_activities", json!({ "limit": 50 })).await;
    assert_ne!(
        shape(&live),
        shape(&left),
        "bug: a turn the coach sent lost the reason their read was refused"
    );
}

/// Phil's ruling of 2026-11-29: a coach's routine posts like the coach's own,
/// to the chat they last wrote from. A routine about one athlete still runs
/// its turn in the coach's thread about that athlete, the one seat that
/// reads the athlete under their consents, and the stored reply is sent on
/// the DM; a routine about the roster, written from lines the platform read,
/// runs in the DM itself.
#[tokio::test]
async fn a_coach_with_an_open_dm_gets_their_routines_there() {
    let d = desk("dm").await;
    let alex = d.sharer("Alex Tremblay").await;
    let about_alex = d.routine(About::Athlete(alex.id), ALEX_WEEK).await;
    let fire_at = d.reread(&about_alex).await.next_fire.unwrap();
    let dm = whatsapp_dm(
        &d.fx,
        d.coach.id,
        d.coach.tenant,
        fire_at - Elapsed::hours(2),
    )
    .await;

    let outcomes = d.fire(&about_alex).await;

    assert_eq!(
        outcomes,
        [WakeOutcome::Posted(PostSurface::Channel(
            ChannelType::WhatsApp
        ))],
        "bug: a routine about an athlete was not delivered on the coach's open DM"
    );
    let asked = asked_for(&d.fx, d.coach.id);
    assert_eq!(asked.len(), 1, "bug: one firing ran other than one turn");
    assert_ne!(
        asked[0].conversation_id, dm,
        "bug: the turn about the athlete ran in the coach's own DM conversation, off the seat \
         that gates every read on the athlete's consent"
    );
    assert_eq!(
        d.threads().await,
        [alex.id],
        "bug: the turn did not run in the coach's thread about the athlete"
    );
    let sent_about_alex = d.fx.channel.sent.lock().unwrap().len();
    assert!(
        sent_about_alex > 0,
        "bug: the stored reply was not sent on the coach's DM"
    );

    // A roster routine is written from what the platform read: it runs in
    // the DM's own conversation, as the morning brief does.
    let about_roster = d.routine(About::Roster, WHO_TRAINED_LESS).await;
    d.fire(&about_roster).await;
    let roster_turns: Vec<_> = asked_for(&d.fx, d.coach.id)
        .into_iter()
        .filter(|turn| turn.tools == ToolOffer::None)
        .collect();
    assert_eq!(
        roster_turns
            .iter()
            .map(|turn| (turn.conversation_id.as_str(), turn.surface))
            .collect::<Vec<_>>(),
        [(dm.as_str(), PostSurface::Channel(ChannelType::WhatsApp))],
        "bug: a roster routine did not run in the coach's open DM"
    );
    assert!(
        d.fx.channel.sent.lock().unwrap().len() > sent_about_alex,
        "bug: the roster routine's reply was not sent on the DM"
    );
}
