// ABOUTME: A coach is told once a period that their monthly reply pool is nearly spent, in their own thread (carnet#1062)
// ABOUTME: Calls the routine engine as the chat pipeline does and reads the coach's thread and the notify event back

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The pipeline raises the warning after every counted reply past the share,
//! so saying it once is this side's job. The words are registered here, so a
//! test reads the message whatever the pinned catalogue says.

#![cfg(all(feature = "client-chat", feature = "client-messaging"))]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_chat_pipeline::{NearlySpentPool, PoolAlert};
use pierre_contremaitre::messaging_strings::{
    KEY_REPLY_POOL_WARNING, KEY_REPLY_POOL_WARNING_EXTRAS,
};
use pierre_core::models::{Subscription, SubscriptionStatus, UserTier, SUPPORTED_LOCALES};
use pierre_core::transport::TransportPolicy;
use pierre_database::repositories::{
    ExtrasCarrier, ExtrasOffer, ExtrasSettings, ExtrasState, ReplyCount, ReplyMetering,
};
use pierre_services::personal_thread::find_personal_thread;
use uuid::Uuid;

use crate::check_in_post_test::{fixture, Fixture};
use crate::helpers::coach_roster_fixtures::{person, Person};
use crate::helpers::notify_capture::{capture_notify, named};
use crate::recording_post::RecordingPost;
use crate::reply_allowance_test::{store, Person as Asker};

/// The warning as these tests register it.
const WORDS: &str = "{0} of {1} replies used, until {2}.";
/// The event the warning raises.
const EVENT: &str = "reply_pool.nearing_limit";

/// Register `words` for the warning in every language.
fn word(fx: &Fixture, words: &str) {
    for locale in SUPPORTED_LOCALES {
        fx.resources.mcp.messaging_strings_registry.update(
            KEY_REPLY_POOL_WARNING,
            locale,
            words.to_owned(),
            String::new(),
        );
    }
}

/// The warning with extra replies billed past the pool, as these tests
/// register it.
const EXTRAS_WORDS: &str = "{0} of {1} replies used, until {2}; the next ones are billed ({3}).";

/// Register [`EXTRAS_WORDS`] for the billed warning in every language.
fn word_extras(fx: &Fixture) {
    for locale in SUPPORTED_LOCALES {
        fx.resources.mcp.messaging_strings_registry.update(
            KEY_REPLY_POOL_WARNING_EXTRAS,
            locale,
            EXTRAS_WORDS.to_owned(),
            String::new(),
        );
    }
}

/// An English-reading coach.
async fn coach(fx: &Fixture) -> Person {
    let who = person(
        &fx.resources,
        &format!("pool-{}@example.com", Uuid::new_v4()),
        "coach",
    )
    .await;
    fx.resources
        .common
        .repos
        .users
        .update_locale(who.id, "en")
        .await
        .unwrap();
    who
}

/// `who`'s pool with `used` of 640 gone, over the month starting at `start`.
fn pool(who: &Person, used: i64, start: &str, end: &str) -> NearlySpentPool {
    NearlySpentPool {
        coach: who.id,
        tier: UserTier::Professional,
        period_start: start.parse().unwrap(),
        resets_at: end.parse().unwrap(),
        used,
        limit: 640,
    }
}

/// What Dravr wrote into `who`'s app thread, oldest first.
async fn told(fx: &Fixture, who: &Person) -> Vec<String> {
    let repos = &fx.resources.common.repos;
    let user = who.id.to_string();
    let Some(thread) = find_personal_thread(repos, &user, who.tenant)
        .await
        .unwrap()
    else {
        return Vec::new();
    };
    repos
        .chat
        .get_recent_messages(
            &thread.id,
            &user,
            who.tenant,
            50,
            TransportPolicy::FirstPartyOnly,
        )
        .await
        .unwrap()
        .into_iter()
        .filter(|message| message.role == "assistant")
        .map(|message| message.content)
        .collect()
}

#[tokio::test]
async fn a_coach_is_told_once_a_period_and_the_event_goes_with_it() {
    let fx = fixture(RecordingPost::posting(true)).await;
    word(&fx, WORDS);
    let lea = coach(&fx).await;
    let (january, february, march) = (
        "2027-01-10T00:00:00Z",
        "2027-02-10T00:00:00Z",
        "2027-03-10T00:00:00Z",
    );

    let (events, _guard) = capture_notify();
    for used in [512, 513, 600] {
        fx.engine
            .nearly_spent(pool(&lea, used, january, february))
            .await;
    }
    assert_eq!(
        told(&fx, &lea).await,
        // The pool turns at midnight UTC on 10 February, which is still the
        // evening of the 9th in Montreal, where a coach with no zone of their
        // own is written to.
        ["512 of 640 replies used, until February 9, 2027."],
        "bug: the coach is told again at every reply past the share, or never"
    );
    let raised = named(&events, EVENT);
    assert_eq!(raised.len(), 1, "told once, raised once: {raised:?}");
    for (field, value) in [
        ("user_id", lea.id.to_string()),
        ("tenant_id", lea.tenant.to_string()),
        ("current", "512".to_owned()),
        ("limit", "640".to_owned()),
        ("tier", "professional".to_owned()),
        ("period_start", january.to_owned()),
    ] {
        assert_eq!(raised[0].field(field), value, "{field}");
    }

    fx.engine
        .nearly_spent(pool(&lea, 520, february, march))
        .await;
    assert_eq!(
        told(&fx, &lea).await.len(),
        2,
        "bug: the next period's warning was not said"
    );
}

#[tokio::test]
async fn a_warning_with_no_words_is_said_once_the_catalogue_has_them() {
    let fx = fixture(RecordingPost::posting(true)).await;
    word(&fx, "");
    let noa = coach(&fx).await;
    let warning = || pool(&noa, 512, "2027-01-10T00:00:00Z", "2027-02-10T00:00:00Z");

    let (events, _guard) = capture_notify();
    fx.engine.nearly_spent(warning()).await;
    assert_eq!(told(&fx, &noa).await, Vec::<String>::new(), "no words");
    assert!(
        named(&events, EVENT).is_empty(),
        "bug: the event says the coach was told"
    );

    word(&fx, WORDS);
    fx.engine.nearly_spent(warning()).await;
    assert_eq!(
        told(&fx, &noa).await.len(),
        1,
        "bug: a warning that could not be said kept its claim"
    );
}

/// `who`'s coach seat in `status`, its period running around now, with its
/// extra replies live on it and no cap.
async fn seat_with_extras(fx: &Fixture, who: &Person, status: SubscriptionStatus) {
    let repos = &fx.resources.common.repos;
    let now = Timestamp::now();
    let seat = format!("sub_seat_{}", who.id.simple());
    repos
        .subscriptions
        .upsert_subscription(&Subscription {
            id: Uuid::new_v4(),
            tenant_id: who.tenant,
            user_id: who.id,
            provider: "dummy".to_owned(),
            provider_customer_id: format!("cus_{}", who.id.simple()),
            provider_subscription_id: Some(seat.clone()),
            status,
            plan_tier: UserTier::Professional,
            current_period_start: Some(now - Elapsed::days(3)),
            current_period_end: Some(now + Elapsed::days(27)),
            cancel_at_period_end: false,
            canceled_at: None,
            trial_end: None,
            metadata: None,
            created_at: now,
            updated_at: now,
            last_event_at: Some(now),
        })
        .await
        .unwrap()
        .expect("test setup: the seat is written");
    let mut row = ExtrasSettings::off(who.id, now);
    row.state = ExtrasState::Live;
    row.carrier = Some(ExtrasCarrier::Seat);
    row.provider = Some("dummy".to_owned());
    row.provider_customer_id = Some(format!("cus_{}", who.id.simple()));
    row.provider_subscription_id = Some(seat);
    row.price_key = Some("reply_overage".to_owned());
    repos.reply_overage_settings.save(&row).await.unwrap();
}

#[tokio::test]
async fn a_coach_is_told_replies_past_the_pool_are_billed_only_while_they_are() {
    let fx = fixture(RecordingPost::posting(true)).await;
    word(&fx, WORDS);
    word_extras(&fx);

    for (status, billed) in [
        (SubscriptionStatus::PastDue, false),
        (SubscriptionStatus::Active, true),
    ] {
        let lea = coach(&fx).await;
        seat_with_extras(&fx, &lea, status).await;
        fx.engine
            .nearly_spent(pool(
                &lea,
                512,
                "2027-01-10T00:00:00Z",
                "2027-02-10T00:00:00Z",
            ))
            .await;
        let words = told(&fx, &lea).await;
        assert_eq!(
            words.len(),
            1,
            "test setup: the coach is told once: {words:?}"
        );
        assert_eq!(
            words[0].contains("billed"),
            billed,
            "bug: a seat in {status:?} is told the replies past its pool are billed: {}",
            words[0]
        );
    }
}

/// Sell `who` one extra reply on their seat, past an allowance of none.
async fn sell_on_seat(fx: &Fixture, who: &Person) {
    let repos = &fx.resources.common.repos;
    let turn_id = Uuid::new_v4();
    let count = ReplyCount {
        turn_id,
        asker: who.id,
        payer: who.id,
        tier: UserTier::Professional,
        period_start: Timestamp::now() - Elapsed::days(3),
        metering: ReplyMetering::UpTo(0),
        extras: Some(ExtrasOffer {
            price_key: "reply_overage".to_owned(),
            carrier: ExtrasCarrier::Seat,
            send_by: None,
        }),
    };
    let asker = Asker {
        id: who.id,
        tenant: who.tenant,
    };
    store(repos, &asker, &count).await;
    assert!(
        repos
            .reply_ledger
            .extra_reply_due_at(turn_id)
            .await
            .unwrap()
            .is_some(),
        "test setup: the reply past the pool is sold as an extra reply"
    );
}

#[tokio::test]
async fn a_seat_whose_cap_is_spent_is_told_replies_are_refused_not_billed() {
    let fx = fixture(RecordingPost::posting(true)).await;
    word(&fx, WORDS);
    word_extras(&fx);

    for (spent, billed) in [(false, true), (true, false)] {
        let lea = coach(&fx).await;
        seat_with_extras(&fx, &lea, SubscriptionStatus::Active).await;
        let repos = &fx.resources.common.repos;
        let mut capped = repos
            .reply_overage_settings
            .get(lea.id)
            .await
            .unwrap()
            .expect("test setup: the seat's extras row exists");
        capped.monthly_cap_units = Some(1);
        repos.reply_overage_settings.save(&capped).await.unwrap();
        if spent {
            sell_on_seat(&fx, &lea).await;
        }

        fx.engine
            .nearly_spent(pool(
                &lea,
                512,
                "2027-01-10T00:00:00Z",
                "2027-02-10T00:00:00Z",
            ))
            .await;
        // The sold reply's own answer may share the thread: only the
        // warning is read.
        let words: Vec<String> = told(&fx, &lea)
            .await
            .into_iter()
            .filter(|said| said.contains("replies used"))
            .collect();
        assert_eq!(
            words.len(),
            1,
            "test setup: the coach is told once: {words:?}"
        );
        let cap = if spent { "spent" } else { "not spent" };
        assert_eq!(
            words[0].contains("billed"),
            billed,
            "bug: a seat whose cap is {cap} is told wrongly whether the replies past its pool are billed: {}",
            words[0]
        );
    }
}
