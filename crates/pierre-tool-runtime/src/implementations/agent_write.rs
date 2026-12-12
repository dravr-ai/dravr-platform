// ABOUTME: propose_health_records — binding B's MCP write tool: an outside app proposes records for the athlete to review
// ABOUTME: Authorised by its MCP package's agent-write child, never a scope; nothing it proposes is read until the athlete confirms it

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Binding B's write tool.
//!
//! Owl PDPP §7.3, §7.5; carnet#1544 slice 4c, plan revision 21 §21.7. The
//! arguments are binding A's body, `{target_stream, records[]}`, checked,
//! counted and stored by the same [`propose`] the agent-write endpoint
//! calls; `structuredContent` is `{pending_ids}`. It takes no URL or
//! destination (PDPP §7.5).
//!
//! What authorises a call is the package's live agent-write child, read
//! here through the chokepoint's own predicate
//! ([`write_child_standing`]), so a body run without the chokepoint is
//! refused the same way. A child's `requests_per_hour` is metered on the
//! child itself, over a sliding hour.

use std::sync::Arc;

use async_trait::async_trait;
use dravr_tronc::dates::Timestamp;
use dravr_tronc::mcp::schema::{Tool, ToolResponse};
use dravr_tronc::mcp::tool::{McpTool, ToolCapabilities, ToolContext};
use pierre_auth::oauth2_server::authorization_details::athlete_zone;
use pierre_auth::rate_limiting::{admit_agent_write_request, RequestBudget};
use pierre_core::constants::time_constants;
use pierre_core::errors::{AppError, AppResult};
use pierre_mcp_schema::{JsonSchema, PropertySchema};
use pierre_services::agent_writes::{propose, Proposal, ProposalGrant, ProposalRefusal};
use pierre_tools_core::ToolResult;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use tracing::warn;

use crate::annotations::{annotations, Effect, Reach};
use crate::context::ToolExecutionContext;
use crate::conversions::{answers_with, ok_typed, tool_definition, tool_result_to_response};
use crate::protocol::executor::agent_write::{
    offered_package, standing_refusal, write_child_standing, AdmittedWrite, WriteChild,
};
use crate::read_subject::DataClass;
use crate::runtime::ToolRuntime;
use crate::step_up_ask::Approval;
use crate::support_session;
use crate::tool_data::{ToolData, WriteKind};

/// The tool's name.
const PROPOSE_HEALTH_RECORDS: &str = "propose_health_records";

/// What `propose_health_records` answers with.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct ProposalResult {
    /// Each record's id, pending the athlete's review, in the order sent; a
    /// record sent again keeps the id it was stored under.
    pub pending_ids: Vec<String>,
}

fn properties() -> BTreeMap<String, PropertySchema> {
    BTreeMap::from([
        (
            "target_stream".to_owned(),
            PropertySchema {
                property_type: "string".to_owned(),
                description: Some(
                    "The stream the records belong to, one the athlete allowed this app to \
                     propose (e.g. health.vault.recovery.daily.summary)"
                        .to_owned(),
                ),
                ..Default::default()
            },
        ),
        (
            "records".to_owned(),
            PropertySchema {
                property_type: "array".to_owned(),
                description: Some(
                    "The records, each an object of the fields the athlete allowed".to_owned(),
                ),
                items: Some(Box::new(PropertySchema {
                    property_type: "object".to_owned(),
                    description: Some("One record.".to_owned()),
                    ..Default::default()
                })),
                ..Default::default()
            },
        ),
    ])
}

/// An in-band refusal naming `code`.
fn refused(code: &str, detail: Value) -> ToolResult {
    let mut body = json!({ "error_code": code, "reason": code });
    if let (Some(body), Value::Object(detail)) = (body.as_object_mut(), detail) {
        body.extend(detail);
    }
    ToolResult::error(body)
}

/// Spend one of `admitted`'s requests in the sliding hour: `Some(retry
/// after)` when they are spent. The hour is the agent-write endpoint's meter
/// ([`admit_agent_write_request`]), so an app meets the same budget on
/// either binding, and the request is counted as it is admitted. An hour
/// that cannot be read, or a request that cannot be counted, refuses.
async fn hour_spent(
    context: &ToolExecutionContext,
    admitted: &AdmittedWrite,
    now: Timestamp,
) -> Option<i64> {
    let limit = admitted.detail.rate().requests_per_hour?;
    let budget = match admit_agent_write_request(
        context.resources.repos().usage.as_ref(),
        context.user_id,
        &admitted.client_grant_id,
        "mcp:propose_health_records",
        limit,
        now,
    )
    .await
    {
        Ok(budget) => budget,
        Err(e) => {
            warn!("an agent-write child's request could not be counted; refusing: {e}");
            return Some(i64::from(time_constants::SECONDS_PER_HOUR));
        }
    };
    match budget {
        RequestBudget::Metered { resets_at, .. } if budget.is_exceeded() => {
            Some((resets_at - now).num_seconds().max(1))
        }
        RequestBudget::Metered { .. } | RequestBudget::Unlimited => None,
    }
}

/// The call's body once its child admitted it.
async fn propose_under(
    context: &ToolExecutionContext,
    admitted: &AdmittedWrite,
    args: &Value,
    now: Timestamp,
) -> AppResult<ToolResult> {
    if let Some(retry) = hour_spent(context, admitted, now).await {
        return Ok(refused(
            "requests_per_hour_exceeded",
            json!({ "retry_after_secs": retry }),
        ));
    }
    let repos = context.resources.repos();
    let timezone = repos
        .users
        .get_global(context.user_id)
        .await?
        .and_then(|user| user.timezone);
    let records = args
        .get("records")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    let grant = ProposalGrant {
        tenant_id: &admitted.tenant_id,
        user_id: context.user_id,
        client_id: &admitted.client_id,
        client_grant_id: &admitted.client_grant_id,
        detail: &admitted.detail,
    };
    let proposal = Proposal {
        target_stream: args
            .get("target_stream")
            .and_then(Value::as_str)
            .unwrap_or_default(),
        records,
        today: athlete_zone(timezone.as_deref()).date_at(now),
        now,
    };
    match propose(
        repos.agent_written_records.as_ref(),
        repos.usage_counters.as_ref(),
        context.resources.originals().keyed(),
        grant,
        &proposal,
    )
    .await
    {
        Ok(pending_ids) => ok_typed(PROPOSE_HEALTH_RECORDS, ProposalResult { pending_ids }),
        Err(ProposalRefusal::StreamNotGranted(stream)) => Ok(refused(
            "stream_not_granted",
            json!({ "target_stream": stream }),
        )),
        Err(ProposalRefusal::Schema {
            index,
            field,
            reason,
        }) => Ok(refused(
            "health_write_schema_violation",
            json!({ "index": index, "field": field, "violation": reason }),
        )),
        Err(ProposalRefusal::OverDailyCap { retry_after_secs }) => Ok(refused(
            "records_per_day_exceeded",
            json!({ "retry_after_secs": retry_after_secs }),
        )),
        Err(ProposalRefusal::Server(error)) => Err(error),
    }
}

/// Binding B's write tool.
#[derive(Debug)]
pub struct ProposeHealthRecordsTool;

#[async_trait]
impl McpTool<dyn ToolRuntime> for ProposeHealthRecordsTool {
    fn definition(&self) -> Tool {
        let schema = JsonSchema {
            schema_type: "object".to_owned(),
            properties: Some(properties()),
            required: Some(vec!["target_stream".to_owned(), "records".to_owned()]),
            ..Default::default()
        };
        answers_with::<ProposalResult>(tool_definition(
            "propose_health_records",
            "Propose health records for the athlete to review. Nothing proposed is used until \
             the athlete confirms it in Dravr",
            schema,
            annotations(
                "Propose health records",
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
        let result: AppResult<ToolResult> = async {
            let tenant = context.require_tenant()?.to_string();
            let credential = support_session::current_credential();
            let package = offered_package(
                credential.as_ref(),
                context.resources.messaging_strings_registry(),
            )
            .ok_or_else(|| {
                AppError::invalid_input(
                    "propose_health_records is called by an application the athlete \
                         connected",
                )
            })?;
            let now = Timestamp::now();
            let standing = write_child_standing(
                context.resources.repos(),
                (context.user_id, &tenant),
                package,
                &args,
                now,
            )
            .await?;
            if let WriteChild::Admitted(admitted) = &standing {
                return propose_under(&context, admitted, &args, now).await;
            }
            // The chokepoint admitted this call, so it records no ask: the
            // backstop says only how to connect again (carnet#1833).
            let refusal =
                standing_refusal(PROPOSE_HEALTH_RECORDS, &standing, &Approval::Reauthorize)
                    .and_then(|response| response.result)
                    .unwrap_or_default();
            Ok(ToolResult::error(refusal))
        }
        .await;
        tool_result_to_response(result)
    }
}

// Reads nothing of the athlete's: it proposes rows the athlete reviews, on
// their own account, authorised by the package's write child.
crate::declare_security!(
    ProposeHealthRecordsTool => empty; agent_write,
    reads: ToolData::of(DataClass::NoSubject, &[]).writes(WriteKind::Structured),
);
