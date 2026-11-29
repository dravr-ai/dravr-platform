// ABOUTME: REST for notification doors (carnet#1860): each person's door per room, and the room's sheet of who is on which
// ABOUTME: GET/PUT the caller's door for their own room and for a group's room; GET every member's door in a group's room
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Notification doors: « Ici / Telegram / Les deux » per person and room.
//!
//! - `GET /api/notifications/door` — the caller's door for their own room.
//! - `PUT /api/notifications/door` `{ "door": "app" | "chat" | "both" }`.
//! - `GET /api/groups/{group_id}/notification-door` — the caller's door for
//!   the group's room.
//! - `PUT /api/groups/{group_id}/notification-door` — choose it.
//! - `GET /api/groups/{group_id}/notification-doors` — the room's info sheet:
//!   every live member's door, and where each reads the room (the app, and
//!   the connected chat when it reaches them). Any member, and the coach.
//!
//! A door naming a chat that does not reach the caller is refused: the door
//! in force would be the app, and the stored choice would say otherwise.
//! With the messaging routes because the answer needs the chat side: the
//! chat links that say whether the room's chat reaches someone.

#[cfg(not(feature = "client-notifications"))]
use std::future::{self, Ready};
use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use axum::Json;
use dravr_tronc::dates::Timestamp;
use pierre_core::errors::AppError;
use pierre_core::models::groups::CoachingGroup;
use pierre_core::models::{NotificationDoor, NotificationRoom, TenantId};
use pierre_middleware::extract_auth_from_headers;
use pierre_services::notification_door::{DoorResolver, ResolvedDoor, RoomChat};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::group_connect::readable_group;
use super::linking::resolve_tenant_id;
use crate::mcp::resources::ServerContext;

/// Where one surface reads a room: Dravr's app, or the room's chat app.
const SURFACE_APP: &str = "app";

/// `PUT` body.
#[derive(Debug, Deserialize)]
pub(crate) struct ChooseDoorBody {
    /// `app`, `chat` or `both`.
    door: String,
}

/// The caller's own door for one room.
#[derive(Debug, Serialize)]
pub(crate) struct MyDoorResponse {
    /// `personal`, or the group's id.
    room: String,
    /// The door in force: `app`, `chat` or `both`.
    door: &'static str,
    /// The door the caller chose; `null` while they never chose (the default
    /// is in force).
    chosen: Option<&'static str>,
    /// The doors the caller may choose here: `app` alone when no chat reaches
    /// them, all three otherwise.
    choices: Vec<&'static str>,
    /// The room's chat app (`telegram`); `null` when the room has none.
    chat_channel: Option<String>,
    /// Whether the room's chat app reaches the caller.
    chat_reachable: bool,
    /// Until when the app stays quiet because the caller is active on the
    /// chat (door `both`), RFC 3339; `null` when it is not quiet.
    app_quiet_until: Option<String>,
    /// Where a message in the room reaches the caller right now.
    reach: ReachResponse,
    /// The app's devices that receive the caller's pushes, by platform
    /// (`ios`, `android`); empty when the app door can only fill the
    /// notification list.
    app_devices: Vec<String>,
}

/// Where a message reaches a person right now.
#[derive(Debug, Serialize)]
pub(crate) struct ReachResponse {
    /// Their phone is pushed.
    push: bool,
    /// They are told on the chat app.
    chat: bool,
}

/// One member's line on the room's info sheet.
#[derive(Debug, Serialize)]
pub(crate) struct MemberDoorResponse {
    user_id: String,
    /// The member's display name, else their email.
    display_name: Option<String>,
    /// `owner`, `admin`, `member`, or `coach` for the group's coach.
    role: String,
    /// The member's door in force.
    door: &'static str,
    /// Where the member reads the room: always the app, and the chat app when
    /// the room's chat reaches them. What the chat shows is only what every
    /// member may read (carnet#1683).
    reads_on: Vec<String>,
}

/// The room's info sheet.
#[derive(Debug, Serialize)]
pub(crate) struct RoomDoorsResponse {
    group_id: String,
    /// The room's chat app (`telegram`); `null` when the room is connected to
    /// none.
    chat_channel: Option<String>,
    /// The caller's own door.
    me: MyDoorResponse,
    /// Every live member, and the coach, with their door.
    members: Vec<MemberDoorResponse>,
}

/// The caller's door, shaped for the response.
async fn my_door(
    resources: &ServerContext,
    user_id: Uuid,
    tenant: TenantId,
    room: NotificationRoom,
    resolved: ResolvedDoor,
) -> MyDoorResponse {
    let choices = if resolved.chat.reaches() {
        NotificationDoor::ALL
            .into_iter()
            .map(NotificationDoor::as_str)
            .collect()
    } else {
        vec![NotificationDoor::App.as_str()]
    };
    MyDoorResponse {
        room: room.key(),
        door: resolved.door.as_str(),
        chosen: resolved.chosen.map(NotificationDoor::as_str),
        choices,
        chat_channel: resolved.chat.channel().as_ref().map(ToString::to_string),
        chat_reachable: resolved.chat.reaches(),
        app_quiet_until: resolved.app_quiet_until.map(Timestamp::to_rfc3339),
        reach: ReachResponse {
            push: resolved.reach.app,
            chat: resolved.reach.chat,
        },
        app_devices: app_devices(resources, user_id, tenant).await,
    }
}

/// The platforms of the app's devices that receive `user_id`'s pushes: the
/// active devices Dravr's own app registered.
#[cfg(feature = "client-notifications")]
async fn app_devices(resources: &ServerContext, user_id: Uuid, tenant: TenantId) -> Vec<String> {
    let Some(service) = resources.common.notification_service.as_ref() else {
        return Vec::new();
    };
    match service
        .get_device_tokens(user_id, pierre_notifications::TenantId(tenant.as_uuid()))
        .await
    {
        Ok(tokens) => tokens
            .into_iter()
            .filter(|token| token.active && token.registrar.is_first_party())
            .map(|token| token.platform.to_string())
            .collect(),
        Err(e) => {
            tracing::warn!(error = %e, "notification door: the caller's devices are unreadable");
            Vec::new()
        }
    }
}

/// Without notifications compiled in, no device receives a push.
#[cfg(not(feature = "client-notifications"))]
fn app_devices(
    _resources: &ServerContext,
    _user_id: Uuid,
    _tenant: TenantId,
) -> Ready<Vec<String>> {
    future::ready(Vec::new())
}

/// Parse a `PUT` body's door.
fn chosen_door(body: &ChooseDoorBody) -> Result<NotificationDoor, AppError> {
    NotificationDoor::parse(&body.door).ok_or_else(|| {
        AppError::invalid_input(format!(
            "Unknown door `{}`: expected app, chat or both",
            body.door
        ))
    })
}

/// The resolver over the server's repositories.
fn resolver(resources: &ServerContext) -> DoorResolver {
    DoorResolver::new(Arc::clone(&resources.common.repos))
}

/// `GET /api/notifications/door`
pub(crate) async fn get_personal_door(
    State(resources): State<Arc<ServerContext>>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let auth = extract_auth_from_headers(&headers, &resources).await?;
    let tenant = resolve_tenant_id(&auth, &resources).await?;
    let room = NotificationRoom::Personal;
    let resolved = resolver(&resources)
        .resolve(auth.user_id, tenant, room, Timestamp::now())
        .await?;
    Ok(Json(my_door(&resources, auth.user_id, tenant, room, resolved).await).into_response())
}

/// `PUT /api/notifications/door`
pub(crate) async fn put_personal_door(
    State(resources): State<Arc<ServerContext>>,
    headers: HeaderMap,
    Json(body): Json<ChooseDoorBody>,
) -> Result<Response, AppError> {
    let auth = extract_auth_from_headers(&headers, &resources).await?;
    let tenant = resolve_tenant_id(&auth, &resources).await?;
    let door = chosen_door(&body)?;
    let room = NotificationRoom::Personal;
    let resolved = resolver(&resources)
        .choose(auth.user_id, tenant, room, door, Timestamp::now())
        .await?;
    Ok(Json(my_door(&resources, auth.user_id, tenant, room, resolved).await).into_response())
}

/// `GET /api/groups/{group_id}/notification-door`
pub(crate) async fn get_group_door(
    State(resources): State<Arc<ServerContext>>,
    Path(group_id): Path<String>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let auth = extract_auth_from_headers(&headers, &resources).await?;
    let group = readable_group(&resources, &auth, &group_id).await?;
    let tenant = resolve_tenant_id(&auth, &resources).await?;
    let room = NotificationRoom::Group(group.id);
    let resolved = resolver(&resources)
        .resolve(auth.user_id, tenant, room, Timestamp::now())
        .await?;
    Ok(Json(my_door(&resources, auth.user_id, tenant, room, resolved).await).into_response())
}

/// `PUT /api/groups/{group_id}/notification-door`
pub(crate) async fn put_group_door(
    State(resources): State<Arc<ServerContext>>,
    Path(group_id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<ChooseDoorBody>,
) -> Result<Response, AppError> {
    let auth = extract_auth_from_headers(&headers, &resources).await?;
    let group = readable_group(&resources, &auth, &group_id).await?;
    let tenant = resolve_tenant_id(&auth, &resources).await?;
    let door = chosen_door(&body)?;
    let room = NotificationRoom::Group(group.id);
    let resolved = resolver(&resources)
        .choose(auth.user_id, tenant, room, door, Timestamp::now())
        .await?;
    Ok(Json(my_door(&resources, auth.user_id, tenant, room, resolved).await).into_response())
}

/// `GET /api/groups/{group_id}/notification-doors`
pub(crate) async fn get_room_doors(
    State(resources): State<Arc<ServerContext>>,
    Path(group_id): Path<String>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let auth = extract_auth_from_headers(&headers, &resources).await?;
    let group = readable_group(&resources, &auth, &group_id).await?;
    let tenant = resolve_tenant_id(&auth, &resources).await?;
    let now = Timestamp::now();
    let doors = resolver(&resources);
    let people = room_people(&resources, &group).await?;
    let ids: Vec<Uuid> = people.iter().map(|person| person.user_id).collect();
    let resolved = doors.room_doors(&group, &ids, now).await?;
    let members = people
        .into_iter()
        .zip(resolved)
        .map(|(person, (_, door))| MemberDoorResponse {
            user_id: person.user_id.to_string(),
            display_name: person.display_name,
            role: person.role,
            door: door.door.as_str(),
            reads_on: reads_on(door.chat),
        })
        .collect();
    let room = NotificationRoom::Group(group.id);
    let mine = doors.resolve(auth.user_id, tenant, room, now).await?;
    Ok(Json(RoomDoorsResponse {
        group_id: group.id.to_string(),
        chat_channel: group.channel_type.clone(),
        me: my_door(&resources, auth.user_id, tenant, room, mine).await,
        members,
    })
    .into_response())
}

/// Where a person reads the room: the app, and the chat when it reaches them.
fn reads_on(chat: RoomChat) -> Vec<String> {
    let mut surfaces = vec![SURFACE_APP.to_owned()];
    if let RoomChat::Reached(channel) = chat {
        surfaces.push(channel.to_string());
    }
    surfaces
}

/// One person the room's sheet lists.
struct RoomPerson {
    user_id: Uuid,
    display_name: Option<String>,
    role: String,
}

/// The room's people: every live member, then the group's coach when they
/// hold no membership row.
async fn room_people(
    resources: &ServerContext,
    group: &CoachingGroup,
) -> Result<Vec<RoomPerson>, AppError> {
    let members = resources
        .common
        .repos
        .groups
        .list_members(&group.id.to_string())
        .await?;
    let mut people: Vec<RoomPerson> = members
        .into_iter()
        .filter(|member| member.left_at.is_none())
        .map(|member| RoomPerson {
            role: if group.coach_user_id == Some(member.user_id) {
                "coach".to_owned()
            } else {
                member.role.as_str().to_owned()
            },
            user_id: member.user_id,
            display_name: member.display_name,
        })
        .collect();
    if let Some(coach) = group.coach_user_id {
        if !people.iter().any(|person| person.user_id == coach) {
            let display_name = resources
                .common
                .repos
                .users
                .get_global(coach)
                .await?
                .map(|user| user.display_name.unwrap_or(user.email));
            people.push(RoomPerson {
                user_id: coach,
                display_name,
                role: "coach".to_owned(),
            });
        }
    }
    Ok(people)
}
