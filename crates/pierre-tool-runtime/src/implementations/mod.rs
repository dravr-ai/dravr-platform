// ABOUTME: Tool implementations relocated into pierre-tool-runtime as their dependencies stabilized.
// ABOUTME: Each submodule is feature-gated identically to the original pierre-server location.
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # Tool Implementations
//!
//! Concrete [`McpTool`](crate::McpTool) implementations that depend
//! only on the scaffolding in this crate plus shared workspace deps
//! (`pierre-core`, `pierre-database`, `pierre-formatters`, `pierre-mcp-schema`,
//! `pierre-tools-core`).
//!
//! Modules here are feature-gated by the same Cargo feature flags used at
//! the pierre-server boundary so consumers can compile a subset.
//!
//! - `admin` — admin-only agent + assignment management (`tools-admin`)
//! - `agents` — agent CRUD / activate / favorites (`tools-agents`)
//! - `endurance_workouts` — list the workout bank by purpose / phase / sport, prescribe one
//!   (`tools-data`)
//! - `fitness_config` — get / set / list / delete fitness config (`tools-config`)
//! - `memory` — agent-authored memory: fact recall
//!   (`tools-memory`)
//! - `physiology` — `set_physiology`, the athlete's typed measurements, and
//!   `estimate_vo2max`, a field-test estimate for it (`tools-config`)
//! - `lactate_thresholds` — `estimate_lactate_thresholds`, LT1 and LT2 from a
//!   lactate step test, the read-only sibling of `set_physiology`
//!   (`tools-config`)
//! - `mobility` — stretching exercises, yoga poses, mobility recommendations
//!   (`tools-mobility`)
//! - `recipes` — recipe constraints / validate / save / list / search
//!   (`tools-recipes`)
//! - `routes` — `discover_routes` OSM + Overpass route discovery
//!   (`tools-analytics`)
//! - `compose_route` — `compose_route`, discovered stretches joined into one
//!   drawable itinerary (`tools-analytics`)
//! - `store` — Agent Store browse / search / install (`tools-agents`)
//! - `sync` — `refresh_provider_data`, `get_data_freshness` (`tools-connection`)
//! - `verification` — `verify_claim` tool (`tools-verification`)

/// Shared bridge helpers for `McpTool::execute` impls that delegate to legacy
/// boxed-future handler functions (`build_universal_request`,
/// `map_universal_response`). Compiled whenever any feature uses it.
#[cfg(any(
    feature = "tools-data",
    feature = "tools-sleep",
    feature = "tools-analytics"
))]
pub(crate) mod handler_bridge;

/// The athlete's saved thresholds, which every surface that scores a session
/// or reads its heart rate against zones takes from here.
pub mod stored_physiology;

/// Admin-only tools (`tools-admin` feature).
#[cfg(feature = "tools-admin")]
pub mod admin;

/// The admin support-session tools over MCP and A2A (`tools-admin`, carnet#1511).
#[cfg(feature = "tools-admin")]
pub mod admin_support;

/// Answer shapes for the admin agent tools, and their derived schemas.
pub mod admin_output;

/// Analytics tools: `analyze_activity`, `calculate_metrics`,
/// `analyze_performance_trends`, etc. (`tools-analytics` feature).
#[cfg(feature = "tools-analytics")]
pub mod analytics;

/// Agent CRUD tools (`tools-agents` feature).
#[cfg(feature = "tools-agents")]
pub mod agents;

/// Answer shapes for the agent tools, split out because `agents` is at its
/// size ceiling.
pub mod agents_output;

/// Result envelope and annotation sets shared by the agent tools (`tools-agents` feature).
#[cfg(feature = "tools-agents")]
mod agents_tool_shape;

/// The coach-tool audience rule the agent tools apply to their caller
/// (`tools-agents` feature), split out because `agents` is at its size ceiling.
#[cfg(feature = "tools-agents")]
mod agents_audience;

/// User configuration tools: `get_configuration_catalog`, `get_user_configuration`,
/// etc. (`tools-config` feature).
#[cfg(feature = "tools-config")]
pub mod configuration;

/// Answer shapes for the configuration tools, and their derived schemas.
pub mod configuration_output;

/// The saved training configuration (`tools-config` feature).
#[cfg(feature = "tools-config")]
pub mod configuration_document;

/// The VDOT `calculate_personalized_zones` cuts its pace zones from, and
/// those zones rendered (`tools-config` feature).
#[cfg(feature = "tools-config")]
pub(crate) mod configuration_pace;

/// The field dictionary as `get_connection_status` and `get_activities` carry it.
pub mod field_dictionary;

/// Provider connection tools: `connect_provider`, `get_connection_status`,
/// `disconnect_provider` (`tools-connection` feature).
#[cfg(feature = "tools-connection")]
pub mod connection;

/// `query_activities` — counts, sums and breakdowns of the athlete's workouts
/// over any period, through the one aggregator (`tools-data` feature).
#[cfg(feature = "tools-data")]
mod activity_query;
/// Athlete profile and aggregate statistics tools: `get_athlete`, `get_stats`
/// (`tools-data` feature).
#[cfg(feature = "tools-data")]
pub mod athlete_stats;

/// The `get_activities` definition: its arguments and their descriptions
/// (`tools-data`).
#[cfg(feature = "tools-data")]
mod activities_definition;
/// Detail promotion for `get_activities`: which listed activities are read
/// in detail, and the stop once a read is refused for rate (`tools-data`).
#[cfg(feature = "tools-data")]
mod activity_detail_promotion;
/// Data access tools: `get_activities`, `get_activity_intelligence`
/// (`tools-data` feature).
#[cfg(feature = "tools-data")]
pub mod data;
/// Shared vocabulary for the data tools, split out of `data` for the size gate.
pub mod data_helpers;
/// A provider read bounded by the refresh budget, with its last-known fallback
#[cfg(any(feature = "tools-data", feature = "tools-analytics"))]
mod last_known;
/// The provider's own zones, best efforts, records, weight and gear, read live
/// beside a tool's answer and labelled as the provider's (carnet#1622)
#[cfg(any(feature = "tools-data", feature = "tools-analytics"))]
pub(crate) mod provider_context_reads;
/// The reconnect offer an answer carries when its rows come from a dead
/// connection.
#[cfg(any(
    feature = "tools-data",
    feature = "tools-goals",
    feature = "tools-analytics",
    feature = "tools-sleep",
    feature = "tools-connection"
))]
mod reconnect_offer;
/// What answers an activity read the athlete's session-read cap refused, or
/// their dead session could not make.
///
/// Their Strava grant, else the stored copy under a `read_limit` caveat
/// (carnet#1661).
pub(crate) mod stored_copy;

/// Stored health-data tools: `get_sleep_sessions`, `get_recovery_metrics`,
/// `get_health_snapshots`, `list_data_sources` (`tools-data` feature).
#[cfg(feature = "tools-data")]
pub mod stored_data;

/// `propose_health_records` — binding B's write tool: an outside app proposes
/// records for the athlete's review (`tools-data` feature).
#[cfg(feature = "tools-data")]
pub mod agent_write;

/// `get_health_records` — the athlete's lab results, clinical records, glucose and
/// cycle tracking, each row by its own tier (`tools-data` feature).
#[cfg(feature = "tools-data")]
pub mod health_records;

/// `get_heart_rate_series` — the stored intraday heart-rate and HRV series
/// (`tools-data` feature).
#[cfg(feature = "tools-data")]
pub mod continuous_series;

/// `get_segment_history` — every effort the athlete made on one segment,
/// from the stored details (`tools-data` feature).
#[cfg(feature = "tools-data")]
pub mod segments;

/// Endurance Phase 5 workout tools: `list_workout_templates`, `prescribe_workout`
/// (`tools-data` feature).
#[cfg(feature = "tools-data")]
pub mod endurance_workouts;
/// `import_activities` — the athlete's Strava recordings the calendar does
/// not hold, written there as new activities (`tools-data` feature,
/// carnet#2104).
#[cfg(feature = "tools-data")]
pub mod import_activities;
/// `get_planned_workouts` — the workouts the athlete's connected calendars
/// plan, read through the `PLANNED_WORKOUTS` capability (`tools-data` feature).
#[cfg(feature = "tools-data")]
pub mod planned_workouts;
/// `record_session_done` — a past planned session recorded as done on the
/// athlete's calendar with what a person stated (`tools-data` feature,
/// carnet#2013).
#[cfg(feature = "tools-data")]
pub mod record_session_done;

/// Argument parsing and the summary row for the endurance workout tools.
#[cfg(feature = "tools-data")]
mod endurance_workouts_args;
/// Answer shapes for the endurance workout tools, and their derived schemas.
pub mod endurance_workouts_output;

/// Fitness configuration tools (`tools-config` feature).
#[cfg(feature = "tools-config")]
pub mod fitness_config;

/// Athlete physiology tools (`tools-config` feature).
///
/// `set_physiology` writes the athlete's own values into
/// `user_physiological_profiles` through [`physiology::store_profile`], which
/// [`physiology_import`] and the weekly anchor promotion
/// (`crate::anchor_promotion`) save through too. The lactate step test has
/// its own module, [`lactate_thresholds`], and the `VO2max` field-test
/// estimate its own, [`vo2max_estimate`].
#[cfg(feature = "tools-config")]
pub mod physiology;

/// `set_physiology`'s per-sport anchors: each one parsed and range-checked,
/// and a twin mirrored onto the profile field it stands for (carnet#1496).
#[cfg(feature = "tools-config")]
pub(crate) mod physiology_anchors;

/// `set_physiology`'s argument readers: numbers, labels, past days, the
/// stated VDOT and a measurement's provenance (`tools-config` feature).
#[cfg(feature = "tools-config")]
pub(crate) mod physiology_args;

/// What the physiology tools echo back: the stored profile with its
/// per-sport anchors (`tools-config` feature).
#[cfg(feature = "tools-config")]
pub mod physiology_output;

/// `import_provider_thresholds` — the athlete's FTP, heart-rate thresholds
/// and threshold pace from a provider's settings, filled only where the
/// athlete has not set their own (`tools-config` feature).
#[cfg(feature = "tools-config")]
pub mod physiology_import;

/// `estimate_vo2max` — turns a field test the athlete describes into a
/// `VO2max` for `set_physiology` to store once confirmed (`tools-config`
/// feature).
#[cfg(feature = "tools-config")]
pub mod vo2max_estimate;

/// `estimate_lactate_thresholds` — LT1 and LT2 from a lactate step test the
/// athlete reports, the read-only sibling of `set_physiology`
/// (`tools-config` feature).
#[cfg(feature = "tools-config")]
pub mod lactate_thresholds;
/// What `estimate_lactate_thresholds` answers with
pub mod lactate_thresholds_output;

/// What `get_activities` answers with — its own envelope, not a
/// `Formatted<T>` (`tools-data` feature).
#[cfg(feature = "tools-data")]
pub mod activities_output;
/// The agent-facing per-activity DTO rendered by `mode=summary`.
pub mod activity_summary;

/// Renders the activity window as the prose list the agent reads and cites
/// (`tools-data` feature).
#[cfg(feature = "tools-data")]
pub mod activity_list_render;
/// The rows `get_activities` serves, summaries and details alike
/// (`tools-data` feature).
#[cfg(feature = "tools-data")]
mod activity_rows;
/// Localized sport nouns and self-report words for the activity rows, five-locale tables.
pub mod sport_labels;

/// Shared support for `get_activities` and the athlete and stats tools
/// (`tools-data` feature).
#[cfg(feature = "tools-data")]
pub mod fitness_support;
/// The `fragment_dedup` sidecar: what the session merge behind a list
/// combined (`tools-data` feature).
#[cfg(feature = "tools-data")]
pub mod session_merge_summary;

/// Goal management tools: `set_goal`, `track_progress`, `suggest_goals`,
/// `analyze_goal_feasibility` (`tools-goals` feature).
#[cfg(feature = "tools-goals")]
pub mod goals;

/// The activity reads the goal tools measure (`tools-goals` feature).
#[cfg(feature = "tools-goals")]
mod goals_activities;
/// Answer shapes for the goal tools, split out because `goals` is at its size
/// ceiling (`tools-goals` feature).
#[cfg(feature = "tools-goals")]
pub mod goals_output;
/// What a goal is to the goal tools (`tools-goals` feature).
#[cfg(feature = "tools-goals")]
pub mod goals_spec;

/// A human coach proposes a coaching-platform link to a member from chat (`tools-groups` feature).
#[cfg(feature = "tools-groups")]
pub mod athlete_link;
/// A coached athlete's plan status, readable in the coach's room (`tools-groups` feature).
#[cfg(feature = "tools-groups")]
pub mod group_member_plan;
/// The coach's roster overview across the groups they coach (`tools-groups` feature).
#[cfg(feature = "tools-groups")]
pub mod group_roster;
/// Group tools: consent-gated peer activity fetch (`tools-groups` feature).
#[cfg(feature = "tools-groups")]
pub mod groups;
/// The coach's coaching-platform roster, each athlete where they stand with the coach's groups
/// (`tools-groups` feature).
#[cfg(feature = "tools-groups")]
pub mod provider_roster;
/// A person's routines for an AI tool they connected from outside Dravr: list, pause or resume,
/// delete, and what they did (`tools-groups` feature, carnet#1794).
#[cfg(feature = "tools-groups")]
pub mod routines;

/// `answer_privately` — a question this conversation cannot answer, asked
/// again in its asker's private place, and the turn's offer of it (carnet#2048).
pub mod answer_privately;
/// Shared helpers for every tool that writes to an athlete's provider calendar.
pub mod calendar;
/// `set_preferred_calendar` — the calendar Dravr's plan and workout pushes go to (carnet#1393).
pub mod calendar_preference;
/// Who reads a tool call's reply: the one room classifier (carnet#1422).
pub(crate) mod call_room;
/// Whose calendar the calendar-write tools write: the caller's own, or a coached athlete's.
mod coach_scope;
/// A coach's "build from family" editor: the thread's family catalogue, a
/// built session's preview, and the draft-day write (carnet#1515).
pub mod coach_session_editor;
/// Athlete commitment tools: `commitment_create`, `commitment_cancel` (`tools-memory` feature).
#[cfg(feature = "tools-memory")]
pub mod commitments;
/// Training-plan persistence tools (get/save).
pub mod guided_flow;
/// Memory tools: agent-authored fact recall (`tools-memory` feature).
#[cfg(feature = "tools-memory")]
pub mod memory;
/// The provider authorization URL tools mint, and the link a write refused
/// for an owed grant carries.
pub mod oauth_authorize;
/// The self-coached athlete's Plan tab measured: the `plan.self.*` notify events (carnet#1845).
pub mod own_plan_telemetry;
/// `name_place` — the athlete names, renames or clears a place they train from (`tools-memory`).
#[cfg(feature = "tools-memory")]
pub mod places;
/// Whose plan the training-plan tools act on: the caller's own, or a coached athlete's.
/// recommend_plan_flavour — the profile through the selection rule, and the season it implies.
pub mod plan_flavour;
/// What `recommend_plan_flavour` answers with.
pub mod plan_flavour_output;
pub mod plan_scope;
/// Coaching playbook GDPR/transparency tools: list_coaching_playbooks, forget_playbook (`tools-memory`).
#[cfg(feature = "tools-memory")]
pub mod playbooks;
/// Who writes to the athlete's one season plan, and who wrote what is already there.
pub mod training_plan_authorship;
/// The compliance rail — a saved week measured against its phase and flavour, Log-only.
pub mod training_plan_compliance;
/// A coach's draft on the tool path: the save into it, the read of it, and
/// `publish_training_plan` with the publish entry point the routes share.
pub mod training_plan_drafts;
/// `push_training_plan` — the athlete's active plan onto their provider calendar, reconciled.
pub mod training_plan_push;
/// The rails every write to an athlete's live plan runs once it commits.
pub mod training_plan_rails;
/// The opening week's ramp against the athlete's recent load, on the save path.
pub mod training_plan_ramp;
pub mod training_plan_readiness;
/// The schema `save_training_plan` advertises, and the rejection skeleton generated from it.
pub mod training_plan_schema;
pub mod training_plan_state;
/// Notify telemetry for training-plan writes: what was saved, and what it leaves uncovered.
pub mod training_plan_telemetry;
/// The vision half of a save payload — flavour provenance, phase targets, template references.
pub mod training_plan_vision;
pub mod training_plans;
/// What the training-plan tools answer with, and the calendar block they share.
pub mod training_plans_output;
/// `save_workout_to_library` — one session into the caller's own workout library: a
/// designed one is read by the endurance workout tools' inline parser (`tools-data` feature).
#[cfg(feature = "tools-data")]
pub mod workout_library;

/// Mobility / stretching / yoga tools (`tools-mobility` feature).
#[cfg(feature = "tools-mobility")]
pub mod mobility;

/// The sequence `suggest_yoga_sequence` fills, and its guidance.
#[cfg(feature = "tools-mobility")]
pub(crate) mod yoga_sequence;

/// Nutrition and meal planning tools: `calculate_daily_nutrition`,
/// `get_nutrient_timing`, `search_food`, etc. (`tools-nutrition` feature).
#[cfg(feature = "tools-nutrition")]
pub mod nutrition;

/// Argument parsing for the nutrition tools.
#[cfg(feature = "tools-nutrition")]
mod nutrition_args;

/// The medical-flag gate on prescriptive nutrition figures, shared by the
/// nutrition, recipe and recommendation tools.
#[cfg(any(
    feature = "tools-nutrition",
    feature = "tools-recipes",
    feature = "tools-analytics"
))]
pub mod nutrition_gate;

/// Recipe management tools: get/validate/save/list/get/delete/search
/// (`tools-recipes` feature).
#[cfg(feature = "tools-recipes")]
pub mod recipes;

/// Process-wide shared USDA client for the nutrition + recipe fan-out tools.
#[cfg(any(feature = "tools-nutrition", feature = "tools-recipes"))]
pub mod usda_shared;

/// Route discovery tools: `discover_routes` (Overpass + OSM piste data)
/// (`tools-analytics` feature).
#[cfg(feature = "tools-analytics")]
pub mod routes;

/// Route composition: `compose_route`, the stretches `discover_routes` found
/// joined into one itinerary where they meet (`tools-analytics` feature).
#[cfg(feature = "tools-analytics")]
pub mod compose_route;

/// Weather forecast tool: `get_weather_forecast` (Open-Meteo forecast API)
/// (`tools-analytics` feature).
#[cfg(feature = "tools-analytics")]
pub mod weather_forecast;

/// Sleep and recovery tools: `analyze_sleep_quality`, `calculate_recovery_score`,
/// `suggest_rest_day`, etc. (`tools-sleep` feature).
#[cfg(feature = "tools-sleep")]
pub mod sleep;

/// Agent Store tools: `browse_agent_store`, `search_agent_store`,
/// `install_agent_from_store` (`tools-agents` feature).
#[cfg(feature = "tools-agents")]
pub mod store;

/// Sync / refresh tools: `refresh_provider_data`, `get_data_freshness`
/// (`tools-connection` feature).
#[cfg(feature = "tools-connection")]
pub mod sync;

/// Verification tools: `verify_claim` (`tools-verification` feature).
#[cfg(feature = "tools-verification")]
pub mod verification;

#[cfg(test)]
mod tests {
    //! Workout families and catalogues carrying them, shared by the unit
    //! tests of the family paths: a two-preset short-VO2max family, and one
    //! whose presets are a continuous session and literal steps. Their slugs
    //! and preset keys are their own, so no compiled-in catalogue file can
    //! answer for them.

    use pierre_contremaitre::training_catalogue::{CatalogueItem, CatalogueKind};
    use pierre_contremaitre::TrainingCatalogueRegistry;
    use pierre_core::models::WorkoutTemplate;

    pub(super) const FAMILY_SLUG: &str = "fixture_vo2max_short";

    /// A short-VO2max family: `fx_30_15` (ride-pinned alias
    /// `fixture_alias_30_15`) and `fx_30_30` (run-pinned alias
    /// `fixture_alias_30_30`, which raises the family's p2 floor to p3).
    const FAMILY: &str = r#"
id = "4b9c97a8-91d6-51bc-99d1-5454f2f8269b"
slug = "fixture_vo2max_short"
name = "VO2max — short intervals"
sport = "ride"
sport_variants = ["ride", "run"]
intensity_distribution = "vo2max"
purpose = "vo2max_short"
evidence_tier = "grey"
caveat = "Fixture."

[params]
sets = { min = 1, max = 5, default = 3 }
reps = { min = 6, max = 30, default = 13 }
work_seconds = { min = 15, max = 60, default = 30 }
rest_seconds = { min = 10, max = 30, default = 15 }
set_rest_seconds = { min = 120, max = 180, default = 180 }
rpe = { min = 8, max = 9 }

[params.intensity]
ride = "100-110% MAP"
run = "100-120% vVO2max"

[progression]
order = ["add_rep", "add_set", "raise_intensity"]

[fit]
phases = ["build", "peak"]
readiness_min = "p2"
max_per_week = 2
min_spacing_hours = 48

[frame.ride]
warmup = { seconds = 900, target = "Z2", label = "Warm-up" }
cooldown = { seconds = 600, target = "Z1", label = "Cool-down" }

[frame.run]
warmup = { seconds = 900, target = "Z2", label = "Warm-up" }
cooldown = { seconds = 600, target = "Z1", label = "Cool-down" }

[aliases]
fixture_alias_30_15 = { preset = "fx_30_15", sport = "ride" }
fixture_alias_30_30 = { preset = "fx_30_30", sport = "run" }

[[constraints]]
rule = "cycle_mean_floor"
action = "relabel"
sport = "ride"
min = 80.0
max_work_seconds = 30

[[presets]]
key = "fx_30_15"
name = "30/15 (Rønnestad)"
shape = "intervals"
params = { reps = { min = 10, max = 13, default = 13 }, sets = { min = 2, max = 4, default = 3 }, work_seconds = { min = 30, max = 30, default = 30 }, rest_seconds = { min = 15, max = 15, default = 15 } }

[presets.ride]
badge = { status = "trialled", basis = "Rønnestad 2015 [RCT]" }
cycle = [
  { label = "30 s hard", target = "100-110% MAP", pacing = "best_sustainable" },
  { label = "15 s float", target = "50% MAP" },
]

[presets.run]
badge = { status = "transposed", basis = "Cycling: Rønnestad 2015 [RCT]" }
cycle = [
  { label = "30 s fast", target = "100-105% vVO2max" },
  { label = "15 s jog", target = "50% vVO2max" },
]

[[presets]]
key = "fx_30_30"
name = "30/30 (Billat)"
shape = "intervals"
readiness_min = "p3"
params = { reps = { min = 10, max = 25, default = 15 }, sets = { min = 1, max = 3, default = 1 }, work_seconds = { min = 30, max = 30, default = 30 }, rest_seconds = { min = 30, max = 30, default = 30 } }

[presets.ride]
badge = { status = "transposed", basis = "Running: Billat 2000 [acute]" }
cycle = [
  { label = "30 s hard", target = "115-125% MAP" },
  { label = "30 s float", target = "50% MAP" },
]

[presets.run]
badge = { status = "trialled", acute_only = true, basis = "Billat 2000 [acute]" }
cycle = [
  { label = "30 s fast", target = "100-105% vVO2max" },
  { label = "30 s jog", target = "50% vVO2max" },
]
"#;

    /// The family, parsed and validated by the kernel.
    pub(super) fn family() -> WorkoutTemplate {
        WorkoutTemplate::from_toml(FAMILY).unwrap()
    }

    /// The compiled-in catalogue with the family laid over it.
    pub(super) fn catalogue_with_family() -> TrainingCatalogueRegistry {
        let registry = TrainingCatalogueRegistry::new();
        registry.update(
            CatalogueKind::Workout,
            FAMILY_SLUG,
            CatalogueItem::Workout(Box::new(family())),
            "fixture".to_owned(),
        );
        registry
    }

    pub(super) const SHAPES_SLUG: &str = "fixture_every_shape";

    /// A family whose presets are a continuous session (`steady`) and literal
    /// steps (`openers`, carrying a ranged duration), over axes that range
    /// every value: what each lists is what its shape reads, never the axes.
    const SHAPES: &str = r#"
id = "3b7e9d40-6a2c-5f18-8e41-0d9c2a7f5b63"
slug = "fixture_every_shape"
name = "Every shape"
sport = "ride"
sport_variants = ["ride"]
intensity_distribution = "polarized"
purpose = "endurance"
evidence_tier = "grey"
caveat = "Fixture."

[params]
sets = { min = 1, max = 5, default = 3 }
reps = { min = 4, max = 30, default = 8 }
work_seconds = { min = 10, max = 240, default = 30 }
rest_seconds = { min = 10, max = 240, default = 30 }
set_rest_seconds = { min = 60, max = 300, default = 180 }
duration_minutes = { min = 20, max = 240, default = 60 }
rpe = { min = 3, max = 9 }

[params.intensity]
ride = "Z2"

[progression]
order = ["add_rep"]

[fit]
phases = ["base", "build"]
readiness_min = "p1"
max_per_week = 3
min_spacing_hours = 24

[[presets]]
key = "steady"
name = "Steady"
shape = "continuous"

[presets.ride]
badge = { status = "convention" }
base = { target = "Z2", label = "Steady" }

[[presets]]
key = "openers"
name = "Openers"
shape = "fixed"

[presets.ride]
badge = { status = "convention" }
params = { duration_minutes = { min = 25, max = 40, default = 30 } }
steps = [
  { label = "Warm-up", duration_seconds = 900, target_zone = "Z2" },
  { label = "Opener", duration_seconds = 60, target_zone = "Z4", repeat = 3 },
  { label = "Cool-down", duration_seconds = 600, target_zone = "Z1" },
]
"#;

    /// The every-shape family, parsed and validated by the kernel.
    pub(super) fn shapes() -> WorkoutTemplate {
        WorkoutTemplate::from_toml(SHAPES).unwrap()
    }

    /// The compiled-in catalogue with the every-shape family laid over it.
    pub(super) fn catalogue_with_shapes() -> TrainingCatalogueRegistry {
        let registry = TrainingCatalogueRegistry::new();
        registry.update(
            CatalogueKind::Workout,
            SHAPES_SLUG,
            CatalogueItem::Workout(Box::new(shapes())),
            "fixture".to_owned(),
        );
        registry
    }
}
