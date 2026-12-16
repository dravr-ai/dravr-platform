// ABOUTME: The alpha cohort's daily reminders: access ending in 14 days, and the founding offer ending with the launch window
// ABOUTME: Drives SystemJob::CohortReminder through the routine engine at chosen instants and reads each member's app thread

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! carnet#2026, slice S7: an alpha member is told in their agent thread 14
//! days before their access ends, once per end date, and told again when an
//! admin moves the date; every alpha member, an ended membership included,
//! is told 14 days before the billing launch window ends.
//!
//! The words are registered here, so a test reads which message landed
//! whatever the pinned catalogue says. Nobody here has a linked DM, so every
//! message lands in the member's app thread.
#![cfg(feature = "client-messaging")]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use dravr_tronc::dates::{CivilDate, Timestamp};
use pierre_config::admin_types::ConfigScope;
use pierre_config::cohorts::{BILLING_WINDOW_END_KEY, FOUNDING_PERCENT_OFF_KEY};
use pierre_contremaitre::messaging_strings::{
    KEY_PLATFORM_POST_COHORT_ENDING, KEY_PLATFORM_POST_COHORT_ENDING_WITHOUT_OFFER,
    KEY_PLATFORM_POST_COHORT_WINDOW_ENDING,
};
use pierre_core::models::{
    until_from_date, PostPurpose, Subscription, SubscriptionStatus, UserCohort, UserCohortGrant,
    UserTier, SUPPORTED_LOCALES,
};
use pierre_core::transport::TransportPolicy;
use pierre_mcp_server::services::routine_engine::WakeOutcome;
use pierre_mcp_server::services::routine_waker::{SystemJob, Wake};
use pierre_services::personal_thread::find_personal_thread;
use serde_json::json;
use uuid::Uuid;

use crate::check_in_post_test::{fixture, Fixture};
use crate::helpers::billing_switch::configure_billing;
use crate::helpers::coach_roster_fixtures::{person, Person};
use crate::recording_post::RecordingPost;

/// The access-ending words, as these tests register them.
const ENDING_WORDS: &str = "Your alpha access ends on {0}.";

/// The access-ending words for a member owed no offer.
const ENDING_WORDS_NO_OFFER: &str = "Your alpha access ends on {0}, with no offer.";

/// The window-ending words, as these tests register them.
const WINDOW_WORDS: &str = "The founding offer ends on {0}.";

/// An engine whose catalogue carries both reminders in every language.
async fn reminders() -> Fixture {
    let fx = fixture(RecordingPost::posting(true)).await;
    for locale in SUPPORTED_LOCALES {
        for (key, words) in [
            (KEY_PLATFORM_POST_COHORT_ENDING, ENDING_WORDS),
            (
                KEY_PLATFORM_POST_COHORT_ENDING_WITHOUT_OFFER,
                ENDING_WORDS_NO_OFFER,
            ),
            (KEY_PLATFORM_POST_COHORT_WINDOW_ENDING, WINDOW_WORDS),
        ] {
            fx.resources.mcp.messaging_strings_registry.update(
                key,
                locale,
                words.to_owned(),
                String::new(),
            );
        }
    }
    fx
}

/// An English-reading account.
async fn member(fx: &Fixture, name: &str) -> Person {
    let who = person(
        &fx.resources,
        &format!("{name}-{}@cohort.test", Uuid::new_v4()),
        name,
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

/// The instant a membership whose last day is `year-month-day` ends.
fn end_of(year: i32, month: u32, day: u32) -> Timestamp {
    until_from_date(CivilDate::from_ymd(year, month, day).unwrap()).unwrap()
}

/// `text` as an instant.
fn at(text: &str) -> Timestamp {
    Timestamp::parse_from_rfc3339(text).unwrap()
}

/// Put `who` in `cohort` until `until_at`, or move the end of the membership
/// they hold.
async fn grant(fx: &Fixture, who: &Person, cohort: UserCohort, until_at: Option<Timestamp>) {
    fx.resources
        .common
        .repos
        .user_cohorts
        .upsert(&UserCohortGrant {
            user_id: who.id,
            cohort,
            granted_at: at("2026-12-01T12:00:00Z"),
            until_at,
            granted_by: None,
            note: Some("carnet#2026 reminder test".to_owned()),
        })
        .await
        .unwrap();
}

/// Run the day's reminders at `now`, as the wake delivers them.
async fn run_at(fx: &Fixture, now: Timestamp) {
    let outcome = Box::pin(
        fx.engine
            .handle(Wake::system(SystemJob::CohortReminder, now), now),
    )
    .await
    .unwrap();
    assert_eq!(outcome, WakeOutcome::Ran, "the reminder job did not run");
}

/// The words of every message Dravr wrote into `who`'s app thread, oldest
/// first.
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
async fn a_near_end_is_told_once_and_again_when_an_admin_moves_it() {
    let fx = reminders().await;
    let ines = member(&fx, "ines").await;
    grant(&fx, &ines, UserCohort::Alpha, Some(end_of(2027, 1, 31))).await;

    // Eleven days before the end: inside the 14-day lead.
    run_at(&fx, at("2027-01-20T16:00:00Z")).await;
    assert_eq!(
        told(&fx, &ines).await,
        ["Your alpha access ends on January 31, 2027."],
        "the member is told once, with the last day written out"
    );

    // The next day's run finds the claim kept and says nothing.
    run_at(&fx, at("2027-01-21T16:00:00Z")).await;
    assert_eq!(
        told(&fx, &ines).await.len(),
        1,
        "bug: a member was told twice about the same end date"
    );

    // An admin moves the end: the new date owes a new reminder.
    grant(&fx, &ines, UserCohort::Alpha, Some(end_of(2027, 2, 3))).await;
    run_at(&fx, at("2027-01-22T16:00:00Z")).await;
    assert_eq!(
        told(&fx, &ines).await,
        [
            "Your alpha access ends on January 31, 2027.",
            "Your alpha access ends on February 3, 2027.",
        ],
        "bug: a re-dated membership was not reminded of its new end"
    );
    assert!(
        fx.resources
            .common
            .repos
            .platform_post_claims
            .platform_post_posted_at(ines.tenant, ines.id, PostPurpose::Announcement.as_str())
            .await
            .unwrap()
            .is_some(),
        "bug: the reminder's claim was not kept under the announcement purpose"
    );
}

#[tokio::test]
async fn only_an_alpha_end_inside_the_lead_is_told() {
    let fx = reminders().await;
    let far = member(&fx, "far").await;
    grant(&fx, &far, UserCohort::Alpha, Some(end_of(2027, 2, 28))).await;
    let ended = member(&fx, "ended").await;
    grant(&fx, &ended, UserCohort::Alpha, Some(end_of(2027, 1, 10))).await;
    let open_ended = member(&fx, "open").await;
    grant(&fx, &open_ended, UserCohort::Alpha, None).await;
    let staff = member(&fx, "staff").await;
    grant(&fx, &staff, UserCohort::Staff, Some(end_of(2027, 1, 25))).await;
    let outsider = member(&fx, "outsider").await;

    run_at(&fx, at("2027-01-20T16:00:00Z")).await;

    for (who, why) in [
        (&far, "an end 39 days away"),
        (&ended, "an end already past"),
        (&open_ended, "a membership with no end"),
        (&staff, "a staff membership"),
        (&outsider, "an account in no cohort"),
    ] {
        assert_eq!(
            told(&fx, who).await,
            Vec::<String>::new(),
            "bug: {why} was reminded"
        );
    }
}

#[tokio::test]
async fn every_alpha_member_is_told_once_before_the_launch_window_ends() {
    let fx = reminders().await;
    // A January membership has ended by March: the founding offer still
    // applies to it at checkout, so it is still owed the reminder.
    let ended = member(&fx, "ended").await;
    grant(&fx, &ended, UserCohort::Alpha, Some(end_of(2027, 1, 31))).await;
    let outsider = member(&fx, "outsider").await;

    // Three weeks before the default end (2027-03-31): outside the lead.
    run_at(&fx, at("2027-03-10T16:00:00Z")).await;
    assert_eq!(
        told(&fx, &ended).await,
        Vec::<String>::new(),
        "bug: the window reminder went out three weeks early"
    );

    run_at(&fx, at("2027-03-20T16:00:00Z")).await;
    run_at(&fx, at("2027-03-21T16:00:00Z")).await;
    assert_eq!(
        told(&fx, &ended).await,
        ["The founding offer ends on March 31, 2027."],
        "an ended alpha membership is told once of the window's end"
    );
    assert_eq!(
        told(&fx, &outsider).await,
        Vec::<String>::new(),
        "bug: an account in no cohort was told of the founding offer"
    );

    // Once the window has ended nothing more is said.
    run_at(&fx, at("2027-04-02T16:00:00Z")).await;
    assert_eq!(told(&fx, &ended).await.len(), 1);
}

#[tokio::test]
async fn the_window_end_is_read_from_admin_configuration() {
    let fx = reminders().await;
    let member_a = member(&fx, "amelie").await;
    grant(&fx, &member_a, UserCohort::Alpha, Some(end_of(2027, 1, 31))).await;

    configure_billing(
        &fx.resources,
        ConfigScope::Global,
        BILLING_WINDOW_END_KEY,
        json!("2027-02-28"),
    )
    .await;

    run_at(&fx, at("2027-02-20T16:00:00Z")).await;
    assert_eq!(
        told(&fx, &member_a).await,
        ["The founding offer ends on February 28, 2027."],
        "bug: the window reminder did not follow billing_launch.window_end"
    );
}

#[tokio::test]
async fn a_member_whose_offer_an_admin_ended_is_never_promised_it() {
    let fx = reminders().await;
    let refused = member(&fx, "refused").await;
    grant(&fx, &refused, UserCohort::Alpha, Some(end_of(2027, 3, 25))).await;
    let offered = member(&fx, "offered").await;
    grant(&fx, &offered, UserCohort::Alpha, Some(end_of(2027, 3, 25))).await;
    let id = refused.id.to_string();
    configure_billing(
        &fx.resources,
        ConfigScope::User(&id),
        FOUNDING_PERCENT_OFF_KEY,
        json!(0),
    )
    .await;

    // Inside both leads: the membership ends 2027-03-25, the window 03-31.
    run_at(&fx, at("2027-03-20T16:00:00Z")).await;
    assert_eq!(
        told(&fx, &refused).await,
        ["Your alpha access ends on March 25, 2027, with no offer."],
        "bug: a member set to 0% was promised the founding offer"
    );
    assert_eq!(
        told(&fx, &offered).await,
        [
            "Your alpha access ends on March 25, 2027.",
            "The founding offer ends on March 31, 2027.",
        ],
        "one member's override ended the offer for another"
    );
}

#[tokio::test]
async fn an_access_that_outlives_the_offer_is_reminded_without_it() {
    let fx = reminders().await;
    let late = member(&fx, "late").await;
    grant(&fx, &late, UserCohort::Alpha, Some(end_of(2027, 5, 31))).await;
    run_at(&fx, at("2027-05-20T16:00:00Z")).await;
    assert_eq!(
        told(&fx, &late).await,
        ["Your alpha access ends on May 31, 2027, with no offer."],
        "bug: a member was promised an offer the launch window had ended"
    );
}

#[tokio::test]
async fn a_member_who_already_subscribed_is_told_neither_reminder() {
    let fx = reminders().await;
    let paying = member(&fx, "paying").await;
    grant(&fx, &paying, UserCohort::Alpha, Some(end_of(2027, 3, 25))).await;
    let now = at("2027-03-20T16:00:00Z");
    fx.resources
        .common
        .repos
        .subscriptions
        .upsert_subscription(&Subscription {
            id: Uuid::new_v4(),
            tenant_id: paying.tenant,
            user_id: paying.id,
            provider: "dummy".to_owned(),
            provider_customer_id: format!("cus_{}", Uuid::new_v4().simple()),
            provider_subscription_id: Some(format!("sub_{}", Uuid::new_v4().simple())),
            status: SubscriptionStatus::Active,
            plan_tier: UserTier::Professional,
            current_period_start: None,
            current_period_end: None,
            cancel_at_period_end: false,
            canceled_at: None,
            trial_end: None,
            metadata: None,
            created_at: now,
            updated_at: now,
            last_event_at: None,
        })
        .await
        .unwrap();
    let unpaid = member(&fx, "unpaid").await;
    grant(&fx, &unpaid, UserCohort::Alpha, Some(end_of(2027, 3, 25))).await;

    // Inside both leads: the membership ends 2027-03-25, the window 03-31.
    run_at(&fx, now).await;

    assert_eq!(
        told(&fx, &paying).await,
        Vec::<String>::new(),
        "bug: a member who already pays was told their access ends"
    );
    assert_eq!(
        told(&fx, &unpaid).await.len(),
        2,
        "a member who has not subscribed is told both reminders"
    );
}
