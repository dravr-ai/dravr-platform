// ABOUTME: answer_privately is offered exactly where a question can be asked again privately, and dispatch agrees (carnet#2048)
// ABOUTME: A room, an athlete thread and an unreached thread offer it; Home, outside callers, platform turns and support sessions do not

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The trigger half of carnet#2048's private answer: the chat-only tool that
//! asks the asker's stored message again in their private place.
//!
//! Every case builds the turn's surface the way the chat pipeline builds it —
//! the turn's offer decided once ([`PrivateAskOffer::of_turn`]) inside the
//! turn's own scopes, bound to the listing and to the executor — and lists
//! and calls through the loopback surface a headless agent uses, so the
//! listing and the dispatch are read from one value. The server's private
//! asker is replaced by a recording one: these suites pin where the tool is
//! offered and what reaches the asker, not what the asker does with it
//! (`answer_privately_test`).

#![cfg(all(feature = "client-messaging", feature = "client-chat"))]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use embacle_tool_host::{ToolOutcome, ToolSurface};
use pierre_auth::auth::ImpersonationGrant;
use pierre_chat_pipeline::stages::turn_tools::{ToolLoading, TurnTools};
use pierre_chat_pipeline::{ToolSessionTurn, TurnOrigin};
use pierre_core::models::{ConversationTurnId, TenantId};
use pierre_core::permissions::scopes::OAuthScope;
use pierre_core::transport::Transport;
use pierre_mcp_server::mcp::resources::tool_surface::{HostedToolBridge, TurnToolSurface};
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_providers::ai_scope;
use pierre_services::admin_ops;
use pierre_tool_runtime::chat_catalogue::{OfferedTo, SwitchedOff, TurnListing, TurnReaders};
use pierre_tool_runtime::coach_seat::{MemberReads, TurnSeat};
use pierre_tool_runtime::context::{TurnAsk, SUPPORT_SESSION, TURN_ASK, TURN_DIRECT_MESSAGE};
use pierre_tool_runtime::guardian::TENANT_DISABLED_ERROR_CODE;
use pierre_tool_runtime::implementations::answer_privately::PrivateAskOffer;
use pierre_tool_runtime::private_asker::{
    AskPrivately, PrivateAskOutcome, PrivateAsker, PrivatePlace,
};
use pierre_tool_runtime::protocol::UniversalRequest;
use pierre_tool_runtime::runtime::ToolRuntime;
use pierre_tool_runtime::tool_access::{self, Caller, CallerRole, Withheld};
use serde_json::{json, Value};
use uuid::Uuid;

use crate::common;
use crate::helpers::coach_roster_fixtures::{
    coach, coached_group, group_agent, join, person, Person,
};

/// The message every asking turn answers.
const QUESTION: &str = "question-1";

/// The tool, by the name the model calls it.
const ANSWER_PRIVATELY_TOOL: &str = "answer_privately";

/// The argument the coach of a one-athlete room asks about its athlete with.
const ROOMS_ATHLETE_ARGUMENT: &str = "about_the_rooms_athlete";

/// A [`PrivateAsker`] that records each request and answers that the
/// question is asked, in the coach's lane when the call asked for it.
///
/// It stands in for the server's asker, which writes into Home and starts a
/// turn there: what these cases read is whether a call reaches the asker at
/// all, and with what.
#[derive(Default)]
struct RecordingAsker {
    asked: Mutex<Vec<AskPrivately>>,
}

impl RecordingAsker {
    fn asked(&self) -> Vec<AskPrivately> {
        self.asked.lock().unwrap().clone()
    }
}

#[async_trait]
impl PrivateAsker for RecordingAsker {
    async fn ask_privately(&self, request: AskPrivately) -> PrivateAskOutcome {
        let place = if request.to_lane {
            PrivatePlace::Lane
        } else {
            PrivatePlace::Home
        };
        self.asked.lock().unwrap().push(request);
        PrivateAskOutcome::Asked(place)
    }
}

/// A coach of a room with one athlete, a room of two, and each member's
/// copy of the rooms and Home.
struct Fixture {
    resources: Arc<ServerContext>,
    asker: Arc<RecordingAsker>,
    coach: Person,
    athlete: Person,
    /// The coach's copy of the room whose one athlete is `athlete`.
    coach_solo_room: String,
    /// The athlete's copy of that room, filed under the coach's tenant as a
    /// bound room's row is filed under its bot's.
    athlete_room: String,
    /// The coach's copy of a room of two athletes.
    coach_pair_room: String,
    /// The coach's Home.
    coach_home: String,
}

impl Fixture {
    async fn new() -> Self {
        let resources = common::create_test_server_resources().await.unwrap();
        let asker = Arc::new(RecordingAsker::default());
        let shared: Arc<dyn PrivateAsker> = asker.clone();
        assert!(
            resources.mcp.private_asker.set(shared).is_ok(),
            "test setup bug: the context already holds a private asker"
        );
        let tag = Uuid::new_v4();
        let coach = coach(&resources, &format!("coach-{tag}@example.com"), "Coach").await;
        let athlete = person(&resources, &format!("ath-{tag}@example.com"), "Alex").await;
        let other = person(&resources, &format!("other-{tag}@example.com"), "Bea").await;
        let agent = group_agent(&resources, &coach).await;
        let solo = coached_group(&resources, coach.tenant, coach.id, &agent, "Solo").await;
        join(&resources, solo, athlete.id, athlete.tenant, true).await;
        let pair = coached_group(&resources, coach.tenant, coach.id, &agent, "Pair").await;
        join(&resources, pair, athlete.id, athlete.tenant, true).await;
        join(&resources, pair, other.id, other.tenant, true).await;
        let room = |user: Uuid, group: Uuid| {
            let resources = Arc::clone(&resources);
            let tenant = coach.tenant;
            let agent = agent.clone();
            async move {
                resources
                    .common
                    .repos
                    .chat
                    .create_conversation(
                        &user.to_string(),
                        tenant,
                        "Room",
                        "mock-model",
                        Some(&agent),
                        Some(&group.to_string()),
                    )
                    .await
                    .unwrap()
                    .id
            }
        };
        let coach_solo_room = room(coach.id, solo).await;
        let athlete_room = room(athlete.id, solo).await;
        let coach_pair_room = room(coach.id, pair).await;
        let coach_home = common::own_conversation(&resources, coach.id, coach.tenant).await;
        Self {
            resources,
            asker,
            coach,
            athlete,
            coach_solo_room,
            athlete_room,
            coach_pair_room,
            coach_home,
        }
    }
}

/// One turn, as the pipeline knows it when it builds the turn's surface.
#[derive(Clone)]
struct Turn<'fx> {
    sender: &'fx Person,
    conversation: &'fx str,
    /// The tenant the conversation's row is filed under.
    conversation_tenant: TenantId,
    seat: TurnSeat,
    ask: Option<TurnAsk>,
    support: Option<ImpersonationGrant>,
    transport: Transport,
    switched_off: SwitchedOff,
}

impl<'fx> Turn<'fx> {
    /// A turn `sender` typed in the app, in `conversation` filed under
    /// `conversation_tenant`, on `seat`.
    fn typed(
        sender: &'fx Person,
        conversation: &'fx str,
        conversation_tenant: TenantId,
        seat: TurnSeat,
    ) -> Self {
        Self {
            sender,
            conversation,
            conversation_tenant,
            seat,
            ask: Some(TurnAsk {
                turn_id: Uuid::new_v4().to_string(),
                user_message_id: Some(QUESTION.to_owned()),
                asked_privately: false,
            }),
            support: None,
            transport: Transport::WebApp,
            switched_off: SwitchedOff::default(),
        }
    }
}

/// Who reads what `turn` writes, as the pipeline reads it.
async fn readers(fx: &Fixture, turn: &Turn<'_>) -> (TurnReaders, bool) {
    let repos = &fx.resources.common.repos;
    let row = repos
        .chat
        .get_conversation(
            turn.conversation,
            &turn.sender.id.to_string(),
            turn.conversation_tenant,
        )
        .await
        .unwrap()
        .expect("test setup bug: the sender reads the conversation");
    let direct = row.group_id.is_none();
    (
        TurnReaders::of_turn(repos, &row, direct, turn.sender.id).await,
        direct,
    )
}

/// `turn`'s offer, decided inside its scopes as the pipeline decides it.
fn offer_of(
    runtime: &dyn ToolRuntime,
    turn: &Turn<'_>,
    readers: TurnReaders,
) -> Option<PrivateAskOffer> {
    TURN_ASK.sync_scope(turn.ask.clone(), || {
        SUPPORT_SESSION.sync_scope(turn.support.clone(), || {
            PrivateAskOffer::of_turn(runtime, turn.seat, readers)
        })
    })
}

/// The loopback surface of `turn`, bound to `offer` as the pipeline binds it.
async fn surface_with(
    fx: &Fixture,
    turn: &Turn<'_>,
    offer: Option<PrivateAskOffer>,
) -> TurnToolSurface {
    let (_, direct) = readers(fx, turn).await;
    let runtime: Arc<dyn ToolRuntime> = fx.resources.clone();
    let bridge = HostedToolBridge::new(true, fx.resources.mcp.tool_registry.clone(), runtime);
    let user = turn.sender.id.to_string();
    let grant = OAuthScope::self_grant();
    let built = ai_scope::serve_over(turn.transport, async {
        TURN_ASK.sync_scope(turn.ask.clone(), || {
            SUPPORT_SESSION.sync_scope(turn.support.clone(), || {
                bridge.turn_surface(
                    &TurnTools::new(
                        ToolSessionTurn {
                            user_id: &user,
                            tenant_id: turn.sender.tenant,
                            conversation_tenant_id: turn.conversation_tenant,
                            conversation_id: turn.conversation,
                            turn_id: ConversationTurnId(Uuid::new_v4()),
                            turn_agent_id: None,
                            budget: 16,
                            seat: turn.seat,
                            switched_off: &turn.switched_off,
                            grant: &grant,
                            role: CallerRole::default(),
                            origin: TurnOrigin::Athlete,
                        },
                        ToolLoading::AllLoaded,
                    )
                    .with_private_ask(offer),
                )
            })
        })
    });
    TURN_DIRECT_MESSAGE.scope(Some(direct), built).await
}

/// The loopback surface of `turn`, with the offer the turn makes.
async fn surface(fx: &Fixture, turn: &Turn<'_>) -> TurnToolSurface {
    let (readers, _) = readers(fx, turn).await;
    let offer = offer_of(fx.resources.as_ref(), turn, readers);
    surface_with(fx, turn, offer).await
}

/// What `turn` lists of `answer_privately`: `None` when it is not listed,
/// else whether it takes the lane's argument.
async fn listed(fx: &Fixture, turn: &Turn<'_>) -> Option<bool> {
    surface(fx, turn)
        .await
        .list_tools()
        .await
        .into_iter()
        .find(|tool| tool.name == ANSWER_PRIVATELY_TOOL)
        .map(|tool| tool.input_schema["properties"][ROOMS_ATHLETE_ARGUMENT].is_object())
}

async fn call(surface: &TurnToolSurface, args: Value) -> ToolOutcome {
    surface.call(ANSWER_PRIVATELY_TOOL, &args).await
}

fn asked_in(outcome: &ToolOutcome, place: &str) -> bool {
    !outcome.is_error
        && outcome
            .structured
            .as_ref()
            .is_some_and(|answer| answer["status"] == "asked" && answer["place"] == place)
}

#[tokio::test]
async fn a_room_an_athlete_thread_and_an_unreached_thread_offer_it_and_reach_the_asker() {
    let fx = Fixture::new().await;
    for turn in [
        Turn::typed(
            &fx.athlete,
            &fx.athlete_room,
            fx.coach.tenant,
            TurnSeat::Subject,
        ),
        Turn::typed(
            &fx.coach,
            &fx.coach_pair_room,
            fx.coach.tenant,
            TurnSeat::Coach,
        ),
        Turn::typed(
            &fx.coach,
            &fx.coach_home,
            fx.coach.tenant,
            TurnSeat::AthleteThread,
        ),
        Turn::typed(
            &fx.coach,
            &fx.coach_home,
            fx.coach.tenant,
            TurnSeat::UnreachedThread,
        ),
    ] {
        assert_eq!(
            listed(&fx, &turn).await,
            Some(false),
            "bug: {:?} in {} must offer answer_privately, without the lane",
            turn.seat,
            turn.conversation
        );
        let answer = call(&surface(&fx, &turn).await, json!({})).await;
        assert!(
            asked_in(&answer, "home"),
            "bug: {:?} must be asked in Home: {}",
            turn.seat,
            answer.text
        );
    }
    let asked = fx.asker.asked();
    assert_eq!(asked.len(), 4, "bug: each turn asks once: {asked:?}");
    let athletes = &asked[0];
    assert_eq!(
        athletes.asker, fx.athlete.id,
        "bug: the question is asked for someone other than its sender"
    );
    assert_eq!(
        athletes.asker_tenant, fx.athlete.tenant,
        "bug: the private place is the asker's own tenant's, never the room's"
    );
    assert_eq!(
        athletes.origin_conversation_tenant, fx.coach.tenant,
        "bug: the room's message is read under another tenant than the room's"
    );
    assert_eq!(
        athletes.origin_conversation_id, fx.athlete_room,
        "bug: the ask names another conversation than the room asked in"
    );
    assert_eq!(
        athletes.origin_message_id, QUESTION,
        "bug: the ask names another message than the turn's question"
    );
    assert!(!athletes.to_lane, "bug: a member asked for a lane");
}

#[tokio::test]
async fn the_askers_home_offers_it_not_and_refuses_it_by_name() {
    let fx = Fixture::new().await;
    let home = Turn::typed(
        &fx.coach,
        &fx.coach_home,
        fx.coach.tenant,
        TurnSeat::Subject,
    );

    assert_eq!(
        listed(&fx, &home).await,
        None,
        "bug: the asker's Home answers them itself"
    );
    let refused = call(&surface(&fx, &home).await, json!({})).await;
    assert!(refused.is_error, "bug: Home ran answer_privately");

    // The dispatch chokepoint refuses it too, called by name past the
    // listing: the in-process executor of the same turn, bound to its offer.
    let runtime: Arc<dyn ToolRuntime> = fx.resources.clone();
    let user = fx.coach.id.to_string();
    let grant = OAuthScope::self_grant();
    let switched_off = SwitchedOff::default();
    let request = UniversalRequest {
        tool_name: ANSWER_PRIVATELY_TOOL.to_owned(),
        parameters: json!({}),
        user_id: user.clone(),
        protocol: "chat".to_owned(),
        tenant_id: Some(fx.coach.tenant.to_string()),
    };
    let answer = ai_scope::serve_over(Transport::WebApp, async {
        let executor = TURN_ASK.sync_scope(home.ask.clone(), || {
            TurnTools::new(
                ToolSessionTurn {
                    user_id: &user,
                    tenant_id: fx.coach.tenant,
                    conversation_tenant_id: fx.coach.tenant,
                    conversation_id: &fx.coach_home,
                    turn_id: ConversationTurnId(Uuid::new_v4()),
                    turn_agent_id: None,
                    budget: 16,
                    seat: TurnSeat::Subject,
                    switched_off: &switched_off,
                    grant: &grant,
                    role: CallerRole::default(),
                    origin: TurnOrigin::Athlete,
                },
                ToolLoading::AllLoaded,
            )
            .with_private_ask(offer_of(runtime.as_ref(), &home, TurnReaders::CallerAlone))
            .executor(Arc::clone(&runtime))
        });
        TURN_DIRECT_MESSAGE
            .scope(Some(true), executor.execute_tool(request))
            .await
    })
    .await
    .unwrap();
    assert!(
        !answer.success,
        "bug: dispatch ran a tool the turn offers not"
    );
    assert_eq!(
        answer.result.unwrap()["reason"],
        "not_offered",
        "bug: dispatch must refuse it by name"
    );
    assert_eq!(
        fx.asker.asked().len(),
        0,
        "bug: a refused call reached the asker"
    );
}

#[tokio::test]
async fn a_platform_turn_and_a_question_asked_privately_offer_it_not() {
    let fx = Fixture::new().await;
    let room = Turn::typed(
        &fx.athlete,
        &fx.athlete_room,
        fx.coach.tenant,
        TurnSeat::Subject,
    );
    let platform = Turn {
        ask: Some(TurnAsk {
            turn_id: Uuid::new_v4().to_string(),
            user_message_id: None,
            asked_privately: false,
        }),
        transport: Transport::PlatformJob,
        ..room.clone()
    };
    let passed_on = Turn {
        ask: Some(TurnAsk {
            turn_id: Uuid::new_v4().to_string(),
            user_message_id: Some(QUESTION.to_owned()),
            asked_privately: true,
        }),
        ..room.clone()
    };
    for (case, turn) in [
        ("a platform turn", platform),
        ("a question asked privately", passed_on),
    ] {
        assert_eq!(listed(&fx, &turn).await, None, "bug: {case} lists it");
        let refused = call(&surface(&fx, &turn).await, json!({})).await;
        assert!(refused.is_error, "bug: {case} ran it: {}", refused.text);
    }
    assert_eq!(fx.asker.asked().len(), 0, "bug: a refused call was asked");
}

#[tokio::test]
async fn a_support_session_offers_it_not_nor_any_export() {
    let fx = Fixture::new().await;
    let room = Turn::typed(
        &fx.athlete,
        &fx.athlete_room,
        fx.coach.tenant,
        TurnSeat::Subject,
    );
    let in_support = Turn {
        support: Some(ImpersonationGrant {
            session_id: Uuid::new_v4().to_string(),
            impersonator_id: Uuid::new_v4(),
        }),
        ..room.clone()
    };

    let names = |surface: TurnToolSurface| async move {
        surface
            .list_tools()
            .await
            .into_iter()
            .map(|tool| tool.name)
            .collect::<Vec<String>>()
    };
    let outside = names(surface(&fx, &room).await).await;
    let inside = names(surface(&fx, &in_support).await).await;
    for tool in [ANSWER_PRIVATELY_TOOL, "export_dossier"] {
        assert!(
            outside.iter().any(|name| name == tool),
            "bug: the member's own turn must offer {tool}: {outside:?}"
        );
        assert!(
            !inside.iter().any(|name| name == tool),
            "bug: a support session must not be offered {tool}: {inside:?}"
        );
    }
    let refused = call(&surface(&fx, &in_support).await, json!({})).await;
    assert!(refused.is_error, "bug: a support session ran it");
    assert_eq!(fx.asker.asked().len(), 0, "bug: a support session asked");
}

#[tokio::test]
async fn outside_the_app_no_caller_is_offered_it_or_may_call_it() {
    let fx = Fixture::new().await;
    let room = Turn::typed(
        &fx.athlete,
        &fx.athlete_room,
        fx.coach.tenant,
        TurnSeat::Subject,
    );
    let (readers, _) = readers(&fx, &room).await;
    let offer = offer_of(fx.resources.as_ref(), &room, readers);
    assert!(
        offer.is_some(),
        "test setup bug: the room's turn makes an offer"
    );
    let registry = &fx.resources.mcp.tool_registry;
    let tool = registry.get(ANSWER_PRIVATELY_TOOL).unwrap();
    let grant = OAuthScope::self_grant();

    for transport in [Transport::McpHttp, Transport::A2a, Transport::ApiKey] {
        let caller = Caller {
            role: CallerRole::default(),
            grant: &grant,
            transport: Some(transport),
            support_session: false,
            ceiling: None,
            package: None,
        };
        assert_eq!(
            tool_access::withheld(registry, ANSWER_PRIVATELY_TOOL, tool.as_ref(), &caller),
            Some(Withheld::Transport),
            "bug: {transport:?}'s tools/list offers answer_privately"
        );
        let listed = TurnListing::new(TurnSeat::Subject, SwitchedOff::default())
            .with_private_ask(offer.clone())
            .schemas(
                registry,
                OfferedTo {
                    transport: Some(transport),
                    grant: &grant,
                    role: CallerRole::default(),
                    readers,
                    member_reads: MemberReads::default(),
                },
                &fx.resources.common.config,
            );
        assert!(
            !listed
                .iter()
                .any(|schema| schema.name == ANSWER_PRIVATELY_TOOL),
            "bug: a chat turn served over {transport:?} lists answer_privately"
        );
        let refused = call(
            &surface_with(
                &fx,
                &Turn {
                    transport,
                    ..room.clone()
                },
                offer.clone(),
            )
            .await,
            json!({}),
        )
        .await;
        assert!(
            refused.is_error,
            "bug: a call served over {transport:?} ran answer_privately"
        );
    }
    assert_eq!(fx.asker.asked().len(), 0, "bug: an outside call was asked");
}

#[tokio::test]
async fn only_the_coach_of_a_one_athlete_room_is_offered_and_takes_the_lane() {
    let fx = Fixture::new().await;
    let solo = Turn::typed(
        &fx.coach,
        &fx.coach_solo_room,
        fx.coach.tenant,
        TurnSeat::Coach,
    );
    let pair = Turn::typed(
        &fx.coach,
        &fx.coach_pair_room,
        fx.coach.tenant,
        TurnSeat::Coach,
    );
    let member = Turn::typed(
        &fx.athlete,
        &fx.athlete_room,
        fx.coach.tenant,
        TurnSeat::Subject,
    );

    assert_eq!(
        listed(&fx, &solo).await,
        Some(true),
        "bug: the coach of a one-athlete room is not offered the lane"
    );
    assert_eq!(
        listed(&fx, &pair).await,
        Some(false),
        "bug: a room of two athletes offers the lane"
    );
    assert_eq!(
        listed(&fx, &member).await,
        Some(false),
        "bug: a member is offered the coach's lane"
    );

    let lane = json!({ ROOMS_ATHLETE_ARGUMENT: true });
    let refused = call(&surface(&fx, &member).await, lane.clone()).await;
    assert!(
        refused.is_error && refused.text.contains("lane_not_offered"),
        "bug: a member's call naming the lane must be refused: {}",
        refused.text
    );
    let refused = call(&surface(&fx, &pair).await, lane.clone()).await;
    assert!(
        refused.is_error && refused.text.contains("lane_not_offered"),
        "bug: a room of two athletes took the lane: {}",
        refused.text
    );
    let answer = call(&surface(&fx, &solo).await, lane).await;
    assert!(asked_in(&answer, "lane"), "bug: {}", answer.text);
    let asked = fx.asker.asked();
    assert_eq!(
        asked.len(),
        1,
        "bug: only the coach's call is asked: {asked:?}"
    );
    assert!(asked[0].to_lane, "bug: the coach's lane was not asked for");
}

#[tokio::test]
async fn a_turn_asks_once_whichever_of_its_executors_calls() {
    let fx = Fixture::new().await;
    let room = Turn::typed(
        &fx.athlete,
        &fx.athlete_room,
        fx.coach.tenant,
        TurnSeat::Subject,
    );
    let (readers, _) = readers(&fx, &room).await;
    let offer = offer_of(fx.resources.as_ref(), &room, readers);
    // The pipeline's own surface and the loopback's share one offer.
    let first = surface_with(&fx, &room, offer.clone()).await;
    let second = surface_with(&fx, &room, offer).await;

    let asked = call(&first, json!({})).await;
    let again = call(&first, json!({})).await;
    let elsewhere = call(&second, json!({})).await;

    assert!(asked_in(&asked, "home"), "bug: {}", asked.text);
    // An identical repeat on the same executor is answered by the turn's
    // repeated-call pointer before the body runs, or meets the latch.
    assert!(
        (again.is_error && again.text.contains("already_called"))
            || again.text.contains("\"repeated_call\":true"),
        "bug: a second call on the turn was neither refused nor pointed at the first: {}",
        again.text
    );
    assert!(
        !asked_in(&again, "home") && !asked_in(&again, "lane"),
        "bug: a second call on the turn reports asking again: {}",
        again.text
    );
    // The other surface runs under a turn id of its own, which no pointer
    // serves: only the offer the two share stops its call.
    assert!(
        elsewhere.is_error && elsewhere.text.contains("already_called"),
        "bug: a second call on the turn, from another executor, must be refused: {}",
        elsewhere.text
    );
    assert_eq!(
        fx.asker.asked().len(),
        1,
        "bug: one turn asked privately more than once"
    );
}

#[tokio::test]
async fn switched_off_for_the_user_it_is_neither_offered_nor_run() {
    let fx = Fixture::new().await;
    admin_ops::set_user_tool_override(
        fx.resources.agent.database.repositories(),
        fx.athlete.id,
        ANSWER_PRIVATELY_TOOL,
        false,
        None,
        Some("carnet#2048".to_owned()),
    )
    .await
    .unwrap();
    let switched_off = SwitchedOff::resolve(
        fx.resources.tool_selection(),
        fx.athlete.tenant,
        fx.athlete.id,
    )
    .await;
    assert!(
        switched_off.contains(ANSWER_PRIVATELY_TOOL),
        "test setup bug: the user's override must switch it off"
    );
    let room = Turn {
        switched_off,
        ..Turn::typed(
            &fx.athlete,
            &fx.athlete_room,
            fx.coach.tenant,
            TurnSeat::Subject,
        )
    };

    assert_eq!(
        listed(&fx, &room).await,
        None,
        "bug: a tool switched off for the user is listed"
    );
    // Past the listing, dispatch refuses it as it refuses any tool switched
    // off for the caller.
    let unlisted = Turn {
        switched_off: SwitchedOff::default(),
        ..room.clone()
    };
    let refused = call(&surface(&fx, &unlisted).await, json!({})).await;
    assert!(
        refused.is_error && refused.text.contains(TENANT_DISABLED_ERROR_CODE),
        "bug: dispatch ran a tool switched off for the user: {}",
        refused.text
    );
    assert_eq!(
        fx.asker.asked().len(),
        0,
        "bug: a switched-off call was asked"
    );
}
