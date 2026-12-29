// ABOUTME: A messaging athlete who binds an agent hears its welcome as a card, its starters the buttons, after the confirmation
// ABOUTME: Drives /agent add, the proposal's numeric pick and a tapped command starter over a signed Telegram webhook

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

//! carnet#735 on the messaging surfaces.
//!
//! A channel gets the agent's welcome as one more message after the command's
//! answer. On a channel that draws buttons it is a card whose buttons are the
//! starters, each posting back what the app's chip posts — a `uc:`/`ex:`
//! postback well inside Telegram's 64-byte callback data — so a tap is
//! resolved and counted the same way (carnet#829). The same row is in the
//! thread, so the app draws the same buttons when the athlete opens the DM
//! there.
//!
//! A tapped starter that runs a command takes the road a typed command takes
//! on the channel: it is answered by the command, before the turn, and the
//! answer teaches the command to type next time.
//!
//! The proposal's "Reply with a number" is the messaging « Démarrer »: the pick
//! now binds the thread at once and the agent opens it, instead of the
//! selection waiting for the athlete's next message to reach the thread.

#[cfg(feature = "client-messaging")]
mod messaging_welcome {
    use std::slice;
    use std::sync::atomic::Ordering;
    use std::sync::Arc;

    use dravr_tronc::dates::{Elapsed, Timestamp};
    use serde_json::json;
    use serial_test::serial;
    use uuid::Uuid;

    use crate::common::create_test_server_resources_with_chat_provider;
    use crate::helpers::agent_fixtures::publish_catalogue_agent;
    use crate::helpers::command_e2e::{CommandE2e, Member, RoomE2e, RouterLlm};
    use pierre_contremaitre::messaging_strings::{DEFAULT_LOCALE, KEY_USE_CASES_NEXT_TIME};
    use pierre_core::models::agents::{AgentCategory, CreateAgentRequest};
    use pierre_core::models::groups::GroupRespondMode;
    use pierre_core::models::messaging::MessageContent;
    use pierre_core::models::onboarding::GuidedFlow;
    use pierre_core::models::{
        ActivityBuilder, PersistedReplyBlock, PostPurpose, SportType, AGENT_WELCOME_FINISH_REASON,
    };
    use pierre_database::repositories::{
        MessagingRepository, PendingAgentDraft, AGENT_PROPOSAL_ACTION,
    };

    use crate::helpers::notify_capture::{capture_notify, only};

    const TITLE: &str = "Tempo Agent";
    const STARTERS: [&str; 3] = [
        "Plan my tempo week",
        "Check my tempo pace",
        "How long should a tempo run be",
    ];

    async fn start() -> Arc<CommandE2e> {
        let llm = RouterLlm::new();
        let resources =
            create_test_server_resources_with_chat_provider(Arc::<RouterLlm>::clone(&llm))
                .await
                .unwrap();
        let e2e = CommandE2e::start(resources, llm).await;
        e2e.llm.set_turn_replies(&["OK."]);
        e2e
    }

    /// An agent the member authored, with a role and three examples.
    async fn tempo_agent(e2e: &CommandE2e, m: &Member) -> String {
        e2e.resources
            .common
            .repos
            .agents
            .create(
                m.user_id,
                m.home_tenant,
                &CreateAgentRequest {
                    title: TITLE.to_owned(),
                    description: Some("Tempo runs for the marathon build".to_owned()),
                    system_prompt: "You are a tempo coach.".to_owned(),
                    category: AgentCategory::Training,
                    tags: vec![],
                    sample_prompts: STARTERS.iter().map(|s| (*s).to_owned()).collect(),
                    startup_query: None,
                    data_requirements: None,
                    purpose: None,
                    when_to_use: None,
                    instructions: None,
                    example_inputs: None,
                    example_outputs: None,
                    success_criteria: None,
                    max_tool_iterations: None,
                },
            )
            .await
            .unwrap()
            .id
            .to_string()
    }

    /// A member with a forged DM session, and that session's id and thread.
    async fn primed_member(e2e: &CommandE2e) -> (Member, String, String) {
        let member = e2e.linked_member(false).await;
        e2e.send_dm(&member, "/status").await;
        let chat = member.channel_user_id.clone();
        let session = e2e
            .session_id(&member, member.home_tenant, &chat)
            .await
            .expect("the prime forges a DM session");
        let conversation = e2e
            .conversation_id(&member, member.home_tenant, &chat)
            .await
            .expect("the DM session has a thread");
        e2e.wait_outbound_for_session(&session, 1).await;
        (member, session, conversation)
    }

    async fn welcome_rows(e2e: &CommandE2e, m: &Member, conversation: &str) -> Vec<String> {
        e2e.resources
            .common
            .repos
            .chat
            .get_messages(conversation, &m.user_id.to_string(), m.home_tenant)
            .await
            .unwrap()
            .into_iter()
            .filter(|row| row.finish_reason.as_deref() == Some(AGENT_WELCOME_FINISH_REASON))
            .map(|row| row.content)
            .collect()
    }

    /// The postbacks the welcome row of `conversation` carries, slot by slot:
    /// the buttons a channel that draws them sends, and the app's chips.
    async fn welcome_postbacks(e2e: &CommandE2e, m: &Member, conversation: &str) -> Vec<String> {
        let row = e2e
            .resources
            .common
            .repos
            .chat
            .get_messages(conversation, &m.user_id.to_string(), m.home_tenant)
            .await
            .unwrap()
            .into_iter()
            .find(|row| row.finish_reason.as_deref() == Some(AGENT_WELCOME_FINISH_REASON))
            .expect("the agent welcomed the thread");
        let blocks: Vec<PersistedReplyBlock> = serde_json::from_str(
            row.content_blocks
                .as_deref()
                .expect("the welcome carries its starters"),
        )
        .unwrap();
        blocks
            .into_iter()
            .flat_map(|block| match block {
                PersistedReplyBlock::Actions { actions, .. } => {
                    actions.into_iter().map(|action| action.value).collect()
                }
                _ => Vec::new(),
            })
            .collect()
    }

    /// The welcome as Telegram gets it: a card, its body the greeting and no
    /// postback, its buttons the three starters the thread's row carries —
    /// those ranked from the athlete's state (carnet#828), Meet your team
    /// first while that first-run flow is open (carnet#1099) — then Change
    /// agent, which the first welcome alone offers (carnet#2200). The starters
    /// were counted as shown, since a tap can reach them.
    async fn assert_welcome_card(e2e: &CommandE2e, m: &Member, session: &str, conversation: &str) {
        let bodies = e2e.outbound_bodies_for_session(session).await;
        let types = e2e.outbound_types_for_session(session).await;
        let welcome = bodies.last().expect("the welcome was ledgered");
        assert_eq!(types.last().map(String::as_str), Some("card"), "{types:?}");
        assert!(welcome.contains(TITLE), "{welcome}");
        assert!(
            !welcome.contains("uc:") && !welcome.contains("ex:"),
            "{welcome}"
        );
        let postbacks = welcome_postbacks(e2e, m, conversation).await;
        assert_eq!(
            postbacks.len(),
            4,
            "three starters, then Change agent: {postbacks:?}"
        );
        assert_eq!(postbacks[3], "/agent", "{postbacks:?}");
        assert_eq!(
            postbacks[0], "uc:0:meet_team",
            "the open first-run flow leads, whatever the agent's domain (carnet#1099): {postbacks:?}"
        );
        assert!(
            !e2e.resources
                .common
                .repos
                .use_case_exposures
                .use_case_exposures(m.home_tenant, m.user_id)
                .await
                .unwrap()
                .is_empty(),
            "starters a tap can reach are counted as shown"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn agent_add_in_a_dm_sends_the_welcome_after_the_answer() {
        let e2e = start().await;
        let (member, session, conversation) = primed_member(&e2e).await;
        let agent = tempo_agent(&e2e, &member).await;
        let baseline = e2e.outbound_count_for_session(&session).await;

        e2e.send_dm(&member, &format!("/agent add {agent}")).await;

        e2e.wait_outbound_for_session(&session, baseline + 2).await;
        let bodies = e2e.outbound_bodies_for_session(&session).await;
        assert!(
            bodies
                .iter()
                .rev()
                .nth(1)
                .is_some_and(|reply| reply.contains(TITLE)),
            "the answer naming the agent precedes the welcome: {bodies:?}"
        );
        assert_welcome_card(&e2e, &member, &session, &conversation).await;
        let rows = welcome_rows(&e2e, &member, &conversation).await;
        assert_eq!(rows.len(), 1, "one welcome row in the DM thread");
        assert!(rows[0].contains(TITLE));
    }

    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn a_numeric_pick_binds_the_thread_and_the_agent_opens_it() {
        let e2e = start().await;
        let (member, session, conversation) = primed_member(&e2e).await;
        let agent = tempo_agent(&e2e, &member).await;
        let db: &dyn MessagingRepository = &*e2e.resources.common.repos.messaging;
        db.mark_agent_proposal_sent(
            e2e.bot_tenant,
            "telegram",
            &member.channel_user_id,
            slice::from_ref(&agent),
        )
        .await
        .unwrap();
        let baseline = e2e.outbound_count_for_session(&session).await;

        e2e.send_dm(&member, "1").await;

        let thread = e2e
            .resources
            .common
            .repos
            .chat
            .get_conversation(
                &conversation,
                &member.user_id.to_string(),
                member.home_tenant,
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            thread.agent_id.as_deref(),
            Some(agent.as_str()),
            "the pick binds the thread now, not on the next message"
        );
        e2e.wait_outbound_for_session(&session, baseline + 1).await;
        let rows = welcome_rows(&e2e, &member, &conversation).await;
        assert_eq!(rows.len(), 1, "the picked agent opened the thread");
        assert_welcome_card(&e2e, &member, &session, &conversation).await;
    }

    /// A numeric pick is a pick by hand: made once an activity is stored, it
    /// settles the offer to switch who leads (carnet#2207).
    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn a_numeric_pick_once_activities_are_in_settles_the_lead_offer() {
        let e2e = start().await;
        let (member, _, _) = primed_member(&e2e).await;
        let agent = tempo_agent(&e2e, &member).await;
        let repos = &e2e.resources.common.repos;
        let run = ActivityBuilder::new(
            "run-1",
            "Workout",
            SportType::Run,
            Timestamp::now() - Elapsed::days(1),
            3_600,
            "strava",
        )
        .build();
        repos
            .activity_cache
            .upsert_activities(
                member.user_id,
                &member.home_tenant,
                "strava",
                slice::from_ref(&run),
            )
            .await
            .unwrap();
        repos
            .messaging
            .mark_agent_proposal_sent(
                e2e.bot_tenant,
                "telegram",
                &member.channel_user_id,
                slice::from_ref(&agent),
            )
            .await
            .unwrap();

        e2e.send_dm(&member, "1").await;

        let settled = repos
            .platform_post_claims
            .platform_post_posted_at(
                member.home_tenant,
                member.user_id,
                PostPurpose::LeadOffer.as_str(),
            )
            .await
            .unwrap();
        assert!(
            settled.is_some(),
            "bug: an athlete who just picked their agent by number may be asked to change it"
        );
    }

    /// A tapped starter that runs a command is answered by the command on the
    /// channel's own road, before the turn: `uc:<slot>:about_me_more` runs
    /// `/pillars` — the walk opens, no model runs, nothing is stored for the
    /// pipeline — and the tap is counted, for the starter it was.
    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn a_tapped_command_starter_runs_its_command_through_the_channel() {
        let e2e = start().await;
        let (member, _session, conversation) = primed_member(&e2e).await;
        // Retire the intake the DM opened with, so the walk the command opens
        // is the only one in the thread.
        e2e.resources
            .common
            .repos
            .chat
            .set_conversation_onboarding_state(&conversation, None, member.home_tenant)
            .await
            .unwrap();
        let turns_before = e2e.llm.turn_calls.load(Ordering::SeqCst);
        let (events, _guard) = capture_notify();

        let outcome = e2e.send_dm(&member, "uc:1:about_me_more").await;

        assert_eq!(
            outcome.messages_stored(),
            0,
            "answered as a command, never stored for the pipeline"
        );
        let state = e2e
            .onboarding_state(&member, member.home_tenant, &member.channel_user_id)
            .await
            .expect("/pillars opened its walk");
        assert_eq!(state.flow, GuidedFlow::Pillars);
        assert_eq!(
            e2e.llm.turn_calls.load(Ordering::SeqCst),
            turns_before,
            "no model ran"
        );
        let tapped = only(&events, "suggestion.tapped");
        assert_eq!(tapped.field("use_case"), "about_me_more");
        assert_eq!(tapped.field("position"), "1");
        assert_eq!(tapped.field("source"), "state");
        assert_eq!(tapped.field("channel"), "telegram");
        // A tap stood for the command, so its reply teaches the command to
        // type next time, as a tapped command does in the app (carnet#830).
        // The member set no language, so they read the default one.
        let next_time = e2e.resources.mcp.messaging_strings_registry.render(
            KEY_USE_CASES_NEXT_TIME,
            DEFAULT_LOCALE,
            &["/pillars"],
        );
        assert!(next_time.contains("/pillars"), "{next_time:?}");
        e2e.wait_outbound_containing(&next_time, 1).await;
        let exposures = e2e
            .resources
            .common
            .repos
            .use_case_exposures
            .use_case_exposures(member.home_tenant, member.user_id)
            .await
            .unwrap();
        assert!(
            exposures
                .iter()
                .any(|e| e.use_case_id == "about_me_more" && e.tapped_at.is_some()),
            "the tap is recorded against the starter: {exposures:?}"
        );
    }

    /// "Yes, switch" on the offer to change who leads runs `/agent add` inside
    /// the turn, and the new agent still opens the thread on the channel, as
    /// after a typed command.
    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn a_tapped_lead_switch_delivers_the_new_agents_welcome() {
        let e2e = start().await;
        let (member, session, _) = primed_member(&e2e).await;
        let repos = &e2e.resources.common.repos;
        let publish = |title| {
            publish_catalogue_agent(
                repos,
                member.user_id,
                member.home_tenant,
                title,
                "You coach athletes.",
            )
        };
        // The offer names another agent than the one that leads, so one leads.
        let lead = publish("Mobility Agent").await;
        publish("Road Running Agent").await;
        repos
            .tenants
            .set_selected_agent(member.home_tenant, member.user_id, Some(&lead.to_string()))
            .await
            .unwrap();
        let baseline = e2e.outbound_count_for_session(&session).await;

        e2e.send_dm(&member, "lo:yes:road-running-agent").await;

        // The confirmation, then the welcome.
        e2e.wait_outbound_for_session(&session, baseline + 2).await;
        let types = e2e.outbound_types_for_session(&session).await;
        assert_eq!(
            types.last().map(String::as_str),
            Some("card"),
            "bug: the new agent's welcome never reached the channel: {types:?}"
        );
        let bodies = e2e.outbound_bodies_for_session(&session).await;
        let welcome = bodies.last().expect("the welcome was ledgered");
        assert!(welcome.contains("Road Running Agent"), "{welcome}");
    }

    /// Regression: an agent's "Change agent" quick reply runs `/agent` inside
    /// the turn, and its list reached the channel as text ending "tap an
    /// agent" with nothing to tap. The tap answers with the card a typed
    /// `/agent` does.
    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn a_tapped_change_agent_reply_lists_the_agents_as_buttons() {
        let e2e = start().await;
        let (member, session, _) = primed_member(&e2e).await;
        tempo_agent(&e2e, &member).await;
        let baseline = e2e.outbound_count_for_session(&session).await;
        e2e.llm
            .set_turn_replies(&["Tap to choose.\n\n```dravr-actions\n[\"Change agent\"]\n```"]);
        e2e.send_dm(&member, "Who else could answer me here?").await;
        // The words: the button's card has no body, which the count leaves out.
        e2e.wait_outbound_for_session(&session, baseline + 1).await;
        let turns_before = e2e.llm.turn_calls.load(Ordering::SeqCst);

        e2e.send_dm(&member, "qr:0:Change agent").await;

        e2e.wait_outbound_for_session(&session, baseline + 2).await;
        let offered = e2e.adapters.sends().iter().any(|message| {
            matches!(&message.content, MessageContent::Card { actions, .. }
                if actions.iter().any(|action| action.value == "qr:0:Change agent"))
        });
        assert!(offered, "bug: the reply never offered the button tapped");
        let types = e2e.outbound_types_for_session(&session).await;
        assert_eq!(
            types.last().map(String::as_str),
            Some("card"),
            "bug: the agents came with nothing to tap: {types:?}"
        );
        let bodies = e2e.outbound_bodies_for_session(&session).await;
        let list = bodies.last().expect("the list was ledgered");
        assert!(list.contains(TITLE), "bug: not the agents' list: {list}");
        assert_eq!(
            e2e.llm.turn_calls.load(Ordering::SeqCst),
            turns_before,
            "bug: the tap reached the model"
        );
    }

    /// Regression: the pick never spent the proposal, so every later bare
    /// number was another pick. With the pick now rebinding the thread and
    /// posting a welcome at once, the agent's own "how many gels did you
    /// take?" answered with "2" switched the thread to the proposal's second
    /// agent mid-conversation. Once picked, a bare number is conversation.
    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn a_second_bare_number_after_the_pick_reaches_the_model() {
        let e2e = start().await;
        let (member, session, conversation) = primed_member(&e2e).await;
        let picked = tempo_agent(&e2e, &member).await;
        let other = e2e
            .seed_coach_agent(member.user_id, member.home_tenant, "Gel Agent")
            .await
            .id
            .to_string();
        let db: &dyn MessagingRepository = &*e2e.resources.common.repos.messaging;
        db.mark_agent_proposal_sent(
            e2e.bot_tenant,
            "telegram",
            &member.channel_user_id,
            &[picked.clone(), other],
        )
        .await
        .unwrap();
        let baseline = e2e.outbound_count_for_session(&session).await;
        e2e.send_dm(&member, "1").await;
        // The pick's confirmation is not ledgered; its welcome is.
        e2e.wait_outbound_for_session(&session, baseline + 1).await;
        let turns_before = e2e.llm.turn_calls.load(Ordering::SeqCst);

        e2e.send_dm(&member, "2").await;

        assert!(
            e2e.wait_llm_turns(turns_before + 1).await,
            "the second number is a coaching turn, not a pick"
        );
        let thread = e2e
            .resources
            .common
            .repos
            .chat
            .get_conversation(
                &conversation,
                &member.user_id.to_string(),
                member.home_tenant,
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            thread.agent_id.as_deref(),
            Some(picked.as_str()),
            "the picked agent keeps the thread"
        );
        assert_eq!(
            welcome_rows(&e2e, &member, &conversation).await.len(),
            1,
            "no second agent opened the thread"
        );
        assert!(
            db.proposed_agent_ids(e2e.bot_tenant, "telegram", &member.channel_user_id)
                .await
                .unwrap()
                .is_empty(),
            "the answered proposal holds no offer"
        );
    }

    /// A room the owner's `/agent create confirm` binds a new agent into.
    const CHAT_ROOM_CREATE: i64 = -100_735_001;
    /// The drafted agent's role: only its welcome says it, so a ledger row
    /// carrying it is the welcome reaching the room.
    const DRAFT_ROLE: &str = "Hill repeats for the spring trail block";

    /// The owner's `/agent create confirm` in a room bound to chat `chat_id`:
    /// the fixture, the room and the owner, once the new agent is bound.
    async fn room_with_created_agent(chat_id: i64) -> (Arc<CommandE2e>, RoomE2e, Member) {
        let e2e = start().await;
        let owner = e2e.linked_member(false).await;
        let room = RoomE2e::bind_room(
            Arc::clone(&e2e),
            chat_id,
            GroupRespondMode::Mentions,
            &owner,
        )
        .await;
        // The draft is confirmed only from the thread it was drafted in: a
        // first command opens the owner's room thread, the draft names it.
        room.send_room_slash(&owner, "/help").await;
        let drafted_in = room
            .conversation_id(&owner)
            .await
            .expect("the command opened the owner's room thread");
        let token = Uuid::new_v4().simple().to_string();
        e2e.resources
            .common
            .repos
            .agent_drafts
            .create_pending_action(
                &PendingAgentDraft {
                    id: token.clone(),
                    tenant_id: owner.home_tenant.to_string(),
                    user_id: owner.user_id.to_string(),
                    tool_name: AGENT_PROPOSAL_ACTION.to_owned(),
                    arguments: json!({
                        "title": "Hill Agent",
                        "description": DRAFT_ROLE,
                        "system_prompt": "You coach hill repeats.",
                        "category": "training",
                        "tags": [],
                        "conversation_id": drafted_in,
                    }),
                    deny_reason: "awaiting_confirmation".to_owned(),
                },
                Timestamp::now() + Elapsed::minutes(10),
            )
            .await
            .unwrap();

        room.send_room_slash(&owner, &format!("/agent create confirm {token}"))
            .await;

        (e2e, room, owner)
    }

    /// Regression: a command that binds an agent in a shared room but answers
    /// the caller privately (`/agent create confirm` is not room-visible) wrote
    /// the welcome row and its introduction-ledger row, then sent only the
    /// private answer. The room never heard the agent, and the ledger kept its
    /// first reply from introducing itself. The welcome is the room's: it goes
    /// to the room even when the answer does not.
    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn agent_create_in_a_room_sends_the_welcome_to_the_room() {
        let (e2e, room, owner) = room_with_created_agent(CHAT_ROOM_CREATE).await;
        let conversation = room
            .conversation_id(&owner)
            .await
            .expect("the command opened the owner's room thread");
        let welcomes: Vec<String> = e2e
            .resources
            .common
            .repos
            .chat
            .get_messages(&conversation, &owner.user_id.to_string(), e2e.bot_tenant)
            .await
            .unwrap()
            .into_iter()
            .filter(|row| row.finish_reason.as_deref() == Some(AGENT_WELCOME_FINISH_REASON))
            .map(|row| row.content)
            .collect();
        assert_eq!(welcomes.len(), 1, "the new agent welcomed the room thread");
        assert!(welcomes[0].contains(DRAFT_ROLE), "{}", welcomes[0]);
        let session = room
            .session_id(&owner)
            .await
            .expect("the command forged a room session");
        e2e.wait_outbound_for_session(&session, 2).await;
        e2e.wait_outbound_containing(DRAFT_ROLE, 1).await;
    }

    /// A room the owner's created agent is asked in, after its welcome.
    const CHAT_ROOM_CREATED_ANSWERS: i64 = -100_735_002;

    /// The agent `/agent create` binds in a shared room answers the room's
    /// next turn (carnet#1909). It is created under the owner's own tenant,
    /// while the room's conversation lives under the bot's: a turn that
    /// resolved it only under the conversation's tenant ran with no agent.
    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn the_agent_created_in_a_room_answers_the_rooms_next_turn() {
        let (e2e, room, owner) = room_with_created_agent(CHAT_ROOM_CREATED_ANSWERS).await;
        assert_ne!(
            owner.home_tenant, e2e.bot_tenant,
            "fixture precondition: the owner's tenant is not the room's"
        );

        let thread = room
            .conversation_id(&owner)
            .await
            .expect("the owner's room thread");
        let conversation = e2e
            .resources
            .common
            .repos
            .chat
            .get_conversation(&thread, &owner.user_id.to_string(), e2e.bot_tenant)
            .await
            .unwrap()
            .expect("the room thread is stored");
        let group = e2e
            .resources
            .common
            .repos
            .groups
            .get_group(&room.group_id.to_string(), e2e.bot_tenant)
            .await
            .unwrap()
            .expect("the room's group is stored");
        assert_eq!(
            conversation.group_id.as_deref(),
            Some(room.group_id.to_string().as_str()),
            "fixture precondition: the room thread names its group"
        );
        assert_eq!(
            conversation.agent_id, None,
            "the thread is bound to no agent of its own, so it runs the group's"
        );
        let running = e2e
            .resources
            .common
            .repos
            .agents
            .get_group_agent(&group.agent_id, &room.group_id.to_string())
            .await
            .unwrap()
            .expect("the group's agent is stored");
        assert_eq!(
            running.title, "Hill Agent",
            "fixture precondition: the group runs the created agent"
        );
        // The next inbound takes the member's own selection, which is none
        // here: the room's agent comes from the group.

        room.send_room_reply_to_bot(&owner, "how many hill repeats this week?")
            .await;
        assert!(
            e2e.wait_llm_turns(1).await,
            "an addressed room message reaches the model"
        );
        let captured = e2e.llm.seen_turn_requests.lock().unwrap().join("\n");
        assert!(
            captured.contains("You coach hill repeats."),
            "the room's turn runs the agent its owner created there: {captured}"
        );
    }
}
