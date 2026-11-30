// ABOUTME: One notification door per person across the app and Telegram (carnet#1860), driven through the real webhook
// ABOUTME: A scripted day: a Telegram reply quiets the app, a check-in answered there stays off it, doors and origins read back

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

// The topology is production's: the bot serves its own tenant, the web group
// lives under its owner's tenant and is connected to a Telegram group chat
// (carnet#1683), and each member links a Telegram identity through the bot.
#[cfg(all(feature = "client-messaging", feature = "client-notifications"))]
mod notification_door_tests {
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use async_trait::async_trait;
    use axum::http::StatusCode;
    use dravr_tronc::dates::{Elapsed, Timestamp};
    use pierre_core::models::groups::{
        CoachConsents, CoachingGroup, GroupDigestMode, GroupMember, GroupRespondMode, GroupRole,
    };
    use pierre_core::models::{
        DoorTopic, NotificationDoor, NotificationRoom, PostPurpose, TenantId,
    };
    use pierre_core::transport::TransportPolicy;
    use pierre_database::backends::factory::DatabaseBackend;
    use pierre_mcp_server::routes::chat::ChatRoutes;
    use pierre_mcp_server::routes::check_in_answers::CheckInAnswerRoutes;
    use pierre_mcp_server::routes::messaging::MessagingRoutes;
    use pierre_notifications::expo_push::ExpoPushService;
    use pierre_notifications::models::{DeviceRegistrar, NotificationCategory};
    use pierre_notifications::{
        DispatchOutcome, DispatchRequest, EventDispatch, NotificationChannelSink,
        NotificationEvent, NotificationService, PushTier, RoomDelivery, TenantId as CommTenantId,
    };
    use pierre_services::notification_door::DoorResolver;
    use serde_json::{json, Value};
    use serial_test::serial;
    use tokio_util::task::TaskTracker;
    use uuid::Uuid;

    use crate::common::create_test_server_resources_with_chat_provider;
    use crate::helpers::axum_test::AxumTestRequest;
    use crate::helpers::command_e2e::{CommandE2e, Member, RouterLlm, BOT_USERNAME};
    use crate::helpers::drained_turn::wait_for_turns_to_finish;
    use crate::helpers::offline_channel::OfflineSendAdapters;

    const CHAT: i64 = -1_001_860;

    /// An Expo API base nothing listens on: a push is attempted and fails
    /// fast, so the outcome still tells a pushed notification from one that
    /// was not, and nothing leaves the machine.
    const NO_EXPO: &str = "http://127.0.0.1:9";

    /// A sink that records each delivery: it stands for one linked chat.
    #[derive(Default)]
    struct RecordingSink {
        seen: Mutex<Vec<Uuid>>,
    }

    impl RecordingSink {
        fn count(&self) -> usize {
            self.seen.lock().unwrap().len()
        }
    }

    #[async_trait]
    impl NotificationChannelSink for RecordingSink {
        async fn deliver(&self, request: &DispatchRequest) -> usize {
            self.seen.lock().unwrap().push(request.user_id);
            1
        }
    }

    async fn start() -> Arc<CommandE2e> {
        let llm = RouterLlm::new();
        let resources =
            create_test_server_resources_with_chat_provider(Arc::<RouterLlm>::clone(&llm))
                .await
                .unwrap();
        CommandE2e::start(resources, llm).await
    }

    /// The facade the server builds, with the door gate over the fixture's
    /// repositories, a recording chat sink and no real Expo.
    fn door_service(e2e: &CommandE2e, sink: &Arc<RecordingSink>) -> NotificationService {
        let service = match e2e.resources.agent.database.backend() {
            DatabaseBackend::SQLite(db) => {
                NotificationService::from_sqlite(db.pool().clone(), TaskTracker::new())
            }
            #[cfg(feature = "postgresql")]
            DatabaseBackend::PostgreSQL(db) => {
                NotificationService::from_postgres(db.pool().clone(), TaskTracker::new())
            }
        };
        service
            .with_expo_push(ExpoPushService::with_api_base(NO_EXPO))
            .with_channel_sink(Arc::<RecordingSink>::clone(sink))
            .with_door_gate(Arc::new(DoorResolver::new(Arc::clone(
                &e2e.resources.common.repos,
            ))))
    }

    async fn web_group(e2e: &CommandE2e, owner: &Member) -> CoachingGroup {
        let agent = e2e
            .seed_coach_agent(owner.user_id, owner.home_tenant, "Door Group Agent")
            .await;
        let now = Timestamp::now();
        let group = CoachingGroup {
            id: Uuid::new_v4(),
            tenant_id: owner.home_tenant.to_string(),
            name: "Les Rouleurs".to_owned(),
            description: None,
            agent_id: agent.id.to_string(),
            owner_id: owner.user_id,
            coach_user_id: None,
            peer_data_sharing: true,
            respond_mode: GroupRespondMode::All,
            digest_mode: GroupDigestMode::Off,
            max_members: 20,
            is_active: true,
            channel_type: None,
            channel_chat_id: None,
            chat_connection: None,
            created_at: now,
            updated_at: now,
        };
        let created = e2e
            .resources
            .common
            .repos
            .groups
            .create_group(owner.home_tenant, &group)
            .await
            .unwrap();
        enrol(e2e, &created, owner, GroupRole::Owner).await;
        created
    }

    async fn enrol(e2e: &CommandE2e, group: &CoachingGroup, m: &Member, role: GroupRole) {
        let now = Timestamp::now();
        e2e.resources
            .common
            .repos
            .groups
            .add_member(&GroupMember {
                id: Uuid::new_v4(),
                group_id: group.id,
                user_id: m.user_id,
                tenant_id: group.tenant_id.clone(),
                role,
                peer_sharing_consent: true,
                coach_sharing_consent: true,
                coach_sharing_consent_at: Some(now),
                coach_consents: CoachConsents::default(),
                consent_given_at: now,
                joined_at: now,
                left_at: None,
                display_name: None,
            })
            .await
            .unwrap();
    }

    /// Connect `group` to the fixture's Telegram chat, the way its owner does.
    async fn connect(e2e: &CommandE2e, group: &CoachingGroup, owner: &Member) {
        let code = e2e
            .resources
            .group_service()
            .mint_chat_connect_code(group, owner.user_id, "telegram", e2e.bot_tenant)
            .await
            .unwrap()
            .code;
        say(e2e, owner, &format!("/start {code}")).await;
    }

    async fn say(e2e: &CommandE2e, m: &Member, text: &str) {
        e2e.send_group_text(m.channel_user_id.parse().unwrap(), CHAT, text)
            .await;
        assert!(
            wait_for_turns_to_finish(&e2e.resources, Duration::from_secs(10)).await,
            "the bot's replies were still being delivered 10 s after the webhook answered"
        );
    }

    /// Register a device Dravr's own app registered for `m`, under their tenant.
    async fn register_app_device(service: &NotificationService, m: &Member) {
        service
            .upsert_device_token(
                m.user_id,
                CommTenantId(m.home_tenant.as_uuid()),
                &format!("ExponentPushToken[{}]", m.user_id),
                "ios",
                Some("Phone"),
                DeviceRegistrar::FirstParty,
            )
            .await
            .unwrap();
    }

    fn agent_message(m: &Member) -> EventDispatch {
        EventDispatch {
            user_id: m.user_id,
            tenant_id: CommTenantId(m.home_tenant.as_uuid()),
            category: NotificationCategory::Coach,
            event: NotificationEvent::AgentMessage,
            params: json!({ "agent_name": "Door Group Agent" }),
            route: Value::Null,
            actions: None,
            bypass_frequency_cap: true,
            transport_policy: TransportPolicy::AnyTransport,
        }
    }

    fn pushed(outcome: &DispatchOutcome) -> bool {
        matches!(outcome, DispatchOutcome::Delivered { devices, .. } if *devices > 0)
    }

    async fn token_for(e2e: &CommandE2e, m: &Member) -> String {
        let user = e2e
            .resources
            .common
            .repos
            .users
            .get_global(m.user_id)
            .await
            .unwrap()
            .unwrap();
        e2e.resources
            .auth
            .auth_manager
            .generate_token_with_tenant(
                &user,
                &e2e.resources.auth.jwks_manager,
                Some(m.home_tenant.to_string()),
            )
            .unwrap()
    }

    async fn rest(
        e2e: &CommandE2e,
        method: &str,
        path: &str,
        token: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let router = MessagingRoutes::routes_with_adapters(
            Arc::clone(&e2e.resources),
            Arc::<OfflineSendAdapters>::clone(&e2e.adapters),
        );
        let request = match method {
            "GET" => AxumTestRequest::get(path),
            _ => AxumTestRequest::put(path).json(&body.unwrap_or(Value::Null)),
        };
        let response = request
            .header("authorization", &format!("Bearer {token}"))
            .send(router)
            .await;
        let status = response.status_code();
        (
            status,
            serde_json::from_str(&response.text()).unwrap_or(Value::Null),
        )
    }

    /// Today's check-in, posted to `athlete` this morning.
    async fn post_todays_check_in(e2e: &CommandE2e, athlete: &Member) {
        let repos = &e2e.resources.common.repos;
        let lease = repos
            .platform_post_claims
            .claim_platform_post_since(
                athlete.home_tenant,
                athlete.user_id,
                PostPurpose::CheckIn.as_str(),
                PostPurpose::NO_SUBJECT,
                Timestamp::now().checked_sub(Elapsed::hours(1)).unwrap(),
                Timestamp::now().checked_sub(Elapsed::seconds(10)).unwrap(),
            )
            .await
            .unwrap()
            .expect("the day's check-in is claimed");
        repos
            .platform_post_claims
            .mark_platform_post_posted(
                athlete.home_tenant,
                athlete.user_id,
                PostPurpose::CheckIn.as_str(),
                PostPurpose::NO_SUBJECT,
                &lease,
                Timestamp::now().checked_sub(Elapsed::seconds(5)).unwrap(),
            )
            .await
            .unwrap();
    }

    fn group_tenant(group: &CoachingGroup) -> TenantId {
        TenantId::parse_str(&group.tenant_id).unwrap()
    }

    /// The scripted day of the issue: the athlete is on both doors, replies
    /// on Telegram, and then the room has something new for them. They are
    /// told once, on Telegram; half an hour later the app is back.
    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn a_telegram_reply_then_an_app_event_notifies_the_athlete_once() {
        let e2e = start().await;
        let coach = e2e.linked_member(true).await;
        let athlete = e2e.linked_member(true).await;
        let group = web_group(&e2e, &coach).await;
        enrol(&e2e, &group, &athlete, GroupRole::Member).await;
        connect(&e2e, &group, &coach).await;
        let sink = Arc::new(RecordingSink::default());
        let service = door_service(&e2e, &sink);
        register_app_device(&service, &athlete).await;
        let room = RoomDelivery::message_in(NotificationRoom::Group(group.id));

        // 08:00 — nothing seen on the chat yet: both doors, as before doors.
        let morning = service
            .dispatch_event_in_room(&agent_message(&athlete), PushTier::P1, room)
            .await
            .unwrap();
        assert!(pushed(&morning.outcome), "{:?}", morning.outcome);
        assert_eq!(morning.channels, 1, "and the chat");

        // 09:00 — the athlete replies in the Telegram group.
        say(&e2e, &athlete, "Done, legs were heavy").await;
        let record = e2e
            .resources
            .common
            .repos
            .notification_doors
            .door(
                group_tenant(&group),
                athlete.user_id,
                NotificationRoom::Group(group.id),
            )
            .await
            .unwrap()
            .expect("the reply on the chat is recorded on the athlete's door");
        assert!(
            record.chat_active_at.is_some(),
            "bug: the reply on Telegram is not recorded as chat activity"
        );

        // 09:05 — the room has something new for them: told on Telegram
        // alone, the app stays quiet. One notification, not two.
        let sent_before = sink.count();
        let after_reply = service
            .dispatch_event_in_room(&agent_message(&athlete), PushTier::P1, room)
            .await
            .unwrap();
        assert!(
            matches!(
                after_reply.outcome,
                DispatchOutcome::PersistedNoDevices { .. }
            ),
            "bug: the app is pushed while the athlete is reading on Telegram: {:?}",
            after_reply.outcome
        );
        assert_eq!(sink.count(), sent_before + 1, "told once, on Telegram");

        // Half an hour after the reply, the app is back.
        let resolver = DoorResolver::new(Arc::clone(&e2e.resources.common.repos));
        let athlete_later = resolver
            .reach_at(
                athlete.user_id,
                athlete.home_tenant,
                NotificationRoom::Group(group.id),
                DoorTopic::Message,
                Timestamp::now().checked_add(Elapsed::minutes(31)).unwrap(),
            )
            .await
            .unwrap();
        assert!(
            athlete_later.app && athlete_later.chat,
            "the athlete's app is quiet for thirty minutes only"
        );
    }

    /// The door a person picks is the only one they hear through.
    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn a_chosen_door_is_the_only_one_a_room_notifies_through() {
        let e2e = start().await;
        let coach = e2e.linked_member(true).await;
        let athlete = e2e.linked_member(true).await;
        let group = web_group(&e2e, &coach).await;
        enrol(&e2e, &group, &athlete, GroupRole::Member).await;
        connect(&e2e, &group, &coach).await;
        let sink = Arc::new(RecordingSink::default());
        let service = door_service(&e2e, &sink);
        register_app_device(&service, &athlete).await;
        let resolver = DoorResolver::new(Arc::clone(&e2e.resources.common.repos));
        let room = NotificationRoom::Group(group.id);

        resolver
            .choose(
                athlete.user_id,
                athlete.home_tenant,
                room,
                NotificationDoor::App,
                Timestamp::now(),
            )
            .await
            .unwrap();
        let app = service
            .dispatch_event_in_room(
                &agent_message(&athlete),
                PushTier::P1,
                RoomDelivery::message_in(room),
            )
            .await
            .unwrap();
        assert!(
            pushed(&app.outcome) && app.channels == 0,
            "« Ici »: the app alone"
        );

        resolver
            .choose(
                athlete.user_id,
                athlete.home_tenant,
                room,
                NotificationDoor::Chat,
                Timestamp::now(),
            )
            .await
            .unwrap();
        let chat = service
            .dispatch_event_in_room(
                &agent_message(&athlete),
                PushTier::P1,
                RoomDelivery::message_in(room),
            )
            .await
            .unwrap();
        assert!(
            !pushed(&chat.outcome) && chat.channels == 1,
            "« Telegram »: the chat alone, the row still in the app's list: {:?}",
            chat.outcome
        );

        // Content the room's chat already carries is never repeated in a DM.
        let posted = service
            .dispatch_event_in_room(
                &agent_message(&athlete),
                PushTier::P1,
                RoomDelivery {
                    room,
                    topic: DoorTopic::Message,
                    posted_in_chat: true,
                },
            )
            .await
            .unwrap();
        assert_eq!(posted.channels, 0, "the chat already said it");
        assert!(
            !pushed(&posted.outcome),
            "and the chat door pushes no phone"
        );
    }

    /// A check-in answered on Telegram does not come back in the app that day.
    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn a_check_in_answered_in_the_dm_stays_off_the_app_that_day() {
        let e2e = start().await;
        let athlete = e2e.linked_member(true).await;
        let repos = &e2e.resources.common.repos;
        post_todays_check_in(&e2e, &athlete).await;

        // The athlete answers it in the Telegram DM.
        e2e.send_dm(&athlete, "Le plan me va").await;
        assert!(
            wait_for_turns_to_finish(&e2e.resources, Duration::from_secs(10)).await,
            "the turns were still running 10 s later"
        );

        let record = repos
            .notification_doors
            .door(
                athlete.home_tenant,
                athlete.user_id,
                NotificationRoom::Personal,
            )
            .await
            .unwrap()
            .expect("the DM is recorded on the personal room's door");
        assert!(
            record.chat_check_in_answered_at.is_some(),
            "bug: the reply after the day's check-in counts as its answer on the chat"
        );
        let resolver = DoorResolver::new(Arc::clone(repos));
        let check_in = resolver
            .reach_at(
                athlete.user_id,
                athlete.home_tenant,
                NotificationRoom::Personal,
                DoorTopic::CheckIn,
                Timestamp::now(),
            )
            .await
            .unwrap();
        assert!(
            !check_in.app,
            "bug: the answered check-in comes back in the app"
        );

        // The app reads the day as answered there, and does not ask again.
        let token = token_for(&e2e, &athlete).await;
        let response = AxumTestRequest::get("/api/me/check-in/today")
            .header("authorization", &format!("Bearer {token}"))
            .send(CheckInAnswerRoutes::routes(Arc::clone(&e2e.resources)))
            .await;
        assert_eq!(
            response.status_code(),
            StatusCode::OK,
            "bug: the athlete reads their own check-in day"
        );
        let today: Value = serde_json::from_str(&response.text()).unwrap();
        assert_eq!(
            today["answer"],
            Value::Null,
            "no tap answer was given in the app"
        );
        assert_eq!(
            today["answered_on_chat"]["channel"], "telegram",
            "bug: the app does not see the check-in answered on Telegram, and would ask it again: {today}"
        );
        assert!(
            today["answered_on_chat"]["at"].is_string(),
            "bug: the chat answer carries when it was given: {today}"
        );
    }

    /// A check-in already answered with a tap in the app is not answered
    /// again by a later DM: the DM is chatter on the chat, nothing more.
    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn a_dm_after_a_tap_answer_is_activity_not_the_answer() {
        let e2e = start().await;
        let athlete = e2e.linked_member(true).await;
        post_todays_check_in(&e2e, &athlete).await;

        let token = token_for(&e2e, &athlete).await;
        let response = AxumTestRequest::post("/api/me/check-in/answers")
            .header("authorization", &format!("Bearer {token}"))
            .json(&json!({ "answer": "plan_ok" }))
            .send(CheckInAnswerRoutes::routes(Arc::clone(&e2e.resources)))
            .await;
        assert_eq!(
            response.status_code(),
            StatusCode::CREATED,
            "bug: the athlete answers the day's check-in in the app: {}",
            response.text()
        );

        e2e.send_dm(&athlete, "Merci, bonne journée").await;
        assert!(
            wait_for_turns_to_finish(&e2e.resources, Duration::from_secs(10)).await,
            "the turns were still running 10 s later"
        );

        let record = e2e
            .resources
            .common
            .repos
            .notification_doors
            .door(
                athlete.home_tenant,
                athlete.user_id,
                NotificationRoom::Personal,
            )
            .await
            .unwrap()
            .expect("the DM is recorded on the personal room's door");
        assert!(
            record.chat_active_at.is_some(),
            "bug: the DM is activity on the chat"
        );
        assert_eq!(
            record.chat_check_in_answered_at, None,
            "bug: a DM after the tap answer is taken for the day's answer on the chat"
        );
    }

    /// The room's info sheet says who is on which door, and a door that names
    /// a chat which does not reach the caller is refused.
    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn the_room_sheet_states_each_members_door_and_where_they_read_it() {
        let e2e = start().await;
        let coach = e2e.linked_member(true).await;
        let athlete = e2e.linked_member(true).await;
        let outsider = e2e.linked_member(true).await;
        let group = web_group(&e2e, &coach).await;
        enrol(&e2e, &group, &athlete, GroupRole::Member).await;
        let athlete_token = token_for(&e2e, &athlete).await;
        let outsider_token = token_for(&e2e, &outsider).await;
        let mine = format!("/api/groups/{}/notification-door", group.id);
        let sheet = format!("/api/groups/{}/notification-doors", group.id);

        // Not connected yet: the app is the only door.
        let (status, body) = rest(&e2e, "GET", &mine, &athlete_token, None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["door"], "app", "the door route answers: {body}");
        assert_eq!(
            body["choices"],
            json!(["app"]),
            "the door route answers: {body}"
        );
        let (status, _) = rest(
            &e2e,
            "PUT",
            &mine,
            &athlete_token,
            Some(json!({ "door": "chat" })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "no chat reaches them yet");

        connect(&e2e, &group, &coach).await;
        let (status, body) = rest(&e2e, "GET", &mine, &athlete_token, None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            body["door"], "both",
            "the default once the chat reaches them"
        );
        assert_eq!(
            body["chosen"],
            Value::Null,
            "the door route answers: {body}"
        );
        assert_eq!(
            body["chat_channel"], "telegram",
            "the door route answers: {body}"
        );
        assert_eq!(
            body["choices"],
            json!(["app", "chat", "both"]),
            "the door route answers: {body}"
        );

        let (status, body) = rest(
            &e2e,
            "PUT",
            &mine,
            &athlete_token,
            Some(json!({ "door": "chat" })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["door"], "chat", "the door route answers: {body}");
        assert_eq!(body["chosen"], "chat", "the door route answers: {body}");
        assert_eq!(
            body["reach"],
            json!({ "push": false, "chat": true }),
            "the door route answers: {body}"
        );
        let (status, _) = rest(
            &e2e,
            "PUT",
            &mine,
            &athlete_token,
            Some(json!({ "door": "telegram" })),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "an unknown door is refused"
        );

        let (status, body) = rest(&e2e, "GET", &sheet, &athlete_token, None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            body["chat_channel"], "telegram",
            "the door route answers: {body}"
        );
        let members = body["members"].as_array().unwrap();
        let line = |user: Uuid| {
            members
                .iter()
                .find(|m| m["user_id"] == user.to_string())
                .cloned()
                .unwrap_or_else(|| panic!("{user} is on the sheet: {body}"))
        };
        assert_eq!(
            line(athlete.user_id)["door"],
            "chat",
            "the door route answers: {body}"
        );
        assert_eq!(
            line(athlete.user_id)["reads_on"],
            json!(["app", "telegram"])
        );
        assert_eq!(
            line(coach.user_id)["door"],
            "both",
            "the door route answers: {body}"
        );
        assert_eq!(body["me"]["door"], "chat", "the door route answers: {body}");

        let (status, _) = rest(&e2e, "GET", &sheet, &outsider_token, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "a non-member reads no sheet");

        // The personal room: the athlete links Telegram, so all three doors.
        let (status, body) =
            rest(&e2e, "GET", "/api/notifications/door", &athlete_token, None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["room"], "personal", "the door route answers: {body}");
        assert_eq!(body["door"], "both", "the door route answers: {body}");
        let (status, body) = rest(
            &e2e,
            "PUT",
            "/api/notifications/door",
            &athlete_token,
            Some(json!({ "door": "app" })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["door"], "app", "the door route answers: {body}");
    }

    /// Messages carry their origin, so the app can show « via Telegram ».
    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn a_room_entry_says_whether_it_came_from_the_app_or_telegram() {
        let e2e = start().await;
        let coach = e2e.linked_member(true).await;
        let athlete = e2e.linked_member(true).await;
        let group = web_group(&e2e, &coach).await;
        enrol(&e2e, &group, &athlete, GroupRole::Member).await;
        connect(&e2e, &group, &coach).await;

        e2e.llm.set_turn_replies(&["Noted from Telegram."]);
        say(&e2e, &athlete, &format!("@{BOT_USERNAME} from the chat")).await;

        let token = token_for(&e2e, &athlete).await;
        let opened = AxumTestRequest::post(&format!("/api/chat/groups/{}/room", group.id))
            .header("authorization", &format!("Bearer {token}"))
            .send(ChatRoutes::routes(Arc::clone(&e2e.resources)))
            .await;
        let room: Value = opened.json();
        let room_id = room["id"].as_str().expect("the room opens").to_owned();
        e2e.llm.set_turn_replies(&["Noted from the app."]);
        let sent = AxumTestRequest::post(&format!("/api/chat/conversations/{room_id}/messages"))
            .header("authorization", &format!("Bearer {token}"))
            .json(&json!({ "content": "from the app" }))
            .send(ChatRoutes::routes(Arc::clone(&e2e.resources)))
            .await;
        assert!(sent.status_code().is_success(), "{}", sent.status_code());
        assert!(
            wait_for_turns_to_finish(&e2e.resources, Duration::from_secs(10)).await,
            "the turns were still running 10 s later"
        );

        let transcript = AxumTestRequest::get(&format!("/api/chat/groups/{}/transcript", group.id))
            .header("authorization", &format!("Bearer {token}"))
            .send(ChatRoutes::routes(Arc::clone(&e2e.resources)))
            .await;
        assert_eq!(
            transcript.status_code(),
            StatusCode::OK,
            "a member reads the room"
        );
        let body: Value = transcript.json();
        let origin_of = |needle: &str| {
            body["entries"]
                .as_array()
                .unwrap()
                .iter()
                .find(|e| e["content"].as_str().is_some_and(|c| c.contains(needle)))
                .map_or_else(
                    || panic!("an entry holds {needle:?}: {body}"),
                    |e| e["origin"].clone(),
                )
        };
        assert_eq!(origin_of("from the chat"), "telegram", "via Telegram");
        assert_eq!(origin_of("from the app"), "app");
    }
}
