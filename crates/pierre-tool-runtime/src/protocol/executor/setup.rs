// ABOUTME: What every tool dispatch starts from: the tool, its context, the caller and the turn token
// ABOUTME: Counts a write-budget call as attempted and marks a recorded turn's row with it before any refusal or run

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use std::sync::Arc;

use dravr_tronc::mcp::tool::{ToolCapabilities, ToolContext};
use uuid::Uuid;

use super::subject::build_tool_context;
use super::{counts_as_write, UniversalExecutor};
use crate::guardian::{mark_recorded_turn_wrote, TurnKey};
use crate::protocol::types::UniversalRequest;
use crate::protocols::ProtocolError;
use crate::security::{RuntimeTool, SecurityLabels};

/// What [`UniversalExecutor::set_up_call`] hands the dispatch.
pub(super) struct CallSetup {
    pub(super) tool: Arc<dyn RuntimeTool>,
    pub(super) ctx: ToolContext,
    pub(super) is_admin: bool,
    pub(super) labels: SecurityLabels,
    pub(super) writes_data: bool,
    pub(super) tenant_uuid: Option<Uuid>,
    pub(super) user_uuid: Uuid,
    pub(super) turn_token: String,
}

impl UniversalExecutor {
    /// What every dispatch starts from: the registered tool `request` names,
    /// its context, the caller, and the turn token, with a call that spends
    /// the turn's write budget counted as attempted — before every refusal,
    /// since a re-sent question would try the same thing on a fresh budget —
    /// and marked on a recorded turn's row before the tool runs (carnet#1352).
    ///
    /// The token is the per-utterance `turn_id` (the chat loop, an ACP agent's
    /// tool-host session), so budgets accumulate across ONE user message's
    /// calls and reset on the next; a one-shot MCP-direct / A2A call gets a
    /// fresh nonce, its own bucket, and has no row to mark.
    pub(super) async fn set_up_call(
        &self,
        request: &UniversalRequest,
    ) -> Result<CallSetup, ProtocolError> {
        let tool = self
            .resources
            .tool_registry()
            .get(&request.tool_name)
            .cloned()
            .ok_or_else(|| ProtocolError::ToolNotFound {
                tool_id: request.tool_name.clone(),
                available_count: self.resources.tool_registry().tool_names().len(),
            })?;
        let (ctx, is_admin) = build_tool_context(&self.resources, request).await?;
        let labels = tool.security_class();
        let writes_data = tool.capabilities().contains(ToolCapabilities::WRITES_DATA);
        let tenant_uuid = request
            .tenant_id
            .as_deref()
            .and_then(|raw| Uuid::parse_str(raw).ok());
        let user_uuid = Uuid::parse_str(&request.user_id).map_err(|e| {
            ProtocolError::InternalError(format!("malformed user id in request: {e}"))
        })?;
        let turn_token = self
            .turn_token
            .clone()
            .unwrap_or_else(|| Uuid::new_v4().to_string());
        if counts_as_write(writes_data, labels) {
            let key = TurnKey::new(tenant_uuid, turn_token.clone());
            self.resources.guardian_turns().record_write_attempt(&key);
            if let (Some(tenant), Some(_)) = (tenant_uuid, &self.turn_token) {
                mark_recorded_turn_wrote(self.resources.repos(), tenant, &turn_token).await;
            }
        }
        Ok(CallSetup {
            tool,
            ctx,
            is_admin,
            labels,
            writes_data,
            tenant_uuid,
            user_uuid,
            turn_token,
        })
    }
}
