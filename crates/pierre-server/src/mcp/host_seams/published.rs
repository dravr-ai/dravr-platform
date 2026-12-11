// ABOUTME: The definition tools/list publishes for a tool: canonical schemas, the no-provider answer, its securitySchemes
// ABOUTME: securitySchemes is oauth2 with the scopes its call is checked against, at the top and mirrored in _meta

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The one place a listed tool definition is shaped.

use dravr_tronc::mcp::canonical::to_canonical_value;
use dravr_tronc::mcp::schema::{SecurityScheme, Tool, ToolSchema};
use dravr_tronc::mcp::tool::ToolCapabilities;
use pierre_core::permissions::scopes::OAuthScope;
use pierre_tool_runtime::protocol::provider_offer::accept_no_provider_answer;
use pierre_tool_runtime::registry::ToolRegistry as RuntimeToolRegistry;
use pierre_tool_runtime::scopes::required_scopes;
use pierre_tool_runtime::security::ToolReach;
use serde_json::{Map, Value};

/// Convert a typed [`ToolSchema`] into the engine's raw-JSON [`Tool`] definition.
///
/// The SEP-2663 task-support declaration rides along from the tool's own
/// `definition()` — the same declaration the dispatcher's handle path reads back
/// off the registry — so the advertisement and the behaviour cannot drift.
fn schema_to_tool(schema: ToolSchema) -> Tool {
    // Canonical so the catalog is byte-identical across replicas: the schema's
    // `properties` is a HashMap and serde_json runs with preserve_order, so an
    // unsorted render reshuffles on every request.
    let mut tool = Tool::new(
        schema.name,
        schema.description,
        to_canonical_value(&schema.input_schema),
    );
    tool.annotations = schema.annotations;
    // Canonical for the same reason as the input schema: two replicas must
    // answer `tools/list` with the same bytes.
    tool.output_schema = schema.output_schema.as_ref().map(to_canonical_value);
    tool.execution = schema.execution;
    tool
}

/// The definition `tools/list` publishes for `schema`: the engine's [`Tool`],
/// with a tool that needs a provider declaring the no-provider answer it may
/// give instead of its declared output.
///
/// The one place a listed definition is shaped, so the hash a client pins
/// (`Tool::def_hash`) and the one the catalog records are taken over the same
/// definition (carnet#1543).
pub(crate) fn published_tool(registry: &RuntimeToolRegistry, schema: ToolSchema) -> Tool {
    let registered = registry.get(&schema.name);
    let answers_no_provider = registered.is_some_and(|tool| {
        tool.capabilities()
            .contains(ToolCapabilities::REQUIRES_PROVIDER)
    });
    // An agent-write tool is authorised by its package's write child, never
    // by a scope (`tool_access`), so it declares none.
    let scopes = registered
        .filter(|tool| tool.reach() != ToolReach::AgentWrite)
        .map_or_else(Vec::new, |tool| required_scopes(tool.capabilities()));
    let mut tool = schema_to_tool(schema);
    if answers_no_provider {
        tool.output_schema = tool
            .output_schema
            .map(|declared| to_canonical_value(&accept_no_provider_answer(declared)));
    }
    declare_security(tool, scopes)
}

/// The `_meta` key a tool definition declares its authentication under, as
/// the `OpenAI` Apps SDK reads it.
const SECURITY_SCHEMES_META_KEY: &str = "securitySchemes";

/// `tool` declaring that it needs an OAuth token carrying `scopes`.
///
/// `/mcp` answers no request without a bearer token, so every tool declares
/// `oauth2` alone, never `noauth`: a host that called one anonymously would be
/// refused. The caller passes the scopes [`required_scopes`] derives from the tool's
/// capabilities, the same derivation the `tools/call` check refuses by, so the
/// declaration cannot drift from what is enforced. A tool needing no scope
/// lists none: any signed-in caller may run it, or, for an agent-write tool,
/// its package's write child authorises it.
///
/// The Apps SDK shows the declaration both at the top level and in `_meta`,
/// which its reference calls the mirror for clients that read only `_meta`:
/// the same value goes in both.
fn declare_security(mut tool: Tool, scopes: Vec<OAuthScope>) -> Tool {
    let schemes = vec![SecurityScheme::Oauth2 {
        scopes: scopes
            .into_iter()
            .map(|scope| scope.as_str().to_owned())
            .collect(),
    }];
    let mirror = serde_json::to_value(&schemes).unwrap_or(Value::Null);
    tool.meta
        .get_or_insert_with(Map::new)
        .insert(SECURITY_SCHEMES_META_KEY.to_owned(), mirror);
    tool.with_security_schemes(schemes)
}
