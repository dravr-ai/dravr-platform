// ABOUTME: Every import stores its T2–T3 records for the athlete; the tier consent gates who else reads them (carnet#1544)
// ABOUTME: Glucose lands as mg/dL, the athlete reads everything, Dravr's agent the stripped copy under consent, purges take it all

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

//! Owl phase 5, slice 2. JF 2026-11-20, "Store, gate reads": an import keeps
//! the glucose, self-reports and clinical records barrage reads, whatever the
//! athlete allowed; the tier rule decides who else reads them.
//!
//! - the archive sink stores the three fields, glucose converted from mmol/L;
//! - the athlete's own read serves every record, the resource as read;
//! - Dravr's agent reads a T2 record only under `sensitive_t2`, a T3 one only
//!   under `sensitive_t3`, and always the free-text-stripped copy;
//! - retracting the source, a source-scoped purge, the termination purge and
//!   the account delete each remove the rows (the uuid owner columns meet the
//!   purge statements on the PostgreSQL lane as well).

use pierre_core::constants::oauth_providers::NoticeKind;
use std::sync::Arc;

use dravr_barrage::{
    ClinicalResource, Derivation, GlucoseReading, Preset, ProjectionSink, RetractReason,
    ReviewState, Scope, SelfReport, SelfReportKind, SensitivityClass, SourceKey, Stream, Tier,
    WellnessRecords,
};
use dravr_tronc::dates::{Elapsed, Timestamp, Zone};
use pierre_auth::oauth2_server::authorization_details::{
    parse_authorization_details, preset_defaults, resolve, ResolvedDetails,
};
use pierre_auth::oauth2_server::grant_ceiling::GrantCeiling;
use pierre_core::constants::oauth::providers::{SENSITIVE_T2, SENSITIVE_T3};
use pierre_core::models::{HostProfileBasis, StepUpTerms, TenantId, OWNER_VERIFIED_ACR};
use pierre_core::transport::Transport;
use pierre_database::repositories::{
    AccountDeletionPlan, ClinicalSelection, DeletionActor, PlannedBackend, PurgeReason,
    RecordWindow,
};
use pierre_database::RepositoryRegistry;
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_mcp_server::services::archive_import::sink::CachedActivitiesSink;
use pierre_providers::ai_scope;
use pierre_services::health_records::read::{
    HealthRecordsPage, RecordKind, RecordView, RecordsRead,
};
use pierre_services::provider_notice::{grant_consent, under_ai_consent};
use pierre_services::stored_health::as_stored;
use serde_json::json;
use uuid::Uuid;

use crate::archive_import_test::seed_athlete;
use crate::common;

/// The import every test projects.
const SOURCE: SourceKey = SourceKey::AppleHealthArchive;

/// A free-text note the resource carries and its stripped copy does not.
const NOTE: &str = "patient said they felt dizzy";

fn observation(id: &str) -> ClinicalResource {
    clinical(id, "Observation", Tier::T2, None)
}

fn condition(id: &str) -> ClinicalResource {
    clinical(id, "Condition", Tier::T3, Some(SensitivityClass::Mental))
}

fn clinical(
    id: &str,
    resource_type: &str,
    tier: Tier,
    sensitivity_class: Option<SensitivityClass>,
) -> ClinicalResource {
    let effective = (Timestamp::now() - Elapsed::days(3)).to_rfc3339();
    ClinicalResource {
        id: id.to_owned(),
        resource_type: resource_type.to_owned(),
        tier,
        sensitivity_class,
        fhir_version: "4.0.1".to_owned(),
        resource: json!({
            "resourceType": resource_type,
            "effectiveDateTime": effective,
            "note": [{ "text": NOTE }],
        }),
        stripped: json!({
            "resourceType": resource_type,
            "effectiveDateTime": effective,
            "subject": { "reference": "Patient/owner" },
        }),
        provenance: json!({ "resourceType": "Provenance" }),
        flat: None,
        derivation: Derivation::Verbatim,
        review_state: ReviewState::None,
        checks: Vec::new(),
        locator: None,
        read_by: None,
        legacy_id: None,
    }
}

/// An export holding every sensitive kind: two glucose readings (one in
/// mmol/L), one in a unit never stored, a self-report, an Observation (T2)
/// and a Condition raised to T3.
fn sensitive_export() -> WellnessRecords {
    let at = Timestamp::now() - Elapsed::days(2);
    let reading = |id: &str, value: f64, unit: &str, hours: i64| GlucoseReading {
        id: id.to_owned(),
        at: at + Elapsed::hours(hours),
        value,
        unit: unit.to_owned(),
        loinc: "2339-0".to_owned(),
    };
    WellnessRecords {
        glucose: vec![
            reading("g-1", 5.5, "mmol/L", 0),
            reading("g-2", 101.0, "mg/dL", 1),
            reading("g-3", 1.0, "g/L", 2),
        ],
        self_reports: vec![SelfReport {
            id: "s-1".to_owned(),
            kind: SelfReportKind::MenstrualFlow,
            start: at,
            end: at,
            value_code: Some("light".to_owned()),
            value: None,
            unit: None,
            cycle_start: true,
            protection_used: None,
            legacy_id: None,
        }],
        clinical: vec![observation("o-1"), condition("c-1")],
        ..WellnessRecords::default()
    }
}

struct Imported {
    resources: Arc<ServerContext>,
    user_id: Uuid,
    tenant: TenantId,
}

impl Imported {
    fn repos(&self) -> &RepositoryRegistry {
        &self.resources.common.repos
    }

    fn scope(&self) -> Scope {
        Scope::new(self.tenant.as_uuid(), self.user_id)
    }

    fn reader(&self, view: RecordView) -> RecordsRead<'_> {
        RecordsRead {
            repos: self.repos(),
            terms: self.resources.fitness.provider_registry.as_ref(),
            user_id: self.user_id,
            tenant: &self.tenant,
            view,
            coach: None,
            project: as_stored,
        }
    }

    /// The athlete's own read of `kind`.
    async fn own(&self, kind: RecordKind) -> HealthRecordsPage {
        self.reader(RecordView::Owner)
            .read(kind, window())
            .await
            .unwrap()
    }

    /// Dravr's agent's read of `kind`, under the athlete's consents, and how
    /// many records the tier rule left out.
    async fn agents(&self, kind: RecordKind) -> (HealthRecordsPage, usize) {
        let reader = self.reader(RecordView::Served);
        let (page, withheld) = ai_scope::serve_over(
            Transport::WebApp,
            under_ai_consent(
                self.repos(),
                self.tenant.as_uuid(),
                self.user_id,
                ai_scope::ai_read(async { reader.read(kind, window()).await.unwrap() }),
            ),
        )
        .await;
        (page, withheld.sensitive_reduced)
    }

    async fn allow(&self, class: &str, name: &str) {
        grant_consent(
            self.repos(),
            self.tenant.as_uuid(),
            self.user_id,
            class,
            NoticeKind::AiConsent,
            name,
        )
        .await
        .unwrap();
    }

    /// How many self-report and clinical rows the athlete holds.
    async fn held(&self) -> (usize, usize) {
        let repos = self.repos();
        let reports = repos
            .health_records
            .list_self_reports(&self.tenant, self.user_id, window())
            .await
            .unwrap();
        let clinical = repos
            .health_records
            .list_clinical_records(
                &self.tenant,
                self.user_id,
                ClinicalSelection::Served {
                    observations: None,
                    dated_since: None,
                    without_tier: None,
                    skip: 0,
                },
                window(),
            )
            .await
            .unwrap();
        (reports.len(), clinical.len())
    }
}

fn window() -> RecordWindow {
    RecordWindow {
        since: None,
        until: None,
        limit: 200,
    }
}

/// An athlete who imported [`sensitive_export`] twice, with no consent given.
async fn imported(label: &str) -> Imported {
    let resources = common::create_test_server_resources()
        .await
        .expect("a server context");
    let athlete = seed_athlete(&resources, label).await;
    let imported = Imported {
        user_id: athlete.user_id,
        tenant: athlete.tenant,
        resources,
    };
    let sink = CachedActivitiesSink::new(Arc::clone(&imported.resources));
    // One export imported twice: a re-import replaces its own rows.
    let export = sensitive_export();
    for _ in 0..2 {
        sink.project_wellness(&imported.scope(), SOURCE, &export)
            .await
            .unwrap();
    }
    imported
}

#[tokio::test]
async fn an_import_stores_every_sensitive_record_for_the_athlete_with_no_consent() {
    let f = imported("health-records-stored").await;

    assert_eq!(f.held().await, (1, 2), "bug: a re-import doubled the rows");

    let labs = f.own(RecordKind::Labs).await;
    assert_eq!(labs.records.len(), 1, "bug: the Observation: {labs:?}");
    assert_eq!(
        labs.records[0].resource["note"][0]["text"], NOTE,
        "bug: the athlete reads the resource as read"
    );
    let clinical = f.own(RecordKind::Clinical).await;
    assert_eq!(
        clinical.records.len(),
        1,
        "bug: the Condition: {clinical:?}"
    );
    assert_eq!(clinical.records[0].tier, "T3", "bug: its tier");
    let reports = f.own(RecordKind::SelfReports).await;
    assert_eq!(reports.self_reports.len(), 1, "bug: the self-report");
    assert_eq!(
        reports.self_reports[0].kind, "menstrual_flow",
        "bug: its kind"
    );

    let glucose = f.own(RecordKind::Glucose).await;
    let mut values: Vec<f64> = glucose.readings.iter().map(|r| r.mg_dl).collect();
    values.sort_by(f64::total_cmp);
    assert_eq!(
        values.len(),
        2,
        "bug: the unconverted unit was stored: {values:?}"
    );
    assert!(
        (values[0] - 99.0858).abs() < 1e-6,
        "bug: 5.5 mmol/L read as {}",
        values[0]
    );
    assert!(
        (values[1] - 101.0).abs() < 1e-9,
        "bug: the mg/dL reading moved"
    );
}

#[tokio::test]
async fn dravrs_agent_reads_each_tier_only_under_its_consent_and_never_the_resource() {
    let f = imported("health-records-agent").await;

    for kind in [
        RecordKind::Labs,
        RecordKind::Clinical,
        RecordKind::SelfReports,
        RecordKind::Glucose,
    ] {
        let (page, withheld) = f.agents(kind).await;
        assert_eq!(
            page.records.len() + page.self_reports.len() + page.readings.len(),
            0,
            "bug: {kind:?} read with no consent: {page:?}"
        );
        assert!(
            withheld > 0,
            "bug: {kind:?}'s withheld records were not tallied"
        );
    }

    f.allow(SENSITIVE_T2, "Health records").await;
    let (labs, _) = f.agents(RecordKind::Labs).await;
    assert_eq!(labs.records.len(), 1, "bug: T2 under sensitive_t2");
    assert!(
        labs.records[0].resource.get("note").is_none(),
        "bug: the agent read the free text: {:?}",
        labs.records[0].resource
    );
    assert_eq!(
        labs.records[0].resource["subject"]["reference"], "Patient/owner",
        "bug: not the stripped copy"
    );
    let (glucose, _) = f.agents(RecordKind::Glucose).await;
    assert_eq!(glucose.readings.len(), 2, "bug: glucose under sensitive_t2");
    let (clinical, withheld) = f.agents(RecordKind::Clinical).await;
    assert!(
        clinical.records.is_empty(),
        "bug: a T3 record under sensitive_t2 alone"
    );
    assert_eq!(withheld, 1, "bug: the T3 record was not tallied");

    f.allow(SENSITIVE_T3, "Intimate health records").await;
    let (clinical, _) = f.agents(RecordKind::Clinical).await;
    assert_eq!(clinical.records.len(), 1, "bug: T3 under sensitive_t3");
    let (reports, _) = f.agents(RecordKind::SelfReports).await;
    assert_eq!(
        reports.self_reports.len(),
        1,
        "bug: a self-report under sensitive_t3"
    );
}

#[tokio::test]
async fn retracting_the_import_deletes_its_records() {
    let f = imported("health-records-retract").await;
    CachedActivitiesSink::new(Arc::clone(&f.resources))
        .retract(&f.scope(), SOURCE, None, RetractReason::SourceDeleted)
        .await
        .unwrap();
    assert_eq!(
        f.held().await,
        (0, 0),
        "bug: the records outlived their source"
    );
    assert!(
        f.own(RecordKind::Glucose).await.readings.is_empty(),
        "bug: the glucose outlived its source"
    );
}

#[tokio::test]
async fn the_termination_purge_deletes_the_providers_records() {
    let f = imported("health-records-terminate").await;
    let purge = f
        .repos()
        .provider_data
        .purge_provider_data(SOURCE.as_str())
        .await
        .unwrap();
    assert_eq!(purge.removed_from("self_reports"), 1, "bug: {purge:?}");
    assert_eq!(purge.removed_from("clinical_records"), 2, "bug: {purge:?}");
    assert_eq!(
        f.held().await,
        (0, 0),
        "bug: the records outlived the purge"
    );
}

#[tokio::test]
async fn the_users_provider_purge_counts_the_records() {
    let f = imported("health-records-user-purge").await;
    let purge = f
        .repos()
        .provider_data
        .purge_user_provider_data(
            f.user_id,
            &f.tenant,
            SOURCE.as_str(),
            PurgeReason::AthleteDeletedImport,
        )
        .await
        .unwrap();
    assert_eq!(purge.removed_from("self_reports"), 1, "bug: {purge:?}");
    assert_eq!(purge.removed_from("clinical_records"), 2, "bug: {purge:?}");
}

#[tokio::test]
async fn deleting_the_account_deletes_the_records() {
    let f = imported("health-records-account").await;
    f.repos()
        .account_deletion
        .delete_account(&AccountDeletionPlan {
            user_id: f.user_id,
            actor: DeletionActor::Admin,
            firebase_project: None,
            apple_revocations: None,
            backends: vec![PlannedBackend {
                tenant_id: f.tenant,
                backend: SOURCE.as_str().to_owned(),
            }],
            revocations: "[]".to_owned(),
            not_deleted: Vec::new(),
        })
        .await
        .unwrap();
    assert_eq!(
        f.held().await,
        (0, 0),
        "bug: the records outlived the account"
    );
}

/// A `resource_type` record whose stripped copy carries `category`, at the
/// tier barrage files it under: T1 for a `vital-signs` Observation, T2
/// otherwise (dravr-barrage `import::clinical::classify`).
fn typed(id: &str, resource_type: &str, category: Option<&str>) -> ClinicalResource {
    let tier = if resource_type == "Observation" && category == Some("vital-signs") {
        Tier::T1
    } else {
        Tier::T2
    };
    let mut record = clinical(id, resource_type, tier, None);
    if let Some(code) = category {
        let category = json!([{ "coding": [{ "code": code }] }]);
        record.stripped["category"] = category.clone();
        record.resource["category"] = category;
    }
    record
}

#[tokio::test]
async fn each_typed_kind_reads_its_own_resource_type_and_labs_is_unchanged() {
    let f = imported("health-records-typed").await;
    let export = WellnessRecords {
        clinical: vec![
            typed("v-1", "Observation", Some("vital-signs")),
            typed("l-1", "Observation", Some("laboratory")),
            typed("r-1", "DiagnosticReport", None),
            typed("m-1", "MedicationStatement", None),
            typed("m-2", "MedicationRequest", None),
            typed("k-1", "Condition", None),
            typed("a-1", "AllergyIntolerance", None),
            typed("i-1", "Immunization", None),
            typed("p-1", "Procedure", None),
        ],
        ..WellnessRecords::default()
    };
    let sink = CachedActivitiesSink::new(Arc::clone(&f.resources));
    sink.project_wellness(&f.scope(), SourceKey::GarminArchive, &export)
        .await
        .unwrap();

    // Each record read, as its resource type and category.
    let ids = |page: HealthRecordsPage| {
        let mut ids: Vec<String> = page
            .records
            .into_iter()
            .map(|record| {
                let category = record.resource["category"][0]["coding"][0]["code"]
                    .as_str()
                    .unwrap_or("-")
                    .to_owned();
                format!("{}/{category}", record.resource_type)
            })
            .collect();
        ids.sort();
        ids
    };
    for (kind, expected) in [
        (RecordKind::Vitals, vec!["Observation/vital-signs"]),
        (RecordKind::Reports, vec!["DiagnosticReport/-"]),
        (
            RecordKind::Medications,
            vec!["MedicationRequest/-", "MedicationStatement/-"],
        ),
        (RecordKind::Conditions, vec!["Condition/-", "Condition/-"]),
        (RecordKind::Allergies, vec!["AllergyIntolerance/-"]),
        (RecordKind::Immunizations, vec!["Immunization/-"]),
        (RecordKind::Procedures, vec!["Procedure/-"]),
    ] {
        let read = ids(f.own(kind).await);
        assert_eq!(
            read.iter().map(String::as_str).collect::<Vec<_>>(),
            expected,
            "bug: {kind:?} read another resource type"
        );
    }
    // Labs reads every Observation, a vital sign's among them, as before.
    let labs = ids(f.own(RecordKind::Labs).await);
    assert_eq!(
        labs,
        [
            "Observation/-",
            "Observation/laboratory",
            "Observation/vital-signs"
        ],
        "bug: labs changed"
    );
}

/// A [`typed`] Observation of `category`, effective `days_ago` days back.
fn observation_of(id: &str, category: &str, days_ago: i64) -> ClinicalResource {
    let mut record = typed(id, "Observation", Some(category));
    let effective = (Timestamp::now() - Elapsed::days(days_ago)).to_rfc3339();
    record.resource["effectiveDateTime"] = json!(effective);
    record.stripped["effectiveDateTime"] = json!(effective);
    record
}

#[tokio::test]
async fn a_vitals_read_counts_its_limit_in_vital_signs_past_newer_labs() {
    let f = imported("health-records-vitals-page").await;
    // 300 lab results newer than every vital sign: a page of 100
    // Observations holds none of the 10 vitals.
    let mut clinical: Vec<ClinicalResource> = (0..300)
        .map(|n| observation_of(&format!("lab-{n}"), "laboratory", 1))
        .collect();
    clinical.extend((0..10).map(|n| observation_of(&format!("vital-{n}"), "vital-signs", 20 + n)));
    let export = WellnessRecords {
        clinical,
        ..WellnessRecords::default()
    };
    CachedActivitiesSink::new(Arc::clone(&f.resources))
        .project_wellness(&f.scope(), SourceKey::GarminArchive, &export)
        .await
        .unwrap();

    let page = f
        .reader(RecordView::Owner)
        .read(
            RecordKind::Vitals,
            RecordWindow {
                since: None,
                until: None,
                limit: 100,
            },
        )
        .await
        .unwrap();
    assert_eq!(
        page.records.len(),
        10,
        "bug: the vitals were crowded out by newer labs: {}",
        page.records.len()
    );
    assert!(
        page.records
            .iter()
            .all(|record| record.resource["category"][0]["coding"][0]["code"] == "vital-signs"),
        "bug: a vitals read served a lab"
    );

    // The limit still bounds the page: 5 of the 10 vitals.
    let page = f
        .reader(RecordView::Owner)
        .read(
            RecordKind::Vitals,
            RecordWindow {
                since: None,
                until: None,
                limit: 5,
            },
        )
        .await
        .unwrap();
    assert_eq!(page.records.len(), 5, "bug: the limit was not kept");
}

/// The ceiling a one-off step-up child holding `labs.summary` at T2 runs a
/// labs call under, for an athlete in `zone`: a training-coach parent, its
/// child stepped up `owner_verified` by a host on a T2 basis that declares
/// T2 on the call (the fixture `ai_scope::consent`'s tests open T2 with).
fn labs_step_up_child(zone: &Zone) -> GrantCeiling {
    labs_step_up_child_from(zone, None)
}

/// [`labs_step_up_child`], its one-off request naming `time_range.since`
/// `from` when there is one.
fn labs_step_up_child_from(zone: &Zone, from: Option<Timestamp>) -> GrantCeiling {
    const MCP: &str = "https://mcp.example.test/mcp";
    let approved = |details: &ResolvedDetails| details.freeze(Timestamp::now(), zone).unwrap().0;
    let parent = GrantCeiling::of_details(
        "tenant",
        "parent",
        &approved(&preset_defaults(Preset::TrainingCoach, MCP)),
        zone,
    )
    .unwrap();
    let mut raw = json!([
        {"type": "https://pdpp.dev/data-access", "source": {"id": MCP},
         "selection_preset": "one_off_question", "streams": [{"name": "labs.summary"}]},
        {"type": "https://dravr.ai/pdpp/health-profile/v0/health-constraints",
         "applies_to": 0, "critical": true, "max_tier": "T2"},
    ]);
    if let Some(from) = from {
        raw[0]["time_range"] = json!({ "since": from.to_rfc3339() });
    }
    let one_off = resolve(
        &parse_authorization_details(&raw.to_string())
            .unwrap()
            .data_access
            .unwrap(),
        &[MCP],
    )
    .unwrap();
    let child = GrantCeiling::of_details("tenant", "child", &approved(&one_off), zone).unwrap();
    let ceiling = parent
        .with_child(
            child,
            StepUpTerms {
                parent_grant_id: "parent".to_owned(),
                auth_time: Timestamp::now(),
                acr: OWNER_VERIFIED_ACR.to_owned(),
                host_profile_basis: HostProfileBasis::DeclaredCimd,
                host_profile_tier: "T2".to_owned(),
            },
        )
        .with_request_host_tier(Some(Tier::T2))
        .for_streams(&[Stream::Labs]);
    assert!(
        ceiling.opens_t2(Stream::Labs) && !ceiling.holds(Stream::Vitals),
        "fixture: the child opens labs at T2 and holds no vital signs"
    );
    ceiling
}

/// A lab result named `name` (its `id` in both copies), effective at `at`,
/// or undated when `at` is `None`.
fn named_lab(name: &str, at: Option<Timestamp>) -> ClinicalResource {
    let mut record = typed(name, "Observation", Some("laboratory"));
    for copy in [&mut record.resource, &mut record.stripped] {
        copy["id"] = json!(name);
        match at {
            Some(at) => copy["effectiveDateTime"] = json!(at.to_rfc3339()),
            None => {
                copy.as_object_mut().unwrap().remove("effectiveDateTime");
            }
        }
    }
    record
}

/// A lab result named `name` whose FHIR date reads `date` as written: a
/// bare `YYYY-MM-DD` or a date-time.
fn lab_dated(name: &str, date: &str) -> ClinicalResource {
    let mut record = named_lab(name, None);
    for copy in [&mut record.resource, &mut record.stripped] {
        copy["effectiveDateTime"] = json!(date);
    }
    record
}

impl Imported {
    /// An outside client's read of `kind`, `limit` records at most, over MCP
    /// under `ceiling`, with every consent the athlete gave.
    async fn outside(
        &self,
        ceiling: &GrantCeiling,
        kind: RecordKind,
        limit: u32,
    ) -> HealthRecordsPage {
        let reader = self.reader(RecordView::Served);
        let window = RecordWindow {
            since: None,
            until: None,
            limit,
        };
        Box::pin(ai_scope::under_grant(
            Some(ceiling.clone()),
            ai_scope::serve_over(
                Transport::McpHttp,
                under_ai_consent(
                    self.repos(),
                    self.tenant.as_uuid(),
                    self.user_id,
                    ai_scope::ai_read(async { reader.read(kind, window).await.unwrap() }),
                ),
            ),
        ))
        .await
        .0
    }

    /// Store `clinical` as one more source's import.
    async fn store(&self, clinical: Vec<ClinicalResource>) {
        let export = WellnessRecords {
            clinical,
            ..WellnessRecords::default()
        };
        CachedActivitiesSink::new(Arc::clone(&self.resources))
            .project_wellness(&self.scope(), SourceKey::GarminArchive, &export)
            .await
            .unwrap();
    }
}

/// The `id`s a page's records carry in their resource, sorted.
fn named(page: &HealthRecordsPage) -> Vec<String> {
    let mut names: Vec<String> = page
        .records
        .iter()
        .filter_map(|record| record.resource["id"].as_str().map(str::to_owned))
        .collect();
    names.sort();
    names
}

/// R5: a step-up child's grant window floors the stored clinical read. A lab
/// result dated before the window the athlete approved, and one carrying no
/// date at all, are not served under it; the athlete's own read keeps both.
/// Before the floor, `clinical_page` bound only the caller's own window, and
/// `typed_page` likewise.
#[tokio::test]
async fn a_step_up_child_reads_no_lab_dated_before_its_window_nor_an_undated_one() {
    let f = imported("health-records-step-up-window").await;
    f.allow(SENSITIVE_T2, "Health records").await;
    let ceiling = labs_step_up_child(&Zone::utc());
    f.store(vec![
        named_lab("lab-before", Some(ceiling.floor() - Elapsed::days(30))),
        named_lab("lab-undated", None),
        named_lab("lab-inside", Some(Timestamp::now() - Elapsed::days(5))),
    ])
    .await;

    let outside = f.outside(&ceiling, RecordKind::Labs, 200).await;
    assert_eq!(
        named(&outside),
        ["lab-inside"],
        "bug: the child's read crossed its window floor: {outside:?}"
    );

    let own = f.own(RecordKind::Labs).await;
    assert_eq!(
        named(&own),
        ["lab-before", "lab-inside", "lab-undated"],
        "bug: the athlete's own read was floored"
    );
}

/// R8: a labs-only client's page is filled with lab results, never emptied
/// by the vital signs its grant does not hold. Ten vital signs newer than
/// every lab result: one query limited to five Observations returned five
/// vital signs, all dropped after the limit, and the client read "no labs"
/// while its single-use grant was spent.
#[tokio::test]
async fn a_labs_only_page_holds_the_labs_past_newer_vital_signs_it_cannot_read() {
    let f = imported("health-records-labs-past-vitals").await;
    f.allow(SENSITIVE_T2, "Health records").await;
    let ceiling = labs_step_up_child(&Zone::utc());
    let mut clinical: Vec<ClinicalResource> = (0..10)
        .map(|n| observation_of(&format!("vital-{n}"), "vital-signs", 1))
        .collect();
    clinical.extend((0..2).map(|n| {
        named_lab(
            &format!("lab-{n}"),
            Some(Timestamp::now() - Elapsed::days(10 + n)),
        )
    }));
    f.store(clinical).await;

    let page = f.outside(&ceiling, RecordKind::Labs, 5).await;
    assert_eq!(
        named(&page),
        ["lab-0", "lab-1"],
        "bug: the newer vital signs crowded the labs out: {page:?}"
    );
    assert!(
        page.records
            .iter()
            .all(|record| record.resource["category"][0]["coding"][0]["code"] != "vital-signs"),
        "bug: a labs-only client read a vital sign"
    );
    // The import's own lab result (`o-1`, three days back) is served too.
    assert_eq!(page.records.len(), 3, "bug: {page:?}");
}

/// R5, west of UTC: the window's first day starts at the athlete's local
/// midnight (`since`), after the UTC midnight a lab dated by that day alone
/// is stored at. Such a lab is served; one timed in the evening before the
/// window, between that UTC midnight and `since`, is not. Before the exact
/// floor the query kept every row from the UTC midnight on, so the evening
/// lab, dated before the window the athlete approved, was served.
#[tokio::test]
async fn a_step_up_child_west_of_utc_reads_its_first_day_but_not_the_evening_before() {
    let f = imported("health-records-step-up-west").await;
    f.allow(SENSITIVE_T2, "Health records").await;
    let ceiling = labs_step_up_child(&Zone::from_name("America/Montreal").unwrap());
    let day_start = ceiling.floor();
    assert!(
        day_start < ceiling.since,
        "fixture: Montreal's first day starts after its UTC midnight"
    );
    let bare = |at: Timestamp| at.format("%Y-%m-%d").unwrap();
    f.store(vec![
        lab_dated("lab-first-day", &bare(day_start)),
        lab_dated("lab-day-before", &bare(day_start - Elapsed::days(1))),
        named_lab("lab-evening-before", Some(day_start + Elapsed::hours(1))),
        named_lab("lab-at-since", Some(ceiling.since)),
    ])
    .await;

    let outside = f.outside(&ceiling, RecordKind::Labs, 200).await;
    assert_eq!(
        named(&outside),
        ["lab-at-since", "lab-first-day"],
        "bug: the child's read crossed its window's first local day: {outside:?}"
    );

    let own = f.own(RecordKind::Labs).await;
    assert_eq!(
        named(&own),
        [
            "lab-at-since",
            "lab-day-before",
            "lab-evening-before",
            "lab-first-day"
        ],
        "bug: the athlete's own read was floored"
    );
}

/// S1: a one-off request's `time_range.since` late in a Montreal evening
/// (02:00Z on day D, 21:00 or 22:00 local on D-1) is frozen as is, so the
/// window's first day is D-1 and the UTC midnight of D, where a lab dated D
/// alone is stored, lies before `since`. The labs dated D-1, D and D+1 are
/// served; one dated D-2, and those timed between D's UTC midnight and
/// `since`, are not. The query bound only `since` and D-1's UTC midnight, so
/// the lab dated D was dropped though the grant covers its day. The timed
/// labs outnumber the page: the read pages on past them, so the single-use
/// grant is never spent on a page they emptied.
#[tokio::test]
async fn a_late_requested_since_west_of_utc_serves_the_next_days_lab_on_a_full_page() {
    let f = imported("health-records-late-since").await;
    f.allow(SENSITIVE_T2, "Health records").await;
    let zone = Zone::from_name("America/Montreal").unwrap();
    let day = (Timestamp::now() - Elapsed::days(4)).utc_date();
    let midnight = day.and_hms(0, 0, 0).unwrap().and_utc().unwrap();
    let requested = midnight + Elapsed::hours(2);
    let ceiling = labs_step_up_child_from(&zone, Some(requested));
    assert_eq!(
        ceiling.since, requested,
        "fixture: the requested since is frozen as is"
    );
    assert_eq!(
        ceiling.floor(),
        midnight - Elapsed::days(1),
        "fixture: the window's first day is the day before since's UTC date"
    );
    let bare = |at: Timestamp| at.format("%Y-%m-%d").unwrap();
    let mut labs = vec![
        lab_dated("lab-first-day", &bare(midnight - Elapsed::days(1))),
        lab_dated("lab-next-day", &bare(midnight)),
        lab_dated("lab-day-after", &bare(midnight + Elapsed::days(1))),
        lab_dated("lab-day-before", &bare(midnight - Elapsed::days(2))),
    ];
    labs.extend((0..6).map(|n| {
        named_lab(
            &format!("lab-early-{n}"),
            Some(midnight + Elapsed::minutes(10 + n)),
        )
    }));
    f.store(labs).await;

    let wide = f.outside(&ceiling, RecordKind::Labs, 200).await;
    assert_eq!(
        named(&wide),
        ["lab-day-after", "lab-first-day", "lab-next-day"],
        "bug: the read left out a day inside the window or served one outside it: {wide:?}"
    );

    // Four records: the import's own lab (`o-1`, three days back) and the
    // three dated ones, past the six timed before `since`.
    let page = f.outside(&ceiling, RecordKind::Labs, 4).await;
    assert_eq!(
        page.records.len(),
        4,
        "bug: the labs before since emptied the page: {page:?}"
    );
    assert_eq!(
        named(&page),
        ["lab-day-after", "lab-first-day", "lab-next-day"],
        "bug: {page:?}"
    );
}
