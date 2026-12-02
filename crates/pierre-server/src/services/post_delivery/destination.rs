// ABOUTME: The one rule that decides where a routine's post goes: the door, the DM last written from, any open chat, the app
// ABOUTME: Reads the person's linked DMs, each DM's window, and their notification door for their own room (carnet#1947)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Where a routine's post goes (carnet#1947).
//!
//! Every routine asks [`Destination::resolve`] before its turn runs, so one
//! rule decides for all of them:
//!
//! 1. **The door.** A person whose notification door for their own room is
//!    the app gets routine posts in the app only. The door's chat half is the
//!    same whatever the topic: a [`DoorTopic`] changes only its app half.
//! 2. **The DM they last wrote from**, while its window is open
//!    ([`channel_allows_proactive`]: Meta's 24 hours on `WhatsApp` and
//!    Messenger; Telegram, Slack and Discord are always open).
//! 3. **Otherwise any other linked DM whose window is open**, newest inbound
//!    first.
//! 4. **Otherwise the app.** The DMs whose window closed are reported held.
//!
//! Rules 2 and 3 are one choice: among the open DMs, the one with the newest
//! inbound. The one they last wrote from is that DM whenever it is open.

use std::sync::Arc;

use dravr_tronc::dates::Timestamp;
use pierre_core::models::messaging::ChannelType;
use pierre_core::models::{DoorTopic, NotificationRoom, TenantId};
use pierre_services::messaging_broadcast::resolve_linked_targets;
use pierre_services::messaging_window::{channel_allows_proactive, session_last_inbound};
use pierre_services::notification_door::DoorResolver;
use serde_json::Value;
use tracing::{info, warn};

use super::{report_held, OpenDm, PostAthlete, HELD_WINDOW_CLOSED};
use crate::mcp::resources::ServerContext;

/// The person's linked DMs as a post sees them now, before their door is
/// read.
pub(crate) struct LinkedDms {
    /// The DM they last wrote from among those that may be written to
    /// unprompted, if any.
    pub open: Option<OpenDm>,
    /// The channels whose DM may not be written to unprompted now: the window
    /// closed, so a post there is held.
    pub held: Vec<ChannelType>,
}

impl LinkedDms {
    /// Every channel a DM was found on, open or held.
    fn channels(&self) -> Vec<ChannelType> {
        self.open
            .iter()
            .map(|dm| dm.channel_type)
            .chain(self.held.iter().copied())
            .collect()
    }
}

/// Where a routine's post goes.
pub(crate) enum Destination {
    /// The open DM the post is made on.
    Dm(OpenDm),
    /// The person's in-app thread.
    App {
        /// Linked DMs whose window had closed: the post is held off them.
        held: Vec<ChannelType>,
        /// Linked DMs the person's door keeps routine posts off.
        kept_off: Vec<ChannelType>,
    },
}

impl Destination {
    /// Where a routine's post for `person` goes at `now`.
    pub(crate) async fn resolve(
        resources: &ServerContext,
        person: PostAthlete,
        now: Timestamp,
    ) -> Self {
        let dms = linked_dms(resources, person, now).await;
        if dms.open.is_none() && dms.held.is_empty() {
            return Self::App {
                held: Vec::new(),
                kept_off: Vec::new(),
            };
        }
        if !door_lets_chats_in(resources, person, now).await {
            return Self::App {
                held: Vec::new(),
                kept_off: dms.channels(),
            };
        }
        match dms.open {
            Some(dm) => Self::Dm(dm),
            None => Self::App {
                held: dms.held,
                kept_off: Vec::new(),
            },
        }
    }

    /// The open DM the post is made on; `None` for the app, after reporting
    /// each DM a closed window held the post off, for `purpose`.
    pub(crate) fn into_dm(self, tenant_id: TenantId, purpose: &str) -> Option<OpenDm> {
        match self {
            Self::Dm(dm) => Some(dm),
            Self::App { held, .. } => {
                for channel in held {
                    report_held(tenant_id, channel, purpose, HELD_WINDOW_CLOSED);
                }
                None
            }
        }
    }

    /// Whether the person has a linked DM at all: open, held by its window, or
    /// kept off by their door.
    pub(crate) fn has_dm(&self) -> bool {
        match self {
            Self::Dm(_) => true,
            Self::App { held, kept_off } => !held.is_empty() || !kept_off.is_empty(),
        }
    }

    /// The Pierre conversation of the DM the post is made on; `None` for the
    /// app.
    pub(crate) fn dm_conversation_id(&self) -> Option<&str> {
        match self {
            Self::Dm(dm) => Some(dm.conversation_id()),
            Self::App { .. } => None,
        }
    }
}

/// Whether `person`'s notification door for their own room lets routine
/// posts onto a chat at `now`.
///
/// An unreadable door lets them in (logged): the post still lands, where it
/// would have without a door.
async fn door_lets_chats_in(
    resources: &ServerContext,
    person: PostAthlete,
    now: Timestamp,
) -> bool {
    let doors = DoorResolver::new(Arc::clone(&resources.common.repos));
    match doors
        .reach_at(
            person.user_id,
            person.tenant_id,
            NotificationRoom::Personal,
            DoorTopic::Message,
            now,
        )
        .await
    {
        Ok(reach) => reach.chat,
        Err(e) => {
            warn!(error = %e, "Platform post: the notification door is unreadable; every DM stays a destination");
            true
        }
    }
}

/// `person`'s linked DMs at `now`: the one they last wrote from among those
/// whose channel may be written to unprompted, and the channels held by a
/// closed window. Their door is not read: a routine's post asks
/// [`Destination::resolve`].
pub(crate) async fn linked_dms(
    resources: &ServerContext,
    person: PostAthlete,
    now: Timestamp,
) -> LinkedDms {
    let messaging = resources.common.repos.messaging.as_ref();
    let mut open: Vec<OpenDm> = Vec::new();
    let mut held: Vec<ChannelType> = Vec::new();
    for target in resolve_linked_targets(messaging, person.user_id).await {
        let channel_str = target.channel_type.to_string();
        // A DM's session is stored under the person's own tenant, never the
        // bot's, and keyed on whatever chat id its channel reports: an empty
        // one is WhatsApp's alone (carnet#1946).
        let session = match messaging
            .get_direct_message_session(person.tenant_id, &channel_str, &target.recipient_id)
            .await
        {
            Ok(Some(session)) => session,
            Ok(None) => continue,
            Err(e) => {
                warn!(error = %e, channel = %channel_str, "Platform post: DM session lookup failed");
                continue;
            }
        };
        let last_inbound = session_last_inbound(&session);
        if !channel_allows_proactive(target.channel_type, last_inbound, now) {
            info!(channel = %channel_str, "Platform post: the DM's window is closed");
            held.push(target.channel_type);
            continue;
        }
        let (Some(session_id), Some(conversation_id)) = (
            session.get("id").and_then(Value::as_str),
            session
                .get("pierre_conversation_id")
                .and_then(Value::as_str),
        ) else {
            continue;
        };
        open.push(OpenDm {
            session_id: session_id.to_owned(),
            conversation_id: conversation_id.to_owned(),
            channel_type: target.channel_type,
            recipient: target.recipient_id,
            channel_tenant_id: target.tenant_id,
            last_inbound,
        });
    }
    LinkedDms {
        open: open.into_iter().max_by_key(|dm| dm.last_inbound),
        held,
    }
}
