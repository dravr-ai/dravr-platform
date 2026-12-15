// ABOUTME: Stands a scheduled pass down while its budget's background share is spent, and pages a hold of an hour once
// ABOUTME: Decides what a pass amounted to: landed, held by a budget, failed in a data type, or ended on an error

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Budget holds of the scheduled health sync (carnet#2112).
//!
//! The scheduled pass runs in the background share of the budget its
//! athlete's token is counted in. Once that share is spent, every request of
//! the pass is refused before it is sent, so a pass run anyway asks for
//! nothing it can get, and the provider's sync logs each refused data type
//! as a failure. On 2026-12-13 the Intervals.icu app's day was spent this way
//! for about 13 hours, the cycle logged 1,873 such lines, every athlete's
//! sync was stamped as landed and their wellness read as fresh, and nothing
//! reached Slack.
//!
//! So before each athlete's pass the cycle reads whether their budget is held
//! ([`RequestBudget::background_hold`]), without taking a request: a held
//! athlete is skipped whole, with nothing asked, logged, stamped or told. The
//! hold is keyed on the refusing budget, an app's or a personal API key's
//! windows, never on the provider, so an athlete counted on a key of their
//! own keeps syncing while the app is held. It is read from `usage_counters`,
//! where every instance counts, so every instance and every restart sees it.
//!
//! Nothing is lost: a provider's sync moves a data type's cursor only once
//! that data type's records are stored, so a pass that was skipped or refused
//! leaves every cursor where it was, and the first pass after the reset reads
//! from there.
//!
//! Each hold of a window an hour long or more pages once, whichever instance
//! sees it first: one ERROR line ([`HOLD_ALERT`]), which the server's error
//! notification layer posts to the errors channel, claimed with a marker in
//! `usage_counters` ([`RequestBudget::claim_hold_alert`]).
//!
//! A shorter window lifts within a poll or two, so one such hold is logged at
//! info. A short window spent again and again starves wellness all the same,
//! so each is counted once into its budget's UTC day, and the one that brings
//! the day's to an hour pages, once that day
//! ([`RequestBudget::claim_short_holds_alert`], carnet#2131).

use std::collections::HashMap;
use std::time::Duration;

use dravr_enforme::error::{EnformeError, EnformeResult};
use dravr_equilibre_sync::SyncResult;
use pierre_providers::request_budget::{
    BudgetHold, RequestBudget, BACKGROUND_SHARE_PERCENT, ONE_HOUR,
};
use tracing::{error, info, warn};

use crate::sync_failure_notice::sync_pass_landed;

/// The stable start of every ERROR line a hold raises, of a long window or of
/// a day's short ones: what an alert or a log query counts on.
const HOLD_ALERT: &str = "Scheduled sync held";

/// The shortest spent window that pages on its own: a shorter one lifts within
/// a poll or two, before an athlete's wellness is noticeably late, and pages
/// only once its budget's short holds of the day add up to an hour.
const PAGED_HOLD_MIN_WINDOW: Duration = ONE_HOUR;

/// What one athlete's scheduled pass amounted to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PassOutcome {
    /// Every data type synced: the pass is stamped and its notice re-armed.
    Landed,
    /// Refused by the background share of its budget, or rate limited by the
    /// provider: nothing landed and nothing is the athlete's to act on, so
    /// nothing is stamped and nobody is told. The cursors stay where they
    /// were, and a later pass reads from them.
    Held,
    /// A data type failed and the sync logged why: nothing is stamped, and
    /// nobody is told. The result does not carry what failed, and what the
    /// sync folds into it includes expired credentials, which are never this
    /// notice's to tell (`health_sync_failure_is_told`): a guess could tell
    /// the athlete twice of one disconnect. A session-read pass is the one
    /// exception to the stamp: its stamp paces its six-hourly visit, so a
    /// failing session is not read on every poll.
    Failed,
    /// The pass ended on an error: reported as it always was.
    Errored,
}

/// Whether a budget refusal may explain `synced`: a pass that did not land,
/// or one refused as rate limited. A landed pass or another error never asks.
pub(super) fn may_be_held(synced: &EnformeResult<SyncResult>) -> bool {
    match synced {
        Ok(result) => !sync_pass_landed(result),
        Err(e) => matches!(e, EnformeError::RateLimited { .. }),
    }
}

/// What `synced` amounted to, `budget_held` saying whether the athlete's
/// budget read as held once it ended.
///
/// A result that did not land is a failure, whatever its status says: the
/// sync counts a data type it could not fetch or store in `records_errored`
/// and carries on with the next. A refused request ends the pass on
/// [`EnformeError::RateLimited`], which is held whether the budget or the
/// provider refused it.
pub(super) fn pass_outcome(synced: &EnformeResult<SyncResult>, budget_held: bool) -> PassOutcome {
    match synced {
        Ok(result) if sync_pass_landed(result) => PassOutcome::Landed,
        Ok(_) if budget_held => PassOutcome::Held,
        Ok(_) => PassOutcome::Failed,
        Err(EnformeError::RateLimited { .. }) => PassOutcome::Held,
        Err(_) => PassOutcome::Errored,
    }
}

/// One hold seen in a cycle: the budget that reads it, and how many athletes
/// it held.
struct Held {
    hold: BudgetHold,
    budget: RequestBudget,
    athletes: usize,
}

/// The holds one provider's cycle met, each by its spent window bucket, and
/// the budget of every athlete the cycle visited.
#[derive(Default)]
pub(super) struct HeldPasses {
    holds: HashMap<(String, String), Held>,
    visited: Vec<RequestBudget>,
}

impl HeldPasses {
    /// Whether `budget`'s background share for `provider` is spent, counting
    /// the athlete it was read for under that hold when it is. No budget, or
    /// one that cannot be read (logged), holds nothing: the pass then runs,
    /// each request admitted on its own.
    pub(super) async fn check(&mut self, budget: Option<&RequestBudget>, provider: &str) -> bool {
        let Some(budget) = budget else {
            return false;
        };
        let hold = match budget.background_hold(provider).await {
            Ok(Some(hold)) => hold,
            Ok(None) => return false,
            Err(e) => {
                warn!(provider, error = %e, "Could not read whether the request budget is held; the scheduled pass runs");
                return false;
            }
        };
        let key = (hold.key.clone(), hold.period.clone());
        self.holds
            .entry(key)
            .or_insert_with(|| Held {
                hold,
                budget: budget.clone(),
                athletes: 0,
            })
            .athletes += 1;
        true
    }

    /// Remember the budget of an athlete the cycle visited, so a hold met
    /// after their pass still counts them ([`Self::report`]).
    pub(super) fn visited(&mut self, budget: Option<&RequestBudget>) {
        self.visited.extend(budget.cloned());
    }

    /// Report every hold this cycle met for `provider`, as an ERROR line that
    /// pages or at info.
    ///
    /// What pages, once across every instance: the first sighting of a spent
    /// window an hour long or more, and the short window that brings its
    /// budget's spent ones of the day to an hour.
    ///
    /// A hold counts every athlete it holds now, those whose pass ran before
    /// the window was spent included: each visited athlete's budget is read
    /// again once the cycle ends, and only when it met a hold.
    pub(super) async fn report(self, provider: &str) {
        let Self { mut holds, visited } = self;
        let Some(backend) = holds.values().next().map(|held| held.hold.provider.clone()) else {
            return;
        };
        let mut now_held: HashMap<(String, String), usize> = HashMap::new();
        for budget in &visited {
            if let Ok(Some(hold)) = budget.background_hold(&backend).await {
                *now_held.entry((hold.key, hold.period)).or_default() += 1;
            }
        }
        for (key, held) in &mut holds {
            held.athletes = held.athletes.max(now_held.get(key).copied().unwrap_or(0));
        }
        for held in holds.into_values() {
            report_hold(provider, held).await;
        }
    }
}

/// Report one hold: one of an hour or more is paged once per spent window and
/// logged at info otherwise, a shorter one is counted into its day
/// ([`report_short_hold`]).
async fn report_hold(provider: &str, held: Held) {
    if held.hold.window < PAGED_HOLD_MIN_WINDOW {
        report_short_hold(provider, &held).await;
        return;
    }
    let Held {
        hold,
        budget,
        athletes,
    } = held;
    let key = hold.key.as_str();
    let until = hold.resets_at;
    let first = budget.claim_hold_alert(&hold).await.unwrap_or_else(|e| {
        // Paging twice beats a hold nobody hears of.
        warn!(provider, budget = key, error = %e, "Could not record the request budget hold's alert; paging it anyway");
        true
    });
    if !first {
        info!(provider, budget = key, held_athletes = athletes, held_until = %until, "Scheduled sync still held: the background share of its request budget is spent");
        return;
    }
    // Slack shows the message whole and only some of the fields, so the
    // message says everything; the provider and the budget come first, so
    // two holds never share the layer's dedup key (its first 80 characters).
    error!(
        provider,
        budget = key,
        held_athletes = athletes,
        held_until = %until,
        window_secs = hold.window.as_secs(),
        "{HOLD_ALERT}: {provider} {key} until {until}: the background share ({BACKGROUND_SHARE_PERCENT}%) of the request budget is spent, so the scheduled wellness sync is held (athletes held: {athletes}); their sync cursors are kept, and the first pass after the reset catches up"
    );
}

/// Report one hold of a window shorter than an hour: at info, or as the
/// day's one ERROR line when it brings its budget's short holds to an hour.
async fn report_short_hold(provider: &str, held: &Held) {
    let Held {
        hold,
        budget,
        athletes,
    } = held;
    let key = hold.key.as_str();
    let until = hold.resets_at;
    let hour_spent = budget.claim_short_holds_alert(hold).await.unwrap_or_else(|e| {
        warn!(provider, budget = key, error = %e, "Could not count a short hold of the request budget; it adds nothing to the day's");
        None
    });
    let Some(windows) = hour_spent else {
        info!(provider, budget = key, held_athletes = athletes, held_until = %until, "Scheduled sync held by a short window of its request budget; it lifts within a poll or two");
        return;
    };
    let minutes = hold.window.as_secs() / 60;
    // The provider and the budget come first, as in `report_hold`.
    error!(
        provider,
        budget = key,
        held_athletes = athletes,
        held_until = %until,
        window_secs = hold.window.as_secs(),
        spent_windows = windows,
        "{HOLD_ALERT}: {provider} {key} until {until}: the background share ({BACKGROUND_SHARE_PERCENT}%) of {windows} of its {minutes}-minute windows was spent today (UTC), an hour in all, so the scheduled wellness sync keeps being held (athletes held: {athletes}); their sync cursors are kept, and the first pass after each reset catches up"
    );
}

/// The budget an athlete's pass is counted in, and the holds of the cycle it
/// runs in.
pub(super) struct BudgetWatch<'a> {
    budget: Option<&'a RequestBudget>,
    held: &'a mut HeldPasses,
}

impl<'a> BudgetWatch<'a> {
    /// A pass counted in `budget` (`None` when it cannot be told), in a
    /// cycle whose holds are `held`.
    pub(super) const fn new(budget: Option<&'a RequestBudget>, held: &'a mut HeldPasses) -> Self {
        Self { budget, held }
    }

    /// Whether the pass's budget is held for `provider` once it ended,
    /// counted under the cycle's holds when it is.
    pub(super) async fn reads_held(self, provider: &str) -> bool {
        self.held.check(self.budget, provider).await
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use async_trait::async_trait;
    use dravr_enforme::models::connection::{ConnectedUser, ProviderCredentials};
    use dravr_enforme::models::cursor::{SyncBatch, SyncCursor};
    use dravr_enforme::models::webhook::{WebhookConfig, WebhookEvent};
    use dravr_enforme::traits::sync_provider::{DataType, SyncProvider};
    use dravr_equilibre_sync::{ContinuousMetricBatch, SyncStatus};
    use dravr_tronc::dates::Timestamp;
    use http::HeaderMap;
    use pierre_core::constants::rate_limits;
    use pierre_core::models::{
        StoredHealthMetrics, StoredRecoveryMetrics, StoredSleepSession, TenantId, UserOAuthToken,
    };
    use pierre_database::RepositoryRegistry;
    use pierre_providers::request_budget::{
        budget_counter_key, budget_period, ProviderRateLimiter, FIFTEEN_MINUTES, ONE_DAY,
        PLATFORM_SCOPE,
    };
    use pierre_test_support::db::create_test_db;
    use pierre_test_support::log_capture::capture_events;
    use tracing::Level;
    use uuid::Uuid;

    use super::super::sync_provider_users;
    use super::super::tests::{whoop_athlete, whoop_orchestrator, AdmitsEachRead};
    use super::*;
    use crate::delegated_wellness::DelegatedWellness;
    use crate::health_sync::{PierreSyncStorage, SyncCredentialRefresher};
    use crate::sync_failure_notice::SyncFailureNotices;

    fn sync_result(status: SyncStatus, records_errored: u32) -> SyncResult {
        SyncResult {
            status,
            provider: "intervals_icu".to_owned(),
            user_id: Uuid::new_v4().to_string(),
            records_created: 0,
            records_updated: 0,
            records_skipped: 0,
            records_errored,
            error_message: None,
            started_at: Timestamp::now(),
            completed_at: Some(Timestamp::now()),
        }
    }

    /// carnet#2112: a pass that ends `Ok` with a failed status or a data type
    /// in error is held when the budget reads as held, a failure otherwise,
    /// and never landed: landing it would stamp `last_sync`, and the
    /// athlete's wellness would read as fresh.
    #[test]
    fn a_failed_result_never_lands() {
        let failed = Ok(sync_result(SyncStatus::Failed, 3));
        assert!(
            may_be_held(&failed),
            "bug: a failed pass never asks the budget"
        );
        assert_eq!(
            pass_outcome(&failed, true),
            PassOutcome::Held,
            "bug: a failed pass of a held budget is not held"
        );
        assert_eq!(
            pass_outcome(&failed, false),
            PassOutcome::Failed,
            "bug: a failed pass of a budget with room is not a failure"
        );
        let errored = Ok(sync_result(SyncStatus::Completed, 1));
        assert_eq!(
            pass_outcome(&errored, false),
            PassOutcome::Failed,
            "bug: a data type that failed in a completed pass landed"
        );
        let landed = Ok(sync_result(SyncStatus::Completed, 0));
        assert!(!may_be_held(&landed), "bug: a landed pass asks the budget");
        assert_eq!(
            pass_outcome(&landed, true),
            PassOutcome::Landed,
            "bug: a landed pass did not land"
        );
    }

    /// dravr-enforme returns a refused request as an error: held, never
    /// reported to the athlete. Any other error is reported.
    #[test]
    fn a_rate_limited_error_is_held_and_any_other_is_reported() {
        let limited: EnformeResult<SyncResult> = Err(EnformeError::RateLimited {
            provider: "intervals_icu".to_owned(),
            retry_after_secs: 600,
        });
        assert!(
            may_be_held(&limited),
            "bug: a rate-limited pass never asks the budget"
        );
        assert_eq!(
            pass_outcome(&limited, true),
            PassOutcome::Held,
            "bug: a rate-limited pass of a held budget is not held"
        );
        assert_eq!(
            pass_outcome(&limited, false),
            PassOutcome::Held,
            "bug: a provider's rate limit is not held"
        );
        let other: EnformeResult<SyncResult> = Err(EnformeError::store("disk on fire"));
        assert!(!may_be_held(&other), "bug: another error asks the budget");
        assert_eq!(
            pass_outcome(&other, true),
            PassOutcome::Errored,
            "bug: another error is not reported"
        );
    }

    /// The refresher of a server whose every token is counted in `budget`.
    struct CountedIn(RequestBudget);

    #[async_trait]
    impl SyncCredentialRefresher for CountedIn {
        async fn valid_credentials(
            &self,
            _user_id: Uuid,
            _tenant_id: &str,
            _provider: &str,
        ) -> EnformeResult<Option<ProviderCredentials>> {
            Err(EnformeError::store(
                "this test's storage hands out no credentials",
            ))
        }

        async fn force_refresh(
            &self,
            _user_id: Uuid,
            _tenant_id: &str,
            _provider: &str,
        ) -> EnformeResult<Option<ProviderCredentials>> {
            Err(EnformeError::store("this test's storage refreshes nothing"))
        }

        async fn session_refused(&self, _token: &UserOAuthToken) {}

        async fn request_budget(
            &self,
            _user_id: Uuid,
            _tenant_id: TenantId,
            _provider: &str,
        ) -> Option<RequestBudget> {
            Some(self.0.clone())
        }

        async fn delegated_credentials(
            &self,
            _member: Uuid,
            _provider: &str,
        ) -> EnformeResult<Option<DelegatedWellness>> {
            Ok(None)
        }
    }

    /// carnet#2112: while the app's background day is spent, the cycle
    /// skips each athlete counted in it whole (no request asked, no
    /// `last_sync` stamped) and pages the hold exactly once, naming the
    /// provider, the budget, how many athletes it holds and until when, on
    /// this cycle and none after it (the marker that holds it to one page
    /// across instances is pinned in `pierre-providers`).
    #[tokio::test]
    async fn a_held_budget_skips_its_athletes_and_pages_once() {
        const APP: &str = "whoop-test-app";
        let db = create_test_db().await.unwrap();
        let repos = Arc::clone(db.repositories());
        let (first, first_tenant) = whoop_athlete(&repos).await;
        let (second, _) = whoop_athlete(&repos).await;
        let limiter = Arc::new(ProviderRateLimiter::new(
            Arc::clone(&repos.usage_counters),
            Arc::clone(&repos.provider_connections),
        ));
        let budget = RequestBudget::new(Arc::clone(&limiter), APP.to_owned(), None);
        let key = budget_counter_key("whoop", APP);
        let period = budget_period(Timestamp::now(), ONE_DAY);
        repos
            .usage_counters
            .increment_counter(
                PLATFORM_SCOPE,
                PLATFORM_SCOPE,
                &key,
                &period,
                i64::from(
                    rate_limits::WHOOP_DEFAULT_DAILY_RATE_LIMIT * BACKGROUND_SHARE_PERCENT / 100,
                ),
            )
            .await
            .unwrap();

        let admitted = Arc::new(Mutex::new(Vec::new()));
        let orchestrator = whoop_orchestrator(
            &repos,
            AdmitsEachRead {
                budget: budget.clone(),
                admitted: Arc::clone(&admitted),
            },
        );
        let storage = PierreSyncStorage::new(&repos);
        storage.set_credential_refresher(Arc::new(CountedIn(budget.clone())));
        let notices = SyncFailureNotices::new(Arc::clone(&repos.provider_connections), None);
        let athletes: Vec<ConnectedUser> = [first, second]
            .iter()
            .map(|id| ConnectedUser {
                user_id: id.to_string(),
                provider: "whoop".to_owned(),
                connected_at: Timestamp::now(),
                is_active: true,
            })
            .collect();

        let (log, guard) = capture_events();
        for _ in 0..2 {
            sync_provider_users(
                &orchestrator,
                &storage,
                &notices,
                &athletes,
                "whoop",
                Duration::from_secs(30),
            )
            .await;
        }
        drop(guard);

        assert!(
            admitted.lock().unwrap().is_empty(),
            "bug: a held athlete's pass still asked the budget"
        );
        let stamped = repos
            .oauth_tokens
            .get_provider_last_sync(first, first_tenant, "whoop")
            .await
            .unwrap();
        assert!(stamped.is_none(), "bug: a held pass stamped last_sync");
        let pages: Vec<_> = log
            .events()
            .into_iter()
            .filter(|event| event.level == Level::ERROR)
            .collect();
        assert_eq!(
            pages.len(),
            1,
            "bug: one hold must page exactly once: {pages:?}"
        );
        let message = pages[0].message().unwrap_or_default();
        assert!(message.starts_with(HOLD_ALERT), "{message}");
        for fact in [
            "whoop",
            key.as_str(),
            "athletes held: 2",
            "until",
            "cursors are kept",
        ] {
            assert!(
                message.contains(fact),
                "bug: the page does not say {fact}: {message}"
            );
        }
        let warned: Vec<_> = log
            .events()
            .into_iter()
            .filter(|event| {
                event.level == Level::WARN
                    && ["pierre_services", "dravr_enforme"]
                        .iter()
                        .any(|ours| event.target.starts_with(ours))
            })
            .collect();
        assert!(
            warned.is_empty(),
            "bug: a held cycle logged a warning: {warned:?}"
        );
    }

    /// Report the hold of the `index`th 15-minute bucket of one fixed UTC day
    /// for `budget`, counted under `key`, as a cycle that met it does.
    async fn report_quarter_hour(budget: &RequestBudget, key: &str, index: i64) {
        const DAY_START_MS: i64 = 20_000 * 86_400_000;
        let at = |quarter: i64| Timestamp::from_epoch_millis(DAY_START_MS + quarter * 900_000);
        let hold = BudgetHold {
            provider: "intervals_icu".to_owned(),
            key: key.to_owned(),
            window: FIFTEEN_MINUTES,
            period: budget_period(at(index).unwrap(), FIFTEEN_MINUTES),
            resets_at: at(index + 1).unwrap(),
        };
        let sighting = Held {
            hold,
            budget: budget.clone(),
            athletes: 3,
        };
        report_hold("intervals_icu", sighting).await;
    }

    /// carnet#2131: a 15-minute window spent over and over held the sync all
    /// day at info, so nobody was told. Three spent in a day page nothing,
    /// however often and by whichever instance each is met; the fourth pages
    /// once, saying how many and of what length, and no later one pages.
    #[tokio::test]
    async fn short_holds_page_once_when_the_day_adds_up_to_an_hour() {
        let db = create_test_db().await.unwrap();
        let repos = Arc::clone(db.repositories());
        let instance = || {
            let limiter = Arc::new(ProviderRateLimiter::new(
                Arc::clone(&repos.usage_counters),
                Arc::clone(&repos.provider_connections),
            ));
            RequestBudget::new(limiter, "271".to_owned(), None)
        };
        let (here, there) = (instance(), instance());
        let key = budget_counter_key("intervals_icu", "271");

        let (log, guard) = capture_events();
        let pages = || -> Vec<String> {
            log.events()
                .iter()
                .filter(|event| event.level == Level::ERROR)
                .map(|event| event.message().unwrap_or_default().to_owned())
                .collect()
        };
        for index in 0..3 {
            report_quarter_hour(&here, &key, index).await;
            report_quarter_hour(&here, &key, index).await;
            report_quarter_hour(&there, &key, index).await;
        }
        assert_eq!(
            pages(),
            Vec::<String>::new(),
            "bug: 45 minutes of short holds paged"
        );
        report_quarter_hour(&there, &key, 3).await;
        report_quarter_hour(&here, &key, 3).await;
        report_quarter_hour(&here, &key, 4).await;
        drop(guard);

        let pages = pages();
        assert_eq!(
            pages.len(),
            1,
            "bug: an hour of short holds must page exactly once: {pages:?}"
        );
        assert!(
            pages[0].starts_with(&format!("{HOLD_ALERT}: intervals_icu {key} ")),
            "bug: the page does not start with the provider and the budget: {}",
            pages[0]
        );
        for fact in ["4 of its 15-minute windows", "today", "athletes held: 3"] {
            assert!(
                pages[0].contains(fact),
                "bug: the page does not say {fact}: {}",
                pages[0]
            );
        }
    }

    /// The background share of a WHOOP app's day.
    fn whoop_background_day() -> i64 {
        i64::from(rate_limits::WHOOP_DEFAULT_DAILY_RATE_LIMIT * BACKGROUND_SHARE_PERCENT / 100)
    }

    /// Spend `value` of today's bucket under `key`.
    async fn spend(repos: &RepositoryRegistry, key: &str, value: i64) {
        repos
            .usage_counters
            .increment_counter(
                PLATFORM_SCOPE,
                PLATFORM_SCOPE,
                key,
                &budget_period(Timestamp::now(), ONE_DAY),
                value,
            )
            .await
            .unwrap();
    }

    /// A WHOOP stand-in whose sleep read asks `budget` twice, as two pages
    /// would, and ends on the rate limit dravr-enforme reports a refusal as.
    struct RefusedMidPass(RequestBudget);

    fn empty<T>(creds: &ProviderCredentials, data: &str) -> SyncBatch<T> {
        SyncBatch::empty(SyncCursor::new(creds.user_id.clone(), "whoop", data))
    }

    #[async_trait]
    impl SyncProvider for RefusedMidPass {
        fn name(&self) -> &'static str {
            "whoop"
        }

        fn supported_data_types(&self) -> &[DataType] {
            &[DataType::Sleep]
        }

        async fn fetch_sleep(
            &self,
            creds: &ProviderCredentials,
            _cursor: Option<&SyncCursor>,
        ) -> EnformeResult<SyncBatch<StoredSleepSession>> {
            for _ in 0..2 {
                self.0
                    .admit("whoop")
                    .await
                    .map_err(|e| EnformeError::RateLimited {
                        provider: "whoop".to_owned(),
                        retry_after_secs: e.retry_after_secs().unwrap_or(60),
                    })?;
            }
            Ok(empty(creds, "sleep"))
        }

        async fn fetch_recovery(
            &self,
            creds: &ProviderCredentials,
            _cursor: Option<&SyncCursor>,
        ) -> EnformeResult<SyncBatch<StoredRecoveryMetrics>> {
            Ok(empty(creds, "recovery"))
        }

        async fn fetch_health(
            &self,
            creds: &ProviderCredentials,
            _cursor: Option<&SyncCursor>,
        ) -> EnformeResult<SyncBatch<StoredHealthMetrics>> {
            Ok(empty(creds, "health"))
        }

        async fn fetch_continuous(
            &self,
            creds: &ProviderCredentials,
            _cursor: Option<&SyncCursor>,
        ) -> EnformeResult<SyncBatch<ContinuousMetricBatch>> {
            Ok(empty(creds, "continuous"))
        }

        async fn on_connected(
            &self,
            _creds: &ProviderCredentials,
            _webhook_url: &str,
        ) -> EnformeResult<()> {
            Ok(())
        }

        async fn on_disconnected(&self, _creds: &ProviderCredentials) -> EnformeResult<()> {
            Ok(())
        }

        fn webhook_config(&self) -> Option<WebhookConfig> {
            None
        }

        async fn validate_webhook(&self, _headers: &HeaderMap, _body: &[u8]) -> EnformeResult<()> {
            Ok(())
        }

        async fn parse_webhook(&self, _body: &[u8]) -> EnformeResult<Vec<WebhookEvent>> {
            Ok(Vec::new())
        }
    }

    /// carnet#2112: the day is spent during an athlete's pass, which the
    /// refusal ends. The pass is held, not landed: nothing is stamped, and
    /// the hold pages once, counting the athlete whose pass ran before it too.
    #[tokio::test]
    async fn a_pass_its_budget_refuses_mid_way_is_held_not_landed() {
        const APP: &str = "whoop-mid-pass-app";
        let db = create_test_db().await.unwrap();
        let repos = Arc::clone(db.repositories());
        let (early, early_tenant) = whoop_athlete(&repos).await;
        let (refused, refused_tenant) = whoop_athlete(&repos).await;
        let limiter = Arc::new(ProviderRateLimiter::new(
            Arc::clone(&repos.usage_counters),
            Arc::clone(&repos.provider_connections),
        ));
        let budget = RequestBudget::new(Arc::clone(&limiter), APP.to_owned(), None);
        let key = budget_counter_key("whoop", APP);
        // Room for the early athlete's two reads and the refused one's first.
        spend(&repos, &key, whoop_background_day() - 3).await;

        let orchestrator = whoop_orchestrator(&repos, RefusedMidPass(budget.clone()));
        let storage = PierreSyncStorage::new(&repos);
        storage.set_credential_refresher(Arc::new(CountedIn(budget.clone())));
        let notices = SyncFailureNotices::new(Arc::clone(&repos.provider_connections), None);
        let athletes: Vec<ConnectedUser> = [early, refused]
            .iter()
            .map(|id| ConnectedUser {
                user_id: id.to_string(),
                provider: "whoop".to_owned(),
                connected_at: Timestamp::now(),
                is_active: true,
            })
            .collect();

        let (log, guard) = capture_events();
        sync_provider_users(
            &orchestrator,
            &storage,
            &notices,
            &athletes,
            "whoop",
            Duration::from_secs(30),
        )
        .await;
        drop(guard);

        let tokens = &repos.oauth_tokens;
        let early_stamp = tokens.get_provider_last_sync(early, early_tenant, "whoop");
        assert!(
            early_stamp.await.unwrap().is_some(),
            "test setup: the early athlete's pass landed before the day was spent"
        );
        let refused_stamp = tokens.get_provider_last_sync(refused, refused_tenant, "whoop");
        assert!(
            refused_stamp.await.unwrap().is_none(),
            "bug: a pass the budget refused landed and stamped last_sync"
        );
        let pages: Vec<_> = log
            .events()
            .into_iter()
            .filter(|event| event.level == Level::ERROR)
            .collect();
        assert_eq!(pages.len(), 1, "bug: the hold did not page once: {pages:?}");
        let message = pages[0].message().unwrap_or_default();
        assert!(
            message.contains("athletes held: 2"),
            "bug: the page does not count every athlete the hold holds: {message}"
        );
        let warned: Vec<_> = log
            .events()
            .into_iter()
            .filter(|event| {
                event.level == Level::WARN && event.target.starts_with("pierre_services")
            })
            .collect();
        assert!(
            warned.is_empty(),
            "bug: a budget refusal logged a platform warning: {warned:?}"
        );
    }
}
