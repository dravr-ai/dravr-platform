// ABOUTME: One reader for "does Dravr credit itself on this athlete's workouts" — every writer of a provider workout asks it
// ABOUTME: True when the athlete left "Credit Dravr on my workouts" on; a preference that cannot be read is false

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Dravr's credit on the workouts it writes (carnet#2019).
//!
//! A workout Dravr writes to an athlete's provider calendar may carry
//! " · Dravr" at the end of its name. The athlete's own "Credit Dravr on my
//! workouts" preference decides it, on unless they turned it off in Settings,
//! and every writer reads it here so they all agree.
//!
//! The answer fails closed: a preference that cannot be read is logged and
//! reads as no credit, so a database fault never renames a workout the
//! athlete may have asked to keep plain.

use pierre_core::errors::AppResult;
use pierre_database::repositories::WorkoutPreferences;
use pierre_database::RepositoryRegistry;
use tracing::warn;
use uuid::Uuid;

/// Whether Dravr credits itself in the workout names it writes for `user_id`.
///
/// Their `credit_dravr` preference decides, on unless they turned it off.
/// Never fails: a read that errors is logged at warn and answers false.
pub async fn credits_dravr(repos: &RepositoryRegistry, user_id: Uuid) -> bool {
    let preferences = repos
        .workout_preferences
        .get_workout_preferences(user_id)
        .await;
    credit_chosen(preferences, user_id)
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

    async fn athlete() -> (Database, Uuid) {
        let db = create_test_db().await.unwrap();
        let (user_id, _) = create_athlete(db.repositories()).await.unwrap();
        (db, user_id)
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
    async fn an_athlete_who_chose_nothing_credits_dravr() {
        let (db, user_id) = athlete().await;

        assert!(
            credits_dravr(db.repositories(), user_id).await,
            "bug: an athlete with no choice stored gets no credit"
        );
    }

    #[tokio::test]
    async fn an_athlete_who_turned_it_off_gets_no_credit() {
        let (db, user_id) = athlete().await;
        let repos = db.repositories();
        choose(repos, user_id, false).await;

        assert!(
            !credits_dravr(repos, user_id).await,
            "bug: the credit stays on after the athlete turned it off"
        );
        choose(repos, user_id, true).await;
        assert!(
            credits_dravr(repos, user_id).await,
            "bug: the credit stays off after the athlete turned it back on"
        );
    }

    #[test]
    fn an_unreadable_preference_gives_no_credit() {
        let user_id = Uuid::new_v4();

        assert!(
            !credit_chosen(Err(AppError::database("preference unreadable")), user_id),
            "bug: an unreadable preference keeps the credit"
        );
        assert!(
            credit_chosen(Ok(WorkoutPreferences::default()), user_id),
            "bug: the default preference does not keep the credit"
        );
    }
}
