// ABOUTME: Closes a chat turn that ended without a reply, by writing the localized interrupted notice on its thread
// ABOUTME: Shared by the in-app send route and the messaging dispatcher, which both write into the personal thread

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The row that closes a turn which produced no reply.
//!
//! A turn that stored the sender's question and then ended without an answer
//! — refused by the LLM health gate, failed mid-turn, dropped by the shutdown
//! drain — leaves that question unanswered on the thread, and a reload reads
//! it as a reply still on its way for as long as the turn watchdog allows.
//! The localized `messaging.turn_interrupted` notice, stored as the
//! assistant's reply with finish reason `interrupted`, closes it instead.
//! A turn refused because no LLM tier answers gets
//! `messaging.turn_unavailable`: "send it again" is the wrong advice for a
//! turn that would be refused the same way (carnet#1709).
//!
//! The thread may be the athlete's personal one, which the app and their
//! messaging DM both write into (carnet#840), so both surfaces close their
//! failed turns here, the same way (carnet#1362). Only the transcript is
//! written: what a surface tells its own channel is that surface's business.

use pierre_chat_pipeline::stages::persistence::{
    answers_question, asked_privately, persist_assistant_response,
};
use pierre_chat_pipeline::turn_stop::TurnStop;
use pierre_chat_pipeline::TurnOrigin;
use pierre_contremaitre::messaging_strings::{KEY_TURN_INTERRUPTED, KEY_TURN_UNAVAILABLE};
use pierre_core::errors::{AppError, ErrorCode};
use pierre_core::models::{AddMessageParams, MessageRecord, TenantId};
use pierre_core::transport::TransportPolicy;
use tracing::warn;

use crate::mcp::resources::ServerContext;

/// The thread a turn ran on, as the notice is written into it.
pub(crate) struct TurnThread<'a> {
    /// Server resources: the chat and group repositories, the strings registry.
    pub(crate) resources: &'a ServerContext,
    /// The conversation the turn's question was stored in.
    pub(crate) conversation_id: &'a str,
    /// The participant whose turn it was.
    pub(crate) user_id: String,
    /// The tenant the conversation lives under.
    pub(crate) tenant_id: TenantId,
}

/// Why a turn ended without a reply, as the notice that closes it says it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FailedTurn {
    /// Cut short or failed mid-turn: sending the question again may work.
    Interrupted,
    /// Refused because the service behind the reply is unavailable: the LLM
    /// health gate while no tier answers, a provider that timed out, a chain
    /// whose last tier is out of quota or credit. Sending the question again
    /// at once would end the same way.
    Unavailable,
}

impl FailedTurn {
    /// The failure `error` is: `Unavailable` for the codes the health gate and
    /// an unavailable provider answer with — a chain whose every tier is out
    /// of quota or credit comes back as its last tier's `ExternalRateLimited`
    /// while the health status still reads `Healthy` — and `Interrupted` for
    /// anything else.
    pub(crate) fn of(error: &AppError) -> Self {
        if matches!(
            error.code,
            ErrorCode::ResourceUnavailable | ErrorCode::ExternalRateLimited
        ) {
            Self::Unavailable
        } else {
            Self::Interrupted
        }
    }

    /// The messaging string that words this failure.
    const fn notice_key(self) -> &'static str {
        match self {
            Self::Interrupted => KEY_TURN_INTERRUPTED,
            Self::Unavailable => KEY_TURN_UNAVAILABLE,
        }
    }
}

/// How far back from the conversation's tail the reply to a known question
/// is looked for: as far as a stop is (`turn_stop::recent_rows`), past the
/// tool rounds and other participants' rows that land after a question.
const ANSWER_SCAN_ROWS: i64 = 200;

/// Close a failed turn whose question is on file.
///
/// The question is the one the turn stored, which `stop` holds, or, for a
/// recorded turn answering a question an earlier write put on file,
/// `stored`: a turn refused before it reached that question — a quota —
/// still leaves it on the thread. A turn refused before anything was stored
/// — a quota, a thread that could not be reopened — has nothing on file to
/// close.
pub(crate) async fn close_failed_turn(
    thread: &TurnThread<'_>,
    stop: &TurnStop,
    stored: Option<&str>,
    why: FailedTurn,
    locale: &str,
) {
    let Some(question) = stop
        .question()
        .map(|question| question.id.as_str())
        .or(stored)
    else {
        return;
    };
    close_turn_unless_answered(thread, Some(question), why, locale).await;
}

/// Write the interrupted notice unless the turn answering `question` — or,
/// with none named, the thread's latest message — is already answered
/// ([`turn_already_answered`]).
///
/// When an answer already landed (the turn ended inside its post-persist
/// stages), nothing is written: the answer is there.
pub(crate) async fn close_unanswered_turn(
    thread: &TurnThread<'_>,
    question: Option<&str>,
    locale: &str,
) {
    close_turn_unless_answered(thread, question, FailedTurn::Interrupted, locale).await;
}

async fn close_turn_unless_answered(
    thread: &TurnThread<'_>,
    question: Option<&str>,
    why: FailedTurn,
    locale: &str,
) {
    if turn_already_answered(thread, question).await {
        return;
    }
    write_notice(thread, why, locale).await;
}

/// Whether the turn answering `question` already has its reply.
///
/// A question asked privately (carnet#2048) is answered only by the reply
/// whose answer key names it: a routine's post or a DM's reply landing in
/// the same thread meanwhile is never taken for it. Any other turn reads as
/// answered when the conversation's latest message is an assistant reply.
///
/// An unreadable conversation counts as unanswered: writing a notice next
/// to an answer is a duplicate line, leaving a question with nothing is the
/// silence this exists to end.
pub(crate) async fn turn_already_answered(thread: &TurnThread<'_>, question: Option<&str>) -> bool {
    let chat = thread.resources.common.repos.chat.as_ref();
    let tail = if question.is_some() {
        ANSWER_SCAN_ROWS
    } else {
        1
    };
    let rows = match chat
        .get_recent_messages(
            thread.conversation_id,
            &thread.user_id,
            thread.tenant_id,
            tail,
            TransportPolicy::FirstPartyOnly,
        )
        .await
    {
        Ok(rows) => rows,
        Err(e) => {
            warn!(error = %e, conversation_id = thread.conversation_id, "could not read the interrupted turn's conversation; writing the notice anyway");
            return false;
        }
    };
    match question {
        Some(id) if !rows.iter().any(|row| row.id == id) => {
            older_question_answered(thread, id, &rows).await
        }
        _ => answered_among(&rows, question),
    }
}

/// [`turn_already_answered`] for a question older than the tail read: one
/// asked privately is answered by a row among those read whose answer key
/// names it, any other by the latest one.
async fn older_question_answered(
    thread: &TurnThread<'_>,
    id: &str,
    rows: &[MessageRecord],
) -> bool {
    match thread
        .resources
        .common
        .repos
        .chat
        .get_message(
            thread.conversation_id,
            &thread.user_id,
            thread.tenant_id,
            id,
        )
        .await
    {
        Ok(Some(question)) => answered_in(&question, rows),
        Ok(None) => latest_is_a_reply(rows),
        Err(e) => {
            warn!(error = %e, conversation_id = thread.conversation_id, "could not read the interrupted turn's question; writing the notice anyway");
            false
        }
    }
}

/// Whether, among `rows` (oldest first), the turn answering `question` has
/// its reply ([`answered_in`]); with no question among them, whether the
/// latest row is an assistant reply.
fn answered_among(rows: &[MessageRecord], question: Option<&str>) -> bool {
    question
        .and_then(|id| rows.iter().find(|row| row.id == id))
        .map_or_else(|| latest_is_a_reply(rows), |asked| answered_in(asked, rows))
}

/// Whether `question`'s reply is among `rows` (oldest first): for a question
/// asked privately, a row whose answer key names it; for any other, the
/// latest row is an assistant reply.
fn answered_in(question: &MessageRecord, rows: &[MessageRecord]) -> bool {
    if asked_privately(question).is_some() {
        rows.iter().any(|row| answers_question(row, &question.id))
    } else {
        latest_is_a_reply(rows)
    }
}

/// Whether the latest of `rows` (oldest first) is an assistant reply.
fn latest_is_a_reply(rows: &[MessageRecord]) -> bool {
    rows.last().is_some_and(|row| row.role == "assistant")
}

/// Persist the localized notice for `why` as the assistant's reply. The
/// finish reason is `interrupted` either way: it says the row is a notice,
/// not an answer, which is all a reader of the thread acts on.
async fn write_notice(thread: &TurnThread<'_>, why: FailedTurn, locale: &str) {
    let repos = &thread.resources.common.repos;
    let notice = thread
        .resources
        .mcp
        .messaging_strings_registry
        .get(why.notice_key(), locale);
    let params = AddMessageParams {
        tenant_id: thread.tenant_id,
        conversation_id: thread.conversation_id,
        user_id: &thread.user_id,
        role: "assistant",
        content: &notice,
        token_count: None,
        finish_reason: Some("interrupted"),
        prompt_tokens: None,
        model: None,
        content_blocks: None,
        // Platform text that quotes nothing the turn read.
        transport_policy: TransportPolicy::AnyTransport,
        channel_type: None,
        about_user_id: None,
        turn_attempted_write: None,
        answered_by: None,
        ai_consent_sources: &[],
    };
    if let Err(e) = persist_assistant_response(
        repos.chat.as_ref(),
        repos.groups.as_ref(),
        &params,
        thread.tenant_id,
        // The notice closes a turn the athlete sent and is waiting on.
        TurnOrigin::Athlete,
    )
    .await
    {
        warn!(error = %e, conversation_id = thread.conversation_id, "the interrupted-turn notice could not be written; the question stays unanswered on file");
    }
}

#[cfg(test)]
mod tests {
    use dravr_tronc::dates::Timestamp;
    use pierre_core::errors::{AppError, ErrorCode};
    use pierre_core::models::{
        AnswerTo, AskedPrivately, MessageRecord, PersistedReplyBlock, PrivateReach,
    };
    use pierre_core::transport::TransportPolicy;

    use super::{answered_among, answered_in, FailedTurn};

    fn row(id: &str, role: &str, markers: &[PersistedReplyBlock]) -> MessageRecord {
        MessageRecord {
            id: id.to_owned(),
            conversation_id: "home".to_owned(),
            role: role.to_owned(),
            content: "words".to_owned(),
            token_count: None,
            prompt_tokens: None,
            model: None,
            finish_reason: None,
            content_blocks: (!markers.is_empty())
                .then(|| serde_json::to_string(markers).expect("test setup bug: markers encode")),
            created_at: Timestamp::now().to_rfc3339(),
            transport_policy: TransportPolicy::AnyTransport,
            channel_type: None,
            about_user_id: None,
            turn_attempted_write: None,
            answered_by: None,
            ai_consent_sources: Vec::new(),
        }
    }

    fn private_question(id: &str) -> MessageRecord {
        row(
            id,
            "user",
            &[PersistedReplyBlock::AskedPrivately(AskedPrivately {
                origin_message_id: "origin".to_owned(),
                reach: PrivateReach::App,
            })],
        )
    }

    fn answer_to(id: &str, question: &str) -> MessageRecord {
        row(
            id,
            "assistant",
            &[PersistedReplyBlock::AnswerTo(AnswerTo {
                question_id: question.to_owned(),
            })],
        )
    }

    /// A post that lands in Home after a private question is never its
    /// answer; only the reply naming the question is (carnet#2048).
    #[test]
    fn a_private_question_is_answered_only_by_the_reply_naming_it() {
        let routine_post = row("post", "assistant", &[]);
        let rows = [private_question("q"), routine_post.clone()];
        assert!(
            !answered_among(&rows, Some("q")),
            "bug: a routine post landing after a private question was taken for its answer"
        );
        let rows = [private_question("q"), routine_post, answer_to("reply", "q")];
        assert!(
            answered_among(&rows, Some("q")),
            "bug: the reply naming the private question did not answer it"
        );
        let rows = [private_question("q"), answer_to("reply", "other")];
        assert!(
            !answered_among(&rows, Some("q")),
            "bug: a reply naming another question answered this one"
        );
    }

    /// A private question older than the rows read is answered by the reply
    /// naming it among them, wherever it sits, and by no other row.
    #[test]
    fn a_private_question_older_than_the_rows_read_is_answered_by_its_keyed_reply() {
        let question = private_question("q");
        let rows = [answer_to("reply", "q"), row("post", "assistant", &[])];
        assert!(
            answered_in(&question, &rows),
            "bug: the keyed reply among the rows read did not answer an older private question"
        );
        let rows = [row("post", "assistant", &[]), answer_to("reply", "other")];
        assert!(
            !answered_in(&question, &rows),
            "bug: a row not naming an older private question answered it"
        );
    }

    /// Any other question keeps the newest-row rule.
    #[test]
    fn a_question_typed_in_place_is_answered_by_the_latest_reply() {
        let rows = [row("q", "user", &[]), row("reply", "assistant", &[])];
        assert!(
            answered_among(&rows, Some("q")),
            "bug: a reply after a typed question did not answer it"
        );
        assert!(
            answered_among(&rows, None),
            "bug: the latest reply did not close an unnamed turn"
        );
        let rows = [row("reply", "assistant", &[]), row("q", "user", &[])];
        assert!(
            !answered_among(&rows, Some("q")),
            "bug: a typed question with no reply after it reads as answered"
        );
    }

    /// The health gate's refusal and a provider that is unavailable are
    /// worded as unavailable; every other failure keeps the interrupted
    /// notice, whose "send it again" is then the right advice.
    #[test]
    fn only_an_unavailable_service_is_worded_as_unavailable() {
        let refused = AppError::new(
            ErrorCode::ResourceUnavailable,
            "Our AI provider (anthropic) is temporarily unavailable.",
        );
        assert_eq!(FailedTurn::of(&refused), FailedTurn::Unavailable);

        // A chain whose every tier is out of quota or credit fails the turn
        // with its last tier's code while the health status reads `Healthy`.
        let exhausted = AppError::new(
            ErrorCode::ExternalRateLimited,
            "LLM provider rate limited or out of quota: credit balance exhausted",
        );
        assert_eq!(FailedTurn::of(&exhausted), FailedTurn::Unavailable);

        for error in [
            AppError::internal("a stage panicked"),
            AppError::invalid_input("malformed request"),
        ] {
            assert_eq!(FailedTurn::of(&error), FailedTurn::Interrupted);
        }
    }
}
