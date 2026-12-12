// ABOUTME: Binding B's authorisation at call: the MCP package's agent-write child, read for the stream a write tool call names
// ABOUTME: One predicate, rendered as /mcp's 403 write challenge before dispatch and in band at the chokepoint; T3 and scopes play no part

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! What authorises an agent-write call.
//!
//! A tool declared [`ToolReach::AgentWrite`] is authorised by its package.
//!
//! Owl PDPP §7.3, §7.4, §7.7; carnet#1544 slice 4c, plan revision 21 §21.7.
//!
//! The caller's token names its package, the consent grant it was minted
//! under ([`CallerCredential::package_grant_id`]). Its newest agent-write
//! child (scope `pdpp:agent_write`), live or not, decides the call:
//!
//! - none, or a live one whose targets leave out the stream the call names:
//!   the step-up challenge for `health:write:<stream>` ([`WriteChild::Challenge`]),
//!   naming the live child's own streams too: the approved child replaces it,
//!   so a challenge naming the new stream alone would end the others;
//! - revoked: `grant_revoked`; expired: `grant_expired`, naming the stream
//!   ([`WriteChild::Expired`]), since a new write child cures it;
//! - live and targeting the stream: admitted, with its terms
//!   ([`WriteChild::Admitted`]).
//!
//! No Host Profile is asked, unlike a read step-up. `/mcp` renders the
//! challenge as RFC 6750's `403 insufficient_scope` before dispatch; the
//! chokepoint answers the same predicate in band (`step_up_required`), which
//! is what a host that cannot follow a 403 (A2A) reads. The tool body asks
//! it once more for the terms it proposes under, so a body run without the
//! chokepoint is refused too.
//!
//! [`ToolReach::AgentWrite`]: crate::security::ToolReach::AgentWrite
//! [`CallerCredential::package_grant_id`]: pierre_core::permissions::impersonation::CallerCredential::package_grant_id

use dravr_barrage::agent_write::row_schema;
use dravr_barrage::Stream;
use dravr_tronc::dates::Timestamp;
use pierre_auth::oauth2_server::authorization_details::{GrantDocument, ResolvedAgentWrite};
use pierre_auth::oauth2_server::step_up_scope::WRITE_STREAM_SCOPE;
use pierre_contremaitre::consent_strings::agent_write_worded;
use pierre_contremaitre::messaging_strings::MessagingStringsRegistry;
use pierre_core::errors::AppResult;
use pierre_core::models::PendingStepUpKind;
use pierre_core::permissions::impersonation::CallerCredential;
use pierre_database::RepositoryRegistry;
use pierre_services::agent_writes::target_stream;
use serde_json::{json, Value};
use tracing::{info, warn};
use uuid::Uuid;

use super::subject::Parties;
use super::UniversalExecutor;
use crate::protocol::types::UniversalResponse;
use crate::security::{RuntimeTool, ToolReach};
use crate::step_up_ask::{approve_in_app, Approval};

/// `error_code` of a call no live package authorises.
pub const AGENT_WRITE_PACKAGE_REQUIRED: &str = "agent_write_package_required";

/// `error_code` of a call whose write child the athlete revoked.
const GRANT_REVOKED: &str = "grant_revoked";

/// `error_code` of a call whose write child expired.
const GRANT_EXPIRED: &str = "grant_expired";

/// `error_code` of a call naming no stream anyone can propose.
const STREAM_NOT_GRANTED: &str = "stream_not_granted";

/// `error_code` of a call the athlete's write step-up would authorise.
const STEP_UP_REQUIRED: &str = "step_up_required";

/// The terms a live write child admits a call under.
#[derive(Debug, Clone)]
pub struct AdmittedWrite {
    /// The write child.
    pub client_grant_id: String,
    /// The client holding it.
    pub client_id: String,
    /// The athlete's tenant it was given in.
    pub tenant_id: String,
    /// Its terms.
    pub detail: ResolvedAgentWrite,
}

/// Where the package's write child stands for one call.
#[derive(Debug, Clone)]
pub enum WriteChild {
    /// A live child targeting the stream.
    Admitted(Box<AdmittedWrite>),
    /// No live child targets `named`, the stream the call names: the
    /// athlete's step-up for `streams` would, the live child's own streams
    /// and then `named`, since the child it approves replaces the live one.
    Challenge {
        /// The stream the call names.
        named: Stream,
        /// Every stream the step-up asks for, `named` last.
        streams: Vec<Stream>,
    },
    /// The call names no stream that can be proposed.
    UnknownStream(String),
    /// The newest child was revoked.
    Revoked,
    /// The newest child expired: a new one targeting `named` cures the call.
    Expired {
        /// The stream the call names.
        named: Stream,
    },
}

/// The package `credential` names, while the catalogue words the write
/// consent (`agent_write_worded`): until it does, no write child can be
/// approved, so no package is offered the tool or challenged for one.
#[must_use]
pub fn offered_package<'a>(
    credential: Option<&'a CallerCredential>,
    strings: &MessagingStringsRegistry,
) -> Option<&'a str> {
    credential
        .and_then(|credential| credential.package_grant_id.as_deref())
        .filter(|_| agent_write_worded(strings))
}

/// The stream named by a call's `target_stream` argument, as it was sent.
#[must_use]
fn named_stream(args: &Value) -> &str {
    args.get("target_stream")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

/// Where the write child of package `package_grant_id`, which `user_id`
/// holds in `tenant_id`, stands at `now` for a call with `args`.
///
/// # Errors
/// The repository error reading the child, or a stored document that does
/// not parse.
pub async fn write_child_standing(
    repos: &RepositoryRegistry,
    (user_id, tenant_id): (Uuid, &str),
    package_grant_id: &str,
    args: &Value,
    now: Timestamp,
) -> AppResult<WriteChild> {
    let name = named_stream(args);
    let Some(stream) = target_stream(name).filter(|stream| row_schema(*stream).is_some()) else {
        return Ok(WriteChild::UnknownStream(name.to_owned()));
    };
    let child = repos
        .oauth2_server
        .find_write_child_grant(&user_id.to_string(), tenant_id, package_grant_id)
        .await?;
    let Some(child) = child else {
        return Ok(WriteChild::Challenge {
            named: stream,
            streams: vec![stream],
        });
    };
    if child.revoked_at.is_some() {
        return Ok(WriteChild::Revoked);
    }
    if !child.is_live_at(now) {
        return Ok(WriteChild::Expired { named: stream });
    }
    let detail = child
        .authorization_details
        .as_deref()
        .map(GrantDocument::from_document)
        .transpose()?
        .and_then(GrantDocument::agent_write);
    Ok(match detail {
        Some(detail) if detail.target(stream).is_some() => {
            WriteChild::Admitted(Box::new(AdmittedWrite {
                client_grant_id: child.id,
                client_id: child.client_id,
                tenant_id: child.tenant_id,
                detail,
            }))
        }
        // The child the step-up approves replaces this live one: ask for its
        // streams too, so the athlete's approval keeps what they granted.
        Some(detail) => {
            let mut streams: Vec<Stream> = detail
                .targets()
                .iter()
                .map(|target| target.stream)
                .collect();
            streams.push(stream);
            WriteChild::Challenge {
                named: stream,
                streams,
            }
        }
        None => WriteChild::Challenge {
            named: stream,
            streams: vec![stream],
        },
    })
}

/// One in-band refusal: `code` is both its `error_code` and its `reason`.
fn refusal(code: &str, error: String) -> UniversalResponse {
    UniversalResponse {
        success: false,
        result: Some(json!({ "error_code": code, "reason": code })),
        error: Some(error),
        metadata: None,
    }
}

/// The refusal of an agent-write tool to a caller holding no package.
pub(super) fn no_package(tool_name: &str) -> UniversalResponse {
    refusal(
        AGENT_WRITE_PACKAGE_REQUIRED,
        format!(
            "'{tool_name}' proposes records to the athlete from an application they connected \
             to Dravr; this connection is not one."
        ),
    )
}

/// The write scope of `streams`, as a re-authorization asks for it.
fn write_scope(streams: &[Stream]) -> String {
    streams
        .iter()
        .map(|stream| format!("{WRITE_STREAM_SCOPE}{}", stream.name()))
        .collect::<Vec<_>>()
        .join(" ")
}

/// The `step_up` block of a refusal a write step-up for `streams` cures,
/// approved the way `approval` says: by re-authorizing within a fresh
/// sign-in's `max_age`, or in the Dravr app at its `approval_url`
/// (carnet#1833).
fn write_step_up(scope: &str, streams: &[Stream], approval: &Approval) -> Value {
    let mut step_up = json!({
        "required": true,
        "approval": approval.as_str(),
        "scope": scope,
        "streams": streams.iter().map(|stream| stream.name()).collect::<Vec<_>>(),
    });
    approval.complete(&mut step_up);
    step_up
}

/// The in-band answer of a call `standing` does not admit; `None` when it
/// is admitted.
///
/// A step-up challenge says how the athlete approves it ([`Approval`]): by
/// the app connecting again, or in the Dravr app where an ask is waiting
/// (carnet#1833). An expired child states the same cure, in a `step_up`
/// block, only when an ask is waiting; re-authorizing, it reads as before.
#[must_use]
pub(crate) fn standing_refusal(
    tool_name: &str,
    standing: &WriteChild,
    approval: &Approval,
) -> Option<UniversalResponse> {
    match standing {
        WriteChild::Admitted(_) => None,
        WriteChild::UnknownStream(name) => Some(refusal(
            STREAM_NOT_GRANTED,
            format!("'{tool_name}' cannot propose records of `{name}`."),
        )),
        WriteChild::Revoked => Some(refusal(
            GRANT_REVOKED,
            "The athlete withdrew this application's permission to propose records.".to_owned(),
        )),
        WriteChild::Expired { named } => Some(match approval {
            Approval::Reauthorize => refusal(
                GRANT_EXPIRED,
                "This application's permission to propose records has expired; ask the athlete \
                 again."
                    .to_owned(),
            ),
            Approval::InApp { url } => {
                let streams = [*named];
                let scope = write_scope(&streams);
                let mut refused = refusal(
                    GRANT_EXPIRED,
                    format!(
                        "This application's permission to propose records has expired. {}",
                        approve_in_app(url, &scope)
                    ),
                );
                if let Some(object) = refused.result.as_mut().and_then(Value::as_object_mut) {
                    object.insert(
                        "step_up".to_owned(),
                        write_step_up(&scope, &streams, approval),
                    );
                }
                refused
            }
        }),
        WriteChild::Challenge { named, streams } => {
            let scope = write_scope(streams);
            let lead = format!(
                "'{tool_name}' needs the athlete's permission to propose `{}` records.",
                named.name()
            );
            let error = match approval {
                Approval::Reauthorize => format!(
                    "{lead} Connect again asking for {scope}, and they approve it after signing \
                     in to Dravr."
                ),
                Approval::InApp { url } => format!("{lead} {}", approve_in_app(url, &scope)),
            };
            let mut refused = refusal(STEP_UP_REQUIRED, error);
            if let Some(object) = refused.result.as_mut().and_then(Value::as_object_mut) {
                object.insert(
                    "step_up".to_owned(),
                    write_step_up(&scope, streams, approval),
                );
            }
            Some(refused)
        }
    }
}

impl UniversalExecutor {
    /// The refusal of a call to `tool`, an agent-write tool, that its
    /// package's write child does not admit; `None` for every other tool
    /// and for an admitted call. A call with no package or no tenant was
    /// refused already ([`super::access`]), or is refused here.
    pub(super) async fn agent_write_refusal(
        &self,
        tool: &dyn RuntimeTool,
        (tool_name, args): (&str, &Value),
        parties: Parties,
    ) -> Option<UniversalResponse> {
        let (user_id, tenant_id) = (parties.requester, parties.requester_tenant);
        if tool.reach() != ToolReach::AgentWrite {
            return None;
        }
        // A chat turn is Dravr's own agent, whatever credential reached it.
        let package = offered_package(
            self.credential.as_ref(),
            self.resources.messaging_strings_registry(),
        )
        .filter(|_| self.turn_role.is_none());
        let (Some(package), Some(tenant_id)) = (package, tenant_id) else {
            return Some(no_package(tool_name));
        };
        let tenant = tenant_id.to_string();
        match write_child_standing(
            self.resources.repos(),
            (user_id, &tenant),
            package,
            args,
            Timestamp::now(),
        )
        .await
        {
            Ok(standing) => {
                let approval = self
                    .write_approval((user_id, tenant.as_str()), tool_name, &standing)
                    .await;
                let refused = standing_refusal(tool_name, &standing, &approval);
                if refused.is_some() {
                    info!(
                        tool_name,
                        "agent-write call refused by its package's write child"
                    );
                }
                refused
            }
            Err(error) => {
                warn!(tool_name, %error, "an agent-write child could not be read; refusing");
                Some(refusal(
                    "agent_write_unavailable",
                    "This application's permission to propose records could not be read; \
                     retry."
                        .to_owned(),
                ))
            }
        }
    }

    /// How the athlete can approve the write step-up `standing` asks of a
    /// call to `tool_name` by `user_id` in `tenant_id`: a challenge or an
    /// expired child records an ask for the one stream the call named
    /// (carnet#1833); every other answer, and a call no client makes,
    /// re-authorizes.
    async fn write_approval(
        &self,
        (user_id, tenant_id): (Uuid, &str),
        tool_name: &str,
        standing: &WriteChild,
    ) -> Approval {
        let (WriteChild::Challenge { named, .. } | WriteChild::Expired { named }) = standing else {
            return Approval::Reauthorize;
        };
        let client_id = self
            .credential
            .as_ref()
            .and_then(|credential| credential.client_id.as_deref());
        let Some(client_id) = client_id else {
            return Approval::Reauthorize;
        };
        let streams = [named.name().to_owned()];
        self.in_app_approval(
            (user_id, tenant_id),
            client_id,
            (PendingStepUpKind::AgentWrite, streams.as_slice()),
            tool_name,
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PROPOSE: &str = "propose_health_records";

    #[test]
    fn a_challenge_names_the_write_scope_of_its_stream() {
        let refused = standing_refusal(
            "propose_health_records",
            &WriteChild::Challenge {
                named: Stream::Sleep,
                streams: vec![Stream::Sleep],
            },
            &Approval::Reauthorize,
        )
        .expect("a challenge refuses");
        let result = refused.result.unwrap_or_default();
        assert_eq!(
            result["error_code"], STEP_UP_REQUIRED,
            "bug: a challenge answered another error code"
        );
        assert_eq!(
            result["step_up"]["scope"],
            format!("{WRITE_STREAM_SCOPE}{}", Stream::Sleep.name()),
            "bug: the challenge does not name the stream's write scope"
        );
    }

    /// A live child that leaves out the stream is replaced by the child the
    /// step-up approves: the challenge keeps its streams, so the athlete's
    /// approval never ends what they granted before.
    #[test]
    fn a_challenge_over_a_live_child_keeps_its_streams() {
        let refused = standing_refusal(
            "propose_health_records",
            &WriteChild::Challenge {
                named: Stream::Sleep,
                streams: vec![Stream::Labs, Stream::Sleep],
            },
            &Approval::Reauthorize,
        )
        .expect("a challenge refuses");
        let result = refused.result.unwrap_or_default();
        assert_eq!(
            result["step_up"]["scope"],
            format!(
                "{WRITE_STREAM_SCOPE}{} {WRITE_STREAM_SCOPE}{}",
                Stream::Labs.name(),
                Stream::Sleep.name()
            ),
            "bug: the challenge dropped the live child's stream"
        );
        assert_eq!(
            result["step_up"]["streams"],
            json!([Stream::Labs.name(), Stream::Sleep.name()]),
            "bug: the challenge's streams are not the live child's and the named one"
        );
    }

    #[test]
    fn revoked_and_expired_are_typed() {
        for (standing, code) in [
            (WriteChild::Revoked, GRANT_REVOKED),
            (
                WriteChild::Expired {
                    named: Stream::Sleep,
                },
                GRANT_EXPIRED,
            ),
        ] {
            let refused =
                standing_refusal("t", &standing, &Approval::Reauthorize).expect("refused");
            let result = refused.result.unwrap_or_default();
            assert_eq!(
                result["error_code"], code,
                "bug: {standing:?} answered another error code"
            );
            assert!(
                result.get("step_up").is_none(),
                "bug: {standing:?} states a cure with no ask waiting: {result}"
            );
        }
    }

    /// With an ask waiting in the Dravr app, a challenge and an expired
    /// child both say so: `dravr_app`, its link, the scope and streams a
    /// re-authorization would still ask for, and no sign-in age.
    #[test]
    fn an_ask_waiting_in_the_app_is_linked_from_a_challenge_and_an_expiry() {
        let url = "https://app.dravr.test/#settings/account";
        let approval = Approval::InApp {
            url: url.to_owned(),
        };
        let scope = format!("{WRITE_STREAM_SCOPE}{}", Stream::Sleep.name());
        for (standing, code) in [
            (
                WriteChild::Challenge {
                    named: Stream::Sleep,
                    streams: vec![Stream::Sleep],
                },
                STEP_UP_REQUIRED,
            ),
            (
                WriteChild::Expired {
                    named: Stream::Sleep,
                },
                GRANT_EXPIRED,
            ),
        ] {
            let refused = standing_refusal(PROPOSE, &standing, &approval).expect("refused");
            let result = refused.result.unwrap_or_default();
            assert_eq!(result["error_code"], code, "bug: {standing:?}: {result}");
            assert_eq!(
                result["step_up"],
                json!({
                    "required": true,
                    "approval": "dravr_app",
                    "approval_url": url,
                    "scope": scope,
                    "streams": [Stream::Sleep.name()],
                }),
                "bug: {standing:?} does not link the waiting ask"
            );
            let error = refused.error.unwrap_or_default();
            assert!(
                error.contains(url) && error.contains(&scope),
                "bug: {standing:?}'s prose names neither the app nor the scope: {error}"
            );
        }
    }

    #[test]
    fn the_target_stream_is_read_as_sent() {
        assert_eq!(
            named_stream(&json!({"target_stream": "sleep.summary"})),
            "sleep.summary",
            "bug: the target stream was not read as sent"
        );
        assert_eq!(
            named_stream(&json!({})),
            "",
            "bug: a call naming no stream read one"
        );
    }
}
