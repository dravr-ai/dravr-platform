// ABOUTME: Whether a budget's background share is spent, read without taking a request, and the once-per-window alert marker
// ABOUTME: Lets a scheduled pass stand down before it spends anything, and lets exactly one instance page a spent hold

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Background holds (carnet#2112).
//!
//! A scheduled pass runs [`in_background`](super::in_background), so each of
//! its requests is admitted only while every window of its holder holds fewer
//! than [`BACKGROUND_SHARE_PERCENT`] of its budget. Once a window is spent at
//! that share every later request of the pass is refused until the window
//! resets, at midnight UTC for a day window. Running the pass anyway asks for
//! each request only to be refused, and the provider's sync logs each refused
//! data type as a failure.
//!
//! [`ProviderRateLimiter::background_hold`] reads the very windows a
//! background request would be taken from, at the same share and against the
//! same allowances, without taking anything: a reader that finds a window
//! spent knows the next request is refused, and until when. Only the windows
//! many athletes share are held this way, an OAuth app's, and the windows a
//! personal API key keeps of its own. A signed-in session's reads are counted
//! per athlete and logged where they are refused, so they hold nothing here.
//!
//! The hold lives in `usage_counters`, where the windows are counted, so every
//! instance reads the same hold and a restart forgets nothing. The alert a
//! hold raises is claimed once per window bucket in the same table
//! ([`ProviderRateLimiter::claim_hold_alert`]): a conditional increment that
//! lands for one caller only, whichever instance it runs on.

use std::time::Duration;

use dravr_tronc::dates::Timestamp;
use pierre_core::errors::AppResult;

use super::{
    bucket_bounds, budget_period, Holder, ProviderRateLimiter, BACKGROUND_SHARE_PERCENT,
    PLATFORM_SCOPE,
};

/// The `counter_key` of the marker that a hold of the windows counted under
/// `holder_key` was alerted on: one row per window bucket, holding one at most.
#[must_use]
fn hold_alert_counter_key(holder_key: &str) -> String {
    format!("{holder_key}:hold_alerted")
}

/// A window whose background share is spent: every background request
/// counted in it is refused until `resets_at`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BudgetHold {
    /// The provider the request is to, as its budget names it.
    pub provider: String,
    /// The `counter_key` of the spent window: an app's
    /// ([`super::budget_counter_key`]) or a personal API key's
    /// ([`super::api_key_counter_key`]).
    pub key: String,
    /// The spent window's length.
    pub window: Duration,
    /// The period label of the spent bucket ([`budget_period`]).
    pub period: String,
    /// When the spent bucket ends and the window takes requests again.
    pub resets_at: Timestamp,
}

impl ProviderRateLimiter {
    /// The window that refuses the next background request to `provider`
    /// counted for `holder`, read without taking one; `None` when every
    /// window still has room at the background share, and for a holder
    /// whose windows are one athlete's session reads.
    ///
    /// The windows are those [`Self::acquire_for`] takes a background request
    /// from, the detail walk's reservation included, each read against the
    /// allowance the take checks: a window holding its allowance or more
    /// refuses. When several do, the one that resets last is the hold, since
    /// no background request lands before it resets.
    ///
    /// # Errors
    /// A database error when a window cannot be read.
    pub(super) async fn background_hold(
        &self,
        provider: &str,
        holder: &Holder,
    ) -> AppResult<Option<BudgetHold>> {
        if !matches!(holder, Holder::App { .. } | Holder::ApiKey { .. }) {
            return Ok(None);
        }
        let now = Timestamp::now();
        let windows = self
            .task_windows(provider, holder, BACKGROUND_SHARE_PERCENT, true, now)
            .await?;
        let mut hold: Option<BudgetHold> = None;
        for window in &windows {
            let period = budget_period(now, window.budget.window);
            let spent = self
                .counters
                .get_counter(PLATFORM_SCOPE, PLATFORM_SCOPE, &window.key, &period)
                .await?
                .value;
            if spent < window.budget.allowance(window.share_percent) {
                continue;
            }
            let (_, end_ms) = bucket_bounds(now, window.budget.window);
            let resets_at = Timestamp::from_epoch_millis(end_ms).unwrap_or(now);
            // Two windows ending together (the last quarter hour of the day)
            // are held as the longer one: it is the one that was spent.
            if hold.as_ref().is_some_and(|held| {
                (held.resets_at.epoch_millis(), held.window) >= (end_ms, window.budget.window)
            }) {
                continue;
            }
            hold = Some(BudgetHold {
                provider: provider.to_owned(),
                key: window.key.clone(),
                window: window.budget.window,
                period,
                resets_at,
            });
        }
        Ok(hold)
    }

    /// Claim the one alert `hold` raises: `true` for the first caller, on any
    /// instance, for the spent bucket, `false` for every later one.
    ///
    /// # Errors
    /// A database error when the marker cannot be written.
    pub(super) async fn claim_hold_alert(&self, hold: &BudgetHold) -> AppResult<bool> {
        self.counters
            .increment_counter_below(
                PLATFORM_SCOPE,
                PLATFORM_SCOPE,
                &hold_alert_counter_key(&hold.key),
                &hold.period,
                1,
            )
            .await
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use pierre_core::constants::rate_limits;
    use pierre_core::errors::ErrorCode;
    use pierre_database::RepositoryRegistry;
    use pierre_test_support::db::create_test_db;

    use super::super::{
        api_key_counter_key, budget_counter_key, in_background, RequestBudget, FIFTEEN_MINUTES,
        ONE_DAY,
    };
    use super::*;

    /// A limiter counting in a fresh database's `usage_counters`.
    async fn limiter() -> (Arc<RepositoryRegistry>, Arc<ProviderRateLimiter>) {
        let db = create_test_db()
            .await
            .unwrap_or_else(|e| panic!("test db: {e}"));
        let repos = Arc::clone(db.repositories());
        let limiter = Arc::new(ProviderRateLimiter::new(
            Arc::clone(&repos.usage_counters),
            Arc::clone(&repos.provider_connections),
        ));
        (repos, limiter)
    }

    /// Add `value` to the `window` bucket under `key` now.
    async fn spend(repos: &RepositoryRegistry, key: &str, window: Duration, value: i64) {
        repos
            .usage_counters
            .increment_counter(
                PLATFORM_SCOPE,
                PLATFORM_SCOPE,
                key,
                &budget_period(Timestamp::now(), window),
                value,
            )
            .await
            .unwrap_or_else(|e| panic!("bug: the counter could not be spent: {e}"));
    }

    /// The `window` bucket's count under `key` now.
    async fn spent(repos: &RepositoryRegistry, key: &str, window: Duration) -> i64 {
        repos
            .usage_counters
            .get_counter(
                PLATFORM_SCOPE,
                PLATFORM_SCOPE,
                key,
                &budget_period(Timestamp::now(), window),
            )
            .await
            .map_or(-1, |counter| counter.value)
    }

    /// The background share of an Intervals.icu app's day with no grants
    /// counted: a quarter of the 8,000 minimum, 2,000 (carnet#2112).
    fn intervals_background_day() -> i64 {
        i64::from(rate_limits::INTERVALS_ICU_OAUTH_DAILY_MIN) * i64::from(BACKGROUND_SHARE_PERCENT)
            / 100
    }

    /// carnet#2112: the Intervals.icu app's day at its background share holds
    /// every scheduled pass of the app until midnight UTC. The peek says so
    /// without taking a request, exactly where a background admit is
    /// refused, and a request an athlete waits on is still admitted.
    #[tokio::test]
    async fn a_spent_background_day_holds_the_app_without_taking_a_request() {
        let (repos, limiter) = limiter().await;
        let budget = RequestBudget::new(Arc::clone(&limiter), "intervals-app".to_owned(), None);
        let key = budget_counter_key("intervals_icu", "intervals-app");

        spend(&repos, &key, ONE_DAY, intervals_background_day() - 1).await;
        assert_eq!(
            budget.background_hold("intervals_icu").await.ok(),
            Some(None),
            "bug: the day still had one background request and read as held"
        );
        assert!(
            in_background(budget.admit("intervals_icu")).await.is_ok(),
            "test setup: the last background request of the day is admitted"
        );
        let held = budget
            .background_hold("intervals_icu")
            .await
            .unwrap_or_else(|e| panic!("bug: the peek failed: {e}"))
            .unwrap_or_else(|| panic!("bug: a spent background day did not read as held"));
        assert_eq!(held.key, key, "bug: the hold is not the app's day window");
        assert_eq!(held.window, ONE_DAY, "bug: the hold is not the day's");
        assert_eq!(
            held.resets_at.epoch_millis() % 86_400_000,
            0,
            "bug: the day's hold does not end at midnight UTC: {}",
            held.resets_at
        );
        let refused = in_background(budget.admit("intervals_icu"))
            .await
            .map_err(|e| e.code);
        assert_eq!(
            refused,
            Err(ErrorCode::ExternalRateLimited),
            "bug: the peek reads held where a background admit is not refused"
        );

        // Reading the hold took nothing, however often it is read.
        for _ in 0..3 {
            assert!(
                budget.background_hold("intervals_icu").await.is_ok(),
                "bug: a repeated peek at a held day failed"
            );
        }
        assert_eq!(
            spent(&repos, &key, ONE_DAY).await,
            intervals_background_day(),
            "bug: reading the hold took requests from the day"
        );
        assert!(
            budget.admit("intervals_icu").await.is_ok(),
            "bug: a request an athlete waits on was held with the background"
        );
    }

    /// The hold is the refusing budget's, never the provider's: an athlete on
    /// a personal API key has windows of their own and keeps syncing while
    /// the app is held, and a key whose own day is spent is held alone.
    #[tokio::test]
    async fn an_app_hold_never_holds_a_personal_api_key() {
        let (repos, limiter) = limiter().await;
        let app = RequestBudget::new(Arc::clone(&limiter), "intervals-app".to_owned(), None);
        let key = RequestBudget::for_api_key(Arc::clone(&limiter), "i12345".to_owned());
        spend(
            &repos,
            &budget_counter_key("intervals_icu", "intervals-app"),
            ONE_DAY,
            intervals_background_day(),
        )
        .await;

        assert!(
            matches!(app.background_hold("intervals_icu").await, Ok(Some(_))),
            "test setup: the app's background day is spent"
        );
        assert_eq!(
            key.background_hold("intervals_icu").await.ok(),
            Some(None),
            "bug: the app's hold held an athlete counted on their own key"
        );

        let key_day = i64::from(rate_limits::INTERVALS_ICU_API_KEY_DAILY)
            * i64::from(BACKGROUND_SHARE_PERCENT)
            / 100;
        spend(
            &repos,
            &api_key_counter_key("intervals_icu", "i12345"),
            ONE_DAY,
            key_day,
        )
        .await;
        let held = key
            .background_hold("intervals_icu")
            .await
            .ok()
            .flatten()
            .unwrap_or_else(|| panic!("bug: a key whose own day is spent did not read as held"));
        assert_eq!(
            held.key,
            api_key_counter_key("intervals_icu", "i12345"),
            "bug: a key's hold is not its own window"
        );
    }

    /// When the short window and the day are both spent, the hold lasts until
    /// the later of the two resets: no background request lands before then.
    #[tokio::test]
    async fn the_hold_is_the_window_that_resets_last() {
        let (repos, limiter) = limiter().await;
        let budget = RequestBudget::new(Arc::clone(&limiter), "intervals-app".to_owned(), None);
        let key = budget_counter_key("intervals_icu", "intervals-app");
        spend(&repos, &key, FIFTEEN_MINUTES, 10_000).await;

        let short = budget
            .background_hold("intervals_icu")
            .await
            .ok()
            .flatten()
            .unwrap_or_else(|| panic!("bug: a spent short window did not read as held"));
        assert_eq!(
            short.window, FIFTEEN_MINUTES,
            "bug: a spent short window is not the hold"
        );

        spend(&repos, &key, ONE_DAY, intervals_background_day()).await;
        let day = budget
            .background_hold("intervals_icu")
            .await
            .ok()
            .flatten()
            .unwrap_or_else(|| panic!("bug: a spent day did not read as held"));
        assert_eq!(
            day.window, ONE_DAY,
            "bug: the hold ends before the day does"
        );
    }

    /// One alert per spent bucket across every instance: the first claim
    /// wins, every later one, from any instance sharing the database, loses.
    #[tokio::test]
    async fn a_hold_is_alerted_once_per_bucket_across_instances() {
        let (repos, limiter) = limiter().await;
        let other_instance = Arc::new(ProviderRateLimiter::new(
            Arc::clone(&repos.usage_counters),
            Arc::clone(&repos.provider_connections),
        ));
        let key = budget_counter_key("intervals_icu", "intervals-app");
        spend(&repos, &key, ONE_DAY, intervals_background_day()).await;
        let here = RequestBudget::new(Arc::clone(&limiter), "intervals-app".to_owned(), None);
        let there = RequestBudget::new(other_instance, "intervals-app".to_owned(), None);
        let hold = here
            .background_hold("intervals_icu")
            .await
            .ok()
            .flatten()
            .unwrap_or_else(|| panic!("test setup: the app's background day is spent"));

        assert_eq!(
            here.claim_hold_alert(&hold).await.ok(),
            Some(true),
            "bug: the first claim of a hold's alert lost"
        );
        assert_eq!(
            there.claim_hold_alert(&hold).await.ok(),
            Some(false),
            "bug: a second instance alerted the same hold"
        );
        assert_eq!(
            here.claim_hold_alert(&hold).await.ok(),
            Some(false),
            "bug: the same instance alerted the same hold twice"
        );
        assert_eq!(
            spent(&repos, &hold_alert_counter_key(&key), ONE_DAY).await,
            1,
            "bug: the alert marker holds more than one"
        );
    }
}
