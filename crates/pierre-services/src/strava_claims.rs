// ABOUTME: A Strava push event saying a grant or an activity is gone, recorded until Strava itself was asked about it
// ABOUTME: One row per athlete, target and window, due at the window's end, so repeated events cost one check

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! What Strava's push events say is gone.
//!
//! Strava does not sign its push events, and it can deliver one late. An
//! event that an athlete withdrew their grant, or deleted an activity, is
//! therefore a reason to ask Strava, never a reason to erase. It is recorded
//! here as a row of `activity_write_intents`, and the resume sweep asks:
//! what Strava confirms is erased, what it says still stands is kept, and an
//! answer that says neither is asked for again later.
//!
//! **How often one athlete is checked.** A row is named by the athlete, what
//! the event says is gone and the window the event arrived in, on this
//! server's clock. Events inside one window add nothing to the row, which
//! falls due as the window ends: a check never runs on a window still
//! collecting events, so an event that arrives after a check opens a row of
//! its own and is never lost to the check before it.
//!
//! **How many can wait.** A deletion of an activity Dravr holds is always
//! recorded. One of an activity it does not hold matters only to a read that
//! is still to come, and at most [`MAX_UNHELD_DELETIONS`] of an athlete's
//! deletions wait beside it.

use std::time::Duration;

use dravr_tronc::dates::Timestamp;
use pierre_core::constants::oauth_providers::STRAVA;
use pierre_core::errors::AppResult;
use pierre_core::models::TenantId;
use pierre_database::repositories::ActivityWriteIntent;
use pierre_database::RepositoryRegistry;
use pierre_providers::backend_resolver::backend_pair_for;
use tracing::warn;
use uuid::Uuid;

/// The kind of a claim that the athlete withdrew their Strava grant.
pub const GRANT_WITHDRAWAL: &str = "confirm_grant_withdrawal";

/// The kind of a claim that the athlete deleted an activity on Strava.
pub const ACTIVITY_DELETION: &str = "confirm_activity_deletion";

/// The window a grant's withdrawal is collected over: one check of an
/// athlete's grant per window.
const WITHDRAWAL_WINDOW: Duration = Duration::from_mins(5);

/// The window an activity's deletion is collected over: one check of one
/// activity per window. Shorter than a grant's, since the deleted activity
/// is served until then.
const DELETION_WINDOW: Duration = Duration::from_mins(1);

/// The most deletions an athlete may have waiting when one of an activity
/// Dravr does not hold is recorded.
const MAX_UNHELD_DELETIONS: i64 = 20;

/// Record that a push event said the athlete withdrew their Strava grant.
///
/// # Errors
///
/// When the row cannot be written: nothing will ask Strava about it then.
pub async fn record_withdrawal(
    repos: &RepositoryRegistry,
    tenant_id: TenantId,
    user_id: Uuid,
    now: Timestamp,
) -> AppResult<()> {
    let claim = claim(GRANT_WITHDRAWAL, tenant_id, user_id, None, now);
    repos
        .activity_write_intents
        .record_write_intent(&claim)
        .await
}

/// Record that a push event said the athlete deleted `activity_id` on
/// Strava. Returns whether it is recorded: `false` when Dravr holds no copy
/// of it and [`MAX_UNHELD_DELETIONS`] of theirs already wait.
///
/// # Errors
///
/// When the waiting deletions cannot be counted or the row cannot be
/// written: nothing will ask Strava about it then.
pub async fn record_deletion(
    repos: &RepositoryRegistry,
    tenant_id: TenantId,
    user_id: Uuid,
    activity_id: &str,
    now: Timestamp,
) -> AppResult<bool> {
    if !is_held(repos, tenant_id, user_id, activity_id).await {
        let waiting = repos
            .activity_write_intents
            .count_write_intents(tenant_id, user_id, ACTIVITY_DELETION)
            .await?;
        if waiting >= MAX_UNHELD_DELETIONS {
            return Ok(false);
        }
    }
    let claim = claim(
        ACTIVITY_DELETION,
        tenant_id,
        user_id,
        Some(activity_id),
        now,
    );
    repos
        .activity_write_intents
        .record_write_intent(&claim)
        .await?;
    Ok(true)
}

/// Whether a copy of Strava's `activity_id` is cached under a key Strava's
/// activities are read under. A copy that cannot be read counts as held.
async fn is_held(
    repos: &RepositoryRegistry,
    tenant_id: TenantId,
    user_id: Uuid,
    activity_id: &str,
) -> bool {
    for key in backend_pair_for(STRAVA) {
        match repos
            .activity_cache
            .get_cached_activity(user_id, &tenant_id, &key, activity_id)
            .await
        {
            Ok(None) => {}
            Ok(Some(_)) => return true,
            Err(e) => {
                warn!(user_id = %user_id, source = %key, error = %e, "Strava claim: a copy could not be read; it counts as held");
                return true;
            }
        }
    }
    false
}

/// The row a claim of `kind` that arrived at `now` is recorded as, due when
/// its window ends. It names no write, so nothing but the claim's own check
/// can act on it.
fn claim(
    kind: &str,
    tenant_id: TenantId,
    user_id: Uuid,
    activity_id: Option<&str>,
    now: Timestamp,
) -> ActivityWriteIntent {
    let window = if kind == GRANT_WITHDRAWAL {
        WITHDRAWAL_WINDOW
    } else {
        DELETION_WINDOW
    };
    let window_ms = i64::try_from(window.as_millis()).unwrap_or(i64::MAX);
    let now_ms = now.epoch_millis();
    let window_ends_ms = now_ms
        .div_euclid(window_ms)
        .saturating_add(1)
        .saturating_mul(window_ms);
    let target = activity_id.unwrap_or("grant");
    ActivityWriteIntent {
        id: format!("{kind}:{tenant_id}:{user_id}:{STRAVA}:{target}:{window_ends_ms}"),
        tenant_id,
        user_id,
        provider: STRAVA.to_owned(),
        kind: kind.to_owned(),
        page_ids: activity_id.map(str::to_owned).into_iter().collect(),
        added_ids: Vec::new(),
        written_at_us: 0,
        purges_since_ms: now_ms,
        attested_before: Vec::new(),
        created_at_ms: now_ms,
        due_at_ms: window_ends_ms,
        attempts: 0,
    }
}

#[cfg(test)]
mod tests {
    use dravr_tronc::dates::Elapsed;
    use pierre_database::repositories::CLAIM_KIND_PREFIX;
    use pierre_test_support::db::create_test_db;
    use pierre_test_support::garmin::create_athlete;

    use super::*;

    /// The sweep tells a claim from a write and a deletion by its kind.
    #[test]
    fn both_kinds_read_as_claims() {
        for kind in [GRANT_WITHDRAWAL, ACTIVITY_DELETION] {
            assert!(
                kind.starts_with(CLAIM_KIND_PREFIX),
                "bug: {kind} would be settled as a walk step's write"
            );
        }
    }

    /// Events inside one window are one check, due as the window ends; an
    /// event of the next window is a check of its own.
    #[test]
    fn a_window_is_one_check_and_the_next_window_another() {
        let user_id = Uuid::new_v4();
        let tenant_id = TenantId::from_uuid(Uuid::new_v4());
        let at = |ms: i64| Timestamp::from_epoch_millis(ms).unwrap();
        let start = 1_800_000_000_000;
        let named = |ms: i64| claim(GRANT_WITHDRAWAL, tenant_id, user_id, None, at(ms));

        let first = named(start);
        assert_eq!(
            first.due_at_ms,
            start + 300_000,
            "bug: the check runs while its window still collects events"
        );
        assert_eq!(
            first.id,
            named(start + 299_999).id,
            "bug: two events of one window cost two checks"
        );
        assert_ne!(
            first.id,
            named(start + 300_000).id,
            "bug: an event after the check was due folded into it"
        );
    }

    /// Repeated events leave one row, and past the cap a deletion of an
    /// activity nobody holds adds none.
    #[tokio::test]
    async fn waiting_deletions_of_unheld_activities_are_bounded() {
        let db = create_test_db().await.unwrap();
        let repos = db.repositories();
        let (user_id, tenant_id) = create_athlete(repos).await.unwrap();
        let now = Timestamp::from_epoch_millis(1_800_000_000_000).unwrap();

        for _ in 0..3 {
            assert!(
                record_deletion(repos, tenant_id, user_id, "1", now)
                    .await
                    .unwrap(),
                "bug: a deletion under the cap was not recorded"
            );
        }
        for id in 2..=MAX_UNHELD_DELETIONS {
            assert!(
                record_deletion(repos, tenant_id, user_id, &id.to_string(), now)
                    .await
                    .unwrap(),
                "bug: deletion {id} was refused under the cap: repeats count twice"
            );
        }
        assert!(
            !record_deletion(repos, tenant_id, user_id, "9999", now)
                .await
                .unwrap(),
            "bug: an athlete's waiting deletions are unbounded"
        );

        let later = now + Elapsed::minutes(10);
        let due = repos
            .activity_write_intents
            .due_provider_claims(later.epoch_millis(), 2, 100)
            .await
            .unwrap();
        assert_eq!(due.len(), 2, "bug: one athlete fills a pass: {due:?}");
        assert!(
            repos
                .activity_write_intents
                .due_write_intents(i64::MAX, 100)
                .await
                .unwrap()
                .is_empty(),
            "bug: a claim is listed among the walk steps' writes"
        );
    }
}
