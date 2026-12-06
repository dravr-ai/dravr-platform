// ABOUTME: One reader for "does Dravr credit itself on this athlete's workouts" — every writer of a provider workout asks it
// ABOUTME: True only when the dravr_workout_credit flag arms the account and the athlete left the preference on; any read error is false

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Dravr's credit on the workouts it writes (carnet#2019).
//!
//! A workout Dravr writes to an athlete's provider calendar may carry
//! " · Dravr" at the end of its name. Two things decide it, both read here so
//! every writer agrees: the `dravr_workout_credit` feature flag, which keeps
//! the credit dark until athletes and coaches have been told, and the
//! athlete's own "Credit Dravr on my workouts" preference, on unless they
//! turned it off in Settings.
//!
//! The answer fails closed: a flag or a preference that cannot be read is
//! logged and reads as no credit, so a database fault never renames a
//! workout the athlete may have asked to keep plain.

use std::collections::HashMap;

use pierre_core::errors::AppResult;
use pierre_core::feature_flags::FeatureKey;
use pierre_core::models::TenantId;
use pierre_database::repositories::WorkoutPreferences;
use pierre_database::RepositoryRegistry;
use tracing::warn;
use uuid::Uuid;

/// Whether Dravr credits itself in the names of the workouts it writes for
/// `user_id`, signed in to `tenant_id`.
///
/// True only when the `dravr_workout_credit` flag resolves on for this
/// account (user override, then tenant default, then the compile default,
/// which is off) and the athlete's `credit_dravr` preference is on. The
/// preference is read only once the flag is on. Never fails: a read that
/// errors is logged at warn and answers false.
pub async fn credits_dravr(repos: &RepositoryRegistry, tenant_id: TenantId, user_id: Uuid) -> bool {
    let flags = repos
        .feature_flags
        .resolve_for_user(tenant_id.as_uuid(), user_id)
        .await;
    if !credit_armed(flags, tenant_id, user_id) {
        return false;
    }
    let preferences = repos
        .workout_preferences
        .get_workout_preferences(user_id)
        .await;
    credit_chosen(preferences, user_id)
}

/// Whether the resolved flag map arms the credit; an unreadable map does not.
fn credit_armed(
    flags: AppResult<HashMap<FeatureKey, bool>>,
    tenant_id: TenantId,
    user_id: Uuid,
) -> bool {
    match flags {
        Ok(flags) => flags
            .get(&FeatureKey::DravrWorkoutCredit)
            .copied()
            .unwrap_or_else(|| FeatureKey::DravrWorkoutCredit.default_enabled()),
        Err(e) => {
            warn!(%tenant_id, %user_id, error = %e, "Workout credit flag unreadable; no credit");
            false
        }
    }
}

/// Whether the athlete's preference keeps the credit; an unreadable one does not.
fn credit_chosen(preferences: AppResult<WorkoutPreferences>, user_id: Uuid) -> bool {
    match preferences {
        Ok(preferences) => preferences.credit_dravr,
        Err(e) => {
            warn!(%user_id, error = %e, "Workout credit preference unreadable; no credit");
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pierre_core::errors::AppError;
    use pierre_database::backends::factory::Database;
    use pierre_database::repositories::WorkoutPreferencesUpdate;
    use pierre_test_support::db::create_test_db;
    use pierre_test_support::garmin::create_athlete;

    async fn athlete() -> (Database, Uuid, TenantId) {
        let db = create_test_db().await.unwrap();
        let (user_id, tenant_id) = create_athlete(db.repositories()).await.unwrap();
        (db, user_id, tenant_id)
    }

    async fn arm_for_user(repos: &RepositoryRegistry, user_id: Uuid) {
        repos
            .feature_flags
            .set_user_override(user_id, FeatureKey::DravrWorkoutCredit, true, None)
            .await
            .unwrap();
    }

    async fn choose(repos: &RepositoryRegistry, user_id: Uuid, credit_dravr: bool) {
        repos
            .workout_preferences
            .set_workout_preferences(
                user_id,
                WorkoutPreferencesUpdate {
                    credit_dravr: Some(credit_dravr),
                },
            )
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn no_credit_while_the_flag_is_dark() {
        let (db, user_id, tenant_id) = athlete().await;
        let repos = db.repositories();

        // The preference is on by default, and stays on when chosen: the
        // flag alone keeps the credit off.
        assert!(
            !credits_dravr(repos, tenant_id, user_id).await,
            "bug: the credit is on while its flag is dark"
        );
        choose(repos, user_id, true).await;
        assert!(
            !credits_dravr(repos, tenant_id, user_id).await,
            "bug: the athlete's choice alone turned the credit on"
        );
    }

    #[tokio::test]
    async fn an_armed_athlete_who_chose_nothing_credits_dravr() {
        let (db, user_id, tenant_id) = athlete().await;
        let repos = db.repositories();
        arm_for_user(repos, user_id).await;

        assert!(
            credits_dravr(repos, tenant_id, user_id).await,
            "bug: an armed athlete with no choice stored gets no credit"
        );
    }

    #[tokio::test]
    async fn an_armed_athlete_who_turned_it_off_gets_no_credit() {
        let (db, user_id, tenant_id) = athlete().await;
        let repos = db.repositories();
        arm_for_user(repos, user_id).await;
        choose(repos, user_id, false).await;

        assert!(
            !credits_dravr(repos, tenant_id, user_id).await,
            "bug: the credit stays on after the athlete turned it off"
        );
    }

    #[tokio::test]
    async fn a_tenant_default_arms_every_athlete_in_it() {
        let (db, user_id, tenant_id) = athlete().await;
        let repos = db.repositories();
        repos
            .feature_flags
            .set_tenant_default(
                tenant_id.as_uuid(),
                FeatureKey::DravrWorkoutCredit,
                true,
                None,
            )
            .await
            .unwrap();

        assert!(
            credits_dravr(repos, tenant_id, user_id).await,
            "bug: the tenant default did not arm its athlete"
        );
        // A user override off wins over the tenant default.
        repos
            .feature_flags
            .set_user_override(user_id, FeatureKey::DravrWorkoutCredit, false, None)
            .await
            .unwrap();
        assert!(
            !credits_dravr(repos, tenant_id, user_id).await,
            "bug: the tenant default beat the user's own override"
        );
    }

    #[test]
    fn an_unreadable_flag_or_preference_gives_no_credit() {
        let tenant_id = TenantId::generate();
        let user_id = Uuid::new_v4();

        assert!(
            !credit_armed(
                Err(AppError::database("flags unreadable")),
                tenant_id,
                user_id
            ),
            "bug: an unreadable flag map arms the credit"
        );
        assert!(
            !credit_chosen(Err(AppError::database("preference unreadable")), user_id),
            "bug: an unreadable preference keeps the credit"
        );
    }

    #[test]
    fn a_flag_map_without_the_key_falls_back_to_dark() {
        let tenant_id = TenantId::generate();
        let user_id = Uuid::new_v4();

        assert!(
            !credit_armed(Ok(HashMap::new()), tenant_id, user_id),
            "bug: a map without the key arms the credit, whose default is off"
        );
        assert!(
            credit_armed(
                Ok(HashMap::from([(FeatureKey::DravrWorkoutCredit, true)])),
                tenant_id,
                user_id
            ),
            "bug: the armed key is not read"
        );
        assert!(
            credit_chosen(Ok(WorkoutPreferences::default()), user_id),
            "bug: the default preference does not keep the credit"
        );
    }
}
