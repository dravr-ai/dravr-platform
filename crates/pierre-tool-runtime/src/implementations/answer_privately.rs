// ABOUTME: answer_privately — a question this conversation cannot answer is asked again in its asker's private place (carnet#2048)
// ABOUTME: The turn's offer of the tool, read alike by its listing and its dispatch, and the turn's one call of it

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # Answering privately (carnet#2048)
//!
//! A group's room, a coach's thread about one athlete, or a thread whose
//! athlete the coach no longer reaches cannot answer everything asked there:
//! the asker's own training, their roster, an athlete they coach. This tool
//! asks the message the asker sent again, on their behalf, in their private
//! place, through the server's [`PrivateAsker`]: their Home, or, for the coach
//! of a one-athlete room asking about its athlete, their lane in that room.
//! What the asker reads where they asked is the agent's one line saying where.
//!
//! The turn decides once whether it offers the tool ([`PrivateAskOffer::of_turn`]),
//! and that one value is bound to the turn's listing and to every executor of
//! the turn, as the clean-room writer is (`clean_room::TurnWriter`): the
//! listing offers the tool, and `about_the_rooms_athlete`, exactly where
//! dispatch takes a call (carnet#1511 I7), and the executors share its one
//! call. It is offered when all of these hold:
//!
//! - the turn answers a message its sender sent ([`TurnAsk::user_message_id`]);
//!   a turn the platform composed stores none;
//! - that message was not itself asked privately ([`TurnAsk::asked_privately`]),
//!   so a question is passed on once;
//! - the turn runs in no admin's support session;
//! - the runtime has a [`PrivateAsker`];
//! - it was asked where others read the reply (a group's room, from any
//!   seat), or in a coach's thread about one athlete, reached or not: never in
//!   the asker's Home or direct message, which answers them itself.
//!
//! The access predicate keeps the tool to Dravr's own surfaces
//! ([`ToolReach::AppOnly`](crate::security::ToolReach::AppOnly)), so `/mcp`,
//! A2A and an API key's turn are never offered it, and the per-tool switch
//! takes it out as it takes out any tool.

use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use async_trait::async_trait;
use dravr_tronc::mcp::schema::{Tool, ToolResponse};
use dravr_tronc::mcp::tool::{McpTool, ToolCapabilities, ToolContext};
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::TenantId;
use pierre_mcp_schema::{JsonSchema, PropertySchema, ToolSchema};
use pierre_tools_core::ToolResult;
use serde::Serialize;
use serde_json::{json, Value};
use tokio::task::futures::TaskLocalFuture;
use tracing::info;

use crate::annotations::{annotations, Effect, Reach};
use crate::chat_catalogue::TurnReaders;
use crate::coach_seat::TurnSeat;
use crate::context::{ToolExecutionContext, TurnAsk, SUPPORT_SESSION, TURN_ASK};
use crate::conversions::{
    answers_with, object_schema, ok_typed, tool_definition, tool_result_to_response,
};
use crate::private_asker::{AskPrivately, PrivateAskOutcome, PrivateAsker, PrivatePlace};
use crate::read_subject::DataClass;
use crate::runtime::ToolRuntime;
use crate::security::RuntimeTool;
use crate::tool_data::ToolData;

/// The tool's name, as the listing, the dispatch and its per-tool switch name
/// it. A group chat's reply its room may not read follows the same switch.
pub const ANSWER_PRIVATELY_TOOL: &str = "answer_privately";

/// The argument the coach of a one-athlete room asks about its athlete with.
///
/// Not `athlete`: a room strips that argument from every tool, and a thread
/// the coach no longer reaches withholds every tool declaring it.
pub(crate) const ROOMS_ATHLETE_ARGUMENT: &str = "about_the_rooms_athlete";

/// `error_code` of every refusal the tool answers with.
const NOT_ASKED_ERROR_CODE: &str = "not_asked_privately";

/// One turn's offer of `answer_privately`, and its one call.
///
/// Built once per turn ([`Self::of_turn`]) and cloned onto the turn's listing
/// and onto every executor of the turn, the pipeline's own and a loopback
/// session's, so whichever takes the call first spends it.
#[derive(Debug, Clone)]
pub struct PrivateAskOffer {
    /// The caller coaches the room's one athlete, so the listing offers
    /// [`ROOMS_ATHLETE_ARGUMENT`] and dispatch takes it.
    lane: bool,
    /// Whether the turn's one call was made.
    taken: Arc<AtomicBool>,
}

/// What decides a turn's offer, read from the turn.
#[derive(Debug, Clone, Copy)]
struct OfferedOn<'turn> {
    /// The runtime has a [`PrivateAsker`].
    asker: bool,
    /// The turn runs in an admin's support session.
    support_session: bool,
    /// The message the turn answers.
    ask: Option<&'turn TurnAsk>,
    /// The seat the turn's tools run on.
    seat: TurnSeat,
    /// Who reads what the turn writes.
    readers: TurnReaders,
}

impl PrivateAskOffer {
    /// The offer of the chat turn running here, or `None` when it makes none.
    ///
    /// The turn runs on `seat`, where `readers` read its reply, over
    /// `runtime`. The message the turn answers and the support session it runs in are
    /// read from the task-locals the turn scopes around itself
    /// ([`TURN_ASK`], [`SUPPORT_SESSION`]), so the turn's listings and its
    /// executors, all built inside it, read one decision.
    #[must_use]
    pub fn of_turn(
        runtime: &dyn ToolRuntime,
        seat: TurnSeat,
        readers: TurnReaders,
    ) -> Option<Self> {
        let ask = TURN_ASK.try_with(Clone::clone).ok().flatten();
        offered_lane(OfferedOn {
            asker: runtime.private_asker().is_some(),
            support_session: SUPPORT_SESSION.try_with(Option::is_some).unwrap_or(false),
            ask: ask.as_ref(),
            seat,
            readers,
        })
        .map(Self::new)
    }

    /// An offer not yet called, with the lane's argument when `lane`.
    fn new(lane: bool) -> Self {
        Self {
            lane,
            taken: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Take the turn's one call: `false` once it was taken.
    fn take(&self) -> bool {
        !self.taken.swap(true, Ordering::AcqRel)
    }
}

/// Whether a turn offers the tool: `Some(lane)` when it does, `lane` naming
/// whether it offers [`ROOMS_ATHLETE_ARGUMENT`] too.
fn offered_lane(turn: OfferedOn<'_>) -> Option<bool> {
    let open_question = turn
        .ask
        .is_some_and(|ask| ask.user_message_id.is_some() && !ask.asked_privately);
    if !turn.asker || turn.support_session || !open_question {
        return None;
    }
    // A coach's thread about one athlete answers neither the coach's own
    // training nor another athlete, whether the coach still reaches its
    // athlete or not; anywhere else, only where others read the reply.
    let in_thread = matches!(
        turn.seat,
        TurnSeat::AthleteThread | TurnSeat::UnreachedThread
    );
    if turn.seat == TurnSeat::NoTools || (!in_thread && turn.readers == TurnReaders::CallerAlone) {
        return None;
    }
    Some(!in_thread && turn.readers == TurnReaders::CoachedRoomOfOne)
}

/// The listing's half of the offer, exactly as dispatch takes a call.
///
/// `answer_privately` stays in `schemas` only when the turn offers it, and
/// keeps [`ROOMS_ATHLETE_ARGUMENT`] only on the lane's offer.
pub(crate) fn narrow_listing(offer: Option<&PrivateAskOffer>, schemas: &mut Vec<ToolSchema>) {
    schemas.retain_mut(|schema| {
        if schema.name != ANSWER_PRIVATELY_TOOL {
            return true;
        }
        let Some(offer) = offer else {
            return false;
        };
        if !offer.lane {
            withhold_rooms_athlete(&mut schema.input_schema);
        }
        true
    });
}

/// Remove [`ROOMS_ATHLETE_ARGUMENT`] from a tool's input schema.
fn withhold_rooms_athlete(schema: &mut JsonSchema) {
    if let Some(properties) = &mut schema.properties {
        properties.remove(ROOMS_ATHLETE_ARGUMENT);
    }
    if let Some(required) = &mut schema.required {
        required.retain(|name| name != ROOMS_ATHLETE_ARGUMENT);
    }
}

tokio::task_local! {
    /// The offer of the turn the in-flight tool call answers, scoped by the
    /// dispatch chokepoint around each tool body from the offer its executor
    /// was bound to. Absent, or `None`, on every call no such turn made.
    static TURN_OFFER: Option<PrivateAskOffer>;
}

/// Run a tool body with `offer` as its turn's offer.
///
/// `None` for an executor bound to none, which also hides the offer of any
/// call around it.
pub(crate) fn with_offer<F: Future>(
    offer: Option<PrivateAskOffer>,
    body: F,
) -> TaskLocalFuture<Option<PrivateAskOffer>, F> {
    TURN_OFFER.scope(offer, body)
}

/// Where the asker's question is answered, in the answer the model reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AnsweredIn {
    /// The asker's Home.
    Home,
    /// The coach's lane in the room asked in.
    Lane,
}

impl AnsweredIn {
    /// The place `place` names.
    const fn of(place: PrivatePlace) -> Self {
        match place {
            PrivatePlace::Home => Self::Home,
            PrivatePlace::Lane => Self::Lane,
        }
    }

    /// The place, as the model's one line names it.
    const fn words(self) -> &'static str {
        match self {
            Self::Home => "Home",
            Self::Lane => "your lane",
        }
    }
}

/// Whether this call asked the question, or an earlier one had.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AskedStatus {
    /// This call asked it.
    Asked,
    /// An earlier call for the same message asked it.
    AlreadyAsked,
}

/// What `answer_privately` answers with when the question is asked.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct AnswerPrivatelyResult {
    /// Whether this call asked it.
    pub status: AskedStatus,
    /// Where it is answered.
    pub place: AnsweredIn,
    /// What the reply here says.
    pub reply: String,
}

/// `answer_privately`: ask the asker's message again in their private place.
#[derive(Debug)]
pub struct AnswerPrivatelyTool;

#[async_trait]
impl McpTool<dyn ToolRuntime> for AnswerPrivatelyTool {
    fn definition(&self) -> Tool {
        let mut properties = HashMap::new();
        // Named by literal, as the tool's name is: the catalogue checks read
        // its properties off this call.
        properties.insert(
            "about_the_rooms_athlete".to_owned(),
            PropertySchema {
                property_type: "boolean".to_owned(),
                description: Some(
                    "true when the coach asks about this room's athlete: answered in their lane \
                     here, not Home."
                        .to_owned(),
                ),
                ..Default::default()
            },
        );
        // Named by literal: the catalogue checks read the tool's name off
        // this call, never a constant.
        answers_with::<AnswerPrivatelyResult>(tool_definition(
            "answer_privately",
            "Answer the person privately: their message is asked again in their private place, \
             which reads what this conversation cannot. Call it when what they asked cannot be \
             answered here but can be there, then reply in one line saying so, with none of the \
             data.",
            object_schema(properties, None),
            annotations("Answer privately", Effect::ReadOnly, Reach::Internal),
        ))
    }

    fn capabilities(&self) -> ToolCapabilities {
        ToolCapabilities::REQUIRES_AUTH | ToolCapabilities::REQUIRES_TENANT
    }

    async fn execute(
        &self,
        state: &Arc<dyn ToolRuntime>,
        ctx: &ToolContext,
        args: Value,
    ) -> ToolResponse {
        let context = ToolExecutionContext::from_tronc(state, ctx);
        tool_result_to_response(answer(&context, &args).await)
    }
}

/// The call `context` makes with `args`: refused where the turn offers no
/// private ask, else asked once.
async fn answer(context: &ToolExecutionContext, args: &Value) -> AppResult<ToolResult> {
    let rooms_athlete = rooms_athlete_argument(args)?;
    let in_support_session = SUPPORT_SESSION.try_with(Option::is_some).unwrap_or(false);
    let offer = TURN_OFFER
        .try_with(Clone::clone)
        .ok()
        .flatten()
        .filter(|_| !in_support_session);
    let (Some(offer), Some(asker)) = (offer, context.resources.private_asker()) else {
        return Ok(not_offered());
    };
    let Some(request) = request_of(context, rooms_athlete == Some(true))? else {
        return Ok(not_offered());
    };
    if rooms_athlete.is_some() && !offer.lane {
        return Ok(lane_not_offered());
    }
    ask(asker.as_ref(), &offer, request).await
}

/// [`ROOMS_ATHLETE_ARGUMENT`] as the call gives it: `None` when absent.
///
/// # Errors
///
/// `InvalidInput` when it is given and not a boolean.
fn rooms_athlete_argument(args: &Value) -> AppResult<Option<bool>> {
    match args.get(ROOMS_ATHLETE_ARGUMENT) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(value)) => Ok(Some(*value)),
        Some(_) => Err(AppError::invalid_input(format!(
            "{ROOMS_ATHLETE_ARGUMENT} is true or false"
        ))),
    }
}

/// The request `context`'s turn makes: its asker, under their own tenant, and
/// the message they sent where they sent it. `None` when the call answers no
/// message of theirs, or was asked privately already, or names no
/// conversation.
///
/// # Errors
///
/// `PermissionDenied` when the call carries no tenant.
fn request_of(context: &ToolExecutionContext, to_lane: bool) -> AppResult<Option<AskPrivately>> {
    let Some(origin_message_id) = context
        .turn_ask
        .as_ref()
        .filter(|ask| !ask.asked_privately)
        .and_then(|ask| ask.user_message_id.clone())
    else {
        return Ok(None);
    };
    // The asker's own tenant, which their private place lives under; never
    // the conversation's, which in a bound messaging room is the bot's.
    let asker_tenant = TenantId::from_uuid(context.require_tenant()?);
    let Some((conversation_id, conversation_tenant)) = context.conversation_ref() else {
        return Ok(None);
    };
    Ok(Some(AskPrivately {
        asker: context.user_id,
        asker_tenant,
        origin_message_id,
        origin_conversation_id: conversation_id.to_owned(),
        origin_conversation_tenant: conversation_tenant,
        to_lane,
    }))
}

/// Ask `request` through `asker`, as the turn's one call under `offer`.
async fn ask(
    asker: &dyn PrivateAsker,
    offer: &PrivateAskOffer,
    request: AskPrivately,
) -> AppResult<ToolResult> {
    if !offer.take() {
        return Ok(already_called());
    }
    let (asker_id, origin) = (request.asker, request.origin_message_id.clone());
    let outcome = asker.ask_privately(request).await;
    info!(asker = %asker_id, origin_message_id = %origin, outcome = ?outcome, "answer_privately: asked");
    match outcome {
        PrivateAskOutcome::Asked(place) => asked(AskedStatus::Asked, place),
        PrivateAskOutcome::AlreadyAsked(place) => asked(AskedStatus::AlreadyAsked, place),
        PrivateAskOutcome::Refused(why) => Ok(refused(
            "not_asked",
            &format!(
                "It was not asked privately: {why}. Say in one line that it is not answered \
                 here, with none of the data."
            ),
        )),
    }
}

/// The answer to a question asked in `place`.
fn asked(status: AskedStatus, place: PrivatePlace) -> AppResult<ToolResult> {
    let place = AnsweredIn::of(place);
    ok_typed(
        ANSWER_PRIVATELY_TOOL,
        AnswerPrivatelyResult {
            status,
            place,
            reply: format!(
                "Answering them privately in {}; reply with one line saying so, with none of \
                 the data.",
                place.words()
            ),
        },
    )
}

/// The refusal of a call on a turn that does not offer the tool.
fn not_offered() -> ToolResult {
    refused(
        "not_offered",
        "'answer_privately' is not offered on this turn. Answer what can be answered here, or \
         say what is not shared here.",
    )
}

/// The refusal of [`ROOMS_ATHLETE_ARGUMENT`] from anyone but the coach of a
/// one-athlete room.
fn lane_not_offered() -> ToolResult {
    refused(
        "lane_not_offered",
        &format!(
            "'{ROOMS_ATHLETE_ARGUMENT}' is taken only from the coach of a room with one \
             athlete. Call 'answer_privately' without it."
        ),
    )
}

/// The refusal of a second call on one turn.
fn already_called() -> ToolResult {
    refused(
        "already_called",
        "'answer_privately' already ran for this message. Do not call it again: reply from its \
         first answer.",
    )
}

/// A refusal the model reads, `reason` naming which.
fn refused(reason: &str, message: &str) -> ToolResult {
    ToolResult::error(json!({
        "error_code": NOT_ASKED_ERROR_CODE,
        "reason": reason,
        "error": message,
    }))
}

/// Factory for the tools of the `conversation` category.
#[must_use]
pub fn create_conversation_tools() -> Vec<Box<dyn RuntimeTool>> {
    vec![Box::new(AnswerPrivatelyTool)]
}

// No security label: it reads no one's data, and deletes or changes none.
// What it writes is the asker's own question, into their own private place,
// where the turn that answers it runs every gate again (carnet#2048). Once it
// is asked, a repeat or a re-run of the call writes nothing: the asker's claim
// on the message keeps it to one question, and that question tells the repeat
// where it went. Kept in Dravr's own app:
// nothing outside it holds a private place.
crate::declare_security!(
    AnswerPrivatelyTool => empty ; app_only,
    reads: ToolData::of(DataClass::NoSubject, &[]),
);

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use uuid::Uuid;

    use super::*;

    /// A [`PrivateAsker`] that records each request and answers `outcome`.
    ///
    /// The production asker writes into a database and starts a turn; the
    /// tool's own rules — one call, its arguments, what each outcome tells
    /// the model — are what these tests read, so the fake stands in for it.
    /// The server suite `answer_privately_tool_test` runs the tool through
    /// the dispatch chokepoint.
    struct RecordingAsker {
        outcome: PrivateAskOutcome,
        asked: Mutex<Vec<AskPrivately>>,
    }

    impl RecordingAsker {
        fn answering(outcome: PrivateAskOutcome) -> Self {
            Self {
                outcome,
                asked: Mutex::new(Vec::new()),
            }
        }

        fn asked(&self) -> Vec<AskPrivately> {
            self.asked.lock().unwrap().clone()
        }
    }

    #[async_trait]
    impl PrivateAsker for RecordingAsker {
        async fn ask_privately(&self, request: AskPrivately) -> PrivateAskOutcome {
            self.asked.lock().unwrap().push(request);
            self.outcome.clone()
        }
    }

    fn request(to_lane: bool) -> AskPrivately {
        AskPrivately {
            asker: Uuid::new_v4(),
            asker_tenant: TenantId::generate(),
            origin_message_id: "msg-1".to_owned(),
            origin_conversation_id: "room-1".to_owned(),
            origin_conversation_tenant: TenantId::generate(),
            to_lane,
        }
    }

    fn stored(asked_privately: bool) -> TurnAsk {
        TurnAsk {
            turn_id: Uuid::new_v4().to_string(),
            user_message_id: Some("msg-1".to_owned()),
            asked_privately,
        }
    }

    fn on(ask: Option<&TurnAsk>, seat: TurnSeat, readers: TurnReaders) -> OfferedOn<'_> {
        OfferedOn {
            asker: true,
            support_session: false,
            ask,
            seat,
            readers,
        }
    }

    fn content(result: &ToolResult) -> &Value {
        &result.content
    }

    #[test]
    fn a_room_and_a_coachs_threads_offer_it_and_the_askers_own_conversation_does_not() {
        let ask = stored(false);
        for (seat, readers) in [
            (TurnSeat::Subject, TurnReaders::GroupRoom),
            (TurnSeat::Coach, TurnReaders::CoachedRoom),
            (TurnSeat::Subject, TurnReaders::Others),
            (TurnSeat::AthleteThread, TurnReaders::CallerAlone),
            (TurnSeat::UnreachedThread, TurnReaders::CallerAlone),
        ] {
            assert_eq!(
                offered_lane(on(Some(&ask), seat, readers)),
                Some(false),
                "bug: {seat:?} where {readers:?} read the reply must offer it, without the lane"
            );
        }
        assert_eq!(
            offered_lane(on(Some(&ask), TurnSeat::Subject, TurnReaders::CallerAlone)),
            None,
            "bug: the asker's Home answers them itself"
        );
        assert_eq!(
            offered_lane(on(Some(&ask), TurnSeat::NoTools, TurnReaders::GroupRoom)),
            None,
            "bug: a turn offered no tool is offered this one"
        );
    }

    #[test]
    fn only_the_coach_of_a_one_athlete_room_is_offered_the_lane() {
        let ask = stored(false);
        assert_eq!(
            offered_lane(on(
                Some(&ask),
                TurnSeat::Coach,
                TurnReaders::CoachedRoomOfOne
            )),
            Some(true),
            "bug: the coach of a one-athlete room must be offered the lane"
        );
        assert_eq!(
            offered_lane(on(Some(&ask), TurnSeat::Coach, TurnReaders::CoachedRoom)),
            Some(false),
            "bug: a room of several athletes has no lane"
        );
    }

    #[test]
    fn no_stored_question_a_passed_on_one_a_support_session_or_no_asker_offers_nothing() {
        let (seat, readers) = (TurnSeat::Subject, TurnReaders::GroupRoom);
        let platform = TurnAsk {
            turn_id: Uuid::new_v4().to_string(),
            user_message_id: None,
            asked_privately: false,
        };
        let passed_on = stored(true);
        let open = stored(false);
        for (case, turn) in [
            ("a platform turn", on(Some(&platform), seat, readers)),
            ("no turn at all", on(None, seat, readers)),
            (
                "a question asked privately",
                on(Some(&passed_on), seat, readers),
            ),
            (
                "a support session",
                OfferedOn {
                    support_session: true,
                    ..on(Some(&open), seat, readers)
                },
            ),
            (
                "a runtime without an asker",
                OfferedOn {
                    asker: false,
                    ..on(Some(&open), seat, readers)
                },
            ),
        ] {
            assert_eq!(
                offered_lane(turn),
                None,
                "bug: {case} must not be offered answer_privately"
            );
        }
    }

    fn listed(name: &str, with_lane: bool) -> ToolSchema {
        let tool = AnswerPrivatelyTool.definition();
        let mut schema = ToolSchema {
            name: name.to_owned(),
            description: tool.description,
            input_schema: serde_json::from_value(tool.input_schema).unwrap(),
            annotations: None,
            output_schema: None,
            execution: None,
        };
        if !with_lane {
            withhold_rooms_athlete(&mut schema.input_schema);
        }
        schema
    }

    fn takes_lane(schema: &ToolSchema) -> bool {
        schema
            .input_schema
            .properties
            .as_ref()
            .is_some_and(|properties| properties.contains_key(ROOMS_ATHLETE_ARGUMENT))
    }

    #[test]
    fn the_listing_keeps_the_tool_and_its_lane_exactly_as_the_offer_says() {
        let lane = PrivateAskOffer::new(true);
        let home = PrivateAskOffer::new(false);
        let mut none = vec![listed(ANSWER_PRIVATELY_TOOL, true), listed("other", true)];
        narrow_listing(None, &mut none);
        assert_eq!(
            none.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(),
            ["other"],
            "bug: a turn with no offer lists the tool"
        );

        let mut homes = vec![listed(ANSWER_PRIVATELY_TOOL, true)];
        narrow_listing(Some(&home), &mut homes);
        assert_eq!(homes.len(), 1, "bug: an offer must list the tool");
        assert!(
            !takes_lane(&homes[0]),
            "bug: only the lane's offer lists {ROOMS_ATHLETE_ARGUMENT}"
        );

        let mut lanes = vec![listed(ANSWER_PRIVATELY_TOOL, true)];
        narrow_listing(Some(&lane), &mut lanes);
        assert!(
            takes_lane(&lanes[0]),
            "bug: the lane's offer must list {ROOMS_ATHLETE_ARGUMENT}"
        );
    }

    #[tokio::test]
    async fn a_turn_asks_once_and_a_second_call_asks_nothing() {
        let asker = RecordingAsker::answering(PrivateAskOutcome::Asked(PrivatePlace::Home));
        let offer = PrivateAskOffer::new(false);
        let loopback = offer.clone();

        let first = ask(&asker, &offer, request(false)).await.unwrap();
        let second = ask(&asker, &loopback, request(false)).await.unwrap();

        assert!(!first.is_error, "bug: the first call is refused: {first:?}");
        assert_eq!(content(&first)["status"], "asked", "{first:?}");
        assert_eq!(content(&first)["place"], "home", "{first:?}");
        assert!(
            second.is_error,
            "bug: a second call on the same turn, from another executor, must be refused"
        );
        assert_eq!(content(&second)["reason"], "already_called", "{second:?}");
        assert_eq!(
            asker.asked().len(),
            1,
            "bug: the turn asked privately more than once"
        );
    }

    #[tokio::test]
    async fn each_outcome_tells_the_model_where_and_nothing_more() {
        for (outcome, status, place, words) in [
            (
                PrivateAskOutcome::Asked(PrivatePlace::Lane),
                "asked",
                "lane",
                "your lane",
            ),
            (
                PrivateAskOutcome::AlreadyAsked(PrivatePlace::Home),
                "already_asked",
                "home",
                "Home",
            ),
        ] {
            let asker = RecordingAsker::answering(outcome);
            let answer = ask(&asker, &PrivateAskOffer::new(true), request(true))
                .await
                .unwrap();
            assert_eq!(content(&answer)["status"], status, "{answer:?}");
            assert_eq!(content(&answer)["place"], place, "{answer:?}");
            assert_eq!(
                content(&answer)["reply"],
                format!(
                    "Answering them privately in {words}; reply with one line saying so, with \
                     none of the data."
                ),
                "bug: the reply line must name the place and no data"
            );
        }

        let refusing = RecordingAsker::answering(PrivateAskOutcome::Refused(
            "the asker has no private place".to_owned(),
        ));
        let refused = ask(&refusing, &PrivateAskOffer::new(false), request(false))
            .await
            .unwrap();
        assert!(refused.is_error, "bug: a refusal must read as one");
        assert_eq!(content(&refused)["reason"], "not_asked", "{refused:?}");
        assert!(
            content(&refused)["error"]
                .as_str()
                .is_some_and(|error| error.contains("not answered here")),
            "bug: a refusal must say it is not answered here: {refused:?}"
        );
    }

    #[tokio::test]
    async fn the_request_reaches_the_asker_as_built() {
        let asker = RecordingAsker::answering(PrivateAskOutcome::Asked(PrivatePlace::Lane));
        let sent = request(true);
        ask(&asker, &PrivateAskOffer::new(true), sent.clone())
            .await
            .unwrap();
        let received = asker.asked();
        assert_eq!(received.len(), 1, "bug: the asker was not asked once");
        assert_eq!(
            received[0].asker_tenant, sent.asker_tenant,
            "bug: the asker's own tenant did not reach the asker"
        );
        assert_eq!(
            received[0].origin_conversation_tenant, sent.origin_conversation_tenant,
            "bug: the room's tenant did not reach the asker"
        );
        assert!(received[0].to_lane, "bug: the lane was not asked for");
    }

    #[test]
    fn the_lane_argument_is_a_boolean_or_absent() {
        assert_eq!(
            rooms_athlete_argument(&json!({})).unwrap(),
            None,
            "bug: an absent lane argument reads as given"
        );
        assert_eq!(
            rooms_athlete_argument(&json!({ ROOMS_ATHLETE_ARGUMENT: null })).unwrap(),
            None,
            "bug: a null lane argument reads as given"
        );
        assert_eq!(
            rooms_athlete_argument(&json!({ ROOMS_ATHLETE_ARGUMENT: true })).unwrap(),
            Some(true),
            "bug: a true lane argument is not read as true"
        );
        assert!(
            rooms_athlete_argument(&json!({ ROOMS_ATHLETE_ARGUMENT: "yes" })).is_err(),
            "bug: a non-boolean lane argument must be refused"
        );
    }

    #[tokio::test]
    async fn a_call_outside_a_turn_offering_it_is_refused_by_name() {
        let answer = with_offer(None, async { TURN_OFFER.try_with(Clone::clone) }).await;
        assert!(
            matches!(answer, Ok(None)),
            "bug: an executor bound to no offer must hide any offer around it"
        );
        assert_eq!(
            content(&not_offered())["reason"],
            "not_offered",
            "bug: the refusal must say the tool is not offered"
        );
    }
}
