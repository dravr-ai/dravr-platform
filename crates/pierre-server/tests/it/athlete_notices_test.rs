// ABOUTME: The athlete's notices of their plan and their watch — each has its words, its category, and is told once (carnet#1858)
// ABOUTME: Approval, the coach's silence at 15 h, a push the watch never got (and the coaches told), and the evening question
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(
    missing_docs,
    clippy::missing_errors_doc,
    clippy::missing_panics_doc,
    clippy::must_use_candidate,
    clippy::too_many_lines
)]

#[cfg(feature = "client-notifications")]
mod athlete_notices_tests {
    use std::sync::Arc;
    use std::time::Duration;

    use axum::http::StatusCode;
    use dravr_tronc::dates::{CivilDate, Elapsed, Timestamp};
    use pierre_core::models::agents::{AgentCategory, AgentVisibility, CreateSystemAgentRequest};
    use pierre_core::models::groups::{
        CoachConsents, CoachingGroup, GroupDigestMode, GroupMember, GroupRespondMode, GroupRole,
    };
    use pierre_core::models::{
        ActivityBuilder, CalendarEventSource, NotificationRoom, PrescribedWorkout, SportType,
        TenantId, User,
    };
    use pierre_core::transport::TransportPolicy;
    use pierre_database::backends::factory::DatabaseBackend;
    use pierre_mcp_server::mcp::resources::ServerContext;
    use pierre_mcp_server::routes::check_in::CheckInRoutes;
    use pierre_notifications::events::{
        ACTION_DONE_WITHOUT_WATCH, ACTION_NOT_DONE, ACTION_OPEN_PROVIDER_APP, ACTION_RECONNECT,
    };
    use pierre_notifications::models::Notification;
    use pierre_notifications::{NotificationEvent, NotificationService};
    use pierre_providers::spi::{
        OAuthEndpoints, OAuthParams, OAuthRefresh, ProviderCapabilities, ProviderDescriptor,
    };
    use pierre_providers::ProviderRegistry;
    use pierre_services::athlete_notices::{
        ask_unsynced_sessions, tell_coach_silent, tell_proposal_approved, tell_watch_push_failed,
        watch_push_landed, FailedPush, ProposalNotice, PushFailure, KIND_SESSION_NOT_SYNCED,
    };
    use pierre_services::notification_localizer::UserLocaleNotificationLocalizer;
    use pierre_test_support::providers::offline_provider_registry;
    use serde_json::{json, Value};
    use tokio::time::sleep;
    use uuid::Uuid;

    use crate::common::{
        create_test_server_resources, create_test_tenant, create_test_user_with_email,
        generate_test_token,
    };
    use crate::helpers::axum_test::AxumTestRequest;

    /// The watch's own service, as the platform registers Garmin: it takes
    /// calendar writes and is push-only.
    struct WatchService;

    impl ProviderDescriptor for WatchService {
        fn name(&self) -> &'static str {
            "garmin"
        }
        fn display_name(&self) -> &'static str {
            "Garmin Connect"
        }
        fn capabilities(&self) -> ProviderCapabilities {
            ProviderCapabilities::ACTIVITIES
                .union(ProviderCapabilities::CALENDAR_WRITE)
                .union(ProviderCapabilities::PUSH_ONLY)
        }
        fn oauth_endpoints(&self) -> Option<OAuthEndpoints> {
            None
        }
        fn oauth_params(&self) -> Option<OAuthParams> {
            None
        }
        fn oauth_refresh(&self) -> Option<OAuthRefresh> {
            None
        }
        fn api_base_url(&self) -> &'static str {
            ""
        }
        fn default_scopes(&self) -> &'static [&'static str] {
            &[]
        }
    }

    /// A registry holding the watch's service, and a calendar that is not a
    /// watch.
    fn registry() -> ProviderRegistry {
        struct Calendar;
        impl ProviderDescriptor for Calendar {
            fn name(&self) -> &'static str {
                "mock_calendar"
            }
            fn display_name(&self) -> &'static str {
                "Mock Calendar"
            }
            fn capabilities(&self) -> ProviderCapabilities {
                ProviderCapabilities::ACTIVITIES.union(ProviderCapabilities::CALENDAR_WRITE)
            }
            fn oauth_endpoints(&self) -> Option<OAuthEndpoints> {
                None
            }
            fn oauth_params(&self) -> Option<OAuthParams> {
                None
            }
            fn oauth_refresh(&self) -> Option<OAuthRefresh> {
                None
            }
            fn api_base_url(&self) -> &'static str {
                ""
            }
            fn default_scopes(&self) -> &'static [&'static str] {
                &[]
            }
        }
        let mut registry = offline_provider_registry();
        registry.register_descriptor("garmin", Box::new(WatchService));
        registry.register_descriptor("mock_calendar", Box::new(Calendar));
        registry
    }

    /// The notification service the server boots, with the localizer that
    /// renders each event in the recipient's language.
    fn notification_service(resources: &ServerContext) -> Arc<NotificationService> {
        let service = match resources.agent.database.backend() {
            DatabaseBackend::SQLite(sqlite) => {
                NotificationService::from_sqlite(sqlite.pool().clone())
            }
            #[cfg(feature = "postgresql")]
            DatabaseBackend::PostgreSQL(pg) => {
                NotificationService::from_postgres(pg.pool().clone())
            }
        };
        Arc::new(
            service.with_localizer(Arc::new(UserLocaleNotificationLocalizer::new(
                Arc::clone(&resources.common.repos),
                Arc::clone(&resources.mcp.messaging_strings_registry),
            ))),
        )
    }

    async fn tenant_of(resources: &ServerContext, user_id: Uuid) -> TenantId {
        resources
            .common
            .repos
            .tenants
            .list_for_user(user_id)
            .await
            .unwrap()
            .first()
            .unwrap()
            .id
    }

    /// The athlete's rows in `category`, newest first, after the dispatch's
    /// task has run.
    async fn rows(
        service: &NotificationService,
        user: Uuid,
        tenant: TenantId,
        category: &str,
    ) -> Vec<Notification> {
        sleep(Duration::from_millis(400)).await;
        let (rows, _, _) = service
            .list_notifications(
                user,
                pierre_notifications::TenantId(tenant.as_uuid()),
                20,
                0,
                Some(category),
                false,
            )
            .await
            .unwrap();
        rows
    }

    fn proposal(
        tenant: TenantId,
        athlete: Uuid,
        coach: Uuid,
        proposal_id: &str,
        watch_updated: bool,
    ) -> ProposalNotice<'_> {
        ProposalNotice {
            tenant,
            athlete,
            proposal_id,
            coach,
            session: "3 × 8",
            watch_updated,
            conversation_id: "conv-1",
            room: NotificationRoom::Personal,
        }
    }

    /// The approval names the coach and the session, says the watch is up to
    /// date when it is, files under « coach », and opens the room's thread.
    #[tokio::test]
    async fn the_approval_names_the_session_and_the_watch() {
        let resources = create_test_server_resources().await.unwrap();
        let (athlete, _) = create_test_tenant(&resources, "approved-athlete@example.com")
            .await
            .unwrap();
        let (coach, _) = create_test_tenant(&resources, "approved-coach@example.com")
            .await
            .unwrap();
        let tenant = tenant_of(&resources, athlete.id).await;
        let service = notification_service(&resources);

        assert!(
            tell_proposal_approved(
                &resources.common.repos,
                Some(&service),
                &proposal(tenant, athlete.id, coach.id, "p-1", true),
            )
            .await
        );
        assert!(
            tell_proposal_approved(
                &resources.common.repos,
                Some(&service),
                &proposal(tenant, athlete.id, coach.id, "p-2", false),
            )
            .await
        );

        let rows = rows(&service, athlete.id, tenant, "coach").await;
        assert_eq!(rows.len(), 2, "one notice per proposal: {rows:?}");
        assert!(rows
            .iter()
            .all(|row| row.notification_type == NotificationEvent::PlanProposalApproved.wire()));
        let bodies: Vec<&str> = rows.iter().map(|row| row.body.as_str()).collect();
        assert!(
            bodies.contains(&"Ta montre est à jour.") && bodies.contains(&"Ton plan est à jour."),
            "bug: the approval does not say whether the watch is up to date: {bodies:?}"
        );
        assert!(
            rows.iter().all(|row| row.title.ends_with("a validé 3 × 8")),
            "bug: the approval does not name the session: {rows:?}"
        );
        let data = rows[0].data.as_ref().unwrap();
        assert_eq!(data["id"], "conv-1", "it opens the room's thread");
    }

    /// A proposal is told once, whoever reaches it and however often.
    #[tokio::test]
    async fn a_proposal_is_told_once() {
        let resources = create_test_server_resources().await.unwrap();
        let (athlete, _) = create_test_tenant(&resources, "once-athlete@example.com")
            .await
            .unwrap();
        let (coach, _) = create_test_tenant(&resources, "once-coach@example.com")
            .await
            .unwrap();
        let tenant = tenant_of(&resources, athlete.id).await;
        let service = notification_service(&resources);
        let notice = proposal(tenant, athlete.id, coach.id, "p-once", false);

        assert!(tell_proposal_approved(&resources.common.repos, Some(&service), &notice).await);
        assert!(
            !tell_proposal_approved(&resources.common.repos, Some(&service), &notice).await,
            "bug: the same proposal was approved twice"
        );
        assert!(tell_coach_silent(&resources.common.repos, Some(&service), &notice).await);
        assert!(
            !tell_coach_silent(&resources.common.repos, Some(&service), &notice).await,
            "bug: the same silence was told twice"
        );
        assert_eq!(rows(&service, athlete.id, tenant, "coach").await.len(), 2);
    }

    /// The silence says the plan stays and what to do if the session goes
    /// badly, naming the coach.
    #[tokio::test]
    async fn the_silence_states_the_default_and_what_to_do() {
        let resources = create_test_server_resources().await.unwrap();
        let (athlete, _) = create_test_tenant(&resources, "silent-athlete@example.com")
            .await
            .unwrap();
        let (coach, _) = create_test_tenant(&resources, "silent-coach@example.com")
            .await
            .unwrap();
        let tenant = tenant_of(&resources, athlete.id).await;
        let service = notification_service(&resources);

        assert!(
            tell_coach_silent(
                &resources.common.repos,
                Some(&service),
                &proposal(tenant, athlete.id, coach.id, "p-silent", false),
            )
            .await
        );
        let rows = rows(&service, athlete.id, tenant, "coach").await;
        let row = rows.first().expect("the silence is told");
        assert_eq!(
            row.notification_type,
            NotificationEvent::PlanProposalCoachSilent.wire()
        );
        assert!(
            row.body
                .starts_with("Sans réponse à 15 h, ton plan reste tel quel."),
            "bug: the silence does not state the default: {}",
            row.body
        );
        assert!(
            row.body.contains("arrête-la et dis-le à"),
            "bug: the silence does not say what to do: {}",
            row.body
        );
    }

    /// A push the watch never got names the provider and the cause, files
    /// under « system », and offers the reconnect button only when the
    /// provider asked for a sign-in.
    #[tokio::test]
    async fn a_failed_push_names_the_cause_and_the_fix() {
        let resources = create_test_server_resources().await.unwrap();
        let (athlete, _) = create_test_tenant(&resources, "push-athlete@example.com")
            .await
            .unwrap();
        let tenant = tenant_of(&resources, athlete.id).await;
        let service = notification_service(&resources);
        let registry = registry();

        assert!(
            tell_watch_push_failed(
                &resources.common.repos,
                &registry,
                Some(&service),
                &FailedPush {
                    tenant,
                    athlete: athlete.id,
                    backend: "garmin",
                    cause: PushFailure::Reconnect,
                },
            )
            .await
        );
        let rows = rows(&service, athlete.id, tenant, "system").await;
        let row = rows.first().expect("the failure is told");
        assert_eq!(
            row.notification_type,
            NotificationEvent::WatchPushFailed.wire()
        );
        assert_eq!(row.title, "Ta séance n’est pas arrivée sur Garmin");
        assert!(
            row.body.starts_with("Garmin demande de te reconnecter."),
            "bug: the failure does not name the cause: {}",
            row.body
        );
        assert!(
            row.body
                .contains("Ta montre garde la séance qu’elle avait déjà"),
            "bug: the failure does not say what the watch has: {}",
            row.body
        );
        let actions = row.actions.as_ref().expect("a sign-in has its button");
        assert_eq!(actions.len(), 1);
        assert_eq!(actions[0].id, ACTION_RECONNECT);
        assert_eq!(actions[0].title, "Reconnecter");
    }

    /// Told once until a push lands; a calendar that is not a watch is never
    /// told as one.
    #[tokio::test]
    async fn a_failed_push_is_told_once_until_a_push_lands() {
        let resources = create_test_server_resources().await.unwrap();
        let (athlete, _) = create_test_tenant(&resources, "rearm-athlete@example.com")
            .await
            .unwrap();
        let tenant = tenant_of(&resources, athlete.id).await;
        let service = notification_service(&resources);
        let registry = registry();
        let repos = &resources.common.repos;
        let failed = |backend| FailedPush {
            tenant,
            athlete: athlete.id,
            backend,
            cause: PushFailure::Refused,
        };

        assert!(tell_watch_push_failed(repos, &registry, Some(&service), &failed("garmin")).await);
        assert!(
            !tell_watch_push_failed(repos, &registry, Some(&service), &failed("garmin")).await,
            "bug: the failure was told twice with no push between"
        );
        assert!(
            !tell_watch_push_failed(repos, &registry, Some(&service), &failed("mock_calendar"))
                .await,
            "bug: a calendar that is not a watch was told as one"
        );
        watch_push_landed(repos, tenant, athlete.id, "garmin").await;
        assert!(
            tell_watch_push_failed(repos, &registry, Some(&service), &failed("garmin")).await,
            "bug: a push that landed did not re-arm the notice"
        );
        assert_eq!(rows(&service, athlete.id, tenant, "system").await.len(), 2);
    }

    /// The coach the athlete shares with is told which athlete missed a
    /// session; a coach the athlete does not share with is not.
    #[tokio::test]
    async fn the_coach_is_told_of_a_failed_push() {
        let resources = create_test_server_resources().await.unwrap();
        let (athlete, _) = create_test_tenant(&resources, "coachpush-athlete@example.com")
            .await
            .unwrap();
        let (coach, _) = create_test_tenant(&resources, "coachpush-coach@example.com")
            .await
            .unwrap();
        let (silent, _) = create_test_tenant(&resources, "coachpush-other@example.com")
            .await
            .unwrap();
        let tenant = tenant_of(&resources, athlete.id).await;
        coached_group(&resources, &athlete, tenant, &coach, true).await;
        coached_group(&resources, &athlete, tenant, &silent, false).await;
        let service = notification_service(&resources);

        assert!(
            tell_watch_push_failed(
                &resources.common.repos,
                &registry(),
                Some(&service),
                &FailedPush {
                    tenant,
                    athlete: athlete.id,
                    backend: "garmin",
                    cause: PushFailure::Refused,
                },
            )
            .await
        );
        let told = rows(&service, coach.id, tenant, "coach").await;
        let row = told.first().expect("the coach is told");
        assert_eq!(
            row.notification_type,
            NotificationEvent::WatchPushFailedCoach.wire()
        );
        assert!(
            row.title.starts_with("La montre de "),
            "bug: the coach's notice does not name the athlete's watch: {}",
            row.title
        );
        assert!(
            rows(&service, silent.id, tenant, "coach").await.is_empty(),
            "bug: a coach the athlete does not share with was told"
        );
    }

    /// A group in the athlete's tenant with `coach`, who holds coach access, as
    /// its human coach and the athlete a member who shares (`shares`) their
    /// training with them.
    async fn coached_group(
        resources: &ServerContext,
        athlete: &User,
        tenant: TenantId,
        coach: &User,
        shares: bool,
    ) {
        let repos = &resources.common.repos;
        repos
            .users
            .set_manages_roster(coach.id, true)
            .await
            .unwrap();
        let agent = repos
            .agents
            .create_system_agent(
                athlete.id,
                tenant,
                &CreateSystemAgentRequest {
                    title: "Notices Coach".to_owned(),
                    description: None,
                    system_prompt: "You are a concise test coach.".to_owned(),
                    category: AgentCategory::Training,
                    tags: vec![],
                    sample_prompts: vec![],
                    visibility: AgentVisibility::Global,
                },
            )
            .await
            .unwrap();
        let group_id = Uuid::new_v4();
        let now = Timestamp::now();
        repos
            .groups
            .create_group(
                tenant,
                &CoachingGroup {
                    id: group_id,
                    tenant_id: tenant.to_string(),
                    name: "Notices Group".to_owned(),
                    description: None,
                    agent_id: agent.id.to_string(),
                    owner_id: athlete.id,
                    coach_user_id: Some(coach.id),
                    peer_data_sharing: false,
                    respond_mode: GroupRespondMode::Mentions,
                    digest_mode: GroupDigestMode::Off,
                    max_members: 10,
                    is_active: true,
                    channel_type: None,
                    channel_chat_id: None,
                    chat_connection: None,
                    created_at: now,
                    updated_at: now,
                },
            )
            .await
            .unwrap();
        repos
            .groups
            .add_member(&GroupMember {
                id: Uuid::new_v4(),
                group_id,
                user_id: athlete.id,
                tenant_id: tenant.to_string(),
                role: GroupRole::Owner,
                peer_sharing_consent: false,
                coach_sharing_consent: shares,
                coach_sharing_consent_at: None,
                coach_consents: CoachConsents::default(),
                consent_given_at: now,
                joined_at: now,
                left_at: None,
                display_name: None,
            })
            .await
            .unwrap();
    }

    /// The evening of the athlete's own day, `hour` o'clock, on a date
    /// independent of the wall clock.
    fn evening(hour: u32) -> Timestamp {
        CivilDate::from_ymd(2026, 11, 20)
            .unwrap()
            .and_hms(hour, 0, 0)
            .unwrap()
            .and_utc()
            .unwrap()
    }

    /// A session planned for the evening's date on `provider`, live on the
    /// athlete's calendar.
    async fn plan_session(
        resources: &ServerContext,
        athlete: Uuid,
        tenant: TenantId,
        provider: &str,
    ) {
        let now = Timestamp::now();
        resources
            .common
            .repos
            .prescribed_workouts
            .upsert_prescribed_workout(&PrescribedWorkout {
                id: Uuid::new_v4(),
                tenant_id: tenant.as_uuid(),
                user_id: athlete,
                agent_id: None,
                template_slug: None,
                sport: SportType::Run,
                prescribed_for_date: CivilDate::from_ymd(2026, 11, 20).unwrap(),
                provider: provider.to_owned(),
                provider_event_id: Some("evt-1".to_owned()),
                external_id: Some(format!("dravr:plan:{athlete}:{provider}")),
                source: CalendarEventSource::Prescription,
                plan_week_id: None,
                replaces_id: None,
                payload_hash: None,
                payload_json: "{}".to_owned(),
                status: "pushed".to_owned(),
                created_at: now,
                updated_at: now,
                transport_policy: TransportPolicy::AnyTransport,
            })
            .await
            .unwrap();
    }

    /// Nothing synced by the evening: one question, once, with three answers,
    /// naming the watch's own app; only from the evening, only for a watch,
    /// and never once something synced.
    #[tokio::test]
    async fn the_evening_question_is_asked_once_and_only_when_nothing_synced() {
        let resources = create_test_server_resources().await.unwrap();
        let repos = &resources.common.repos;
        let service = notification_service(&resources);
        let registry = registry();
        let (asked, _) = create_test_tenant(&resources, "sync-asked@example.com")
            .await
            .unwrap();
        let (second, _) = create_test_tenant(&resources, "sync-second@example.com")
            .await
            .unwrap();
        let (calendar, _) = create_test_tenant(&resources, "sync-calendar@example.com")
            .await
            .unwrap();
        let (synced, _) = create_test_tenant(&resources, "sync-synced@example.com")
            .await
            .unwrap();
        let asked_tenant = tenant_of(&resources, asked.id).await;
        for (user, provider) in [
            (&asked, "garmin"),
            (&second, "garmin"),
            (&calendar, "mock_calendar"),
            (&synced, "garmin"),
        ] {
            plan_session(
                &resources,
                user.id,
                tenant_of(&resources, user.id).await,
                provider,
            )
            .await;
        }
        let synced_tenant = tenant_of(&resources, synced.id).await;
        repos
            .activity_cache
            .upsert_activities(
                synced.id,
                &synced_tenant,
                "garmin",
                &[ActivityBuilder::new(
                    "a-1".to_owned(),
                    "Evening run".to_owned(),
                    SportType::Run,
                    evening(21) - Elapsed::hours(3),
                    3_600,
                    "garmin".to_owned(),
                )
                .build()],
            )
            .await
            .unwrap();

        // Before the evening, nobody is asked.
        let before = ask_unsynced_sessions(repos, &registry, Some(&service), evening(19)).await;
        assert_eq!(before.candidates, 4);
        assert_eq!(before.asked, 0, "bug: asked before the evening");

        let sweep = ask_unsynced_sessions(repos, &registry, Some(&service), evening(21)).await;
        assert_eq!(
            sweep.asked, 2,
            "bug: the two athletes whose planned watch session left nothing synced are asked, \
             and neither the calendar that is not a watch nor the synced session: {sweep:?}"
        );
        let again = ask_unsynced_sessions(repos, &registry, Some(&service), evening(22)).await;
        assert_eq!(again.asked, 0, "bug: the question was repeated");

        let rows = rows(&service, asked.id, asked_tenant, "system").await;
        let row = rows
            .iter()
            .find(|row| row.notification_type == NotificationEvent::SessionNotSynced.wire())
            .expect("the athlete is asked");
        assert_eq!(row.title, "Rien de synchronisé depuis Garmin Connect");
        let labels: Vec<(&str, &str)> = row
            .actions
            .as_ref()
            .unwrap()
            .iter()
            .map(|action| (action.id.as_str(), action.title.as_str()))
            .collect();
        assert_eq!(
            labels,
            vec![
                (ACTION_OPEN_PROVIDER_APP, "Ouvrir Garmin Connect"),
                (ACTION_NOT_DONE, "Pas fait ce soir"),
                (ACTION_DONE_WITHOUT_WATCH, "Fait sans montre…"),
            ]
        );
        assert_eq!(row.data.as_ref().unwrap()["date"], "2026-11-20");
        assert!(
            rows_of_kind(&service, synced.id, &synced_tenant).await == 0,
            "bug: an athlete whose session synced was asked"
        );
    }

    async fn rows_of_kind(service: &NotificationService, user: Uuid, tenant: &TenantId) -> usize {
        rows(service, user, *tenant, "system")
            .await
            .iter()
            .filter(|row| row.notification_type == NotificationEvent::SessionNotSynced.wire())
            .count()
    }

    /// The answer is recorded once, for the athlete's own question, over the
    /// API; an answer the question does not take, or a day it was never asked
    /// for, records nothing.
    #[tokio::test]
    async fn the_answer_is_recorded_once_for_the_athletes_own_question() {
        let resources = create_test_server_resources().await.unwrap();
        let (user_id, user) =
            create_test_user_with_email(&resources.agent.database, "sync-answer@example.com")
                .await
                .unwrap();
        let token = format!("Bearer {}", generate_test_token(&resources, &user).await);
        let tenant = tenant_of(&resources, user_id).await;
        let router = CheckInRoutes::routes(Arc::clone(&resources));
        resources
            .common
            .repos
            .athlete_notice_claims
            .claim(
                tenant,
                user_id,
                KIND_SESSION_NOT_SYNCED,
                "2026-11-20",
                Timestamp::now(),
            )
            .await
            .unwrap();
        let post = |date: &str, answer: &str| {
            AxumTestRequest::post(&format!("/api/me/session-sync/{date}/answer"))
                .header("Authorization", &token)
                .json(&json!({ "answer": answer }))
        };

        let first = post("2026-11-20", ACTION_NOT_DONE)
            .send(router.clone())
            .await;
        assert_eq!(first.status_code(), StatusCode::OK);
        assert_eq!(first.json::<Value>(), json!({ "recorded": true }));
        let second = post("2026-11-20", "done_without_watch")
            .send(router.clone())
            .await;
        assert_eq!(
            second.json::<Value>(),
            json!({ "recorded": false }),
            "bug: a second answer replaced the first"
        );
        // Each button the question carries is an answer the route takes.
        for (day, tapped) in [
            ("2026-11-18", ACTION_OPEN_PROVIDER_APP),
            ("2026-11-19", ACTION_DONE_WITHOUT_WATCH),
        ] {
            resources
                .common
                .repos
                .athlete_notice_claims
                .claim(
                    tenant,
                    user_id,
                    KIND_SESSION_NOT_SYNCED,
                    day,
                    Timestamp::now(),
                )
                .await
                .unwrap();
            let answered = post(day, tapped).send(router.clone()).await;
            assert_eq!(
                answered.json::<Value>(),
                json!({ "recorded": true }),
                "bug: the button {tapped} is not an answer the route takes"
            );
        }
        let never = post("2026-11-21", ACTION_NOT_DONE)
            .send(router.clone())
            .await;
        assert_eq!(never.json::<Value>(), json!({ "recorded": false }));
        let refused = post("2026-11-20", "maybe").send(router.clone()).await;
        assert_eq!(refused.status_code(), StatusCode::BAD_REQUEST);
        let stored = resources
            .common
            .repos
            .athlete_notice_claims
            .get(tenant, user_id, KIND_SESSION_NOT_SYNCED, "2026-11-20")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stored.answer.as_deref(), Some(ACTION_NOT_DONE));
    }

    /// A claim belongs to one athlete in one tenant: another athlete's
    /// claim, or the same subject in another tenant, is a different claim.
    #[tokio::test]
    async fn a_claim_is_scoped_to_its_athlete_and_tenant() {
        let resources = create_test_server_resources().await.unwrap();
        let (one, _) = create_test_tenant(&resources, "claim-one@example.com")
            .await
            .unwrap();
        let (two, _) = create_test_tenant(&resources, "claim-two@example.com")
            .await
            .unwrap();
        let claims = &resources.common.repos.athlete_notice_claims;
        let (t1, t2) = (
            tenant_of(&resources, one.id).await,
            tenant_of(&resources, two.id).await,
        );
        let now = Timestamp::now();

        assert!(claims.claim(t1, one.id, "k", "s", now).await.unwrap());
        assert!(!claims.claim(t1, one.id, "k", "s", now).await.unwrap());
        assert!(
            claims.claim(t2, two.id, "k", "s", now).await.unwrap(),
            "bug: another athlete's claim blocked this one"
        );
        assert!(
            claims.get(t1, two.id, "k", "s").await.unwrap().is_none(),
            "bug: a claim was read under another athlete"
        );
        claims.release(t1, one.id, "k", "s").await.unwrap();
        assert!(claims.claim(t1, one.id, "k", "s", now).await.unwrap());
    }
}
