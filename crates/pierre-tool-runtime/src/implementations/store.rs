// ABOUTME: Agent Store tools — browse, search and install a published agent from any chat surface.
// ABOUTME: Thin MCP shells over pierre_services::agent_store, the same code the /api/store routes run.

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # Agent Store tools
//!
//! - [`BrowseAgentStoreTool`] — page through published agents
//! - [`SearchAgentStoreTool`] — search published agents by text
//! - [`InstallAgentFromStoreTool`] — install one into the caller's library
//!
//! Registered under the `store` category, which is chat-callable: the store
//! was previously reachable only from the web UI, because
//! [`ToolRegistry::chat_callable_schemas`](crate::registry::ToolRegistry::chat_callable_schemas)
//! named no store category at all. An athlete asking their agent "what
//! nutrition coaches are there?" got a truthful refusal on web, mobile and
//! messaging alike.
//!
//! Every operation delegates to [`pierre_services::agent_store`], which the
//! `/api/store/*` REST handlers also call, so the ranking an athlete sees in
//! chat is the ranking the web store shows.
//!
//! Install is a real, reversible write: it adds a published agent to the
//! athlete's team — a membership of the catalogue agent itself, or the
//! reviewed copy of an agent another workspace's author published.
//! Uninstall is deliberately *not* exposed here — removing an
//! agent an athlete may have conversation history with is a destructive act
//! that belongs to a deliberate UI gesture, not to an LLM's reading of a
//! sentence.

use crate::annotations::{annotations, Effect, Reach};
use crate::read_subject::DataClass;
use crate::tool_data::{ToolData, WriteKind};
use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use serde::Serialize;
use serde_json::{json, Value};
use tracing::info;

use dravr_tronc::mcp::schema::{Tool, ToolResponse};
use dravr_tronc::mcp::tool::{McpTool, ToolCapabilities, ToolContext};
use pierre_core::errors::AppResult;
use pierre_core::models::agents::AgentCategory;
use pierre_core::models::TenantId;
use pierre_core::pagination::StoreSortOrder;
use pierre_database::repositories::CoachTools;
use pierre_mcp_schema::PropertySchema;
use pierre_services::agent_store::{
    browse_store, held_agent, install_store_agent, search_store, unlisted_store_agent,
    BrowseStoreParams, StoreAgent, DEFAULT_STORE_PAGE_SIZE, MAX_STORE_PAGE_SIZE,
};
use pierre_services::agents::coach_tools_for;
use pierre_tools_core::ToolResult;

use super::agents_tool_shape::extract_format;
use crate::context::ToolExecutionContext;
use crate::conversions::{
    answers_with, apply_format, object_schema_with_format, ok_typed, tool_definition,
    tool_result_to_response, Formatted,
};
use crate::runtime::ToolRuntime;
use crate::security::RuntimeTool;

/// The language the athlete reads the catalogue in — the turn's, else their
/// stored locale, else the platform default.
async fn athlete_locale(context: &ToolExecutionContext) -> String {
    context.render_locale(context.user_id).await
}

/// Whether the caller may find coach-facing agents in the catalogue.
async fn viewer_coach_tools(context: &ToolExecutionContext) -> CoachTools {
    coach_tools_for(
        context.resources.data().repos().users.as_ref(),
        context.user_id,
    )
    .await
}

/// Factory for the Agent Store tools, registered under the `store` category.
#[must_use]
pub fn create_store_tools() -> Vec<Box<dyn RuntimeTool>> {
    vec![
        Box::new(BrowseAgentStoreTool),
        Box::new(SearchAgentStoreTool),
        Box::new(InstallAgentFromStoreTool),
    ]
}

/// Project one store agent into the compact shape a coaching turn reasons
/// over. The system prompt is never included: browse and search return many
/// agents, and the prompt is by far the largest field on the row.
fn project(agent: &StoreAgent) -> StoreAgentEntry {
    StoreAgentEntry {
        id: agent.id.to_string(),
        title: agent.title.clone(),
        description: agent.description.clone(),
        category: agent.category.as_str().to_owned(),
        tags: agent.tags.clone(),
        sample_prompts: agent.sample_prompts.clone(),
        install_count: agent.install_count,
        published_at: agent.published_at.clone(),
    }
}

/// One store agent as the browse, search and install tools report it.
///
/// The system prompt is deliberately absent. Browse and search return many
/// agents and the prompt is by far the largest field on the row; install
/// echoes the same compact shape so a client renders one card either way.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct StoreAgentEntry {
    /// Identifier `install_agent_from_store` takes.
    pub id: String,
    /// Display name, as its author wrote it.
    pub title: String,
    /// What the agent is for; absent when its author gave none.
    pub description: Option<String>,
    /// Which shelf it sits on.
    pub category: String,
    /// Free-form labels its author set.
    pub tags: Vec<String>,
    /// Openers the author suggests, for a client to offer as chips.
    pub sample_prompts: Vec<String>,
    /// How many athletes have installed it.
    pub install_count: u32,
    /// RFC 3339 timestamp of publication; absent while unpublished.
    pub published_at: Option<String>,
}

/// What `browse_agent_store` answers with.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct BrowseAgentStoreResult {
    /// The agents on this page.
    pub agents: Vec<StoreAgentEntry>,
    /// How many came back.
    pub count: usize,
    /// Whether another page follows.
    pub has_more: bool,
    /// The cursor that fetches it; absent on the last page.
    pub next_cursor: Option<String>,
}

/// What `search_agent_store` answers with.
///
/// No cursor: search is a single ranked page, so there is nothing to page to.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct SearchAgentStoreResult {
    /// The query, echoed back.
    pub query: String,
    /// How many matched.
    pub count: usize,
    /// The matches.
    pub agents: Vec<StoreAgentEntry>,
}

/// What `install_agent_from_store` answers with.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct InstallAgentFromStoreResult {
    /// Always true: the agent is on the team, whether it just joined or was
    /// there already. The tool errors rather than reporting a failed install.
    pub installed: bool,
    /// The installed agent, in the same shape browse and search send: the
    /// catalogue agent itself (its own id and handle) for a system agent, or
    /// the athlete's copy of another tenant's published agent.
    pub agent: StoreAgentEntry,
    /// A ready-written summary of the install for the athlete.
    pub message: String,
}

/// Read `limit` from tool arguments, clamped to the store's page bounds.
fn limit_arg(args: &Value) -> u32 {
    args.get("limit")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
        .unwrap_or(DEFAULT_STORE_PAGE_SIZE)
        .clamp(1, MAX_STORE_PAGE_SIZE)
}

/// Browse published agents in the Agent Store.
#[derive(Debug)]
pub struct BrowseAgentStoreTool;

#[async_trait]
impl McpTool<dyn ToolRuntime> for BrowseAgentStoreTool {
    fn definition(&self) -> Tool {
        let mut properties = HashMap::new();
        properties.insert(
            "category".to_owned(),
            PropertySchema {
                property_type: "string".to_owned(),
                description: Some(
                    "Category filter: training, nutrition, recovery, recipes, mobility, analysis, \
                     or custom."
                        .to_owned(),
                ),
                ..Default::default()
            },
        );
        properties.insert(
            "sort_by".to_owned(),
            PropertySchema {
                property_type: "string".to_owned(),
                description: Some(
                    "Ordering: 'newest' (default), 'popular' (most installed), or 'title'."
                        .to_owned(),
                ),
                ..Default::default()
            },
        );
        properties.insert(
            "limit".to_owned(),
            PropertySchema {
                property_type: "integer".to_owned(),
                description: Some("Agents per page (1-100, default 20).".to_owned()),
                ..Default::default()
            },
        );
        properties.insert(
            "cursor".to_owned(),
            PropertySchema {
                property_type: "string".to_owned(),
                description: Some(
                    "A previous call's `next_cursor`, to fetch the next page.".to_owned(),
                ),
                ..Default::default()
            },
        );
        let schema = object_schema_with_format(properties, None);

        answers_with::<Formatted<BrowseAgentStoreResult>>(tool_definition(
            "browse_agent_store",
            "Browse the Agent Store — the catalogue of PUBLISHED agents anyone can install. Use \
             this when the athlete asks what agents exist, or for an agent of a kind they do not \
             already have. Distinct from `list_agents`, which lists only the agents ALREADY in \
             their library.",
            schema,
            annotations("Browse agent store", Effect::ReadOnly, Reach::Internal),
        ))
    }

    fn capabilities(&self) -> ToolCapabilities {
        ToolCapabilities::REQUIRES_AUTH | ToolCapabilities::READS_DATA
    }

    async fn execute(
        &self,
        state: &Arc<dyn ToolRuntime>,
        ctx: &ToolContext,
        args: Value,
    ) -> ToolResponse {
        let context = ToolExecutionContext::from_tronc(state, ctx);
        let result: AppResult<ToolResult> = async move {
            let format = extract_format(&args);
            context.require_tenant()?;
            let locale = athlete_locale(&context).await;
            let repos = context.resources.data().repos().agent_repos();

            let cursor = args.get("cursor").and_then(Value::as_str);
            let params = BrowseStoreParams {
                category: args
                    .get("category")
                    .and_then(Value::as_str)
                    .map(AgentCategory::parse),
                sort_by: args
                    .get("sort_by")
                    .and_then(Value::as_str)
                    .map_or(StoreSortOrder::Newest, StoreSortOrder::parse),
                coach_tools: viewer_coach_tools(&context).await,
                limit: limit_arg(&args),
                cursor,
            };

            let page = browse_store(&repos, &params, &locale).await?;
            let payload = BrowseAgentStoreResult {
                count: page.agents.len(),
                agents: page.agents.iter().map(project).collect(),
                has_more: page.has_more,
                next_cursor: page.next_cursor,
            };
            ok_typed("browse_agent_store", apply_format(payload, format))
        }
        .await;
        tool_result_to_response(result)
    }
}

/// Search published agents in the Agent Store.
#[derive(Debug)]
pub struct SearchAgentStoreTool;

#[async_trait]
impl McpTool<dyn ToolRuntime> for SearchAgentStoreTool {
    fn definition(&self) -> Tool {
        let mut properties = HashMap::new();
        properties.insert(
            "query".to_owned(),
            PropertySchema {
                property_type: "string".to_owned(),
                description: Some(
                    "Text to match against a published agent's title, description or tags."
                        .to_owned(),
                ),
                ..Default::default()
            },
        );
        properties.insert(
            "limit".to_owned(),
            PropertySchema {
                property_type: "integer".to_owned(),
                description: Some("Max results (1-100, default 20).".to_owned()),
                ..Default::default()
            },
        );
        let schema = object_schema_with_format(properties, Some(vec!["query".to_owned()]));

        answers_with::<Formatted<SearchAgentStoreResult>>(tool_definition(
            "search_agent_store",
            "Search the Agent Store for PUBLISHED agents matching a phrase, e.g. 'ultra trail'. \
             Searches the whole marketplace, unlike `search_agents`, which searches only the \
             athlete's own library. Install a result with `install_agent_from_store`.",
            schema,
            annotations("Search agent store", Effect::ReadOnly, Reach::Internal),
        ))
    }

    fn capabilities(&self) -> ToolCapabilities {
        ToolCapabilities::REQUIRES_AUTH | ToolCapabilities::READS_DATA
    }

    async fn execute(
        &self,
        state: &Arc<dyn ToolRuntime>,
        ctx: &ToolContext,
        args: Value,
    ) -> ToolResponse {
        let context = ToolExecutionContext::from_tronc(state, ctx);
        let result: AppResult<ToolResult> = async move {
            let format = extract_format(&args);
            let Some(query) = args
                .get("query")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|q| !q.is_empty())
            else {
                return Ok(ToolResult::error(json!({
                    "error": "Missing required 'query' argument (the text to search the store for)."
                })));
            };

            let repos = context.resources.data().repos().agent_repos();
            let locale = athlete_locale(&context).await;
            let coach_tools = viewer_coach_tools(&context).await;
            let agents =
                search_store(&repos, query, coach_tools, Some(limit_arg(&args)), &locale).await?;
            let rendered: Vec<StoreAgentEntry> = agents.iter().map(project).collect();
            let payload = SearchAgentStoreResult {
                query: query.to_owned(),
                count: rendered.len(),
                agents: rendered,
            };
            ok_typed("search_agent_store", apply_format(payload, format))
        }
        .await;
        tool_result_to_response(result)
    }
}

/// Install a published agent from the Agent Store.
#[derive(Debug)]
pub struct InstallAgentFromStoreTool;

#[async_trait]
impl McpTool<dyn ToolRuntime> for InstallAgentFromStoreTool {
    fn definition(&self) -> Tool {
        let mut properties = HashMap::new();
        properties.insert(
            "agent_id".to_owned(),
            PropertySchema {
                property_type: "string".to_owned(),
                description: Some(
                    "UUID of the published agent, as `browse_agent_store` or \
                     `search_agent_store` returned it."
                        .to_owned(),
                ),
                ..Default::default()
            },
        );
        let schema = object_schema_with_format(properties, Some(vec!["agent_id".to_owned()]));

        answers_with::<Formatted<InstallAgentFromStoreResult>>(tool_definition(
            "install_agent_from_store",
            "Install a published Agent Store agent into the athlete's team; it joins as itself, \
             never as a copy. Call it only once the athlete has asked for that specific agent. \
             An agent already on the team is returned as it is. To have it answer, pass the \
             returned id to `activate_agent`.",
            schema,
            annotations(
                "Install agent from store",
                Effect::IdempotentWrite,
                Reach::Internal,
            ),
        ))
    }

    fn capabilities(&self) -> ToolCapabilities {
        ToolCapabilities::REQUIRES_AUTH | ToolCapabilities::WRITES_DATA
    }

    async fn execute(
        &self,
        state: &Arc<dyn ToolRuntime>,
        ctx: &ToolContext,
        args: Value,
    ) -> ToolResponse {
        let context = ToolExecutionContext::from_tronc(state, ctx);
        let result: AppResult<ToolResult> = async move {
            let format = extract_format(&args);
            let Some(agent_id) = args
                .get("agent_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|c| !c.is_empty())
            else {
                return Ok(ToolResult::error(json!({
                    "error": "Missing required 'agent_id' argument (the store agent's UUID)."
                })));
            };

            let user_id = context.user_id;
            let tenant_id = TenantId::from_uuid(context.require_tenant()?);
            let repos = context.resources.data().repos().agent_repos();
            let coach_tools = viewer_coach_tools(&context).await;
            // An athlete asking for an agent they already have wants to use it,
            // not to be told the install failed (carnet#2194).
            let (agent, message) = if let Some(held) =
                held_agent(&repos, agent_id, user_id, tenant_id, coach_tools).await?
            {
                let message = format!("'{}' is already on your team.", held.title);
                (unlisted_store_agent(held), message)
            } else {
                // `agent.installed` is emitted by `install_store_agent`, the
                // one install path this tool shares with the REST route and
                // `/discover install`, so it fires once per install on every
                // surface.
                let installed =
                    install_store_agent(&repos, agent_id, user_id, tenant_id, coach_tools).await?;
                info!(
                    user_id = %user_id,
                    agent_id = %agent_id,
                    "install_agent_from_store: coach installed from the store"
                );
                let message = format!("'{}' is now on your team.", installed.title);
                (installed, message)
            };

            let payload = InstallAgentFromStoreResult {
                installed: true,
                message,
                agent: project(&agent),
            };
            ok_typed("install_agent_from_store", apply_format(payload, format))
        }
        .await;
        tool_result_to_response(result)
    }
}

// Guardian security classifications (see `crate::security`). Install
// adds a reversible team membership (or, for another tenant's agent, a
// reversible copy), so it carries no label of its own.
crate::declare_security!(
    BrowseAgentStoreTool => empty; first_party_only,
    reads: ToolData::of(DataClass::NoSubject, &[]),
);
crate::declare_security!(
    SearchAgentStoreTool => empty; first_party_only,
    reads: ToolData::of(DataClass::NoSubject, &[]),
);
crate::declare_security!(
    InstallAgentFromStoreTool => empty; first_party_only,
    reads: ToolData::own(&[])
        .writes(WriteKind::Structured),
);
