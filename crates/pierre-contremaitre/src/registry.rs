// ABOUTME: In-memory prompt registry with compiled-in fallback for system prompts
// ABOUTME: Thread-safe via RwLock, hot-swappable entries for webhook-driven updates
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use std::collections::HashMap;
use std::fmt;
use std::sync::{PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};

use dravr_tronc::dates::Timestamp;
use pierre_core::models::CoachingPersona;

use super::messaging_strings::DEFAULT_LOCALE;
use pierre_llm::prompts::{
    get_coaching_persona_prompt, ADVICE_EXTRACTION_PROMPT, AGENT_GENERATION_PROMPT,
    AGENT_RERANK_PROMPT, CALENDAR_CONTEXT_PROMPT, CAPABILITY_RETRY_PROMPT, CASUAL_PERSONA_PROMPT,
    CLAIM_JUDGE_PROMPT, CLEAN_ROOM_WRITE_PROMPT, COACH_PERSONA_PROMPT, CONVERSATION_SUMMARY_PROMPT,
    ENTHUSIAST_PERSONA_PROMPT, INSIGHT_GENERATION_PROMPT, INSIGHT_VALIDATION_PROMPT,
    LANGUAGE_CLASSIFICATION_PROMPT, MCP_SERVER_INSTRUCTIONS_PROMPT, MEMORY_EXTRACTION_PROMPT,
    MESSAGING_CONTEXT_PROMPT, OUTCOME_JUDGE_PROMPT, PEER_CLAIM_VERIFIER_PROMPT,
    PERSONA_STYLE_EDITOR_PROMPT, PIERRE_SYSTEM_PROMPT, PLATFORM_CONTRACT_PROMPT,
    POWER_ATHLETE_PERSONA_PROMPT, PROGRESSION_GUARDRAILS_PROMPT, TOOL_DISCIPLINE_MESSAGING_PROMPT,
    TOOL_DISCIPLINE_PROMPT, TOOL_DISCIPLINE_SHARED_PROMPT, VISUAL_BLOCKS_PROMPT,
};

/// Origin of a prompt entry in the registry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptSource {
    /// Loaded from compiled-in `include_str!()` constants (fallback)
    CompiledIn,
    /// Loaded from the dravr-contremaitre GitHub repository
    Contremaitre,
}

/// A single prompt stored in the registry.
#[derive(Debug, Clone)]
pub struct PromptEntry {
    /// The prompt content
    pub content: String,
    /// SHA-256 hex digest of the content
    pub sha256: String,
    /// Where this prompt was loaded from
    pub source: PromptSource,
    /// When this entry was loaded or last updated
    pub loaded_at: Timestamp,
}

/// Statistics about the current state of the registry.
#[derive(Debug, Clone)]
pub struct RegistryStats {
    /// Number of system prompts
    pub system_count: usize,
    /// Number of agent prompts
    pub agent_count: usize,
    /// Number of coaching-persona output-format blocks
    pub persona_count: usize,
    /// Number loaded from compiled-in constants
    pub compiled_in_count: usize,
    /// Number loaded from contremaitre
    pub contremaitre_count: usize,
}

impl fmt::Display for RegistryStats {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} system + {} coaches + {} personas ({} compiled-in, {} contremaitre)",
            self.system_count,
            self.agent_count,
            self.persona_count,
            self.compiled_in_count,
            self.contremaitre_count
        )
    }
}

/// Thread-safe in-memory registry for system prompts and agent personas.
///
/// Initialized with compiled-in defaults from `pierre-llm`. Entries are
/// replaced when the contremaitre sync loads newer versions from GitHub.
/// All getter methods return owned `String` values cloned from the registry.
#[derive(Debug)]
pub struct PromptRegistry {
    system: RwLock<HashMap<String, PromptEntry>>,
    /// Agent prompts keyed by slug → locale → entry. The outer map is keyed
    /// by canonical agent slug; the inner map by BCP-47 locale (e.g., `en`,
    /// `fr`). Each locale carries its own SHA-256 so the sync layer can hot
    /// reload a single translation without touching its siblings.
    agents: RwLock<HashMap<String, HashMap<String, PromptEntry>>>,
    /// Coaching-persona output-format blocks keyed by `snake_case` enum
    /// slug (`casual`, `enthusiast`, `power_athlete`, `agent`).
    /// Substituted into `pierre_system.md` at chat-pipeline assembly time
    /// via `{{COACHING_PERSONA_RULES}}`. Initialized with the compiled-in
    /// `include_str!()` blocks from `pierre-llm` so chat works before the
    /// first contremaitre sync completes; replaced by the registry path
    /// the moment a contremaitre sync lands a newer version.
    personas: RwLock<HashMap<String, PromptEntry>>,
}

/// Every system prompt the contremaitre manifest declares, with the content
/// compiled into this binary. [`PromptRegistry::new`] seeds the registry from
/// it and the lookup fallback reads it, so the two cannot list different keys.
const COMPILED_IN_SYSTEM_PROMPTS: &[(&str, &str)] = &[
    ("pierre_system", PIERRE_SYSTEM_PROMPT),
    ("platform_contract", PLATFORM_CONTRACT_PROMPT),
    ("coach_generation", AGENT_GENERATION_PROMPT),
    ("messaging_context", MESSAGING_CONTEXT_PROMPT),
    ("tool_discipline", TOOL_DISCIPLINE_PROMPT),
    (
        "tool_discipline_messaging",
        TOOL_DISCIPLINE_MESSAGING_PROMPT,
    ),
    ("tool_discipline_shared", TOOL_DISCIPLINE_SHARED_PROMPT),
    ("memory_extraction", MEMORY_EXTRACTION_PROMPT),
    ("progression_guardrails", PROGRESSION_GUARDRAILS_PROMPT),
    ("visual_blocks", VISUAL_BLOCKS_PROMPT),
    ("insight_generation", INSIGHT_GENERATION_PROMPT),
    ("insight_validation", INSIGHT_VALIDATION_PROMPT),
    ("conversation_summary", CONVERSATION_SUMMARY_PROMPT),
    ("agent_rerank", AGENT_RERANK_PROMPT),
    ("advice_extraction", ADVICE_EXTRACTION_PROMPT),
    ("outcome_judge", OUTCOME_JUDGE_PROMPT),
    ("claim_judge", CLAIM_JUDGE_PROMPT),
    ("mcp_server_instructions", MCP_SERVER_INSTRUCTIONS_PROMPT),
    ("persona_style_editor", PERSONA_STYLE_EDITOR_PROMPT),
    ("language_classification", LANGUAGE_CLASSIFICATION_PROMPT),
    ("peer_claim_verifier", PEER_CLAIM_VERIFIER_PROMPT),
    ("capability_retry", CAPABILITY_RETRY_PROMPT),
    ("clean_room_write", CLEAN_ROOM_WRITE_PROMPT),
    ("calendar_context", CALENDAR_CONTEXT_PROMPT),
];

impl PromptRegistry {
    /// Create a new registry populated with all compiled-in system prompts.
    #[must_use]
    pub fn new() -> Self {
        let now = Timestamp::now();
        let mut system = HashMap::new();

        // One entry per system prompt the contremaitre manifest declares. A
        // key missing here is a key with no cold-start content and no entry in
        // the admin listing, and its document only reaches a running binary
        // through a compiled-in constant read at the call site — a rev bump
        // plus a redeploy, while its siblings hot-reload in about a minute.
        // `test_new_registry_has_all_system_prompts` pins the two sets
        // together.
        for (key, content) in COMPILED_IN_SYSTEM_PROMPTS {
            let sha256 = super::manifest::compute_sha256(content.as_bytes());
            system.insert(
                (*key).to_owned(),
                PromptEntry {
                    content: (*content).to_owned(),
                    sha256,
                    source: PromptSource::CompiledIn,
                    loaded_at: now,
                },
            );
        }

        let mut personas = HashMap::new();
        let compiled_in_personas: &[(&str, &str)] = &[
            ("casual", CASUAL_PERSONA_PROMPT),
            ("enthusiast", ENTHUSIAST_PERSONA_PROMPT),
            ("power_athlete", POWER_ATHLETE_PERSONA_PROMPT),
            ("coach", COACH_PERSONA_PROMPT),
        ];
        for (slug, content) in compiled_in_personas {
            let sha256 = super::manifest::compute_sha256(content.as_bytes());
            personas.insert(
                (*slug).to_owned(),
                PromptEntry {
                    content: (*content).to_owned(),
                    sha256,
                    source: PromptSource::CompiledIn,
                    loaded_at: now,
                },
            );
        }

        Self {
            system: RwLock::new(system),
            agents: RwLock::new(HashMap::new()),
            personas: RwLock::new(personas),
        }
    }

    // ── System prompt getters ──────────────────────────────────────────

    /// Get the main Pierre fitness assistant system prompt.
    pub fn pierre_system_prompt(&self) -> String {
        self.get_system_prompt("pierre_system")
    }

    /// Get the platform contract — injected on EVERY turn, agent-bound or
    /// not, because a bound agent replaces the Pierre system prompt.
    pub fn platform_contract_prompt(&self) -> String {
        self.get_system_prompt("platform_contract")
    }

    /// Get the agent generation prompt.
    pub fn agent_generation_prompt(&self) -> String {
        self.get_system_prompt("coach_generation")
    }

    /// Get the messaging context prompt.
    pub fn messaging_context_prompt(&self) -> String {
        self.get_system_prompt("messaging_context")
    }

    /// Get the mandatory tool-discipline prompt for non-messaging channels.
    pub fn tool_discipline_prompt(&self) -> String {
        self.get_system_prompt("tool_discipline")
    }

    /// Get the mandatory tool-discipline prompt for messaging channels.
    pub fn tool_discipline_messaging_prompt(&self) -> String {
        self.get_system_prompt("tool_discipline_messaging")
    }

    /// Get the tool-discipline rules shared by every surface.
    pub fn tool_discipline_shared_prompt(&self) -> String {
        self.get_system_prompt("tool_discipline_shared")
    }

    /// A surface's tool-discipline document with the shared rules appended.
    ///
    /// The two surface variants are mutually exclusive — assembly selects one,
    /// never both — so the shared half is the only part that would otherwise
    /// have to be written twice, and was: the same five sections lived in both
    /// documents and had already drifted apart.
    ///
    /// The shared rules go last because the surface half sets the terms they
    /// are read under: the messaging document forbids markdown fences and
    /// explains that `<tool_call>` blocks are stripped server-side, and the
    /// shared rules about narration and acronyms are read against that.
    ///
    /// An empty shared block yields the variant untouched rather than a
    /// trailing separator, so a registry that cannot resolve the key degrades
    /// to exactly the previous behaviour instead of corrupting the prompt.
    pub fn tool_discipline_with_shared_rules(&self, variant: &str) -> String {
        let shared = self.tool_discipline_shared_prompt();
        if shared.trim().is_empty() {
            return variant.to_owned();
        }
        format!("{variant}\n\n{shared}")
    }

    /// Get the memory extraction system prompt.
    pub fn memory_extraction_prompt(&self) -> String {
        self.get_system_prompt("memory_extraction")
    }

    /// Get the load-progression guardrails appended for load-prescribing
    /// agents.
    pub fn progression_guardrails_prompt(&self) -> String {
        self.get_system_prompt("progression_guardrails")
    }

    /// Get the inline-visual contract appended for agents with a `visuals:`
    /// grant on a channel that can render a block.
    ///
    /// This is the prose half only. The caller appends the bounds generated
    /// from the schema that validates the blocks, because transcribing those
    /// by hand is what drifted.
    pub fn visual_blocks_prompt(&self) -> String {
        self.get_system_prompt("visual_blocks")
    }

    /// Get the instructions for the conversation-compaction summary call.
    pub fn conversation_summary_prompt(&self) -> String {
        self.get_system_prompt("conversation_summary")
    }

    /// Get the instructions for the agent-rerank call.
    pub fn agent_rerank_prompt(&self) -> String {
        self.get_system_prompt("agent_rerank")
    }

    /// Get the instructions for the advice-extraction call.
    pub fn advice_extraction_prompt(&self) -> String {
        self.get_system_prompt("advice_extraction")
    }

    /// Get the instructions for the recommendation outcome-judge call.
    pub fn outcome_judge_prompt(&self) -> String {
        self.get_system_prompt("outcome_judge")
    }

    /// Get the instructions for the claim-verification judge call.
    pub fn claim_judge_prompt(&self) -> String {
        self.get_system_prompt("claim_judge")
    }

    /// Get the instructions for the call that names the language of an
    /// athlete's message, with `{{MESSAGE}}` left for the caller to fill.
    pub fn language_classification_prompt(&self) -> String {
        self.get_system_prompt("language_classification")
    }

    /// Get the instructions for the call that checks a group reply's claims
    /// about one peer, with `{{EVIDENCE}}`, `{{REPLY}}` and `{{PEER}}` left for
    /// the caller to fill.
    pub fn peer_claim_verifier_prompt(&self) -> String {
        self.get_system_prompt("peer_claim_verifier")
    }

    /// Get the instructions appended to the turn's system prompt for the one
    /// re-ask of a "no tool" answer given before the agent saw its whole tool
    /// list, with every tool loaded.
    pub fn capability_retry_prompt(&self) -> String {
        self.get_system_prompt("capability_retry")
    }

    /// Get the system prompt of the clean-room writer.
    ///
    /// It composes one held write apart from what its turn read of other
    /// members, with `{{WRITE_TOOL}}` and `{{TARGET}}` left for the caller to
    /// fill.
    pub fn clean_room_write_prompt(&self) -> String {
        self.get_system_prompt("clean_room_write")
    }

    /// Get the rules appended to the calendar message: how the agent uses
    /// the sender's calendars, sent only on a turn that has one.
    pub fn calendar_context_prompt(&self) -> String {
        self.get_system_prompt("calendar_context")
    }

    /// Get the instructions the MCP server advertises in `initialize`.
    pub fn mcp_server_instructions_prompt(&self) -> String {
        self.get_system_prompt("mcp_server_instructions")
    }

    /// Get the instructions for the persona style-editor rewrite, with
    /// `{{PERSONA}}` and `{{RULES}}` left for the caller to fill.
    pub fn persona_style_editor_prompt(&self) -> String {
        self.get_system_prompt("persona_style_editor")
    }

    // ── Generic accessors ──────────────────────────────────────────────

    /// Get a system prompt by key. [`Self::new`] seeds every key the manifest
    /// publishes, so the lookup hits; the compiled-in fallback covers a key
    /// published upstream that the seed table does not carry.
    fn get_system_prompt(&self, key: &str) -> String {
        let guard = self.read_system();
        guard.get(key).map_or_else(
            || {
                // Fallback to compiled-in constant
                Self::compiled_in_fallback(key).to_owned()
            },
            |e| e.content.clone(),
        )
    }

    /// Get an agent prompt by slug and locale. Returns `None` if the agent or
    /// the requested locale is not present in the registry. Callers wanting
    /// fallback behavior (e.g. fall back to `en`) must layer it on top.
    pub fn get_agent_prompt(&self, slug: &str, locale: &str) -> Option<String> {
        let guard = self.read_agents();
        guard
            .get(slug)
            .and_then(|locales| locales.get(locale))
            .map(|e| e.content.clone())
    }

    /// Get an agent prompt for `locale`, falling back to [`DEFAULT_LOCALE`].
    ///
    /// [`Self::get_agent_prompt`] is the raw accessor and stays exact; this is
    /// the layered one its doc invites a caller to build. The corpus ships each
    /// agent in every locale of `SUPPORTED_LOCALES` (carnet#1428), so the
    /// fallback covers a translation that has not synced yet or that one agent
    /// lacks. Without the second lookup that athlete missed the registry and
    /// fell through to the `agents.system_prompt` column — which the seeder
    /// fills with the `## Instructions` section alone, so the domain knowledge,
    /// alert taxonomy and success criteria all disappeared behind a single
    /// `warn!` (carnet#386).
    ///
    /// Serving the default locale's full markdown does not decide the reply's
    /// language: the turn-language block states that independently of which
    /// locale authored the persona text.
    pub fn agent_prompt_for_locale(&self, slug: &str, locale: &str) -> Option<String> {
        self.agent_entry_for_locale(slug, locale)
            .map(|(_, entry)| entry.content)
    }

    /// The entry a turn in `locale` is served and the locale it was written in,
    /// which differs from `locale` when the default locale stood in. The admin
    /// Prompts screen reads through it, so what it labels as shown is what a
    /// turn receives.
    pub fn agent_entry_for_locale(
        &self,
        slug: &str,
        locale: &str,
    ) -> Option<(String, PromptEntry)> {
        let guard = self.read_agents();
        let locales = guard.get(slug)?;
        [locale, DEFAULT_LOCALE].into_iter().find_map(|candidate| {
            locales
                .get(candidate)
                .map(|entry| (candidate.to_owned(), entry.clone()))
        })
    }

    /// Get the coaching-persona output-format block for `persona`.
    ///
    /// Returns the registry copy (which may have been hot-reloaded from
    /// contremaitre) when present, otherwise the compiled-in
    /// `include_str!()` content via [`get_coaching_persona_prompt`]. The
    /// chat-pipeline `interpolate_prompt_placeholders` stage substitutes
    /// the result into `{{COACHING_PERSONA_RULES}}`, so the persona
    /// contract is part of every assembled system prompt.
    ///
    /// Lookup is locale-aware: a contremaitre manifest may publish
    /// per-locale persona blocks under composite keys (`<slug>.<locale>`,
    /// e.g. `power_athlete.fr`) alongside the bare-slug English block.
    /// Resolution order: `<slug>.<locale>` → `<slug>` → compiled-in
    /// English fallback — so a locale without a translated block reads
    /// the English rules rather than nothing.
    pub fn coaching_persona_prompt(&self, persona: CoachingPersona, locale: &str) -> String {
        let guard = self.read_personas();
        let localized_key = format!("{}.{locale}", persona.as_str());
        if let Some(entry) = guard.get(&localized_key) {
            return entry.content.clone();
        }
        guard.get(persona.as_str()).map_or_else(
            || get_coaching_persona_prompt(persona).to_owned(),
            |entry| entry.content.clone(),
        )
    }

    // ── Mutators (called by sync) ──────────────────────────────────────

    /// Update or insert a system prompt in the registry.
    pub fn update_system_prompt(&self, key: &str, content: String, sha256: String) {
        let mut guard = self.write_system();
        guard.insert(
            key.to_owned(),
            PromptEntry {
                content,
                sha256,
                source: PromptSource::Contremaitre,
                loaded_at: Timestamp::now(),
            },
        );
    }

    /// Update or insert a single agent-locale prompt in the registry.
    pub fn update_agent_prompt(&self, slug: &str, locale: &str, content: String, sha256: String) {
        let mut guard = self.write_agents();
        guard.entry(slug.to_owned()).or_default().insert(
            locale.to_owned(),
            PromptEntry {
                content,
                sha256,
                source: PromptSource::Contremaitre,
                loaded_at: Timestamp::now(),
            },
        );
    }

    /// Update or insert a coaching-persona output-format block. Called by
    /// the contremaitre sync engine when manifest delta or webhook lists
    /// `prompts/personas/<slug>.md` as changed.
    pub fn update_coaching_persona_prompt(&self, slug: &str, content: String, sha256: String) {
        let mut guard = self.write_personas();
        guard.insert(
            slug.to_owned(),
            PromptEntry {
                content,
                sha256,
                source: PromptSource::Contremaitre,
                loaded_at: Timestamp::now(),
            },
        );
    }

    // ── Listing / diagnostics ──────────────────────────────────────────

    /// List all system prompts with their metadata.
    pub fn list_system(&self) -> Vec<(String, PromptEntry)> {
        let guard = self.read_system();
        guard.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
    }

    /// List every agent-locale entry with its metadata. The returned tuple is
    /// `(slug, locale, entry)`; iterate or filter on the caller side.
    pub fn list_agents(&self) -> Vec<(String, String, PromptEntry)> {
        let guard = self.read_agents();
        guard
            .iter()
            .flat_map(|(slug, locales)| {
                locales
                    .iter()
                    .map(move |(locale, entry)| (slug.clone(), locale.clone(), entry.clone()))
            })
            .collect()
    }

    /// Get the current SHA-256 hash for a system prompt.
    pub fn system_prompt_sha256(&self, key: &str) -> Option<String> {
        let guard = self.read_system();
        guard.get(key).map(|e| e.sha256.clone())
    }

    /// Get the current SHA-256 hash for an agent prompt at the given locale.
    pub fn agent_prompt_sha256(&self, slug: &str, locale: &str) -> Option<String> {
        let guard = self.read_agents();
        guard
            .get(slug)
            .and_then(|locales| locales.get(locale))
            .map(|e| e.sha256.clone())
    }

    /// Get the current SHA-256 hash for a coaching-persona block, or
    /// `None` if the slug isn't in the registry. Used by the sync engine
    /// to skip downloads when the manifest entry already matches.
    pub fn coaching_persona_sha256(&self, slug: &str) -> Option<String> {
        let guard = self.read_personas();
        guard.get(slug).map(|entry| entry.sha256.clone())
    }

    /// Get registry statistics for diagnostics. `agent_count` counts every
    /// per-locale entry (so an agent with both `en` and `fr` contributes 2).
    pub fn stats(&self) -> RegistryStats {
        let system = self.read_system();
        let agents = self.read_agents();
        let personas = self.read_personas();

        let agent_entries: Vec<PromptEntry> =
            agents.values().flat_map(HashMap::values).cloned().collect();

        let compiled_in = system
            .values()
            .filter(|e| e.source == PromptSource::CompiledIn)
            .count()
            + agent_entries
                .iter()
                .filter(|e| e.source == PromptSource::CompiledIn)
                .count()
            + personas
                .values()
                .filter(|e| e.source == PromptSource::CompiledIn)
                .count();

        let contremaitre = system
            .values()
            .filter(|e| e.source == PromptSource::Contremaitre)
            .count()
            + agent_entries
                .iter()
                .filter(|e| e.source == PromptSource::Contremaitre)
                .count()
            + personas
                .values()
                .filter(|e| e.source == PromptSource::Contremaitre)
                .count();

        let agent_count: usize = agents.values().map(HashMap::len).sum();

        RegistryStats {
            system_count: system.len(),
            agent_count,
            persona_count: personas.len(),
            compiled_in_count: compiled_in,
            contremaitre_count: contremaitre,
        }
    }

    /// Acquire a read lock, recovering from poison by accepting the data.
    fn read_system(&self) -> RwLockReadGuard<'_, HashMap<String, PromptEntry>> {
        self.system.read().unwrap_or_else(PoisonError::into_inner)
    }

    /// Acquire a write lock on system prompts, recovering from poison.
    fn write_system(&self) -> RwLockWriteGuard<'_, HashMap<String, PromptEntry>> {
        self.system.write().unwrap_or_else(PoisonError::into_inner)
    }

    /// Acquire a read lock on agent prompts, recovering from poison.
    fn read_agents(&self) -> RwLockReadGuard<'_, HashMap<String, HashMap<String, PromptEntry>>> {
        self.agents.read().unwrap_or_else(PoisonError::into_inner)
    }

    /// Acquire a write lock on agent prompts, recovering from poison.
    fn write_agents(&self) -> RwLockWriteGuard<'_, HashMap<String, HashMap<String, PromptEntry>>> {
        self.agents.write().unwrap_or_else(PoisonError::into_inner)
    }

    /// Acquire a read lock on persona prompts, recovering from poison.
    fn read_personas(&self) -> RwLockReadGuard<'_, HashMap<String, PromptEntry>> {
        self.personas.read().unwrap_or_else(PoisonError::into_inner)
    }

    /// Acquire a write lock on persona prompts, recovering from poison.
    fn write_personas(&self) -> RwLockWriteGuard<'_, HashMap<String, PromptEntry>> {
        self.personas
            .write()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Map a system prompt key to its compiled-in `include_str!()` constant.
    fn compiled_in_fallback(key: &str) -> &'static str {
        COMPILED_IN_SYSTEM_PROMPTS
            .iter()
            .find(|(k, _)| *k == key)
            .map_or("", |(_, content)| content)
    }
}

impl Default for PromptRegistry {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use async_trait::async_trait;
    use pierre_core::models::SUPPORTED_LOCALES;

    use super::*;
    use crate::cageux_config::CageuxConfigRegistry;
    use crate::errors::ContremaitreError;
    use crate::evidence_registry::EvidenceRegistry;
    use crate::manifest::{compute_sha256, parse_manifest, Manifest};
    use crate::messaging_strings::MessagingStringsRegistry;
    use crate::persona_contracts::PersonaContractRegistry;
    use crate::store::{PromptStore, StoredFile};
    use crate::sync::{full_sync, ContremaitreRegistries};
    use crate::tool_descriptions::ToolDescriptionRegistry;
    use crate::training_catalogue::TrainingCatalogueRegistry;

    const SLUG: &str = "endurance-agent";

    /// Serves one agent in all five locales; each file's content is its path.
    struct FiveLocaleStore;

    #[async_trait]
    impl PromptStore for FiveLocaleStore {
        async fn read_file(&self, path: &str) -> Result<StoredFile, ContremaitreError> {
            Ok(StoredFile {
                content: path.to_owned(),
                path: path.to_owned(),
            })
        }

        async fn read_manifest(&self) -> Result<Manifest, ContremaitreError> {
            let locales = SUPPORTED_LOCALES
                .map(|locale| {
                    let path = format!("prompts/agents/training/{SLUG}/{locale}.md");
                    let sha256 = compute_sha256(path.as_bytes());
                    format!(r#""{locale}":{{"path":"{path}","sha256":"{sha256}"}}"#)
                })
                .join(",");
            parse_manifest(&format!(
                r#"{{"version":5,"prompts":{{"system":{{}},"agents":{{"{SLUG}":{{{locales}}}}},"personas":{{}}}}}}"#
            ))
        }

        fn backend_label(&self) -> &'static str {
            "five-locales"
        }
    }

    fn registry_with(locales: &[&str]) -> PromptRegistry {
        let registry = PromptRegistry::new();
        for locale in locales {
            registry.update_agent_prompt(
                SLUG,
                locale,
                format!("PROMPT_{locale}"),
                format!("sha_{locale}"),
            );
        }
        registry
    }

    /// Every supported locale reads its own translation once it is synced, not
    /// the default locale's text (carnet#1428).
    #[test]
    fn every_supported_locale_reads_its_own_translation() {
        let registry = registry_with(&SUPPORTED_LOCALES);
        for locale in SUPPORTED_LOCALES {
            assert_eq!(
                registry.agent_prompt_for_locale(SLUG, locale).as_deref(),
                Some(format!("PROMPT_{locale}").as_str()),
            );
            let (served, entry) = registry
                .agent_entry_for_locale(SLUG, locale)
                .expect("the locale is synced");
            assert_eq!(served, locale);
            assert_eq!(entry.sha256, format!("sha_{locale}"));
        }
    }

    /// A missing translation is served from the default locale, and the caller
    /// is told so rather than being handed the text under the requested name.
    #[test]
    fn a_missing_translation_names_the_default_locale_it_served() {
        let registry = registry_with(&["en", DEFAULT_LOCALE]);
        let (served, entry) = registry
            .agent_entry_for_locale(SLUG, "de")
            .expect("the default locale stands in");
        assert_eq!(served, DEFAULT_LOCALE);
        assert_eq!(entry.content, format!("PROMPT_{DEFAULT_LOCALE}"));
    }

    /// A translation the manifest lists reaches the registry under its own
    /// locale: the sync walks the manifest with no list of locales of its own.
    #[tokio::test]
    async fn a_full_sync_loads_every_locale_the_manifest_lists() {
        let registry = PromptRegistry::new();
        let store = FiveLocaleStore;
        let result = full_sync(
            ContremaitreRegistries {
                registry: &registry,
                tool_desc_registry: &ToolDescriptionRegistry::new(),
                evidence_registry: &EvidenceRegistry::new(),
                cageux_config_registry: &CageuxConfigRegistry::from_env(),
                messaging_strings_registry: &MessagingStringsRegistry::new(),
                persona_contract_registry: &PersonaContractRegistry::new(),
                training_catalogue_registry: &TrainingCatalogueRegistry::new(),
            },
            &store,
        )
        .await
        .expect("sync runs");
        assert_eq!(result.failed, 0);
        for locale in SUPPORTED_LOCALES {
            assert_eq!(
                registry.get_agent_prompt(SLUG, locale).as_deref(),
                Some(format!("prompts/agents/training/{SLUG}/{locale}.md").as_str()),
            );
        }
    }

    /// With neither the locale nor the default there is nothing to serve: the
    /// runtime then reads the database column, so no other locale stands in.
    #[test]
    fn no_entry_without_the_locale_or_the_default() {
        let registry = registry_with(&["en"]);
        assert!(registry.agent_entry_for_locale(SLUG, "de").is_none());
        assert!(registry.agent_entry_for_locale("unknown", "en").is_none());
    }
}
