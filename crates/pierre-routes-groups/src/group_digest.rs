// ABOUTME: Sends one coaching group its weekly digest, as its digest mode asks, once the routine engine says its Monday slot is open
// ABOUTME: Chat mode posts it into the bound chat over the members who share; each manager gets one over who shares with them
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # Group Weekly Digest
//!
//! A coaching group of a tenant whose tier enables the `weekly_digest` flag
//! ([`pierre_groups::strategies::tier::GroupFeatureFlags::weekly_digest`],
//! `true` for Professional/Enterprise) gets one digest per week, as the
//! group's own [`GroupDigestMode`] asks:
//!
//! - [`GroupDigestMode::Off`] — the default, and what every group held before
//!   the mode existed — sends nothing and claims no week in the ledger.
//! - [`GroupDigestMode::Chat`] posts into the group's chat and keeps the
//!   managers' copy in the app, as described below.
//! - [`GroupDigestMode::Managers`] posts nothing into the chat: the managers
//!   get their digest on their own channels, as a group with no chat does.
//!
//! The tier stays the ceiling: a group's mode is stored whatever its tenant's
//! plan, and nothing goes out for a tenant whose tier lacks the digest.
//!
//! ## When
//!
//! The routine engine decides when (ADR-036, carnet#1795): each group whose
//! digest is on has a routine that fires on Monday at 08:00 on the group's
//! own clock ([`group_digest_clock`]), and is open until 20:00 that day. A
//! Monday missed past it is not made up later that week. This module is what
//! the firing runs ([`send_group_digest`]): it writes the digest from the
//! members' week and sends it; no model turn is involved.
//!
//! A digest goes out only once it has claimed that group's week in the
//! delivery ledger
//! ([`pierre_database::repositories::CoachingGroupRepository::claim_group_digest`]),
//! so a wake delivered twice, or on two instances at once, sends one digest.
//!
//! The week is closed in the ledger once the digest is built and just before
//! anything is posted, so an unfinished week is one nothing was posted for:
//!
//! - An instance that dies while it reads the members' week, the long part
//!   of a send, leaves its claim unfinished. A later delivery of the wake
//!   is told the week is leased ([`DigestRun::Leased`]); the engine fires
//!   again when the lease lapses, [`DIGEST_CLAIM_LEASE`] after the claim,
//!   and that firing sends the digest, the same Monday while the slot is
//!   open.
//! - A send that outlives its lease finds, when it comes to close the week,
//!   that the delivery which took it over closed it first: only one of the
//!   two closes, and only that one posts.
//! - An instance that dies while it posts, or after, leaves a finished week.
//!   Nothing is sent again: a digest split into several chat messages must
//!   never be re-sent part by part, and the ledger cannot tell how much of
//!   it arrived. What had not gone out yet, the rest of the chat post or the
//!   managers' copies, is lost for that week.
//!
//! ## What, and to whom
//!
//! For a group whose week is owed and claimed, the send builds member
//! snapshots through the canonical
//! [`fetch_member_snapshots_traced`] builder (the same all-providers + deduplicated
//! path the chat agent and the REST analytics endpoints use) — only for the
//! members some copy of the digest covers.
//!
//! - **The group's chat.** A group in [`GroupDigestMode::Chat`] bound to a
//!   Telegram group, a Slack channel or a Discord channel ([`digest_room`])
//!   has its digest posted there
//!   through the [`GroupChatPoster`] seam. The chat copy is computed over the
//!   members who share their training
//!   ([`GroupService::peer_sharing_user_ids`], the rule the agent's group
//!   context applies) and names or counts nobody else
//!   ([`room_digest_params`]), and of those, nobody whose figures were drawn
//!   from data kept to Dravr's members ([`room_shown`], carnet#1170): the chat
//!   app, not Dravr, decides who reads the chat. When fewer than all share it
//!   opens by saying how many do and how to join in; when none do, that line
//!   is all it says.
//!   It is written in the language most members read ([`plurality_locale`]).
//!   A room whose `respond_mode` is mentions-only still receives it — that
//!   mode governs replies — and no transcript row is written for it.
//! - **Managers** (owner + admins) each get the digest over the members who
//!   share their training with them ([`GroupService::visible_member_ids`],
//!   the rule applied everywhere a member's training is shown: the group's
//!   human coach reads the members' coach sharing, any other manager their
//!   peer sharing, carnet#1166). It opens by saying how many members that is
//!   when it is not everyone. The human coach's copy also asks each of those
//!   members the coach-read gate and puts the read on the member's record as
//!   a `weekly_digest` read, before any snapshot is fetched
//!   ([`gate_group_view_skipping`], carnet#1445): a member the gate refuses,
//!   or whose read cannot be recorded, is left out of the coach's copy with a
//!   warning, and the digest goes on for everyone else. It goes out as a
//!   [`NotificationEvent::GroupWeeklyDigest`], which the notification
//!   localizer renders in each recipient's own language and the stored row
//!   keeps as parameters, so the feed renders it again after a language
//!   change. When the digest reached the group's chat they get it in the app
//!   only — the stored row — so no manager reads it twice
//!   in chat. A group with no chat, bound to a channel that cannot take a
//!   proactive message, or in [`GroupDigestMode::Managers`], keeps the
//!   fan-out to each manager's linked channels.
//!
//! Past the claim everything is best-effort: a failed snapshot fetch, post or
//! notification is logged and counted, and never aborts the rest of the send.

use pierre_providers::ai_scope;
use pierre_providers::request_budget::in_background;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration as StdDuration;

use dravr_tronc::dates::civil_clock::clock_date;
use dravr_tronc::dates::{Timestamp, Zone};
use pierre_core::errors::AppResult;
use pierre_core::models::groups::{
    CoachingGroup, FlagEvidence, GroupAggregateStats, GroupDigestMode, GroupHealthFlag,
    GroupMember, GroupTrend, MemberFitnessSnapshot, MemberFlag,
};
use pierre_core::models::messaging::ChannelType;
use pierre_core::models::{TenantId, User};
use pierre_database::repositories::{CoachReadSurface, DigestClaim, MessagingRepository};
use pierre_database::RepositoryRegistry;
use pierre_groups::GroupService;
use pierre_notifications::events::NotificationEvent;
use pierre_runtime_context::{GroupsCtx, MiddlewareCtx};
use pierre_services::group_chat_poster::{self, GroupChatPoster};
use pierre_services::locale::user_locale;
use pierre_services::member_reads;
use pierre_services::notification_text::{
    NotificationTextRenderer, CONCERN_DEEP_FATIGUE, CONCERN_HEAVY_BLOCK, CONCERN_INACTIVE,
    CONCERN_OVERTRAINING_RISK, CONCERN_VOLUME_DROP, PARAM_GARMIN_CONTRIBUTION,
    PARAM_ROSTER_MEMBERS,
};
#[cfg(feature = "client-notifications")]
use pierre_tool_runtime::coach_group_view::record_peer_view;
use pierre_tool_runtime::coach_group_view::{
    gate_group_view_skipping, record_room_post, GroupView,
};
use pierre_tool_runtime::group_fitness::fetch_member_snapshots_traced;
use pierre_tool_runtime::runtime::ToolRuntime;
use serde_json::{json, Map, Value};
use tracing::{debug, error, info, warn};
use uuid::Uuid;

#[cfg(feature = "client-notifications")]
use pierre_core::models::{DoorTopic, NotificationRoom};
#[cfg(feature = "client-notifications")]
use pierre_core::transport::TransportPolicy;
#[cfg(feature = "client-notifications")]
use pierre_notifications::{
    models::NotificationCategory, EventDispatch, NotificationService, PushTier, RoomDelivery,
    TenantId as CommTenantId,
};
#[cfg(feature = "client-notifications")]
use pierre_services::notification_text::PARAM_VISIBLE_MEMBERS;

pub use crate::group_digest_locale::plurality_locale;
use crate::group_digest_slot::{digest_clock, group_zone, week_key, week_owed, DigestClock};

/// The copy of the digest posted into the group's chat.
mod room;

pub use room::{room_digest_params, room_shown};

/// How long a claimed group-week is held before a later delivery of the wake
/// may take it over.
///
/// Longer than the slowest snapshot fetch, short enough that a crash before
/// the week was closed is retried the same day.
pub const DIGEST_CLAIM_LEASE: StdDuration = StdDuration::from_hours(1);

/// Most members the digest lists by volume. A larger group keeps its summary,
/// trend, highlights and concerns, and loses only the tail of the roster.
pub const MAX_DIGEST_MEMBER_LINES: usize = 12;

/// What one group's digest for one week did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DigestRun {
    /// The week was claimed and the digest built and sent, as far as it went.
    Sent(DigestOutcome),
    /// The group's digest is off: nothing was read and no week was claimed.
    Off,
    /// The week's Monday slot came before the group existed.
    NotOwed,
    /// The week's attempt is already over: nothing more is sent for it.
    AlreadySent,
    /// Another delivery holds the week and has not closed it.
    ///
    /// It is still reading the members' week, or died before it posted
    /// anything. Nothing was sent; the week may be claimed once the lease
    /// lapses, then.
    Leased(Timestamp),
    /// No member's week may be shown: the group is empty, or every member owes
    /// the Terms (carnet#1081). No week was claimed.
    NoMembers,
}

/// Where one week's digest went.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DigestOutcome {
    /// The channel of the group's own chat, when the digest reached it.
    pub room_post: Option<ChannelType>,
    /// Manager notification attempts (none when no notification service).
    pub dispatched: usize,
    /// Record, post or dispatch errors. Logged; the send went on.
    pub errors: usize,
}

/// Where a group's digest is posted: its bound chat, on a channel that takes
/// a message the platform starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DigestRoom<'a> {
    /// The channel the group is bound on.
    pub channel: ChannelType,
    /// The channel-native id of the group's chat.
    pub chat_id: &'a str,
    /// The tenant whose bot serves the chat: the group's own for a chat that
    /// created its group, the recorded one for a chat connected from the web
    /// app (carnet#1683). Posts go through its channel configuration, and the
    /// room's language is read from the links stored under it.
    pub tenant_id: TenantId,
}

/// What one send hands every step of it.
struct Sending<'a, C> {
    /// The server context: repositories, the group service and the strings.
    ctx: &'a Arc<C>,
    /// The same context as the runtime the snapshot builder takes.
    runtime: &'a Arc<dyn ToolRuntime>,
    /// The managers' notification service; `None` when not configured.
    #[cfg(feature = "client-notifications")]
    notifications: Option<&'a NotificationService>,
    /// The chat poster; `None` in a build without messaging.
    poster: Option<&'a dyn GroupChatPoster>,
    /// The instant of the send: the claim's and the ledger's clock.
    now: Timestamp,
}

/// The people a group's digest is about and for: its live members, and the
/// user rows of everyone whose zone or language it reads — members, owner
/// and human coach — from one batch query.
struct Audience {
    /// Live members, in join order.
    members: Vec<GroupMember>,
    /// The members a copy may show the week of: every one but a member who
    /// owes the Terms (carnet#1081), who still reads the chat copy.
    shown: Vec<GroupMember>,
    /// User rows by id.
    users: HashMap<Uuid, User>,
}

impl Audience {
    /// The zone the group's slot is read in (see [`group_zone`]).
    fn zone(&self, group: &CoachingGroup) -> Option<Zone> {
        let zone_of = |id: Uuid| self.users.get(&id).and_then(|u| u.timezone.as_deref());
        group_zone(
            zone_of(group.owner_id),
            group.coach_user_id.and_then(zone_of),
            self.members.iter().map(|m| zone_of(m.user_id)),
        )
    }
}

/// The chat a group's digest is posted into, or `None` when its mode posts
/// into no chat or it has none that takes one.
///
/// Only [`GroupDigestMode::Chat`] posts into the group's chat, and only a chat
/// the platform may post into unasked
/// ([`proactive_chat`](group_chat_poster::proactive_chat)). A REST-created
/// group has no chat. `WhatsApp` and Messenger refuse a text the platform
/// starts outside the 24-hour window after a member's last message, so a
/// group bound there keeps its managers' own notifications instead of a post
/// that would bounce.
#[must_use]
pub fn digest_room(group: &CoachingGroup) -> Option<DigestRoom<'_>> {
    if group.digest_mode != GroupDigestMode::Chat {
        return None;
    }
    let chat = group_chat_poster::proactive_chat(group)?;
    Some(DigestRoom {
        channel: chat.channel,
        chat_id: chat.chat_id,
        tenant_id: chat.tenant_id,
    })
}

/// The clock `group`'s digest is read on: Monday 08:00 to 20:00 in the
/// group's own zone ([`group_zone`]), or the no-zone rule when nobody in it
/// has a usable zone on file.
///
/// # Errors
///
/// A database error when the group's members or their profiles cannot be
/// read.
pub async fn group_digest_clock(
    repos: &RepositoryRegistry,
    group: &CoachingGroup,
) -> AppResult<DigestClock> {
    let audience = load_audience(repos, group).await?;
    Ok(digest_clock(audience.zone(group)))
}

/// Send `group` its digest for the week of `slot`, its Monday slot, at `now`.
///
/// Nothing is read for a group whose digest is off, and no week is claimed
/// for it. A week is owed only when its Monday slot came after the group
/// existed, and is sent only once this call claims it in the delivery
/// ledger.
///
/// `notification_service` and `poster` are `Option`s because some build
/// profiles compile out notifications or messaging entirely.
///
/// # Errors
///
/// A database error when the group's members or their profiles cannot be
/// read, or the week's claim or its closing fails: nothing was sent, and the
/// caller may try again. Every failure past the closing is counted in
/// [`DigestOutcome::errors`] instead.
pub async fn send_group_digest<C>(
    ctx: &Arc<C>,
    runtime: &Arc<dyn ToolRuntime>,
    #[cfg(feature = "client-notifications")] notification_service: Option<&NotificationService>,
    poster: Option<&dyn GroupChatPoster>,
    group: &CoachingGroup,
    slot: Timestamp,
    now: Timestamp,
) -> AppResult<DigestRun>
where
    C: ToolRuntime + GroupsCtx + MiddlewareCtx,
{
    if group.digest_mode == GroupDigestMode::Off {
        return Ok(DigestRun::Off);
    }
    if !week_owed(slot, group.created_at) {
        return Ok(DigestRun::NotOwed);
    }
    let repos = MiddlewareCtx::repos(ctx.as_ref());
    // The group's own tenant, which also owns the channel config of its chat.
    let tenant_id = TenantId::parse_str(&group.tenant_id)?;
    let audience = load_audience(repos, group).await?;
    // With every member held for the Terms no copy has a week to show.
    if audience.shown.is_empty() {
        return Ok(DigestRun::NoMembers);
    }
    let clock = digest_clock(audience.zone(group));
    let week_key = week_key(clock_date(slot, &clock.zone));
    let lease_ms = i64::try_from(DIGEST_CLAIM_LEASE.as_millis()).unwrap_or(i64::MAX);
    let claim = repos
        .groups
        .claim_group_digest(tenant_id, group.id, &week_key, now.epoch_millis(), lease_ms)
        .await?;
    match claim {
        DigestClaim::Taken => {}
        DigestClaim::Finished => {
            debug!(group_id = %group.id, week = %week_key, "digest: week already sent");
            return Ok(DigestRun::AlreadySent);
        }
        DigestClaim::Leased { until_ms } => {
            info!(group_id = %group.id, week = %week_key, "digest: week held by another delivery that has not closed it");
            return Ok(DigestRun::Leased(Timestamp::from_epoch_millis(until_ms)?));
        }
    }
    let sending = Sending {
        ctx,
        runtime,
        #[cfg(feature = "client-notifications")]
        notifications: notification_service,
        poster,
        now,
    };
    let mut outcome = DigestOutcome::default();
    let sent = send_claimed_week(
        &sending,
        tenant_id,
        group,
        &audience,
        &week_key,
        &mut outcome,
    )
    .await?;
    if !sent {
        return Ok(DigestRun::AlreadySent);
    }
    if outcome.errors > 0 {
        info!(
            group_id = %group.id,
            week = %week_key,
            dispatched = outcome.dispatched,
            errors = outcome.errors,
            "group weekly digest sent with errors"
        );
    }
    Ok(DigestRun::Sent(outcome))
}

/// Build the digest of a week this send claimed, close the week, then send.
/// `false` when another delivery closed the week first: nothing was sent.
async fn send_claimed_week<C>(
    sending: &Sending<'_, C>,
    tenant_id: TenantId,
    group: &CoachingGroup,
    audience: &Audience,
    week_key: &str,
    outcome: &mut DigestOutcome,
) -> AppResult<bool>
where
    C: ToolRuntime + GroupsCtx + MiddlewareCtx,
{
    let repos = MiddlewareCtx::repos(sending.ctx.as_ref());
    let posts_to_room = sending.poster.is_some() && digest_room(group).is_some();
    #[cfg(feature = "client-notifications")]
    let notifies_managers = sending.notifications.is_some();
    #[cfg(not(feature = "client-notifications"))]
    let notifies_managers = false;
    // The coach's copy is gated, and its reads recorded, before anything is
    // read (carnet#1445).
    let coach_view = if notifies_managers {
        coach_copy_view(repos, tenant_id, group, &audience.members).await
    } else {
        None
    };
    if let Some(view) = &coach_view {
        outcome.errors += view.unrecorded.len();
    }
    let user_ids = digest_subjects(
        group,
        &audience.members,
        &audience.shown,
        posts_to_room,
        notifies_managers,
        coach_view.as_ref(),
    );
    // A member the coach's gate let through is read under their home tenant.
    let readers: Vec<(Uuid, TenantId)> = user_ids
        .iter()
        .map(|&id| {
            let home = coach_view.as_ref().and_then(|view| view.tenant_of(id));
            (id, home.unwrap_or(tenant_id))
        })
        .collect();
    // The digest is derived from those members' training: it is stamped with
    // what those reads served (carnet#769). Nobody waits on the weekly
    // digest, so its session reads count as background (carnet#1661).
    let (traced, derived_from) = in_background(ai_scope::derived(fetch_member_snapshots_traced(
        sending.runtime,
        &readers,
    )))
    .await;
    // The chat copy is read by whoever the chat app admits, so it leaves out
    // every member whose figures were drawn from data kept to Dravr's members
    // (carnet#1170); the managers' copies, read in Dravr's own apps and their
    // own channels, keep them.
    let room_snapshots = room_shown(&traced);
    let snapshots: Vec<MemberFitnessSnapshot> =
        traced.into_iter().map(|traced| traced.snapshot).collect();
    // The week closes before anything is posted: from here on a crash costs
    // what had not gone out yet, never a second post into the group's chat
    // once the claim lapses. Until here a crash leaves the week unfinished,
    // and a later delivery sends it.
    if !close_week(repos, tenant_id, group, week_key, sending.now).await? {
        // This send outlived its lease, and the delivery that took the week
        // over closed it and posts it.
        info!(group_id = %group.id, week = %week_key, "digest: another delivery closed the week first; nothing is posted");
        return Ok(false);
    }
    let posted = post_digest_to_room(sending, group, audience, &room_snapshots, outcome).await;

    #[cfg(feature = "client-notifications")]
    dispatch_to_managers(
        sending,
        tenant_id,
        group,
        audience,
        &snapshots,
        DigestDelivery {
            posted_to_room: posted,
            derived_from,
            coach_view: coach_view.as_ref(),
        },
        outcome,
    )
    .await;

    debug!(
        group_id = %group.id,
        members = audience.members.len(),
        posted_to_room = posted,
        first_party_only = derived_from.is_first_party_only(),
        "digest: weekly report delivered"
    );
    Ok(true)
}

/// The members whose training some copy of this week's digest covers, in
/// join order: the sharers the chat copy is computed over when it posts into
/// the group's chat, and the members each manager may see when the managers
/// are notified ([`manager_covers`]). Nobody else's training is read.
///
/// `shown` is `members` without those who owe the Terms: none of them is a
/// subject, but a manager among them still has a copy (carnet#1081).
fn digest_subjects(
    group: &CoachingGroup,
    members: &[GroupMember],
    shown: &[GroupMember],
    posts_to_room: bool,
    notifies_managers: bool,
    coach_view: Option<&GroupView>,
) -> Vec<Uuid> {
    let mut covered = if posts_to_room {
        GroupService::peer_sharing_user_ids(group, shown)
    } else {
        HashSet::new()
    };
    if notifies_managers {
        let managers = members.iter().filter(|m| m.role.can_manage_members());
        for manager in managers {
            covered.extend(manager_covers(group, members, manager.user_id, coach_view));
        }
    }
    shown
        .iter()
        .map(|m| m.user_id)
        .filter(|id| covered.contains(id))
        .collect()
}

/// The coach's view of the group for their copy of the digest, when the
/// group's human coach is one of the managers it goes to: each member who
/// shares with the coach asked the coach-read gate, and each read it lets
/// through on the member's record as a `weekly_digest` read, once a day,
/// before any snapshot is fetched (carnet#1445).
///
/// A member the gate refuses, or whose read cannot be recorded, is left out
/// of the coach's copy (the latter with a warning, counted as an error): one
/// member's record must not cost every other manager and member their week.
async fn coach_copy_view(
    repos: &RepositoryRegistry,
    tenant_id: TenantId,
    group: &CoachingGroup,
    members: &[GroupMember],
) -> Option<GroupView> {
    let coach = group.coach_user_id?;
    let coach_manages = members
        .iter()
        .any(|m| m.user_id == coach && m.role.can_manage_members());
    if !coach_manages {
        return None;
    }
    Some(
        gate_group_view_skipping(
            repos,
            group,
            members,
            coach,
            tenant_id,
            CoachReadSurface::WeeklyDigest,
        )
        .await,
    )
}

/// The members `manager`'s copy of the digest covers: for the group's human
/// coach their gated view ([`coach_copy_view`]) — nobody else when it was not
/// taken — and for any other manager the members who share with their peers
/// and themself ([`GroupService::visible_member_ids`]).
fn manager_covers(
    group: &CoachingGroup,
    members: &[GroupMember],
    manager: Uuid,
    coach_view: Option<&GroupView>,
) -> HashSet<Uuid> {
    if group.coach_user_id == Some(manager) {
        return coach_view.map_or_default(GroupView::member_ids);
    }
    GroupService::visible_member_ids(group, members, manager)
}

/// Mark the group's `week_key` finished in the ledger, before anything is
/// posted. `false` when a delivery that took the week over closed it first.
/// On a failure nothing is posted: the claim lapses and a later delivery
/// sends the week.
async fn close_week(
    repos: &RepositoryRegistry,
    tenant_id: TenantId,
    group: &CoachingGroup,
    week_key: &str,
    now: Timestamp,
) -> AppResult<bool> {
    repos
        .groups
        .finish_group_digest(tenant_id, group.id, week_key, now.epoch_millis())
        .await
        .inspect_err(|e| {
            error!(
                group_id = %group.id,
                week = %week_key,
                error = %e,
                "digest: failed to close the week; nothing is posted, and a later delivery sends it once the claim lapses"
            );
        })
}

/// The group's live members and the user rows its zone and language are read
/// from.
async fn load_audience(repos: &RepositoryRegistry, group: &CoachingGroup) -> AppResult<Audience> {
    let members = repos.groups.list_members(&group.id.to_string()).await?;
    let shown = member_reads::unheld(repos, members.clone()).await?;
    let mut ids: Vec<Uuid> = members.iter().map(|m| m.user_id).collect();
    ids.push(group.owner_id);
    ids.extend(group.coach_user_id);
    ids.sort_unstable();
    ids.dedup();
    let users = repos.users.get_global_many(&ids).await?;
    Ok(Audience {
        members,
        shown,
        users,
    })
}

/// Post the digest into the group's chat when its mode posts there and it has
/// a chat that takes a proactive message ([`digest_room`]). Whether any of it
/// arrived.
async fn post_digest_to_room<C>(
    sending: &Sending<'_, C>,
    group: &CoachingGroup,
    audience: &Audience,
    snapshots: &[MemberFitnessSnapshot],
    outcome: &mut DigestOutcome,
) -> bool
where
    C: ToolRuntime + GroupsCtx + MiddlewareCtx,
{
    let Some(room) = digest_room(group) else {
        return false;
    };
    if sending.poster.is_none() {
        return false;
    }
    // Each read of the post goes on the member's record first (carnet#1543).
    let repos = MiddlewareCtx::repos(sending.ctx.as_ref());
    let recorded = record_room_post(
        repos,
        group,
        &audience.members,
        CoachReadSurface::WeeklyDigest,
    );
    if let Err(e) = recorded.await {
        warn!(group_id = %group.id, error = %e, "digest: the chat copy's reads could not be recorded; it is not posted");
        outcome.errors += 1;
        return false;
    }
    let posted = post_to_room(sending, group, room, audience, snapshots, outcome).await;
    if posted {
        outcome.room_post = Some(room.channel);
    }
    posted
}

/// Post the chat copy of the digest into the group's chat, in the language
/// most members read. Whether any of it arrived; a chat that took none of it
/// counts as an error, so a room that refuses every week shows in the outcome.
async fn post_to_room<C>(
    sending: &Sending<'_, C>,
    group: &CoachingGroup,
    room: DigestRoom<'_>,
    audience: &Audience,
    snapshots: &[MemberFitnessSnapshot],
    outcome: &mut DigestOutcome,
) -> bool
where
    C: ToolRuntime + GroupsCtx + MiddlewareCtx,
{
    let Some(poster) = sending.poster else {
        return false;
    };
    let ctx = sending.ctx.as_ref();
    let params = room_digest_params(ctx.group_service(), group, &audience.members, snapshots);
    let locale = room_locale(
        MiddlewareCtx::repos(ctx),
        room.tenant_id,
        group,
        room.channel,
        audience,
    )
    .await;
    let empty = Map::new();
    // Distances stay metric here, unlike the managers' own copies: one
    // message is read by every member at once, and a room cannot print one
    // member's miles beside another's kilometres (carnet#835).
    let text = NotificationTextRenderer::new(GroupsCtx::messaging_strings_registry(ctx), &locale)
        .channel_text(
            NotificationEvent::GroupWeeklyDigest,
            params.as_object().unwrap_or(&empty),
        );

    let parts = poster
        .post(room.tenant_id, room.channel, room.chat_id, &text)
        .await;
    if parts == 0 {
        outcome.errors += 1;
        warn!(
            group_id = %group.id,
            channel = %room.channel,
            "digest: nothing reached the group's chat; its managers get the digest on their own channels"
        );
    } else {
        info!(group_id = %group.id, channel = %room.channel, parts, locale = %locale, "digest: posted into the group's chat");
    }
    parts > 0
}

/// The parameters of the digest one manager receives.
///
/// [`digest_params`] over the members whose training `manager` may see
/// ([`manager_covers`]): the group's human coach the members who share with
/// the coach and pass the coach-read gate, any other owner or admin their
/// peer sharing, and the manager themself is always in. The summary, the trend, the volume
/// lines, the highlights and the concerns are all computed over that set, so
/// no total gives away the week of a member left out (carnet#1166). It also
/// carries how many members that is and how many the group holds, which the
/// renderer turns into its scope line.
#[cfg(feature = "client-notifications")]
fn manager_digest_params(
    service: &GroupService,
    group: &CoachingGroup,
    members: &[GroupMember],
    snapshots: &[MemberFitnessSnapshot],
    manager: Uuid,
    coach_view: Option<&GroupView>,
) -> Value {
    let visible = manager_covers(group, members, manager, coach_view);
    covered_digest_params(
        service,
        group,
        members,
        snapshots,
        &visible,
        PARAM_VISIBLE_MEMBERS,
    )
}

/// [`digest_params`] over the snapshots of the `covered` members alone, with
/// how many that is under `count_param`, how many members the group holds,
/// and what Garmin contributed to their sessions when it did.
fn covered_digest_params(
    service: &GroupService,
    group: &CoachingGroup,
    members: &[GroupMember],
    snapshots: &[MemberFitnessSnapshot],
    covered: &HashSet<Uuid>,
    count_param: &str,
) -> Value {
    // The reducers take owned slices; this copy is made once per copy per week.
    let shown: Vec<MemberFitnessSnapshot> = snapshots
        .iter()
        .filter(|s| covered.contains(&s.user_id))
        .cloned()
        .collect();
    let stats = service.compute_aggregate_stats(&shown);
    let flags = GroupService::compute_health_flags(&shown);
    let mut params = digest_params(&group.name, &stats, &shown, &flags);
    if let Some(object) = params.as_object_mut() {
        object.insert(count_param.to_owned(), json!(shown.len()));
        object.insert(PARAM_ROSTER_MEMBERS.to_owned(), json!(members.len()));
        if let Some(garmin) = MemberFitnessSnapshot::group_garmin_contribution(&shown) {
            object.insert(PARAM_GARMIN_CONTRIBUTION.to_owned(), json!(garmin));
        }
    }
    params
}

/// The language a group's chat reads its digest in: each member votes with
/// the locale they read on that channel ([`member_locale`]), the most-read
/// one wins and the owner's wins a tie ([`plurality_locale`]).
async fn room_locale(
    repos: &RepositoryRegistry,
    tenant_id: TenantId,
    group: &CoachingGroup,
    channel: ChannelType,
    audience: &Audience,
) -> String {
    let messaging = repos.messaging.as_ref();
    let mut votes = Vec::with_capacity(audience.members.len());
    for member in &audience.members {
        let user = audience.users.get(&member.user_id);
        votes.push(member_locale(messaging, tenant_id, channel, member.user_id, user).await);
    }
    let owner_vote = audience
        .members
        .iter()
        .zip(&votes)
        .find(|(member, _)| member.user_id == group.owner_id);
    let owner = if let Some((_, locale)) = owner_vote {
        locale.clone()
    } else {
        let user = audience.users.get(&group.owner_id);
        member_locale(messaging, tenant_id, channel, group.owner_id, user).await
    };
    plurality_locale(votes.iter().map(String::as_str), &owner)
}

/// One person's language on the group's channel: their locale override for
/// that channel, else the locale on their profile, else the default — the
/// chain the messaging ingress resolves. The links are read under the tenant
/// serving the group's chat, which owns the channel and every link made
/// through it.
async fn member_locale(
    messaging: &dyn MessagingRepository,
    tenant_id: TenantId,
    channel: ChannelType,
    user_id: Uuid,
    user: Option<&User>,
) -> String {
    let channel = channel.to_string();
    let links = messaging
        .list_user_channel_links(tenant_id, &user_id.to_string())
        .await
        .unwrap_or_else(|e| {
            debug!(user_id = %user_id, error = %e, "digest: channel links unreadable; using the profile locale");
            Vec::new()
        });
    links
        .iter()
        .filter(|link| link.get("channel_type").and_then(Value::as_str) == Some(channel.as_str()))
        .find_map(|link| {
            link.get("locale")
                .and_then(Value::as_str)
                .filter(|locale| !locale.trim().is_empty())
                .map(str::to_owned)
        })
        .unwrap_or_else(|| user_locale(user))
}

/// How one week's digest reached the group before its managers are told.
#[cfg(feature = "client-notifications")]
struct DigestDelivery<'a> {
    /// Whether the chat copy reached the group's chat.
    posted_to_room: bool,
    /// The stamp of the member data the digest was computed from
    /// (carnet#769).
    derived_from: TransportPolicy,
    /// The coach's gated view, when the group's human coach is a manager.
    coach_view: Option<&'a GroupView>,
}

/// Notify every member who can manage the group (owner + admins) of the
/// digest over the members who share with them ([`manager_digest_params`]).
/// Best-effort per recipient.
///
/// When the digest reached the group's chat the notification stays in the
/// app, so a manager does not read it a second time on their own chat
/// channels; otherwise it fans out to those channels as any notification does.
#[cfg(feature = "client-notifications")]
async fn dispatch_to_managers<C>(
    sending: &Sending<'_, C>,
    tenant_id: TenantId,
    group: &CoachingGroup,
    audience: &Audience,
    snapshots: &[MemberFitnessSnapshot],
    delivery: DigestDelivery<'_>,
    outcome: &mut DigestOutcome,
) where
    C: ToolRuntime + GroupsCtx + MiddlewareCtx,
{
    let Some(service) = sending.notifications else {
        return;
    };

    let repos = MiddlewareCtx::repos(sending.ctx.as_ref());
    for member in audience
        .members
        .iter()
        .filter(|m| m.role.can_manage_members())
    {
        // A non-coach copy's reads go on each member's record first (carnet#1543).
        let recorded = record_peer_view(
            repos,
            group,
            &audience.members,
            member.user_id,
            CoachReadSurface::WeeklyDigest,
        )
        .await;
        if let Err(e) = recorded {
            warn!(group_id = %group.id, manager = %member.user_id, error = %e, "digest: a manager's copy could not be recorded on its members' records; it is not sent");
            outcome.errors += 1;
            continue;
        }
        outcome.dispatched += 1;
        let params = manager_digest_params(
            sending.ctx.group_service(),
            group,
            &audience.members,
            snapshots,
            member.user_id,
            delivery.coach_view,
        );
        let dispatch = EventDispatch {
            user_id: member.user_id,
            tenant_id: CommTenantId(tenant_id.into()),
            category: NotificationCategory::Coach,
            event: NotificationEvent::GroupWeeklyDigest,
            params,
            route: Value::Null,
            actions: None,
            bypass_frequency_cap: false,
            transport_policy: delivery.derived_from,
        };
        // P3: a weekly roll-up is ambient by construction — any persona floor
        // below "everything" prefers it in the in-app list over a push. The
        // manager's door for the group's room decides the rest (carnet#1860):
        // a copy the group's chat already received is never repeated in a
        // DM, and a manager on the chat's door is not pushed for it.
        let room = RoomDelivery {
            room: NotificationRoom::Group(group.id),
            topic: DoorTopic::Message,
            posted_in_chat: delivery.posted_to_room,
        };
        let dispatched = service
            .dispatch_event_in_room(&dispatch, PushTier::P3, room)
            .await;
        if let Err(e) = dispatched {
            warn!(
                group_id = %group.id,
                user_id = %member.user_id,
                error = %e,
                "digest: notification dispatch failed (best-effort)"
            );
            outcome.errors += 1;
        }
    }
}

/// The parameters of one group's [`NotificationEvent::GroupWeeklyDigest`].
///
/// Numbers stay numbers and states stay codes, so the renderer can phrase
/// them in each reader's language: the summary counts, the trend, the
/// members by weekly volume (at most [`MAX_DIGEST_MEMBER_LINES`], those whose
/// week is read), the members in fresh form, and one concern per health flag.
#[must_use]
pub fn digest_params(
    group_name: &str,
    stats: &GroupAggregateStats,
    snapshots: &[MemberFitnessSnapshot],
    flags: &[GroupHealthFlag],
) -> Value {
    let trend = match stats.weekly_trend {
        GroupTrend::Improving => "improving",
        GroupTrend::Stable => "stable",
        GroupTrend::Declining => "declining",
    };

    let members: Vec<Value> = GroupService::members_by_volume(snapshots)
        .into_iter()
        .take(MAX_DIGEST_MEMBER_LINES)
        .map(|(s, km)| {
            json!({
                "name": s.display_name,
                "km": km,
                "prev_km": s.previous_week_volume_km,
            })
        })
        .collect();

    let highlights: Vec<Value> = GroupService::fresh_members(snapshots)
        .map(|(s, form_pct)| json!({ "name": s.display_name, "form_pct": form_pct }))
        .collect();

    let concerns: Vec<Value> = flags
        .iter()
        .map(|flag| {
            let (code, value) = match flag.evidence {
                FlagEvidence::FormShare { form_pct, .. }
                    if flag.flag_type == MemberFlag::DeepFatigue =>
                {
                    (CONCERN_DEEP_FATIGUE, json!(form_pct))
                }
                FlagEvidence::FormShare { form_pct, .. } => (CONCERN_HEAVY_BLOCK, json!(form_pct)),
                FlagEvidence::OvertrainingRisk => (CONCERN_OVERTRAINING_RISK, Value::Null),
                FlagEvidence::InactiveDays { days } => (CONCERN_INACTIVE, json!(days)),
                FlagEvidence::VolumeBelowGroup { pct_below } => {
                    (CONCERN_VOLUME_DROP, json!(pct_below))
                }
            };
            json!({ "code": code, "name": flag.display_name, "value": value })
        })
        .collect();

    json!({
        "group_name": group_name,
        "active_members": stats.active_members,
        "total_members": stats.total_members,
        "avg_volume_km": stats.avg_weekly_volume_km,
        "trend": trend,
        "members": members,
        "highlights": highlights,
        "concerns": concerns,
    })
}

#[cfg(test)]
mod tests {
    use pierre_core::models::groups::{CoachConsents, GroupRespondMode, GroupRole};

    use super::*;

    fn member(group: &CoachingGroup, role: GroupRole, peer: bool, coach: bool) -> GroupMember {
        let now = Timestamp::now();
        GroupMember {
            id: Uuid::new_v4(),
            group_id: group.id,
            user_id: Uuid::new_v4(),
            tenant_id: group.tenant_id.clone(),
            role,
            peer_sharing_consent: peer,
            coach_sharing_consent: coach,
            coach_sharing_consent_at: None,
            coach_consents: CoachConsents::default(),
            consent_given_at: now,
            joined_at: now,
            left_at: None,
            display_name: None,
        }
    }

    /// An admin who is not the coach, an athlete sharing with their peers
    /// only, one sharing with the coach only, and one sharing with nobody.
    fn group_and_members() -> (CoachingGroup, Vec<GroupMember>) {
        let now = Timestamp::now();
        let group = CoachingGroup {
            id: Uuid::new_v4(),
            tenant_id: Uuid::new_v4().to_string(),
            name: "Les Rouleurs".to_owned(),
            description: None,
            agent_id: Uuid::new_v4().to_string(),
            owner_id: Uuid::new_v4(),
            coach_user_id: None,
            peer_data_sharing: true,
            respond_mode: GroupRespondMode::default(),
            digest_mode: GroupDigestMode::Managers,
            max_members: 20,
            is_active: true,
            channel_type: None,
            channel_chat_id: None,
            chat_connection: None,
            created_at: now,
            updated_at: now,
        };
        let members = vec![
            member(&group, GroupRole::Admin, false, false),
            member(&group, GroupRole::Member, true, false),
            member(&group, GroupRole::Member, false, true),
            member(&group, GroupRole::Member, false, false),
        ];
        (group, members)
    }

    fn ids(members: &[GroupMember], picks: &[usize]) -> Vec<Uuid> {
        picks.iter().map(|&i| members[i].user_id).collect()
    }

    #[test]
    fn a_member_no_copy_covers_is_never_read() {
        let (group, members) = group_and_members();
        assert_eq!(
            digest_subjects(&group, &members, &members, false, true, None),
            ids(&members, &[0, 1]),
            "the admin's copy: themself and the peer sharer"
        );
        assert_eq!(
            digest_subjects(&group, &members, &members, true, false, None),
            ids(&members, &[1]),
            "the chat copy: the peer sharer alone"
        );
        assert!(
            digest_subjects(&group, &members, &members, false, false, None).is_empty(),
            "no copy goes out, so nothing is read"
        );
    }

    #[test]
    fn a_manager_who_is_not_shown_still_has_the_others_read_for_their_copy() {
        let (group, members) = group_and_members();
        assert_eq!(
            digest_subjects(&group, &members, &members[1..], false, true, None),
            ids(&members, &[1]),
            "the held admin's copy: the peer sharer, never the admin's own week"
        );
    }

    #[test]
    fn the_coachs_copy_reads_the_members_its_gated_view_lets_through() {
        let (mut group, mut members) = group_and_members();
        members[0].coach_sharing_consent = true;
        group.coach_user_id = Some(members[0].user_id);
        let tenant = TenantId::from_uuid(Uuid::new_v4());
        let view = GroupView {
            readable: vec![(members[0].user_id, tenant), (members[2].user_id, tenant)],
            ..GroupView::default()
        };
        assert_eq!(
            digest_subjects(&group, &members, &members, false, true, Some(&view)),
            ids(&members, &[0, 2]),
            "the coach-admin, and the athlete sharing with the coach"
        );
        let refused = GroupView {
            readable: vec![(members[0].user_id, tenant)],
            refused: vec![members[2].user_id],
            ..GroupView::default()
        };
        assert_eq!(
            digest_subjects(&group, &members, &members, false, true, Some(&refused)),
            ids(&members, &[0]),
            "bug: a sharer the coach's gate refused is not read for the coach's copy"
        );
        assert!(
            digest_subjects(&group, &members, &members, false, true, None).is_empty(),
            "bug: with no gated view the coach's copy covers nobody, never the ungated rule"
        );
    }
}
