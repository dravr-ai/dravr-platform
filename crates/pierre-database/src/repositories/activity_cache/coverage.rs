// ABOUTME: How deep a historical activity backfill has reached for a tenant, user and provider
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
