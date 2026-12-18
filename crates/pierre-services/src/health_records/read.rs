// ABOUTME: Reading the athlete's health records: one reader for their own screens, Dravr's agent and a coach's read
// ABOUTME: Every row gated by its own tier (tier_readable) and review state; a model or coach gets the stripped copy, never the resource

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # Reading health records
//!
//! Who reads what (owl phase 5, slice 2):
//!
//! - **the athlete** on their own screens reads every served record with its
//!   resource as read ([`RecordView::Owner`]);
//! - **Dravr's agent** reads the served records the tier rule lets it
//!   ([`ai_scope::tier_readable`]), the free-text-stripped copy only
//!   ([`RecordView::Served`]); each one left out is tallied
//!   ([`ai_scope::withhold_tier`]) so the result carries the withheld note;
//! - **a human coach's read** reads the same, a T2 record only while the
//!   athlete's health-records grant to that coach stands
//!   ([`CoachReach::health_records`]), and no T3 record at all: no per-coach
//!   T3 grant is read yet. The athlete's vital signs (blood pressure, blood
//!   oxygen, breathing rate, temperature) are T1, but their wellness grant
//!   does not name them, so a coach reads them only under the health-records
//!   grant too, whichever kind reads them ([`CoachReach::admits`]).
//!
//! A vital sign is the vitals stream's to every reader, whichever kind reads
//! it: a call under a consent grant (an outside client's) reads one only
//! while that grant holds the vitals stream. Which stored Observation is a
//! vital sign is barrage's call, read from the tier it stored
//! (`filed_stream`).
//!
//! A served record is one read as it is, or one the athlete confirmed; a
//! pending record reaches only the athlete's review queue, a rejected one
//! no one. Glucose is read from both stores: barrage's timed readings (the
//! `BloodGlucose` series) and each day's `health_snapshots.blood_glucose`.

use std::fmt;

use dravr_barrage::{Stream, Tier};
use dravr_riviere::SeriesType;
use dravr_tronc::dates::{CivilDate, Elapsed, Timestamp};
use pierre_core::ai_policy::ProviderTerms;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::{StoredHealthMetrics, TenantId};
use pierre_database::repositories::{
    ClinicalSelection, RecordWindow, StoredClinicalRecord, StoredSelfReport,
};
use pierre_database::RepositoryRegistry;
use pierre_providers::ai_scope;
use serde::Serialize;
use serde_json::Value;
use uuid::Uuid;

use crate::continuous_series::{continuous_series, SeriesRead};
use crate::stored_health::{self, RowProjection, SourceFilter};

/// The kinds of health record a read asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RecordKind {
    /// Lab results: FHIR Observations, a lab document's among them.
    Labs,
    /// Every other clinical record: conditions, medications, reports.
    Clinical,
    /// Self-measured glucose: the timed readings and each day's value.
    Glucose,
    /// Cycle tracking and the other self-reports.
    SelfReports,
    /// Vital signs: Observations of the `vital-signs` category.
    Vitals,
    /// Diagnostic reports.
    Reports,
    /// Medication statements and requests.
    Medications,
    /// Conditions.
    Conditions,
    /// Allergies and intolerances.
    Allergies,
    /// Immunizations.
    Immunizations,
    /// Procedures.
    Procedures,
}

impl RecordKind {
    /// Every kind, each with its name.
    pub const NAMED: [(&'static str, Self); 11] = [
        ("labs", Self::Labs),
        ("clinical", Self::Clinical),
        ("glucose", Self::Glucose),
        ("self_reports", Self::SelfReports),
        ("vitals", Self::Vitals),
        ("reports", Self::Reports),
        ("medications", Self::Medications),
        ("conditions", Self::Conditions),
        ("allergies", Self::Allergies),
        ("immunizations", Self::Immunizations),
        ("procedures", Self::Procedures),
    ];

    /// The kind `name` spells.
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        Self::NAMED
            .iter()
            .find(|(named, _)| *named == name)
            .map(|(_, kind)| *kind)
    }

    /// The owl stream a kind of one FHIR resource type reads alone, with its
    /// resource types (the same one twice for a single type); `None` for
    /// labs, the other clinical records, glucose and self-reports, which are
    /// read as before.
    #[must_use]
    pub const fn typed_stream(self) -> Option<(Stream, [&'static str; 2])> {
        match self {
            Self::Vitals => Some((Stream::Vitals, ["Observation", "Observation"])),
            Self::Reports => Some((Stream::Reports, ["DiagnosticReport", "DiagnosticReport"])),
            Self::Medications => Some((
                Stream::Medications,
                ["MedicationStatement", "MedicationRequest"],
            )),
            Self::Conditions => Some((Stream::Conditions, ["Condition", "Condition"])),
            Self::Allergies => Some((
                Stream::Allergies,
                ["AllergyIntolerance", "AllergyIntolerance"],
            )),
            Self::Immunizations => Some((Stream::Immunizations, ["Immunization", "Immunization"])),
            Self::Procedures => Some((Stream::Procedures, ["Procedure", "Procedure"])),
            Self::Labs | Self::Clinical | Self::Glucose | Self::SelfReports => None,
        }
    }
}

/// The FHIR resource type of a lab result and of a vital sign.
const OBSERVATION: &str = "Observation";

/// The stream barrage filed a stored Observation under, told by what barrage
/// stored, never by re-reading the resource: barrage tiers an Observation T1
/// exactly when its category is `vital-signs`, whatever shape the category
/// takes, and T2 when it is any other result (`import::clinical::classify`,
/// the one mapping a file's records and an agent's proposals share), so its
/// stored tier is the stream's ([`Stream::tier`]). `None` for an Observation
/// a code raised to T3 and for every other resource type.
fn filed_stream(resource_type: &str, tier: Tier) -> Option<Stream> {
    if resource_type != OBSERVATION {
        return None;
    }
    [Stream::Vitals, Stream::Labs]
        .into_iter()
        .find(|stream| stream.tier() == tier)
}

/// Which copy of a clinical record a read serves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordView {
    /// The athlete's own read: the resource as read.
    Owner,
    /// Anyone else's: the copy with every free-text field removed.
    Served,
}

/// What a coach's read may reach of the athlete's records, `None` on any
/// other read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CoachReach {
    /// The athlete's health-records grant to this coach stands and has not
    /// lapsed.
    pub health_records: bool,
}

impl CoachReach {
    /// Whether a coach's read with this reach reaches a `tier` record of
    /// `stream` (`None`: a record no one stream names): T0 and T1 always, but
    /// the athlete's vital signs ([`Stream::Vitals`]: blood pressure, blood
    /// oxygen, breathing rate, temperature), which their wellness grant does
    /// not name, only under their health-records grant; T2 only under that
    /// grant; T3 never.
    ///
    /// The one rule for a coach's read of a stored health record and of a
    /// confirmed agent record alike.
    #[must_use]
    pub const fn admits(self, tier: Tier, stream: Option<Stream>) -> bool {
        match tier {
            Tier::T0 | Tier::T1 => !matches!(stream, Some(Stream::Vitals)) || self.health_records,
            Tier::T2 => self.health_records,
            Tier::T3 => false,
        }
    }
}

/// One clinical record as a read serves it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct ServedClinicalRecord {
    /// The record's id.
    pub id: String,
    /// The FHIR `resourceType`.
    pub resource_type: String,
    /// Its tier (`T2`, `T3`).
    pub tier: String,
    /// Why a code raised it to T3, when one did.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sensitivity_class: Option<String>,
    /// When it was effective.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effective_at: Option<Timestamp>,
    /// The source it came from (an import's key, or `lab_document`).
    pub source: String,
    /// The resource as read (the athlete's read) or without free text.
    #[schemars(with = "serde_json::Value")]
    pub resource: Value,
    /// Its codes and numbers, for an Observation.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<serde_json::Value>")]
    pub flat: Option<Value>,
    /// How it came from its file (`verbatim`, `parsed`, `extracted`).
    pub derivation: String,
    /// The engine that read it from a document.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub read_by: Option<String>,
}

/// One self-report as a read serves it.
#[derive(Debug, Clone, PartialEq, Serialize, schemars::JsonSchema)]
pub struct ServedSelfReport {
    /// The record's id.
    pub id: String,
    /// What it records.
    pub kind: String,
    /// When it starts.
    pub start: Timestamp,
    /// When it ends.
    pub end: Timestamp,
    /// A coded value.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value_code: Option<String>,
    /// A measured value.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<f64>,
    /// Its unit.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
    /// The start of a cycle.
    pub cycle_start: bool,
    /// The source it came from.
    pub source: String,
}

/// One timed glucose reading.
#[derive(Debug, Clone, PartialEq, Serialize, schemars::JsonSchema)]
pub struct GlucoseReadingOut {
    /// When it was measured.
    pub at: Timestamp,
    /// The reading, mg/dL.
    pub mg_dl: f64,
    /// The source it came from.
    pub source: String,
}

/// One day's glucose, as a source synced it.
#[derive(Debug, Clone, PartialEq, Serialize, schemars::JsonSchema)]
pub struct GlucoseDay {
    /// The day.
    pub date: CivilDate,
    /// The day's reading, mg/dL.
    pub mg_dl: f64,
    /// The source it came from.
    pub source: String,
}

/// What one read of the athlete's health records serves.
#[derive(Debug, Clone, Default, PartialEq, Serialize, schemars::JsonSchema)]
pub struct HealthRecordsPage {
    /// Clinical records, for `labs` and `clinical`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub records: Vec<ServedClinicalRecord>,
    /// Self-reports, for `self_reports`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub self_reports: Vec<ServedSelfReport>,
    /// Timed glucose readings, for `glucose`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub readings: Vec<GlucoseReadingOut>,
    /// Each day's glucose, for `glucose`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub daily: Vec<GlucoseDay>,
}

/// A stored tier, as barrage serializes it.
fn stored_tier(tier: &str) -> AppResult<Tier> {
    serde_json::from_value(Value::String(tier.to_owned()))
        .map_err(|e| AppError::internal(format!("stored health record tier {tier}: {e}")))
}

/// Every name a stored tier may carry: the migration's CHECK constraint.
const STORED_TIER_NAMES: [&str; 4] = ["T0", "T1", "T2", "T3"];

/// The name `tier` is stored under, as barrage serializes it, for a query
/// to bind.
fn stored_tier_name(tier: Tier) -> AppResult<&'static str> {
    STORED_TIER_NAMES
        .into_iter()
        .find(|name| stored_tier(name).is_ok_and(|named| named == tier))
        .ok_or_else(|| AppError::internal(format!("{tier:?} has no stored name")))
}

/// Whether a read reaches any vital sign at all, by the two rules
/// [`reaches`] holds a record of the vitals stream to before its tier: a
/// coach's read only as [`CoachReach::admits`] it, a call under a consent
/// grant only while that grant holds the stream.
fn reads_vital_signs(coach: Option<CoachReach>) -> bool {
    let vitals = Stream::Vitals;
    coach.is_none_or(|reach| reach.admits(vitals.tier(), Some(vitals)))
        && ai_scope::holds_stream(vitals)
}

/// Whether a stored clinical record falls inside the consent grant's window
/// a read made now is under; always, when no window applies.
///
/// The query binds only the window's coarse floor
/// ([`ai_scope::window_floor`]), below which no record inside it is stored;
/// this decides each row above it: a moment by the window's first moment,
/// a date with no time, stored at its UTC midnight, by the window's first
/// day ([`ai_scope::Dated::Stored`]). An undated record is never inside a
/// window.
fn in_grant_window(record: &StoredClinicalRecord) -> bool {
    record.effective_at.map_or_else(
        || ai_scope::window_floor().is_none(),
        |at| ai_scope::in_window(ai_scope::Dated::Stored(at)),
    )
}

/// Whether a `tier` record read as `stream` (`None`: a record no one stream
/// names) reaches this read, tallied when the tier rule leaves it out.
///
/// The record is `of` its own stream (a vital sign is the vitals stream's,
/// whichever kind reads it), and every reader is held to that stream: a
/// coach's read to [`CoachReach::admits`] for it, a call under a consent
/// grant to that grant holding it ([`ai_scope::holds_stream`], always true
/// outside one). An outside client's T2 reaches it only through a step-up
/// child holding `stream`.
fn reaches(
    tier: Tier,
    (stream, of): (Option<Stream>, Option<Stream>),
    coach: Option<CoachReach>,
) -> bool {
    if coach.is_some_and(|reach| !reach.admits(tier, of)) {
        return false;
    }
    if !of.is_none_or(ai_scope::holds_stream) {
        return false;
    }
    let readable = stream.map_or_else(
        || ai_scope::tier_readable(tier),
        |stream| ai_scope::tier_readable_in(tier, stream),
    );
    if readable {
        return true;
    }
    match stream {
        Some(stream) => ai_scope::withhold_tier_in(tier, stream),
        None => ai_scope::withhold_tier(tier),
    }
    false
}

/// A stored JSON column.
fn stored_json(text: &str) -> AppResult<Value> {
    serde_json::from_str(text)
        .map_err(|e| AppError::internal(format!("stored health record JSON: {e}")))
}

/// One clinical record as `view` serves it.
fn served_clinical(
    record: StoredClinicalRecord,
    view: RecordView,
) -> AppResult<ServedClinicalRecord> {
    let resource = match view {
        RecordView::Owner => &record.resource,
        RecordView::Served => &record.stripped,
    };
    Ok(ServedClinicalRecord {
        resource: stored_json(resource)?,
        flat: record.flat.as_deref().map(stored_json).transpose()?,
        id: record.id,
        resource_type: record.resource_type,
        tier: record.tier,
        sensitivity_class: record.sensitivity_class,
        effective_at: record.effective_at,
        source: record.provider,
        derivation: record.derivation,
        read_by: record.read_by,
    })
}

/// One self-report as served.
fn served_self_report(report: StoredSelfReport) -> ServedSelfReport {
    ServedSelfReport {
        id: report.id,
        kind: report.kind,
        start: report.start_at,
        end: report.end_at,
        value_code: report.value_code,
        value: report.value,
        unit: report.unit,
        cycle_start: report.cycle_start,
        source: report.provider,
    }
}

/// The served clinical records of `kind` (labs or the rest) the read
/// reaches.
///
/// Under a consent grant's window only the records dated inside it are
/// kept ([`in_grant_window`]), an undated one left out; the window's limit
/// counts the kept ones, so the read pages on past the rows the window
/// leaves out until it holds that many or the window has no more. A labs
/// read that reaches no vital sign ([`reads_vital_signs`]) leaves the
/// Observations barrage filed as vital signs out of the query too, so they
/// never fill its limit and leave the lab results out of the page.
async fn clinical_page(
    repos: &RepositoryRegistry,
    (user_id, tenant): (Uuid, &TenantId),
    observations: bool,
    window: RecordWindow,
    (view, coach): (RecordView, Option<CoachReach>),
) -> AppResult<Vec<ServedClinicalRecord>> {
    let without_tier = if observations && !reads_vital_signs(coach) {
        Some(stored_tier_name(Stream::Vitals.tier())?)
    } else {
        None
    };
    let limit = usize::try_from(window.bound_limit()).unwrap_or(usize::MAX);
    let dated_since = ai_scope::window_floor();
    let mut kept = Vec::new();
    let mut skip: u32 = 0;
    loop {
        let stored = repos
            .health_records
            .list_clinical_records(
                tenant,
                user_id,
                ClinicalSelection::Served {
                    observations: Some(observations),
                    dated_since,
                    without_tier,
                    skip,
                },
                window,
            )
            .await?;
        let fetched = stored.len();
        for record in stored {
            if !in_grant_window(&record) {
                continue;
            }
            kept.push(record);
            if kept.len() == limit {
                break;
            }
        }
        // A short page ends the window; a full page the window left rows
        // out of pages on.
        if kept.len() >= limit || fetched < limit {
            break;
        }
        skip = skip.saturating_add(u32::try_from(fetched).unwrap_or(u32::MAX));
    }
    let mut served = Vec::with_capacity(kept.len());
    for record in kept {
        // A lab result is the labs stream's; every other clinical record names
        // none a grant could hold. A vital sign among the Observations is the
        // vitals stream's to every reader, so `labs` never reads what `vitals`
        // would withhold: not a coach's read, not an outside client's.
        let stream = observations.then_some(Stream::Labs);
        let tier = stored_tier(&record.tier)?;
        let of = match filed_stream(&record.resource_type, tier) {
            Some(Stream::Vitals) => Some(Stream::Vitals),
            _ => stream,
        };
        if reaches(tier, (stream, of), coach) {
            served.push(served_clinical(record, view)?);
        }
    }
    Ok(served)
}

/// The served clinical records of a kind of one FHIR resource type, read
/// as its `stream` alone; for vitals, the Observations barrage filed as
/// vital signs only ([`filed_stream`]).
///
/// The window's limit counts the records of the kind: a vitals read pages
/// over the Observations, labs included, until it holds that many vital
/// signs or the window has no more, so labs newer than every vital sign
/// never crowd them out of the page. Under a consent grant's window every
/// kind pages on the same way past the records dated outside it
/// ([`in_grant_window`]), as [`clinical_page`] does.
async fn typed_page(
    repos: &RepositoryRegistry,
    (user_id, tenant): (Uuid, &TenantId),
    (stream, resource_types): (Stream, [&'static str; 2]),
    window: RecordWindow,
    (view, coach): (RecordView, Option<CoachReach>),
) -> AppResult<Vec<ServedClinicalRecord>> {
    let limit = usize::try_from(window.bound_limit()).unwrap_or(usize::MAX);
    let dated_since = ai_scope::window_floor();
    let mut kept = Vec::new();
    let mut skip: u32 = 0;
    loop {
        let stored = repos
            .health_records
            .list_clinical_records(
                tenant,
                user_id,
                ClinicalSelection::ServedOfTypes {
                    resource_types,
                    skip,
                    dated_since,
                },
                window,
            )
            .await?;
        let fetched = stored.len();
        for record in stored {
            if !in_grant_window(&record) {
                continue;
            }
            let tier = stored_tier(&record.tier)?;
            if stream == Stream::Vitals
                && filed_stream(&record.resource_type, tier) != Some(Stream::Vitals)
            {
                continue;
            }
            kept.push((record, tier));
            if kept.len() == limit {
                break;
            }
        }
        // A short page ends the window; a page that kept every row it
        // fetched is full, so a read nothing was left out of takes one.
        if kept.len() >= limit || fetched < limit {
            break;
        }
        skip = skip.saturating_add(u32::try_from(fetched).unwrap_or(u32::MAX));
    }
    let mut served = Vec::with_capacity(kept.len());
    for (record, tier) in kept {
        if reaches(tier, (Some(stream), Some(stream)), coach) {
            served.push(served_clinical(record, view)?);
        }
    }
    Ok(served)
}

/// The athlete's glucose in `range`: the timed readings, then each day's.
///
/// `project` cuts each day's body row as the reader may see it (a coach's
/// read keeps only what their grant names); the readings follow the same
/// tier rule, reading by reading.
async fn glucose_page(
    repos: &RepositoryRegistry,
    terms: &dyn ProviderTerms,
    (user_id, tenant): (Uuid, &TenantId),
    range: (Timestamp, Timestamp),
    (coach, project): (Option<CoachReach>, RowProjection<StoredHealthMetrics>),
) -> AppResult<HealthRecordsPage> {
    let mut page = HealthRecordsPage::default();
    let series = continuous_series(
        repos,
        terms,
        user_id,
        tenant,
        SeriesType::BloodGlucose,
        range,
        SeriesRead::Points,
    )
    .await?;
    for source in series.records {
        for point in source.points {
            if reaches(Tier::T2, (None, None), coach) {
                page.readings.push(GlucoseReadingOut {
                    at: point.timestamp,
                    mg_dl: point.value,
                    source: source.provider.clone(),
                });
            }
        }
    }
    let days = stored_health::merged_body(
        repos,
        terms,
        user_id,
        tenant,
        range,
        SourceFilter::All,
        project,
    )
    .await?;
    page.daily = days
        .records
        .into_iter()
        .filter_map(|day| {
            day.record.blood_glucose.map(|mg_dl| GlucoseDay {
                date: day.record.date,
                mg_dl,
                source: day.record.source_name,
            })
        })
        .collect();
    Ok(page)
}

/// One read of the athlete's health records.
#[derive(Clone, Copy)]
pub struct RecordsRead<'read> {
    /// The repositories.
    pub repos: &'read RepositoryRegistry,
    /// The provider terms every stored read is governed by.
    pub terms: &'read dyn ProviderTerms,
    /// The athlete.
    pub user_id: Uuid,
    /// Their tenant.
    pub tenant: &'read TenantId,
    /// Which copy a clinical record is served as.
    pub view: RecordView,
    /// What a coach's read reaches; `None` on any other read.
    pub coach: Option<CoachReach>,
    /// How a day's body row is cut for this reader.
    pub project: RowProjection<StoredHealthMetrics>,
}

impl fmt::Debug for RecordsRead<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RecordsRead")
            .field("user_id", &self.user_id)
            .field("view", &self.view)
            .field("coach", &self.coach)
            .finish_non_exhaustive()
    }
}

impl RecordsRead<'_> {
    /// The records of `kind` in `window` this read reaches.
    ///
    /// What it serves is counted toward the grant's row budgets, under a
    /// consent grant's ceiling ([`ai_scope::note_served_rows`]): each record and
    /// self-report a row, so a one-off question's `total_rows` is levied on
    /// what it read, and each one's date is noted for how far back the call
    /// reached. A glucose page is counted by the readers it is built from
    /// (its days by the stored-health read, its readings as raw rows by the
    /// continuous-series read).
    ///
    /// # Errors
    ///
    /// The store's error.
    pub async fn read(
        &self,
        kind: RecordKind,
        window: RecordWindow,
    ) -> AppResult<HealthRecordsPage> {
        let page = self.page(kind, window).await?;
        ai_scope::note_served_rows(&page.records, |record| {
            record.effective_at.map(ai_scope::Dated::Stored)
        });
        ai_scope::note_served_rows(&page.self_reports, |report| {
            Some(ai_scope::Dated::At(report.start))
        });
        Ok(page)
    }

    /// [`Self::read`]'s page, uncounted.
    async fn page(&self, kind: RecordKind, window: RecordWindow) -> AppResult<HealthRecordsPage> {
        let owner = (self.user_id, self.tenant);
        match kind {
            RecordKind::Labs | RecordKind::Clinical => Ok(HealthRecordsPage {
                records: clinical_page(
                    self.repos,
                    owner,
                    kind == RecordKind::Labs,
                    window,
                    (self.view, self.coach),
                )
                .await?,
                ..HealthRecordsPage::default()
            }),
            RecordKind::SelfReports => {
                let stored = self
                    .repos
                    .health_records
                    .list_self_reports(self.tenant, self.user_id, window)
                    .await?;
                // Every self-report is T3.
                let self_reports = stored
                    .into_iter()
                    .filter(|_| reaches(Tier::T3, (None, None), self.coach))
                    .map(served_self_report)
                    .collect();
                Ok(HealthRecordsPage {
                    self_reports,
                    ..HealthRecordsPage::default()
                })
            }
            RecordKind::Vitals
            | RecordKind::Reports
            | RecordKind::Medications
            | RecordKind::Conditions
            | RecordKind::Allergies
            | RecordKind::Immunizations
            | RecordKind::Procedures => {
                let typed = kind.typed_stream().ok_or_else(|| {
                    AppError::internal(format!("{kind:?} names no stream of its own"))
                })?;
                Ok(HealthRecordsPage {
                    records: typed_page(self.repos, owner, typed, window, (self.view, self.coach))
                        .await?,
                    ..HealthRecordsPage::default()
                })
            }
            RecordKind::Glucose => {
                let until = window.until.unwrap_or_else(Timestamp::now);
                let since = window
                    .since
                    .unwrap_or_else(|| until - Elapsed::days(GLUCOSE_DEFAULT_DAYS));
                // Two stored reads in one future: boxed, so every caller's
                // future stays small.
                Box::pin(glucose_page(
                    self.repos,
                    self.terms,
                    owner,
                    (since, until),
                    (self.coach, self.project),
                ))
                .await
            }
        }
    }
}

/// How far back a glucose read with no `since` reaches.
pub const GLUCOSE_DEFAULT_DAYS: i64 = 30;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_kind_is_read_by_its_name() {
        for (name, kind) in RecordKind::NAMED {
            assert_eq!(RecordKind::parse(name), Some(kind), "bug: {name}");
            let wire = serde_json::to_value(kind).unwrap_or_default();
            assert_eq!(wire, name, "bug: {name} serializes as its name");
        }
        assert_eq!(RecordKind::parse("notes"), None, "bug: an unknown kind");
    }

    #[test]
    fn each_typed_kind_reads_its_own_stream() {
        let typed: Vec<Stream> = RecordKind::NAMED
            .iter()
            .filter_map(|(_, kind)| kind.typed_stream().map(|(stream, _)| stream))
            .collect();
        assert_eq!(
            typed,
            [
                Stream::Vitals,
                Stream::Reports,
                Stream::Medications,
                Stream::Conditions,
                Stream::Allergies,
                Stream::Immunizations,
                Stream::Procedures,
            ],
            "bug: the seven owl clinical streams, one kind each"
        );
        assert!(
            RecordKind::Labs.typed_stream().is_none(),
            "bug: labs is read as before"
        );
    }

    #[test]
    fn a_stored_observation_is_filed_by_the_tier_barrage_gave_it() {
        assert_eq!(
            filed_stream("Observation", Tier::T1),
            Some(Stream::Vitals),
            "bug: barrage's T1 Observation is a vital sign"
        );
        assert_eq!(
            filed_stream("Observation", Tier::T2),
            Some(Stream::Labs),
            "bug: barrage's T2 Observation is a lab result"
        );
        assert_eq!(
            filed_stream("Observation", Tier::T3),
            None,
            "bug: an Observation a code raised to T3 is restricted"
        );
        assert_eq!(
            filed_stream("Patient", Tier::T1),
            None,
            "bug: the T1 profile is no vital sign"
        );
        assert_eq!(
            filed_stream("Condition", Tier::T2),
            None,
            "bug: a condition is no lab result"
        );
    }

    #[test]
    fn a_stored_tier_reads_back_as_barrage_wrote_it() {
        assert_eq!(stored_tier("T2").ok(), Some(Tier::T2), "bug: T2");
        assert_eq!(stored_tier("T3").ok(), Some(Tier::T3), "bug: T3");
        assert!(stored_tier("t9").is_err(), "bug: an unknown tier read");
    }

    #[test]
    fn a_tier_is_bound_by_the_name_it_is_stored_under() {
        for tier in [Tier::T0, Tier::T1, Tier::T2, Tier::T3] {
            let name = stored_tier_name(tier).unwrap_or_default();
            assert_eq!(
                stored_tier(name).ok(),
                Some(tier),
                "bug: {tier:?} bound as {name:?}"
            );
        }
    }

    #[test]
    fn only_a_coach_without_the_health_records_grant_misses_every_vital_sign() {
        assert!(reads_vital_signs(None), "bug: the athlete's own read");
        assert!(
            reads_vital_signs(Some(CoachReach {
                health_records: true
            })),
            "bug: a coach under the health-records grant"
        );
        assert!(
            !reads_vital_signs(Some(CoachReach {
                health_records: false
            })),
            "bug: the wellness grant alone reached a vital sign"
        );
    }

    #[test]
    fn a_coach_never_reaches_t3_and_t2_only_under_the_grant() {
        let granted = Some(CoachReach {
            health_records: true,
        });
        let not_granted = Some(CoachReach {
            health_records: false,
        });
        assert!(
            !reaches(Tier::T3, (None, None), granted),
            "bug: a coach reached T3"
        );
        assert!(
            !reaches(Tier::T2, (None, None), not_granted),
            "bug: T2 without the grant"
        );
        // Outside any gate (the athlete's own read) every tier is read.
        assert!(
            reaches(Tier::T2, (None, None), granted),
            "bug: the grant was not honoured"
        );
        assert!(
            reaches(Tier::T3, (None, None), None),
            "bug: the athlete's own T3 read"
        );
    }

    #[test]
    fn a_coach_reads_a_t1_vital_sign_only_under_the_health_records_grant() {
        let granted = CoachReach {
            health_records: true,
        };
        let not_granted = CoachReach {
            health_records: false,
        };
        let vitals = Some(Stream::Vitals);
        assert!(
            !not_granted.admits(Tier::T1, vitals),
            "bug: the wellness grant alone reached a vital sign"
        );
        assert!(
            granted.admits(Tier::T1, vitals),
            "bug: the health-records grant reads the vital signs"
        );
        assert!(
            not_granted.admits(Tier::T1, Some(Stream::Labs)) && not_granted.admits(Tier::T1, None),
            "bug: any other T1 record stays a coach's"
        );
        // A vital sign read among the labs is held to the vitals rule.
        assert!(
            !reaches(Tier::T1, (Some(Stream::Labs), vitals), Some(not_granted)),
            "bug: `labs` read a vital sign `vitals` withholds"
        );
        assert!(
            reaches(Tier::T1, (Some(Stream::Labs), vitals), None),
            "bug: the athlete's own read of their vital signs"
        );
    }
}
