// ABOUTME: The schema save_training_plan advertises — outline, weeks, days, steps — and the rejection skeleton generated from it
// ABOUTME: One source for both: a payload that fails to deserialize is answered with the exact shape the deserializer accepts
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # Save-payload schema
//!
//! `save_training_plan` is the one tool in the registry with nested
//! parameters, and the 2026-07-27 outage was the model guessing that nesting
//! wrong 24 times out of 24. Everything here exists so the advertised shape
//! and the accepted shape cannot drift: the schema is built once from named
//! functions, the tool advertises it, and [`parse_payload_part`] answers a
//! mismatch with a skeleton rendered from that same schema.

use std::collections::HashMap;

use pierre_core::models::periodization::{AnchorChoice, FlavourFamily, PhaseKind, WorkoutPurpose};
use pierre_mcp_schema::PropertySchema;
use serde::de::DeserializeOwned;
use serde_json::{json, Value};

use super::calendar::step_schema;
use dravr_tronc::mcp::schema::Tool;

/// String schema property with a description.
pub(super) fn string_prop(description: &str) -> PropertySchema {
    PropertySchema {
        property_type: "string".to_owned(),
        description: Some(description.to_owned()),
        ..Default::default()
    }
}

/// The `athlete` property both plan tools advertise: the coached athlete whose
/// plan the call acts on. One definition so the two tools cannot describe the
/// same argument two ways.
pub(super) fn athlete_prop() -> PropertySchema {
    string_prop(
        "Roster display name of a consenting athlete whose plan this is. Only a human coach of \
         their group may set it, from a direct chat in Dravr, not in a room. Defaults to the \
         athlete of the coach's one-athlete thread.",
    )
}

/// The `replace_season` property of `save_training_plan`: the athlete's
/// go-ahead to re-lay a season another agent laid.
pub(super) fn replace_season_prop() -> PropertySchema {
    PropertySchema {
        property_type: "boolean".to_owned(),
        description: Some(
            "True re-lays or changes the outline of a season another agent laid; read only \
             with an outline."
                .to_owned(),
        ),
        ..Default::default()
    }
}

/// The `end_walk` property of `save_training_plan`: the athlete's agreement to
/// stop their guided walk for the plan (carnet#2041).
pub(super) fn end_walk_prop() -> PropertySchema {
    PropertySchema {
        property_type: "boolean".to_owned(),
        description: Some(
            "True stops the athlete's profile walk to save this plan. Set it only after a save \
             was refused for the walk and the athlete agreed, in their next message, to stop it."
                .to_owned(),
        ),
        ..Default::default()
    }
}

/// Number schema property with a description.
fn number_prop(description: &str) -> PropertySchema {
    PropertySchema {
        property_type: "number".to_owned(),
        description: Some(description.to_owned()),
        ..Default::default()
    }
}

/// Integer schema property with a description. Whole-valued floats are
/// still accepted at deserialization (LLM callers emit 60.0 for integers).
fn integer_prop(description: &str) -> PropertySchema {
    PropertySchema {
        property_type: "integer".to_owned(),
        description: Some(description.to_owned()),
        ..Default::default()
    }
}

/// Object schema property with nested fields.
fn object_prop(
    description: &str,
    properties: HashMap<String, PropertySchema>,
    required: Vec<String>,
) -> PropertySchema {
    PropertySchema {
        property_type: "object".to_owned(),
        description: Some(description.to_owned()),
        properties: Some(properties.into_iter().collect()),
        required: Some(required),
        ..Default::default()
    }
}

/// Array schema property with an item schema.
fn array_prop(description: &str, items: PropertySchema) -> PropertySchema {
    PropertySchema {
        property_type: "array".to_owned(),
        description: Some(description.to_owned()),
        items: Some(Box::new(items)),
        ..Default::default()
    }
}

/// Schema for one race entry (goal or secondary).
fn race_schema(description: &str) -> PropertySchema {
    let mut p = HashMap::new();
    p.insert("name".to_owned(), string_prop("As the athlete calls it."));
    p.insert("date".to_owned(), string_prop("YYYY-MM-DD."));
    p.insert(
        "discipline".to_owned(),
        string_prop("gravel, xco, road, trail run, …"),
    );
    p.insert(
        "priority".to_owned(),
        string_prop("A = goal race, B = tune-up, C = training race."),
    );
    object_prop(
        description,
        p,
        vec![
            "name".to_owned(),
            "date".to_owned(),
            "discipline".to_owned(),
            "priority".to_owned(),
        ],
    )
}

/// The `as_str` names of a vocabulary, joined for a schema description.
fn vocabulary<T: Copy>(all: &[T], name: fn(T) -> &'static str) -> String {
    all.iter().map(|v| name(*v)).collect::<Vec<_>>().join(" | ")
}

/// Schema for a `{ min, max }` share of something (0 to 1).
fn share_schema(description: &str) -> PropertySchema {
    let mut p = HashMap::new();
    p.insert("min".to_owned(), number_prop("0 to 1."));
    p.insert("max".to_owned(), number_prop("0 to 1."));
    object_prop(description, p, vec!["min".to_owned(), "max".to_owned()])
}

/// Schema for a phase's time-in-zone target.
fn tid_target_schema() -> PropertySchema {
    let mut p = HashMap::new();
    p.insert("z1".to_owned(), share_schema("Below LT1."));
    p.insert("z2".to_owned(), share_schema("Between LT1 and LT2."));
    p.insert("z3".to_owned(), share_schema("Above LT2."));
    object_prop(
        "Shares of training time the phase aims for, on a plan that runs on a catalogue flavour.",
        p,
        vec!["z1".to_owned(), "z2".to_owned(), "z3".to_owned()],
    )
}

/// Schema for one season phase.
fn phase_schema() -> PropertySchema {
    let mut p = HashMap::new();
    p.insert(
        "kind".to_owned(),
        string_prop(&format!(
            "One of: {}.",
            vocabulary(PhaseKind::ALL, PhaseKind::as_str)
        )),
    );
    p.insert("start".to_owned(), string_prop("Start date, YYYY-MM-DD."));
    p.insert("weeks".to_owned(), integer_prop("Length in weeks."));
    p.insert(
        "purpose".to_owned(),
        string_prop(
            "What the phase is for, one sentence (the skeleton's text when laid out from one).",
        ),
    );
    p.insert(
        "intent".to_owned(),
        string_prop("What this phase is for, written for this athlete."),
    );
    p.insert(
        "target_hours".to_owned(),
        number_prop("Target weekly volume in hours."),
    );
    p.insert(
        "volume_share_of_peak".to_owned(),
        share_schema("Weekly volume as a share of the season's peak week."),
    );
    p.insert("tid_target".to_owned(), tid_target_schema());
    p.insert(
        "hard_sessions_max".to_owned(),
        integer_prop("Most hard sessions a week in this phase."),
    );
    p.insert(
        "session_mix".to_owned(),
        PropertySchema {
            property_type: "object".to_owned(),
            description: Some(format!(
                "{{purpose: weight}} over the workout purposes this phase draws sessions from: {}.",
                vocabulary(WorkoutPurpose::ALL, WorkoutPurpose::as_str)
            )),
            ..Default::default()
        },
    );
    p.insert(
        "flavour_override".to_owned(),
        string_prop(&format!(
            "The intensity architecture this phase runs on when it differs from the plan's flavour. One of: {}.",
            vocabulary(FlavourFamily::ALL, FlavourFamily::as_str)
        )),
    );
    p.insert(
        "loading_pattern".to_owned(),
        string_prop("Load-to-recovery week pattern inside the phase, as \"3:1\" or \"2:1\"."),
    );
    p.insert(
        "skeleton_id".to_owned(),
        string_prop("The catalogue skeleton this phase was laid out from, when one was."),
    );
    object_prop(
        "One season phase (mesocycle).",
        p,
        vec![
            "kind".to_owned(),
            "start".to_owned(),
            "weeks".to_owned(),
            "intent".to_owned(),
        ],
    )
}

/// Schema for the plan's flavour selection.
fn flavour_schema() -> PropertySchema {
    let mut p = HashMap::new();
    p.insert(
        "id".to_owned(),
        string_prop("A training-catalogue flavour id (polarized-classic, pyramidal-base, hvlit-foundation, …); an unknown id is refused with the valid ones listed."),
    );
    p.insert(
        "selected_by".to_owned(),
        string_prop(
            "Who chose it: rule (the selection rule's proposal, taken as is), coach, or athlete.",
        ),
    );
    p.insert(
        "override_reason".to_owned(),
        string_prop("Why the coach or athlete overrode the rule's proposal. Required unless selected_by is rule."),
    );
    p.insert(
        "verdict".to_owned(),
        PropertySchema {
            property_type: "object".to_owned(),
            description: Some("recommend_plan_flavour's `verdict`, verbatim, when it ran. A rule selection that is not its first-ranked flavour is refused.".to_owned()),
            ..Default::default()
        },
    );
    p.insert(
        "inputs".to_owned(),
        PropertySchema {
            property_type: "object".to_owned(),
            description: Some(
                "recommend_plan_flavour's `inputs`, verbatim, when it ran.".to_owned(),
            ),
            ..Default::default()
        },
    );
    object_prop(
        "The flavour the season runs on, with who chose it. Omit when the plan has none.",
        p,
        vec!["id".to_owned(), "selected_by".to_owned()],
    )
}

/// Schema for the values a day fills its template's ranges with.
pub(super) fn template_params_schema() -> PropertySchema {
    let mut p = HashMap::new();
    for (key, text) in [
        ("sets", "Sets, when the template has them."),
        ("reps", "Repetitions per set."),
        ("work_seconds", "Work interval in seconds."),
        ("rest_seconds", "Recovery interval in seconds."),
        ("set_rest_seconds", "Rest between sets, seconds."),
        (
            "duration_minutes",
            "Session duration in minutes, for a continuous template.",
        ),
    ] {
        p.insert(key.to_owned(), integer_prop(text));
    }
    p.insert(
        "pacing".to_owned(),
        string_prop("fixed | best_sustainable."),
    );
    p.insert(
        "anchor".to_owned(),
        string_prop(&vocabulary(AnchorChoice::ALL, AnchorChoice::as_str)),
    );
    object_prop(
        "Values filling the template's ranges (list_workout_templates shows ranges and defaults).",
        p,
        Vec::new(),
    )
}

/// Schema for a day's fuelling prescription.
///
/// Sodium is optional and described as what it is, an estimated loss from a
/// sweat measurement. The whole object is refused for an athlete with a
/// medical flag on file, and outside Dravr's own surfaces for every athlete
/// (`pierre_services::plan_fueling`); the description states both refusals
/// as facts. The rule to write that fuelling in words instead lives in the
/// in-app prompts, not here (carnet#1996).
fn fueling_schema() -> PropertySchema {
    let mut p = HashMap::new();
    p.insert(
        "carbs_g_per_h".to_owned(),
        number_prop(
            "Carbohydrate in g per hour. Above 60 g/h takes multiple transportable carbohydrates, which carb_source names.",
        ),
    );
    p.insert(
        "fluid_ml_per_h".to_owned(),
        number_prop("Fluid in ml per hour."),
    );
    p.insert(
        "sodium_mg_per_h".to_owned(),
        number_prop(
            "ESTIMATED sodium LOSS in mg per hour from a sweat measurement, not a required intake.",
        ),
    );
    p.insert(
        "carb_source".to_owned(),
        string_prop(
            "The carbohydrate mix, e.g. 'glucose:fructose 1:0.8', for a rate above 60 g/h.",
        ),
    );
    object_prop(
        "In-session intake, for any session long enough to need fuelling. A save carrying it is refused for an athlete with a medical/PAR-Q flag on file, whose clinician sets the amounts, and for every athlete outside Dravr's own apps and channels.",
        p,
        vec!["carbs_g_per_h".to_owned(), "fluid_ml_per_h".to_owned()],
    )
}

fn day_schema() -> PropertySchema {
    let mut p = HashMap::new();
    p.insert("date".to_owned(), string_prop("Day date, YYYY-MM-DD."));
    p.insert(
        "sport".to_owned(),
        string_prop("Sport (mtb, gravel, run, …) or 'rest'."),
    );
    p.insert(
        "workout".to_owned(),
        string_prop("What the athlete does in the session."),
    );
    p.insert(
        "title".to_owned(),
        string_prop(
            "Calendar title, max 30 chars, athlete's language: session type + key structure ('Endurance 2h Z2', 'VO2 5×4 min'). No cues.",
        ),
    );
    p.insert(
        "duration_min".to_owned(),
        integer_prop(
            "Planned minutes; omit for rest days and when steps are given (summed from them).",
        ),
    );
    p.insert(
        "intensity".to_owned(),
        string_prop(
            "Intensity RELATIVE to thresholds ('Z2', 'tempo', '88-93% FTP'), not absolute watts. With steps, the day's summary label.",
        ),
    );
    p.insert(
        "steps".to_owned(),
        array_prop(
            "The session's steps in order, same shape as prescribe_workout's session.structure, for a day with interval structure (warm-up, work, recovery, cool-down; repeat on the work and recovery steps). Steps put workout-builder steps and a planned load on the athlete's calendar; a day without them arrives there as a timed entry.",
            step_schema(),
        ),
    );
    p.insert("fueling".to_owned(), fueling_schema());
    p.insert(
        "template_slug".to_owned(),
        string_prop(
            "The catalogue template this day instantiates (a list_workout_templates slug).",
        ),
    );
    p.insert(
        "template_preset".to_owned(),
        string_prop("A family's preset key; omit steps and the save builds them."),
    );
    p.insert("template_params".to_owned(), template_params_schema());
    object_prop(
        "One prescribed day.",
        p,
        vec!["date".to_owned(), "sport".to_owned(), "workout".to_owned()],
    )
}

/// Schema for the outline half of the save payload.
///
/// A named function rather than an inline block so the rejection skeleton in
/// [`shape_hint`] is generated from the very schema the tool advertises. A
/// hand-written copy of the expected shape would be free to drift from what
/// the deserializer actually accepts, which is the whole defect being fixed.
pub(super) fn outline_schema() -> PropertySchema {
    let mut p = HashMap::new();
    p.insert(
        "goal_race".to_owned(),
        race_schema("The goal (A) race this plan builds toward."),
    );
    p.insert(
        "races".to_owned(),
        array_prop(
            "The rest of the race calendar. An A race here becomes a second peak, with a transition after the first; B and C races are context. Omit to keep the stored calendar; send [] to clear it.",
            race_schema("A secondary race."),
        ),
    );
    p.insert(
        "strategy".to_owned(),
        string_prop("The strategy in prose — what the athlete sees as the long-term direction."),
    );
    p.insert(
        "phases".to_owned(),
        array_prop(
            "Ordered season phases, from the season start (or now) through the goal race and any later peak. Omit for a short plan without mesocycles.",
            phase_schema(),
        ),
    );
    p.insert("flavour".to_owned(), flavour_schema());
    p.insert(
        "season_start".to_owned(),
        string_prop(
            "First day of the season, YYYY-MM-DD; omit when the plan runs from its first phase.",
        ),
    );
    p.insert(
        "season_end".to_owned(),
        string_prop(
            "Last day of the season, YYYY-MM-DD; omit when the plan ends with its goal race.",
        ),
    );
    // `phases` is deliberately absent from the required list: a two-week
    // "hold form then taper" plan has no mesocycle structure, and demanding
    // one forced the agent to invent kind/start/weeks/intent before any plan
    // could be saved at all. The outline still needs a race to aim at and a
    // stated strategy.
    object_prop(
        "The season outline: goal race and strategy, optionally phases, flavour and season window. Required to create a plan; omit to adjust weeks of the active plan. Re-sending it supersedes the current plan.",
        p,
        vec!["goal_race".to_owned(), "strategy".to_owned()],
    )
}

/// Schema for the `weeks` half of the save payload.
pub(super) fn weeks_schema() -> PropertySchema {
    array_prop(
        "Day-by-day weeks; an adjustment ('move Tuesday to Wednesday') carries only the changed weeks.",
        week_schema(),
    )
}

/// A shape-correct JSON skeleton for `prop`, each leaf carrying its own
/// description as the placeholder value.
///
/// Handed back when a payload fails to deserialize so the model's next
/// iteration can see the exact field names it got wrong — the tool loop runs
/// another LLM turn after a tool error, so an actionable rejection can convert
/// into a successful save within the same turn. Using the description as the
/// placeholder keeps the format hints ("Race date, YYYY-MM-DD.") in the hint
/// itself rather than stripping them to an empty string.
fn shape_hint(prop: &PropertySchema) -> Value {
    match prop.property_type.as_str() {
        "object" => {
            let mut map = serde_json::Map::new();
            if let Some(props) = prop.properties.as_ref() {
                for (name, child) in props {
                    map.insert(name.clone(), shape_hint(child));
                }
            }
            Value::Object(map)
        }
        "array" => prop
            .items
            .as_ref()
            .map_or_else(|| json!([]), |item| json!([shape_hint(item)])),
        "integer" => json!(0),
        "number" => json!(0.0),
        "boolean" => json!(false),
        _ => Value::String(prop.description.clone().unwrap_or_default()),
    }
}

/// Deserialize one half of the save payload, turning a shape mismatch into a
/// message that carries the schema the tool actually accepts.
///
/// `Ok(None)` when the field was simply not sent — both halves are optional on
/// their own, and "nothing to save" is caught separately.
pub(super) fn parse_payload_part<T: DeserializeOwned>(
    raw: Option<&Value>,
    field: &str,
    schema: &PropertySchema,
) -> Result<Option<T>, String> {
    let Some(value) = raw.filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    serde_json::from_value(value.clone())
        .map(Some)
        .map_err(|e| {
            format!(
                "`{field}` does not match the schema: {e}. Send exactly this shape \
                 (each value below describes the field): {}",
                shape_hint(schema)
            )
        })
}

/// Schema for one week entry in the save payload.
fn week_schema() -> PropertySchema {
    let mut p = HashMap::new();
    p.insert(
        "week_start".to_owned(),
        string_prop("Date of the week's first day, YYYY-MM-DD."),
    );
    p.insert(
        "focus".to_owned(),
        string_prop("The week's intent in one line."),
    );
    p.insert(
        "days".to_owned(),
        array_prop(
            "The day rows in date order; two sessions on one date are two rows, in the order done (max 5 per date).",
            day_schema(),
        ),
    );
    p.insert(
        "adjustment_reason".to_owned(),
        string_prop("Why this week is being re-saved; omit on first save."),
    );
    p.insert(
        "phase_index".to_owned(),
        integer_prop("Index (from 0) of the outline phase this week instantiates, so it is measured against that phase's targets. Omit when the plan has no phases."),
    );
    object_prop(
        "One week. Re-saving a week_start supersedes its previous version.",
        p,
        vec!["week_start".to_owned(), "days".to_owned()],
    )
}

/// Argument keys the caller supplied that `definition` does not declare.
///
/// Derived from the tool's own advertised schema rather than a second list of
/// names, because a second list is a thing that drifts: the day someone adds a
/// property and forgets the list, the new key reports itself as ignored.
///
/// Sorted so the report reads the same on every call, and so a test can assert
/// it without depending on map order.
pub(super) fn unknown_argument_keys(declared: &Tool, args: &Value) -> Vec<String> {
    let Some(supplied) = args.as_object() else {
        return Vec::new();
    };
    let known = declared
        .input_schema
        .get("properties")
        .and_then(Value::as_object);
    let Some(known) = known else {
        // No declared properties means nothing to compare against. Saying
        // "every key you sent was ignored" would be a louder lie than saying
        // nothing, so say nothing.
        return Vec::new();
    };
    let mut unknown: Vec<String> = supplied
        .keys()
        .filter(|key| !known.contains_key(key.as_str()))
        .cloned()
        .collect();
    unknown.sort();
    unknown
}
