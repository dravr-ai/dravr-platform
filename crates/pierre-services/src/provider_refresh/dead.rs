// ABOUTME: The athlete's dead provider connections: flagged, with nothing serving the provider in their place
// ABOUTME: What a turn tells the model about them, which is never what it tells it about a sync that is only late

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Dead connections, as a chat turn sees them.
//!
//! A provider whose sign-in died is not a provider whose sync is late: no
//! read and no wait brings its data back, only the athlete signing in again.
//! Its age says nothing of it either, since a connection flagged an hour ago
//! still reads as fresh. So it is told apart by the connection's own status,
//! and the model is told something else about it ([`dead_connection_hint`]).

use std::fmt::Write as _;

use dravr_tronc::dates::civil_clock::clock_date;
use dravr_tronc::dates::{Timestamp, Zone};
use pierre_core::models::{
    connection_needs_reauth, ProviderConnection, ProviderFreshness, TenantId,
};
use pierre_database::RepositoryRegistry;
use pierre_providers::backend_resolver::{mirror_backend_for, serving_backends, user_facing_name};
use pierre_providers::registry::ProviderRegistry;
use tracing::warn;
use uuid::Uuid;

/// A provider the athlete must sign in to again before any of its data
/// arrives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeadConnection {
    /// The flagged backend a reconnect is minted for.
    pub backend: String,
    /// When the connection was flagged, when that is known.
    pub flagged_at: Option<Timestamp>,
}

impl DeadConnection {
    /// The provider as the athlete knows it.
    #[must_use]
    pub fn provider(&self) -> &str {
        user_facing_name(&self.backend)
    }

    /// Whether `backend` is a half of this provider.
    #[must_use]
    pub fn names(&self, backend: &str) -> bool {
        self.provider() == user_facing_name(backend)
    }
}

/// The athlete's dead provider connections in `tenant_id`, one per provider,
/// the last one flagged first.
///
/// A provider is dead when one of the backends that can serve it is flagged
/// (`needs_reauth` or revoked) and nothing serves it in that backend's place.
/// A dead session beside a live grant is not one: the grant keeps the
/// provider syncing, and it has a wording of its own. Nor is a dead grant
/// beside a live session, nor a provider the athlete's human coach reads for
/// them. A row or a link that cannot be read counts as serving, so the
/// athlete is never sent to reconnect on a guess.
pub async fn dead_connections(
    repos: &RepositoryRegistry,
    registry: &ProviderRegistry,
    user_id: Uuid,
    tenant_id: TenantId,
) -> Vec<DeadConnection> {
    let connections = match repos
        .provider_connections
        .get_for_user(user_id, Some(tenant_id))
        .await
    {
        Ok(connections) => connections,
        Err(e) => {
            warn!(%user_id, error = %e, "could not read the connections; none is treated as dead");
            return Vec::new();
        }
    };
    let mut dead: Vec<DeadConnection> = Vec::new();
    for connection in connections.iter().filter(|c| c.status.requires_reauth()) {
        let backends = serving_backends(&connection.provider);
        if !backends.contains(&connection.provider)
            || !registry.is_supported(&connection.provider)
            || dead.iter().any(|known| known.names(&connection.provider))
            || served_by_another(repos, &connections, user_id, tenant_id, &backends).await
        {
            continue;
        }
        dead.push(reconnect_of(&connections, &connection.provider));
    }
    dead.sort_by(|a, b| {
        b.flagged_at
            .cmp(&a.flagged_at)
            .then_with(|| a.backend.cmp(&b.backend))
    });
    dead
}

/// Whether one of `backends` serves the provider although another of them is
/// flagged: one held and not flagged, or, for a provider the athlete holds no
/// credential of, the link their human coach reads it through. A credential
/// of their own, dead or not, keeps that link from being read.
async fn served_by_another(
    repos: &RepositoryRegistry,
    connections: &[ProviderConnection],
    user_id: Uuid,
    tenant_id: TenantId,
    backends: &[String],
) -> bool {
    let mut holds_credential = false;
    for backend in backends {
        let held = !matches!(
            repos
                .oauth_tokens
                .get_token(user_id, tenant_id, backend)
                .await,
            Ok(None)
        );
        if held && !connection_needs_reauth(connections, backend) {
            return true;
        }
        holds_credential |= held;
    }
    if holds_credential {
        return false;
    }
    for backend in backends {
        if !matches!(
            repos
                .delegated_connections
                .find_active_for_member(user_id, tenant_id, backend)
                .await,
            Ok(None)
        ) {
            return true;
        }
    }
    false
}

/// The dead connection of `provider`'s pair: its flagged session when it has
/// one, since a session is what the athlete signs in to first, else `provider`
/// itself.
fn reconnect_of(connections: &[ProviderConnection], provider: &str) -> DeadConnection {
    let flagged = |backend: &str| {
        connections
            .iter()
            .find(|c| c.provider == backend && c.status.requires_reauth())
    };
    let connection = mirror_backend_for(user_facing_name(provider))
        .and_then(flagged)
        .or_else(|| flagged(provider));
    DeadConnection {
        backend: connection.map_or(provider, |c| &c.provider).to_owned(),
        flagged_at: connection.and_then(|c| c.status_changed_at),
    }
}

/// What the model is told about the athlete's dead connections, or `None`
/// when there is none.
///
/// Says which provider is disconnected and the day its data stops, on the
/// athlete's calendar (`zone`): the last sync `freshness` records for it, else
/// the day it was flagged. Never the directive of a late sync
/// ([`super::UNREAD_PROVIDER_DIRECTIVE`]), which keeps quiet about a state
/// that passes on its own, and never to read it again. `prompt_shown` says
/// whether the platform puts the reconnect prompt under this reply; it goes
/// to the athlete alone, so a room or another caller's turn has none.
#[must_use]
pub fn dead_connection_hint(
    dead: &[DeadConnection],
    freshness: &[ProviderFreshness],
    zone: &Zone,
    prompt_shown: bool,
) -> Option<String> {
    if dead.is_empty() {
        return None;
    }
    let mut hint = String::from(
        "Disconnected providers — the sign-in is dead, and none of their data arrives until the \
         athlete signs in again, whatever an earlier section lists as connected:\n",
    );
    for connection in dead {
        let stopped = freshness
            .iter()
            .filter(|pf| connection.names(&pf.provider))
            .filter_map(|pf| pf.last_sync_at)
            .max()
            .or(connection.flagged_at)
            .map_or_else(
                || "its data has stopped".to_owned(),
                |at| format!("its data stopped on {}", clock_date(at, zone)),
            );
        let _ = writeln!(hint, "- {}: {stopped}", connection.provider());
    }
    hint.push_str(
        "\nNo tool call brings this data back: do not call tools to check whether a disconnected \
         provider answers, and never retry one that says it is not connected. Other providers \
         answer as usual. What you hold from a disconnected provider ends on that date: never \
         present it as current, never coach around the gap as if nothing happened since, and do \
         not ask the athlete to describe or paste the sessions it would have held. When the \
         answer depends on data after that date, say in one sentence which provider is \
         disconnected and since when, and stop there.",
    );
    hint.push_str(if prompt_shown {
        " The platform shows the reconnect prompt with its sign-in link under your reply itself: \
         write no link and do not call `connect_provider` for it."
    } else {
        " This reply carries no reconnect prompt: the athlete signs in again from their \
         connections in Dravr."
    });
    Some(hint)
}

#[cfg(test)]
mod tests {
    use dravr_tronc::dates::civil_clock::resolve_zone;
    use dravr_tronc::dates::{Elapsed, Timestamp};
    use pierre_core::models::{DataFreshness, ProviderFreshness};

    use super::{dead_connection_hint, DeadConnection};
    use crate::provider_refresh::{RefreshService, UNREAD_PROVIDER_DIRECTIVE};

    fn at(rfc3339: &str) -> Timestamp {
        rfc3339.parse().expect("a valid instant")
    }

    fn dead_garmin() -> DeadConnection {
        DeadConnection {
            backend: "sciotte_garmin".to_owned(),
            flagged_at: Some(at("2026-11-24T21:45:00Z")),
        }
    }

    fn synced(provider: &str, last_sync: Timestamp) -> ProviderFreshness {
        ProviderFreshness {
            provider: provider.to_owned(),
            last_sync_at: Some(last_sync),
            freshness: DataFreshness::from_last_sync(Some(last_sync)),
        }
    }

    /// A dead connection is not a late sync: the hint says it is disconnected
    /// and since when, never that the model should read it again or keep it
    /// quiet, which is what the late-sync directive orders.
    #[test]
    fn a_dead_connection_is_never_told_as_a_late_sync() {
        let hint = dead_connection_hint(&[dead_garmin()], &[], &resolve_zone(None), true)
            .expect("a dead connection yields a hint");

        assert!(
            hint.contains("- garmin: its data stopped on 2026-11-24"),
            "{hint}"
        );
        assert!(!hint.contains("sciotte"), "{hint}");
        assert!(!hint.contains("get_activities"), "{hint}");
        assert!(!hint.contains(UNREAD_PROVIDER_DIRECTIVE), "{hint}");
        assert!(
            hint.contains("The platform shows the reconnect prompt"),
            "{hint}"
        );
    }

    /// The date is the athlete's: a sync at 21:30 in Montreal is the next day
    /// in UTC. The last sync of the provider wins over the day it was flagged,
    /// whichever half of the pair recorded it.
    #[test]
    fn the_data_stops_on_the_athletes_date_of_the_last_sync() {
        let hint = dead_connection_hint(
            &[dead_garmin()],
            &[
                synced("garmin", at("2026-10-01T12:00:00Z")),
                synced("sciotte_garmin", at("2026-11-21T02:30:00Z")),
                synced("strava", at("2026-11-30T02:30:00Z")),
            ],
            &resolve_zone(Some("America/Toronto")),
            true,
        )
        .expect("a dead connection yields a hint");

        assert!(
            hint.contains("- garmin: its data stopped on 2026-11-20"),
            "{hint}"
        );
    }

    /// A room, or another caller's turn, shows no prompt, so the model is not
    /// told one is shown.
    #[test]
    fn a_turn_without_the_prompt_is_not_told_one_is_shown() {
        let hint = dead_connection_hint(&[dead_garmin()], &[], &resolve_zone(None), false)
            .expect("a dead connection yields a hint");

        assert!(!hint.contains("The platform shows"), "{hint}");
        assert!(hint.contains("carries no reconnect prompt"), "{hint}");
    }

    /// No dead connection, no hint: a late sync keeps its own.
    #[test]
    fn a_late_sync_keeps_its_own_hint() {
        assert!(dead_connection_hint(&[], &[], &resolve_zone(None), true).is_none());
        let late = [synced("strava", Timestamp::now() - Elapsed::hours(5))];
        let hint = RefreshService::build_agent_hint(&late).expect("a five-hour-old sync is stale");
        assert!(hint.contains("get_activities"), "{hint}");
        assert!(hint.ends_with(UNREAD_PROVIDER_DIRECTIVE), "{hint}");
    }
}
