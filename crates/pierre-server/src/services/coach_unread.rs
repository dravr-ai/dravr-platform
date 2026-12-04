// ABOUTME: The coach's athletes with words unread in their one-athlete room: the one source of the « Mes athlètes » badge
// ABOUTME: Read by GET /api/coach/unread; the room rule, the consent rule and the read marker each come from their single source

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The coach's unread athletes (carnet#1988).
//!
//! An athlete counts when their one-athlete room
//! ([`solo_athletes_coached_by`], the one rule of a coach's room with one
//! athlete) holds at least one of their own words — whatever surface they
//! wrote it on, a connected Telegram or WhatsApp room included — that the
//! coach may read by the room's one consent rule
//! ([`readable_room_keys`]) and that is newer than the coach's read marker on
//! their own copy of the room. The agent's replies and rooms with several
//! athletes are not counted. No sharing state is asked here: an athlete
//! counts exactly when the consent rule lets the coach read their words, so
//! the badge never names the author of words the room withholds from the
//! coach. Each athlete counts once.
//!
//! A room the coach never opened has no copy and so no marker: all of it is
//! unread. The answer names, per athlete, the room to open
//! (`POST /api/chat/groups/{group_id}/room`), so a tap always lands where
//! reading clears the count.

use std::collections::HashSet;

use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::groups::CoachingGroup;
use pierre_database::repositories::AthleteRoom;
use pierre_database::RepositoryRegistry;
use pierre_services::coached_athlete::solo_athletes_coached_by;
use pierre_services::member_reads::{readable_room_keys, Reader};
use serde::Serialize;
use uuid::Uuid;

/// One athlete with words the coach has not read, and the room that holds
/// them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UnreadAthlete {
    /// The athlete.
    pub user_id: Uuid,
    /// The room to open: the one with the athlete's newest unread words.
    pub group_id: Uuid,
}

/// What the « Mes athlètes » badge shows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CoachUnread {
    /// How many athletes have words the coach has not read.
    pub unread_athletes: usize,
    /// Those athletes, the newest unread words first.
    pub athletes: Vec<UnreadAthlete>,
}

/// The athletes of `coach`'s one-athlete rooms among `groups` with words the
/// coach has not read.
///
/// `groups` are the coach's verified roster groups: every transcript read
/// below is keyed on them, as every room read is.
///
/// # Errors
///
/// The repository errors of the group, member, read-key and transcript
/// reads.
pub async fn unread_athletes(
    repos: &RepositoryRegistry,
    coach: Uuid,
    groups: &[CoachingGroup],
) -> AppResult<CoachUnread> {
    let ids: HashSet<Uuid> = groups.iter().map(|group| group.id).collect();
    let mut rooms = Vec::new();
    for (group_id, athlete) in solo_athletes_coached_by(repos, coach, &ids).await? {
        let athlete_id = Uuid::parse_str(&athlete.user_id)
            .map_err(|e| AppError::internal(format!("a room's athlete id is not a uuid: {e}")))?;
        rooms.push(AthleteRoom {
            group_id,
            athlete_id,
        });
    }
    let room_groups: Vec<Uuid> = rooms.iter().map(|room| room.group_id).collect();
    let readable = readable_room_keys(repos, Reader::Person(coach), &room_groups).await?;
    let unread = repos
        .chat
        .list_unread_athlete_rooms(coach, &rooms, &readable)
        .await?;
    Ok(one_per_athlete(unread))
}

/// Each athlete once, at the first (newest) room that holds their unread
/// words.
fn one_per_athlete(rooms: Vec<AthleteRoom>) -> CoachUnread {
    let mut seen = HashSet::new();
    let athletes: Vec<UnreadAthlete> = rooms
        .into_iter()
        .filter(|room| seen.insert(room.athlete_id))
        .map(|room| UnreadAthlete {
            user_id: room.athlete_id,
            group_id: room.group_id,
        })
        .collect();
    CoachUnread {
        unread_athletes: athletes.len(),
        athletes,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An athlete in two unread rooms counts once, at the newest room.
    #[test]
    fn an_athlete_in_two_unread_rooms_counts_once_at_the_newest() {
        let (lea, max) = (Uuid::new_v4(), Uuid::new_v4());
        let (newest, older, other) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let unread = one_per_athlete(vec![
            AthleteRoom {
                group_id: newest,
                athlete_id: lea,
            },
            AthleteRoom {
                group_id: other,
                athlete_id: max,
            },
            AthleteRoom {
                group_id: older,
                athlete_id: lea,
            },
        ]);
        assert_eq!(unread.unread_athletes, 2);
        assert_eq!(
            unread.athletes,
            vec![
                UnreadAthlete {
                    user_id: lea,
                    group_id: newest,
                },
                UnreadAthlete {
                    user_id: max,
                    group_id: other,
                },
            ]
        );
    }
}
