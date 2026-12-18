// ABOUTME: The untitled name a new conversation falls back to when nothing else names it
// ABOUTME: Rendered in the athlete's stored language, for the web chat, A2A and messaging alike

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use pierre_services::conversation_forge;

use crate::mcp::resources::ServerContext;

/// The untitled name a forged thread falls back to when it has neither a
/// room nor an agent to be named after, in the athlete's stored language
/// ([`conversation_forge::fresh_title_fallback`], which the commands and the
/// chat pipeline read too). The athlete's first words in the thread name it.
pub(crate) async fn fresh_title_fallback(resources: &ServerContext, user_id: &str) -> String {
    conversation_forge::fresh_title_fallback(
        &resources.common.repos,
        &resources.mcp.messaging_strings_registry,
        user_id,
    )
    .await
}
