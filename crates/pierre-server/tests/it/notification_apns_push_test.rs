// ABOUTME: The APNs push behind every app notification (carnet#1857), sent to a local HTTP/2 stand-in for Apple
// ABOUTME: Who is pushed (alerts, live sign-in, door, category) and what the check-in and coach digest pushes carry

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

#[cfg(feature = "client-notifications")]
mod notification_apns_push_tests {
    use std::collections::BTreeSet;
    use std::fmt::Write as _;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex, PoisonError};

    use async_trait::async_trait;
    use base64::engine::general_purpose::STANDARD;
    use base64::Engine as _;
    use dravr_tronc::apple::AppleP8Key;
    use dravr_tronc::dates::{Elapsed, Timestamp};
    use dravr_tronc::notifications::apns::{ApnsClient, ApnsEnvironment};
    use dravr_tronc::testkit::{FakeApns, FakeApnsRequest};
    use pierre_auth::oauth2_server::first_party::{MOBILE_BUNDLE_ID, MOBILE_TEAM_ID};
    use pierre_core::errors::AppResult;
    use pierre_core::models::{
        DoorReach, DoorTopic, NotificationRoom, SessionRefreshToken, User, UserStatus,
    };
    use pierre_core::transport::TransportPolicy;
    use pierre_database::backends::factory::{Database, DatabaseBackend};
    use pierre_database::RepositoryRegistry;
    use pierre_notifications::events::{
        AGENT_MESSAGE_PREVIEW_PARAM, AGENT_MESSAGE_PREVIEW_TITLE_PARAM, DATA_ACCESS_COMPANY_PARAM,
        DATA_ACCESS_DUE_ON_PARAM, DATA_ACCESS_REFERENCE_PARAM, PROPOSAL_SESSION_PARAM,
    };
    use pierre_notifications::models::{NotificationCategory, RegisterApnsDevice};
    use pierre_notifications::triggers::{
        trigger_check_in, trigger_coach_digest, trigger_own_plan_changed_coach,
        trigger_routine_post, CheckInPush, DigestDecision, PostPreview,
    };
    use pierre_notifications::{
        DeviceSignIns, DispatchRequest, DoorGate, EventDispatch, NotificationChannelSink,
        NotificationEvent, NotificationLocalizer, NotificationService, NotificationText, PushTier,
        TenantId,
    };
    use pierre_services::device_sign_ins::SessionFamilies;
    use pierre_test_support::account::accept_current_terms;
    use pierre_test_support::db::create_test_db;
    use pierre_test_support::server::create_test_user;
    use ring::rand::SystemRandom;
    use ring::signature::{EcdsaKeyPair, ECDSA_P256_SHA256_FIXED_SIGNING};
    use serde_json::json;
    use uuid::Uuid;

    /// The sign-in every live device registered under.
    const LIVE: &str = "live-family";

    /// A sign-in that ended: signed out, revoked or expired.
    const ENDED: &str = "ended-family";

    /// The sign-ins still live: [`LIVE`] alone. The account is open unless
    /// `suspended`.
    #[derive(Default)]
    struct Families {
        suspended: AtomicBool,
    }

    #[async_trait]
    impl DeviceSignIns for Families {
        async fn sign_in_live(&self, _user_id: Uuid, grant_id: &str) -> AppResult<bool> {
            Ok(grant_id == LIVE)
        }

        async fn account_open(&self, _user_id: Uuid) -> AppResult<bool> {
            Ok(!self.suspended.load(Ordering::SeqCst))
        }
    }

    /// Sign-ins that end while a push reads them: the installation
    /// `installation` registers again under [`LIVE`] between the push's read
    /// of the device and its finding that the [`ENDED`] sign-in is over.
    struct SignsInAgain {
        registry: NotificationService,
        user_id: Uuid,
        tenant_id: TenantId,
        installation: &'static str,
    }

    #[async_trait]
    impl DeviceSignIns for SignsInAgain {
        async fn sign_in_live(&self, _user_id: Uuid, grant_id: &str) -> AppResult<bool> {
            if grant_id == ENDED {
                self.registry
                    .register_apns_device(&registration(
                        self.user_id,
                        self.tenant_id,
                        self.installation,
                        LIVE,
                    ))
                    .await
                    .unwrap();
            }
            Ok(grant_id == LIVE)
        }

        async fn account_open(&self, _user_id: Uuid) -> AppResult<bool> {
            Ok(true)
        }
    }

    /// `installation`'s registration under `family`, its token unique to it.
    fn registration(
        user_id: Uuid,
        tenant_id: TenantId,
        installation: &str,
        family: &str,
    ) -> RegisterApnsDevice {
        RegisterApnsDevice {
            user_id,
            tenant_id,
            installation_id: installation.to_owned(),
            token: format!("{:0>64}", hex_of(installation)),
            environment: ApnsEnvironment::Sandbox,
            alerts_allowed: true,
            grant_id: family.to_owned(),
        }
    }

    /// A door that answers `reach` for every room, recording the topics it
    /// was asked about.
    struct Door {
        reach: DoorReach,
        asked: Mutex<Vec<DoorTopic>>,
    }

    #[async_trait]
    impl DoorGate for Door {
        async fn reach(
            &self,
            _user_id: Uuid,
            _tenant_id: TenantId,
            _room: NotificationRoom,
            topic: DoorTopic,
        ) -> DoorReach {
            self.asked
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(topic);
            self.reach
        }
    }

    /// The words the renderer writes: a quoted post's own line under its
    /// title, every other notification its catalogue keys.
    struct Quoting;

    #[async_trait]
    impl NotificationLocalizer for Quoting {
        async fn localize(&self, dispatch: &EventDispatch) -> NotificationText {
            let param = |key: &str| dispatch.params.get(key)?.as_str().map(str::to_owned);
            NotificationText {
                title: param(AGENT_MESSAGE_PREVIEW_TITLE_PARAM)
                    .unwrap_or_else(|| dispatch.event.title_key().to_owned()),
                body: param(AGENT_MESSAGE_PREVIEW_PARAM)
                    .unwrap_or_else(|| dispatch.event.body_key().to_owned()),
                action_titles: Vec::new(),
            }
        }

        async fn localize_for_lock_screen(
            &self,
            dispatch: &EventDispatch,
        ) -> Option<NotificationText> {
            let (title, body) = dispatch.event.lock_screen_keys()?;
            Some(NotificationText {
                title: title.to_owned(),
                body: body.to_owned(),
                action_titles: Vec::new(),
            })
        }
    }

    /// A fresh ES256 `.p8`, as Apple issues one.
    fn p8() -> String {
        let rng = SystemRandom::new();
        let der = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng).unwrap();
        format!(
            "-----BEGIN PRIVATE KEY-----\n{}\n-----END PRIVATE KEY-----\n",
            STANDARD.encode(der.as_ref())
        )
    }

    /// A linked chat, counting what it was told.
    #[derive(Default)]
    struct Chat {
        told: Mutex<usize>,
    }

    #[async_trait]
    impl NotificationChannelSink for Chat {
        async fn deliver(&self, _request: &DispatchRequest) -> usize {
            *self.told.lock().unwrap_or_else(PoisonError::into_inner) += 1;
            1
        }
    }

    struct Pushing {
        fake: FakeApns,
        service: Arc<NotificationService>,
        door: Arc<Door>,
        chat: Arc<Chat>,
        repos: Arc<RepositoryRegistry>,
        user_id: Uuid,
        tenant_id: TenantId,
    }

    impl Pushing {
        /// A notification service pushing through `fake`, its door answering
        /// `reach`.
        async fn new(reach: DoorReach) -> Self {
            Self::signing_in(reach, |_, _, _| Arc::new(Families::default())).await
        }

        /// [`Self::new`] reading the sign-ins `sign_ins` builds over the same
        /// store, for the recipient and tenant it is given.
        async fn signing_in(
            reach: DoorReach,
            sign_ins: impl FnOnce(&Database, Uuid, TenantId) -> Arc<dyn DeviceSignIns>,
        ) -> Self {
            let db = create_test_db().await.unwrap();
            let (user_id, tenant_id) = (Uuid::new_v4(), TenantId(Uuid::new_v4()));
            let fake = FakeApns::start().await.unwrap();
            let key = AppleP8Key::from_pem(MOBILE_TEAM_ID, "KEY1234567", &p8()).unwrap();
            let client =
                ApnsClient::with_endpoints(key, MOBILE_BUNDLE_ID, fake.origin(), fake.origin())
                    .unwrap();
            let door = Arc::new(Door {
                reach,
                asked: Mutex::default(),
            });
            let chat = Arc::new(Chat::default());
            let service = service_over(&db)
                .with_localizer(Arc::new(Quoting))
                .with_channel_sink(Arc::<Chat>::clone(&chat))
                .with_door_gate(Arc::<Door>::clone(&door))
                .with_apns(Arc::new(client), sign_ins(&db, user_id, tenant_id));
            Self {
                fake,
                service: Arc::new(service),
                door,
                chat,
                repos: Arc::clone(db.repositories()),
                user_id,
                tenant_id,
            }
        }

        /// Register the installation `installation` with a distinct token.
        async fn register(&self, installation: &str, alerts_allowed: bool, family: &str) {
            self.service
                .register_apns_device(&RegisterApnsDevice {
                    alerts_allowed,
                    ..registration(self.user_id, self.tenant_id, installation, family)
                })
                .await
                .unwrap();
        }

        fn requests(&self) -> Vec<FakeApnsRequest> {
            self.fake.requests()
        }

        async fn check_in(&self, date: &str, expires_at: Timestamp) {
            trigger_check_in(
                &self.service,
                self.user_id,
                self.tenant_id,
                "thread-1",
                CheckInPush { date, expires_at },
            )
            .await;
        }

        /// The installations still listed for a push.
        async fn active(&self) -> BTreeSet<String> {
            self.service
                .active_apns_devices(self.user_id, self.tenant_id)
                .await
                .unwrap()
                .into_iter()
                .map(|device| device.installation_id)
                .collect()
        }
    }

    /// `text`'s bytes in hex, a token unique to it.
    fn hex_of(text: &str) -> String {
        text.bytes().fold(String::new(), |mut hex, byte| {
            write!(hex, "{byte:02x}").expect("writing to a String cannot fail");
            hex
        })
    }

    fn service_over(db: &Database) -> NotificationService {
        match db.backend() {
            DatabaseBackend::SQLite(sqlite) => {
                NotificationService::from_sqlite(sqlite.pool().clone())
            }
            #[cfg(feature = "postgresql")]
            DatabaseBackend::PostgreSQL(pg) => {
                NotificationService::from_postgres(pg.pool().clone())
            }
        }
    }

    const BOTH: DoorReach = DoorReach {
        app: true,
        chat: true,
    };

    /// Only a device that allows alerts, under a sign-in still live, is
    /// pushed; one whose sign-in ended is deactivated and never sent to; one
    /// that refuses alerts keeps its row.
    #[tokio::test]
    async fn only_a_device_that_allows_alerts_under_a_live_sign_in_is_pushed() {
        let pushing = Pushing::new(BOTH).await;
        pushing.register("live-phone", true, LIVE).await;
        pushing.register("quiet-phone", false, LIVE).await;
        pushing.register("signed-out-phone", true, ENDED).await;

        pushing
            .check_in("2026-12-08", Timestamp::now() + Elapsed::hours(3))
            .await;

        let requests = pushing.requests();
        assert_eq!(
            requests
                .iter()
                .filter_map(FakeApnsRequest::device_token)
                .collect::<Vec<_>>(),
            vec![format!("{:0>64}", hex_of("live-phone"))],
            "bug: a phone that refuses alerts or whose sign-in ended was pushed"
        );
        assert_eq!(
            pushing.active().await,
            BTreeSet::from(["live-phone".to_owned()]),
            "bug: the signed-out phone is still listed for a push"
        );
    }

    /// With no device allowing alerts, and a door that keeps the chat out,
    /// the notification is stored and nobody is counted as reached outside
    /// the app: seat reclaim reads it.
    #[tokio::test]
    async fn a_phone_that_refuses_alerts_counts_as_no_one_reached() {
        let pushing = Pushing::new(DoorReach {
            app: true,
            chat: false,
        })
        .await;
        pushing.register("quiet-phone", false, LIVE).await;

        let delivery = pushing
            .service
            .dispatch_event(&coach_event(&pushing), PushTier::P1)
            .await
            .unwrap();

        assert_eq!(
            delivery.devices, 0,
            "bug: a phone that refuses alerts was counted"
        );
        assert!(
            !delivery.reached_outside_the_app(),
            "bug: a phone that refuses alerts counts as reaching the person"
        );
        assert!(
            pushing.requests().is_empty(),
            "bug: a phone that refuses alerts was pushed"
        );
    }

    /// A pushed notification counts as reaching the person outside the app.
    #[tokio::test]
    async fn a_pushed_notification_reaches_outside_the_app() {
        let pushing = Pushing::new(BOTH).await;
        pushing.register("live-phone", true, LIVE).await;

        let delivery = pushing
            .service
            .dispatch_event(&coach_event(&pushing), PushTier::P1)
            .await
            .unwrap();

        assert_eq!(
            delivery.devices, 1,
            "bug: the phone APNs accepted was not counted"
        );
        assert!(
            delivery.reached_outside_the_app(),
            "bug: a pushed notification does not count as reaching the person"
        );
    }

    /// A door that keeps the app shut keeps the phone quiet: the row is still
    /// stored and listed.
    #[tokio::test]
    async fn a_door_closed_to_the_app_pushes_nothing() {
        let pushing = Pushing::new(DoorReach {
            app: false,
            chat: true,
        })
        .await;
        pushing.register("live-phone", true, LIVE).await;

        pushing
            .check_in("2026-12-08", Timestamp::now() + Elapsed::hours(3))
            .await;

        assert!(
            pushing.requests().is_empty(),
            "bug: a door closed to the app pushed the phone"
        );
        let (_, total, _) = pushing
            .service
            .list_notifications(pushing.user_id, pushing.tenant_id, 10, 0, None, false)
            .await
            .unwrap();
        assert_eq!(total, 1, "the app still lists the check-in");
        assert_eq!(
            pushing
                .door
                .asked
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .as_slice(),
            [DoorTopic::CheckIn],
            "bug: the check-in asked the door about another topic"
        );
    }

    /// A product update is never pushed, whatever the door.
    #[tokio::test]
    async fn a_product_update_is_never_pushed() {
        let pushing = Pushing::new(BOTH).await;
        pushing.register("live-phone", true, LIVE).await;
        let mut event = coach_event(&pushing);
        event.category = NotificationCategory::ProductUpdates;

        let delivery = pushing
            .service
            .dispatch_event(&event, PushTier::P1)
            .await
            .unwrap();

        assert_eq!(
            delivery.devices, 0,
            "bug: a product update was counted as pushed"
        );
        assert!(
            pushing.requests().is_empty(),
            "bug: a product update reached a lock screen"
        );
    }

    /// The check-in push: the `check_in` category whose actions answer it,
    /// one per day on the phone, given up at the end of its window, and the
    /// day it asks about for the answer's `for_date`; nothing else of the
    /// athlete leaves the server.
    #[tokio::test]
    async fn the_check_in_push_carries_its_category_day_and_expiry() {
        let pushing = Pushing::new(BOTH).await;
        pushing.register("live-phone", true, LIVE).await;
        let expires_at = Timestamp::from_epoch_seconds(1_900_000_000).unwrap();

        pushing.check_in("2026-12-08", expires_at).await;

        let requests = pushing.requests();
        assert_eq!(
            requests.len(),
            1,
            "bug: the check-in did not push its one phone once"
        );
        assert_eq!(
            *pushing
                .chat
                .told
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
            0,
            "bug: the check-in, posted in the app, was announced on a linked chat"
        );
        let request = &requests[0];
        assert_eq!(
            request.header("apns-topic"),
            Some(MOBILE_BUNDLE_ID),
            "bug: the push does not name the app's bundle as its topic"
        );
        assert_eq!(
            request.header("apns-push-type"),
            Some("alert"),
            "bug: the check-in is not pushed as an alert"
        );
        assert_eq!(
            request.header("apns-collapse-id"),
            Some("check_in:2026-12-08"),
            "bug: a later check-in push of the day would not replace this one"
        );
        assert_eq!(
            request.header("apns-expiration"),
            Some("1900000000"),
            "bug: the check-in push does not expire with its window"
        );
        assert_eq!(
            request.body["aps"]["category"], "check_in",
            "bug: the check-in push offers no answer actions"
        );
        let dravr = request.body["dravr"]
            .as_object()
            .expect("the routing fields");
        assert_eq!(dravr["v"], "1", "bug: the payload names no shape version");
        assert_eq!(
            dravr["event"], "check_in",
            "bug: the push does not name its event"
        );
        assert_eq!(
            dravr["check_in_date"], "2026-12-08",
            "bug: the push does not name the day the answer is for"
        );
        assert_eq!(
            dravr["screen"], "coach",
            "bug: a tap does not open the thread"
        );
        assert_eq!(
            dravr["id"], "thread-1",
            "bug: a tap does not open the check-in's thread"
        );
        assert!(
            dravr["notification_id"].as_str().is_some(),
            "bug: the push does not name its stored notification"
        );
        assert!(
            dravr.values().all(serde_json::Value::is_string),
            "every routing field is a string: {dravr:?}"
        );
        assert!(request.body["aps"].get("badge").is_none(), "no badge");
        assert!(
            request.body["aps"].get("interruption-level").is_none(),
            "never time-sensitive"
        );
    }

    /// The coach's digest offers the decision from the lock screen only when
    /// one proposal waits, naming its athlete and version; with two it is the
    /// count alone. Its words never name the athlete.
    #[tokio::test]
    async fn the_digest_offers_the_decision_only_for_one_proposal() {
        let pushing = Pushing::new(BOTH).await;
        pushing.register("coach-phone", true, LIVE).await;
        let athlete = Uuid::new_v4();
        let expires_at = Timestamp::from_epoch_seconds(1_900_000_000).unwrap();

        trigger_coach_digest(
            &pushing.service,
            pushing.user_id,
            pushing.tenant_id,
            "coach-thread",
            1,
            Some(DigestDecision {
                athlete_user_id: athlete,
                proposal: "draft-1:1765000000000",
                expires_at,
            }),
        )
        .await;
        trigger_coach_digest(
            &pushing.service,
            pushing.user_id,
            pushing.tenant_id,
            "coach-thread",
            2,
            None,
        )
        .await;

        let requests = pushing.requests();
        assert_eq!(
            requests.len(),
            2,
            "bug: each digest did not push the coach's phone once"
        );
        let one = &requests[0];
        assert_eq!(
            one.body["aps"]["category"], "coach_decision",
            "bug: one waiting proposal offers no decision actions"
        );
        assert_eq!(
            one.body["dravr"]["athlete_user_id"],
            athlete.to_string(),
            "bug: the decision push does not name the athlete for the answer"
        );
        assert_eq!(
            one.body["dravr"]["proposal"], "draft-1:1765000000000",
            "bug: the decision push does not name the proposal's version"
        );
        assert_eq!(
            one.body["dravr"]["event"], "coach_digest",
            "bug: the push does not name its event"
        );
        assert_eq!(
            one.header("apns-expiration"),
            Some("1900000000"),
            "bug: the decision push does not expire when the decision stops mattering"
        );
        let two = &requests[1];
        assert!(
            two.body["aps"].get("category").is_none(),
            "bug: two waiting proposals offered one decision: {}",
            two.body
        );
        assert!(
            two.body["dravr"].get("athlete_user_id").is_none(),
            "bug: a two-proposal digest names an athlete"
        );
        assert!(
            two.body["dravr"].get("proposal").is_none(),
            "bug: a two-proposal digest names a proposal"
        );
        for request in &requests {
            assert!(
                !request.body["aps"]
                    .to_string()
                    .contains(&athlete.to_string()),
                "bug: the lock screen names the athlete"
            );
        }
    }

    /// A health notice stays off the lock screen: the app still lists it,
    /// and the phone is not pushed (carnet#1857).
    #[tokio::test]
    async fn a_health_notice_never_reaches_the_lock_screen() {
        let pushing = Pushing::new(BOTH).await;
        pushing.register("live-phone", true, LIVE).await;
        let mut event = coach_event(&pushing);
        event.category = NotificationCategory::Recovery;
        event.event = NotificationEvent::LowRecoveryScore;
        event.params = json!({ "score": 31 });

        let delivery = pushing
            .service
            .dispatch_event(&event, PushTier::P1)
            .await
            .unwrap();

        assert_eq!(
            delivery.devices, 0,
            "bug: a recovery score was counted as pushed"
        );
        assert!(
            pushing.requests().is_empty(),
            "bug: a recovery score reached a lock screen"
        );
        let (_, total, _) = pushing
            .service
            .list_notifications(pushing.user_id, pushing.tenant_id, 10, 0, None, false)
            .await
            .unwrap();
        assert_eq!(total, 1, "the app still lists the recovery notice");
    }

    /// A post's push says who wrote and never quotes the post, which can read
    /// the athlete's sleep; the stored row keeps the quote for the app.
    #[tokio::test]
    async fn a_quoted_post_shows_only_who_wrote_on_the_lock_screen() {
        let pushing = Pushing::new(BOTH).await;
        pushing.register("live-phone", true, LIVE).await;
        let line = "You slept 4h52 and your HRV fell to 38";

        trigger_routine_post(
            &pushing.service,
            pushing.user_id,
            pushing.tenant_id,
            "thread-9",
            "Coach",
            Some(PostPreview {
                title: "Sleep review",
                line,
                policy: TransportPolicy::AnyTransport,
            }),
        )
        .await;

        let requests = pushing.requests();
        assert_eq!(
            requests.len(),
            1,
            "bug: the post did not push its phone once"
        );
        let pushed = requests[0].body.to_string();
        assert!(
            !pushed.contains("HRV") && !pushed.contains("Sleep review"),
            "bug: the lock screen quotes the post: {pushed}"
        );
        assert_eq!(
            requests[0].body["aps"]["alert"]["body"],
            NotificationEvent::AgentMessage.body_key(),
            "bug: the push does not say who wrote"
        );
        let (rows, _, _) = pushing
            .service
            .list_notifications(pushing.user_id, pushing.tenant_id, 10, 0, None, false)
            .await
            .unwrap();
        assert_eq!(
            rows.first().map(|row| row.body.as_str()),
            Some(line),
            "bug: the app's row lost the post's line"
        );
    }

    /// A phone that signs in again while a push finds its old sign-in ended
    /// keeps its row: the push deactivates only the registration it read.
    #[tokio::test]
    async fn a_phone_that_signs_in_again_mid_push_stays_registered() {
        let pushing = Pushing::signing_in(BOTH, |db, user_id, tenant_id| {
            Arc::new(SignsInAgain {
                registry: service_over(db),
                user_id,
                tenant_id,
                installation: "phone",
            })
        })
        .await;
        pushing.register("phone", true, ENDED).await;

        pushing
            .check_in("2026-12-08", Timestamp::now() + Elapsed::hours(3))
            .await;

        assert_eq!(
            pushing.active().await,
            BTreeSet::from(["phone".to_owned()]),
            "bug: the push turned off a phone that had just signed in again"
        );
        let devices = pushing
            .service
            .active_apns_devices(pushing.user_id, pushing.tenant_id)
            .await
            .unwrap();
        assert_eq!(
            devices.first().map(|device| device.grant_id.as_str()),
            Some(LIVE),
            "bug: the row no longer holds the new sign-in"
        );
    }

    /// A suspended account is not pushed and keeps its phones, even one whose
    /// sign-in ended (its devices are not read at all), so lifting the
    /// suspension restores the push with no new registration.
    #[tokio::test]
    async fn a_suspended_account_is_skipped_and_keeps_its_phones() {
        let families = Arc::new(Families::default());
        let shared = Arc::clone(&families);
        let pushing = Pushing::signing_in(BOTH, move |_, _, _| shared).await;
        pushing.register("phone", true, LIVE).await;
        pushing.register("signed-out-phone", true, ENDED).await;

        families.suspended.store(true, Ordering::SeqCst);
        let held = pushing
            .service
            .dispatch_event(&coach_event(&pushing), PushTier::P1)
            .await
            .unwrap();
        assert_eq!(held.devices, 0, "bug: a suspended account was pushed");
        assert!(
            pushing.requests().is_empty(),
            "bug: a suspended account was pushed"
        );
        assert_eq!(
            pushing.active().await,
            BTreeSet::from(["phone".to_owned(), "signed-out-phone".to_owned()]),
            "bug: a push to a suspended account read or turned off its phones"
        );

        families.suspended.store(false, Ordering::SeqCst);
        let pushed = pushing
            .service
            .dispatch_event(&coach_event(&pushing), PushTier::P1)
            .await
            .unwrap();
        assert_eq!(
            pushed.devices, 1,
            "bug: lifting the suspension did not restore the push"
        );
    }

    /// The server's own sign-ins reader opens only an account that exists,
    /// is active and is in good standing: a suspended, pending or
    /// deactivated account, or one that is gone, is not pushed.
    #[tokio::test]
    async fn the_server_sign_ins_open_only_an_account_in_good_standing() {
        let db = create_test_db().await.unwrap();
        let repos = Arc::clone(db.repositories());
        let families = SessionFamilies::new(Arc::clone(&repos));
        let account = |email: &str, status: UserStatus, is_active: bool| {
            let mut user = create_test_user(email, None);
            user.user_status = status;
            user.is_active = is_active;
            user
        };
        let cases = [
            ("open@example.com", UserStatus::Active, true, true),
            ("suspended@example.com", UserStatus::Suspended, true, false),
            ("pending@example.com", UserStatus::Pending, true, false),
            ("deactivated@example.com", UserStatus::Active, false, false),
        ];
        for (email, status, is_active, open) in cases {
            let user = account(email, status, is_active);
            repos.users.create(&user).await.unwrap();
            accept_current_terms(&repos, user.id).await.unwrap();
            assert_eq!(
                families.account_open(user.id).await.unwrap(),
                open,
                "bug: {email} ({status:?}, is_active {is_active}) read as open {}",
                !open
            );
        }
        assert!(
            !families.account_open(Uuid::new_v4()).await.unwrap(),
            "bug: an account that does not exist read as open"
        );
    }

    /// Through the server's own sign-ins reader, a suspended account's phone
    /// is not pushed and stays registered, and lifting the suspension pushes
    /// it again under the sign-in it never lost.
    #[tokio::test]
    async fn a_suspended_account_is_held_back_by_the_server_sign_ins() {
        let pushing = Pushing::signing_in(BOTH, |db, _, _| {
            Arc::new(SessionFamilies::new(Arc::clone(db.repositories())))
        })
        .await;
        let user = User {
            id: pushing.user_id,
            ..create_test_user("suspended_push@example.com", None)
        };
        pushing.repos.users.create(&user).await.unwrap();
        accept_current_terms(&pushing.repos, user.id).await.unwrap();
        let now = Timestamp::now();
        pushing
            .repos
            .session_refresh_tokens
            .store_token(
                "phone-refresh-token",
                &SessionRefreshToken {
                    family_id: LIVE.to_owned(),
                    user_id: user.id,
                    tenant_id: None,
                    client_id: None,
                    created_at: now,
                    expires_at: now + Elapsed::days(30),
                },
            )
            .await
            .unwrap();
        pushing.register("phone", true, LIVE).await;

        pushing
            .repos
            .users
            .update_status(user.id, UserStatus::Suspended, None)
            .await
            .unwrap();
        let held = pushing
            .service
            .dispatch_event(&coach_event(&pushing), PushTier::P1)
            .await
            .unwrap();
        assert_eq!(held.devices, 0, "bug: a suspended account was pushed");
        assert!(
            pushing.requests().is_empty(),
            "bug: a suspended account reached APNs"
        );
        assert_eq!(
            pushing.active().await,
            BTreeSet::from(["phone".to_owned()]),
            "bug: suspension turned the phone off"
        );

        pushing
            .repos
            .users
            .update_status(user.id, UserStatus::Active, None)
            .await
            .unwrap();
        let pushed = pushing
            .service
            .dispatch_event(&coach_event(&pushing), PushTier::P1)
            .await
            .unwrap();
        assert_eq!(
            pushed.devices, 1,
            "bug: lifting the suspension did not restore the push"
        );
    }

    /// A record, an improvement, a missed watch, a link notice, a coach's
    /// plan, threshold and proposal notices and a data-request reminder push
    /// their generic lock-screen words, never the record's numbers or
    /// anyone's name, a company's included; the stored row keeps the full
    /// words for the app.
    #[tokio::test]
    async fn numbers_and_names_stay_off_the_lock_screen() {
        let cases = [
            (
                NotificationEvent::PersonalRecord,
                json!({ "distance": "5k", "time_display": "SENTINEL-19:42" }),
            ),
            (
                NotificationEvent::FitnessImprovement,
                json!({ "metric_name": "VO2max", "value_display": "SENTINEL-58" }),
            ),
            (
                NotificationEvent::WatchPushFailedCoach,
                json!({ "athlete_name": "SENTINEL Ada", "provider_name": "Garmin" }),
            ),
            (
                NotificationEvent::OwnPlanChangedCoach,
                json!({ "athlete_name": "SENTINEL Ada", "dates": ["2026-12-31"] }),
            ),
            (
                NotificationEvent::DelegationProposed,
                json!({ "coach_name": "SENTINEL Ada", "group_name": "G", "platform_name": "Garmin" }),
            ),
            (
                NotificationEvent::DelegationConfirmed,
                json!({ "member_name": "SENTINEL Ada", "group_name": "G", "platform_name": "Garmin" }),
            ),
            (
                NotificationEvent::DelegationDeclined,
                json!({ "member_name": "SENTINEL Ada", "group_name": "G", "platform_name": "Garmin" }),
            ),
            (
                NotificationEvent::DelegationOffRoster,
                json!({ "member_name": "SENTINEL Ada", "group_name": "G", "platform_name": "Garmin" }),
            ),
            (
                NotificationEvent::DelegationOffCoachRoster,
                json!({ "coach_name": "SENTINEL Ada", "group_name": "G", "platform_name": "Garmin" }),
            ),
            (
                NotificationEvent::CoachPlanPublished,
                json!({ "coach_name": "SENTINEL Ada", "race_name": "Boston" }),
            ),
            (
                NotificationEvent::CoachPlanPushed,
                json!({ "coach_name": "SENTINEL Ada", "provider_name": "Garmin" }),
            ),
            (
                NotificationEvent::CoachPhysiologySet,
                json!({ "coach_name": "SENTINEL Ada", "anchor": "ftp" }),
            ),
            (
                NotificationEvent::PlanProposalApproved,
                json!({ "coach_name": "SENTINEL Ada", PROPOSAL_SESSION_PARAM: "Tempo" }),
            ),
            (
                NotificationEvent::PlanProposalCoachSilent,
                json!({ "coach_name": "SENTINEL Ada" }),
            ),
            (
                NotificationEvent::DataAccessRequestDueSoon,
                json!({
                    DATA_ACCESS_COMPANY_PARAM: "SENTINEL Corp",
                    DATA_ACCESS_REFERENCE_PARAM: "REF-1",
                    DATA_ACCESS_DUE_ON_PARAM: "2026-12-20",
                }),
            ),
            (
                NotificationEvent::DataAccessRequestOverdue,
                json!({
                    DATA_ACCESS_COMPANY_PARAM: "SENTINEL Corp",
                    DATA_ACCESS_REFERENCE_PARAM: "REF-1",
                    DATA_ACCESS_DUE_ON_PARAM: "2026-12-01",
                }),
            ),
        ];
        for (event, params) in cases {
            let pushing = Pushing::new(BOTH).await;
            pushing.register("phone", true, LIVE).await;
            let mut dispatch = coach_event(&pushing);
            dispatch.event = event;
            dispatch.params = params;

            pushing
                .service
                .dispatch_event(&dispatch, PushTier::P1)
                .await
                .unwrap();

            let requests = pushing.requests();
            assert_eq!(requests.len(), 1, "bug: {event:?} did not push once");
            let pushed = requests[0].body.to_string();
            assert!(
                !pushed.contains("SENTINEL"),
                "bug: {event:?} put a number or a name on the lock screen: {pushed}"
            );
            let (title, body) = event
                .lock_screen_keys()
                .unwrap_or_else(|| panic!("bug: {event:?} has no lock-screen words"));
            let alert = &requests[0].body["aps"]["alert"];
            assert_eq!(
                alert["title"], title,
                "bug: {event:?} pushed other lock-screen words"
            );
            assert_eq!(
                alert["body"], body,
                "bug: {event:?} pushed other lock-screen words"
            );
            let (rows, _, _) = pushing
                .service
                .list_notifications(pushing.user_id, pushing.tenant_id, 10, 0, None, false)
                .await
                .unwrap();
            assert_eq!(
                rows.first().map(|row| row.body.as_str()),
                Some(event.body_key()),
                "bug: the app's row lost {event:?}'s own words"
            );
        }
    }

    /// A coach's notice about one athlete pushes that athlete's id, which a
    /// tap opens, and never their name or the days they changed.
    #[tokio::test]
    async fn a_notice_about_an_athlete_pushes_their_id_and_not_their_name() {
        let pushing = Pushing::new(BOTH).await;
        pushing.register("phone", true, LIVE).await;
        let athlete = Uuid::new_v4();

        trigger_own_plan_changed_coach(
            &pushing.service,
            pushing.user_id,
            pushing.tenant_id,
            athlete,
            "SENTINEL Ada",
            &["2026-12-31".to_owned()],
        )
        .await;

        let requests = pushing.requests();
        assert_eq!(requests.len(), 1, "bug: the notice did not push once");
        assert_eq!(
            requests[0].body["dravr"]["athlete_user_id"],
            athlete.to_string(),
            "bug: a tap cannot open the athlete: {}",
            requests[0].body
        );
        let pushed = requests[0].body.to_string();
        assert!(
            !pushed.contains("SENTINEL") && !pushed.contains("2026-12-31"),
            "bug: the push says who changed their plan, or when: {pushed}"
        );
    }

    /// A post restricted to Dravr's own surfaces is not pushed at all, not
    /// even as the words that only say who wrote.
    #[tokio::test]
    async fn a_first_party_only_post_is_not_pushed() {
        let pushing = Pushing::new(BOTH).await;
        pushing.register("phone", true, LIVE).await;

        trigger_routine_post(
            &pushing.service,
            pushing.user_id,
            pushing.tenant_id,
            "thread-9",
            "Coach",
            Some(PostPreview {
                title: "Sleep review",
                line: "You slept 4h52",
                policy: TransportPolicy::FirstPartyOnly,
            }),
        )
        .await;

        assert!(
            pushing.requests().is_empty(),
            "bug: a first-party-only post reached a lock screen"
        );
    }

    fn coach_event(pushing: &Pushing) -> EventDispatch {
        EventDispatch {
            user_id: pushing.user_id,
            tenant_id: pushing.tenant_id,
            category: NotificationCategory::Coach,
            event: NotificationEvent::CheckIn,
            params: json!({}),
            route: json!({}),
            actions: None,
            bypass_frequency_cap: true,
            transport_policy: TransportPolicy::AnyTransport,
        }
    }
}
