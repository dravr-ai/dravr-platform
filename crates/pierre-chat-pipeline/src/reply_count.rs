// ABOUTME: One turn's monthly reply: the check that admits it, the ledger row written with the reply, the coach told their pool runs low
// ABOUTME: The allowance itself is pierre_services::reply_allowance; only a reply the model wrote for the athlete is counted (carnet#1062)

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Counting a turn's reply against a monthly allowance.
//!
//! [`admit_into_thread`] is called once, by [`crate::turn_service::execute`],
//! when the turn is known not to be a slash command. It counts nothing: the
//! standing it returns rides the turn, and [`ReplyCounting::of`] turns it
//! into one ledger row written in the reply's own transaction.
//!
//! A reply is counted when it is the agent's answer to the athlete. One the
//! platform withheld, wrote itself or left empty is not, nor is a command's
//! answer, a guided walk's wrap-up, a stopped turn's notice or a turn that
//! failed: none of them reaches this module.

use std::fmt;
use std::sync::Arc;

use async_trait::async_trait;
use dravr_tronc::dates::Timestamp;
use pierre_core::errors::AppResult;
use pierre_core::models::{AddMessageParams, CarriedReads, MessageRecord, TurnOrigin, UserTier};
use pierre_core::uuid_utils::parse_uuid;
use pierre_database::database::ConversationRecord;
use pierre_database::repositories::{
    CountedReply, ReplyCount, ReplyFence, ReplyKind, ReplyLedgerRepository, StoredReply,
};
use pierre_services::conversation_forge::reactivate_for_turn;
use pierre_services::quota_policy::QuotaPolicyInputs;
use pierre_services::reply_allowance::{self, AskedTurn, GroupTurn, ReplyStanding};
use tokio::runtime::Handle;
use uuid::Uuid;

use crate::stages::guardrails::reports_an_emergency;
use crate::stages::persistence::{persist_assistant_response_about, ReplyWrite};
use crate::supervised::{spawn_supervised, TaskOwner};
use crate::turn::TurnInput;
use crate::turn_service::TurnRequest;
use crate::ChatPipelineContext;

/// A coach's monthly pool that has little left, as the coach is told of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NearlySpentPool {
    /// The coach whose pool it is.
    pub coach: Uuid,
    /// The coach's tier.
    pub tier: UserTier,
    /// The start of the period it is counted over.
    pub period_start: Timestamp,
    /// When the count starts again.
    pub resets_at: Timestamp,
    /// Replies used this period.
    pub used: i64,
    /// Replies the pool holds.
    pub limit: i64,
}

/// Tells a coach their pool runs low, once a period.
///
/// Wired by the host: a pipeline with none tells nobody. Called after every
/// reply past the warning share, so the implementation says it once.
#[async_trait]
pub trait PoolAlert: Send + Sync {
    /// Tell the coach of `pool`, unless they were already told this period.
    async fn nearly_spent(&self, pool: NearlySpentPool);
}

/// Queues the report of an extra reply sold with a turn's reply, for when it
/// is due (carnet#1062).
///
/// Wired by the host: with none, or when queuing fails, the sweep finds the
/// row once it is due, so a queue is a speed-up and never the only path.
#[async_trait]
pub trait ExtraReplyQueue: Send + Sync {
    /// Queue the first report of `turn_id`'s extra reply for `due_at`.
    async fn queue(&self, turn_id: Uuid, due_at: Timestamp);
}

/// Refuse the turn when the replies it would draw on are spent; `None` for a
/// turn the platform started, which draws on nobody's.
///
/// A message reporting an emergency is never refused: the scope rail answers
/// it with the platform's redirect, which takes no reply, and a month's limit
/// must not stand between chest pain and that answer. The standing still rides
/// the turn, so a reply the model wrote after all would be on the ledger as
/// past the limit.
///
/// # Errors
///
/// Returns [`pierre_core::errors::AppError::quota_exceeded`] at the limit,
/// and the repository error when the count cannot be read.
async fn admit(
    ctx: &ChatPipelineContext,
    request: &TurnRequest<'_>,
    conversation: Option<&ConversationRecord>,
) -> AppResult<Option<Box<ReplyStanding>>> {
    if !request.origin.charges_athlete_quota() {
        return Ok(None);
    }
    let inputs = QuotaPolicyInputs {
        repos: ctx.repos.as_ref(),
        admin_config: ctx.admin_config.as_deref(),
    };
    let group = conversation
        .and_then(|conversation| conversation.group_id.as_deref())
        .map(|group_id| GroupTurn {
            group_id,
            tenant_id: request.conversation_tenant_id,
        });
    let turn = AskedTurn {
        asker: request.user_id,
        tenant_id: request.tool_tenant_id,
        group,
        turn_id: Some(request.turn_id.as_uuid()),
        platform_answers: reports_an_emergency(ctx, &request.content),
    };
    reply_allowance::admit(&inputs, &turn, Timestamp::now())
        .await
        .map(|standing| Some(Box::new(standing)))
}

/// [`admit`] the turn, then make room for it in its conversation.
///
/// A coaching turn from the athlete is about to be written there: an archived
/// thread takes its quota slot back first, or the turn is refused before
/// anything is persisted. A command meets the same check in the command
/// dispatcher, before its handler runs, when the command carries its thread
/// on; a turn the platform composed never reactivates a thread.
///
/// # Errors
///
/// Returns what [`admit`] returns, and the refusal of a thread with no slot
/// to come back to.
pub(crate) async fn admit_into_thread(
    ctx: &ChatPipelineContext,
    request: &TurnRequest<'_>,
    conversation: Option<&ConversationRecord>,
) -> AppResult<Option<Box<ReplyStanding>>> {
    let standing = admit(ctx, request, conversation).await?;
    if request.origin == TurnOrigin::Athlete {
        reactivate_for_turn(
            &ctx.repos,
            ctx.admin_config.as_deref(),
            &request.user_id.to_string(),
            request.conversation_tenant_id,
            &request.conversation_id,
        )
        .await?;
    }
    Ok(standing)
}

/// Where a turn's reply came from, read once it is final.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ReplyOrigin<'a> {
    /// The reply as it is stored, before the platform's own lines join it.
    pub content: &'a str,
    /// Withheld, with the platform's words in its place.
    pub withheld: bool,
    /// Written by the platform in the model's place.
    pub platform_written: bool,
}

impl ReplyOrigin<'_> {
    /// Whether the athlete was answered by their agent.
    fn is_the_agents(self) -> bool {
        !self.withheld && !self.platform_written && !self.content.trim().is_empty()
    }
}

/// A reply to count: the row its write adds to the ledger.
pub(crate) struct ReplyCounting<'a> {
    ledger: &'a dyn ReplyLedgerRepository,
    count: ReplyCount,
}

impl fmt::Debug for ReplyCounting<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReplyCounting")
            .field("count", &self.count)
            .finish_non_exhaustive()
    }
}

impl<'a> ReplyCounting<'a> {
    /// What the turn of `input` counts for `reply`; `None` for a reply no
    /// allowance pays for.
    pub(crate) fn of(
        ctx: &'a ChatPipelineContext,
        input: &TurnInput,
        reply: ReplyOrigin<'_>,
    ) -> Option<Self> {
        let standing = input.replies.as_deref()?;
        if !reply.is_the_agents() {
            return None;
        }
        let asker = parse_uuid(&input.user_id).ok()?;
        Some(Self {
            ledger: ctx.repos.reply_ledger.as_ref(),
            count: standing.count(input.turn_id.as_uuid(), asker),
        })
    }

    /// Store the reply and its count together, behind `fence` when the turn
    /// is one another run may take over; `None` when one did.
    pub(crate) async fn store(
        &self,
        params: &AddMessageParams<'_>,
        members: &CarriedReads,
        fence: Option<&ReplyFence<'_>>,
    ) -> AppResult<Option<StoredReply>> {
        self.ledger
            .store_counted_reply(params, members, fence, &self.count)
            .await
    }
}

/// Store a running turn's reply as `write` says, and tell the coach whose
/// pool it nearly spent.
///
/// # Errors
///
/// Returns what [`persist_assistant_response_about`] returns.
pub(crate) async fn store_reply(
    ctx: &ChatPipelineContext,
    input: &TurnInput,
    params: &AddMessageParams<'_>,
    write: &ReplyWrite<'_>,
) -> AppResult<(MessageRecord, ConversationRecord)> {
    let (message, conversation, counted) = persist_assistant_response_about(
        ctx.repos.chat.as_ref(),
        params,
        write,
        input.conversation_tenant_id,
        input.origin,
    )
    .await?;
    queue_extra_reply(ctx, input, counted);
    warn_coach(ctx, input, counted).await;
    Ok((message, conversation))
}

/// Queue the report of the extra reply just sold, for when it is due.
/// Detached: the athlete's reply does not wait for the queue.
fn queue_extra_reply(ctx: &ChatPipelineContext, input: &TurnInput, counted: Option<CountedReply>) {
    let (
        Some(queue),
        Some(CountedReply {
            kind: ReplyKind::Overage,
            due_at: Some(due_at),
            ..
        }),
    ) = (ctx.extra_replies.as_ref(), counted)
    else {
        return;
    };
    let queue = Arc::clone(queue);
    let turn_id = input.turn_id.as_uuid();
    spawn_supervised(
        &Handle::current(),
        "extra_reply_queue",
        TaskOwner::Turn(input.turn_id),
        async move { queue.queue(turn_id, due_at).await },
    );
}

/// Tell the coach their pool runs low, when the reply just counted is past
/// the warning share of it. Detached: the athlete's reply does not wait.
async fn warn_coach(ctx: &ChatPipelineContext, input: &TurnInput, counted: Option<CountedReply>) {
    let (Some(alert), Some(standing), Some(used)) = (
        ctx.pool_alert.as_ref(),
        input.replies.as_deref(),
        counted.and_then(|counted| counted.used),
    ) else {
        return;
    };
    let Some(limit) =
        reply_allowance::nearly_spent_pool(ctx.admin_config.as_deref(), standing, used).await
    else {
        return;
    };
    let pool = NearlySpentPool {
        coach: standing.payer,
        tier: standing.tier.clone(),
        period_start: standing.period_start,
        resets_at: standing.resets_at,
        used,
        limit,
    };
    let alert = Arc::clone(alert);
    spawn_supervised(
        &Handle::current(),
        "reply_pool_alert",
        TaskOwner::Turn(input.turn_id),
        async move { alert.nearly_spent(pool).await },
    );
}

#[cfg(test)]
mod tests {
    use super::ReplyOrigin;

    #[test]
    fn only_the_agents_own_words_are_counted() {
        let answer = ReplyOrigin {
            content: "212 W on average.",
            withheld: false,
            platform_written: false,
        };
        assert!(answer.is_the_agents(), "the agent answered");
        for (reply, why) in [
            (
                ReplyOrigin {
                    withheld: true,
                    ..answer
                },
                "a withheld reply",
            ),
            (
                ReplyOrigin {
                    platform_written: true,
                    ..answer
                },
                "a reply the platform wrote",
            ),
            (
                ReplyOrigin {
                    content: " \n",
                    ..answer
                },
                "an empty reply",
            ),
        ] {
            assert!(!reply.is_the_agents(), "{why} is not counted");
        }
    }
}
