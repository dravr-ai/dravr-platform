// ABOUTME: Integration tests for configuration system MCP protocol exposure
// ABOUTME: Verifies configuration tools are properly exposed through MCP schema
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai
//! Integration test for configuration system MCP protocol exposure
//!
//! Verifies that configuration tools are properly exposed through the MCP schema
//! and can be executed in both single-tenant and multi-tenant modes.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use pierre_mcp_server::tools::registry_builtin::get_tools;

#[test]
fn test_configuration_tools_in_mcp_schema() {
    // Get all available MCP tools
    let tools = get_tools();

    // Define expected configuration tools
    let expected_config_tools = vec![
        "get_configuration_catalog",
        "get_configuration_profiles",
        "get_user_configuration",
        "update_user_configuration",
        "calculate_personalized_zones",
        "validate_configuration",
    ];

    // Check that all configuration tools are present in the schema
    for expected_tool in &expected_config_tools {
        let tool_found = tools.iter().any(|tool| tool.name == *expected_tool);
        assert!(
            tool_found,
            "Configuration tool '{}' not found in MCP schema. Available tools: {:?}",
            expected_tool,
            tools.iter().map(|t| &t.name).collect::<Vec<_>>()
        );
    }

    println!(
        "All {} configuration tools found in MCP schema",
        expected_config_tools.len()
    );

    // Verify total tool count includes our configuration tools
    let total_tools = tools.len();
    assert!(
        total_tools >= 30, // 24 fitness tools + 6 configuration tools
        "Expected at least 30 tools (24 fitness + 6 configuration), but found {total_tools}"
    );

    println!("Total of {total_tools} tools available in MCP schema");
}

#[test]
fn test_configuration_tool_schemas() {
    let tools = get_tools();

    // Test get_configuration_catalog tool schema
    let catalog_tool = tools
        .iter()
        .find(|tool| tool.name == "get_configuration_catalog")
        .expect("get_configuration_catalog tool should exist");

    assert_eq!(
        catalog_tool.description,
        "Get the complete catalog of available configuration options"
    );
    assert_eq!(catalog_tool.input_schema.schema_type, "object");
    assert_eq!(catalog_tool.input_schema.required, None);

    // Test update_user_configuration tool schema
    let update_tool = tools
        .iter()
        .find(|tool| tool.name == "update_user_configuration")
        .expect("update_user_configuration tool should exist");

    assert!(update_tool
        .description
        .contains("Update your training configuration"));

    if let Some(properties) = &update_tool.input_schema.properties {
        assert!(properties.contains_key("profile"));
        assert!(properties.contains_key("parameters"));
    } else {
        panic!("update_user_configuration should have input properties");
    }

    // Test calculate_personalized_zones tool schema
    let zones_tool = tools
        .iter()
        .find(|tool| tool.name == "calculate_personalized_zones")
        .expect("calculate_personalized_zones tool should exist");

    assert!(zones_tool.description.contains("training zones"));
    // Nothing is required: each input falls back to the athlete's saved
    // physiology, and a zone family whose inputs are unknown is reported as
    // unavailable rather than derived from a constant.
    assert_eq!(zones_tool.input_schema.required, None);

    if let Some(properties) = &zones_tool.input_schema.properties {
        assert!(properties.contains_key("vo2_max"));
        assert!(properties.contains_key("resting_hr"));
        assert!(properties.contains_key("max_hr"));
        assert!(properties.contains_key("lactate_threshold"));
        // No formula reads a sport efficiency, so the tool takes none.
        assert!(!properties.contains_key("sport_efficiency"));
    } else {
        panic!("calculate_personalized_zones should have input properties");
    }

    // Test validate_configuration tool schema
    let validate_tool = tools
        .iter()
        .find(|tool| tool.name == "validate_configuration")
        .expect("validate_configuration tool should exist");

    assert!(validate_tool
        .description
        .contains("Validate configuration parameters"));
    assert_eq!(
        validate_tool.input_schema.required,
        Some(vec!["parameters".to_owned()])
    );

    println!("All configuration tool schemas are properly defined");
}

#[test]
fn test_configuration_tools_have_proper_parameter_types() {
    let tools = get_tools();

    // Test calculate_personalized_zones parameter types
    let zones_tool = tools
        .iter()
        .find(|tool| tool.name == "calculate_personalized_zones")
        .expect("calculate_personalized_zones tool should exist");

    if let Some(properties) = &zones_tool.input_schema.properties {
        // vo2_max should be number type
        if let Some(vo2_max_prop) = properties.get("vo2_max") {
            assert_eq!(vo2_max_prop.property_type, "number");
            assert!(vo2_max_prop.description.is_some());
        } else {
            panic!("vo2_max property should exist");
        }

        // resting_hr should be integer type
        if let Some(resting_hr_prop) = properties.get("resting_hr") {
            assert_eq!(resting_hr_prop.property_type, "integer");
        } else {
            panic!("resting_hr property should exist");
        }
    }

    // Test update_user_configuration parameter types
    let update_tool = tools
        .iter()
        .find(|tool| tool.name == "update_user_configuration")
        .expect("update_user_configuration tool should exist");

    if let Some(properties) = &update_tool.input_schema.properties {
        // profile should be string type
        if let Some(profile_prop) = properties.get("profile") {
            assert_eq!(profile_prop.property_type, "string");
        }

        // parameters should be object type
        if let Some(params_prop) = properties.get("parameters") {
            assert_eq!(params_prop.property_type, "object");
        }
    }

    println!("All configuration tool parameters have correct types");
}

#[tokio::test]
async fn test_configuration_tools_count_in_total() {
    // Verify we have the expected total number of tools
    let tools = get_tools();

    // Count fitness tools (should be 23)
    let fitness_tools = tools
        .iter()
        .filter(|tool| {
            !tool.name.starts_with("get_configuration")
                && !tool.name.starts_with("get_user_configuration")
                && !tool.name.starts_with("update_user_configuration")
                && !tool.name.starts_with("calculate_personalized")
                && !tool.name.starts_with("validate_configuration")
        })
        .count();

    // Count configuration tools (should be 6)
    let config_tools: Vec<_> = tools
        .iter()
        .filter(|tool| {
            tool.name.starts_with("get_configuration")
                || tool.name.starts_with("get_user_configuration")
                || tool.name.starts_with("update_user_configuration")
                || tool.name.starts_with("calculate_personalized")
                || tool.name.starts_with("validate_configuration")
        })
        .collect();

    println!(
        "Fitness tools: {}, Configuration tools: {}, Total: {}",
        fitness_tools,
        config_tools.len(),
        tools.len()
    );

    println!("Found configuration tools:");
    for tool in &config_tools {
        println!("  - {}", tool.name);
    }

    assert_eq!(
        config_tools.len(),
        6,
        "Expected exactly 6 configuration tools"
    );
    // 2026-04-18: tool-registry unification gave 6 HANDLER_ONLY tools their
    // McpTool impls (75→81). 2026-04-30 endurance feat (fa2db720) added the
    // Section 11 endurance compute surface — latest/dossier/history/intervals
    // /routes JSON tools and the workout-template/prescribed-workout pair —
    // bringing the non-config count from 81 to 90 and total to 96.
    // 2026-06-06: get_weather_forecast tool added (90→91, total 96→97).
    // 2026-06-23: get_group_member_activities tool added (91→92, total 97→98).
    // 2026-06-30: coaching-playbook GDPR tools list_coaching_playbooks +
    // forget_playbook added (92→94, total 98→100).
    // 2026-07-12: training-plan persistence tools get_training_plan +
    // save_training_plan added (94→96, total 100→102).
    // 2026-08-17: athlete-commitment tools commitment_create +
    // commitment_cancel added (96→98, total 102→104).
    // 2026-08-18: set_physiology added (98→99, total 104→105) — the write path
    // for user_physiological_profiles. It is counted here rather than with the
    // configuration tools: this split is by name prefix, and the tool is
    // registered under the chat-callable `physiology` category precisely
    // because it is not admin configuration.
    // 2026-08-25: the Agent Store tools browse_coach_store,
    // search_coach_store and install_coach_from_store added (99→102, total
    // 105→108) — the marketplace had no chat-callable surface at all.
    // 2026-09-23: get_planned_workouts added (107→108, total 113→114) — the
    // planned calendar a provider's PLANNED_WORKOUTS capability reads.
    // 2026-10-05: get_roster_overview added (108→109, total 114→115) — the
    // coach's consent-gated roster review from their own thread, registre#748.
    // 2026-10-13: compose_route added (109→110, total 115→116) — the stretches
    // discover_routes found joined into one itinerary the chat map draws.
    // 2026-10-15: get_provider_roster and propose_athlete_link added (110→112,
    // total 116→118) — the coaching-platform roster and the link proposal from
    // chat, carnet#1018.
    // 2026-10-15: import_provider_thresholds added (112→113, total 118→119) —
    // the athlete's thresholds from their intervals.icu sport settings,
    // carnet#1021.
    // 2026-10-16: publish_training_plan added (113→114, total 119→120) — a
    // human coach's draft of a coached athlete's plan made live or discarded,
    // carnet#1069.
    // 2026-10-19: get_heart_rate_series added (114→115, total 120→121) — the
    // stored intraday heart rate and HRV read back from riviere's store,
    // carnet#999.
    // 2026-10-28: get_group_member_plan_status added (115→116, total 121→122)
    // — whether a coached athlete has a published plan and where their coach
    // reads it, the coach seat's answer in a room, carnet#1244.
    // 2026-11-05: set_preferred_calendar added (116→117, total 122→123) — the
    // connected calendar Dravr's plan and workout pushes go to, recorded when
    // a push with several calendars asks which, carnet#1393.
    // 2026-11-06: agent_followup_schedule retired (117→116, total 123→122),
    // carnet#1434.
    // 2026-11-06: agent_note_add retired (116→115, total 122→121), carnet#1435.
    // 2026-11-14: get_segment_history added (115→116, total 121→122) — every
    // effort the athlete made on one segment, from the live listing or the
    // stored details, carnet#1483.
    // 2026-11-15: name_place added (116→117, total 122→123) — the athlete
    // names, renames or clears a place they train from, carnet#1484.
    // 2026-11-17: query_activities added (117→118, total 123→124) — every
    // count, total and breakdown over a period from one read of the store,
    // carnet#1485.
    // 2026-11-23: save_workout_to_library added (121→122, total 127→128) — a
    // plan session kept as a template in the caller's own Intervals.icu
    // library, carnet#1726.
    // 2026-11-27: propose_health_records added (122→123, total 128→129) —
    // binding B's write tool, an outside app's package's alone, carnet#1544.
    // 2026-12-02: list_routines, set_routine_state, delete_routine and
    // get_routine_findings added (123→127, total 129→133) — a person's
    // routines for an AI tool they connected from outside Dravr, carnet#1794.
    // 2026-12-06: record_session_done added (126→127, total 132→133) — a past
    // planned session recorded as done on the athlete's calendar, carnet#2013.
    // 2026-12-07: merged beside propose_health_records (127→128, total 133→134).
    // 2026-12-09: answer_privately added (128→129, total 134→135) — a question
    // a room or a coach's thread cannot answer, asked again in the asker's
    // private place, carnet#2048.
    // 2026-12-14: import_activities added (129→130, total 135→136) — the
    // athlete's Strava recordings written onto their calendar, carnet#2104.
    assert_eq!(
        fitness_tools, 130,
        "Expected exactly 130 non-configuration tools"
    );
    // 2026-09-04: estimate_vo2max added (104→105, total 110→111) — the field-test
    // capture path for VO2max, closing carnet#265.
    // 2026-09-05: estimate_lactate_thresholds added (105→106, total 111→112) — the
    // lactate step-test capture path, carnet#357.
    // 2026-09-07: recommend_plan_flavour added (106→107, total 112→113) — the
    // profile through the selection rule and the season it implies, carnet#343.
    // 2026-11-20: admin_impersonate_start and admin_impersonate_end added
    // (118→120, total 124→126), an admin's support session over MCP and A2A,
    // carnet#1511.
    // 2026-11-21: get_health_records added (120→121, total 126→127) — the
    // T2–T3 records every import stores, each row by its own tier, carnet#1544.
    // 2026-11-23: save_workout_to_library added (121→122, total 127→128) — a
    // plan session into the caller's own workout library, carnet#1726.
    // 2026-11-27: propose_health_records added (122→123, total 128→129) —
    // binding B's write tool, carnet#1544.
    // 2026-12-02: list_routines, set_routine_state, delete_routine and
    // get_routine_findings added (123→127, total 129→133) — routines over
    // MCP, never chat-callable, carnet#1794.
    // 2026-12-06: record_session_done added (126→127, total 132→133) — a
    // session recorded as done on the athlete's calendar, carnet#2013.
    // 2026-12-07: the owl landing merges propose_health_records (main's 127 lacked
    // it) beside record_session_done (127→128, total 133→134), carnet#1544.
    // 2026-12-09: answer_privately added (128→129, total 134→135), carnet#2048.
    // 2026-12-14: import_activities added (129→130, total 135→136), carnet#2104.
    assert_eq!(tools.len(), 136, "Expected total of 136 tools"); // 130 non-configuration + 6 configuration
}
