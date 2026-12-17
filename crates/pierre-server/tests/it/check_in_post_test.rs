// ABOUTME: The coach checks in on the cadence the athlete chose: on its mornings, once a day, never on off
// ABOUTME: Pins the check-in routine's slots, quiet hours, once-a-day claim and DM window hold (carnet#831, ADR-036)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! carnet#831, on the routine engine (ADR-036).
//!
//! The athlete chooses how often the coach writes first — every morning,
//! Monday-Wednesday-Friday, every Monday, or never. Their choice is their
//! check-in routine; the engine queues a wake for each slot, and these tests
//! deliver every queued wake at its own time, as Cloud Tasks would. The post
//! itself is faked: whether a real reply is posted is the pipeline's rule,
//! pinned in `platform_post_test`, so these tests can say exactly who was
//! posted to, where, when and with which instruction.
#![cfg(feature = "client-messaging")]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use crate::common;

use std::iter;
use std::sync::Arc;

use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_chat_pipeline::hooks::StoredAs;
use pierre_contremaitre::messaging_strings::{
    KEY_PLATFORM_POST_CHECK_IN_DAILY_PROMPT, KEY_PLATFORM_POST_CHECK_IN_THREE_PER_WEEK_PROMPT,
    KEY_PLATFORM_POST_CHECK_IN_WEEKLY_PROMPT,
};
use pierre_core::models::messaging::ChannelType;
use pierre_core::models::{
    CheckInAnswer, CheckInAnswerKind, CheckInCadence, ConnectionType, NotificationDoor,
    NotificationRoom, TenantId, SUPPORTED_LOCALES,
};
use pierre_database::repositories::NewCheckInAnswer;
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_mcp_server::services::platform_post::{PostAccess, PostSurface};
use pierre_mcp_server::services::routine_engine::{HoldReason, RoutineEngine, WakeOutcome};
use pierre_mcp_server::services::routine_waker::Wake;
use pierre_services::trains_setting;
use uuid::Uuid;

use crate::messaging_fixtures;
use messaging_fixtures::{
    backdate_session, seed_channel_link, seed_conversation, seed_session, seed_user,
    CapturingChannel, FakeResolver,
};

use crate::helpers::coach_roster_fixtures::ride_started;
use crate::helpers::notify_capture::{capture_notify, named};
use crate::recording_post;
use crate::routine_harness::{routine_deliveries, run_until, QueuedWakes};
use dravr_tronc::dates::{CivilDate, CivilDateTime};
use recording_post::{Asked, RecordingPost};

/// Each cadence's instruction, as the copy reads once it lands in
/// contremaitre.
const INSTRUCTIONS: [(&str, &str); 3] = [
    (
        KEY_PLATFORM_POST_CHECK_IN_DAILY_PROMPT,
        "Daily check-in: what changed since yesterday.",
    ),
    (
        KEY_PLATFORM_POST_CHECK_IN_THREE_PER_WEEK_PROMPT,
        "Check-in: the last three days.",
    ),
    (
        KEY_PLATFORM_POST_CHECK_IN_WEEKLY_PROMPT,
        "Weekly check-in: the week just ended.",
    ),
];

pub(crate) struct Fixture {
    pub resources: Arc<ServerContext>,
    pub post: Arc<RecordingPost>,
    pub channel: Arc<CapturingChannel>,
    pub wakes: Arc<QueuedWakes>,
    pub engine: RoutineEngine,
}

impl Fixture {
    /// Another engine over the same server and queue: a second replica.
    pub(crate) fn replica(&self) -> RoutineEngine {
        RoutineEngine::new(
            Arc::downgrade(&self.resources),
            Arc::<RecordingPost>::clone(&self.post),
            Arc::new(FakeResolver::new(Arc::<CapturingChannel>::clone(
                &self.channel,
            ))),
            Arc::<QueuedWakes>::clone(&self.wakes),
        )
    }

    /// Reconcile at `now`, then deliver every wake due by `until`.
    pub(crate) async fn run(&self, now: Timestamp, until: Timestamp) -> Vec<(Wake, WakeOutcome)> {
        self.engine.reconcile(now).await.unwrap();
        routine_deliveries(&run_until(&self.engine, &self.wakes, until).await)
    }

    /// Deliver every wake due by `until`.
    pub(crate) async fn run_to(&self, until: Timestamp) -> Vec<(Wake, WakeOutcome)> {
        routine_deliveries(&run_until(&self.engine, &self.wakes, until).await)
    }
}

/// A server whose catalogue carries every cadence's instruction, and an
/// engine posting through `post`, with every DM send captured.
pub(crate) async fn fixture(post: RecordingPost) -> Fixture {
    let resources = common::create_test_server_resources().await.unwrap();
    for locale in SUPPORTED_LOCALES {
        for (key, text) in INSTRUCTIONS {
            resources.mcp.messaging_strings_registry.update(
                key,
                locale,
                text.to_owned(),
                String::new(),
            );
        }
    }
    let post = Arc::new(post);
    let channel = Arc::new(CapturingChannel::for_channel(ChannelType::WhatsApp));
    let resolver = Arc::new(FakeResolver::new(Arc::<CapturingChannel>::clone(&channel)));
    let wakes = Arc::new(QueuedWakes::default());
    let engine = RoutineEngine::new(
        Arc::downgrade(&resources),
        Arc::<RecordingPost>::clone(&post),
        resolver,
        Arc::<QueuedWakes>::clone(&wakes),
    );
    Fixture {
        resources,
        post,
        channel,
        wakes,
        engine,
    }
}

/// An athlete in their own tenant with WHOOP connected, who chose `cadence`
/// (`None`: never chose), living in `timezone` (`None`: no zone on file,
/// which reads as UTC).
pub(crate) async fn athlete(
    fx: &Fixture,
    cadence: Option<CheckInCadence>,
    timezone: Option<&str>,
) -> (Uuid, TenantId) {
    let (user_id, tenant_id) = seed_user(&fx.resources.agent.database).await;
    let repos = &fx.resources.common.repos;
    repos
        .provider_connections
        .register_connection(user_id, tenant_id, "whoop", &ConnectionType::OAuth, None)
        .await
        .unwrap();
    if let Some(zone) = timezone {
        repos.users.set_timezone(user_id, zone).await.unwrap();
    }
    if let Some(cadence) = cadence {
        repos
            .check_in_preferences
            .set_check_in_cadence(tenant_id, user_id, cadence, Timestamp::now())
            .await
            .unwrap();
    }
    (user_id, tenant_id)
}

/// `user_id` trains every morning at 06:00 from day 0 through `days - 1`, so
/// each check-in has a session since the last one to read (carnet#2021).
pub(crate) async fn trains_every_morning(
    fx: &Fixture,
    user_id: Uuid,
    tenant_id: TenantId,
    days: i64,
) {
    let rides: Vec<_> = (0..days)
        .map(|day| ride_started(&format!("morning-{day}"), at(day, 6, 0), 3_600))
        .collect();
    fx.resources
        .common
        .repos
        .activity_cache
        .upsert_activities(user_id, &tenant_id, "strava", &rides)
        .await
        .unwrap();
}

/// `day` days after Monday 2026-10-12, at `hour:minute` UTC.
pub(crate) fn at(day: i64, hour: u32, minute: u32) -> Timestamp {
    CivilDate::from_ymd(2026, 10, 12)
        .and_then(|date| date.and_hms(hour, minute, 0))
        .and_then(CivilDateTime::and_utc)
        .unwrap()
        + Elapsed::days(day)
}

/// The posts asked for `user_id`.
pub(crate) fn asked_for(fx: &Fixture, user_id: Uuid) -> Vec<Asked> {
    fx.post
        .asked()
        .into_iter()
        .filter(|asked| asked.user_id == user_id)
        .collect()
}

/// The instruction a cadence's check-in answers; `off` has none.
fn instruction(cadence: CheckInCadence) -> Option<&'static str> {
    let key = match cadence {
        CheckInCadence::Daily => KEY_PLATFORM_POST_CHECK_IN_DAILY_PROMPT,
        CheckInCadence::ThreePerWeek => KEY_PLATFORM_POST_CHECK_IN_THREE_PER_WEEK_PROMPT,
        CheckInCadence::Weekly => KEY_PLATFORM_POST_CHECK_IN_WEEKLY_PROMPT,
        CheckInCadence::Off => return None,
    };
    INSTRUCTIONS
        .iter()
        .find(|(candidate, _)| *candidate == key)
        .map(|(_, text)| *text)
}

/// `off` is a real answer: an athlete who chose it, and one who never chose,
/// are never checked in on — not one wake is queued for them all week.
#[tokio::test]
async fn off_and_no_choice_never_post() {
    let fx = fixture(RecordingPost::posting(true)).await;
    let (off, _) = athlete(&fx, Some(CheckInCadence::Off), None).await;
    let (never_chose, _) = athlete(&fx, None, None).await;

    let delivered = fx.run(at(0, 0, 0), at(7, 0, 0)).await;

    assert!(delivered.is_empty(), "no routine wake: {delivered:?}");
    assert!(asked_for(&fx, off).is_empty(), "off never sends");
    assert!(
        asked_for(&fx, never_chose).is_empty(),
        "no choice reads as off"
    );
}

/// A check-in reads the athlete's own data: with no provider connected there
/// is nothing to read, so no model call is spent on it.
#[tokio::test]
async fn an_athlete_with_no_provider_connected_gets_no_check_in() {
    let fx = fixture(RecordingPost::posting(true)).await;
    let (user_id, tenant_id) = athlete(&fx, Some(CheckInCadence::Daily), None).await;
    fx.resources
        .common
        .repos
        .provider_connections
        .remove_connection(user_id, tenant_id, "whoop")
        .await
        .unwrap();

    let delivered = fx.run(at(0, 0, 0), at(0, 12, 0)).await;

    assert_eq!(delivered.len(), 1, "{delivered:?}");
    assert_eq!(
        delivered[0].1,
        WakeOutcome::Skipped,
        "bug: an athlete with no data was not skipped"
    );
    assert!(asked_for(&fx, user_id).is_empty());
}

/// Each cadence posts on its own mornings — every day, Monday-Wednesday-
/// Friday, or Monday — answering its own instruction, read-only, and every
/// wake lands on the hour of the athlete's 08:00.
#[tokio::test]
async fn each_cadence_posts_on_its_own_mornings() {
    let fx = fixture(RecordingPost::posting(true)).await;
    let cadences = [
        CheckInCadence::Daily,
        CheckInCadence::ThreePerWeek,
        CheckInCadence::Weekly,
    ];
    let mut athletes = Vec::new();
    for cadence in cadences {
        let (user_id, tenant_id) = athlete(&fx, Some(cadence), None).await;
        trains_every_morning(&fx, user_id, tenant_id, 7).await;
        athletes.push((cadence, user_id));
    }

    let delivered = fx.run(at(0, 0, 0), at(7, 0, 0)).await;

    for (wake, _) in &delivered {
        let fired = wake.fire_at().unwrap();
        assert_eq!(fired.utc_time().hour(), 8, "08:00 local (UTC): {wake:?}");
        assert_eq!(fired.utc_time().minute(), 0, "on the hour: {wake:?}");
    }
    for (cadence, user_id) in athletes {
        let asked = asked_for(&fx, user_id);
        let expected = match cadence {
            CheckInCadence::Daily => 7,
            CheckInCadence::ThreePerWeek => 3,
            _ => 1,
        };
        assert_eq!(asked.len(), expected, "{cadence:?}: {asked:?}");
        assert!(
            asked
                .iter()
                .all(|asked| Some(asked.prompt.as_str()) == instruction(cadence)),
            "{cadence:?} answers its own instruction: {asked:?}"
        );
        assert!(
            asked
                .iter()
                .all(|asked| asked.surface == PostSurface::InApp),
            "no DM is linked, so the check-in lands in the app"
        );
        assert!(
            asked
                .iter()
                .all(|asked| asked.access == PostAccess::SuggestOnly),
            "a routine's turn is read-only"
        );
    }
}

/// A check-in is a morning note on the athlete's own clock: it fires at their
/// 08:00, and a slot whose window went by is skipped, never sent late.
#[tokio::test]
async fn a_check_in_is_due_only_in_the_athletes_morning() {
    let fx = fixture(RecordingPost::posting(true)).await;
    let (utc, _) = athlete(&fx, Some(CheckInCadence::Daily), None).await;
    let (toronto, _) = athlete(&fx, Some(CheckInCadence::Daily), Some("America/Toronto")).await;

    let delivered = fx.run(at(1, 0, 0), at(1, 23, 0)).await;
    let fired_at = |hour: u32| {
        delivered.iter().any(|(wake, outcome)| {
            wake.fire_at().unwrap() == at(1, hour, 0) && matches!(outcome, WakeOutcome::Posted(_))
        })
    };
    assert!(fired_at(8), "08:00 UTC is the UTC athlete's morning");
    assert!(fired_at(12), "12:00 UTC is 08:00 in Toronto (EDT)");
    assert_eq!(asked_for(&fx, utc).len(), 1);
    assert_eq!(asked_for(&fx, toronto).len(), 1);

    // A wake Cloud Tasks delivers after the window is held, not sent late.
    let wake = fx
        .wakes
        .pending()
        .into_iter()
        .find(|wake| wake.fire_at() == Some(at(2, 8, 0)))
        .expect("Wednesday's 08:00 is queued");
    let late = fx.engine.handle(wake, at(2, 11, 30)).await.unwrap();
    assert_eq!(
        late,
        WakeOutcome::Held(HoldReason::WindowPassed),
        "bug: a wake delivered past the window was not held"
    );
    assert_eq!(asked_for(&fx, utc).len(), 1, "past 11:00 nothing is sent");
}

/// The day is claimed before any model call: a wake delivered twice at once,
/// to two replicas, posts once, and a third delivery finds the routine moved
/// on; the next day the cadence posts on is owed again.
#[tokio::test]
async fn a_check_in_is_claimed_once_per_day_across_deliveries_and_replicas() {
    let fx = fixture(RecordingPost::posting(true)).await;
    let (user_id, tenant_id) = athlete(&fx, Some(CheckInCadence::Daily), None).await;
    trains_every_morning(&fx, user_id, tenant_id, 2).await;
    let replica = fx.replica();
    fx.engine.reconcile(at(0, 0, 0)).await.unwrap();
    // The hourly system jobs are due at 08:00 too; the routine's wake is the
    // one this test delivers.
    let monday = iter::from_fn(|| fx.wakes.take_due(at(0, 8, 0)))
        .find(|wake| matches!(wake, Wake::Routine { .. }))
        .expect("Monday's routine wake");

    let (first, second) = tokio::join!(
        fx.engine.handle(monday, at(0, 8, 0)),
        replica.handle(monday, at(0, 8, 0))
    );
    first.unwrap();
    second.unwrap();
    let again = fx.engine.handle(monday, at(0, 8, 45)).await.unwrap();
    assert_eq!(again, WakeOutcome::Stale, "the routine moved on");
    assert_eq!(
        asked_for(&fx, user_id).len(),
        1,
        "one check-in on Monday, however many deliveries and replicas"
    );

    fx.run_to(at(1, 9, 0)).await;
    assert_eq!(asked_for(&fx, user_id).len(), 2, "Tuesday's is owed again");
}

/// A check-in whose reply was withheld keeps its day's claim — the morning
/// costs one model call at most — while one nothing could be attempted for
/// (no instruction in the athlete's language) is tried again half an hour
/// later, inside the window.
#[tokio::test]
async fn a_withheld_check_in_keeps_its_claim_and_an_unattempted_one_retries() {
    let fx = fixture(RecordingPost::posting(false)).await;
    let (user_id, _) = athlete(&fx, Some(CheckInCadence::Daily), None).await;

    let monday = fx.run(at(0, 0, 0), at(0, 23, 0)).await;
    assert_eq!(monday.len(), 1, "{monday:?}");
    assert!(
        matches!(monday[0].1, WakeOutcome::Withheld(_)),
        "bug: a withheld reply is not reported withheld: {monday:?}"
    );
    assert_eq!(
        asked_for(&fx, user_id).len(),
        1,
        "a withheld reply is not retried the same morning"
    );

    // Tuesday: the catalogue carries no daily instruction.
    for locale in SUPPORTED_LOCALES {
        fx.resources.mcp.messaging_strings_registry.update(
            KEY_PLATFORM_POST_CHECK_IN_DAILY_PROMPT,
            locale,
            String::new(),
            String::new(),
        );
    }
    let tuesday = fx.run_to(at(1, 8, 0)).await;
    assert_eq!(
        tuesday.last().map(|(_, outcome)| *outcome),
        Some(WakeOutcome::Deferred(at(1, 8, 30))),
        "bug: an unattempted check-in is not retried half an hour later"
    );
    assert_eq!(asked_for(&fx, user_id).len(), 1, "nothing to ask with");
    for locale in SUPPORTED_LOCALES {
        fx.resources.mcp.messaging_strings_registry.update(
            KEY_PLATFORM_POST_CHECK_IN_DAILY_PROMPT,
            locale,
            instruction(CheckInCadence::Daily).unwrap().to_owned(),
            String::new(),
        );
    }
    fx.run_to(at(1, 9, 0)).await;
    assert_eq!(
        asked_for(&fx, user_id).len(),
        2,
        "the unattempted check-in released its claim, so the retry posts"
    );
}

/// A `WhatsApp` DM the athlete wrote from `last_inbound`, with its own
/// conversation. Returns the DM's conversation id.
pub(crate) async fn whatsapp_dm(
    fx: &Fixture,
    user_id: Uuid,
    tenant_id: TenantId,
    last_inbound: Timestamp,
) -> String {
    channel_dm(fx, user_id, tenant_id, WHATSAPP_DM, last_inbound).await
}

/// A direct message as its channel reports it: the athlete's id there, which
/// their channel link holds, and the chat id the ingress keys the DM's
/// session on.
#[derive(Debug, Clone, Copy)]
pub(crate) struct DmChat {
    channel: ChannelType,
    sender: &'static str,
    chat_id: Option<&'static str>,
}

/// A `WhatsApp` DM: the Cloud API gives the chat no id of its own.
const WHATSAPP_DM: DmChat = DmChat {
    channel: ChannelType::WhatsApp,
    sender: "+15550002",
    chat_id: None,
};

/// A `Messenger` DM: Meta names the chat after the sender's page-scoped id.
const MESSENGER_DM: DmChat = DmChat {
    channel: ChannelType::Messenger,
    sender: "7700112233445566",
    chat_id: Some("7700112233445566"),
};

/// A `Telegram` private chat, whose id is its user's own.
pub(crate) const TELEGRAM_DM: DmChat = DmChat {
    channel: ChannelType::Telegram,
    sender: "5550004",
    chat_id: Some("5550004"),
};

/// The DM `chat` the athlete wrote from at `last_inbound`, stored as the
/// ingress stores it: the session keyed on the chat id its channel reports
/// and recorded as a direct message. Returns the DM's conversation id.
pub(crate) async fn channel_dm(
    fx: &Fixture,
    user_id: Uuid,
    tenant_id: TenantId,
    chat: DmChat,
    last_inbound: Timestamp,
) -> String {
    let db = &fx.resources.agent.database;
    let repos = &fx.resources.common.repos;
    let user = user_id.to_string();
    let channel = chat.channel.to_string();
    let conversation = seed_conversation(db, &user, tenant_id).await;
    repos
        .chat
        .set_conversation_channel(&conversation, &user, tenant_id, &channel)
        .await
        .unwrap();
    let session = seed_session(
        db,
        &user,
        tenant_id,
        &channel,
        chat.sender,
        chat.chat_id,
        &conversation,
    )
    .await;
    repos
        .messaging
        .record_session_chat(tenant_id, &session, true)
        .await
        .unwrap();
    seed_channel_link(db, &user, tenant_id, &channel, chat.sender).await;
    backdate_session(db, &session, last_inbound).await;
    conversation
}

/// The check-in of an athlete who wrote on `chat` two hours before it is due
/// goes there — one turn, in the DM's thread, sent to the athlete's own id on
/// the channel — and none in the app.
async fn an_open_dm_gets_the_check_in_on(chat: DmChat) {
    let fx = fixture(RecordingPost::posting(true)).await;
    let (user_id, tenant_id) = athlete(&fx, Some(CheckInCadence::Weekly), None).await;
    let dm = channel_dm(&fx, user_id, tenant_id, chat, at(0, 6, 0)).await;

    fx.run(at(0, 0, 0), at(0, 9, 0)).await;

    let asked = asked_for(&fx, user_id);
    assert_eq!(asked.len(), 1, "one destination per check-in: {asked:?}");
    assert_eq!(
        asked[0].surface,
        PostSurface::Channel(chat.channel),
        "bug: the DM's session was never found, so the check-in landed in the app"
    );
    assert_eq!(asked[0].conversation_id, dm, "the DM's own thread");
    let recipients: Vec<String> = fx
        .channel
        .sent
        .lock()
        .unwrap()
        .iter()
        .map(|message| message.recipient_id.clone())
        .collect();
    assert!(
        !recipients.is_empty() && recipients.iter().all(|to| to == chat.sender),
        "the reply goes out to the athlete on the DM: {recipients:?}"
    );
}

/// carnet#1946: `Messenger` names a DM's chat after the sender, and the
/// ingress keys the DM's session on that id: the open DM still gets the
/// check-in.
#[tokio::test]
async fn an_open_messenger_dm_gets_the_check_in() {
    an_open_dm_gets_the_check_in_on(MESSENGER_DM).await;
}

/// carnet#1946: `Telegram` names a private chat after its user: the DM gets
/// the check-in.
#[tokio::test]
async fn an_open_telegram_dm_gets_the_check_in() {
    an_open_dm_gets_the_check_in_on(TELEGRAM_DM).await;
}

/// carnet#1946: a `Messenger` DM outside Meta's window is held — said so,
/// nothing sent on it — not skipped as though the athlete had no DM; the
/// check-in lands in the app.
#[tokio::test]
async fn a_closed_messenger_window_is_held_not_skipped() {
    let fx = fixture(RecordingPost::posting(true)).await;
    let (user_id, tenant_id) = athlete(&fx, Some(CheckInCadence::Weekly), None).await;
    let dm = channel_dm(
        &fx,
        user_id,
        tenant_id,
        MESSENGER_DM,
        at(0, 8, 0) - Elapsed::hours(30),
    )
    .await;
    let (events, _guard) = capture_notify();

    fx.run(at(0, 0, 0), at(0, 9, 0)).await;

    let held = named(&events, "messaging.proactive_held");
    assert_eq!(
        held.len(),
        1,
        "bug: the closed Messenger DM was skipped, never reported held"
    );
    assert_eq!(held[0].field("channel"), "messenger", "where it was held");
    assert_eq!(held[0].field("reason"), "window_closed", "why");
    let asked = asked_for(&fx, user_id);
    assert_eq!(
        asked.len(),
        1,
        "bug: a held DM's check-in is not posted exactly once elsewhere: {asked:?}"
    );
    assert_eq!(
        asked[0].surface,
        PostSurface::InApp,
        "bug: a check-in held from its DM did not land in the app"
    );
    assert_ne!(asked[0].conversation_id, dm, "never the held DM's thread");
    assert!(
        fx.channel.sent.lock().unwrap().is_empty(),
        "nothing goes out on a closed window"
    );
}

/// An athlete who chats on `WhatsApp` with the window open gets the check-in
/// there — one turn, in the DM's conversation, sent on the channel — and none
/// in the app.
#[tokio::test]
async fn an_open_whatsapp_dm_gets_the_check_in() {
    let fx = fixture(RecordingPost::posting(true)).await;
    let (user_id, tenant_id) = athlete(&fx, Some(CheckInCadence::Weekly), None).await;
    let dm = whatsapp_dm(&fx, user_id, tenant_id, at(0, 6, 0)).await;

    fx.run(at(0, 0, 0), at(0, 9, 0)).await;

    let asked = asked_for(&fx, user_id);
    assert_eq!(asked.len(), 1, "one destination per check-in: {asked:?}");
    assert_eq!(asked[0].conversation_id, dm);
    assert_eq!(
        asked[0].surface,
        PostSurface::Channel(ChannelType::WhatsApp)
    );
    assert!(
        !fx.channel.sent.lock().unwrap().is_empty(),
        "the reply goes out on the DM"
    );
}

/// carnet#1937, the control for the brief: a check-in is posted as a turn of
/// the athlete's thread, which their later turns replay; only the coach's
/// morning brief is kept as a notice.
#[tokio::test]
async fn a_check_in_is_posted_as_a_turn_later_turns_replay() {
    let fx = fixture(RecordingPost::posting(true)).await;
    let (user_id, _) = athlete(&fx, Some(CheckInCadence::Weekly), None).await;

    fx.run(at(0, 0, 0), at(0, 9, 0)).await;

    let asked = asked_for(&fx, user_id);
    assert_eq!(asked.len(), 1, "premise: one check-in, one turn: {asked:?}");
    assert_eq!(
        asked[0].stored_as,
        StoredAs::Turn,
        "bug: a check-in is kept as a notice its athlete's later turns never replay"
    );
}

/// Outside Meta's 24-hour window a `WhatsApp` DM is held: no turn runs for it
/// and nothing is sent on it; the check-in lands in the app instead.
#[tokio::test]
async fn a_closed_whatsapp_window_holds_the_dm_and_posts_in_the_app() {
    let fx = fixture(RecordingPost::posting(true)).await;
    let (user_id, tenant_id) = athlete(&fx, Some(CheckInCadence::Weekly), None).await;
    let dm = whatsapp_dm(&fx, user_id, tenant_id, at(0, 8, 0) - Elapsed::hours(30)).await;

    fx.run(at(0, 0, 0), at(0, 9, 0)).await;

    let asked = asked_for(&fx, user_id);
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert_eq!(asked[0].surface, PostSurface::InApp);
    assert_ne!(asked[0].conversation_id, dm, "never the held DM's thread");
    assert!(
        fx.channel.sent.lock().unwrap().is_empty(),
        "nothing goes out on a closed window"
    );
}

/// carnet#1947: the DM the athlete last wrote from has closed its window,
/// and an older one is open: the check-in goes to the open one, not to the
/// app.
#[tokio::test]
async fn a_closed_dm_gives_way_to_another_open_one() {
    let fx = fixture(RecordingPost::posting(true)).await;
    let (user_id, tenant_id) = athlete(&fx, Some(CheckInCadence::Weekly), None).await;
    whatsapp_dm(&fx, user_id, tenant_id, at(0, 8, 0) - Elapsed::hours(25)).await;
    let telegram = channel_dm(
        &fx,
        user_id,
        tenant_id,
        TELEGRAM_DM,
        at(0, 8, 0) - Elapsed::hours(40),
    )
    .await;

    fx.run(at(0, 0, 0), at(0, 9, 0)).await;

    let asked = asked_for(&fx, user_id);
    assert_eq!(asked.len(), 1, "one destination per check-in: {asked:?}");
    assert_eq!(
        asked[0].surface,
        PostSurface::Channel(ChannelType::Telegram),
        "bug: an open DM was passed over because the newest one had closed"
    );
    assert_eq!(asked[0].conversation_id, telegram, "the open DM's thread");
    let recipients: Vec<String> = fx
        .channel
        .sent
        .lock()
        .unwrap()
        .iter()
        .map(|message| message.recipient_id.clone())
        .collect();
    assert!(
        !recipients.is_empty() && recipients.iter().all(|to| to == TELEGRAM_DM.sender),
        "the reply goes out on Telegram only, never on the closed WhatsApp DM: {recipients:?}"
    );
}

/// carnet#1947: with every window closed the check-in lands in the app, and
/// each closed DM is reported held.
#[tokio::test]
async fn every_closed_window_is_held_and_the_check_in_lands_in_the_app() {
    let fx = fixture(RecordingPost::posting(true)).await;
    let (user_id, tenant_id) = athlete(&fx, Some(CheckInCadence::Weekly), None).await;
    let closed = at(0, 8, 0) - Elapsed::hours(30);
    whatsapp_dm(&fx, user_id, tenant_id, closed).await;
    channel_dm(&fx, user_id, tenant_id, MESSENGER_DM, closed).await;
    let (events, _guard) = capture_notify();

    fx.run(at(0, 0, 0), at(0, 9, 0)).await;

    let mut held: Vec<String> = named(&events, "messaging.proactive_held")
        .iter()
        .map(|event| event.field("channel").to_owned())
        .collect();
    held.sort();
    assert_eq!(
        held,
        ["messenger", "whatsapp"],
        "bug: a closed DM was not reported held"
    );
    let asked = asked_for(&fx, user_id);
    assert_eq!(
        asked.len(),
        1,
        "bug: one check-in, one destination: {asked:?}"
    );
    assert_eq!(
        asked[0].surface,
        PostSurface::InApp,
        "bug: with every window closed the check-in must land in the app"
    );
    assert!(
        fx.channel.sent.lock().unwrap().is_empty(),
        "nothing goes out on a closed window"
    );
}

/// carnet#1860, through carnet#1947's one rule: an athlete whose door for
/// their own room is the app gets the check-in there, though a DM is open.
#[tokio::test]
async fn the_app_door_keeps_the_check_in_off_an_open_dm() {
    let fx = fixture(RecordingPost::posting(true)).await;
    let (user_id, tenant_id) = athlete(&fx, Some(CheckInCadence::Weekly), None).await;
    let dm = channel_dm(&fx, user_id, tenant_id, TELEGRAM_DM, at(0, 6, 0)).await;
    choose_the_app_door(&fx, user_id, tenant_id).await;

    fx.run(at(0, 0, 0), at(0, 9, 0)).await;

    let asked = asked_for(&fx, user_id);
    assert_eq!(
        asked.len(),
        1,
        "bug: one check-in, one destination: {asked:?}"
    );
    assert_eq!(
        asked[0].surface,
        PostSurface::InApp,
        "bug: the app door let the check-in onto the chat"
    );
    assert_ne!(asked[0].conversation_id, dm, "never the DM's thread");
    assert!(
        fx.channel.sent.lock().unwrap().is_empty(),
        "nothing goes out on the chat"
    );
}

/// Choose the app as `user_id`'s door for their own room.
pub(crate) async fn choose_the_app_door(fx: &Fixture, user_id: Uuid, tenant_id: TenantId) {
    fx.resources
        .common
        .repos
        .notification_doors
        .set_door(
            tenant_id,
            user_id,
            NotificationRoom::Personal,
            NotificationDoor::App,
            at(0, 0, 0),
        )
        .await
        .unwrap();
}

#[cfg(feature = "client-notifications")]
mod pointer {
    //! carnet#1947: a check-in that lands in the app tells the athlete, as
    //! every routine's post there does: as the day's check-in, in generic
    //! words, never the post's first line, which reads their sleep and
    //! recovery (carnet#1857).

    use std::time::Duration;

    use pierre_notifications::models::Notification;
    use pierre_notifications::TenantId as NoticeTenantId;
    use tokio::time;

    use super::*;

    /// The notification type the day's check-in raises: a persisted value,
    /// stored on every notification row.
    const CHECK_IN: &str = "check_in";

    /// The check-in notifications `user_id` has, once the dispatch spawned
    /// for one has had time to store it.
    async fn check_ins(fx: &Fixture, user_id: Uuid, tenant_id: TenantId) -> Vec<Notification> {
        let service = fx
            .resources
            .common
            .notification_service
            .as_ref()
            .expect("bug: the test server booted without its notification service");
        let mut stored = Vec::new();
        for _ in 0..40 {
            let (rows, _, _) = service
                .list_notifications(
                    user_id,
                    NoticeTenantId(tenant_id.as_uuid()),
                    10,
                    0,
                    None,
                    false,
                )
                .await
                .unwrap();
            stored = rows
                .into_iter()
                .filter(|row| row.notification_type == CHECK_IN)
                .collect();
            if !stored.is_empty() {
                break;
            }
            time::sleep(Duration::from_millis(50)).await;
        }
        stored
    }

    #[tokio::test]
    async fn a_check_in_that_lands_in_the_app_pushes() {
        let fx = fixture(RecordingPost::posting(true)).await;
        let (user_id, tenant_id) = athlete(&fx, Some(CheckInCadence::Weekly), None).await;

        fx.run(at(0, 0, 0), at(0, 9, 0)).await;

        let asked = asked_for(&fx, user_id);
        assert_eq!(asked.len(), 1, "premise: one check-in: {asked:?}");
        assert_eq!(asked[0].surface, PostSurface::InApp, "premise: no DM");
        let told = check_ins(&fx, user_id, tenant_id).await;
        assert_eq!(
            told.len(),
            1,
            "bug: a check-in landed in the app and nobody was told"
        );
        let data = told[0].data.as_ref().expect("the row names its route");
        let params = data.get("params").and_then(serde_json::Value::as_object);
        assert!(
            params.is_none_or(serde_json::Map::is_empty),
            "bug: the check-in's notification quotes the post: {data}"
        );
    }
}

#[cfg(feature = "client-notifications")]
mod quiet_hours {
    //! The athlete's quiet hours for coach notifications hold a check-in the
    //! way they hold a push.

    use pierre_notifications::models::UpsertNotificationPreferenceParams;
    use pierre_notifications::TenantId as CommTenantId;

    use super::*;

    #[tokio::test]
    async fn quiet_hours_hold_the_check_in_until_they_end() {
        let fx = fixture(RecordingPost::posting(true)).await;
        let (user_id, tenant_id) = athlete(&fx, Some(CheckInCadence::Daily), None).await;
        fx.resources
            .common
            .notification_service
            .as_ref()
            .expect("the test server wires notifications")
            .upsert_notification_preference(&UpsertNotificationPreferenceParams {
                user_id,
                tenant_id: CommTenantId(tenant_id.as_uuid()),
                category: "coach".to_owned(),
                enabled: true,
                sub_preferences: None,
                quiet_hours_start: Some("22:00".to_owned()),
                quiet_hours_end: Some("09:00".to_owned()),
                timezone: Some("UTC".to_owned()),
                max_per_day: None,
            })
            .await
            .unwrap();

        let held = fx.run(at(0, 0, 0), at(0, 8, 45)).await;
        assert_eq!(
            held.iter().map(|(_, outcome)| *outcome).collect::<Vec<_>>(),
            vec![
                WakeOutcome::Deferred(at(0, 8, 30)),
                WakeOutcome::Deferred(at(0, 9, 0)),
            ],
            "08:00 and 08:30 are inside 22:00-09:00"
        );
        assert!(
            asked_for(&fx, user_id).is_empty(),
            "bug: a check-in posted inside the athlete's quiet hours"
        );

        fx.run_to(at(0, 9, 15)).await;
        assert_eq!(
            asked_for(&fx, user_id).len(),
            1,
            "the quiet hours ended inside the morning window"
        );
    }
}

/// An athlete who already answered the day's check-in with a tap (carnet#1855)
/// is not asked again that morning: the answer already had its proposal. The
/// next day they are asked as usual.
#[tokio::test]
async fn an_athlete_who_answered_today_is_not_checked_in_on_again() {
    let fx = fixture(RecordingPost::posting(true)).await;
    let (user_id, tenant_id) = athlete(&fx, Some(CheckInCadence::Daily), None).await;
    let answer = CheckInAnswer::try_new(CheckInAnswerKind::PlanOk, None).unwrap();
    fx.resources
        .common
        .repos
        .check_in_answers
        .insert_answer(&NewCheckInAnswer {
            tenant_id,
            user_id,
            date: CivilDate::from_ymd(2026, 10, 12).unwrap(),
            answer: &answer,
            at: at(0, 6, 30),
        })
        .await
        .unwrap()
        .expect("Monday's answer");

    let delivered = fx.run(at(0, 0, 0), at(1, 12, 0)).await;

    assert_eq!(delivered.len(), 2, "{delivered:?}");
    assert_eq!(
        delivered[0].1,
        WakeOutcome::Skipped,
        "bug: Monday was answered and the check-in still asked"
    );
    assert!(
        matches!(delivered[1].1, WakeOutcome::Posted(_)),
        "{delivered:?}"
    );
    assert_eq!(
        asked_for(&fx, user_id).len(),
        1,
        "Tuesday is asked as usual"
    );
}

/// A coach who turned their own training off (carnet#2150) is not checked in
/// on: the check-in reads a training they said they have none of. Their
/// cadence is kept, so turning it back on resumes the check-in next morning.
#[tokio::test]
async fn a_coach_who_does_not_train_is_not_checked_in_on_until_they_do() {
    let fx = fixture(RecordingPost::posting(true)).await;
    let (user_id, _) = athlete(&fx, Some(CheckInCadence::Daily), None).await;
    let repos = &fx.resources.common.repos;
    repos.users.set_coaches_others(user_id, true).await.unwrap();
    assert_eq!(
        trains_setting::set_trains(repos, user_id, None, false)
            .await
            .unwrap(),
        Some(false),
        "test setup bug: the coach still trains"
    );

    let monday = fx.run(at(0, 0, 0), at(0, 12, 0)).await;
    assert_eq!(
        monday.len(),
        1,
        "bug: Monday's slot did not run once: {monday:?}"
    );
    assert_eq!(
        monday[0].1,
        WakeOutcome::Skipped,
        "bug: a coach who does not train was checked in on"
    );
    assert!(
        asked_for(&fx, user_id).is_empty(),
        "bug: a check-in was asked of a coach who does not train"
    );

    assert_eq!(
        trains_setting::set_trains(repos, user_id, None, true)
            .await
            .unwrap(),
        Some(true),
        "test setup bug: the coach does not train again"
    );
    let tuesday = fx.run_to(at(1, 12, 0)).await;
    assert_eq!(
        tuesday.len(),
        1,
        "bug: Tuesday's slot did not run once: {tuesday:?}"
    );
    assert!(
        matches!(tuesday[0].1, WakeOutcome::Posted(_)),
        "bug: the cadence did not resume once they train: {tuesday:?}"
    );
    assert_eq!(
        asked_for(&fx, user_id).len(),
        1,
        "bug: training again did not bring the check-in back"
    );
}

/// The athlete picks the hour their check-in goes out (carnet#1855): the
/// routine fires at it, on their own clock.
#[tokio::test]
async fn a_check_in_goes_out_at_the_hour_the_athlete_chose() {
    let fx = fixture(RecordingPost::posting(true)).await;
    let (user_id, tenant_id) = athlete(&fx, Some(CheckInCadence::Daily), None).await;
    assert!(
        fx.resources
            .common
            .repos
            .check_in_preferences
            .set_check_in_hour(tenant_id, user_id, 6, Timestamp::now())
            .await
            .unwrap(),
        "bug: fx .resources .common .repos .check_in_preferences .set_c... does not hold"
    );

    let delivered = fx.run(at(0, 0, 0), at(0, 12, 0)).await;

    assert_eq!(delivered.len(), 1, "{delivered:?}");
    assert_eq!(
        delivered[0].0.fire_at(),
        Some(at(0, 6, 0)),
        "06:00, as chosen"
    );
    assert!(
        matches!(delivered[0].1, WakeOutcome::Posted(_)),
        "{delivered:?}"
    );
    assert_eq!(
        asked_for(&fx, user_id).len(),
        1,
        "bug: asked_for(&fx, user_id).len() read back wrong"
    );
}
