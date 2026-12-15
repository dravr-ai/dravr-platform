// ABOUTME: The group weekly digest on the routine engine: Monday 08:00 on the group's own clock, once a week, never made up
// ABOUTME: Pins the wake, the window, the week claim, the row kept in step with the digest mode, and the gates that do not apply

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! ADR-036, carnet#1795.
//!
//! The engine decides when a group's digest goes out; what it says is the
//! digest's own suite (`group_digest_room_test`). These tests drive the
//! engine over queued wakes and read what reached the group's chat through
//! the capturing adapter.
#![cfg(all(
    feature = "client-notifications",
    feature = "client-messaging",
    feature = "client-groups"
))]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_core::models::agents::{AgentCategory, AgentVisibility, CreateSystemAgentRequest};
use pierre_core::models::groups::{
    CoachConsents, CoachingGroup, GroupDigestMode, GroupMember, GroupRespondMode, GroupRole,
    UpdateGroupRequest,
};
use pierre_core::models::{
    PostPurpose, Routine, RoutineKind, RoutineScope, RoutineState, Tenant, TenantId, User,
    UserStatus,
};
use pierre_database::backends::factory::DatabaseBackend;
use pierre_database::repositories::DigestClaim;
use pierre_mcp_server::services::routine_engine::{HoldReason, WakeOutcome, ATHLETE_DAILY_CAP};
use pierre_mcp_server::services::routine_waker::Wake;
use pierre_notifications::models::UpsertNotificationPreferenceParams;
use pierre_notifications::TenantId as CommTenantId;
use pierre_routes_groups::group_digest_slot::week_key;
use pierre_test_support::account::accept_current_terms;
use uuid::Uuid;

use crate::check_in_post_test::{at, fixture, Fixture};
use crate::recording_post::RecordingPost;
use crate::routine_engine_test::wrote;

/// The chat every group here is bound to.
const CHAT: &str = "-1005284201188";

/// Long before any slot these tests read, so every week is owed.
fn long_ago() -> Timestamp {
    at(-300, 0, 0)
}

/// An active person living in `zone` (`None`: no zone on file).
async fn person(fx: &Fixture, zone: Option<&str>) -> Uuid {
    let email = format!("{}@digest-routine.example.com", Uuid::new_v4());
    let mut user = User::new(email, "not-a-login".to_owned(), Some("Alice".to_owned()));
    user.user_status = UserStatus::Active;
    let users = &fx.resources.common.repos.users;
    users.create(&user).await.unwrap();
    accept_current_terms(&fx.resources.common.repos, user.id)
        .await
        .unwrap();
    if let Some(zone) = zone {
        users.set_timezone(user.id, zone).await.unwrap();
    }
    user.id
}

/// A tenant on `plan`, owned by `owner`.
async fn new_tenant(fx: &Fixture, owner: Uuid, plan: &str) -> TenantId {
    let id = TenantId::generate();
    fx.resources
        .common
        .repos
        .tenants
        .create(&Tenant {
            id,
            name: format!("Digest tenant {id}"),
            slug: format!("digest-{id}"),
            domain: None,
            plan: plan.to_owned(),
            owner_user_id: owner,
            created_at: long_ago(),
            updated_at: long_ago(),
        })
        .await
        .unwrap();
    id
}

/// A group `owner` owns in `tenant`, bound to a Telegram chat, created at
/// `created_at`, sending its digest as `mode` says.
async fn new_group(
    fx: &Fixture,
    tenant: TenantId,
    owner: Uuid,
    mode: GroupDigestMode,
    created_at: Timestamp,
) -> Uuid {
    let repos = &fx.resources.common.repos;
    let agent = repos
        .agents
        .create_system_agent(
            owner,
            tenant,
            &CreateSystemAgentRequest {
                title: format!("Coach {}", Uuid::new_v4()),
                description: None,
                system_prompt: "You are a test coach.".to_owned(),
                category: AgentCategory::Training,
                tags: vec![],
                sample_prompts: vec![],
                visibility: AgentVisibility::Global,
            },
        )
        .await
        .unwrap();
    let id = Uuid::new_v4();
    repos
        .groups
        .create_group(
            tenant,
            &CoachingGroup {
                id,
                tenant_id: tenant.to_string(),
                name: "Les Rouleurs".to_owned(),
                description: None,
                agent_id: agent.id.to_string(),
                owner_id: owner,
                coach_user_id: None,
                peer_data_sharing: true,
                respond_mode: GroupRespondMode::Mentions,
                digest_mode: mode,
                max_members: 20,
                is_active: true,
                channel_type: Some("telegram".to_owned()),
                channel_chat_id: Some(format!("{CHAT}-{id}")),
                chat_connection: None,
                created_at,
                updated_at: created_at,
            },
        )
        .await
        .unwrap();
    backdate(fx, id, created_at).await;
    repos
        .groups
        .add_member(&GroupMember {
            id: Uuid::new_v4(),
            group_id: id,
            user_id: owner,
            tenant_id: tenant.to_string(),
            role: GroupRole::Owner,
            peer_sharing_consent: true,
            coach_sharing_consent: true,
            coach_sharing_consent_at: None,
            coach_consents: CoachConsents::default(),
            consent_given_at: created_at,
            joined_at: created_at,
            left_at: None,
            display_name: None,
        })
        .await
        .unwrap();
    id
}

/// Set when `group` was created: creating one stamps the real clock, and a
/// week is owed only when its Monday slot came after the group existed.
async fn backdate(fx: &Fixture, group: Uuid, created_at: Timestamp) {
    const SQL: &str = "UPDATE coaching_groups SET created_at = $1 WHERE id = $2";
    match fx.resources.agent.database.backend() {
        DatabaseBackend::SQLite(inner) => {
            sqlx::query(SQL)
                .bind(created_at.to_rfc3339())
                .bind(group.to_string())
                .execute(inner.pool())
                .await
                .unwrap();
        }
        #[cfg(feature = "postgresql")]
        DatabaseBackend::PostgreSQL(inner) => {
            sqlx::query(SQL)
                .bind(created_at)
                .bind(group)
                .execute(inner.pool())
                .await
                .unwrap();
        }
    }
}

/// An owner in `zone`, their professional tenant, and their group in `mode`.
async fn club(fx: &Fixture, zone: Option<&str>, mode: GroupDigestMode) -> (Uuid, TenantId, Uuid) {
    let owner = person(fx, zone).await;
    let tenant = new_tenant(fx, owner, "professional").await;
    let group = new_group(fx, tenant, owner, mode, long_ago()).await;
    (owner, tenant, group)
}

/// Change `group`'s digest mode, or whether it is active.
async fn change(
    fx: &Fixture,
    tenant: TenantId,
    group: Uuid,
    mode: Option<GroupDigestMode>,
    active: Option<bool>,
) {
    let request = UpdateGroupRequest {
        name: None,
        description: None,
        agent_id: None,
        peer_data_sharing: None,
        respond_mode: None,
        digest_mode: mode,
        is_active: active,
    };
    fx.resources
        .common
        .repos
        .groups
        .update_group(&group.to_string(), tenant, &request, None)
        .await
        .unwrap()
        .expect("the group exists");
}

/// The digest routine of `group`, whatever its state.
async fn routine_of(fx: &Fixture, tenant: TenantId, group: Uuid) -> Option<Routine> {
    fx.resources
        .common
        .repos
        .routines
        .group_routines(tenant, RoutineKind::GroupDigest)
        .await
        .unwrap()
        .into_iter()
        .find(|routine| routine.group == Some(group))
}

/// How many messages reached `group`'s chat.
fn posts_into(fx: &Fixture, group: Uuid) -> usize {
    let chat = format!("{CHAT}-{group}");
    fx.channel
        .sent
        .lock()
        .unwrap()
        .iter()
        .filter(|message| message.recipient_id == chat)
        .count()
}

/// Whether `group`'s week of the Monday `day` days after the base Monday is
/// in the delivery ledger: claiming it again is refused.
async fn week_is_claimed(fx: &Fixture, tenant: TenantId, group: Uuid, monday: Timestamp) -> bool {
    let key = week_key(monday.utc_date());
    !fx.resources
        .common
        .repos
        .groups
        .claim_group_digest(tenant, group, &key, monday.epoch_millis(), 1)
        .await
        .unwrap()
        .eq(&DigestClaim::Taken)
}

/// The outcomes of the delivered wakes, in order.
fn outcomes(delivered: &[(Wake, WakeOutcome)]) -> Vec<WakeOutcome> {
    delivered.iter().map(|(_, outcome)| *outcome).collect()
}

/// A group whose digest is on gets a routine of its own, woken on Monday at
/// 08:00 in its owner's zone, and one wake posts one digest.
#[tokio::test]
async fn a_group_with_its_digest_on_is_woken_on_monday_at_eight_in_its_owners_zone() {
    let fx = fixture(RecordingPost::posting(true)).await;
    let (owner, tenant, group) = club(&fx, Some("America/Toronto"), GroupDigestMode::Chat).await;

    // Sunday evening UTC: Monday 08:00 in Montreal is 12:00 UTC in October.
    let before = fx.run(at(-1, 20, 0), at(0, 11, 59)).await;
    assert!(
        before.is_empty(),
        "bug: something fired before Monday 08:00 in the group's zone: {before:?}"
    );
    let routine = routine_of(&fx, tenant, group).await.expect("its routine");
    assert_eq!(
        (
            routine.kind,
            routine.scope,
            routine.owner_user_id,
            routine.next_slot
        ),
        (
            RoutineKind::GroupDigest,
            RoutineScope::Group,
            owner,
            Some(at(0, 12, 0))
        ),
        "bug: the group's routine is not its owner's, or not due Monday 08:00 Montreal"
    );

    let delivered = fx.run_to(at(0, 12, 0)).await;
    assert!(
        matches!(outcomes(&delivered)[..], [WakeOutcome::Posted(_)]),
        "bug: the Monday wake did not post the digest: {delivered:?}"
    );
    assert_eq!(
        posts_into(&fx, group),
        1,
        "bug: one wake did not put exactly one message in the group's chat"
    );
    assert!(
        fx.post.asked().is_empty(),
        "bug: a digest ran a model turn; it is written by the platform"
    );
    assert_eq!(
        routine_of(&fx, tenant, group).await.unwrap().next_slot,
        Some(at(7, 12, 0)),
        "bug: the routine did not move to next Monday"
    );
}

/// The slot follows the zone's clock across a change of clocks: 08:00 local
/// is 12:00 UTC the Monday before Montreal's 2026-11-01 change and 13:00 UTC
/// the Monday after.
#[tokio::test]
async fn the_monday_slot_follows_the_groups_clock_through_a_clock_change() {
    let fx = fixture(RecordingPost::posting(true)).await;
    let (_, tenant, group) = club(&fx, Some("America/Toronto"), GroupDigestMode::Chat).await;

    // Monday 2026-10-26 is 14 days after the base Monday; 2026-11-02 is 21.
    let delivered = fx.run(at(13, 20, 0), at(14, 12, 0)).await;
    assert!(
        matches!(outcomes(&delivered)[..], [WakeOutcome::Posted(_)]),
        "bug: no digest at 08:00 EDT: {delivered:?}"
    );
    assert_eq!(
        routine_of(&fx, tenant, group).await.unwrap().next_slot,
        Some(at(21, 13, 0)),
        "bug: the Monday after the change is not 08:00 EST"
    );
    assert!(
        fx.run_to(at(21, 12, 59)).await.is_empty(),
        "bug: the digest went out at 07:59 EST"
    );
    let after = fx.run_to(at(21, 13, 0)).await;
    assert!(
        matches!(outcomes(&after)[..], [WakeOutcome::Posted(_)]),
        "bug: no digest at 08:00 EST: {after:?}"
    );
    assert_eq!(posts_into(&fx, group), 2, "one digest each Monday");
}

/// With no zone on file anywhere in the group the slot is read on the UTC
/// clock and opens at 12:00: nothing goes out before it.
#[tokio::test]
async fn a_group_with_no_zone_is_woken_at_noon_utc() {
    let fx = fixture(RecordingPost::posting(true)).await;
    let (_, _, group) = club(&fx, None, GroupDigestMode::Chat).await;

    let before = fx.run(at(-1, 20, 0), at(0, 11, 59)).await;
    assert!(
        before.is_empty() && posts_into(&fx, group) == 0,
        "bug: a group with no zone got its digest before 12:00 UTC: {before:?}"
    );
    let delivered = fx.run_to(at(0, 12, 0)).await;
    assert!(
        matches!(outcomes(&delivered)[..], [WakeOutcome::Posted(_)]),
        "bug: the no-zone slot did not open at 12:00 UTC: {delivered:?}"
    );
    assert_eq!(posts_into(&fx, group), 1);
}

/// A wake lost on Monday morning is queued again by the reconcile while the
/// slot is open, and fires that day.
#[tokio::test]
async fn a_wake_lost_on_monday_morning_is_caught_up_that_day() {
    let fx = fixture(RecordingPost::posting(true)).await;
    let (_, _, group) = club(&fx, Some("UTC"), GroupDigestMode::Chat).await;
    // The group's wake and the three system jobs': every one is refused.
    fx.wakes.refuse_next(16);
    fx.engine.reconcile(at(-1, 20, 0)).await.unwrap();
    fx.wakes.refuse_next(0);

    let delivered = fx.run(at(0, 15, 0), at(0, 15, 0)).await;
    assert!(
        matches!(outcomes(&delivered)[..], [WakeOutcome::Posted(_)]),
        "bug: the 15:00 reconcile did not catch up Monday's digest: {delivered:?}"
    );
    assert_eq!(posts_into(&fx, group), 1);
}

/// A Monday missed until 20:00 is not made up later that week: the routine
/// moves to the next Monday (Phil, 2026-11-28).
#[tokio::test]
async fn a_monday_missed_until_evening_waits_for_the_next_monday() {
    let fx = fixture(RecordingPost::posting(true)).await;
    let (_, tenant, group) = club(&fx, Some("UTC"), GroupDigestMode::Chat).await;
    fx.engine.reconcile(at(-1, 20, 0)).await.unwrap();

    // The wake is delivered at 20:00, when the window has just closed.
    let wake = loop {
        let due = fx.wakes.take_due(at(0, 8, 0)).expect("the Monday wake");
        if matches!(due, Wake::Routine { .. }) {
            break due;
        }
    };
    assert_eq!(
        fx.engine.handle(wake, at(0, 20, 0)).await.unwrap(),
        WakeOutcome::Held(HoldReason::WindowPassed),
        "bug: a digest delivered at 20:00 was sent, or not held as window_passed"
    );
    // Tuesday to Sunday: reconciles queue nothing that fires.
    let week = fx.run(at(1, 9, 0), at(6, 23, 0)).await;
    assert!(
        week.is_empty() && posts_into(&fx, group) == 0,
        "bug: a missed Monday was made up later that week: {week:?}"
    );
    assert_eq!(
        routine_of(&fx, tenant, group).await.unwrap().next_slot,
        Some(at(7, 8, 0)),
        "bug: the routine is not waiting for next Monday"
    );
    assert!(
        !week_is_claimed(&fx, tenant, group, at(0, 8, 0)).await,
        "bug: a week that was never sent was claimed"
    );
}

/// Cloud Tasks delivers at least once: the same wake handled twice, on two
/// replicas, puts one digest in the chat.
#[tokio::test]
async fn a_wake_delivered_twice_posts_one_digest() {
    let fx = fixture(RecordingPost::posting(true)).await;
    let (_, _, group) = club(&fx, Some("UTC"), GroupDigestMode::Chat).await;
    fx.engine.reconcile(at(-1, 20, 0)).await.unwrap();
    let wake = fx
        .wakes
        .pending()
        .into_iter()
        .find(|wake| matches!(wake, Wake::Routine { .. }))
        .expect("the group's wake");
    let replica = fx.replica();

    let (first, second) = tokio::join!(
        fx.engine.handle(wake, at(0, 8, 0)),
        replica.handle(wake, at(0, 8, 0))
    );
    let posted = [first.unwrap(), second.unwrap()]
        .into_iter()
        .filter(|outcome| matches!(outcome, WakeOutcome::Posted(_)))
        .count();
    assert_eq!(
        posted, 1,
        "bug: both deliveries, or neither, sent the digest"
    );
    assert_eq!(
        posts_into(&fx, group),
        1,
        "bug: a wake delivered twice put two digests in the chat"
    );
    assert_eq!(
        fx.engine.handle(wake, at(0, 8, 5)).await.unwrap(),
        WakeOutcome::Stale,
        "bug: a third delivery of a wake already fired is not stale"
    );
}

/// A delivery that took the week and died before it posted leaves the week
/// leased and not closed. The wake's next delivery does not give the week
/// up: it fires again when the lease lapses and sends the digest, the same
/// Monday.
#[tokio::test]
async fn a_week_left_leased_by_a_dead_delivery_is_sent_once_the_lease_lapses() {
    let fx = fixture(RecordingPost::posting(true)).await;
    let (_, tenant, group) = club(&fx, Some("UTC"), GroupDigestMode::Chat).await;
    fx.engine.reconcile(at(-1, 20, 0)).await.unwrap();
    // The instance that died: it claimed the week at 08:00, for an hour.
    let hour_ms = 3_600_000;
    let key = week_key(at(0, 8, 0).utc_date());
    let claimed = fx
        .resources
        .common
        .repos
        .groups
        .claim_group_digest(tenant, group, &key, at(0, 8, 0).epoch_millis(), hour_ms)
        .await
        .unwrap();
    assert_eq!(claimed, DigestClaim::Taken);

    let retried = fx.run_to(at(0, 8, 0)).await;
    assert_eq!(
        outcomes(&retried),
        vec![WakeOutcome::Deferred(at(0, 9, 0))],
        "bug: a week leased and not closed was given up, not fired again at the lease's end"
    );
    assert_eq!(posts_into(&fx, group), 0, "nothing while the lease holds");

    let sent = fx.run_to(at(0, 9, 0)).await;
    assert!(
        matches!(outcomes(&sent)[..], [WakeOutcome::Posted(_)]),
        "bug: the digest did not go out once the dead delivery's lease lapsed: {sent:?}"
    );
    assert_eq!(
        posts_into(&fx, group),
        1,
        "bug: the retried week did not put exactly one digest in the chat"
    );
    assert_eq!(
        routine_of(&fx, tenant, group).await.unwrap().next_slot,
        Some(at(7, 8, 0)),
        "bug: the routine did not move to next Monday once the week was sent"
    );
}

/// A week already closed in the ledger stays quiet, whatever fires for it:
/// its digest went out, or began to, and is never posted a second time. A
/// lease that outlasts Monday's window ends the week as a window passed.
#[tokio::test]
async fn a_week_already_closed_stays_quiet_and_a_lease_past_the_window_ends_the_week() {
    let fx = fixture(RecordingPost::posting(true)).await;
    let (_, tenant, closed) = club(&fx, Some("UTC"), GroupDigestMode::Chat).await;
    let (_, other_tenant, leased) = club(&fx, Some("UTC"), GroupDigestMode::Chat).await;
    fx.engine.reconcile(at(-1, 20, 0)).await.unwrap();
    let groups = &fx.resources.common.repos.groups;
    let key = week_key(at(0, 8, 0).utc_date());
    let now_ms = at(0, 8, 0).epoch_millis();
    groups
        .claim_group_digest(tenant, closed, &key, now_ms, 60_000)
        .await
        .unwrap();
    groups
        .finish_group_digest(tenant, closed, &key, now_ms)
        .await
        .unwrap();
    // Held until 21:00, past the 20:00 end of the window.
    let thirteen_hours = 13 * 3_600_000;
    groups
        .claim_group_digest(other_tenant, leased, &key, now_ms, thirteen_hours)
        .await
        .unwrap();

    let delivered = fx.run_to(at(0, 8, 0)).await;
    let mut seen = outcomes(&delivered);
    seen.sort_by_key(|outcome| matches!(outcome, WakeOutcome::Held(_)));
    assert_eq!(
        seen,
        vec![
            WakeOutcome::Skipped,
            WakeOutcome::Held(HoldReason::WindowPassed)
        ],
        "bug: a closed week was not quiet, or a lease past the window was waited for"
    );
    assert_eq!(
        (posts_into(&fx, closed), posts_into(&fx, leased)),
        (0, 0),
        "bug: a week already closed, or one still leased, was posted"
    );
    for (tenant, group) in [(tenant, closed), (other_tenant, leased)] {
        assert_eq!(
            routine_of(&fx, tenant, group).await.unwrap().next_slot,
            Some(at(7, 8, 0)),
            "bug: the routine is not waiting for next Monday"
        );
    }
}

/// The mode is read when the wake fires, not when it was queued.
#[tokio::test]
async fn a_digest_switched_off_since_the_wake_was_queued_posts_nothing_and_claims_no_week() {
    let fx = fixture(RecordingPost::posting(true)).await;
    let (_, tenant, group) = club(&fx, Some("UTC"), GroupDigestMode::Chat).await;
    fx.engine.reconcile(at(-1, 20, 0)).await.unwrap();
    change(&fx, tenant, group, Some(GroupDigestMode::Off), None).await;

    let delivered = fx.run_to(at(0, 8, 0)).await;
    assert_eq!(
        outcomes(&delivered),
        vec![WakeOutcome::Skipped],
        "bug: a digest switched off after its wake was queued was not skipped"
    );
    assert_eq!(
        posts_into(&fx, group),
        0,
        "bug: a digest that is off posted"
    );
    assert!(
        !week_is_claimed(&fx, tenant, group, at(0, 8, 0)).await,
        "bug: a digest that is off claimed its week"
    );
}

/// A group whose digest is off has no wake; switching it on gives it one at
/// the next reconcile, for the next Monday, never mid-week.
#[tokio::test]
async fn a_group_switched_on_mid_week_waits_for_its_next_monday() {
    let fx = fixture(RecordingPost::posting(true)).await;
    let (_, tenant, group) = club(&fx, Some("UTC"), GroupDigestMode::Off).await;

    let monday = fx.run(at(-1, 20, 0), at(0, 20, 0)).await;
    assert!(
        monday.is_empty() && routine_of(&fx, tenant, group).await.is_none(),
        "bug: a group whose digest is off has a routine or a wake: {monday:?}"
    );

    // Wednesday: switched on.
    change(&fx, tenant, group, Some(GroupDigestMode::Chat), None).await;
    let week = fx.run(at(2, 9, 0), at(6, 23, 0)).await;
    assert!(
        week.is_empty() && posts_into(&fx, group) == 0,
        "bug: a digest switched on mid-week went out before Monday: {week:?}"
    );
    let next = fx.run_to(at(7, 8, 0)).await;
    assert!(
        matches!(outcomes(&next)[..], [WakeOutcome::Posted(_)]),
        "bug: the first Monday after it was switched on sent nothing: {next:?}"
    );

    // Switched off again: the routine is paused, and the wake already
    // queued for the Monday after finds nothing to fire.
    change(&fx, tenant, group, Some(GroupDigestMode::Off), None).await;
    let off = fx.run(at(8, 9, 0), at(14, 20, 0)).await;
    let routine = routine_of(&fx, tenant, group).await.unwrap();
    assert_eq!(
        outcomes(&off),
        vec![WakeOutcome::Stale],
        "bug: the wake of a digest switched off still fired"
    );
    assert!(
        routine.state == RoutineState::Paused && routine.next_fire.is_none(),
        "bug: a digest switched off is still scheduled"
    );
    assert_eq!(posts_into(&fx, group), 1);
}

/// The index that kept a built-in kind to one row per owner would refuse an
/// owner's second group: each group has its own routine and its own digest.
#[tokio::test]
async fn an_owner_of_two_groups_has_a_digest_for_each() {
    let fx = fixture(RecordingPost::posting(true)).await;
    let (owner, tenant, first) = club(&fx, Some("UTC"), GroupDigestMode::Chat).await;
    let second = new_group(&fx, tenant, owner, GroupDigestMode::Chat, long_ago()).await;

    let delivered = fx.run(at(-1, 20, 0), at(0, 8, 0)).await;
    assert_eq!(
        outcomes(&delivered)
            .iter()
            .filter(|outcome| matches!(outcome, WakeOutcome::Posted(_)))
            .count(),
        2,
        "bug: an owner of two groups did not get a digest for each: {delivered:?}"
    );
    assert_eq!((posts_into(&fx, first), posts_into(&fx, second)), (1, 1));

    // A second reconcile creates no third row.
    fx.engine.reconcile(at(0, 9, 0)).await.unwrap();
    let rows = fx
        .resources
        .common
        .repos
        .routines
        .group_routines(tenant, RoutineKind::GroupDigest)
        .await
        .unwrap();
    assert_eq!(
        rows.len(),
        2,
        "bug: a group has more than one digest routine"
    );
}

/// A week is owed only when its Monday slot came after the group existed.
#[tokio::test]
async fn a_group_made_this_monday_after_eight_waits_a_week() {
    let fx = fixture(RecordingPost::posting(true)).await;
    let owner = person(&fx, Some("UTC")).await;
    let tenant = new_tenant(&fx, owner, "professional").await;
    // Created Monday 09:30, an hour and a half into the open slot.
    let group = new_group(&fx, tenant, owner, GroupDigestMode::Chat, at(0, 9, 30)).await;

    let delivered = fx.run(at(0, 9, 45), at(0, 20, 0)).await;
    assert_eq!(
        outcomes(&delivered),
        vec![WakeOutcome::Skipped],
        "bug: a group made after Monday's slot was not skipped for that week"
    );
    assert_eq!(posts_into(&fx, group), 0);
    let next = fx.run_to(at(7, 8, 0)).await;
    assert!(
        matches!(outcomes(&next)[..], [WakeOutcome::Posted(_)]),
        "bug: its first owed Monday sent nothing: {next:?}"
    );
}

/// A digest speaks to a room: its owner's quiet hours, a conversation they
/// are in and their daily cap do not hold it, and it counts toward no cap.
#[tokio::test]
async fn a_digest_is_not_held_by_its_owners_quiet_hours_conversation_or_daily_cap() {
    let fx = fixture(RecordingPost::posting(true)).await;
    let (owner, tenant, group) = club(&fx, Some("UTC"), GroupDigestMode::Chat).await;
    fx.resources
        .common
        .notification_service
        .as_ref()
        .expect("the test server wires notifications")
        .upsert_notification_preference(&UpsertNotificationPreferenceParams {
            user_id: owner,
            tenant_id: CommTenantId(tenant.as_uuid()),
            category: "coach".to_owned(),
            enabled: true,
            sub_preferences: None,
            quiet_hours_start: Some("22:00".to_owned()),
            quiet_hours_end: Some("11:00".to_owned()),
            timezone: Some("UTC".to_owned()),
            max_per_day: None,
        })
        .await
        .unwrap();
    wrote(&fx, owner, tenant, at(0, 7, 55)).await;
    let claims = &fx.resources.common.repos.platform_post_claims;
    for post in 0..ATHLETE_DAILY_CAP {
        let subject = format!("strava:{post}");
        let landed = at(0, 6, 0) + Elapsed::minutes(i64::from(post));
        let purpose = PostPurpose::ActivityLanded.as_str();
        let lease = claims
            .claim_platform_post_once(tenant, owner, purpose, &subject, landed, landed)
            .await
            .unwrap()
            .expect("a fresh claim");
        claims
            .mark_platform_post_posted(tenant, owner, purpose, &subject, &lease, landed)
            .await
            .unwrap();
    }

    let delivered = fx.run(at(-1, 20, 0), at(0, 8, 0)).await;
    assert!(
        matches!(outcomes(&delivered)[..], [WakeOutcome::Posted(_)]),
        "bug: the owner's quiet hours, conversation or cap held the group's digest: {delivered:?}"
    );
    assert_eq!(posts_into(&fx, group), 1);
    let midnight = at(0, 0, 0);
    assert_eq!(
        claims
            .platform_posts_landed_since(tenant, owner, midnight)
            .await
            .unwrap(),
        ATHLETE_DAILY_CAP,
        "bug: a group's digest counted toward its owner's daily cap"
    );
}

/// The slot is the group's clock: an owner who moved zones moves it, and a
/// wake queued for the old zone fires nothing.
#[tokio::test]
async fn an_owner_who_moved_zones_moves_the_groups_slot() {
    let fx = fixture(RecordingPost::posting(true)).await;
    let (owner, tenant, group) = club(&fx, Some("Europe/Paris"), GroupDigestMode::Chat).await;
    fx.engine.reconcile(at(-1, 20, 0)).await.unwrap();
    // Monday 08:00 in Paris is 06:00 UTC in October.
    assert_eq!(
        routine_of(&fx, tenant, group).await.unwrap().next_slot,
        Some(at(0, 6, 0))
    );

    fx.resources
        .common
        .repos
        .users
        .set_timezone(owner, "America/Toronto")
        .await
        .unwrap();
    let paris = fx.run_to(at(0, 6, 0)).await;
    assert_eq!(
        outcomes(&paris),
        vec![WakeOutcome::Stale],
        "bug: the wake queued for Paris fired after the owner moved to Montreal"
    );
    assert_eq!(
        posts_into(&fx, group),
        0,
        "bug: it posted at 02:00 Montreal"
    );
    assert_eq!(
        routine_of(&fx, tenant, group).await.unwrap().next_slot,
        Some(at(0, 12, 0)),
        "bug: the slot did not move to Monday 08:00 Montreal"
    );
    let montreal = fx.run_to(at(0, 12, 0)).await;
    assert!(
        matches!(outcomes(&montreal)[..], [WakeOutcome::Posted(_)]),
        "bug: nothing went out at 08:00 Montreal: {montreal:?}"
    );
    assert_eq!(posts_into(&fx, group), 1);
}

/// A group that was archived, or whose tenant's plan no longer sends a
/// digest, has its routine paused: it costs no wake and sends nothing.
#[tokio::test]
async fn a_group_that_was_archived_has_its_routine_paused() {
    let fx = fixture(RecordingPost::posting(true)).await;
    let (_, tenant, group) = club(&fx, Some("UTC"), GroupDigestMode::Chat).await;
    fx.engine.reconcile(at(-1, 20, 0)).await.unwrap();
    change(&fx, tenant, group, None, Some(false)).await;

    // The wake already queued finds no group to speak to.
    let delivered = fx.run_to(at(0, 8, 0)).await;
    assert_eq!(outcomes(&delivered), vec![WakeOutcome::Stale]);
    let later = fx.run(at(0, 9, 0), at(7, 20, 0)).await;
    let routine = routine_of(&fx, tenant, group).await.unwrap();
    assert!(
        later.is_empty() && routine.state == RoutineState::Paused,
        "bug: an archived group's routine still fires: {later:?}"
    );
    assert_eq!(posts_into(&fx, group), 0);

    // A tenant on a plan with no digest gets no routine at all.
    let starter = person(&fx, Some("UTC")).await;
    let basic = new_tenant(&fx, starter, "starter").await;
    let quiet = new_group(&fx, basic, starter, GroupDigestMode::Chat, long_ago()).await;
    fx.engine.reconcile(at(7, 21, 0)).await.unwrap();
    assert!(
        routine_of(&fx, basic, quiet).await.is_none(),
        "bug: a group on a plan with no digest has a digest routine"
    );
}
