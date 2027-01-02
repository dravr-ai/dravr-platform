// ABOUTME: GET, PATCH and DELETE /api/routines: the built-ins listed beside what the owner built, and what each allows
// ABOUTME: Pins the limit's 409, another user's 404, a built-in paused in place of deleted, and one set of routines across tenants

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! carnet#1793: a person's routines as Settings reads and changes them.
//!
//! Routines are created the way a confirmed card creates them (there is no
//! `POST`), then read and changed through the router.
#![cfg(feature = "client-messaging")]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use std::sync::Arc;

use axum::Router;
use dravr_tronc::dates::{Timestamp, Weekday};
use pierre_core::models::BREAK_BASELINE_PURPOSE;
use pierre_core::models::{
    ActivityFilter, CheckInCadence, CustomDraft, LeftOut, Routine, RoutineKind, RoutineScope,
    RoutineState, RoutineTrigger, RunOutcome, Schedule, SportFamily, TenantId, Weekdays,
    GROUP_DIGEST_HOUR, MAX_ACTIVE_CUSTOM_ROUTINES, MORNING_BRIEF_HOUR,
};
use pierre_database::backends::factory::DatabaseBackend;
use pierre_database::repositories::{
    ConsentEventKind, NewBuiltinRoutine, NewGroupRoutine, NewRoutineRun,
};
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_mcp_server::routes::user_routines::UserRoutinesRoutes;
use pierre_services::break_nudge::{self, ConfirmedCard};
use pierre_services::coach_sharing::self_coached;
use pierre_services::user_routines::{self, About, Owner, Written};
use pierre_tool_runtime::first_party_tools::EXTERNAL_TRANSPORT_REASON;
use serde_json::{json, Value};
use uuid::Uuid;

use crate::common;
use crate::helpers::axum_test::AxumTestRequest;
use crate::helpers::coach_roster_fixtures::{get, person, Person};

const LEGS: &str = "Ask me how my legs feel before I look at the plan.";

struct Desk {
    res: Arc<ServerContext>,
    router: Router,
    me: Person,
}

async fn desk(tag: &str) -> Desk {
    let res = common::create_test_server_resources().await.unwrap();
    let router = UserRoutinesRoutes::routes(Arc::clone(&res));
    let me = person(&res, &format!("robin@{tag}.test"), "Robin").await;
    Desk { res, router, me }
}

impl Desk {
    /// Confirm a daily 07:00 routine for `who`, acting in `acting`, as its
    /// card does.
    async fn confirm_in(&self, who: &Person, acting: TenantId, title: &str) -> Written {
        let repos = &self.res.common.repos;
        let draft = CustomDraft::try_new(
            Weekdays::EVERY_DAY,
            7,
            LEGS,
            Some(title),
            RoutineScope::Me,
            true,
        )
        .expect("bug: a valid routine was refused");
        let owner = Owner::resolve(repos, who.id, acting).await.unwrap();
        user_routines::create(repos, None, owner, &draft, About::Me, Timestamp::now())
            .await
            .unwrap()
    }

    /// A routine `self.me` built, titled `title`.
    async fn built(&self, title: &str) -> Routine {
        match self.confirm_in(&self.me, self.me.tenant, title).await {
            Written::Done(routine) => *routine,
            other => panic!("bug: a routine under the limit was not created: {other:?}"),
        }
    }

    /// A routine `self.me` built to run after each ride of ninety minutes or
    /// more, as its card creates it.
    async fn built_after_rides(&self) -> Routine {
        let repos = &self.res.common.repos;
        let filter = ActivityFilter::try_new(Some(SportFamily::Cycling), Some(90))
            .expect("bug: a filter in range was refused");
        let draft = CustomDraft::try_after_activity(
            filter,
            "Tell me whether I fuelled enough for this ride.",
            Some("Fuelling check"),
            RoutineScope::Me,
            false,
        )
        .expect("bug: a valid routine was refused");
        let owner = Owner::resolve(repos, self.me.id, self.me.tenant)
            .await
            .unwrap();
        match user_routines::create(repos, None, owner, &draft, About::Me, Timestamp::now())
            .await
            .unwrap()
        {
            Written::Done(routine) => *routine,
            other => panic!("bug: a routine under the limit was not created: {other:?}"),
        }
    }

    /// The caller's check-in, on the daily cadence.
    async fn check_in(&self) -> Routine {
        let repos = &self.res.common.repos;
        repos
            .check_in_preferences
            .set_check_in_cadence(
                self.me.tenant,
                self.me.id,
                CheckInCadence::Daily,
                Timestamp::now(),
            )
            .await
            .unwrap();
        self.builtin(RoutineKind::CheckIn).await
    }

    /// The caller's morning brief, as the engine gives a coach theirs.
    async fn brief(&self) -> Routine {
        self.res
            .common
            .repos
            .routines
            .ensure_builtin_routine(&NewBuiltinRoutine {
                tenant_id: self.me.tenant,
                owner: self.me.id,
                kind: RoutineKind::MorningBrief,
                scope: RoutineScope::Roster,
                trigger: RoutineTrigger::Schedule(
                    Schedule::try_new(Weekdays::EVERY_DAY, MORNING_BRIEF_HOUR).unwrap(),
                ),
                at: Timestamp::now(),
            })
            .await
            .unwrap();
        self.builtin(RoutineKind::MorningBrief).await
    }

    async fn builtin(&self, kind: RoutineKind) -> Routine {
        self.res
            .common
            .repos
            .routines
            .builtin_routine(self.me.tenant, self.me.id, kind)
            .await
            .unwrap()
            .expect("bug: a built-in just written reads back as none")
    }

    async fn stored(&self, routine: &Routine) -> Option<Routine> {
        self.res
            .common
            .repos
            .routines
            .routine(routine.tenant_id, routine.id)
            .await
            .unwrap()
    }

    async fn list(&self, auth: &str) -> Value {
        let (status, body) = get(&self.router, "/api/routines", auth).await;
        assert_eq!(status, 200, "bug: the list was refused: {body}");
        body
    }

    async fn patch(&self, id: Uuid, auth: &str, body: &Value) -> (u16, Value) {
        let response = AxumTestRequest::patch(&format!("/api/routines/{id}"))
            .header("authorization", auth)
            .json(body)
            .send(self.router.clone())
            .await;
        (response.status(), parsed(&response.body_text()))
    }

    async fn delete(&self, id: Uuid, auth: &str) -> (u16, Value) {
        let response = AxumTestRequest::delete(&format!("/api/routines/{id}"))
            .header("authorization", auth)
            .send(self.router.clone())
            .await;
        (response.status(), parsed(&response.body_text()))
    }
}

fn parsed(body: &str) -> Value {
    serde_json::from_str(body).unwrap_or_else(|_| Value::String(body.to_owned()))
}

/// The row of the list for `id`.
fn row(list: &Value, id: Uuid) -> &Value {
    list["routines"]
        .as_array()
        .expect("bug: the list carries no routines array")
        .iter()
        .find(|routine| routine["id"] == id.to_string())
        .unwrap_or_else(|| panic!("bug: routine {id} is missing from the list: {list}"))
}

fn kinds(list: &Value) -> Vec<&str> {
    list["routines"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|routine| routine["kind"].as_str())
        .collect()
}

#[tokio::test]
async fn the_list_shows_the_built_ins_beside_what_the_owner_built() {
    let d = desk("list").await;
    let built = d.built("Legs check").await;
    let check_in = d.check_in().await;
    let brief = d.brief().await;
    d.res
        .common
        .repos
        .users
        .set_timezone(d.me.id, "America/Montreal")
        .await
        .unwrap();

    let list = d.list(&d.me.auth).await;

    assert_eq!(
        kinds(&list),
        ["check_in", "morning_brief", "custom"],
        "bug: the built-ins are not listed first, beside what the owner built"
    );
    assert_eq!(
        (&list["active_custom"], &list["max_active_custom"]),
        (&json!(1), &json!(MAX_ACTIVE_CUSTOM_ROUTINES)),
        "bug: the list does not say where its owner stands against the limit"
    );
    let mine = row(&list, built.id);
    assert_eq!(
        json!({
            "title": mine["title"], "instruction": mine["instruction"], "scope": mine["scope"],
            "state": mine["state"], "days": mine["days"], "hour": mine["hour"],
            "zone": mine["zone"], "asks": mine["asks"], "push": mine["push"],
        }),
        json!({
            "title": "Legs check", "instruction": LEGS, "scope": "me", "state": "active",
            "days": ["mon", "tue", "wed", "thu", "fri", "sat", "sun"], "hour": 7,
            "zone": "America/Montreal", "asks": true, "push": true,
        }),
        "bug: a built routine is not listed as its owner confirmed it"
    );
    assert_eq!(
        mine["controls"],
        json!({
            "pause": true, "resume": false, "days": true, "hour": true, "event": false,
            "instruction": true, "push": true, "delete": true,
        }),
        "bug: an active routine its owner built does not allow what it should"
    );
    assert!(
        mine["next_run"].is_string() && mine["last_run"].is_null(),
        "bug: a routine just confirmed has no next run, or a run it never made: {mine}"
    );
    let check_in = row(&list, check_in.id);
    assert_eq!(
        (
            &check_in["title"],
            &check_in["instruction"],
            &check_in["hour"]
        ),
        (&Value::Null, &Value::Null, &json!(8)),
        "bug: a built-in carries a title or an instruction, or the wrong hour"
    );
    assert_eq!(
        check_in["controls"],
        json!({
            "pause": true, "resume": false, "days": false, "hour": false, "event": false,
            "instruction": false, "push": false, "delete": false,
        }),
        "bug: the check-in offers a control its cadence setting owns"
    );
    assert_eq!(
        row(&list, brief.id)["controls"],
        json!({
            "pause": true, "resume": false, "days": false, "hour": true, "event": false,
            "instruction": false, "push": false, "delete": false,
        }),
        "bug: the brief does not offer exactly a pause and an hour"
    );
}

#[tokio::test]
async fn the_list_says_when_each_last_ran_and_how_it_ended() {
    let d = desk("ran").await;
    let built = d.built("Legs check").await;
    let ran_at = Timestamp::from_epoch_millis(Timestamp::now().epoch_millis()).unwrap();
    d.res
        .common
        .repos
        .routine_runs
        .record_run(&NewRoutineRun {
            routine: &built,
            slot: ran_at,
            ran_at,
            outcome: RunOutcome::Empty,
            items: &[],
            left_out: LeftOut::default(),
        })
        .await
        .unwrap();

    let list = d.list(&d.me.auth).await;

    let last_run = &row(&list, built.id)["last_run"];
    assert_eq!(
        last_run["outcome"], "empty",
        "bug: a run that found nothing is not listed as empty: {last_run}"
    );
    let listed: Timestamp = last_run["ran_at"]
        .as_str()
        .expect("bug: the last run carries no time")
        .parse()
        .expect("bug: the last run's time is not RFC 3339");
    assert_eq!(
        listed, ran_at,
        "bug: the list names another time than the run's"
    );
}

#[tokio::test]
async fn deleting_the_check_in_pauses_it_and_sets_the_cadence_off() {
    let d = desk("checkin").await;
    let check_in = d.check_in().await;

    let (status, body) = d.delete(check_in.id, &d.me.auth).await;

    assert_eq!(status, 200, "bug: pausing the check-in was refused: {body}");
    assert_eq!(
        (&body["removed"], &body["routine"]["state"]),
        (&json!(false), &json!("paused")),
        "bug: a deleted check-in is not answered as paused in place: {body}"
    );
    let cadence = d
        .res
        .common
        .repos
        .check_in_preferences
        .check_in_cadence(d.me.tenant, d.me.id)
        .await
        .unwrap();
    assert_eq!(
        cadence,
        Some(CheckInCadence::Off),
        "bug: pausing the check-in from Routines left its cadence on"
    );
    assert_eq!(
        d.stored(&check_in).await.map(|routine| routine.state),
        Some(RoutineState::Paused),
        "bug: the check-in's row was deleted, or is still active"
    );
}

/// The check-in's days, hour and resume belong to its cadence: asked for
/// here they are sent there, and nothing changes.
#[tokio::test]
async fn resuming_or_moving_the_check_in_is_sent_to_its_cadence() {
    let d = desk("cadence").await;
    let check_in = d.check_in().await;
    for body in [
        json!({"paused": false}),
        json!({"hour": 9}),
        json!({"days": ["mon"]}),
    ] {
        let (status, refused) = d.patch(check_in.id, &d.me.auth, &body).await;
        assert_eq!(
            (status, &refused["details"]["reason"]),
            (409, &json!("use_check_in_cadence")),
            "bug: {body} on the check-in was not sent to its cadence: {refused}"
        );
    }
    assert_eq!(
        d.stored(&check_in).await,
        Some(check_in.clone()),
        "bug: a refused change still touched the check-in"
    );

    let (status, paused) = d
        .patch(check_in.id, &d.me.auth, &json!({"paused": true}))
        .await;
    assert_eq!(
        (status, &paused["state"], &paused["controls"]["resume"]),
        (200, &json!("paused"), &json!(false)),
        "bug: the check-in could not be paused from Routines: {paused}"
    );
}

#[tokio::test]
async fn deleting_the_brief_pauses_it() {
    let d = desk("brief").await;
    let brief = d.brief().await;

    let (status, body) = d.delete(brief.id, &d.me.auth).await;

    assert_eq!(status, 200, "bug: pausing the brief was refused: {body}");
    assert_eq!(
        (
            &body["removed"],
            &body["routine"]["state"],
            &body["routine"]["controls"]["resume"]
        ),
        (&json!(false), &json!("paused"), &json!(true)),
        "bug: a deleted brief is not answered as paused in place: {body}"
    );
    assert_eq!(
        d.stored(&brief).await.map(|routine| routine.state),
        Some(RoutineState::Paused),
        "bug: the brief's row was deleted, so the engine would create it again"
    );

    let (status, resumed) = d
        .patch(brief.id, &d.me.auth, &json!({"paused": false, "hour": 6}))
        .await;
    assert_eq!(
        (status, &resumed["state"], &resumed["hour"]),
        (200, &json!("active"), &json!(6)),
        "bug: the brief could not be resumed and moved from Routines: {resumed}"
    );
    let (status, refused) = d
        .patch(brief.id, &d.me.auth, &json!({"instruction": LEGS}))
        .await;
    assert_eq!(
        status, 400,
        "bug: the brief accepted an instruction it never runs: {refused}"
    );
}

#[tokio::test]
async fn an_hour_before_five_is_a_bad_request() {
    let d = desk("hour").await;
    let built = d.built("Legs check").await;
    let brief = d.brief().await;

    for (routine, hour) in [(&built, 4), (&built, 24), (&brief, 4)] {
        let (status, body) = d
            .patch(routine.id, &d.me.auth, &json!({"hour": hour}))
            .await;
        assert_eq!(
            status, 400,
            "bug: hour {hour} was accepted on a {} routine: {body}",
            routine.kind
        );
    }
    for body in [
        json!({"days": []}),
        json!({"instruction": "too short"}),
        json!({"title": "t".repeat(61)}),
    ] {
        let (status, refused) = d.patch(built.id, &d.me.auth, &body).await;
        assert_eq!(status, 400, "bug: {body} was accepted: {refused}");
    }
    assert_eq!(
        d.stored(&built).await,
        Some(built.clone()),
        "bug: a refused change still touched the routine"
    );

    let (status, moved) = d
        .patch(
            built.id,
            &d.me.auth,
            &json!({"hour": 5, "days": ["sat", "sun"]}),
        )
        .await;
    assert_eq!(
        (status, &moved["hour"], &moved["days"]),
        (200, &json!(5), &json!(["sat", "sun"])),
        "bug: the earliest hour and a weekend were not accepted: {moved}"
    );
}

#[tokio::test]
async fn another_users_routine_is_not_found() {
    let d = desk("other").await;
    let built = d.built("Legs check").await;
    let other = person(&d.res, "sam@other.test", "Sam").await;

    let (patched, _) = d
        .patch(built.id, &other.auth, &json!({"paused": true}))
        .await;
    let (deleted, _) = d.delete(built.id, &other.auth).await;
    let (unknown, _) = d.delete(Uuid::new_v4(), &d.me.auth).await;

    assert_eq!(
        (patched, deleted, unknown),
        (404, 404, 404),
        "bug: someone else's routine answers otherwise than one that does not exist"
    );
    assert_eq!(
        d.stored(&built).await,
        Some(built.clone()),
        "bug: another user changed or deleted the routine"
    );
    assert!(
        kinds(&d.list(&other.auth).await).is_empty(),
        "bug: another user's list shows a routine that is not theirs"
    );
}

#[tokio::test]
async fn resuming_at_the_limit_answers_conflict() {
    let d = desk("limit").await;
    let first = d.built("First").await;
    let (status, paused) = d
        .patch(first.id, &d.me.auth, &json!({"paused": true}))
        .await;
    assert_eq!(
        (status, &paused["state"], &paused["next_run"]),
        (200, &json!("paused"), &Value::Null),
        "bug: a paused routine still has a next run: {paused}"
    );
    for n in 0..MAX_ACTIVE_CUSTOM_ROUTINES {
        d.built(&format!("Routine {n}")).await;
    }
    assert!(
        matches!(
            d.confirm_in(&d.me, d.me.tenant, "One too many").await,
            Written::AtLimit { active } if active == MAX_ACTIVE_CUSTOM_ROUTINES
        ),
        "bug: a confirmed card created a routine past the limit"
    );

    let (status, refused) = d
        .patch(first.id, &d.me.auth, &json!({"paused": false}))
        .await;

    assert_eq!(
        status, 409,
        "bug: a resume past the limit was accepted: {refused}"
    );
    assert_eq!(
        refused["details"],
        json!({
            "reason": "routine_limit",
            "active": MAX_ACTIVE_CUSTOM_ROUTINES,
            "max": MAX_ACTIVE_CUSTOM_ROUTINES,
        }),
        "bug: the refusal does not name the limit"
    );
    assert_eq!(
        d.stored(&first).await.map(|routine| routine.state),
        Some(RoutineState::Paused),
        "bug: the refused resume changed the routine"
    );
    assert_eq!(
        d.list(&d.me.auth).await["active_custom"],
        json!(MAX_ACTIVE_CUSTOM_ROUTINES),
        "bug: the list counts other than the active routines"
    );
}

#[tokio::test]
async fn a_reword_keeps_the_next_run_and_a_resume_schedules_it_again() {
    let d = desk("edit").await;
    let built = d.built("Legs check").await;
    let before = d.list(&d.me.auth).await;
    let next_run = row(&before, built.id)["next_run"].clone();

    let reworded = "Ask me how my legs feel today, then stop.";
    let (status, edited) = d
        .patch(
            built.id,
            &d.me.auth,
            &json!({"instruction": reworded, "title": "Legs", "push": false}),
        )
        .await;
    assert_eq!(
        status, 200,
        "bug: rewording a routine was refused: {edited}"
    );
    assert_eq!(
        json!([
            edited["instruction"],
            edited["title"],
            edited["push"],
            edited["next_run"]
        ]),
        json!([reworded, "Legs", false, next_run]),
        "bug: a reword did not store, or moved the firing the routine was waiting for"
    );

    d.patch(built.id, &d.me.auth, &json!({"paused": true}))
        .await;
    let (status, resumed) = d
        .patch(built.id, &d.me.auth, &json!({"paused": false}))
        .await;
    assert_eq!(
        (status, &resumed["state"]),
        (200, &json!("active")),
        "bug: a routine under the limit could not be resumed: {resumed}"
    );
    assert!(
        resumed["next_run"].is_string(),
        "bug: a resumed routine has no next run until the engine reconciles: {resumed}"
    );
}

#[tokio::test]
async fn deleting_a_built_routine_removes_it_from_the_list() {
    let d = desk("delete").await;
    let built = d.built("Legs check").await;

    let (status, body) = d.delete(built.id, &d.me.auth).await;

    assert_eq!(
        (status, &body["removed"], &body["routine"]),
        (200, &json!(true), &Value::Null),
        "bug: deleting a built routine did not answer that it is gone: {body}"
    );
    let list = d.list(&d.me.auth).await;
    assert!(
        kinds(&list).is_empty() && list["active_custom"] == json!(0),
        "bug: a deleted routine is still listed or counted: {list}"
    );
    assert_eq!(
        d.delete(built.id, &d.me.auth).await.0,
        404,
        "bug: deleting it a second time did not answer not found"
    );
}

/// Make `user_id` a member of `tenant_id`, a tenant someone else owns.
async fn join(res: &ServerContext, tenant_id: TenantId, user_id: Uuid) {
    const INSERT: &str = "INSERT INTO tenant_users \
                          (id, tenant_id, user_id, role, invited_at, joined_at) \
                          VALUES ($1, $2, $3, 'member', $4, $5)";
    let row_id = Uuid::new_v4();
    let now = Timestamp::now();
    match res.agent.database.backend() {
        DatabaseBackend::SQLite(db) => {
            sqlx::query(INSERT)
                .bind(row_id.to_string())
                .bind(tenant_id.to_string())
                .bind(user_id.to_string())
                .bind(now.to_rfc3339())
                .bind(now.to_rfc3339())
                .execute(db.pool())
                .await
                .unwrap();
        }
        #[cfg(feature = "postgresql")]
        DatabaseBackend::PostgreSQL(db) => {
            sqlx::query(INSERT)
                .bind(row_id)
                .bind(tenant_id.as_uuid())
                .bind(user_id)
                .bind(now)
                .bind(now)
                .execute(db.pool())
                .await
                .unwrap();
        }
    }
}

/// Someone who belongs to two tenants confirms a card while acting in the
/// second. The routine is filed at home, so it is listed, counted against
/// one limit and changed whichever tenant their session acts in.
#[tokio::test]
async fn a_routine_confirmed_in_another_tenant_lives_at_home_and_is_listed_from_either() {
    let d = desk("tenants").await;
    let host = person(&d.res, "host@elsewhere.test", "Host").await;
    join(&d.res, host.tenant, d.me.id).await;
    let user = d
        .res
        .common
        .repos
        .users
        .get_global(d.me.id)
        .await
        .unwrap()
        .expect("bug: the caller's account is gone");
    let acting_elsewhere = format!(
        "Bearer {}",
        d.res
            .auth
            .auth_manager
            .generate_token_with_tenant(
                &user,
                &d.res.auth.jwks_manager,
                Some(host.tenant.to_string()),
            )
            .unwrap()
    );

    let Written::Done(built) = d.confirm_in(&d.me, host.tenant, "Away routine").await else {
        panic!("bug: a routine confirmed while acting in a second tenant was not created");
    };
    assert_eq!(
        built.tenant_id, d.me.tenant,
        "bug: a routine was filed under the tenant its owner was acting in, not their home"
    );

    for (session, auth) in [
        ("home", &d.me.auth),
        ("the second tenant", &acting_elsewhere),
    ] {
        let list = d.list(auth).await;
        assert_eq!(
            (kinds(&list), &list["active_custom"]),
            (vec!["custom"], &json!(1)),
            "bug: a session acting in {session} does not list and count the routine once"
        );
    }
    let (status, paused) = d
        .patch(built.id, &acting_elsewhere, &json!({"paused": true}))
        .await;
    assert_eq!(
        (status, &paused["state"]),
        (200, &json!("paused")),
        "bug: the routine cannot be changed from a session acting in the second tenant: {paused}"
    );
    assert!(
        kinds(&d.list(&host.auth).await).is_empty(),
        "bug: the second tenant's owner sees a member's routine"
    );
}

/// A group's weekly digest is the group's, set by its digest mode: its
/// routine is not among its owner's routines, and cannot be reached to pause,
/// change or delete.
#[tokio::test]
async fn a_groups_digest_routine_is_not_in_its_owners_list() {
    let d = desk("group-digest").await;
    let built = d.built("Legs check").await;
    let routines = &d.res.common.repos.routines;
    let group = Uuid::new_v4();
    routines
        .ensure_group_routine(&NewGroupRoutine {
            tenant_id: d.me.tenant,
            owner: d.me.id,
            kind: RoutineKind::GroupDigest,
            group,
            schedule: Schedule::try_new(Weekdays::of(&[Weekday::Mon]), GROUP_DIGEST_HOUR).unwrap(),
            at: Timestamp::now(),
        })
        .await
        .unwrap();
    let digest = routines
        .group_routines(d.me.tenant, RoutineKind::GroupDigest)
        .await
        .unwrap()
        .pop()
        .expect("the group's routine");

    let list = d.list(&d.me.auth).await;

    assert_eq!(
        kinds(&list),
        ["custom"],
        "bug: a group's digest routine is listed to its owner"
    );
    assert_eq!(
        row(&list, built.id)["id"],
        json!(built.id.to_string()),
        "bug: hiding the group's digest hid what the owner built"
    );
    let (paused, body) = d
        .patch(digest.id, &d.me.auth, &json!({"paused": true}))
        .await;
    assert_eq!(
        paused, 404,
        "bug: a group's digest routine could be reached to pause it: {body}"
    );
    let (deleted, body) = d.delete(digest.id, &d.me.auth).await;
    assert_eq!(
        deleted, 404,
        "bug: a group's digest routine could be reached to delete it: {body}"
    );
}

/// The commitment verdict follows the athlete's commitments: its routine is
/// not among their routines, and cannot be reached to pause or delete, which
/// would be a control they do not have today.
#[tokio::test]
async fn the_commitment_verdicts_routine_is_not_in_the_list() {
    let d = desk("verdict").await;
    let built = d.built("Legs check").await;
    let routines = &d.res.common.repos.routines;
    routines
        .wake_commitment_verdict(d.me.tenant, d.me.id, Timestamp::now())
        .await
        .unwrap();
    let verdict = d.builtin(RoutineKind::CommitmentVerdict).await;

    let list = d.list(&d.me.auth).await;

    assert_eq!(
        kinds(&list),
        ["custom"],
        "bug: the commitment verdict's routine is listed to its owner"
    );
    assert_eq!(
        row(&list, built.id)["id"],
        json!(built.id.to_string()),
        "bug: hiding the verdict's routine hid what the owner built"
    );
    let (paused, body) = d
        .patch(verdict.id, &d.me.auth, &json!({"paused": true}))
        .await;
    assert_eq!(
        paused, 404,
        "bug: the verdict's routine could be reached to pause it: {body}"
    );
    let (deleted, body) = d.delete(verdict.id, &d.me.auth).await;
    assert_eq!(
        deleted, 404,
        "bug: the verdict's routine could be reached to delete it: {body}"
    );
}

/// The reaction to a synced workout has no control of its own: its routine
/// is not listed, and cannot be reached to pause, change or delete.
#[tokio::test]
async fn the_reactions_own_routine_is_not_in_the_list() {
    let d = desk("reaction").await;
    let built = d.built("Legs check").await;
    d.res
        .common
        .repos
        .routines
        .ensure_builtin_routine(&NewBuiltinRoutine {
            tenant_id: d.me.tenant,
            owner: d.me.id,
            kind: RoutineKind::ActivityLanded,
            scope: RoutineScope::Me,
            trigger: RoutineTrigger::ActivityLanded(ActivityFilter::default()),
            at: Timestamp::now(),
        })
        .await
        .unwrap();
    let reaction = d.builtin(RoutineKind::ActivityLanded).await;

    let list = d.list(&d.me.auth).await;

    assert_eq!(
        kinds(&list),
        ["custom"],
        "bug: the reaction's routine is listed to its owner"
    );
    assert_eq!(
        row(&list, built.id)["id"],
        json!(built.id.to_string()),
        "bug: hiding the reaction hid what the owner built"
    );
    let (paused, body) = d
        .patch(reaction.id, &d.me.auth, &json!({"paused": true}))
        .await;
    assert_eq!(
        paused, 404,
        "bug: the reaction's routine could be reached to pause it: {body}"
    );
    let (deleted, body) = d.delete(reaction.id, &d.me.auth).await;
    assert_eq!(
        deleted, 404,
        "bug: the reaction's routine could be reached to delete it: {body}"
    );
    assert_eq!(
        d.stored(&reaction).await,
        Some(reaction),
        "bug: a refused change still touched the reaction's routine"
    );
}

/// A routine that runs after an activity is listed with its filter and no
/// day, hour or next run; its filter can be changed, and what makes it fire
/// cannot.
#[tokio::test]
async fn an_event_routine_lists_its_filter_and_refuses_an_hour() {
    let d = desk("event").await;
    let scheduled = d.built("Legs check").await;
    let fuelling = d.built_after_rides().await;

    let list = d.list(&d.me.auth).await;

    let mine = row(&list, fuelling.id);
    assert_eq!(
        json!({
            "kind": mine["kind"], "trigger": mine["trigger"], "event": mine["event"],
            "days": mine["days"], "hour": mine["hour"], "next_run": mine["next_run"],
            "state": mine["state"],
        }),
        json!({
            "kind": "custom", "trigger": "activity",
            "event": {"sport": "cycling", "min_minutes": 90},
            "days": [], "hour": null, "next_run": null, "state": "active",
        }),
        "bug: a routine that runs after an activity is not listed by its filter alone"
    );
    assert_eq!(
        mine["controls"],
        json!({
            "pause": true, "resume": false, "days": false, "hour": false, "event": true,
            "instruction": true, "push": true, "delete": true,
        }),
        "bug: an event routine offers a day or an hour, or no way to change its filter"
    );
    let other = row(&list, scheduled.id);
    assert_eq!(
        (
            &other["trigger"],
            &other["event"],
            &other["controls"]["event"]
        ),
        (&json!("schedule"), &Value::Null, &json!(false)),
        "bug: a scheduled routine is listed as fired by an activity"
    );
    assert_eq!(
        list["active_custom"],
        json!(2),
        "bug: an event routine does not count toward the limit on active ones"
    );

    for body in [json!({"hour": 7}), json!({"days": ["mon"]})] {
        let (status, refused) = d.patch(fuelling.id, &d.me.auth, &body).await;
        assert_eq!(
            (status, &refused["details"]["reason"]),
            (400, &json!("trigger_fixed")),
            "bug: {body} was not refused on a routine an activity fires: {refused}"
        );
    }
    let on_a_schedule = json!({"event": {"sport": "running", "min_minutes": null}});
    let (status, refused) = d.patch(scheduled.id, &d.me.auth, &on_a_schedule).await;
    assert_eq!(
        (status, &refused["details"]["reason"]),
        (400, &json!("trigger_fixed")),
        "bug: an activity filter was accepted on a scheduled routine: {refused}"
    );
    let too_short = json!({"event": {"sport": null, "min_minutes": 5}});
    let (status, refused) = d.patch(fuelling.id, &d.me.auth, &too_short).await;
    assert_eq!(
        status, 400,
        "bug: a shortest activity of five minutes was accepted: {refused}"
    );
    assert_eq!(
        d.stored(&fuelling).await,
        Some(fuelling.clone()),
        "bug: a refused change still touched the routine"
    );

    let runs = json!({"event": {"sport": "running", "min_minutes": null}, "title": "Run check"});
    let (status, moved) = d.patch(fuelling.id, &d.me.auth, &runs).await;
    assert_eq!(
        (status, &moved["event"], &moved["title"], &moved["trigger"]),
        (
            200,
            &json!({"sport": "running", "min_minutes": null}),
            &json!("Run check"),
            &json!("activity")
        ),
        "bug: an event routine's filter and name were not changed: {moved}"
    );
    let stored = d.stored(&fuelling).await.expect("bug: the routine is gone");
    assert_eq!(
        (stored.trigger, stored.next_fire),
        (
            Some(RoutineTrigger::ActivityLanded(
                ActivityFilter::try_new(Some(SportFamily::Running), None).unwrap()
            )),
            None
        ),
        "bug: the stored routine did not take the filter, or was given a firing"
    );
}

// ── Routines a human coach built about their athletes (carnet#1886) ─────────

/// `self.me` as the human coach of a group holding the athlete `name`,
/// sharing with them or not, and a routine about that athlete.
async fn coach_routine_about(desk: &Desk, name: &str, shares: bool) -> (Person, Uuid, Routine) {
    use crate::helpers::coach_roster_fixtures::{coached_group, group_agent, join};

    let res = &desk.res;
    let repos = &res.common.repos;
    repos
        .users
        .set_manages_roster(desk.me.id, true)
        .await
        .unwrap();
    let agent = group_agent(res, &desk.me).await;
    let group = coached_group(res, desk.me.tenant, desk.me.id, &agent, "Squad").await;
    let email = format!("{}@{}.test", name.to_lowercase(), desk.me.id.simple());
    let athlete = person(res, &email, name).await;
    join(res, group, athlete.id, athlete.tenant, shares).await;
    let draft = CustomDraft::try_new(
        Weekdays::EVERY_DAY,
        7,
        "Summarise the last seven days and tell me the one thing to raise.",
        Some("Weekly look"),
        RoutineScope::Athlete,
        false,
    )
    .expect("bug: a valid routine about an athlete was refused");
    let owner = Owner::resolve(repos, desk.me.id, desk.me.tenant)
        .await
        .unwrap();
    let created = user_routines::create(
        repos,
        None,
        owner,
        &draft,
        About::Athlete(athlete.id),
        Timestamp::now(),
    )
    .await
    .unwrap();
    let Written::Done(routine) = created else {
        panic!("bug: a routine about an athlete on the roster was not created: {created:?}");
    };
    (athlete, group, *routine)
}

/// The row of `routine` in the caller's list.
async fn listed_row(desk: &Desk, routine: &Routine) -> Value {
    let (status, body) = get(&desk.router, "/api/routines", &desk.me.auth).await;
    assert_eq!(status, 200, "{body}");
    body["routines"]
        .as_array()
        .expect("bug: the list carries no routines")
        .iter()
        .find(|row| row["id"] == routine.id.to_string())
        .cloned()
        .unwrap_or_else(|| panic!("bug: the routine is not listed: {body}"))
}

/// The list names the athlete a routine is about, and is the same list
/// whether or not that athlete shares anything with the coach.
#[tokio::test]
async fn a_routine_about_an_athlete_lists_their_name_and_never_whether_they_share() {
    let sharing = desk("subject-shares").await;
    let (alex, _, routine) = coach_routine_about(&sharing, "Alex", true).await;
    let row = listed_row(&sharing, &routine).await;
    assert_eq!(
        (row["scope"].as_str(), &row["subject"]),
        (
            Some("athlete"),
            &json!({ "athlete_user_id": alex.id.to_string(), "name": "Alex" })
        ),
        "bug: a routine about an athlete does not list who it is about: {row}"
    );
    assert_eq!(
        row["asks"], false,
        "bug: a routine about an athlete asks a question"
    );

    let not_sharing = desk("subject-does-not-share").await;
    let (ben, _, other) = coach_routine_about(&not_sharing, "Alex", false).await;
    let silent = listed_row(&not_sharing, &other).await;
    // Everything but this run's own ids and instants is equal: no field of
    // the row moves with what the athlete shares.
    let comparable = |row: &Value, athlete: &Person| {
        let mut row = row.clone();
        let fields = row.as_object_mut().expect("bug: a row is not an object");
        for own in ["id", "next_run"] {
            fields.remove(own);
        }
        row.to_string()
            .replace(&athlete.id.to_string(), "<athlete>")
    };
    assert_eq!(
        comparable(&silent, &ben),
        comparable(&row, &alex),
        "bug: the list tells an athlete who shares from one who does not"
    );
    for field in ["shares", "sharing", "consent", "readable", "status"] {
        assert!(
            silent.get(field).is_none() && silent["subject"].get(field).is_none(),
            "bug: the list serves a sharing state under `{field}`: {silent}"
        );
    }
}

#[tokio::test]
async fn a_routine_about_an_athlete_off_the_roster_lists_no_name() {
    let desk = desk("subject-left").await;
    let (alex, group, routine) = coach_routine_about(&desk, "Alex", true).await;
    desk.res
        .common
        .repos
        .groups
        .remove_member(&group.to_string(), alex.id)
        .await
        .unwrap();

    let row = listed_row(&desk, &routine).await;

    assert_eq!(
        (
            row["scope"].as_str(),
            &row["subject"],
            row["state"].as_str()
        ),
        (Some("athlete"), &Value::Null, Some("active")),
        "bug: a routine about an athlete who left still names them, or was paused: {row}"
    );
    assert!(
        !row.to_string().contains(&alex.id.to_string()),
        "bug: the row still carries the id of an athlete off the roster: {row}"
    );
    // Whom it is about cannot be patched: the update has no field for it.
    let response = AxumTestRequest::patch(&format!("/api/routines/{}", routine.id))
        .header("authorization", &desk.me.auth)
        .json(&json!({ "scope": "me", "subject": null, "hour": 9 }))
        .send(desk.router.clone())
        .await;
    assert_eq!(response.status(), 200, "{}", response.body_text());
    let after = listed_row(&desk, &routine).await;
    assert_eq!(
        (after["scope"].as_str(), after["hour"].as_u64()),
        (Some("athlete"), Some(9)),
        "bug: a patch changed whom a routine is about: {after}"
    );
}

/// Turn the unusual-break routine on for `who`, as a Turn on on its card
/// does.
async fn nudge_on(desk: &Desk, who: &Person) -> Routine {
    let repos = &desk.res.common.repos;
    let owner = Owner::resolve(repos, who.id, who.tenant).await.unwrap();
    let alone = self_coached(repos, who.id)
        .await
        .unwrap()
        .expect("test setup bug: the athlete shares with a human coach");
    let card = ConfirmedCard {
        hour: 9,
        surface: "web_chat",
        locale: "en",
        wording: "the card as shown",
    };
    break_nudge::turn_on(repos, None, owner, &alone, &card, Timestamp::now())
        .await
        .unwrap()
        .expect("bug: a self-coached athlete could not turn the routine on")
}

/// The caller's consent receipts for the unusual-break routine, as events.
async fn nudge_receipts(desk: &Desk, who: &Person) -> Vec<ConsentEventKind> {
    desk.res
        .common
        .repos
        .routine_consents
        .consent_events(who.tenant, who.id, BREAK_BASELINE_PURPOSE)
        .await
        .unwrap()
        .into_iter()
        .map(|event| event.event)
        .collect()
}

#[tokio::test]
async fn the_nudge_is_listed_and_does_not_count_toward_three() {
    let d = desk("nudge-list").await;
    for n in 0..MAX_ACTIVE_CUSTOM_ROUTINES {
        d.built(&format!("Routine {n}")).await;
    }
    let nudge = nudge_on(&d, &d.me).await;

    let list = d.list(&d.me.auth).await;

    assert_eq!(
        (&list["active_custom"], &list["max_active_custom"]),
        (
            &json!(MAX_ACTIVE_CUSTOM_ROUTINES),
            &json!(MAX_ACTIVE_CUSTOM_ROUTINES)
        ),
        "bug: the unusual-break routine counts toward the limit, or could not be turned on at it"
    );
    let listed = row(&list, nudge.id);
    assert_eq!(
        (
            &listed["kind"],
            &listed["state"],
            &listed["hour"],
            &listed["title"],
            &listed["standing_by"],
        ),
        (
            &json!("baseline_nudge"),
            &json!("active"),
            &json!(9),
            &Value::Null,
            &json!(false),
        ),
        "bug: the unusual-break routine is not listed as itself, on, at its hour: {listed}"
    );
    assert_eq!(
        listed["controls"],
        json!({
            "pause": true, "resume": false, "days": false, "hour": true, "event": false,
            "instruction": false, "push": false, "delete": true,
        }),
        "bug: the routine offers more than a pause, an hour and a delete: {listed}"
    );
    assert_eq!(
        list["baseline_available"],
        json!(false),
        "bug: an athlete who has the routine is pointed to it"
    );
}

#[tokio::test]
async fn a_resume_from_settings_is_refused() {
    let d = desk("nudge-resume").await;
    let nudge = nudge_on(&d, &d.me).await;

    let (status, paused) = d
        .patch(nudge.id, &d.me.auth, &json!({"paused": true}))
        .await;
    assert_eq!(
        (status, &paused["state"], &paused["next_run"]),
        (200, &json!("paused"), &Value::Null),
        "bug: the routine could not be paused from Settings: {paused}"
    );
    assert_eq!(
        (
            &paused["controls"]["resume"],
            &paused["controls"]["pause"],
            &paused["controls"]["hour"]
        ),
        (&json!(false), &json!(false), &json!(false)),
        "bug: a paused routine offers a resume, a second pause or an hour: {paused}"
    );
    assert_eq!(
        nudge_receipts(&d, &d.me).await,
        [ConsentEventKind::Granted, ConsentEventKind::Withdrawn],
        "bug: pausing from Settings did not record the withdrawal"
    );

    for body in [json!({"paused": false}), json!({"hour": 7})] {
        let (status, refused) = d.patch(nudge.id, &d.me.auth, &body).await;
        assert_eq!(
            (status, &refused["details"]["reason"]),
            (409, &json!("needs_card")),
            "bug: {body} on a paused routine was not sent back to its card: {refused}"
        );
    }
    assert_eq!(
        d.stored(&nudge).await.map(|routine| routine.state),
        Some(RoutineState::Paused),
        "bug: a refused resume turned the routine back on with no card"
    );
    assert_eq!(
        nudge_receipts(&d, &d.me).await.len(),
        2,
        "bug: a refused resume, or a second pause, wrote a receipt"
    );
    let (status, _) = d
        .patch(nudge.id, &d.me.auth, &json!({"paused": true}))
        .await;
    assert_eq!(status, 200, "bug: pausing a paused routine is an error");
    assert_eq!(
        nudge_receipts(&d, &d.me).await.len(),
        2,
        "bug: a second pause wrote a second withdrawal"
    );
}

#[tokio::test]
async fn the_hour_can_be_changed_and_days_cannot() {
    let d = desk("nudge-hour").await;
    let nudge = nudge_on(&d, &d.me).await;

    let (status, moved) = d.patch(nudge.id, &d.me.auth, &json!({"hour": 6})).await;
    assert_eq!(
        (status, &moved["hour"], &moved["state"]),
        (200, &json!(6), &json!("active")),
        "bug: the routine's hour could not be moved: {moved}"
    );
    assert!(
        moved["next_run"].is_string(),
        "bug: a routine moved to another hour has no next run: {moved}"
    );
    assert_eq!(
        nudge_receipts(&d, &d.me).await,
        [ConsentEventKind::Granted],
        "bug: moving the hour wrote a receipt: the hour is not what was consented to"
    );
    for body in [
        json!({"days": ["mon"]}),
        json!({"instruction": "Tell me why I stopped training."}),
        json!({"title": "Injury watch"}),
        json!({"push": false}),
    ] {
        let (status, refused) = d.patch(nudge.id, &d.me.auth, &body).await;
        assert_eq!(
            status, 400,
            "bug: {body} was accepted on the unusual-break routine: {refused}"
        );
    }
    for hour in [4, 24] {
        let (status, refused) = d.patch(nudge.id, &d.me.auth, &json!({"hour": hour})).await;
        assert_eq!(status, 400, "bug: hour {hour} was accepted: {refused}");
    }
    assert_eq!(
        d.stored(&nudge)
            .await
            .and_then(|routine| routine.schedule())
            .map(|schedule| (schedule.days(), schedule.hour())),
        Some((Weekdays::EVERY_DAY, 6)),
        "bug: a refused change moved the routine's days or hour"
    );

    // Deleting it is a real delete, which withdraws.
    let (status, removal) = d.delete(nudge.id, &d.me.auth).await;
    assert_eq!(
        (status, &removal["removed"]),
        (200, &json!(true)),
        "bug: the unusual-break routine was paused in place of deleted: {removal}"
    );
    assert_eq!(
        d.stored(&nudge).await,
        None,
        "bug: a deleted routine is still stored"
    );
    assert_eq!(
        nudge_receipts(&d, &d.me).await,
        [ConsentEventKind::Granted, ConsentEventKind::Withdrawn],
        "bug: the receipts did not outlive the routine, or its delete recorded no withdrawal"
    );
}

#[tokio::test]
async fn the_pointer_shows_only_to_a_self_coached_athlete_without_one() {
    use crate::helpers::coach_roster_fixtures::{coach, coached_group, group_agent, join_at};

    let d = desk("nudge-pointer").await;
    assert_eq!(
        d.list(&d.me.auth).await["baseline_available"],
        json!(true),
        "bug: a self-coached athlete with no routine is not pointed to it"
    );

    let nudge = nudge_on(&d, &d.me).await;
    assert_eq!(
        d.list(&d.me.auth).await["baseline_available"],
        json!(false),
        "bug: an athlete who has the routine is still pointed to it"
    );

    // They start sharing with a human coach: the routine stands by.
    let casey = coach(&d.res, "casey@nudge-pointer.test", "Casey Coach").await;
    let agent = group_agent(&d.res, &casey).await;
    let group = coached_group(&d.res, casey.tenant, casey.id, &agent, "Squad").await;
    join_at(&d.res, group, d.me.id, d.me.tenant, true, Timestamp::now()).await;
    let list = d.list(&d.me.auth).await;
    assert_eq!(
        (&row(&list, nudge.id)["standing_by"], &row(&list, nudge.id)["state"]),
        (&json!(true), &json!("active")),
        "bug: the routine of an athlete sharing with a coach is not listed as standing by, still on"
    );

    // Deleted while they share: nobody points a coached athlete to it.
    d.delete(nudge.id, &d.me.auth).await;
    assert_eq!(
        d.list(&d.me.auth).await["baseline_available"],
        json!(false),
        "bug: an athlete who shares with a human coach is pointed to the routine"
    );
}

/// Routines are shown on Dravr's own screens: the owner's API key neither
/// reads nor changes them, and the owner's session does both.
#[tokio::test]
async fn an_api_key_reads_and_changes_no_routine() {
    let d = desk("key").await;
    let built = d.built("Legs check").await;
    let key = common::issue_test_api_key(&d.res.agent.database, d.me.id, "script")
        .await
        .unwrap();
    let pause = json!({ "paused": true });

    let answers = [
        ("read", get(&d.router, "/api/routines", &key).await),
        ("changed", d.patch(built.id, &key, &pause).await),
        ("deleted", d.delete(built.id, &key).await),
    ];

    for (what, (status, body)) in answers {
        assert_eq!(status, 403, "bug: an API key {what} a routine: {body}");
        assert!(
            body.to_string().contains(EXTERNAL_TRANSPORT_REASON),
            "bug: the refusal does not carry its reason: {body}"
        );
        assert!(
            !body.to_string().contains(LEGS),
            "bug: the refusal carries the routine's words: {body}"
        );
    }
    assert_eq!(
        d.stored(&built).await.map(|routine| routine.state),
        Some(RoutineState::Active),
        "bug: a refused request paused or deleted the routine"
    );

    let (status, body) = d.patch(built.id, &d.me.auth, &pause).await;
    assert_eq!(
        (status, &body["state"]),
        (200, &json!("paused")),
        "bug: the owner's own session no longer changes their routine: {body}"
    );
}
