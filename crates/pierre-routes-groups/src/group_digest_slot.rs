// ABOUTME: The clock a group's weekly digest is read on — Monday 08:00 to 20:00 in the group's own zone — and its week key
// ABOUTME: Pure functions over an instant and a zone, so every boundary of the slot is testable without a clock
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The weekly digest's slot.
//!
//! The send time is a fact about the group's calendar. The routine engine
//! schedules it (ADR-036, carnet#1795); this module says on which clock:
//!
//! - It lands at 08:00 on Monday, in the group's own zone, and may still go
//!   out until 20:00 that day: [`digest_clock`] reads the digest routine's
//!   own hour ([`pierre_core::models::GROUP_DIGEST_HOUR`]) and window. A
//!   Monday missed past it is not made up later that week: the next digest
//!   is the next Monday's.
//! - A week is owed only when its Monday slot came after the group existed
//!   ([`week_owed`]): a group bound on a Thursday gets its first digest the
//!   next Monday, not a "weekly" recap within minutes of its first message.
//! - At most one goes out per group per ISO week, which is the delivery
//!   ledger's job, keyed on the [`week_key`] this module computes.
//!
//! The zone is the owner's, else the human coach's, else the one most members
//! share ([`group_zone`]). With none on file the slot is read on the UTC clock
//! and opens at [`NO_ZONE_SLOT_START_HOUR_UTC`] instead — the no-zone rule.

use dravr_tronc::dates::civil_clock::parse_zone;
use dravr_tronc::dates::{CivilDate, Elapsed, Timestamp, Zone};
use pierre_core::models::{RoutineKind, GROUP_DIGEST_HOUR};

/// The no-zone rule: the UTC hour the slot opens at when no zone is known.
///
/// When nobody in the group has a usable zone on file, the slot is read on
/// the UTC clock and opens at 12:00 UTC — 08:00 in Montreal, 14:00 in Paris —
/// so a group on either side of the Atlantic is never sent its digest in the
/// night. It still closes at the hour a zoned group's slot does, read on the
/// UTC clock.
pub const NO_ZONE_SLOT_START_HOUR_UTC: u32 = 12;

/// The clock one group's digest is read on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DigestClock {
    /// The zone its Monday is read in.
    pub zone: Zone,
    /// The hour of that zone's Monday the slot opens at.
    pub hour: u32,
    /// How long after its slot the digest may still go out: until 20:00.
    pub window: Elapsed,
}

/// The clock of a group whose zone is `zone`.
///
/// The digest routine's own Monday hour ([`GROUP_DIGEST_HOUR`]) and window
/// there; with none, the no-zone rule, which opens later on the UTC clock
/// ([`NO_ZONE_SLOT_START_HOUR_UTC`]) and closes at the same hour.
#[must_use]
pub fn digest_clock(zone: Option<Zone>) -> DigestClock {
    let window = RoutineKind::GroupDigest.window();
    zone.map_or_else(
        || DigestClock {
            zone: Zone::utc(),
            hour: NO_ZONE_SLOT_START_HOUR_UTC,
            // It opens later and closes at the same hour.
            window: window
                - Elapsed::hours(i64::from(NO_ZONE_SLOT_START_HOUR_UTC - GROUP_DIGEST_HOUR)),
        },
        |zone| DigestClock {
            zone,
            hour: GROUP_DIGEST_HOUR,
            window,
        },
    )
}

/// Whether the week whose Monday slot is `slot` is owed to a group created
/// at `created_at`: only a slot that came after the group existed is.
#[must_use]
pub fn week_owed(slot: Timestamp, created_at: Timestamp) -> bool {
    slot >= created_at
}

/// The ISO week `date` falls in, as `2026-W39`: the key the delivery ledger
/// holds one digest per group under.
#[must_use]
pub fn week_key(date: CivilDate) -> String {
    let (year, week) = date.iso_week();
    format!("{year}-W{week:02}")
}

/// The zone a group's digest slot is read in.
///
/// The owner's, else the human coach's, else the zone most members have on
/// file (the earliest-joined one among equals). A zone that does not parse is
/// passed over. `None` when no one has a usable zone, which [`digest_clock`]
/// reads as the no-zone rule.
#[must_use]
pub fn group_zone<'a>(
    owner: Option<&str>,
    coach: Option<&str>,
    members: impl IntoIterator<Item = Option<&'a str>>,
) -> Option<Zone> {
    parse_zone(owner)
        .or_else(|| parse_zone(coach))
        .or_else(|| most_common(members.into_iter().filter_map(parse_zone)))
}

/// The value seen most often, the first-seen one among equals.
fn most_common<T: PartialEq>(values: impl Iterator<Item = T>) -> Option<T> {
    let mut counts: Vec<(T, usize)> = Vec::new();
    for value in values {
        match counts.iter_mut().find(|(seen, _)| *seen == value) {
            Some((_, count)) => *count += 1,
            None => counts.push((value, 1)),
        }
    }
    // `max_by_key` keeps the last of equal maxima; walking backwards makes
    // that the first one seen.
    counts
        .into_iter()
        .rev()
        .max_by_key(|(_, count)| *count)
        .map(|(value, _)| value)
}
