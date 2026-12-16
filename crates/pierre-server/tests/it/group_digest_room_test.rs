// ABOUTME: The group weekly digest goes where the group's mode says — its chat, its managers or nowhere — once a week
// ABOUTME: Sends each due group its digest with a recording chat poster and channel sink; covers the modes, ledger, locale and poster
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai
#![cfg(all(
    feature = "client-notifications",
    feature = "client-messaging",
    feature = "client-groups"
))]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

mod group_digest_room_tests {
    use dravr_tronc::dates::Zone;
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};

    use async_trait::async_trait;
    use dravr_canot::channels::discord::renderer::DiscordRenderer;
    use dravr_canot::channels::slack::renderer::SlackRenderer;
    use dravr_canot::renderer::ResponseRenderer;
    use dravr_tronc::dates::{CivilDate, Elapsed, Timestamp};
    use pierre_contremaitre::messaging_strings::KEY_REPLY_GARMIN_ATTRIBUTION;
    use pierre_core::constants::oauth_providers::GarminContribution;
    use pierre_core::models::agents::{AgentCategory, AgentVisibility, CreateSystemAgentRequest};
    use pierre_core::models::groups::{
        CoachConsents, CoachingGroup, GroupDigestMode, GroupMember, GroupRespondMode, GroupRole,
        MemberFitnessSnapshot, OvertrainingRiskLevel,
    };
    use pierre_core::models::messaging::{ChannelType, MessageContent};
    use pierre_core::models::{
        Activity, ActivityBuilder, SportType, Tenant, TenantId, UnitSystem, User, UserStatus,
    };
    use pierre_database::backends::factory::DatabaseBackend;
    use pierre_database::backends::{CreateChannelLinkParams, MessagingRepository};
    use pierre_database::repositories::DigestClaim;
    use pierre_database::RepositoryRegistry;
    use pierre_groups::strategies::tier::tier_enables_digest;
    use pierre_mcp_server::mcp::resources::ServerContext;
    use pierre_mcp_server::services::group_chat_poster::ServerGroupChatPoster;
    use pierre_notifications::NotificationEvent;
    use pierre_notifications::{
        DispatchRequest, NotificationChannelSink, NotificationService, TenantId as CommTenantId,
    };
    use pierre_routes_groups::group_digest::{room_digest_params, send_group_digest, DigestRun};
    use pierre_routes_groups::group_digest_slot::week_key;
    use pierre_services::group_chat_poster::GroupChatPoster;
    use pierre_services::notification_localizer::UserLocaleNotificationLocalizer;
    use pierre_services::notification_text::NotificationTextRenderer;
    use pierre_test_support::account::accept_current_terms;
    use pierre_test_support::delegation::grant_coach_access;
    use pierre_test_support::numbers::mentions_number;
    use pierre_tool_runtime::runtime::ToolRuntime;
    use serde_json::{Map, Value};
    use uuid::Uuid;

    use crate::common::create_test_server_resources;
    use crate::messaging_fixtures::{
        create_test_db, seed_user, CapturingChannel, FailingChannel, FakeResolver,
    };

    /// The French scope line for a group where `shared` of `roster` share.
    fn french_scope(shared: usize, roster: usize) -> String {
        format!(
            "Ce récap ne couvre que les membres qui partagent leur entraînement avec le groupe \
             ({shared} sur {roster}). Pour y apparaître, envoie /group consent yes"
        )
    }

    /// The French opening of a manager's copy that covers `visible` of
    /// `roster` members.
    fn french_manager_scope(visible: usize, roster: usize) -> String {
        format!(
            "Ce récap ne couvre que les membres qui partagent leur entraînement avec toi \
             ({visible} sur {roster})."
        )
    }

    const FRENCH_ALL_CLEAR: &str = "Rien à signaler côté forme et assiduité cette semaine.";

    /// The first Monday after today. A week is owed only when its Monday slot
    /// comes after the group was created, and every group here is created at
    /// the real clock, so the ticks are anchored on the Monday still ahead.
    fn next_monday() -> CivilDate {
        let today = Timestamp::now().utc_date();
        today + Elapsed::days(7 - i64::from(today.weekday().num_days_from_monday()))
    }

    /// 08:00 in Montreal on [`next_monday`], the slot every zoned group here
    /// is anchored on.
    fn monday_morning_montreal() -> Timestamp {
        let local = next_monday().and_hms(8, 0, 0).unwrap();
        Zone::from_name("America/Toronto")
            .unwrap()
            .resolve(local)
            .single()
            .unwrap()
    }

    // ── Test doubles ────────────────────────────────────────────────────
    //
    // Mocks are test-only: the assertion point is what the digest decides to
    // post and to whom. The real poster's escape/split/send path is covered
    // below against a capturing adapter, and the real sink by the messaging
    // sink's own suite.

    /// Records every chat post instead of reaching a channel.
    #[derive(Default)]
    struct RecordingPoster {
        posts: Mutex<Vec<(TenantId, ChannelType, String, String)>>,
        /// When set, the chat takes nothing: every post reports 0 parts, as a
        /// bot removed from the group or a missing channel config would.
        refuse: AtomicBool,
    }

    impl RecordingPoster {
        fn posts(&self) -> Vec<(TenantId, ChannelType, String, String)> {
            self.posts.lock().unwrap().clone()
        }
    }

    #[async_trait]
    impl GroupChatPoster for RecordingPoster {
        async fn post(
            &self,
            tenant_id: TenantId,
            channel_type: ChannelType,
            chat_id: &str,
            text: &str,
        ) -> usize {
            self.posts.lock().unwrap().push((
                tenant_id,
                channel_type,
                chat_id.to_owned(),
                text.to_owned(),
            ));
            usize::from(!self.refuse.load(Ordering::SeqCst))
        }
    }

    /// Records every notification the pipeline hands to a linked chat channel.
    #[derive(Default)]
    struct RecordingSink {
        delivered: Mutex<Vec<(Uuid, String)>>,
    }

    impl RecordingSink {
        fn recipients(&self) -> Vec<Uuid> {
            self.delivered
                .lock()
                .unwrap()
                .iter()
                .map(|(user, _)| *user)
                .collect()
        }
    }

    #[async_trait]
    impl NotificationChannelSink for RecordingSink {
        async fn deliver(&self, request: &DispatchRequest) -> usize {
            self.delivered
                .lock()
                .unwrap()
                .push((request.user_id, request.body.clone()));
            1
        }
    }

    // ── Fixtures ────────────────────────────────────────────────────────

    /// What one pass over every due group did.
    #[derive(Debug, Clone, Copy, Default)]
    struct DigestTickOutcome {
        /// Tenants whose plan sends a digest.
        tenants_eligible: usize,
        /// Groups whose week was claimed and whose digest was built.
        groups_reported: usize,
        /// Groups whose digest reached their own chat.
        room_posts: usize,
        /// Manager notification attempts.
        dispatched: usize,
        /// Record, post, dispatch or ledger errors.
        errors: usize,
    }

    struct Harness {
        resources: Arc<ServerContext>,
        runtime: Arc<dyn ToolRuntime>,
        service: NotificationService,
        sink: Arc<RecordingSink>,
        poster: Arc<RecordingPoster>,
    }

    impl Harness {
        async fn new() -> Self {
            let resources = create_test_server_resources().await.unwrap();
            let sink = Arc::new(RecordingSink::default());
            let service = match resources.agent.database.backend() {
                DatabaseBackend::SQLite(sqlite) => {
                    NotificationService::from_sqlite(sqlite.pool().clone())
                }
                #[cfg(feature = "postgresql")]
                DatabaseBackend::PostgreSQL(pg) => {
                    NotificationService::from_postgres(pg.pool().clone())
                }
            }
            .with_localizer(Arc::new(UserLocaleNotificationLocalizer::new(
                Arc::clone(&resources.common.repos),
                Arc::clone(&resources.mcp.messaging_strings_registry),
            )))
            .with_channel_sink(Arc::<RecordingSink>::clone(&sink));
            let runtime: Arc<dyn ToolRuntime> = Arc::<ServerContext>::clone(&resources);
            Self {
                resources,
                runtime,
                service,
                sink,
                poster: Arc::new(RecordingPoster::default()),
            }
        }

        /// Send every group of a tenant whose plan sends a digest the
        /// digest of the week whose Monday slot is `now`, as the routine
        /// engine does for each group when its slot opens. When the slot is
        /// open is the engine's (`routine_group_digest_test`).
        async fn tick(&self, now: Timestamp) -> DigestTickOutcome {
            let repos = &self.resources.common.repos;
            let mut outcome = DigestTickOutcome::default();
            for tenant in repos.tenants.get_all().await.unwrap() {
                if !tier_enables_digest(&tenant.plan) {
                    continue;
                }
                outcome.tenants_eligible += 1;
                let groups = repos
                    .groups
                    .list_active_groups_for_tenant(tenant.id)
                    .await
                    .unwrap();
                for group in groups {
                    let run = send_group_digest(
                        &self.resources,
                        &self.runtime,
                        Some(&self.service),
                        Some(self.poster.as_ref()),
                        &group,
                        now,
                        now,
                    )
                    .await
                    .unwrap();
                    if let DigestRun::Sent(sent) = run {
                        outcome.groups_reported += 1;
                        outcome.room_posts += usize::from(sent.room_post.is_some());
                        outcome.dispatched += sent.dispatched;
                        outcome.errors += sent.errors;
                    }
                }
            }
            outcome
        }

        /// An active user with a display name, a locale and maybe a zone.
        async fn person(&self, name: &str, locale: &str, zone: Option<&str>) -> Uuid {
            let id = self.person_owing_terms(name, locale).await;
            accept_current_terms(&self.resources.common.repos, id)
                .await
                .unwrap();
            if let Some(zone) = zone {
                self.resources
                    .common
                    .repos
                    .users
                    .set_timezone(id, zone)
                    .await
                    .unwrap();
            }
            id
        }

        /// An active new user who never accepted the Terms (carnet#1081).
        async fn person_owing_terms(&self, name: &str, locale: &str) -> Uuid {
            let email = format!("{}@digest.example.com", Uuid::new_v4());
            let mut user = User::new(email, "not-a-login".to_owned(), Some(name.to_owned()));
            user.user_status = UserStatus::Active;
            let id = user.id;
            let users = &self.resources.common.repos.users;
            users.create(&user).await.unwrap();
            users.update_locale(id, locale).await.unwrap();
            id
        }

        /// A tenant on a plan whose tier enables the weekly digest.
        async fn tenant(&self, owner: Uuid) -> TenantId {
            let id = TenantId::generate();
            self.resources
                .common
                .repos
                .tenants
                .create(&Tenant {
                    id,
                    name: format!("Digest tenant {id}"),
                    slug: format!("digest-{id}"),
                    domain: None,
                    plan: "professional".to_owned(),
                    owner_user_id: owner,
                    created_at: Timestamp::now(),
                    updated_at: Timestamp::now(),
                })
                .await
                .unwrap();
            // The owner's home tenant holds their stored history too: a
            // coach's read of a member reads their weeks there.
            self.resources
                .common
                .repos
                .activity_cache
                .upsert_activities(owner, &id, "strava", &[ride_long_ago(owner)])
                .await
                .unwrap();
            id
        }

        /// A group owned by the first of `members` under `tenant` (see
        /// [`seed_group`]).
        async fn group(
            &self,
            tenant: TenantId,
            name: &str,
            digest_mode: GroupDigestMode,
            chat: Option<(&str, &str)>,
            members: &[(Uuid, GroupRole, bool)],
        ) -> Uuid {
            seed_group(
                &self.resources.common.repos,
                tenant,
                name,
                digest_mode,
                chat,
                members,
            )
            .await
        }

        /// The digest rows stored for `user` under `tenant`, newest first.
        async fn digest_rows(&self, user: Uuid, tenant: TenantId) -> Vec<String> {
            let (rows, _, _) = self
                .service
                .list_notifications(user, CommTenantId(tenant.as_uuid()), 20, 0, None, false)
                .await
                .unwrap();
            rows.into_iter()
                .filter(|row| row.notification_type == "group_weekly_digest")
                .map(|row| row.body)
                .collect()
        }
    }

    /// A group owned by the first of `members` under `tenant`, sending its
    /// digest as `digest_mode` says, bound to `chat` when given, with each
    /// member's role and consent. Every group here names its mode: the
    /// default is off, which sends nothing.
    async fn seed_group(
        repos: &RepositoryRegistry,
        tenant: TenantId,
        name: &str,
        digest_mode: GroupDigestMode,
        chat: Option<(&str, &str)>,
        members: &[(Uuid, GroupRole, bool)],
    ) -> Uuid {
        let owner = members[0].0;
        let agent = repos
            .agents
            .create_system_agent(
                owner,
                tenant,
                &CreateSystemAgentRequest {
                    title: format!("Coach {name}"),
                    description: None,
                    system_prompt: "You are a test coach.".to_owned(),
                    category: AgentCategory::Training,
                    tags: vec![],
                    sample_prompts: vec![],
                    visibility: AgentVisibility::Global,
                },
            )
            .await
            .unwrap();
        let id = Uuid::new_v4();
        let now = Timestamp::now();
        repos
            .groups
            .create_group(
                tenant,
                &CoachingGroup {
                    id,
                    tenant_id: tenant.to_string(),
                    name: name.to_owned(),
                    description: None,
                    agent_id: agent.id.to_string(),
                    owner_id: owner,
                    coach_user_id: None,
                    peer_data_sharing: true,
                    // Mentions-only rooms still get the digest: the mode
                    // governs replies.
                    respond_mode: GroupRespondMode::Mentions,
                    digest_mode,
                    max_members: 20,
                    is_active: true,
                    channel_type: chat.map(|(channel, _)| channel.to_owned()),
                    channel_chat_id: chat.map(|(_, chat_id)| chat_id.to_owned()),
                    chat_connection: None,
                    created_at: now,
                    updated_at: now,
                },
            )
            .await
            .unwrap();
        for (user_id, role, consent) in members {
            repos
                .groups
                .add_member(&GroupMember {
                    id: Uuid::new_v4(),
                    group_id: id,
                    user_id: *user_id,
                    tenant_id: tenant.to_string(),
                    role: *role,
                    peer_sharing_consent: *consent,
                    coach_sharing_consent: *consent,
                    coach_sharing_consent_at: None,
                    coach_consents: CoachConsents::default(),
                    consent_given_at: now,
                    joined_at: now,
                    left_at: None,
                    display_name: None,
                })
                .await
                .unwrap();
            // A ride stored eight weeks back: each member's weeks are ones
            // their stored history vouches for, so a week without training
            // is a real 0 km in the digest rather than a week with no figure.
            repos
                .activity_cache
                .upsert_activities(*user_id, &tenant, "strava", &[ride_long_ago(*user_id)])
                .await
                .unwrap();
        }
        id
    }

    /// An hour's ride eight weeks before now, before every week a digest
    /// reads and after its history's lookback starts.
    fn ride_long_ago(user_id: Uuid) -> Activity {
        ActivityBuilder::new(
            format!("long-ago-{user_id}"),
            "Sortie".to_owned(),
            SportType::Ride,
            Timestamp::now() - Elapsed::weeks(8),
            3_600,
            "strava".to_owned(),
        )
        .distance_meters(30_000.0)
        .build()
    }

    // ── The group's chat ────────────────────────────────────────────────

    /// The Telegram digest that motivated this: posted once into the group's
    /// chat, in French, naming only the members who share — while both managers
    /// keep their own copy in the app, over the members who share with them,
    /// and nothing reaches their DMs.
    #[tokio::test]
    async fn a_bound_group_gets_its_digest_in_its_chat_and_managers_keep_it_in_app() {
        let h = Harness::new().await;
        let alice = h
            .person("Alice Martin", "fr", Some("America/Toronto"))
            .await;
        let bruno = h.person("Bruno Roy", "fr", None).await;
        let zoe = h.person("Zoé Tremblay", "fr", None).await;
        let tenant = h.tenant(alice).await;
        h.group(
            tenant,
            "Les Rouleurs",
            GroupDigestMode::Chat,
            Some(("telegram", "-1005284201188")),
            &[
                (alice, GroupRole::Owner, true),
                (bruno, GroupRole::Admin, true),
                (zoe, GroupRole::Member, false),
            ],
        )
        .await;

        let outcome = h.tick(monday_morning_montreal()).await;
        assert_eq!(outcome.groups_reported, 1, "{outcome:?}");
        assert_eq!(outcome.room_posts, 1, "{outcome:?}");
        assert_eq!(outcome.dispatched, 2, "{outcome:?}");
        assert_eq!(outcome.errors, 0, "{outcome:?}");

        let posts = h.poster.posts();
        assert_eq!(posts.len(), 1, "one post into the group's chat");
        let (post_tenant, channel, chat_id, text) = &posts[0];
        assert_eq!(*post_tenant, tenant, "the group's tenant owns the channel");
        assert_eq!(*channel, ChannelType::Telegram);
        assert_eq!(chat_id, "-1005284201188");
        let opening = format!(
            "🔔 Récap hebdo : Les Rouleurs\n\n{}\n\n2/2 membres actifs cette semaine",
            french_scope(2, 3)
        );
        assert!(text.starts_with(&opening), "{text}");
        assert!(text.contains("• Alice Martin : 0,0 km"), "{text}");
        assert!(text.contains("• Bruno Roy : 0,0 km"), "{text}");
        assert!(
            !text.contains("Zoé"),
            "a member who does not share is never named: {text}"
        );
        assert!(!text.contains("3/"), "nor counted: {text}");

        assert!(
            h.sink.recipients().is_empty(),
            "no manager gets the digest again in a DM"
        );
        for manager in [alice, bruno] {
            let rows = h.digest_rows(manager, tenant).await;
            assert_eq!(rows.len(), 1, "one in-app digest per manager");
            let opening = format!("{}\n\n2/2 membres actifs", french_manager_scope(2, 3));
            assert!(
                rows[0].starts_with(&opening),
                "each manager's copy opens on its scope, two of three members: {}",
                rows[0]
            );
            assert!(
                !rows[0].contains("Zoé"),
                "a manager is never shown a member who does not share with them: {}",
                rows[0]
            );
        }
        assert!(
            h.digest_rows(zoe, tenant).await.is_empty(),
            "members get the chat copy only"
        );

        // Later the same week: the week is closed, nothing goes out again.
        let tuesday = monday_morning_montreal() + Elapsed::hours(26);
        let again = h.tick(tuesday).await;
        assert_eq!(again.groups_reported, 0, "{again:?}");
        assert_eq!(h.poster.posts().len(), 1);
        assert_eq!(h.digest_rows(alice, tenant).await.len(), 1);
    }

    /// A member who shares with the room but owes the Terms is named in
    /// neither the chat's copy nor a manager's (carnet#1081); the digest still
    /// goes out over the others, and its scope line counts them in the group.
    #[tokio::test]
    async fn a_member_who_owes_the_terms_is_in_no_copy() {
        let h = Harness::new().await;
        let alice = h
            .person("Alice Martin", "fr", Some("America/Toronto"))
            .await;
        let bruno = h.person("Bruno Roy", "fr", None).await;
        let zoe = h.person_owing_terms("Zoé Tremblay", "fr").await;
        let tenant = h.tenant(alice).await;
        h.group(
            tenant,
            "Les Rouleurs",
            GroupDigestMode::Chat,
            Some(("telegram", "-1005284201189")),
            &[
                (alice, GroupRole::Owner, true),
                (bruno, GroupRole::Admin, true),
                (zoe, GroupRole::Member, true),
            ],
        )
        .await;

        let outcome = h.tick(monday_morning_montreal()).await;
        assert_eq!(outcome.room_posts, 1, "{outcome:?}");
        assert_eq!(outcome.errors, 0, "{outcome:?}");
        let posts = h.poster.posts();
        assert_eq!(posts.len(), 1, "one post into the group's chat");
        let text = &posts[0].3;
        assert!(text.contains("• Alice Martin : 0,0 km"), "{text}");
        assert!(text.contains("• Bruno Roy : 0,0 km"), "{text}");
        assert!(
            !text.contains("Zoé"),
            "bug: the chat copy names a member who owes the Terms: {text}"
        );
        assert!(
            text.contains(&french_scope(2, 3)),
            "bug: the chat copy's scope leaves the held member out of the group: {text}"
        );
        for manager in [alice, bruno] {
            let rows = h.digest_rows(manager, tenant).await;
            assert_eq!(rows.len(), 1, "one in-app digest per manager");
            assert!(
                !rows[0].contains("Zoé"),
                "bug: a manager's copy names a member who owes the Terms: {}",
                rows[0]
            );
            assert!(
                rows[0].contains(&french_manager_scope(2, 3)),
                "bug: a manager's scope leaves the held member out of the group: {}",
                rows[0]
            );
        }
    }

    /// A group whose every member owes the Terms gets no digest, never one
    /// with a title and no week (carnet#1081).
    #[tokio::test]
    async fn a_group_whose_members_all_owe_the_terms_gets_no_digest() {
        let h = Harness::new().await;
        let alice = h.person_owing_terms("Alice Martin", "fr").await;
        let zoe = h.person_owing_terms("Zoé Tremblay", "fr").await;
        let tenant = h.tenant(alice).await;
        h.group(
            tenant,
            "Les Rouleurs",
            GroupDigestMode::Chat,
            Some(("telegram", "-1005284201190")),
            &[
                (alice, GroupRole::Owner, true),
                (zoe, GroupRole::Member, true),
            ],
        )
        .await;

        let outcome = h.tick(monday_morning_montreal()).await;
        assert_eq!(outcome.groups_reported, 0, "{outcome:?}");
        assert_eq!(outcome.room_posts, 0, "{outcome:?}");
        assert_eq!(outcome.dispatched, 0, "{outcome:?}");
        assert_eq!(outcome.errors, 0, "{outcome:?}");
        assert!(h.poster.posts().is_empty(), "bug: a blank digest is posted");
        assert!(
            h.digest_rows(alice, tenant).await.is_empty(),
            "bug: a manager gets a blank digest"
        );

        // The same slot once one of them accepts: the group was reached all
        // along, and holding it back did not use its week up.
        accept_current_terms(&h.resources.common.repos, alice)
            .await
            .unwrap();
        let outcome = h.tick(monday_morning_montreal()).await;
        assert_eq!(outcome.groups_reported, 1, "{outcome:?}");
        assert_eq!(
            outcome.room_posts, 1,
            "bug: the week was spent on a digest nobody got: {outcome:?}"
        );
    }

    /// A manager who owes the Terms keeps their own copy in the app, over the
    /// members who share with them: their own week is the one left out
    /// (carnet#1081).
    #[tokio::test]
    async fn a_manager_who_owes_the_terms_reads_a_copy_without_their_own_week() {
        let h = Harness::new().await;
        let alice = h
            .person("Alice Martin", "fr", Some("America/Toronto"))
            .await;
        let bruno = h.person_owing_terms("Bruno Roy", "fr").await;
        let zoe = h.person("Zoé Tremblay", "fr", None).await;
        let tenant = h.tenant(alice).await;
        h.group(
            tenant,
            "Les Rouleurs",
            GroupDigestMode::Chat,
            Some(("telegram", "-1005284201191")),
            &[
                (alice, GroupRole::Owner, true),
                (bruno, GroupRole::Admin, true),
                (zoe, GroupRole::Member, true),
            ],
        )
        .await;

        let outcome = h.tick(monday_morning_montreal()).await;
        assert_eq!(outcome.dispatched, 2, "{outcome:?}");
        assert_eq!(outcome.errors, 0, "{outcome:?}");
        let rows = h.digest_rows(bruno, tenant).await;
        assert_eq!(rows.len(), 1, "bug: the held manager lost their copy");
        assert!(
            rows[0].contains(&french_manager_scope(2, 3)),
            "bug: the held manager's copy does not say who it covers: {}",
            rows[0]
        );
        for shown in ["• Alice Martin : 0,0 km", "• Zoé Tremblay : 0,0 km"] {
            assert!(
                rows[0].contains(shown),
                "bug: the held manager's copy lost a member who shares: {}",
                rows[0]
            );
        }
        assert!(
            !rows[0].contains("Bruno"),
            "bug: the copy shows the week of a manager who owes the Terms: {}",
            rows[0]
        );
    }

    /// A manager on imperial units reads their own copy in miles, while the
    /// one message every member reads in the group's chat stays metric: a
    /// room cannot print one reader's miles beside another's kilometres
    /// (carnet#835).
    #[tokio::test]
    async fn the_room_copy_stays_metric_while_an_imperial_manager_reads_miles() {
        let h = Harness::new().await;
        let alice = h
            .person("Alice Martin", "fr", Some("America/Toronto"))
            .await;
        let bruno = h.person("Bruno Roy", "fr", None).await;
        h.resources
            .common
            .repos
            .unit_preferences
            .set_units(alice, UnitSystem::Imperial)
            .await
            .unwrap();
        let tenant = h.tenant(alice).await;
        h.group(
            tenant,
            "Les Rouleurs",
            GroupDigestMode::Chat,
            Some(("telegram", "-1005284201189")),
            &[
                (alice, GroupRole::Owner, true),
                (bruno, GroupRole::Admin, true),
            ],
        )
        .await;

        let outcome = h.tick(monday_morning_montreal()).await;
        assert_eq!(outcome.room_posts, 1, "{outcome:?}");

        let posts = h.poster.posts();
        let (_, _, _, text) = &posts[0];
        assert!(text.contains("0,0 km en moyenne par membre"), "{text}");
        assert!(text.contains("• Alice Martin : 0,0 km"), "{text}");
        assert!(!text.contains(" mi"), "the room copy is metric: {text}");

        let imperial = h.digest_rows(alice, tenant).await;
        assert_eq!(imperial.len(), 1);
        assert!(
            imperial[0].contains("0,0 mi en moyenne par membre"),
            "{}",
            imperial[0]
        );
        assert!(
            imperial[0].contains("• Bruno Roy : 0,0 mi"),
            "{}",
            imperial[0]
        );

        let metric = h.digest_rows(bruno, tenant).await;
        assert!(
            metric[0].contains("• Alice Martin : 0,0 km"),
            "{}",
            metric[0]
        );
    }

    /// A group whose digest is off gets nothing — no post, no manager copy —
    /// and leaves its week unclaimed, so switching it on later that week
    /// still sends that week's digest. The chat group beside it proves the
    /// tick ran through the same tenant.
    #[tokio::test]
    async fn a_group_whose_digest_is_off_gets_nothing_and_claims_no_week() {
        let h = Harness::new().await;
        let quiet_owner = h.person("Olga Off", "fr", Some("America/Toronto")).await;
        let quiet_member = h.person("Paul Off", "fr", None).await;
        let chat_owner = h.person("Rita Chat", "fr", Some("America/Toronto")).await;
        let tenant = h.tenant(quiet_owner).await;
        let quiet = h
            .group(
                tenant,
                "Club Muet",
                GroupDigestMode::Off,
                Some(("telegram", "-100111")),
                &[
                    (quiet_owner, GroupRole::Owner, true),
                    (quiet_member, GroupRole::Member, true),
                ],
            )
            .await;
        let chatty = h
            .group(
                tenant,
                "Club Bavard",
                GroupDigestMode::Chat,
                Some(("telegram", "-100222")),
                &[(chat_owner, GroupRole::Owner, true)],
            )
            .await;

        let outcome = h.tick(monday_morning_montreal()).await;
        assert_eq!(outcome.tenants_eligible, 1, "{outcome:?}");
        assert_eq!(
            outcome.groups_reported, 1,
            "only the chat group: {outcome:?}"
        );
        assert_eq!(outcome.room_posts, 1, "{outcome:?}");
        assert_eq!(
            outcome.dispatched, 1,
            "only the chat group's owner: {outcome:?}"
        );
        let posts = h.poster.posts();
        assert_eq!(posts.len(), 1);
        assert_eq!(
            posts[0].2, "-100222",
            "the off group's chat is never posted to"
        );
        assert!(
            h.sink.recipients().is_empty(),
            "expected empty, got {:?}",
            h.sink.recipients()
        );
        for person in [quiet_owner, quiet_member] {
            assert!(
                h.digest_rows(person, tenant).await.is_empty(),
                "nobody in the off group gets a digest"
            );
        }

        let week = week_key(next_monday());
        let groups = &h.resources.common.repos.groups;
        let now_ms = monday_morning_montreal().epoch_millis();
        assert!(
            groups
                .claim_group_digest(tenant, quiet, &week, now_ms, 60_000)
                .await
                .unwrap()
                .eq(&DigestClaim::Taken),
            "the off group's week was never claimed, so it is still free"
        );
        assert!(
            !groups
                .claim_group_digest(tenant, chatty, &week, now_ms, 60_000)
                .await
                .unwrap()
                .eq(&DigestClaim::Taken),
            "the chat group's week was sent and closed"
        );
    }

    /// A managers-only group posts nothing into its chat, however good the
    /// binding: the owner and the admin each get their digest, over the
    /// members who share with them, on their own channels and in the app, and
    /// a plain member gets nothing.
    #[tokio::test]
    async fn a_managers_group_posts_nothing_and_its_managers_hear_on_their_channels() {
        let h = Harness::new().await;
        let owner = h.person("Sam Owner", "fr", Some("America/Toronto")).await;
        let admin = h.person("Tess Admin", "fr", None).await;
        let member = h.person("Ugo Member", "fr", None).await;
        let tenant = h.tenant(owner).await;
        h.group(
            tenant,
            "Club Discret",
            GroupDigestMode::Managers,
            Some(("telegram", "-100333")),
            &[
                (owner, GroupRole::Owner, true),
                (admin, GroupRole::Admin, true),
                (member, GroupRole::Member, false),
            ],
        )
        .await;

        let outcome = h.tick(monday_morning_montreal()).await;
        assert_eq!(outcome.groups_reported, 1, "{outcome:?}");
        assert_eq!(outcome.room_posts, 0, "{outcome:?}");
        assert_eq!(outcome.dispatched, 2, "{outcome:?}");
        assert_eq!(outcome.errors, 0, "{outcome:?}");
        assert!(
            h.poster.posts().is_empty(),
            "nothing is posted into a managers-only group's chat"
        );

        let mut reached = h.sink.recipients();
        reached.sort_unstable();
        let mut managers = vec![owner, admin];
        managers.sort_unstable();
        assert_eq!(
            reached, managers,
            "each manager hears on their own channels"
        );
        for manager in [owner, admin] {
            let rows = h.digest_rows(manager, tenant).await;
            assert_eq!(rows.len(), 1, "one in-app digest per manager");
            let opening = format!("{}\n\n2/2 membres actifs", french_manager_scope(2, 3));
            assert!(
                rows[0].starts_with(&opening),
                "each manager's copy opens on its scope, two of three members: {}",
                rows[0]
            );
            assert!(
                !rows[0].contains("Ugo"),
                "managing the group grants no view of a member who does not share: {}",
                rows[0]
            );
        }
        let got = h.digest_rows(member, tenant).await;
        assert!(got.is_empty(), "expected empty, got {got:?}");
    }

    /// The group's human coach is also its owner, as onboarding and
    /// `/group create` make them. An athlete who ran `/group consent coach no`
    /// is absent from the coach's copy, however much they share with their
    /// peers. The admin is not the coach and reads the peer rule, so an
    /// athlete who shares with the coach alone is absent from theirs
    /// (carnet#1166).
    #[tokio::test]
    async fn each_managers_digest_covers_only_the_members_who_share_with_them() {
        let h = Harness::new().await;
        let coach = h
            .person("Coralie Coach", "fr", Some("America/Toronto"))
            .await;
        let admin = h.person("Adam Admin", "fr", None).await;
        let withdrew = h.person("Wanda Withdrew", "fr", None).await;
        let coach_only = h.person("Cyril CoachOnly", "fr", None).await;
        let tenant = h.tenant(coach).await;
        // Each member has one home tenant, which the coach's reads of them ask
        // for (carnet#1425).
        for member in [admin, withdrew, coach_only] {
            h.tenant(member).await;
        }
        let group = h
            .group(
                tenant,
                "Club Coaché",
                GroupDigestMode::Managers,
                None,
                &[
                    (coach, GroupRole::Owner, true),
                    (admin, GroupRole::Admin, true),
                    (withdrew, GroupRole::Member, true),
                    (coach_only, GroupRole::Member, true),
                ],
            )
            .await
            .to_string();
        let groups = &h.resources.common.repos.groups;
        grant_coach_access(&h.resources.common.repos, coach)
            .await
            .unwrap();
        assert!(
            groups
                .set_group_coach_user(&group, Some(coach), tenant)
                .await
                .unwrap(),
            "fixture: the owner is attached as the group's coach"
        );
        assert!(
            groups
                .update_coach_sharing_consent(&group, withdrew, false)
                .await
                .unwrap(),
            "fixture: Wanda runs /group consent coach no"
        );
        assert!(
            groups
                .update_peer_sharing_consent(&group, coach_only, false)
                .await
                .unwrap(),
            "fixture: Cyril stops sharing with his peers"
        );

        let outcome = h.tick(monday_morning_montreal()).await;
        assert_eq!(
            outcome.dispatched, 2,
            "one copy for the coach-owner and one for the admin: {outcome:?}"
        );
        assert_eq!(outcome.errors, 0, "the sweep fails nowhere: {outcome:?}");
        let opening = format!("{}\n\n3/3 membres actifs", french_manager_scope(3, 4));

        let coach_rows = h.digest_rows(coach, tenant).await;
        assert_eq!(coach_rows.len(), 1, "one in-app digest for the coach-owner");
        let coach_copy = &coach_rows[0];
        assert!(
            coach_copy.starts_with(&opening),
            "the coach's copy opens on its scope, three of four members: {coach_copy}"
        );
        assert!(
            coach_copy.contains("• Cyril CoachOnly : 0,0 km"),
            "shares with the coach, so in the coach's copy: {coach_copy}"
        );
        assert!(
            !coach_copy.contains("Wanda"),
            "withdrawn from the coach, so absent from the coach's copy: {coach_copy}"
        );

        let admin_rows = h.digest_rows(admin, tenant).await;
        assert_eq!(admin_rows.len(), 1, "one in-app digest for the admin");
        let admin_copy = &admin_rows[0];
        assert!(
            admin_copy.starts_with(&opening),
            "the admin's copy opens on its scope, three of four members: {admin_copy}"
        );
        assert!(
            admin_copy.contains("• Wanda Withdrew : 0,0 km"),
            "still shares with her peers, so in the admin's copy: {admin_copy}"
        );
        assert!(
            !admin_copy.contains("Cyril"),
            "shares with the coach alone, so absent from the admin's copy: {admin_copy}"
        );
    }

    /// The group's human coach, still attached, whose coach access was
    /// withdrawn: their copy of the digest covers no member but themself
    /// (carnet#1511). Every member the copy would read is refused by the
    /// coach rule, so nothing of theirs is read and no read is recorded. The
    /// copy itself is still dispatched, as every manager's is, with the
    /// coach's own week and no one else's; the admin's copy, which reads the
    /// peer rule, is as before.
    #[tokio::test]
    async fn the_digest_copy_of_a_coach_whose_access_is_off_covers_no_member() {
        let h = Harness::new().await;
        let coach = h
            .person("Coralie Coach", "fr", Some("America/Toronto"))
            .await;
        let admin = h.person("Adam Admin", "fr", None).await;
        let member = h.person("Rita Recorded", "fr", None).await;
        let tenant = h.tenant(coach).await;
        let admin_home = h.tenant(admin).await;
        let member_home = h.tenant(member).await;
        let group = h
            .group(
                tenant,
                "Club Sans Accès",
                GroupDigestMode::Managers,
                None,
                &[
                    (coach, GroupRole::Owner, true),
                    (admin, GroupRole::Admin, true),
                    (member, GroupRole::Member, true),
                ],
            )
            .await;
        let repos = &h.resources.common.repos;
        assert!(
            repos
                .groups
                .set_group_coach_user(&group.to_string(), Some(coach), tenant)
                .await
                .unwrap(),
            "test setup bug: the group takes its human coach"
        );
        // Attached, and never granted coach access: what a coach whose
        // access was withdrawn after attaching is left with.
        let attached = repos.users.get_global(coach).await.unwrap().unwrap();
        assert!(
            !attached.holds_coach_access(),
            "test setup bug: the coach holds no coach access"
        );

        let outcome = h.tick(monday_morning_montreal()).await;
        assert_eq!(outcome.groups_reported, 1, "{outcome:?}");
        assert_eq!(outcome.errors, 0, "the sweep fails nowhere: {outcome:?}");
        assert_eq!(
            outcome.dispatched, 2,
            "one copy for the coach-owner and one for the admin: {outcome:?}"
        );

        for (read, home) in [(member, member_home), (admin, admin_home)] {
            let rows = repos
                .coach_data_reads
                .list_coach_reads(home, read, group, 10)
                .await
                .unwrap();
            assert!(
                rows.is_empty(),
                "bug: a coach whose coach access is off read a member for their copy: {rows:?}"
            );
        }

        let coach_rows = h.digest_rows(coach, tenant).await;
        assert_eq!(
            coach_rows.len(),
            1,
            "the coach's copy is still dispatched, covering no one else: {coach_rows:?}"
        );
        let coach_copy = &coach_rows[0];
        assert!(
            coach_copy.starts_with(&french_manager_scope(1, 3)),
            "the coach's copy opens on its scope, the coach alone of three: {coach_copy}"
        );
        assert!(
            coach_copy.contains("• Coralie Coach : 0,0 km"),
            "the coach's own week is theirs to read: {coach_copy}"
        );
        for absent in ["Rita", "Adam"] {
            assert!(
                !coach_copy.contains(absent),
                "bug: {absent} is in the copy of a coach whose coach access is off: {coach_copy}"
            );
        }

        let admin_copy = &h.digest_rows(admin, tenant).await[0];
        assert!(
            admin_copy.contains("Rita"),
            "the admin's copy reads the peer rule, which no coach rule gates: {admin_copy}"
        );
    }

    /// The coach's copy of the digest is a coach read of every member it
    /// covers (carnet#1445): each member the coach-read gate lets through gets
    /// one `weekly_digest` row on their record before their training is read.
    /// A member the gate refuses (two home tenants) gets no row and is not in
    /// the copy; a member whose row cannot be written is left out of the copy
    /// with a warning, counted as an error, and the digest goes out to the
    /// coach and the admin for everyone else.
    #[tokio::test]
    async fn the_coachs_digest_records_each_member_it_reads_and_leaves_out_one_it_cannot() {
        use pierre_database::repositories::CoachReadClass;

        let h = Harness::new().await;
        let coach = h
            .person("Coralie Coach", "fr", Some("America/Toronto"))
            .await;
        let admin = h.person("Adam Admin", "fr", None).await;
        let read = h.person("Rita Recorded", "fr", None).await;
        let unrecorded = h.person("Ulysse Unrecorded", "fr", None).await;
        let two_homes = h.person("Tom TwoHomes", "fr", None).await;
        let tenant = h.tenant(coach).await;
        let mut homes = Vec::new();
        for member in [admin, read, unrecorded, two_homes] {
            homes.push(h.tenant(member).await);
        }
        h.tenant(two_homes).await;
        let group = h
            .group(
                tenant,
                "Club Consigné",
                GroupDigestMode::Managers,
                None,
                &[
                    (coach, GroupRole::Owner, true),
                    (admin, GroupRole::Admin, true),
                    (read, GroupRole::Member, true),
                    (unrecorded, GroupRole::Member, true),
                    (two_homes, GroupRole::Member, true),
                ],
            )
            .await;
        let repos = &h.resources.common.repos;
        grant_coach_access(repos, coach).await.unwrap();
        assert!(
            repos
                .groups
                .set_group_coach_user(&group.to_string(), Some(coach), tenant)
                .await
                .unwrap(),
            "test setup bug: the group takes its human coach"
        );
        refuse_reads_of(&h.resources, unrecorded).await;

        let outcome = h.tick(monday_morning_montreal()).await;
        assert_eq!(outcome.groups_reported, 1, "{outcome:?}");
        assert_eq!(
            outcome.dispatched, 2,
            "bug: one member's record does not cost the coach or the admin their copy: \
             {outcome:?}"
        );
        assert_eq!(
            outcome.errors, 1,
            "bug: the read that could not be recorded is counted: {outcome:?}"
        );

        let rows_of = |member: Uuid, home: TenantId| async move {
            repos
                .coach_data_reads
                .list_coach_reads(home, member, group, 10)
                .await
                .unwrap()
        };
        let recorded = rows_of(read, homes[1]).await;
        assert_eq!(
            recorded.len(),
            1,
            "bug: the member the coach's copy reads has one row: {recorded:?}"
        );
        assert_eq!(
            recorded[0].tool, "weekly_digest",
            "bug: the row names the coach's copy of the digest as its source"
        );
        assert_eq!(
            recorded[0].coach,
            Some(coach),
            "bug: the row names the coach the copy went to"
        );
        assert_eq!(
            recorded[0].class,
            CoachReadClass::Training,
            "bug: the digest reads the member's training"
        );
        assert!(
            rows_of(unrecorded, homes[2]).await.is_empty(),
            "test setup bug: the trigger refused the member's row"
        );
        assert_eq!(
            rows_of(admin, homes[0]).await.len(),
            1,
            "bug: the admin shares with the coach, so the coach's copy reads them too"
        );
        assert!(
            rows_of(two_homes, homes[3]).await.is_empty(),
            "bug: a member the coach-read gate refuses has no row"
        );

        let coach_rows = h.digest_rows(coach, tenant).await;
        assert_eq!(coach_rows.len(), 1, "one in-app digest for the coach");
        let copy = &coach_rows[0];
        assert!(
            copy.contains("Rita"),
            "the recorded read is in the copy: {copy}"
        );
        assert!(
            !copy.contains("Ulysse"),
            "bug: a member whose read could not be recorded is not read: {copy}"
        );
        assert!(
            !copy.contains("Tom"),
            "bug: a member the coach-read gate refuses is not read: {copy}"
        );
        let admin_copy = &h.digest_rows(admin, tenant).await[0];
        assert!(
            admin_copy.contains("Ulysse") && admin_copy.contains("Tom"),
            "the admin's copy reads the peer rule, which no coach record gates: {admin_copy}"
        );
    }

    /// Make every insert of a coach read of `member` fail, as a database
    /// refusing the write would: a trigger refuses each row whose athlete is
    /// listed in a table of its own.
    async fn refuse_reads_of(resources: &ServerContext, member: Uuid) {
        match resources.agent.database.backend() {
            DatabaseBackend::SQLite(sqlite) => {
                for statement in [
                    "CREATE TABLE IF NOT EXISTS refused_coach_reads (user_id TEXT NOT NULL)",
                    "CREATE TRIGGER IF NOT EXISTS refuse_coach_read BEFORE INSERT ON coach_data_reads \
                     WHEN NEW.user_id IN (SELECT user_id FROM refused_coach_reads) \
                     BEGIN SELECT RAISE(ABORT, 'coach read refused by the test'); END",
                ] {
                    sqlx::query(statement)
                        .execute(sqlite.pool())
                        .await
                        .unwrap();
                }
                sqlx::query("INSERT INTO refused_coach_reads (user_id) VALUES ($1)")
                    .bind(member.to_string())
                    .execute(sqlite.pool())
                    .await
                    .unwrap();
            }
            #[cfg(feature = "postgresql")]
            DatabaseBackend::PostgreSQL(pg) => {
                for statement in [
                    "CREATE TABLE IF NOT EXISTS refused_coach_reads (user_id TEXT NOT NULL)",
                    "CREATE OR REPLACE FUNCTION refuse_coach_read() RETURNS trigger AS $$ \
                     BEGIN IF EXISTS (SELECT 1 FROM refused_coach_reads \
                     WHERE user_id = NEW.user_id::text) THEN \
                     RAISE EXCEPTION 'coach read refused by the test'; END IF; \
                     RETURN NEW; END $$ LANGUAGE plpgsql",
                    "DROP TRIGGER IF EXISTS refuse_coach_read ON coach_data_reads",
                    "CREATE TRIGGER refuse_coach_read BEFORE INSERT ON coach_data_reads \
                     FOR EACH ROW EXECUTE FUNCTION refuse_coach_read()",
                ] {
                    sqlx::query(statement).execute(pg.pool()).await.unwrap();
                }
                sqlx::query("INSERT INTO refused_coach_reads (user_id) VALUES ($1)")
                    .bind(member.to_string())
                    .execute(pg.pool())
                    .await
                    .unwrap();
            }
        }
    }

    /// A group with no chat, or bound where a proactive message bounces, keeps
    /// the managers' notification on their own linked channels.
    #[tokio::test]
    async fn a_group_without_a_postable_chat_reaches_its_managers_channels() {
        let h = Harness::new().await;
        let web_owner = h.person("Carla Web", "fr", Some("America/Toronto")).await;
        let wa_owner = h.person("Dan Whats", "en", Some("America/Toronto")).await;
        let member = h.person("Eve Member", "fr", None).await;
        let tenant = h.tenant(web_owner).await;
        h.group(
            tenant,
            "Web Club",
            GroupDigestMode::Chat,
            None,
            &[
                (web_owner, GroupRole::Owner, true),
                (member, GroupRole::Member, true),
            ],
        )
        .await;
        h.group(
            tenant,
            "WhatsApp Club",
            GroupDigestMode::Chat,
            Some(("whatsapp", "120363")),
            &[(wa_owner, GroupRole::Owner, true)],
        )
        .await;

        let outcome = h.tick(monday_morning_montreal()).await;
        assert_eq!(outcome.groups_reported, 2, "{outcome:?}");
        assert_eq!(outcome.room_posts, 0, "{outcome:?}");
        assert!(h.poster.posts().is_empty(), "nothing is posted into a chat");
        let mut reached = h.sink.recipients();
        reached.sort_unstable();
        let mut owners = vec![web_owner, wa_owner];
        owners.sort_unstable();
        assert_eq!(reached, owners, "each owner hears on their linked channels");
    }

    /// With nobody sharing, the chat reads the title and the invitation to
    /// share — no empty summary, no all-clear about nobody.
    #[tokio::test]
    async fn when_nobody_shares_the_chat_reads_only_the_scope_line() {
        let h = Harness::new().await;
        let owner = h.person("Félix Owner", "fr", Some("America/Toronto")).await;
        let member = h.person("Gina Member", "fr", None).await;
        let tenant = h.tenant(owner).await;
        h.group(
            tenant,
            "Solo Club",
            GroupDigestMode::Chat,
            Some(("discord", "998877")),
            &[
                (owner, GroupRole::Owner, false),
                (member, GroupRole::Member, false),
            ],
        )
        .await;

        h.tick(monday_morning_montreal()).await;
        let posts = h.poster.posts();
        assert_eq!(posts.len(), 1);
        assert_eq!(
            posts[0].3,
            format!("🔔 Récap hebdo : Solo Club\n\n{}", french_scope(0, 2))
        );
    }

    /// Two members read English on this channel (one by a per-channel
    /// override), one reads French: the chat reads English even though the
    /// owner reads French.
    #[tokio::test]
    async fn the_chat_reads_the_language_most_members_read() {
        let h = Harness::new().await;
        let owner = h
            .person("Hélène Owner", "fr", Some("America/Toronto"))
            .await;
        let english = h.person("Ian English", "en", None).await;
        let switched = h.person("Jade Switched", "fr", None).await;
        let tenant = h.tenant(owner).await;
        h.group(
            tenant,
            "Mixed Club",
            GroupDigestMode::Chat,
            Some(("telegram", "-100555")),
            &[
                (owner, GroupRole::Owner, true),
                (english, GroupRole::Member, true),
                (switched, GroupRole::Member, true),
            ],
        )
        .await;
        let messaging: &dyn MessagingRepository = &*h.resources.common.repos.messaging;
        messaging
            .create_channel_link(&CreateChannelLinkParams {
                id: &Uuid::new_v4().to_string(),
                tenant_id: tenant,
                user_id: &switched.to_string(),
                channel_type: "telegram",
                channel_user_id: "4242",
                display_name: Some("Jade"),
            })
            .await
            .unwrap();
        messaging
            .set_channel_link_locale(tenant, &switched.to_string(), "telegram", Some("en"))
            .await
            .unwrap();

        h.tick(monday_morning_montreal()).await;
        let posts = h.poster.posts();
        assert_eq!(posts.len(), 1);
        let text = &posts[0].3;
        assert!(
            text.starts_with("🔔 Weekly recap: Mixed Club\n\n3/3 members active this week"),
            "everyone shares, so there is no scope line: {text}"
        );
    }

    // ── The delivery ledger ─────────────────────────────────────────────

    /// Asks the ledger, each time the chat is posted into, whether the week
    /// is already closed.
    struct LedgerReadingPoster {
        repos: Arc<RepositoryRegistry>,
        tenant: TenantId,
        group: Uuid,
        week: String,
        now_ms: i64,
        seen: Mutex<Vec<DigestClaim>>,
    }

    #[async_trait]
    impl GroupChatPoster for LedgerReadingPoster {
        async fn post(&self, _: TenantId, _: ChannelType, _: &str, _: &str) -> usize {
            // A claim on a week that is closed, or still leased, changes
            // nothing: it only answers which.
            let claim = self
                .repos
                .groups
                .claim_group_digest(self.tenant, self.group, &self.week, self.now_ms, 1)
                .await
                .unwrap();
            self.seen.lock().unwrap().push(claim);
            1
        }
    }

    /// The week is closed before anything is posted into the chat, so a week
    /// the ledger holds unfinished is one nothing was posted for: retrying
    /// it after a crash can never post a second digest.
    #[tokio::test]
    async fn the_week_is_closed_before_the_chat_is_posted_into() {
        let h = Harness::new().await;
        let owner = h
            .person("Alice Martin", "fr", Some("America/Toronto"))
            .await;
        let tenant = h.tenant(owner).await;
        let id = h
            .group(
                tenant,
                "Les Rouleurs",
                GroupDigestMode::Chat,
                Some(("telegram", "-1005284201188")),
                &[(owner, GroupRole::Owner, true)],
            )
            .await;
        let repos = Arc::clone(&h.resources.common.repos);
        let group = repos
            .groups
            .get_group(&id.to_string(), tenant)
            .await
            .unwrap()
            .expect("the group");
        let slot = monday_morning_montreal();
        let poster = LedgerReadingPoster {
            repos,
            tenant,
            group: id,
            week: week_key(next_monday()),
            now_ms: slot.epoch_millis(),
            seen: Mutex::new(Vec::new()),
        };

        let run = send_group_digest(
            &h.resources,
            &h.runtime,
            Some(&h.service),
            Some(&poster),
            &group,
            slot,
            slot,
        )
        .await
        .unwrap();

        assert!(
            matches!(run, DigestRun::Sent(sent) if sent.room_post == Some(ChannelType::Telegram)),
            "the digest was posted: {run:?}"
        );
        assert_eq!(
            *poster.seen.lock().unwrap(),
            [DigestClaim::Finished],
            "bug: the chat was posted into while the week was still open in the ledger"
        );
    }

    /// A week is claimed once; a crashed claim is retried only after its
    /// lease; a finished week is never claimed again; the next week is new.
    /// Runs on `SQLite` here; the `PostgreSQL` lane runs the same statements.
    #[tokio::test]
    async fn a_group_week_is_claimed_once() {
        let db = create_test_db().await;
        let repos = db.repositories();
        let (owner, tenant) = seed_user(&db).await;
        let group = seed_group(
            repos,
            tenant,
            "Ledger Club",
            GroupDigestMode::Chat,
            None,
            &[(owner, GroupRole::Owner, true)],
        )
        .await;
        let groups = &repos.groups;
        let lease = 60_000;
        let t0 = 1_000_000;

        let claim = |now_ms| groups.claim_group_digest(tenant, group, "2026-W40", now_ms, lease);
        let close = |now_ms| groups.finish_group_digest(tenant, group, "2026-W40", now_ms);
        assert_eq!(claim(t0).await.unwrap(), DigestClaim::Taken);
        assert_eq!(
            claim(t0 + 1).await.unwrap(),
            DigestClaim::Leased {
                until_ms: t0 + lease
            },
            "a second claim while the first is held is refused, and told when the lease ends"
        );
        assert_eq!(
            claim(t0 + lease).await.unwrap(),
            DigestClaim::Taken,
            "a claim whose holder died is taken over once its lease lapses"
        );
        assert!(
            close(t0 + lease + 5).await.unwrap(),
            "the delivery holding the week closes it"
        );
        assert!(
            !close(t0 + lease + 6).await.unwrap(),
            "bug: a week already closed was closed again: the delivery whose lease lapsed would post too"
        );
        assert_eq!(
            claim(t0 + 10 * lease).await.unwrap(),
            DigestClaim::Finished,
            "a finished week is never claimed again"
        );
        assert!(
            groups
                .claim_group_digest(tenant, group, "2026-W41", t0 + 10 * lease, lease)
                .await
                .unwrap()
                .eq(&DigestClaim::Taken),
            "the next week is its own claim"
        );
        let other_tenant = TenantId::generate();
        assert!(
            groups
                .claim_group_digest(other_tenant, group, "2026-W40", t0, lease)
                .await
                .unwrap()
                .eq(&DigestClaim::Taken),
            "the ledger is keyed by tenant too"
        );
    }

    /// Run `statements` on the test database, one at a time.
    async fn run_sql(h: &Harness, statements: &[&'static str]) {
        for statement in statements {
            match h.resources.agent.database.backend() {
                DatabaseBackend::SQLite(inner) => {
                    sqlx::query(*statement).execute(inner.pool()).await.unwrap();
                }
                #[cfg(feature = "postgresql")]
                DatabaseBackend::PostgreSQL(inner) => {
                    sqlx::query(*statement).execute(inner.pool()).await.unwrap();
                }
            }
        }
    }

    /// One owner, their tenant and their group bound to a Telegram chat,
    /// its digest posted into the chat.
    async fn chat_group(h: &Harness) -> CoachingGroup {
        let owner = h
            .person("Alice Martin", "fr", Some("America/Toronto"))
            .await;
        let tenant = h.tenant(owner).await;
        let id = h
            .group(
                tenant,
                "Les Rouleurs",
                GroupDigestMode::Chat,
                Some(("telegram", "-1005284201188")),
                &[(owner, GroupRole::Owner, true)],
            )
            .await;
        h.resources
            .common
            .repos
            .groups
            .get_group(&id.to_string(), tenant)
            .await
            .unwrap()
            .expect("the group")
    }

    /// A send that outlives its lease loses the week to the delivery that
    /// took it over. A trigger stands in for that delivery here: it closes
    /// the week the moment this send claims it, as the other delivery would
    /// have by the time this one has read the members' week. The send then
    /// finds the week closed, and posts nothing: of the two, one posts.
    #[tokio::test]
    async fn a_send_that_lost_its_week_to_another_delivery_posts_nothing() {
        const SQLITE: [&str; 1] = ["CREATE TRIGGER another_delivery_closes_first \
             AFTER INSERT ON group_digest_deliveries BEGIN \
             UPDATE group_digest_deliveries SET finished_at_ms = 1 \
             WHERE tenant_id = NEW.tenant_id AND group_id = NEW.group_id \
             AND week_key = NEW.week_key; END"];
        #[cfg(feature = "postgresql")]
        const POSTGRES: [&str; 2] = [
            "CREATE FUNCTION another_delivery_closes_first() RETURNS trigger AS $$ \
             BEGIN NEW.finished_at_ms := 1; RETURN NEW; END $$ LANGUAGE plpgsql",
            "CREATE TRIGGER another_delivery_closes_first \
             BEFORE INSERT ON group_digest_deliveries \
             FOR EACH ROW EXECUTE FUNCTION another_delivery_closes_first()",
        ];
        let h = Harness::new().await;
        let group = chat_group(&h).await;
        match h.resources.agent.database.backend() {
            DatabaseBackend::SQLite(_) => run_sql(&h, &SQLITE).await,
            #[cfg(feature = "postgresql")]
            DatabaseBackend::PostgreSQL(_) => run_sql(&h, &POSTGRES).await,
        }
        let slot = monday_morning_montreal();

        let run = send_group_digest(
            &h.resources,
            &h.runtime,
            Some(&h.service),
            Some(h.poster.as_ref()),
            &group,
            slot,
            slot,
        )
        .await
        .unwrap();

        assert_eq!(
            run,
            DigestRun::AlreadySent,
            "bug: a send whose week another delivery closed did not stand down"
        );
        assert_eq!(
            h.poster.posts(),
            [],
            "bug: both deliveries of one week posted into the chat"
        );
        assert!(
            h.digest_rows(
                group.owner_id,
                TenantId::parse_str(&group.tenant_id).unwrap()
            )
            .await
            .is_empty(),
            "bug: the send that lost its week still told the managers"
        );
    }

    /// A week that cannot be closed in the ledger is not posted: the send
    /// fails, so its wake is retried, and the week stays unfinished for the
    /// delivery that takes it once the lease lapses.
    #[tokio::test]
    async fn a_failed_close_posts_nothing_and_fails_the_send() {
        const SQLITE: [&str; 1] = ["CREATE TRIGGER the_close_fails \
             BEFORE UPDATE ON group_digest_deliveries BEGIN \
             SELECT RAISE(ABORT, 'the ledger is down'); END"];
        #[cfg(feature = "postgresql")]
        const POSTGRES: [&str; 2] = [
            "CREATE FUNCTION the_close_fails() RETURNS trigger AS $$ \
             BEGIN RAISE EXCEPTION 'the ledger is down'; END $$ LANGUAGE plpgsql",
            "CREATE TRIGGER the_close_fails BEFORE UPDATE ON group_digest_deliveries \
             FOR EACH ROW EXECUTE FUNCTION the_close_fails()",
        ];
        let h = Harness::new().await;
        let group = chat_group(&h).await;
        match h.resources.agent.database.backend() {
            DatabaseBackend::SQLite(_) => run_sql(&h, &SQLITE).await,
            #[cfg(feature = "postgresql")]
            DatabaseBackend::PostgreSQL(_) => run_sql(&h, &POSTGRES).await,
        }
        let slot = monday_morning_montreal();

        let run = send_group_digest(
            &h.resources,
            &h.runtime,
            Some(&h.service),
            Some(h.poster.as_ref()),
            &group,
            slot,
            slot,
        )
        .await;

        assert!(
            run.is_err(),
            "bug: a send whose close failed did not fail: {run:?}"
        );
        assert_eq!(
            h.poster.posts(),
            [],
            "bug: a week that could not be closed was posted"
        );
        let tenant = TenantId::parse_str(&group.tenant_id).unwrap();
        let lease = h
            .resources
            .common
            .repos
            .groups
            .claim_group_digest(
                tenant,
                group.id,
                &week_key(next_monday()),
                slot.epoch_millis(),
                1,
            )
            .await
            .unwrap();
        assert!(
            matches!(lease, DigestClaim::Leased { .. }),
            "bug: the week is not left leased and unfinished for a later delivery: {lease:?}"
        );
    }

    // ── The room copy's parameters ──────────────────────────────────────

    fn snapshot(
        user_id: Uuid,
        name: &str,
        km: f64,
        form: Option<(f64, f64)>,
    ) -> MemberFitnessSnapshot {
        MemberFitnessSnapshot {
            user_id,
            display_name: name.to_owned(),
            // A member whose CTL did not move overnight: form is a share of
            // yesterday's CTL, which equals the CTL the card prints.
            ctl: form.map(|(ctl, _)| ctl),
            atl: form.map(|(ctl, tsb)| ctl - tsb),
            tsb: form.map(|(_, tsb)| tsb),
            form_ctl: form.map(|(ctl, _)| ctl),
            weekly_volume_km: Some(km),
            previous_week_volume_km: Some(km),
            weekly_activity_count: Some(3),
            weekly_duration_seconds: Some(3600),
            primary_sport: None,
            vdot: None,
            overtraining_risk: OvertrainingRiskLevel::Low,
            days_since_last_activity: Some(1),
            last_activity_per_provider: HashMap::new(),
            recent_activities: Vec::new(),
            needs_reauth_providers: Vec::new(),
            served_stale: false,
            timezone: None,
            deep_fatigue_mornings: Vec::new(),
            computed_at: Timestamp::now(),
            garmin_contribution: None,
        }
    }

    fn member(group_id: Uuid, user_id: Uuid, consent: bool) -> GroupMember {
        GroupMember {
            id: Uuid::new_v4(),
            group_id,
            user_id,
            tenant_id: "t".to_owned(),
            role: GroupRole::Member,
            peer_sharing_consent: consent,
            coach_sharing_consent: consent,
            coach_sharing_consent_at: None,
            coach_consents: CoachConsents::default(),
            consent_given_at: Timestamp::now(),
            joined_at: Timestamp::now(),
            left_at: None,
            display_name: None,
        }
    }

    fn bare_group(peer_data_sharing: bool) -> CoachingGroup {
        CoachingGroup {
            id: Uuid::new_v4(),
            tenant_id: "t".to_owned(),
            name: "Les Rouleurs".to_owned(),
            description: None,
            agent_id: "a".to_owned(),
            owner_id: Uuid::new_v4(),
            coach_user_id: None,
            peer_data_sharing,
            respond_mode: GroupRespondMode::default(),
            digest_mode: GroupDigestMode::Chat,
            max_members: 20,
            is_active: true,
            channel_type: Some("telegram".to_owned()),
            channel_chat_id: Some("-1".to_owned()),
            chat_connection: None,
            created_at: Timestamp::now(),
            updated_at: Timestamp::now(),
        }
    }

    fn render_fr(resources: &ServerContext, params: &Value) -> String {
        let empty = Map::new();
        NotificationTextRenderer::new(&resources.mcp.messaging_strings_registry, "fr").channel_text(
            NotificationEvent::GroupWeeklyDigest,
            params.as_object().unwrap_or(&empty),
        )
    }

    /// A member who does not share, however extreme their week, changes
    /// nothing in the room copy but the roster count.
    #[tokio::test]
    async fn a_member_who_does_not_share_leaves_the_room_copy_unchanged() {
        let resources = create_test_server_resources().await.unwrap();
        let service = resources.common.group_service.as_ref();
        let group = bare_group(true);
        let (phil, marie, secret) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let shared = vec![
            snapshot(phil, "Phil", 180.5, Some((100.0, 12.0))),
            snapshot(marie, "Marie", 120.0, None),
        ];
        let mut everyone = shared.clone();
        everyone.push(snapshot(secret, "Sécret", 999.9, Some((100.0, -80.0))));

        let two = [member(group.id, phil, true), member(group.id, marie, true)];
        let three = [
            member(group.id, phil, true),
            member(group.id, marie, true),
            member(group.id, secret, false),
        ];
        let mut without = room_digest_params(service, &group, &two, &shared);
        let mut with = room_digest_params(service, &group, &three, &everyone);
        assert_eq!(with["shared_members"], 2);
        assert_eq!(with["roster_members"], 3);
        without.as_object_mut().unwrap().remove("roster_members");
        with.as_object_mut().unwrap().remove("roster_members");
        assert_eq!(with, without, "the non-sharing member moved nothing");

        let text = render_fr(
            &resources,
            &room_digest_params(service, &group, &three, &everyone),
        );
        assert!(!text.contains("Sécret"), "{text}");
        assert!(!mentions_number(&text, "999"), "{text}");
        assert!(!mentions_number(&text, "-80"), "{text}");
        assert!(text.contains(&french_scope(2, 3)), "{text}");
    }

    /// The all-clear is said of the members who share, so it appears exactly
    /// when none of them is flagged — whatever a withheld member's week was.
    #[tokio::test]
    async fn the_room_all_clear_is_true_of_the_members_who_share() {
        let resources = create_test_server_resources().await.unwrap();
        let service = resources.common.group_service.as_ref();
        let group = bare_group(true);
        let (quiet, flagged, withheld) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let snapshots = vec![
            snapshot(quiet, "Quiet", 40.0, None),
            snapshot(flagged, "Tired", 40.0, Some((100.0, -45.0))),
            snapshot(withheld, "Withheld", 40.0, Some((100.0, -45.0))),
        ];

        let only_quiet_shares = [
            member(group.id, quiet, true),
            member(group.id, flagged, false),
            member(group.id, withheld, false),
        ];
        let text = render_fr(
            &resources,
            &room_digest_params(service, &group, &only_quiet_shares, &snapshots),
        );
        assert!(text.ends_with(FRENCH_ALL_CLEAR), "{text}");
        assert!(
            text.contains(&french_scope(1, 3)),
            "the all-clear is scoped: {text}"
        );

        let a_flagged_member_shares = [
            member(group.id, quiet, true),
            member(group.id, flagged, true),
            member(group.id, withheld, false),
        ];
        let text = render_fr(
            &resources,
            &room_digest_params(service, &group, &a_flagged_member_shares, &snapshots),
        );
        assert!(!text.contains(FRENCH_ALL_CLEAR), "{text}");
        assert!(text.contains("• Tired : forme à -45 %"), "{text}");
        assert!(!text.contains("Withheld"), "{text}");
    }

    /// A copy computed over a member whose sessions hold Garmin-sourced data
    /// carries the contribution, and its body opens, beneath the title, with
    /// the attribution Garmin's brand guidelines owe it; a Garmin member left
    /// out of the copy owes it nothing (carnet#1154).
    #[tokio::test]
    async fn a_copy_over_garmin_data_opens_with_the_garmin_attribution() {
        let resources = create_test_server_resources().await.unwrap();
        let service = resources.common.group_service.as_ref();
        let group = bare_group(true);
        let (watch, phone) = (Uuid::new_v4(), Uuid::new_v4());
        let mut garmin = snapshot(watch, "Watch", 40.0, None);
        garmin.garmin_contribution = Some(GarminContribution::Sole);
        let snapshots = vec![garmin, snapshot(phone, "Phone", 30.0, None)];
        let attribution = resources
            .mcp
            .messaging_strings_registry
            .get(KEY_REPLY_GARMIN_ATTRIBUTION, "fr");

        let both_share = [member(group.id, watch, true), member(group.id, phone, true)];
        let params = room_digest_params(service, &group, &both_share, &snapshots);
        assert_eq!(params["garmin_contribution"], "part", "{params}");
        let text = render_fr(&resources, &params);
        let (title, body) = text.split_once('\n').unwrap();
        assert!(title.contains("Les Rouleurs"), "{text}");
        assert!(
            body.trim_start().starts_with(&attribution),
            "beneath the title, before the figures: {text}"
        );
        assert_eq!(text.matches(&attribution).count(), 1, "once: {text}");

        let only_phone = [
            member(group.id, watch, false),
            member(group.id, phone, true),
        ];
        let params = room_digest_params(service, &group, &only_phone, &snapshots);
        assert!(params.get("garmin_contribution").is_none(), "{params}");
        assert!(
            !render_fr(&resources, &params).contains(&attribution),
            "no Garmin data shown, no attribution"
        );
    }

    /// The admin kill switch withholds everyone, whatever they consented to.
    #[tokio::test]
    async fn the_kill_switch_withholds_every_member() {
        let resources = create_test_server_resources().await.unwrap();
        let service = resources.common.group_service.as_ref();
        let group = bare_group(false);
        let phil = Uuid::new_v4();
        let params = room_digest_params(
            service,
            &group,
            &[member(group.id, phil, true)],
            &[snapshot(phil, "Phil", 50.0, None)],
        );
        assert_eq!(
            render_fr(&resources, &params),
            format!("🔔 Récap hebdo : Les Rouleurs\n\n{}", french_scope(0, 1))
        );
    }

    // ── The production poster ───────────────────────────────────────────

    /// A long digest is split under Discord's ceiling and sent in order to the
    /// chat itself; people's names travel as characters, and on Slack a name
    /// shaped like a mention is rendered inert.
    #[tokio::test]
    async fn the_poster_escapes_names_and_splits_to_the_channel_ceiling() {
        let discord = Arc::new(CapturingChannel::for_channel(ChannelType::Discord));
        let poster =
            ServerGroupChatPoster::with_resolver(Arc::new(FakeResolver::new(discord.clone())));
        let tenant = TenantId::generate();
        let line = "• jean_f*x @everyone : 42,0 km (semaine précédente : 40,0 km)\n";
        let text = format!("🔔 Récap hebdo : Les Rouleurs\n\n{}", line.repeat(120));

        let parts = poster
            .post(tenant, ChannelType::Discord, "998877", &text)
            .await;
        let sent = discord.sent.lock().unwrap().clone();
        assert_eq!(parts, sent.len());
        assert!(
            parts >= 3,
            "{} characters in {parts} parts",
            text.chars().count()
        );
        for message in &sent {
            assert_eq!(message.recipient_id, "998877");
            assert!(message.reply_to.is_none() && message.thread_id.is_none());
            assert!(
                matches!(message.content, MessageContent::RichText { .. }),
                "the digest travels as rich text: {:?}",
                message.content
            );
            // Discord counts the content its renderer sends, backslashes included.
            let rendered = DiscordRenderer.render(message).unwrap();
            let content = rendered["content"].as_str().unwrap();
            assert!(
                content.chars().count() <= 2000,
                "{} characters once rendered",
                content.chars().count()
            );
            assert!(
                !content.contains("@everyone"),
                "a name cannot ping the server: {content}"
            );
            assert!(content.contains("@\u{200B}everyone"), "{content}");
        }

        let rendered = DiscordRenderer.render(&sent[0]).unwrap();
        let content = rendered["content"].as_str().unwrap();
        assert!(
            content.contains(r"jean\_f\*x"),
            "a name's markdown characters reach Discord escaped, so they print: {content}"
        );

        let slack = Arc::new(CapturingChannel::for_channel(ChannelType::Slack));
        let poster =
            ServerGroupChatPoster::with_resolver(Arc::new(FakeResolver::new(slack.clone())));
        let delivered = poster
            .post(
                tenant,
                ChannelType::Slack,
                "C0123",
                "• <!channel> & jean_f : 1,0 km",
            )
            .await;
        assert_eq!(delivered, 1);
        let payload = SlackRenderer
            .render(&slack.sent.lock().unwrap()[0])
            .unwrap();
        let rendered = payload["blocks"][0]["text"]["text"].as_str().unwrap();
        assert!(
            rendered.contains("&lt;!channel&gt; &amp; jean_f"),
            "{rendered}"
        );
    }

    /// A chat that takes none of the post (the bot was removed, the channel
    /// config is gone) counts as an error, and its managers hear about the
    /// digest on their own channels instead of only in the app.
    #[tokio::test]
    async fn a_refused_chat_post_reaches_the_managers_channels_and_counts_as_an_error() {
        let h = Harness::new().await;
        h.poster.refuse.store(true, Ordering::SeqCst);
        let owner = h.person("Hugo Owner", "fr", Some("America/Toronto")).await;
        let member = h.person("Iris Member", "fr", None).await;
        let tenant = h.tenant(owner).await;
        h.group(
            tenant,
            "Refused Club",
            GroupDigestMode::Chat,
            Some(("telegram", "-100999")),
            &[
                (owner, GroupRole::Owner, true),
                (member, GroupRole::Member, true),
            ],
        )
        .await;

        let outcome = h.tick(monday_morning_montreal()).await;
        assert_eq!(h.poster.posts().len(), 1, "the chat was tried once");
        assert_eq!(outcome.room_posts, 0, "{outcome:?}");
        assert_eq!(outcome.errors, 1, "{outcome:?}");
        assert_eq!(
            h.sink.recipients(),
            vec![owner],
            "the owner hears on their linked channels"
        );
        assert_eq!(h.digest_rows(owner, tenant).await.len(), 1);
    }

    /// The poster stops at the first part a chat refuses: later parts are
    /// never sent, so the chat never reads a digest with its opening missing.
    #[tokio::test]
    async fn the_poster_stops_at_the_first_refused_part() {
        let discord = Arc::new(FailingChannel::for_channel(ChannelType::Discord));
        let poster =
            ServerGroupChatPoster::with_resolver(Arc::new(FakeResolver::new(discord.clone())));
        let text = format!(
            "🔔 Récap hebdo : Les Rouleurs\n\n{}",
            "• Phil : 42,0 km (semaine précédente : 40,0 km)\n".repeat(120)
        );

        let delivered = poster
            .post(TenantId::generate(), ChannelType::Discord, "998877", &text)
            .await;
        assert_eq!(delivered, 0);
        assert_eq!(
            discord.attempts.lock().unwrap().len(),
            1,
            "a multi-part digest stops after the refused first part"
        );
    }
}
