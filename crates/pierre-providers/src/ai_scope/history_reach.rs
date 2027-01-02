// ABOUTME: How far back the rows one call's readers served reach, noted where each reader serves them
// ABOUTME: reaching_history scopes the probe; a connector call's record turns it into its history gate bucket

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The history a call reached (carnet#1062, the connector record's history
//! gate).
//!
//! A call's arguments cannot say how far back it reads: a list with no
//! window reaches as far as the athlete's history goes, a read by id reaches
//! the date of a row nobody knew before reading it, and many tools read an
//! implicit window of their own. So the reach is observed where rows are
//! served instead: each reader that counts the rows it passes on
//! ([`note_served_rows`], [`note_served_activities`]) also notes their dates
//! into the innermost [`reaching_history`] probe, beside the grant window
//! floor that already drops rows before them. A row read only to derive a figure counts too,
//! since a floor would remove it from that figure.
//!
//! Under [`unfiltered`](super::unfiltered) (a cache write) nothing is noted:
//! the rows a writer hands back are noted by the read that serves them.

use std::future::Future;
use std::sync::{Arc, Mutex, PoisonError};

use dravr_tronc::dates::{CivilDate, Timestamp};
use pierre_core::models::Activity;

use super::{flag, note_activities, note_rows, ActivityRow, Dated, UNFILTERED};

tokio::task_local! {
    /// The reach of the rows the current call served, for the innermost probe.
    ///
    /// Shared (`Arc`) between the scoped future, whose readers note into it,
    /// and [`reaching_history`], which reads it once that future is done.
    static HISTORY_REACH: Arc<Mutex<HistoryReach>>;
}

/// How far back the rows one call served reach: the oldest moment and the
/// oldest day among them, `None` while no such row was served.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HistoryReach {
    /// The oldest moment a served row is dated at (a session, a night, a
    /// stored instant)
    pub oldest_at: Option<Timestamp>,
    /// The oldest of the athlete's days a served row is dated on
    pub oldest_day: Option<CivilDate>,
}

impl HistoryReach {
    /// The oldest UTC day a served row falls on: a moment's UTC date, a day
    /// as the athlete's zone named it; `None` when no dated row was served.
    #[must_use]
    pub fn oldest_utc_day(self) -> Option<CivilDate> {
        let moment = self.oldest_at.map(Timestamp::utc_date);
        match (moment, self.oldest_day) {
            (Some(moment), Some(day)) => Some(moment.min(day)),
            (moment, day) => moment.or(day),
        }
    }

    /// Keep `dated` when it is older than what was noted.
    fn note(&mut self, dated: Dated) {
        match dated {
            Dated::At(at) | Dated::Stored(at) => {
                self.oldest_at = Some(self.oldest_at.map_or(at, |oldest| oldest.min(at)));
            }
            Dated::Day(day) => {
                self.oldest_day = Some(self.oldest_day.map_or(day, |oldest| oldest.min(day)));
            }
        }
    }
}

/// Run `fut` noting how far back the rows its readers serve reach: its
/// output and the reach, its own, apart from any enclosing probe.
pub async fn reaching_history<F: Future>(fut: F) -> (F::Output, HistoryReach) {
    let probe = Arc::new(Mutex::new(HistoryReach::default()));
    let output = HISTORY_REACH.scope(probe.clone(), fut).await;
    let reach = *probe.lock().unwrap_or_else(PoisonError::into_inner);
    (output, reach)
}

/// Note the date of one row a reader served: inside a probe and outside a
/// cache write, never otherwise.
pub fn note_reached(dated: Dated) {
    if flag(&UNFILTERED) {
        return;
    }
    let _ = HISTORY_REACH.try_with(|probe| {
        probe
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .note(dated);
    });
}

/// Count `items`, the rows a reader serves, as [`note_rows`] does, and note
/// each one's date, `date_of` reading it; an item it names no date for is
/// counted and not dated.
pub fn note_served_rows<T>(items: &[T], date_of: impl Fn(&T) -> Option<Dated>) {
    note_rows(items.len());
    items.iter().filter_map(date_of).for_each(note_reached);
}

/// Count `activities`, which a reader serves, as [`note_activities`] does,
/// and note each one's start.
pub(super) fn note_served_activities(activities: &[Activity]) {
    note_activities(activities.iter().map(ActivityRow::of));
    for activity in activities {
        note_reached(Dated::At(activity.start_date()));
    }
}

#[cfg(test)]
mod tests {
    use dravr_barrage::Preset;
    use dravr_tronc::dates::{Elapsed, Zone};
    use pierre_auth::oauth2_server::authorization_details::preset_defaults;
    use pierre_auth::oauth2_server::grant_ceiling::GrantCeiling;

    use super::*;
    use crate::ai_scope::{counting_rows, retain_in_window, under_grant, unfiltered, ServedRows};

    fn ceiling(since: Timestamp) -> GrantCeiling {
        let details = preset_defaults(Preset::SleepCoach, "https://mcp.example.test/mcp");
        let mut ceiling = GrantCeiling::of_details(
            "tenant",
            "g",
            &details.freeze(Timestamp::now(), &Zone::utc()).unwrap().0,
            &Zone::utc(),
        )
        .unwrap();
        ceiling.since = since;
        ceiling.first_day = since.utc_date();
        ceiling
    }

    #[tokio::test]
    async fn the_oldest_moment_and_day_are_kept() {
        let now = Timestamp::now();
        let today = now.utc_date();
        let ((), reach) = reaching_history(async {
            note_reached(Dated::At(now - Elapsed::days(3)));
            note_reached(Dated::Stored(now - Elapsed::days(40)));
            note_reached(Dated::At(now - Elapsed::days(10)));
            note_reached(Dated::Day(today.checked_sub_days(2).unwrap()));
            note_reached(Dated::Day(today.checked_sub_days(20).unwrap()));
        })
        .await;
        assert_eq!(
            reach,
            HistoryReach {
                oldest_at: Some(now - Elapsed::days(40)),
                oldest_day: Some(today.checked_sub_days(20).unwrap()),
            },
            "bug: the probe did not keep the oldest moment and the oldest day"
        );
        assert_eq!(
            reach.oldest_utc_day(),
            Some((now - Elapsed::days(40)).utc_date()),
            "bug: the oldest UTC day is the older of the two"
        );
    }

    #[tokio::test]
    async fn nothing_is_noted_outside_a_probe() {
        // No probe in scope: noting must neither panic nor reach a later one.
        note_reached(Dated::At(Timestamp::now() - Elapsed::days(400)));
        let ((), reach) = reaching_history(async {}).await;
        assert_eq!(
            reach,
            HistoryReach::default(),
            "bug: a row noted outside a probe reached one"
        );
        assert_eq!(
            reach.oldest_utc_day(),
            None,
            "bug: a probe that saw no row names a day"
        );
    }

    #[tokio::test]
    async fn a_cache_write_notes_nothing() {
        let ((), reach) = reaching_history(unfiltered(async {
            note_served_rows(&[Timestamp::now() - Elapsed::days(400)], |at| {
                Some(Dated::At(*at))
            });
        }))
        .await;
        assert_eq!(
            reach,
            HistoryReach::default(),
            "bug: a cache write was noted as history the call served"
        );
    }

    #[tokio::test]
    async fn a_row_floored_by_a_grant_is_never_noted() {
        let since = Timestamp::now() - Elapsed::days(30);
        let ((), reach) = reaching_history(under_grant(Some(ceiling(since)), async {
            let mut rows = vec![since - Elapsed::days(50), since + Elapsed::days(1)];
            retain_in_window(&mut rows, |at| Some(Dated::At(*at)));
            note_served_rows(&rows, |at| Some(Dated::At(*at)));
        }))
        .await;
        assert_eq!(
            reach.oldest_at,
            Some(since + Elapsed::days(1)),
            "bug: a row the grant's window dropped was noted as served"
        );
    }

    #[tokio::test]
    async fn note_served_counts_rows_as_note_rows_does() {
        let since = Timestamp::now() - Elapsed::days(2);
        let rows = [since + Elapsed::hours(1), since + Elapsed::hours(2)];
        let (((), reach), served) = under_grant(
            Some(ceiling(since)),
            counting_rows(reaching_history(async {
                note_served_rows(&rows, |at| Some(Dated::At(*at)));
                // A row naming no date is counted and not dated.
                note_served_rows(&[()], |()| None);
            })),
        )
        .await;
        assert_eq!(
            served,
            ServedRows {
                rows: 3,
                raw_rows: 0
            },
            "bug: the rows served were not counted toward the grant's budget"
        );
        assert_eq!(
            reach.oldest_at,
            Some(since + Elapsed::hours(1)),
            "bug: the served rows' dates were not noted"
        );
    }
}
