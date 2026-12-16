// ABOUTME: Asks a question again on its asker's behalf, in their Home or a coach's lane, as a recorded turn of theirs
// ABOUTME: Claims the message once, writes only the asker's words there, starts the turn, and delivers its answer

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Answering privately (carnet#2048).
//!
//! A room, a coach's thread about one athlete, or a thread its athlete has
//! not reached cannot answer everything asked there: a reply in it is read by
//! everyone it is shared with. When the turn there finds that a private place
//! can answer, the chat tool reaches [`install_private_asker`]'s asker through
//! [`pierre_tool_runtime::runtime::ToolRuntime::private_asker`], and the
//! question is asked again on its asker's behalf, where only they read the
//! answer:
//!
//! 1. **Never in a support session**: an admin acting as a member asks
//!    nothing on the member's behalf.
//! 2. **Once per message**: the claim is the message's (`platform_post_claims`
//!    under [`PostPurpose::AnswerPrivately`]), marked posted once the
//!    question is written and released when nothing was. The question row is
//!    the record of the ask: it names the message it asks again, so a repeat
//!    is told it was asked, and where, only when it finds that row, in the
//!    place it is in now. A claim with no question behind it — its call died
//!    before writing — lapses after [`ASK_CLAIM_LEASE`] and is asked again;
//!    one whose call died after writing is taken over, never asked twice.
//! 3. **Under the asker's own tenant**, never the room's: a bound messaging
//!    room lives under its bot's. The place is their Home, or, for the coach
//!    of a one-athlete room asking about that athlete, the thread they
//!    already keep about them (the lane), and Home when they keep none
//!    (`place`).
//! 4. **Only the asker's words travel**: the stored text of their message,
//!    never its `content_blocks`, where a room quote rides, nor anything else
//!    of the room. The row is marked [`AskedPrivately`], naming the message
//!    and how the answer reaches its asker.
//! 5. **A recorded turn of theirs** answers it, started as a live turn is and
//!    detached from the tool call that asked (`turn`). Every gate runs again
//!    in that turn, which is charged as the asker's own.
//! 6. **Delivered once answered** (`deliver_private_answer`): in the app,
//!    or privately to the asker alone on the group chat they asked from, by
//!    the one run that ends the turn, at most once.

mod delivery;
mod place;
mod turn;

use std::sync::{Arc, Weak};
use std::time::Duration;

use async_trait::async_trait;
use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_chat_pipeline::stages::persistence::asked_privately;
use pierre_chat_pipeline::suggestions::is_postback;
use pierre_chat_pipeline::turn_stop::markers;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::{
    AddMessageParams, AskedPrivately, CarriedReads, ConversationRecord, MessageRecord,
    PersistedReplyBlock, PostPurpose, PrivateReach, CHANNEL_TYPE_MOBILE, CHANNEL_TYPE_WEB,
};
use pierre_core::transport::TransportPolicy;
use pierre_tool_runtime::context::SUPPORT_SESSION;
use pierre_tool_runtime::private_asker::{
    AskPrivately, PrivateAskOutcome, PrivateAsker, PrivatePlace,
};
use tokio::time::{self, Instant};
use tracing::{info, warn};

use crate::mcp::resources::ServerContext;
use crate::services::turn_lease::TURN_LEASE;

pub(crate) use delivery::{
    deliver_private_answer, push_in_app, sent_privately, ChatReach, PrivateReply, StoredAnswer,
};

/// Told to the asking turn in an admin's support session.
const REFUSED_IN_SUPPORT_SESSION: &str =
    "This is an admin's support session: nothing is asked privately on the member's behalf.";

/// Told when the message is not a question the asker typed where they asked.
const REFUSED_NOT_THEIR_QUESTION: &str =
    "Only a question the person typed here can be answered privately, and this message is not one.";

/// Told when the message is itself a question already asked privately.
const REFUSED_PASSED_ON_ONCE: &str =
    "This question was already asked privately once; it is not passed on again.";

/// Told when the private place could not be read or written.
const REFUSED_UNAVAILABLE: &str =
    "The private place could not be reached just now; nothing was asked there.";

/// Told when an earlier call holds the message's claim and no question of it
/// is in the private place.
const REFUSED_HELD_UNWRITTEN: &str =
    "An earlier call holds this message's private ask, and its question is not found; nothing more is asked.";

/// How long the claim on asking a message holds before a later call takes
/// its holder for gone and asks again.
///
/// The claim covers resolving the place and writing one row, never a model
/// call, so a minute is ample. It lapses before [`TURN_LEASE`]: a turn
/// resumed after its run died waits out that lease, and so finds the claim
/// its dead call took already lapsed.
const ASK_CLAIM_LEASE: Elapsed = Elapsed::minutes(1);

const _: () = assert!(
    ASK_CLAIM_LEASE.num_seconds().unsigned_abs() < TURN_LEASE.as_secs(),
    "bug: the claim on asking privately must lapse before a dead turn is resumed"
);

/// How long a call that finds the claim held waits for its holder's
/// question: its holder writes it within moments, or is gone.
const HOLDER_PATIENCE: Duration = Duration::from_secs(3);

/// How often that call looks again.
const HOLDER_POLL: Duration = Duration::from_millis(250);

/// How many of a private place's newest rows are read for the question an
/// earlier call asked there.
const ASKED_BEFORE_ROWS: i64 = 200;

/// The production [`PrivateAsker`]. It holds the context weakly, as every
/// seam installed after the context is shared does, so the context never
/// owns itself.
struct ServerPrivateAsker {
    ctx: Weak<ServerContext>,
}

#[async_trait]
impl PrivateAsker for ServerPrivateAsker {
    async fn ask_privately(&self, request: AskPrivately) -> PrivateAskOutcome {
        let Some(resources) = self.ctx.upgrade() else {
            return refused(REFUSED_UNAVAILABLE);
        };
        Box::pin(ask(&resources, &request)).await
    }
}

/// Install the private asker on `resources`, which every chat tool reaches
/// through [`pierre_tool_runtime::runtime::ToolRuntime::private_asker`]. The
/// composition root calls it once the context is shared.
pub fn install_private_asker(resources: &Arc<ServerContext>) {
    let asker: Arc<dyn PrivateAsker> = Arc::new(ServerPrivateAsker {
        ctx: Arc::downgrade(resources),
    });
    if resources.mcp.private_asker.set(asker).is_err() {
        warn!("Private asker already installed; skipping");
    }
}

fn refused(reason: &str) -> PrivateAskOutcome {
    PrivateAskOutcome::Refused(reason.to_owned())
}

/// Whether the work running here is an admin's support session.
fn in_support_session() -> bool {
    SUPPORT_SESSION.try_with(Option::is_some).unwrap_or(false)
}

/// Ask `request`'s message again in its asker's private place.
///
/// The claim decides which call asks; the question an earlier call wrote
/// decides what a repeat is told. A call that finds the claim held and no
/// question yet waits a moment for its holder to write it.
async fn ask(resources: &Arc<ServerContext>, request: &AskPrivately) -> PrivateAskOutcome {
    let (origin, room_lane) = match grounds(resources, request).await {
        Ok(grounds) => grounds,
        Err(refusal) => return refusal,
    };
    let patience = Instant::now() + HOLDER_PATIENCE;
    loop {
        match attempt(resources, request, &origin, room_lane.as_deref()).await {
            Attempt::Settled(outcome) => return outcome,
            Attempt::HeldUnwritten if Instant::now() < patience => {
                time::sleep(HOLDER_POLL).await;
            }
            Attempt::HeldUnwritten => {
                info!(
                    "answer privately: the claim is held and no question of the message is written"
                );
                return refused(REFUSED_HELD_UNWRITTEN);
            }
        }
    }
}

/// What a call stands on: the message it asks again, and the coach's lane
/// for the room, whether or not this call asks there (an earlier call for
/// the same message may have). Refused in an admin's support session, and
/// when either cannot be read.
async fn grounds(
    resources: &Arc<ServerContext>,
    request: &AskPrivately,
) -> Result<(Origin, Option<String>), PrivateAskOutcome> {
    if in_support_session() {
        info!("answer privately: refused in an admin's support session");
        return Err(refused(REFUSED_IN_SUPPORT_SESSION));
    }
    let origin = Origin::read(resources, request).await?;
    match place::lane(resources, request, &origin.conversation).await {
        Ok(lane) => Ok((origin, lane)),
        Err(e) => {
            warn!(error = %e, "answer privately: the coach's lane could not be read; nothing was asked");
            Err(refused(REFUSED_UNAVAILABLE))
        }
    }
}

/// What one try at the claim came to.
enum Attempt {
    /// The call is answered.
    Settled(PrivateAskOutcome),
    /// An earlier call holds the claim and has written no question yet.
    HeldUnwritten,
}

/// Take the claim, and look for the question an earlier call wrote.
///
/// Holding the claim, this call asks when there is none, and takes over the
/// one there is. Another call holding it, the question there is reported
/// where it is.
async fn attempt(
    resources: &Arc<ServerContext>,
    request: &AskPrivately,
    origin: &Origin,
    room_lane: Option<&str>,
) -> Attempt {
    let claim = match Claim::take(resources, request).await {
        Claimed::Taken(claim) => Some(claim),
        Claimed::Held => None,
        Claimed::Failed => return Attempt::Settled(refused(REFUSED_UNAVAILABLE)),
    };
    let earlier = match asked_before(resources, request, room_lane).await {
        Ok(earlier) => earlier,
        Err(e) => {
            warn!(error = %e, "answer privately: the private place could not be read for an earlier question; nothing was asked");
            if let Some(claim) = claim {
                claim.release().await;
            }
            return Attempt::Settled(refused(REFUSED_UNAVAILABLE));
        }
    };
    let outcome = match (claim, earlier) {
        (Some(claim), None) => {
            let lane = room_lane.filter(|_| request.to_lane).map(str::to_owned);
            ask_claimed(resources, request, origin, lane, claim).await
        }
        (Some(claim), Some(earlier)) => {
            take_over(resources, request, origin, claim, &earlier).await
        }
        (None, Some(earlier)) => {
            info!(place = ?earlier.place, "answer privately: the message was already asked privately");
            PrivateAskOutcome::AlreadyAsked(earlier.place)
        }
        (None, None) => return Attempt::HeldUnwritten,
    };
    Attempt::Settled(outcome)
}

/// Ask the message this call claimed: write it into the `lane` when there is
/// one, else into Home, and start its turn. The claim is marked posted once
/// the question is written, and released when nothing was.
async fn ask_claimed(
    resources: &Arc<ServerContext>,
    request: &AskPrivately,
    origin: &Origin,
    lane: Option<String>,
    claim: Claim<'_>,
) -> PrivateAskOutcome {
    let place = if lane.is_some() {
        PrivatePlace::Lane
    } else {
        PrivatePlace::Home
    };
    let Some(question) = written_into_place(resources, request, origin, lane).await else {
        claim.release().await;
        return refused(REFUSED_UNAVAILABLE);
    };
    claim.posted().await;
    start_turn(resources, request, origin, &question).await;
    info!(place = ?place, question_id = %question.id, "answer privately: the question is asked again");
    PrivateAskOutcome::Asked(place)
}

/// Take over the question an earlier call wrote under a claim this call has
/// now taken: that call stopped before it marked the claim, and perhaps
/// before it started the turn. The claim is marked, and the turn started; one
/// that already answered the question settles without running.
async fn take_over(
    resources: &Arc<ServerContext>,
    request: &AskPrivately,
    origin: &Origin,
    claim: Claim<'_>,
    earlier: &AskedBefore,
) -> PrivateAskOutcome {
    claim.posted().await;
    start_turn(resources, request, origin, &earlier.question).await;
    info!(place = ?earlier.place, question_id = %earlier.question.id, "answer privately: an earlier call's question is taken over");
    PrivateAskOutcome::AlreadyAsked(earlier.place)
}

/// Start the asker's turn answering `question`, in the place it is in.
async fn start_turn(
    resources: &Arc<ServerContext>,
    request: &AskPrivately,
    origin: &Origin,
    question: &MessageRecord,
) {
    turn::start(
        resources,
        &turn::PrivateTurn {
            asker: request.asker,
            tenant_id: request.asker_tenant,
            conversation_id: &question.conversation_id,
            question,
            surface: origin.surface(),
        },
    )
    .await;
}

/// A question an earlier call for the same message wrote, and the place it
/// is in.
struct AskedBefore {
    question: MessageRecord,
    place: PrivatePlace,
}

/// The question an earlier call wrote for `request`'s message, in the coach's
/// `room_lane` or in the asker's Home as they stand now: the place a repeat
/// is told, whichever this call would ask in. `None` when neither holds it
/// among its newest [`ASKED_BEFORE_ROWS`] rows. Home is read, never forged.
///
/// # Errors
///
/// Returns the repository error when a place cannot be read.
async fn asked_before(
    resources: &ServerContext,
    request: &AskPrivately,
    room_lane: Option<&str>,
) -> AppResult<Option<AskedBefore>> {
    let chat = resources.common.repos.chat.as_ref();
    let asker = request.asker.to_string();
    let home = chat
        .personal_conversation(&asker, request.asker_tenant)
        .await?;
    let places = room_lane
        .map(|lane| (lane, PrivatePlace::Lane))
        .into_iter()
        .chain(
            home.as_ref()
                .map(|home| (home.id.as_str(), PrivatePlace::Home)),
        );
    for (conversation_id, place) in places {
        let rows = chat
            .get_recent_messages(
                conversation_id,
                &asker,
                request.asker_tenant,
                ASKED_BEFORE_ROWS,
                TransportPolicy::AnyTransport,
            )
            .await?;
        if let Some(question) = rows
            .into_iter()
            .rev()
            .find(|row| asks_again(row, &request.origin_message_id))
        {
            return Ok(Some(AskedBefore { question, place }));
        }
    }
    Ok(None)
}

/// Whether `row` is the question asked privately for the message
/// `origin_message_id`.
fn asks_again(row: &MessageRecord, origin_message_id: &str) -> bool {
    asked_privately(row).is_some_and(|asked| asked.origin_message_id == origin_message_id)
}

/// The question as written into `lane`, else into the asker's Home; `None`
/// (logged) when neither could be resolved or written.
async fn written_into_place(
    resources: &ServerContext,
    request: &AskPrivately,
    origin: &Origin,
    lane: Option<String>,
) -> Option<MessageRecord> {
    let destination = match lane {
        Some(lane) => lane,
        None => place::home(resources, request).await?,
    };
    let reach = place::reach(resources, request).await;
    write_question(
        resources,
        request,
        &destination,
        &origin.row,
        reach,
        origin.surface(),
    )
    .await
    .inspect_err(|e| {
        warn!(error = %e, "answer privately: the question could not be written; nothing was asked");
    })
    .ok()
}

/// The message asked again, as its own conversation holds it.
struct Origin {
    /// The asker's `user` row.
    row: MessageRecord,
    /// The conversation it was sent in, read for the asker.
    conversation: ConversationRecord,
}

impl Origin {
    /// Read the message under the tenant its conversation lives under, for
    /// its asker: refused unless it is a question they typed, and not one
    /// already asked privately.
    async fn read(
        resources: &ServerContext,
        request: &AskPrivately,
    ) -> Result<Self, PrivateAskOutcome> {
        let chat = resources.common.repos.chat.as_ref();
        let asker = request.asker.to_string();
        let tenant = request.origin_conversation_tenant;
        let conversation_id = request.origin_conversation_id.as_str();
        let conversation = chat.get_conversation(conversation_id, &asker, tenant).await;
        let row = chat
            .get_message(conversation_id, &asker, tenant, &request.origin_message_id)
            .await;
        let (conversation, row) = match (conversation, row) {
            (Ok(Some(conversation)), Ok(Some(row))) => (conversation, row),
            (Ok(_), Ok(_)) => return Err(refused(REFUSED_NOT_THEIR_QUESTION)),
            (Err(e), _) | (_, Err(e)) => {
                warn!(error = %e, "answer privately: the message to ask could not be read");
                return Err(refused(REFUSED_UNAVAILABLE));
            }
        };
        if !typed_by(&row, &asker) {
            return Err(refused(REFUSED_NOT_THEIR_QUESTION));
        }
        if asked_privately(&row).is_some() {
            return Err(refused(REFUSED_PASSED_ON_ONCE));
        }
        Ok(Self { row, conversation })
    }

    /// The app surface the private turn is recorded for: the phone when the
    /// question was typed there, the web for one typed in the web app or on
    /// a messaging chat.
    fn surface(&self) -> &'static str {
        if self.row.channel_type.as_deref() == Some(CHANNEL_TYPE_MOBILE) {
            CHANNEL_TYPE_MOBILE
        } else {
            CHANNEL_TYPE_WEB
        }
    }
}

/// Whether `row` is a question `asker` typed: their `user` row, with words,
/// neither a command nor a tapped suggestion, which a turn asking it again
/// would run a second time.
fn typed_by(row: &MessageRecord, asker: &str) -> bool {
    let text = row.content.trim();
    row.role == "user"
        && !text.is_empty()
        && !text.starts_with('/')
        && !is_postback(text)
        && markers(row).iter().any(
            |marker| matches!(marker, PersistedReplyBlock::TurnAuthor { user_id } if user_id == asker),
        )
}

/// What taking the claim came to.
enum Claimed<'claim> {
    /// This call holds it.
    Taken(Claim<'claim>),
    /// An earlier call holds it: it asked the message, is asking it now, or
    /// stopped within the claim's lease.
    Held,
    /// The claim could not be read or taken.
    Failed,
}

/// The once-claim on asking one message privately, held by this call.
struct Claim<'claim> {
    resources: &'claim ServerContext,
    request: &'claim AskPrivately,
    token: String,
}

impl<'claim> Claim<'claim> {
    /// Claim asking `request`'s message, keyed by the asker and the message.
    async fn take(
        resources: &'claim ServerContext,
        request: &'claim AskPrivately,
    ) -> Claimed<'claim> {
        let now = Timestamp::now();
        let outcome = resources
            .common
            .repos
            .platform_post_claims
            .claim_platform_post_once(
                request.asker_tenant,
                request.asker,
                PostPurpose::AnswerPrivately.as_str(),
                &request.origin_message_id,
                now - ASK_CLAIM_LEASE,
                now,
            )
            .await;
        match outcome {
            Ok(Some(token)) => Claimed::Taken(Self {
                resources,
                request,
                token,
            }),
            Ok(None) => Claimed::Held,
            Err(e) => {
                warn!(error = %e, "answer privately: the once-claim failed");
                Claimed::Failed
            }
        }
    }

    /// The question is written: the claim is never retaken. A mark that
    /// fails (logged) leaves the claim to be retaken once its lease passes,
    /// by a call that then takes the question over.
    async fn posted(self) {
        let marked = self
            .resources
            .common
            .repos
            .platform_post_claims
            .mark_platform_post_posted(
                self.request.asker_tenant,
                self.request.asker,
                PostPurpose::AnswerPrivately.as_str(),
                &self.request.origin_message_id,
                &self.token,
                Timestamp::now(),
            )
            .await;
        if let Err(e) = marked {
            warn!(error = %e, "answer privately: the claim could not be marked posted; it is retaken once its lease passes");
        }
    }

    /// Nothing was written: a later call may ask the message.
    async fn release(self) {
        let released = self
            .resources
            .common
            .repos
            .platform_post_claims
            .release_platform_post(
                self.request.asker_tenant,
                self.request.asker,
                PostPurpose::AnswerPrivately.as_str(),
                &self.request.origin_message_id,
                &self.token,
            )
            .await;
        if let Err(e) = released {
            warn!(error = %e, "answer privately: the claim could not be released; it is retaken once its lease passes");
        }
    }
}

/// Write the question into `conversation_id`, the asker's private place: the
/// text of their message verbatim and nothing it carried, marked with its
/// author and the private ask.
async fn write_question(
    resources: &ServerContext,
    request: &AskPrivately,
    conversation_id: &str,
    origin: &MessageRecord,
    reach: PrivateReach,
    surface: &str,
) -> AppResult<MessageRecord> {
    let chat = resources.common.repos.chat.as_ref();
    let asker = request.asker.to_string();
    let entries = [
        PersistedReplyBlock::TurnAuthor {
            user_id: asker.clone(),
        },
        PersistedReplyBlock::AskedPrivately(AskedPrivately {
            origin_message_id: request.origin_message_id.clone(),
            reach,
        }),
    ];
    let blocks = serde_json::to_string(&entries).map_err(|e| {
        AppError::internal(format!(
            "the private question's markers could not be encoded: {e}"
        ))
    })?;
    let params = AddMessageParams {
        tenant_id: request.asker_tenant,
        conversation_id,
        user_id: &asker,
        role: "user",
        content: &origin.content,
        token_count: None,
        finish_reason: None,
        prompt_tokens: None,
        model: None,
        content_blocks: Some(&blocks),
        // The asker's own words, with nothing they quoted.
        transport_policy: TransportPolicy::AnyTransport,
        channel_type: Some(surface),
        about_user_id: None,
        turn_attempted_write: None,
        answered_by: None,
        ai_consent_sources: &[],
    };
    let question = chat
        .add_message_about(&params, &CarriedReads::default())
        .await?;
    // Their own words never count as unread for them.
    if let Err(e) = chat
        .mark_conversation_read(
            conversation_id,
            &asker,
            request.asker_tenant,
            Some(&question.id),
        )
        .await
    {
        warn!(error = %e, "answer privately: the read marker did not move past the question");
    }
    Ok(question)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn question(role: &str, content: &str, author: &str) -> MessageRecord {
        MessageRecord {
            id: "m-1".to_owned(),
            conversation_id: "room".to_owned(),
            role: role.to_owned(),
            content: content.to_owned(),
            token_count: None,
            prompt_tokens: None,
            model: None,
            finish_reason: None,
            content_blocks: Some(json!([{ "type": "turn_author", "user_id": author }]).to_string()),
            created_at: Timestamp::now().to_rfc3339(),
            transport_policy: TransportPolicy::AnyTransport,
            channel_type: Some("web".to_owned()),
            about_user_id: None,
            turn_attempted_write: None,
            answered_by: None,
            ai_consent_sources: Vec::new(),
        }
    }

    /// Only a question the asker typed is asked again: never another
    /// participant's, a reply, a command or a tapped suggestion, each of
    /// which a second turn would answer or run twice.
    #[test]
    fn only_a_question_the_asker_typed_is_asked_again() {
        assert!(
            typed_by(
                &question("user", "what should I ride tomorrow?", "coach"),
                "coach"
            ),
            "bug: the asker's own question was refused"
        );
        for (row, what) in [
            (
                question("user", "what should I ride?", "athlete"),
                "another participant's question",
            ),
            (question("assistant", "ride easy", "coach"), "a reply"),
            (question("user", "/plan show", "coach"), "a command"),
            (question("user", "ex:0:0", "coach"), "a tapped suggestion"),
            (question("user", "   ", "coach"), "a blank message"),
        ] {
            assert!(
                !typed_by(&row, "coach"),
                "bug: {what} is asked again privately"
            );
        }
    }

    /// A question asked privately with its marker naming `origin`.
    fn asked_for(role: &str, origin: &str) -> MessageRecord {
        let blocks = serde_json::to_string(&[
            PersistedReplyBlock::TurnAuthor {
                user_id: "coach".to_owned(),
            },
            PersistedReplyBlock::AskedPrivately(AskedPrivately {
                origin_message_id: origin.to_owned(),
                reach: PrivateReach::App,
            }),
        ])
        .unwrap();
        MessageRecord {
            content_blocks: Some(blocks),
            ..question(role, "what should I ride tomorrow?", "coach")
        }
    }

    /// A repeat is told it was asked only by the question asked for its own
    /// message: never by one asked for another message, nor by a question
    /// typed in the place, nor by a reply.
    #[test]
    fn only_the_question_asked_for_the_message_answers_a_repeat() {
        assert!(
            asks_again(&asked_for("user", "m-room"), "m-room"),
            "bug: the question asked for the message is not found"
        );
        for (row, what) in [
            (
                asked_for("user", "m-other"),
                "the question asked for another message",
            ),
            (
                question("user", "what should I ride tomorrow?", "coach"),
                "a question typed in the place",
            ),
            (asked_for("assistant", "m-room"), "a reply"),
        ] {
            assert!(
                !asks_again(&row, "m-room"),
                "bug: {what} is taken for the message's question"
            );
        }
    }
}
