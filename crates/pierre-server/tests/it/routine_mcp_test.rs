// ABOUTME: Routines over MCP for an AI tool a person connected: list, pause or resume, delete, and what the routines did
// ABOUTME: Pins what an outside model may never do or learn: create, reword, the break routine, who stopped sharing, or why

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! carnet#1794: a person's routines as the model they bring reads and steers
//! them. Each case drives `POST /mcp` with a delegated grant, the way an
//! outside client does.
#![cfg(all(feature = "client-messaging", feature = "tools-groups"))]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use std::collections::BTreeSet;
use std::sync::Arc;

use axum::Router;
use dravr_tronc::dates::{Elapsed, Timestamp, Weekday};
use pierre_auth::auth::DelegatedGrant;
use pierre_core::constants::oauth::providers::{COROS, GARMIN, INTERVALS_ICU};
use pierre_core::models::periodization::PhaseKind;
use pierre_core::models::BREAK_BASELINE_PURPOSE;
use pierre_core::models::{
    Activity, ActivityBuilder, ActivityFilter, CheckInCadence, CustomDraft, LeftOut, Routine,
    RoutineKind, RoutineScope, RoutineState, RoutineTrigger, RunOutcome, Schedule, SportType,
    TenantId, Weekdays, GROUP_DIGEST_HOUR, MAX_ACTIVE_CUSTOM_ROUTINES, MORNING_BRIEF_HOUR,
};
use pierre_core::permissions::scopes::OAuthScope;
use pierre_core::transport::{Transport, TransportPolicy};
use pierre_database::backends::factory::DatabaseBackend;
use pierre_database::repositories::{
    HeldAtListing, ListedItem, NewBuiltinRoutine, NewGroupRoutine, NewRoutineRun, RecordedTransport,
};
use pierre_mcp_server::mcp::multitenant::ProviderToolRouter;
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_memory::training_plans::{GoalRace, RacePriority};
use pierre_services::break_nudge::{self, ConfirmedCard};
use pierre_services::coach_sharing::self_coached;
use pierre_services::user_routines::{self, About, Owner, Written};
use pierre_tool_runtime::implementations::routines::{SET_UP_IN_DRAVR, SET_UP_IN_DRAVR_COACH};
use serde_json::{json, Value};
use uuid::Uuid;

use crate::common;
use crate::helpers::axum_test::{AxumTestRequest, AxumTestResponse};
use crate::helpers::coach_roster_fixtures::{
    coach, coached_group, group_agent, join, live_plan, live_plan_stamped, person, phase,
    seed_activities, seed_ride, ymd, Person,
};
use crate::helpers::notify_capture::{capture_notify, named};

const LEGS: &str = "Ask me how my legs feel before I look at the plan.";

/// The four tools of carnet#1794.
const ROUTINE_TOOLS: [&str; 4] = [
    "delete_routine",
    "get_routine_findings",
    "list_routines",
    "set_routine_state",
];

struct Desk {
    res: Arc<ServerContext>,
    app: Router,
}

async fn desk() -> Desk {
    let res = common::create_test_server_resources().await.unwrap();
    let app = ProviderToolRouter::build_http_app(&res);
    Desk { res, app }
}

/// The grant an outside client holds for `who`, acting in `tenant`, with
/// `scopes`.
fn grant_in(res: &ServerContext, who: &Person, tenant: TenantId, scopes: &[OAuthScope]) -> String {
    let scopes: Vec<String> = scopes
        .iter()
        .map(|scope| scope.as_str().to_owned())
        .collect();
    let token = res
        .auth
        .auth_manager
        .generate_oauth_access_token(
            &res.auth.jwks_manager,
            &DelegatedGrant {
                client_id: "mcp_client_test",
                scopes: &scopes,
                audience: None,
            },
            &who.id,
            Some(tenant.to_string()),
        )
        .unwrap();
    format!("Bearer {token}")
}

/// The grant an assistant is given at sign-in: read and write, never admin.
fn grant(res: &ServerContext, who: &Person) -> String {
    grant_in(res, who, who.tenant, &OAuthScope::delegable_grant())
}

async fn rpc(app: &Router, grant: &str, method: &str, params: &Value) -> AxumTestResponse {
    AxumTestRequest::post("/mcp")
        .header("authorization", grant)
        .header("accept", "application/json")
        .json(&json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params }))
        .send(app.clone())
        .await
}

/// The names `tools/list` offers the holder of `grant`.
async fn offered(app: &Router, grant: &str) -> BTreeSet<String> {
    let response = rpc(app, grant, "tools/list", &json!({})).await;
    assert_eq!(response.status(), 200, "{}", response.body_text());
    let listed: Value = response.json();
    listed["result"]["tools"]
        .as_array()
        .unwrap_or_else(|| panic!("bug: tools/list answered no tools: {listed}"))
        .iter()
        .map(|tool| tool["name"].as_str().unwrap().to_owned())
        .collect()
}

/// One `tools/call` over `POST /mcp`, as its JSON-RPC envelope.
pub(crate) async fn call(app: &Router, grant: &str, tool: &str, arguments: Value) -> Value {
    let response = rpc(
        app,
        grant,
        "tools/call",
        &json!({ "name": tool, "arguments": arguments }),
    )
    .await;
    assert_eq!(response.status(), 200, "{tool}: {}", response.body_text());
    response.json()
}

/// What a call that succeeded answered.
fn payload(envelope: &Value) -> &Value {
    assert_eq!(envelope["result"]["isError"], false, "{envelope}");
    &envelope["result"]["structuredContent"]
}

/// What a call the tool refused in band answered: its code, reason and words.
/// A refusal reaches the client as the words, then the payload as JSON.
fn refusal(envelope: &Value) -> Value {
    assert_eq!(
        envelope["result"]["isError"], true,
        "bug: the call was not refused: {envelope}"
    );
    envelope["result"]["content"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|block| block["text"].as_str())
        .find_map(|text| serde_json::from_str::<Value>(text).ok())
        .unwrap_or_else(|| panic!("bug: the refusal carries no payload: {envelope}"))
}

fn assert_not_found(envelope: &Value, what: &str) {
    let refused = refusal(envelope);
    assert_eq!(
        (refused["error_code"].as_str(), refused["reason"].as_str()),
        (Some("not_found"), Some("not_found")),
        "bug: {what} is not answered as a routine nobody has: {envelope}"
    );
}

/// A daily 07:00 routine `who` built, as its confirmed card creates it.
async fn built(res: &ServerContext, who: &Person, title: &str) -> Routine {
    let repos = &res.common.repos;
    let draft = CustomDraft::try_new(
        Weekdays::EVERY_DAY,
        7,
        LEGS,
        Some(title),
        RoutineScope::Me,
        true,
    )
    .expect("bug: a valid routine was refused");
    let owner = Owner::resolve(repos, who.id, who.tenant).await.unwrap();
    match user_routines::create(repos, None, owner, &draft, About::Me, Timestamp::now())
        .await
        .unwrap()
    {
        Written::Done(routine) => *routine,
        other => panic!("bug: a routine under the limit was not created: {other:?}"),
    }
}

async fn builtin(res: &ServerContext, who: &Person, kind: RoutineKind) -> Routine {
    res.common
        .repos
        .routines
        .builtin_routine(who.tenant, who.id, kind)
        .await
        .unwrap()
        .expect("bug: a built-in just written reads back as none")
}

/// `who`'s check-in, on the daily cadence.
async fn check_in(res: &ServerContext, who: &Person) -> Routine {
    res.common
        .repos
        .check_in_preferences
        .set_check_in_cadence(who.tenant, who.id, CheckInCadence::Daily, Timestamp::now())
        .await
        .unwrap();
    builtin(res, who, RoutineKind::CheckIn).await
}

/// `who`'s morning brief, as the engine gives a human coach theirs.
async fn brief(res: &ServerContext, who: &Person) -> Routine {
    res.common
        .repos
        .routines
        .ensure_builtin_routine(&NewBuiltinRoutine {
            tenant_id: who.tenant,
            owner: who.id,
            kind: RoutineKind::MorningBrief,
            scope: RoutineScope::Roster,
            trigger: RoutineTrigger::Schedule(
                Schedule::try_new(Weekdays::EVERY_DAY, MORNING_BRIEF_HOUR).unwrap(),
            ),
            at: Timestamp::now(),
        })
        .await
        .unwrap();
    builtin(res, who, RoutineKind::MorningBrief).await
}

async fn stored(res: &ServerContext, routine: &Routine) -> Option<Routine> {
    res.common
        .repos
        .routines
        .routine(routine.tenant_id, routine.id)
        .await
        .unwrap()
}

/// One run of `routine`, `hours_ago`, that ended `outcome` and listed `items`.
async fn ran(
    res: &ServerContext,
    routine: &Routine,
    hours_ago: i64,
    outcome: RunOutcome,
    items: &[(Uuid, &str)],
    left_out: LeftOut,
) {
    let items: Vec<ListedItem> = items
        .iter()
        .map(|(athlete, reason)| ListedItem {
            athlete_user_id: *athlete,
            reason: (*reason).to_owned(),
            also_open: Vec::new(),
            held: None,
        })
        .collect();
    record(res, routine, hours_ago, outcome, &items, left_out).await;
}

/// One brief that posted `hours_ago` and listed each athlete for their first
/// open reason, storing the others open that morning beside it.
async fn briefed(
    res: &ServerContext,
    brief: &Routine,
    hours_ago: i64,
    items: &[(Uuid, &str, &[&str])],
) {
    let items: Vec<ListedItem> = items
        .iter()
        .map(|(athlete, reason, also_open)| ListedItem {
            athlete_user_id: *athlete,
            reason: (*reason).to_owned(),
            also_open: also_open.iter().map(|other| (*other).to_owned()).collect(),
            held: None,
        })
        .collect();
    let left_out = LeftOut::default();
    record(res, brief, hours_ago, RunOutcome::Posted, &items, left_out).await;
}

/// One brief that posted `hours_ago` and listed `athlete` for `reason`, with
/// what was `held` back about them when it ran stored on the item.
async fn briefed_while_held(
    res: &ServerContext,
    brief: &Routine,
    hours_ago: i64,
    (athlete, reason): (Uuid, &str),
    held: HeldAtListing,
) {
    let items = [ListedItem {
        athlete_user_id: athlete,
        reason: reason.to_owned(),
        also_open: Vec::new(),
        held: Some(held),
    }];
    let left_out = LeftOut::default();
    record(res, brief, hours_ago, RunOutcome::Posted, &items, left_out).await;
}

async fn record(
    res: &ServerContext,
    routine: &Routine,
    hours_ago: i64,
    outcome: RunOutcome,
    items: &[ListedItem],
    left_out: LeftOut,
) {
    let ran_at = Timestamp::now() - Elapsed::hours(hours_ago);
    res.common
        .repos
        .routine_runs
        .record_run(&NewRoutineRun {
            routine,
            slot: ran_at,
            ran_at,
            outcome,
            items,
            left_out,
        })
        .await
        .unwrap();
}

/// The entry of `list` for `id`; `None` when it is not listed.
fn listed_row(list: &Value, id: Uuid) -> Option<&Value> {
    list["routines"]
        .as_array()
        .unwrap_or_else(|| panic!("bug: the list carries no routines: {list}"))
        .iter()
        .find(|routine| routine["id"] == id.to_string())
}

/// A ride from Intervals.icu, whose terms let it reach an AI tool outside
/// Dravr.
fn intervals_ride(id: &str, days_ago: i64) -> Activity {
    ActivityBuilder::new(
        id.to_owned(),
        format!("ride {id}"),
        SportType::Ride,
        Timestamp::now() - Elapsed::days(days_ago),
        3_600,
        INTERVALS_ICU.to_owned(),
    )
    .distance_meters(30_000.0)
    .build()
}

/// A human coach, their group and their brief.
struct Squad {
    casey: Person,
    group: Uuid,
    brief: Routine,
}

async fn squad(res: &Arc<ServerContext>, tag: &str) -> Squad {
    let casey = coach(res, &format!("casey@{tag}.test"), "Casey Coach").await;
    let agent = group_agent(res, &casey).await;
    let group = coached_group(res, casey.tenant, casey.id, &agent, "Squad").await;
    let brief = brief(res, &casey).await;
    Squad {
        casey,
        group,
        brief,
    }
}

impl Squad {
    /// An athlete of the group, sharing with the coach or not, who allowed
    /// AI tools or not, with a ride an outside tool may be shown.
    async fn athlete(
        &self,
        res: &Arc<ServerContext>,
        name: &str,
        shares: bool,
        allows_ai_tools: bool,
    ) -> Person {
        let email = format!(
            "{}@{}.test",
            name.to_lowercase().replace(' ', "-"),
            self.group.simple()
        );
        let athlete = person(res, &email, name).await;
        join(res, self.group, athlete.id, athlete.tenant, shares).await;
        allow_ai_tools(res, self.group, &athlete, allows_ai_tools).await;
        seed_activities(res, &athlete, INTERVALS_ICU, &[intervals_ride("r-1", 2)]).await;
        athlete
    }
}

/// The athlete lets, or stops letting, their coach's AI tools see them.
async fn allow_ai_tools(res: &Arc<ServerContext>, group: Uuid, athlete: &Person, on: bool) {
    res.common
        .repos
        .groups
        .set_coach_assistant_read(&group.to_string(), athlete.id, on, Timestamp::now())
        .await
        .unwrap()
        .expect("a live member");
}

/// The athlete stops sharing their training with their coach.
async fn stop_sharing(res: &Arc<ServerContext>, group: Uuid, athlete: &Person) {
    res.common
        .repos
        .groups
        .update_coach_sharing_consent(&group.to_string(), athlete.id, false)
        .await
        .unwrap();
}

/// The reads of `athlete` their own record holds for `group`, as
/// (tool, transport).
async fn reads_of(
    res: &ServerContext,
    athlete: &Person,
    group: Uuid,
) -> Vec<(String, RecordedTransport)> {
    res.common
        .repos
        .coach_data_reads
        .list_coach_reads(athlete.tenant, athlete.id, group, 100)
        .await
        .unwrap()
        .into_iter()
        .map(|read| (read.tool, read.transport))
        .collect()
}

// ── Listing and scope ──────────────────────────────────────────────────────

#[tokio::test]
async fn the_four_routine_tools_are_listed_over_mcp_and_in_no_chat_turn() {
    let d = desk().await;
    let robin = person(&d.res, "robin@listed.test", "Robin").await;

    let listed = offered(&d.app, &grant(&d.res, &robin)).await;
    for tool in ROUTINE_TOOLS {
        assert!(
            listed.contains(tool),
            "bug: {tool} is not offered to an athlete's AI tool over MCP: {listed:?}"
        );
    }

    let registry = &d.res.mcp.tool_registry;
    let in_chat: BTreeSet<String> = registry
        .chat_callable_schemas()
        .into_iter()
        .map(|schema| schema.name)
        .collect();
    for tool in ROUTINE_TOOLS {
        assert!(
            !in_chat.contains(tool),
            "bug: {tool} entered the chat catalogue, which has no room for it"
        );
    }
    assert_eq!(
        registry.tools_in_category("routines").len(),
        ROUTINE_TOOLS.len(),
        "bug: the `routines` category does not hold exactly the four tools"
    );
}

#[tokio::test]
async fn a_read_only_grant_lists_and_reads_findings_and_is_refused_a_pause() {
    let d = desk().await;
    let robin = person(&d.res, "robin@read-only.test", "Robin").await;
    let legs = built(&d.res, &robin, "Legs check").await;
    let read_only = grant_in(
        &d.res,
        &robin,
        robin.tenant,
        &[OAuthScope::FitnessRead, OAuthScope::ProfileRead],
    );

    let listed = offered(&d.app, &read_only).await;
    for tool in ["list_routines", "get_routine_findings"] {
        assert!(
            listed.contains(tool),
            "bug: a read-only grant is not offered {tool}: {listed:?}"
        );
    }
    let list = call(&d.app, &read_only, "list_routines", json!({})).await;
    assert!(
        listed_row(payload(&list), legs.id).is_some(),
        "bug: a read-only grant cannot list its holder's routines: {list}"
    );
    let findings = call(&d.app, &read_only, "get_routine_findings", json!({})).await;
    assert_eq!(payload(&findings)["evidence"], "not_stored", "{findings}");

    for (tool, arguments) in [
        (
            "set_routine_state",
            json!({ "routine_id": legs.id, "state": "paused" }),
        ),
        ("delete_routine", json!({ "routine_id": legs.id })),
    ] {
        assert!(
            !listed.contains(tool),
            "bug: a read-only grant is offered {tool}: {listed:?}"
        );
        let refused = rpc(
            &d.app,
            &read_only,
            "tools/call",
            &json!({ "name": tool, "arguments": arguments }),
        )
        .await;
        assert_eq!(
            refused.status(),
            403,
            "bug: a read-only grant ran {tool}: {}",
            refused.body_text()
        );
        let challenge = refused
            .header("www-authenticate")
            .expect("bug: the refusal carries no challenge");
        assert!(
            challenge.contains("insufficient_scope") && challenge.contains("profile:write"),
            "bug: the challenge does not name the missing scope: {challenge}"
        );
    }
    assert_eq!(
        stored(&d.res, &legs).await,
        Some(legs),
        "bug: a refused pause or delete still touched the routine"
    );
}

#[tokio::test]
async fn a_grant_without_profile_read_is_not_offered_the_list() {
    let d = desk().await;
    let robin = person(&d.res, "robin@fitness-only.test", "Robin").await;
    let fitness_only = grant_in(&d.res, &robin, robin.tenant, &[OAuthScope::FitnessRead]);

    let listed = offered(&d.app, &fitness_only).await;
    assert!(
        !listed.contains("list_routines"),
        "bug: a grant without profile:read is offered the list: {listed:?}"
    );
    assert!(
        listed.contains("get_routine_findings"),
        "bug: findings, which are derived from training, need more than fitness:read: {listed:?}"
    );
    let refused = rpc(
        &d.app,
        &fitness_only,
        "tools/call",
        &json!({ "name": "list_routines", "arguments": {} }),
    )
    .await;
    assert_eq!(refused.status(), 403, "{}", refused.body_text());
    assert!(
        refused
            .header("www-authenticate")
            .is_some_and(|challenge| challenge.contains("profile:read")),
        "bug: the challenge does not name profile:read"
    );
}

// ── Tenant isolation and ownership ─────────────────────────────────────────

/// Make `user_id` a member of `tenant_id`, a tenant someone else owns.
async fn join_tenant(res: &ServerContext, tenant_id: TenantId, user_id: Uuid) {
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
        // Every id column of `tenant_users` is a native uuid here, and both
        // instants are timestamps: each binds as its own type.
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

/// Every way `asker` could reach `routine`, which is not theirs: each is
/// answered as a routine nobody has, and the routine is as it was.
async fn assert_out_of_reach(d: &Desk, asker_grant: &str, routine: &Routine, whose: &str) {
    ran(
        &d.res,
        routine,
        1,
        RunOutcome::Posted,
        &[],
        LeftOut::default(),
    )
    .await;
    let before = stored(&d.res, routine).await;

    let list = call(&d.app, asker_grant, "list_routines", json!({})).await;
    assert!(
        listed_row(payload(&list), routine.id).is_none(),
        "bug: {whose} routine is listed to someone else: {list}"
    );
    for state in ["paused", "active"] {
        let answered = call(
            &d.app,
            asker_grant,
            "set_routine_state",
            json!({ "routine_id": routine.id, "state": state }),
        )
        .await;
        assert_not_found(&answered, whose);
    }
    let deleted = call(
        &d.app,
        asker_grant,
        "delete_routine",
        json!({ "routine_id": routine.id }),
    )
    .await;
    assert_not_found(&deleted, whose);
    let findings = call(&d.app, asker_grant, "get_routine_findings", json!({})).await;
    assert!(
        !findings.to_string().contains(&routine.id.to_string()),
        "bug: a run of {whose} routine is served to someone else: {findings}"
    );
    assert_eq!(
        stored(&d.res, routine).await,
        before,
        "bug: a call by someone else touched {whose} routine"
    );
}

#[tokio::test]
async fn another_persons_routine_is_not_found() {
    let d = desk().await;
    let robin = person(&d.res, "robin@same-tenant.test", "Robin").await;
    let sam = person(&d.res, "sam@same-tenant.test", "Sam").await;
    let legs = built(&d.res, &robin, "Legs check").await;
    // Sam belongs to Robin's tenant and acts in it: same tenant, another owner.
    join_tenant(&d.res, robin.tenant, sam.id).await;
    let sam_in_robins = grant_in(&d.res, &sam, robin.tenant, &OAuthScope::delegable_grant());

    assert_out_of_reach(&d, &sam_in_robins, &legs, "another person's").await;
}

#[tokio::test]
async fn another_tenants_routine_is_not_found() {
    let d = desk().await;
    let robin = person(&d.res, "robin@two-tenants.test", "Robin").await;
    let sam = person(&d.res, "sam@two-tenants.test", "Sam").await;
    let legs = built(&d.res, &robin, "Legs check").await;

    assert_out_of_reach(&d, &grant(&d.res, &sam), &legs, "another tenant's").await;
}

/// Two human coaches who belong to one tenant, each with a roster and a
/// brief of their own: neither is served the other's athletes or runs.
#[tokio::test]
async fn findings_never_carry_another_coachs_athletes() {
    let d = desk().await;
    let ours = squad(&d.res, "two-coaches-a").await;
    let theirs = squad(&d.res, "two-coaches-b").await;
    join_tenant(&d.res, ours.casey.tenant, theirs.casey.id).await;
    let ana = ours.athlete(&d.res, "Ana Able", true, true).await;
    let zoe = theirs.athlete(&d.res, "Zoe Zest", true, true).await;
    for (squad, athlete) in [(&ours, &ana), (&theirs, &zoe)] {
        ran(
            &d.res,
            &squad.brief,
            3,
            RunOutcome::Posted,
            &[(athlete.id, "plan_ended")],
            LeftOut::default(),
        )
        .await;
    }
    // The other coach asks while acting in the first coach's tenant.
    let theirs_in_ours = grant_in(
        &d.res,
        &theirs.casey,
        ours.casey.tenant,
        &OAuthScope::delegable_grant(),
    );

    for (asker, own, others, others_brief) in [
        (
            grant(&d.res, &ours.casey),
            "Ana Able",
            "Zoe Zest",
            &theirs.brief,
        ),
        (theirs_in_ours, "Zoe Zest", "Ana Able", &ours.brief),
    ] {
        let answered = call(&d.app, &asker, "get_routine_findings", json!({})).await;
        let findings = payload(&answered);
        let names: Vec<&str> = findings["findings"]
            .as_array()
            .unwrap_or_else(|| panic!("bug: a human coach is served no findings: {answered}"))
            .iter()
            .map(|finding| finding["athlete"].as_str().unwrap())
            .collect();
        assert_eq!(
            names,
            [own],
            "bug: a coach is not served exactly their own brief's athletes: {answered}"
        );
        let whole = answered.to_string();
        assert!(
            !whole.contains(others) && !whole.contains(&others_brief.id.to_string()),
            "bug: another coach's athlete or run reached this coach's AI tool: {answered}"
        );
        assert_eq!(
            findings["left_out"],
            json!(0),
            "bug: an athlete who is named is also counted as not covered: {answered}"
        );
    }
    assert_eq!(
        reads_of(&d.res, &ana, ours.group).await.len(),
        1,
        "bug: an athlete is recorded as read by a coach who is not theirs"
    );
}

#[tokio::test]
async fn an_id_that_is_no_id_reads_like_one_nobody_has() {
    let d = desk().await;
    let robin = person(&d.res, "robin@no-id.test", "Robin").await;
    let robins = grant(&d.res, &robin);
    for id in [json!("not-a-uuid"), json!(Uuid::new_v4())] {
        let paused = call(
            &d.app,
            &robins,
            "set_routine_state",
            json!({ "routine_id": id, "state": "paused" }),
        )
        .await;
        assert_not_found(&paused, "an unknown id");
        let deleted = call(
            &d.app,
            &robins,
            "delete_routine",
            json!({ "routine_id": id }),
        )
        .await;
        assert_not_found(&deleted, "an unknown id");
    }
}

// ── The way into Dravr ─────────────────────────────────────────────────────

#[tokio::test]
async fn the_list_says_how_to_set_one_up_in_dravr() {
    let d = desk().await;
    let robin = person(&d.res, "robin@how-to.test", "Robin").await;
    let list = call(&d.app, &grant(&d.res, &robin), "list_routines", json!({})).await;
    assert_eq!(
        payload(&list)["how_to_create"],
        SET_UP_IN_DRAVR,
        "bug: an athlete's list does not carry the fixed text: {list}"
    );

    let squad = squad(&d.res, "how-to-coach").await;
    let list = call(
        &d.app,
        &grant(&d.res, &squad.casey),
        "list_routines",
        json!({}),
    )
    .await;
    assert_eq!(
        payload(&list)["how_to_create"],
        format!("{SET_UP_IN_DRAVR} {SET_UP_IN_DRAVR_COACH}"),
        "bug: a human coach's list does not add their own example: {list}"
    );
}

#[tokio::test]
async fn a_create_or_a_reword_is_refused_with_the_way_into_dravr() {
    let d = desk().await;
    let robin = person(&d.res, "robin@create.test", "Robin").await;
    let legs = built(&d.res, &robin, "Legs check").await;
    let robins = grant(&d.res, &robin);
    let before = stored(&d.res, &legs).await;
    let id = legs.id;

    let asked = [
        (
            "set_routine_state",
            json!({ "routine_id": id, "state": "paused", "instruction": "Review my week." }),
        ),
        (
            "set_routine_state",
            json!({ "routine_id": id, "state": "paused", "title": "Sunday review" }),
        ),
        (
            "set_routine_state",
            json!({ "routine_id": id, "state": "active", "days": ["sun"], "hour": 19 }),
        ),
        (
            "set_routine_state",
            json!({ "routine_id": id, "state": "create" }),
        ),
        (
            "list_routines",
            json!({ "action": "create", "instruction": "Every Sunday, review my week." }),
        ),
        (
            "delete_routine",
            json!({ "routine_id": id, "replace_with": "Review my week." }),
        ),
        (
            "get_routine_findings",
            json!({ "schedule": "every monday 07:00" }),
        ),
    ];
    for (tool, arguments) in asked {
        let answered = call(&d.app, &robins, tool, arguments.clone()).await;
        let refused = refusal(&answered);
        assert_eq!(
            (refused["error_code"].as_str(), refused["reason"].as_str()),
            (
                Some("set_up_in_dravr"),
                Some("routines_are_created_in_dravr")
            ),
            "bug: {tool} with {arguments} is not answered with the way into Dravr: {answered}"
        );
        assert_eq!(
            refused["error"], SET_UP_IN_DRAVR,
            "bug: the refusal of {tool} does not carry the fixed text: {answered}"
        );
        assert_eq!(
            stored(&d.res, &legs).await,
            before,
            "bug: {tool} with {arguments} wrote something before refusing"
        );
    }
    let list = call(&d.app, &robins, "list_routines", json!({})).await;
    assert_eq!(
        payload(&list)["routines"].as_array().map(Vec::len),
        Some(1),
        "bug: a refused create left a routine behind: {list}"
    );
}

// ── Pause, resume, delete ──────────────────────────────────────────────────

#[tokio::test]
async fn pausing_and_resuming_moves_the_next_run_and_says_it_came_through_mcp() {
    let d = desk().await;
    let robin = person(&d.res, "robin@pause.test", "Robin").await;
    let legs = built(&d.res, &robin, "Legs check").await;
    let robins = grant(&d.res, &robin);
    assert!(
        legs.next_fire.is_some(),
        "test setup bug: no next run to move"
    );
    let (events, _guard) = capture_notify();

    let paused = call(
        &d.app,
        &robins,
        "set_routine_state",
        json!({ "routine_id": legs.id, "state": "paused" }),
    )
    .await;
    let shown = payload(&paused);
    assert_eq!(
        (&shown["state"], &shown["next_run"], &shown["can_resume"]),
        (&json!("paused"), &Value::Null, &json!(true)),
        "bug: a paused routine is not answered as paused with no next run: {paused}"
    );
    let in_store = stored(&d.res, &legs).await.unwrap();
    assert_eq!(
        (in_store.state, in_store.next_fire),
        (RoutineState::Paused, None),
        "bug: the pause was answered and not stored"
    );

    let resumed = call(
        &d.app,
        &robins,
        "set_routine_state",
        json!({ "routine_id": legs.id, "state": "active" }),
    )
    .await;
    let shown = payload(&resumed);
    assert_eq!(shown["state"], "active", "{resumed}");
    assert!(
        shown["next_run"].is_string(),
        "bug: a resumed routine has no next run: {resumed}"
    );
    let in_store = stored(&d.res, &legs).await.unwrap();
    assert!(
        in_store.state == RoutineState::Active && in_store.next_fire.is_some(),
        "bug: the resume was answered and not stored"
    );

    let reported = named(&events, "routine.paused");
    assert_eq!(
        reported
            .iter()
            .map(|event| (
                event.field("paused").to_owned(),
                event.field("via").to_owned()
            ))
            .collect::<Vec<_>>(),
        [
            ("true".to_owned(), Transport::McpHttp.as_str().to_owned()),
            ("false".to_owned(), Transport::McpHttp.as_str().to_owned()),
        ],
        "bug: a pause and a resume over MCP are not each reported once, naming MCP"
    );
}

#[tokio::test]
async fn asking_for_the_state_it_has_writes_nothing() {
    let d = desk().await;
    let robin = person(&d.res, "robin@same-state.test", "Robin").await;
    let legs = built(&d.res, &robin, "Legs check").await;
    let before = stored(&d.res, &legs).await;
    let (events, _guard) = capture_notify();

    let answered = call(
        &d.app,
        &grant(&d.res, &robin),
        "set_routine_state",
        json!({ "routine_id": legs.id, "state": "active" }),
    )
    .await;

    assert_eq!(payload(&answered)["state"], "active", "{answered}");
    assert_eq!(
        stored(&d.res, &legs).await,
        before,
        "bug: asking for the state a routine already has rewrote it"
    );
    assert!(
        named(&events, "routine.paused").is_empty(),
        "bug: asking for the state a routine already has reported a change"
    );
}

#[tokio::test]
async fn a_resume_past_three_active_is_refused_with_the_limit() {
    let d = desk().await;
    let robin = person(&d.res, "robin@limit.test", "Robin").await;
    let robins = grant(&d.res, &robin);
    let first = built(&d.res, &robin, "First").await;
    let paused = call(
        &d.app,
        &robins,
        "set_routine_state",
        json!({ "routine_id": first.id, "state": "paused" }),
    )
    .await;
    assert_eq!(payload(&paused)["state"], "paused", "{paused}");
    for n in 0..MAX_ACTIVE_CUSTOM_ROUTINES {
        built(&d.res, &robin, &format!("Routine {n}")).await;
    }

    let resumed = call(
        &d.app,
        &robins,
        "set_routine_state",
        json!({ "routine_id": first.id, "state": "active" }),
    )
    .await;

    let refused = refusal(&resumed);
    assert_eq!(
        (
            refused["error_code"].as_str(),
            refused["active"].as_u64(),
            refused["max"].as_u64()
        ),
        (
            Some("routine_limit"),
            Some(u64::from(MAX_ACTIVE_CUSTOM_ROUTINES)),
            Some(u64::from(MAX_ACTIVE_CUSTOM_ROUTINES))
        ),
        "bug: a resume past the limit is not refused with where the owner stands: {resumed}"
    );
    assert_eq!(
        stored(&d.res, &first).await.map(|routine| routine.state),
        Some(RoutineState::Paused),
        "bug: a resume past the limit still resumed the routine"
    );
    let list = call(&d.app, &robins, "list_routines", json!({})).await;
    assert_eq!(
        (
            payload(&list)["active_custom"].as_u64(),
            payload(&list)["max_active_custom"].as_u64()
        ),
        (
            Some(u64::from(MAX_ACTIVE_CUSTOM_ROUTINES)),
            Some(u64::from(MAX_ACTIVE_CUSTOM_ROUTINES))
        ),
        "bug: the list does not say where the owner stands against the limit: {list}"
    );
}

#[tokio::test]
async fn deleting_takes_the_routine_and_its_runs_and_says_it_came_through_mcp() {
    let d = desk().await;
    let robin = person(&d.res, "robin@delete.test", "Robin").await;
    let legs = built(&d.res, &robin, "Legs check").await;
    ran(
        &d.res,
        &legs,
        2,
        RunOutcome::Posted,
        &[],
        LeftOut::default(),
    )
    .await;
    let robins = grant(&d.res, &robin);
    let (events, _guard) = capture_notify();

    let deleted = call(
        &d.app,
        &robins,
        "delete_routine",
        json!({ "routine_id": legs.id }),
    )
    .await;

    assert_eq!(
        payload(&deleted),
        &json!({ "deleted": true, "routine_id": legs.id }),
        "{deleted}"
    );
    assert_eq!(
        stored(&d.res, &legs).await,
        None,
        "bug: a deleted routine is still stored"
    );
    let runs = d
        .res
        .common
        .repos
        .routine_runs
        .last_run(legs.tenant_id, legs.id)
        .await
        .unwrap();
    assert_eq!(runs, None, "bug: a deleted routine's runs outlived it");
    let reported = named(&events, "routine.deleted");
    assert_eq!(
        reported
            .iter()
            .map(|event| event.field("via").to_owned())
            .collect::<Vec<_>>(),
        [Transport::McpHttp.as_str()],
        "bug: a delete over MCP is not reported once, naming MCP"
    );
    let again = call(
        &d.app,
        &robins,
        "delete_routine",
        json!({ "routine_id": legs.id }),
    )
    .await;
    assert_not_found(&again, "a routine already deleted");
}

#[tokio::test]
async fn a_change_made_in_dravr_names_no_transport() {
    let d = desk().await;
    let robin = person(&d.res, "robin@in-dravr.test", "Robin").await;
    let legs = built(&d.res, &robin, "Legs check").await;
    let repos = &d.res.common.repos;
    let owner = Owner::resolve(repos, robin.id, robin.tenant).await.unwrap();
    let (events, _guard) = capture_notify();
    let pause = user_routines::Change {
        paused: Some(true),
        ..user_routines::Change::default()
    };

    user_routines::change(
        repos,
        None,
        owner,
        legs.id,
        &pause,
        user_routines::ChangeOrigin::Dravr,
        Timestamp::now(),
    )
    .await
    .unwrap();
    user_routines::remove(repos, owner, legs.id, user_routines::ChangeOrigin::Dravr)
        .await
        .unwrap();

    for event in ["routine.paused", "routine.deleted"] {
        let reported = named(&events, event);
        assert_eq!(reported.len(), 1, "bug: {event} was not reported once");
        assert!(
            !reported[0].fields.contains_key("via"),
            "bug: {event} made in Dravr names an outside transport"
        );
    }
}

#[tokio::test]
async fn a_built_in_is_never_deleted_over_mcp() {
    let d = desk().await;
    let squad = squad(&d.res, "builtin-delete").await;
    let check_in = check_in(&d.res, &squad.casey).await;
    let caseys = grant(&d.res, &squad.casey);

    for routine in [&check_in, &squad.brief] {
        let deleted = call(
            &d.app,
            &caseys,
            "delete_routine",
            json!({ "routine_id": routine.id }),
        )
        .await;
        let refused = refusal(&deleted);
        assert_eq!(
            refused["error_code"], "built_in",
            "bug: a delete of a built-in is not refused as one: {deleted}"
        );
        assert_eq!(
            stored(&d.res, routine).await.as_ref(),
            Some(routine),
            "bug: a delete of a built-in paused or removed it"
        );
    }
    let list = call(&d.app, &caseys, "list_routines", json!({})).await;
    for routine in [&check_in, &squad.brief] {
        let row = listed_row(payload(&list), routine.id)
            .unwrap_or_else(|| panic!("bug: a built-in is not listed: {list}"));
        assert_eq!(
            row["can_delete"], false,
            "bug: the list says a built-in can be deleted: {row}"
        );
    }
}

#[tokio::test]
async fn the_check_in_pauses_and_does_not_resume_over_mcp() {
    let d = desk().await;
    let robin = person(&d.res, "robin@check-in.test", "Robin").await;
    let check_in = check_in(&d.res, &robin).await;
    let robins = grant(&d.res, &robin);
    let (events, _guard) = capture_notify();

    let paused = call(
        &d.app,
        &robins,
        "set_routine_state",
        json!({ "routine_id": check_in.id, "state": "paused" }),
    )
    .await;
    let shown = payload(&paused);
    assert_eq!(
        (&shown["kind"], &shown["state"], &shown["can_resume"]),
        (&json!("check_in"), &json!("paused"), &json!(false)),
        "bug: a paused check-in is not answered as one that is resumed in Dravr: {paused}"
    );
    let cadence = d
        .res
        .common
        .repos
        .check_in_preferences
        .check_in_cadence(robin.tenant, robin.id)
        .await
        .unwrap();
    assert_eq!(
        cadence,
        Some(CheckInCadence::Off),
        "bug: pausing the check-in over MCP did not set its cadence off, as Settings does"
    );
    assert_eq!(
        named(&events, "routine.paused")
            .iter()
            .map(|event| (
                event.field("kind").to_owned(),
                event.field("via").to_owned()
            ))
            .collect::<Vec<_>>(),
        [(
            "check_in".to_owned(),
            Transport::McpHttp.as_str().to_owned()
        )],
        "bug: the check-in's pause over MCP is not reported once, naming MCP"
    );

    let resumed = call(
        &d.app,
        &robins,
        "set_routine_state",
        json!({ "routine_id": check_in.id, "state": "active" }),
    )
    .await;
    assert_eq!(
        refusal(&resumed)["error_code"],
        "use_check_in_cadence",
        "bug: resuming the check-in is not sent to its cadence: {resumed}"
    );
    assert_eq!(
        stored(&d.res, &check_in).await.map(|routine| routine.state),
        Some(RoutineState::Paused),
        "bug: a refused resume still resumed the check-in"
    );
}

#[tokio::test]
async fn a_coach_pauses_and_resumes_their_brief() {
    let d = desk().await;
    let squad = squad(&d.res, "brief-pause").await;
    let caseys = grant(&d.res, &squad.casey);

    for (asked, state) in [
        ("paused", RoutineState::Paused),
        ("active", RoutineState::Active),
    ] {
        let answered = call(
            &d.app,
            &caseys,
            "set_routine_state",
            json!({ "routine_id": squad.brief.id, "state": asked }),
        )
        .await;
        let shown = payload(&answered);
        assert_eq!(
            (&shown["kind"], &shown["about"], &shown["state"]),
            (&json!("morning_brief"), &json!("roster"), &json!(asked)),
            "bug: the brief is not answered {asked}: {answered}"
        );
        assert_eq!(
            stored(&d.res, &squad.brief)
                .await
                .map(|routine| routine.state),
            Some(state),
            "bug: the brief was answered {asked} and not stored so"
        );
    }
}

#[tokio::test]
async fn a_pause_is_not_caught_by_the_member_read_taint() {
    let d = desk().await;
    let squad = squad(&d.res, "taint").await;
    let ana = squad.athlete(&d.res, "Ana Able", true, true).await;
    ran(
        &d.res,
        &squad.brief,
        2,
        RunOutcome::Posted,
        &[(ana.id, "nothing_received")],
        LeftOut::default(),
    )
    .await;
    let legs = built(&d.res, &squad.casey, "Legs check").await;
    let caseys = grant(&d.res, &squad.casey);
    let goal = json!({ "goal_type": "distance", "target_value": 40, "timeframe": "week" });

    let findings = call(&d.app, &caseys, "get_routine_findings", json!({})).await;
    assert!(
        payload(&findings).to_string().contains("Ana Able"),
        "test setup bug: the findings named nobody: {findings}"
    );

    let free_text = call(&d.app, &caseys, "set_goal", goal).await;
    assert_eq!(
        free_text["result"]["isError"], true,
        "bug: reading an athlete's finding did not arm the connection's free-text wait: \
         {free_text}"
    );
    assert!(free_text.to_string().contains("30 minutes"), "{free_text}");
    let paused = call(
        &d.app,
        &caseys,
        "set_routine_state",
        json!({ "routine_id": legs.id, "state": "paused" }),
    )
    .await;
    assert_eq!(
        payload(&paused)["state"],
        "paused",
        "bug: a pause, which stores no text, is caught by the member-read wait: {paused}"
    );
    let deleted = call(
        &d.app,
        &caseys,
        "delete_routine",
        json!({ "routine_id": legs.id }),
    )
    .await;
    assert_eq!(
        payload(&deleted)["deleted"],
        true,
        "bug: a delete, which stores no text, is caught by the member-read wait: {deleted}"
    );
}

// ── The findings window ────────────────────────────────────────────────────

/// The `ran_at` of each served run, newest first.
fn ran_ats(findings: &Value) -> Vec<Timestamp> {
    findings["runs"]
        .as_array()
        .unwrap_or_else(|| panic!("bug: the findings carry no runs: {findings}"))
        .iter()
        .map(|run| Timestamp::parse_from_rfc3339(run["ran_at"].as_str().unwrap()).unwrap())
        .collect()
}

#[tokio::test]
async fn since_defaults_to_the_last_day_and_is_capped_at_a_week() {
    let d = desk().await;
    let robin = person(&d.res, "robin@window.test", "Robin").await;
    let legs = built(&d.res, &robin, "Legs check").await;
    for hours_ago in [2, 30, 24 * 6, 24 * 8] {
        ran(
            &d.res,
            &legs,
            hours_ago,
            RunOutcome::Posted,
            &[],
            LeftOut::default(),
        )
        .await;
    }
    let robins = grant(&d.res, &robin);
    let asked_at = Timestamp::now();

    let by_default = call(&d.app, &robins, "get_routine_findings", json!({})).await;
    let by_default = payload(&by_default);
    assert_eq!(
        (ran_ats(by_default).len(), &by_default["clamped"]),
        (1, &json!(false)),
        "bug: a call with no `since` does not read exactly the last 24 hours: {by_default}"
    );
    let since = Timestamp::parse_from_rfc3339(by_default["since"].as_str().unwrap()).unwrap();
    let until = Timestamp::parse_from_rfc3339(by_default["until"].as_str().unwrap()).unwrap();
    assert!(
        until >= asked_at && (until - Elapsed::hours(24)) == since,
        "bug: the default window is not the 24 hours before the answer: {by_default}"
    );

    let two_days = (asked_at - Elapsed::hours(48)).to_rfc3339();
    let asked = call(
        &d.app,
        &robins,
        "get_routine_findings",
        json!({ "since": two_days }),
    )
    .await;
    assert_eq!(
        (ran_ats(payload(&asked)).len(), &payload(&asked)["clamped"]),
        (2, &json!(false)),
        "bug: a `since` two days back does not read the two runs after it: {asked}"
    );

    let a_month = (asked_at - Elapsed::days(30)).to_rfc3339();
    let capped = call(
        &d.app,
        &robins,
        "get_routine_findings",
        json!({ "since": a_month }),
    )
    .await;
    let capped = payload(&capped);
    assert_eq!(
        (ran_ats(capped).len(), &capped["clamped"]),
        (3, &json!(true)),
        "bug: a `since` a month back is not cut at 7 days, or does not say so: {capped}"
    );
    let ran = ran_ats(capped);
    assert!(
        ran.windows(2).all(|pair| pair[0] > pair[1]),
        "bug: the runs are not newest first: {capped}"
    );

    let tomorrow = (asked_at + Elapsed::hours(24)).to_rfc3339();
    let ahead = call(
        &d.app,
        &robins,
        "get_routine_findings",
        json!({ "since": tomorrow }),
    )
    .await;
    assert_eq!(
        ran_ats(payload(&ahead)).len(),
        0,
        "bug: a `since` in the future read a run: {ahead}"
    );
}

#[tokio::test]
async fn a_since_that_is_no_instant_is_refused() {
    let d = desk().await;
    let robin = person(&d.res, "robin@bad-since.test", "Robin").await;
    let answered = call(
        &d.app,
        &grant(&d.res, &robin),
        "get_routine_findings",
        json!({ "since": "last tuesday" }),
    )
    .await;
    assert_eq!(answered["result"]["isError"], true, "{answered}");
    assert!(
        answered.to_string().contains("RFC 3339"),
        "bug: the refusal does not say what `since` must be: {answered}"
    );
}

/// How many rows `table` holds.
async fn rows_in(res: &ServerContext, table: &'static str) -> i64 {
    // The table names are this test's own literals.
    let count = match table {
        "routines" => "SELECT COUNT(*) FROM routines",
        "routine_runs" => "SELECT COUNT(*) FROM routine_runs",
        "routine_run_items" => "SELECT COUNT(*) FROM routine_run_items",
        other => panic!("test bug: no count for {other}"),
    };
    match res.agent.database.backend() {
        DatabaseBackend::SQLite(db) => sqlx::query_scalar(count)
            .fetch_one(db.pool())
            .await
            .unwrap(),
        #[cfg(feature = "postgresql")]
        DatabaseBackend::PostgreSQL(db) => sqlx::query_scalar(count)
            .fetch_one(db.pool())
            .await
            .unwrap(),
    }
}

#[tokio::test]
async fn dravr_keeps_no_cursor() {
    let d = desk().await;
    let squad = squad(&d.res, "no-cursor").await;
    let ana = squad.athlete(&d.res, "Ana Able", true, true).await;
    ran(
        &d.res,
        &squad.brief,
        3,
        RunOutcome::Posted,
        &[(ana.id, "plan_ended")],
        LeftOut::default(),
    )
    .await;
    let caseys = grant(&d.res, &squad.casey);
    let since = (Timestamp::now() - Elapsed::hours(12)).to_rfc3339();
    let mut before = Vec::new();
    for table in ["routines", "routine_runs", "routine_run_items"] {
        before.push(rows_in(&d.res, table).await);
    }
    let brief_before = stored(&d.res, &squad.brief).await;

    let first = call(
        &d.app,
        &caseys,
        "get_routine_findings",
        json!({ "since": since }),
    )
    .await;
    let second = call(
        &d.app,
        &caseys,
        "get_routine_findings",
        json!({ "since": since }),
    )
    .await;

    let (first, second) = (payload(&first), payload(&second));
    assert_eq!(
        (&first["runs"], &first["findings"], &first["since"]),
        (&second["runs"], &second["findings"], &second["since"]),
        "bug: the same `since` read twice does not serve the same findings"
    );
    assert_eq!(
        first["findings"].as_array().map(Vec::len),
        Some(1),
        "test setup bug: nothing was read: {first}"
    );
    let mut after = Vec::new();
    for table in ["routines", "routine_runs", "routine_run_items"] {
        after.push(rows_in(&d.res, table).await);
    }
    assert_eq!(after, before, "bug: reading findings wrote a routine row");
    assert_eq!(
        stored(&d.res, &squad.brief).await,
        brief_before,
        "bug: reading findings stamped the routine it read"
    );
    assert_eq!(
        reads_of(&d.res, &ana, squad.group).await.len(),
        2,
        "bug: each call that named the athlete does not leave its own line on their record"
    );
}

#[tokio::test]
async fn an_athlete_reads_their_own_runs_and_no_roster_field() {
    let d = desk().await;
    let robin = person(&d.res, "robin@own-runs.test", "Robin").await;
    let legs = built(&d.res, &robin, "Legs check").await;
    let check_in = check_in(&d.res, &robin).await;
    ran(
        &d.res,
        &legs,
        2,
        RunOutcome::Posted,
        &[],
        LeftOut::default(),
    )
    .await;
    ran(
        &d.res,
        &check_in,
        5,
        RunOutcome::Held,
        &[],
        LeftOut::default(),
    )
    .await;

    let answered = call(
        &d.app,
        &grant(&d.res, &robin),
        "get_routine_findings",
        json!({}),
    )
    .await;
    let findings = payload(&answered);

    let runs: Vec<(&str, &str, &str, &str)> = findings["runs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|run| {
            (
                run["kind"].as_str().unwrap(),
                run["title"].as_str().unwrap_or(""),
                run["about"].as_str().unwrap(),
                run["outcome"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        runs,
        [
            ("custom", "Legs check", "me", "posted"),
            ("check_in", "", "me", "held"),
        ],
        "bug: an athlete's own runs are not served newest first with how each ended: {answered}"
    );
    assert_eq!(
        findings["runs"][0]["routine_id"],
        json!(legs.id),
        "{answered}"
    );
    let served = findings.as_object().unwrap();
    for coach_only in ["findings", "left_out", "note"] {
        assert!(
            !served.contains_key(coach_only),
            "bug: an athlete who coaches nobody is served `{coach_only}`: {answered}"
        );
    }
    assert_eq!(
        (&findings["evidence"], &findings["truncated"]),
        (&json!("not_stored"), &json!(false)),
        "{answered}"
    );
    assert!(
        !answered.to_string().contains(LEGS),
        "bug: findings carry the routine's wording, which the list serves: {answered}"
    );
}

// ── A human coach's findings, and who is never named ───────────────────────

#[tokio::test]
async fn a_brief_finding_names_the_athlete_and_the_reason_and_no_figure() {
    let d = desk().await;
    let squad = squad(&d.res, "brief-finding").await;
    let ana = squad.athlete(&d.res, "Ana Able", true, true).await;
    let ben = squad.athlete(&d.res, "Ben Brook", true, true).await;
    ran(
        &d.res,
        &squad.brief,
        3,
        RunOutcome::Posted,
        &[
            (ana.id, "planned_sessions_missed"),
            (ben.id, "nothing_received"),
        ],
        LeftOut::default(),
    )
    .await;
    let repos = &d.res.common.repos;
    repos
        .routine_runs
        .mark_listed_acted(
            squad.casey.tenant,
            squad.casey.id,
            ben.id,
            Timestamp::now() - Elapsed::hours(4),
            "treated",
            Timestamp::now(),
        )
        .await
        .unwrap();

    let answered = call(
        &d.app,
        &grant(&d.res, &squad.casey),
        "get_routine_findings",
        json!({}),
    )
    .await;
    let findings = payload(&answered);

    let mut served: Vec<(&str, &str, bool)> = findings["findings"]
        .as_array()
        .unwrap_or_else(|| panic!("bug: a human coach is served no findings: {answered}"))
        .iter()
        .map(|finding| {
            (
                finding["athlete"].as_str().unwrap(),
                finding["reason"].as_str().unwrap(),
                finding["handled"].as_bool().unwrap(),
            )
        })
        .collect();
    served.sort_unstable();
    assert_eq!(
        served,
        [
            ("Ana Able", "planned_sessions_missed", false),
            ("Ben Brook", "nothing_received", true),
        ],
        "bug: the brief's athletes are not served by name with their reason: {answered}"
    );
    for finding in findings["findings"].as_array().unwrap() {
        assert_eq!(finding["routine_id"], json!(squad.brief.id), "{finding}");
        let what = finding["what"].as_str().unwrap();
        assert!(
            !what.is_empty() && !what.chars().any(|c| c.is_ascii_digit()),
            "bug: what a reason means is missing, or carries a figure nothing stored backs: {what}"
        );
    }
    assert_eq!(
        (
            &findings["left_out"],
            findings.get("note"),
            &findings["evidence"]
        ),
        (&json!(0), None, &json!("not_stored")),
        "bug: a roster every athlete of which is covered is not served a zero count, no note \
         and that figures are not stored: {answered}"
    );
    assert_eq!(
        findings["runs"][0]["outcome"], "posted",
        "bug: the brief's run is not served beside its findings: {answered}"
    );
}

#[tokio::test]
async fn a_read_through_an_outside_client_leaves_its_line() {
    let d = desk().await;
    let squad = squad(&d.res, "read-line").await;
    let ana = squad.athlete(&d.res, "Ana Able", true, true).await;
    let cal = squad.athlete(&d.res, "Cal Closed", true, false).await;
    ran(
        &d.res,
        &squad.brief,
        3,
        RunOutcome::Posted,
        &[(ana.id, "plan_ended"), (cal.id, "plan_ended")],
        LeftOut::default(),
    )
    .await;

    let answered = call(
        &d.app,
        &grant(&d.res, &squad.casey),
        "get_routine_findings",
        json!({}),
    )
    .await;
    assert!(
        payload(&answered).to_string().contains("Ana Able"),
        "test setup bug: the athlete who allowed it was not named: {answered}"
    );

    assert_eq!(
        reads_of(&d.res, &ana, squad.group).await,
        [(
            "get_routine_findings".to_owned(),
            RecordedTransport::Served(Transport::McpHttp)
        )],
        "bug: an athlete named to their coach's AI tool has no line saying so, by this tool, \
         served over MCP, on their own record"
    );
    assert_eq!(
        reads_of(&d.res, &cal, squad.group).await,
        [],
        "bug: an athlete who was left out is recorded as read"
    );
}

/// A roster where each athlete is out of an outside tool's sight for a
/// different reason, and one is in it.
#[tokio::test]
async fn athletes_the_caller_cannot_see_are_one_count() {
    let d = desk().await;
    let squad = squad(&d.res, "one-count").await;
    let ana = squad.athlete(&d.res, "Ana Able", true, true).await;
    let nor = squad.athlete(&d.res, "Nor Share", false, false).await;
    let cal = squad.athlete(&d.res, "Cal Closed", true, false).await;
    // Kim shares and allowed AI tools, and trains only on a service whose
    // terms keep its data inside Dravr.
    let kim = person(&d.res, "kim@one-count.test", "Kim Kept").await;
    join(&d.res, squad.group, kim.id, kim.tenant, true).await;
    allow_ai_tools(&d.res, squad.group, &kim, true).await;
    seed_ride(&d.res, &kim, 1).await;
    // That morning the brief could not read one sharer, and could not check
    // the missed sessions of two more: one unreadable, one switched off.
    ran(
        &d.res,
        &squad.brief,
        3,
        RunOutcome::Posted,
        &[
            (ana.id, "nothing_received"),
            (cal.id, "nothing_received"),
            (kim.id, "nothing_received"),
        ],
        LeftOut {
            not_sharing: 1,
            unreadable: 1,
            missed_unreadable: 1,
            missed_off: 1,
        },
    )
    .await;

    let answered = call(
        &d.app,
        &grant(&d.res, &squad.casey),
        "get_routine_findings",
        json!({}),
    )
    .await;
    let findings = payload(&answered);

    // Not shown now: Nor and Cal (2). That morning: 1 + 1 + 1 (3); its own
    // non-sharer is Nor again and is not added. Withheld now: Kim (1).
    assert_eq!(
        findings["left_out"],
        json!(6),
        "bug: the athletes not covered are not one sum: {answered}"
    );
    assert_eq!(
        findings["note"],
        "Up to 6 athletes are not covered by these findings. Never infer who they are, or why.",
        "{answered}"
    );
    let names: Vec<&str> = findings["findings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|finding| finding["athlete"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        ["Ana Able"],
        "bug: someone other than the one athlete in sight is named: {answered}"
    );
    let whole = answered.to_string();
    for leak in [
        "not_sharing",
        "unreadable",
        "missed_off",
        "missed_unreadable",
        "consent",
        "Nor Share",
        "Cal Closed",
        "Kim Kept",
    ] {
        assert!(
            !whole.contains(leak),
            "bug: the answer says who is not covered, or why (`{leak}`): {answered}"
        );
    }
    for unseen in [&nor, &cal, &kim] {
        assert_eq!(
            reads_of(&d.res, unseen, squad.group).await,
            [],
            "bug: an athlete who was not named is recorded as read"
        );
    }
}

#[tokio::test]
async fn a_finding_about_an_athlete_who_stopped_sharing_since_is_withheld() {
    let d = desk().await;
    let squad = squad(&d.res, "stopped-since").await;
    let ana = squad.athlete(&d.res, "Ana Able", true, true).await;
    ran(
        &d.res,
        &squad.brief,
        20,
        RunOutcome::Posted,
        &[(ana.id, "deep_fatigue_streak")],
        LeftOut::default(),
    )
    .await;
    let caseys = grant(&d.res, &squad.casey);

    let yesterday = call(&d.app, &caseys, "get_routine_findings", json!({})).await;
    assert!(
        payload(&yesterday).to_string().contains("Ana Able"),
        "test setup bug: the athlete was not named while she shared: {yesterday}"
    );
    stop_sharing(&d.res, squad.group, &ana).await;
    let today = call(&d.app, &caseys, "get_routine_findings", json!({})).await;

    let findings = payload(&today);
    assert_eq!(
        (&findings["findings"], &findings["left_out"]),
        (&json!([]), &json!(1)),
        "bug: an athlete who stopped sharing since the brief is still named, or is not counted: \
         {today}"
    );
    assert!(
        !today.to_string().contains("Ana Able") && !today.to_string().contains("deep_fatigue"),
        "bug: a stored finding outlived the sharing it was read under: {today}"
    );
    assert_eq!(
        reads_of(&d.res, &ana, squad.group).await.len(),
        1,
        "bug: the call after she stopped sharing is recorded as a read of her"
    );
}

#[tokio::test]
async fn an_athlete_who_left_the_roster_is_dropped_without_a_count() {
    let d = desk().await;
    let squad = squad(&d.res, "left-roster").await;
    let ana = squad.athlete(&d.res, "Ana Able", true, true).await;
    ran(
        &d.res,
        &squad.brief,
        3,
        RunOutcome::Posted,
        &[(ana.id, "plan_ended")],
        LeftOut::default(),
    )
    .await;
    d.res
        .common
        .repos
        .groups
        .remove_member(&squad.group.to_string(), ana.id)
        .await
        .unwrap();

    let answered = call(
        &d.app,
        &grant(&d.res, &squad.casey),
        "get_routine_findings",
        json!({}),
    )
    .await;

    // The coach still leads the group, so the roster fields stay.
    let findings = payload(&answered);
    assert_eq!(
        (&findings["findings"], &findings["left_out"]),
        (&json!([]), &json!(0)),
        "bug: an athlete who left the roster is named or counted: {answered}"
    );
}

#[tokio::test]
async fn an_unusual_break_is_not_served_to_an_outside_client() {
    let d = desk().await;
    let squad = squad(&d.res, "unusual-break").await;
    let ana = squad.athlete(&d.res, "Ana Able", true, true).await;
    let ben = squad.athlete(&d.res, "Ben Brook", true, true).await;
    ran(
        &d.res,
        &squad.brief,
        3,
        RunOutcome::Posted,
        &[(ana.id, "unusual_break"), (ben.id, "plan_ended")],
        LeftOut::default(),
    )
    .await;

    let answered = call(
        &d.app,
        &grant(&d.res, &squad.casey),
        "get_routine_findings",
        json!({}),
    )
    .await;

    let findings = payload(&answered);
    assert_eq!(
        (
            findings["findings"].as_array().map(Vec::len),
            &findings["left_out"]
        ),
        (Some(1), &json!(1)),
        "bug: an unusual break is served, or its athlete is not in the count: {answered}"
    );
    let whole = answered.to_string();
    assert!(
        !whole.contains("unusual_break") && !whole.contains("Ana Able"),
        "bug: an unusual break reached an outside AI tool: {answered}"
    );
    assert_eq!(
        reads_of(&d.res, &ana, squad.group).await,
        [],
        "bug: an athlete whose only finding is withheld is recorded as read"
    );
}

/// A routine a human coach built about one athlete, titled and worded as the
/// coach wrote it, as its card creates it.
async fn about_athlete(
    res: &ServerContext,
    casey: &Person,
    athlete: &Person,
    title: &str,
    instruction: &str,
) -> Routine {
    let repos = &res.common.repos;
    let draft = CustomDraft::try_new(
        Weekdays::of(&[Weekday::Mon]),
        7,
        instruction,
        Some(title),
        RoutineScope::Athlete,
        false,
    )
    .expect("bug: a valid routine about an athlete was refused");
    let owner = Owner::resolve(repos, casey.id, casey.tenant).await.unwrap();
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
    match created {
        Written::Done(routine) => *routine,
        other => panic!("bug: a routine about an athlete on the roster was not created: {other:?}"),
    }
}

/// The owner's ruling of 2026-12-02: over MCP Dravr itself names no athlete
/// in a list (`about` says "athlete", and there is no subject), and the
/// coach's own title and instruction are returned as the coach wrote them,
/// a name in them included. Nothing of the athlete is read to list it.
#[tokio::test]
async fn a_coachs_own_title_and_instruction_go_out_as_written_and_about_names_nobody() {
    const TITLE: &str = "Ana's weekly look";
    const INSTRUCTION: &str = "Summarise Ana's last seven days and tell me what to raise.";
    let d = desk().await;
    let squad = squad(&d.res, "about-athlete").await;
    let ana = squad.athlete(&d.res, "Ana Able", true, true).await;
    let weekly = about_athlete(&d.res, &squad.casey, &ana, TITLE, INSTRUCTION).await;
    ran(
        &d.res,
        &weekly,
        2,
        RunOutcome::Posted,
        &[],
        LeftOut::default(),
    )
    .await;
    let caseys = grant(&d.res, &squad.casey);

    let list = call(&d.app, &caseys, "list_routines", json!({})).await;

    let row = listed_row(payload(&list), weekly.id)
        .unwrap_or_else(|| panic!("bug: a coach's routine about an athlete is not listed: {list}"));
    assert_eq!(
        (&row["title"], &row["instruction"]),
        (&json!(TITLE), &json!(INSTRUCTION)),
        "bug: the coach's own words are not returned as written: {row}"
    );
    assert_eq!(
        (&row["about"], &row["days"]),
        (&json!("athlete"), &json!(["mon"])),
        "bug: `about` says more, or less, than that the routine is about an athlete: {row}"
    );
    assert!(
        row.get("subject").is_none(),
        "bug: the list carries a field saying who the routine is about: {row}"
    );
    // The roster name and the id are Dravr's to give, and it gives neither.
    assert!(
        !list.to_string().contains("Ana Able") && !list.to_string().contains(&ana.id.to_string()),
        "bug: Dravr itself named a member to an outside AI tool through the list: {list}"
    );
    let findings = call(&d.app, &caseys, "get_routine_findings", json!({})).await;
    let run = &payload(&findings)["runs"][0];
    assert_eq!(
        (&run["title"], &run["about"]),
        (&json!(TITLE), &json!("athlete")),
        "bug: a run does not carry the coach's own title as written: {findings}"
    );
    assert!(
        !findings.to_string().contains("Ana Able"),
        "bug: Dravr itself named a member through a run: {findings}"
    );
    assert_eq!(
        reads_of(&d.res, &ana, squad.group).await,
        [],
        "bug: listing a routine about an athlete is recorded as a read of them"
    );
}

#[tokio::test]
async fn stopped_sharing_reads_like_nothing_to_report() {
    let d = desk().await;
    let squad = squad(&d.res, "neutral").await;
    let ana = squad.athlete(&d.res, "Ana Able", true, true).await;
    let weekly = about_athlete(
        &d.res,
        &squad.casey,
        &ana,
        "Weekly look",
        "Summarise the last seven days and tell me the one thing to raise.",
    )
    .await;
    // One morning it found nothing to say; the next, after she stopped
    // sharing (or left, or had no data), it had nothing to work from.
    ran(
        &d.res,
        &weekly,
        20,
        RunOutcome::Empty,
        &[],
        LeftOut::default(),
    )
    .await;
    ran(
        &d.res,
        &weekly,
        10,
        RunOutcome::Skipped,
        &[],
        LeftOut::default(),
    )
    .await;
    ran(
        &d.res,
        &weekly,
        5,
        RunOutcome::Withheld,
        &[],
        LeftOut::default(),
    )
    .await;
    let caseys = grant(&d.res, &squad.casey);

    let answered = call(&d.app, &caseys, "get_routine_findings", json!({})).await;

    let runs = payload(&answered)["runs"].as_array().unwrap().clone();
    assert_eq!(runs.len(), 3, "{answered}");
    let without_time: BTreeSet<String> = runs
        .iter()
        .map(|run| {
            let mut run = run.clone();
            run.as_object_mut().unwrap().remove("ran_at");
            run.to_string()
        })
        .collect();
    assert_eq!(
        without_time.len(),
        1,
        "bug: a run that had nothing to work from can be told from one with nothing to report: \
         {answered}"
    );
    assert_eq!(runs[0]["outcome"], "nothing_posted", "{answered}");
    let list = call(&d.app, &caseys, "list_routines", json!({})).await;
    assert_eq!(
        listed_row(payload(&list), weekly.id).unwrap()["last_run_outcome"],
        "nothing_posted",
        "bug: the list tells the last run's stored outcome apart: {list}"
    );
    for stored_word in ["skipped", "withheld", "\"empty\""] {
        assert!(
            !answered.to_string().contains(stored_word) && !list.to_string().contains(stored_word),
            "bug: a stored outcome (`{stored_word}`) reached an outside AI tool"
        );
    }
}

// ── An athlete with a service that keeps its data in Dravr ─────────────────

/// An athlete of `squad` who shares and allowed AI tools, with Intervals.icu,
/// which an outside tool may be shown, and Garmin, whose terms keep its data
/// inside Dravr.
async fn with_a_kept_source(res: &Arc<ServerContext>, squad: &Squad, name: &str) -> Person {
    let athlete = squad.athlete(res, name, true, true).await;
    seed_activities(res, &athlete, GARMIN, &[]).await;
    athlete
}

/// The owner's ruling of 2026-12-02. A reason computed from training may
/// rest on a service whose terms keep its data inside Dravr, so for an
/// athlete who connected one, only a reason from Dravr's own records is
/// served. With nothing servable left they are not named, they raise the
/// count, and nothing is put on their record.
#[tokio::test]
async fn a_reason_from_training_is_not_served_for_an_athlete_with_a_kept_source() {
    let d = desk().await;
    let squad = squad(&d.res, "kept-source").await;
    let mia = with_a_kept_source(&d.res, &squad, "Mia Mixed").await;
    let ana = squad.athlete(&d.res, "Ana Able", true, true).await;
    ran(
        &d.res,
        &squad.brief,
        3,
        RunOutcome::Posted,
        &[
            (mia.id, "deep_fatigue_streak"),
            (ana.id, "deep_fatigue_streak"),
        ],
        LeftOut::default(),
    )
    .await;

    let answered = call(
        &d.app,
        &grant(&d.res, &squad.casey),
        "get_routine_findings",
        json!({}),
    )
    .await;
    let findings = payload(&answered);

    let served: Vec<(&str, &str)> = findings["findings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|finding| {
            (
                finding["athlete"].as_str().unwrap(),
                finding["reason"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        served,
        [("Ana Able", "deep_fatigue_streak")],
        "bug: an athlete with only readable sources is not named for a reason from training, \
         or one with a kept source is: {answered}"
    );
    assert_eq!(
        findings["left_out"],
        json!(1),
        "bug: the athlete whose only finding is withheld does not raise the count: {answered}"
    );
    assert!(
        !answered.to_string().contains("Mia Mixed"),
        "bug: an athlete with a kept source is named for a reason computed from training: \
         {answered}"
    );
    assert_eq!(
        reads_of(&d.res, &mia, squad.group).await,
        [],
        "bug: an athlete who was not named is recorded as read"
    );
    assert_eq!(
        reads_of(&d.res, &ana, squad.group).await.len(),
        1,
        "bug: the athlete who was named has no line on their record"
    );
}

#[tokio::test]
async fn an_athlete_with_a_kept_source_is_named_for_what_dravr_itself_recorded() {
    let d = desk().await;
    let squad = squad(&d.res, "kept-source-plan").await;
    let mia = with_a_kept_source(&d.res, &squad, "Mia Mixed").await;
    // Two mornings: one reason from her plan, one from her training.
    ran(
        &d.res,
        &squad.brief,
        20,
        RunOutcome::Posted,
        &[(mia.id, "nothing_received")],
        LeftOut::default(),
    )
    .await;
    ran(
        &d.res,
        &squad.brief,
        3,
        RunOutcome::Posted,
        &[(mia.id, "plan_ended")],
        LeftOut::default(),
    )
    .await;

    let answered = call(
        &d.app,
        &grant(&d.res, &squad.casey),
        "get_routine_findings",
        json!({}),
    )
    .await;
    let findings = payload(&answered);

    let served: Vec<(&str, &str)> = findings["findings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|finding| {
            (
                finding["athlete"].as_str().unwrap(),
                finding["reason"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        served,
        [("Mia Mixed", "plan_ended")],
        "bug: an athlete with a kept source is not named for the one reason Dravr raised from \
         its own records, or is served another: {answered}"
    );
    assert!(
        !answered.to_string().contains("nothing_received"),
        "bug: a reason computed from training reached an outside AI tool for an athlete with a \
         kept source: {answered}"
    );
    assert_eq!(
        findings["left_out"],
        json!(0),
        "bug: an athlete who is named is also counted as not covered: {answered}"
    );
    assert_eq!(
        reads_of(&d.res, &mia, squad.group).await,
        [(
            "get_routine_findings".to_owned(),
            RecordedTransport::Served(Transport::McpHttp)
        )],
        "bug: the athlete who was named has no line on their record"
    );
}

/// What `findings` serve, as (athlete, reason), in the order served.
fn served_pairs(findings: &Value) -> Vec<(&str, &str)> {
    findings["findings"]
        .as_array()
        .unwrap_or_else(|| panic!("bug: a human coach is served no findings: {findings}"))
        .iter()
        .map(|finding| {
            (
                finding["athlete"].as_str().unwrap(),
                finding["reason"].as_str().unwrap(),
            )
        })
        .collect()
}

/// The brief lists an athlete once, for the first reason open, and every
/// reason computed from training ranks above the ones Dravr raises from its
/// own records. With the other open reasons stored beside the listed one,
/// an athlete with a kept source is served `plan_ended` on the morning a
/// training reason is listed above it.
#[tokio::test]
async fn a_servable_reason_open_beside_a_training_one_is_served() {
    let d = desk().await;
    let squad = squad(&d.res, "beside").await;
    let mia = with_a_kept_source(&d.res, &squad, "Mia Mixed").await;
    let ana = squad.athlete(&d.res, "Ana Able", true, true).await;
    briefed(
        &d.res,
        &squad.brief,
        3,
        &[
            (
                mia.id,
                "deep_fatigue_streak",
                &["unverified_figure", "plan_ended"],
            ),
            (ana.id, "deep_fatigue_streak", &["plan_ended"]),
        ],
    )
    .await;

    let answered = call(
        &d.app,
        &grant(&d.res, &squad.casey),
        "get_routine_findings",
        json!({}),
    )
    .await;
    let findings = payload(&answered);

    let mut served = served_pairs(findings);
    served.sort_unstable();
    assert_eq!(
        served,
        [
            // Nothing is held back about Ana: the reason she was listed for,
            // and no more.
            ("Ana Able", "deep_fatigue_streak"),
            ("Mia Mixed", "plan_ended"),
        ],
        "bug: an athlete with a kept source is not served the one reason Dravr raised from its \
         own records that morning, or one with none is served beyond the listed reason: \
         {answered}"
    );
    assert_eq!(
        findings["left_out"],
        json!(0),
        "bug: an athlete who is named is also counted as not covered: {answered}"
    );
    for withheld in ["unverified_figure", "also_open"] {
        assert!(
            !answered.to_string().contains(withheld),
            "bug: `{withheld}` reached an outside AI tool: {answered}"
        );
    }
    assert_eq!(
        reads_of(&d.res, &mia, squad.group).await.len(),
        1,
        "bug: the athlete who was named has no line on their record"
    );
}

/// Whether `plan_ended` is served on a morning does not depend on whether a
/// training reason opened above it: it is served on both.
#[tokio::test]
async fn a_training_reason_opening_does_not_hide_the_servable_one() {
    let d = desk().await;
    let squad = squad(&d.res, "two-mornings").await;
    let mia = with_a_kept_source(&d.res, &squad, "Mia Mixed").await;
    briefed(&d.res, &squad.brief, 30, &[(mia.id, "plan_ended", &[])]).await;
    briefed(
        &d.res,
        &squad.brief,
        6,
        &[(mia.id, "nothing_received", &["plan_ended"])],
    )
    .await;
    let since = (Timestamp::now() - Elapsed::hours(48)).to_rfc3339();

    let answered = call(
        &d.app,
        &grant(&d.res, &squad.casey),
        "get_routine_findings",
        json!({ "since": since }),
    )
    .await;
    let findings = payload(&answered);

    assert_eq!(
        served_pairs(findings),
        [("Mia Mixed", "plan_ended"), ("Mia Mixed", "plan_ended")],
        "bug: `plan_ended` is not served on both mornings it was open: {answered}"
    );
    let mornings: BTreeSet<&str> = findings["findings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|finding| finding["listed_at"].as_str().unwrap())
        .collect();
    assert_eq!(
        mornings.len(),
        2,
        "bug: the two findings are not one for each morning: {answered}"
    );
    assert!(
        !answered.to_string().contains("nothing_received"),
        "bug: the training reason that opened on the second morning is served: {answered}"
    );
}

/// A reason that speaks of a plan an outside client is never shown is not
/// served from beside the listed one either.
#[tokio::test]
async fn a_plan_that_stays_in_dravr_is_not_spoken_of_from_beside_the_listed_reason() {
    let d = desk().await;
    let squad = squad(&d.res, "beside-plan").await;
    let mia = with_a_kept_source(&d.res, &squad, "Mia Mixed").await;
    let today = Timestamp::now().utc_date();
    let start = today - Elapsed::days(7 * 12);
    let goal = GoalRace {
        name: "Autumn Classic".to_owned(),
        date: ymd(start + Elapsed::days(7 * 10 - 1)),
        discipline: "road".to_owned(),
        priority: RacePriority::A,
    };
    let phases = [phase(PhaseKind::Base, start, 10)];
    let in_dravr = TransportPolicy::FirstPartyOnly;
    live_plan_stamped(&d.res, &mia, &goal, &[], &phases, in_dravr).await;
    briefed(
        &d.res,
        &squad.brief,
        3,
        &[(mia.id, "deep_fatigue_streak", &["plan_ended"])],
    )
    .await;

    let answered = call(
        &d.app,
        &grant(&d.res, &squad.casey),
        "get_routine_findings",
        json!({}),
    )
    .await;
    let findings = payload(&answered);

    assert_eq!(
        (served_pairs(findings).len(), &findings["left_out"]),
        (0, &json!(1)),
        "bug: `plan_ended` is served from beside the listed reason though the plan stays in \
         Dravr, or its athlete is not counted: {answered}"
    );
    assert!(
        !answered.to_string().contains("Mia Mixed"),
        "bug: an athlete with nothing servable left is named: {answered}"
    );
    assert_eq!(
        reads_of(&d.res, &mia, squad.group).await,
        [],
        "bug: an athlete who was not named is recorded as read"
    );
}

/// The owner's ruling of 2026-12-02: what was held back when the brief ran
/// stays held for that morning's finding. An athlete who had a kept source
/// then, and disconnected it since (its cached sessions purged with it), is
/// today one with only readable sources; the reason computed from their
/// training that morning is still not served.
#[tokio::test]
async fn a_source_disconnected_since_does_not_release_what_the_brief_listed() {
    let d = desk().await;
    let squad = squad(&d.res, "disconnected").await;
    let dee = squad.athlete(&d.res, "Dee Dropped", true, true).await;
    let nia = squad.athlete(&d.res, "Nia Native", true, true).await;
    let training_held = HeldAtListing {
        training: true,
        plan: false,
    };
    let nothing_held = HeldAtListing {
        training: false,
        plan: false,
    };
    let brief = &squad.brief;
    let fatigue = "deep_fatigue_streak";
    briefed_while_held(&d.res, brief, 30, (dee.id, fatigue), training_held).await;
    briefed_while_held(&d.res, brief, 6, (nia.id, fatigue), nothing_held).await;
    let since = (Timestamp::now() - Elapsed::hours(48)).to_rfc3339();

    let answered = call(
        &d.app,
        &grant(&d.res, &squad.casey),
        "get_routine_findings",
        json!({ "since": since }),
    )
    .await;
    let findings = payload(&answered);

    assert_eq!(
        (served_pairs(findings), &findings["left_out"]),
        (vec![("Nia Native", "deep_fatigue_streak")], &json!(1)),
        "bug: a reason computed from training while a source was kept is served once that \
         source is gone, or an athlete with nothing held is withheld: {answered}"
    );
    assert_eq!(
        reads_of(&d.res, &dee, squad.group).await,
        [],
        "bug: an athlete who was not named is recorded as read"
    );
}

/// A plan that stayed in Dravr when the brief ran, replaced by an ordinary
/// one since: `plan_ended` spoke of the first, and is still not served.
#[tokio::test]
async fn a_plan_replaced_since_does_not_release_what_the_brief_said_of_the_first() {
    let d = desk().await;
    let squad = squad(&d.res, "replaced-plan").await;
    let pia = squad.athlete(&d.res, "Pia Private", true, true).await;
    let ana = squad.athlete(&d.res, "Ana Able", true, true).await;
    let today = Timestamp::now().utc_date();
    let start = today - Elapsed::days(7 * 12);
    let goal = GoalRace {
        name: "Autumn Classic".to_owned(),
        date: ymd(start + Elapsed::days(7 * 10 - 1)),
        discipline: "road".to_owned(),
        priority: RacePriority::A,
    };
    let phases = [phase(PhaseKind::Base, start, 10)];
    // The plans as they stand at the call: both may be shown outside.
    live_plan(&d.res, &pia, &goal, &[], &phases).await;
    live_plan(&d.res, &ana, &goal, &[], &phases).await;
    let plan_held = HeldAtListing {
        training: false,
        plan: true,
    };
    let nothing_held = HeldAtListing {
        training: false,
        plan: false,
    };
    let brief = &squad.brief;
    briefed_while_held(&d.res, brief, 30, (pia.id, "plan_ended"), plan_held).await;
    briefed_while_held(&d.res, brief, 6, (ana.id, "plan_ended"), nothing_held).await;
    let since = (Timestamp::now() - Elapsed::hours(48)).to_rfc3339();

    let answered = call(
        &d.app,
        &grant(&d.res, &squad.casey),
        "get_routine_findings",
        json!({ "since": since }),
    )
    .await;
    let findings = payload(&answered);

    assert_eq!(
        (served_pairs(findings), &findings["left_out"]),
        (vec![("Ana Able", "plan_ended")], &json!(1)),
        "bug: `plan_ended` said of a plan that stayed in Dravr is served once that plan is \
         replaced, or one said of an ordinary plan is withheld: {answered}"
    );
    assert_eq!(
        reads_of(&d.res, &pia, squad.group).await,
        [],
        "bug: an athlete who was not named is recorded as read"
    );
}

/// What is held at the call withholds too, though nothing was when the brief
/// ran: a source connected since. And an athlete listed for an unusual break
/// is served the first servable reason stored beside it, not nothing.
#[tokio::test]
async fn what_is_held_now_withholds_too_and_a_break_does_not_hide_what_ranks_after_it() {
    let d = desk().await;
    let squad = squad(&d.res, "held-now").await;
    let mia = with_a_kept_source(&d.res, &squad, "Mia Mixed").await;
    let bo = squad.athlete(&d.res, "Bo Break", true, true).await;
    let nothing_held = HeldAtListing {
        training: false,
        plan: false,
    };
    let brief = &squad.brief;
    let fatigue = "deep_fatigue_streak";
    briefed_while_held(&d.res, brief, 6, (mia.id, fatigue), nothing_held).await;
    briefed(
        &d.res,
        brief,
        3,
        &[(
            bo.id,
            "unusual_break",
            &["plan_draft_waiting", "plan_ended"],
        )],
    )
    .await;

    let answered = call(
        &d.app,
        &grant(&d.res, &squad.casey),
        "get_routine_findings",
        json!({}),
    )
    .await;
    let findings = payload(&answered);

    assert_eq!(
        (served_pairs(findings), &findings["left_out"]),
        (vec![("Bo Break", "plan_draft_waiting")], &json!(1)),
        "bug: an athlete with a kept source now is served a training reason because none was \
         held when the brief ran, or one listed for an unusual break is served nothing, or \
         more than the first reason beside it: {answered}"
    );
    assert!(
        !answered.to_string().contains("unusual_break"),
        "bug: an unusual break reached an outside AI tool: {answered}"
    );
}

/// A session `athlete` recorded two days ago that Intervals.icu relayed from
/// `source`, in the cache beside their own.
async fn relayed_session(res: &Arc<ServerContext>, athlete: &Person, source: &str) {
    let session = ActivityBuilder::new(
        format!("relayed-{source}"),
        format!("ride relayed from {source}"),
        SportType::Ride,
        Timestamp::now() - Elapsed::days(2),
        3_600,
        INTERVALS_ICU.to_owned(),
    )
    .source(source)
    .build();
    res.common
        .repos
        .activity_cache
        .upsert_activities(athlete.id, &athlete.tenant, INTERVALS_ICU, &[session])
        .await
        .unwrap();
}

/// The owner's ruling of 2026-12-02: a session relayed from a service whose
/// terms keep its data inside Dravr makes its athlete one with a kept
/// source, though they connected only the relay. Garmin relayed by
/// Intervals.icu may be served anywhere, and does not.
#[tokio::test]
async fn a_session_relayed_from_a_kept_service_counts_as_a_kept_source() {
    let d = desk().await;
    let squad = squad(&d.res, "relayed").await;
    let cora = squad.athlete(&d.res, "Cora Coros", true, true).await;
    relayed_session(&d.res, &cora, COROS).await;
    let gary = squad.athlete(&d.res, "Gary Garmin", true, true).await;
    relayed_session(&d.res, &gary, GARMIN).await;
    let nia = squad.athlete(&d.res, "Nia Native", true, true).await;
    ran(
        &d.res,
        &squad.brief,
        3,
        RunOutcome::Posted,
        &[
            (cora.id, "deep_fatigue_streak"),
            (gary.id, "deep_fatigue_streak"),
            (nia.id, "deep_fatigue_streak"),
        ],
        LeftOut::default(),
    )
    .await;

    let answered = call(
        &d.app,
        &grant(&d.res, &squad.casey),
        "get_routine_findings",
        json!({}),
    )
    .await;
    let findings = payload(&answered);

    let mut named: Vec<&str> = findings["findings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|finding| finding["athlete"].as_str().unwrap())
        .collect();
    named.sort_unstable();
    assert_eq!(
        named,
        ["Gary Garmin", "Nia Native"],
        "bug: a reason from training is served for an athlete with a session relayed from a \
         kept service, or withheld for one with none: {answered}"
    );
    assert_eq!(
        findings["left_out"],
        json!(1),
        "bug: the athlete with a relayed kept session does not raise the count: {answered}"
    );
    assert_eq!(
        reads_of(&d.res, &cora, squad.group).await,
        [],
        "bug: an athlete who was not named is recorded as read"
    );
}

/// A plan built from data that stays inside Dravr is never described to an
/// outside client, so neither is the reason that says it ended.
#[tokio::test]
async fn a_plan_that_stays_in_dravr_is_not_spoken_of() {
    let d = desk().await;
    let squad = squad(&d.res, "plan-in-dravr").await;
    let pia = squad.athlete(&d.res, "Pia Private", true, true).await;
    let ana = squad.athlete(&d.res, "Ana Able", true, true).await;
    let today = Timestamp::now().utc_date();
    let start = today - Elapsed::days(7 * 12);
    let goal = GoalRace {
        name: "Autumn Classic".to_owned(),
        date: ymd(start + Elapsed::days(7 * 10 - 1)),
        discipline: "road".to_owned(),
        priority: RacePriority::A,
    };
    let phases = [phase(PhaseKind::Base, start, 10)];
    live_plan_stamped(
        &d.res,
        &pia,
        &goal,
        &[],
        &phases,
        TransportPolicy::FirstPartyOnly,
    )
    .await;
    live_plan(&d.res, &ana, &goal, &[], &phases).await;
    ran(
        &d.res,
        &squad.brief,
        3,
        RunOutcome::Posted,
        &[(pia.id, "plan_ended"), (ana.id, "plan_ended")],
        LeftOut::default(),
    )
    .await;

    let answered = call(
        &d.app,
        &grant(&d.res, &squad.casey),
        "get_routine_findings",
        json!({}),
    )
    .await;
    let findings = payload(&answered);

    let named: Vec<&str> = findings["findings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|finding| finding["athlete"].as_str().unwrap())
        .collect();
    assert_eq!(
        named,
        ["Ana Able"],
        "bug: `plan_ended` is served for a plan an outside client is never shown, or withheld \
         for one it may be: {answered}"
    );
    assert_eq!(
        findings["left_out"],
        json!(1),
        "bug: the athlete whose plan reason is withheld does not raise the count: {answered}"
    );
    assert_eq!(
        reads_of(&d.res, &pia, squad.group).await,
        [],
        "bug: an athlete whose plan reason is withheld is recorded as read"
    );
}

// ── Arguments a read tool does not know ────────────────────────────────────

#[tokio::test]
async fn a_read_tool_ignores_an_argument_it_does_not_know() {
    let d = desk().await;
    let robin = person(&d.res, "robin@unknown-args.test", "Robin").await;
    let legs = built(&d.res, &robin, "Legs check").await;
    ran(
        &d.res,
        &legs,
        2,
        RunOutcome::Posted,
        &[],
        LeftOut::default(),
    )
    .await;
    let robins = grant(&d.res, &robin);

    let list = call(
        &d.app,
        &robins,
        "list_routines",
        json!({ "limit": 10, "format": "json" }),
    )
    .await;
    assert!(
        listed_row(payload(&list), legs.id).is_some(),
        "bug: the list answers an argument it does not know with something other than the list: \
         {list}"
    );
    let until = Timestamp::now().to_rfc3339();
    let findings = call(
        &d.app,
        &robins,
        "get_routine_findings",
        json!({ "until": until, "limit": 5, "format": "toon" }),
    )
    .await;
    assert_eq!(
        payload(&findings)["runs"].as_array().map(Vec::len),
        Some(1),
        "bug: findings answer an argument they do not know with something other than the runs: \
         {findings}"
    );

    // The two tools that write still refuse what they do not take.
    for (tool, arguments) in [
        (
            "set_routine_state",
            json!({ "routine_id": legs.id, "state": "paused", "limit": 10 }),
        ),
        (
            "delete_routine",
            json!({ "routine_id": legs.id, "format": "json" }),
        ),
    ] {
        let answered = call(&d.app, &robins, tool, arguments).await;
        assert_eq!(
            refusal(&answered)["error_code"],
            "set_up_in_dravr",
            "bug: {tool} took an argument it does not know: {answered}"
        );
    }
    assert_eq!(
        stored(&d.res, &legs).await,
        Some(legs),
        "bug: a write carrying an argument it does not take still wrote"
    );
}

// ── Routines that do not exist here ────────────────────────────────────────

/// Turn the unusual-break routine on for `who`, as its card does.
async fn nudge_on(res: &ServerContext, who: &Person) -> Routine {
    let repos = &res.common.repos;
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

/// How many consent receipts `who` holds for the unusual-break routine.
async fn receipts(res: &ServerContext, who: &Person) -> usize {
    res.common
        .repos
        .routine_consents
        .consent_events(who.tenant, who.id, BREAK_BASELINE_PURPOSE)
        .await
        .unwrap()
        .len()
}

/// `routine` is one its owner `who` has in Dravr and that does not exist
/// for their AI tool.
///
/// It is not listed, no run of it is served, and a pause or a delete is
/// answered exactly as for an id nobody has, leaving it as it was.
async fn assert_does_not_exist_here(d: &Desk, who: &Person, routine: &Routine, what: &str) {
    ran(
        &d.res,
        routine,
        1,
        RunOutcome::Posted,
        &[],
        LeftOut::default(),
    )
    .await;
    let before = stored(&d.res, routine).await;
    assert!(before.is_some(), "test setup bug: {what} is not stored");
    let whose = grant(&d.res, who);
    let unknown = Uuid::new_v4();

    let list = call(&d.app, &whose, "list_routines", json!({})).await;
    assert!(
        listed_row(payload(&list), routine.id).is_none(),
        "bug: {what} is listed to an outside AI tool: {list}"
    );
    for flag in ["baseline_available", "standing_by"] {
        assert!(
            !list.to_string().contains(flag),
            "bug: the list says something about the unusual-break routine (`{flag}`): {list}"
        );
    }
    let findings = call(&d.app, &whose, "get_routine_findings", json!({})).await;
    assert!(
        !findings.to_string().contains(&routine.id.to_string())
            && !findings.to_string().contains(routine.kind.as_str()),
        "bug: a run of {what} is served to an outside AI tool: {findings}"
    );
    for (tool, arguments) in [
        ("set_routine_state", json!({ "state": "paused" })),
        ("set_routine_state", json!({ "state": "active" })),
        ("delete_routine", json!({})),
    ] {
        let with = |id: Uuid| {
            let mut arguments = arguments.clone();
            arguments["routine_id"] = json!(id);
            arguments
        };
        let for_it = call(&d.app, &whose, tool, with(routine.id)).await;
        let for_nobody = call(&d.app, &whose, tool, with(unknown)).await;
        assert_not_found(&for_it, what);
        assert_eq!(
            for_it["result"], for_nobody["result"],
            "bug: {tool} answers for {what} other than for an id nobody has"
        );
    }
    assert_eq!(
        stored(&d.res, routine).await,
        before,
        "bug: a call from an outside AI tool touched {what}"
    );
}

#[tokio::test]
async fn the_break_routine_does_not_exist_over_mcp() {
    let d = desk().await;
    let robin = person(&d.res, "robin@break.test", "Robin").await;
    let nudge = nudge_on(&d.res, &robin).await;
    let receipts_before = receipts(&d.res, &robin).await;
    assert!(
        receipts_before > 0,
        "test setup bug: turning it on left no receipt"
    );

    assert_does_not_exist_here(&d, &robin, &nudge, "the unusual-break routine").await;

    assert_eq!(
        receipts(&d.res, &robin).await,
        receipts_before,
        "bug: a pause or a delete from an outside AI tool withdrew the athlete's consent"
    );
    assert_eq!(
        stored(&d.res, &nudge).await.map(|routine| routine.state),
        Some(RoutineState::Active),
        "bug: the unusual-break routine was paused from outside Dravr"
    );
}

#[tokio::test]
async fn the_kinds_an_owner_is_never_shown_do_not_exist_over_mcp() {
    let d = desk().await;
    let robin = person(&d.res, "robin@hidden-kinds.test", "Robin").await;
    let routines = &d.res.common.repos.routines;

    routines
        .ensure_builtin_routine(&NewBuiltinRoutine {
            tenant_id: robin.tenant,
            owner: robin.id,
            kind: RoutineKind::ActivityLanded,
            scope: RoutineScope::Me,
            trigger: RoutineTrigger::ActivityLanded(ActivityFilter::default()),
            at: Timestamp::now(),
        })
        .await
        .unwrap();
    let reaction = builtin(&d.res, &robin, RoutineKind::ActivityLanded).await;
    assert_does_not_exist_here(&d, &robin, &reaction, "the reaction to a synced workout").await;

    routines
        .wake_commitment_verdict(robin.tenant, robin.id, Timestamp::now())
        .await
        .unwrap();
    let verdict = builtin(&d.res, &robin, RoutineKind::CommitmentVerdict).await;
    assert_does_not_exist_here(&d, &robin, &verdict, "the commitment verdict").await;

    routines
        .ensure_group_routine(&NewGroupRoutine {
            tenant_id: robin.tenant,
            owner: robin.id,
            kind: RoutineKind::GroupDigest,
            group: Uuid::new_v4(),
            schedule: Schedule::try_new(Weekdays::of(&[Weekday::Mon]), GROUP_DIGEST_HOUR).unwrap(),
            at: Timestamp::now(),
        })
        .await
        .unwrap();
    let digest = routines
        .group_routines(robin.tenant, RoutineKind::GroupDigest)
        .await
        .unwrap()
        .pop()
        .expect("the group's routine");
    assert_does_not_exist_here(&d, &robin, &digest, "a group's weekly digest").await;
}
