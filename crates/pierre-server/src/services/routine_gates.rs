// ABOUTME: The gates every unprompted post passes: quiet hours, a conversation the recipient is in, the daily cap
// ABOUTME: Each reads the firing's own policy, so a scheduled routine waits where one an activity fired is skipped

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The gates (ADR-036, carnet#1795).
//!
//! [`gate`] runs them in one order for every firing, and says what caught it
//! and what to do about it ([`GatePolicy`], decided per kind and trigger by
//! [`pierre_core::models::RoutineKind::gates`]). A gate the policy does not
//! apply to the firing is not read:
//!
//! 1. **Quiet hours.** The rule that holds a coach push holds a post.
//! 2. **Not mid-conversation.** The recipient wrote within
//!    [`CONVERSATION_QUIET`]: anywhere of their own
//!    ([`ConversationReach::AnySurface`]), or only in the conversations the
//!    post could land in ([`ConversationReach::Destinations`], the newest
//!    [`RECENT_MESSAGES`] of each). The narrower read is the landing
//!    reaction's: an athlete writing to another agent is not in the
//!    conversation the reaction would join.
//! 3. **The daily cap.** At most [`ATHLETE_DAILY_CAP`] unprompted posts a
//!    local day, counted across every sender that marks a claim posted,
//!    except a coach's routine an athlete's activity fired
//!    ([`pierre_core::models::PostPurpose::RoutineAboutAthlete`]). A firing
//!    the cap catches is never deferred: tomorrow is another slot.
//!
//! The engine acts on the answer: it defers or drops a scheduled firing, and
//! skips one an activity fired.

use dravr_tronc::dates::{Timestamp, Zone};
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::{ConversationReach, DailyCap, GatePolicy, TenantId, WhenCaught};
use pierre_core::transport::TransportPolicy;
use tracing::warn;
use uuid::Uuid;

use crate::mcp::resources::ServerContext;
use crate::services::post_delivery::coach_quiet_hours;
use crate::services::routine_engine::{HoldReason, ATHLETE_DAILY_CAP, CONVERSATION_QUIET};

/// The newest messages read per conversation when the conversation gate
/// reads only where a post could land.
const RECENT_MESSAGES: i64 = 10;

/// What the gates said about one firing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Gate {
    /// Nothing holds it.
    Open,
    /// A gate caught it.
    Caught {
        /// Which gate.
        reason: HoldReason,
        /// What the firing's policy does about it.
        then: WhenCaught,
    },
}

/// Whom a firing would post to.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Recipient<'r> {
    /// The tenant the post is made in.
    pub tenant_id: TenantId,
    /// The recipient.
    pub user_id: Uuid,
    /// Their own clock.
    pub zone: &'r Zone,
    /// The conversations the post could land in; read only under
    /// [`ConversationReach::Destinations`].
    pub destinations: &'r [&'r str],
}

/// Quiet hours, then the conversation rule, then the cap, as `policy` says.
///
/// # Errors
///
/// A database error when the recipient's writing or their day's posts cannot
/// be read, or their local midnight is out of range.
pub(crate) async fn gate(
    resources: &ServerContext,
    who: Recipient<'_>,
    policy: GatePolicy,
    now: Timestamp,
) -> AppResult<Gate> {
    if let Some(then) = policy.quiet_hours {
        if coach_quiet_hours(resources, who.user_id, who.tenant_id, now, who.zone).await {
            return Ok(Gate::Caught {
                reason: HoldReason::QuietHours,
                then,
            });
        }
    }
    if let Some(then) = policy.conversation {
        if writing(resources, who, policy.reach, now).await? {
            return Ok(Gate::Caught {
                reason: HoldReason::MidConversation,
                then,
            });
        }
    }
    if policy.cap == DailyCap::Held {
        let midnight = who
            .zone
            .start_of_day(who.zone.date_at(now))
            .map_err(|e| AppError::internal(format!("the recipient's local midnight: {e}")))?;
        let landed = resources
            .common
            .repos
            .platform_post_claims
            .platform_posts_landed_since(who.tenant_id, who.user_id, midnight)
            .await?;
        if landed >= ATHLETE_DAILY_CAP {
            return Ok(Gate::Caught {
                reason: HoldReason::DailyCap,
                then: WhenCaught::Skip,
            });
        }
    }
    Ok(Gate::Open)
}

/// Whether the recipient wrote within [`CONVERSATION_QUIET`], where `reach`
/// says to look.
async fn writing(
    resources: &ServerContext,
    who: Recipient<'_>,
    reach: ConversationReach,
    now: Timestamp,
) -> AppResult<bool> {
    match reach {
        ConversationReach::AnySurface => {
            resources
                .common
                .repos
                .chat
                .user_wrote_since(who.tenant_id, who.user_id, now - CONVERSATION_QUIET)
                .await
        }
        ConversationReach::Destinations => Ok(wrote_where_it_lands(resources, who, now).await),
    }
}

/// Whether the recipient wrote within [`CONVERSATION_QUIET`] in any of the
/// conversations the post could land in.
///
/// A conversation that cannot be read (logged) counts as quiet: the live
/// reply reads the same store, so an unreadable one is not a conversation in
/// progress.
async fn wrote_where_it_lands(
    resources: &ServerContext,
    who: Recipient<'_>,
    now: Timestamp,
) -> bool {
    let user = who.user_id.to_string();
    for conversation in who.destinations {
        // FirstPartyOnly admits every row: the strictest stamp is readable.
        let messages = match resources
            .common
            .repos
            .chat
            .get_recent_messages(
                conversation,
                &user,
                who.tenant_id,
                RECENT_MESSAGES,
                TransportPolicy::FirstPartyOnly,
            )
            .await
        {
            Ok(messages) => messages,
            Err(e) => {
                warn!(error = %e, "Routines: recent messages unreadable");
                continue;
            }
        };
        let wrote_lately = messages
            .iter()
            .filter(|message| message.role == "user")
            .filter_map(|message| Timestamp::parse_from_rfc3339(&message.created_at).ok())
            .any(|at| now - at < CONVERSATION_QUIET);
        if wrote_lately {
            return true;
        }
    }
    false
}
