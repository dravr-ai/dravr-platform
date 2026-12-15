// ABOUTME: The one place that decides a person's notification door for a room, and records what decides it
// ABOUTME: Reads the chosen door, whether the room's chat reaches them, and their activity there; the dispatch gate rides on it

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Notification doors (carnet#1860): where one person is told about one room.
//!
//! [`DoorResolver`] gathers the facts the rule reads
//! ([`pierre_core::models::DoorFacts`]) and is the only writer of the doors:
//!
//! - **Whose row.** A person's personal room is keyed by the tenant the
//!   caller names for them (their own), a group's room by the group's tenant,
//!   so every member's row for one room is read with one tenant-keyed query.
//! - **Whether the chat reaches them.** The personal room: they link at least
//!   one chat app identity. A group's room: the group is connected to a chat
//!   (carnet#1683) and they link an identity on that chat's app.
//! - **What was observed.** Ingress records a message or a button tap from
//!   them on the chat ([`DoorResolver::record_chat_activity`]), and an answer
//!   to the day's check-in there
//!   ([`DoorResolver::record_check_in_answered_on_chat`]).
//!
//! Its [`DoorGate`] implementation is what every dispatch through
//! `pierre_notifications::NotificationService` consults, so a trigger that
//! names its room — the check-in, the coach digest, the athlete notices that
//! follow (carnet#1856, carnet#1858) — reaches the person's door without
//! deciding it itself. An account refused for the Terms it owes is not told
//! in its linked chats (carnet#1081), and its phone is not pushed either
//! (`SessionFamilies::account_open`); the row the app lists is still stored,
//! so it is there once the Terms are accepted. When the native app registers
//! its devices (carnet#1857), the app door is those devices: nothing here
//! changes.

use std::fmt;
#[cfg(not(feature = "client-messaging"))]
use std::future::{self, Ready};
use std::str::FromStr;
use std::sync::Arc;

use async_trait::async_trait;
use dravr_tronc::dates::{Timestamp, Zone};
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::groups::CoachingGroup;
use pierre_core::models::messaging::ChannelType;
use pierre_core::models::{
    DoorFacts, DoorReach, DoorTopic, NotificationDoor, NotificationRoom, TenantId,
};
use pierre_database::RepositoryRegistry;
use pierre_notifications::{DoorGate, TenantId as CommTenantId};
use tracing::{debug, warn};
use uuid::Uuid;

use crate::athlete_clock;
use crate::legal_acceptance::send_held;
#[cfg(feature = "client-messaging")]
use crate::messaging_broadcast;

/// The chat app a room is read on beside the app, as far as one person is
/// concerned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoomChat {
    /// The room has no chat: a group connected to none.
    None,
    /// The room's chat is on `channel`, and the person links no identity
    /// there, so it does not reach them.
    Unreached(ChannelType),
    /// The room's chat reaches the person on `channel`. For the personal
    /// room this is the first chat app they link.
    Reached(ChannelType),
}

impl RoomChat {
    /// Whether the chat reaches the person.
    #[must_use]
    pub const fn reaches(self) -> bool {
        matches!(self, Self::Reached(_))
    }

    /// The room's chat app, reached or not.
    #[must_use]
    pub const fn channel(self) -> Option<ChannelType> {
        match self {
            Self::None => None,
            Self::Unreached(channel) | Self::Reached(channel) => Some(channel),
        }
    }
}

/// One person's door for one room, decided now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResolvedDoor {
    /// The door they chose; `None` while they never chose.
    pub chosen: Option<NotificationDoor>,
    /// The door in force.
    pub door: NotificationDoor,
    /// The room's chat app, and whether it reaches them.
    pub chat: RoomChat,
    /// Until when the app stays quiet because they are active on the chat.
    pub app_quiet_until: Option<Timestamp>,
    /// Where a message in the room reaches them now.
    pub reach: DoorReach,
}

/// Decides and records notification doors. Built once at startup over the
/// assembled repositories.
pub struct DoorResolver {
    /// Doors, chat links, groups and users.
    repos: Arc<RepositoryRegistry>,
}

impl fmt::Debug for DoorResolver {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DoorResolver").finish_non_exhaustive()
    }
}

impl DoorResolver {
    /// Build the resolver over the assembled repositories.
    #[must_use]
    pub const fn new(repos: Arc<RepositoryRegistry>) -> Self {
        Self { repos }
    }

    /// The active group a room names, read without a tenant filter: groups
    /// are cross-tenant, and the caller decided the person belongs to it.
    async fn group(&self, group_id: Uuid, any_tenant: TenantId) -> AppResult<CoachingGroup> {
        self.repos
            .groups
            .get_group(&group_id.to_string(), any_tenant)
            .await?
            .filter(|group| group.is_active)
            .ok_or_else(|| AppError::not_found("Group not found"))
    }

    /// The tenant `room`'s door rows live under: `person_tenant` for the
    /// personal room, the group's own for a group's room.
    ///
    /// # Errors
    ///
    /// When the group cannot be read or carries no valid tenant.
    pub async fn room_tenant(
        &self,
        room: NotificationRoom,
        person_tenant: TenantId,
    ) -> AppResult<TenantId> {
        match room {
            NotificationRoom::Personal => Ok(person_tenant),
            NotificationRoom::Group(group_id) => {
                self.group(group_id, person_tenant).await?.owning_tenant()
            }
        }
    }

    /// The room's chat app, and whether it reaches `user_id`.
    ///
    /// # Errors
    ///
    /// When the room's group cannot be read.
    pub async fn room_chat(
        &self,
        user_id: Uuid,
        person_tenant: TenantId,
        room: NotificationRoom,
    ) -> AppResult<RoomChat> {
        let linked = linked_channels(&self.repos, user_id).await;
        match room {
            NotificationRoom::Personal => Ok(linked
                .first()
                .map_or(RoomChat::None, |channel| RoomChat::Reached(*channel))),
            NotificationRoom::Group(group_id) => {
                let group = self.group(group_id, person_tenant).await?;
                Ok(group_chat_for(&group, |channel| linked.contains(&channel)))
            }
        }
    }

    /// `user_id`'s door for `room` at `now`, with everything it was decided
    /// from. `person_tenant` is the tenant the person acts in.
    ///
    /// # Errors
    ///
    /// When the room's group or the door row cannot be read.
    pub async fn resolve(
        &self,
        user_id: Uuid,
        person_tenant: TenantId,
        room: NotificationRoom,
        now: Timestamp,
    ) -> AppResult<ResolvedDoor> {
        let (facts, chat) = self.facts(user_id, person_tenant, room).await?;
        let zone = athlete_clock::athlete_zone(&self.repos, user_id).await;
        Ok(resolved(facts, chat, now, &zone))
    }

    /// The facts the door rule reads for `user_id` in `room`, and the room's
    /// chat as it concerns them.
    async fn facts(
        &self,
        user_id: Uuid,
        person_tenant: TenantId,
        room: NotificationRoom,
    ) -> AppResult<(DoorFacts, RoomChat)> {
        let tenant = self.room_tenant(room, person_tenant).await?;
        let chat = self.room_chat(user_id, person_tenant, room).await?;
        let record = self
            .repos
            .notification_doors
            .door(tenant, user_id, room)
            .await?;
        Ok((DoorFacts::of(record.as_ref(), chat.reaches()), chat))
    }

    /// Where a notification about `topic` in `room` reaches `user_id` at
    /// `now`.
    ///
    /// # Errors
    ///
    /// When the room's group or the door row cannot be read.
    pub async fn reach_at(
        &self,
        user_id: Uuid,
        person_tenant: TenantId,
        room: NotificationRoom,
        topic: DoorTopic,
        now: Timestamp,
    ) -> AppResult<DoorReach> {
        let (facts, _) = self.facts(user_id, person_tenant, room).await?;
        let zone = athlete_clock::athlete_zone(&self.repos, user_id).await;
        Ok(facts.reach(topic, now, &zone))
    }

    /// When `user_id` answered the check-in on their personal room's chat
    /// app on their day of `now`, and on which app; `None` when they did
    /// not. The app reads it so an answer given on the chat is not asked
    /// again there.
    ///
    /// # Errors
    ///
    /// When the door row cannot be read.
    pub async fn check_in_answered_on_chat(
        &self,
        user_id: Uuid,
        person_tenant: TenantId,
        now: Timestamp,
    ) -> AppResult<Option<(ChannelType, Timestamp)>> {
        let room = NotificationRoom::Personal;
        let (facts, chat) = self.facts(user_id, person_tenant, room).await?;
        let zone = athlete_clock::athlete_zone(&self.repos, user_id).await;
        if !facts.check_in_answered_on_chat(now, &zone) {
            return Ok(None);
        }
        Ok(chat.channel().zip(facts.chat_check_in_answered_at))
    }

    /// Every member's door for `group`'s room at `now`, in `members`' order.
    ///
    /// # Errors
    ///
    /// When the group carries no valid tenant or the doors cannot be read.
    pub async fn room_doors(
        &self,
        group: &CoachingGroup,
        members: &[Uuid],
        now: Timestamp,
    ) -> AppResult<Vec<(Uuid, ResolvedDoor)>> {
        let room = NotificationRoom::Group(group.id);
        let records = self
            .repos
            .notification_doors
            .room_doors(group.owning_tenant()?, room)
            .await?;
        let mut doors = Vec::with_capacity(members.len());
        for user_id in members {
            let linked = linked_channels(&self.repos, *user_id).await;
            let chat = group_chat_for(group, |channel| linked.contains(&channel));
            let record = records.iter().find(|record| record.user_id == *user_id);
            let zone = athlete_clock::athlete_zone(&self.repos, *user_id).await;
            let facts = DoorFacts::of(record, chat.reaches());
            doors.push((*user_id, resolved(facts, chat, now, &zone)));
        }
        Ok(doors)
    }

    /// Store `door` as `user_id`'s choice for `room`, refusing a door that
    /// names a chat which does not reach them: such a door would be the app
    /// in force, and say otherwise.
    ///
    /// # Errors
    ///
    /// [`AppError::invalid_input`] for a chat door the room's chat does not
    /// serve for them; a database error when the row cannot be written.
    pub async fn choose(
        &self,
        user_id: Uuid,
        person_tenant: TenantId,
        room: NotificationRoom,
        door: NotificationDoor,
        now: Timestamp,
    ) -> AppResult<ResolvedDoor> {
        if door.includes_chat()
            && !self
                .room_chat(user_id, person_tenant, room)
                .await?
                .reaches()
        {
            return Err(AppError::invalid_input(
                "This room has no chat app that reaches you, so its notifications can only come through the app.",
            ));
        }
        let tenant = self.room_tenant(room, person_tenant).await?;
        self.repos
            .notification_doors
            .set_door(tenant, user_id, room, door, now)
            .await?;
        self.resolve(user_id, person_tenant, room, now).await
    }

    /// Record a message or a button tap from `user_id` on `room`'s chat app
    /// at `at`. Best-effort: a failure is logged, never raised, because the
    /// message itself is already being served.
    pub async fn record_chat_activity(
        &self,
        user_id: Uuid,
        person_tenant: TenantId,
        room: NotificationRoom,
        at: Timestamp,
    ) {
        let recorded = match self.room_tenant(room, person_tenant).await {
            Ok(tenant) => {
                self.repos
                    .notification_doors
                    .record_chat_activity(tenant, user_id, room, at)
                    .await
            }
            Err(e) => Err(e),
        };
        if let Err(e) = recorded {
            warn!(user_id = %user_id, room = %room.key(), error = %e, "notification door: chat activity not recorded; the app is not quieted for it");
        }
    }

    /// Record that `user_id` answered the day's check-in on `room`'s chat app
    /// at `at`. Best-effort, like [`Self::record_chat_activity`].
    pub async fn record_check_in_answered_on_chat(
        &self,
        user_id: Uuid,
        person_tenant: TenantId,
        room: NotificationRoom,
        at: Timestamp,
    ) {
        let recorded = match self.room_tenant(room, person_tenant).await {
            Ok(tenant) => {
                self.repos
                    .notification_doors
                    .record_check_in_answered_on_chat(tenant, user_id, room, at)
                    .await
            }
            Err(e) => Err(e),
        };
        if let Err(e) = recorded {
            warn!(user_id = %user_id, room = %room.key(), error = %e, "notification door: a check-in answered on the chat was not recorded");
        }
    }
}

#[async_trait]
impl DoorGate for DoorResolver {
    /// An unreadable door answers both doors: a notification is never lost to
    /// a failed read, at worst it is heard twice.
    ///
    /// An account refused for the Terms it owes (carnet#1081) is not told in
    /// its linked chats: the chat door is shut. Its phone is not pushed
    /// either, by the push's own account check, so the app door stays what
    /// the door decides. An unreadable acceptance shuts nothing
    /// ([`send_held`] fails open).
    async fn reach(
        &self,
        user_id: Uuid,
        tenant_id: CommTenantId,
        room: NotificationRoom,
        topic: DoorTopic,
    ) -> DoorReach {
        let tenant = TenantId::from_uuid(tenant_id.as_uuid());
        let reach = match self
            .reach_at(user_id, tenant, room, topic, Timestamp::now())
            .await
        {
            Ok(reach) => reach,
            Err(e) => {
                warn!(user_id = %user_id, room = %room.key(), error = %e, "notification door unreadable; the notification goes through every door");
                DoorReach {
                    app: true,
                    chat: true,
                }
            }
        };
        if reach.chat && send_held(&self.repos, user_id).await {
            debug!(user_id = %user_id, room = %room.key(), "notification door: the account owes the Terms; its chats are not told");
            return DoorReach {
                app: reach.app,
                chat: false,
            };
        }
        reach
    }
}

/// The chat apps `user_id` links an identity on, in link order: every chat
/// a notification can reach them on.
#[cfg(feature = "client-messaging")]
async fn linked_channels(repos: &RepositoryRegistry, user_id: Uuid) -> Vec<ChannelType> {
    messaging_broadcast::resolve_linked_targets(repos.messaging.as_ref(), user_id)
        .await
        .into_iter()
        .map(|target| target.channel_type)
        .collect()
}

/// Without messaging compiled in, no chat app reaches anyone: every door is
/// the app.
#[cfg(not(feature = "client-messaging"))]
fn linked_channels(_repos: &RepositoryRegistry, _user_id: Uuid) -> Ready<Vec<ChannelType>> {
    future::ready(Vec::new())
}

/// `group`'s chat as it concerns a person, `links` telling whether they link
/// an identity on a channel.
fn group_chat_for(group: &CoachingGroup, links: impl Fn(ChannelType) -> bool) -> RoomChat {
    let channel = group
        .channel_chat_id
        .as_ref()
        .and(group.channel_type.as_deref())
        .and_then(|raw| ChannelType::from_str(raw).ok());
    match channel {
        None => RoomChat::None,
        Some(channel) if links(channel) => RoomChat::Reached(channel),
        Some(channel) => RoomChat::Unreached(channel),
    }
}

/// The door `facts` decide at `now` on the person's clock `zone`.
fn resolved(facts: DoorFacts, chat: RoomChat, now: Timestamp, zone: &Zone) -> ResolvedDoor {
    ResolvedDoor {
        chosen: facts.chosen,
        door: facts.door(),
        chat,
        app_quiet_until: facts.app_quiet_until(now),
        reach: facts.reach(DoorTopic::Message, now, zone),
    }
}
