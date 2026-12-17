// ABOUTME: A coach is told once a period that their monthly reply pool is nearly spent, in their own thread (carnet#1062)
// ABOUTME: Calls the routine engine as the chat pipeline does and reads the coach's thread and the notify event back

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The pipeline raises the warning after every counted reply past the share,
//! so saying it once is this side's job. The words are registered here, so a
//! test reads the message whatever the pinned catalogue says.

#![cfg(all(feature = "client-chat", feature = "client-messaging"))]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use pierre_chat_pipeline::{NearlySpentPool, PoolAlert};
use pierre_contremaitre::messaging_strings::KEY_REPLY_POOL_WARNING;
use pierre_core::models::{UserTier, SUPPORTED_LOCALES};
use pierre_core::transport::TransportPolicy;
use pierre_services::personal_thread::find_personal_thread;
use uuid::Uuid;

use crate::check_in_post_test::{fixture, Fixture};
use crate::helpers::coach_roster_fixtures::{person, Person};
use crate::helpers::notify_capture::{capture_notify, named};
use crate::recording_post::RecordingPost;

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
