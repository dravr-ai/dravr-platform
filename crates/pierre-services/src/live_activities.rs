// ABOUTME: The one write path of every provider's activities: each read, push or upload goes into the activity store
// ABOUTME: The server implements it over barrage, which keeps the record and projects it into the cache readers read

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Live activity writes.
//!
//! Every provider read the platform makes — the chat turn's live read, a
//! backfill, a push, a webhook, an upload — lands its activities through
//! [`LiveActivityStore`], and every deletion of one goes through it too. The
//! server's implementation keeps each one in dravr-barrage, the athlete's
//! activity store, under one retention policy, and projects it into
//! `cached_activities`, which every reader reads (carnet#1482).

use std::collections::{HashMap, HashSet};

use async_trait::async_trait;
use dravr_cageux::riding_time;
use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::{Activity, SportType, TenantId};
use pierre_providers::deduplication::{merge_duplicates, DedupConfig};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
/// Which side of the live/walk line a write is on (carnet#1486).
///
/// Only a live write — one that reads the provider's present — can land a
/// session; every direct [`LiveActivityStore::ingest`] caller names its side,
/// so a new writer has to choose.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteOrigin {
    /// A read of the provider's present: a chat turn's read, the capture
    /// sweep, a webhook-driven read, a backfill, a group snapshot, a push.
    Live,
    /// A copy of the past: the history walk, the detail walk, a rewrite of a
    /// held row.
    Walk,
    /// Data that did not come from reading the provider: an adoption of the
    /// cache, an upload, a seed.
    Import,
}

/// A workout a live write landed: newer than every workout the athlete held
/// from any source, and no copy of one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LandedSession {
    /// The live source key the write was made under.
    pub provider: String,
    /// The landed workout's id under that source.
    pub activity_id: String,
    /// When the workout started.
    pub start: Timestamp,
    /// The workout's sport, as its source names it.
    pub sport: SportType,
    /// How long it counts for, the time it is scored on
    /// ([`riding_time::riding_seconds`]): the moving time of a ride or a road
    /// run, the whole time of any other.
    pub lasted: Elapsed,
    /// The store held nothing before this write: the athlete's first data.
    pub first_in_store: bool,
    /// When the platform learned of the workout: the instant of the write
    /// that landed it (carnet#1998).
    pub found: Timestamp,
}

/// A [`LandedSession`] as the landing ledger carries it (carnet#1352).
///
/// The landing is recorded before the write returns and run later, so it is
/// kept as JSON, its start and length as epoch and duration milliseconds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LandingRecord {
    /// The live source key the write was made under.
    pub provider: String,
    /// The landed workout's id under that source.
    pub activity_id: String,
    /// When the workout started, unix milliseconds.
    pub start_ms: i64,
    /// The workout's sport, as its source names it.
    pub sport: SportType,
    /// How long it counts for, in milliseconds, under the key every record in
    /// the ledger carries.
    #[serde(rename = "moving_ms")]
    pub lasted_ms: i64,
    /// The store held nothing before the write: the athlete's first data.
    pub first_in_store: bool,
    /// When the write landed it, unix milliseconds. Absent from a record
    /// written before carnet#1998.
    #[serde(default)]
    pub found_ms: Option<i64>,
}

impl From<&LandedSession> for LandingRecord {
    fn from(session: &LandedSession) -> Self {
        Self {
            provider: session.provider.clone(),
            activity_id: session.activity_id.clone(),
            start_ms: session.start.epoch_millis(),
            sport: session.sport.clone(),
            lasted_ms: session.lasted.num_milliseconds(),
            first_in_store: session.first_in_store,
            found_ms: Some(session.found.epoch_millis()),
        }
    }
}

impl TryFrom<LandingRecord> for LandedSession {
    type Error = AppError;

    fn try_from(record: LandingRecord) -> AppResult<Self> {
        let start = Timestamp::from_epoch_millis(record.start_ms).map_err(|_| {
            AppError::invalid_input(format!(
                "a landing record's start {} is not a time",
                record.start_ms
            ))
        })?;
        // A record written before it carried its found instant is read as
        // found now: it runs within a lease of being recorded.
        let found = match record.found_ms {
            Some(found_ms) => Timestamp::from_epoch_millis(found_ms).map_err(|_| {
                AppError::invalid_input(format!(
                    "a landing record's found instant {found_ms} is not a time"
                ))
            })?,
            None => Timestamp::now(),
        };
        Ok(Self {
            provider: record.provider,
            activity_id: record.activity_id,
            start,
            sport: record.sport,
            lasted: Elapsed::milliseconds(record.lasted_ms),
            first_in_store: record.first_in_store,
            found,
        })
    }
}

/// What one live ingest did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LiveIngest {
    /// Rows held after the write: inserted, updated or unchanged. A row the
    /// athlete deleted is not one of them.
    pub stored: u64,
    /// Rows the write inserted: the store held no record of them before it.
    pub inserted: u64,
    /// Rows the write refused: the athlete deleted them
    /// ([`LiveActivityStore::erase`]), or they start in the future, past a
    /// clock's skew of the read.
    pub refused: u64,
    /// Whether a session newer than every activity held from the write's own
    /// source landed.
    pub newer_session: bool,
    /// What a [`WriteOrigin::Live`] write landed ([`landed_session`]); always
    /// `None` for a walk or an import.
    pub landed: Option<LandedSession>,
}

/// The write path of every provider's activities.
#[async_trait]
pub trait LiveActivityStore: Send + Sync {
    /// Keep `activities`, read from `provider` for the athlete, at the sync
    /// stamp `synced_at`, and serve them to the cache readers. An activity
    /// the athlete deleted ([`Self::erase`]) is neither kept nor served.
    ///
    /// `origin` says which side of the live/walk line the write is on: only a
    /// [`WriteOrigin::Live`] write reports what it landed
    /// ([`LiveIngest::landed`]).
    ///
    /// # Errors
    ///
    /// Returns an error when `provider` is not a live source the store knows,
    /// or the store or its projection fails.
    async fn ingest(
        &self,
        user_id: Uuid,
        tenant_id: TenantId,
        provider: &str,
        activities: &[Activity],
        synced_at: Timestamp,
        origin: WriteOrigin,
    ) -> AppResult<LiveIngest>;

    /// Keep one pushed `activity`, received at `received_at`, unless a copy
    /// of it received later is already held: a push retried after a newer
    /// one leaves the newer copy standing. A push reads the provider's
    /// present, so the write is [`WriteOrigin::Live`] and reports what it
    /// landed; [`LiveIngest::stored`] says whether it was kept.
    ///
    /// # Errors
    ///
    /// As [`Self::ingest`].
    async fn ingest_received(
        &self,
        user_id: Uuid,
        tenant_id: TenantId,
        provider: &str,
        activity: &Activity,
        received_at: Timestamp,
    ) -> AppResult<LiveIngest>;

    /// Rewrite the content of the athlete's standing `activity` of
    /// `provider` in place, keeping its receipt: a figure derived from data
    /// stored after the activity's own write (a pushed ride's power, from
    /// samples that landed later) belongs on whichever copy stands, received
    /// before or after those samples. The store's record and the cached row
    /// change together. One the cache served before the store held the
    /// provider's reads is amended in the cache alone. Returns whether a copy
    /// stood.
    ///
    /// # Errors
    ///
    /// As [`Self::ingest`].
    async fn amend(
        &self,
        user_id: Uuid,
        tenant_id: TenantId,
        provider: &str,
        activity: &Activity,
    ) -> AppResult<bool>;

    /// The athlete or the provider deleted the workout `activity_id`: it
    /// stops being served (its cached row, samples and gear attribution
    /// go), the store forgets it, and no later read of `provider` brings it
    /// back — one never read yet included, as when a delete webhook outruns
    /// the sync that would have stored it. Returns whether the store or the
    /// cache held it.
    ///
    /// # Errors
    ///
    /// Returns an error when `provider` is not a live source, the id is not
    /// one the store can hold, or the store or its projection fails.
    async fn erase(
        &self,
        user_id: Uuid,
        tenant_id: TenantId,
        provider: &str,
        activity_id: &str,
    ) -> AppResult<bool>;

    /// Drop the store's copy of `activity_id` without refusing it later:
    /// the athlete deleted a file they uploaded and may upload it again, or
    /// made private an activity the grant that read it may no longer see.
    /// What is kept beside it goes too, and does not come back with it. It
    /// stops being served first. Returns whether the store held it.
    ///
    /// # Errors
    ///
    /// As [`Self::erase`].
    async fn discard(
        &self,
        user_id: Uuid,
        tenant_id: TenantId,
        provider: &str,
        activity_id: &str,
    ) -> AppResult<bool>;

    /// Drop the store's copy of `activity_id` as [`Self::discard`] does,
    /// only while it still carries a write stamped no later than
    /// `written_at` (to the microsecond): a copy another writer stored since,
    /// at a later stamp, stays with its samples and gear. Returns whether a
    /// copy was dropped; `false` when the store holds none, or a later one.
    ///
    /// # Errors
    ///
    /// As [`Self::erase`].
    async fn discard_written(
        &self,
        user_id: Uuid,
        tenant_id: TenantId,
        provider: &str,
        activity_id: &str,
        written_at: Timestamp,
    ) -> AppResult<bool>;

    /// Drop every copy of `provider`'s activities for the athlete that
    /// started within `[start, end]`, both ends included, as [`Self::discard`]
    /// drops one: a list read of that window vouched the provider no longer
    /// holds them, and a later read that shows one again keeps it again. The
    /// cache's rows in the window and the store's records there both go, so
    /// the two never disagree. Returns how many activities were dropped.
    ///
    /// Each activity goes on its own: a failure part-way leaves the ones
    /// before it dropped and returns the error, and a retry drops the rest.
    ///
    /// # Errors
    ///
    /// Returns an error when `provider` is not a live source, or the cache,
    /// the store or its projection fails.
    async fn discard_between(
        &self,
        user_id: Uuid,
        tenant_id: TenantId,
        provider: &str,
        start: Timestamp,
        end: Timestamp,
    ) -> AppResult<u64>;

    /// How many records the store holds of `provider` for the athlete: what
    /// an adoption of the cache checks the cache's count against.
    ///
    /// # Errors
    ///
    /// Returns an error when `provider` is not a live source, or the store
    /// fails.
    async fn held(&self, user_id: Uuid, tenant_id: TenantId, provider: &str) -> AppResult<u64>;

    /// The ids among `activities` the athlete's `provider` rows already
    /// hold, read in one pass over the window their start dates span: a
    /// write of them adds the rest.
    ///
    /// # Errors
    ///
    /// Returns an error when the rows cannot be read.
    async fn held_among(
        &self,
        user_id: Uuid,
        tenant_id: TenantId,
        provider: &str,
        activities: &[Activity],
    ) -> AppResult<HashSet<String>>;

    /// The ids among `activities` the store keeps a record of under the
    /// athlete's `provider`, read in one pass over the window their start
    /// dates span. Unlike [`Self::held_among`], a row the cache served
    /// before the store held the provider's reads is not one of them: a
    /// write of `activities` inserts exactly those it does not name, the
    /// athlete's deleted ones aside.
    ///
    /// # Errors
    ///
    /// Returns an error when `provider` is not a live source, or the store
    /// fails.
    async fn recorded_among(
        &self,
        user_id: Uuid,
        tenant_id: TenantId,
        provider: &str,
        activities: &[Activity],
    ) -> AppResult<HashSet<String>>;

    /// Delete everything the store holds of `provider` for the athlete — a
    /// disconnect or a purge — after its cached rows stop being served, and
    /// forget what the athlete had deleted of it, so a reconnection starts
    /// over. What the platform kept beside those rows (routes, pushed
    /// samples, best efforts, gear, sync state) and the purge's attestation
    /// are the provider purge's (`pierre_services::provider_purge`), which
    /// calls this after it: on its own this is not a whole disconnect.
    ///
    /// # Errors
    ///
    /// Returns an error when `provider` is not a live source, or the store or
    /// its projection fails.
    async fn delete_source(
        &self,
        user_id: Uuid,
        tenant_id: TenantId,
        provider: &str,
    ) -> AppResult<()>;

    /// Whether `provider` is a live source the store keeps records of. An
    /// imported archive is not one (its records arrive through an import and
    /// go only with it), nor is a key the store does not know.
    fn keeps(&self, provider: &str) -> bool;

    /// Delete everything the store holds of `provider`, for every athlete in
    /// every tenant, as [`Self::delete_source`] does for one: the admin's
    /// termination purge. Returns how many athletes' records were deleted.
    ///
    /// # Errors
    ///
    /// As [`Self::delete_source`].
    async fn delete_source_everywhere(&self, provider: &str) -> AppResult<u64>;

    /// Delete every record the store holds of the athlete, of every live
    /// source in every tenant, and what they had deleted: the account's
    /// delete or reset. Returns how many records were deleted.
    ///
    /// The cached rows are not retracted here: the account delete and the
    /// reset wipe the athlete's cache themselves, and this runs beside that
    /// wipe so the store holds nothing a later sync would serve again.
    ///
    /// # Errors
    ///
    /// Returns an error when the store fails.
    async fn delete_user(&self, user_id: Uuid) -> AppResult<u64>;
}

/// Fraction digits the store keeps of a start: PostgreSQL's `TIMESTAMPTZ`
/// holds microseconds.
const STORED_START_DIGITS: u16 = 6;

/// The one landing rule (carnet#1486): which workout, if any, a live write
/// of `written` under `provider` landed. Pure.
///
/// A write lands a session when barrage saw a newer session of the source
/// (`newer_session`, computed over the rows it kept) and one of the rows it
/// kept is new across every source and no copy of a held workout:
///
/// - `held_before` is the newest start the athlete held from any source,
///   read before the write; `None` when the store held nothing, which lands
///   the newest kept row as the athlete's first data;
/// - `kept_around` is every source's cache rows around the write, read after
///   it, so a row barrage refused (future-dated, or one the athlete erased)
///   is never in it;
/// - the candidates are the written rows found in `kept_around` that start
///   after `held_before`; `kept_around` is grouped as every reader's dedup
///   groups it ([`merge_duplicates`]), and the newest candidate whose group
///   holds no workout started at or before `held_before` lands. An id that
///   two providers share in the window counts as held — a session read keeps
///   the provider's own id — so that case fails closed.
///
/// `found` is the write's own instant, which the landing carries as when the
/// platform learned of the workout (carnet#1998).
#[must_use]
pub fn landed_session(
    provider: &str,
    written: &[Activity],
    newer_session: bool,
    held_before: Option<Timestamp>,
    kept_around: &[Activity],
    dedup: &DedupConfig,
    found: Timestamp,
) -> Option<LandedSession> {
    if !newer_session {
        return None;
    }
    let written_keys: HashSet<(&str, &str)> = written
        .iter()
        .map(|activity| (activity.provider(), activity.id()))
        .collect();
    // The newest start held is read from the store's start column, which
    // PostgreSQL keeps to the microsecond; a row's start comes from its
    // record, which keeps the nanosecond. Compared at the store's precision,
    // a held ride is held on every backend.
    let held = |start: Timestamp| {
        held_before.is_some_and(|held| start.trunc_subsecs(STORED_START_DIGITS) <= held)
    };
    let mut candidates: Vec<&Activity> = kept_around
        .iter()
        .filter(|row| written_keys.contains(&(row.provider(), row.id())) && !held(row.start_date()))
        .collect();
    if candidates.is_empty() {
        return None;
    }
    candidates.sort_by(|a, b| {
        b.start_date()
            .cmp(&a.start_date())
            .then_with(|| a.id().cmp(b.id()))
    });
    let mut by_id: HashMap<&str, Vec<&Activity>> = HashMap::new();
    for row in kept_around {
        by_id.entry(row.id()).or_default().push(row);
    }
    let member_held = |id: &str| {
        by_id.get(id).is_none_or(|rows| {
            let providers: HashSet<&str> = rows.iter().map(|row| row.provider()).collect();
            providers.len() > 1 || rows.iter().any(|row| held(row.start_date()))
        })
    };
    let (_, report) = merge_duplicates(kept_around.to_vec(), dedup);
    let landed = candidates.into_iter().find(|candidate| {
        report
            .groups
            .iter()
            .find(|group| group.fragment_ids.iter().any(|id| id == candidate.id()))
            .is_none_or(|group| !group.fragment_ids.iter().any(|id| member_held(id)))
    })?;
    let lasted_seconds = riding_time::riding_seconds(landed);
    Some(LandedSession {
        provider: provider.to_owned(),
        activity_id: landed.id().to_owned(),
        start: landed.start_date(),
        sport: landed.sport_type().clone(),
        lasted: Elapsed::seconds(i64::try_from(lasted_seconds).unwrap_or(i64::MAX)),
        first_in_store: held_before.is_none(),
        found,
    })
}

#[cfg(test)]
mod tests {
    use std::slice;

    use super::*;
    use pierre_core::models::ActivityBuilder;

    fn noon() -> Timestamp {
        Timestamp::parse_from_rfc3339("2026-11-18T12:00:00Z").unwrap()
    }

    fn ride(id: &str, provider: &str, start: Timestamp) -> Activity {
        ActivityBuilder::new(id, "Ride", SportType::Ride, start, 3_600, provider)
            .distance_meters(30_000.0)
            .build()
    }

    #[test]
    fn a_landing_record_carries_the_session_exactly() {
        let session = LandedSession {
            provider: "garmin".to_owned(),
            activity_id: "920002".to_owned(),
            start: Timestamp::from_epoch_millis(1_764_000_123_456).unwrap(),
            sport: SportType::Run,
            lasted: Elapsed::milliseconds(3_725_250),
            first_in_store: true,
            found: Timestamp::from_epoch_millis(1_764_007_400_000).unwrap(),
        };
        let json = serde_json::to_string(&LandingRecord::from(&session)).unwrap();
        assert!(
            json.contains(r#""moving_ms":3725250"#),
            "bug: the key of a length already in the ledger moved, got {json}"
        );
        let record: LandingRecord = serde_json::from_str(&json).unwrap();
        assert_eq!(
            LandedSession::try_from(record).unwrap(),
            session,
            "bug: a landing kept in the ledger is not the landing that was recorded"
        );
    }

    #[test]
    fn a_landing_record_whose_start_is_no_time_is_refused() {
        let record = LandingRecord {
            provider: "garmin".to_owned(),
            activity_id: "1".to_owned(),
            start_ms: i64::MAX,
            sport: SportType::Ride,
            lasted_ms: 0,
            first_in_store: false,
            found_ms: None,
        };
        assert!(
            LandedSession::try_from(record).is_err(),
            "bug: a start no clock can hold becomes a landing"
        );
    }

    fn dedup() -> DedupConfig {
        DedupConfig {
            overlap_tolerance_secs: 300,
            time_window_minutes: 15,
            distance_tolerance_pct: 10.0,
        }
    }

    /// What a write of `written` under `provider` lands, the store having
    /// held up to `held_before` and kept `kept` around the write.
    fn land(
        provider: &str,
        written: &[&Activity],
        newer_session: bool,
        held_before: Option<Timestamp>,
        kept: &[&Activity],
    ) -> Option<LandedSession> {
        let written: Vec<Activity> = written.iter().map(|&a| a.clone()).collect();
        let kept: Vec<Activity> = kept.iter().map(|&a| a.clone()).collect();
        landed_session(
            provider,
            &written,
            newer_session,
            held_before,
            &kept,
            &dedup(),
            noon(),
        )
    }

    #[test]
    fn an_empty_store_lands_the_first_data() {
        let first = ride("s1", "strava", noon());
        let landed = landed_session(
            "strava",
            slice::from_ref(&first),
            true,
            None,
            slice::from_ref(&first),
            &dedup(),
            noon(),
        )
        .expect("bug: the first workout in an empty store must land");
        assert!(
            landed.first_in_store,
            "bug: an empty store's landing is the first data"
        );
        assert_eq!(
            landed.activity_id, "s1",
            "bug: the written ride must be the one landed"
        );
    }

    #[test]
    fn a_held_ride_read_back_at_the_stores_precision_does_not_land_again() {
        // PostgreSQL keeps a start to the microsecond while the row's own
        // record keeps the nanosecond: the newest start held reads back
        // short of the same ride's start.
        let start = noon() + Elapsed::nanoseconds(123_456_789);
        let served = ride("s1", "strava", start);
        let held_column = noon() + Elapsed::microseconds(123_456);
        assert_eq!(
            land("strava", &[&served], true, Some(held_column), &[&served]),
            None,
            "bug: a ride already held lands again when its start is read at the store's precision"
        );
    }

    #[test]
    fn a_second_sources_copy_of_a_held_ride_does_not_land() {
        let held = ride("g1", "garmin", noon());
        let copy = ride("s1", "strava", noon() + Elapsed::minutes(4));
        assert_eq!(
            land(
                "strava",
                &[&copy],
                true,
                Some(held.start_date()),
                &[&held, &copy]
            ),
            None,
            "bug: Strava's copy of a held Garmin ride must not land"
        );
    }

    #[test]
    fn the_timed_copy_of_a_held_date_only_session_read_does_not_land() {
        let midnight = Timestamp::parse_from_rfc3339("2026-11-18T00:00:00Z").unwrap();
        let session_copy = ride("t1", "sciotte_strava", midnight);
        let api = ride("s1", "strava", midnight + Elapsed::hours(10));
        assert_eq!(
            land("strava", &[&api], true, Some(midnight), &[&session_copy, &api]),
            None,
            "bug: the API's timed copy of a held date-only session read of the same day must not land"
        );
    }

    #[test]
    fn a_refused_future_row_beside_a_copy_lands_nothing() {
        let held = ride("g1", "garmin", noon());
        let copy = ride("s1", "strava", noon() + Elapsed::minutes(3));
        let future = ride("s2", "strava", noon() + Elapsed::days(3));
        // Barrage refused the future row, so the read after the write does
        // not hold it.
        assert_eq!(
            land(
                "strava",
                &[&copy, &future],
                true,
                Some(held.start_date()),
                &[&held, &copy]
            ),
            None,
            "bug: a future-dated row the store refused must not make a copy land"
        );
    }

    #[test]
    fn an_erased_row_not_kept_does_not_land() {
        let held = ride("g1", "garmin", noon());
        let erased = ride("s9", "strava", noon() + Elapsed::hours(5));
        assert_eq!(
            land(
                "strava",
                &[&erased],
                true,
                Some(held.start_date()),
                &[&held]
            ),
            None,
            "bug: a row the store did not keep must not land"
        );
    }

    #[test]
    fn a_new_ride_after_the_newest_held_lands_under_its_source() {
        let held = ride("g1", "garmin", noon());
        let next = ride("s2", "strava", noon() + Elapsed::minutes(80));
        assert_eq!(
            land(
                "strava",
                &[&next],
                true,
                Some(held.start_date()),
                &[&held, &next]
            ),
            Some(LandedSession {
                provider: "strava".to_owned(),
                activity_id: "s2".to_owned(),
                start: next.start_date(),
                sport: SportType::Ride,
                lasted: Elapsed::hours(1),
                first_in_store: false,
                found: noon(),
            }),
            "bug: a distinct ride after the newest held must land, named with its source"
        );
    }

    #[test]
    fn a_landed_session_lasts_the_time_its_sport_is_scored_on() {
        // carnet#2117: two hours out of which the watch saw 50 minutes moving.
        for (sport, lasted) in [
            (SportType::Hike, Elapsed::hours(2)),
            (SportType::Ride, Elapsed::minutes(50)),
        ] {
            let held = ride("g1", "garmin", noon() - Elapsed::hours(24));
            let next = ActivityBuilder::new("s2", "Out", sport, noon(), 7_200, "strava")
                .moving_time_seconds(3_000)
                .build();
            let landed = land(
                "strava",
                &[&next],
                true,
                Some(held.start_date()),
                &[&held, &next],
            )
            .unwrap();
            assert_eq!(
                landed.lasted,
                lasted,
                "bug: a routine about long activities reads the wrong length of a {:?}",
                next.sport_type()
            );
        }
    }

    #[test]
    fn the_newest_new_ride_of_a_write_lands() {
        let held = ride("g1", "garmin", noon());
        let first = ride("s2", "strava", noon() + Elapsed::hours(3));
        let second = ride("s3", "strava", noon() + Elapsed::hours(6));
        let landed = land(
            "strava",
            &[&first, &second],
            true,
            Some(held.start_date()),
            &[&held, &first, &second],
        )
        .expect("bug: a write of two new rides must land one");
        assert_eq!(
            landed.activity_id, "s3",
            "bug: the newest new ride must be the one landed"
        );
    }

    #[test]
    fn no_newer_session_never_lands() {
        let held = ride("g1", "garmin", noon());
        let next = ride("s2", "strava", noon() + Elapsed::hours(2));
        assert_eq!(
            land(
                "strava",
                &[&next],
                false,
                Some(held.start_date()),
                &[&held, &next]
            ),
            None,
            "bug: no newer session must never land"
        );
    }

    #[test]
    fn an_api_copy_sharing_a_held_session_reads_id_does_not_land() {
        let midnight = Timestamp::parse_from_rfc3339("2026-11-18T00:00:00Z").unwrap();
        // A session read of Strava keeps Strava's own id, under the `sciotte` key.
        let session_copy = ride("1234567", "sciotte", midnight);
        let api = ride("1234567", "strava", midnight + Elapsed::hours(10));
        assert_eq!(
            land(
                "strava",
                &[&api],
                true,
                Some(midnight),
                &[&session_copy, &api]
            ),
            None,
            "bug: the API copy of a held session read with the same id must not land"
        );
        let run = ActivityBuilder::new(
            "1234567",
            "Run",
            SportType::Run,
            midnight + Elapsed::hours(20),
            1_800,
            "strava",
        )
        .build();
        assert_eq!(
            land(
                "strava",
                &[&run],
                true,
                Some(midnight),
                &[&session_copy, &run]
            ),
            None,
            "bug: an id another source's held row carries must fail closed"
        );
    }
}
