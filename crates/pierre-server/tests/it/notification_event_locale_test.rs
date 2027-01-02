// ABOUTME: A notification row stores its event and parameters, and the feed renders it per locale
// ABOUTME: The same stored row reads French for a French athlete and English for an English one
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(
    missing_docs,
    clippy::missing_errors_doc,
    clippy::missing_panics_doc,
    clippy::must_use_candidate,
    clippy::module_name_repetitions,
    clippy::too_many_lines,
    clippy::similar_names
)]

#[cfg(feature = "client-notifications")]
mod notification_event_locale_tests {
    use crate::common::{create_test_server_resources, create_test_tenant};
    use crate::helpers::axum_test::AxumTestRequest;
    use axum::http::StatusCode;
    use pierre_core::transport::TransportPolicy;
    use pierre_database::backends::factory::DatabaseBackend;
    use pierre_mcp_server::mcp::resources::ServerContext;
    use pierre_notifications::events::{event_params, PARAMS_DATA_KEY};
    use pierre_notifications::models::NotificationCategory;
    use pierre_notifications::models::TransportPolicy as PushTransportPolicy;
    use pierre_notifications::{
        triggers as notification_triggers, EventDispatch, NotificationEvent, NotificationLocalizer,
        NotificationService, TenantId as CommereTenantId,
    };
    use pierre_routes_groups::NotificationRoutes;
    use pierre_services::notification_localizer::UserLocaleNotificationLocalizer;
    use serde_json::{json, Value};
    use std::sync::Arc;
    use std::time::Duration;
    use tokio::time::sleep;
    use uuid::Uuid;

    /// The notification service the server boots: the upstream pipeline plus
    /// the localizer that renders each event in the recipient's language.
    fn notification_service(resources: &ServerContext) -> NotificationService {
        let service = match resources.agent.database.backend() {
            DatabaseBackend::SQLite(sqlite) => {
                NotificationService::from_sqlite(sqlite.pool().clone())
            }
            #[cfg(feature = "postgresql")]
            DatabaseBackend::PostgreSQL(pg) => {
                NotificationService::from_postgres(pg.pool().clone())
            }
        };
        service.with_localizer(Arc::new(UserLocaleNotificationLocalizer::new(
            Arc::clone(&resources.common.repos),
            Arc::clone(&resources.mcp.messaging_strings_registry),
        )))
    }

    async fn tenant_of(resources: &ServerContext, user_id: Uuid) -> CommereTenantId {
        let tenants = resources
            .common
            .repos
            .tenants
            .list_for_user(user_id)
            .await
            .unwrap();
        CommereTenantId(tenants.first().unwrap().id.as_uuid())
    }

    async fn feed(router: &axum::Router, token: &str) -> Vec<Value> {
        let response = AxumTestRequest::get("/api/notifications")
            .header("authorization", token)
            .send(router.clone())
            .await;
        assert_eq!(response.status_code(), StatusCode::OK);
        let body: Value = response.json();
        body["data"].as_array().unwrap().clone()
    }

    /// The trigger records what happened, not a sentence in one language.
    ///
    /// Before the event vocabulary the row went into the database as
    /// `"Message from your coach"` / `"<coach> sent you a message"`, so every
    /// athlete on every surface — push included — read English and a later
    /// locale change repaired nothing.
    #[tokio::test]
    async fn agent_message_stores_its_event_and_parameters() {
        let resources = create_test_server_resources().await.unwrap();
        let (user, _token) = create_test_tenant(&resources, "event_params@example.com")
            .await
            .unwrap();
        let tenant = tenant_of(&resources, user.id).await;
        let service = Arc::new(notification_service(&resources));

        notification_triggers::trigger_routine_post(
            &service,
            user.id,
            tenant,
            "conv-77",
            "Coach Alice",
            None,
        )
        .await;
        sleep(Duration::from_millis(300)).await;

        let (rows, _, _) = service
            .list_notifications(user.id, tenant, 10, 0, Some("coach"), false)
            .await
            .unwrap();
        let row = rows.first().expect("the trigger persists one row");

        assert_eq!(
            row.notification_type,
            NotificationEvent::AgentMessage.wire()
        );
        let params = event_params(row.data.as_ref()).expect("the row carries its parameters");
        assert_eq!(
            params.get("agent_name").and_then(Value::as_str),
            Some("Coach Alice")
        );

        // The deep-link payload rides alongside the parameters, untouched.
        let data = row.data.as_ref().unwrap();
        assert_eq!(data.get("screen").and_then(Value::as_str), Some("coach"));
        assert_eq!(data.get("id").and_then(Value::as_str), Some("conv-77"));
        assert!(data.get(PARAMS_DATA_KEY).is_some());

        // The stored text is the athlete's own language, because the push
        // carries it and a push cannot be re-read in another one. The test
        // user has the default locale, French.
        assert_eq!(row.title, "Message de ton agent");
        assert_eq!(row.body, "Coach Alice t'a envoyé un message");
        assert!(
            !row.title.contains("Message from your agent"),
            "the English sentence must not reach the database: {}",
            row.title
        );
    }

    /// One row, two readers, two languages — and the action button with them.
    #[tokio::test]
    async fn the_same_row_reads_french_then_english() {
        let resources = create_test_server_resources().await.unwrap();
        let (user, token) = create_test_tenant(&resources, "event_locale@example.com")
            .await
            .unwrap();
        let token = format!("Bearer {token}");
        let tenant = tenant_of(&resources, user.id).await;
        let service = Arc::new(notification_service(&resources));
        let router = NotificationRoutes::routes(Arc::clone(&resources));

        notification_triggers::trigger_routine_post(
            &service,
            user.id,
            tenant,
            "conv-88",
            "Coach Alice",
            None,
        )
        .await;
        sleep(Duration::from_millis(300)).await;

        let rows = feed(&router, &token).await;
        let row = rows.first().expect("the feed returns the row");
        assert_eq!(row["title"], "Message de ton agent");
        assert_eq!(row["body"], "Coach Alice t'a envoyé un message");
        assert_eq!(row["actions"][0]["id"], "reply");
        assert_eq!(row["actions"][0]["title"], "Répondre");
        let stored_id = row["id"].as_str().unwrap().to_owned();

        // Same row, different reader language: no re-dispatch, no new row.
        resources
            .common
            .repos
            .users
            .update_locale(user.id, "en")
            .await
            .unwrap();

        let rows = feed(&router, &token).await;
        let row = rows.first().expect("the feed returns the same row");
        assert_eq!(row["id"].as_str().unwrap(), stored_id);
        assert_eq!(row["title"], "Message from your agent");
        assert_eq!(row["body"], "Coach Alice sent you a message");
        assert_eq!(row["actions"][0]["title"], "Reply");
    }

    /// A coach publishing onto an athlete's own plan that has no race yet
    /// (carnet#1841) sends the notice that names none: never the sentence
    /// with an empty slot where the race would be.
    #[tokio::test]
    async fn a_publish_for_a_plan_with_no_race_names_none() {
        let resources = create_test_server_resources().await.unwrap();
        let (user, token) = create_test_tenant(&resources, "event_no_race@example.com")
            .await
            .unwrap();
        let token = format!("Bearer {token}");
        let tenant = tenant_of(&resources, user.id).await;
        let service = Arc::new(notification_service(&resources));
        let router = NotificationRoutes::routes(Arc::clone(&resources));

        notification_triggers::trigger_coach_plan_published(
            &service,
            user.id,
            tenant,
            "Casey Coach",
            None,
            TransportPolicy::AnyTransport,
        )
        .await;
        sleep(Duration::from_millis(300)).await;

        let rows = feed(&router, &token).await;
        let row = rows.first().expect("the feed returns the notice");
        assert_eq!(
            row["title"], "Plan publié par Casey Coach",
            "bug: a publish with no race keeps the published-plan title"
        );
        assert_eq!(
            row["body"],
            "Casey Coach a publié ton plan d’entraînement. Tu le retrouves sur l’Accueil."
        );

        resources
            .common
            .repos
            .users
            .update_locale(user.id, "en")
            .await
            .unwrap();
        let rows = feed(&router, &token).await;
        let row = rows.first().expect("the feed returns the same notice");
        assert_eq!(
            row["body"],
            "Casey Coach published your training plan. You'll find it on Home."
        );
    }

    /// A row written before the event vocabulary carries no parameters, so the
    /// feed shows the text it was stored with rather than an empty sentence.
    #[tokio::test]
    async fn a_row_without_parameters_keeps_its_stored_text() {
        use pierre_notifications::models::CreateNotificationParams;

        let resources = create_test_server_resources().await.unwrap();
        let (user, token) = create_test_tenant(&resources, "event_legacy@example.com")
            .await
            .unwrap();
        let token = format!("Bearer {token}");
        let tenant = tenant_of(&resources, user.id).await;
        let service = notification_service(&resources);
        let router = NotificationRoutes::routes(Arc::clone(&resources));

        service
            .create_notification(&CreateNotificationParams {
                user_id: user.id,
                tenant_id: tenant,
                category: NotificationCategory::Coach,
                notification_type: NotificationEvent::AgentMessage.wire().to_owned(),
                title: "Message from your coach".to_owned(),
                body: "Coach Alice sent you a message".to_owned(),
                data: Some(serde_json::json!({ "screen": "coach", "id": "conv-legacy" })),
                image_url: None,
                actions: None,
                transport_policy: PushTransportPolicy::AnyTransport,
            })
            .await
            .unwrap();

        let rows = feed(&router, &token).await;
        let row = rows
            .first()
            .expect("the feed returns the pre-vocabulary row");
        assert_eq!(row["title"], "Message from your coach");
        assert_eq!(row["body"], "Coach Alice sent you a message");
    }

    /// Every trigger, not only the agent one, records its event and reads in
    /// the athlete's language.
    #[tokio::test]
    async fn every_trigger_renders_in_the_athletes_language() {
        let resources = create_test_server_resources().await.unwrap();
        let (user, _token) = create_test_tenant(&resources, "event_all@example.com")
            .await
            .unwrap();
        let tenant = tenant_of(&resources, user.id).await;
        let service = Arc::new(notification_service(&resources));

        notification_triggers::trigger_training_load_alert(&service, user.id, tenant, 85.0, None)
            .await;
        notification_triggers::trigger_low_recovery_score(&service, user.id, tenant, 32.0, None)
            .await;
        notification_triggers::trigger_overtraining_warning(&service, user.id, tenant, None).await;
        notification_triggers::trigger_personal_record(
            &service,
            user.id,
            tenant,
            "act-2",
            "half_marathon",
            "1:32:14",
            TransportPolicy::AnyTransport,
        )
        .await;
        notification_triggers::trigger_fitness_improvement(
            &service, user.id, tenant, "FTP", "265 W", None,
        )
        .await;
        notification_triggers::trigger_agent_updated(&service, user.id, tenant, "Marathon Agent")
            .await;
        notification_triggers::trigger_agent_assigned(&service, user.id, tenant, "Recovery Agent")
            .await;
        notification_triggers::trigger_sync_failure(&service, user.id, tenant, "Strava").await;
        notification_triggers::trigger_coach_plan_published(
            &service,
            user.id,
            tenant,
            "Casey Coach",
            Some("Big Red"),
            TransportPolicy::AnyTransport,
        )
        .await;
        notification_triggers::trigger_coach_plan_pushed(
            &service,
            user.id,
            tenant,
            "Casey Coach",
            notification_triggers::LinkPlatform {
                provider: "intervals_icu",
                name: "Intervals.icu",
            },
        )
        .await;
        sleep(Duration::from_millis(600)).await;

        let (rows, _, _) = service
            .list_notifications(user.id, tenant, 50, 0, None, false)
            .await
            .unwrap();
        assert_eq!(rows.len(), 10, "every trigger persists exactly one row");

        let expected = [
            (
                "training_load_alert",
                "Charge d'entraînement élevée",
                "Ta charge aiguë est à 85 — pense à une journée de récupération",
            ),
            (
                "low_recovery_score",
                "Score de récupération bas",
                "Ton score de récupération est de 32/100 — journée facile recommandée",
            ),
            (
                "overtraining_warning",
                "Risque de surentraînement détecté",
                "La tendance de ta charge d'entraînement indique une accumulation de fatigue",
            ),
            (
                "personal_record",
                "Nouveau record personnel !",
                "Nouveau record sur semi-marathon : 1:32:14",
            ),
            (
                "fitness_improvement",
                "Progrès de forme détecté",
                "Ton FTP est passé à 265 W",
            ),
            // What an administrator did, never a plan change nobody made.
            (
                "agent_updated",
                "Agent mis à jour",
                "Un administrateur a mis à jour Marathon Agent.",
            ),
            (
                "agent_assigned",
                "Nouvel agent",
                "Un administrateur a ajouté Recovery Agent à tes agents.",
            ),
            // The body names the provider and what to do, never the
            // provider's own error.
            (
                "sync_failure",
                "Échec de synchronisation Strava",
                "Dravr n'a pas pu récupérer tes dernières données Strava. Nouvel essai automatique ; reconnecte-toi si ça persiste.",
            ),
            (
                "coach_plan_published",
                "Plan publié par Casey Coach",
                "Casey Coach a publié ton plan d’entraînement pour Big Red. Tu le retrouves sur l’Accueil.",
            ),
            // The title names only the provider, as `{1}`: the coach still
            // holds `{0}` in the list the title fills from.
            (
                "coach_plan_pushed",
                "Séances ajoutées à ton calendrier Intervals.icu",
                "Casey Coach a ajouté les séances de ton plan à ton calendrier Intervals.icu.",
            ),
        ];

        for (wire, title, body) in expected {
            let row = rows
                .iter()
                .find(|row| row.notification_type == wire)
                .unwrap_or_else(|| panic!("no row for {wire}"));
            assert_eq!(row.title, title, "{wire} title");
            assert_eq!(row.body, body, "{wire} body");
            assert!(
                event_params(row.data.as_ref()).is_some(),
                "{wire} must store its parameters"
            );
        }
    }

    /// What a lock screen shows reads generic in each of the five languages
    /// (carnet#1857): the check-in names nothing of sleep, recovery or
    /// health, and the words a record, an improvement, a missed watch, a link
    /// notice, a coach's plan, threshold or proposal notice and a
    /// data-request reminder push in place of their own carry no slot to
    /// fill (so no one's name and no company's), no number and no health
    /// word — while the full title they replace does name someone.
    #[tokio::test]
    async fn the_lock_screen_words_read_generic_in_every_language() {
        let resources = create_test_server_resources().await.unwrap();
        let strings = &resources.mcp.messaging_strings_registry;
        // Sleep, HRV, recovery and health, in each of the five languages.
        let health_words = [
            "sleep",
            "hrv",
            "recovery",
            "health",
            "sommeil",
            "récup",
            "santé",
            "sueño",
            "recuper",
            "salud",
            "schlaf",
            "erholung",
            "gesundheit",
            "sono",
            "saúde",
        ];
        let generic = [
            NotificationEvent::PersonalRecord,
            NotificationEvent::FitnessImprovement,
            NotificationEvent::WatchPushFailedCoach,
            NotificationEvent::OwnPlanChangedCoach,
            NotificationEvent::DelegationProposed,
            NotificationEvent::DelegationConfirmed,
            NotificationEvent::DelegationDeclined,
            NotificationEvent::DelegationOffRoster,
            NotificationEvent::DelegationOffCoachRoster,
            NotificationEvent::CoachPlanPublished,
            NotificationEvent::CoachPlanPushed,
            NotificationEvent::CoachPhysiologySet,
            NotificationEvent::PlanProposalApproved,
            NotificationEvent::PlanProposalCoachSilent,
            NotificationEvent::DataAccessRequestDueSoon,
            NotificationEvent::DataAccessRequestOverdue,
        ];
        // The events whose own words name a person or a company in their
        // `{0}` slot: their lock words are what keeps that name off the lock
        // screen.
        let named = [
            NotificationEvent::WatchPushFailedCoach,
            NotificationEvent::OwnPlanChangedCoach,
            NotificationEvent::DelegationProposed,
            NotificationEvent::DelegationConfirmed,
            NotificationEvent::DelegationDeclined,
            NotificationEvent::DelegationOffRoster,
            NotificationEvent::DelegationOffCoachRoster,
            NotificationEvent::CoachPlanPublished,
            NotificationEvent::CoachPlanPushed,
            NotificationEvent::CoachPhysiologySet,
            NotificationEvent::PlanProposalApproved,
            NotificationEvent::PlanProposalCoachSilent,
            NotificationEvent::DataAccessRequestDueSoon,
            NotificationEvent::DataAccessRequestOverdue,
        ];
        for locale in ["en", "fr", "es", "de", "pt"] {
            for event in named {
                let own: Vec<String> = [event.title_key(), event.body_key()]
                    .into_iter()
                    .map(|key| {
                        strings
                            .get_exact(key, locale)
                            .unwrap_or_else(|| panic!("bug: {key} has no {locale} text"))
                    })
                    .collect();
                assert!(
                    own.iter().any(|text| text.contains("{0}")),
                    "bug: {event:?}'s own {locale} words no longer name anyone, so this test \
                     no longer proves its lock words hide a name: {own:?}"
                );
                let lock_keys = event.lock_screen_keys().unwrap_or_else(|| {
                    panic!("bug: {event:?} pushes its own named title to a lock screen")
                });
                for key in <[&str; 2]>::from(lock_keys) {
                    let text = strings
                        .get_exact(key, locale)
                        .unwrap_or_else(|| panic!("bug: {key} has no {locale} text"));
                    assert!(
                        !text.contains("{0}") && !text.contains("{1}"),
                        "bug: {key} keeps a name slot on a {locale} lock screen: {text}"
                    );
                }
            }
        }
        let mut keys = vec![
            NotificationEvent::CheckIn.title_key(),
            NotificationEvent::CheckIn.body_key(),
        ];
        for event in generic {
            let pair = event
                .lock_screen_keys()
                .unwrap_or_else(|| panic!("bug: {event:?} pushes its own words to a lock screen"));
            keys.extend(<[&str; 2]>::from(pair));
        }
        for locale in ["en", "fr", "es", "de", "pt"] {
            for key in &keys {
                let text = strings
                    .get_exact(key, locale)
                    .unwrap_or_else(|| panic!("bug: {key} has no {locale} text"));
                let lower = text.to_lowercase();
                assert!(
                    health_words.iter().all(|word| !lower.contains(word)),
                    "bug: {key} names health on a {locale} lock screen: {text}"
                );
                assert!(
                    !text.contains('{') && !text.chars().any(|c| c.is_ascii_digit()),
                    "bug: {key} carries a number or a slot on a {locale} lock screen: {text}"
                );
            }
        }
    }

    /// The server's own localizer renders the lock-screen words in the
    /// recipient's stored language, never the event's own words, and has
    /// none for an event whose own words may show on a lock screen.
    #[tokio::test]
    async fn the_lock_screen_words_follow_the_recipients_language() {
        let resources = create_test_server_resources().await.unwrap();
        let (user, _token) = create_test_tenant(&resources, "lock_locale@example.com")
            .await
            .unwrap();
        let tenant = tenant_of(&resources, user.id).await;
        let strings = Arc::clone(&resources.mcp.messaging_strings_registry);
        let localizer = UserLocaleNotificationLocalizer::new(
            Arc::clone(&resources.common.repos),
            Arc::clone(&strings),
        );
        let dispatch = |event: NotificationEvent, params: Value| EventDispatch {
            user_id: user.id,
            tenant_id: tenant,
            category: NotificationCategory::Achievement,
            event,
            params,
            route: json!({}),
            actions: None,
            bypass_frequency_cap: true,
            transport_policy: TransportPolicy::AnyTransport,
        };
        let record = dispatch(
            NotificationEvent::PersonalRecord,
            json!({ "distance": "5k", "time_display": "19:42" }),
        );
        let (title_key, body_key) = NotificationEvent::PersonalRecord
            .lock_screen_keys()
            .expect("bug: a personal record has no lock-screen words");

        for locale in ["de", "fr"] {
            resources
                .common
                .repos
                .users
                .update_locale(user.id, locale)
                .await
                .unwrap();
            let text = localizer
                .localize_for_lock_screen(&record)
                .await
                .unwrap_or_else(|| panic!("bug: no {locale} lock-screen words for a record"));
            assert_eq!(
                Some(text.title.clone()),
                strings.get_exact(title_key, locale),
                "bug: the lock-screen title is not the {locale} lock words"
            );
            assert_eq!(
                Some(text.body.clone()),
                strings.get_exact(body_key, locale),
                "bug: the lock-screen body is not the {locale} lock words"
            );
            assert!(
                !text.title.contains("19:42") && !text.body.contains("19:42"),
                "bug: the record's time reached the {locale} lock screen: {text:?}"
            );
            assert!(
                text.action_titles.is_empty(),
                "bug: lock-screen words carried action labels: {text:?}"
            );
        }

        assert!(
            localizer
                .localize_for_lock_screen(&dispatch(NotificationEvent::CheckIn, json!({})))
                .await
                .is_none(),
            "bug: a check-in, whose own words may show, got lock-screen words"
        );
    }

    /// Every event the vocabulary declares round-trips through its wire form,
    /// so a stored `notification_type` always resolves back to its event.
    #[tokio::test]
    async fn every_event_round_trips_through_its_wire_form() {
        for event in [
            NotificationEvent::TrainingLoadAlert,
            NotificationEvent::LowRecoveryScore,
            NotificationEvent::OvertrainingWarning,
            NotificationEvent::PersonalRecord,
            NotificationEvent::FitnessImprovement,
            NotificationEvent::AgentMessage,
            NotificationEvent::AgentUpdated,
            NotificationEvent::AgentAssigned,
            NotificationEvent::SyncFailure,
            NotificationEvent::SeatReleaseWarning,
            NotificationEvent::DataAccessRequestDueSoon,
            NotificationEvent::DataAccessRequestOverdue,
            NotificationEvent::DelegationProposed,
            NotificationEvent::DelegationConfirmed,
            NotificationEvent::DelegationDeclined,
            NotificationEvent::DelegationOffRoster,
            NotificationEvent::DelegationOffCoachRoster,
            NotificationEvent::CoachPlanPublished,
            NotificationEvent::CoachPlanPushed,
            NotificationEvent::CoachPhysiologySet,
            NotificationEvent::PersonaDigest,
            NotificationEvent::PersonaDailyDigest,
            NotificationEvent::PersonaSessionDigest,
            NotificationEvent::PersonaAthleteDigest,
            NotificationEvent::GroupWeeklyDigest,
            NotificationEvent::CoachAccessGranted,
            NotificationEvent::CoachAccessDeclined,
            NotificationEvent::CheckInAlert,
            NotificationEvent::CoachDigest,
            NotificationEvent::WhatsNewPublished,
            NotificationEvent::CheckIn,
        ] {
            assert_eq!(NotificationEvent::from_wire(event.wire()), Some(event));
        }
        assert_eq!(NotificationEvent::from_wire("not_an_event"), None);
    }
}
