// ABOUTME: Wires built-in tool implementations into the pierre-tool-runtime ToolRegistry.
// ABOUTME: Free functions live in pierre-server because they reach into tools::implementations::*.
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # Built-in tool registration
//!
//! The [`ToolRegistry`] data structure lives in `pierre-tool-runtime` so other
//! crates (tests, embedded harnesses) can build registries from custom tool
//! sets. The wiring that knows about pierre-server's `tools::implementations::*`
//! modules lives here.
//!
//! The two public entry points mirror the original inherent methods that lived
//! on `ToolRegistry`:
//!
//! - [`register_builtin_tools`] — invoked from `ServerContext::build` to
//!   populate the shared registry at startup.
//! - [`get_tools`] — test-only convenience helper that constructs a one-shot
//!   registry and returns its schemas. Production `tools/list` goes through the
//!   shared registry via the `PierreToolDispatcher` host seam.
//!
//! Each `register_*_tools` helper is a free function taking `&mut ToolRegistry`
//! and is gated by the same Cargo feature flag that gated the original
//! inherent method.

use tracing::info;

use pierre_tool_runtime::registry::ToolRegistry;

/// Register all built-in tools based on feature flags.
///
/// This is called at startup to register every tool category enabled via
/// Cargo features.
pub fn register_builtin_tools(registry: &mut ToolRegistry) {
    info!("Registering built-in tools...");

    // Connection tools
    #[cfg(feature = "tools-connection")]
    register_connection_tools(registry);

    // Sync/refresh tools (uses tools-connection gate since they manage provider data)
    #[cfg(feature = "tools-connection")]
    register_sync_tools(registry);

    // Data tools
    #[cfg(feature = "tools-data")]
    register_data_tools(registry);

    // Binding B's write tool, an outside app's package's alone (carnet#1544
    // slice 4c): its own category, never chat-callable
    #[cfg(feature = "tools-data")]
    register_agent_write_tools(registry);

    // Endurance Phase 1 export tools
    #[cfg(feature = "tools-data")]
    register_endurance_export_tools(registry);

    // Endurance Phase 2 training-history tools
    #[cfg(feature = "tools-data")]
    register_endurance_history_tools(registry);

    // Endurance Phase 3 intervals/routes tools
    #[cfg(feature = "tools-data")]
    register_endurance_intervals_tools(registry);

    // Endurance Phase 5 workout tools
    #[cfg(feature = "tools-data")]
    register_endurance_workout_tools(registry);

    // Analytics tools
    #[cfg(feature = "tools-analytics")]
    register_analytics_tools(registry);

    // Route tools (discover_routes — Overpass API / OSM piste data; compose_route
    // — discovered stretches joined into one itinerary)
    #[cfg(feature = "tools-analytics")]
    register_route_tools(registry);

    // Goals tools
    #[cfg(feature = "tools-goals")]
    register_goals_tools(registry);

    // Group tools (consent-gated peer activity fetch)
    #[cfg(feature = "tools-groups")]
    register_group_tools(registry);

    // Routine tools for an AI tool connected from outside Dravr (never chat-callable)
    #[cfg(feature = "tools-groups")]
    register_routine_tools(registry);

    // Configuration tools
    #[cfg(feature = "tools-config")]
    register_config_tools(registry);

    // Fitness config tools
    #[cfg(feature = "tools-config")]
    register_fitness_config_tools(registry);

    // Athlete physiology write (chat-callable, unlike the two above)
    #[cfg(feature = "tools-config")]
    register_physiology_tools(registry);

    // Nutrition tools
    #[cfg(feature = "tools-nutrition")]
    register_nutrition_tools(registry);

    // Sleep tools
    #[cfg(feature = "tools-sleep")]
    register_sleep_tools(registry);

    // Recipe tools
    #[cfg(feature = "tools-recipes")]
    register_recipe_tools(registry);

    // Agent tools
    #[cfg(feature = "tools-agents")]
    register_agent_tools(registry);

    // Agent Store tools (browse / search / install a published agent)
    #[cfg(feature = "tools-agents")]
    register_store_tools(registry);

    // Admin tools
    #[cfg(feature = "tools-admin")]
    register_admin_tools(registry);

    // Mobility tools
    #[cfg(feature = "tools-mobility")]
    register_mobility_tools(registry);

    // Memory tools (Tier 3 agent-authored memory)
    #[cfg(feature = "tools-memory")]
    register_memory_tools(registry);
    #[cfg(feature = "tools-memory")]
    register_training_plan_tools(registry);
    #[cfg(feature = "tools-memory")]
    register_training_plan_push_tools(registry);
    #[cfg(all(feature = "tools-memory", feature = "tools-data"))]
    register_workout_library_tools(registry);
    #[cfg(feature = "tools-memory")]
    register_calendar_preference_tools(registry);
    #[cfg(feature = "tools-memory")]
    register_place_tools(registry);
    #[cfg(feature = "tools-memory")]
    register_training_plan_publish_tools(registry);

    // Coaching playbook GDPR/transparency tools (list / forget)
    #[cfg(feature = "tools-memory")]
    register_playbook_tools(registry);

    // Athlete commitment tools (create / cancel)
    #[cfg(feature = "tools-memory")]
    register_commitment_tools(registry);

    // Verification tools (bullshit detector)
    #[cfg(feature = "tools-verification")]
    register_verification_tools(registry);

    // answer_privately: a question a room or a coach's thread cannot answer,
    // asked again in the asker's private place (carnet#2048)
    register_conversation_tools(registry);

    info!("Registered {} built-in tools", registry.len());
}

/// Register the conversation tools (`answer_privately`, carnet#2048).
///
/// Category `conversation`, which is chat-callable: a turn offers the tool
/// only under its own offer (`PrivateAskOffer`), which a turn makes where its
/// question can be answered privately and the runtime holds a
/// `PrivateAsker`. Built in every configuration: a build that serves no chat
/// turn never makes an offer, so it never lists the tool, and its dispatch
/// refuses every call.
fn register_conversation_tools(registry: &mut ToolRegistry) {
    use pierre_tool_runtime::implementations::answer_privately::create_conversation_tools;
    use std::sync::Arc;

    for tool in create_conversation_tools() {
        registry.register_with_category(Arc::from(tool), "conversation");
    }
}

/// Register Tier 3 agent-authored memory tools.
#[cfg(feature = "tools-memory")]
fn register_memory_tools(registry: &mut ToolRegistry) {
    use pierre_tool_runtime::implementations::memory::create_memory_tools;
    use std::sync::Arc;
    use tracing::debug;

    debug!(
        "Registering memory tools (registry has {} tools)",
        registry.len()
    );

    for tool in create_memory_tools() {
        registry.register_with_category(Arc::from(tool), "memory");
    }

    info!(
        "Registered memory tools (registry now has {} tools)",
        registry.len()
    );
}

/// Register the training-plan persistence tools (get/save).
///
/// Both are chat-callable (category `memory`): the agent reads the stored
/// plan before answering plan questions and persists agreed plans in the
/// same turn it states them.
#[cfg(feature = "tools-memory")]
fn register_training_plan_tools(registry: &mut ToolRegistry) {
    use pierre_tool_runtime::implementations::training_plans::create_training_plan_tools;
    use std::sync::Arc;

    for tool in create_training_plan_tools() {
        registry.register_with_category(Arc::from(tool), "memory");
    }

    info!(
        "Registered training-plan tools (registry now has {} tools)",
        registry.len()
    );
}

/// Register the workout-library tool (`save_workout_to_library`).
///
/// Chat-callable (category `memory`, next to the plan it reads): the agent
/// keeps a session as a template in the caller's own provider library when
/// asked — a coach's own, whoever's plan the session came from. A session
/// designed in the call is read by the endurance workout tools' inline
/// parser, so the tool also needs `tools-data`.
#[cfg(all(feature = "tools-memory", feature = "tools-data"))]
fn register_workout_library_tools(registry: &mut ToolRegistry) {
    use pierre_tool_runtime::implementations::workout_library::create_workout_library_tools;
    use std::sync::Arc;

    for tool in create_workout_library_tools() {
        registry.register_with_category(Arc::from(tool), "memory");
    }

    info!(
        "Registered workout-library tools (registry now has {} tools)",
        registry.len()
    );
}

/// Register the plan-push tool (`push_training_plan`).
///
/// Chat-callable (category `memory`, next to the plan it pushes): the agent
/// puts the stored plan on the athlete's provider calendar when asked, and
/// brings the calendar back in line after the plan changed.
#[cfg(feature = "tools-memory")]
fn register_training_plan_push_tools(registry: &mut ToolRegistry) {
    use pierre_tool_runtime::implementations::training_plan_push::create_training_plan_push_tools;
    use std::sync::Arc;

    for tool in create_training_plan_push_tools() {
        registry.register_with_category(Arc::from(tool), "memory");
    }

    info!(
        "Registered plan-push tools (registry now has {} tools)",
        registry.len()
    );
}

/// Register the preferred-calendar tool (`set_preferred_calendar`).
///
/// Chat-callable (category `memory`, beside the push it steers): the agent
/// records the athlete's answer when a push with several calendars connected
/// asks which one, or when they ask to switch (carnet#1393).
#[cfg(feature = "tools-memory")]
fn register_calendar_preference_tools(registry: &mut ToolRegistry) {
    use pierre_tool_runtime::implementations::calendar_preference::create_calendar_preference_tools;
    use std::sync::Arc;

    for tool in create_calendar_preference_tools() {
        registry.register_with_category(Arc::from(tool), "memory");
    }

    info!(
        "Registered preferred-calendar tools (registry now has {} tools)",
        registry.len()
    );
}

/// Register the place-naming tool (`name_place`).
///
/// Chat-callable (category `memory`, beside the other athlete-authored
/// writes): the athlete names the place a row serves, or the start of an
/// activity, on every transport (carnet#1484). In no data class: it acts for
/// the caller only, so a coach's thread about an athlete withholds it.
#[cfg(feature = "tools-memory")]
fn register_place_tools(registry: &mut ToolRegistry) {
    use pierre_tool_runtime::implementations::places::create_place_tools;
    use std::sync::Arc;

    for tool in create_place_tools() {
        registry.register_with_category(Arc::from(tool), "memory");
    }

    info!(
        "Registered place tools (registry now has {} tools)",
        registry.len()
    );
}

/// Register the draft publish tool (`publish_training_plan`).
///
/// Chat-callable (category `memory`, next to the plan it publishes): a
/// group's human coach makes their draft of a coached athlete's plan live, or
/// throws it away, when they ask to.
#[cfg(feature = "tools-memory")]
fn register_training_plan_publish_tools(registry: &mut ToolRegistry) {
    use pierre_tool_runtime::implementations::training_plan_drafts::create_training_plan_publish_tools;
    use std::sync::Arc;

    for tool in create_training_plan_publish_tools() {
        registry.register_with_category(Arc::from(tool), "memory");
    }

    info!(
        "Registered plan-publish tools (registry now has {} tools)",
        registry.len()
    );
}

/// Register the coaching-playbook GDPR/transparency tools.
///
/// `list_coaching_playbooks` is chat-callable (category `memory`) so the agent
/// can surface what it has learned; `forget_playbook` is registered under a
/// non-chat `playbook` category so the LLM cannot delete a playbook on its own.
#[cfg(feature = "tools-memory")]
fn register_playbook_tools(registry: &mut ToolRegistry) {
    use pierre_tool_runtime::implementations::playbooks::{
        ForgetPlaybookTool, ListCoachingPlaybooksTool,
    };
    use std::sync::Arc;
    registry.register_with_category(Arc::new(ListCoachingPlaybooksTool), "memory");
    registry.register_with_category(Arc::new(ForgetPlaybookTool), "playbook");
}

/// Register athlete-commitment tools.
///
/// Category `memory` so the agent can reach them on a chat turn — the sweep is
/// worthless if the only surface that can record a promise is an admin one.
#[cfg(feature = "tools-memory")]
fn register_commitment_tools(registry: &mut ToolRegistry) {
    use pierre_tool_runtime::implementations::commitments::create_commitment_tools;
    use std::sync::Arc;

    for tool in create_commitment_tools() {
        registry.register_with_category(Arc::from(tool), "memory");
    }

    info!(
        "Registered commitment tools (registry now has {} tools)",
        registry.len()
    );
}

/// Register verification tools.
#[cfg(feature = "tools-verification")]
fn register_verification_tools(registry: &mut ToolRegistry) {
    use pierre_tool_runtime::implementations::verification::create_verification_tools;
    use std::sync::Arc;
    use tracing::debug;

    debug!(
        "Registering verification tools (registry has {} tools)",
        registry.len()
    );

    for tool in create_verification_tools() {
        registry.register_with_category(Arc::from(tool), "verification");
    }

    info!(
        "Registered verification tools (registry now has {} tools)",
        registry.len()
    );
}

/// Register connection management tools
#[cfg(feature = "tools-connection")]
fn register_connection_tools(registry: &mut ToolRegistry) {
    use pierre_tool_runtime::implementations::connection::create_connection_tools;
    use std::sync::Arc;
    use tracing::debug;

    debug!(
        "Registering connection tools (registry has {} tools)",
        registry.len()
    );

    // Register all connection tools with the "connection" category
    for tool in create_connection_tools() {
        registry.register_with_category(Arc::from(tool), "connection");
    }

    info!(
        "Registered connection tools (registry now has {} tools)",
        registry.len()
    );
}

/// Register data access tools
#[cfg(feature = "tools-data")]
fn register_data_tools(registry: &mut ToolRegistry) {
    use pierre_tool_runtime::implementations::data::create_data_tools;
    use std::sync::Arc;
    use tracing::debug;

    debug!(
        "Registering data tools (registry has {} tools)",
        registry.len()
    );

    // Register all data tools with the "data" category
    for tool in create_data_tools() {
        registry.register_with_category(Arc::from(tool), "data");
    }

    info!(
        "Registered data tools (registry now has {} tools)",
        registry.len()
    );
}

/// Register analytics tools
#[cfg(feature = "tools-analytics")]
fn register_analytics_tools(registry: &mut ToolRegistry) {
    use pierre_tool_runtime::implementations::analytics::create_analytics_tools;
    use std::sync::Arc;
    use tracing::debug;

    debug!(
        "Registering analytics tools (registry has {} tools)",
        registry.len()
    );

    // Register all analytics tools with the "analytics" category
    for tool in create_analytics_tools() {
        registry.register_with_category(Arc::from(tool), "analytics");
    }

    info!(
        "Registered analytics tools (registry now has {} tools)",
        registry.len()
    );
}

/// Register goal management tools
#[cfg(feature = "tools-goals")]
fn register_goals_tools(registry: &mut ToolRegistry) {
    use pierre_tool_runtime::implementations::goals::create_goal_tools;
    use std::sync::Arc;
    use tracing::debug;

    debug!(
        "Registering goals tools (registry has {} tools)",
        registry.len()
    );

    // Register all goal tools with the "goals" category
    for tool in create_goal_tools() {
        registry.register_with_category(Arc::from(tool), "goals");
    }

    info!(
        "Registered goals tools (registry now has {} tools)",
        registry.len()
    );
}

/// Register group tools (consent-gated peer activity fetch)
#[cfg(feature = "tools-groups")]
fn register_group_tools(registry: &mut ToolRegistry) {
    use pierre_tool_runtime::implementations::groups::create_group_tools;
    use std::sync::Arc;
    use tracing::debug;

    debug!(
        "Registering group tools (registry has {} tools)",
        registry.len()
    );

    // Register all group tools with the "groups" category
    for tool in create_group_tools() {
        registry.register_with_category(Arc::from(tool), "groups");
    }

    info!(
        "Registered group tools (registry now has {} tools)",
        registry.len()
    );
}

/// Register the routine tools an AI tool connected from outside Dravr calls
/// (carnet#1794): list, pause or resume, delete, and what the routines did.
///
/// Category `routines`, which is not chat-callable: in Dravr's own
/// conversation a routine is set up and changed through its card, and the
/// chat catalogue has no room for four more declarations. Behind
/// `tools-groups` because the findings read the coach roster.
#[cfg(feature = "tools-groups")]
fn register_routine_tools(registry: &mut ToolRegistry) {
    use pierre_tool_runtime::implementations::routines::create_routine_tools;
    use std::sync::Arc;

    for tool in create_routine_tools() {
        registry.register_with_category(Arc::from(tool), "routines");
    }
}

/// Register configuration tools
#[cfg(feature = "tools-config")]
fn register_config_tools(registry: &mut ToolRegistry) {
    use pierre_tool_runtime::implementations::configuration::create_configuration_tools;
    use std::sync::Arc;
    use tracing::debug;

    debug!(
        "Registering configuration tools (registry has {} tools)",
        registry.len()
    );

    for tool in create_configuration_tools() {
        registry.register_with_category(Arc::from(tool), "configuration");
    }

    info!(
        "Registered configuration tools (registry now has {} tools)",
        registry.len()
    );
}

/// Register `propose_health_records` under its own `agent_write` category:
/// no chat surface offers it, and the data tools stay read-only.
#[cfg(feature = "tools-data")]
fn register_agent_write_tools(registry: &mut ToolRegistry) {
    use pierre_tool_runtime::implementations::agent_write::ProposeHealthRecordsTool;
    use std::sync::Arc;

    registry.register_with_category(Arc::new(ProposeHealthRecordsTool), "agent_write");
}

/// Register the athlete physiology write tool.
///
/// Category `physiology` rather than `configuration`: the category is what
/// `ToolRegistry::chat_callable_schemas` gates on, and an athlete stating
/// their FTP mid-conversation is self-report the agent must be able to save
/// on that turn — not an admin configuration write.
#[cfg(feature = "tools-config")]
fn register_physiology_tools(registry: &mut ToolRegistry) {
    use pierre_tool_runtime::implementations::physiology::create_physiology_tools;
    use std::sync::Arc;

    for tool in create_physiology_tools() {
        registry.register_with_category(Arc::from(tool), "physiology");
    }

    info!(
        "Registered physiology tools (registry now has {} tools)",
        registry.len()
    );
}

/// Register fitness config tools
#[cfg(feature = "tools-config")]
fn register_fitness_config_tools(registry: &mut ToolRegistry) {
    use pierre_tool_runtime::implementations::fitness_config::create_fitness_config_tools;
    use std::sync::Arc;
    use tracing::debug;

    debug!(
        "Registering fitness config tools (registry has {} tools)",
        registry.len()
    );

    for tool in create_fitness_config_tools() {
        registry.register_with_category(Arc::from(tool), "fitness_config");
    }

    info!(
        "Registered fitness config tools (registry now has {} tools)",
        registry.len()
    );
}

/// Register nutrition tools
#[cfg(feature = "tools-nutrition")]
fn register_nutrition_tools(registry: &mut ToolRegistry) {
    use pierre_tool_runtime::implementations::nutrition::create_nutrition_tools;
    use std::sync::Arc;
    use tracing::debug;

    debug!(
        "Registering nutrition tools (registry has {} tools)",
        registry.len()
    );

    // Register all nutrition tools with the "nutrition" category
    for tool in create_nutrition_tools() {
        registry.register_with_category(Arc::from(tool), "nutrition");
    }

    info!(
        "Registered nutrition tools (registry now has {} tools)",
        registry.len()
    );
}

/// Register sleep/recovery tools
#[cfg(feature = "tools-sleep")]
fn register_sleep_tools(registry: &mut ToolRegistry) {
    use pierre_tool_runtime::implementations::sleep::create_sleep_tools;
    use std::sync::Arc;
    use tracing::debug;

    debug!(
        "Registering sleep tools (registry has {} tools)",
        registry.len()
    );

    // Register all sleep tools with the "sleep" category
    for tool in create_sleep_tools() {
        registry.register_with_category(Arc::from(tool), "sleep");
    }

    info!(
        "Registered sleep tools (registry now has {} tools)",
        registry.len()
    );
}

/// Register recipe tools
#[cfg(feature = "tools-recipes")]
fn register_recipe_tools(registry: &mut ToolRegistry) {
    use pierre_tool_runtime::implementations::recipes::create_recipe_tools;
    use std::sync::Arc;
    use tracing::debug;

    debug!(
        "Registering recipe tools (registry has {} tools)",
        registry.len()
    );

    // Register all recipe tools with the "recipes" category
    for tool in create_recipe_tools() {
        registry.register_with_category(Arc::from(tool), "recipes");
    }

    info!(
        "Registered recipe tools (registry now has {} tools)",
        registry.len()
    );
}

/// Register agent tools
#[cfg(feature = "tools-agents")]
fn register_agent_tools(registry: &mut ToolRegistry) {
    use pierre_tool_runtime::implementations::agents::create_agent_tools;
    use std::sync::Arc;
    use tracing::debug;

    debug!(
        "Registering coach tools (registry has {} tools)",
        registry.len()
    );

    // Register all agent tools with the "coaches" category
    for tool in create_agent_tools() {
        registry.register_with_category(Arc::from(tool), "coaches");
    }

    info!(
        "Registered coach tools (registry now has {} tools)",
        registry.len()
    );
}

/// Register the Agent Store tools.
///
/// Category `store`, which is chat-callable: the marketplace used to be
/// reachable only from the web UI because `CHAT_CALLABLE_CATEGORIES` named no
/// store category, so no chat surface — web, mobile or messaging — could
/// browse or install an agent. Uninstall stays out of the category: removing a
/// agent the athlete has history with is a deliberate UI gesture, not an
/// inference from a sentence.
#[cfg(feature = "tools-agents")]
fn register_store_tools(registry: &mut ToolRegistry) {
    use pierre_tool_runtime::implementations::store::create_store_tools;
    use std::sync::Arc;
    use tracing::debug;

    debug!(
        "Registering Coach Store tools (registry has {} tools)",
        registry.len()
    );

    for tool in create_store_tools() {
        registry.register_with_category(Arc::from(tool), "store");
    }

    info!(
        "Registered Coach Store tools (registry now has {} tools)",
        registry.len()
    );
}

/// Register admin tools
#[cfg(feature = "tools-admin")]
fn register_admin_tools(registry: &mut ToolRegistry) {
    use pierre_tool_runtime::implementations::admin::create_admin_tools;
    use std::sync::Arc;
    use tracing::debug;

    debug!(
        "Registering admin tools (registry has {} tools)",
        registry.len()
    );

    // Register all admin tools with the "admin" category
    for tool in create_admin_tools() {
        registry.register_with_category(Arc::from(tool), "admin");
    }

    info!(
        "Registered admin tools (registry now has {} tools)",
        registry.len()
    );
}

/// Register mobility tools (stretching exercises, yoga poses)
#[cfg(feature = "tools-mobility")]
fn register_mobility_tools(registry: &mut ToolRegistry) {
    use pierre_tool_runtime::implementations::mobility::create_mobility_tools;
    use std::sync::Arc;
    use tracing::debug;

    debug!(
        "Registering mobility tools (registry has {} tools)",
        registry.len()
    );

    // Register all mobility tools with the "mobility" category
    for tool in create_mobility_tools() {
        registry.register_with_category(Arc::from(tool), "mobility");
    }

    info!(
        "Registered mobility tools (registry now has {} tools)",
        registry.len()
    );
}

/// Register sync/refresh tools (`refresh_provider_data`, `get_data_freshness`)
#[cfg(feature = "tools-connection")]
fn register_sync_tools(registry: &mut ToolRegistry) {
    use pierre_tool_runtime::implementations::sync::create_sync_tools;
    use std::sync::Arc;
    use tracing::debug;

    debug!(
        "Registering sync tools (registry has {} tools)",
        registry.len()
    );

    for tool in create_sync_tools() {
        registry.register_with_category(Arc::from(tool), "connection");
    }

    info!(
        "Registered sync tools (registry now has {} tools)",
        registry.len()
    );
}

/// Register the route tools: `discover_routes` (Overpass + OSM piste data) and
/// `compose_route` (discovered stretches joined into one drawable itinerary)
#[cfg(feature = "tools-analytics")]
fn register_route_tools(registry: &mut ToolRegistry) {
    use pierre_tool_runtime::implementations::routes::create_route_tools;
    use pierre_tool_runtime::implementations::weather_forecast::create_weather_forecast_tools;
    use std::sync::Arc;
    use tracing::debug;

    debug!(
        "Registering route tools (registry has {} tools)",
        registry.len()
    );

    for tool in create_route_tools() {
        registry.register_with_category(Arc::from(tool), "analytics");
    }

    for tool in create_weather_forecast_tools() {
        registry.register_with_category(Arc::from(tool), "analytics");
    }

    info!(
        "Registered route tools (registry now has {} tools)",
        registry.len()
    );
}

/// Register Endurance export tools (`export_latest_snapshot`, `export_dossier`).
///
/// Both are read-only data tools through which agents pull the structured
/// Endurance latest-snapshot and dossier contracts via MCP.
#[cfg(feature = "tools-data")]
fn register_endurance_export_tools(registry: &mut ToolRegistry) {
    use super::implementations::endurance_export::create_endurance_export_tools;
    use std::sync::Arc;
    use tracing::debug;

    debug!(
        "Registering Endurance export tools (registry has {} tools)",
        registry.len()
    );

    for tool in create_endurance_export_tools() {
        registry.register_with_category(Arc::from(tool), "data");
    }

    info!(
        "Registered Endurance export tools (registry now has {} tools)",
        registry.len()
    );
}

/// Register Endurance workout tools (`list_workout_templates`,
/// `prescribe_workout`, `withdraw_prescribed_workout`),
/// `record_session_done`, which records a planned session done on the same
/// calendars (carnet#2013), and `import_activities`, which writes the
/// athlete's Strava recordings there (carnet#2104).
#[cfg(feature = "tools-data")]
fn register_endurance_workout_tools(registry: &mut ToolRegistry) {
    use pierre_tool_runtime::implementations::endurance_workouts::create_endurance_workout_tools;
    use pierre_tool_runtime::implementations::import_activities::ImportActivitiesTool;
    use pierre_tool_runtime::implementations::record_session_done::RecordSessionDoneTool;
    use std::sync::Arc;
    use tracing::debug;

    debug!(
        "Registering Endurance workout tools (registry has {} tools)",
        registry.len()
    );

    for tool in create_endurance_workout_tools() {
        registry.register_with_category(Arc::from(tool), "data");
    }
    registry.register_with_category(Arc::new(RecordSessionDoneTool), "data");
    registry.register_with_category(Arc::new(ImportActivitiesTool), "data");

    info!(
        "Registered Endurance workout tools (registry now has {} tools)",
        registry.len()
    );
}

/// Register Endurance intervals/routes tools (`export_intervals`,
/// `export_routes`, `extract_activity_streams`).
///
/// All three are read-only data tools that surface the per-activity
/// payloads agents need for tempo/threshold analysis and terrain
/// classification.
#[cfg(feature = "tools-data")]
fn register_endurance_intervals_tools(registry: &mut ToolRegistry) {
    use super::implementations::endurance_intervals::create_endurance_intervals_tools;
    use std::sync::Arc;
    use tracing::debug;

    debug!(
        "Registering Endurance intervals tools (registry has {} tools)",
        registry.len()
    );

    for tool in create_endurance_intervals_tools() {
        registry.register_with_category(Arc::from(tool), "data");
    }

    info!(
        "Registered Endurance intervals tools (registry now has {} tools)",
        registry.len()
    );
}

/// Register Endurance training-history tools (`compute_training_history`,
/// `get_training_history`).
///
/// Read tool surfaces the persisted daily rollup; write tool triggers an
/// on-demand backfill / recompute. Both read and write the
/// `training_history` rollup.
#[cfg(feature = "tools-data")]
fn register_endurance_history_tools(registry: &mut ToolRegistry) {
    use super::implementations::endurance_history::create_endurance_history_tools;
    use std::sync::Arc;
    use tracing::debug;

    debug!(
        "Registering Endurance history tools (registry has {} tools)",
        registry.len()
    );

    for tool in create_endurance_history_tools() {
        registry.register_with_category(Arc::from(tool), "data");
    }

    info!(
        "Registered Endurance history tools (registry now has {} tools)",
        registry.len()
    );
}

/// Build a fresh `ToolRegistry` populated with all built-in tools and return
/// their schemas.
///
/// Production code should use the shared `ToolRegistry` from `ServerContext`
/// instead — this helper exists for tests, where the registry instance is
/// constructed on demand.
#[must_use]
pub fn get_tools() -> Vec<pierre_mcp_schema::ToolSchema> {
    let mut registry = ToolRegistry::new();
    register_builtin_tools(&mut registry);
    registry.all_schemas()
}
