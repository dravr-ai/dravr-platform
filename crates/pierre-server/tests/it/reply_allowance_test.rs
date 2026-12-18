// ABOUTME: Whose monthly replies a turn draws on, how many they are, and who nothing limits (carnet#1062)
// ABOUTME: Drives pierre_services::reply_allowance against real rows: the pool, the launch numbers, the lifts, a failed group read

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Every case here is somebody's money or somebody's refusal: an athlete
//! charged against the wrong plan, or refused by a limit that should not
//! hold them.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::HashMap;

use async_trait::async_trait;
use dravr_tronc::dates::{Elapsed, SecondsFormat, Timestamp};
use pierre_config::cohorts::{BILLING_OPEN_KEY, BILLING_WINDOW_END_KEY, FAIR_USE_CEILING_KEY};
use pierre_config::reply_allowance::{monthly_key, EXTRA_ATHLETE_KEY};
use pierre_core::errors::{AppError, AppResult, ErrorCode};
use pierre_core::models::{
    AddMessageParams, CarriedReads, Subscription, SubscriptionStatus, Tenant, TenantId, User,
    UserCohort, UserCohortGrant, UserTier,
};
use pierre_core::transport::TransportPolicy;
use pierre_database::backends::factory::{Database, DatabaseBackend};
use pierre_database::repositories::{
    ExtrasCarrier, ExtrasSettings, ExtrasState, ReplyCount, ReplyMetering,
};
use pierre_database::RepositoryRegistry;
use pierre_runtime_context::{AdminConfigLookup, ConfigLookupScope};
use pierre_services::quota_policy::QuotaPolicyInputs;
use pierre_services::reply_allowance::{
    admit, nearly_spent_pool, own_allowance, AskedTurn, ExtrasUse, GroupTurn, ReplyStanding,
    LIMIT_TYPE,
};
use pierre_test_support::db::create_test_db;
use pierre_test_support::delegation::{add_group_member, create_coached_group, create_group_agent};
use pierre_test_support::log_capture::{capture_notify, drain};
use serde_json::{json, Value};
use uuid::Uuid;

/// Admin configuration holding `values` and knowing nothing else, so every
/// other number keeps its compiled default. A `None` value fails its read.
struct Config(HashMap<String, Option<Value>>);

impl Config {
    /// Billing open, with the launch window already over.
    fn open() -> Self {
        Self(HashMap::from([
            (BILLING_OPEN_KEY.to_owned(), Some(json!(true))),
            (BILLING_WINDOW_END_KEY.to_owned(), Some(json!("2026-06-30"))),
        ]))
    }

    fn with(mut self, key: &str, value: Option<Value>) -> Self {
        self.0.insert(key.to_owned(), value);
        self
    }
}

#[async_trait]
impl AdminConfigLookup for Config {
    async fn get_value(&self, key: &str, _: ConfigLookupScope<'_>) -> AppResult<Option<Value>> {
        match self.0.get(key) {
            Some(None) => Err(AppError::internal("configuration unreachable")),
            Some(value) => Ok(value.clone()),
            None => Ok(None),
        }
    }

    async fn get_override_value(
        &self,
        _: &str,
        _: ConfigLookupScope<'_>,
    ) -> AppResult<Option<Value>> {
        Ok(None)
    }
}

fn at(text: &str) -> Timestamp {
    text.parse().unwrap()
}

/// The instant every turn here is asked, unless a test says otherwise.
fn mid_january() -> Timestamp {
    at("2027-01-15T12:00:00Z")
}

pub(crate) struct Person {
    pub(crate) id: Uuid,
    pub(crate) tenant: TenantId,
}

/// Someone on `tier`, with a tenant of their own on the matching plan.
async fn person(repos: &RepositoryRegistry, tier: UserTier) -> Person {
    let mut user = User::new(
        format!("allowance-{}@example.com", Uuid::new_v4()),
        "argon2-hash-placeholder".to_owned(),
        None,
    );
    user.tier = tier.clone();
    let id = repos.users.create(&user).await.unwrap();
    let tenant = Tenant::new(
        "Allowance Tenant".to_owned(),
        format!("allowance-{}", Uuid::new_v4()),
        None,
        tier.tenant_plan().as_str().to_owned(),
        id,
    );
    repos.tenants.create(&tenant).await.unwrap();
    Person {
        id,
        tenant: tenant.id,
    }
}

/// `count` replies of `asker`'s stored against `standing`, each a turn of its
/// own.
async fn spend(repos: &RepositoryRegistry, asker: &Person, standing: &ReplyStanding, count: i64) {
    for _ in 0..count {
        store(repos, asker, &standing.count(Uuid::new_v4(), asker.id)).await;
    }
}

/// A reply of `asker`'s in a new thread, counted as `count` says.
pub(crate) async fn store(repos: &RepositoryRegistry, asker: &Person, count: &ReplyCount) {
    let user_id = asker.id.to_string();
    let conversation = repos
        .chat
        .create_conversation(&user_id, asker.tenant, "t", "mock-model", None, None)
        .await
        .unwrap();
    repos
        .reply_ledger
        .store_counted_reply(
            &AddMessageParams {
                tenant_id: asker.tenant,
                conversation_id: &conversation.id,
                user_id: &user_id,
                role: "assistant",
                content: "An answer",
                token_count: None,
                finish_reason: None,
                prompt_tokens: None,
                model: Some("mock-model"),
                content_blocks: None,
                transport_policy: TransportPolicy::AnyTransport,
                channel_type: Some("web"),
                about_user_id: None,
                turn_attempted_write: None,
                answered_by: None,
                ai_consent_sources: &[],
            },
            &CarriedReads::default(),
            None,
            count,
        )
        .await
        .unwrap()
        .expect("the conversation exists");
}

async fn ask(
    repos: &RepositoryRegistry,
    config: &Config,
    asker: &Person,
    group: Option<GroupTurn<'_>>,
    now: Timestamp,
) -> AppResult<ReplyStanding> {
    let turn = AskedTurn {
        asker: asker.id,
        tenant_id: asker.tenant,
        group,
        turn_id: None,
        platform_answers: false,
    };
    ask_turn(repos, config, &turn, now).await
}

async fn ask_turn(
    repos: &RepositoryRegistry,
    config: &Config,
    turn: &AskedTurn<'_>,
    now: Timestamp,
) -> AppResult<ReplyStanding> {
    let inputs = QuotaPolicyInputs {
        repos,
        admin_config: Some(config),
    };
    admit(&inputs, turn, now).await
}

/// The refusal's details, asserting it is the monthly limit's.
fn refused(outcome: AppResult<ReplyStanding>) -> Value {
    let error = outcome.expect_err("the turn is refused");
    assert_eq!(error.code, ErrorCode::QuotaExceeded, "{error:?}");
    let details = *error.details.expect("a quota refusal carries details");
    assert_eq!(details["limit_type"], LIMIT_TYPE, "{details}");
    details
}

/// A coach on the coach plan, a group of theirs, and two athletes in it.
struct Coached {
    coach: Person,
    group: String,
    athletes: [Person; 2],
}

impl Coached {
    fn turn(&self) -> GroupTurn<'_> {
        GroupTurn {
            group_id: &self.group,
            tenant_id: self.coach.tenant,
        }
    }
}

async fn coached(repos: &RepositoryRegistry, coach_tier: UserTier) -> Coached {
    let coach = person(repos, coach_tier).await;
    let agent = create_group_agent(repos, coach.id, coach.tenant)
        .await
        .unwrap();
    let group = create_coached_group(repos, coach.id, coach.tenant, &agent, "Squad", coach.id)
        .await
        .unwrap();
    let athletes = [
        person(repos, UserTier::Starter).await,
        person(repos, UserTier::Starter).await,
    ];
    for athlete in &athletes {
        add_group_member(repos, group, athlete.id, athlete.tenant)
            .await
            .unwrap();
    }
    Coached {
        coach,
        group: group.to_string(),
        athletes,
    }
}

#[tokio::test]
async fn an_athletes_last_reply_is_admitted_and_the_next_one_refused_until_the_period_turns() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let athlete = person(repos, UserTier::Starter).await;
    let config = Config::open();

    let standing = ask(repos, &config, &athlete, None, mid_january())
        .await
        .unwrap();
    assert_eq!(standing.metering, ReplyMetering::UpTo(10), "{standing:?}");
    spend(repos, &athlete, &standing, 9).await;
    ask(repos, &config, &athlete, None, mid_january())
        .await
        .expect("the tenth reply is in the plan");
    spend(repos, &athlete, &standing, 1).await;

    let (events, _guard) = capture_notify();
    let details = refused(ask(repos, &config, &athlete, None, mid_january()).await);
    assert_eq!(
        (details["current"].as_i64(), details["limit"].as_i64()),
        (Some(10), Some(10)),
        "no burst: {details}"
    );
    assert_eq!(
        details["resets_at"], "2027-02-01T00:00:00Z",
        "the count starts again with the month: {details}"
    );
    assert!(
        details.get("coach_pool").is_none(),
        "their own allowance is not a pool: {details}"
    );
    let reported = drain(&events);
    assert_eq!(reported.len(), 1, "one refusal, one notice: {reported:?}");
    assert_eq!(
        reported[0].get("limit_type").map(String::as_str),
        Some(LIMIT_TYPE),
        "{reported:?}"
    );

    ask(repos, &config, &athlete, None, at("2027-02-01T00:00:00Z"))
        .await
        .expect("the next period starts with its replies back");
}

#[tokio::test]
async fn at_the_limit_a_turn_already_counted_and_one_the_platform_answers_are_admitted() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let athlete = person(repos, UserTier::Starter).await;
    let config = Config::open();
    let standing = ask(repos, &config, &athlete, None, mid_january())
        .await
        .unwrap();
    spend(repos, &athlete, &standing, 9).await;
    let last = Uuid::new_v4();
    store(repos, &athlete, &standing.count(last, athlete.id)).await;
    let turn = AskedTurn {
        asker: athlete.id,
        tenant_id: athlete.tenant,
        group: None,
        turn_id: Some(last),
        platform_answers: false,
    };

    // The tenth reply was stored and its run died before sending it.
    ask_turn(repos, &config, &turn, mid_january())
        .await
        .expect("the turn run again has already spent its reply");
    let another = AskedTurn {
        turn_id: Some(Uuid::new_v4()),
        ..turn
    };
    refused(ask_turn(repos, &config, &another, mid_january()).await);
    let standing = ask_turn(
        repos,
        &config,
        &AskedTurn {
            platform_answers: true,
            ..another
        },
        mid_january(),
    )
    .await
    .expect("a message the platform answers takes no reply");
    assert_eq!(
        standing.metering,
        ReplyMetering::UpTo(10),
        "a reply the model wrote after all would still be past the limit"
    );
}

#[tokio::test]
async fn one_athlete_in_two_tenants_has_one_allowance() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let athlete = person(repos, UserTier::Starter).await;
    let config = Config::open();
    let standing = ask(repos, &config, &athlete, None, mid_january())
        .await
        .unwrap();
    spend(repos, &athlete, &standing, 10).await;

    let elsewhere = Person {
        id: athlete.id,
        tenant: TenantId::generate(),
    };
    refused(ask(repos, &config, &elsewhere, None, mid_january()).await);
}

#[tokio::test]
async fn a_period_that_starts_in_the_launch_window_keeps_its_replies_to_its_own_end() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    // The window's last day is inside January.
    let config = Config::open().with(BILLING_WINDOW_END_KEY, Some(json!("2027-01-20")));

    for (tier, launch, after) in [
        (UserTier::Starter, 25, 10),
        (UserTier::AthletePlus, 50, 40),
        (UserTier::AthletePro, 150, 150),
        (UserTier::Professional, 640, 640),
    ] {
        let payer = person(repos, tier.clone()).await;
        for (now, expected) in [
            ("2027-01-15T12:00:00Z", launch),
            // The window is over, the period it started in is not.
            ("2027-01-31T23:00:00Z", launch),
            ("2027-02-01T00:00:00Z", after),
        ] {
            let standing = ask(repos, &config, &payer, None, at(now)).await.unwrap();
            assert_eq!(
                standing.metering,
                ReplyMetering::UpTo(expected),
                "{tier} at {now}"
            );
        }
    }
    let enterprise = person(repos, UserTier::Enterprise).await;
    let standing = ask(repos, &config, &enterprise, None, mid_january())
        .await
        .unwrap();
    assert_eq!(
        standing.metering,
        ReplyMetering::Unlimited,
        "Enterprise is counted against no limit"
    );
}

#[tokio::test]
async fn the_launch_numbers_end_with_the_windows_last_day() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let config = Config::open().with(BILLING_WINDOW_END_KEY, Some(json!("2027-03-31")));

    let free = person(repos, UserTier::Starter).await;
    for (now, expected) in [
        ("2027-03-31T23:59:59Z", 25),
        // Still the evening of March 31 in Montreal, and already April's
        // month: a month past the window must not start on its numbers.
        ("2027-04-01T00:00:00Z", 10),
        ("2027-04-30T12:00:00Z", 10),
    ] {
        let standing = ask(repos, &config, &free, None, at(now)).await.unwrap();
        assert_eq!(
            standing.metering,
            ReplyMetering::UpTo(expected),
            "a free account at {now}"
        );
    }

    for (bought, renews, expected) in [
        // 23:59 on March 31 in Montreal: the window's last day is whole.
        ("2027-04-01T03:59:00Z", "2027-05-01T03:59:00Z", 50),
        ("2027-04-01T04:00:00Z", "2027-05-01T04:00:00Z", 40),
    ] {
        let payer = person(repos, UserTier::AthletePlus).await;
        subscribe(repos, &payer, SubscriptionStatus::Active, bought, renews).await;
        let standing = ask(repos, &config, &payer, None, at("2027-04-15T12:00:00Z"))
            .await
            .unwrap();
        assert_eq!(
            standing.metering,
            ReplyMetering::UpTo(expected),
            "a plan bought at {bought}"
        );
    }
}

#[tokio::test]
async fn two_athletes_of_one_coach_share_a_pool_and_two_coaches_never_do() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let squad = coached(repos, UserTier::Professional).await;
    let other = coached(repos, UserTier::Professional).await;
    let config = Config::open().with(&monthly_key(&UserTier::Professional), Some(json!(3)));

    let standing = ask(
        repos,
        &config,
        &squad.athletes[0],
        Some(squad.turn()),
        mid_january(),
    )
    .await
    .unwrap();
    assert_eq!(standing.payer, squad.coach.id, "the coach's plan pays");
    spend(repos, &squad.athletes[0], &standing, 2).await;
    spend(repos, &squad.athletes[1], &standing, 1).await;

    for asker in [&squad.athletes[0], &squad.athletes[1]] {
        let details = refused(ask(repos, &config, asker, Some(squad.turn()), mid_january()).await);
        assert_eq!(
            details["coach_pool"], true,
            "the athlete is told it is the coach's pool: {details}"
        );
    }
    let coach_refused = refused(
        ask(
            repos,
            &config,
            &squad.coach,
            Some(squad.turn()),
            mid_january(),
        )
        .await,
    );
    assert!(
        coach_refused.get("coach_pool").is_none(),
        "to the coach it is their own plan: {coach_refused}"
    );
    // In a thread of their own the athlete still has their own plan.
    let own = ask(repos, &config, &squad.athletes[0], None, mid_january())
        .await
        .unwrap();
    assert_eq!(own.payer, squad.athletes[0].id, "outside the group");
    let untouched = ask(
        repos,
        &config,
        &other.athletes[0],
        Some(other.turn()),
        mid_january(),
    )
    .await
    .expect("another coach's pool is untouched");
    assert_eq!(untouched.payer, other.coach.id, "the other coach pays");
}

#[tokio::test]
async fn the_asker_pays_when_the_coach_has_no_coach_plan_or_the_group_cannot_be_read() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let config = Config::open();
    let squad = coached(repos, UserTier::AthletePlus).await;
    let standing = ask(
        repos,
        &config,
        &squad.athletes[0],
        Some(squad.turn()),
        mid_january(),
    )
    .await
    .unwrap();
    assert_eq!(
        standing.payer, squad.athletes[0].id,
        "a coach without the coach plan has no pool"
    );

    let paying = coached(repos, UserTier::Professional).await;
    corrupt_group(&db, &paying.group).await;
    repos
        .groups
        .get_group(&paying.group, paying.coach.tenant)
        .await
        .expect_err("test setup: the group can no longer be read");
    let standing = ask(
        repos,
        &config,
        &paying.athletes[0],
        Some(paying.turn()),
        mid_january(),
    )
    .await
    .expect("a group that cannot be read never refuses the turn");
    assert_eq!(
        standing.payer, paying.athletes[0].id,
        "no guess at whose pool it is"
    );
}

/// Give `group` a chat connection whose serving tenant is not an id, which
/// its reader refuses.
async fn corrupt_group(db: &Database, group: &str) {
    const SQL: &str = "UPDATE coaching_groups \
         SET channel_connected_at = $1, channel_tenant_id = 'not-a-tenant' WHERE id = $2";
    let affected = match db.backend() {
        DatabaseBackend::SQLite(db) => sqlx::query(SQL)
            .bind(Timestamp::now())
            .bind(group)
            .execute(db.pool())
            .await
            .unwrap()
            .rows_affected(),
        #[cfg(feature = "postgresql")]
        DatabaseBackend::PostgreSQL(db) => sqlx::query(SQL)
            .bind(Timestamp::now())
            .bind(group.parse::<Uuid>().unwrap())
            .execute(db.pool())
            .await
            .unwrap()
            .rows_affected(),
    };
    assert_eq!(affected, 1, "test setup: the group is there to corrupt");
}

/// A subscription of `user`'s to the plan their tier sells, its current
/// period running from `start` to `end`.
async fn subscribe(
    repos: &RepositoryRegistry,
    user: &Person,
    status: SubscriptionStatus,
    start: &str,
    end: &str,
) {
    let plan_tier = repos
        .users
        .get_global(user.id)
        .await
        .unwrap()
        .expect("test setup: the account exists")
        .tier;
    let now = Timestamp::now();
    repos
        .subscriptions
        .upsert_subscription(&Subscription {
            id: Uuid::new_v4(),
            tenant_id: user.tenant,
            user_id: user.id,
            provider: "dummy".to_owned(),
            provider_customer_id: format!("cus_{}", user.id.simple()),
            provider_subscription_id: Some(format!("sub_{}", user.id.simple())),
            status,
            plan_tier,
            current_period_start: Some(at(start)),
            current_period_end: Some(at(end)),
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
        .expect("the write is applied");
}

#[tokio::test]
async fn the_pool_grows_with_each_athlete_billed_above_the_plan() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let coach = person(repos, UserTier::Professional).await;
    let agent = create_group_agent(repos, coach.id, coach.tenant)
        .await
        .unwrap();
    // The coach plan includes 15 athletes; these are two more.
    for index in 0..17 {
        create_coached_group(
            repos,
            coach.id,
            coach.tenant,
            &agent,
            &format!("Athlete {index}"),
            coach.id,
        )
        .await
        .unwrap();
    }
    let config = Config::open();
    let unsold = ask(repos, &config, &coach, None, mid_january())
        .await
        .unwrap();
    assert_eq!(
        unsold.metering,
        ReplyMetering::UpTo(640),
        "with no subscription nobody is billed, so the pool is the plan's"
    );

    let (start, end) = ("2027-01-14T15:30:00Z", "2027-02-14T15:30:00Z");
    for status in [SubscriptionStatus::Active, SubscriptionStatus::PastDue] {
        subscribe(repos, &coach, status, start, end).await;
        let sold = ask(repos, &config, &coach, None, mid_january())
            .await
            .unwrap();
        assert_eq!(
            sold.metering,
            ReplyMetering::UpTo(640 + 2 * 40),
            "two billed athletes bring their replies ({status:?})"
        );
        assert_eq!(
            (sold.period_start, sold.resets_at),
            (at(start), at(end)),
            "counted over the subscription's own period ({status:?})"
        );
    }
    let generous = Config::open().with(EXTRA_ATHLETE_KEY, Some(json!(100)));
    let raised = ask(repos, &generous, &coach, None, mid_january())
        .await
        .unwrap();
    assert_eq!(
        raised.metering,
        ReplyMetering::UpTo(640 + 2 * 100),
        "the number each one brings is admin configuration"
    );
}

/// Put `user` in `cohort` with no end.
async fn join(repos: &RepositoryRegistry, user: Uuid, cohort: UserCohort) {
    repos
        .user_cohorts
        .upsert(&UserCohortGrant {
            user_id: user,
            cohort,
            granted_at: Timestamp::now(),
            until_at: None,
            granted_by: None,
            note: None,
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn a_closed_switch_a_cohort_and_an_unreadable_allowance_limit_nobody() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let spent = |config: Config| config.with(&monthly_key(&UserTier::Starter), Some(json!(0)));

    for (what, config, cohort) in [
        (
            "billing closed",
            spent(Config::open()).with(BILLING_OPEN_KEY, Some(json!(false))),
            None,
        ),
        (
            "an unreadable switch",
            spent(Config::open()).with(BILLING_OPEN_KEY, None),
            None,
        ),
        (
            "an unreadable allowance",
            Config::open().with(&monthly_key(&UserTier::Starter), None),
            None,
        ),
        ("staff", spent(Config::open()), Some(UserCohort::Staff)),
        ("alpha", spent(Config::open()), Some(UserCohort::Alpha)),
    ] {
        let athlete = person(repos, UserTier::Starter).await;
        if let Some(cohort) = cohort {
            join(repos, athlete.id, cohort).await;
        }
        let standing = ask(repos, &config, &athlete, None, mid_january())
            .await
            .unwrap_or_else(|error| panic!("{what} refuses nobody: {error}"));
        assert_eq!(standing.metering, ReplyMetering::Lifted, "{what}");
        let inputs = QuotaPolicyInputs {
            repos,
            admin_config: Some(&config),
        };
        assert!(
            own_allowance(&inputs, athlete.id, mid_january())
                .await
                .unwrap()
                .is_none(),
            "{what}: there is no limit to show"
        );
    }
    let athlete = person(repos, UserTier::Starter).await;
    refused(ask(repos, &spent(Config::open()), &athlete, None, mid_january()).await);
}

#[tokio::test]
async fn the_lift_is_the_payers_and_not_the_askers() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let squad = coached(repos, UserTier::Professional).await;
    let config = Config::open().with(&monthly_key(&UserTier::Professional), Some(json!(0)));
    join(repos, squad.athletes[0].id, UserCohort::Alpha).await;
    refused(
        ask(
            repos,
            &config,
            &squad.athletes[0],
            Some(squad.turn()),
            mid_january(),
        )
        .await,
    );

    join(repos, squad.coach.id, UserCohort::Alpha).await;
    let standing = ask(
        repos,
        &config,
        &squad.athletes[1],
        Some(squad.turn()),
        mid_january(),
    )
    .await
    .expect("an alpha coach's pool limits nobody");
    assert_eq!(
        (standing.payer, standing.metering),
        (squad.coach.id, ReplyMetering::Lifted),
        "recorded against the coach, uncounted"
    );
}

#[tokio::test]
async fn only_a_coachs_pool_is_ever_nearly_spent() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let config = Config::open();
    let coach = person(repos, UserTier::Professional).await;
    let pool = ask(repos, &config, &coach, None, mid_january())
        .await
        .unwrap();
    assert_eq!(
        nearly_spent_pool(Some(&config), &pool, 511).await,
        None,
        "511 of 640 leaves room"
    );
    assert_eq!(
        nearly_spent_pool(Some(&config), &pool, 512).await,
        Some(640),
        "512 of 640 is 80%"
    );
    let unreadable = Config::open().with("usage_quotas.warning_threshold_percent", None);
    assert_eq!(
        nearly_spent_pool(Some(&unreadable), &pool, 512).await,
        Some(640),
        "a share that cannot be read takes its default"
    );
    ask(repos, &unreadable, &coach, None, mid_january())
        .await
        .expect("and refuses nobody");
    let athlete = person(repos, UserTier::Starter).await;
    let own = ask(repos, &config, &athlete, None, mid_january())
        .await
        .unwrap();
    assert_eq!(
        nearly_spent_pool(Some(&config), &own, 10).await,
        None,
        "an athlete's own allowance is not a pool"
    );
}

/// `at` as a plan row's period bound is written, to the second.
fn instant(at: Timestamp) -> String {
    at.to_rfc3339_opts(SecondsFormat::Secs, true)
}

/// `payer`'s extra replies live on their own subscription, `cap` a period,
/// over the billing window holding now.
async fn extras_live(repos: &RepositoryRegistry, payer: &Person, cap: i64) {
    let now = Timestamp::now();
    let mut row = ExtrasSettings::off(payer.id, now);
    row.enabled = true;
    row.monthly_cap_units = Some(cap);
    row.state = ExtrasState::Live;
    row.carrier = Some(ExtrasCarrier::Extras);
    row.provider = Some("dummy".to_owned());
    row.provider_customer_id = Some(format!("cus_{}", payer.id.simple()));
    row.provider_subscription_id = Some(format!("sub_extras_{}", payer.id.simple()));
    row.subscription_status = Some("active".to_owned());
    row.price_key = Some("reply_overage_plus".to_owned());
    row.period_start = Some(now - Elapsed::days(2));
    row.period_end = Some(now + Elapsed::days(28));
    repos.reply_overage_settings.save(&row).await.unwrap();
}

#[tokio::test]
async fn the_cap_refuses_the_next_turn_and_says_so() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let config = Config::open().with(&monthly_key(&UserTier::AthletePlus), Some(json!(0)));
    let payer = person(repos, UserTier::AthletePlus).await;
    let now = Timestamp::now();
    subscribe(
        repos,
        &payer,
        SubscriptionStatus::Active,
        &instant(now - Elapsed::days(5)),
        &instant(now + Elapsed::days(25)),
    )
    .await;
    extras_live(repos, &payer, 1).await;

    let standing = ask(repos, &config, &payer, None, now)
        .await
        .expect("bug: a spent allowance refuses a payer whose extra replies sell");
    assert!(
        standing.extras.is_some(),
        "bug: the admitted turn carries no offer, so its write gives the reply away"
    );
    store(repos, &payer, &standing.count(Uuid::new_v4(), payer.id)).await;

    let details = refused(ask(repos, &config, &payer, None, Timestamp::now()).await);
    let extras = &details["extra_replies"];
    assert_eq!(
        extras["state"], "live",
        "bug: the refusal does not say the extra replies sell: {details}"
    );
    assert_eq!(
        (extras["used"].as_i64(), extras["cap"].as_i64()),
        (Some(1), Some(1)),
        "bug: the refusal does not name the spent cap: {details}"
    );
}

#[tokio::test]
async fn a_turn_refused_at_the_cap_announces_cap_reached_on_the_payers_tenant() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let config = Config::open().with(&monthly_key(&UserTier::AthletePlus), Some(json!(0)));
    let payer = person(repos, UserTier::AthletePlus).await;
    let now = Timestamp::now();
    subscribe(
        repos,
        &payer,
        SubscriptionStatus::Active,
        &instant(now - Elapsed::days(5)),
        &instant(now + Elapsed::days(25)),
    )
    .await;
    extras_live(repos, &payer, 1).await;
    let (events, _guard) = capture_notify();

    let standing = ask(repos, &config, &payer, None, now)
        .await
        .expect("test setup: the first extra reply sells");
    assert!(
        drain(&events).iter().all(
            |event| event.get("event").map(String::as_str) != Some("extra_replies.cap_reached")
        ),
        "bug: a turn the cap still has room for is announced at the cap"
    );
    store(repos, &payer, &standing.count(Uuid::new_v4(), payer.id)).await;

    refused(ask(repos, &config, &payer, None, Timestamp::now()).await);
    let reached: Vec<_> = drain(&events)
        .into_iter()
        .filter(|event| event.get("event").map(String::as_str) == Some("extra_replies.cap_reached"))
        .collect();
    assert_eq!(
        reached.len(),
        1,
        "bug: one refusal at the cap, one notice: {reached:?}"
    );
    let field = |name: &str| reached[0].get(name).map(String::as_str);
    assert_eq!(
        (
            field("user_id"),
            field("tenant_id"),
            field("plan_tier"),
            field("carrier"),
            field("used"),
            field("cap"),
        ),
        (
            Some(payer.id.to_string().as_str()),
            Some(payer.tenant.to_string().as_str()),
            Some("athlete_plus"),
            Some("extras"),
            Some("1"),
            Some("1"),
        ),
        "bug: the cap reached does not name the payer, their plan and the cap: {reached:?}"
    );
}

/// `coach`'s extra replies live on their seat, `cap` a period.
async fn seat_extras_live(repos: &RepositoryRegistry, coach: &Person, cap: i64) {
    let mut row = ExtrasSettings::off(coach.id, Timestamp::now());
    row.monthly_cap_units = Some(cap);
    row.state = ExtrasState::Live;
    row.carrier = Some(ExtrasCarrier::Seat);
    row.provider = Some("dummy".to_owned());
    row.provider_customer_id = Some(format!("cus_{}", coach.id.simple()));
    row.provider_subscription_id = Some(format!("sub_{}", coach.id.simple()));
    row.price_key = Some("reply_overage".to_owned());
    repos.reply_overage_settings.save(&row).await.unwrap();
}

#[tokio::test]
async fn an_athlete_refused_at_the_seats_cap_announces_cap_reached_for_the_coach() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let squad = coached(repos, UserTier::Professional).await;
    let config = Config::open().with(&monthly_key(&UserTier::Professional), Some(json!(0)));
    let now = Timestamp::now();
    subscribe(
        repos,
        &squad.coach,
        SubscriptionStatus::Active,
        &instant(now - Elapsed::days(5)),
        &instant(now + Elapsed::days(25)),
    )
    .await;
    seat_extras_live(repos, &squad.coach, 1).await;
    let athlete = &squad.athletes[0];

    let standing = ask(repos, &config, athlete, Some(squad.turn()), now)
        .await
        .expect("test setup: the first extra reply on the seat sells");
    store(repos, athlete, &standing.count(Uuid::new_v4(), athlete.id)).await;
    let (events, _guard) = capture_notify();
    refused(
        ask(
            repos,
            &config,
            athlete,
            Some(squad.turn()),
            Timestamp::now(),
        )
        .await,
    );

    let reached: Vec<_> = drain(&events)
        .into_iter()
        .filter(|event| event.get("event").map(String::as_str) == Some("extra_replies.cap_reached"))
        .collect();
    assert_eq!(
        reached.len(),
        1,
        "bug: one refusal at the cap, one notice: {reached:?}"
    );
    let field = |name: &str| reached[0].get(name).map(String::as_str);
    assert_eq!(
        (
            field("user_id"),
            field("tenant_id"),
            field("plan_tier"),
            field("carrier"),
            field("used"),
            field("cap"),
        ),
        (
            Some(squad.coach.id.to_string().as_str()),
            Some(squad.coach.tenant.to_string().as_str()),
            Some("professional"),
            Some("seat"),
            Some("1"),
            Some("1"),
        ),
        "bug: the seat's cap reached does not name the coach who pays: {reached:?}"
    );
}

#[tokio::test]
async fn trial_past_due_free_alpha_over_the_ceiling_staff_and_overridden_accounts_buy_none() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let now = Timestamp::now();
    let (start, end) = (
        instant(now - Elapsed::days(5)),
        instant(now + Elapsed::days(25)),
    );
    // Every allowance spent, and a ceiling of nothing: an alpha account has
    // the tier's caps back on.
    let config = [
        UserTier::Starter,
        UserTier::AthletePlus,
        UserTier::AthletePro,
    ]
    .iter()
    .fold(Config::open(), |config, tier| {
        config.with(&monthly_key(tier), Some(json!(0)))
    })
    .with(FAIR_USE_CEILING_KEY, Some(json!(0)));

    // Each payer has live extras and a spent allowance: only the named
    // condition stops the sale.
    for (case, tier, status, cohort, pinned) in [
        (
            "trial",
            UserTier::AthletePlus,
            Some(SubscriptionStatus::Trialing),
            None,
            None,
        ),
        (
            "past due",
            UserTier::AthletePlus,
            Some(SubscriptionStatus::PastDue),
            None,
            None,
        ),
        ("free", UserTier::Starter, None, None, None),
        (
            "alpha over the fair-use ceiling",
            UserTier::AthletePlus,
            Some(SubscriptionStatus::Active),
            Some(UserCohort::Alpha),
            None,
        ),
        (
            "staff",
            UserTier::AthletePlus,
            Some(SubscriptionStatus::Active),
            Some(UserCohort::Staff),
            None,
        ),
        (
            "an admin's tier pin",
            UserTier::AthletePlus,
            Some(SubscriptionStatus::Active),
            None,
            Some(UserTier::AthletePro),
        ),
    ] {
        let payer = person(repos, tier).await;
        if let Some(status) = status {
            subscribe(repos, &payer, status, &start, &end).await;
        }
        if let Some(cohort) = cohort {
            join(repos, payer.id, cohort).await;
        }
        if let Some(pinned) = pinned {
            repos.users.set_tier(payer.id, pinned).await.unwrap();
        }
        extras_live(repos, &payer, 50).await;

        let outcome = ask(repos, &config, &payer, None, now).await;
        if cohort == Some(UserCohort::Staff) {
            let standing = outcome.expect("bug: a staff account is refused a reply");
            assert_eq!(
                (standing.metering, standing.extras.is_some()),
                (ReplyMetering::Lifted, false),
                "bug: {case} is metered, or offered extra replies"
            );
            continue;
        }
        let details = refused(outcome);
        assert!(
            details.get("extra_replies").is_none(),
            "bug: {case} is offered extra replies: {details}"
        );
    }
}

#[tokio::test]
async fn the_quota_route_shows_extras_as_allowed_while_they_sell() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let config = Config::open().with(&monthly_key(&UserTier::AthletePlus), Some(json!(0)));
    let payer = person(repos, UserTier::AthletePlus).await;
    let now = Timestamp::now();
    subscribe(
        repos,
        &payer,
        SubscriptionStatus::Active,
        &instant(now - Elapsed::days(5)),
        &instant(now + Elapsed::days(25)),
    )
    .await;
    let inputs = QuotaPolicyInputs {
        repos,
        admin_config: Some(&config),
    };
    let spent = own_allowance(&inputs, payer.id, now)
        .await
        .unwrap()
        .expect("a limited payer has an allowance to show");
    assert!(
        !spent.check.allowed && spent.extras.is_none(),
        "bug: a payer who never opted in is shown extra replies"
    );

    extras_live(repos, &payer, 50).await;
    let buying = own_allowance(&inputs, payer.id, now)
        .await
        .unwrap()
        .expect("a limited payer has an allowance to show");
    assert!(
        buying.check.allowed,
        "bug: a payer buying extra replies is shown a blocked counter"
    );
    assert_eq!(
        buying.extras,
        Some(ExtrasUse {
            used: 0,
            cap: Some(50)
        }),
        "bug: the counter does not carry the extra replies bought"
    );
}
