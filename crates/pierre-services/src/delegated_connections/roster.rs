// ABOUTME: The coach's coaching-platform roster, read through their own credential and cached ten minutes per coach
// ABOUTME: A cached roster that does not list an athlete is read once more, live, before anyone is refused for it
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # The coach's roster
//!
//! Every roster read of the link flow, the coach calendar paths and the
//! delegated reads goes through [`coach_roster`] or, to look one athlete up,
//! [`coach_roster_entry`].

use pierre_cache::{Cache, CacheKey, CacheResource};
use pierre_core::errors::AppResult;
use pierre_core::models::{RosterAthlete, TenantId};
use tracing::warn;
use uuid::Uuid;

use super::{coach_session, end_off_coach_roster, DelegationServices};
use crate::coach_platform::{CoachPlatform, RosterRead};

/// The athletes on the coach's `platform` roster, read through the coach's
/// own stored credential in `coach_tenant`.
///
/// Refused, with its reason, until the coach has a live connection of their
/// own whose account the platform accepts for a roster
/// ([`CoachPlatform::read_roster`]: a coach account whose email is the
/// coach's verified Dravr email) and has accepted the platform's current
/// notice where one is in force. The roster is cached for ten minutes per
/// coach, tenant and platform, and served from the cache only once the
/// platform says nothing is left to learn by reading it live
/// ([`CoachPlatform::serves_cached_roster`]). `refresh` reads it live too.
/// Only a roster read through a bound account is cached; the cache is
/// dropped whenever the coach's credential is stored anew or cleared
/// ([`forget_coach_roster`]).
///
/// A live read also ends every live link, proposed or confirmed, the coach
/// holds on the platform for an athlete the roster no longer lists, telling
/// both sides as [`super::end_off_roster`] does, before the roster is
/// returned: what the coach reads and what the member is asked agree. A
/// roster served from the cache ends nothing.
///
/// # Errors
///
/// Returns an invalid-input error carrying the refusal reason, the provider
/// error when the roster cannot be read, or a repository error.
pub async fn coach_roster(
    services: DelegationServices<'_>,
    platform: &dyn CoachPlatform,
    coach_user_id: Uuid,
    coach_tenant: TenantId,
    refresh: bool,
) -> AppResult<Vec<RosterAthlete>> {
    Ok(
        read_coach_roster(services, platform, coach_user_id, coach_tenant, refresh)
            .await?
            .athletes,
    )
}

/// `athlete_id`'s entry on the coach's `platform` roster, read under
/// `coach_tenant` as [`coach_roster`] reads it; `None` when the roster does
/// not list the athlete.
///
/// A roster served from the cache is read once more, live, before it
/// answers when it does not list the athlete, or lists them with an entry
/// `settles` does not take as final (a write reads access the platform did
/// not report again). So an athlete who has just made the coach's account
/// their coach, or let its apps reach their data, is never refused for the
/// ten minutes a roster stays cached. That live read ends what
/// [`coach_roster`]'s does.
///
/// # Errors
///
/// Returns the [`coach_roster`] errors.
pub async fn coach_roster_entry(
    services: DelegationServices<'_>,
    platform: &dyn CoachPlatform,
    coach_user_id: Uuid,
    coach_tenant: TenantId,
    athlete_id: &str,
    settles: fn(&RosterAthlete) -> bool,
) -> AppResult<Option<RosterAthlete>> {
    let roster = read_coach_roster(services, platform, coach_user_id, coach_tenant, false).await?;
    let live = roster.live;
    let entry = roster.entry(athlete_id);
    if live || entry.as_ref().is_some_and(settles) {
        return Ok(entry);
    }
    Ok(
        read_coach_roster(services, platform, coach_user_id, coach_tenant, true)
            .await?
            .entry(athlete_id),
    )
}

/// A coach's roster as one read returned it.
struct Roster {
    /// The athletes it lists.
    athletes: Vec<RosterAthlete>,
    /// Read live rather than served from the cache.
    live: bool,
}

impl Roster {
    /// `athlete_id`'s entry, if the roster lists them.
    fn entry(self, athlete_id: &str) -> Option<RosterAthlete> {
        self.athletes
            .into_iter()
            .find(|athlete| athlete.id == athlete_id)
    }
}

/// [`coach_roster`], saying whether the roster was read live.
async fn read_coach_roster(
    services: DelegationServices<'_>,
    platform: &dyn CoachPlatform,
    coach_user_id: Uuid,
    coach_tenant: TenantId,
    refresh: bool,
) -> AppResult<Roster> {
    let repos = services.repos;
    let (token, recorded_role) =
        coach_session(repos, platform, coach_user_id, coach_tenant).await?;
    let key = roster_cache_key(coach_user_id, coach_tenant, platform.backend());
    if !refresh && platform.serves_cached_roster(recorded_role) {
        match services.cache.get::<Vec<RosterAthlete>>(&key).await {
            Ok(Some(athletes)) => {
                return Ok(Roster {
                    athletes,
                    live: false,
                })
            }
            Ok(None) => {}
            Err(e) => warn!(
                user_id = %coach_user_id,
                provider = platform.backend(),
                error = %e,
                "Coach roster cache read failed; reading the roster live"
            ),
        }
    }

    let athletes = platform
        .read_roster(RosterRead {
            repos,
            purge: services.purge.as_ref(),
            registry: services.registry,
            coach_user_id,
            coach_tenant,
            token: &token,
            recorded_role,
        })
        .await?;
    end_off_coach_roster(
        repos,
        services.purge,
        services.notifications,
        platform,
        coach_user_id,
        coach_tenant,
        &athletes,
    )
    .await?;
    if let Err(e) = services
        .cache
        .set(
            &key,
            &athletes,
            CacheResource::ProviderRoster.recommended_ttl(),
        )
        .await
    {
        warn!(
            user_id = %coach_user_id,
            provider = platform.backend(),
            error = %e,
            "Coach roster cache write failed; the next read goes live"
        );
    }
    Ok(Roster {
        athletes,
        live: true,
    })
}

/// The key the coach's `backend` roster is cached under in `coach_tenant`.
#[must_use]
pub fn roster_cache_key(coach_user_id: Uuid, coach_tenant: TenantId, backend: &str) -> CacheKey {
    CacheKey::new(
        coach_tenant,
        coach_user_id,
        backend.to_owned(),
        CacheResource::ProviderRoster,
    )
}

/// Drop the roster cached for `coach_user_id`'s `backend` credential in
/// `coach_tenant`.
///
/// Called when the credential it was read through was stored anew (another
/// login or key, possibly to another account) or cleared.
///
/// Best-effort: a failure is logged, and the stale roster ages out with its
/// ten-minute lifetime.
pub async fn forget_coach_roster(
    cache: &Cache,
    coach_user_id: Uuid,
    coach_tenant: TenantId,
    backend: &str,
) {
    if let Err(e) = cache
        .invalidate(&roster_cache_key(coach_user_id, coach_tenant, backend))
        .await
    {
        warn!(
            user_id = %coach_user_id,
            provider = backend,
            error = %e,
            "Coach roster cache could not be dropped; it ages out on its own"
        );
    }
}
