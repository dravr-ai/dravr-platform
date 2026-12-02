// ABOUTME: Notifies the athlete of an in-app reply they did not see, once a grace of two minutes has passed
// ABOUTME: A Cloud Tasks task named after the reply on the turns queue, or a local timer where turns run in-process

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The unseen-reply notification (carnet#1352).
//!
//! A reply lands on the athlete's screen when they are looking at the thread,
//! and both apps then advance the read marker past it: notifying them of it
//! is one more inbox row and push for every question they ask. So the check
//! waits [`unseen_reply_grace`] and notifies only while the reply is still
//! unread — the athlete left the thread, hid the tab or locked the phone
//! before it arrived, and has not come back since.
//!
//! The grace is two minutes, not seconds: a long turn tells the athlete they
//! may leave, and on dev (2026-12-02) every web reply notified was read 19 s
//! to 5 min after it landed, each by an athlete who switched tabs and came
//! back. A five-second grace sent each of those a chat message about a reply
//! already waiting on the screen they returned to.
//!
//! The wait cannot live in the process on Cloud Run: the request that
//! produced the reply has answered by then, and under `cpu_idle` nothing runs
//! on an instance with no request in flight. It is a Cloud Tasks task on the
//! queue turns use, scheduled for the end of the grace and delivered to
//! [`UNSEEN_REPLY_PATH`] with the same OIDC identity, named after the reply
//! so a reply is checked once. The delivery awaits the notification, so the
//! push leaves inside that request. Wherever turns run in-process (locally,
//! in tests), the process holds the wait as a timer on the in-flight tracker;
//! the Cloud Tasks runner never does, and checks at once when no task can be
//! created.

use std::sync::Arc;
use std::time::Duration;

use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::{NotificationRoom, TenantId};
use pierre_config::timeouts::ServerTimeouts;
use pierre_notifications::triggers::trigger_agent_message_in_room;
use serde::{Deserialize, Serialize};
use tokio::time;
use tracing::{info, warn};
use uuid::Uuid;

use crate::mcp::resources::ServerContext;
use crate::services::cloud_tasks::TaskCreated;
use crate::services::turn_runner::{schedule_after, CloudTasksRunner};

/// How long an in-app reply may sit unread before the athlete is told of it,
/// when `PIERRE_UNSEEN_REPLY_GRACE_SECS` names no other.
pub const DEFAULT_UNSEEN_REPLY_GRACE_SECS: u64 = 120;

/// How long an in-app reply may sit unread before the athlete is told of it,
/// on a server under `timeouts`.
///
/// Both apps advance the thread's read marker the moment a reply lands on a
/// thread the athlete is looking at, and again when they come back to it; a
/// reply still unread once this has passed was not seen, and is the one
/// worth telling them of.
#[must_use]
pub fn unseen_reply_grace(timeouts: &ServerTimeouts) -> Duration {
    Duration::from_secs(
        timeouts
            .unseen_reply_grace_secs
            .unwrap_or(DEFAULT_UNSEEN_REPLY_GRACE_SECS),
    )
}

/// The route the task is delivered to.
pub const UNSEEN_REPLY_PATH: &str = "/internal/chat/unseen-reply";

/// An agent's reply the athlete may not have seen: the task's body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnseenReply {
    /// The tenant the conversation lives under.
    pub tenant_id: String,
    /// The athlete the reply is for.
    pub user_id: Uuid,
    /// The thread the reply was posted in.
    pub conversation_id: String,
    /// The stored assistant row.
    pub message_id: String,
    /// The agent the reply spoke as.
    pub agent_name: String,
    /// The room the thread belongs to, as [`NotificationRoom::key`]: its door
    /// decides where the athlete is told (carnet#1860).
    pub room: String,
}

impl UnseenReply {
    /// The task's id: one per reply, so a reply is checked once however many
    /// times its queueing is retried. Message ids are UUIDs, whose letters,
    /// digits and dashes Cloud Tasks accepts.
    #[must_use]
    pub fn task_id(&self) -> String {
        format!("unseen-{}", self.message_id)
    }
}

/// What the check found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnseenReplyCheck {
    /// The athlete read the reply: nothing to tell them.
    Seen,
    /// The reply was unread, and the athlete was notified of it.
    Notified,
    /// No notification service runs in this deployment.
    NoService,
}

impl UnseenReplyCheck {
    /// The word the delivery answers with.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Seen => "seen",
            Self::Notified => "notified",
            Self::NoService => "no_service",
        }
    }
}

/// Queue the check for `reply`, due once [`unseen_reply_grace`] has passed.
///
/// On the Cloud Tasks runner the task is created before this returns, inside
/// the request that produced the reply; the runner never holds the grace as
/// a timer, since a timer would run on an instance with no request in flight,
/// which is the loss this exists to end. When the task cannot be created —
/// the queue refuses it, or this build mounts no route to deliver it to — the
/// check runs once, at once, still inside the request, and says so: the
/// athlete may then be told of a reply they are reading, which costs less
/// than never being told of one they missed.
pub async fn queue_unseen_reply(resources: &Arc<ServerContext>, reply: UnseenReply) {
    let Some(runner) = resources.common.turn_runner.cloud_tasks() else {
        hold_in_process(resources, reply);
        return;
    };
    let grace = unseen_reply_grace(&resources.common.config.timeouts);
    if !queue_task(runner, &reply, grace).await {
        check_at_once(resources, &reply).await;
    }
}

/// Create the check's task; `false`, having said why, when none was created.
async fn queue_task(runner: &CloudTasksRunner, reply: &UnseenReply, grace: Duration) -> bool {
    // The delivery route is mounted by the messaging router alone.
    if !cfg!(feature = "client-messaging") {
        warn!("no unseen-reply route in this build; checking the reply at once");
        return false;
    }
    let Some(body) = task_body(reply) else {
        return false;
    };
    let task_id = reply.task_id();
    let created = runner
        .enqueue_internal(
            &task_id,
            UNSEEN_REPLY_PATH,
            body,
            schedule_after(grace),
        )
        .await;
    task_created(&task_id, created)
}

/// The task's body, or `None`, said in the log, when it does not serialize.
fn task_body(reply: &UnseenReply) -> Option<serde_json::Value> {
    serde_json::to_value(reply)
        .inspect_err(|e| {
            warn!(error = %e, "unseen-reply check did not serialize; checking the reply at once");
        })
        .ok()
}

/// Whether the queue holds the check's task, said in the log either way.
fn task_created(task_id: &str, created: AppResult<TaskCreated>) -> bool {
    match created {
        Ok(TaskCreated::Created) => {
            info!(task = %task_id, "unseen-reply check queued");
            true
        }
        Ok(TaskCreated::AlreadyQueued) => true,
        Err(e) => {
            warn!(
                task = %task_id,
                error = %e,
                "Cloud Tasks refused the unseen-reply check; checking the reply at once"
            );
            false
        }
    }
}

/// The check run without its grace, where no task can hold it.
async fn check_at_once(resources: &ServerContext, reply: &UnseenReply) {
    if let Err(e) = check_and_notify(resources, reply).await {
        warn!(error = %e, "unseen-reply check could not run");
    }
}

/// Where turns run in-process (locally, in tests), wait out the grace on the
/// in-flight tracker. Only [`crate::services::turn_runner::TurnRunner::InProcess`]
/// reaches this. A drain that gives up on the wait runs the check at once
/// instead of dropping it.
fn hold_in_process(resources: &Arc<ServerContext>, reply: UnseenReply) {
    let turns = Arc::clone(&resources.common.turns);
    let drain = turns.drain_token();
    let grace = unseen_reply_grace(&resources.common.config.timeouts);
    let resources = Arc::clone(resources);
    turns.spawn(async move {
        tokio::select! {
            () = time::sleep(grace) => {}
            () = drain.cancelled() => {}
        }
        check_at_once(&resources, &reply).await;
    });
}

/// Notify the athlete of `reply` unless they have read it.
///
/// A read marker that cannot be read counts as unread: a missed reply costs
/// the athlete more than one extra notification. The notification is awaited,
/// so it has left by the time this returns.
///
/// # Errors
///
/// Returns an error when the body names a tenant or room that cannot be
/// parsed.
pub async fn check_and_notify(
    resources: &ServerContext,
    reply: &UnseenReply,
) -> AppResult<UnseenReplyCheck> {
    let tenant_id = TenantId::parse_str(&reply.tenant_id)
        .map_err(|_| AppError::invalid_input("tenant_id is not a tenant id"))?;
    let room = NotificationRoom::from_key(&reply.room)
        .ok_or_else(|| AppError::invalid_input("room is not a notification room"))?;
    let Some(service) = resources.common.notification_service.as_ref() else {
        return Ok(UnseenReplyCheck::NoService);
    };
    let seen = resources
        .common
        .repos
        .chat
        .has_read_message(
            &reply.conversation_id,
            &reply.user_id.to_string(),
            tenant_id,
            &reply.message_id,
        )
        .await;
    match seen {
        Ok(true) => return Ok(UnseenReplyCheck::Seen),
        Ok(false) => {}
        Err(e) => warn!(
            conversation_id = %reply.conversation_id,
            error = %e,
            "could not read the read marker; notifying of the reply"
        ),
    }
    trigger_agent_message_in_room(
        service,
        reply.user_id,
        pierre_notifications::TenantId(tenant_id.as_uuid()),
        &reply.conversation_id,
        &reply.agent_name,
        room,
    )
    .await;
    Ok(UnseenReplyCheck::Notified)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reply(room: NotificationRoom) -> UnseenReply {
        UnseenReply {
            tenant_id: TenantId::generate().to_string(),
            user_id: Uuid::new_v4(),
            conversation_id: "conv-1".to_owned(),
            message_id: "5f1c2a9e-0b7d-4c1e-9a3f-2d6e8b4c7a10".to_owned(),
            agent_name: "Coach".to_owned(),
            room: room.key(),
        }
    }

    #[test]
    fn a_reply_is_checked_under_one_stable_task_named_after_it() {
        let personal = reply(NotificationRoom::Personal);
        assert_eq!(
            personal.task_id(),
            "unseen-5f1c2a9e-0b7d-4c1e-9a3f-2d6e8b4c7a10",
            "bug: the task is not named after the reply, so a retried queueing checks it twice"
        );
        assert_eq!(
            personal.task_id(),
            reply(NotificationRoom::Group(Uuid::new_v4())).task_id(),
            "bug: the task name depends on the room, so one reply could be checked twice"
        );
    }

    #[test]
    fn the_body_carries_the_room_its_door_is_read_for() -> Result<(), serde_json::Error> {
        let group = NotificationRoom::Group(Uuid::new_v4());
        for room in [NotificationRoom::Personal, group] {
            let sent = reply(room);
            let received: UnseenReply = serde_json::from_value(serde_json::to_value(&sent)?)?;
            assert_eq!(received, sent, "bug: the body does not round-trip");
            assert_eq!(
                NotificationRoom::from_key(&received.room),
                Some(room),
                "bug: the delivery reads another room than the reply was posted in"
            );
        }
        Ok(())
    }
}
