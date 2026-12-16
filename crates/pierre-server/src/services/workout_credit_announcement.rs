// ABOUTME: The one-time notice that Dravr will end the workout names it writes with " · Dravr": who is owed which message
// ABOUTME: Swept over every active user by the shared announcement sweep, one fixed message per person and audience

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The workout credit announcement (carnet#2019).
//!
//! Everyone the credit on workout names concerns is told once, in their own
//! language, with a message the platform words itself:
//!
//! - an athlete with an intervals.icu calendar connected gets the athlete's
//!   message ([`KEY_PLATFORM_POST_ANNOUNCEMENT_WORKOUT_CREDIT`]), since that
//!   is the calendar whose workouts reach Zwift and from there Strava;
//! - a user who holds coach access gets the coach's message
//!   ([`KEY_HUMAN_COACH_ANNOUNCEMENT_WORKOUT_CREDIT`]), about the workouts
//!   Dravr writes to their athletes' calendars.
//!
//! A coach who is also an athlete with intervals.icu gets both: they say
//! different things, one about their own calendar, one about their
//! athletes'. How each is claimed, held and counted is the sweep's
//! ([`super::announcement`]).

use async_trait::async_trait;
use pierre_contremaitre::messaging_strings::{
    KEY_HUMAN_COACH_ANNOUNCEMENT_WORKOUT_CREDIT, KEY_PLATFORM_POST_ANNOUNCEMENT_WORKOUT_CREDIT,
};
use pierre_core::constants::oauth::providers as oauth_providers;
use pierre_core::errors::AppResult;
use pierre_core::models::{ConnectionStatus, TenantId, User};
use pierre_providers::backend_resolver::user_facing_name;
use pierre_services::plan_calendar_push::connected_calendars;
use uuid::Uuid;

use super::announcement::{Announcement, Message};
use crate::mcp::resources::ServerContext;
use crate::services::post_delivery::PostAthlete;

/// The athlete's message, then the coach's.
static MESSAGES: [Message; 2] = [
    Message {
        subject: "workout_credit",
        key: KEY_PLATFORM_POST_ANNOUNCEMENT_WORKOUT_CREDIT,
        dm_key: None,
        sent_count: "athletes_sent",
    },
    Message {
        subject: "workout_credit_coach",
        key: KEY_HUMAN_COACH_ANNOUNCEMENT_WORKOUT_CREDIT,
        dm_key: None,
        sent_count: "coaches_sent",
    },
];

/// The workout credit, as the sweep announces it.
pub(crate) struct WorkoutCredit;

#[async_trait]
impl Announcement for WorkoutCredit {
    fn name(&self) -> &'static str {
        "workout_credit"
    }

    fn messages(&self) -> &'static [Message] {
        &MESSAGES
    }

    async fn owed(
        &self,
        resources: &ServerContext,
        user: &User,
        person: PostAthlete,
    ) -> AppResult<Vec<&'static Message>> {
        let [athlete, coach] = &MESSAGES;
        let keeps = keeps_an_intervals_calendar(resources, person.tenant_id, user.id).await?;
        Ok([
            keeps.then_some(athlete),
            user.holds_coach_access().then_some(coach),
        ]
        .into_iter()
        .flatten()
        .collect())
    }
}

/// Whether `user_id` holds an intervals.icu connection under `tenant_id`
/// that writes a training calendar, as the plan push ranks them
/// ([`connected_calendars`]). A connection through a human coach's link
/// counts: Dravr writes that calendar too. A revoked one does not.
async fn keeps_an_intervals_calendar(
    resources: &ServerContext,
    tenant_id: TenantId,
    user_id: Uuid,
) -> AppResult<bool> {
    let connections = resources
        .common
        .repos
        .provider_connections
        .get_for_user(user_id, Some(tenant_id))
        .await?;
    let backends: Vec<&str> = connections
        .iter()
        .filter(|connection| connection.status != ConnectionStatus::Revoked)
        .map(|connection| connection.provider.as_str())
        .collect();
    Ok(
        connected_calendars(resources.fitness.provider_registry.as_ref(), &backends)
            .into_iter()
            .any(|backend| user_facing_name(backend) == oauth_providers::INTERVALS_ICU),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_audience_is_claimed_under_its_own_subject_and_words() {
        let [athlete, coach] = &MESSAGES;
        assert_ne!(
            athlete.subject, coach.subject,
            "bug: a coach who is also an athlete would be told only one message"
        );
        assert_ne!(
            athlete.key, coach.key,
            "bug: the athlete and the coach would read the same words"
        );
    }
}
