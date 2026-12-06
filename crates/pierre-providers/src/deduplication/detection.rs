// ABOUTME: Groups recordings of one physical workout and merges each group into one session
// ABOUTME: Fragment, cross-provider and cross-sport matching; canonical row enriched from peers
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Session-merging algorithm.
//!
//! See [`merge_duplicates`] for the public entry point. Activities are sorted
//! by start time and every pair close enough in time to be the same workout is
//! tested against the matching rules; matching pairs are joined into groups
//! with a union-find, so a chain (watch ≈ bike computer ≈ Strava upload)
//! lands in one group whatever order the rows arrived in.

use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::{iter, mem};

use dravr_tronc::dates::{CivilDate, CivilTime, Elapsed, Timestamp};
use pierre_core::constants::oauth::providers as oauth_providers;
use pierre_core::models::{Activity, CalendarKey, SportType};
use serde::Serialize;

use dravr_barrage::authored;
use dravr_barrage::strava_edit::{edited_on_strava, StravaFigures};

use super::config::DedupConfig;
use crate::backend_resolver;
use crate::precedence::{
    activity_source, rank, two_recorders_of_one_relay, Ingress, Kind, Service, Source,
};

/// Minimum fraction of the shorter activity's duration that must overlap
/// with the longer one for records of DIFFERENT sports to be one workout.
///
/// Wrist-based trackers (WHOOP, Apple Watch) frequently misclassify
/// activities — a long bike ride shows up as a `Run` because the wrist moves
/// enough to trigger the wrong heuristic, while the GPS provider (Strava)
/// reports the same physical session as `Ride`. Substantial wall-clock overlap
/// between two providers' records is strong evidence of one workout whatever
/// the declared sport label.
const CROSS_SPORT_OVERLAP_FRACTION: f64 = 0.6;

/// Minimum share of the session's duration a recording must cover (in
/// percent) to be another recording of the WHOLE session and so fill the
/// canonical row's missing fields.
///
/// A second device that recorded one hour of a three-hour ride shares the
/// session but not its summary: its average heart rate or calories describe
/// that hour alone, so copying them onto the session would misreport it.
/// Recordings below this share still collapse into the group, they just donate
/// nothing.
const FULL_RECORDING_MIN_PERCENT: u64 = 80;

/// Largest share of the shorter row's duration (in percent) two timed rows of
/// a group may share and still be two pieces of the session rather than two
/// recordings of the same time.
///
/// An auto-split leaves pieces that touch end to start, give or take a few
/// seconds of clock skew; two devices recording the same ride share nearly all
/// of it. Anything past this share is the same time recorded twice.
const PIECE_MAX_OVERLAP_PERCENT: i64 = 10;

/// Result of session merging over an activity collection.
///
/// `raw_count` is the original row count; `session_count` collapses each
/// group into one canonical session. `groups` lists only multi-member
/// groups — single-row activities are absent from the vector.
#[derive(Debug, Clone, Serialize)]
pub struct FragmentReport {
    /// Total activities the merger saw, including every recording.
    pub raw_count: usize,
    /// Distinct training sessions after collapsing each group to one.
    pub session_count: usize,
    /// One entry per group of two or more recordings of the same workout.
    pub groups: Vec<FragmentGroup>,
}

/// A group of activities that all describe the same physical workout.
///
/// `canonical_id` is the row that stands for the session; the other members
/// of `fragment_ids` were folded into it and removed from the merged list.
#[derive(Debug, Clone, Serialize)]
pub struct FragmentGroup {
    /// Activity id of the canonical member of the group.
    pub canonical_id: String,
    /// All member ids, canonical first.
    pub fragment_ids: Vec<String>,
    /// Providers that recorded the session, canonical's first, each once.
    pub providers: Vec<String>,
    /// Sport type of the canonical member.
    pub sport_type: SportType,
    /// Earliest start time across all members.
    pub window_start: Timestamp,
    /// Latest end time (start + duration) across all members.
    pub window_end: Timestamp,
    /// Fields the canonical row took from another recording: those it
    /// lacked, and the title and sport the athlete gave the workout on
    /// Strava's copy (`name`, `sport_type`, `sport_type_detail`). The model
    /// reads this list, so [`UNREPORTED_FILL`] is left out of it.
    pub filled_fields: Vec<FilledField>,
}

/// A field a session can take from a recording without the report naming it.
/// The offset is the activity view's display: the agent's rows stay on one
/// calendar, the athlete's stored zone, and a merge note naming the recording's
/// clock would be a second one (the 2026-08-28 "two calendars in one prompt").
const UNREPORTED_FILL: &str = "utc_offset_seconds";

/// One field a canonical row took from a peer recording of its session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FilledField {
    /// Activity field name, as the canonical model spells it.
    pub field: &'static str,
    /// Provider of the recording the value came from.
    pub provider: String,
}

impl FragmentReport {
    /// Returns `true` when at least one multi-member group was merged.
    #[must_use]
    pub fn has_fragments(&self) -> bool {
        !self.groups.is_empty()
    }

    /// The part of this report that describes `sessions`, a page of the
    /// merged list: the groups whose canonical row is on the page, with the
    /// counts recomputed for that page alone.
    ///
    /// A merge runs over the whole fetched window, which can hold two
    /// thousand rows; a caller showing twenty of them reports on those twenty.
    #[must_use]
    pub fn scoped_to(&self, sessions: &[Activity]) -> Self {
        let groups: Vec<FragmentGroup> = self
            .groups
            .iter()
            .filter(|group| sessions.iter().any(|a| a.id() == group.canonical_id))
            .cloned()
            .collect();
        let folded: usize = groups.iter().map(|g| g.fragment_ids.len() - 1).sum();
        Self {
            raw_count: sessions.len() + folded,
            session_count: sessions.len(),
            groups,
        }
    }
}

/// Collapse every group of recordings of one workout into a single session.
///
/// Returns the merged list — input order preserved, each group represented by
/// its canonical row at that row's position — and a report naming every group
/// and every field the canonical row took from a peer.
///
/// Two activities are recordings of one workout when:
/// - **same sport, touching in time**: their `[start, end]` windows intersect
///   within `overlap_tolerance_secs` (auto-splits, re-uploads, a watch and a
///   bike computer on one provider or two), or
/// - **same sport, two providers**: their starts sit within
///   `time_window_minutes` — or on the same calendar day when either side is a
///   date-only session read (`T00:00:00`) — and their distances agree within
///   `distance_tolerance_pct` (or either lacks a distance), or
/// - **different sports, two providers** (or two recorders' copies under one
///   relay key, `precedence::two_recorders_of_one_relay`): their windows
///   overlap by at least [`CROSS_SPORT_OVERLAP_FRACTION`] of the shorter one.
///
/// Rows with no real start time never match on overlap: every midnight row
/// "overlaps" every other, which would fold distinct sessions together.
///
/// The start window and the day stand for a second provider's clock, or a
/// date-only row's lack of one, and neither says two recordings are one when
/// the rows say they are two (carnet#1381). Such a pairing joins its two
/// groups only after every touching pair has formed its own, start-window
/// pairings before date-only ones, closest distance first, and is refused
/// when it would put in one group two rows that are two workouts
/// ([`are_two_workouts`]): two distinct activities of one provider, its API,
/// its export and a timed capture counting as one, whose windows do not touch,
/// or two timed rows naming one device, whose one clock leaves no skew to
/// explain a gap past the tolerance. So a date-only row pairs with one
/// recording of its day, never with all of them: two same-day runs captured
/// date-only stay two workouts beside the two timed rows of another
/// connection. And two 8-minute rides six minutes apart stay two, whether both
/// sit in the Garmin and the Strava export or one sits in each and only the
/// watch they name ties them. Rows naming two devices or none still pair:
/// nothing says their clocks agree.
///
/// Whatever their times and sports, rows that carry one service's own
/// activity id are one workout ([`native_activity_id`]): the Garmin API's row
/// and the usr/pwd capture of the same Garmin activity (carnet#1155); the
/// Strava API's row, the usr/pwd capture and the athlete's imported export of
/// the same Strava activity (carnet#1242); likewise for TrainingPeaks and
/// COROS, the other services read both ways; the athlete's Garmin export,
/// keyed by Garmin's id, is a twin of the Garmin rows. Twins share their
/// recorder: a twin naming none (Strava's list row) stands as the one another
/// twin names ([`copy_sources`]).
///
/// A row Dravr wrote to record a planned session as done
/// ([`is_dravr_statement`]) states the day, the sport and the athlete's
/// report of a session another source usually recorded. It is a provider
/// apart from every other row, the relay holding it included, and two such
/// rows are two sessions: so it pairs date-only with one recording of its
/// sport on its day, the recording's day read on the clock it was recorded on
/// ([`pairing_day`]), and alone it stands as the session.
///
/// The canonical row is never a Dravr statement while the group holds
/// another copy; among the others it is the copy the one precedence rule
/// puts first ([`rank_activity_copy`], Athlete Data Consolidation §3.4): the
/// recording service's own copy (a Garmin watch's run: Garmin's row) over a
/// relay of it (Strava's, intervals.icu's), a recording device over Strava's
/// app and a wrist tracker's guess, a service's API over its export over its
/// capture; then — when the sources tie — the API row over a service's export
/// over its capture, then the copy carrying a GPS trace
/// ([`carries_gps_trace`]), then a distance, then the longest, then the
/// farthest, then the lowest id.
///
/// Except when the athlete edited the activity on Strava (carnet#1274, JF
/// 2026-10-30: "the original source, unless edited on Strava"): when
/// Strava's copy of the recording the canonical row stands for (one naming
/// that recording's device, or naming none: [`strava_copy_of`]) starts more
/// than 5 s off it or ends more than 5 s short of it, or its distance was
/// corrected (`dravr_barrage::strava_edit`, the rule the export import
/// applies), the
/// Strava copy stands for the session instead, its window and totals with
/// it ([`lift_edited_strava_copy`]). A session summed from pieces keeps its
/// sum: no single copy holds its totals.
///
/// Otherwise, when the athlete renamed or retyped Strava's copy (carnet#1315,
/// JF 2026-10-31), the session takes Strava's title and sport while every
/// figure stays the canonical row's ([`authored_on_strava`]): a title that is
/// not one Strava wrote by itself (`dravr_barrage::authored::is_strava_default_title`)
/// is a rename, and a sport that differs once a coarser Strava type is read as
/// the recording's finer one and the two services' vocabularies are set aside
/// (`dravr_barrage::authored::retyped_on_strava`: Strava's catch-all
/// `Workout`, pilates filed as yoga) is a retype. A retype takes Strava's
/// title too, even its own: the recorder's names the sport the workout is
/// not. Strava's copy is a list row only when no twin of it (its detail, its
/// export) names another recorder ([`strava_copy_of`]).
///
/// Every other member is then either a piece of the session or a recording of
/// it. A **piece** recorded time no row already counted recorded: it has the
/// canonical row's sport, it is not one service's activity id with any
/// better-ranked member (a piece or a recording), both have real start times,
/// and they share at most [`PIECE_MAX_OVERLAP_PERCENT`] of the shorter one's
/// duration, on any clock a twin of either carries. A row of another sport tied
/// in by the cross-sport rule is never a piece: a brick's run is not kilometres
/// of its ride. Nor is a row that only the start window ties to a counted one,
/// directly or through another copy: that match says one recording whose second
/// clock sits off, so the second row is a copy, unless touching rows run between
/// the two and make them legs of one ride. Members are tried
/// best-ranked first against the canonical row and the pieces already
/// counted, and the session sums the volume of every piece — distance, moving
/// time, elevation gain, and the calories, steps, provider training stress and
/// suffer score when every piece carries them — its elapsed time running from
/// the earliest piece's start to the latest one's end, stops between them
/// included (`Activity::extend_with_piece`): a ride the recorder split into
/// 70 km and 30 km is a 100 km session. Every other member is a **recording**
/// of time already counted — a second device, a second provider, an export or
/// a capture of the same activity — and adds no volume, so the same kilometre
/// is never counted twice. A recording that covers the canonical row's time
/// and the pieces' stands over their sum: when it ranks canonical, the pieces
/// overlap it and are recordings of it; when a piece ranks canonical, the
/// other pieces are summed and the whole-session recording, overlapping them,
/// adds nothing.
///
/// Each recording covering at least [`FULL_RECORDING_MIN_PERCENT`] of the
/// session's summed duration then fills the fields the canonical row lacks,
/// best-ranked member first; a field the canonical row carries is never
/// overwritten. A piece fills nothing: its averages describe its own part.
#[must_use]
pub fn merge_duplicates(
    activities: Vec<Activity>,
    config: &DedupConfig,
) -> (Vec<Activity>, FragmentReport) {
    let raw_count = activities.len();
    let mut member_sets = group_members(&activities, config);
    let sources = copy_sources(&activities);
    let device_named = device_named_activities(&activities);
    let mut strava_copies = Vec::with_capacity(member_sets.len());
    for members in &mut member_sets {
        members.sort_by(|&a, &b| {
            rank_activity_copy((&activities[a], &sources[a]), (&activities[b], &sources[b]))
        });
        lift_edited_strava_copy(&activities, &sources, &device_named, members);
        strava_copies.push(authored_on_strava(
            &activities,
            &sources,
            &device_named,
            members,
        ));
    }

    let mut slots: Vec<Option<Activity>> = activities.into_iter().map(Some).collect();
    let mut groups: Vec<FragmentGroup> = member_sets
        .iter()
        .zip(strava_copies)
        .filter_map(|(members, strava)| fold_group(&mut slots, members, strava, config))
        .collect();
    groups.sort_by_key(|g| g.window_start);

    let merged: Vec<Activity> = slots.into_iter().flatten().collect();
    let report = FragmentReport {
        raw_count,
        session_count: merged.len(),
        groups,
    };
    (merged, report)
}

/// The provider a merged recording is named by in the group's description,
/// which reaches the model as the activity list's merge line and as
/// `fragment_dedup`: the service the athlete connected, never a backend.
fn origin_name(activity: &Activity) -> String {
    backend_resolver::activity_origin(activity.provider(), activity.source()).to_owned()
}

/// Fold one group (members ranked canonical-first) into its canonical slot,
/// emptying every other member's slot, and describe what was merged. Groups
/// are disjoint, so every slot a group names is still occupied.
///
/// The canonical row first takes the volume of every piece of the session,
/// then the missing fields of every recording of the whole of it, then the
/// title and sport the athlete gave Strava's copy (`strava`, the member
/// holding it), as [`merge_duplicates`] documents.
fn fold_group(
    slots: &mut [Option<Activity>],
    members: &[usize],
    strava: Option<usize>,
    config: &DedupConfig,
) -> Option<FragmentGroup> {
    let (&canonical_index, peer_indices) = members.split_first()?;
    let mut canonical = slots[canonical_index].take()?;
    let peers: Vec<Activity> = peer_indices
        .iter()
        .filter_map(|&index| slots[index].take())
        .collect();

    let mut fragment_ids = vec![canonical.id().to_owned()];
    let mut providers = vec![origin_name(&canonical)];
    let mut window_start = canonical.start_date();
    let mut window_end = activity_end(&canonical);
    for peer in &peers {
        fragment_ids.push(peer.id().to_owned());
        let peer_origin = origin_name(peer);
        if !providers.contains(&peer_origin) {
            providers.push(peer_origin);
        }
        window_start = window_start.min(peer.start_date());
        window_end = window_end.max(activity_end(peer));
    }

    let pieces = classify_pieces(&canonical, &peers, config);
    for (peer, _) in peers.iter().zip(&pieces).filter(|(_, &piece)| piece) {
        canonical.extend_with_piece(peer);
    }
    let mut filled_fields = Vec::new();
    for (peer, _) in peers.iter().zip(&pieces).filter(|(_, &piece)| !piece) {
        if covers_session(peer, &canonical) {
            filled_fields.extend(
                canonical
                    .fill_missing_from(peer)
                    .into_iter()
                    .filter(|&field| field != UNREPORTED_FILL)
                    .map(|field| FilledField {
                        field,
                        provider: origin_name(peer),
                    }),
            );
        }
    }
    if let Some(copy) = peer_indices
        .iter()
        .position(|&index| Some(index) == strava)
        .map(|position| &peers[position])
    {
        filled_fields.extend(
            take_authored(&mut canonical, copy)
                .into_iter()
                .map(|field| FilledField {
                    field,
                    provider: origin_name(copy),
                }),
        );
    }

    let group = FragmentGroup {
        canonical_id: canonical.id().to_owned(),
        fragment_ids,
        providers,
        sport_type: canonical.sport_type().clone(),
        window_start,
        window_end,
        filled_fields,
    };
    slots[canonical_index] = Some(canonical);
    Some(group)
}

/// Whether `recording` is the row a merged `session` stands on.
///
/// A caller holding the rows it merged finds that row's stored key by it: the
/// merger never changes a canonical row's provider or id, and adding the pieces of
/// its session only moves its start earlier and its duration up.
#[must_use]
pub fn is_canonical_copy(recording: &Activity, session: &Activity) -> bool {
    recording.provider() == session.provider()
        && recording.id() == session.id()
        && session.start_date() <= recording.start_date()
        && recording.duration_seconds() <= session.duration_seconds()
}

/// Which of `peers` (ranked best first) are pieces of the session the
/// canonical row stands for, as [`merge_duplicates`] defines them: each is
/// tried against the canonical row and every piece already counted, so of two
/// copies of one stretch only the better-ranked is a piece.
///
/// A peer must also share the canonical row's sport, and must not be a native
/// twin of any better-ranked member, piece or recording: the twin of a
/// recording is that recording again, whatever clock it carries. So a peer
/// sharing a counted row's time through a twin of either is a recording of it
/// ([`on_other_time`]), and a peer only the start window ties to a counted row
/// is a copy of it, not a piece ([`off_clock_copies`]).
///
/// Read off the rows as recorded, before any piece's volume reaches the
/// canonical row, whose window then spans the whole session.
fn classify_pieces(canonical: &Activity, peers: &[Activity], config: &DedupConfig) -> Vec<bool> {
    let canonical_sport = sport_key(canonical.sport_type());
    let rows: Vec<&Activity> = iter::once(canonical).chain(peers).collect();
    let mut runs = touching_runs(&rows, config);
    let mut copies = off_clock_copies(&rows, &mut runs, config);
    let mut counted = vec![0];
    peers
        .iter()
        .enumerate()
        .map(|(position, peer)| {
            let index = position + 1;
            let piece = sport_key(peer.sport_type()) == canonical_sport
                && !rows[..index]
                    .iter()
                    .any(|better| are_native_twins(peer, better))
                && counted.iter().all(|&row| {
                    on_other_time(&rows, index, row)
                        && (copies.find(index) != copies.find(row)
                            || runs.find(index) == runs.find(row))
                });
            if piece {
                counted.push(index);
            }
            piece
        })
        .collect()
}

/// The rows of one group joined by real windows alone ([`Match::Timed`]): each
/// set is one stretch of riding, however many legs it holds.
fn touching_runs(rows: &[&Activity], config: &DedupConfig) -> DisjointSets {
    let mut runs = DisjointSets::new(rows.len());
    for (index, row) in rows.iter().enumerate() {
        for (offset, other) in rows[index + 1..].iter().enumerate() {
            if workout_match(row, other, config) == Match::Timed {
                runs.union(index, index + 1 + offset);
            }
        }
    }
    runs
}

/// The rows of one group that hold one recording on several clocks: rows only
/// the start window ties ([`Match::StartWindow`], their starts and distances
/// agreeing, their windows not touching, no touching rows running between
/// them), and twins, each with the rows those tie in turn. Two rows in one run
/// stay legs of it, whatever set they land in.
fn off_clock_copies(
    rows: &[&Activity],
    runs: &mut DisjointSets,
    config: &DedupConfig,
) -> DisjointSets {
    let mut copies = DisjointSets::new(rows.len());
    for (index, row) in rows.iter().enumerate() {
        for (offset, other) in rows[index + 1..].iter().enumerate() {
            let later = index + 1 + offset;
            if are_native_twins(row, other)
                || (runs.find(index) != runs.find(later)
                    && workout_match(row, other, config) == Match::StartWindow)
            {
                copies.union(index, later);
            }
        }
    }
    copies
}

/// True when rows `a` and `b` recorded two different stretches of time on every
/// clock their twins carry ([`is_other_piece`]). A date-only twin has no clock,
/// so it says nothing.
fn on_other_time(rows: &[&Activity], a: usize, b: usize) -> bool {
    clocks_of(rows, a).all(|row_a| clocks_of(rows, b).all(|row_b| is_other_piece(row_a, row_b)))
}

/// Row `index` and its twins on a real clock.
fn clocks_of<'rows>(
    rows: &'rows [&'rows Activity],
    index: usize,
) -> impl Iterator<Item = &'rows Activity> {
    let row = rows[index];
    iter::once(row).chain(
        rows.iter()
            .copied()
            .filter(move |other| has_known_time(other) && are_native_twins(row, other)),
    )
}

/// True when `a` and `b` carry one service's own activity id
/// ([`native_activity_id`]): two rows of one workout.
fn are_native_twins(a: &Activity, b: &Activity) -> bool {
    matches!(
        (native_activity_id(a), native_activity_id(b)),
        (Some((service_a, id_a, _)), Some((service_b, id_b, _)))
            if service_a == service_b && id_a == id_b
    )
}

/// True when `a` and `b` recorded two different stretches of time: both have
/// a real start and a duration, and they share at most
/// [`PIECE_MAX_OVERLAP_PERCENT`] of the shorter's duration.
fn is_other_piece(a: &Activity, b: &Activity) -> bool {
    let shorter = a.duration_seconds().min(b.duration_seconds());
    if shorter == 0 || !has_known_time(a) || !has_known_time(b) {
        return false;
    }
    let overlap_start = a.start_date().max(b.start_date());
    let overlap_end = activity_end(a).min(activity_end(b));
    let overlap = (overlap_end - overlap_start).num_seconds().max(0);
    overlap.saturating_mul(100)
        <= i64::try_from(shorter)
            .unwrap_or(i64::MAX)
            .saturating_mul(PIECE_MAX_OVERLAP_PERCENT)
}

/// True when `peer` recorded at least [`FULL_RECORDING_MIN_PERCENT`] of the
/// session's duration (the canonical row's, its pieces' volume included) —
/// another recording of the whole session rather than of a part of it.
fn covers_session(peer: &Activity, canonical: &Activity) -> bool {
    peer.duration_seconds().saturating_mul(100)
        >= canonical
            .duration_seconds()
            .saturating_mul(FULL_RECORDING_MIN_PERCENT)
}

/// How a row of a service's own activity came in, best first: the
/// tie-break between twins of one activity whose sources tie under the one
/// rule ([`path_rank`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum TwinPath {
    /// The service's API (`garmin`, `strava`, ...).
    Api,
    /// The athlete's export of the service (`strava_archive`,
    /// `garmin_archive`): the original recording and its real start, but not
    /// the edits made since.
    Archive,
    /// The connection using usr/pwd from Dravr (`sciotte`), whose list read
    /// can carry only the day.
    Credentials,
}

/// The service whose own activity id a row is keyed by, the id, and the path
/// the row came in by.
///
/// Every service Dravr reads both through its API and through the connection
/// using usr/pwd (the mirror pairs [`backend_resolver`] holds: Strava, Garmin,
/// TrainingPeaks, COROS) keys both rows by its own activity id: the API's row
/// under the service's name, the capture under the mirror backend with the
/// service as its source. Garmin's API row and capture share Garmin's
/// `activityId` (carnet#1155), and the athlete's Garmin export
/// (`garmin_archive`) keys each activity by it too; Strava's API row, capture
/// and the athlete's imported export (`strava_archive`, keyed by its
/// `Activity ID`) share Strava's activity id (carnet#1242). Within one
/// service the same id is the same workout. `None` for every other row,
/// whose ids name nothing in common.
fn native_activity_id(activity: &Activity) -> Option<(&str, &str, TwinPath)> {
    let provider = activity.provider();
    let (service, path) = if provider == oauth_providers::STRAVA_ARCHIVE {
        (oauth_providers::STRAVA, TwinPath::Archive)
    } else if provider == oauth_providers::GARMIN_ARCHIVE {
        (oauth_providers::GARMIN, TwinPath::Archive)
    } else if backend_resolver::is_mirror_backend(provider) {
        (
            backend_resolver::activity_origin(provider, activity.source()),
            TwinPath::Credentials,
        )
    } else if backend_resolver::mirror_backend_for(provider).is_some() {
        (provider, TwinPath::Api)
    } else {
        return None;
    };
    Some((service, activity.id(), path))
}

/// The service and the service's own activity id a row is keyed by, when
/// its copies share it ([`native_activity_id`]): two rows with the same key
/// are one workout.
///
/// The one test of "the same activity" a caller outside the merger uses, so
/// that a walk picking which activities to read and the merger counting them
/// never disagree about which rows are copies.
#[must_use]
pub fn native_activity_key(activity: &Activity) -> Option<(&str, &str)> {
    native_activity_id(activity).map(|(service, id, _)| (service, id))
}

/// The source each row stands as under the one rule: its own
/// ([`activity_source`]), except that a row naming no recorder takes the one
/// a native twin of it names.
///
/// Twins are one activity, so they share its recorder; only some of them say
/// which it is. Strava's list row names no device while its detail and the
/// athlete's export name the Garmin watch, so without this the list row would
/// rank as Strava's own recording and the export, as Garmin's relayed, would
/// stand over the API's copy of its own activity. When twins name different
/// recorders the best-ranked one is taken, so the result never depends on
/// arrival order.
fn copy_sources(activities: &[Activity]) -> Vec<Source> {
    let mut sources: Vec<Source> = activities.iter().map(activity_source).collect();
    let mut recorders: HashMap<(&str, &str), Source> = HashMap::new();
    for (activity, &source) in activities.iter().zip(&sources) {
        let Some((service, id, _)) = native_activity_id(activity) else {
            continue;
        };
        if source.ingress != Ingress::Relay {
            continue;
        }
        recorders
            .entry((service, id))
            .and_modify(|best| {
                if rank(Kind::Activity, &source, best) == Ordering::Less {
                    *best = source;
                }
            })
            .or_insert(source);
    }
    for (activity, source) in activities.iter().zip(sources.iter_mut()) {
        if activity.device_name().is_some() || source.ingress == Ingress::Relay {
            continue;
        }
        if let Some(recorder) =
            native_activity_id(activity).and_then(|(service, id, _)| recorders.get(&(service, id)))
        {
            *source = *recorder;
        }
    }
    sources
}

/// Where a row's path puts it among copies whose sources tie: an API row
/// (or any row no service keys by its own id) first, then an export, then a
/// usr/pwd capture. A rank per row, so ordering by it stays a total order.
fn path_rank(activity: &Activity) -> u8 {
    match native_activity_id(activity).map(|(_, _, path)| path) {
        None | Some(TwinPath::Api) => 0,
        Some(TwinPath::Archive) => 1,
        Some(TwinPath::Credentials) => 2,
    }
}

/// The order the copies of one workout stand in, best first: every copy
/// before a Dravr statement ([`is_dravr_statement`]), whose day and report
/// fill what the recording lacks but never stand over its start and figures;
/// then the one precedence rule over each copy's source
/// (`dravr_equilibre::precedence::rank` for [`Kind::Activity`], each source as
/// [`copy_sources`] reads it), then the path the copy came in by
/// ([`path_rank`]: a service's API over its export over its capture, for twins
/// whose sources tie), then [`canonical_order`].
///
/// Each step is a total order over its rows, so this is one too: the pick is
/// deterministic whatever order the copies arrived in.
///
/// LIMITATION(registre#1388): `rank_activity_copy` takes no per-athlete source order, so
/// an athlete cannot stand intervals.icu's copy over Strava's when both relay one recording.
fn rank_activity_copy(
    (a, a_source): (&Activity, &Source),
    (b, b_source): (&Activity, &Source),
) -> Ordering {
    is_dravr_statement(a)
        .cmp(&is_dravr_statement(b))
        .then_with(|| rank(Kind::Activity, a_source, b_source))
        .then_with(|| path_rank(a).cmp(&path_rank(b)))
        .then_with(|| canonical_order(a, b))
}

/// Whether `activity` is a row Dravr wrote to record a planned session as
/// done: its `source` is the key Dravr gave it, which starts with
/// [`CalendarKey::DONE_PREFIX`]. It carries the day the session was stated
/// for, at UTC midnight, never a time.
fn is_dravr_statement(activity: &Activity) -> bool {
    activity
        .source()
        .is_some_and(|source| source.starts_with(CalendarKey::DONE_PREFIX))
}

/// Whether two rows come from two sources, as the matching rules read
/// providers: two provider keys, two recorders writing into one relay
/// ([`two_recorders_of_one_relay`]), or a Dravr statement beside any row that
/// is not one. Two Dravr statements are one source, Dravr, stating two
/// sessions.
fn two_sources(a: &Activity, b: &Activity) -> bool {
    match (is_dravr_statement(a), is_dravr_statement(b)) {
        (false, false) => a.provider() != b.provider() || two_recorders_of_one_relay(a, b),
        (stated_a, stated_b) => stated_a != stated_b,
    }
}

/// Move the copy Strava holds of the canonical row's recording ahead of it
/// when the athlete edited it there, as [`merge_duplicates`] documents.
///
/// Strava's copy is the best-ranked member Strava holds (its API's row, the
/// athlete's export, the usr/pwd capture) with a real start that can be its
/// copy of the canonical row's recording ([`strava_copy_of`]).
fn lift_edited_strava_copy(
    activities: &[Activity],
    sources: &[Source],
    device_named: &HashSet<(&str, &str)>,
    members: &mut Vec<usize>,
) {
    let Some(&canonical) = members.first() else {
        return;
    };
    let origin = &activities[canonical];
    if is_strava_copy(origin) || !has_known_time(origin) || holds_pieces(activities, members) {
        return;
    }
    let origin_service = sources[canonical].service;
    let edited = members.iter().position(|&index| {
        let copy = &activities[index];
        is_strava_copy(copy)
            && has_known_time(copy)
            && strava_copy_of(copy, sources[index], origin_service, device_named)
    });
    if let Some(position) =
        edited.filter(|&p| edited_on_strava(&StravaFigures::of(&activities[members[p]]), origin))
    {
        let row = members.remove(position);
        members.insert(0, row);
    }
}

/// The member holding Strava's copy of the canonical row's recording, whose
/// title and sport the session takes when the athlete changed them there
/// ([`take_authored`]); `None` when the canonical row is a Strava copy itself
/// (Strava's copy already stands, its title and sport with it).
///
/// Strava's copy is the best-ranked member Strava holds that can be its copy
/// of the canonical row's recording ([`strava_copy_of`]). Every Strava copy in
/// the group must be one Strava activity (its API row, the athlete's export,
/// the usr/pwd capture of the same id): two Strava activities are two pieces
/// of the session, and neither one's title is the session's.
fn authored_on_strava(
    activities: &[Activity],
    sources: &[Source],
    device_named: &HashSet<(&str, &str)>,
    members: &[usize],
) -> Option<usize> {
    let &canonical = members.first()?;
    if is_strava_copy(&activities[canonical]) {
        return None;
    }
    let origin_service = sources[canonical].service;
    let mut copies = members.iter().copied().filter(|&index| {
        is_strava_copy(&activities[index])
            && strava_copy_of(
                &activities[index],
                sources[index],
                origin_service,
                device_named,
            )
    });
    let best = copies.next()?;
    let strava_id = |index: usize| native_activity_id(&activities[index]).map(|(_, id, _)| id);
    copies
        .all(|index| strava_id(index) == strava_id(best))
        .then_some(best)
}

/// Give `session` the title and sport the athlete gave Strava's `copy` of its
/// recording, when the athlete renamed or retyped it there, as
/// [`merge_duplicates`] documents; returns the fields that changed.
fn take_authored(session: &mut Activity, copy: &Activity) -> Vec<&'static str> {
    let retyped = authored::retyped_on_strava(copy.sport_type(), session.sport_type());
    let renamed = !authored::is_strava_default_title(copy.name());
    if !(retyped || renamed) {
        return Vec::new();
    }
    let sport = if retyped {
        copy.sport_type().clone()
    } else {
        session.sport_type().clone()
    };
    session.overlay_authored_from(copy, &sport)
}

/// Whether Strava's copy `activities[index]`, standing as `source`, can be
/// its copy of a recording `origin` made: it names that service's device
/// (relayed), or neither it nor any twin of it names a recorder.
///
/// Strava's list rows name no device, only its detail does, so a copy naming
/// nothing is tied to the recording by its merge group: it is the same
/// workout. A copy naming another recorder (Strava's own app, another
/// brand's device) is a second recording, never an edit of this one, and so
/// is a list row whose detail or export names one (`device_named`, from
/// [`device_named_activities`]): twins are one activity. A list row no twin
/// speaks for stays tied by its group alone; nothing Strava's list returns
/// tells a relay from its app.
fn strava_copy_of(
    copy: &Activity,
    source: Source,
    origin: Service,
    device_named: &HashSet<(&str, &str)>,
) -> bool {
    (source.service == origin && source.ingress == Ingress::Relay)
        || (source.service == Service::Strava
            && copy.device_name().is_none()
            && native_activity_id(copy)
                .is_none_or(|(service, id, _)| !device_named.contains(&(service, id))))
}

/// The service activities (service, native id) some copy of which names the
/// device that recorded it: a detail, an export.
fn device_named_activities(activities: &[Activity]) -> HashSet<(&str, &str)> {
    activities
        .iter()
        .filter(|activity| activity.device_name().is_some())
        .filter_map(|activity| native_activity_id(activity).map(|(service, id, _)| (service, id)))
        .collect()
}

/// Whether a group holds members of one sport recording different stretches of
/// time, which forbids reading Strava's copy as an edit of the canonical row:
/// they are pieces, whose sum no single copy holds, or a copy on a clock minutes
/// off ([`off_clock_copies`]), whose start says nothing of a crop.
fn holds_pieces(activities: &[Activity], members: &[usize]) -> bool {
    members.iter().enumerate().any(|(position, &a)| {
        members[position + 1..].iter().any(|&b| {
            sport_key(activities[a].sport_type()) == sport_key(activities[b].sport_type())
                && is_other_piece(&activities[a], &activities[b])
        })
    })
}

/// Whether `activity` is one of Strava's copies of an activity: the API's
/// row, the athlete's export or the usr/pwd capture.
fn is_strava_copy(activity: &Activity) -> bool {
    native_activity_id(activity).is_some_and(|(service, _, _)| service == oauth_providers::STRAVA)
}

/// Canonical ranking between copies whose sources tie: carries a GPS trace,
/// then a distance, then longest, then farthest, then lowest id. A total
/// order, so the pick is deterministic for any input. Reached only through
/// [`rank_activity_copy`].
///
/// GPS comes first because a wrist tracker's copy can carry a distance of its
/// own (WHOOP reports one) while it names the sport by guess; the recording
/// with a route is the one whose sport, name and figures describe the session.
fn canonical_order(a: &Activity, b: &Activity) -> Ordering {
    carries_gps_trace(b)
        .cmp(&carries_gps_trace(a))
        .then_with(|| has_distance(b).cmp(&has_distance(a)))
        .then_with(|| b.duration_seconds().cmp(&a.duration_seconds()))
        .then_with(|| {
            distance_of(b)
                .partial_cmp(&distance_of(a))
                .unwrap_or(Ordering::Equal)
        })
        .then_with(|| a.id().cmp(b.id()))
}

/// Whether the activity's own payload carries a GPS trace: a route overview
/// that is not blank, or a start position.
#[must_use]
pub fn carries_gps_trace(activity: &Activity) -> bool {
    activity
        .summary_polyline()
        .is_some_and(|encoded| !encoded.trim().is_empty())
        || (activity.start_latitude().is_some() && activity.start_longitude().is_some())
}

fn has_distance(activity: &Activity) -> bool {
    activity.distance_meters().is_some_and(|d| d > 0.0)
}

fn distance_of(activity: &Activity) -> f64 {
    activity.distance_meters().unwrap_or(0.0)
}

/// Partition activity indices into groups of two or more recordings of one
/// workout. Groups come back in no particular order; singletons are dropped.
fn group_members(activities: &[Activity], config: &DedupConfig) -> Vec<Vec<usize>> {
    let mut order: Vec<usize> = (0..activities.len()).collect();
    order.sort_by_key(|&i| activities[i].start_date());

    let slack = Elapsed::seconds(i64::try_from(config.overlap_tolerance_secs).unwrap_or(0))
        .max(Elapsed::minutes(config.time_window_minutes));
    let mut sets = DisjointSets::new(activities.len());
    // One service's activity id is one workout, whatever the times say: a
    // usr/pwd row read date-only sits at midnight, beyond the time-sorted
    // reach of the API row's or the export's exact start, and may carry the
    // sport the athlete relabelled it to.
    let mut by_native_id: HashMap<(&str, &str), usize> = HashMap::new();
    for (index, activity) in activities.iter().enumerate() {
        if let Some((service, id, _)) = native_activity_id(activity) {
            match by_native_id.get(&(service, id)) {
                Some(&first) => sets.union(first, index),
                None => {
                    by_native_id.insert((service, id), index);
                }
            }
        }
    }
    // Start-window and date-only pairings wait until every touching pair has
    // formed its groups, then join closest distance first, so each lands on
    // the recording it describes rather than on whichever came first.
    let mut start_window: Vec<(f64, usize, usize)> = Vec::new();
    let mut date_only: Vec<(f64, usize, usize)> = Vec::new();
    let holds_statement = activities.iter().any(is_dravr_statement);
    for (pos, &i) in order.iter().enumerate() {
        let a = &activities[i];
        let horizon = activity_end(a) + slack;
        let a_day = a.start_date().utc_date();
        let statement_reach = a_day.succ().unwrap_or(a_day);
        for &j in &order[pos + 1..] {
            let b = &activities[j];
            // Sorted by start: once `b` starts past `a`'s horizon on a later
            // calendar day, no later row can match `a` either. Same-day rows
            // stay in reach for the date-only session-read match.
            //
            // A Dravr statement pairs by the recording's local day
            // ([`pairing_day`]), which can be the UTC day after the
            // statement's (an evening west of UTC) or before it (a night just
            // past midnight east of UTC, which sorts first): a pair holding
            // one stays in reach one UTC day further. Every other pair stops
            // where it always did.
            let b_day = b.start_date().utc_date();
            if b.start_date() > horizon && b_day > a_day {
                if !holds_statement || b_day > statement_reach {
                    break;
                }
                if !(is_dravr_statement(a) || is_dravr_statement(b)) {
                    continue;
                }
            }
            match workout_match(a, b, config) {
                Match::Timed => sets.union(i, j),
                Match::StartWindow => start_window.push((distance_gap(a, b), i, j)),
                Match::DateOnly => date_only.push((distance_gap(a, b), i, j)),
                Match::None => {}
            }
        }
    }
    join_unless_two_workouts(activities, &mut sets, start_window, config);
    join_unless_two_workouts(activities, &mut sets, date_only, config);

    let mut by_root: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for index in 0..activities.len() {
        by_root.entry(sets.find(index)).or_default().push(index);
    }
    by_root.into_values().filter(|m| m.len() > 1).collect()
}

/// Join each pair's groups, closest distance first, unless that would put two
/// workouts in one group.
fn join_unless_two_workouts(
    activities: &[Activity],
    sets: &mut DisjointSets,
    mut pairs: Vec<(f64, usize, usize)>,
    config: &DedupConfig,
) {
    pairs.sort_by(|x, y| x.0.partial_cmp(&y.0).unwrap_or(Ordering::Equal));
    for (_, i, j) in pairs {
        let (root_i, root_j) = (sets.find(i), sets.find(j));
        if root_i != root_j
            && !holds_two_workouts(
                activities,
                &sets.members[root_i],
                &sets.members[root_j],
                config,
            )
        {
            sets.union(i, j);
        }
    }
}

/// How two rows matched under the rules documented on [`merge_duplicates`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Match {
    /// Not one workout.
    None,
    /// One workout by their real windows: touching, or for two sports
    /// overlapping.
    Timed,
    /// One workout by close starts and distance, on two providers' real
    /// clocks whose windows do not touch.
    StartWindow,
    /// One workout by day and distance, one side carrying only the day.
    DateOnly,
}

/// The matching rules documented on [`merge_duplicates`], "two providers"
/// read as [`two_sources`].
fn workout_match(a: &Activity, b: &Activity, config: &DedupConfig) -> Match {
    let two_providers = two_sources(a, b);
    let both_timed = has_known_time(a) && has_known_time(b);
    if sport_key(a.sport_type()) != sport_key(b.sport_type()) {
        return if two_providers && both_timed && overlaps_substantially(a, b) {
            Match::Timed
        } else {
            Match::None
        };
    }
    if both_timed && windows_touch(a, b, config.overlap_tolerance_secs) {
        Match::Timed
    } else if !(two_providers && starts_and_distances_agree(a, b, config)) {
        Match::None
    } else if both_timed {
        Match::StartWindow
    } else {
        Match::DateOnly
    }
}

/// How far apart two rows' distances sit, `0` when either lacks one: the
/// order start-window and date-only pairings are tried in.
fn distance_gap(a: &Activity, b: &Activity) -> f64 {
    match (a.distance_meters(), b.distance_meters()) {
        (Some(da), Some(db)) => (da - db).abs(),
        _ => 0.0,
    }
}

/// Whether joining groups `left` and `right` would put two workouts in one
/// group ([`are_two_workouts`]).
fn holds_two_workouts(
    activities: &[Activity],
    left: &[usize],
    right: &[usize],
    config: &DedupConfig,
) -> bool {
    left.iter().any(|&x| {
        right
            .iter()
            .any(|&y| are_two_workouts(&activities[x], &activities[y], config))
    })
}

/// Whether two rows of two groups are two workouts, which no row matching
/// both can make one. Rows whose real windows touch never are: they may be
/// pieces of one recording.
///
/// - One provider, two ids: a provider lists each of its workouts once, and
///   its export and a timed capture key them by its own id ([`one_provider`]).
///   Rows of one id are twins of one workout, never two.
/// - One device named by two timed rows: one device has one clock, so a gap
///   past the tolerance is time between two recordings, not skew. A date-only
///   row has no clock to compare, and two rows naming no device name no clock.
fn are_two_workouts(a: &Activity, b: &Activity, config: &DedupConfig) -> bool {
    let both_timed = has_known_time(a) && has_known_time(b);
    if both_timed && windows_touch(a, b, config.overlap_tolerance_secs) {
        return false;
    }
    let two_ids = one_provider(a, b) && a.id() != b.id();
    let one_device = both_timed && a.device_name().is_some() && a.device_name() == b.device_name();
    two_ids || one_device
}

/// Whether two rows are one provider's activities: the same key, or two timed
/// rows one service keys by its own id ([`native_activity_id`]). A date-only
/// capture has no clock to say a second ride from a copy of the first.
///
/// A Dravr statement and a row of the relay holding it are not: the
/// statement is Dravr's copy of a session, not one of the relay's own
/// ([`two_sources`]). Two Dravr statements are, as two sessions Dravr stated.
fn one_provider(a: &Activity, b: &Activity) -> bool {
    (a.provider() == b.provider() && is_dravr_statement(a) == is_dravr_statement(b))
        || (has_known_time(a)
            && has_known_time(b)
            && matches!(
                (native_activity_id(a), native_activity_id(b)),
                (Some((service_a, _, _)), Some((service_b, _, _))) if service_a == service_b
            ))
}

/// Same-sport windows intersect within `tolerance_secs` of each other.
fn windows_touch(a: &Activity, b: &Activity, tolerance_secs: u64) -> bool {
    let tolerance = Elapsed::seconds(i64::try_from(tolerance_secs).unwrap_or(0));
    a.start_date() <= activity_end(b) + tolerance && b.start_date() <= activity_end(a) + tolerance
}

/// Two providers' records of one sport: starts close (or the same day when
/// either is a date-only session read, each on its [`pairing_day`]) and
/// distances within tolerance when both carry one.
fn starts_and_distances_agree(a: &Activity, b: &Activity, config: &DedupConfig) -> bool {
    let starts_agree = if has_known_time(a) && has_known_time(b) {
        (a.start_date() - b.start_date()).num_minutes().abs() <= config.time_window_minutes
    } else {
        pairing_day(a, b) == pairing_day(b, a)
    };
    if !starts_agree {
        return false;
    }
    match (a.distance_meters(), b.distance_meters()) {
        (Some(da), Some(db)) => {
            let longer = da.max(db);
            longer > 0.0 && (da - db).abs() / longer * 100.0 < config.distance_tolerance_pct
        }
        _ => true,
    }
}

/// The day `row` falls on when it is matched date-only against `other`: its
/// UTC date, except for a timed row matched against a Dravr statement.
///
/// A statement sits at UTC midnight of the day the athlete stated, their own
/// day; a timed row then falls on its local day, its start on the clock it was
/// recorded on (`utc_offset_seconds`), or on its UTC date when it carries no
/// offset. A 19:30 class in Montréal is 00:30 UTC the next day, yet it is the
/// class of the day the athlete stated. A date-only capture keeps the UTC date
/// on both sides.
fn pairing_day(row: &Activity, other: &Activity) -> CivilDate {
    let offset = row
        .utc_offset_seconds()
        .filter(|_| is_dravr_statement(other) && has_known_time(row))
        .map_or(0, i64::from);
    (row.start_date() + Elapsed::seconds(offset)).utc_date()
}

/// Wall-clock overlap covers at least [`CROSS_SPORT_OVERLAP_FRACTION`] of the
/// shorter activity. Zero-length rows never qualify.
fn overlaps_substantially(a: &Activity, b: &Activity) -> bool {
    let shorter = a.duration_seconds().min(b.duration_seconds());
    if shorter == 0 {
        return false;
    }
    let overlap_start = a.start_date().max(b.start_date());
    let overlap_end = activity_end(a).min(activity_end(b));
    let overlap = (overlap_end - overlap_start).num_seconds();
    if overlap <= 0 {
        return false;
    }
    #[allow(clippy::cast_precision_loss)]
    // bounded by single-activity durations; far below f64 limits
    let fraction = overlap as f64 / shorter as f64;
    fraction >= CROSS_SPORT_OVERLAP_FRACTION
}

/// True when the activity has a real start time-of-day. A date-only session
/// list read yields `T00:00:00` (UTC midnight) when the start time is
/// unknown; such rows never match on temporal overlap.
fn has_known_time(activity: &Activity) -> bool {
    activity.start_date().utc_time() != CivilTime::MIDNIGHT
}

/// Stable string key for a [`SportType`]. `SportType::Other("Trail Run")` is
/// distinguished from `SportType::Run`; coalescing near-cousin sports is the
/// cross-sport overlap rule's job, which demands two providers (or recorders).
fn sport_key(sport: &SportType) -> String {
    match sport {
        SportType::Other(label) => format!("other:{label}"),
        named => format!("{named:?}"),
    }
}

/// Activity end timestamp = `start_date + duration_seconds`. Saturates on
/// overflow (impossible for plausible durations but keeps the arithmetic
/// total).
fn activity_end(activity: &Activity) -> Timestamp {
    let duration = Elapsed::seconds(i64::try_from(activity.duration_seconds()).unwrap_or(i64::MAX));
    activity.start_date() + duration
}

/// Minimal union-find over activity indices, path-halving on `find`, that
/// also keeps each root's members (what a start-window or date-only pairing
/// is checked against).
struct DisjointSets {
    parent: Vec<usize>,
    members: Vec<Vec<usize>>,
}

impl DisjointSets {
    fn new(len: usize) -> Self {
        Self {
            parent: (0..len).collect(),
            members: (0..len).map(|index| vec![index]).collect(),
        }
    }

    fn find(&mut self, mut index: usize) -> usize {
        while self.parent[index] != index {
            self.parent[index] = self.parent[self.parent[index]];
            index = self.parent[index];
        }
        index
    }

    fn union(&mut self, a: usize, b: usize) {
        let (root_a, root_b) = (self.find(a), self.find(b));
        if root_a != root_b {
            let (root, child) = (root_a.min(root_b), root_a.max(root_b));
            self.parent[child] = root;
            let moved = mem::take(&mut self.members[child]);
            self.members[root].extend(moved);
        }
    }
}

#[cfg(test)]
mod tests {
    use dravr_tronc::dates::Timestamp;
    use pierre_core::constants::oauth::providers as oauth_providers;
    use pierre_core::models::{Activity, ActivityBuilder, CalendarKey, SportType};

    use super::{merge_duplicates, native_activity_key, FilledField};
    use crate::deduplication::DedupConfig;

    /// 10:00 in Montréal (EST, UTC−5) on 2026-12-05.
    fn ten_am_montreal() -> Timestamp {
        Timestamp::parse_from_rfc3339("2026-12-05T15:00:00Z").unwrap()
    }

    /// A one-hour session of `sport` on 2026-12-05 starting at `start`.
    fn session(id: &str, sport: SportType, start: Timestamp, provider: &str) -> ActivityBuilder {
        ActivityBuilder::new(id, "Morning Crossfit", sport, start, 3_600, provider)
    }

    /// Dravr's record, on intervals.icu, of a CrossFit class done on
    /// 2026-12-05, for planned event `event_id`: the day, no time, the
    /// athlete's RPE and notes.
    fn dravr_statement(id: &str, event_id: &str) -> Activity {
        dravr_statement_on(id, event_id, "2026-12-05")
    }

    /// [`dravr_statement`] for a class done on `day` (`YYYY-MM-DD`).
    fn dravr_statement_on(id: &str, event_id: &str, day: &str) -> Activity {
        let day = Timestamp::parse_from_rfc3339(&format!("{day}T00:00:00Z")).unwrap();
        ActivityBuilder::new(
            id,
            "CrossFit class",
            SportType::Crossfit,
            day,
            3_600,
            oauth_providers::INTERVALS_ICU,
        )
        .source(format!("{}{event_id}", CalendarKey::DONE_PREFIX))
        .perceived_exertion(7.0)
        .description("Heavy squats".to_owned())
        .build()
    }

    /// The athlete's CrossFit on Strava at 10:00 and Dravr's record of the
    /// same class are one session: Strava's recording stands, its id and
    /// start, and takes the RPE and notes only the record carries.
    #[test]
    fn a_dravr_statement_of_a_strava_session_adds_its_report_and_no_session() {
        let strava = session(
            "s-cf",
            SportType::Crossfit,
            ten_am_montreal(),
            oauth_providers::STRAVA,
        )
        .build();
        let statement = dravr_statement("i900", "123");

        let (merged, report) = merge_duplicates(vec![statement, strava], &DedupConfig::default());

        assert_eq!(
            merged.len(),
            1,
            "bug: Dravr's record of the class counted it a second time: {merged:?}"
        );
        let class = &merged[0];
        assert_eq!(
            class.id(),
            "s-cf",
            "bug: Dravr's record stood over Strava's recording of the class"
        );
        assert_eq!(
            class.start_date(),
            ten_am_montreal(),
            "bug: the session lost the time Strava recorded"
        );
        assert_eq!(
            class.perceived_exertion(),
            Some(7.0),
            "bug: the RPE only Dravr's record carries never reached the session"
        );
        assert_eq!(
            class.description(),
            Some("Heavy squats"),
            "bug: the notes only Dravr's record carries never reached the session"
        );
        assert_eq!(
            report.groups.len(),
            1,
            "bug: one session held twice is one group: {report:?}"
        );
        let group = &report.groups[0];
        assert_eq!(
            group.fragment_ids,
            vec!["s-cf", "i900"],
            "bug: the group is not Strava's recording, then Dravr's record"
        );
        assert!(
            group.filled_fields.contains(&FilledField {
                field: "perceived_exertion",
                provider: oauth_providers::INTERVALS_ICU.to_owned(),
            }),
            "bug: the report does not name the RPE the record filled: {group:?}"
        );
    }

    /// A wrist tracker's guess ranks below intervals.icu's own entries in the
    /// service table, yet it is a recording and Dravr's record is not: the
    /// recording stands.
    #[test]
    fn a_dravr_statement_stands_after_every_recording_whatever_its_service() {
        let whoop = session(
            "w-cf",
            SportType::Crossfit,
            ten_am_montreal(),
            oauth_providers::WHOOP,
        )
        .build();

        let (merged, _) = merge_duplicates(
            vec![dravr_statement("i900", "123"), whoop],
            &DedupConfig::default(),
        );

        assert_eq!(
            merged.len(),
            1,
            "bug: Dravr's record of the class counted it a second time: {merged:?}"
        );
        assert_eq!(
            merged[0].id(),
            "w-cf",
            "bug: Dravr's record stood over WHOOP's recording of the class"
        );
        assert_eq!(
            merged[0].start_date(),
            ten_am_montreal(),
            "bug: the session lost the time WHOOP recorded"
        );
    }

    /// intervals.icu holds both its copy of Strava's recording and Dravr's
    /// record: two rows of one relay, yet not two of its activities. All
    /// three copies are one session.
    #[test]
    fn a_dravr_statement_joins_the_recording_its_own_relay_holds() {
        let strava = session(
            "s-cf",
            SportType::Crossfit,
            ten_am_montreal(),
            oauth_providers::STRAVA,
        )
        .build();
        let relayed = session(
            "i800",
            SportType::Crossfit,
            ten_am_montreal(),
            oauth_providers::INTERVALS_ICU,
        )
        .source(oauth_providers::STRAVA)
        .build();

        let (merged, report) = merge_duplicates(
            vec![relayed, dravr_statement("i900", "123"), strava],
            &DedupConfig::default(),
        );

        assert_eq!(
            merged.len(),
            1,
            "bug: one class held by Strava, intervals.icu and Dravr's record is not one session: {merged:?}"
        );
        assert_eq!(
            merged[0].id(),
            "s-cf",
            "bug: Strava's own copy of its recording does not stand for the session"
        );
        assert_eq!(
            report.groups[0].fragment_ids.len(),
            3,
            "bug: a copy of the class was left out of its group: {report:?}"
        );
    }

    /// A class no device recorded: Dravr's record is the session.
    #[test]
    fn a_dravr_statement_alone_stands_as_the_session() {
        let (merged, report) = merge_duplicates(
            vec![dravr_statement("i900", "123")],
            &DedupConfig::default(),
        );

        assert_eq!(
            merged.len(),
            1,
            "bug: the record of a class no device recorded was dropped: {merged:?}"
        );
        assert_eq!(merged[0].id(), "i900", "bug: the session is not the record");
        assert!(
            report.groups.is_empty(),
            "bug: a row alone was reported merged: {report:?}"
        );
    }

    /// A ride on the day of the class is another session, not the class.
    #[test]
    fn a_dravr_statement_never_joins_a_session_of_another_sport() {
        let ride = session(
            "s-ride",
            SportType::Ride,
            ten_am_montreal(),
            oauth_providers::STRAVA,
        )
        .distance_meters(30_000.0)
        .build();

        let (merged, report) = merge_duplicates(
            vec![dravr_statement("i900", "123"), ride],
            &DedupConfig::default(),
        );

        assert_eq!(
            merged.len(),
            2,
            "bug: the class merged into a ride of the same day: {merged:?}"
        );
        assert!(
            report.groups.is_empty(),
            "bug: a ride and a class were reported one session: {report:?}"
        );
    }

    /// Two classes recorded done on one day, one of them on Strava: the
    /// recorded one is one session with its record, the other stands alone.
    #[test]
    fn two_dravr_statements_of_one_day_stay_two_sessions() {
        let strava = session(
            "s-cf",
            SportType::Crossfit,
            ten_am_montreal(),
            oauth_providers::STRAVA,
        )
        .build();

        let (merged, report) = merge_duplicates(
            vec![
                dravr_statement("i900", "123"),
                dravr_statement("i901", "124"),
                strava,
            ],
            &DedupConfig::default(),
        );

        assert_eq!(
            merged.len(),
            2,
            "bug: two classes stated done on one day are not two sessions: {merged:?}"
        );
        assert_eq!(
            report.groups.len(),
            1,
            "bug: only Strava's recording has a copy to merge: {report:?}"
        );
        assert_eq!(
            report.groups[0].fragment_ids.len(),
            2,
            "bug: both records joined the one recording: {report:?}"
        );
        assert_eq!(
            report.groups[0].canonical_id, "s-cf",
            "bug: a record stood over Strava's recording"
        );
    }

    /// Only Dravr's record ranks last: a date-only capture of Strava stands
    /// over WHOOP's guess at the same session, by the service table.
    #[test]
    fn a_date_only_capture_keeps_its_rank_over_a_wrist_tracker() {
        let day = Timestamp::parse_from_rfc3339("2026-12-05T00:00:00Z").unwrap();
        let capture = session("16101", SportType::Crossfit, day, oauth_providers::SCIOTTE)
            .source(oauth_providers::STRAVA)
            .build();
        let whoop = session(
            "w-cf",
            SportType::Crossfit,
            ten_am_montreal(),
            oauth_providers::WHOOP,
        )
        .build();

        let (merged, _) = merge_duplicates(vec![whoop, capture], &DedupConfig::default());

        assert_eq!(
            merged.len(),
            1,
            "bug: the capture and WHOOP's copy of one session did not merge: {merged:?}"
        );
        assert_eq!(
            merged[0].id(),
            "16101",
            "bug: a date-only capture of Strava lost its rank over WHOOP's guess"
        );
    }

    /// Montréal (EST) is UTC−5: 19:30 on 2026-12-05 is 00:30 UTC on 2026-12-06.
    fn half_past_seven_pm_montreal() -> Timestamp {
        Timestamp::parse_from_rfc3339("2026-12-06T00:30:00Z").unwrap()
    }

    /// Strava's recording of an evening class in Montréal, 19:30 local on
    /// 2026-12-05, on the clock it was recorded on.
    fn montreal_evening_class() -> Activity {
        session(
            "s-cf",
            SportType::Crossfit,
            half_past_seven_pm_montreal(),
            oauth_providers::STRAVA,
        )
        .utc_offset_seconds(-18_000)
        .build()
    }

    /// A class at 19:30 in Montréal falls on the next UTC day, yet it is the
    /// class the athlete stated done on its local day: one session, the
    /// recording standing.
    #[test]
    fn a_montreal_evening_recording_joins_the_statement_of_its_local_day() {
        let (merged, report) = merge_duplicates(
            vec![dravr_statement("i905", "123"), montreal_evening_class()],
            &DedupConfig::default(),
        );

        assert_eq!(
            merged.len(),
            1,
            "bug: an evening class west of UTC counted twice beside its statement: {merged:?}"
        );
        assert_eq!(
            (merged[0].id(), merged[0].start_date()),
            ("s-cf", half_past_seven_pm_montreal()),
            "bug: the recording must stand for the class, at its time"
        );
        assert_eq!(
            report.groups[0].fragment_ids,
            vec!["s-cf", "i905"],
            "bug: the group is not the recording, then its statement: {report:?}"
        );
    }

    /// The same evening class shares its UTC day with the statement of the
    /// next local day, which is another class.
    #[test]
    fn a_montreal_evening_recording_never_joins_the_next_days_statement() {
        let (merged, report) = merge_duplicates(
            vec![
                dravr_statement_on("i906", "124", "2026-12-06"),
                montreal_evening_class(),
            ],
            &DedupConfig::default(),
        );

        assert_eq!(
            merged.len(),
            2,
            "bug: a class of 2026-12-05 merged into the statement of 2026-12-06: {merged:?}"
        );
        assert!(
            report.groups.is_empty(),
            "bug: two days' classes were reported one session: {report:?}"
        );
    }

    /// Paris (CET) is UTC+1: 00:30 on 2026-12-05 is 23:30 UTC on 2026-12-04,
    /// sorting before the statement of 2026-12-05. It joins that statement,
    /// never the statement of 2026-12-04 it shares its UTC day with.
    #[test]
    fn a_paris_after_midnight_recording_joins_the_statement_of_its_local_day() {
        let recording = session(
            "s-cf",
            SportType::Crossfit,
            Timestamp::parse_from_rfc3339("2026-12-04T23:30:00Z").unwrap(),
            oauth_providers::STRAVA,
        )
        .utc_offset_seconds(3_600)
        .build();

        let (merged, report) = merge_duplicates(
            vec![
                dravr_statement_on("i904", "122", "2026-12-04"),
                recording,
                dravr_statement_on("i905", "123", "2026-12-05"),
            ],
            &DedupConfig::default(),
        );

        assert_eq!(
            merged.len(),
            2,
            "bug: two days' statements and one class are not two sessions: {merged:?}"
        );
        assert_eq!(
            report.groups.len(),
            1,
            "bug: only the class has a copy to merge: {report:?}"
        );
        assert_eq!(
            report.groups[0].fragment_ids,
            vec!["s-cf", "i905"],
            "bug: the class just past midnight in Paris did not join its local day's statement: {report:?}"
        );
    }

    /// Tokyo (JST) is UTC+9: a 06:00 class on 2026-12-05 is 21:00 UTC on
    /// 2026-12-04, hours before the statement's UTC midnight and past the
    /// start window: the scan still reaches the statement.
    #[test]
    fn a_tokyo_morning_recording_joins_the_statement_of_its_local_day() {
        let recording = session(
            "s-cf",
            SportType::Crossfit,
            Timestamp::parse_from_rfc3339("2026-12-04T21:00:00Z").unwrap(),
            oauth_providers::STRAVA,
        )
        .utc_offset_seconds(32_400)
        .build();

        let (merged, _) = merge_duplicates(
            vec![recording, dravr_statement("i905", "123")],
            &DedupConfig::default(),
        );

        assert_eq!(
            merged.len(),
            1,
            "bug: a morning class east of UTC counted twice beside its statement: {merged:?}"
        );
        assert_eq!(
            merged[0].id(),
            "s-cf",
            "bug: the recording must stand for the class"
        );
    }

    /// The local day is a statement's rule alone. A date-only capture keeps
    /// pairing by UTC date, a statement elsewhere in the window included: the
    /// capture of 2026-12-05 stays apart from Garmin's 19:30 Montréal run,
    /// which sits on the next UTC day.
    #[test]
    fn a_date_only_capture_keeps_pairing_by_utc_date_beside_a_statement() {
        let capture = session(
            "16101",
            SportType::Crossfit,
            Timestamp::parse_from_rfc3339("2026-12-05T00:00:00Z").unwrap(),
            oauth_providers::SCIOTTE,
        )
        .source(oauth_providers::STRAVA)
        .build();
        let garmin = session(
            "g-cf",
            SportType::Crossfit,
            half_past_seven_pm_montreal(),
            oauth_providers::GARMIN,
        )
        .utc_offset_seconds(-18_000)
        .build();

        let (merged, report) = merge_duplicates(
            vec![
                capture,
                garmin,
                dravr_statement_on("i903", "120", "2026-12-03"),
            ],
            &DedupConfig::default(),
        );

        assert_eq!(
            merged.len(),
            3,
            "bug: a date-only capture paired by the local day only a statement reads: {merged:?}"
        );
        assert!(
            report.groups.is_empty(),
            "bug: the capture and a run of another UTC day were reported one session: {report:?}"
        );
    }

    /// The other side of the same rule: a date-only capture still pairs with
    /// a timed row of its UTC day, as it did, though that row's local day
    /// (22:00 on 2026-12-04 in Montréal) is the day before.
    #[test]
    fn a_date_only_capture_still_pairs_with_a_row_of_its_utc_day() {
        let capture = session(
            "16101",
            SportType::Crossfit,
            Timestamp::parse_from_rfc3339("2026-12-05T00:00:00Z").unwrap(),
            oauth_providers::SCIOTTE,
        )
        .source(oauth_providers::STRAVA)
        .build();
        let garmin = session(
            "g-cf",
            SportType::Crossfit,
            Timestamp::parse_from_rfc3339("2026-12-05T03:00:00Z").unwrap(),
            oauth_providers::GARMIN,
        )
        .utc_offset_seconds(-18_000)
        .build();

        let (merged, _) = merge_duplicates(
            vec![
                capture,
                garmin,
                dravr_statement_on("i903", "120", "2026-12-03"),
            ],
            &DedupConfig::default(),
        );

        assert_eq!(
            merged.len(),
            2,
            "bug: a date-only capture stopped pairing by UTC date: {merged:?}"
        );
        assert!(
            merged.iter().any(|row| row.id() == "i903"),
            "bug: the statement of another day was folded into the capture's session"
        );
    }

    fn row(id: &str, provider: &str, source: Option<&str>) -> Activity {
        let start = Timestamp::parse_from_rfc3339("2026-11-07T13:00:00Z").unwrap();
        let builder = ActivityBuilder::new(id, "Ride", SportType::Ride, start, 3_600, provider);
        match source {
            Some(source) => builder.source(source).build(),
            None => builder.build(),
        }
    }

    /// Strava's API row, its session capture and the athlete's export of one
    /// activity share Strava's id, so they are one activity; a row of a
    /// service with no such pair names nothing in common.
    #[test]
    fn copies_of_one_strava_activity_share_its_native_key() {
        let api = row("16101", oauth_providers::STRAVA, None);
        let session = row(
            "16101",
            oauth_providers::SCIOTTE,
            Some(oauth_providers::STRAVA),
        );
        let export = row("16101", oauth_providers::STRAVA_ARCHIVE, None);
        assert_eq!(
            native_activity_key(&api),
            Some(("strava", "16101")),
            "bug: an API row is keyed by Strava's own activity id"
        );
        assert_eq!(
            native_activity_key(&session),
            native_activity_key(&api),
            "bug: a session row shares its API copy's key"
        );
        assert_eq!(
            native_activity_key(&export),
            native_activity_key(&api),
            "bug: an export row shares its API copy's key"
        );
        assert_eq!(
            native_activity_key(&row("w1", oauth_providers::WHOOP, None)),
            None,
            "bug: a WHOOP row's id names nothing a Strava row shares"
        );
    }
}
