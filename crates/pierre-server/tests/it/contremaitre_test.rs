// ABOUTME: Integration tests for the contremaitre prompt hot-reload system
// ABOUTME: Tests manifest parsing, prompt registry, HMAC signature verification
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(clippy::missing_panics_doc, clippy::missing_errors_doc)]
#![allow(missing_docs)]

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use pierre_contremaitre::errors::ContremaitreError;
use pierre_contremaitre::manifest::{
    compute_sha256, parse_manifest, Manifest, ManifestConfig, ManifestEntry, ManifestEvidence,
    ManifestPrompts, ManifestStringBundles, ManifestTools, ManifestTraining,
};
use pierre_contremaitre::messaging_strings::{
    format_template, MessagingStringsRegistry, KEY_EMPTY_REPLY, KEY_GROUP_ROLE_ADMIN,
    KEY_GROUP_ROLE_AGENT, KEY_GROUP_ROLE_COACH, KEY_GROUP_ROLE_MEMBER, KEY_GROUP_ROLE_OWNER,
    KEY_GUARDIAN_DENIED, KEY_HELP_FOOTER, KEY_VERIFICATION_BLOCK_FALLBACK,
    KEY_VERIFICATION_WARN_SUFFIX,
};
use pierre_contremaitre::registry::{PromptRegistry, PromptSource};
use pierre_contremaitre::sync::system_prompt_content_is_valid;
use pierre_contremaitre::tool_descriptions::{
    parse_tool_yaml, FetchedOverlay, ToolDescriptionOverlay, ToolDescriptionRegistry,
};
use pierre_core::models::SUPPORTED_LOCALES;
use pierre_mcp_server::routes::contremaitre_webhook::verify_github_signature;
use ring::hmac;
use std::fs;
use std::path::Path;

// ── Manifest tests ─────────────────────────────────────────────────────

#[test]
fn test_parse_manifest_valid() {
    let json = r#"{
        "version": 5,
        "prompts": {
            "system": {
                "pierre_system": {
                    "path": "prompts/system/pierre_system.md",
                    "sha256": "abc123"
                }
            },
            "coaches": {
                "marathon-coach": {
                    "en": {
                        "path": "prompts/coaches/training/marathon-coach/en.md",
                        "sha256": "def456"
                    },
                    "fr": {
                        "path": "prompts/coaches/training/marathon-coach/fr.md",
                        "sha256": "789aaa"
                    }
                }
            }
        }
    }"#;

    let manifest = parse_manifest(json).expect("valid manifest");
    assert_eq!(manifest.version, 5);
    assert_eq!(manifest.prompts.system.len(), 1);
    assert_eq!(manifest.prompts.agents.len(), 1);

    let pierre = &manifest.prompts.system["pierre_system"];
    assert_eq!(pierre.path, "prompts/system/pierre_system.md");
    assert_eq!(pierre.sha256, "abc123");

    let marathon_locales = &manifest.prompts.agents["marathon-coach"];
    assert_eq!(marathon_locales.len(), 2);
    assert_eq!(
        marathon_locales["en"].path,
        "prompts/coaches/training/marathon-coach/en.md"
    );
    assert_eq!(marathon_locales["fr"].sha256, "789aaa");
}

/// The two repositories deploy independently, so during the personas-key
/// rename a manifest may arrive spelling it either way. The old spelling is
/// covered by `test_parse_manifest_valid`, which still feeds `coaches`; this
/// is the other half. Both must parse, or whichever side deploys first breaks
/// the other's sync outright — the field has no `serde(default)`, so a key
/// the parser does not recognise is a missing field, not an empty map.
#[test]
fn manifest_parses_the_personas_key_under_its_new_name() {
    let json = r#"{
        "version": 5,
        "prompts": {
            "system": {},
            "agents": {
                "marathon-agent": {
                    "en": {
                        "path": "prompts/agents/training/marathon-agent/en.md",
                        "sha256": "def456"
                    }
                }
            }
        }
    }"#;

    let manifest = parse_manifest(json).expect("the new personas key parses");
    assert_eq!(
        manifest.prompts.agents.len(),
        1,
        "the personas map is populated, not defaulted away"
    );
    assert_eq!(
        manifest.prompts.agents["marathon-agent"]["en"].path,
        "prompts/agents/training/marathon-agent/en.md"
    );
}

#[test]
fn test_parse_manifest_invalid_version() {
    let json = r#"{
        "version": 99,
        "prompts": { "system": {}, "coaches": {} }
    }"#;

    let err = parse_manifest(json).unwrap_err();
    assert!(
        err.to_string().contains("unsupported manifest version"),
        "got: {err}"
    );
}

#[test]
fn test_parse_manifest_invalid_json() {
    let err = parse_manifest("not json").unwrap_err();
    match err {
        ContremaitreError::ManifestParse(_) => {}
        other => panic!("expected ManifestParse, got: {other}"),
    }
}

#[test]
fn test_compute_sha256_known_value() {
    let hash = compute_sha256(b"hello");
    assert_eq!(
        hash,
        "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
    );
}

#[test]
fn test_compute_sha256_empty() {
    let hash = compute_sha256(b"");
    assert_eq!(
        hash,
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
}

#[test]
fn test_manifest_round_trip() {
    let manifest = Manifest {
        version: 5,
        prompts: ManifestPrompts {
            system: {
                let mut m = HashMap::new();
                m.insert(
                    "test_prompt".to_owned(),
                    ManifestEntry {
                        path: "prompts/system/test_prompt.md".to_owned(),
                        sha256: "abc".to_owned(),
                    },
                );
                m
            },
            agents: HashMap::new(),
            personas: HashMap::new(),
        },
        tools: ManifestTools::default(),
        evidence: ManifestEvidence::default(),
        config: ManifestConfig::default(),
        string_bundles: ManifestStringBundles::default(),
        training: ManifestTraining::default(),
    };

    let json = serde_json::to_string(&manifest).expect("serialize");
    let parsed = parse_manifest(&json).expect("parse");
    assert_eq!(parsed.version, 5);
    assert_eq!(parsed.prompts.system.len(), 1);
    assert!(parsed.prompts.system.contains_key("test_prompt"));
}

// ── Registry tests ─────────────────────────────────────────────────────

/// Every system prompt key the pinned contremaitre manifest publishes under
/// `prompts.system`, sorted.
///
/// The registry's seed table and this list are two views of the same set: a
/// key the manifest publishes and the registry does not seed has no
/// cold-start content, no row in the admin listing, and reaches a running
/// binary only through whatever compiled-in constant its call site reads —
/// a rev bump plus a redeploy, while its siblings hot-reload in about a
/// minute through the webhook. `visual_blocks` — the inline-chart contract,
/// athlete-visible — sat outside the registry that way (carnet#312).
const MANIFEST_SYSTEM_PROMPT_KEYS: &[&str] = &[
    "advice_extraction",
    "agent_rerank",
    "calendar_context",
    "capability_retry",
    "claim_judge",
    "clean_room_write",
    "coach_generation",
    "conversation_summary",
    "insight_generation",
    "insight_validation",
    "language_classification",
    "mcp_server_instructions",
    "memory_extraction",
    "messaging_context",
    "outcome_judge",
    "peer_claim_verifier",
    "persona_style_editor",
    "pierre_system",
    "platform_contract",
    "progression_guardrails",
    "tool_discipline",
    "tool_discipline_messaging",
    "tool_discipline_shared",
    "visual_blocks",
];

/// Coaching personas the registry seeds beside the system prompts (casual,
/// enthusiast, power athlete, coach).
const COMPILED_IN_PERSONAS: usize = 4;

/// Entries a fresh registry holds before any sync: every manifest system
/// prompt plus the personas. Derived, so adding a system prompt is one row in
/// [`MANIFEST_SYSTEM_PROMPT_KEYS`] and no count to re-pin.
const COMPILED_IN_ENTRIES: usize = MANIFEST_SYSTEM_PROMPT_KEYS.len() + COMPILED_IN_PERSONAS;

#[test]
fn test_new_registry_has_all_system_prompts() {
    let registry = PromptRegistry::new();
    let mut keys: Vec<String> = registry
        .list_system()
        .into_iter()
        .map(|(key, _)| key)
        .collect();
    keys.sort();
    let expected: Vec<String> = MANIFEST_SYSTEM_PROMPT_KEYS
        .iter()
        .map(|key| (*key).to_owned())
        .collect();

    assert_eq!(
        keys, expected,
        "the seed table must carry exactly the system prompts the contremaitre \
         manifest publishes — a key on one side only cannot hot-reload"
    );
}

/// Every seeded prompt must carry real content, not an empty string standing
/// in for a constant nobody wired up.
#[test]
fn test_every_seeded_system_prompt_has_content() {
    let registry = PromptRegistry::new();
    for (key, entry) in registry.list_system() {
        assert!(
            entry.content.len() > 50,
            "{key} is seeded with {} bytes — the compiled-in document is missing",
            entry.content.len()
        );
    }
}

/// The athlete-visible visual contract resolves through the registry, so a
/// synced edit replaces it.
#[test]
fn test_visual_blocks_hot_reload() {
    let registry = PromptRegistry::new();

    let compiled_visual = registry.visual_blocks_prompt();
    assert_ne!(compiled_visual, "");

    registry.update_system_prompt(
        "visual_blocks",
        "One chart, and say what it shows.".to_owned(),
        "sha_visual".to_owned(),
    );

    assert_eq!(
        registry.visual_blocks_prompt(),
        "One chart, and say what it shows."
    );
    assert_ne!(registry.visual_blocks_prompt(), compiled_visual);
}

#[test]
fn test_new_registry_all_compiled_in() {
    let registry = PromptRegistry::new();
    let stats = registry.stats();
    assert_eq!(stats.system_count, MANIFEST_SYSTEM_PROMPT_KEYS.len());
    assert_eq!(stats.agent_count, 0);
    assert_eq!(stats.persona_count, COMPILED_IN_PERSONAS);
    assert_eq!(stats.compiled_in_count, COMPILED_IN_ENTRIES);
    assert_eq!(stats.contremaitre_count, 0);
}

#[test]
fn test_get_system_prompt_returns_content() {
    let registry = PromptRegistry::new();
    let prompt = registry.pierre_system_prompt();
    assert!(
        !prompt.is_empty(),
        "pierre_system prompt should not be empty"
    );
    assert!(
        prompt.contains("Dravr"),
        "pierre_system should mention Dravr"
    );
}

#[test]
fn test_update_system_prompt() {
    let registry = PromptRegistry::new();
    let original = registry.pierre_system_prompt();

    registry.update_system_prompt(
        "pierre_system",
        "Updated prompt content".to_owned(),
        "newsha256".to_owned(),
    );

    let updated = registry.pierre_system_prompt();
    assert_eq!(updated, "Updated prompt content");
    assert_ne!(updated, original);

    let stats = registry.stats();
    assert_eq!(stats.contremaitre_count, 1);
    assert_eq!(stats.compiled_in_count, COMPILED_IN_ENTRIES - 1);
}

#[test]
fn test_coach_prompt_crud() {
    let registry = PromptRegistry::new();

    assert!(registry.get_agent_prompt("marathon-coach", "en").is_none());

    registry.update_agent_prompt(
        "marathon-coach",
        "en",
        "Marathon coaching instructions".to_owned(),
        "sha123".to_owned(),
    );
    assert_eq!(
        registry.get_agent_prompt("marathon-coach", "en").as_deref(),
        Some("Marathon coaching instructions")
    );

    // Adding a second locale leaves the first one intact.
    registry.update_agent_prompt(
        "marathon-coach",
        "fr",
        "Instructions de coaching marathon".to_owned(),
        "sha789".to_owned(),
    );
    assert_eq!(
        registry.get_agent_prompt("marathon-coach", "fr").as_deref(),
        Some("Instructions de coaching marathon")
    );
    assert_eq!(
        registry.get_agent_prompt("marathon-coach", "en").as_deref(),
        Some("Marathon coaching instructions")
    );

    // Updating a locale replaces only that locale's entry.
    registry.update_agent_prompt(
        "marathon-coach",
        "en",
        "Updated marathon instructions".to_owned(),
        "sha456".to_owned(),
    );
    assert_eq!(
        registry.get_agent_prompt("marathon-coach", "en").as_deref(),
        Some("Updated marathon instructions")
    );
}

#[test]
fn test_stats_counts() {
    let registry = PromptRegistry::new();
    registry.update_agent_prompt("coach-a", "en", "A".to_owned(), "sha_a".to_owned());
    registry.update_agent_prompt("coach-a", "fr", "A-fr".to_owned(), "sha_a_fr".to_owned());
    registry.update_agent_prompt("coach-b", "en", "B".to_owned(), "sha_b".to_owned());
    registry.update_system_prompt("pierre_system", "override".to_owned(), "sha_o".to_owned());

    let stats = registry.stats();
    assert_eq!(stats.system_count, MANIFEST_SYSTEM_PROMPT_KEYS.len());
    assert_eq!(stats.agent_count, 3, "3 per-locale coach entries");
    assert_eq!(stats.persona_count, COMPILED_IN_PERSONAS);
    assert_eq!(stats.compiled_in_count, COMPILED_IN_ENTRIES - 1);
    assert_eq!(stats.contremaitre_count, 4);
}

#[test]
fn test_sha256_tracking() {
    let registry = PromptRegistry::new();

    let sha = registry.system_prompt_sha256("pierre_system");
    assert!(sha.is_some());
    assert_ne!(sha.unwrap(), "");

    assert!(registry
        .agent_prompt_sha256("marathon-coach", "en")
        .is_none());
    registry.update_agent_prompt(
        "marathon-coach",
        "en",
        "content".to_owned(),
        "abc".to_owned(),
    );
    assert_eq!(
        registry
            .agent_prompt_sha256("marathon-coach", "en")
            .as_deref(),
        Some("abc")
    );
    assert!(registry
        .agent_prompt_sha256("marathon-coach", "fr")
        .is_none());
}

#[test]
fn test_compiled_in_fallback_for_unknown_key() {
    let registry = PromptRegistry::new();
    // Unknown system prompt key returns empty via compiled-in fallback
    assert!(registry.system_prompt_sha256("nonexistent_key").is_none());
}

#[test]
fn test_prompt_source_from_new_is_compiled_in() {
    let registry = PromptRegistry::new();
    let prompts = registry.list_system();
    for (_, entry) in &prompts {
        assert_eq!(entry.source, PromptSource::CompiledIn);
    }
}

// ── Webhook signature tests ────────────────────────────────────────────

#[test]
fn test_verify_github_signature_valid() {
    let secret = "test_secret";
    let body = b"test payload";

    let key = hmac::Key::new(hmac::HMAC_SHA256, secret.as_bytes());
    let tag = hmac::sign(&key, body);
    let hex_sig = format!("sha256={}", hex::encode(tag.as_ref()));

    assert!(verify_github_signature(secret, &hex_sig, body).is_ok());
}

#[test]
fn test_verify_github_signature_invalid() {
    let secret = "test_secret";
    let body = b"test payload";
    let bad_sig = "sha256=0000000000000000000000000000000000000000000000000000000000000000";

    assert!(verify_github_signature(secret, bad_sig, body).is_err());
}

#[test]
fn test_verify_github_signature_missing_prefix() {
    let secret = "test_secret";
    let body = b"test payload";
    assert!(verify_github_signature(secret, "deadbeef", body).is_err());
}

#[test]
fn test_verify_github_signature_empty_secret() {
    let secret = "";
    let body = b"test payload";

    let key = hmac::Key::new(hmac::HMAC_SHA256, secret.as_bytes());
    let tag = hmac::sign(&key, body);
    let hex_sig = format!("sha256={}", hex::encode(tag.as_ref()));

    // Anyone can compute this HMAC: the empty key is no secret. An unset
    // CONTREMAITRE_WEBHOOK_SECRET rejects every request, this one included.
    assert!(verify_github_signature(secret, &hex_sig, body).is_err());
}

// ── Push event parsing tests ───────────────────────────────────────────

#[test]
fn test_parse_push_event_changed_paths() {
    // Simulate extracting changed paths from a webhook payload
    // (PushEvent is private, so we test the public behavior through the webhook)
    let json = r#"{
        "ref": "refs/heads/main",
        "commits": [
            {
                "added": ["prompts/system/new_prompt.md"],
                "modified": ["prompts/system/pierre_system.md", "manifest.json"],
                "removed": []
            },
            {
                "added": [],
                "modified": ["prompts/coaches/training/marathon-coach/en.md"],
                "removed": ["prompts/coaches/training/old-coach/en.md"]
            }
        ]
    }"#;

    // Parse as generic JSON to extract changed paths (mirrors webhook logic)
    let event: serde_json::Value = serde_json::from_str(json).expect("valid json");
    let commits = event["commits"].as_array().expect("commits array");

    let mut changed = HashSet::new();
    for commit in commits {
        for key in &["added", "modified", "removed"] {
            if let Some(files) = commit[key].as_array() {
                for file in files {
                    if let Some(path) = file.as_str() {
                        changed.insert(path.to_owned());
                    }
                }
            }
        }
    }

    assert_eq!(changed.len(), 5);
    assert!(changed.contains("prompts/system/pierre_system.md"));
    assert!(changed.contains("prompts/coaches/training/marathon-coach/en.md"));
}

// ── Tool description YAML parsing tests ────────────────────────────────

#[test]
fn test_parse_tool_yaml_with_parameters() {
    let yaml = r#"
description: >
  Analyze training load using CTL, ATL, and TSB metrics to assess fitness and form.
parameters:
  days:
    description: Number of days of history to analyze.
  provider:
    description: "Fitness provider to query (e.g., 'strava')."
"#;

    let overlay = parse_tool_yaml(yaml).expect("parse");
    assert!(overlay
        .description
        .as_ref()
        .unwrap()
        .contains("training load"));
    assert_eq!(overlay.parameters.len(), 2);
    assert_eq!(
        overlay.parameters["days"].description.as_deref(),
        Some("Number of days of history to analyze.")
    );
    assert_eq!(
        overlay.parameters["provider"].description.as_deref(),
        Some("Fitness provider to query (e.g., 'strava').")
    );
}

#[test]
fn test_parse_tool_yaml_description_only() {
    let yaml = "description: Simple tool description\n";
    let overlay = parse_tool_yaml(yaml).expect("parse");
    assert_eq!(
        overlay.description.as_deref(),
        Some("Simple tool description")
    );
    assert!(overlay.parameters.is_empty());
}

#[test]
fn test_parse_tool_yaml_invalid_syntax() {
    let yaml = "description: [unclosed\n";
    let err = parse_tool_yaml(yaml).unwrap_err();
    match err {
        ContremaitreError::ManifestParse(msg) => assert!(msg.contains("tool description YAML")),
        other => panic!("expected ManifestParse, got: {other}"),
    }
}

#[test]
fn test_parse_tool_yaml_empty_parameters_block_allowed() {
    // Missing `parameters` key is valid — default empty HashMap.
    let yaml = "description: Has no params\n";
    let overlay = parse_tool_yaml(yaml).expect("parse");
    assert_eq!(overlay.parameters.len(), 0);
}

// ── Manifest tools / optional-section tests ────────────────────────────

#[test]
fn test_parse_manifest_with_tools() {
    let json = r#"{
        "version": 5,
        "prompts": { "system": {}, "coaches": {} },
        "tools": {
            "analyze_activity": {
                "path": "tools/analyze_activity.yaml",
                "sha256": "deadbeef"
            },
            "get_activities": {
                "path": "tools/get_activities.yaml",
                "sha256": "cafebabe"
            }
        }
    }"#;

    let manifest = parse_manifest(json).expect("valid manifest");
    assert_eq!(manifest.version, 5);
    assert_eq!(manifest.tools.0.len(), 2);

    let analyze = &manifest.tools.0["analyze_activity"];
    assert_eq!(analyze.path, "tools/analyze_activity.yaml");
    assert_eq!(analyze.sha256, "deadbeef");
}

#[test]
fn test_parse_manifest_without_tools_section() {
    // The tools, evidence, config, and strings sections are all optional
    // and default to empty when omitted from the JSON payload.
    let json = r#"{
        "version": 5,
        "prompts": { "system": {}, "coaches": {} }
    }"#;

    let manifest = parse_manifest(json).expect("valid manifest");
    assert_eq!(manifest.version, 5);
    assert!(manifest.tools.0.is_empty());
}

// ── ToolDescriptionRegistry tests ──────────────────────────────────────

fn make_overlay(desc: &str) -> ToolDescriptionOverlay {
    ToolDescriptionOverlay {
        description: Some(desc.to_owned()),
        parameters: HashMap::new(),
    }
}

#[test]
fn test_tool_description_registry_new_is_empty() {
    let registry = ToolDescriptionRegistry::new();
    assert_eq!(registry.count(), 0);
    assert!(registry.get_overlay("analyze_activity").is_none());
}

#[test]
fn test_tool_description_registry_update_all_and_get() {
    let registry = ToolDescriptionRegistry::new();
    registry.update_all(vec![fetched(
        "analyze_activity".to_owned(),
        make_overlay("Analyze a single activity"),
        "sha1".to_owned(),
    )]);
    assert_eq!(registry.count(), 1);

    let overlay = registry.get_overlay("analyze_activity").expect("present");
    assert_eq!(
        overlay.description.as_deref(),
        Some("Analyze a single activity")
    );
    assert_eq!(registry.sha256("analyze_activity").as_deref(), Some("sha1"));
}

#[test]
fn test_tool_description_registry_update_all_replaces_existing() {
    let registry = ToolDescriptionRegistry::new();
    registry.update_all(vec![fetched(
        "foo".to_owned(),
        make_overlay("v1"),
        "sha_v1".to_owned(),
    )]);
    registry.update_all(vec![fetched(
        "foo".to_owned(),
        make_overlay("v2"),
        "sha_v2".to_owned(),
    )]);

    assert_eq!(registry.count(), 1);
    assert_eq!(
        registry.get_overlay("foo").unwrap().description.as_deref(),
        Some("v2")
    );
    assert_eq!(registry.sha256("foo").as_deref(), Some("sha_v2"));
}

#[test]
fn test_tool_description_registry_remove() {
    let registry = ToolDescriptionRegistry::new();
    registry.update_all(vec![fetched(
        "foo".to_owned(),
        make_overlay("desc"),
        "sha".to_owned(),
    )]);
    assert!(registry.remove("foo"));
    assert!(!registry.remove("foo"));
    assert_eq!(registry.count(), 0);
}

#[test]
fn test_tool_description_registry_list_returns_all_entries() {
    let registry = ToolDescriptionRegistry::new();
    registry.update_all(vec![fetched(
        "a".to_owned(),
        make_overlay("a"),
        "sha_a".to_owned(),
    )]);
    registry.update_all(vec![fetched(
        "b".to_owned(),
        make_overlay("b"),
        "sha_b".to_owned(),
    )]);

    let mut names: Vec<String> = registry.list().into_iter().map(|(n, _)| n).collect();
    names.sort();
    assert_eq!(names, vec!["a".to_owned(), "b".to_owned()]);
}

#[test]
fn test_tool_description_registry_entries_marked_contremaitre_source() {
    let registry = ToolDescriptionRegistry::new();
    registry.update_all(vec![fetched(
        "foo".to_owned(),
        make_overlay("desc"),
        "sha".to_owned(),
    )]);
    let entries = registry.list();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].1.source, PromptSource::Contremaitre);
}

// ── Tool description coverage / drift detection ────────────────────────

/// Canonical list of MCP tool names that must have an overlay in
/// dravr-contremaitre (`tools/<name>.yaml` + manifest entry).
///
/// When you add a new tool:
///   1. Add `tools/<tool_name>.yaml` to dravr-contremaitre
///   2. Update dravr-contremaitre's `manifest.json` (tools section)
///   3. Add the tool name here
///
/// When you remove a tool: delete it here and from dravr-contremaitre.
const EXPECTED_TOOLS: &[&str] = &[
    "activate_agent",
    "admin_assign_agent",
    "admin_create_system_agent",
    "admin_delete_system_agent",
    "admin_get_system_agent",
    "admin_impersonate_end",
    "admin_impersonate_start",
    "admin_list_agent_assignments",
    "admin_list_system_agents",
    "admin_unassign_agent",
    "admin_update_system_agent",
    "analyze_activity",
    "analyze_goal_feasibility",
    "analyze_meal_nutrition",
    "analyze_performance_trends",
    "analyze_sleep_quality",
    "analyze_training_load",
    "analyze_weather_impact",
    "answer_privately",
    "browse_agent_store",
    "calculate_daily_nutrition",
    "calculate_fitness_score",
    "calculate_metrics",
    "calculate_personalized_zones",
    "calculate_recovery_score",
    "commitment_cancel",
    "commitment_create",
    "compare_activities",
    "compose_route",
    "compute_training_history",
    "connect_provider",
    "create_agent",
    "deactivate_agent",
    "delete_agent",
    "delete_fitness_config",
    "delete_recipe",
    "delete_routine",
    "detect_patterns",
    "disconnect_provider",
    "discover_routes",
    "estimate_lactate_thresholds",
    "estimate_vo2max",
    "export_dossier",
    "export_intervals",
    "export_latest_snapshot",
    "export_routes",
    "extract_activity_streams",
    "forget_playbook",
    "generate_recommendations",
    "get_active_agent",
    "get_activities",
    "get_activity_intelligence",
    "get_agent",
    "get_athlete",
    "get_configuration_catalog",
    "get_configuration_profiles",
    "get_connection_status",
    "get_data_freshness",
    "get_fitness_config",
    "get_food_details",
    "get_group_member_activities",
    "get_group_member_plan_status",
    "get_health_records",
    "get_health_snapshots",
    "get_heart_rate_series",
    "get_nutrient_timing",
    "get_planned_workouts",
    "get_provider_roster",
    "get_recipe",
    "get_recipe_constraints",
    "get_recovery_metrics",
    "get_roster_overview",
    "get_routine_findings",
    "get_segment_history",
    "get_sleep_sessions",
    "get_stats",
    "get_stretching_exercise",
    "get_training_history",
    "get_training_plan",
    "get_user_configuration",
    "get_weather_forecast",
    "get_yoga_pose",
    "hide_agent",
    "import_activities",
    "import_provider_thresholds",
    "install_agent_from_store",
    "list_agents",
    "list_coaching_playbooks",
    "list_data_sources",
    "list_fitness_configs",
    "list_hidden_agents",
    "list_recipes",
    "list_routines",
    "list_stretching_exercises",
    "list_workout_templates",
    "list_yoga_poses",
    "name_place",
    "optimize_sleep_schedule",
    "predict_performance",
    "prescribe_workout",
    "propose_athlete_link",
    "propose_health_records",
    "publish_training_plan",
    "push_training_plan",
    "query_activities",
    "recall_user_memory",
    "recommend_plan_flavour",
    "record_session_done",
    "refresh_provider_data",
    "remember_fact",
    "save_recipe",
    "save_training_plan",
    "save_workout_to_library",
    "search_agent_store",
    "search_agents",
    "search_food",
    "search_recipes",
    "set_fitness_config",
    "set_goal",
    "set_physiology",
    "set_preferred_calendar",
    "set_routine_state",
    "show_agent",
    "suggest_goals",
    "suggest_rest_day",
    "suggest_stretches_for_activity",
    "suggest_yoga_sequence",
    "toggle_agent_favorite",
    "track_progress",
    "track_sleep_trends",
    "update_agent",
    "update_user_configuration",
    "validate_configuration",
    "validate_recipe",
    "verify_claim",
    "withdraw_prescribed_workout",
];

/// Recursively collect every file path under `dir`. Pulled out of the
/// extractor so `clippy::items_after_statements` (pedantic) doesn't fire on
/// a nested item declaration following local `let` bindings.
fn collect_rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).expect("read implementations dir") {
        let entry = entry.expect("dir entry");
        let path = entry.path();
        if path.is_dir() {
            collect_rs_files(&path, out);
        } else {
            out.push(path);
        }
    }
}

/// Extract tool names from each tool's `McpTool::definition` body in all `.rs`
/// files under the given directory (recursive).
///
/// A scan of the tool sources on purpose, not a question put to the registry.
/// Registration is feature-gated per category, so the registry of any one
/// build holds a subset; the contremaitre catalogue has to describe every tool
/// that can be compiled in, and the declarations are the only list of those.
///
/// Every `McpTool` impl declares its name as the first argument to the
/// `tool_definition("<name>", ...)` helper (see
/// `pierre_tool_runtime::conversions::tool_definition`), so the registered tool
/// name is exactly that first string literal. The name may sit on the same line
/// as the call or on the following line, so `\s*` (which matches newlines)
/// bridges the gap between `(` and the literal.
fn extract_tool_names_from_source(dir: &Path) -> HashSet<String> {
    let re = regex::Regex::new(r#"tool_definition\(\s*"([a-z_][a-z0-9_]*)""#).expect("valid regex");

    let mut files = Vec::new();
    collect_rs_files(dir, &mut files);

    let mut names = HashSet::new();
    for path in files {
        if path.extension().and_then(|e| e.to_str()) != Some("rs") {
            continue;
        }
        // NOTE: mod.rs files are scanned (unlike the pre-#13 version) because
        // post-decomp some categories — analytics, sleep, recipes — host
        // their McpTool impls in `<category>/mod.rs`. Skipping them missed
        // AnalyzeActivityTool, CompareActivitiesTool, etc. entirely.
        let source = fs::read_to_string(&path).expect("read rust source");
        for cap in re.captures_iter(&source) {
            names.insert(cap[1].to_owned());
        }
    }
    names
}

#[test]
fn test_expected_tools_matches_rust_source() {
    // Drift guard: the EXPECTED_TOOLS list must stay in sync with the actual
    // tools registered in pierre-server. If this fails, either:
    //   - A new tool was added: update EXPECTED_TOOLS and add a YAML to dravr-contremaitre
    //   - A tool was removed: delete from EXPECTED_TOOLS and from dravr-contremaitre
    // Tool impls live in two places post-#8/#13 reorganization:
    //   1. `pierre-tool-runtime/src/implementations/` — the bulk (analytics,
    //      data, sleep, recipes, agents, mobility, goals, nutrition,
    //      configuration, admin, memory, fitness_config, store, sync, etc.)
    //   2. `pierre-server/src/tools/implementations/` — endurance_*.rs tools
    //      that stayed in pierre-server because of cross-crate coupling
    //      (export_dossier, export_intervals, export_latest_snapshot,
    //      export_routes, extract_activity_streams, compute_training_history,
    //      get_training_history).
    let runtime_dir = Path::new("../pierre-tool-runtime/src/implementations");
    let server_dir = Path::new("src/tools/implementations");
    let mut found = extract_tool_names_from_source(runtime_dir);
    found.extend(extract_tool_names_from_source(server_dir));
    let expected: HashSet<String> = EXPECTED_TOOLS.iter().map(|s| (*s).to_owned()).collect();

    let missing_from_list: Vec<_> = found.difference(&expected).cloned().collect();
    let stale_in_list: Vec<_> = expected.difference(&found).cloned().collect();

    assert!(
        missing_from_list.is_empty() && stale_in_list.is_empty(),
        "EXPECTED_TOOLS is out of sync with src/tools/implementations.\n\
         New tools found in source (add to EXPECTED_TOOLS and to dravr-contremaitre): {missing_from_list:?}\n\
         Stale tools in EXPECTED_TOOLS (remove from list and from dravr-contremaitre): {stale_in_list:?}"
    );
}

/// The source scan above sees every tool that can be compiled in; it cannot
/// see a tool that is declared but never handed to `register_builtin_tools`.
/// The full build registers every category, so there the registry must hold
/// exactly the catalogue.
#[cfg(feature = "tools-all")]
#[test]
fn test_expected_tools_matches_the_full_registry() {
    use pierre_mcp_server::tools::registry_builtin::register_builtin_tools;
    use pierre_tool_runtime::registry::ToolRegistry;
    let mut registry = ToolRegistry::new();
    register_builtin_tools(&mut registry);
    let registered: HashSet<String> = registry
        .tool_names()
        .into_iter()
        .map(str::to_owned)
        .collect();
    let expected: HashSet<String> = EXPECTED_TOOLS.iter().map(|s| (*s).to_owned()).collect();
    let declared_not_registered: Vec<_> = expected.difference(&registered).collect();
    let registered_not_listed: Vec<_> = registered.difference(&expected).collect();
    assert!(
        declared_not_registered.is_empty() && registered_not_listed.is_empty(),
        "the full registry and EXPECTED_TOOLS disagree.\n\
         Declared but never registered: {declared_not_registered:?}\n\
         Registered but not in EXPECTED_TOOLS: {registered_not_listed:?}"
    );
}

#[test]
fn test_expected_tools_list_has_no_duplicates() {
    let unique: HashSet<&str> = EXPECTED_TOOLS.iter().copied().collect();
    assert_eq!(
        unique.len(),
        EXPECTED_TOOLS.len(),
        "EXPECTED_TOOLS contains duplicates"
    );
}

#[test]
fn test_expected_tools_list_is_sorted() {
    let mut sorted = EXPECTED_TOOLS.to_vec();
    sorted.sort_unstable();
    assert_eq!(
        sorted.as_slice(),
        EXPECTED_TOOLS,
        "EXPECTED_TOOLS must stay alphabetically sorted for stable diffs"
    );
}

// ── Messaging-strings registry tests ──────────────────────────────────

#[test]
fn test_messaging_registry_seeds_all_compiled_locales() {
    // After the 2026-04-18 rollout the registry ships FR/EN/ES/DE/PT
    // defaults for every key — pin those two shapes (keys × locales) so
    // a future accidental drop from the COMPILED_IN table fails here.
    let reg = MessagingStringsRegistry::new();
    let key_count = reg.key_count();
    let entry_count = reg.entry_count();
    assert!(
        key_count >= 6,
        "registry lost keys: expected >= 6, got {key_count}"
    );
    assert_eq!(
        entry_count,
        key_count * 5,
        "every registered key must ship FR/EN/ES/DE/PT (5 locales)"
    );
    assert!(reg.get(KEY_EMPTY_REPLY, "fr").contains("réponse"));
    assert!(reg.get(KEY_EMPTY_REPLY, "en").contains("reply"));
    let fallback_fr = reg.get(KEY_VERIFICATION_BLOCK_FALLBACK, "fr");
    let fallback_en = reg.get(KEY_VERIFICATION_BLOCK_FALLBACK, "en");
    assert!(!fallback_fr.is_empty() && !fallback_en.is_empty());
    assert_ne!(fallback_fr, fallback_en, "en must not fall back to fr");
}

#[test]
fn test_catalogue_ships_every_key_in_every_locale() {
    // The registry seeds from the five embedded translation.json files —
    // the whole catalogue, client chrome included — and every key must be
    // present in every locale, or an athlete in that locale reads French for
    // that one string. Tier 1b checks the files before a push; this is the
    // same invariant proven on the compiled registry in CI.
    let reg = MessagingStringsRegistry::new();
    let mut locales_by_key: HashMap<String, Vec<String>> = HashMap::new();
    for (key, locale, _) in reg.list() {
        locales_by_key.entry(key).or_default().push(locale);
    }
    assert!(
        locales_by_key.len() > 2_000,
        "the client corpus is part of the catalogue; got {} keys",
        locales_by_key.len()
    );
    for (key, locales) in &locales_by_key {
        let mut locales = locales.clone();
        locales.sort_unstable();
        let mut expected: Vec<String> = SUPPORTED_LOCALES.iter().map(|l| (*l).to_owned()).collect();
        expected.sort_unstable();
        assert_eq!(locales, expected, "{key} is not in every locale");
    }
    for locale in SUPPORTED_LOCALES {
        for key in [KEY_EMPTY_REPLY, KEY_HELP_FOOTER, KEY_GUARDIAN_DENIED] {
            assert!(
                !reg.get(key, locale).trim().is_empty(),
                "{key} empty in {locale}"
            );
        }
        assert!(
            !reg.get("common.cancel", locale).trim().is_empty(),
            "a client-rendered key is served too ({locale})"
        );
    }
}

#[test]
fn test_group_role_labels_are_localized() {
    // The `/group` and `/group members` replies render the member's role
    // through the registry so it matches the surrounding locale instead of
    // leaking the raw English enum value (`owner`/`admin`/`member`) into an
    // otherwise-translated message. `/group members` also labels the group's
    // AI agent and its human coach, who hold no membership role. Pin the FR
    // labels and assert each label resolves in every compiled locale.
    let reg = MessagingStringsRegistry::new();

    assert_eq!(reg.get(KEY_GROUP_ROLE_OWNER, "fr"), "propriétaire");
    assert_eq!(reg.get(KEY_GROUP_ROLE_ADMIN, "fr"), "admin");
    assert_eq!(reg.get(KEY_GROUP_ROLE_MEMBER, "fr"), "membre");
    assert_eq!(reg.get(KEY_GROUP_ROLE_AGENT, "fr"), "agent IA");
    assert_eq!(reg.get(KEY_GROUP_ROLE_COACH, "fr"), "coach");
    assert_eq!(reg.get(KEY_GROUP_ROLE_OWNER, "en"), "owner");
    assert_eq!(reg.get(KEY_GROUP_ROLE_AGENT, "en"), "AI agent");
    assert_eq!(reg.get(KEY_GROUP_ROLE_COACH, "pt"), "treinador");

    for locale in ["fr", "en", "es", "de", "pt"] {
        for key in [
            KEY_GROUP_ROLE_OWNER,
            KEY_GROUP_ROLE_ADMIN,
            KEY_GROUP_ROLE_MEMBER,
            KEY_GROUP_ROLE_AGENT,
            KEY_GROUP_ROLE_COACH,
        ] {
            assert!(
                !reg.get(key, locale).is_empty(),
                "role label {key} missing for locale {locale}"
            );
        }
    }
}

#[test]
fn test_messaging_registry_locale_fallback_to_default_locale() {
    // A locale with no entry falls back to DEFAULT_LOCALE ("fr"). German is a
    // compiled-in locale now, so probe with an unassigned BCP-47 short code.
    let reg = MessagingStringsRegistry::new();
    assert_eq!(
        reg.get(KEY_EMPTY_REPLY, "zz"),
        reg.get(KEY_EMPTY_REPLY, "fr"),
        "unknown locale should fall back to DEFAULT_LOCALE content"
    );
}

#[test]
fn test_messaging_registry_unknown_key_falls_back_to_empty_string() {
    let reg = MessagingStringsRegistry::new();
    assert_eq!(reg.get("messaging.does_not_exist", "fr"), "");
    assert_eq!(reg.get("messaging.does_not_exist", "en"), "");
}

#[test]
fn test_messaging_registry_update_replaces_compiled_in_entry() {
    let reg = MessagingStringsRegistry::new();
    let english_before = reg.get(KEY_EMPTY_REPLY, "en");
    let new_content = "replaced".to_owned();
    let sha = compute_sha256(new_content.as_bytes());
    reg.update(KEY_EMPTY_REPLY, "fr", new_content.clone(), sha.clone());
    assert_eq!(reg.get(KEY_EMPTY_REPLY, "fr"), new_content);
    assert_eq!(
        reg.sha256(KEY_EMPTY_REPLY, "fr").as_deref(),
        Some(sha.as_str())
    );
    // English entry for the same key must stay untouched.
    assert_eq!(reg.get(KEY_EMPTY_REPLY, "en"), english_before);
}

#[test]
fn test_messaging_registry_update_adds_new_locale() {
    // Spanish is compiled in now, so exercise the grow-path with an unseeded
    // locale ("ja") to prove update() wires a fresh (key, locale) into the
    // registry instead of replacing an existing entry.
    let reg = MessagingStringsRegistry::new();
    let before = reg.entry_count();
    let japanese = "こんにちは".to_owned();
    let sha = compute_sha256(japanese.as_bytes());
    reg.update(KEY_EMPTY_REPLY, "ja", japanese.clone(), sha);
    assert_eq!(reg.get(KEY_EMPTY_REPLY, "ja"), japanese);
    assert_eq!(
        reg.entry_count(),
        before + 1,
        "adding a new locale should grow the total entry count by one"
    );
}

#[test]
fn test_format_template_substitutes_positional_args() {
    assert_eq!(format_template("ref: {0}", &["abc12345"]), "ref: abc12345");
    assert_eq!(
        format_template("{0} claim(s), {1} total", &["3", "7"]),
        "3 claim(s), 7 total"
    );
}

#[test]
fn test_format_template_preserves_unmatched_placeholders() {
    assert_eq!(
        format_template("{0} and {1}", &["only-one"]),
        "only-one and {1}"
    );
}

#[test]
fn test_format_template_preserves_non_placeholder_braces() {
    assert_eq!(
        format_template("JSON: {\"k\": \"v\"}", &[]),
        "JSON: {\"k\": \"v\"}"
    );
}

#[test]
fn test_format_template_handles_empty_args_with_placeholder() {
    assert_eq!(format_template("ref: {0}", &[]), "ref: {0}");
}

#[test]
fn test_warn_suffix_is_localized_header_for_flagged_claims() {
    // Commit 6c7ee01a dropped the opaque "{0} affirmation(s)" tail and made
    // KEY_VERIFICATION_WARN_SUFFIX a header line for a bulleted list of the
    // specific claims the verifier could not back up. The header takes no
    // positional args; verification.rs appends each flagged claim as a
    // bullet beneath it.
    let reg = MessagingStringsRegistry::new();
    let fr = reg.get(KEY_VERIFICATION_WARN_SUFFIX, "fr");
    assert!(fr.starts_with("⚠️"));
    assert!(fr.contains("affirmation"));

    let en = reg.get(KEY_VERIFICATION_WARN_SUFFIX, "en");
    assert!(en.starts_with("⚠️"));
    assert!(en.contains("claim"));
}

// ── system_prompt_content_is_valid (Layer 1: load-time placeholder gate) ───
//
// Reproduces the persona-MVP regression: contremaitre's `pierre_system.md`
// fell behind platform between 2026-04-30 and 2026-05-01, dropping the
// `{{COACHING_PERSONA_RULES}}` placeholder. With no validator the registry
// silently accepted the stale content and the runtime substitution
// downstream became a no-op. These tests pin the new contract: a system
// prompt missing any required placeholder is REJECTED at load time.

#[test]
fn test_validator_accepts_pierre_system_with_all_placeholders() {
    let content = "preamble {{SCOPE_REFUSAL}} body {{CAPABILITY_REFUSAL}} \
                   carve {{COACH_SCOPE_CARVE_OUT}} persona {{COACHING_PERSONA_RULES}} \
                   today {{CURRENT_DATE}} end";
    assert!(system_prompt_content_is_valid(
        "pierre_system",
        "prompts/system/pierre_system.md",
        content
    ));
}

#[test]
fn test_validator_accepts_pierre_system_without_persona_placeholder() {
    // The persona slot moved to platform_contract (2026-09-01): a bound
    // agent replaces the pierre_system voice layer wholesale, so requiring
    // the slot here is what silently dropped persona steering on agent
    // turns. pierre_system carries no required placeholders anymore.
    let content = "preamble {{SCOPE_REFUSAL}} body {{CAPABILITY_REFUSAL}} \
                   carve {{COACH_SCOPE_CARVE_OUT}} no-persona-section end";
    assert!(system_prompt_content_is_valid(
        "pierre_system",
        "prompts/system/pierre_system.md",
        content
    ));
}

#[test]
fn test_validator_rejects_platform_contract_missing_persona_placeholder() {
    // The guard the pierre_system requirement used to provide lives on the
    // contract now — a synced platform_contract that drops the persona slot
    // must be refused or persona substitution silently no-ops everywhere.
    let content = "contract {{SCOPE_REFUSAL}} {{CAPABILITY_REFUSAL}} \
                   {{COACH_SCOPE_CARVE_OUT}} {{CURRENT_DATE}} no-persona-slot";
    assert!(!system_prompt_content_is_valid(
        "platform_contract",
        "prompts/system/platform_contract.md",
        content
    ));
}

#[test]
fn test_validator_accepts_unknown_keys_without_requirements() {
    // Keys absent from the placeholder schema have no requirements —
    // their content is acceptable as-is. agent_generation has no
    // declared placeholders.
    assert!(system_prompt_content_is_valid(
        "coach_generation",
        "prompts/system/coach_generation.md",
        "any content at all, no placeholders required"
    ));
    assert!(system_prompt_content_is_valid(
        "completely_unknown_key",
        "whatever/path.md",
        ""
    ));
}

#[test]
fn test_validator_rejects_platform_contract_when_content_is_empty() {
    // Edge case: empty content trivially fails every required-placeholder
    // check. Pinned on platform_contract — pierre_system has no required
    // placeholders since the persona slot moved to the contract, so an
    // empty voice layer passes this particular gate.
    assert!(!system_prompt_content_is_valid(
        "platform_contract",
        "prompts/system/platform_contract.md",
        ""
    ));
}

#[test]
fn test_compiled_in_pierre_system_passes_its_own_validator() {
    // The compiled-in PIERRE_SYSTEM_PROMPT must always satisfy its declared
    // placeholder schema — this guards against a developer dropping a
    // placeholder from the source markdown without updating the schema.
    let registry = PromptRegistry::new();
    let content = registry.pierre_system_prompt();
    assert!(
        system_prompt_content_is_valid(
            "pierre_system",
            "prompts/system/pierre_system.md",
            &content
        ),
        "compiled-in pierre_system.md drifted from the declared placeholder schema"
    );
}

/// A fetched overlay for `update_all`.
fn fetched(tool_name: String, overlay: ToolDescriptionOverlay, sha256: String) -> FetchedOverlay {
    FetchedOverlay {
        tool_name,
        overlay,
        sha256,
    }
}

/// Property tests for the webhook signature check (carnet#1143): only the
/// HMAC of the exact body under a set secret is accepted.
mod signature_properties {
    use proptest::collection::vec;
    use proptest::prelude::*;
    use ring::hmac;

    use pierre_mcp_server::routes::contremaitre_webhook::verify_github_signature;

    fn sign(secret: &str, body: &[u8]) -> String {
        let key = hmac::Key::new(hmac::HMAC_SHA256, secret.as_bytes());
        format!("sha256={}", hex::encode(hmac::sign(&key, body).as_ref()))
    }

    proptest! {
        #[test]
        fn any_header_is_judged_without_panicking(
            secret in any::<String>(),
            signature in any::<String>(),
            body in vec(any::<u8>(), 0..256),
        ) {
            // A random header never carries the valid HMAC for this body.
            prop_assert!(verify_github_signature(&secret, &signature, &body).is_err());
        }

        #[test]
        fn the_body_signed_under_a_set_secret_is_accepted(
            secret in "[!-~]{1,40}",
            body in vec(any::<u8>(), 0..256),
        ) {
            prop_assert!(verify_github_signature(&secret, &sign(&secret, &body), &body).is_ok());
        }

        #[test]
        fn a_changed_body_is_refused(
            secret in "[!-~]{1,40}",
            body in vec(any::<u8>(), 1..256),
            at in any::<usize>(),
            flip in 1_u8..=255,
        ) {
            let signature = sign(&secret, &body);
            let mut tampered = body;
            let index = at % tampered.len();
            tampered[index] ^= flip;
            prop_assert!(verify_github_signature(&secret, &signature, &tampered).is_err());
        }

        #[test]
        fn a_signature_under_another_secret_is_refused(
            secret in "[!-~]{1,40}",
            other in "[!-~]{1,40}",
            body in vec(any::<u8>(), 0..256),
        ) {
            prop_assume!(secret != other);
            prop_assert!(verify_github_signature(&secret, &sign(&other, &body), &body).is_err());
        }

        #[test]
        fn a_blank_secret_accepts_nothing(
            secret in "[ \t\r\n]{0,4}",
            body in vec(any::<u8>(), 0..64),
        ) {
            prop_assert!(verify_github_signature(&secret, &sign(&secret, &body), &body).is_err());
        }
    }
}
