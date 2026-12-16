// ABOUTME: The agent seeder deletes catalogue-owned agents whose markdown directory is gone, and never mistakes an install for one
// ABOUTME: A merged agent hands its conversations, groups, installs, plans and pushed workouts over
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use crate::common;

use pierre_core::transport::TransportPolicy;
use std::fs;
use std::path::Path;
use std::sync::Arc;

use dravr_tronc::dates::Timestamp;
use pierre_core::errors::ErrorCode;
use pierre_core::models::agents::Agent;
use pierre_core::models::groups::{GroupDigestMode, GroupRespondMode, UpdateGroupRequest};
use pierre_core::models::workout_template::{CalendarEventSource, PrescribedWorkout};
use pierre_core::models::{
    AgentCategory, AgentVisibility, CoachingGroup, CreateAgentRequest, CreateSystemAgentRequest,
    SportType, Tenant, TenantId, User,
};
use pierre_database::repositories::training_plans::{
    PlanAuthor, PlanOutlineInput, PlanWeekInput, SavePlanBundleParams,
};
use pierre_database::repositories::AgentHandOver;
use pierre_database::RepositoryRegistry;
use pierre_memory::training_plans::{GoalRace, PlannedDay, RacePriority};
use pierre_seeders::agents::{self, SeedArgs};
use pierre_seeders::bootstrap::{self, SeedArgs as BootstrapArgs};
use tempfile::TempDir;
use uuid::Uuid;

const KEPT: &str = "kept-coach";
const RETIRED: &str = "retired-coach";
const BROKEN: &str = "broken-coach";
const COACH_TOOL: &str = "coach-tool-agent";

/// Bootstrap an admin so the agent seeder has one to own the rows.
async fn seeded_repos() -> (Arc<RepositoryRegistry>, Uuid, TenantId) {
    let database = common::create_test_database().await.unwrap();
    let repos = Arc::clone(database.repositories());
    bootstrap::run(
        BootstrapArgs {
            admin_email: "admin@dravr.ai".to_owned(),
            admin_password: "AdminPass123!".to_owned(),
            demo_password: None,
        },
        &repos,
    )
    .await
    .unwrap();
    let admin = repos
        .seeder
        .seed_get_admin_user()
        .await
        .unwrap()
        .expect("bootstrap seeds an admin");
    let tenant = repos
        .seeder
        .seed_get_user_tenant(admin.id)
        .await
        .unwrap()
        .expect("the admin has a tenant");
    (repos, admin.id, TenantId::parse_str(&tenant).unwrap())
}

/// Write one canonical `en.md` in the `<category>/<slug>/` layout the seeder
/// scans; `replaces` declares the retired agents this one absorbs.
fn write_agent(checkout: &Path, slug: &str, replaces: Option<&str>) {
    write_tagged_agent(checkout, slug, replaces, "prune");
}

/// [`write_agent`] under the one tag `tag`.
fn write_tagged_agent(checkout: &Path, slug: &str, replaces: Option<&str>, tag: &str) {
    let dir = checkout.join("mobility").join(slug);
    fs::create_dir_all(&dir).unwrap();
    let replaces = replaces.map_or_else(String::new, |r| format!("replaces: [{r}]\n"));
    fs::write(
        dir.join("en.md"),
        format!(
            "---\nname: {slug}\ntitle: {slug} title\ncategory: mobility\ntags: [{tag}]\n\
             prerequisites:\n  providers: []\n  min_activities: 0\n  activity_types: []\n\
             visibility: tenant\n{replaces}---\n\n## Purpose\nA coach that exercises the prune pass.\n\n\
             ## Instructions\nYou are {slug}. Say so.\n"
        ),
    )
    .unwrap();
}

fn remove_agent(checkout: &Path, slug: &str) {
    fs::remove_dir_all(checkout.join("mobility").join(slug)).unwrap();
}

async fn seed(repos: &RepositoryRegistry, checkout: &Path, dry_run: bool) -> bool {
    agents::run(
        SeedArgs {
            agents_dir: checkout.to_path_buf(),
            dry_run,
        },
        repos,
    )
    .await
    .is_ok()
}

async fn agent_id(repos: &RepositoryRegistry, slug: &str, tenant: TenantId) -> Option<String> {
    repos
        .seeder
        .seed_find_agent_by_slug(slug, &tenant.to_string())
        .await
        .unwrap()
        .map(|(id, _)| id)
}

async fn conversation_bound_to(
    repos: &RepositoryRegistry,
    user: Uuid,
    tenant: TenantId,
    agent: &str,
) -> String {
    repos
        .chat
        .create_conversation(
            &user.to_string(),
            tenant,
            "Prune",
            "test-model",
            Some(agent),
            None,
        )
        .await
        .unwrap()
        .id
}

/// A room `user` opened in `group`, bound to `agent`.
async fn room_bound_to(
    repos: &RepositoryRegistry,
    user: Uuid,
    tenant: TenantId,
    agent: &str,
    group: Uuid,
) -> String {
    repos
        .chat
        .create_conversation(
            &user.to_string(),
            tenant,
            "Prune room",
            "test-model",
            Some(agent),
            Some(&group.to_string()),
        )
        .await
        .unwrap()
        .id
}

/// A person who coaches others, in a tenant of their own.
async fn a_coach(repos: &RepositoryRegistry) -> (Uuid, TenantId) {
    let user = User::new("coach@dravr.ai".to_owned(), "hash".to_owned(), None);
    repos.users.create(&user).await.unwrap();
    repos.users.set_coaches_others(user.id, true).await.unwrap();
    let tenant_id = TenantId::generate();
    let now = Timestamp::now();
    repos
        .tenants
        .create(&Tenant {
            id: tenant_id,
            name: "Coach".to_owned(),
            slug: format!("coach-{tenant_id}"),
            domain: None,
            plan: "professional".to_owned(),
            owner_user_id: user.id,
            created_at: now,
            updated_at: now,
        })
        .await
        .unwrap();
    (user.id, tenant_id)
}

async fn conversation_agent(
    repos: &RepositoryRegistry,
    conversation_id: &str,
    user: Uuid,
    tenant: TenantId,
) -> Option<String> {
    repos
        .chat
        .get_conversation(conversation_id, &user.to_string(), tenant)
        .await
        .unwrap()
        .expect("the conversation survives the prune")
        .agent_id
}

async fn group_bound_to(
    repos: &RepositoryRegistry,
    owner: Uuid,
    tenant: TenantId,
    agent: &str,
) -> Uuid {
    let now = Timestamp::now();
    repos
        .groups
        .create_group(
            tenant,
            &CoachingGroup {
                id: Uuid::new_v4(),
                tenant_id: tenant.to_string(),
                name: "Prune group".to_owned(),
                description: None,
                agent_id: agent.to_owned(),
                owner_id: owner,
                coach_user_id: None,
                peer_data_sharing: false,
                respond_mode: GroupRespondMode::default(),
                digest_mode: GroupDigestMode::Off,
                max_members: 10,
                is_active: true,
                channel_type: None,
                channel_chat_id: None,
                chat_connection: None,
                created_at: now,
                updated_at: now,
            },
        )
        .await
        .unwrap()
        .id
}

async fn group_agent(repos: &RepositoryRegistry, group_id: Uuid, tenant: TenantId) -> String {
    repos
        .groups
        .get_group(&group_id.to_string(), tenant)
        .await
        .unwrap()
        .expect("the group survives the prune")
        .agent_id
}

/// A goal race is required to save an outline; its content is irrelevant here.
fn goal_race() -> GoalRace {
    GoalRace {
        name: "Prune Classic".to_owned(),
        date: "2027-05-01".to_owned(),
        discipline: "trail run".to_owned(),
        priority: RacePriority::A,
    }
}

/// The athlete's season, laid by agent `author` (its id, as a chat turn
/// records it) with one week of its own.
async fn season_authored_by(
    repos: &RepositoryRegistry,
    user: Uuid,
    tenant: TenantId,
    author: &str,
) {
    let race = goal_race();
    let days = vec![PlannedDay {
        date: "2027-04-05".to_owned(),
        sport: "run".to_owned(),
        workout: "long trail run".to_owned(),
        title: None,
        duration_min: Some(120),
        intensity: "Z2".to_owned(),
        steps: Vec::new(),
        fueling: None,
        template_slug: None,
        template_params: None,
        template_source: None,
        template_preset: None,
        envelope: None,
        coach_original: None,
        coach_added: false,
        coach_call: None,
    }];
    repos
        .training_plans
        .save_plan_bundle(&SavePlanBundleParams {
            tenant_id: &tenant.to_string(),
            user_id: &user.to_string(),
            author: PlanAuthor::agent(author),
            goal_fact_id: None,
            replace_season: false,
            outline: Some(PlanOutlineInput {
                goal_race: Some(&race),
                races: Some(&[]),
                strategy: "Build, then taper.",
                flavour: None,
                season_start: None,
                season_end: None,
                phases: &[],
                source_conversation_id: None,
            }),
            weeks: &[PlanWeekInput {
                week_start: "2027-04-05",
                focus: "long runs",
                days: &days,
                adjustment_reason: "",
                phase_index: None,
            }],
            transport_policy: TransportPolicy::AnyTransport,
        })
        .await
        .unwrap();
}

/// The athlete's active season: its strategy, its outline's author and the
/// author of each active week.
async fn season_authors(
    repos: &RepositoryRegistry,
    user: Uuid,
    tenant: TenantId,
) -> Option<(String, Option<String>, Vec<Option<String>>)> {
    let plan = repos
        .training_plans
        .get_active_plan(&tenant.to_string(), &user.to_string())
        .await
        .unwrap()?;
    let weeks = repos
        .training_plans
        .list_plan_weeks(&tenant.to_string(), &user.to_string(), &plan.id, false)
        .await
        .unwrap()
        .into_iter()
        .map(|week| week.author_agent_id)
        .collect();
    Some((plan.strategy, plan.author_agent_id, weeks))
}

/// The successor's published install counter, as the store screen prints it.
async fn listing_install_count(repos: &RepositoryRegistry, agent: &str) -> u32 {
    repos
        .store_listings
        .get_listing(agent)
        .await
        .unwrap()
        .expect("the catalogue publishes a listing for every agent")
        .install_count
}

/// How many of `agent`'s installs belong to `user`.
async fn installs_for(repos: &RepositoryRegistry, agent: &str, user: Uuid) -> usize {
    repos
        .agents
        .list_assignments(agent)
        .await
        .unwrap()
        .iter()
        .filter(|a| a.user_id == user.to_string())
        .count()
}

/// The catalogue is the whole roster: once an agent's directory is gone from the
/// checkout, the next seed deletes its row, and the store listing goes with it.
/// The surviving agent keeps the very same row.
#[tokio::test]
async fn an_agent_whose_directory_is_gone_is_deleted_on_the_next_seed() {
    let (repos, _, tenant) = seeded_repos().await;
    let checkout = TempDir::new().unwrap();
    write_agent(checkout.path(), KEPT, None);
    write_agent(checkout.path(), RETIRED, None);
    assert!(seed(&repos, checkout.path(), false).await);

    let kept = agent_id(&repos, KEPT, tenant)
        .await
        .expect("the kept coach is seeded");
    let retired = agent_id(&repos, RETIRED, tenant)
        .await
        .expect("the retired coach is seeded while its file exists");
    assert!(
        repos
            .store_listings
            .get_listing(&retired)
            .await
            .unwrap()
            .is_some(),
        "a seeded coach is published to the store"
    );

    remove_agent(checkout.path(), RETIRED);
    assert!(seed(&repos, checkout.path(), false).await);

    assert_eq!(
        agent_id(&repos, RETIRED, tenant).await,
        None,
        "the retired coach is deleted once its directory is gone"
    );
    assert!(
        repos
            .store_listings
            .get_listing(&retired)
            .await
            .unwrap()
            .is_none(),
        "its store listing is gone too"
    );
    assert_eq!(
        agent_id(&repos, KEPT, tenant).await.as_deref(),
        Some(kept.as_str()),
        "the surviving coach keeps its row"
    );
}

/// Dry-run names what it would delete and touches nothing.
#[tokio::test]
async fn dry_run_reports_the_retirement_without_deleting() {
    let (repos, _, tenant) = seeded_repos().await;
    let checkout = TempDir::new().unwrap();
    write_agent(checkout.path(), KEPT, None);
    write_agent(checkout.path(), RETIRED, None);
    assert!(seed(&repos, checkout.path(), false).await);

    remove_agent(checkout.path(), RETIRED);
    assert!(seed(&repos, checkout.path(), true).await);

    assert!(
        agent_id(&repos, RETIRED, tenant).await.is_some(),
        "dry-run leaves the retired coach in place"
    );
}

/// Only catalogue-owned rows are candidates. A system agent the admin wrote
/// in the console and an athlete's own agent share the tenant and are not in
/// any checkout, so they must survive every seed.
#[tokio::test]
async fn agents_that_never_came_from_the_catalogue_survive_the_prune() {
    let (repos, admin, tenant) = seeded_repos().await;
    let admin_coach = repos
        .agents
        .create_system_agent(
            admin,
            tenant,
            &CreateSystemAgentRequest {
                title: "Console coach".to_owned(),
                description: None,
                system_prompt: "You were written in the admin console.".to_owned(),
                category: AgentCategory::Training,
                tags: vec![],
                sample_prompts: vec![],
                visibility: AgentVisibility::Tenant,
            },
        )
        .await
        .unwrap();
    let own_coach = repos
        .agents
        .create(
            admin,
            tenant,
            &CreateAgentRequest {
                title: "My coach".to_owned(),
                description: None,
                system_prompt: "You are an athlete's own coach.".to_owned(),
                category: AgentCategory::Training,
                tags: vec![],
                sample_prompts: vec![],
                startup_query: None,
                data_requirements: None,
                purpose: None,
                when_to_use: None,
                instructions: None,
                example_inputs: None,
                example_outputs: None,
                success_criteria: None,
                max_tool_iterations: None,
            },
        )
        .await
        .unwrap();

    let checkout = TempDir::new().unwrap();
    write_agent(checkout.path(), KEPT, None);
    assert!(seed(&repos, checkout.path(), false).await);

    assert!(
        repos
            .agents
            .get_system_agent(&admin_coach.id.to_string(), tenant)
            .await
            .unwrap()
            .is_some(),
        "an admin-authored system agent is not catalogue-owned"
    );
    assert!(
        repos
            .agents
            .get_by_id(&own_coach.id.to_string(), admin, tenant)
            .await
            .unwrap()
            .is_some(),
        "an athlete's own coach is not catalogue-owned"
    );
    assert!(
        agent_id(&repos, KEPT, tenant).await.is_some(),
        "the catalogue coach is seeded alongside them"
    );
}

/// An empty checkout is a broken clone, not an empty roster: the seeder stops
/// before any pass runs, so nothing is pruned.
#[tokio::test]
async fn an_empty_checkout_prunes_nothing() {
    let (repos, _, tenant) = seeded_repos().await;
    let checkout = TempDir::new().unwrap();
    write_agent(checkout.path(), KEPT, None);
    assert!(seed(&repos, checkout.path(), false).await);

    let empty = TempDir::new().unwrap();
    assert!(
        !seed(&repos, empty.path(), false).await,
        "a seed that read no agent file must fail, not report success"
    );

    assert!(
        agent_id(&repos, KEPT, tenant).await.is_some(),
        "a checkout with no coach files must not empty the roster"
    );
}

/// A merge is declared by the survivor: `replaces: [retired-agent]`.
///
/// The athlete's conversation and the group bound to the retired agent
/// continue with the successor, and only then does the retired row go.
#[tokio::test]
async fn a_merged_agent_hands_its_conversation_and_group_to_its_successor() {
    let (repos, admin, tenant) = seeded_repos().await;
    let checkout = TempDir::new().unwrap();
    write_agent(checkout.path(), KEPT, None);
    write_agent(checkout.path(), RETIRED, None);
    assert!(seed(&repos, checkout.path(), false).await);
    let kept = agent_id(&repos, KEPT, tenant).await.unwrap();
    let retired = agent_id(&repos, RETIRED, tenant).await.unwrap();
    let conversation = conversation_bound_to(&repos, admin, tenant, &retired).await;
    let group = group_bound_to(&repos, admin, tenant, &retired).await;
    let room = room_bound_to(&repos, admin, tenant, &retired, group).await;

    write_agent(checkout.path(), KEPT, Some(RETIRED));
    remove_agent(checkout.path(), RETIRED);
    assert!(
        seed(&repos, checkout.path(), false).await,
        "the seed succeeds once the references are handed over"
    );

    assert_eq!(agent_id(&repos, RETIRED, tenant).await, None);
    assert_eq!(
        conversation_agent(&repos, &conversation, admin, tenant)
            .await
            .as_deref(),
        Some(kept.as_str()),
        "the conversation continues with the successor"
    );
    assert_eq!(
        group_agent(&repos, group, tenant).await,
        kept,
        "the group continues with the successor"
    );
    assert_eq!(
        conversation_agent(&repos, &room, admin, tenant).await,
        None,
        "the group's room is left following its group, not pinned to the successor"
    );
}

/// A workout already on the athlete's calendar, its ledger row naming
/// `agent` — the agent id a chat turn resolved, or a slug a direct MCP call
/// passed. The hand-over reaches the first through the id-keyed rewrites and
/// the second through the slug rewrites.
async fn workout_pushed_by(
    repos: &RepositoryRegistry,
    user: Uuid,
    tenant: TenantId,
    slug: &str,
) -> Uuid {
    let id = Uuid::new_v4();
    repos
        .prescribed_workouts
        .upsert_prescribed_workout(&PrescribedWorkout {
            id,
            tenant_id: tenant.as_uuid(),
            user_id: user,
            agent_id: Some(slug.to_owned()),
            template_slug: Some("tempo-45".to_owned()),
            sport: SportType::Run,
            prescribed_for_date: Timestamp::now().utc_date(),
            provider: "intervals_icu".to_owned(),
            provider_event_id: Some("evt-1".to_owned()),
            external_id: Some("dravr-1".to_owned()),
            source: CalendarEventSource::Prescription,
            plan_week_id: None,
            replaces_id: None,
            payload_hash: Some("hash-1".to_owned()),
            payload_json: "{}".to_owned(),
            status: PrescribedWorkout::STATUS_PUSHED.to_owned(),
            created_at: Timestamp::now(),
            updated_at: Timestamp::now(),
            transport_policy: TransportPolicy::AnyTransport,
        })
        .await
        .unwrap();
    id
}

/// The agent named on a pushed workout, as the ledger carries it.
async fn workout_agent(
    repos: &RepositoryRegistry,
    tenant: TenantId,
    user: Uuid,
    id: Uuid,
) -> Option<String> {
    repos
        .prescribed_workouts
        .get_prescribed_workout(tenant, user, id)
        .await
        .unwrap()
        .and_then(|row| row.agent_id)
}

#[tokio::test]
async fn a_merged_agent_hands_the_workouts_it_pushed_to_its_successor() {
    let (repos, admin, tenant) = seeded_repos().await;
    let checkout = TempDir::new().unwrap();
    write_agent(checkout.path(), KEPT, None);
    write_agent(checkout.path(), RETIRED, None);
    assert!(seed(&repos, checkout.path(), false).await);
    let pushed = workout_pushed_by(&repos, admin, tenant, RETIRED).await;
    assert_eq!(
        workout_agent(&repos, tenant, admin, pushed)
            .await
            .as_deref(),
        Some(RETIRED),
        "the fixture is written against the agent about to retire"
    );

    write_agent(checkout.path(), KEPT, Some(RETIRED));
    remove_agent(checkout.path(), RETIRED);
    assert!(seed(&repos, checkout.path(), false).await);

    assert_eq!(
        workout_agent(&repos, tenant, admin, pushed)
            .await
            .as_deref(),
        Some(KEPT),
        "the workout on the athlete's calendar names the successor, not a slug \
         the catalogue no longer knows"
    );
}

/// With no successor declared, a conversation is detached and drops to the
/// default prompt rather than blocking the delete.
#[tokio::test]
async fn a_deleted_agent_with_no_successor_detaches_its_conversation() {
    let (repos, admin, tenant) = seeded_repos().await;
    let checkout = TempDir::new().unwrap();
    write_agent(checkout.path(), KEPT, None);
    write_agent(checkout.path(), RETIRED, None);
    assert!(seed(&repos, checkout.path(), false).await);
    let retired = agent_id(&repos, RETIRED, tenant).await.unwrap();
    let conversation = conversation_bound_to(&repos, admin, tenant, &retired).await;

    remove_agent(checkout.path(), RETIRED);
    assert!(seed(&repos, checkout.path(), false).await);

    assert_eq!(agent_id(&repos, RETIRED, tenant).await, None);
    assert_eq!(
        conversation_agent(&repos, &conversation, admin, tenant).await,
        None,
        "the conversation is detached, not deleted"
    );
}

/// A group needs an agent, so one bound to a retired agent with no successor blocks the delete.
///
/// The seed reports the failure and the row stays, so an admin picks a
/// agent for the group instead of the seeder guessing. The conversation on it
/// stays too: the refusal rolls the whole retirement back (carnet#1923).
#[tokio::test]
async fn a_group_bound_to_an_agent_with_no_successor_blocks_the_delete() {
    let (repos, admin, tenant) = seeded_repos().await;
    let checkout = TempDir::new().unwrap();
    write_agent(checkout.path(), KEPT, None);
    write_agent(checkout.path(), RETIRED, None);
    assert!(seed(&repos, checkout.path(), false).await);
    let retired = agent_id(&repos, RETIRED, tenant).await.unwrap();
    let group = group_bound_to(&repos, admin, tenant, &retired).await;
    let conversation = conversation_bound_to(&repos, admin, tenant, &retired).await;

    remove_agent(checkout.path(), RETIRED);
    assert!(
        !seed(&repos, checkout.path(), false).await,
        "the seed reports the blocked delete"
    );
    assert_eq!(
        conversation_agent(&repos, &conversation, admin, tenant).await,
        Some(retired.clone()),
        "a blocked retirement detaches nothing"
    );

    assert_eq!(
        agent_id(&repos, RETIRED, tenant).await.as_deref(),
        Some(retired.as_str()),
        "the retired coach stays while a group needs it"
    );
    assert_eq!(group_agent(&repos, group, tenant).await, retired);
}

/// A coach-facing successor cannot answer a group's athletes: while a group
/// runs the retired agent the retirement is refused, the group and its
/// conversations unmoved, by id or by slug, and once the group is elsewhere it
/// goes through (carnet#1927).
#[tokio::test]
async fn a_group_is_never_handed_to_a_coach_facing_successor() {
    let (repos, admin, tenant) = seeded_repos().await;
    let checkout = TempDir::new().unwrap();
    write_agent(checkout.path(), KEPT, None);
    write_agent(checkout.path(), RETIRED, None);
    write_tagged_agent(checkout.path(), COACH_TOOL, None, Agent::COACH_TOOL_TAG);
    assert!(seed(&repos, checkout.path(), false).await);
    let kept = agent_id(&repos, KEPT, tenant).await.unwrap();
    let retired = agent_id(&repos, RETIRED, tenant).await.unwrap();
    let coach_tool = agent_id(&repos, COACH_TOOL, tenant).await.unwrap();
    repos.users.set_coaches_others(admin, true).await.unwrap();
    let conversation = conversation_bound_to(&repos, admin, tenant, &retired).await;
    let group = group_bound_to(&repos, admin, tenant, &retired).await;
    let pushed = workout_pushed_by(&repos, admin, tenant, RETIRED).await;

    write_tagged_agent(
        checkout.path(),
        COACH_TOOL,
        Some(RETIRED),
        Agent::COACH_TOOL_TAG,
    );
    remove_agent(checkout.path(), RETIRED);
    assert!(
        !seed(&repos, checkout.path(), false).await,
        "the seed reports the refused retirement"
    );
    assert_eq!(
        agent_id(&repos, RETIRED, tenant).await.as_deref(),
        Some(retired.as_str()),
        "the retired agent stays while a group runs it"
    );
    assert_eq!(group_agent(&repos, group, tenant).await, retired);
    assert_eq!(
        conversation_agent(&repos, &conversation, admin, tenant).await,
        Some(retired.clone()),
        "a refused retirement moves nothing"
    );
    assert_eq!(
        workout_agent(&repos, tenant, admin, pushed)
            .await
            .as_deref(),
        Some(RETIRED),
        "a refused retirement moves nothing it names by slug either"
    );

    repos
        .groups
        .update_group(
            &group.to_string(),
            tenant,
            &UpdateGroupRequest {
                name: None,
                description: None,
                agent_id: Some(kept.clone()),
                peer_data_sharing: None,
                respond_mode: None,
                digest_mode: None,
                is_active: None,
            },
            Some(admin),
        )
        .await
        .unwrap();
    assert!(
        seed(&repos, checkout.path(), false).await,
        "with no group on it the agent retires"
    );
    assert_eq!(agent_id(&repos, RETIRED, tenant).await, None);
    assert_eq!(group_agent(&repos, group, tenant).await, kept);
    assert_eq!(
        conversation_agent(&repos, &conversation, admin, tenant).await,
        Some(coach_tool),
        "a coach's own conversation continues with the successor"
    );
}

/// A coach-facing successor answers coaches only: an athlete's thread, their
/// selection and their place on it, and every room, let go of the retired
/// agent, while a coach's own are handed over (carnet#910).
#[tokio::test]
async fn a_coach_facing_successor_takes_no_room_and_no_athletes_reference() {
    let (repos, athlete, tenant) = seeded_repos().await;
    let (coach, coach_tenant) = a_coach(&repos).await;
    assert!(
        !repos.users.coaches_others(athlete).await.unwrap(),
        "fixture precondition: the admin reads as an athlete"
    );
    let checkout = TempDir::new().unwrap();
    write_agent(checkout.path(), KEPT, None);
    write_agent(checkout.path(), RETIRED, None);
    write_tagged_agent(checkout.path(), COACH_TOOL, None, Agent::COACH_TOOL_TAG);
    assert!(seed(&repos, checkout.path(), false).await);
    let kept = agent_id(&repos, KEPT, tenant).await.unwrap();
    let retired = agent_id(&repos, RETIRED, tenant).await.unwrap();
    let coach_tool = agent_id(&repos, COACH_TOOL, tenant).await.unwrap();
    let group = group_bound_to(&repos, athlete, tenant, &kept).await;
    let mut held = Vec::new();
    for (user, home) in [(athlete, tenant), (coach, coach_tenant)] {
        let thread = conversation_bound_to(&repos, user, home, &retired).await;
        let room = room_bound_to(&repos, user, home, &retired, group).await;
        repos
            .tenants
            .set_selected_agent(home, user, Some(&retired))
            .await
            .unwrap();
        repos
            .agents
            .assign_agent(&retired, user, athlete)
            .await
            .unwrap();
        held.push((user, home, thread, room));
    }

    write_tagged_agent(
        checkout.path(),
        COACH_TOOL,
        Some(RETIRED),
        Agent::COACH_TOOL_TAG,
    );
    remove_agent(checkout.path(), RETIRED);
    assert!(
        seed(&repos, checkout.path(), false).await,
        "no group runs the retired agent, so it retires"
    );

    assert_eq!(agent_id(&repos, RETIRED, tenant).await, None);
    assert_eq!(group_agent(&repos, group, tenant).await, kept);
    let outcomes = [(None, 0), (Some(coach_tool.clone()), 1)];
    for ((user, home, thread, room), (expected, places)) in held.into_iter().zip(outcomes) {
        assert_eq!(
            conversation_agent(&repos, &thread, user, home).await,
            expected,
            "only a coach's thread continues with a coach-facing agent"
        );
        assert_eq!(
            repos.tenants.get_selected_agent(home, user).await.unwrap(),
            expected,
            "only a coach's selection moves to a coach-facing agent"
        );
        assert_eq!(
            installs_for(&repos, &coach_tool, user).await,
            places,
            "only a coach is given a place on a coach-facing agent"
        );
        assert_eq!(
            conversation_agent(&repos, &room, user, home).await,
            None,
            "a room never runs a coach-facing agent, whoever opened it"
        );
    }
}

/// The tag is read exactly, as the rest of the product reads it: a successor
/// tagged with other letter case is written for athletes, and takes the group
/// and the athlete's thread on either engine.
#[tokio::test]
async fn only_the_exact_tag_makes_a_successor_coach_facing() {
    let (repos, admin, tenant) = seeded_repos().await;
    assert!(
        !repos.users.coaches_others(admin).await.unwrap(),
        "fixture precondition: the admin reads as an athlete"
    );
    let checkout = TempDir::new().unwrap();
    write_agent(checkout.path(), RETIRED, None);
    write_tagged_agent(checkout.path(), KEPT, None, "Coach-Tool");
    assert!(seed(&repos, checkout.path(), false).await);
    let kept = agent_id(&repos, KEPT, tenant).await.unwrap();
    let retired = agent_id(&repos, RETIRED, tenant).await.unwrap();
    let thread = conversation_bound_to(&repos, admin, tenant, &retired).await;
    let group = group_bound_to(&repos, admin, tenant, &retired).await;

    write_tagged_agent(checkout.path(), KEPT, Some(RETIRED), "Coach-Tool");
    remove_agent(checkout.path(), RETIRED);
    assert!(
        seed(&repos, checkout.path(), false).await,
        "an athlete-facing successor takes the group"
    );

    assert_eq!(agent_id(&repos, RETIRED, tenant).await, None);
    assert_eq!(group_agent(&repos, group, tenant).await, kept);
    assert_eq!(
        conversation_agent(&repos, &thread, admin, tenant).await,
        Some(kept),
        "the athlete's thread continues with the successor"
    );
}

/// A successor that is gone takes nothing, and nothing is let go of for it.
#[tokio::test]
async fn a_successor_that_is_gone_takes_nothing() {
    let (repos, admin, tenant) = seeded_repos().await;
    let checkout = TempDir::new().unwrap();
    write_agent(checkout.path(), RETIRED, None);
    assert!(seed(&repos, checkout.path(), false).await);
    let retired = agent_id(&repos, RETIRED, tenant).await.unwrap();
    let pushed = workout_pushed_by(&repos, admin, tenant, RETIRED).await;

    let refused = repos
        .seeder
        .seed_hand_over_agent(&AgentHandOver {
            retired_id: &retired,
            retired_slug: RETIRED,
            successor_id: &Uuid::new_v4().to_string(),
            successor_slug: KEPT,
        })
        .await
        .expect_err("there is no such successor");

    assert_eq!(refused.code, ErrorCode::ResourceNotFound, "{refused}");
    assert_eq!(
        workout_agent(&repos, tenant, admin, pushed)
            .await
            .as_deref(),
        Some(RETIRED),
        "bug: the workout names an agent that does not exist"
    );
}

/// A refused agent file is an agent the seeder cannot see, not one that left the catalogue.
///
/// The prune pass is suspended for that run.
#[tokio::test]
async fn an_agent_file_that_fails_to_parse_suspends_the_prune() {
    let (repos, _, tenant) = seeded_repos().await;
    let checkout = TempDir::new().unwrap();
    write_agent(checkout.path(), KEPT, None);
    write_agent(checkout.path(), RETIRED, None);
    write_agent(checkout.path(), BROKEN, None);
    assert!(seed(&repos, checkout.path(), false).await);

    fs::write(
        checkout.path().join("mobility").join(BROKEN).join("en.md"),
        "---\nname: [not: valid\n---\n",
    )
    .unwrap();
    remove_agent(checkout.path(), RETIRED);
    assert!(seed(&repos, checkout.path(), false).await);

    assert!(
        agent_id(&repos, RETIRED, tenant).await.is_some(),
        "nothing is pruned while a file fails to parse"
    );
    assert!(
        agent_id(&repos, BROKEN, tenant).await.is_some(),
        "the unparseable coach keeps its row"
    );
}

/// An install is a row in `agent_assignments`, which `ON DELETE CASCADE`s with
/// the agent — so without the hand-over the athlete's install is *deleted*,
/// not merely orphaned, and they silently lose the agent they chose.
#[tokio::test]
async fn a_merged_agent_hands_its_install_to_its_successor() {
    let (repos, admin, tenant) = seeded_repos().await;
    let checkout = TempDir::new().unwrap();
    write_agent(checkout.path(), KEPT, None);
    write_agent(checkout.path(), RETIRED, None);
    assert!(seed(&repos, checkout.path(), false).await);
    let kept = agent_id(&repos, KEPT, tenant).await.unwrap();
    let retired = agent_id(&repos, RETIRED, tenant).await.unwrap();
    repos
        .agents
        .assign_agent(&retired, admin, admin)
        .await
        .unwrap();
    assert_eq!(installs_for(&repos, &retired, admin).await, 1);

    write_agent(checkout.path(), KEPT, Some(RETIRED));
    remove_agent(checkout.path(), RETIRED);
    assert!(seed(&repos, checkout.path(), false).await);

    assert_eq!(agent_id(&repos, RETIRED, tenant).await, None);
    assert_eq!(
        installs_for(&repos, &kept, admin).await,
        1,
        "the athlete keeps the agent they installed, under its successor"
    );
}

/// An athlete holding both agents already has the successor's row, and
/// `agent_assignments` is `UNIQUE(agent_id, user_id)` — so a blind `UPDATE`
/// would collide and fail the whole seed. They end with one install, not two,
/// and not an error.
#[tokio::test]
async fn an_athlete_holding_both_agents_keeps_a_single_install() {
    let (repos, admin, tenant) = seeded_repos().await;
    let checkout = TempDir::new().unwrap();
    write_agent(checkout.path(), KEPT, None);
    write_agent(checkout.path(), RETIRED, None);
    assert!(seed(&repos, checkout.path(), false).await);
    let kept = agent_id(&repos, KEPT, tenant).await.unwrap();
    let retired = agent_id(&repos, RETIRED, tenant).await.unwrap();
    repos
        .agents
        .assign_agent(&kept, admin, admin)
        .await
        .unwrap();
    repos
        .agents
        .assign_agent(&retired, admin, admin)
        .await
        .unwrap();

    write_agent(checkout.path(), KEPT, Some(RETIRED));
    remove_agent(checkout.path(), RETIRED);
    assert!(
        seed(&repos, checkout.path(), false).await,
        "the unique pair does not fail the seed"
    );

    assert_eq!(agent_id(&repos, RETIRED, tenant).await, None);
    assert_eq!(
        installs_for(&repos, &kept, admin).await,
        1,
        "the duplicate install cascades away, leaving exactly one"
    );
}

/// A season's outline and weeks name the agent that wrote them by id, as does
/// the calendar ledger; none carries a foreign key, so nothing cascades and
/// nothing errors. The merge hands every one of them to the successor.
#[tokio::test]
async fn a_merged_agent_hands_the_season_it_wrote_to_its_successor() {
    let (repos, admin, tenant) = seeded_repos().await;
    let checkout = TempDir::new().unwrap();
    write_agent(checkout.path(), KEPT, None);
    write_agent(checkout.path(), RETIRED, None);
    assert!(seed(&repos, checkout.path(), false).await);
    let kept = agent_id(&repos, KEPT, tenant).await.unwrap();
    let retired = agent_id(&repos, RETIRED, tenant).await.unwrap();
    season_authored_by(&repos, admin, tenant, &retired).await;
    let pushed = workout_pushed_by(&repos, admin, tenant, &retired).await;
    assert_eq!(
        season_authors(&repos, admin, tenant).await,
        Some((
            "Build, then taper.".to_owned(),
            Some(retired.clone()),
            vec![Some(retired.clone())]
        )),
        "the fixture is written by the agent about to retire"
    );

    write_agent(checkout.path(), KEPT, Some(RETIRED));
    remove_agent(checkout.path(), RETIRED);
    assert!(seed(&repos, checkout.path(), false).await);

    assert_eq!(agent_id(&repos, RETIRED, tenant).await, None);
    assert_eq!(
        season_authors(&repos, admin, tenant).await,
        Some((
            "Build, then taper.".to_owned(),
            Some(kept.clone()),
            vec![Some(kept.clone())]
        )),
        "the outline's author and the week's follow the successor"
    );
    assert_eq!(
        workout_agent(&repos, tenant, admin, pushed)
            .await
            .as_deref(),
        Some(kept.as_str()),
        "the ledger row pushed from the season names the successor"
    );
}

/// With no successor the season is still the athlete's: every read finds it,
/// and only its author names an agent that is gone.
#[tokio::test]
async fn a_season_whose_author_retires_without_a_successor_is_still_read() {
    let (repos, admin, tenant) = seeded_repos().await;
    let checkout = TempDir::new().unwrap();
    write_agent(checkout.path(), KEPT, None);
    write_agent(checkout.path(), RETIRED, None);
    assert!(seed(&repos, checkout.path(), false).await);
    let retired = agent_id(&repos, RETIRED, tenant).await.unwrap();
    season_authored_by(&repos, admin, tenant, &retired).await;

    remove_agent(checkout.path(), RETIRED);
    assert!(seed(&repos, checkout.path(), false).await);

    assert_eq!(agent_id(&repos, RETIRED, tenant).await, None);
    assert_eq!(
        season_authors(&repos, admin, tenant).await,
        Some((
            "Build, then taper.".to_owned(),
            Some(retired.clone()),
            vec![Some(retired)]
        )),
        "the season survives its author"
    );
}

/// The store screen prints `store_listings.install_count`, a counter the
/// install path keeps rather than a figure read off the rows — so a
/// hand-over that moved the rows and left the counter alone would advertise
/// the successor as less installed than it is.
#[tokio::test]
async fn a_merged_agent_counts_the_installs_it_absorbed() {
    let (repos, admin, tenant) = seeded_repos().await;
    let checkout = TempDir::new().unwrap();
    write_agent(checkout.path(), KEPT, None);
    write_agent(checkout.path(), RETIRED, None);
    assert!(seed(&repos, checkout.path(), false).await);
    let kept = agent_id(&repos, KEPT, tenant).await.unwrap();
    let retired = agent_id(&repos, RETIRED, tenant).await.unwrap();
    repos
        .agents
        .assign_agent(&retired, admin, admin)
        .await
        .unwrap();
    assert_eq!(listing_install_count(&repos, &kept).await, 0);

    write_agent(checkout.path(), KEPT, Some(RETIRED));
    remove_agent(checkout.path(), RETIRED);
    assert!(seed(&repos, checkout.path(), false).await);

    assert_eq!(
        listing_install_count(&repos, &kept).await,
        1,
        "the counter follows the install it absorbed"
    );
}

/// Replace `slug`'s instructions so the next seed sees changed content.
fn rewrite_instructions(checkout: &Path, slug: &str, instructions: &str) {
    let path = checkout.join("mobility").join(slug).join("en.md");
    let body = fs::read_to_string(&path).unwrap();
    let (head, _) = body.split_once("## Instructions\n").unwrap();
    fs::write(&path, format!("{head}## Instructions\n{instructions}\n")).unwrap();
}

async fn prompt_of(
    repos: &RepositoryRegistry,
    agent: &str,
    user: Uuid,
    tenant: TenantId,
) -> String {
    repos
        .agents
        .get_by_id(agent, user, tenant)
        .await
        .unwrap()
        .expect("the agent exists")
        .system_prompt
}

/// An athlete's copy (a fork made when they edit a catalogue agent) keeps its
/// origin's slug, and the seed path finds the catalogue row by slug. On PostgreSQL an updated row moves to the end of
/// the heap, so once the origin has been updated an unordered lookup can return
/// the copy instead: the next seed then rewrites the athlete's copy and leaves
/// the catalogue row stale. Every seed must land on the origin, and the drift
/// gate's slug lookup must read it.
#[tokio::test]
async fn a_reseed_updates_the_catalogue_row_never_an_athletes_copy() {
    let (repos, admin, tenant) = seeded_repos().await;
    let checkout = TempDir::new().unwrap();
    write_agent(checkout.path(), KEPT, None);
    assert!(seed(&repos, checkout.path(), false).await);
    let origin = agent_id(&repos, KEPT, tenant).await.unwrap();
    let copy = repos
        .agents
        .fork_agent(&origin, admin, tenant)
        .await
        .unwrap();
    assert_eq!(
        copy.forked_from.map(|id| id.to_string()).as_deref(),
        Some(origin.as_str())
    );
    let copy = copy.id.to_string();
    let installed_prompt = prompt_of(&repos, &copy, admin, tenant).await;

    for instructions in [
        "You are kept-coach. Say it twice.",
        "You are kept-coach. Say it three times.",
    ] {
        rewrite_instructions(checkout.path(), KEPT, instructions);
        assert!(seed(&repos, checkout.path(), false).await);

        assert_eq!(
            agent_id(&repos, KEPT, tenant).await.as_deref(),
            Some(origin.as_str()),
            "the slug names the catalogue row, never the copy"
        );
        assert_eq!(
            repos
                .seeder
                .seed_find_agent_drift_info(KEPT)
                .await
                .unwrap()
                .map(|(source, _)| source)
                .as_deref(),
            Some("contremaitre"),
            "the drift gate reads the catalogue row, never the copy"
        );
        assert!(
            prompt_of(&repos, &origin, admin, tenant)
                .await
                .contains(instructions),
            "the catalogue row carries the new instructions"
        );
        assert_eq!(
            prompt_of(&repos, &copy, admin, tenant).await,
            installed_prompt,
            "the athlete's copy is left as it was forked"
        );
    }
}

/// A re-seed that makes an agent coach-facing while a group runs it is refused
/// and counted, with nothing written (carnet#1931). Once the group has moved it
/// lands, and takes the agent out of the rooms it answers; a thread of one's
/// own keeps it.
#[tokio::test]
async fn a_reseed_never_puts_a_coach_tool_in_front_of_a_group() {
    let (repos, admin, tenant) = seeded_repos().await;
    let checkout = TempDir::new().unwrap();
    write_agent(checkout.path(), KEPT, None);
    write_agent(checkout.path(), RETIRED, None);
    assert!(seed(&repos, checkout.path(), false).await);
    let kept = agent_id(&repos, KEPT, tenant).await.unwrap();
    let retagged = agent_id(&repos, RETIRED, tenant).await.unwrap();
    let home = group_bound_to(&repos, admin, tenant, &retagged).await;
    let elsewhere = group_bound_to(&repos, admin, tenant, &kept).await;
    let room = room_bound_to(&repos, admin, tenant, &retagged, elsewhere).await;
    let alone = conversation_bound_to(&repos, admin, tenant, &retagged).await;

    write_tagged_agent(checkout.path(), RETIRED, None, Agent::COACH_TOOL_TAG);
    rewrite_instructions(checkout.path(), RETIRED, "You run the roster.");
    assert!(
        !seed(&repos, checkout.path(), false).await,
        "the seed reports the refused update"
    );
    let stored = repos
        .agents
        .get_by_id(&retagged, admin, tenant)
        .await
        .unwrap()
        .expect("the agent is still there");
    assert_eq!(stored.tags, vec!["prune".to_owned()]);
    assert!(
        !stored.system_prompt.contains("You run the roster."),
        "bug: part of a refused update landed"
    );
    assert_eq!(
        conversation_agent(&repos, &room, admin, tenant).await,
        Some(retagged.clone()),
        "bug: a refused update unbound a room"
    );

    let request: UpdateGroupRequest =
        serde_json::from_value(serde_json::json!({ "agent_id": kept })).unwrap();
    repos
        .groups
        .update_group(&home.to_string(), tenant, &request, Some(admin))
        .await
        .unwrap()
        .expect("the group exists");
    assert!(
        seed(&repos, checkout.path(), false).await,
        "with no group on it the agent is updated"
    );
    let stored = repos
        .agents
        .get_by_id(&retagged, admin, tenant)
        .await
        .unwrap()
        .expect("the agent is still there");
    assert!(stored.is_coach_facing(), "{:?}", stored.tags);
    assert_eq!(
        conversation_agent(&repos, &room, admin, tenant).await,
        None,
        "bug: a room's athletes are still answered by a coach tool"
    );
    assert_eq!(
        conversation_agent(&repos, &alone, admin, tenant).await,
        Some(retagged),
        "a thread of one's own keeps its agent"
    );
}

/// A successor the run could not write hands nothing over, so the agent it
/// absorbs is not retired either: its conversation would be detached for good
/// where the next run hands it over.
#[tokio::test]
async fn an_agent_is_not_retired_while_its_successor_fails_to_seed() {
    let (repos, admin, tenant) = seeded_repos().await;
    let checkout = TempDir::new().unwrap();
    write_agent(checkout.path(), KEPT, None);
    write_agent(checkout.path(), RETIRED, None);
    assert!(seed(&repos, checkout.path(), false).await);
    let kept = agent_id(&repos, KEPT, tenant).await.unwrap();
    let retired = agent_id(&repos, RETIRED, tenant).await.unwrap();
    let conversation = conversation_bound_to(&repos, admin, tenant, &retired).await;
    group_bound_to(&repos, admin, tenant, &kept).await;

    // The survivor becomes coach-facing under a group, which is refused.
    write_tagged_agent(checkout.path(), KEPT, Some(RETIRED), Agent::COACH_TOOL_TAG);
    remove_agent(checkout.path(), RETIRED);
    assert!(!seed(&repos, checkout.path(), false).await);
    assert_eq!(
        agent_id(&repos, RETIRED, tenant).await,
        Some(retired.clone()),
        "bug: the agent retired with its successor unwritten"
    );
    assert_eq!(
        conversation_agent(&repos, &conversation, admin, tenant).await,
        Some(retired),
        "bug: the conversation was let go of instead of handed over"
    );

    write_agent(checkout.path(), KEPT, Some(RETIRED));
    assert!(seed(&repos, checkout.path(), false).await);
    assert_eq!(agent_id(&repos, RETIRED, tenant).await, None);
    assert_eq!(
        conversation_agent(&repos, &conversation, admin, tenant).await,
        Some(kept),
        "the next run hands the conversation over"
    );
}
