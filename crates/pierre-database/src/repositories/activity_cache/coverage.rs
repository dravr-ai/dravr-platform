// ABOUTME: How deep a historical activity backfill has reached for a tenant, user and provider, and what a read adds to it
// ABOUTME: And whether a cached window is deep enough, and written by the current capture, to serve as-is

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

/// How deep a historical backfill has reached for a `(tenant, user, provider)`.
///
/// Lets the historical-activity gate distinguish "cached but only the recent
/// slice of a deep window" (re-backfill) from "cached down to the requested
/// floor" (covered, serve inline).
#[derive(Debug, Clone, Copy)]
pub struct BackfillCoverage {
    /// Deepest floor (unix seconds) a backfill has confirmed covered. When the
    /// read returned the whole requested window (not count-capped) this is the
    /// requested `after`, not the oldest activity fetched — so a sparse year
    /// whose oldest activity sits just after Jan 1 00:00 still reads as covered.
    pub oldest_reached_ts: i64,
    /// `true` only when the provider EXPLICITLY reports its feed exhausted
    /// (next-page disabled), so no older data exists and a deeper ask is covered
    /// without reading again. The date-floored session-read path cannot prove this (it
    /// stops at `after`, never below it), so it leaves this `false`; the gate
    /// still honors a `true` set by a provider that does report feed-end.
    pub hit_feed_end: bool,
    /// Which generation of the provider's capture wrote the rows this record
    /// vouches for (`pierre_core::constants::provider_capture`). Set by a
    /// completed backfill and by nothing else, so it names the capture that
    /// produced the rows, not the last write to the record.
    /// A value below the provider's current version means those rows predate a
    /// capture fix and the window must be re-captured rather than served.
    pub capture_version: u32,
}

/// Where a read that landed activities under a key started.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadFrom {
    /// The head of the list: a walk's first step.
    Head,
    /// Where an earlier step of the walk stopped.
    Cursor,
    /// Nowhere in particular: one window an ask named, read on its own.
    Window,
}

/// What a read that landed activities under a key covered of its history.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CoverageRead {
    /// Where it started.
    pub from: ReadFrom,
    /// The floor it read down to (unix seconds).
    pub reached: i64,
    /// Whether it is a walk's last step: the history ends there.
    pub ended: bool,
}

impl BackfillCoverage {
    /// The record `read`, made by capture `current`, leaves over `held`;
    /// `None` when `held` stands as it is.
    ///
    /// One record vouches for every row under its key, so a read that covered
    /// a part of them never raises an older capture's record to the current
    /// one: the rows outside it are still the older capture's, and a raised
    /// record would hide them for good. Only a walk that starts at the head
    /// of the list replaces it, and the walk's lower steps and its end then
    /// deepen the record the first step left. A walk an older capture started
    /// finds that capture's record instead and leaves it, its end included:
    /// the years above its cursor are that capture's rows.
    ///
    /// Within one capture a record only deepens, save under a walk's first
    /// step: what a window left says nothing of the years above that window,
    /// so the walk's own depth replaces it. A history the current capture
    /// already read whole stays whole while it is walked again: the walk
    /// rewrites rows that are all there.
    #[must_use]
    pub fn over(held: Option<Self>, read: CoverageRead, current: u32) -> Option<Self> {
        match held {
            Some(held)
                if read.from != ReadFrom::Head
                    || (held.hit_feed_end && held.capture_version >= current) =>
            {
                (held.capture_version >= current).then(|| Self {
                    oldest_reached_ts: held.oldest_reached_ts.min(read.reached),
                    hit_feed_end: held.hit_feed_end || read.ended,
                    capture_version: held.capture_version,
                })
            }
            Some(_) | None => Some(Self {
                oldest_reached_ts: read.reached,
                hit_feed_end: read.ended,
                capture_version: current,
            }),
        }
    }
}

/// Whether a cached historical window is deep enough to serve as-is.
///
/// Cached rows alone are not enough — a prior limit-capped backfill leaves only
/// the recent slice of a deep window. The window is covered when a backfill
/// reached at least as far back as `after_ts`, OR exhausted the provider feed
/// (`hit_feed_end`, so no older data exists). No coverage record ⇒ not covered.
///
/// Depth is necessary, not sufficient: the record must also have been written
/// by the provider's current capture (`required_capture_version`, from
/// `pierre_core::constants::provider_capture`). A record below it vouches for
/// rows an older capture wrote — deep enough, and short of whatever the fix
/// started reading — so the window is re-captured instead of served. Neither
/// escape hatch outranks that: a feed the old capture exhausted was still read
/// by the old capture.
///
/// The record is kept honest at the source rather than second-guessed here: a
/// retention expiry of a provider's activities deletes that provider's record
/// (`ProviderDataRepository::expire_provider_activities`), so a claim can no
/// longer outlive the rows it vouches for.
#[must_use]
pub fn historical_depth_covered(
    coverage: Option<BackfillCoverage>,
    after_ts: i64,
    required_capture_version: u32,
) -> bool {
    coverage.is_some_and(|c| {
        c.capture_version >= required_capture_version
            && (c.hit_feed_end || c.oldest_reached_ts <= after_ts)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const OLDER: u32 = 1;
    const CURRENT: u32 = 2;

    const fn record(oldest: i64, ended: bool, version: u32) -> BackfillCoverage {
        BackfillCoverage {
            oldest_reached_ts: oldest,
            hit_feed_end: ended,
            capture_version: version,
        }
    }

    const fn read(from: ReadFrom, reached: i64, ended: bool) -> CoverageRead {
        CoverageRead {
            from,
            reached,
            ended,
        }
    }

    /// `(oldest, ended, version)` of the record `read` leaves over `held`.
    fn left(held: Option<BackfillCoverage>, read: CoverageRead) -> Option<(i64, bool, u32)> {
        BackfillCoverage::over(held, read, CURRENT).map(|left| {
            (
                left.oldest_reached_ts,
                left.hit_feed_end,
                left.capture_version,
            )
        })
    }

    #[test]
    fn a_window_read_never_raises_an_older_captures_record() {
        let window = read(ReadFrom::Window, 500, false);
        assert_eq!(
            left(Some(record(10, true, OLDER)), window),
            None,
            "bug: one window vouches for every row the older capture stored outside it"
        );
        assert_eq!(
            left(None, window),
            Some((500, false, CURRENT)),
            "bug: a window read where nothing was is not recorded at its depth"
        );
    }

    #[test]
    fn a_walk_from_the_head_replaces_an_older_captures_record() {
        let mut held = Some(record(10, true, OLDER));
        for (step, expected) in [
            (read(ReadFrom::Head, 900, false), (900, false, CURRENT)),
            (read(ReadFrom::Cursor, 600, false), (600, false, CURRENT)),
            (read(ReadFrom::Cursor, 10, true), (10, true, CURRENT)),
        ] {
            assert_eq!(
                left(held, step),
                Some(expected),
                "bug: {step:?} over {held:?}"
            );
            held = BackfillCoverage::over(held, step, CURRENT);
        }
    }

    #[test]
    fn a_walk_from_the_head_leaves_a_history_read_whole_whole() {
        let head = read(ReadFrom::Head, 900, false);
        assert_eq!(
            left(Some(record(10, true, CURRENT)), head),
            Some((10, true, CURRENT)),
            "bug: a whole history reads as still loading while it is walked again"
        );
        assert_eq!(
            left(Some(record(10, false, CURRENT)), head),
            Some((900, false, CURRENT)),
            "bug: one window read before the walk vouches for the years it has yet to read"
        );
    }

    #[test]
    fn a_walk_an_older_capture_started_leaves_its_record_to_the_end() {
        let older = Some(record(900, false, OLDER));
        for step in [
            read(ReadFrom::Cursor, 600, false),
            read(ReadFrom::Cursor, 10, true),
        ] {
            assert_eq!(
                left(older, step),
                None,
                "bug: {step:?} vouches for the rows the older capture read above it"
            );
        }
    }

    #[test]
    fn within_one_capture_a_record_only_deepens() {
        for (held, read, expected) in [
            (
                record(400, false, CURRENT),
                read(ReadFrom::Window, 700, false),
                (400, false, CURRENT),
            ),
            (
                record(400, false, CURRENT),
                read(ReadFrom::Window, 100, false),
                (100, false, CURRENT),
            ),
            (
                record(10, true, CURRENT),
                read(ReadFrom::Cursor, 600, false),
                (10, true, CURRENT),
            ),
        ] {
            assert_eq!(
                left(Some(held), read),
                Some(expected),
                "bug: {read:?} over {held:?}"
            );
        }
    }
}
