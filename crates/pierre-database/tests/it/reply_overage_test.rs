// ABOUTME: Covers extra replies on the ledger against whichever backend DATABASE_URL names (carnet#1062)
// ABOUTME: Pins the sale under the payer's lock, the cap, the claim and its fenced settles, the voids and the deletion blocker

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! An extra reply is money taken from a payer, so every rule here errs in
//! their favour: a reply is sold only while every part of the sale still
//! holds, never past the cap, and reported to the billing provider at most
//! once inside its duplicate window.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_core::models::{
    Subscription, SubscriptionStatus, UserCohort, UserCohortGrant, UserReferenceKind, UserTier,
};
use pierre_database::repositories::reply_overage_sale::WINDOW_MARGIN;
use pierre_database::repositories::{
    CountedReply, ExtrasCarrier, ExtrasOffer, ExtrasSettings, ExtrasState, FailedOutcome,
    ReplyCount, ReplyKind, ReplyMetering, ReplyVoid, SoldAs, VoidOutcome,
};
use pierre_database::RepositoryRegistry;
use pierre_test_support::db::{create_concurrent_test_db, create_test_db};
use uuid::Uuid;

use crate::reply_ledger_test::{athlete, january, store, Athlete};

/// The price a Plus payer's extra replies sell at.
const PLUS_EXTRA: &str = "reply_overage_plus";

/// How long a claim holds its row.
const LEASE: Elapsed = Elapsed::minutes(2);

/// How long after its first attempt a row may still be reported.
const DUPLICATE_WINDOW: Elapsed = Elapsed::hours(20);

/// A part of the sale a test breaks, named for the failure message.
type Refusal = (&'static str, fn(&mut ExtrasSettings));

/// A payer on an active Plus plan whose extra replies are live on their own
/// subscription, `cap` a period, its period running around now.
async fn plus_payer(repos: &RepositoryRegistry, cap: i64) -> Athlete {
    let payer = athlete(repos).await;
    let now = Timestamp::now();
    repos
        .subscriptions
        .upsert_subscription(&plan(&payer, SubscriptionStatus::Active))
        .await
        .unwrap()
        .expect("a new plan row is written");
    repos
        .reply_overage_settings
        .save(&ExtrasSettings {
            enabled: true,
            monthly_cap_units: Some(cap),
            state: ExtrasState::Live,
            carrier: Some(ExtrasCarrier::Extras),
            provider: Some("stripe".to_owned()),
            provider_customer_id: Some(format!("cus_{}", payer.id.simple())),
            provider_subscription_id: Some(format!("sub_extras_{}", payer.id.simple())),
            subscription_status: Some("active".to_owned()),
            price_key: Some(PLUS_EXTRA.to_owned()),
            period_start: Some(now - Elapsed::days(1)),
            period_end: Some(now + Elapsed::days(20)),
            ..ExtrasSettings::off(payer.id, now)
        })
        .await
        .unwrap();
    payer
}

/// `payer`'s Plus plan in `status`, its period running around now.
fn plan(payer: &Athlete, status: SubscriptionStatus) -> Subscription {
    let now = Timestamp::now();
    Subscription {
        id: Uuid::new_v4(),
        tenant_id: payer.tenant,
        user_id: payer.id,
        provider: "stripe".to_owned(),
        provider_customer_id: format!("cus_{}", payer.id.simple()),
        provider_subscription_id: Some(format!("sub_plan_{}", payer.id.simple())),
        status,
        plan_tier: UserTier::AthletePlus,
        current_period_start: Some(now - Elapsed::days(3)),
        current_period_end: Some(now + Elapsed::days(27)),
        cancel_at_period_end: false,
        canceled_at: None,
        trial_end: None,
        metadata: None,
        created_at: now,
        updated_at: now,
        last_event_at: None,
    }
}

/// A turn of `asker`'s, paid by `payer` on Plus, whose allowance is spent,
/// offered a Plus extra reply.
fn past_allowance(asker: &Athlete, payer: Uuid) -> ReplyCount {
    ReplyCount {
        turn_id: Uuid::new_v4(),
        asker: asker.id,
        payer,
        tier: UserTier::AthletePlus,
        period_start: january(),
        metering: ReplyMetering::UpTo(0),
        extras: Some(ExtrasOffer {
            price_key: PLUS_EXTRA.to_owned(),
            carrier: ExtrasCarrier::Extras,
            send_by: None,
        }),
    }
}

/// Sell one extra reply of `payer`'s, asked by the payer: its turn and the
/// first whole second it is due at.
///
/// Whole seconds, because Postgres keeps microseconds and `SQLite` keeps
/// nanoseconds: an instant a test compares after a round trip must survive
/// both.
async fn sell(repos: &RepositoryRegistry, payer: &Athlete) -> (Uuid, Timestamp) {
    let turn = past_allowance(payer, payer.id);
    let counted = store(repos, payer, &turn).await;
    assert_eq!(
        counted.kind,
        ReplyKind::Overage,
        "bug: the extra reply was not sold"
    );
    let due = counted
        .due_at
        .expect("bug: a sold extra reply has no due time");
    (turn.turn_id, due.trunc_subsecs(0) + Elapsed::seconds(1))
}

async fn sold(repos: &RepositoryRegistry, payer: Uuid) -> i64 {
    let now = Timestamp::now();
    repos
        .reply_ledger
        .overage_replies(payer, now - Elapsed::days(1), now + Elapsed::days(1))
        .await
        .unwrap()
}

async fn is_due(repos: &RepositoryRegistry, turn: Uuid, by: Timestamp) -> bool {
    repos
        .reply_ledger
        .due_extra_replies(by, 500)
        .await
        .unwrap()
        .contains(&turn)
}

#[tokio::test]
async fn a_reply_past_the_allowance_is_an_extra_only_while_extras_are_live() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();

    let payer = plus_payer(repos, 10).await;
    let counted = store(repos, &payer, &past_allowance(&payer, payer.id)).await;
    assert_eq!(
        counted.kind,
        ReplyKind::Overage,
        "bug: a live payer was refused"
    );
    let due = counted.due_at.expect("bug: a sold reply has no due time");
    assert!(
        due > Timestamp::now(),
        "bug: a sold reply is reported before its void window passed"
    );

    let refusals: [Refusal; 6] = [
        ("off", |row| row.state = ExtrasState::Off),
        ("opening", |row| row.state = ExtrasState::Opening),
        ("closing", |row| row.state = ExtrasState::Closing),
        ("the extras subscription past due", |row| {
            row.subscription_status = Some("past_due".to_owned());
        }),
        ("another price key", |row| {
            row.price_key = Some("reply_overage".to_owned());
        }),
        ("another carrier", |row| {
            row.carrier = Some(ExtrasCarrier::Seat);
        }),
    ];
    for (why, change) in refusals {
        let payer = plus_payer(repos, 10).await;
        let mut row = repos
            .reply_overage_settings
            .get(payer.id)
            .await
            .unwrap()
            .expect("the payer's row was saved");
        change(&mut row);
        repos.reply_overage_settings.save(&row).await.unwrap();
        assert_eq!(
            store(repos, &payer, &past_allowance(&payer, payer.id)).await,
            CountedReply {
                kind: ReplyKind::OverLimit,
                used: Some(0),
                due_at: None
            },
            "bug: an extra reply was sold with {why}"
        );
    }

    let payer = plus_payer(repos, 10).await;
    repos
        .subscriptions
        .upsert_subscription(&plan(&payer, SubscriptionStatus::PastDue))
        .await
        .unwrap();
    assert_eq!(
        store(repos, &payer, &past_allowance(&payer, payer.id))
            .await
            .kind,
        ReplyKind::OverLimit,
        "bug: an extra reply was sold while the plan is past due"
    );
}

/// Each racer answers in a thread of its own, as in the ledger's race, so
/// only the payer's lock orders them.
#[tokio::test]
async fn two_replies_racing_for_the_last_unit_under_the_cap_sell_one() {
    let db = create_concurrent_test_db().await.unwrap();
    let repos = db.repositories();
    let (ana, ben, cam) = (
        athlete(repos).await,
        athlete(repos).await,
        athlete(repos).await,
    );

    for round in 1..=6 {
        let payer = plus_payer(repos, 1).await;
        let turns = [&ana, &ben, &cam].map(|asker| past_allowance(asker, payer.id));
        let replies = tokio::join!(
            store(repos, &ana, &turns[0]),
            store(repos, &ben, &turns[1]),
            store(repos, &cam, &turns[2]),
        );
        let mut kinds = <[CountedReply; 3]>::from(replies).map(|counted| counted.kind.as_str());
        kinds.sort_unstable();
        assert_eq!(
            kinds,
            ["over_limit", "over_limit", "overage"],
            "round {round}: exactly one racer buys the last unit under the cap"
        );
        assert_eq!(
            sold(repos, payer.id).await,
            1,
            "round {round}: the cap is never passed"
        );
    }
}

#[tokio::test]
async fn a_reply_racing_an_opt_out_is_either_flushed_or_given_away() {
    let db = create_concurrent_test_db().await.unwrap();
    let repos = db.repositories();
    let asker = athlete(repos).await;

    for round in 1..=6 {
        let payer = plus_payer(repos, 10).await;
        let turn = past_allowance(&asker, payer.id);
        // Whole seconds: the row is compared after a round trip.
        let closing_at = Timestamp::now().trunc_subsecs(0);
        let (counted, closed) = tokio::join!(
            store(repos, &asker, &turn),
            repos
                .reply_overage_settings
                .begin_closing(payer.id, closing_at, closing_at + LEASE),
        );
        closed.unwrap();
        match counted.kind {
            ReplyKind::Overage => assert!(
                is_due(repos, turn.turn_id, Timestamp::now()).await,
                "round {round}: a reply sold before the opt-out is not reported before the close"
            ),
            ReplyKind::OverLimit => assert!(
                !is_due(repos, turn.turn_id, Timestamp::now() + Elapsed::days(1)).await,
                "round {round}: a reply given away is reported"
            ),
            other => panic!("round {round}: the reply was counted as {other:?}"),
        }
        let row = repos
            .reply_overage_settings
            .get(payer.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            (row.state, row.closing_since),
            (ExtrasState::Closing, Some(closing_at)),
            "round {round}: the opt-out stopped sales"
        );
    }
}

#[tokio::test]
async fn a_claimed_row_is_not_claimed_again_until_its_lease_lapses() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let payer = plus_payer(repos, 10).await;
    let (turn, due) = sell(repos, &payer).await;
    let claim = |at: Timestamp| {
        repos
            .reply_ledger
            .claim_extra_reply(turn, at, at + LEASE, at - DUPLICATE_WINDOW)
    };

    assert_eq!(
        claim(due - Elapsed::seconds(2)).await.unwrap(),
        None,
        "bug: a row was claimed before it was due"
    );
    let first = claim(due)
        .await
        .unwrap()
        .expect("bug: a due row was not claimed");
    assert_eq!(
        (first.payer, first.attempts, first.first_attempt_at),
        (payer.id, 1, due),
        "the first claim names its payer, its attempt and starts the duplicate window"
    );
    assert_eq!(
        claim(due + Elapsed::minutes(1)).await.unwrap(),
        None,
        "bug: a row held by a sender was claimed by another"
    );
    let second = claim(due + LEASE)
        .await
        .unwrap()
        .expect("bug: a lapsed lease kept the row");
    assert_eq!(
        (second.attempts, second.first_attempt_at),
        (2, due),
        "a second claim is a new attempt inside the same duplicate window"
    );
}

#[tokio::test]
async fn a_flush_leaves_a_row_a_sender_holds_under_its_lease() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let payer = plus_payer(repos, 10).await;
    let (held, due) = sell(repos, &payer).await;
    let (waiting, waiting_due) = sell(repos, &payer).await;
    let claimed = repos
        .reply_ledger
        .claim_extra_reply(held, due, due + LEASE, due - DUPLICATE_WINDOW)
        .await
        .unwrap()
        .expect("the first claim");
    let backed_off = repos
        .reply_ledger
        .claim_extra_reply(
            waiting,
            waiting_due,
            waiting_due + LEASE,
            waiting_due - DUPLICATE_WINDOW,
        )
        .await
        .unwrap()
        .expect("the first claim");
    let retry_at = due + Elapsed::hours(1);
    repos
        .reply_ledger
        .extra_reply_failed(
            waiting,
            backed_off.attempts,
            "timeout",
            retry_at,
            backed_off.first_attempt_at + DUPLICATE_WINDOW,
        )
        .await
        .unwrap();

    // Inside the first sender's lease, past the second's backoff start.
    let now = due.max(waiting_due) + Elapsed::seconds(30);
    repos
        .reply_overage_settings
        .flush_extra_replies(payer.id, now, now + LEASE)
        .await
        .unwrap();
    assert!(
        !is_due(repos, held, now).await,
        "bug: a flush hands a row another sender holds (attempt {}) to a second sender",
        claimed.attempts
    );
    assert!(
        is_due(repos, waiting, now).await,
        "bug: a row waiting out a backoff is not reported before the close"
    );
}

#[tokio::test]
async fn a_live_row_its_account_no_longer_calls_for_is_swept() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let payer = plus_payer(repos, 10).await;
    repos
        .users
        .set_tier(payer.id, UserTier::AthletePlus)
        .await
        .unwrap();
    let sold = [
        SoldAs {
            tier: UserTier::AthletePlus,
            carrier: ExtrasCarrier::Extras,
            price_key: PLUS_EXTRA.to_owned(),
        },
        SoldAs {
            tier: UserTier::AthletePro,
            carrier: ExtrasCarrier::Extras,
            price_key: "reply_overage".to_owned(),
        },
        SoldAs {
            tier: UserTier::Professional,
            carrier: ExtrasCarrier::Seat,
            price_key: "reply_overage".to_owned(),
        },
    ];
    let swept = |now: Timestamp| {
        let sold = &sold;
        async move {
            repos
                .reply_overage_settings
                .list_unsettled(50, sold, now)
                .await
                .unwrap()
                .contains(&payer.id)
        }
    };
    let now = Timestamp::now();
    assert!(
        !swept(now).await,
        "bug: a live row selling as its account calls for is moved on every sweep"
    );

    repos
        .users
        .set_tier(payer.id, UserTier::AthletePro)
        .await
        .unwrap();
    assert!(
        swept(now).await,
        "bug: an admin's tier pin leaves the Plus extras selling until the daily reconcile"
    );
    repos
        .users
        .set_tier(payer.id, UserTier::AthletePlus)
        .await
        .unwrap();

    let mut grant = UserCohortGrant {
        user_id: payer.id,
        cohort: UserCohort::Alpha,
        granted_at: now - Elapsed::days(1),
        until_at: Some(now + Elapsed::days(30)),
        granted_by: None,
        note: None,
    };
    repos.user_cohorts.upsert(&grant).await.unwrap();
    assert!(
        swept(now).await,
        "bug: an alpha grant leaves the extras selling until the daily reconcile"
    );
    grant.until_at = Some(now - Elapsed::hours(1));
    repos.user_cohorts.upsert(&grant).await.unwrap();
    assert!(
        !swept(now).await,
        "bug: an alpha grant that ended still stops the extras"
    );
}

#[tokio::test]
async fn a_live_row_left_as_it_is_for_a_past_due_plan_is_not_swept() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let payer = plus_payer(repos, 10).await;
    let sold = [
        SoldAs {
            tier: UserTier::AthletePlus,
            carrier: ExtrasCarrier::Extras,
            price_key: PLUS_EXTRA.to_owned(),
        },
        SoldAs {
            tier: UserTier::AthletePro,
            carrier: ExtrasCarrier::Extras,
            price_key: "reply_overage".to_owned(),
        },
    ];
    let swept = || {
        let sold = &sold;
        async move {
            repos
                .reply_overage_settings
                .list_unsettled(50, sold, Timestamp::now())
                .await
                .unwrap()
                .contains(&payer.id)
        }
    };

    // The plan became Pro while past due: converge leaves the Plus row as
    // it is until the plan is paid, so the sweep has nothing to move.
    repos
        .subscriptions
        .upsert_subscription(&Subscription {
            plan_tier: UserTier::AthletePro,
            ..plan(&payer, SubscriptionStatus::PastDue)
        })
        .await
        .unwrap()
        .expect("test setup: the Pro plan row is written");
    let stored = repos
        .subscriptions
        .get_subscription_by_user(payer.id)
        .await
        .unwrap()
        .expect("test setup: the plan row exists");
    assert_eq!(
        (stored.plan_tier, stored.status),
        (UserTier::AthletePro, SubscriptionStatus::PastDue),
        "test setup: the plan is Pro and past due"
    );
    repos
        .users
        .set_tier(payer.id, UserTier::AthletePro)
        .await
        .unwrap();
    assert!(
        !swept().await,
        "bug: a live row converge leaves as it is is read on every sweep, ahead of the ones it moves"
    );

    // An admin pin to a tier selling none, under the same past due plan:
    // converge closes it.
    repos
        .users
        .set_tier(payer.id, UserTier::Starter)
        .await
        .unwrap();
    assert!(
        swept().await,
        "bug: a tier pin under a past due plan leaves the extras selling"
    );

    // An alpha grant under a past due plan: converge closes it too.
    repos
        .users
        .set_tier(payer.id, UserTier::AthletePro)
        .await
        .unwrap();
    let now = Timestamp::now();
    repos
        .user_cohorts
        .upsert(&UserCohortGrant {
            user_id: payer.id,
            cohort: UserCohort::Alpha,
            granted_at: now - Elapsed::days(1),
            until_at: None,
            granted_by: None,
            note: None,
        })
        .await
        .unwrap();
    assert!(
        swept().await,
        "bug: an alpha grant under a past due plan leaves the extras selling"
    );
}

#[tokio::test]
async fn plan_rows_written_in_the_same_instant_resolve_as_the_plan_read_does() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let payer = plus_payer(repos, 10).await;
    repos
        .users
        .set_tier(payer.id, UserTier::AthletePro)
        .await
        .unwrap();
    let sold = [SoldAs {
        tier: UserTier::AthletePro,
        carrier: ExtrasCarrier::Extras,
        price_key: "reply_overage".to_owned(),
    }];

    // Two Pro plans of the payer's written in the same instant: an active
    // one and a past due one, the active one under the greater id.
    let at = Timestamp::now().trunc_subsecs(0) + Elapsed::seconds(1);
    let (low, high) = {
        let (a, b) = (Uuid::new_v4(), Uuid::new_v4());
        (a.min(b), a.max(b))
    };
    for (id, status, name) in [
        (high, SubscriptionStatus::Active, "tie_active"),
        (low, SubscriptionStatus::PastDue, "tie_past_due"),
    ] {
        repos
            .subscriptions
            .upsert_subscription(&Subscription {
                id,
                provider_customer_id: format!("cus_{name}_{}", payer.id.simple()),
                provider_subscription_id: Some(format!("sub_{name}_{}", payer.id.simple())),
                plan_tier: UserTier::AthletePro,
                updated_at: at,
                ..plan(&payer, status)
            })
            .await
            .unwrap()
            .expect("test setup: the plan row is written");
    }
    let latest = repos
        .subscriptions
        .get_subscription_by_user(payer.id)
        .await
        .unwrap()
        .expect("test setup: the plan rows exist");
    assert_eq!(
        (latest.id, latest.status),
        (high, SubscriptionStatus::Active),
        "bug: a tie on updated_at is not broken by the greater id, so the plan read is arbitrary"
    );

    // Converge decides from the active plan and closes the Plus row, so the
    // sweep lists it; the past due plan tied with it must not hold it back.
    assert!(
        repos
            .reply_overage_settings
            .list_unsettled(50, &sold, Timestamp::now())
            .await
            .unwrap()
            .contains(&payer.id),
        "bug: the sweep reads the past due plan tied with the latest one as latest and skips the row"
    );
}

#[tokio::test]
async fn a_row_is_never_claimed_twenty_hours_after_its_first_attempt() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let payer = plus_payer(repos, 10).await;
    let (turn, due) = sell(repos, &payer).await;
    repos
        .reply_ledger
        .claim_extra_reply(turn, due, due + LEASE, due - DUPLICATE_WINDOW)
        .await
        .unwrap()
        .expect("the first claim");

    let late = due + DUPLICATE_WINDOW + Elapsed::seconds(1);
    assert_eq!(
        repos
            .reply_ledger
            .claim_extra_reply(turn, late, late + LEASE, late - DUPLICATE_WINDOW)
            .await
            .unwrap(),
        None,
        "bug: a row was reported again past the provider's duplicate window"
    );
    assert_eq!(
        repos
            .reply_ledger
            .give_up_extra_replies(late - DUPLICATE_WINDOW)
            .await
            .unwrap(),
        vec![turn],
        "the sweep gives up the row it can no longer report"
    );
    assert!(
        !is_due(repos, turn, late + Elapsed::days(1)).await,
        "bug: a given-up row is still due"
    );
}

#[tokio::test]
async fn a_failure_near_the_window_gives_the_row_up_instead_of_scheduling_past_it() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let payer = plus_payer(repos, 10).await;
    let (turn, due) = sell(repos, &payer).await;
    let claimed = repos
        .reply_ledger
        .claim_extra_reply(turn, due, due + LEASE, due - DUPLICATE_WINDOW)
        .await
        .unwrap()
        .expect("the first claim");
    let give_up_at = claimed.first_attempt_at + DUPLICATE_WINDOW;

    let retry_at = due + Elapsed::minutes(1);
    assert_eq!(
        repos
            .reply_ledger
            .extra_reply_failed(turn, claimed.attempts, "timeout", retry_at, give_up_at)
            .await
            .unwrap(),
        FailedOutcome::Retry(retry_at),
        "a failure inside the window is tried again"
    );
    let again = repos
        .reply_ledger
        .claim_extra_reply(
            turn,
            retry_at,
            retry_at + LEASE,
            retry_at - DUPLICATE_WINDOW,
        )
        .await
        .unwrap()
        .expect("bug: the retry was not claimed");
    assert_eq!(
        repos
            .reply_ledger
            .extra_reply_failed(turn, again.attempts, "timeout", give_up_at, give_up_at)
            .await
            .unwrap(),
        FailedOutcome::GivenUp,
        "bug: a retry was scheduled at the end of the duplicate window"
    );
    assert!(
        !is_due(repos, turn, give_up_at + Elapsed::days(1)).await,
        "bug: a given-up row is still due"
    );
}

#[tokio::test]
async fn a_stale_sender_cannot_settle_a_row_another_sender_owns() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let payer = plus_payer(repos, 10).await;
    let (turn, due) = sell(repos, &payer).await;
    let claim = |at: Timestamp| {
        repos
            .reply_ledger
            .claim_extra_reply(turn, at, at + LEASE, at - DUPLICATE_WINDOW)
    };
    let stale = claim(due).await.unwrap().expect("the first claim");
    let owner = claim(due + LEASE).await.unwrap().expect("the second claim");

    assert!(
        !repos
            .reply_ledger
            .extra_reply_sent(turn, stale.attempts, due)
            .await
            .unwrap(),
        "bug: a sender whose lease lapsed settled the row"
    );
    assert_eq!(
        repos
            .reply_ledger
            .extra_reply_failed(
                turn,
                stale.attempts,
                "late",
                due + LEASE,
                due + DUPLICATE_WINDOW
            )
            .await
            .unwrap(),
        FailedOutcome::NotOwner,
        "bug: a sender whose lease lapsed rescheduled the row"
    );
    assert!(
        repos
            .reply_ledger
            .extra_reply_sent(turn, owner.attempts, due + LEASE)
            .await
            .unwrap(),
        "bug: the owner could not settle its row"
    );
    assert!(
        !is_due(repos, turn, due + Elapsed::days(1)).await,
        "bug: a reported row is still due"
    );
    let pending = repos.reply_ledger.pending_extras(payer.id).await.unwrap();
    assert_eq!(
        (pending.unsent, pending.newest_sent_at),
        (0, Some(due + LEASE)),
        "the payer has nothing left to report, and the time it was sent is kept"
    );
}

#[tokio::test]
async fn a_void_before_the_claim_leaves_nothing_to_send() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let payer = plus_payer(repos, 10).await;
    let (turn, due) = sell(repos, &payer).await;

    assert_eq!(
        repos
            .reply_ledger
            .void_reply(turn, ReplyVoid::NotHandedOver, Timestamp::now())
            .await
            .unwrap(),
        VoidOutcome::GivenBack,
        "a reply never reported is given back whole"
    );
    assert_eq!(
        repos
            .reply_ledger
            .claim_extra_reply(turn, due, due + LEASE, due - DUPLICATE_WINDOW)
            .await
            .unwrap(),
        None,
        "bug: a voided reply was claimed for reporting"
    );
    assert_eq!(
        sold(repos, payer.id).await,
        0,
        "bug: a voided reply kept its place under the cap"
    );
}

#[tokio::test]
async fn a_void_after_the_claim_says_it_may_be_billed_and_keeps_its_cap_unit() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let payer = plus_payer(repos, 10).await;
    let (turn, due) = sell(repos, &payer).await;
    let claimed = repos
        .reply_ledger
        .claim_extra_reply(turn, due, due + LEASE, due - DUPLICATE_WINDOW)
        .await
        .unwrap()
        .expect("the claim");

    assert_eq!(
        repos
            .reply_ledger
            .void_reply(turn, ReplyVoid::NotHandedOver, Timestamp::now())
            .await
            .unwrap(),
        VoidOutcome::MayBeBilled,
        "bug: a reply whose report was attempted is said to be given back"
    );
    assert_eq!(
        sold(repos, payer.id).await,
        1,
        "bug: a reply that may be billed gave its place under the cap back"
    );
    assert!(
        repos
            .reply_ledger
            .extra_reply_sent(turn, claimed.attempts, due)
            .await
            .unwrap(),
        "bug: a report the provider accepted after the void was not recorded"
    );
}

#[tokio::test]
async fn the_cap_counts_the_billing_window_not_the_reply_period() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let payer = plus_payer(repos, 1).await;
    sell(repos, &payer).await;

    // The next reply falls in another reply period, whose allowance is spent
    // too, but in the same billing window of the extras subscription.
    let next_period = ReplyCount {
        period_start: january() + Elapsed::days(31),
        ..past_allowance(&payer, payer.id)
    };
    assert_eq!(
        store(repos, &payer, &next_period).await.kind,
        ReplyKind::OverLimit,
        "bug: a new reply period sold past the billing window's cap"
    );
    let now = Timestamp::now();
    assert_eq!(
        repos
            .reply_ledger
            .overage_replies(payer.id, now - Elapsed::days(30), now - Elapsed::days(1))
            .await
            .unwrap(),
        0,
        "bug: a window that ended before the sale counts it"
    );
}

#[tokio::test]
async fn a_held_row_is_due_before_its_billing_window_ends() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let payer = plus_payer(repos, 10).await;
    let mut row = repos
        .reply_overage_settings
        .get(payer.id)
        .await
        .unwrap()
        .unwrap();
    // Whole seconds: the window's end is read back inside the write.
    let period_end = (Timestamp::now() + Elapsed::minutes(7)).trunc_subsecs(0);
    row.period_end = Some(period_end);
    repos.reply_overage_settings.save(&row).await.unwrap();

    let counted = store(repos, &payer, &past_allowance(&payer, payer.id)).await;
    assert_eq!(
        counted.due_at,
        Some(period_end - WINDOW_MARGIN),
        "bug: a reply held across its window's end lands on the next invoice"
    );
}

#[tokio::test]
async fn an_extras_row_cannot_be_saved_without_a_cap() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let payer = athlete(repos).await;
    // Whole seconds: the row is compared after a round trip.
    let uncapped = ExtrasSettings {
        enabled: true,
        state: ExtrasState::Opening,
        carrier: Some(ExtrasCarrier::Extras),
        price_key: Some(PLUS_EXTRA.to_owned()),
        ..ExtrasSettings::off(payer.id, Timestamp::now().trunc_subsecs(0))
    };
    assert!(
        repos.reply_overage_settings.save(&uncapped).await.is_err(),
        "bug: a Plus payer's extras were opened with no cap"
    );
    let seat = ExtrasSettings {
        carrier: Some(ExtrasCarrier::Seat),
        ..uncapped.clone()
    };
    repos.reply_overage_settings.save(&seat).await.unwrap();
    assert_eq!(
        repos.reply_overage_settings.get(payer.id).await.unwrap(),
        Some(seat),
        "a coach seat's extras need no cap, and the row reads back as written"
    );
}

#[tokio::test]
async fn an_open_extras_subscription_blocks_account_deletion() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let payer = plus_payer(repos, 10).await;
    // The plan row blocks on its own; a canceled one does not, so only the
    // extras are left to block.
    repos
        .subscriptions
        .upsert_subscription(&plan(&payer, SubscriptionStatus::Canceled))
        .await
        .unwrap();

    let blockers = repos.users.deletion_blockers(payer.id).await.unwrap();
    assert!(
        blockers.iter().any(
            |blocker| blocker.kind == UserReferenceKind::BillingSubscription
                && blocker.detail.contains("extra replies")
        ),
        "bug: an account with a live extras subscription can be deleted: {blockers:?}"
    );

    let mut row = repos
        .reply_overage_settings
        .get(payer.id)
        .await
        .unwrap()
        .unwrap();
    row.state = ExtrasState::Off;
    row.carrier = None;
    repos.reply_overage_settings.save(&row).await.unwrap();
    // The payer still owns their tenant, which blocks on its own.
    let blockers = repos.users.deletion_blockers(payer.id).await.unwrap();
    assert!(
        !blockers
            .iter()
            .any(|blocker| blocker.kind == UserReferenceKind::BillingSubscription),
        "bug: extras that are off still block the account's deletion: {blockers:?}"
    );
}

/// The details of `user`'s deletion blockers that are billing.
async fn billing_blockers(repos: &RepositoryRegistry, user: Uuid) -> Vec<String> {
    repos
        .users
        .deletion_blockers(user)
        .await
        .unwrap()
        .into_iter()
        .filter(|blocker| blocker.kind == UserReferenceKind::BillingSubscription)
        .map(|blocker| blocker.detail)
        .collect()
}

#[tokio::test]
async fn an_extra_reply_not_yet_reported_blocks_account_deletion() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let payer = plus_payer(repos, 10).await;
    let (turn, _) = sell(repos, &payer).await;
    // The plan is canceled and the extras are off, so only the reply still
    // to report is left to block.
    repos
        .subscriptions
        .upsert_subscription(&plan(&payer, SubscriptionStatus::Canceled))
        .await
        .unwrap();
    let mut row = repos
        .reply_overage_settings
        .get(payer.id)
        .await
        .unwrap()
        .unwrap();
    row.state = ExtrasState::Off;
    row.carrier = None;
    repos.reply_overage_settings.save(&row).await.unwrap();

    let blockers = billing_blockers(repos, payer.id).await;
    assert!(
        matches!(blockers.as_slice(), [only] if only.contains("not yet reported")),
        "bug: an account with an extra reply still to report can be deleted: {blockers:?}"
    );

    assert_eq!(
        repos
            .reply_ledger
            .void_reply(turn, ReplyVoid::NotHandedOver, Timestamp::now())
            .await
            .unwrap(),
        VoidOutcome::GivenBack,
        "test setup: the reply never reported is voided"
    );
    let blockers = billing_blockers(repos, payer.id).await;
    assert!(
        blockers.is_empty(),
        "bug: an account with nothing left to report is still blocked: {blockers:?}"
    );
}

#[tokio::test]
async fn a_failure_settled_after_the_row_was_dropped_leaves_it_dropped() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let payer = plus_payer(repos, 10).await;
    let (turn, due) = sell(repos, &payer).await;
    let claimed = repos
        .reply_ledger
        .claim_extra_reply(turn, due, due + LEASE, due - DUPLICATE_WINDOW)
        .await
        .unwrap()
        .expect("the first claim");

    // While the sender waits on the provider, what bills the payer ends.
    assert_eq!(
        repos
            .reply_ledger
            .drop_unbillable(payer.id, "the extras subscription ended at the provider")
            .await
            .unwrap(),
        vec![turn],
        "the row a sender holds is dropped with the payer's other waiting rows"
    );
    assert_eq!(
        repos
            .reply_ledger
            .extra_reply_failed(
                turn,
                claimed.attempts,
                "timeout",
                due + Elapsed::minutes(1),
                claimed.first_attempt_at + DUPLICATE_WINDOW,
            )
            .await
            .unwrap(),
        FailedOutcome::NotOwner,
        "bug: a failure settled after the drop scheduled the row again"
    );
    assert!(
        !is_due(repos, turn, due + Elapsed::days(1)).await,
        "bug: a dropped row is due again"
    );
}
