// ABOUTME: What the activity cache records beside a cached activity: a fetch that did not count as a sync, a detail read
// ABOUTME: Re-exported from activity_cache, whose repository stores and returns them

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use dravr_tronc::dates::Timestamp;
use pierre_core::models::{Activity, GearRef, Lap, SegmentEffort, Split};
use serde::{Deserialize, Serialize};

#[cfg(doc)]
use super::ActivityCacheRepository;

/// What [`ActivityCacheRepository::amend_listed_reads`] did to the rows a
/// provider's own list page named.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AmendedReads {
    /// Activities of the page the store already holds a row for.
    pub present: u64,
    /// Rows that took a tag or gear read they lacked or held differently.
    pub filled: u64,
}

/// Why an activity fetch did not count as a sync.
///
/// Only a provider answer that vouches for its list moves freshness. Each
/// of these leaves freshness where it was and is recorded instead, so the
/// head stays stale — the next load refreshes it again — and Home can say
/// the attempt failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActivityFetchFailure {
    /// The provider could not be reached or refused the read: a transport
    /// error, a session-read error, a timeout.
    FetchError,
    /// The provider answered, but said its capture never read the list head
    /// (`head_complete: false`), so the newest activities may be missing.
    HeadIncomplete,
    /// The provider answered with no activities for a window the cache holds
    /// activities in. Activities do not vanish from a provider between two
    /// reads, so an empty answer over them is a failed read presented as
    /// success, not an honest zero.
    EmptyOverCached,
}

impl ActivityFetchFailure {
    /// The slug the stored row carries.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::FetchError => "fetch_error",
            Self::HeadIncomplete => "head_incomplete",
            Self::EmptyOverCached => "empty_over_cached",
        }
    }

    /// The failure a stored slug names, or `None` for a slug this build does
    /// not write.
    #[must_use]
    pub fn from_slug(slug: &str) -> Option<Self> {
        match slug {
            "fetch_error" => Some(Self::FetchError),
            "head_incomplete" => Some(Self::HeadIncomplete),
            "empty_over_cached" => Some(Self::EmptyOverCached),
            _ => None,
        }
    }
}

/// The last recorded fetch of a provider that did not count as a sync.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ActivityFetchFailureRecord {
    /// When it happened.
    pub failed_at: Timestamp,
    /// Why it did not count as a sync.
    pub failure: ActivityFetchFailure,
    /// How many fetches in a row had failed when it was recorded: counted
    /// from the provider's last good fetch, so the first failure after a
    /// sync is `1`.
    pub consecutive: u32,
    /// How many of those, ending with this one, failed for this same
    /// reason: `1` when the one before it failed otherwise or was a sync.
    pub streak: u32,
    /// When the first failure of that streak happened; `failed_at` itself
    /// for a streak of one.
    pub streak_started_at: Timestamp,
}

/// What a detail read of an activity found that its list read never carries.
///
/// A provider serves splits, laps, the athlete's description, the recording
/// device and the segment efforts only on a detail read, while every list
/// write-through replaces the cached activity whole. Stored beside the list
/// copy ([`ActivityCacheRepository::store_activity_detail`]), never inside
/// it, and read back into every cached activity whose list copy lacks them:
/// a detail read once is served from here from then on. The keys are the
/// [`Activity`] fields they fill, under the same names.
///
/// It also keeps what the read gives the session's training stress: its
/// normalized power and the time it was ridden in, the read's own or, when
/// it has none, what its samples give (carnet#2153). A provider's list copy
/// can lack both while its detail read brings the power samples, and the
/// samples are never stored with the row.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ActivityDetail {
    /// The provider's uniform distance buckets, in order.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub splits: Option<Vec<Split>>,
    /// The laps the athlete or the workout marked, in order.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub laps: Option<Vec<Lap>>,
    /// The athlete's own description of the activity. Untrusted text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// The device that recorded the activity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_name: Option<String>,
    /// The segment efforts the activity holds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub segment_efforts: Option<Vec<SegmentEffort>>,
    /// The gear the activity was recorded with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gear: Option<GearRef>,
    /// The athlete's private note. The athlete's alone: readers other than
    /// the athlete strip it before serializing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub private_note: Option<String>,
    /// The session's normalized power, watts.
    ///
    /// Always serialized, `null` when the read gave none: the key marks a
    /// detail kept since a detail keeps what the read's samples give, so a
    /// row read can tell a detail kept before then (`FIGURES_KEPT_KEY`).
    #[serde(default)]
    pub normalized_power: Option<u32>,
    /// The seconds the session was ridden or run in, its stops left out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub moving_time_seconds: Option<u64>,
}

impl ActivityDetail {
    /// The stored key whose presence marks a detail kept since a detail keeps
    /// the normalized power and moving time a read's samples give: every
    /// detail written since serializes it, `null` included.
    pub(crate) const FIGURES_KEPT_KEY: &'static str = "normalized_power";

    /// The detail-only fields a detailed read of `activity` carried. A read
    /// that carried none of them yields an empty detail ([`Self::is_empty`]):
    /// stored, it fills nothing, and it answers the row only until its
    /// recheck instant ([`ActivityCacheRepository::store_activity_detail`]).
    #[must_use]
    pub fn from_activity(activity: &Activity) -> Self {
        Self {
            splits: activity.splits().cloned(),
            laps: activity.laps().cloned(),
            description: activity
                .description()
                .filter(|text| !text.trim().is_empty())
                .map(str::to_owned),
            device_name: activity.device_name().map(str::to_owned),
            segment_efforts: activity.segment_efforts().cloned(),
            gear: activity.gear().cloned(),
            private_note: activity.private_note().map(str::to_owned),
            normalized_power: activity.normalized_power(),
            moving_time_seconds: activity.moving_time_seconds(),
        }
    }

    /// Whether the read carried none of the detail-only fields: an activity
    /// that has none reads this way, and so does one whose provider served it
    /// without them because the request carrying them failed.
    ///
    /// An empty efforts list counts as none. A Strava API detail read stamps
    /// its efforts, `[]` for a ride over no segment, and that stamp
    /// alone proves no more than an empty read does, so the read is checked
    /// again at its recheck instant. The stamp still serializes, and that key
    /// is what marks the row's segments as read.
    ///
    /// The normalized power and the moving time are left out: a list read
    /// carries them too, so they prove no detail read.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        let no_efforts = match &self.segment_efforts {
            None => true,
            Some(efforts) => efforts.is_empty(),
        };
        self.splits.is_none()
            && self.laps.is_none()
            && self.description.is_none()
            && self.device_name.is_none()
            && no_efforts
            && self.gear.is_none()
            && self.private_note.is_none()
    }
}

#[cfg(test)]
mod tests {
    use super::ActivityDetail;

    /// A Strava API detail read stamps its segment efforts, an empty list
    /// for a ride over no segment. That stamp alone fills nothing, so
    /// the read stays empty and is checked again; the key still serializes,
    /// which is what marks the row's segments as read.
    #[test]
    fn an_empty_efforts_list_alone_leaves_the_detail_empty() {
        let stamped = ActivityDetail {
            segment_efforts: Some(Vec::new()),
            ..ActivityDetail::default()
        };
        assert!(
            stamped.is_empty(),
            "bug: an empty efforts list fills nothing, so the read must be rechecked"
        );
        let json = serde_json::to_string(&stamped).unwrap();
        assert_eq!(
            json, r#"{"segment_efforts":[],"normalized_power":null}"#,
            "bug: the empty efforts list must still serialize as the segment-read stamp"
        );
        let with_laps = ActivityDetail {
            laps: Some(Vec::new()),
            segment_efforts: Some(Vec::new()),
            ..ActivityDetail::default()
        };
        assert!(
            !with_laps.is_empty(),
            "bug: only the efforts list is read through to its contents"
        );
    }

    /// Every detail written since carnet#2153 carries the normalized power
    /// key, `null` when the read gave none, and one kept before reads back
    /// without the figure.
    #[test]
    fn the_normalized_power_key_marks_a_detail_kept_with_its_figures() {
        let kept = serde_json::to_value(ActivityDetail {
            laps: Some(Vec::new()),
            ..ActivityDetail::default()
        })
        .unwrap();
        assert!(
            kept.get(ActivityDetail::FIGURES_KEPT_KEY)
                .is_some_and(serde_json::Value::is_null),
            "bug: a detail without the figure still marks itself kept with it: {kept}"
        );
        assert!(
            kept.get("moving_time_seconds").is_none(),
            "bug: only the normalized power key is the mark: {kept}"
        );
        let before: ActivityDetail = serde_json::from_str(r#"{"laps":[]}"#).unwrap();
        assert_eq!(
            before.normalized_power, None,
            "bug: a detail kept before its figures read back with a normalized power"
        );
        assert_eq!(
            before.moving_time_seconds, None,
            "bug: a detail kept before its figures read back with a moving time"
        );
    }
}
