// ABOUTME: What a call made under a detailed consent grant may reach: its streams, tier, data window and budgets
// ABOUTME: Resolved once at authentication from the grant's stored document, carried by AuthResult into dispatch

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The grant ceiling (owl PDPP §3, plan slice 3 item 6).
//!
//! A delegated token minted under a grant whose `authorization_details` name a
//! preset reads only what that preset grants: its streams (without the raw
//! ones on a `summary` grant), up to its `max_tier`, no row dated before the
//! window's `since`, within its budgets. [`GrantCeiling`] is that reach,
//! resolved from the grant's resolved document when the token is admitted and
//! carried with the call wherever it runs. A plain grant, and every credential
//! that is not a delegated token, has none: it reads what it read before.
//!
//! A document that does not read, or whose window was never frozen, is a
//! refusal ([`GrantCeiling::from_document`] errs), never a plain grant: a
//! ceiling that cannot be resolved must not widen the call.
//!
//! ## A step-up child (carnet#1544 slice 4b)
//!
//! A grant with a live step-up child carries the child's own ceiling
//! ([`GrantCeiling::child`]): its picked streams, at its tier, window and
//! budgets, and its step-up terms. A call runs under exactly one of the two,
//! chosen by what the tool reads ([`GrantCeiling::for_streams`]): the
//! parent's when it covers every stream, else the child's when that does.
//! So a child adds streams and never widens the parent's own: the parent's
//! streams keep its T1 tier and 90-day window, and only the child's picked
//! streams reach T2, for two years back, under the child's budgets.
//!
//! T2 itself opens for an outside client only through [`Self::opens_t2`]:
//! the child's step-up is `owner_verified`, its host stood on a T2 basis at
//! consent (its metadata document, or for a client with none its own claim,
//! [`super::host_profile`]), and the per-request claim of the call still
//! says T2 ([`Self::with_request_host_tier`]), the stricter winning.

use dravr_barrage::{Preset, Stream, Tier};
use dravr_tronc::dates::{CivilDate, Timestamp, Zone};
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::StepUpTerms;

use super::authorization_details::{
    AccessMode, Budgets, GrantDocument, Representation, ResolvedDetails,
};

/// What a call made under a detailed consent grant may reach.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrantCeiling {
    /// The tenant the call is made in, which the grant was read under
    pub tenant_id: String,
    /// The consent grant the call is made under (`oauth_client_grants.id`)
    pub client_grant_id: String,
    /// The streams the grant reads: the preset's, without its raw streams on
    /// a summary grant
    pub streams: Vec<Stream>,
    /// The highest tier a call under the grant may read
    pub max_tier: Tier,
    /// The earliest moment a row the grant reads may be dated: the athlete's
    /// local midnight starting the grant's window, or a later instant a
    /// one-off request's `time_range` named, in UTC. It falls inside
    /// [`Self::first_day`], not always at its start
    pub since: Timestamp,
    /// The first of the athlete's days a daily row the grant reads may be
    /// dated, in their zone
    pub first_day: CivilDate,
    /// The grant's request and row budgets
    pub budgets: Budgets,
    /// Whether the grant is consumed by the first call that reads under it
    pub single_use: bool,
    /// The step-up a child grant was approved with; `None` on a parent.
    /// Boxed: a ceiling rides in many futures, and a parent carries none
    pub step_up: Option<Box<StepUpTerms>>,
    /// The tier the call's own per-request Host Profile claim declares (owl
    /// §6.2 carrier B); `None` when the call carries none
    pub request_host_tier: Option<Tier>,
    /// The grant's live step-up child, which a call reading only its streams
    /// runs under instead ([`Self::for_streams`])
    pub child: Option<Box<Self>>,
}

impl GrantCeiling {
    /// The ceiling of grant `client_grant_id` in `tenant_id`, approved for
    /// `details`, for an athlete in `zone`.
    ///
    /// # Errors
    /// An internal error when the details' window was never frozen: a grant
    /// stores its details only once the athlete approved them.
    pub fn of_details(
        tenant_id: &str,
        client_grant_id: &str,
        details: &ResolvedDetails,
        zone: &Zone,
    ) -> AppResult<Self> {
        let since = details.since().ok_or_else(|| {
            AppError::internal("A grant's authorization details carry no frozen window")
        })?;
        let preset = details.preset();
        // A picking preset reads the streams the owner picked, each among its
        // own; every other preset its own.
        let streams = if preset.picks_streams() {
            details
                .picked_streams()
                .into_iter()
                .filter(|stream| preset.streams().contains(stream))
                .collect()
        } else {
            preset
                .streams()
                .iter()
                .copied()
                .filter(|stream| {
                    details.representation() == Representation::SummaryAndRaw
                        || !preset.raw_streams().contains(stream)
                })
                .collect()
        };
        Ok(Self {
            tenant_id: tenant_id.to_owned(),
            client_grant_id: client_grant_id.to_owned(),
            streams,
            max_tier: details.max_tier(),
            since,
            first_day: zone.date_at(since),
            budgets: details.budgets(),
            single_use: details.access_mode() == AccessMode::SingleUse,
            step_up: None,
            request_host_tier: None,
            child: None,
        })
    }

    /// This ceiling with `child`, the ceiling of its live step-up child
    /// approved with `terms`.
    #[must_use]
    pub fn with_child(mut self, mut child: Self, terms: StepUpTerms) -> Self {
        child.step_up = Some(Box::new(terms));
        child.child = None;
        self.child = Some(Box::new(child));
        self
    }

    /// This ceiling, its child's included, for a call whose per-request Host
    /// Profile claim declares `tier` (`None`: it declares none).
    #[must_use]
    pub fn with_request_host_tier(mut self, tier: Option<Tier>) -> Self {
        self.request_host_tier = tier;
        if let Some(child) = &mut self.child {
            child.request_host_tier = tier;
        }
        self
    }

    /// The ceiling a call reading `streams` runs under: this grant's own
    /// (without its child) when it covers every one of them at its tier, else
    /// its child's when that covers every one, else this grant's own, which
    /// then refuses the call. A call reading no stream runs under this
    /// grant's own.
    #[must_use]
    pub fn for_streams(&self, streams: &[Stream]) -> Self {
        let covers = |ceiling: &Self| {
            streams
                .iter()
                .all(|stream| ceiling.holds(*stream) && ceiling.reaches(stream.tier()))
        };
        let own = Self {
            child: None,
            ..self.clone()
        };
        if streams.is_empty() || covers(&own) {
            return own;
        }
        match self.child.as_deref() {
            Some(child) if covers(child) => child.clone(),
            _ => own,
        }
    }

    /// Whether a step-up could cure a call reading `streams` this ceiling
    /// refuses: each is a stream a one-off question may pick (owl §3.1, the
    /// summary streams of tiers T0 to T2), this grant's own does not cover
    /// one of them, and one of them is T2. A T3 stream never qualifies.
    ///
    /// A step-up is the athlete's passkey confirmation for health records (owl
    /// §6.1: every T2 grant). A call reading only T0 or T1 streams its grant
    /// leaves out (a sleep grant's call for workouts) is not cured by a
    /// one-off T2 question: it stays `stream_not_granted`, which the client
    /// answers by asking for another preset.
    #[must_use]
    pub fn step_up_cures(&self, streams: &[Stream]) -> bool {
        let own = self.for_streams(&[]);
        let one_off = Preset::OneOffQuestion.streams();
        !streams.is_empty()
            && streams.iter().all(|stream| one_off.contains(stream))
            && streams.iter().any(|stream| stream.tier() == Tier::T2)
            && streams
                .iter()
                .any(|stream| !own.holds(*stream) || !own.reaches(stream.tier()))
    }

    /// Whether a T2 `stream` opens to an outside client under this ceiling:
    /// it is a step-up child's that holds `stream` at T2, the athlete stepped
    /// up `owner_verified`, and its host stood on a T2 basis at consent and
    /// declares T2 on this call (the stricter carrier wins: a call declaring less, or
    /// nothing, opens nothing). The athlete's `sensitive_t2` switch is asked
    /// besides, by the tier gate.
    #[must_use]
    pub fn opens_t2(&self, stream: Stream) -> bool {
        self.step_up.as_deref().is_some_and(StepUpTerms::opens_t2)
            && self.request_host_tier == Some(Tier::T2)
            && stream.tier() == Tier::T2
            && self.holds(stream)
            && self.reaches(Tier::T2)
    }

    /// The ceiling of grant `client_grant_id` in `tenant_id`, from the
    /// document it stored, for an athlete in `zone`.
    ///
    /// # Errors
    /// An internal error when the document does not read as resolved details
    /// this server wrote, or carries no frozen window, and for an agent-write
    /// document: no read ceiling is ever built from a grant that reads
    /// nothing, so a read held to one fails closed.
    pub fn from_document(
        tenant_id: &str,
        client_grant_id: &str,
        document: &str,
        zone: &Zone,
    ) -> AppResult<Self> {
        match GrantDocument::from_document(document)? {
            GrantDocument::DataAccess(details) => {
                Self::of_details(tenant_id, client_grant_id, &details, zone)
            }
            GrantDocument::AgentWrite(_) => Err(AppError::internal(
                "An agent-write grant reads nothing: no read ceiling is built from it",
            )),
        }
    }

    /// Whether a row dated `at` falls inside the grant's window.
    #[must_use]
    pub fn admits_moment(&self, at: Timestamp) -> bool {
        at >= self.since
    }

    /// Whether a daily row of the athlete's `day` falls inside the window.
    #[must_use]
    pub fn admits_day(&self, day: CivilDate) -> bool {
        day >= self.first_day
    }

    /// Whether a row stored at `at` falls inside the window, when `at` may be
    /// a moment or a day alone: a FHIR date with no time is stored at that
    /// day's UTC midnight.
    ///
    /// A UTC midnight is read as the day it names ([`Self::admits_day`]),
    /// any other instant as a moment ([`Self::admits_moment`]). West of UTC
    /// the UTC midnight of [`Self::first_day`] falls before [`Self::since`];
    /// when [`Self::since`] is a requested instant late in that day, so does
    /// the next day's, while both days are inside the window. A row timed at
    /// exactly 00:00Z reads as its day.
    #[must_use]
    pub fn admits_stored(&self, at: Timestamp) -> bool {
        self.admits_moment(at)
            || (utc_midnight(at.utc_date()) == Some(at) && self.admits_day(at.utc_date()))
    }

    /// The earliest stored instant a row inside the window can carry: the
    /// earlier of [`Self::since`] and the UTC midnight of [`Self::first_day`].
    ///
    /// A row dated by a day alone (a daily record's `local_date`, a FHIR
    /// date with no time) is stored at that day's UTC midnight, which for an
    /// athlete west of UTC falls before [`Self::since`] on the window's first
    /// day. The one coarse floor a stored read binds into its query; which of
    /// the rows at or above it are inside the window, [`Self::admits_stored`]
    /// decides.
    #[must_use]
    pub fn floor(&self) -> Timestamp {
        utc_midnight(self.first_day).map_or(self.since, |midnight| midnight.min(self.since))
    }

    /// Whether the grant reads `stream`.
    #[must_use]
    pub fn holds(&self, stream: Stream) -> bool {
        self.streams.contains(&stream)
    }

    /// Whether the grant reads data of `tier`.
    #[must_use]
    pub fn reaches(&self, tier: Tier) -> bool {
        tier <= self.max_tier
    }
}

/// The UTC midnight starting `day`, where a row dated by that day alone is
/// stored; `None` outside the calendar.
fn utc_midnight(day: CivilDate) -> Option<Timestamp> {
    day.and_hms(0, 0, 0)
        .ok()
        .and_then(|midnight| midnight.and_utc().ok())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::oauth2_server::authorization_details::{preset_defaults, Preset, ResolvedDetails};
    use dravr_tronc::dates::Elapsed;
    use pierre_core::models::{HostProfileBasis, OWNER_VERIFIED_ACR};
    const MCP: &str = "https://mcp.example.test/mcp";

    fn approved(details: &ResolvedDetails) -> ResolvedDetails {
        details.freeze(Timestamp::now(), &Zone::utc()).unwrap().0
    }

    #[test]
    fn a_training_coach_grant_holds_its_preset_streams_raw_included() {
        let ceiling = GrantCeiling::of_details(
            "tenant",
            "g",
            &approved(&preset_defaults(Preset::TrainingCoach, MCP)),
            &Zone::utc(),
        )
        .unwrap();
        assert!(
            ceiling.holds(Stream::Workout) && ceiling.holds(Stream::WorkoutRaw),
            "bug: a training grant lost its sessions or their samples"
        );
        assert!(
            !ceiling.holds(Stream::WorkoutRoute),
            "a preset never names a route"
        );
        assert!(
            !ceiling.holds(Stream::CardioRaw),
            "bug: a training grant reads another preset's raw stream"
        );
        assert!(
            ceiling.reaches(Tier::T1) && !ceiling.reaches(Tier::T2),
            "bug: a training grant's tier ceiling is not T1"
        );
        assert_eq!(
            ceiling.budgets.requests_per_hour, 120,
            "bug: the ceiling lost the grant's hourly budget"
        );
    }

    #[test]
    fn a_summary_grant_holds_no_raw_stream() {
        let ceiling = GrantCeiling::of_details(
            "tenant",
            "g",
            &approved(&preset_defaults(Preset::SleepCoach, MCP)),
            &Zone::utc(),
        )
        .unwrap();
        assert!(
            ceiling.holds(Stream::Sleep),
            "bug: a sleep grant lost its nights"
        );
        assert!(
            !ceiling.holds(Stream::Workout) && !ceiling.holds(Stream::WorkoutRaw),
            "bug: a sleep grant reads sessions"
        );
    }

    #[test]
    fn an_unfrozen_or_unreadable_document_is_no_ceiling_and_no_plain_grant() {
        let unfrozen = preset_defaults(Preset::TrainingCoach, MCP);
        assert!(
            GrantCeiling::of_details("tenant", "g", &unfrozen, &Zone::utc()).is_err(),
            "bug: an unfrozen document resolved to a ceiling"
        );
        assert!(
            GrantCeiling::from_document("tenant", "g", "not a document", &Zone::utc()).is_err(),
            "bug: an unreadable document resolved to a ceiling"
        );
        let document = approved(&unfrozen).to_document().unwrap();
        let ceiling = GrantCeiling::from_document("tenant", "g", &document, &Zone::utc()).unwrap();
        assert_eq!(
            ceiling.client_grant_id, "g",
            "bug: the ceiling names another grant"
        );
    }

    #[test]
    fn the_window_admits_rows_from_its_first_local_day_on() {
        let zone = Zone::from_name("America/Montreal").unwrap();
        let details = preset_defaults(Preset::TrainingCoach, MCP)
            .freeze(Timestamp::now(), &zone)
            .unwrap()
            .0;
        let ceiling = GrantCeiling::of_details("tenant", "g", &details, &zone).unwrap();
        assert_eq!(
            zone.start_of_day(ceiling.first_day).unwrap(),
            ceiling.since,
            "bug: the window's first day and its moment disagree"
        );
        assert!(
            ceiling.admits_day(ceiling.first_day),
            "bug: the window's first day is outside it"
        );
        assert!(
            !ceiling.admits_day(ceiling.first_day.checked_sub_days(1).unwrap()),
            "bug: the day before the window is inside it"
        );
        assert!(
            ceiling.admits_moment(ceiling.since),
            "bug: the window's first moment is outside it"
        );
        assert!(
            !ceiling.admits_moment(ceiling.since - Elapsed::seconds(1)),
            "bug: the moment before the window is inside it"
        );
        // West of UTC the first day's UTC midnight, where a day-dated row is
        // stored, comes before its local midnight: the floor is the earlier.
        let utc_midnight = ceiling
            .first_day
            .and_hms(0, 0, 0)
            .unwrap()
            .and_utc()
            .unwrap();
        assert!(
            utc_midnight < ceiling.since,
            "fixture: Montreal is west of UTC"
        );
        assert_eq!(
            ceiling.floor(),
            utc_midnight,
            "bug: a row stored on the window's first day fell below the floor"
        );
    }

    /// S1: a one-off request's `time_range.since` late in the athlete's
    /// evening, west of UTC, is frozen as is, so the UTC midnight of the day
    /// after the window's first day lies before `since`. A row dated by that
    /// day alone is inside the window; one timed in the hours before `since`
    /// is not. Before `admits_stored`, the read admitted only the first day's
    /// UTC midnight below `since` and dropped the next one.
    #[test]
    fn a_stored_day_after_a_late_requested_since_is_inside_the_window() {
        use crate::oauth2_server::authorization_details::{parse_authorization_details, resolve};
        let zone = Zone::from_name("America/Montreal").unwrap();
        let day = (Timestamp::now() - Elapsed::days(4)).utc_date();
        let midnight = utc_midnight(day).unwrap();
        // 02:00Z is 21:00 or 22:00 in Montreal on the day before.
        let requested = midnight + Elapsed::hours(2);
        let raw = serde_json::json!([
            {"type": "https://pdpp.dev/data-access", "source": {"id": MCP},
             "selection_preset": "one_off_question",
             "time_range": {"since": requested.to_rfc3339()},
             "streams": [{"name": "labs.summary"}]},
            {"type": "https://dravr.ai/pdpp/health-profile/v0/health-constraints",
             "applies_to": 0, "critical": true, "max_tier": "T2"},
        ]);
        let details = resolve(
            &parse_authorization_details(&raw.to_string())
                .unwrap()
                .data_access
                .unwrap(),
            &[MCP],
        )
        .unwrap()
        .freeze(Timestamp::now(), &zone)
        .unwrap()
        .0;
        let ceiling = GrantCeiling::of_details("tenant", "c", &details, &zone).unwrap();
        assert_eq!(
            ceiling.since, requested,
            "fixture: the requested since is frozen as is"
        );
        let first_day = day.checked_sub_days(1).unwrap();
        assert_eq!(
            ceiling.first_day, first_day,
            "fixture: since lies in the evening before its UTC date"
        );
        assert_eq!(
            ceiling.floor(),
            utc_midnight(first_day).unwrap(),
            "bug: the floor is not the first day's UTC midnight"
        );
        assert!(
            ceiling.admits_stored(midnight),
            "bug: a row dated by the day after the first day was left out"
        );
        assert!(
            ceiling.admits_stored(ceiling.floor()),
            "bug: a row dated by the window's first day was left out"
        );
        assert!(
            ceiling.admits_stored(requested),
            "bug: the window's first moment was left out"
        );
        assert!(
            !ceiling.admits_stored(midnight + Elapsed::hours(1)),
            "bug: a row timed before the requested since was admitted"
        );
        assert!(
            !ceiling.admits_stored(utc_midnight(first_day.checked_sub_days(1).unwrap()).unwrap()),
            "bug: a row dated by the day before the window was admitted"
        );
    }

    fn one_off(streams: &[&str]) -> ResolvedDetails {
        use crate::oauth2_server::authorization_details::{parse_authorization_details, resolve};
        let picked: Vec<_> = streams
            .iter()
            .map(|name| serde_json::json!({"name": name}))
            .collect();
        let raw = serde_json::json!([
            {"type": "https://pdpp.dev/data-access", "source": {"id": MCP},
             "selection_preset": "one_off_question", "streams": picked},
            {"type": "https://dravr.ai/pdpp/health-profile/v0/health-constraints",
             "applies_to": 0, "critical": true, "max_tier": "T2"},
        ]);
        approved(
            &resolve(
                &parse_authorization_details(&raw.to_string())
                    .unwrap()
                    .data_access
                    .unwrap(),
                &[MCP],
            )
            .unwrap(),
        )
    }

    fn terms(acr: &str, tier: &str) -> StepUpTerms {
        StepUpTerms {
            parent_grant_id: "g".to_owned(),
            auth_time: Timestamp::now(),
            acr: acr.to_owned(),
            host_profile_basis: HostProfileBasis::DeclaredCimd,
            host_profile_tier: tier.to_owned(),
        }
    }

    fn with_labs_child(acr: &str, tier: &str) -> GrantCeiling {
        let parent = GrantCeiling::of_details(
            "tenant",
            "g",
            &approved(&preset_defaults(Preset::TrainingCoach, MCP)),
            &Zone::utc(),
        )
        .unwrap();
        let child =
            GrantCeiling::of_details("tenant", "c", &one_off(&["labs.summary"]), &Zone::utc())
                .unwrap();
        parent.with_child(child, terms(acr, tier))
    }

    #[test]
    fn a_call_runs_under_the_parent_unless_only_the_child_covers_it() {
        let ceiling = with_labs_child(OWNER_VERIFIED_ACR, "T2");
        let sleep = ceiling.for_streams(&[Stream::Sleep]);
        assert_eq!(
            sleep.client_grant_id, "g",
            "bug: a parent stream ran under the child"
        );
        assert!(
            sleep.child.is_none(),
            "bug: the effective ceiling kept a child"
        );
        let labs = ceiling.for_streams(&[Stream::Labs]);
        assert_eq!(
            labs.client_grant_id, "c",
            "bug: the child's stream ran under the parent"
        );
        assert!(labs.single_use, "bug: a one-off child is not single-use");
        assert_eq!(
            labs.budgets.total_rows,
            Some(500),
            "bug: the child's budget was lost"
        );
        let both = ceiling.for_streams(&[Stream::Labs, Stream::Workout]);
        assert_eq!(
            both.client_grant_id, "g",
            "bug: a call reading beyond either grant ran under the child"
        );
        assert!(
            !both.holds(Stream::Labs),
            "bug: the union widened the parent"
        );
    }

    #[test]
    fn t2_opens_only_with_owner_verified_a_t2_host_and_its_per_request_claim() {
        let open = with_labs_child(OWNER_VERIFIED_ACR, "T2")
            .with_request_host_tier(Some(Tier::T2))
            .for_streams(&[Stream::Labs]);
        assert!(
            open.opens_t2(Stream::Labs),
            "bug: every condition held and T2 stayed shut"
        );
        assert!(
            !open.opens_t2(Stream::ClinicalRaw),
            "bug: an unpicked T2 stream opened"
        );
        let no_claim = with_labs_child(OWNER_VERIFIED_ACR, "T2").for_streams(&[Stream::Labs]);
        assert!(
            !no_claim.opens_t2(Stream::Labs),
            "bug: no per-request claim opened T2"
        );
        let t1_claim = with_labs_child(OWNER_VERIFIED_ACR, "T2")
            .with_request_host_tier(Some(Tier::T1))
            .for_streams(&[Stream::Labs]);
        assert!(
            !t1_claim.opens_t2(Stream::Labs),
            "bug: a T1 claim opened T2"
        );
        let weak = with_labs_child("password", "T2")
            .with_request_host_tier(Some(Tier::T2))
            .for_streams(&[Stream::Labs]);
        assert!(!weak.opens_t2(Stream::Labs), "bug: a weaker acr opened T2");
        let t1_host = with_labs_child(OWNER_VERIFIED_ACR, "T1")
            .with_request_host_tier(Some(Tier::T2))
            .for_streams(&[Stream::Labs]);
        assert!(
            !t1_host.opens_t2(Stream::Labs),
            "bug: a T1 CIMD host opened T2"
        );
        let parent =
            with_labs_child(OWNER_VERIFIED_ACR, "T2").with_request_host_tier(Some(Tier::T2));
        assert!(
            !parent.opens_t2(Stream::Labs),
            "bug: the parent itself opened T2"
        );
    }

    #[test]
    fn only_a_one_off_stream_beyond_the_parent_is_curable_by_step_up() {
        let parent = GrantCeiling::of_details(
            "tenant",
            "g",
            &approved(&preset_defaults(Preset::TrainingCoach, MCP)),
            &Zone::utc(),
        )
        .unwrap();
        assert!(
            parent.step_up_cures(&[Stream::Labs]),
            "bug: labs not curable"
        );
        assert!(
            !parent.step_up_cures(&[Stream::Sleep]),
            "bug: a held stream curable"
        );
        let sleep = GrantCeiling::of_details(
            "tenant",
            "s",
            &approved(&preset_defaults(Preset::SleepCoach, MCP)),
            &Zone::utc(),
        )
        .unwrap();
        assert!(
            !sleep.holds(Stream::Workout) && !sleep.step_up_cures(&[Stream::Workout]),
            "bug: a T1 stream outside the grant curable by a T2 step-up"
        );
        assert!(
            sleep.step_up_cures(&[Stream::Workout, Stream::Labs]),
            "bug: a T2 read beside a T1 stream outside the grant not curable"
        );
        assert!(
            !parent.step_up_cures(&[Stream::RestrictedNotes]),
            "bug: T3 curable by step-up"
        );
        assert!(
            !parent.step_up_cures(&[Stream::ClinicalRaw]),
            "bug: a raw T2 curable"
        );
        assert!(
            !parent.step_up_cures(&[]),
            "bug: a call reading nothing curable"
        );
    }
}
