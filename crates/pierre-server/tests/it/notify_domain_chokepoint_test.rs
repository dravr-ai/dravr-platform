// ABOUTME: Asserts group/agent notify events fire from the chat paths, not just HTTP routes
// ABOUTME: Plus the tier gate and member clamp the messaging auto-bind used to reach past

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Regression tests for dravr-carnet#27.
//!
//! `group.created`, `group.joined` and `agent.selected` were emitted from the
//! HTTP route handlers, so the messaging paths — which carry effectively all
//! real traffic — emitted nothing. The events had never fired once in
//! `PostHog`, which read as "nobody uses groups" while the admin was
//! creating groups over Telegram daily.
//!
//! These tests drive the *chat* entry points, not the routes, and assert on
//! the emitted event's fields. A regression that moved an emission back onto a
//! transport would leave these silent.
//!
//! The same shortcut skipped `GroupService`'s tier policy, so the auto-bind
//! path is also asserted to honour the tenant plan's member cap, and creation
//! is asserted to refuse a plan without group coaching.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use crate::common;
use crate::helpers;

use std::sync::Arc;

use common::{create_test_server_resources, create_test_user_with_plan};
use helpers::agent_fixtures::select_own_agent;
use helpers::notify_capture::{capture_notify, named, only};
use pierre_commands::agent::AgentAddHandler;
use pierre_commands::{CommandHandler, ConversationRotation, PlatformCommandContext};
use pierre_core::errors::ErrorCode;
use pierre_core::models::agents::CreateAgentRequest;
use pierre_core::models::groups::CreateGroupRequest;
use pierre_core::models::TenantId;
use pierre_core::usage_log;
use pierre_groups::creation_policy::{GROUP_COACHING_NOT_INCLUDED, GROUP_COACHING_PLAN_LIMIT};
use pierre_groups::service::ChannelGroupSpec;
use pierre_groups::strategies::tier::{GroupAllowance, ProfessionalTierStrategy};
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_services::agent_selection::{record_agent_selection, AgentSelectionSource};
use pierre_services::messaging_group_bind::{
    fallback_group_name, refresh_channel_group_title, resolve_or_create_channel_group,
    ChannelChatBinding,
};
use pierre_services::personal_thread::{find_personal_thread, open_topic, TopicOpening};
use pierre_test_support::group_tier::NoGroupCoachingTier;
use pierre_test_support::log_capture::{capture_target, drain, CapturedEvents};
use serde_json::json;
use uuid::Uuid;

// ============================================================================
// Fixtures
// ============================================================================

/// A tenant on `plan`, a user in it, and an agent that user has selected —
/// everything the chat auto-bind needs to bootstrap a group.
async fn chat_fixture(email: &str, plan: &str) -> (Arc<ServerContext>, Uuid, TenantId, String) {
    let res = create_test_server_resources().await.unwrap();
    let (user_id, _user, tenant_id) = create_test_user_with_plan(&res.agent.database, email, plan)
        .await
        .unwrap();

    let request: CreateAgentRequest = serde_json::from_value(json!({
        "title": "Chat Coach",
        "description": null,
        "system_prompt": "You coach over chat.",
    }))
    .unwrap();
    let agent = res
        .common
        .repos
        .agents
        .create(user_id, tenant_id, &request)
        .await
        .unwrap();
    let agent_id = agent.id.to_string();
    res.common
        .repos
        .tenants
        .set_selected_agent(tenant_id, user_id, Some(&agent_id))
        .await
        .unwrap();

    (res, user_id, tenant_id, agent_id)
}

/// Another user who can send into the same chat.
///
/// Deliberately not added to the group's tenant: group membership is
/// cross-tenant by design, and the chat binding enrols on user id alone.
async fn second_sender(res: &Arc<ServerContext>, email: &str) -> Uuid {
    let (user_id, _user, _own_tenant) =
        create_test_user_with_plan(&res.agent.database, email, "professional")
            .await
            .unwrap();
    user_id
}

fn binding<'a>(
    tenant_id: TenantId,
    chat_id: &'a str,
    user_id: &'a str,
    title: &'a str,
) -> ChannelChatBinding<'a> {
    ChannelChatBinding {
        tenant_id,
        channel_type: "telegram",
        channel_chat_id: chat_id,
        user_id,
        chat_title: Some(title),
    }
}

// ============================================================================
// Group name — the chat title replaces the fallback label
// ============================================================================

/// A chat that sent no title at bootstrap is named by its raw id; the first
/// message that carries a title renames it. The Telegram weekly digest went
/// out as "telegram group -5284201188" for months because nothing did.
#[tokio::test]
async fn a_chat_title_replaces_the_fallback_group_name() {
    let (res, user_id, tenant_id, _agent_id) =
        chat_fixture("autobind-title@test.com", "professional").await;
    let auth = res.common.repos.auth_repos();
    let agent = res.common.repos.agent_repos();
    let user_str = user_id.to_string();

    let untitled = ChannelChatBinding {
        tenant_id,
        channel_type: "telegram",
        channel_chat_id: "-5284201188",
        user_id: &user_str,
        chat_title: None,
    };
    let group_id = resolve_or_create_channel_group(&auth, &agent, res.group_service(), &untitled)
        .await
        .unwrap()
        .unwrap();
    let group = res
        .group_service()
        .get_group(&group_id, tenant_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(group.name, fallback_group_name("telegram", "-5284201188"));

    refresh_channel_group_title(
        res.group_service(),
        &binding(tenant_id, "-5284201188", &user_str, "Les Rouleurs"),
    )
    .await
    .unwrap();

    let group = res
        .group_service()
        .get_group(&group_id, tenant_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(group.name, "Les Rouleurs");
}

/// A name someone chose is theirs: a chat title only ever replaces the
/// fallback label, never a name that differs from it.
#[tokio::test]
async fn a_chat_title_never_overrides_a_chosen_name() {
    let (res, user_id, tenant_id, _agent_id) =
        chat_fixture("autobind-keep@test.com", "professional").await;
    let auth = res.common.repos.auth_repos();
    let agent = res.common.repos.agent_repos();
    let user_str = user_id.to_string();

    let group_id = resolve_or_create_channel_group(
        &auth,
        &agent,
        res.group_service(),
        &binding(tenant_id, "-100999", &user_str, "Tuesday Swim"),
    )
    .await
    .unwrap()
    .unwrap();

    refresh_channel_group_title(
        res.group_service(),
        &binding(tenant_id, "-100999", &user_str, "renamed in Telegram"),
    )
    .await
    .unwrap();

    let group = res
        .group_service()
        .get_group(&group_id, tenant_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(group.name, "Tuesday Swim");
}

// ============================================================================
// group.created — the Telegram auto-bind path
// ============================================================================

#[tokio::test]
async fn telegram_auto_bind_emits_group_created() {
    let (res, user_id, tenant_id, _coach) =
        chat_fixture("autobind-created@test.com", "professional").await;
    let auth = res.common.repos.auth_repos();
    let agent = res.common.repos.agent_repos();
    let user_str = user_id.to_string();

    let (events, _guard) = capture_notify();
    let group_id = resolve_or_create_channel_group(
        &auth,
        &agent,
        res.group_service(),
        &binding(tenant_id, "-100777", &user_str, "Sunday Ride"),
    )
    .await
    .unwrap()
    .expect("auto-bind creates a group");

    let created = only(&events, "group.created");
    assert_eq!(created.field("group_id"), group_id);
    assert_eq!(created.field("user_id"), user_str);
    assert_eq!(created.field("tenant_id"), tenant_id.to_string());

    // The owner's membership is implied by group.created; a second event for
    // the same person would double-count group adoption.
    assert!(
        named(&events, "group.joined").is_empty(),
        "bootstrapping owner must not also emit group.joined"
    );
}

#[tokio::test]
async fn auto_bound_group_carries_the_chat_binding_and_tier_cap() {
    let (res, user_id, tenant_id, agent_id) =
        chat_fixture("autobind-fields@test.com", "professional").await;
    let auth = res.common.repos.auth_repos();
    let agent = res.common.repos.agent_repos();
    let user_str = user_id.to_string();

    let group_id = resolve_or_create_channel_group(
        &auth,
        &agent,
        res.group_service(),
        &binding(tenant_id, "-100888", &user_str, "Thursday Track"),
    )
    .await
    .unwrap()
    .unwrap();

    let group = res
        .group_service()
        .get_group(&group_id, tenant_id)
        .await
        .unwrap()
        .expect("group persisted");

    assert_eq!(group.name, "Thursday Track");
    assert_eq!(group.channel_type.as_deref(), Some("telegram"));
    assert_eq!(group.channel_chat_id.as_deref(), Some("-100888"));
    assert_eq!(group.agent_id, agent_id);
    assert_eq!(group.owner_id, user_id);
    // Professional caps a group at 2 members, a coach and one athlete. Before
    // the auto-bind path went through GroupService it wrote a hardcoded 20,
    // ignoring the plan.
    assert_eq!(group.max_members, 2);
}

// ============================================================================
// group.joined — the auto-enrol path
// ============================================================================

#[tokio::test]
async fn second_chat_sender_emits_group_joined() {
    let (res, owner_id, tenant_id, _coach) =
        chat_fixture("autobind-joined@test.com", "professional").await;
    let auth = res.common.repos.auth_repos();
    let agent = res.common.repos.agent_repos();
    let owner_str = owner_id.to_string();

    let group_id = resolve_or_create_channel_group(
        &auth,
        &agent,
        res.group_service(),
        &binding(tenant_id, "-100999", &owner_str, "Club Chat"),
    )
    .await
    .unwrap()
    .unwrap();

    let joiner_id = second_sender(&res, "autobind-joiner@test.com").await;
    let joiner_str = joiner_id.to_string();

    // Capture only the second sender's turn, so the bootstrap's events don't
    // pollute the assertion.
    let (events, _guard) = capture_notify();
    let resolved = resolve_or_create_channel_group(
        &auth,
        &agent,
        res.group_service(),
        &binding(tenant_id, "-100999", &joiner_str, "Club Chat"),
    )
    .await
    .unwrap()
    .expect("second sender joins the existing group");

    assert_eq!(resolved, group_id);
    let joined = only(&events, "group.joined");
    assert_eq!(joined.field("group_id"), group_id);
    assert_eq!(joined.field("user_id"), joiner_str);
    assert_eq!(joined.field("tenant_id"), tenant_id.to_string());
    assert!(
        named(&events, "group.created").is_empty(),
        "an existing binding must not re-create the group"
    );
}

#[tokio::test]
async fn returning_sender_emits_nothing() {
    let (res, owner_id, tenant_id, _coach) =
        chat_fixture("autobind-repeat@test.com", "professional").await;
    let auth = res.common.repos.auth_repos();
    let agent = res.common.repos.agent_repos();
    let owner_str = owner_id.to_string();

    let first = resolve_or_create_channel_group(
        &auth,
        &agent,
        res.group_service(),
        &binding(tenant_id, "-100111", &owner_str, "Repeat Chat"),
    )
    .await
    .unwrap()
    .unwrap();

    let (events, _guard) = capture_notify();
    let second = resolve_or_create_channel_group(
        &auth,
        &agent,
        res.group_service(),
        &binding(tenant_id, "-100111", &owner_str, "Repeat Chat"),
    )
    .await
    .unwrap()
    .unwrap();

    assert_eq!(first, second);
    assert!(
        events.events().is_empty(),
        "an already-enrolled sender must emit nothing on every subsequent message"
    );
}

// ============================================================================
// A plan without group coaching
// ============================================================================

/// A REST-shaped creation request for `agent_id`.
fn rest_request(name: &str, agent_id: &str) -> CreateGroupRequest {
    CreateGroupRequest {
        name: name.to_owned(),
        description: None,
        agent_id: agent_id.to_owned(),
        max_members: None,
        coach_user_id: None,
    }
}

/// A plan whose tier includes no group coaching refuses the creation as a
/// permission, in tier-neutral words, before any group is written or
/// announced. No shipping tier is such a plan, so the suite passes one in:
/// the gate is the mechanism, and it must stay wired whichever plans use it.
#[tokio::test]
async fn a_plan_without_group_coaching_refuses_creation_and_writes_nothing() {
    let (res, user_id, tenant_id, agent_id) =
        chat_fixture("no-coaching-gated@test.com", "professional").await;

    let (events, _guard) = capture_notify();
    let refused = res
        .group_service()
        .create_group(
            &rest_request("Gated Group", &agent_id),
            user_id,
            tenant_id,
            &NoGroupCoachingTier,
        )
        .await;

    let err = refused.expect_err("a plan without group coaching must refuse creation");
    assert_eq!(
        err.code,
        ErrorCode::PermissionDenied,
        "the refusal is a permission"
    );
    assert_eq!(
        err.message, GROUP_COACHING_NOT_INCLUDED,
        "the refusal names the missing capability, not a tier"
    );
    assert_eq!(
        res.common
            .repos
            .groups
            .count_groups_for_owner(user_id, tenant_id)
            .await
            .unwrap(),
        0,
        "a refused creation writes no group"
    );
    assert!(
        events.events().is_empty(),
        "a refused creation must not emit group.created"
    );
}

/// The allowance check behind the gate refuses a plan without group coaching
/// on its own, before it counts anything.
#[tokio::test]
async fn the_allowance_check_refuses_a_plan_without_group_coaching() {
    let (res, user_id, tenant_id, _agent_id) =
        chat_fixture("no-coaching-allowance@test.com", "professional").await;

    let err = res
        .group_service()
        .athlete_billing()
        .ensure_room(user_id, tenant_id, GroupAllowance::Disabled)
        .await
        .expect_err("a Disabled allowance admits no group");
    assert_eq!(
        err.code,
        ErrorCode::PermissionDenied,
        "the defence refuses as the gate does"
    );
    assert_eq!(
        err.message, GROUP_COACHING_NOT_INCLUDED,
        "the defence uses the gate's words"
    );
}

#[tokio::test]
async fn a_full_group_leaves_the_sender_ungrouped() {
    let (res, owner_id, tenant_id, agent_id) =
        chat_fixture("autobind-full@test.com", "professional").await;
    let auth = res.common.repos.auth_repos();
    let agent = res.common.repos.agent_repos();

    // A 2-member group (the floor) that already holds its owner.
    res.group_service()
        .create_channel_group(
            &ChannelGroupSpec {
                name: "Tiny Chat",
                agent_id: &agent_id,
                channel_type: "telegram",
                channel_chat_id: "-100333",
            },
            owner_id,
            tenant_id,
            2,
        )
        .await
        .unwrap();

    let second = second_sender(&res, "autobind-full-2@test.com").await;
    let third = second_sender(&res, "autobind-full-3@test.com").await;
    let second_str = second.to_string();
    let third_str = third.to_string();

    // Second sender fills the group.
    assert!(resolve_or_create_channel_group(
        &auth,
        &agent,
        res.group_service(),
        &binding(tenant_id, "-100333", &second_str, "Tiny Chat"),
    )
    .await
    .unwrap()
    .is_some());

    let (events, _guard) = capture_notify();
    let overflow = resolve_or_create_channel_group(
        &auth,
        &agent,
        res.group_service(),
        &binding(tenant_id, "-100333", &third_str, "Tiny Chat"),
    )
    .await
    .unwrap();

    // Not merely "no membership" — no group id either. `inject_group_context`
    // reads peer data off the conversation's group_id without re-checking
    // membership, so binding an unenrolled sender would leak consenting
    // peers' snapshots to an outsider.
    assert!(
        overflow.is_none(),
        "a sender who could not be enrolled must not be bound to the group"
    );
    assert!(
        events.events().is_empty(),
        "a refused enrolment must not emit group.joined"
    );
}

// ============================================================================
// The usage line each of those two refusals logs (carnet#1630)
// ============================================================================

/// The one usage line `events` captured says `user_id` met `limit_type` in
/// `tenant_id` with the counter at `current` of `limit`, on `groups`.
fn assert_one_group_limit_line(
    events: &CapturedEvents,
    user_id: Uuid,
    tenant_id: TenantId,
    limit_type: &str,
    (current, limit): (i64, i64),
) {
    let lines = drain(events);
    assert_eq!(lines.len(), 1, "one usage line per refusal: {lines:?}");
    let line = &lines[0];
    let field = |name: &str| line.get(name).map(String::as_str);
    assert_eq!(
        field("event"),
        Some(usage_log::LIMIT_REACHED),
        "the line is a refusal: {line:?}"
    );
    assert_eq!(
        field("user_id"),
        Some(user_id.to_string().as_str()),
        "the line names the refused user: {line:?}"
    );
    assert_eq!(
        field("tenant_id"),
        Some(tenant_id.to_string().as_str()),
        "the line names the group's tenant: {line:?}"
    );
    assert_eq!(
        field("limit_type"),
        Some(limit_type),
        "the line names the limit: {line:?}"
    );
    assert_eq!(
        field("current"),
        Some(current.to_string().as_str()),
        "the line carries the counter: {line:?}"
    );
    assert_eq!(
        field("limit"),
        Some(limit.to_string().as_str()),
        "the line carries the limit: {line:?}"
    );
    assert_eq!(
        field("surface"),
        Some("groups"),
        "the line names the groups surface: {line:?}"
    );
}

/// A plan without group coaching is logged as the limit, with nothing counted.
#[tokio::test]
async fn a_plan_without_group_coaching_logs_the_plan_as_the_limit() {
    let (res, user_id, tenant_id, agent_id) =
        chat_fixture("no-coaching-gated-log@test.com", "professional").await;

    let (usage_lines, usage_guard) = capture_target(usage_log::TARGET);
    let refused = res
        .group_service()
        .create_group(
            &rest_request("Gated Logged Group", &agent_id),
            user_id,
            tenant_id,
            &NoGroupCoachingTier,
        )
        .await;
    drop(usage_guard);

    assert_eq!(
        refused
            .expect_err("a plan without group coaching must refuse creation")
            .code,
        ErrorCode::PermissionDenied,
        "the gate refuses as a permission"
    );
    assert_one_group_limit_line(
        &usage_lines,
        user_id,
        tenant_id,
        GROUP_COACHING_PLAN_LIMIT,
        (0, 0),
    );
}

/// A sender a full chat-bound group cannot enrol is logged against its
/// member cap.
#[tokio::test]
async fn a_full_channel_group_logs_the_member_cap() {
    let (res, owner_id, tenant_id, agent_id) =
        chat_fixture("autobind-full-log@test.com", "professional").await;
    let auth = res.common.repos.auth_repos();
    let agent = res.common.repos.agent_repos();
    res.group_service()
        .create_channel_group(
            &ChannelGroupSpec {
                name: "Tiny Logged Chat",
                agent_id: &agent_id,
                channel_type: "telegram",
                channel_chat_id: "-100334",
            },
            owner_id,
            tenant_id,
            2,
        )
        .await
        .unwrap();
    let second = second_sender(&res, "autobind-full-log-2@test.com").await;
    let third = second_sender(&res, "autobind-full-log-3@test.com").await;
    let second_str = second.to_string();
    let third_str = third.to_string();
    assert!(
        resolve_or_create_channel_group(
            &auth,
            &agent,
            res.group_service(),
            &binding(tenant_id, "-100334", &second_str, "Tiny Logged Chat"),
        )
        .await
        .unwrap()
        .is_some(),
        "fixture: the second sender fills the group"
    );

    let (usage_lines, usage_guard) = capture_target(usage_log::TARGET);
    let overflow = resolve_or_create_channel_group(
        &auth,
        &agent,
        res.group_service(),
        &binding(tenant_id, "-100334", &third_str, "Tiny Logged Chat"),
    )
    .await
    .unwrap();
    drop(usage_guard);

    assert!(
        overflow.is_none(),
        "a sender who could not be enrolled is not bound to the group"
    );
    assert_one_group_limit_line(&usage_lines, third, tenant_id, "group_members", (2, 2));
}

// ============================================================================
// The per-owner group allowance, which the chat path deliberately skips
// ============================================================================

/// Routing auto-bind through `GroupService` newly exposed it to the tier's
/// per-owner group *count* allowance, which the repository shortcut had never
/// applied. That would have silently un-grouped the next Telegram chat of a
/// Professional owner who already holds the whole allowance — with only a
/// log line to say why.
///
/// Adding the bot to a chat is not a request for a new group, so the chat
/// path is exempt; the member cap is the gate that applies there.
#[tokio::test]
async fn chat_auto_bind_is_exempt_from_the_owner_group_allowance() {
    let (res, user_id, tenant_id, agent_id) =
        chat_fixture("autobind-allowance@test.com", "professional").await;
    let auth = res.common.repos.auth_repos();
    let agent = res.common.repos.agent_repos();
    let user_str = user_id.to_string();

    // Spend the owner's whole allowance (professional = 15 groups).
    for n in 0..15 {
        let chat_id = format!("-10044{n:02}");
        res.group_service()
            .create_channel_group(
                &ChannelGroupSpec {
                    name: "Filler Chat",
                    agent_id: &agent_id,
                    channel_type: "telegram",
                    channel_chat_id: &chat_id,
                },
                user_id,
                tenant_id,
                10,
            )
            .await
            .unwrap();
    }

    // REST still refuses past the allowance — the limit is real for an owner
    // with no subscription to bill a further athlete to, it just does not
    // govern the chat path.
    let refused = res
        .group_service()
        .create_group(
            &CreateGroupRequest {
                name: "Past The Allowance By REST".to_owned(),
                description: None,
                agent_id: agent_id.clone(),
                max_members: None,
                coach_user_id: None,
            },
            user_id,
            tenant_id,
            &ProfessionalTierStrategy,
        )
        .await
        .expect_err("REST creation past the allowance must still be refused");
    assert_eq!(refused.code, ErrorCode::InvalidInput);

    // The chat past the allowance still binds, and still emits.
    let (events, _guard) = capture_notify();
    let group_id = resolve_or_create_channel_group(
        &auth,
        &agent,
        res.group_service(),
        &binding(tenant_id, "-100555", &user_str, "Past The Allowance Chat"),
    )
    .await
    .unwrap()
    .expect("auto-bind must not spend the owner's group allowance");

    let created = only(&events, "group.created");
    assert_eq!(created.field("group_id"), group_id);
    assert_eq!(created.field("user_id"), user_str);
}

// ============================================================================
// agent.selected — shared by REST, web chat, slash commands, and messaging
// ============================================================================

#[tokio::test]
async fn coach_selection_emits_from_the_shared_recorder() {
    let (res, user_id, tenant_id, agent_id) =
        chat_fixture("coach-selected@test.com", "professional").await;

    let (events, _guard) = capture_notify();
    let recorded = record_agent_selection(
        res.common.repos.agents.as_ref(),
        &agent_id,
        user_id,
        tenant_id,
        AgentSelectionSource::Rest,
    )
    .await
    .unwrap();

    assert!(recorded, "selecting a visible coach records usage");
    let selected = only(&events, "agent.selected");
    assert_eq!(selected.field("agent_slug"), agent_id);
    assert_eq!(selected.field("user_id"), user_id.to_string());
    assert_eq!(selected.field("tenant_id"), tenant_id.to_string());
    // The surface is on the event so an explicit pick can be told apart from
    // a conversation re-reporting one the athlete already made.
    assert_eq!(selected.field("source"), "rest");
}

#[tokio::test]
async fn an_invisible_coach_records_nothing_and_emits_nothing() {
    let (res, user_id, tenant_id, _coach) =
        chat_fixture("coach-invisible@test.com", "professional").await;

    let (events, _guard) = capture_notify();
    let recorded = record_agent_selection(
        res.common.repos.agents.as_ref(),
        &Uuid::new_v4().to_string(),
        user_id,
        tenant_id,
        AgentSelectionSource::Rest,
    )
    .await
    .unwrap();

    assert!(
        !recorded,
        "a coach the tenant cannot see is not a selection"
    );
    assert!(
        events.events().is_empty(),
        "nothing was selected, so agent.selected must not fire"
    );
}

/// `/agent add` in a personal thread is the chat equivalent of picking an agent
/// on Discover, and it was the one selection surface still emitting nothing
/// after the events moved off the REST route — the surface most Dravr users
/// have.
#[tokio::test]
async fn slash_coach_add_emits_coach_selected() {
    let (res, user_id, tenant_id, agent_id) =
        chat_fixture("coach-slash-add@test.com", "professional").await;

    let ctx = PlatformCommandContext {
        user_id,
        tenant_id,
        channel_type: "telegram".to_owned(),
        args: vec![agent_id.clone()],
        raw_text: format!("/agent add {agent_id}"),
        ctx: Arc::<ServerContext>::clone(&res),
        locale: "en".to_owned(),
        is_direct_message: true,
        ambient_group_fallback: true,
        conversation_id: None,
        conversation_tenant_id: tenant_id,
        sender_id: None,
        rotation: ConversationRotation::default(),
        tool_runtime: Arc::<ServerContext>::clone(&res),
    };

    select_own_agent(&res.common.repos, user_id, tenant_id).await;
    let previous = res
        .common
        .repos
        .tenants
        .get_selected_agent(tenant_id, user_id)
        .await
        .unwrap()
        .expect("the athlete's own agent leads");
    let (events, _guard) = capture_notify();
    AgentAddHandler.execute(&ctx).await.unwrap();

    let selected = only(&events, "agent.selected");
    assert_eq!(selected.field("agent_slug"), agent_id);
    assert_eq!(selected.field("user_id"), user_id.to_string());
    assert_eq!(selected.field("tenant_id"), tenant_id.to_string());
    assert_eq!(selected.field("source"), "slash_command");
    assert_eq!(
        selected.field("from_agent"),
        previous,
        "bug: a switch does not say who led before"
    );
}

/// A topic opened with another agent in the personal thread changes who leads
/// as `/agent add` does, so its event names the lead it replaced too.
#[tokio::test]
async fn a_topic_with_another_agent_says_who_led_before() {
    let (res, user_id, tenant_id, agent_id) =
        chat_fixture("coach-topic-switch@test.com", "professional").await;
    let repos = &res.common.repos;
    let user = user_id.to_string();
    select_own_agent(repos, user_id, tenant_id).await;
    let previous = repos
        .tenants
        .get_selected_agent(tenant_id, user_id)
        .await
        .unwrap()
        .expect("the athlete's own agent leads");
    let conversation = repos
        .chat
        .create_conversation(&user, tenant_id, "Mine", "mock-model", None, None)
        .await
        .unwrap();
    repos
        .chat
        .designate_personal_conversation(&conversation.id, &user, tenant_id)
        .await
        .unwrap();
    let thread = find_personal_thread(repos, &user, tenant_id)
        .await
        .unwrap()
        .expect("the designated thread");

    let (events, _guard) = capture_notify();
    let opening = TopicOpening {
        agent_id: Some(&agent_id),
        guided_flow: false,
    };
    open_topic(repos, &thread, &user, tenant_id, opening)
        .await
        .unwrap();

    let selected = only(&events, "agent.selected");
    assert_eq!(selected.field("agent_slug"), agent_id);
    assert_eq!(
        selected.field("from_agent"),
        previous,
        "bug: a topic that switched the lead does not say who led before"
    );
}
