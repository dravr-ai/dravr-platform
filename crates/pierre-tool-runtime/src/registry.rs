// ABOUTME: Central registry for MCP tools with capability-based filtering and execution.
// ABOUTME: Provides tool discovery, admin filtering, and feature-flag-based registration.
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # Tool Registry
//!
//! Central registry for MCP tools, providing:
//! - Tool registration and lookup
//! - Capability-based filtering (admin vs user tools)
//! - Feature-flag-based conditional registration
//! - Schema generation for MCP tools/list responses
//!
//! This design mirrors `ProviderRegistry` from `src/providers/registry.rs`
//! to maintain consistency across the codebase.

use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::sync::Arc;

use tracing::{debug, warn};

use pierre_mcp_schema::{JsonSchema, ToolSchema};
use serde_json::Value;

use crate::chat_catalogue;
use crate::read_subject::{athlete_property, strip_athlete_argument, DataClass};
use crate::security::{Audience, RoomReach, RuntimeTool, SecurityLabels};
use crate::tool_data::{ToolData, WriteKind};
use dravr_tronc::mcp::schema::{TaskSupport, Tool};
use dravr_tronc::mcp::tool::ToolCapabilities;
use pierre_contremaitre::ToolDescriptionRegistry;

/// Build a typed [`ToolSchema`] from a tronc [`Tool`] definition.
///
/// The tronc trait carries the input schema as raw JSON; the platform's
/// `ToolSchema` keeps it typed for overlay editing and client-side validation,
/// so it is deserialized back here. A malformed schema falls back to an empty
/// object schema rather than failing the listing.
///
/// `execution` is carried through: it is the tool's own SEP-2663 declaration of
/// whether a call may be answered with a task handle, so `tools/list` has to
/// say so for a client to know it can poll.
fn schema_from_definition(def: Tool) -> ToolSchema {
    let input_schema = serde_json::from_value(def.input_schema).unwrap_or_else(|_| JsonSchema {
        schema_type: "object".to_owned(),
        properties: None,
        required: None,
        ..Default::default()
    });
    ToolSchema {
        name: def.name,
        description: def.description,
        input_schema,
        annotations: def.annotations,
        // Carried, not reparsed. A tool declares this by deriving it from its
        // result type, and the derived document is what the client validates
        // `structuredContent` against — dropping it here is what left 104
        // declared schemas invisible on the wire.
        output_schema: def.output_schema,
        execution: def.execution,
    }
}

/// Central registry for MCP tools.
///
/// Provides thread-safe registration and lookup of tools with support for:
/// - Capability-based filtering (admin vs user access)
/// - Feature-flag-based conditional registration
/// - External tool registration
///
/// # Thread Safety
///
/// The registry is designed to be built once at startup and then used
/// immutably for tool lookups. All registered tools are `Arc`-wrapped
/// for efficient sharing across async tasks.
///
/// # Example
///
/// ```text
/// use pierre_tool_runtime::registry::ToolRegistry;
///
/// // Built-in tool wiring lives in the pierre-server crate, so production
/// // code constructs the registry via `register_builtin_tools(&mut registry)`
/// // exported from `pierre_mcp_server::tools::registry_builtin`.
/// let registry = ToolRegistry::new();
/// let schemas = registry.all_schemas();
/// ```
pub struct ToolRegistry {
    /// Registered tools by name.
    ///
    /// `BTreeMap`, not `HashMap`, so every accessor that walks it yields tools
    /// in name order. `HashMap` iteration is randomized per process, which made
    /// `tools/list` answer in a different order on every replica and every
    /// restart: the spec asks for a deterministic list, a cache validator over
    /// a shuffled list is meaningless, and an LLM prompt whose tool block is
    /// reordered loses its cache prefix. Ordering the container rather than
    /// sorting at each call site means a newly added accessor cannot forget.
    /// The O(log n) lookup over ~110 tools is a handful of comparisons against
    /// a dispatch that then does network I/O.
    tools: BTreeMap<String, Arc<dyn RuntimeTool>>,
    /// Tool categories for organization, ordered for the same reason.
    categories: BTreeMap<String, Vec<String>>,
    /// What each registered tool reads ([`ToolData`]), as it declared
    /// ([`RuntimeTool::tool_data`]), read once at registration.
    tool_data: BTreeMap<String, ToolData>,
    /// External tool description overlays from contremaitre (hot-reloadable)
    tool_descriptions: Option<Arc<ToolDescriptionRegistry>>,
}

impl ToolRegistry {
    /// Create a new empty registry
    #[must_use]
    pub fn new() -> Self {
        Self {
            tools: BTreeMap::new(),
            categories: BTreeMap::new(),
            tool_data: BTreeMap::new(),
            tool_descriptions: None,
        }
    }

    /// Set the external tool description registry for schema overlay.
    pub fn set_tool_descriptions(&mut self, registry: Arc<ToolDescriptionRegistry>) {
        self.tool_descriptions = Some(registry);
    }

    /// Whether the descriptions this registry publishes have settled
    /// ([`ToolDescriptionRegistry::is_settled`]): `true` when no overlay
    /// registry is attached, as the compiled-in text is then all it serves.
    #[must_use]
    pub fn descriptions_settled(&self) -> bool {
        self.tool_descriptions
            .as_ref()
            .is_none_or(|descriptions| descriptions.is_settled())
    }

    /// Build a `ToolSchema` from a tool, applying external description overlays if available.
    ///
    /// A training- or wellness-class tool ([`DataClass::reads_a_coached_athlete`])
    /// is listed with the shared `athlete` property ([`athlete_property`]):
    /// the class is what lets the dispatch chokepoint read a named coached
    /// athlete for it, so the argument follows the declaration rather than
    /// each tool's own schema. Chat strips it again
    /// ([`Self::chat_callable_schemas`]).
    fn build_schema(&self, tool: &Arc<dyn RuntimeTool>) -> ToolSchema {
        let def = tool.definition();
        let name = def.name.clone();
        let mut schema = schema_from_definition(def);
        if self.reads_a_coached_athlete(&name) {
            let (property, declared) = athlete_property();
            schema
                .input_schema
                .properties
                .get_or_insert_with(Default::default)
                .insert(property, declared);
        }

        if let Some(desc_registry) = &self.tool_descriptions {
            if let Some(overlay) = desc_registry.get_overlay(&name) {
                if let Some(desc) = overlay.description {
                    schema.description = desc;
                }
                if let Some(props) = &mut schema.input_schema.properties {
                    for (param_name, param_overlay) in &overlay.parameters {
                        if let Some(prop) = props.get_mut(param_name) {
                            if let Some(desc) = &param_overlay.description {
                                prop.description = Some(desc.clone());
                            }
                        }
                    }
                }
            }
        }

        schema
    }

    /// Register a tool in the registry
    ///
    /// # Returns
    ///
    /// `true` if the tool was registered, `false` if a tool with the same name exists
    pub fn register(&mut self, tool: Arc<dyn RuntimeTool>) -> bool {
        let name = tool.definition().name;

        if self.tools.contains_key(&name) {
            warn!("Tool '{}' is already registered, skipping", name);
            return false;
        }

        debug!(
            "Registering tool '{}' with capabilities: {:?}",
            name,
            tool.capabilities()
        );
        self.tool_data.insert(name.clone(), tool.tool_data());
        self.tools.insert(name, tool);
        true
    }

    /// Register a tool and categorize it
    pub fn register_with_category(&mut self, tool: Arc<dyn RuntimeTool>, category: &str) {
        let name = tool.definition().name;
        if self.register(tool) {
            self.categories
                .entry(category.to_owned())
                .or_default()
                .push(name);
        }
    }

    /// What a tool reads, as it declared; `None` for an unknown tool.
    #[must_use]
    pub(crate) fn tool_data(&self, name: &str) -> Option<&ToolData> {
        self.tool_data.get(name)
    }

    /// What one call to `name` with `args` reads: the declaration, narrowed
    /// to the streams its arguments pick ([`ToolData::for_call`]).
    #[must_use]
    pub(crate) fn call_data(&self, name: &str, args: &Value) -> Option<ToolData> {
        self.tool_data(name).map(|data| data.for_call(args))
    }

    /// What a tool that writes stores, as it declared ([`WriteKind`],
    /// carnet#1511 call 16); `None` for an unknown tool and for one that
    /// declared no write.
    #[must_use]
    pub fn write_kind(&self, name: &str) -> Option<WriteKind> {
        self.tool_data(name).and_then(ToolData::write_kind)
    }

    /// Whether a coach's read through `name` reads the athlete's activities
    /// alone, as it declared: what their peer sharing covers (carnet#1511
    /// calls 23 and 27). `false` for an unknown tool.
    #[must_use]
    pub fn reads_activities_only(&self, name: &str) -> bool {
        self.tool_data(name).is_some_and(ToolData::activities_only)
    }

    /// Whether a call through `name` reads members beyond its caller that no
    /// argument names, as it declared ([`ToolData::reading_others`]).
    /// `false` for an unknown tool.
    #[must_use]
    pub(crate) fn reads_others(&self, name: &str) -> bool {
        self.tool_data(name).is_some_and(ToolData::reads_others)
    }

    /// Whose data a tool reads, as it declared; `None` for an unknown tool
    /// and for one that declared no class.
    #[must_use]
    pub(crate) fn data_class(&self, name: &str) -> Option<DataClass> {
        self.tool_data(name).and_then(ToolData::class)
    }

    /// Whether `name` reads a coached athlete a call names: a training- or
    /// wellness-class tool, which takes `athlete=` over MCP and A2A.
    fn reads_a_coached_athlete(&self, name: &str) -> bool {
        self.data_class(name)
            .is_some_and(DataClass::reads_a_coached_athlete)
    }

    /// Where `name`'s own room gate takes a call ([`RuntimeTool::room_reach`]):
    /// anywhere for an unknown name, which no listing holds.
    #[must_use]
    pub(crate) fn room_reach(&self, name: &str) -> RoomReach {
        self.tools
            .get(name)
            .map_or(RoomReach::Anywhere, |tool| tool.room_reach())
    }

    /// Get a tool by name
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&Arc<dyn RuntimeTool>> {
        self.tools.get(name)
    }

    /// The Guardian security classification a tool declares via
    /// [`RuntimeTool::security_class`]. `None` for an unknown tool name.
    ///
    /// This is how the dispatch-time [`crate::guardian::Guardian`] reads a
    /// tool's blast-radius labels — the labels live on the tool object itself
    /// (the registry stores `Arc<dyn RuntimeTool>`), not in any parallel table.
    #[must_use]
    pub fn security_class(&self, name: &str) -> Option<SecurityLabels> {
        self.tools.get(name).map(|tool| tool.security_class())
    }

    /// Whether the tool named `name` can only fail with no USDA key configured.
    /// A name the registry does not resolve needs nothing.
    #[must_use]
    pub fn requires_food_database(&self, name: &str) -> bool {
        self.tools
            .get(name)
            .is_some_and(|tool| tool.requires_food_database())
    }

    /// The MCP task support a tool declares on its own definition (SEP-2663).
    /// `None` for an unknown tool, or one that declared none — which the spec
    /// reads as "never answers with a task handle".
    ///
    /// Read the same way as [`Self::security_class`]: off the tool object the
    /// registry already holds, never from a table beside it. A hand-kept list of
    /// 25 names lived next to this registry and grew there by hand, so a new
    /// provider-fetching tool answered synchronously — unlike every sibling —
    /// until somebody remembered to add it, with nothing failing meanwhile
    /// (carnet#232).
    #[must_use]
    pub fn task_support(&self, name: &str) -> Option<TaskSupport> {
        self.tools
            .get(name)
            .and_then(|tool| tool.definition().execution)
            .map(|execution| execution.task_support)
    }

    /// The name a tool goes by in front of a person: the title its annotations
    /// declare, read off the tool object like [`Self::security_class`].
    ///
    /// The registry id is for machines and logs. Consent worded around
    /// `disconnect_provider` asks the athlete to approve an identifier. An
    /// unknown tool, or one that declared no title, reads as its id.
    #[must_use]
    pub fn display_name(&self, name: &str) -> String {
        self.tools
            .get(name)
            .and_then(|tool| tool.definition().annotations)
            .and_then(|annotations| annotations.title)
            .unwrap_or_else(|| name.to_owned())
    }

    /// Whether `tool` declares the `WRITES_DATA` capability, or `None` for a name
    /// the registry does not hold.
    #[cfg(feature = "client-chat")]
    #[must_use]
    pub(crate) fn writes_data(&self, tool: &str) -> Option<bool> {
        self.tools.get(tool).map(|registered| {
            registered
                .capabilities()
                .contains(ToolCapabilities::WRITES_DATA)
        })
    }

    /// Whether a call of `tool` may change data: it declares `WRITES_DATA`, it is
    /// labelled irreversible, or the registry does not hold it, since nothing
    /// then vouches that it only reads.
    #[must_use]
    pub fn may_change_data(&self, tool: &str) -> bool {
        self.tools.get(tool).is_none_or(|registered| {
            registered
                .capabilities()
                .contains(ToolCapabilities::WRITES_DATA)
                || registered.security_class().is_irreversible()
        })
    }

    /// Check if a tool is registered
    #[must_use]
    pub fn contains(&self, name: &str) -> bool {
        self.tools.contains_key(name)
    }

    /// Get the number of registered tools
    #[must_use]
    pub fn len(&self) -> usize {
        self.tools.len()
    }

    /// Check if the registry is empty
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.tools.is_empty()
    }

    /// List all tool names
    #[must_use]
    pub fn tool_names(&self) -> Vec<&str> {
        self.tools.keys().map(String::as_str).collect()
    }

    /// List tool names in a specific category
    #[must_use]
    pub fn tools_in_category(&self, category: &str) -> Vec<&str> {
        self.categories
            .get(category)
            .map_or_default(|names| names.iter().map(String::as_str).collect())
    }

    /// List all categories
    #[must_use]
    pub fn categories(&self) -> Vec<&str> {
        self.categories.keys().map(String::as_str).collect()
    }

    /// Get metadata for all registered tools (name, description, capabilities,
    /// registered category).
    ///
    /// Used by the startup catalog sync to populate the `tool_catalog` table.
    /// The category is the string the tool was registered under (via
    /// [`Self::register_with_category`]) — the domain taxonomy now lives there
    /// rather than in capability bits.
    #[must_use]
    pub fn all_tool_metadata(&self) -> Vec<(String, String, ToolCapabilities, Option<String>)> {
        self.tools
            .values()
            .map(|tool| {
                let def = tool.definition();
                let category = self.category_for_tool(&def.name).map(ToOwned::to_owned);
                (def.name, def.description, tool.capabilities(), category)
            })
            .collect()
    }

    /// Return the category a tool was registered under, if any.
    ///
    /// Used by the per-turn tool intent pre-filter to attach a category to each
    /// chat-callable candidate before relevance selection.
    #[must_use]
    pub fn category_for_tool(&self, tool_name: &str) -> Option<&str> {
        self.categories
            .iter()
            .find(|(_, names)| names.iter().any(|n| n == tool_name))
            .map(|(category, _)| category.as_str())
    }

    /// The schemas of every tool whose audience is everyone
    /// ([`Audience::Athlete`](Audience::Athlete)): what a
    /// listing falls back to when the tenant's catalogue cannot be read, the
    /// access predicate then run over it.
    #[must_use]
    pub fn athlete_audience_schemas(&self) -> Vec<ToolSchema> {
        self.tools
            .values()
            .filter(|tool| tool.audience() == Audience::Athlete)
            .map(|tool| self.build_schema(tool))
            .collect()
    }

    /// List schemas for tools the LLM is allowed to call during chat-mode
    /// function calling.
    ///
    /// Chat-callable categories cover what agents genuinely need mid-turn:
    /// activity/athlete/stats reads, analytics, recovery, nutrition, sleep,
    /// recipes, mobility, goals, and agent-authored memory writes. Provider
    /// connection toggles are included so the LLM can offer to reconnect a
    /// dropped provider rather than refusing the turn, and the Agent Store
    /// browse / search / install tools so "what coaches are there?" has an
    /// answer on every surface instead of only in the web UI, with
    /// `activate_agent` so the agent asked for can take the conversation.
    ///
    /// Excluded categories are UI surfaces or admin workflows that should
    /// not fire on natural-language inputs: agent create/delete/assign, store
    /// uninstall, config write/delete, claim verification, and admin
    /// operations.
    ///
    /// The set replaces a hand-curated 15-tool list that drifted from the
    /// registry — endurance dossier/history tools registered after the list
    /// was written ended up advertised in the prose "Available Tools" section
    /// but missing from the function-calling surface, so agent prompts that
    /// referenced them got truthful "no callable tool" refusals.
    ///
    /// Each schema here omits `format`: a chat turn never picks TOON
    /// (carnet#1314). The MCP listings (`all_schemas` and the rest)
    /// keep it, for external clients that opt in. A training- or
    /// wellness-class tool also omits `athlete`: in a coach's thread the
    /// athlete is implicit (carnet#1387). A turn that takes a name, served
    /// outside the app or the coach's own turn in Home, starts from
    /// `chat_callable_schemas_naming_athletes` instead, where the one access
    /// check decides who is offered the argument (carnet#1511 Q16,
    /// carnet#2068).
    #[must_use]
    pub fn chat_callable_schemas(&self) -> Vec<ToolSchema> {
        let mut schemas = self.chat_callable_schemas_naming_athletes();
        schemas.retain_mut(|schema| {
            !self.reads_a_coached_athlete(&schema.name)
                || strip_athlete_argument(&mut schema.input_schema)
        });
        schemas
    }

    /// [`Self::chat_callable_schemas`] with every training- or wellness-class
    /// tool's `athlete` property kept, as `/mcp` lists it: the set a chat
    /// turn served outside Dravr's own app (an API key's, the A2A text
    /// turn's) narrows with [`tool_access::retain_offered`], so a human coach
    /// is offered the argument and no one else is.
    ///
    /// [`tool_access::retain_offered`]: crate::tool_access::retain_offered
    #[must_use]
    pub(crate) fn chat_callable_schemas_naming_athletes(&self) -> Vec<ToolSchema> {
        const CHAT_CALLABLE_CATEGORIES: &[&str] = &[
            "connection",
            "data",
            "analytics",
            "goals",
            "nutrition",
            "sleep",
            "recipes",
            "mobility",
            "memory",
            // Athlete self-report (set_physiology). Physiology arrives mid-
            // conversation — "my FTP is 285" — so the agent must be able to
            // save it on the turn it is said. That is the opposite case from
            // `configuration` / `fitness_config`, which are admin config
            // writes and stay off the natural-language surface.
            "physiology",
            // Consent-gated peer activity fetch (get_group_member_activities) —
            // the only path that reads a group peer's data. Must be chat-callable
            // or the agent is steered (by the group prompt) toward a tool the LLM
            // can never see, and silently falls back to the requester's own data.
            "groups",
            // Agent Store browse / search / install. The store answers "what
            // coaches exist?", a question every chat surface gets asked and
            // none could answer: the category was absent here, so web, mobile
            // and messaging alike refused. `agents` stays out — that category
            // holds create/delete/assign, which are UI and admin gestures.
            // Uninstall is registered outside `store` for the same reason.
            "store",
            // answer_privately (carnet#2048): a question a room or a coach's
            // thread cannot answer is asked again in the asker's private
            // place. A category of its own, because `groups` and `store`
            // keep the coach's seat open and `groups` reads others, neither
            // of which is true of it; each turn's offer then decides where
            // it is listed.
            "conversation",
        ];

        // Single tools a chat turn calls from a category it is otherwise kept
        // out of. `activate_agent` answers "let me talk to the running agent"
        // (carnet#2194); it stays in `coaches`, whose create, delete and hide
        // are not chat's, so the coach's seat keeps withholding it.
        const CHAT_CALLABLE_TOOLS: &[&str] = &["activate_agent"];

        let allowed_names: HashSet<&str> = CHAT_CALLABLE_CATEGORIES
            .iter()
            .flat_map(|cat| self.tools_in_category(cat))
            .chain(CHAT_CALLABLE_TOOLS.iter().copied())
            .collect();

        let schemas: Vec<ToolSchema> = self
            .tools
            .iter()
            .filter(|(name, tool)| {
                allowed_names.contains(name.as_str()) && !chat_withholds(tool.as_ref())
            })
            .map(|(_, tool)| {
                let mut schema = self.build_schema(tool);
                chat_catalogue::withhold_chat_parameters(&mut schema.input_schema);
                schema
            })
            .collect();
        // Order matters here and is guaranteed by `self.tools` being a
        // `BTreeMap`: this Vec IS the `tools` array on the wire
        // (`build_mcp_tools`), and `tools` renders BEFORE `system` in every
        // provider's cache prefix. When the registry was a `HashMap` its
        // iteration order was seeded per instance — stable within one process,
        // different in the next — so two Cloud Run replicas sent the same
        // catalogue in two different orders and an athlete whose consecutive
        // turns landed on different instances could never hit a prompt cache:
        // the very first bytes of the prefix disagreed. Provider-agnostic; it
        // defeated implicit prefix caching and explicit `cache_control`
        // breakpoints alike. This call site used to re-sort defensively, which
        // fixed the chat path alone and left `tools/list` shuffled; ordering
        // the container fixes every accessor at once.
        schemas
    }

    /// The chat-callable tools that declared `class`, in name order: what a
    /// prompt names as callable for it is what a chat turn is offered.
    #[must_use]
    pub fn chat_callable_of_class(&self, class: DataClass) -> Vec<String> {
        self.chat_callable_schemas()
            .into_iter()
            .map(|schema| schema.name)
            .filter(|name| self.data_class(name) == Some(class))
            .collect()
    }

    /// List schemas for admin tools only
    #[must_use]
    pub fn admin_tool_schemas(&self) -> Vec<ToolSchema> {
        self.tools
            .values()
            .filter(|tool| tool.capabilities().contains(ToolCapabilities::ADMIN_ONLY))
            .map(|tool| self.build_schema(tool))
            .collect()
    }

    /// List all tool schemas (for internal use)
    #[must_use]
    pub fn all_schemas(&self) -> Vec<ToolSchema> {
        self.tools
            .values()
            .map(|tool| self.build_schema(tool))
            .collect()
    }

    /// List schemas for tools whose names appear in the given set
    ///
    /// Only returns schemas for tools that are both in `allowed_names` and
    /// registered in the registry. Tools not in the registry are silently skipped.
    #[must_use]
    pub fn list_schemas_by_names(&self, allowed_names: &[&str]) -> Vec<ToolSchema> {
        self.tools
            .iter()
            .filter(|(name, _)| allowed_names.contains(&name.as_str()))
            .map(|(_, tool)| self.build_schema(tool))
            .collect()
    }

    /// List schemas for tools whose names appear in the given string set
    ///
    /// Same as `list_schemas_by_names` but accepts owned String references,
    /// useful when filtering against dynamic sets (e.g. from `ToolSelectionService`).
    /// Uses `HashSet` for O(1) lookup instead of O(n) linear scan.
    #[must_use]
    pub fn list_schemas_by_name_set(&self, allowed_names: &[String]) -> Vec<ToolSchema> {
        let name_set: HashSet<&str> = allowed_names.iter().map(String::as_str).collect();
        self.tools
            .iter()
            .filter(|(name, _)| name_set.contains(name.as_str()))
            .map(|(_, tool)| self.build_schema(tool))
            .collect()
    }

    /// List schemas for the tools NOT present in the given catalog name set
    ///
    /// Returns tools registered via feature flags (agents, mobility, etc.) that
    /// are not tracked by `tool_catalog`. This prevents feature-flag tools from
    /// disappearing for authenticated users when `ToolSelectionService` is used.
    /// Uses `HashSet` for O(1) lookup instead of O(n) linear scan.
    #[must_use]
    pub fn uncatalogued_schemas(&self, catalogued_names: &[String]) -> Vec<ToolSchema> {
        let catalogued_set: HashSet<&str> = catalogued_names.iter().map(String::as_str).collect();
        self.tools
            .iter()
            .filter(|(name, _)| !catalogued_set.contains(name.as_str()))
            .map(|(_, tool)| self.build_schema(tool))
            .collect()
    }

    /// Filter tools by capabilities
    #[must_use]
    pub fn filter_by_capabilities(&self, required: ToolCapabilities) -> Vec<&Arc<dyn RuntimeTool>> {
        self.tools
            .values()
            .filter(|tool| tool.capabilities().contains(required))
            .collect()
    }

    /// Get tools that read data (for caching optimization)
    #[must_use]
    pub fn read_tools(&self) -> Vec<&str> {
        self.tools
            .iter()
            .filter(|(_, tool)| tool.capabilities().contains(ToolCapabilities::READS_DATA))
            .map(|(name, _)| name.as_str())
            .collect()
    }

    /// Get tools that write data (for cache invalidation)
    #[must_use]
    pub fn write_tools(&self) -> Vec<&str> {
        self.tools
            .iter()
            .filter(|(_, tool)| tool.capabilities().contains(ToolCapabilities::WRITES_DATA))
            .map(|(name, _)| name.as_str())
            .collect()
    }
}

impl Default for ToolRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for ToolRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut debug = f.debug_struct("ToolRegistry");
        debug
            .field("tool_count", &self.tools.len())
            .field("tools", &self.tool_names())
            .field("categories", &self.categories())
            .field("tool_data", &self.tool_data);
        debug.field(
            "tool_descriptions",
            &self.tool_descriptions.as_ref().map(|r| r.count()),
        );
        debug.finish()
    }
}

/// Whether a chat turn never offers `tool`, whoever asks: an admin tool.
///
/// The catalogue leaves it out before any role is read, so dispatch refuses
/// it on a chat turn by this same test (`UniversalExecutor::access_refusal`),
/// an admin's turn included (carnet#1511 design call 3).
#[must_use]
pub(crate) fn chat_withholds(tool: &dyn RuntimeTool) -> bool {
    tool.capabilities().contains(ToolCapabilities::ADMIN_ONLY)
}
