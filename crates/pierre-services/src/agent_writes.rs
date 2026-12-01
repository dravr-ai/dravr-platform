// ABOUTME: One agent-write proposal, checked by barrage, counted against its grant's day, and stored pending
// ABOUTME: Shared by the agent-write endpoint (binding A) and the MCP write tool (binding B); nothing is stored on any refusal

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Proposing records under an agent-write grant.
//!
//! Owl PDPP §4.5, §5.3; carnet#1544, plan revision 21 §21.6, §21.7.
//!
//! A request names one of its grant's target streams and 1 to
//! `records_per_day` records. Every record goes through barrage's
//! [`validate`] with that target's granted fields, and a clinical-shaped one
//! is built into its FHIR resource ([`agent_written_clinical`]), which
//! refuses a T3 code. One refusal refuses the request: nothing is stored.
//! The records are then counted against the grant's UTC day before anything
//! is stored, the count given back when it is over, and stored pending,
//! once per keyed id.

use dravr_barrage::agent_write::{
    agent_record_id, agent_written_clinical, is_clinical_shaped, provenance_envelope, validate,
    AgentWriteError,
};
use dravr_barrage::keyed::Keyed;
use dravr_barrage::{AgentAuthor, Scope, Stream};
use dravr_tronc::dates::{CivilDate, Timestamp};
use pierre_auth::oauth2_server::authorization_details::{ResolvedAgentWrite, STREAM_NAME_PREFIX};
use pierre_core::errors::{AppError, AppResult};
use pierre_database::repositories::{
    AgentRecordWrite, AgentWrittenRecordRepository, UsageCounterRepository,
};
use serde_json::Value;
use tracing::warn;
use uuid::Uuid;

/// The usage counter a grant's proposed records are counted under, per UTC
/// day.
fn daily_counter(client_grant_id: &str) -> String {
    format!("daily_agent_write_records:{client_grant_id}")
}

/// The grant a proposal is made under, as the caller admitted it.
#[derive(Debug, Clone, Copy)]
pub struct ProposalGrant<'a> {
    /// The athlete's tenant.
    pub tenant_id: &'a str,
    /// The athlete.
    pub user_id: Uuid,
    /// The registered client proposing.
    pub client_id: &'a str,
    /// The agent-write grant (binding A) or write child (binding B).
    pub client_grant_id: &'a str,
    /// The grant's terms.
    pub detail: &'a ResolvedAgentWrite,
}

/// Why a proposal was refused; nothing was stored.
#[derive(Debug)]
pub enum ProposalRefusal {
    /// `target_stream` is not one of the grant's targets (403
    /// `stream_not_granted`).
    StreamNotGranted(String),
    /// A record failed its stream's schema (400
    /// `health_write_schema_violation`): its index, field and reason.
    Schema {
        /// The record's index in the request; `None` for the request itself.
        index: Option<usize>,
        /// The field's path in the record.
        field: String,
        /// Barrage's reason (`not_granted`, `missing`, `tier_t3`, …).
        reason: &'static str,
    },
    /// The grant's records for today are spent (429): seconds until the
    /// next UTC day.
    OverDailyCap {
        /// When to retry, in seconds.
        retry_after_secs: u64,
    },
    /// A server fault.
    Server(AppError),
}

impl From<AppError> for ProposalRefusal {
    fn from(error: AppError) -> Self {
        Self::Server(error)
    }
}

/// The stream a request's `target_stream` names, with or without owl's
/// `health.vault.` prefix.
#[must_use]
pub fn target_stream(name: &str) -> Option<Stream> {
    Stream::from_name(name.strip_prefix(STREAM_NAME_PREFIX).unwrap_or(name))
}

/// What one proposal needs besides its grant.
#[derive(Debug)]
pub struct Proposal<'a> {
    /// The stream named, as the client sent it.
    pub target_stream: &'a str,
    /// The records, as the client sent them.
    pub records: &'a [Value],
    /// The athlete's civil date today: no record may be later.
    pub today: CivilDate,
    /// When the proposal was received.
    pub now: Timestamp,
}

/// Check, count and store `proposal` under `grant`: the keyed id of each
/// record, in the request's order (a resend's id is the stored one).
///
/// # Errors
///
/// [`ProposalRefusal`] for a stream the grant does not target, a request of
/// no records or more than the grant's day, a record its schema refuses, a
/// spent day, or a server fault.
pub async fn propose(
    records_repo: &dyn AgentWrittenRecordRepository,
    counters: &dyn UsageCounterRepository,
    keyed: &dyn Keyed,
    grant: ProposalGrant<'_>,
    proposal: &Proposal<'_>,
) -> Result<Vec<String>, ProposalRefusal> {
    let stream = target_stream(proposal.target_stream)
        .filter(|stream| grant.detail.target(*stream).is_some())
        .ok_or_else(|| ProposalRefusal::StreamNotGranted(proposal.target_stream.to_owned()))?;
    let target = grant
        .detail
        .target(stream)
        .ok_or_else(|| ProposalRefusal::StreamNotGranted(proposal.target_stream.to_owned()))?;
    let per_day = grant.detail.rate().records_per_day;
    let count = proposal.records.len();
    if count == 0 || u32::try_from(count).map_or(true, |n| n > per_day) {
        return Err(ProposalRefusal::Schema {
            index: None,
            field: "records".to_owned(),
            reason: "out_of_range",
        });
    }
    let tenant = Uuid::parse_str(grant.tenant_id).map_err(|e| {
        AppError::internal(format!("agent write tenant `{}`: {e}", grant.tenant_id))
    })?;
    let scope = Scope::new(tenant, grant.user_id);
    let author = AgentAuthor {
        client_id: grant.client_id.to_owned(),
        grant_id: grant.client_grant_id.to_owned(),
        proposed_at: proposal.now,
    };
    let provenance = provenance_envelope(stream, &author).to_string();
    let tier = tier_code(stream)?;
    let mut writes = Vec::with_capacity(count);
    for (index, record) in proposal.records.iter().enumerate() {
        let schema = |field: String, reason: &'static str| ProposalRefusal::Schema {
            index: Some(index),
            field,
            reason,
        };
        let row = validate(stream, &target.fields, record, proposal.today)
            .map_err(|e| schema(e.field, e.reason.as_str()))?;
        let (id, fhir) = if is_clinical_shaped(stream) {
            let built =
                agent_written_clinical(&row, &author, keyed, &scope).map_err(|e| match e {
                    AgentWriteError::Refused(refused) => {
                        schema(refused.field, refused.reason.as_str())
                    }
                    AgentWriteError::Barrage(e) => {
                        ProposalRefusal::Server(AppError::internal(format!("agent write: {e}")))
                    }
                })?;
            (built.id, Some(built.resource.to_string()))
        } else {
            let id = agent_record_id(keyed, &scope, grant.client_id, &row)
                .map_err(|e| AppError::internal(format!("agent write id: {e}")))?;
            (id, None)
        };
        writes.push(AgentRecordWrite {
            id,
            client_grant_id: grant.client_grant_id.to_owned(),
            client_id: grant.client_id.to_owned(),
            stream: stream.name().to_owned(),
            tier: tier.clone(),
            effective_at: row.effective_at().or_else(|| {
                row.local_date()
                    .and_then(|date| date.and_hms(0, 0, 0).ok()?.and_utc().ok())
            }),
            fields: row.canonical_json(),
            fhir,
            provenance: provenance.clone(),
        });
    }
    let counted = i64::try_from(count).unwrap_or(i64::MAX);
    count_today(counters, grant, counted, per_day, proposal.now).await?;
    if let Err(error) = records_repo
        .insert_agent_records(grant.tenant_id, grant.user_id, &writes, proposal.now)
        .await
    {
        // Nothing was stored: the day's count goes back, so a retry after a
        // store failure is not refused for records the athlete never got.
        if let Err(give_back_error) = give_back(
            counters,
            grant.tenant_id,
            &grant.user_id.to_string(),
            &daily_counter(grant.client_grant_id),
            &proposal.now.utc_date().to_string(),
            counted,
        )
        .await
        {
            warn!(
                client_grant_id = grant.client_grant_id,
                error = %give_back_error,
                "An agent-write proposal's day count could not be given back after a failed store"
            );
        }
        return Err(ProposalRefusal::Server(error));
    }
    Ok(writes.into_iter().map(|write| write.id).collect())
}

/// Count `n` records against the grant's UTC day of `now`, giving them back
/// and refusing when the day's `per_day` is passed. The day is computed
/// once, so the count and the give-back name the same bucket.
async fn count_today(
    counters: &dyn UsageCounterRepository,
    grant: ProposalGrant<'_>,
    n: i64,
    per_day: u32,
    now: Timestamp,
) -> Result<(), ProposalRefusal> {
    let day = now.utc_date().to_string();
    let user = grant.user_id.to_string();
    let bucket = daily_counter(grant.client_grant_id);
    let total = counters
        .increment_counter(grant.tenant_id, &user, &bucket, &day, n)
        .await?;
    if total.value <= i64::from(per_day) {
        return Ok(());
    }
    give_back(counters, grant.tenant_id, &user, &bucket, &day, n).await?;
    let next_day = now
        .utc_date()
        .succ()
        .and_then(|d| d.and_hms(0, 0, 0).ok()?.and_utc().ok());
    let retry_after_secs = next_day
        .map(|next| (next - now).num_seconds().max(1))
        .and_then(|secs| u64::try_from(secs).ok())
        .unwrap_or(1);
    Err(ProposalRefusal::OverDailyCap { retry_after_secs })
}

/// Give `n` back to `counter`'s `day`.
async fn give_back(
    counters: &dyn UsageCounterRepository,
    tenant_id: &str,
    user: &str,
    counter: &str,
    day: &str,
    n: i64,
) -> AppResult<()> {
    counters
        .increment_counter(tenant_id, user, counter, day, -n)
        .await
        .map(|_| ())
}

/// The stream's tier as the store's CHECK names it: barrage's serialized
/// form (`"T0"` to `"T3"`), the one the executor's join reads back.
fn tier_code(stream: Stream) -> AppResult<String> {
    match serde_json::to_value(stream.tier()) {
        Ok(Value::String(code)) => Ok(code),
        other => Err(AppError::internal(format!(
            "agent write: tier of {} serialized as {other:?}",
            stream.name()
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_target_stream_reads_with_or_without_owls_prefix() {
        assert_eq!(
            target_stream("health.vault.labs.summary"),
            Some(Stream::Labs),
            "bug: owl's prefixed name was not read"
        );
        assert_eq!(
            target_stream("labs.summary"),
            Some(Stream::Labs),
            "bug: barrage's own name was not read"
        );
        assert_eq!(
            target_stream("health.vault.nothing"),
            None,
            "bug: an unknown stream was read as one"
        );
    }

    #[test]
    fn a_tier_is_stored_as_the_check_names_it() {
        assert_eq!(
            tier_code(Stream::ActivityDaily).ok().as_deref(),
            Some("T0"),
            "bug: a T0 stream is stored under another code"
        );
        assert_eq!(
            tier_code(Stream::Labs).ok().as_deref(),
            Some("T2"),
            "bug: a T2 stream is stored under another code"
        );
    }
}
