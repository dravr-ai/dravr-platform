// ABOUTME: A deletion of an activity recorded before it starts, cleared once both stores agree, re-run by the resume sweep otherwise
// ABOUTME: One row per kind and target, so a re-run of the same deletion finds its own row and adds none (carnet#2034)

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Deletions owed to the activity store (carnet#2034).
//!
//! An activity's deletion commits in two stores: the platform's rows go in
//! one transaction, and barrage's record after it. A failure between them,
//! or a crash, leaves the record without the rows that named it, and with
//! the cached row gone nothing the athlete sees can ask for it again; a
//! Strava delete whose every redelivery failed is lost the same way. So the
//! deletion is recorded first, as a row of `activity_write_intents` of kind
//! [`ERASE`], and cleared once both stores agree. A row still standing past
//! its grace is re-run by the resume sweep, which calls the same deletion
//! again: re-running one is safe, each part finding what the last run left.
//! An owed deletion is never given up: past the sweep's attempt cap it is
//! reported and still retried, since dropping it is the disagreement this
//! exists to end.
//!
//! A Strava delete whose session copy could not be read is owed as
//! [`ERASE_STRAVA_COPY`]: the sweep reads the copy again and erases it only
//! when it is Strava's, since the bare mirror key can hold another service's
//! row under the same id.
//!
//! An athlete's delete of a file they uploaded is not owed: they may upload
//! the same file again, under the same id, and a re-run would take that
//! upload; their delete reports its failure to them instead.
//!
//! The row's id is its kind and target, and recording an id already held
//! changes nothing, so the sweep's re-run never adds a second row and the
//! row's attempts keep counting.

use dravr_tronc::dates::Timestamp;
use pierre_core::errors::AppResult;
use pierre_core::models::TenantId;
use pierre_database::repositories::ActivityWriteIntent;
use pierre_database::RepositoryRegistry;
use tracing::warn;
use uuid::Uuid;

/// The kind of an owed [`LiveActivityStore::erase`]: the provider deleted
/// the activity, and no later read brings it back.
///
/// [`LiveActivityStore::erase`]: crate::live_activities::LiveActivityStore::erase
pub const ERASE: &str = "erase";

/// The kind of an owed erase of a mirror key's copy of a Strava activity,
/// whose copy could not be read when Strava's delete arrived: erased only
/// once the copy reads as Strava's.
pub const ERASE_STRAVA_COPY: &str = "erase_strava_copy";

/// How long after a deletion was recorded the sweep leaves it to the call
/// that recorded it: far past any one deletion's own time.
const GRACE_MS: i64 = 120_000;

/// Whether `kind` names an owed deletion rather than a walk step's write.
#[must_use]
pub fn is_deletion(kind: &str) -> bool {
    kind == ERASE || kind == ERASE_STRAVA_COPY
}

/// The one id a deletion of `kind` of `provider`'s `activity_id` for the
/// athlete is recorded under.
fn intent_id(
    kind: &str,
    tenant_id: TenantId,
    user_id: Uuid,
    provider: &str,
    activity_id: &str,
) -> String {
    format!("{kind}:{tenant_id}:{user_id}:{provider}:{activity_id}")
}

/// Record the deletion of `kind` of `provider`'s `activity_id` for the
/// athlete before it starts, and return its id. A deletion already recorded
/// is left as it stands.
///
/// # Errors
///
/// When the row cannot be written: the deletion must not start then, or a
/// failure part-way would leave nothing to re-run it.
pub async fn record(
    repos: &RepositoryRegistry,
    kind: &str,
    tenant_id: TenantId,
    user_id: Uuid,
    provider: &str,
    activity_id: &str,
) -> AppResult<String> {
    let id = intent_id(kind, tenant_id, user_id, provider, activity_id);
    let now = Timestamp::now();
    let now_ms = now.epoch_millis();
    repos
        .activity_write_intents
        .record_write_intent(&ActivityWriteIntent {
            id: id.clone(),
            tenant_id,
            user_id,
            provider: provider.to_owned(),
            kind: kind.to_owned(),
            page_ids: vec![activity_id.to_owned()],
            added_ids: Vec::new(),
            written_at_us: now.epoch_micros(),
            purges_since_ms: now_ms,
            attested_before: Vec::new(),
            created_at_ms: now_ms,
            due_at_ms: now_ms.saturating_add(GRACE_MS),
            attempts: 0,
        })
        .await?;
    Ok(id)
}

/// Clear the deletion `id` once both stores agree. A row that cannot be
/// cleared is re-run by the sweep, which finds nothing left to delete.
pub(crate) async fn clear(repos: &RepositoryRegistry, tenant_id: TenantId, id: &str) {
    if let Err(e) = repos
        .activity_write_intents
        .clear_write_intent(tenant_id, id)
        .await
    {
        warn!(intent = id, error = %e, "a finished deletion's record could not be cleared; the sweep re-runs it, finding nothing left");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pierre_test_support::db::create_test_db;
    use pierre_test_support::garmin::create_athlete;

    /// Recording a deletion already recorded adds no row and keeps the first
    /// one's attempts and due time, so a sweep's re-run never resets the
    /// count that gives a hopeless deletion up.
    #[tokio::test]
    async fn recording_an_owed_deletion_again_keeps_the_one_row() {
        let db = create_test_db().await.unwrap();
        let repos = db.repositories();
        let (user_id, tenant_id) = create_athlete(repos).await.unwrap();

        let first = record(repos, ERASE, tenant_id, user_id, "strava", "77770301")
            .await
            .unwrap();
        repos
            .activity_write_intents
            .postpone_write_intent(tenant_id, &first, 42)
            .await
            .unwrap();
        let second = record(repos, ERASE, tenant_id, user_id, "strava", "77770301")
            .await
            .unwrap();

        assert_eq!(
            first, second,
            "bug: one deletion was recorded under two ids"
        );
        let owed = repos
            .activity_write_intents
            .due_write_intents(i64::MAX, 100)
            .await
            .unwrap();
        assert_eq!(owed.len(), 1, "bug: a re-record added a row: {owed:?}");
        assert_eq!(
            (owed[0].attempts, owed[0].due_at_ms),
            (1, 42),
            "bug: a re-record reset the attempts or the due time"
        );
    }
}
