// ABOUTME: The one rule that decides where a routine's post goes: nowhere while the Terms hold it, else the door, a DM, the app
// ABOUTME: Reads the account's Terms hold, the person's linked DMs, each DM's window, and their door for their own room (carnet#1947)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Where a routine's post goes (carnet#1947).
//!
//! Every routine asks [`Destination::resolve`] before its turn runs, so one
//! rule decides for all of them:
//!
//! 0. **The Terms.** An account refused for the Terms it owes (`blocking`,
//!    carnet#1081) gets no post anywhere: [`Destination::Withheld`], and no
//!    turn runs ([`send_held`], which fails open on an unreadable status).
//! 1. **The door.** A person whose notification door for their own room is
//!    the app gets routine posts in the app only. The door's chat half is the
//!    same whatever the topic: a [`DoorTopic`] changes only its app half.
//! 2. **The DM they last wrote from**, while its window is open
//!    ([`channel_allows_proactive`](pierre_services::messaging_window::channel_allows_proactive):
//!    Meta's 24 hours on `WhatsApp` and Messenger; Telegram, Slack and
//!    Discord are always open).
//! 3. **Otherwise any other linked DM whose window is open**, newest inbound
//!    first.
//! 4. **Otherwise the app.** The DMs whose window closed are reported held.
//!
//! Rules 2 and 3 are one choice: among the open DMs, the one with the newest
//! inbound. The one they last wrote from is that DM whenever it is open. It is
//! [`linked_dm_windows`]' order, which a notification's relay to a chat reads
//! too (carnet#1948).

use std::sync::Arc;

use dravr_tronc::dates::Timestamp;
use pierre_core::models::messaging::ChannelType;
use pierre_core::models::{DoorTopic, NotificationRoom, TenantId};
use pierre_services::legal_acceptance::send_held;
use pierre_services::messaging_broadcast::{linked_dm_windows, LinkedDm};
use pierre_services::notification_door::DoorResolver;
use serde_json::Value;
use tracing::{info, warn};

use super::{report_held, OpenDm, PostAthlete, HELD_WINDOW_CLOSED};
use crate::mcp::resources::ServerContext;

/// The person's linked DMs as a post sees them now, before their door is
/// read.
struct LinkedDms {
    /// The DM they last wrote from among those that may be written to
    /// unprompted, if any.
    open: Option<OpenDm>,
    /// The channels whose DM may not be written to unprompted now: the window
    /// closed, so a post there is held.
    held: Vec<ChannelType>,
    /// The linked chats no post can be made on until the person writes
    /// there: a link never written on.
    unwritten: Vec<ChannelType>,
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
        /// Linked DMs the person's door, or a message worded for the app
        /// alone, keeps the post off.
        kept_off: Vec<ChannelType>,
        /// Linked chats the person never wrote on, so no post could be made
        /// there either.
        unwritten: Vec<ChannelType>,
    },
    /// Nowhere: the account is refused for the Terms it owes (carnet#1081).
    /// No turn runs and nothing is stored; a claim taken for the post is
    /// given back as for a post that could be attempted nowhere.
    Withheld,
}

impl Destination {
    /// Where a routine's post for `person` goes at `now`.
    pub(crate) async fn resolve(
        resources: &ServerContext,
        person: PostAthlete,
        now: Timestamp,
    ) -> Self {
        if send_held(&resources.common.repos, person.user_id).await {
            info!(user_id = %person.user_id, "Platform post: the account owes the Terms; withheld");
            return Self::Withheld;
        }
        let dms = linked_dms(resources, person, now).await;
        if dms.open.is_none() && dms.held.is_empty() && dms.unwritten.is_empty() {
            return Self::App {
                held: Vec::new(),
                kept_off: Vec::new(),
                unwritten: Vec::new(),
            };
        }
        if !door_lets_chats_in(resources, person, now).await {
            return Self::App {
                held: Vec::new(),
                kept_off: dms.channels(),
                unwritten: Vec::new(),
            };
        }
        match dms.open {
            Some(dm) => Self::Dm(dm),
            None => Self::App {
                held: dms.held,
                kept_off: Vec::new(),
                unwritten: dms.unwritten,
            },
        }
    }

    /// Whether the post goes nowhere: the account owes the Terms. Read
    /// before anything else, since every other answer reads as the app.
    pub(crate) const fn withheld(&self) -> bool {
        matches!(self, Self::Withheld)
    }

    /// The open DM the post is made on; `None` for the app, after reporting
    /// each DM a closed window held the post off, for `purpose`, and for a
    /// withheld post, which the caller has refused first ([`Self::withheld`]).
    pub(crate) fn into_dm(self, tenant_id: TenantId, purpose: &str) -> Option<OpenDm> {
        match self {
            Self::Dm(dm) => Some(dm),
            Self::App { held, .. } => {
                for channel in held {
                    report_held(tenant_id, channel, purpose, HELD_WINDOW_CLOSED);
                }
                None
            }
            Self::Withheld => None,
        }
    }

    /// Whether the post lands in the app because no linked chat could take
    /// it, a closed window or a link never written on, rather than by the
    /// person's door: it can follow them to the chat they write on later
    /// (carnet#1949). Read before [`Self::into_dm`] takes the destination.
    pub(crate) fn held_off_a_dm(&self) -> bool {
        matches!(self, Self::App { held, unwritten, .. } if !held.is_empty() || !unwritten.is_empty())
    }

    /// This destination for a message whose words in the app suit the app
    /// alone: once stored there it is not held for a chat, so it never follows
    /// the person to the one they write on later (carnet#1949). Each DM whose
    /// closed window rerouted it is reported for `purpose`, as
    /// [`Self::into_dm`] does. An open DM and a withheld post are unchanged.
    /// Built with its one caller, the announcement sweep.
    #[cfg(feature = "client-admin-api")]
    pub(crate) fn for_the_app_alone(self, tenant_id: TenantId, purpose: &str) -> Self {
        match self {
            Self::App {
                held, mut kept_off, ..
            } => {
                for channel in &held {
                    report_held(tenant_id, *channel, purpose, HELD_WINDOW_CLOSED);
                }
                kept_off.extend(held);
                Self::App {
                    held: Vec::new(),
                    kept_off,
                    unwritten: Vec::new(),
                }
            }
            Self::Dm(_) | Self::Withheld => self,
        }
    }

    /// Whether the person has a linked DM at all: open, held by its window, or
    /// kept off by their door. A withheld post reads none: it goes nowhere.
    pub(crate) fn has_dm(&self) -> bool {
        match self {
            Self::Dm(_) => true,
            Self::App { held, kept_off, .. } => !held.is_empty() || !kept_off.is_empty(),
            Self::Withheld => false,
        }
    }

    /// The Pierre conversation of the DM the post is made on; `None` for the
    /// app and for a withheld post.
    pub(crate) fn dm_conversation_id(&self) -> Option<&str> {
        match self {
            Self::Dm(dm) => Some(dm.conversation_id()),
            Self::App { .. } | Self::Withheld => None,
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
/// whose channel may be written to unprompted, the channels held by a closed
/// window, and the links never written on. Their door is not read here:
/// [`Destination::resolve`] reads it first.
///
/// A post is made in a DM's own thread, so an open link with no thread to
/// post in (one the person never wrote on) is listed with the links never
/// written on.
async fn linked_dms(resources: &ServerContext, person: PostAthlete, now: Timestamp) -> LinkedDms {
    let windows = linked_dm_windows(
        resources.common.repos.messaging.as_ref(),
        person.user_id,
        person.tenant_id,
        now,
    )
    .await;
    for channel in &windows.held {
        info!(channel = %channel, "Platform post: the DM's window is closed");
    }
    // The first open DM with a thread is the one a post is made on; an open
    // link with no thread joins the links never written on.
    let mut unwritten = windows.unwritten;
    let mut open = None;
    for dm in windows.open {
        let channel = dm.target.channel_type;
        match open_dm(dm) {
            Some(dm) if open.is_none() => open = Some(dm),
            Some(_) => {}
            None => unwritten.push(channel),
        }
    }
    LinkedDms {
        open,
        held: windows.held,
        unwritten,
    }
}

/// The DM a post is made on, from an open linked DM: `None` when it has no
/// session, or one that names no thread.
fn open_dm(dm: LinkedDm) -> Option<OpenDm> {
    let session = dm.session?;
    let session_id = session.get("id").and_then(Value::as_str)?;
    let conversation_id = session
        .get("pierre_conversation_id")
        .and_then(Value::as_str)?;
    Some(OpenDm {
        session_id: session_id.to_owned(),
        conversation_id: conversation_id.to_owned(),
        channel_type: dm.target.channel_type,
        recipient: dm.target.recipient_id,
        channel_tenant_id: dm.target.tenant_id,
        last_inbound: dm.last_inbound,
    })
}
